use crate::{
    codex::Language,
    models::{Effort, EffortOptions, Model, Settings},
};
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::*,
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

#[derive(Default)]
pub enum Page {
    #[default]
    Hidden,
    Help {
        automatic: bool,
        shortcut: bool,
    },
    Prompt,
    Working,
    Result(String),
    Error(String),
}

impl Page {
    // A selection hint is transient. Once translation starts the same window
    // stays open through completion or failure until the user dismisses it.
    pub fn requires_close(&self) -> bool {
        matches!(self, Self::Working | Self::Result(_) | Self::Error(_))
    }
}

// The translation stays in Page::Result while the user checks the source.
#[derive(Default)]
pub enum Correction {
    #[default]
    Idle,
    Working,
    Ready(String),
    Cached(String),
    Failed(String),
}

#[derive(Default)]
pub struct View {
    pub page: Page,
    pub correction: Correction,
    pub original: String,
    pub target: Language,
    pub model: Option<Model>,
    pub options: EffortOptions,
    pub effort: Option<Effort>,
    pub anchor: POINT,
    pub copied: Option<bool>,
    pub scroll: i32,
    pub tick: usize,
}

impl View {
    pub fn busy(&self) -> bool {
        matches!(self.page, Page::Working) || matches!(self.correction, Correction::Working)
    }

    pub fn can_correct(&self) -> bool {
        matches!(self.page, Page::Result(_))
            && self.original.bytes().any(|b| b.is_ascii_alphabetic())
    }

    pub fn copy_text(&self) -> Option<&str> {
        let Page::Result(translation) = &self.page else {
            return None;
        };
        match &self.correction {
            Correction::Ready(text) => Some(text),
            Correction::Idle | Correction::Cached(_) => Some(translation),
            Correction::Working | Correction::Failed(_) => None,
        }
    }

    // Take a fresh snapshot at the start of each selection. The popup may
    // override the effort for this text without modifying the saved settings.
    pub fn prepare(&mut self, settings: &Settings, options: EffortOptions) {
        self.model = settings.model.clone();
        self.effort = settings.effort(&options);
        self.options = options;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Translate,
    ChooseEffort,
    Correct,
    Back,
    Close,
    Exit,
    Copy,
}

const INK: u32 = 0x132D33;
const MUTED: u32 = 0x5C7479;
const GREEN: u32 = 0x076958;
const MINT: u32 = 0xE2F5EF;
const WHITE: u32 = 0xFFFFFF;
const LINE: u32 = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
const WRAP: u32 = DT_WORDBREAK | DT_EDITCONTROL;

fn color(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

fn placement(p: POINT, monitor: RECT, w: i32, h: i32, gap: i32) -> POINT {
    let x = (p.x + gap).clamp(monitor.left, (monitor.right - w - gap).max(monitor.left));
    let y = if p.y + gap + h <= monitor.bottom {
        p.y + gap
    } else {
        p.y - h - gap
    };
    POINT {
        x,
        y: y.clamp(monitor.top, (monitor.bottom - h).max(monitor.top)),
    }
}

fn display(point: POINT) -> (RECT, i32) {
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info);
        let (mut x, mut y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        (info.rcWork, x.max(96) as i32)
    }
}

// One memory DC per visible frame. WM_PAINT only blits it and never re-enters app state.
pub struct Frame {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    dpi: i32,
    w: i32,
    h: i32,
    radius: i32,
    buttons: Vec<(RECT, Action)>,
    pub max_scroll: i32,
}

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

impl Frame {
    fn px(&self, n: i32) -> i32 {
        (n * self.dpi + 48) / 96
    }

    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }

    fn shape(&self, r: RECT, fill: u32, radius: i32) {
        unsafe {
            let brush = CreateSolidBrush(color(fill));
            if radius == 0 {
                FillRect(self.dc, &r, brush);
            } else {
                let old = SelectObject(self.dc, brush);
                let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let diameter = self.px(radius * 2);
                RoundRect(
                    self.dc,
                    r.left,
                    r.top,
                    r.right + 1,
                    r.bottom + 1,
                    diameter,
                    diameter,
                );
                SelectObject(self.dc, pen);
                SelectObject(self.dc, old);
            }
            DeleteObject(brush);
        }
    }

