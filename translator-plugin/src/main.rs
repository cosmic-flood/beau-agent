#![windows_subsystem = "windows"]
mod clipboard;
mod codex;
mod models;
mod selection;
mod view;
mod worker;

use codex::{Language, Task};
use models::{Catalog, Effort, EffortOptions, Model, Settings};
use std::{
    ptr::{null, null_mut},
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
use view::{Action, Correction, Frame, Page, View};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
            ScreenToClient,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Input::{KeyboardAndMouse::*, *},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
use worker::{Cancellation, Capture, Response, Worker};

const TRAY: u32 = WM_APP + 1;
const OPEN_PANEL: u32 = WM_APP + 3;
const OPEN_MENU: u32 = WM_APP + 4;
const WINDOW_CLASS: *const u16 = w!("Beau.Translator");
const WINDOW_TITLE: *const u16 = w!("划词翻译");
const SHORTCUT: i32 = 1;
const EFFORT_FIRST: i32 = 10;
const MODEL_FIRST: i32 = 100;

// A sent shell notification goes straight to the window procedure, bypassing
// the outer GetMessage loop. Queue the action so App is never re-entered.
unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: usize, l: isize) -> isize {
    if message == TRAY {
        let action = match l as u32 & 0xffff {
            WM_LBUTTONUP => OPEN_PANEL,
            WM_RBUTTONUP | WM_CONTEXTMENU => OPEN_MENU,
            _ => return 0,
        };
        unsafe { PostMessageW(hwnd, action, 0, 0) };
        return 0;
    }
    unsafe { view::window_proc(hwnd, message, w, l) }
}

fn mouse_point(lparam: isize) -> POINT {
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

#[test]
#[ignore = "requires a Windows desktop"]
fn native_tray_handles_sent_and_posted_clicks_once() {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("Beau.Translator.Test"),
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&class), 0);
        let hwnd = CreateWindowExW(
            0,
            class.lpszClassName,
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            class.hInstance,
            null(),
        );
        assert!(!hwnd.is_null());
        let mut msg = MSG::default();
        for (click, action) in [
            (WM_LBUTTONUP, OPEN_PANEL),
            (WM_RBUTTONUP, OPEN_MENU),
            (WM_CONTEXTMENU, OPEN_MENU),
        ] {
            for sent in [true, false] {
                if sent {
                    SendMessageW(hwnd, TRAY, 1, click as isize);
                } else {
                    assert_ne!(PostMessageW(hwnd, TRAY, 1, click as isize), 0);
                    assert_ne!(PeekMessageW(&mut msg, hwnd, TRAY, TRAY, PM_REMOVE), 0);
                    DispatchMessageW(&msg);
                }
                assert_ne!(
                    PeekMessageW(&mut msg, hwnd, OPEN_PANEL, OPEN_MENU, PM_REMOVE),
                    0
                );
                assert_eq!(msg.message, action);
                assert_eq!(
                    PeekMessageW(&mut msg, hwnd, OPEN_PANEL, OPEN_MENU, PM_REMOVE),
                    0
                );
            }
        }
        DestroyWindow(hwnd);
        UnregisterClassW(class.lpszClassName, class.hInstance);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn choice_menu<T: PartialEq>(
    first: i32,
    choices: &[Option<T>],
    selected: Option<&T>,
    label: impl Fn(Option<&T>) -> String,
) -> HMENU {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return menu;
        }
        for (index, choice) in choices.iter().enumerate() {
            if index == 1 {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            }
            let check = if choice.as_ref() == selected {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            AppendMenuW(
                menu,
                MF_STRING | check,
                first as usize + index,
                wide(&label(choice.as_ref())).as_ptr(),
            );
        }
        menu
    }
}

fn attach_menu(parent: HMENU, child: HMENU, title: &str, hint: Option<&str>) {
    if child.is_null() {
        return;
    }
    unsafe {
        if let Some(hint) = hint {
            AppendMenuW(child, MF_GRAYED, 0, wide(hint).as_ptr());
        }
        // DestroyMenu on the parent also releases an attached submenu.
        if AppendMenuW(parent, MF_POPUP, child as usize, wide(title).as_ptr()) == 0 {
            DestroyMenu(child);
        }
    }
}

