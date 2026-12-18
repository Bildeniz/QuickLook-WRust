use super::{shell_art::Bitmap, viewers::MenuAction};
use rusty_quicklook::{
    controller::RequestId,
    sdk::{self, Action},
};
use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{OnceLock, mpsc::Sender};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, CreateFontW, CreateSolidBrush, DC_BRUSH, DEFAULT_CHARSET, DEFAULT_GUI_FONT,
    DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawFocusRect, DrawTextW, FW_NORMAL, FW_SEMIBOLD, FillRect, GetMonitorInfoW, GetStockObject,
    GetSysColor, GetSysColorBrush, HBRUSH, HDC, HFONT, HMONITOR, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, SelectObject, SetBkColor, SetBkMode,
    SetDCBrushColor, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::SystemServices::{
    SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX, SS_OWNERDRAW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_LINEINDEX, EM_SCROLLCARET, EM_SETMARGINS, EM_SETSEL, ODS_FOCUS,
    ODS_HOTLIGHT, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_BUTTON,
};
use windows_sys::Win32::UI::Controls::{EM_GETLINECOUNT, ShowScrollBar};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_TAB};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::w;

#[path = "archive_list.rs"]
mod archive_list;
#[path = "grid.rs"]
mod grid;
#[path = "locale.rs"]
mod locale;
#[path = "password.rs"]
mod password;
#[path = "picture.rs"]
mod picture;
#[path = "text.rs"]
mod text;
pub(crate) use text::simple_markdown;
#[path = "web.rs"]
mod web;
use locale::Labels;
use rusty_quicklook::settings::TextSettings;

const CLASS_NAME: &str = "RustyQuicklook.NativePreview";
const CLASS_NAME_WIDE: *const u16 = w!("RustyQuicklook.NativePreview");
const HEADER_HEIGHT: i32 = 36;
const TOPMOST_WIDTH: i32 = 91;

#[derive(Clone, Copy, PartialEq)]
struct Palette {
    header: u32,
    canvas: u32,
    text: u32,
    rule: u32,
    hover: u32,
    pressed: u32,
    active: u32,
    active_text: u32,
}

const LIGHT: Palette = Palette {
    header: rgb(246, 248, 251),
    canvas: rgb(255, 255, 255),
    text: rgb(34, 43, 57),
    rule: rgb(216, 222, 231),
    hover: rgb(231, 237, 245),
    pressed: rgb(218, 227, 239),
    active: rgb(220, 235, 255),
    active_text: rgb(24, 65, 126),
};

const DARK: Palette = Palette {
    header: rgb(33, 41, 53),
    canvas: rgb(24, 30, 40),
    text: rgb(230, 236, 245),
    rule: rgb(55, 66, 83),
    hover: rgb(48, 60, 77),
    pressed: rgb(60, 74, 95),
    active: rgb(45, 67, 101),
    active_text: rgb(205, 226, 255),
};

const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    red as u32 | (green as u32) << 8 | (blue as u32) << 16
}

const OPEN: usize = 1;
const PIN: usize = 2;
const MORE: usize = 3;
const OPEN_WITH: usize = 4;
const COPY_PATH: usize = 5;
const SHARE: usize = 6;
const RELOAD: usize = 7;
const TOPMOST: usize = 8;
const MAXIMIZE: usize = 9;
const FULLSCREEN: usize = 10;
const CLOSE: usize = 11;
const ART: usize = 12;
const HYDRATE: usize = 13;
const ZOOM_IN: usize = 14;
const ZOOM_OUT: usize = 15;
const FIT: usize = 16;
const INVERT: usize = 17;
const COPY_IMAGE: usize = 18;
const SAVE_IMAGE: usize = 19;
const FIRST_VIEWER_ACTION: usize = 100;
const CHECK_FOCUS: u32 = WM_APP + 21;
const FOCUS_PASSWORD: u32 = WM_APP + 22;

pub type WindowId = u64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewEvent {
    Unlock(RequestId),
    Playback(RequestId, &'static str),
    MediaStatus(RequestId, bool),
    External(RequestId, String),
    WebReady(RequestId),
    TextOptions(RequestId, TextSettings),
    Close(WindowId),
    Pin(WindowId),
    Viewer(RequestId, Action),
    Share(RequestId),
    Hydrate(RequestId),
    Fullscreen(WindowId),
    Closed(WindowId),
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewOptions {
    pub topmost: bool,
    pub focus_on_open: bool,
    pub show_in_taskbar: bool,
    pub close_on_lost_focus: bool,
    pub show_transition: bool,
    pub show_reload: bool,
    pub theme: rusty_quicklook::settings::Theme,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            topmost: true,
            focus_on_open: false,
            show_in_taskbar: false,
            close_on_lost_focus: false,
            show_transition: true,
            show_reload: false,
            theme: rusty_quicklook::settings::Theme::System,
        }
    }
}

pub struct PreviewWindow {
    // The callback borrows this allocation until WM_NCDESTROY. Rc keeps the window
    // owner on the thread that created it and the allocation at a stable address.
    state: Rc<WindowState>,
}

#[derive(Clone, Copy, Default)]
struct Controls {
    open: HWND,
    pin: HWND,
    topmost: HWND,
    more: HWND,
    heading: HWND,
    item_name: HWND,
    art: HWND,
    content: HWND,
}

#[derive(Clone, Copy)]
struct RestoreWindow {
    style: i32,
    placement: WINDOWPLACEMENT,
}

struct WindowState {
    id: WindowId,
    request: Cell<RequestId>,
    actions: RefCell<Vec<MenuAction>>,
    animation: Cell<usize>,
    picture: RefCell<Option<picture::Picture>>,
    online: Cell<bool>,
    thread_id: u32,
    sink: Sender<PreviewEvent>,
    options: Cell<PreviewOptions>,
    labels: &'static Labels,
    hwnd: Cell<HWND>,
    web: RefCell<Option<Rc<web::Session>>>,
    prompt: Cell<Option<[HWND; 3]>>,
    secret: RefCell<Option<super::pdf::Password>>,
    grid: RefCell<Option<grid::Grid>>,
    browser: RefCell<Option<archive_list::Browser>>,
    reader: RefCell<Option<text::Reader>>,
    controls: Cell<Controls>,
    font: Cell<HFONT>,
    heading_font: Cell<HFONT>,
    content_font: Cell<HFONT>,
    name_font: Cell<HFONT>,
    palette: Cell<Option<Palette>>,
    surface: Cell<HBRUSH>,
    content_surface: Cell<HBRUSH>,
    dpi: Cell<u32>,
    topmost: Cell<bool>,
    pinned: Cell<bool>,
    ready: Cell<bool>,
    active: Cell<bool>,
    restore_window: Cell<Option<RestoreWindow>>,
}