    fn text(&self, text: &str, mut rect: RECT, size: i32, bold: bool, rgb: u32, flags: u32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let value: Vec<u16> = text.encode_utf16().chain([0]).collect();
        unsafe {
            let font = CreateFontW(
                -self.px(size),
                0,
                0,
                0,
                if bold { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                CLEARTYPE_QUALITY.into(),
                0,
                if text.is_ascii() {
                    w!("Segoe UI")
                } else {
                    w!("Microsoft YaHei UI")
                },
            );
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, color(rgb));
            DrawTextW(
                self.dc,
                value.as_ptr(),
                (value.len() - 1) as i32,
                &mut rect,
                flags | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
        }
        ((rect.bottom - rect.top) * 96 + self.dpi - 1) / self.dpi
    }

    fn button(&mut self, r: RECT, action: Action, label: &str, hover: Option<Action>) {
        let is_close = label == "×";
        let hovered = hover == Some(action);
        let (fill, ink) = if action == Action::Exit {
            (if hovered { 0xFCE0DD } else { 0xFFF1EF }, 0xA43830)
        } else if action == Action::Correct {
            (if hovered { 0x085446 } else { GREEN }, WHITE)
        } else if is_close {
            (if hovered { 0xDDE8E7 } else { 0xF1F5F5 }, MUTED)
        } else {
            (if hovered { 0xBFF0DF } else { MINT }, GREEN)
        };
        self.shape(r, fill, 8);
        let mut text_rect = r;
        if action == Action::ChooseEffort {
            text_rect.right -= self.px(12);
            self.arrow(r.right - self.px(13), (r.top + r.bottom) / 2, ink);
        }
        self.text(
            label,
            text_rect,
            if is_close { 18 } else { 13 },
            !is_close,
            ink,
            LINE | DT_CENTER,
        );
        self.buttons.push((r, action));
    }

    fn arrow(&self, x: i32, y: i32, ink: u32) {
        let points = [
            POINT {
                x: x - self.px(4),
                y: y - self.px(2),
            },
            POINT {
                x: x + self.px(4),
                y: y - self.px(2),
            },
            POINT {
                x,
                y: y + self.px(3),
            },
        ];
        unsafe {
            let brush = CreateSolidBrush(color(ink));
            let old = SelectObject(self.dc, brush);
            let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
            Polygon(self.dc, points.as_ptr(), points.len() as i32);
            SelectObject(self.dc, pen);
            SelectObject(self.dc, old);
            DeleteObject(brush);
        }
    }

    fn icon(&self, icon: HICON, x: i32, y: i32, size: i32) {
        unsafe {
            DrawIconEx(
                self.dc,
                self.px(x),
                self.px(y),
                icon,
                self.px(size),
                self.px(size),
                0,
                null_mut(),
                DI_NORMAL,
            );
        }
    }

    fn draw(&mut self, view: &View, icon: HICON, hover: Option<Action>, available: i32) {
        if matches!(view.page, Page::Prompt) {
            let selectable = view.options.available();
            self.w = if selectable { 144 } else { 112 };
            self.h = 36;
            self.radius = 9;
            let r = self.rect(0, 0, 112, self.h);
            self.shape(
                r,
                if hover == Some(Action::Translate) {
                    0x214A50
                } else {
                    INK
                },
                0,
            );
            self.icon(icon, 8, 8, 20);
            self.text(
                "Translate",
                self.rect(34, 0, 73, 35),
                14,
                true,
                WHITE,
                LINE | DT_CENTER,
            );
            self.buttons.push((r, Action::Translate));
            if selectable {
                let dropdown = self.rect(112, 0, 32, self.h);
                self.shape(
                    dropdown,
                    if hover == Some(Action::ChooseEffort) {
                        GREEN
                    } else {
                        INK
                    },
                    0,
                );
                self.shape(self.rect(112, 8, 1, 20), 0x547378, 0);
                self.arrow(self.px(128), self.px(18), WHITE);
                self.buttons.push((dropdown, Action::ChooseEffort));
            }
            return;
        }

        self.w = 368;
        self.radius = 15;
        let has_source = !view.original.is_empty();
        let top = if has_source { 85 } else { 55 };
        let busy = view.busy();
        let correcting = !matches!(view.correction, Correction::Idle | Correction::Cached(_));
        let show_correct = !correcting && view.can_correct();
        // Make space for model details above the three result actions.
        let extra = if show_correct { 24 } else { 0 };
        let (msg, error) = match (&view.page, &view.correction) {
            (Page::Error(text), _) | (_, Correction::Failed(text)) => (text.as_str(), true),
            _ => (view.copy_text().unwrap_or_default(), false),
        };
        let size = if error { 14 } else { 16 };
        let measure = self.text(
            msg,
            self.rect(0, 0, 322, 1),
            size,
            false,
            INK,
            WRAP | DT_CALCRECT,
        );
        let visible = match view.page {
            Page::Help { .. } => 213,
            _ if busy => 48,
            _ => measure.clamp(30, (available - top - 92 - extra).clamp(35, 285 - extra)),
        };
        self.max_scroll = (measure - visible).max(0);
        let footer = top + visible + 13;
        let button_y = footer + 12 + extra;
        self.h = button_y + 45;
        self.shape(self.rect(0, 0, self.w, self.h), 0xCADBD8, 0);
        self.shape(self.rect(1, 1, self.w - 2, self.h - 2), WHITE, 14);
        self.icon(icon, 18, 15, 24);
        let title = match (&view.page, &view.correction) {
            (Page::Help { .. }, _) => "划词翻译".into(),
            (Page::Error(_), _) => "未能翻译".into(),
            (_, Correction::Failed(_)) => "未能纠正英文".into(),
            (_, Correction::Ready(text))
                if text.trim().lines().eq(view.original.trim().lines()) =>
            {
                "英文无需修改".into()
            }
            _ if correcting => "英文纠正".into(),
            _ => format!("自动识别   →   {}", view.target.label()),
        };
        self.text(&title, self.rect(51, 12, 176, 30), 14, true, INK, LINE);
        if self.max_scroll > 0 {
            self.text(
                "滚轮查看全文",
                self.rect(227, 12, 85, 30),
                12,
                false,
                MUTED,
                LINE | DT_RIGHT,
            );
        }
        if !busy {
            self.button(self.rect(324, 14, 26, 26), Action::Close, "×", hover);
        }
        if has_source {
            self.text(
                &view.original.replace(['\r', '\n'], " "),
                self.rect(18, 50, 332, 24),
                13,
                false,
                MUTED,
                LINE,
            );
        }
        let effort = view.options.label(view.effort);
        let detail = view.model.as_ref().map(Model::id).unwrap_or("Codex CLI");
        let (action, label) = match &view.page {
            Page::Help {
                automatic,
                shortcut,
            } => {
                let hint = if *automatic {
                    "拖选或双击文字，点击旁边的 Translate。"
                } else {
                    "自动划词已关闭，可在托盘菜单重新开启。"
                };
                self.text(hint, self.rect(18, 51, 332, 25), 14, false, INK, LINE);
                self.text(
                    if *shortcut {
                        "保持选中，也可以按快捷键直接翻译。"
                    } else {
                        "请释放 Ctrl + Alt + T 后重启应用。"
                    },
                    self.rect(18, 78, 332, 22),
                    13,
                    false,
                    MUTED,
                    LINE,
                );
                let keys = self.rect(18, 110, 332, 104);
                self.shape(keys, 0xEFF7F4, 9);
                self.text("翻译选区", self.rect(30, 110, 92, 38), 13, false, INK, LINE);
                self.text(
                    if *shortcut {
                        "Ctrl  +  Alt  +  T"
                    } else {
                        "快捷键已被占用"
                    },
                    self.rect(152, 110, 184, 38),
                    14,
                    true,
                    GREEN,
                    LINE | DT_RIGHT,
                );
                self.text(
                    view.target.label(),
                    self.rect(30, 144, 92, 34),
                    13,
                    false,
                    INK,
                    LINE,
                );
                self.text(
                    crate::models::label(view.model.as_ref()),
                    self.rect(126, 144, 210, 34),
                    13,
                    true,
                    GREEN,
                    LINE | DT_RIGHT,
                );
                self.text("推理强度", self.rect(30, 176, 92, 34), 13, false, INK, LINE);
                self.text(
                    &effort,
                    self.rect(126, 176, 210, 34),
                    13,
                    true,
                    GREEN,
                    LINE | DT_RIGHT,
                );
                self.text(
                    "点击按钮或按快捷键后，Codex CLI 才会联网翻译。",
                    self.rect(18, 223, 332, 22),
                    12,
                    false,
                    MUTED,
                    LINE,
                );
                self.text(
                    "右键托盘图标设置模型和推理强度，箭头只改本段。",
                    self.rect(18, 244, 332, 22),
                    12,
                    false,
                    MUTED,
                    LINE,
                );
                (Action::Close, "收起到托盘")
            }
            _ if busy => {
                self.text(
                    if correcting {
                        "Codex 正在纠正英文…"
                    } else {
                        "Codex 正在翻译…"
                    },
                    self.rect(18, top, 332, 24),
                    14,
                    true,
                    GREEN,
                    LINE,
                );
                self.shape(self.rect(18, top + 35, 332, 3), MINT, 0);
                let step = (view.tick % 60) as i32;
                self.shape(
                    self.rect(18 + (30 - (30 - step).abs()) * 8, top + 35, 92, 3),
                    0x0C987D,
                    0,
                );
                if correcting {
                    (Action::Back, "取消纠正")
                } else {
                    (Action::Close, "取消")
                }
            }
            _ => {
                let offset = view.scroll.clamp(0, self.max_scroll);
                let clip = self.rect(18, top, 322, visible);
                unsafe {
                    SaveDC(self.dc);
                    IntersectClipRect(self.dc, clip.left, clip.top, clip.right, clip.bottom);
                    self.text(
                        msg,
                        self.rect(18, top - offset, 322, measure + 10),
                        size,
                        false,
                        if error { 0x90420E } else { INK },
                        WRAP,
                    );
                    RestoreDC(self.dc, -1);
                }
                if self.max_scroll > 0 {
                    let thumb = (visible * visible / measure).max(12);
                    let y = offset * (visible - thumb) / self.max_scroll;
                    self.shape(self.rect(346, top, 3, visible), 0xEEF4F3, 0);
                    self.shape(self.rect(346, top + y, 3, thumb), 0x79B8AA, 0);
                }
                match view.page {
                    _ if matches!(view.correction, Correction::Failed(_)) => {
                        (Action::Correct, "重试纠正")
                    }
                    Page::Error(_) if has_source => (Action::Translate, "重试"),
                    Page::Error(_) => (Action::Close, "知道了"),
                    _ => (
                        Action::Copy,
                        match view.copied {
                            Some(true) => "已复制",
                            Some(false) => "重试复制",
                            None if correcting => "复制英文",
                            None => "复制译文",
                        },
                    ),
                }
            }
        };
        self.shape(self.rect(18, footer, 332, 1), 0xE3ECEA, 0);
        if matches!(view.page, Page::Help { .. }) {
            self.button(
                self.rect(18, button_y, 90, 32),
                Action::Exit,
                "退出应用",
                hover,
            );
        } else {
            let retranslate = !correcting
                && has_source
                && view.options.available()
                && matches!(view.page, Page::Result(_) | Page::Error(_));
            let width = if correcting && !busy {
                self.button(
                    self.rect(168, button_y, 84, 32),
                    Action::Back,
                    "返回译文",
                    hover,
                );
                140
            } else if retranslate {
                self.button(
                    self.rect(186, button_y, 66, 32),
                    Action::ChooseEffort,
                    "重译",
                    hover,
                );
                160
            } else {
                234
            };
            let caption = if view.effort.is_some() {
                format!("推理强度 · {effort}")
            } else {
                effort
            };
            if show_correct {
                self.text(
                    &format!("{detail}   ·   {caption}"),
                    self.rect(18, footer + 7, 332, 20),
                    12,
                    false,
                    MUTED,
                    LINE,
                );
                let label = if matches!(view.correction, Correction::Cached(_)) {
                    "查看纠正"
                } else {
                    "Correct my English"
                };
                self.button(
                    self.rect(18, button_y, width, 32),
                    Action::Correct,
                    label,
                    hover,
                );
            } else {
                self.text(
                    detail,
                    self.rect(18, footer + 8, width, 20),
                    12,
                    true,
                    INK,
                    LINE,
                );
                self.text(
                    &caption,
                    self.rect(18, footer + 28, width, 20),
                    12,
                    false,
                    MUTED,
                    LINE,
                );
            }
        }
        self.button(self.rect(260, button_y, 90, 32), action, label, hover);
    }

    pub fn hit(&self, pt: POINT) -> Option<Action> {
        self.buttons
            .iter()
            .find(|(r, _)| contains(*r, pt))
            .map(|(_, action)| *action)
    }

    #[cfg(test)]
    pub fn button_center(&self, action: Action) -> POINT {
        let (r, _) = self.buttons.iter().find(|(_, a)| *a == action).unwrap();
        POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        }
    }

