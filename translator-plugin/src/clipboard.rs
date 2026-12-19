use crate::{codex::LIMIT, selection::process};
use std::{
    ptr, slice,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HWND},
        System::{DataExchange::*, Memory::*},
        UI::{
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{GetClassNameW, GetForegroundWindow},
        },
    },
    core::w,
};

const UNICODE: u32 = 13;
const DIB: u32 = 8;
const DIBV5: u32 = 17;
const FILES: u32 = 15;
type Snapshot = Vec<(u32, Vec<u8>)>;

// Keep the clipboard open for the entire read/restore transaction, never across a sleep.
struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

impl Clipboard {
    fn open(window: HWND) -> Result<Self, String> {
        if unsafe { OpenClipboard(window) } == 0 {
            return Err("剪贴板正忙，请稍后重试。".into());
        }
        Ok(Self)
    }

    fn bytes(&self, format: u32, limit: usize) -> Option<Vec<u8>> {
        unsafe {
            let memory = GetClipboardData(format);
            if memory.is_null() {
                return None;
            }
            let len = GlobalSize(memory);
            if len == 0 || (format != UNICODE && len > limit) {
                return None;
            }
            let raw = GlobalLock(memory).cast::<u8>();
            if raw.is_null() {
                return None;
            }
            let data = slice::from_raw_parts(raw, len.min(limit)).to_vec();
            GlobalUnlock(memory);
            Some(data)
        }
    }

    fn snapshot(&self) -> Result<Snapshot, String> {
        let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let formats = unsafe {
            [
                UNICODE,
                FILES,
                DIB,
                DIBV5,
                png,
                RegisterClipboardFormatW(w!("HTML Format")),
                RegisterClipboardFormatW(w!("Rich Text Format")),
                RegisterClipboardFormatW(w!("Preferred DropEffect")),
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
            ]
        };
        let mut saved = Vec::new();
        let mut budget = 32 * 1024 * 1024;
        for format in formats {
            if format == 0 || unsafe { IsClipboardFormatAvailable(format) } == 0 {
                continue;
            }
            if let Some(data) = self.bytes(format, budget) {
                if format == UNICODE && data.len() == budget {
                    break;
                }
                budget -= data.len();
                saved.push((format, data));
            }
        }
        if unsafe { CountClipboardFormats() } > 0
            && !saved
                .iter()
                .any(|(f, _)| [UNICODE, DIB, DIBV5, FILES, png].contains(f))
        {
            return Err("剪贴板内容太大或格式特殊，无法备份，已跳过模拟复制。".into());
        }
        Ok(saved)
    }

    fn replace(&self, saved: &Snapshot) -> Result<(), String> {
        unsafe {
            if EmptyClipboard() == 0 {
                return Err("无法写入剪贴板。".into());
            }
            let mut failed = false;
            for (format, bytes) in saved {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if !memory.is_null() {
                    let raw = GlobalLock(memory).cast::<u8>();
                    if !raw.is_null() {
                        ptr::copy_nonoverlapping(bytes.as_ptr(), raw, bytes.len());
                        GlobalUnlock(memory);
                        if !SetClipboardData(*format, memory).is_null() {
                            continue;
                        } // Windows owns it.
                    }
                    GlobalFree(memory);
                }
                failed = true;
            }
            if failed {
                return Err("剪贴板未能完全写入，请检查剪贴板内容。".into());
            }
        }
        Ok(())
    }
}

pub fn copy_translation(window: HWND, text: &str) -> Result<(), String> {
    let bytes = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    Clipboard::open(window)?.replace(&vec![(UNICODE, bytes)])
}

fn modifiers_down() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.into()) < 0 })
}

fn send_copy() -> bool {
    let key = |vk, up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                ..Default::default()
            },
        },
    };
    let keys = [
        key(VK_CONTROL, false),
        key(VK_C, false),
        key(VK_C, true),
        key(VK_CONTROL, true),
    ];
    unsafe { SendInput(4, keys.as_ptr(), size_of::<INPUT>() as i32) == 4 }
}

fn decode(data: &[u8]) -> String {
    let words: Vec<_> = data
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .take_while(|&v| v != 0)
        .collect();
    String::from_utf16_lossy(&words)
}