impl PreviewWindow {
    pub fn create(
        origin: isize,
        id: WindowId,
        sink: Sender<PreviewEvent>,
        options: PreviewOptions,
    ) -> io::Result<Self> {
        // SAFETY: the process module handle is borrowed for the lifetime of the program.
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        ensure_class(instance)?;

        // SAFETY: Win32 accepts a null or invalid HWND and returns a zero DPI for it.
        let dpi = unsafe { dpi_for_window(origin as HWND) };
        let state = Rc::new(WindowState {
            id,
            request: Cell::new(RequestId {
                window: id,
                generation: 0,
            }),
            actions: RefCell::default(),
            animation: Cell::new(0),
            picture: RefCell::default(),
            online: Cell::new(false),
            // SAFETY: the owner of the preview is the calling thread.
            thread_id: unsafe { GetCurrentThreadId() },
            sink,
            options: Cell::new(options),
            labels: Labels::current(),
            hwnd: Cell::new(null_mut()),
            web: RefCell::new(None),
            prompt: Cell::new(None),
            secret: RefCell::new(None),
            grid: RefCell::new(None),
            browser: RefCell::new(None),
            reader: RefCell::new(None),
            controls: Cell::new(Controls::default()),
            font: Cell::new(null_mut()),
            heading_font: Cell::new(null_mut()),
            content_font: Cell::new(null_mut()),
            name_font: Cell::new(null_mut()),
            palette: Cell::new(None),
            surface: Cell::new(null_mut()),
            content_surface: Cell::new(null_mut()),
            dpi: Cell::new(dpi),
            topmost: Cell::new(options.topmost),
            pinned: Cell::new(false),
            ready: Cell::new(false),
            active: Cell::new(false),
            restore_window: Cell::new(None),
        });

        let taskbar_style = if options.show_in_taskbar {
            WS_EX_APPWINDOW
        } else {
            WS_EX_TOOLWINDOW
        };
        let mut ex_style = WS_EX_CONTROLPARENT | taskbar_style;
        if options.topmost {
            ex_style |= WS_EX_TOPMOST;
        }

        // SAFETY: class, title, and state pointer stay valid through CreateWindowExW.
        // On success the returned owner retains the state until DestroyWindow returns.
        let hwnd = unsafe {
            let (x, y, width, height) = initial_bounds(origin as HWND, dpi);
            CreateWindowExW(
                ex_style,
                CLASS_NAME_WIDE,
                w!("Rusty Quicklook"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                null_mut(),
                null_mut(),
                instance,
                Rc::as_ptr(&state).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }

        let window = Self { state };
        // SAFETY: this thread owns hwnd and all of the child controls created here.
        unsafe {
            window
                .state
                .controls
                .set(create_controls(hwnd, instance, window.state.labels)?);
            windows_sys::Win32::UI::Shell::SetWindowSubclass(
                window.state.controls.get().art,
                Some(picture::mouse),
                1,
                0,
            );
            window.state.dpi.set(dpi_for_window(hwnd));
            apply_theme(hwnd, &window.state);
            let no_transition = i32::from(!options.show_transition);
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const no_transition).cast(),
                size_of::<i32>() as u32,
            );
            update_fonts(&window.state);
            layout(hwnd, &window.state);
        }
        window.state.ready.set(true);
        Ok(window)
    }

    pub fn hwnd(&self) -> isize {
        self.state.hwnd.get() as isize
    }