fn append_model_menu(
    parent: HMENU,
    choices: &[Option<Model>],
    selected: Option<&Model>,
    loading: bool,
) {
    let menu = choice_menu(MODEL_FIRST, choices, selected, |model| {
        models::label(model).into()
    });
    let hint = if loading {
        Some("正在读取模型，请稍后重新打开")
    } else if choices.len() == 1 {
        Some("未发现其他模型，请检查 Codex CLI")
    } else {
        None
    };
    attach_menu(
        parent,
        menu,
        &format!("模型  ·  {}", models::label(selected)),
        hint,
    );
}

fn effort_menu(
    options: &EffortOptions,
    selected: Option<Effort>,
    choices: &[Option<Effort>],
    verb: Option<&str>,
) -> HMENU {
    choice_menu(EFFORT_FIRST, choices, selected.as_ref(), |choice| {
        let name = options.label(choice.copied());
        match verb {
            Some(verb) => format!("{verb}本段  ·  {name}"),
            None => name,
        }
    })
}

// A cancelled menu and a deliberate choice of "model default" are distinct.
fn selected_effort(command: i32, choices: &[Option<Effort>]) -> Option<Option<Effort>> {
    choices
        .get(command.checked_sub(EFFORT_FIRST)? as usize)
        .copied()
}

#[test]
fn temporary_effort_resets_on_the_next_selection_and_cancel_is_not_default() {
    let options = models::EffortOptions::from_entry(&serde_json::json!({
        "supported_reasoning_levels":[{"effort":"low"}, {"effort":"high"}, {"effort":"max"}]
    }));
    let mut settings = Settings::default();
    settings.set_effort(Effort::parse("high"));
    let choices = options.choices();
    let mut view = View::default();
    view.prepare(&settings, options.clone());
    assert_eq!(view.effort, Effort::parse("high"));
    assert_eq!(selected_effort(0, &choices), None);
    assert_eq!(selected_effort(MODEL_FIRST, &choices), None);
    assert_eq!(selected_effort(EFFORT_FIRST, &choices), Some(None));
    view.effort = selected_effort(EFFORT_FIRST + 3, &choices).unwrap();
    assert_eq!(view.effort, Effort::parse("max"));
    view.prepare(&settings, options);
    assert_eq!(view.effort, Effort::parse("high"));
}

#[test]
#[ignore = "requires Windows menus"]
fn native_effort_menu_maps_commands_and_checks_the_current_choice() {
    let mut view = View {
        options: models::EffortOptions::from_entry(&serde_json::json!({
            "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}]
        })),
        ..Default::default()
    };
    let choices = view.options.choices();
    for selected in &choices {
        view.effort = *selected;
        for verb in [None, Some("翻译"), Some("重译")] {
            let menu = effort_menu(&view.options, view.effort, &choices, verb);
            unsafe {
                assert_eq!(GetMenuItemCount(menu), 5);
                for (index, pos) in [0, 2, 3, 4].into_iter().enumerate() {
                    let id = GetMenuItemID(menu, pos);
                    assert_eq!(selected_effort(id as i32, &choices), Some(choices[index]));
                    let state = GetMenuState(menu, id, MF_BYCOMMAND);
                    assert_ne!(state, u32::MAX);
                    assert_eq!(state & MF_CHECKED != 0, choices[index] == *selected);
                }
                DestroyMenu(menu);
            }
        }
    }
}

#[test]
#[ignore = "requires Windows menus"]
fn native_model_submenu_checks_exactly_the_selected_model() {
    let choices = [None, Model::parse("alpha-1"), Model::parse("beta-2")];
    for (selected_index, selected) in choices.iter().enumerate() {
        unsafe {
            let menu = CreatePopupMenu();
            append_model_menu(menu, &choices, selected.as_ref(), false);
            let child = GetSubMenu(menu, 0);
            assert!(!child.is_null());
            assert_eq!(GetMenuItemCount(child), 4); // default, separator, two models
            for (index, item_pos) in [0, 2, 3].into_iter().enumerate() {
                let id = GetMenuItemID(child, item_pos);
                assert_eq!(id, MODEL_FIRST as u32 + index as u32);
                let flags = GetMenuState(child, id, MF_BYCOMMAND);
                assert_ne!(flags, u32::MAX);
                assert_eq!(flags & MF_CHECKED != 0, index == selected_index);
            }
            DestroyMenu(menu);
        }
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        GetCursorPos(&mut p);
    }
    p
}