// Invoked only for an explicit hotkey when no UI Automation selection was available.
pub fn fallback(window: HWND, target: HWND, cancelled: &AtomicBool) -> Result<String, String> {
    let pid = process(target);
    let mut class = [0; 128];
    let len = unsafe { GetClassNameW(target, class.as_mut_ptr(), class.len() as i32) };
    if matches!(
        String::from_utf16_lossy(&class[..len as usize]).as_str(),
        "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS"
    ) {
        return Err("未读到终端选区。为避免中断命令，已跳过模拟复制。".into());
    }
    for _ in 0..80 {
        if !modifiers_down() || cancelled.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let valid = || {
        !cancelled.load(Ordering::Acquire)
            && !modifiers_down()
            && pid != 0
            && target == unsafe { GetForegroundWindow() }
    };
    if !valid() {
        return Err("请松开快捷键并保持原窗口在前台。".into());
    }
    let (old, before) = {
        let guard = Clipboard::open(window)?;
        (guard.snapshot()?, unsafe { GetClipboardSequenceNumber() })
    };
    if !valid() || before != unsafe { GetClipboardSequenceNumber() } || !send_copy() {
        return Err("无法模拟复制，请确认当前应用允许 Ctrl + C。".into());
    }

    read_new_and_restore(window, pid, before, &old)
}

trait Transfer {
    fn sequence(&self) -> u32;
    fn owner(&self) -> u32;
    fn text(&self) -> String;
    fn restore(&mut self, old: &Snapshot) -> Result<(), String>;
}

impl Transfer for Clipboard {
    fn sequence(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }
    fn owner(&self) -> u32 {
        process(unsafe { GetClipboardOwner() })
    }
    fn text(&self) -> String {
        decode(&self.bytes(UNICODE, (LIMIT + 1) * 2).unwrap_or_default())
    }
    fn restore(&mut self, old: &Snapshot) -> Result<(), String> {
        self.replace(old)
    }
}

fn consume(
    clipboard: &mut impl Transfer,
    pid: u32,
    before: u32,
    old: &Snapshot,
) -> Result<Option<String>, String> {
    let owner = clipboard.owner();
    if owner == 0 || clipboard.sequence() == before {
        return Ok(None);
    }
    if owner != pid {
        return Err("其他程序更新了剪贴板，已保留新内容。请重新划词。".into());
    }
    let text = clipboard.text();
    clipboard.restore(old)?;
    if text.trim().is_empty() {
        return Err("复制的内容中没有文字。".into());
    }
    Ok(Some(text))
}

fn read_new_and_restore(
    window: HWND,
    pid: u32,
    before: u32,
    old: &Snapshot,
) -> Result<String, String> {
    // Even if cancelled, complete restoration when the target owns the new clipboard.
    for _ in 0..50 {
        thread::sleep(Duration::from_millis(20));
        if unsafe { GetClipboardSequenceNumber() } != before
            && let Ok(mut guard) = Clipboard::open(window)
            && let Some(text) = consume(&mut guard, pid, before, old)?
        {
            return Ok(text);
        }
    }
    Err("没有复制到新文字。请先选中文字，并确认当前软件支持 Ctrl + C。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake {
        owner: u32,
        contents: Snapshot,
    }
    impl Transfer for Fake {
        fn owner(&self) -> u32 {
            self.owner
        }
        fn sequence(&self) -> u32 {
            4
        }
        fn text(&self) -> String {
            decode(&self.contents[0].1)
        }
        fn restore(&mut self, old: &Snapshot) -> Result<(), String> {
            self.contents = old.clone();
            Ok(())
        }
    }

    fn sample() -> Fake {
        let bytes = "新文字 🚆\0trailing"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        Fake {
            owner: 20,
            contents: vec![(UNICODE, bytes)],
        }
    }

    #[test]
    fn restores_all_saved_formats_after_new_copy() {
        let mut clipboard = sample();
        let old = vec![(UNICODE, vec![65, 0, 0, 0]), (DIB, vec![1, 2, 3])];
        let result = consume(&mut clipboard, 20, 3, &old).unwrap();
        assert_eq!(result.as_deref(), Some("新文字 🚆"));
        assert_eq!(clipboard.contents, old);
    }

    #[test]
    fn skips_stale_or_unrelated_clipboard_changes() {
        let mut clipboard = sample();
        let old = vec![];
        assert_eq!(consume(&mut clipboard, 20, 4, &old).unwrap(), None);
        assert!(consume(&mut clipboard, 19, 3, &old).is_err());
        assert_eq!(clipboard.contents, sample().contents);
    }
}