    pub fn show(&self) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        // SAFETY: the state owns hwnd and these operations stay on the owner thread.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                let show = if self.state.options.get().focus_on_open {
                    SW_SHOWNORMAL
                } else {
                    SW_SHOWNOACTIVATE
                };
                ShowWindow(hwnd, show);
            }
            if self.state.options.get().focus_on_open {
                SetForegroundWindow(hwnd);
                if GetForegroundWindow() == hwnd {
                    SetFocus(self.state.controls.get().content);
                }
            }
        }
    }

    pub fn confirm_link(&self, u: String) {
        web::confirm(self.state.hwnd.get(), u)
    }
    pub fn has_page(&self, n: u32) -> bool {
        self.state.actions.borrow().iter().any(|a|matches!(a.action,Action::Navigate{target:sdk::NavigationTarget::Page{number}} if n==number))
    }
    pub fn set_actions(&self, request: RequestId, actions: Vec<MenuAction>) {
        debug_assert_eq!(self.state.id, request.window);
        self.state.request.set(request);
        self.state.actions.replace(actions);
    }

    pub fn is_online_only(&self) -> bool {
        self.state.online.get()
    }

    pub fn set_picture(
        &self,
        bitmap: Option<Bitmap>,
        online: bool,
        image: Option<super::design::Image>,
    ) {
        self.state.online.set(online);
        let previous = self.state.picture.replace(
            image
                .and_then(picture::Picture::image)
                .or_else(|| bitmap.and_then(picture::Picture::new)),
        );
        picture::schedule(&self.state);
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() && (previous.is_some() || self.state.picture.borrow().is_some()) {
            // SAFETY: both children and their parent are owned by this UI thread.
            unsafe {
                layout(hwnd, &self.state);
                InvalidateRect(hwnd, null(), 1);
            }
        }
    }

    pub fn set_progress(&self, text: &str) {
        let text = wide(text, true);
        if !self.state.hwnd.get().is_null() {
            // SAFETY: the live HWND owns this edit and the buffer is terminated.
            unsafe { SetWindowTextW(self.state.controls.get().content, text.as_ptr()) };
        }
    }

    pub fn go_to_line(&self, number: u32) -> bool {
        let Some(index) = number.checked_sub(1) else {
            return false;
        };
        let content = self.state.controls.get().content;
        // SAFETY: the control is owned by this thread. An invalid line returns -1.
        unsafe {
            let start = SendMessageW(content, EM_LINEINDEX, index as usize, 0);
            if start >= 0 {
                SendMessageW(content, EM_SETSEL, start as usize, start);
                SendMessageW(content, EM_SCROLLCARET, 0, 0);
                return true;
            }
        }
        false
    }

    pub fn set_text(&self, title: &str, body: String, settings: TextSettings) {
        self.set_content(title, "");
        if !text::open(&self.state, title, body, settings, false) {
            self.set_content(title, "Text viewer unavailable.");
        }
    }

    pub fn set_content(&self, title: &str, text: &str) {
        if self.state.web.take().is_some() {
            // SAFETY: restore the fallback before handing the window to another viewer.
            unsafe {
                ShowWindow(self.state.controls.get().content, SW_SHOWNOACTIVATE);
            }
        }
        password::close(&self.state);
        grid::close(&self.state);
        archive_list::close(&self.state);
        text::close(&self.state);
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let controls = self.state.controls.get();
        let has_picture = self.state.picture.borrow().is_some();
        let text = if has_picture {
            text.strip_prefix(title)
                .and_then(|s| s.strip_prefix("\r\n\r\n"))
                .unwrap_or(text)
        } else {
            text
        };
        let title = wide(
            if title.is_empty() {
                self.state.labels.heading
            } else {
                title
            },
            false,
        );
        let heading = if picture::full(&self.state) {
            Some(wide(
                &format!(
                    "{}  ·  {text}",
                    String::from_utf16_lossy(&title[..title.len() - 1])
                ),
                false,
            ))
        } else {
            None
        };
        let text = wide(text, true);
        // SAFETY: the owner has live child handles and each buffer is NUL terminated.
        unsafe {
            SetWindowTextW(hwnd, title.as_ptr());
            SetWindowTextW(
                controls.heading,
                heading.as_ref().unwrap_or(&title).as_ptr(),
            );
            if has_picture {
                SetWindowTextW(controls.item_name, title.as_ptr());
            }
            SetWindowTextW(controls.content, text.as_ptr());
            if has_picture {
                update_information_scroll(&self.state);
            }
        }
    }

    pub fn set_pinned(&self, pinned: bool) {
        self.state.pinned.set(pinned);
        let pin = self.state.controls.get().pin;
        if self.state.hwnd.get().is_null() || pin.is_null() {
            return;
        }
        let label = wide(
            if pinned {
                self.state.labels.unpin
            } else {
                self.state.labels.pin
            },
            false,
        );
        // SAFETY: the control is owned by this live window and label is NUL terminated.
        unsafe {
            SetWindowTextW(pin, label.as_ptr());
            RedrawWindow(pin, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
        }
    }

    pub fn set_topmost(&self, topmost: bool) {
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() {
            self.state.topmost.set(topmost);
            // SAFETY: the preview HWND is live on its owning thread.
            unsafe {
                SetWindowPos(
                    hwnd,
                    if topmost {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                InvalidateRect(self.state.controls.get().topmost, null(), 0);
            }
        }
    }

    pub fn set_live_preferences(
        &self,
        topmost: bool,
        close_on_lost_focus: bool,
        show_reload: bool,
        show_transition: bool,
        theme: rusty_quicklook::settings::Theme,
    ) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let previous = self.state.options.get();
        self.state.options.set(PreviewOptions {
            topmost,
            close_on_lost_focus,
            show_reload,
            show_transition,
            theme,
            ..previous
        });
        if previous.topmost != topmost {
            self.set_topmost(topmost);
        }
        let suppress_transition = i32::from(!show_transition);
        // SAFETY: the HWND belongs to this thread and the value is live over the DWM call.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const suppress_transition).cast(),
                size_of::<i32>() as u32,
            );
            apply_theme(hwnd, &self.state);
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    pub fn toggle_fullscreen(&self) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        // SAFETY: the window is live on the current thread. Placement is initialized
        // to the structure size required by GetWindowPlacement/SetWindowPlacement.
        unsafe {
            if let Some(saved) = self.state.restore_window.take() {
                SetWindowLongW(hwnd, GWL_STYLE, saved.style);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                SetWindowPlacement(hwnd, &saved.placement);
                layout(hwnd, &self.state);
                return;
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let Some(monitor) = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
            else {
                return;
            };
            if GetWindowPlacement(hwnd, &mut placement) == 0 {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            self.state
                .restore_window
                .set(Some(RestoreWindow { style, placement }));
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                (style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE) as i32)) | WS_POPUP as i32,
            );
            position_rect(hwnd, monitor.rcMonitor, SWP_FRAMECHANGED);
            layout(hwnd, &self.state);
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        self.state.web.take();
        let hwnd = self.state.hwnd.get();
        if !hwnd.is_null() {
            // SAFETY: Rc makes this type thread-local. The state outlives the synchronous
            // destruction messages and WM_NCDESTROY clears its stored HWND.
            unsafe { DestroyWindow(hwnd) };
        }
    }
}

fn turn_page(s: &WindowState, back: bool) -> bool {
    let items = s.actions.borrow();
    let mut pdf = false;
    for entry in items.iter() {
        match entry.action {
            Action::Navigate {
                target: sdk::NavigationTarget::Page { .. },
            } if entry
                .label
                .starts_with(if back { "Previous page" } else { "Next page" }) =>
            {
                emit(s, |_| {
                    PreviewEvent::Viewer(s.request.get(), entry.action.clone())
                });
                return true;
            }
            Action::Reopen { ref viewer }
                if viewer == "builtin.pdf" && entry.label.starts_with("Full PDF") =>
            {
                pdf = true
            }
            _ => {}
        }
    }
    pdf
}
/// Handle text shortcuts only inside the focused reader, then standard Tab navigation.
pub fn translate_dialog_message(message: &MSG) -> bool {
    if message.hwnd.is_null() || message.message != WM_KEYDOWN {
        return false;
    }
    // SAFETY: MSG was obtained from the current thread's Win32 queue. The class
    // check confines IsDialogMessageW to windows that use this layout.
    unsafe {
        if message.wParam != VK_TAB as usize {
            return grid::shortcut(message) || text::shortcut(message);
        }
        let root = GetAncestor(message.hwnd, GA_ROOT);
        let mut name = [0u16; 64];
        let len = GetClassNameW(root, name.as_mut_ptr(), name.len() as i32).max(0) as usize;
        name[..len].iter().copied().eq(CLASS_NAME.encode_utf16())
            && IsDialogMessageW(root, message) != 0
    }
}

