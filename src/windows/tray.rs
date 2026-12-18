use super::{Event, WakeSender, app_icon, wide};
use rusty_quicklook::settings::Settings;
use std::{
    io,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
            RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
        RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification,
        },
    },
    UI::{
        Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
        },
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
            DestroyMenu, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, KillTimer,
            MF_CHECKED, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW,
            RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_NONOTIFY,
            TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_ENDSESSION, WM_LBUTTONUP,
            WM_NCCREATE, WM_NCDESTROY, WM_NULL, WM_POWERBROADCAST, WM_QUERYENDSESSION,
            WM_RBUTTONUP, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_OVERLAPPED,
        },
    },
};

const TRAY_NOTIFY: u32 = WM_APP + 11;
const TIMER_ID: usize = 1;
pub const CHOOSE: usize = 1;
pub const SETTINGS: usize = 2;
pub const STARTUP: usize = 3;
pub const AUTO_RELOAD: usize = 4;
pub const CLOSE_ON_FOCUS: usize = 5;
pub const TOPMOST: usize = 6;
pub const UPDATES: usize = 7;
pub const RESTART: usize = 8;
pub const QUIT: usize = 9;
pub const MUTE_VIDEOS: usize = 11;
pub const RELOAD_SETTINGS: usize = 10;

pub struct Tray {
    hwnd: HWND,
    icon_added: bool,
    timer: bool,
    _context: Box<Context>,
}

struct Context {
    events: WakeSender,
    taskbar_created: u32,
}

impl Tray {
    pub fn create(events: WakeSender) -> io::Result<Self> {
        let class = wide("RustyQuicklook.TrayOwner");
        let title = wide("Rusty Quicklook");
        // SAFETY: all names and registration data are live during the Win32 calls.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(null()) };
        let descriptor = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..WNDCLASSW::default()
        };
        let mut context = Box::new(Context {
            events,
            // SAFETY: the registered event name is UTF-16 and NUL-terminated.
            taskbar_created: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
        });
        let hwnd = unsafe {
            RegisterClassW(&descriptor);
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                (&mut *context as *mut Context).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this window belongs to this interactive application instance.
        unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
        Ok(Self {
            hwnd,
            icon_added: false,
            timer: false,
            _context: context,
        })
    }

    pub fn show_icon(&mut self, visible: bool) {
        if visible == self.icon_added {
            return;
        }
        let mut data = self.notification();
        if visible {
            data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
            data.uCallbackMessage = TRAY_NOTIFY;
            data.hIcon = app_icon();
            for (destination, source) in data.szTip.iter_mut().zip(wide("Rusty Quicklook")) {
                *destination = source;
            }
        }
        // SAFETY: NOTIFYICONDATAW refers to a live tray owner and valid shared icon.
        let succeeded =
            unsafe { Shell_NotifyIconW(if visible { NIM_ADD } else { NIM_DELETE }, &data) != 0 };
        self.icon_added = visible && succeeded;
    }

    pub fn recreate(&mut self, visible: bool) {
        self.icon_added = false;
        self.show_icon(visible);
    }

    pub fn watch_active(&mut self, active: bool) {
        if self.timer == active {
            return;
        }
        // SAFETY: this timer and window are owned by the current UI thread.
        unsafe {
            if active {
                self.timer = SetTimer(self.hwnd, TIMER_ID, 500, None) != 0;
            } else {
                KillTimer(self.hwnd, TIMER_ID);
                self.timer = false;
            }
        }
    }

