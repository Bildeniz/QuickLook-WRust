use super::{Event, WakeSender};
use quicklook_wrust::input::{Key, KeyEvent};
use std::{
    cell::RefCell,
    io,
    ptr::null_mut,
    sync::mpsc,
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F5, VK_F11, VK_LEFT, VK_LWIN,
            VK_MENU, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_UP,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG,
            PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

const REPLAY_MARKER: usize = 0x516c_5277;
thread_local! { static SINK: RefCell<Option<WakeSender>> = const { RefCell::new(None) }; }

pub struct Hook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Hook {
    pub fn start(sink: WakeSender) -> io::Result<Self> {
        let (initialized, receiver) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("quicklook-keyboard".into())
            .spawn(move || {
                let mut message = MSG::default();
                // SAFETY: create this worker's message queue before exposing its id.
                unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
                SINK.with(|slot| *slot.borrow_mut() = Some(sink));
                // SAFETY: a low-level hook runs on this installing thread.
                let hook =
                    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), null_mut(), 0) };
                if hook.is_null() {
                    let _ = initialized.send(Err(io::Error::last_os_error()));
                    return;
                }
                // SAFETY: GetCurrentThreadId and GetMessage access this live worker's queue.
                let id = unsafe { GetCurrentThreadId() };
                if initialized.send(Ok(id)).is_ok() {
                    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {}
                }
                // SAFETY: the hook is unregistered before destroying its owning queue.
                unsafe { UnhookWindowsHookEx(hook) };
            })?;
        let thread_id = receiver
            .recv()
            .map_err(|_| io::Error::other("keyboard worker stopped"))??;
        Ok(Self {
            thread_id,
            thread: Some(thread),
        })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: the queue was initialized before start returned; WM_QUIT takes no data.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

unsafe extern "system" fn callback(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            message as u32,
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP
        )
    {
        // SAFETY: Windows supplies this structure for HC_ACTION on a low-level keyboard hook.
        let key_data = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        let key = match key_data.vkCode as u16 {
            VK_SPACE => Some(Key::Space),
            VK_RETURN => Some(Key::Enter),
            VK_ESCAPE => Some(Key::Escape),
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => Some(Key::Arrow),
            VK_F5 => Some(Key::Reload),
            VK_F11 => Some(Key::Fullscreen),
            _ => None,
        };
        if let Some(key) = key {
            // SAFETY: these user32 queries borrow the desktop and never install state.
            let (origin, modified) = unsafe {
                (
                    GetForegroundWindow() as isize,
                    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                        .into_iter()
                        .any(|key| GetAsyncKeyState(key.into()) < 0),
                )
            };
            let event = KeyEvent {
                key,
                down: matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN),
                modified,
                own_replay: key_data.dwExtraInfo == REPLAY_MARKER,
                origin,
                tick: key_data.time,
            };
            SINK.with(|slot| {
                if let Some(sink) = slot.borrow().as_ref() {
                    let _ = sink.send(Event::Key(event));
                }
            });
        }
    }
    // SAFETY: pass the original event and arguments straight down the hook chain.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}