fn ensure_class(instance: HINSTANCE) -> io::Result<()> {
    static CLASS: OnceLock<Result<(), i32>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            // SAFETY: the module handle, static class name, and callback are valid for
            // the lifetime of the registered class.
            let window_class = unsafe {
                WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    hIcon: super::app_icon(),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    lpszClassName: CLASS_NAME_WIDE,
                    ..Default::default()
                }
            };
            // SAFETY: registration copies the initialized class descriptor.
            if unsafe { RegisterClassW(&window_class) } == 0 {
                Err(io::Error::last_os_error().raw_os_error().unwrap_or(1))
            } else {
                Ok(())
            }
        })
        .map_err(io::Error::from_raw_os_error)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 supplies the message parameters. The installed pointer is
    // borrowed only from this window and is kept alive by the creating owner.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            let state = create.lpCreateParams.cast::<WindowState>();
            if state.is_null() {
                return 0;
            }
            (*state).hwnd.set(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        let Some(state) = state.as_ref() else {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        };

        match message {
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                state.hwnd.set(null_mut());
                for object in [
                    state.font.replace(null_mut()),
                    state.heading_font.replace(null_mut()),
                    state.content_font.replace(null_mut()),
                    state.name_font.replace(null_mut()),
                    state.surface.replace(null_mut()),
                    state.content_surface.replace(null_mut()),
                ] {
                    if !object.is_null() {
                        DeleteObject(object);
                    }
                }
                if state.ready.replace(false) {
                    emit(state, PreviewEvent::Closed);
                }
            }
            WM_CLOSE => {
                emit(state, PreviewEvent::Close);
                return 0;
            }
            WM_SETFOCUS if state.prompt.get().is_some() => {
                if let Some([_, input, _]) = state.prompt.get() {
                    SetFocus(input);
                }
                return 0;
            }
            FOCUS_PASSWORD => {
                // Activation can complete after the prompt has been laid out.
                // Never redirect a queued request to a replacement control.
                if let Some([_, input, button]) = state.prompt.get()
                    && input as usize == wparam
                    && GetForegroundWindow() == hwnd
                    && windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() != button
                {
                    SetFocus(input);
                }
                return 0;
            }
            WM_ACTIVATE => {
                let active = wparam & 0xffff != WA_INACTIVE as usize;
                let was_active = state.active.replace(active);
                if was_active
                    && !active
                    && state.options.get().close_on_lost_focus
                    && !state.pinned.get()
                {
                    PostMessageW(hwnd, CHECK_FOCUS, 0, 0);
                }
            }
            CHECK_FOCUS => {
                if !state.active.get()
                    && state.options.get().close_on_lost_focus
                    && !state.pinned.get()
                    && !contains_owned_window(hwnd, GetForegroundWindow())
                {
                    emit(state, PreviewEvent::Close);
                }
                return 0;
            }
            WM_SIZE => {
                layout(hwnd, state);
                return 0;
            }
            WM_GETMINMAXINFO => {
                let sizes = &mut *(lparam as *mut MINMAXINFO);
                let dpi = state.dpi.get();
                sizes.ptMinTrackSize.x = scaled(360, dpi);
                sizes.ptMinTrackSize.y = scaled(225, dpi);
                return 0;
            }
            WM_DPICHANGED => {
                let dpi = wparam as u32 & 0xffff;
                if dpi != 0 {
                    state.dpi.set(dpi);
                }
                update_fonts(state);
                if state.restore_window.get().is_none() {
                    position_rect(hwnd, *(lparam as *const RECT), 0);
                }
                layout(hwnd, state);
                return 0;
            }
            WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
                apply_theme(hwnd, state);
                RedrawWindow(
                    hwnd,
                    null(),
                    null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                );
            }
            WM_ERASEBKGND => {
                paint_surfaces(hwnd, state, wparam as HDC);
                return 1;
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = wparam as HDC;
                let controls = state.controls.get();
                if lparam as HWND == controls.heading {
                    let text = state
                        .palette
                        .get()
                        .map_or_else(|| GetSysColor(COLOR_WINDOWTEXT), |palette| palette.text);
                    SetBkMode(dc, TRANSPARENT as i32);
                    SetTextColor(dc, text);
                    let brush = state.surface.get();
                    return (if brush.is_null() {
                        GetSysColorBrush(COLOR_WINDOW)
                    } else {
                        brush
                    }) as LRESULT;
                }
                if (lparam as HWND == controls.content
                    || lparam as HWND == controls.item_name
                    || state.prompt.get().is_some_and(|[label, input, _]| {
                        lparam as HWND == label || lparam as HWND == input
                    })
                    || GetDlgCtrlID(lparam as HWND) == 65)
                    && let Some(palette) = state.palette.get()
                {
                    SetBkColor(dc, palette.canvas);
                    SetTextColor(dc, palette.text);
                    let brush = state.content_surface.get();
                    if !brush.is_null() {
                        return brush as LRESULT;
                    }
                }
            }
            WM_NOTIFY if lparam != 0 && wparam == 60 => return grid::notify(state, lparam),
            WM_NOTIFY if lparam != 0 && archive_list::notify(state, lparam) => return 0,
            WM_DRAWITEM if lparam != 0 => {
                let item = &*(lparam as *const DRAWITEMSTRUCT);
                if item.CtlID == ART as u32 {
                    picture::paint(state, item);
                    return 1;
                }
                if item.CtlType == ODT_BUTTON {
                    paint_button(state, item);
                    return 1;
                }
            }
            WM_TIMER => {
                picture::tick(state, wparam);
                return 0;
            }
            WM_MOUSEWHEEL if picture::has_thumbnail(state) => {
                let delta = (wparam >> 16) as i16;
                if delta != 0 && wparam & 8 == 0 && turn_page(state, delta > 0) {
                    return 0;
                }
                if delta != 0 {
                    picture::command(state, if delta > 0 { ZOOM_IN } else { ZOOM_OUT });
                }
                return 0;
            }
            WM_COMMAND if lparam != 0 && wparam >> 16 == BN_CLICKED as usize => {
                let command = wparam & 0xffff;
                if command == password::UNLOCK {
                    password::submit(state);
                    return 0;
                }
                if command == 63 || command == 64 {
                    grid::find(state, command == 63);
                    return 0;
                }
                if command == MORE {
                    let request = state.request.get();
                    let choice = more_menu(hwnd, state);
                    if state.request.get() == request {
                        run_command(hwnd, state, choice);
                    }
                } else {
                    run_command(hwnd, state, command);
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn emit(state: &WindowState, event: impl FnOnce(WindowId) -> PreviewEvent) {
    if state.sink.send(event(state.id)).is_ok() {
        // A synchronous button notification can run inside GetMessageW. Post a
        // queued message so the loop wakes even when no other input arrives.
        unsafe { PostThreadMessageW(state.thread_id, super::WAKE, 0, 0) };
    }
}

unsafe fn run_command(hwnd: HWND, state: &WindowState, command: usize) {
    let request = state.request.get();
    let dispatch = |action| emit(state, |_| PreviewEvent::Viewer(request, action));
    match command {
        OPEN => dispatch(Action::Open),
        PIN => emit(state, PreviewEvent::Pin),
        OPEN_WITH => dispatch(Action::OpenWith),
        COPY_PATH => dispatch(Action::CopyPath),
        SHARE => emit(state, |_| PreviewEvent::Share(request)),
        RELOAD => dispatch(Action::Reload),
        HYDRATE if state.online.get() => emit(state, |_| PreviewEvent::Hydrate(request)),
        ZOOM_IN..=21 => picture::command(state, command),
        30..=41 => text::command(state, command),
        archive_list::UP..=archive_list::ENTER => archive_list::command(state, command),
        FIRST_VIEWER_ACTION.. => {
            if let Some(entry) = state.actions.borrow().get(command - FIRST_VIEWER_ACTION) {
                dispatch(entry.action.clone());
            }
        }
        FULLSCREEN => emit(state, PreviewEvent::Fullscreen),
        CLOSE => emit(state, PreviewEvent::Close),
        TOPMOST => {
            let topmost = !state.topmost.get();
            let order = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            // SAFETY: hwnd is the live callback window. Only its Z order changes.
            if unsafe {
                SetWindowPos(
                    hwnd,
                    order,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            } != 0
            {
                state.topmost.set(topmost);
                unsafe { InvalidateRect(state.controls.get().topmost, null(), 0) };
            }
        }
        MAXIMIZE if state.restore_window.get().is_none() => {
            // SAFETY: this is the live, same-thread callback window.
            unsafe {
                ShowWindow(
                    hwnd,
                    if IsZoomed(hwnd) != 0 {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            }
        }
        _ => {}
    }
}

unsafe fn more_menu(hwnd: HWND, state: &WindowState) -> usize {
    // SAFETY: the menu is local to this call and destroyed after the nested menu
    // loop returns. Win32 copies each NUL-terminated label.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }

        let labels = state.labels;
        let append = |flags, command, text: &str| {
            let label = wide(text, false);
            AppendMenuW(menu, flags | MF_STRING, command, label.as_ptr());
        };
        if state.browser.borrow().is_some() {
            append(0, archive_list::ENTER, "Open selected folder");
            append(0, archive_list::UP, "Up one level");
            append(0, archive_list::ROOT, "Archive root");
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        text::menu(state, &append);
        append(0, OPEN_WITH, labels.open_with);
        append(0, COPY_PATH, labels.copy_path);
        append(0, SHARE, labels.share);
        if state.online.get() {
            append(0, HYDRATE, "Download and preview");
        }
        if picture::has_thumbnail(state) {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            append(0, ZOOM_IN, "Zoom in");
            append(0, ZOOM_OUT, "Zoom out");
            append(0, FIT, "Fit to window");
            let image = state.picture.borrow();
            let p = image.as_ref().unwrap();
            if picture::full(state) {
                append(if p.light { MF_CHECKED } else { 0 }, 21, "White background");
            }
            if p.animated() {
                append(
                    0,
                    20,
                    if p.playing {
                        "Pause animation"
                    } else {
                        "Play animation"
                    },
                );
            } else {
                let inverted = p.inverted;
                append(
                    if inverted { MF_CHECKED } else { 0 },
                    INVERT,
                    "Invert colors",
                );
            }
            append(0, COPY_IMAGE, "Copy image");
            append(0, SAVE_IMAGE, "Save as PNG…");
        }
        let show_reload = state.options.get().show_reload;
        if show_reload {
            append(0, RELOAD, labels.reload);
        }
        let mut first = true;
        for (index, entry) in state.actions.borrow().iter().enumerate() {
            if show_reload && entry.action == Action::Reload {
                continue;
            }
            if first {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                first = false;
            }
            append(0, FIRST_VIEWER_ACTION + index, &entry.label);
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let checked = if state.topmost.get() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        append(checked, TOPMOST, labels.topmost);
        let fullscreen = state.restore_window.get().is_some();
        if !fullscreen {
            let caption = if IsZoomed(hwnd) != 0 {
                labels.restore
            } else {
                labels.maximize
            };
            append(0, MAXIMIZE, caption);
        }
        let caption = if fullscreen {
            labels.exit_fullscreen
        } else {
            labels.fullscreen
        };
        append(0, FULLSCREEN, caption);
        append(0, CLOSE, labels.close);

        let mut bounds = RECT::default();
        GetWindowRect(state.controls.get().more, &mut bounds);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            bounds.right,
            bounds.bottom,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        command as usize
    }
}

unsafe fn create_controls(
    hwnd: HWND,
    instance: HINSTANCE,
    labels: &Labels,
) -> io::Result<Controls> {
    let child = |class, title, extra, id| {
        let title = wide(title, false);
        // SAFETY: caller owns the live parent and uses static Win32 class names.
        // Win32 copies the title and the parent destroys all children on failure.
        let handle = unsafe {
            CreateWindowExW(
                0,
                class,
                title.as_ptr(),
                WS_CHILD | extra,
                0,
                0,
                0,
                0,
                hwnd,
                id as HMENU,
                instance,
                null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    };
    let button = WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32;
    let topmost = child(w!("BUTTON"), labels.topmost, button, TOPMOST)?;
    let pin = child(w!("BUTTON"), labels.pin, button, PIN)?;
    let open = child(w!("BUTTON"), labels.open, button, OPEN)?;
    let more = child(w!("BUTTON"), labels.more, button, MORE)?;
    let heading = child(
        w!("STATIC"),
        labels.heading,
        WS_VISIBLE | SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX,
        0,
    )?;
    let item_name = child(
        w!("STATIC"),
        "",
        SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX,
        0,
    )?;
    // The static label immediately precedes the edit in Win32 control order.
    // The native accessibility provider uses its text for the read-only edit's name.
    child(w!("STATIC"), labels.content, SS_NOPREFIX, usize::MAX)?;
    Ok(Controls {
        open,
        pin,
        topmost,
        more,
        heading,
        item_name,
        art: child(
            w!("STATIC"),
            "Preview artwork",
            SS_OWNERDRAW | WS_CLIPSIBLINGS,
            ART,
        )?,
        content: child(
            w!("EDIT"),
            "",
            WS_VISIBLE
                | WS_TABSTOP
                | WS_VSCROLL
                | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
            0,
        )?,
    })
}

unsafe fn layout(hwnd: HWND, state: &WindowState) {
    let controls = state.controls.get();
    if controls.content.is_null() {
        return;
    }
    let px = |value| scaled(value, state.dpi.get());
    let mut bounds = RECT::default();
    // SAFETY: hwnd is the live parent and bounds is writable for GetClientRect.
    if unsafe { GetClientRect(hwnd, &mut bounds) } == 0 {
        return;
    }
    let margin = px(9);
    let button_height = px(28);
    let button_top = px(3);
    let gap = px(3);
    let [open_width, pin_width, more_width] = state.labels.button_widths.map(px);
    let topmost_width = px(TOPMOST_WIDTH);
    let right = (bounds.right - margin).max(margin);
    let open_left = (right - open_width - more_width - gap).max(margin);
    let has_title = state.restore_window.get().is_some();
    let show_topmost = open_left - (margin + topmost_width + pin_width + gap) >= px(68);
    let pin_left = margin + if show_topmost { topmost_width + gap } else { 0 };
    let title_left = pin_left + pin_width + px(12);
    let body_top = px(HEADER_HEIGHT + 10);
    let body_width = (bounds.right - 2 * margin).max(0);
    let body_height = (bounds.bottom - body_top - margin).max(0);

    // SAFETY: all controls are direct children of the layout window.
    unsafe {
        position_child(
            controls.topmost,
            margin,
            button_top,
            topmost_width,
            button_height,
            show_topmost,
        );
        MoveWindow(
            controls.pin,
            pin_left,
            button_top,
            pin_width,
            button_height,
            1,
        );
        MoveWindow(
            controls.open,
            open_left,
            button_top,
            open_width,
            button_height,
            1,
        );
        MoveWindow(
            controls.more,
            open_left + open_width + gap,
            button_top,
            more_width,
            button_height,
            1,
        );
        position_child(
            controls.heading,
            title_left,
            button_top,
            (open_left - title_left - px(10)).max(0),
            button_height,
            has_title,
        );
        let (art, mut text) = picture::bounds(state, margin, body_top, body_width, body_height);
        position_child(
            controls.art,
            art.left,
            art.top,
            art.right - art.left,
            art.bottom - art.top,
            art.right > art.left,
        );
        let has_art = art.right > art.left;
        let heading_height = px(32).min((text.bottom - text.top).max(0));
        position_child(
            controls.item_name,
            text.left + px(5),
            text.top,
            (text.right - text.left - px(10)).max(0),
            heading_height,
            has_art && !picture::full(state),
        );
        if has_art {
            text.top = (text.top + heading_height + px(8)).min(text.bottom);
        }
        MoveWindow(
            controls.content,
            text.left,
            text.top,
            text.right - text.left,
            text.bottom - text.top,
            1,
        );
        web::position(state, text);
        password::position(state, text);
        grid::position(state, text);
        archive_list::position(state, text);
        text::position(state, text);
        update_information_scroll(state);
        if has_art {
            // Both the scale and the center depend on the whole client area.
            // Repaint after all siblings have moved, including the pixels Windows
            // preserved from the previous size. The owner draw fills its own background.
            InvalidateRect(controls.art, null(), 0);
        }
    }
}

unsafe fn update_information_scroll(state: &WindowState) {
    let edit = state.controls.get().content;
    let mut rect = RECT::default();
    // SAFETY: the native edit belongs to this preview. Re-evaluate wrapping
    // after a resize so a short summary does not show a disabled scroll bar.
    unsafe {
        let show = state.picture.borrow().is_none()
            || GetClientRect(edit, &mut rect) == 0
            || SendMessageW(edit, EM_GETLINECOUNT, 0, 0) as i32 * scaled(21, state.dpi.get())
                > rect.bottom;
        if (GetWindowLongW(edit, GWL_STYLE) as u32 & WS_VSCROLL != 0) != show {
            ShowScrollBar(edit, SB_VERT, i32::from(show));
        }
    }
}

unsafe fn position_child(child: HWND, x: i32, y: i32, width: i32, height: i32, visible: bool) {
    let visibility = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    // SAFETY: caller owns the child control.
    unsafe {
        SetWindowPos(
            child,
            null_mut(),
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | visibility,
        );
    }
}

unsafe fn update_fonts(state: &WindowState) {
    let controls = state.controls.get();
    if controls.content.is_null() {
        return;
    }
    let dpi = state.dpi.get();
    // SAFETY: font handles are selected into live child controls before the old
    // font is destroyed. A stock fallback font is never stored for deletion.
    unsafe {
        let base = create_font(scaled(13, dpi), FW_NORMAL);
        let heading = create_font(scaled(14, dpi), FW_SEMIBOLD);
        let content = create_font(scaled(15, dpi), FW_NORMAL);
        let name = create_font(scaled(21, dpi), FW_SEMIBOLD);
        let stock = GetStockObject(DEFAULT_GUI_FONT);
        for (control, font) in [
            (controls.topmost, base),
            (controls.open, base),
            (controls.pin, base),
            (controls.more, base),
            (controls.heading, heading),
            (controls.item_name, name),
            (controls.content, content),
        ] {
            SendMessageW(
                control,
                WM_SETFONT,
                if font.is_null() { stock } else { font } as usize,
                1,
            );
        }
        let inset = scaled(5, dpi) as isize;
        SendMessageW(
            controls.content,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
            inset | (inset << 16),
        );
        for old in [
            state.font.replace(base),
            state.heading_font.replace(heading),
            state.content_font.replace(content),
            state.name_font.replace(name),
        ] {
            if !old.is_null() {
                DeleteObject(old);
            }
        }
    }
}

unsafe fn create_font(height: i32, weight: u32) -> HFONT {
    // SAFETY: the face name is NUL terminated, and other values specify a default
    // font mapping with our requested height and weight.
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            0,
            0,
            w!("Segoe UI"),
        )
    }
}

fn contains_owned_window(owner: HWND, mut candidate: HWND) -> bool {
    while !candidate.is_null() {
        if candidate == owner {
            return true;
        }
        // SAFETY: GetWindow borrows the handle and returns its owner or NULL.
        candidate = unsafe { GetWindow(candidate, GW_OWNER) };
    }
    false
}

unsafe fn paint_surfaces(hwnd: HWND, state: &WindowState, dc: HDC) {
    let mut bounds = RECT::default();
    // SAFETY: the HWND and DC come from the current paint message on their owner.
    unsafe {
        GetClientRect(hwnd, &mut bounds);
        let stock = GetSysColorBrush(COLOR_WINDOW);
        let fill = |rect: &RECT, brush: HBRUSH| {
            FillRect(dc, rect, if brush.is_null() { stock } else { brush });
        };
        let split = bounds.bottom.min(scaled(HEADER_HEIGHT, state.dpi.get()));
        fill(
            &RECT {
                bottom: split,
                ..bounds
            },
            state.surface.get(),
        );
        fill(
            &RECT {
                top: split,
                ..bounds
            },
            state.content_surface.get(),
        );
        if let Some(palette) = state.palette.get()
            && split > 0
        {
            let divider = RECT {
                top: split - 1,
                bottom: split,
                ..bounds
            };
            let previous = SetDCBrushColor(dc, palette.rule);
            FillRect(dc, &divider, GetStockObject(DC_BRUSH));
            SetDCBrushColor(dc, previous);
        }
    }
}

unsafe fn paint_button(state: &WindowState, item: &DRAWITEMSTRUCT) {
    let selected = item.itemState & ODS_SELECTED != 0;
    let active = match item.CtlID as usize {
        PIN => state.pinned.get(),
        TOPMOST => state.topmost.get(),
        _ => false,
    };
    let hot = item.itemState & ODS_HOTLIGHT != 0;
    // SAFETY: the control and drawing context are borrowed for WM_DRAWITEM.
    unsafe {
        let dc = item.hDC;
        let (background, foreground) = match state.palette.get() {
            Some(palette) if selected => (palette.pressed, palette.text),
            Some(palette) if active => (palette.active, palette.active_text),
            Some(palette) if hot => (palette.hover, palette.text),
            Some(palette) => (palette.header, palette.text),
            None if active || selected => (
                GetSysColor(COLOR_HIGHLIGHT),
                GetSysColor(COLOR_HIGHLIGHTTEXT),
            ),
            None => (GetSysColor(COLOR_BTNFACE), GetSysColor(COLOR_BTNTEXT)),
        };
        let old_brush = SetDCBrushColor(dc, background);
        FillRect(dc, &item.rcItem, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, old_brush);

        let font = state.font.get();
        let font = if font.is_null() {
            GetStockObject(DEFAULT_GUI_FONT)
        } else {
            font
        };
        let old_font = SelectObject(dc, font);
        let old_text = SetTextColor(dc, foreground);
        let old_mode = SetBkMode(dc, TRANSPARENT as i32);
        let mut label = [0u16; 48];
        let len = GetWindowTextW(item.hwndItem, label.as_mut_ptr(), label.len() as i32);
        let mut text_bounds = item.rcItem;
        DrawTextW(
            dc,
            label.as_mut_ptr(),
            len,
            &mut text_bounds,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SetBkMode(dc, old_mode);
        SetTextColor(dc, old_text);
        if !old_font.is_null() {
            SelectObject(dc, old_font);
        }
        if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
            DrawFocusRect(dc, &item.rcItem);
        }
    }
}

unsafe fn apply_theme(hwnd: HWND, state: &WindowState) {
    // SAFETY: Win32 queries use writable, correctly sized buffers, and this
    // function runs on the same thread that paints and releases these brushes.
    unsafe {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: 0,
            lpszDefaultScheme: null_mut(),
        };
        let high_contrast = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
        let mut apps_use_light_theme: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        let system_dark = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut apps_use_light_theme).cast(),
            &mut size,
        ) == 0
            && apps_use_light_theme == 0;
        use rusty_quicklook::settings::Theme;
        let themed_dark = !high_contrast
            && match state.options.get().theme {
                Theme::System => system_dark,
                Theme::Light => false,
                Theme::Dark => true,
            };

        let palette = (!high_contrast).then_some(if themed_dark { DARK } else { LIGHT });
        if state.palette.replace(palette) != palette {
            let new_surface =
                palette.map_or(null_mut(), |palette| CreateSolidBrush(palette.header));
            let new_content =
                palette.map_or(null_mut(), |palette| CreateSolidBrush(palette.canvas));
            for old in [
                state.surface.replace(new_surface),
                state.content_surface.replace(new_content),
            ] {
                if !old.is_null() {
                    DeleteObject(old);
                }
            }
        }
        text::refresh(state);
        if state.browser.borrow().is_some() {
            layout(hwnd, state);
        }
        let dark = i32::from(themed_dark);
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        );
        for (attribute, color) in [
            (DWMWA_CAPTION_COLOR, palette.map(|palette| palette.header)),
            (DWMWA_TEXT_COLOR, palette.map(|palette| palette.text)),
        ] {
            let color = color.unwrap_or(DWMWA_COLOR_DEFAULT);
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&raw const color).cast(),
                size_of::<u32>() as u32,
            );
        }
        InvalidateRect(hwnd, null(), 1);
    }
}