    pub fn choose(&self) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut buffer = vec![0_u16; 32_768];
        let mut options = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFile: buffer.as_mut_ptr(),
            nMaxFile: buffer.len() as u32,
            Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
            ..OPENFILENAMEW::default()
        };
        // SAFETY: options and its output buffer live through the modal callback.
        if unsafe { GetOpenFileNameW(&mut options) } == 0 {
            return None;
        }
        let length = buffer.iter().position(|&unit| unit == 0)?;
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..length],
        )))
    }

    pub fn menu(&self, settings: &Settings) -> Option<usize> {
        use windows_sys::Win32::UI::WindowsAndMessaging::HMENU;
        fn item(menu: HMENU, id: usize, label: &str, checked: bool) {
            // SAFETY: the menu is live and AppendMenu copies the string.
            unsafe {
                AppendMenuW(
                    menu,
                    MF_STRING | if checked { MF_CHECKED } else { 0 },
                    id,
                    wide(label).as_ptr(),
                );
            }
        }
        // SAFETY: creates an owned menu for this call.
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        item(menu, CHOOSE, "Preview a file…", false);
        item(menu, SETTINGS, "Open settings file", false);
        item(menu, RELOAD_SETTINGS, "Reload settings", false);
        item(menu, STARTUP, "Start at sign-in", startup_enabled());
        item(
            menu,
            AUTO_RELOAD,
            "Reload changed files",
            settings.auto_reload,
        );
        item(
            menu,
            CLOSE_ON_FOCUS,
            "Close when focus leaves",
            settings.close_on_lost_focus,
        );
        item(menu, TOPMOST, "Keep new previews on top", settings.topmost);
        item(
            menu,
            MUTE_VIDEOS,
            "Start videos muted",
            settings.mute_videos,
        );
        item(menu, UPDATES, "About and updates", false);
        // SAFETY: separator parameters have no data.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, null()) };
        item(menu, RESTART, "Restart", false);
        item(menu, QUIT, "Quit", false);
        let mut point = POINT::default();
        // SAFETY: popup owns the menu and the coordinate pointer is valid.
        let command = unsafe {
            GetCursorPos(&mut point);
            SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            command
        };
        (command > 0).then_some(command as usize)
    }

    fn notification(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..NOTIFYICONDATAW::default()
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.watch_active(false);
        self.show_icon(false);
        // SAFETY: the context remains live until DestroyWindow finishes callbacks.
        unsafe {
            WTSUnRegisterSessionNotification(self.hwnd);
            DestroyWindow(self.hwnd);
        };
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: context is borrowed from Tray from non-client creation to destruction.
    unsafe {
        if message == WM_NCCREATE {
            let creation = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, creation.lpCreateParams as isize);
        }
        let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context;
        if let Some(context) = data.as_ref() {
            let event = match message {
                TRAY_NOTIFY if lparam as u32 == WM_RBUTTONUP => Some(Event::TrayMenu),
                TRAY_NOTIFY if lparam as u32 == WM_LBUTTONUP => Some(Event::TrayAction(CHOOSE)),
                WM_TIMER if wparam == TIMER_ID => Some(Event::Tick),
                WM_ENDSESSION if wparam != 0 => Some(Event::Exit),
                WM_QUERYENDSESSION => return 1,
                WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => Some(Event::SessionReset),
                n if n != 0 && n == context.taskbar_created => Some(Event::TaskbarCreated),
                _ => None,
            };
            if let Some(event) = event {
                let _ = context.events.send(event);
                return 0;
            }
        }
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "QuickLook-WRust";

fn open_run(access: u32) -> io::Result<HKEY> {
    let mut key = null_mut();
    // SAFETY: the current-user key is predefined and the output key is initialized on success.
    let code = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(RUN_KEY).as_ptr(),
            0,
            access,
            &mut key,
        )
    };
    if code == 0 {
        Ok(key)
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn startup_enabled() -> bool {
    let Ok(key) = open_run(KEY_QUERY_VALUE) else {
        return false;
    };
    let mut size = 0;
    // SAFETY: size query uses a null buffer and the acquired key is closed below.
    unsafe {
        let result = RegQueryValueExW(
            key,
            wide(RUN_VALUE).as_ptr(),
            null(),
            null_mut(),
            null_mut(),
            &mut size,
        );
        RegCloseKey(key);
        result == 0 && size > 0
    }
}

pub fn toggle_startup() -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let executable = std::env::current_exe()?;
    let enabled = startup_enabled();
    let key = open_run(KEY_SET_VALUE)?;
    let mut quoted: Vec<u16> = "\"".encode_utf16().collect();
    quoted.extend(executable.as_os_str().encode_wide());
    quoted.extend(wide("\""));
    // SAFETY: the value name and path bytes remain alive over the call.
    let code = unsafe {
        let name = wide(RUN_VALUE);
        let code = if enabled {
            RegDeleteValueW(key, name.as_ptr())
        } else {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                quoted.as_ptr().cast(),
                (quoted.len() * 2) as u32,
            )
        };
        RegCloseKey(key);
        code
    };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
