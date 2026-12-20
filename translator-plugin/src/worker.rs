use crate::{
    clipboard,
    selection::{Reader, Selection},
};
use std::{
    os::windows::io::AsRawHandle,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, WAIT_OBJECT_0},
    System::Threading::WaitForSingleObject,
    UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW, WM_APP},
};

pub const READY: u32 = WM_APP + 2;
pub type Cancellation = Arc<AtomicBool>;

pub struct Capture {
    pub owner: usize,
    pub start: Option<POINT>,
    pub stop: Cancellation,
}

pub enum Response {
    Captured(Result<String, String>),
    Translated(Result<String, String>),
    Corrected(Result<String, String>),
}

#[derive(Clone)]
pub struct Sender {
    window: usize,
    channel: mpsc::Sender<(Cancellation, Response)>,
}

impl Sender {
    pub fn send(&self, token: Cancellation, response: Response) {
        if self.channel.send((token, response)).is_ok() {
            unsafe {
                PostMessageW(self.window as HWND, READY, 0, 0);
            }
        }
    }
}

pub struct Worker {
    pub input: mpsc::Sender<Capture>,
    pub output: mpsc::Receiver<(Cancellation, Response)>,
    pub sender: Sender,
    pub thread: thread::JoinHandle<()>,
}

impl Worker {
    pub fn new(window: HWND) -> Self {
        let (input, queue) = mpsc::channel::<Capture>();
        let (channel, output) = mpsc::channel();
        let sender = Sender {
            window: window as usize,
            channel,
        };
        let delivery = sender.clone();
        let thread = thread::spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            let reader = Reader::new().ok();
            for job in queue {
                if job.stop.load(Ordering::Acquire) {
                    continue;
                }
                let foreground = job.owner as HWND;
                if job.start.is_some() {
                    // Let the source process finish the mouse gesture before querying its range.
                    thread::sleep(Duration::from_millis(100));
                }
                let valid = || {
                    !job.stop.load(Ordering::Acquire)
                        && foreground == unsafe { GetForegroundWindow() }
                };
                if !valid() {
                    continue;
                }
                let mut selected = Selection::Empty;
                if let Some(reader) = &reader {
                    selected = reader.read(foreground, job.start);
                    // Chromium can build its accessibility tree lazily on the first query.
                    if selected == Selection::Empty && valid() {
                        thread::sleep(Duration::from_millis(260));
                        if !valid() {
                            continue;
                        }
                        selected = reader.read(foreground, job.start);
                    }
                }
                if !valid() {
                    continue;
                }
                let result = match selected {
                    Selection::Text(text) => Ok(text),
                    Selection::Protected if job.start.is_none() => Err("已跳过密码输入框。".into()),
                    Selection::Empty if job.start.is_none() => {
                        clipboard::fallback(delivery.window as HWND, foreground, &job.stop)
                    }
                    _ => continue,
                };
                if valid() {
                    delivery.send(job.stop, Response::Captured(result));
                }
            }
            drop(reader);
            if com {
                unsafe {
                    CoUninitialize();
                }
            }
        });
        Self {
            input,
            output,
            sender,
            thread,
        }
    }

    pub fn finish(self) {
        drop(self.input);
        // Give the one-second clipboard restore loop time to finish, but don't
        // keep the single-instance lock forever if another app's UIA call hangs.
        if unsafe { WaitForSingleObject(self.thread.as_raw_handle(), 3000) } == WAIT_OBJECT_0 {
            let _ = self.thread.join();
        }
    }
}