    fn compose(icon: HICON, view: &View, hover: Option<Action>, dpi: i32, available: i32) -> Self {
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap =
                CreateCompatibleBitmap(screen, (368 * dpi + 95) / 96, (460 * dpi + 95) / 96);
            ReleaseDC(null_mut(), screen);
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut frame = Self {
                dc,
                bitmap,
                old,
                dpi,
                w: 0,
                h: 0,
                radius: 0,
                buttons: vec![],
                max_scroll: 0,
            };
            frame.draw(view, icon, hover, available);
            frame
        }
    }

    pub fn render(hwnd: HWND, icon: HICON, view: &View, hover: Option<Action>) -> Self {
        let (work, dpi) = display(view.anchor);
        let available = (work.bottom - work.top) * 96 / dpi;
        let frame = Self::compose(icon, view, hover, dpi, available);
        unsafe {
            let (w, h, r) = (
                frame.px(frame.w),
                frame.px(frame.h),
                frame.px(frame.radius * 2),
            );
            let pos = placement(view.anchor, work, w, h, frame.px(12));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, frame.dc as isize);
            let mut bounds = RECT::default();
            GetWindowRect(hwnd, &mut bounds);
            if bounds.right - bounds.left != w || bounds.bottom - bounds.top != h {
                let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
                if SetWindowRgn(hwnd, region, 0) == 0 {
                    DeleteObject(region);
                }
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                pos.x,
                pos.y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(hwnd, null(), 0);
            frame
        }
    }
}