unsafe fn initial_bounds(origin: HWND, dpi: u32) -> (i32, i32, i32, i32) {
    let mut cursor = POINT::default();
    // SAFETY: cursor is writable and the monitor functions accept these coordinates
    // or a window handle. In the absence of a monitor, let the OS pick a position.
    let monitor = unsafe {
        if origin.is_null() {
            GetCursorPos(&mut cursor);
            MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(origin, MONITOR_DEFAULTTONEAREST)
        }
    };
    let width = scaled(710, dpi);
    let height = scaled(470, dpi);
    // SAFETY: monitor is obtained immediately above and the helper handles errors.
    let Some(info) = (unsafe { monitor_info(monitor) }) else {
        return (CW_USEDEFAULT, CW_USEDEFAULT, width, height);
    };
    let bounds = info.rcWork;
    let area_width = bounds.right - bounds.left;
    let area_height = bounds.bottom - bounds.top;
    let width = (area_width * 74 / 100)
        .clamp(width, scaled(1440, dpi))
        .min(area_width);
    let height = (area_height * 86 / 100)
        .clamp(height, scaled(1180, dpi))
        .min(area_height);
    (
        bounds.left + (area_width - width) / 2,
        bounds.top + (area_height - height) / 2,
        width,
        height,
    )
}