fn register_mouse(hwnd: HWND) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2, // Generic desktop, mouse only.
        dwFlags: if hwnd.is_null() {
            RIDEV_REMOVE
        } else {
            RIDEV_INPUTSINK
        },
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&device, 1, size_of_val(&device) as u32) != 0 }
}

#[derive(Default)]
struct Gesture {
    last: Option<(Instant, POINT)>,
    start: Option<(POINT, bool)>,
}

impl Gesture {
    fn pressed(&mut self, p: POINT) {
        let double = self.last.is_some_and(|(time, prev)| unsafe {
            time.elapsed().as_millis() <= GetDoubleClickTime() as u128
                && (prev.x - p.x).abs() <= GetSystemMetrics(SM_CXDOUBLECLK)
                && (prev.y - p.y).abs() <= GetSystemMetrics(SM_CYDOUBLECLK)
        });
        self.last = Some((Instant::now(), p));
        self.start = Some((p, double));
    }

    fn released(&mut self, p: POINT) -> Option<POINT> {
        let (start, double) = self.start.take()?;
        (double || (p.x - start.x).abs() >= 3 || (p.y - start.y).abs() >= 3).then_some(start)
    }
}

#[test]
fn drag_and_double_click_count_as_selection_but_one_click_does_not() {
    let p = POINT { x: 25, y: 80 };
    let mut mouse = Gesture::default();
    mouse.pressed(p);
    assert!(mouse.released(p).is_none());
    mouse.pressed(p);
    assert!(mouse.released(p).is_some());
    let mut drag = Gesture::default();
    drag.pressed(p);
    assert!(drag.released(POINT { x: 185, y: 82 }).is_some());
    assert!(drag.released(p).is_none());
}

struct App {
    hwnd: HWND,
    icon: HICON,
    tray: NOTIFYICONDATAW,
    view: View,
    translation_scroll: i32,
    target: Language,
    settings: Settings,
    catalog: Catalog,
    frame: Option<Frame>,
    auto: bool,
    mouse: bool,
    shortcut: bool,
    hotkey_capture: bool,
    gesture: Gesture,
    clicked: Option<Action>,
    hover: Option<Action>,
    shown: Instant,
    owner: HWND,
    stop: Cancellation,
    worker: Worker,
}

impl App {
    fn new(hwnd: HWND, icon: HICON, tray: NOTIFYICONDATAW, mouse: bool, shortcut: bool) -> Self {
        Self {
            hwnd,
            icon,
            tray,
            frame: None,
            view: View::default(),
            translation_scroll: 0,
            target: Language::default(),
            settings: Settings::load(),
            catalog: Catalog::new(),
            auto: mouse,
            mouse,
            shortcut,
            hotkey_capture: false,
            gesture: Gesture::default(),
            clicked: None,
            hover: None,
            shown: Instant::now(),
            owner: null_mut(),
            stop: Cancellation::default(),
            worker: Worker::new(hwnd),
        }
    }

    fn render(&mut self) {
        self.frame = Some(Frame::render(self.hwnd, self.icon, &self.view, self.hover));
    }

    fn show(&mut self, page: Page) {
        if page.requires_close() {
            self.gesture = Gesture::default();
        }
        self.view.page = page;
        self.view.correction = Correction::Idle;
        self.refresh_page(0);
    }

    fn refresh_page(&mut self, scroll: i32) {
        self.view.scroll = scroll;
        self.view.tick = 0;
        self.view.copied = None;
        self.hover = None;
        self.clicked = None;
        self.shown = Instant::now();
        self.render();
        unsafe {
            SetTimer(self.hwnd, 1, 50, None);
        }
    }

    fn clear(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.frame.is_some() {
            unsafe {
                KillTimer(self.hwnd, 1);
                ShowWindow(self.hwnd, SW_HIDE);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            }
            self.frame = None;
            self.view.page = Page::Hidden;
            self.view.correction = Correction::Idle;
            self.view.original = String::new();
        }
    }

