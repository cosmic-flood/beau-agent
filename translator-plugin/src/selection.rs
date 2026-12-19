use crate::codex::LIMIT;
use windows::Win32::{
    Foundation::POINT,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Accessibility::*,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT as Pixel},
    UI::WindowsAndMessaging::{GetWindowThreadProcessId, WindowFromPoint},
};

pub fn process(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
    }
    pid
}

#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Protected,
    Empty,
    Text(String),
}

// The COM client and all elements stay on the same background MTA thread.
pub struct Reader(IUIAutomation2);

impl Reader {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let client: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            client.SetConnectionTimeout(450)?;
            client.SetTransactionTimeout(500)?;
            Ok(Self(client))
        }
    }

    pub fn read(&self, foreground: HWND, point: Option<Pixel>) -> Selection {
        unsafe {
            let focused = self.0.GetFocusedElement().ok();
            if focused
                .as_ref()
                .is_some_and(|e| e.CurrentIsPassword().is_ok_and(|b| b.as_bool()))
            {
                return Selection::Protected;
            }
            if let Some(p) = point
                && process(WindowFromPoint(p)) == process(foreground)
                && let Ok(hit) = self.0.ElementFromPoint(POINT { x: p.x, y: p.y })
            {
                let found = self.ancestors(hit);
                if found != Selection::Empty {
                    return found;
                }
            }
            focused
                .map(|e| self.ancestors(e))
                .unwrap_or(Selection::Empty)
        }
    }

    fn ancestors(&self, mut element: IUIAutomationElement) -> Selection {
        // The text node under the pointer and the Document owning the range can differ.
        unsafe {
            let Ok(walker) = self.0.RawViewWalker() else {
                return Selection::Empty;
            };
            for _ in 0..18 {
                if element.CurrentIsPassword().is_ok_and(|b| b.as_bool()) {
                    return Selection::Protected;
                }
                if let Ok(pattern) =
                    element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                    && let Ok(ranges) = pattern.GetSelection()
                {
                    let mut text = String::new();
                    for i in 0..ranges.Length().unwrap_or_default().min(128) {
                        let Ok(range) = ranges.GetElement(i) else {
                            continue;
                        };
                        let remaining = (LIMIT + 1).saturating_sub(text.encode_utf16().count());
                        if remaining == 0 {
                            break;
                        }
                        if let Ok(part) = range.GetText(remaining as i32)
                            && !part.is_empty()
                        {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(&part.to_string());
                        }
                    }
                    if !text.trim().is_empty() {
                        return Selection::Text(text);
                    }
                }
                let Ok(parent) = walker.GetParentElement(&element) else {
                    break;
                };
                element = parent;
            }
        }
        Selection::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ptr::{null, null_mut},
        sync::mpsc,
        thread,
    };
    use windows::Win32::{
        Foundation::HWND as ComWindow,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    };
    use windows_sys::{
        Win32::UI::{Controls::EM_SETSEL, WindowsAndMessaging::*},
        core::w,
    };

    #[test]
    #[ignore = "requires a Windows desktop"]
    fn native_edit_selection() {
        let (sender, receiver) = mpsc::channel();
        let fixture = thread::spawn(move || unsafe {
            let make_edit = |style| {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("EDIT"),
                    w!("Before selected text after"),
                    WS_POPUP | style,
                    -20000,
                    -20000,
                    300,
                    32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            let edit = make_edit(0);
            let password = make_edit(ES_PASSWORD as u32);
            ShowWindow(edit, SW_SHOWNOACTIVATE);
            SendMessageW(edit, EM_SETSEL, 7, 20);
            sender.send((edit as usize, password as usize)).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.message == WM_APP {
                    break;
                }
                DispatchMessageW(&msg);
            }
            DestroyWindow(edit);
            DestroyWindow(password);
        });
        let (edit, password) = receiver.recv().unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            let reader = Reader::new().unwrap();
            let inspect = |handle: usize| {
                reader.ancestors(
                    reader
                        .0
                        .ElementFromHandle(ComWindow(handle as HWND))
                        .unwrap(),
                )
            };
            let selected = inspect(edit);
            SendMessageW(edit as HWND, EM_SETSEL, 7, 7);
            let collapsed = inspect(edit);
            let blocked = inspect(password);
            PostMessageW(edit as HWND, WM_APP, 0, 0);
            drop(reader);
            CoUninitialize();
            fixture.join().unwrap();
            assert_eq!(selected, Selection::Text("selected text".into()));
            assert_eq!(collapsed, Selection::Empty);
            assert_eq!(blocked, Selection::Protected);
        }
    }
}