unsafe fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info has the required size and writable storage for monitor bounds.
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info)
}

unsafe fn position_rect(hwnd: HWND, rect: RECT, flags: SET_WINDOW_POS_FLAGS) {
    // SAFETY: caller owns the live window and supplies a screen-space rectangle.
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE | flags,
        );
    }
}

unsafe fn dpi_for_window(hwnd: HWND) -> u32 {
    // SAFETY: the API takes a handle value, returning zero when invalid. The
    // system DPI remains a valid fallback while the window is being created.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            GetDpiForSystem().max(96)
        } else {
            dpi
        }
    }
}

fn scaled(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi) + 48) / 96) as i32
}

fn wide(text: &str, multiline: bool) -> Vec<u16> {
    let mut result = Vec::with_capacity(text.len() + 1);
    let mut previous_cr = false;
    for unit in text.encode_utf16() {
        match unit {
            0 => result.push(u16::from(b' ')),
            13 if multiline => result.extend([13, 10]),
            10 if multiline && !previous_cr => result.extend([13, 10]),
            10 if multiline => {}
            _ => result.push(unit),
        }
        previous_cr = unit == 13;
    }
    result.push(0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn commands_follow_their_originating_window_and_generation() {
        let (sink, events) = channel();
        let first = PreviewWindow::create(0, 1, sink.clone(), PreviewOptions::default()).unwrap();
        let second = PreviewWindow::create(0, 2, sink, PreviewOptions::default()).unwrap();
        let pinned = RequestId {
            window: 1,
            generation: 3,
        };
        let active = RequestId {
            window: 2,
            generation: 1,
        };
        let action = Action::Reopen {
            viewer: "builtin.info".into(),
        };
        first.set_actions(
            pinned,
            vec![MenuAction {
                label: "Reopen as File information".into(),
                action: action.clone(),
            }],
        );
        first.set_pinned(true);
        second.set_actions(active, vec![]);
        // SAFETY: both live windows were created on the test thread.
        unsafe {
            run_command(first.state.hwnd.get(), &first.state, FIRST_VIEWER_ACTION);
            run_command(second.state.hwnd.get(), &second.state, COPY_PATH);
            run_command(first.state.hwnd.get(), &first.state, OPEN_WITH);
        }
        first.set_actions(
            RequestId {
                generation: 4,
                ..pinned
            },
            vec![],
        );
        assert_eq!(events.try_recv(), Ok(PreviewEvent::Viewer(pinned, action)));
        assert_eq!(
            events.try_recv(),
            Ok(PreviewEvent::Viewer(active, Action::CopyPath))
        );
        assert_eq!(
            events.try_recv(),
            Ok(PreviewEvent::Viewer(pinned, Action::OpenWith))
        );
        // SAFETY: a stale menu index no longer has a corresponding action.
        unsafe { run_command(first.state.hwnd.get(), &first.state, FIRST_VIEWER_ACTION) };
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn content_edit_accepts_the_full_bounded_preview() {
        let (sink, _events) = channel();
        let window = PreviewWindow::create(0, 1, sink, PreviewOptions::default()).unwrap();
        let text = "The quick brown fox jumps over the lazy dog 0123456789.\r\n".repeat(4_500);
        window.set_content("big.txt", &text);
        // SAFETY: the test owns the live window and its content control.
        let length = unsafe { GetWindowTextLengthW(window.state.controls.get().content) };
        assert_eq!(length as usize, text.len());
    }

    #[test]
    fn native_pin_button_wakes_the_owner_and_shows_the_current_action() {
        let (sink, events) = channel();
        let window = PreviewWindow::create(0, 1, sink, PreviewOptions::default()).unwrap();
        // SAFETY: the test owns the live window and button on its current thread.
        unsafe {
            let button = GetDlgItem(window.hwnd() as HWND, PIN as i32);
            assert!(!button.is_null());
            let read_caption = || {
                let mut text = [0; 16];
                let len = GetWindowTextW(button, text.as_mut_ptr(), text.len() as i32);
                String::from_utf16(&text[..len as usize]).unwrap()
            };
            assert_eq!(read_caption(), "Pin");
            for (pinned, caption) in [(true, "Unpin"), (false, "Pin")] {
                SendMessageW(button, BM_CLICK, 0, 0);
                assert_eq!(events.try_recv(), Ok(PreviewEvent::Pin(1)));
                let mut message = MSG::default();
                assert_ne!(
                    PeekMessageW(
                        &mut message,
                        null_mut(),
                        super::super::WAKE,
                        super::super::WAKE,
                        PM_REMOVE
                    ),
                    0,
                );
                window.set_pinned(pinned);
                assert_eq!(read_caption(), caption);
            }
        }
    }
}