    fn prepare_options(&mut self) {
        self.view.target = self.target;
        let options = self.catalog.options(self.settings.model.as_ref());
        self.view.prepare(&self.settings, options);
    }

    fn help(&mut self) {
        if self.view.page.requires_close() {
            self.render();
            return;
        }
        self.clear();
        self.prepare_options();
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            GetMonitorInfoW(
                MonitorFromPoint(cursor(), MONITOR_DEFAULTTONEAREST),
                &mut info,
            );
        }
        self.view.anchor = POINT {
            x: info.rcWork.right,
            y: info.rcWork.bottom,
        };
        self.show(Page::Help {
            automatic: self.auto,
            shortcut: self.shortcut,
        });
    }

    fn capture(&mut self, start: Option<POINT>, end: POINT) {
        if self.view.page.requires_close() {
            return;
        }
        let owner = unsafe { GetForegroundWindow() };
        if owner.is_null() || selection::process(owner) == std::process::id() {
            return;
        }
        self.clear();
        self.stop = Cancellation::default();
        self.owner = owner;
        self.hotkey_capture = start.is_none();
        self.view.anchor = end;
        let _ = self.worker.input.send(Capture {
            owner: owner as usize,
            start,
            stop: self.stop.clone(),
        });
    }

    fn receive(&mut self) {
        while let Ok((stop, response)) = self.worker.output.try_recv() {
            if stop.load(Ordering::Acquire) {
                continue;
            }
            match response {
                Response::Captured(result) => {
                    if self.owner != unsafe { GetForegroundWindow() } {
                        continue;
                    }
                    self.prepare_options();
                    match result {
                        Err(msg) => self.show(Page::Error(msg)),
                        Ok(text) => {
                            self.view.original = text;
                            if self.hotkey_capture {
                                self.translate();
                            } else {
                                self.show(Page::Prompt);
                            }
                        }
                    }
                }
                Response::Translated(Ok(text)) => self.show(Page::Result(text)),
                Response::Translated(Err(msg)) => self.show(Page::Error(msg)),
                Response::Corrected(result) => {
                    self.view.correction = match result {
                        Ok(text) => Correction::Ready(text),
                        Err(msg) => Correction::Failed(msg),
                    };
                    self.refresh_page(0);
                }
            }
        }
    }

    fn translate(&mut self) {
        if self.view.original.encode_utf16().count() > codex::LIMIT {
            self.view.original.clear();
            self.show(Page::Error(format!(
                "选区超过 {} 个字符，请分段翻译。",
                codex::LIMIT
            )));
            return;
        }
        self.show(Page::Working);
        self.start_task(Task::Translate(self.view.target));
    }

    fn correct_english(&mut self) {
        if !self.view.can_correct() {
            return;
        }
        match self.view.correction {
            Correction::Idle | Correction::Cached(_) => self.translation_scroll = self.view.scroll,
            Correction::Failed(_) => {} // Retrying keeps the translation's scroll position.
            Correction::Working | Correction::Ready(_) => return,
        }
        if let Correction::Cached(text) = std::mem::take(&mut self.view.correction) {
            self.view.correction = Correction::Ready(text);
        } else {
            self.view.correction = Correction::Working;
            self.start_task(Task::CorrectEnglish);
        }
        self.refresh_page(0);
    }

    fn back_to_translation(&mut self) {
        self.view.correction = match std::mem::take(&mut self.view.correction) {
            Correction::Ready(text) => Correction::Cached(text),
            Correction::Working => {
                self.stop.store(true, Ordering::Release);
                Correction::Idle
            }
            _ => Correction::Idle,
        };
        self.refresh_page(self.translation_scroll);
    }

    fn start_task(&mut self, task: Task) {
        // A cancelled correction can still return after a retry has started.
        // Each response carries its own token so it can't replace the new result.
        self.stop.store(true, Ordering::Release);
        self.stop = Cancellation::default();
        let text = self.view.original.clone();
        let model = self.view.model.clone();
        let effort = self.view.effort;
        let stop = self.stop.clone();
        let sender = self.worker.sender.clone();
        thread::spawn(move || {
            let result = codex::run(&text, task, model.as_ref(), effort, &stop);
            let response = match task {
                Task::Translate(_) => Response::Translated(result),
                Task::CorrectEnglish => Response::Corrected(result),
            };
            sender.send(stop, response);
        });
    }

    fn translate_once(&mut self) {
        let verb = if matches!(self.view.page, Page::Prompt) {
            "翻译"
        } else {
            "重译"
        };
        let choices = self.view.options.choices();
        let menu = effort_menu(&self.view.options, self.view.effort, &choices, Some(verb));
        if menu.is_null() {
            return;
        }
        let p = cursor();
        let command = unsafe {
            let result = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            result
        };
        if let Some(level) = selected_effort(command, &choices) {
            // Reuse the captured text, including on retry. Never write a one-off
            // override into the model's preferences or read the clipboard again.
            self.view.effort = level;
            self.translate();
        }
    }

    fn inside(&self, p: POINT) -> bool {
        if self.frame.is_none() {
            return false;
        }
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(self.hwnd, &mut rect);
        }
        view::contains(rect, p)
    }

    fn hit(&self, pt: POINT) -> Option<Action> {
        self.frame.as_ref()?.hit(pt)
    }

    fn update_hover(&mut self) {
        let mut pt = cursor();
        unsafe {
            ScreenToClient(self.hwnd, &mut pt);
        }
        let hover = self.hit(pt);
        if self.hover != hover {
            self.hover = hover;
            self.render();
        }
    }

    fn tick(&mut self, escape_down: bool) {
        if self.frame.is_none() {
            return;
        }
        if (escape_down && !self.view.page.requires_close())
            || (matches!(self.view.page, Page::Prompt)
                && (unsafe { GetForegroundWindow() } != self.owner
                    || self.shown.elapsed() > Duration::from_secs(8) && !self.inside(cursor())))
        {
            self.clear();
        } else if self.view.busy() {
            self.view.tick += 1;
            self.render();
        } else if self.hover.is_some() {
            self.update_hover();
        }
    }

    fn click(&mut self, pt: POINT) {
        let Some(action) = self.clicked.take() else {
            return;
        };
        if self.hit(pt) != Some(action) {
            return;
        }
        match action {
            Action::Close => self.clear(),
            Action::Exit => unsafe { PostQuitMessage(0) },
            Action::Translate => self.translate(),
            Action::ChooseEffort => self.translate_once(),
            Action::Correct => self.correct_english(),
            Action::Back => self.back_to_translation(),
            Action::Copy => {
                if let Some(text) = self.view.copy_text() {
                    self.view.copied = Some(clipboard::copy_text(self.hwnd, text).is_ok());
                    self.render();
                }
            }
        }
    }

    fn mouse_event(&mut self, raw: HRAWINPUT) {
        let mut data = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let result = unsafe {
            GetRawInputData(
                raw,
                RID_INPUT,
                (&mut data as *mut RAWINPUT).cast(),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if result == u32::MAX || data.header.dwType != RIM_TYPEMOUSE {
            return;
        }
        let buttons = unsafe { data.data.mouse.Anonymous.Anonymous };
        let flags = u32::from(buttons.usButtonFlags);
        if flags != 0 {
            self.handle_mouse(cursor(), flags, buttons.usButtonData as i16);
        }
    }

    fn handle_mouse(&mut self, p: POINT, flags: u32, delta: i16) {
        let inside = self.inside(p);
        if flags & RI_MOUSE_WHEEL != 0 {
            if let Some(frame) = &self.frame
                && inside
                && frame.max_scroll > 0
            {
                self.view.scroll =
                    (self.view.scroll - 55 * i32::from(delta.signum())).clamp(0, frame.max_scroll);
                self.render();
            } else if !inside && matches!(self.view.page, Page::Prompt) {
                self.clear();
            }
        }
        // The global mouse listener can still scroll a long translation. It must
        // neither cancel the request nor start capturing a replacement selection.
        if self.view.page.requires_close() {
            return;
        }
        let (down, up) = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 {
            (RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP)
        } else {
            (RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP)
        };
        if flags
            & (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN | RI_MOUSE_MIDDLE_BUTTON_DOWN)
            != 0
        {
            if !inside {
                self.clear();
            }
            self.gesture.start = None;
            if self.auto && !inside && flags & down != 0 {
                self.gesture.pressed(p);
            }
        }
        if flags & up != 0
            && let Some(start) = self.gesture.released(p)
            && !inside
        {
            self.capture(Some(start), p);
        }
    }

    fn save_settings(&mut self, settings: Settings) {
        if settings.save().is_ok() {
            self.settings = settings;
        } else {
            unsafe {
                MessageBoxW(
                    self.hwnd,
                    w!("无法保存模型或推理强度，仍使用原设置。请检查本地应用数据目录的写入权限。"),
                    WINDOW_TITLE,
                    MB_ICONWARNING,
                );
            }
        }
    }

    fn menu(&mut self) {
        let keep_open = self.view.page.requires_close();
        if !keep_open {
            self.clear();
        }
        let p = cursor();
        // Tray changes apply to the next selection. Do not overwrite the current
        // translation's model, one-off effort, target language or original text.
        self.catalog.refresh();
        let model = self.settings.model.as_ref();
        let options = self.catalog.options(model);
        let effort = self.settings.effort(&options);
        let choices = self.catalog.choices(model);
        let efforts = options.choices();
        let checked = |yes| if yes { MF_CHECKED } else { 0 };
        unsafe {
            let menu = CreatePopupMenu();
            let disabled = if self.mouse { 0 } else { MF_GRAYED };
            AppendMenuW(
                menu,
                checked(self.auto) | disabled,
                1,
                w!("划词时显示 Translate"),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(
                menu,
                checked(self.target == Language::Chinese),
                2,
                w!("译为简体中文"),
            );
            AppendMenuW(
                menu,
                checked(self.target == Language::English),
                3,
                w!("译为英文"),
            );
            append_model_menu(menu, &choices, model, self.catalog.loading());
            let hint = if self.catalog.loading() {
                Some("正在读取推理强度，请稍后重新打开")
            } else if !options.available() {
                Some("未找到可用档位，请选择具体模型")
            } else {
                None
            };
            attach_menu(
                menu,
                effort_menu(&options, effort, &efforts, None),
                &format!("推理强度  ·  {}", options.label(effort)),
                hint,
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(
                menu,
                MF_STRING,
                4,
                if keep_open {
                    w!("查看当前翻译")
                } else {
                    w!("打开面板")
                },
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, 5, w!("退出划词翻译(&X)"));
            SetForegroundWindow(self.hwnd);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            match choice {
                1 => self.auto = !self.auto,
                2 => self.target = Language::Chinese,
                3 => self.target = Language::English,
                4 => self.help(),
                5 => PostQuitMessage(0),
                id if id >= MODEL_FIRST => {
                    if let Some(model) = choices.get((id - MODEL_FIRST) as usize) {
                        let mut updated = self.settings.clone();
                        updated.model = model.clone();
                        self.save_settings(updated);
                    }
                }
                id if id >= EFFORT_FIRST => {
                    if let Some(effort) = selected_effort(id, &efforts) {
                        let mut updated = self.settings.clone();
                        updated.set_effort(effort);
                        self.save_settings(updated);
                    }
                }
                _ => {}
            }
        }
        // TrackPopupMenu runs a nested message loop which can consume READY.
        if self.view.busy() {
            self.receive();
        }
    }

    fn run(mut self) {
        self.help();
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
            if msg.hwnd == self.hwnd {
                match msg.message {
                    WM_INPUT => self.mouse_event(msg.lParam as HRAWINPUT),
                    WM_HOTKEY if msg.wParam == SHORTCUT as usize => self.capture(None, cursor()),
                    worker::READY => self.receive(),
                    WM_TIMER => self.tick(unsafe { GetAsyncKeyState(VK_ESCAPE as i32) < 0 }),
                    WM_MOUSEMOVE if self.frame.is_some() => {
                        self.update_hover();
                        let cursor = if self.hover.is_some() {
                            IDC_HAND
                        } else {
                            IDC_ARROW
                        };
                        unsafe {
                            SetCursor(LoadCursorW(null_mut(), cursor));
                        }
                    }
                    WM_LBUTTONDOWN => self.clicked = self.hit(mouse_point(msg.lParam)),
                    WM_LBUTTONUP => self.click(mouse_point(msg.lParam)),
                    OPEN_PANEL => self.help(),
                    OPEN_MENU => self.menu(),
                    _ => {}
                }
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.clear();
        unsafe {
            if self.shortcut {
                UnregisterHotKey(self.hwnd, SHORTCUT);
            }
            if self.mouse {
                register_mouse(null_mut());
            }
            Shell_NotifyIconW(NIM_DELETE, &self.tray);
            self.worker.finish();
            DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
fn test_window() -> App {
    // A message-only window never appears on the user's desktop.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let icon = unsafe { LoadIconW(GetModuleHandleW(null()), 1usize as _) };
    App::new(hwnd, icon, NOTIFYICONDATAW::default(), true, true)
}

#[cfg(test)]
fn press(app: &mut App, action: Action) {
    let button = app.frame.as_ref().unwrap().button_center(action);
    app.clicked = app.hit(button);
    app.click(button);
}

#[test]
#[ignore = "requires Windows GDI"]
fn native_translation_survives_outside_input_until_cancel_or_close() {
    let mut app = test_window();
    // Redirect new captures so a regression cannot copy any live selection.
    let (input, captured) = std::sync::mpsc::channel();
    app.worker.input = input;
    let outside = POINT {
        x: -30000,
        y: -30000,
    };
    let interact_elsewhere = |app: &mut App| {
        for flag in [
            RI_MOUSE_LEFT_BUTTON_DOWN,
            RI_MOUSE_RIGHT_BUTTON_DOWN,
            RI_MOUSE_MIDDLE_BUTTON_DOWN,
            RI_MOUSE_WHEEL,
        ] {
            app.handle_mouse(outside, flag, -120);
        }
        app.handle_mouse(outside, RI_MOUSE_LEFT_BUTTON_DOWN, 0);
        app.handle_mouse(
            POINT {
                x: -29900,
                y: -30000,
            },
            RI_MOUSE_LEFT_BUTTON_UP,
            0,
        );
        app.tick(true); // Esc in a different application.
        app.capture(None, outside); // Ctrl+Alt+T
        app.help(); // Left-clicking the tray icon.
        assert!(captured.try_recv().is_err());
        assert!(!app.stop.load(Ordering::Acquire));
        assert_eq!(app.view.original, "Sample");
        assert!(app.frame.is_some());
    };
    let close = |app: &mut App| {
        press(app, Action::Close);
        assert!(app.stop.load(Ordering::Acquire));
        assert!(matches!(app.view.page, Page::Hidden));
        assert!(matches!(app.view.correction, Correction::Idle));
        assert!(app.view.original.is_empty());
        assert!(app.frame.is_none());
    };

    app.view.original = "Sample".into();
    app.show(Page::Working);
    let request = app.stop.clone();
    interact_elsewhere(&mut app);
    assert!(matches!(app.view.page, Page::Working));
    assert!(!request.load(Ordering::Acquire));
    app.worker
        .sender
        .send(request, Response::Translated(Ok("译文".into())));
    app.receive();
    interact_elsewhere(&mut app);
    assert!(matches!(&app.view.page, Page::Result(text) if text == "译文"));

    // Simulate a correction without using the CLI. Clicks elsewhere must keep
    // both the pending request and the corrected text on screen.
    app.view.correction = Correction::Working;
    app.refresh_page(0);
    interact_elsewhere(&mut app);
    let cancelled = app.stop.clone();
    press(&mut app, Action::Back);
    assert!(cancelled.load(Ordering::Acquire));
    assert_eq!(app.view.copy_text(), Some("译文"));
    app.stop = Cancellation::default();
    app.view.correction = Correction::Working;
    app.worker
        .sender
        .send(app.stop.clone(), Response::Corrected(Ok("Sample.".into())));
    app.worker
        .sender
        .send(cancelled, Response::Corrected(Err("Late error".into())));
    app.receive();
    interact_elsewhere(&mut app);
    assert_eq!(app.view.copy_text(), Some("Sample."));
    app.view.copied = Some(true);
    press(&mut app, Action::Back);
    assert_eq!(app.view.copied, None);
    assert_eq!(app.view.copy_text(), Some("译文"));
    let previous = app.stop.clone();
    press(&mut app, Action::Correct);
    assert_eq!(app.view.copy_text(), Some("Sample."));
    assert!(std::sync::Arc::ptr_eq(&previous, &app.stop));
    close(&mut app);

    app.stop = Cancellation::default();
    app.view.original = "Sample".into();
    app.show(Page::Working);
    let request = app.stop.clone();
    close(&mut app);
    app.worker
        .sender
        .send(request, Response::Translated(Ok("Late result".into())));
    app.receive();
    assert!(matches!(app.view.page, Page::Hidden));

    app.stop = Cancellation::default();
    app.view.original = "Sample".into();
    app.show(Page::Error("Retry".into()));
    interact_elsewhere(&mut app);
    assert!(matches!(app.view.page, Page::Error(_)));
    close(&mut app);

    app.show(Page::Prompt);
    app.handle_mouse(outside, RI_MOUSE_LEFT_BUTTON_DOWN, 0);
    assert!(matches!(app.view.page, Page::Hidden));
    app.worker.finish();
    unsafe {
        DestroyWindow(app.hwnd);
    }
}

#[test]
#[ignore = "requires Windows GDI and sends one fixed sample to the signed-in Codex CLI"]
fn real_correction_from_translation_popup() {
    let mut app = test_window();
    app.view.model = std::env::var("TRANSLATOR_TEST_MODEL")
        .ok()
        .map(|id| Model::parse(&id).unwrap());
    app.view.effort = std::env::var("TRANSLATOR_TEST_EFFORT")
        .ok()
        .map(|id| Effort::parse(&id).unwrap());
    app.view.original = "She go to school every day.".into();
    let translation = "她每天都去上学。".repeat(80);
    app.show(Page::Result(translation.clone()));
    app.view.scroll = 55;
    app.stop.store(true, Ordering::Release);
    press(&mut app, Action::Correct);
    assert!(matches!(app.view.correction, Correction::Working));
    let start = Instant::now();
    while app.view.busy() {
        assert!(start.elapsed() < Duration::from_secs(100));
        thread::sleep(Duration::from_millis(50));
        app.receive();
    }
    if let Correction::Failed(message) = &app.view.correction {
        panic!("{message}");
    }
    let english = app.view.copy_text().unwrap();
    println!("{english}");
    assert!(english.contains("She goes to school every day"));
    assert_eq!(app.view.original, "She go to school every day.");
    press(&mut app, Action::Back);
    assert_eq!(app.view.copy_text(), Some(translation.as_str()));
    assert_eq!(app.view.scroll, 55);
    press(&mut app, Action::Close);
    app.worker.finish();
    unsafe {
        DestroyWindow(app.hwnd);
    }
}

fn main() {
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\Beau.SelectionTranslator"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let existing = FindWindowW(WINDOW_CLASS, WINDOW_TITLE);
            if existing.is_null() || PostMessageW(existing, OPEN_PANEL, 0, 0) == 0 {
                MessageBoxW(
                    null_mut(),
                    w!("划词翻译已在运行。右键托盘中的绿色翻译图标可退出应用。"),
                    WINDOW_TITLE,
                    MB_ICONINFORMATION,
                );
            }
            CloseHandle(mutex);
            return;
        }
        let module = GetModuleHandleW(null());
        let icon = LoadIconW(module, 1usize as _);
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hIcon: icon,
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.lpszClassName,
            WINDOW_TITLE,
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        let mouse = register_mouse(hwnd);
        let shortcut = RegisterHotKey(
            hwnd,
            SHORTCUT,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_T.into(),
        ) != 0;
        let mut tray = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: icon,
            ..Default::default()
        };
        for (dst, src) in tray
            .szTip
            .iter_mut()
            .zip("划词翻译 · Ctrl + Alt + T\n左键打开面板，右键设置或退出".encode_utf16())
        {
            *dst = src;
        }
        if hwnd.is_null() || icon.is_null() || Shell_NotifyIconW(NIM_ADD, &tray) == 0 {
            MessageBoxW(
                null_mut(),
                w!("无法创建托盘图标，请重启划词翻译。"),
                w!("划词翻译"),
                MB_ICONERROR,
            );
            return;
        }
        App::new(hwnd, icon, tray, mouse, shortcut).run();
        CloseHandle(mutex);
    }
}