pub fn contains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

pub unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: usize, l: isize) -> isize {
    unsafe {
        match message {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dest = BeginPaint(hwnd, &mut ps);
                let dc = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as HDC;
                if !dc.is_null() {
                    let r = ps.rcPaint;
                    BitBlt(
                        dest,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        dc,
                        r.left,
                        r.top,
                        SRCCOPY,
                    );
                }
                EndPaint(hwnd, &ps);
                0
            }
            WM_CLOSE => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, message, w, l),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correction_only_applies_to_the_original_after_translation() {
        let mut view = View {
            original: "她每天都去上学。".into(),
            page: Page::Result("She goes to school every day.".into()),
            ..Default::default()
        };
        assert!(!view.can_correct());
        view.original = "She go to school every day.".into();
        view.page = Page::Working;
        assert!(!view.can_correct());
        view.page = Page::Result("她每天都去上学。".into());
        assert!(view.can_correct());
        assert_eq!(view.copy_text(), Some("她每天都去上学。"));
        view.correction = Correction::Working;
        assert!(view.busy());
        assert_eq!(view.copy_text(), None);
        view.correction = Correction::Failed("Retry".into());
        assert!(!view.busy());
        assert_eq!(view.copy_text(), None);
        view.correction = Correction::Ready("She goes to school every day.".into());
        assert_eq!(view.copy_text(), Some("She goes to school every day."));
        view.correction = Correction::Cached("She goes to school every day.".into());
        assert_eq!(view.copy_text(), Some("她每天都去上学。"));
        assert_eq!(view.original, "She go to school every day.");
    }

    #[test]
    fn only_a_translation_requires_explicit_dismissal() {
        assert!(Page::Working.requires_close());
        assert!(Page::Result("译文".into()).requires_close());
        assert!(Page::Error("未能翻译".into()).requires_close());
        assert!(!Page::Prompt.requires_close());
        assert!(!Page::Hidden.requires_close());
        assert!(
            !Page::Help {
                automatic: true,
                shortcut: true
            }
            .requires_close()
        );
    }

    #[test]
    #[ignore = "requires Windows GDI"]
    fn native_frames() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let icon = unsafe { LoadIconW(GetModuleHandleW(null()), 1usize as _) };
        assert!(!icon.is_null());
        // Help and loading intentionally have no result body. Never pass an empty Vec to GDI.
        for page in [
            Page::Help {
                automatic: true,
                shortcut: true,
            },
            Page::Working,
            Page::Error("请重新选中文字。".into()),
        ] {
            let frame = Frame::compose(
                icon,
                &View {
                    page,
                    ..Default::default()
                },
                None,
                144,
                900,
            );
            assert!(frame.h > 0 && frame.h <= 460);
        }
        let mut view = View {
            original: "The train arrives at noon.".into(),
            page: Page::Prompt,
            ..Default::default()
        };
        let plain = Frame::compose(icon, &view, None, 96, 900);
        assert_eq!(plain.w, 112);
        assert_eq!(plain.hit(POINT { x: 128, y: 18 }), None);
        view.options = EffortOptions::from_entry(&serde_json::json!({
            "supported_reasoning_levels":[{"effort":"low"}, {"effort":"high"}]
        }));
        for dpi in [96, 120, 144, 192] {
            let working = Frame::compose(
                icon,
                &View {
                    page: Page::Working,
                    original: "Sample".into(),
                    ..Default::default()
                },
                None,
                dpi,
                900,
            );
            assert_eq!(working.buttons.len(), 1);
            assert_eq!(
                working.hit(POINT {
                    x: working.px(305),
                    y: working.px(working.h - 29)
                }),
                Some(Action::Close)
            );
            assert_eq!(
                working.hit(POINT {
                    x: working.px(337),
                    y: working.px(27)
                }),
                None
            );
            let prompt = Frame::compose(icon, &view, None, dpi, 900);
            assert_eq!(prompt.hit(POINT { x: 40, y: 20 }), Some(Action::Translate));
            assert_eq!(
                prompt.hit(POINT {
                    x: prompt.px(111),
                    y: prompt.px(18)
                }),
                Some(Action::Translate)
            );
            assert_eq!(
                prompt.hit(POINT {
                    x: prompt.px(128),
                    y: prompt.px(18)
                }),
                Some(Action::ChooseEffort)
            );
            let panel = Frame::compose(
                icon,
                &View {
                    page: Page::Help {
                        automatic: true,
                        shortcut: true,
                    },
                    ..Default::default()
                },
                Some(Action::Exit),
                dpi,
                900,
            );
            let button = |x, y| {
                panel.hit(POINT {
                    x: panel.px(x),
                    y: panel.px(y),
                })
            };
            assert_eq!(button(63, panel.h - 29), Some(Action::Exit));
            assert_eq!(button(305, panel.h - 29), Some(Action::Close));
            assert_eq!(button(337, 27), Some(Action::Close));
            assert_eq!(button(180, panel.h - 29), None);
        }
        view.page = Page::Result("中午到站。".repeat(400));
        let long = Frame::compose(icon, &view, None, 144, 720);
        assert!(long.max_scroll > 0 && long.h <= 460);
        view.page = Page::Result("火车中午到达。".into());
        let result = Frame::compose(icon, &view, None, 96, 900);
        assert_eq!(result.max_scroll, 0);
        assert_eq!(
            result.hit(POINT {
                x: 220,
                y: result.h - 29
            }),
            Some(Action::ChooseEffort)
        );
        assert!(
            !result
                .buttons
                .iter()
                .any(|(_, action)| *action == Action::Exit)
        );
        assert_eq!(
            result.hit(POINT {
                x: 294,
                y: result.h - 23
            }),
            Some(Action::Copy)
        );
        assert_eq!(result.hit(POINT { x: 336, y: 28 }), Some(Action::Close));
        assert_eq!(
            result.hit(POINT {
                x: 98,
                y: result.h - 29
            }),
            Some(Action::Correct)
        );
        for dpi in [96, 120, 144, 192] {
            for (state, actions) in [
                (Correction::Working, vec![Action::Back]),
                (
                    Correction::Ready("She goes to school. ".repeat(120)),
                    vec![Action::Close, Action::Back, Action::Copy],
                ),
                (
                    Correction::Failed("Error".into()),
                    vec![Action::Close, Action::Back, Action::Correct],
                ),
                (
                    Correction::Cached("She goes to school.".into()),
                    vec![
                        Action::Close,
                        Action::Correct,
                        Action::ChooseEffort,
                        Action::Copy,
                    ],
                ),
            ] {
                view.correction = state;
                let frame = Frame::compose(icon, &view, None, dpi, 600);
                assert!(frame.h <= 460);
                assert_eq!(
                    frame.max_scroll > 0,
                    matches!(view.correction, Correction::Ready(_))
                );
                assert_eq!(frame.buttons.len(), actions.len());
                for action in actions {
                    assert_eq!(frame.hit(frame.button_center(action)), Some(action));
                }
            }
        }
    }

    #[test]
    fn stays_in_work_area() {
        let work = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 900,
        };
        for p in [
            POINT { x: -1919, y: -99 },
            POINT { x: -1, y: 899 },
            POINT { x: -600, y: 300 },
        ] {
            let pos = placement(p, work, 460, 420, 12);
            assert!(contains(work, pos));
            assert!(pos.x + 460 <= work.right && pos.y + 420 <= work.bottom);
        }
    }
}
