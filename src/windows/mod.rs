mod archive;
mod control;
mod design;
mod document;
mod image_actions;
mod info;
mod keyboard;
mod media;
mod pdf;
mod preview;
mod sandbox;
pub mod selection;
mod share;
mod shell_art;
mod table;
mod tray;
mod viewers;
mod work;

use preview::{PreviewEvent, PreviewOptions, PreviewWindow};
use rusty_quicklook::{
    controller::{Change, Controller, OpenMode, RequestId, WindowId},
    input::{Action, KeyEvent, Keyboard},
    protocol::{Command, Outcome, Request},
    sdk::{Action as ViewerAction, ActionReply, ActionStatus, NavigationTarget},
    settings::{Settings, data_directory},
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};
use viewers::Catalog;
use windows_sys::Win32::{
    Foundation::{HANDLE, HWND},
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        LibraryLoader::GetModuleHandleW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::CF_UNICODETEXT,
        Threading::GetCurrentThreadId,
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog, ShellExecuteW},
        WindowsAndMessaging::{
            DispatchMessageW, GetForegroundWindow, GetMessageW, HICON, IDI_APPLICATION, LoadIconW,
            MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SW_SHOWNORMAL, TranslateMessage, WM_APP,
        },
    },
};
use work::{Content, Stamp, Work, Workers};

const WAKE: u32 = WM_APP + 1;
const WAITING: u8 = 0;
const CLAIMED: u8 = 1;
const CANCELLED: u8 = 2;

enum Event {
    Key(KeyEvent),
    RenderDone(u64, Box<Event>),
    CheckExpired(RequestId),
    Selection(u64, io::Result<Option<PathBuf>>),
    Content(RequestId, Content),
    Progress(RequestId, String),
    FileStamp(RequestId, Option<Stamp>),
    Cancelled(RequestId),
    DirectoryAdmission(u64, bool),
    TrayMenu,
    TrayAction(usize),
    TaskbarCreated,
    Tick,
    SessionReset,
    Exit,
}

#[derive(Clone)]
struct WakeSender {
    thread: u32,
    reliable: mpsc::Sender<Event>,
    input: SyncSender<Event>,
    wake_posted: Arc<AtomicBool>,
    input_overflow: Arc<AtomicBool>,
}

impl WakeSender {
    fn send(&self, event: Event) -> bool {
        if matches!(event, Event::Key(_) | Event::Tick) {
            if self.input.try_send(event).is_err() {
                self.input_overflow.store(true, Ordering::Release);
                self.notify();
                return false;
            }
        } else if self.reliable.send(event).is_err() {
            return false;
        }
        self.notify();
        true
    }

    fn notify(&self) {
        if self.wake_posted.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: the owner initializes the message queue before workers receive this sender.
        if unsafe { PostThreadMessageW(self.thread, WAKE, 0, 0) } == 0 {
            self.wake_posted.store(false, Ordering::Release);
        }
    }
}

struct ControlRequest {
    request: Request,
    reply: SyncSender<Outcome>,
    state: Arc<AtomicU8>,
}

impl ControlRequest {
    fn claim(&self) -> bool {
        self.state
            .compare_exchange(WAITING, CLAIMED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

struct Window {
    prompt_origin: isize,
    ui: PreviewWindow,
    request: RequestId,
    cancel: Arc<AtomicBool>,
    stamp: Option<Stamp>,
    checking: bool,
    started: Instant,
    share: Option<share::ShareRequest>,
}

impl Drop for Window {
    fn drop(&mut self) {
        self.share.take();
        self.cancel.store(true, Ordering::Release);
    }
}

struct SelectionRequest {
    id: u64,
    hwnd: isize,
    origin: selection::ShellOrigin,
    mode: OpenMode,
    flags: Flags,
}

struct DirectoryRequest {
    id: u64,
    path: PathBuf,
    origin: isize,
    shell_origin: Option<selection::ShellOrigin>,
    mode: OpenMode,
    flags: Flags,
}

#[derive(Clone, Copy, Debug, Default)]
struct Flags {
    pdf_page: u32,
    topmost: bool,
    pinned: bool,
    hydrate: bool,
}

struct App {
    controller: Controller,
    tray: tray::Tray,
    workers: Workers,
    catalog: Arc<Catalog>,
    keyboard: Keyboard,
    settings: Settings,
    settings_path: PathBuf,
    windows: BTreeMap<WindowId, Window>,
    previews: mpsc::Sender<PreviewEvent>,
    selection: Option<SelectionRequest>,
    selection_id: u64,
    directory_request: Option<DirectoryRequest>,
    directory_id: u64,
    hold_origin: Option<isize>,
    trace: Option<File>,
    started: Instant,
    exit: bool,
}

pub fn run() -> io::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--internal-pdf-worker"))
    {
        return pdf::serve();
    }

    let started = Instant::now();
    let directory = data_directory()?;
    let mut arguments = std::env::args_os().skip(1).peekable();
    let wait_for_restart = arguments.peek().is_some_and(|arg| arg == "--restart-wait");
    if wait_for_restart {
        arguments.next();
    }
    let request = parse_arguments(arguments)?;
    let explicit_directory = std::env::var_os("QUICKLOOK_WRUST_DATA_DIR").is_some();
    let deadline = Instant::now() + Duration::from_secs(5);
    let instance = loop {
        let instance = control::Instance::get(explicit_directory.then_some(directory.as_path()))?;
        if instance.primary || !wait_for_restart {
            break instance;
        }
        drop(instance);
        if Instant::now() >= deadline {
            return Err(io::Error::other("prior instance did not close for restart"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if !instance.primary {
        if let Some(request) = request {
            return match instance.send(&request)? {
                Outcome::Applied | Outcome::NoChange | Outcome::Accepted => Ok(()),
                Outcome::Rejected => Err(io::Error::other("resident process rejected the command")),
            };
        }
        return Ok(());
    }
    if request
        .as_ref()
        .is_some_and(|request| request.command == Command::Quit)
    {
        return Ok(());
    }
    let _apartment = UiApartment::initialize()?;

    let mut message = MSG::default();
    // SAFETY: process DPI awareness is set before creating HWNDs, and the current thread owns its queue.
    let thread = unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let (reliable, receiver) = mpsc::channel();
    let (input, input_events) = mpsc::sync_channel(128);
    let (pending, control_requests) = mpsc::sync_channel::<ControlRequest>(8);
    let events = WakeSender {
        thread,
        reliable,
        input,
        wake_posted: Arc::new(AtomicBool::new(false)),
        input_overflow: Arc::new(AtomicBool::new(false)),
    };
    let ipc_events = events.clone();
    let listener = instance.listen(move |request| {
        let (reply, result) = mpsc::sync_channel(1);
        let state = Arc::new(AtomicU8::new(WAITING));
        if pending
            .try_send(ControlRequest {
                request,
                reply,
                state: Arc::clone(&state),
            })
            .is_err()
        {
            return Outcome::Rejected;
        }
        ipc_events.notify();
        match result.recv_timeout(Duration::from_millis(1_200)) {
            Ok(outcome) => outcome,
            Err(_)
                if state
                    .compare_exchange(WAITING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok() =>
            {
                Outcome::Rejected
            }
            Err(_) => Outcome::Accepted,
        }
    })?;
    let hook = keyboard::Hook::start(events.clone());
    let mut tray = tray::Tray::create(events.clone())?;
    let settings_path = directory.join("settings.json");
    let (settings, warning) = match Settings::read(&settings_path) {
        Ok(settings) => (settings, None),
        Err(error) => (Settings::default(), Some(error)),
    };
    tray.show_icon(settings.show_tray);
    let (previews, preview_events) = mpsc::channel();
    let mut app = App {
        controller: Controller::default(),
        tray,
        workers: Workers::start(events.clone())?,
        catalog: Arc::new(Catalog::new(&settings, &directory)),
        keyboard: Keyboard::default(),
        settings,
        settings_path,
        windows: BTreeMap::new(),
        previews,
        selection: None,
        selection_id: 0,
        directory_request: None,
        directory_id: 0,
        hold_origin: None,
        trace: trace_file(&directory),
        started,
        exit: false,
    };
    app.log("resident_ready", None, None);
    if warning.is_some() {
        app.log("settings_recovery", None, None);
    }
    if hook.is_err() {
        app.log("global_input_unavailable", None, None);
    }
    if let Some(request) = request {
        app.command(request);
    }
    while !app.exit {
        // SAFETY: this thread owns the window message pump.
        let status = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if status <= 0 {
            break;
        }
        if message.message != WAKE && !preview::translate_dialog_message(&message) {
            // SAFETY: GetMessageW supplied a valid queued message.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        // A modal loop entered by a handler can swallow the thread's WAKE message, so the
        // flag is cleared and the queues are drained again until a pass finds no work.
        loop {
            events.wake_posted.store(false, Ordering::Release);
            let mut worked = false;
            while let Ok(event) = preview_events.try_recv() {
                worked = true;
                app.preview_event(event);
            }
            while let Ok(event) = receiver.try_recv() {
                worked = true;
                app.event(event);
                if app.exit {
                    break;
                }
            }
            while !app.exit {
                let Ok(pending) = control_requests.try_recv() else {
                    break;
                };
                worked = true;
                if pending.claim() {
                    let _ = pending.reply.send(app.command(pending.request));
                }
            }
            if events.input_overflow.swap(false, Ordering::AcqRel) {
                worked = true;
                while input_events.try_recv().is_ok() {}
                app.event(Event::SessionReset);
            }
            while !app.exit {
                let Ok(event) = input_events.try_recv() else {
                    break;
                };
                worked = true;
                app.event(event);
            }
            if !worked || app.exit {
                break;
            }
        }
    }
    app.log("shutdown", None, None);
    drop(hook);
    drop(listener);
    app.windows.clear();
    drop(app);
    drop(instance);
    Ok(())
}

struct UiApartment;

impl UiApartment {
    fn initialize() -> io::Result<Self> {
        // SAFETY: the GUI thread owns the message pump and retains this apartment guard.
        let result = unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        if result < 0 {
            return Err(io::Error::other(format!(
                "UI apartment initialization failed ({result:#x})"
            )));
        }
        Ok(Self)
    }
}

impl Drop for UiApartment {
    fn drop(&mut self) {
        // SAFETY: this balances successful initialization on the UI thread.
        unsafe { CoUninitialize() };
    }
}

impl App {
    fn event(&mut self, event: Event) {
        match event {
            Event::RenderDone(worker, result) => {
                if self.workers.completed(worker) {
                    self.event(*result);
                }
                self.tray
                    .watch_active(!self.windows.is_empty() || self.workers.busy());
            }
            Event::CheckExpired(request) => {
                if let Some(window) = self.windows.get_mut(&request.window)
                    && window.request == request
                {
                    window.checking = false;
                }
            }
            Event::Key(event) => self.key(event),
            Event::Selection(id, result) => self.selected(id, result),
            Event::Progress(request, body) => {
                if self.controller.accepts(request)
                    && !self.controller.is_ready(request.window)
                    && let Some(window) = self.windows.get(&request.window)
                    && !window.cancel.load(Ordering::Acquire)
                {
                    window.ui.set_progress(&body);
                }
            }
            Event::Content(request, mut content) => {
                if self.controller.finish(request)
                    && let Some(window) = self.windows.get_mut(&request.window)
                {
                    window.stamp = content.stamp;
                    if content.body.is_empty() {
                        content.body = "Empty file".into();
                    }
                    window.ui.set_actions(request, content.actions);
                    window
                        .ui
                        .set_picture(content.picture, content.online, content.image);
                    if content.password_prompt {
                        window
                            .ui
                            .prompt(&content.title, &content.body, window.prompt_origin);
                    } else if let Some(page) = content.web {
                        window
                            .ui
                            .set_web(&content.title, *page, self.settings.mute_videos);
                    } else if let Some(table) = content.table {
                        window.ui.set_table(&content.title, *table);
                    } else if let Some(tree) = content.archive {
                        window.ui.set_archive(&content.title, *tree);
                    } else if content.text {
                        window
                            .ui
                            .set_text(&content.title, content.body, self.settings.text);
                    } else {
                        window.ui.set_content(&content.title, &content.body);
                    }
                    let elapsed = window.started.elapsed();
                    self.log("content_committed", Some(request), Some(elapsed));
                }
            }
            Event::FileStamp(request, stamp) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get_mut(&request.window)
                {
                    window.checking = false;
                    if window.stamp != stamp {
                        self.reload(request.window);
                    }
                }
            }
            Event::Cancelled(request) => self.log("worker_released", Some(request), None),
            Event::DirectoryAdmission(id, is_directory) => {
                if self
                    .directory_request
                    .as_ref()
                    .is_some_and(|request| request.id == id)
                    && let Some(request) = self.directory_request.take()
                    && is_directory
                    && request.shell_origin.is_none_or(|origin| {
                        selection::capture_origin(request.origin) == Some(origin)
                    })
                {
                    let change = self.controller.open(request.mode, Some(request.path));
                    self.change(change, request.origin, request.flags);
                }
            }
            Event::TrayMenu => {
                if let Some(command) = self.tray.menu(&self.settings) {
                    self.tray_action(command);
                }
            }
            Event::TrayAction(command) => self.tray_action(command),
            Event::TaskbarCreated => self.tray.recreate(self.settings.show_tray),
            Event::Tick => self.tick(),
            Event::SessionReset => {
                self.selection = None;
                self.directory_request = None;
                self.hold_origin = None;
                self.keyboard.reset();
            }
            Event::Exit => self.exit = true,
        }
    }

    fn command(&mut self, request: Request) -> Outcome {
        let flags = Flags {
            topmost: request.topmost,
            pinned: request.pinned,
            pdf_page: 0,
            hydrate: false,
        };
        if matches!(
            request.command,
            Command::Toggle | Command::Invoke | Command::Switch
        ) {
            let mode = match request.command {
                Command::Toggle => OpenMode::Toggle,
                Command::Invoke => OpenMode::Invoke,
                _ => OpenMode::Switch,
            };
            if request.path.is_empty() {
                return if self.select(foreground(), mode, flags, false) {
                    Outcome::Accepted
                } else {
                    Outcome::NoChange
                };
            }
            let path = PathBuf::from(OsString::from_wide(&request.path));
            let Ok(path) = safe_path(&path) else {
                return Outcome::Rejected;
            };
            self.selection = None;
            return self.open(mode, Some(path), foreground(), None, flags);
        }
        self.selection = None;
        self.directory_request = None;
        let active = self.controller.active();
        match request.command {
            Command::Close => {
                let change = self.controller.close_active();
                self.change(change, 0, Flags::default())
            }
            Command::Reload => active.map_or(Outcome::NoChange, |id| self.reload(id)),
            Command::Fullscreen => {
                if let Some(window) = active.and_then(|id| self.windows.get(&id)) {
                    window.ui.toggle_fullscreen();
                    Outcome::Applied
                } else {
                    Outcome::NoChange
                }
            }
            Command::Open => active.map_or(Outcome::NoChange, |id| self.open_target(id)),
            Command::Forget => {
                if let Some(id) = active {
                    self.pin(id);
                    Outcome::Applied
                } else {
                    Outcome::NoChange
                }
            }
            Command::Quit => {
                self.exit = true;
                Outcome::Applied
            }
            Command::Settings => {
                self.tray_action(tray::SETTINGS);
                Outcome::Applied
            }
            Command::ReloadSettings => self.reload_settings(),
            _ => Outcome::Rejected,
        }
    }

    fn key(&mut self, event: KeyEvent) {
        let Some(action) = self
            .keyboard
            .observe(event, self.settings.close_on_space_hold)
        else {
            return;
        };
        if foreground() != event.origin {
            return;
        }
        self.log("input_received", None, None);
        let local = self
            .windows
            .iter()
            .find_map(|(&id, window)| (window.ui.hwnd() == event.origin).then_some(id));
        let active = self.controller.active();
        match action {
            Action::Toggle
                if local
                    .and_then(|id| self.windows.get(&id))
                    .is_some_and(|w| w.ui.typing()) => {}
            Action::Toggle => {
                self.hold_origin = None;
                if let Some(id) = local.filter(|&id| !self.controller.is_pinned(id)) {
                    self.close(id);
                } else if self.select(event.origin, OpenMode::Toggle, Flags::default(), false) {
                    self.hold_origin = Some(event.origin);
                }
            }
            Action::Switch => {
                if active.is_some() {
                    self.select(event.origin, OpenMode::Switch, Flags::default(), true);
                }
            }
            Action::CloseAfterHold if self.hold_origin == Some(event.origin) => {
                self.hold_origin = None;
                self.selection = None;
                if let Some(id) = active {
                    self.close(id);
                }
            }
            Action::Close | Action::Open | Action::Reload | Action::Fullscreen => {
                let shell = selection::is_shell_context(event.origin);
                if let Some(id) = local.or(if shell { active } else { None }) {
                    match action {
                        Action::Close => {
                            self.selection = None;
                            self.close(id);
                        }
                        Action::Open if local.is_some() => {
                            if !self
                                .windows
                                .get(&id)
                                .is_some_and(|w| w.ui.archive_focused() || w.ui.owns_enter())
                            {
                                self.open_target(id);
                            }
                        }
                        Action::Open => {
                            self.close(id);
                        }
                        Action::Reload => {
                            self.reload(id);
                        }
                        Action::Fullscreen => {
                            if let Some(window) = self.windows.get(&id) {
                                window.ui.toggle_fullscreen();
                            }
                        }
                        _ => {}
                    }
                } else if shell && action == Action::Close {
                    self.selection = None;
                }
            }
            _ => {}
        }
    }

    fn select(&mut self, hwnd: isize, mode: OpenMode, flags: Flags, background: bool) -> bool {
        if background && self.selection.is_some() {
            return false;
        }
        let Some(origin) = selection::capture_origin(hwnd) else {
            if !background && selection::is_native_file_dialog_candidate(hwnd) {
                self.log("native_dialog_selection_unavailable", None, None);
            }
            return false;
        };
        self.selection_id += 1;
        let id = self.selection_id;
        if self.workers.select(id, origin) {
            self.selection = Some(SelectionRequest {
                id,
                hwnd,
                origin,
                mode,
                flags,
            });
            self.log("selection_dispatched", None, None);
            true
        } else {
            false
        }
    }

    fn selected(&mut self, id: u64, result: io::Result<Option<PathBuf>>) {
        if self
            .selection
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.selection.take() else {
            return;
        };
        if selection::capture_origin(pending.hwnd) != Some(pending.origin) {
            return;
        }
        self.log("selection_resolved", None, None);
        if let Ok(path) = result {
            let path = path.and_then(|path| safe_path(&path).ok());
            self.open(
                pending.mode,
                path,
                pending.hwnd,
                Some(pending.origin),
                pending.flags,
            );
        }
    }

    fn open(
        &mut self,
        mode: OpenMode,
        path: Option<PathBuf>,
        origin: isize,
        shell_origin: Option<selection::ShellOrigin>,
        flags: Flags,
    ) -> Outcome {
        if let Some(path) = path
            .as_ref()
            .filter(|path| !is_virtual(path) && !self.settings.allows_file(path))
        {
            if self.directory_request.as_ref().is_some_and(|request| {
                request.path == *path
                    && request.mode == mode
                    && request.shell_origin == shell_origin
            }) {
                return Outcome::Accepted;
            }
            self.directory_id += 1;
            let id = self.directory_id;
            if self.workers.render(Work::CheckDirectory(id, path.clone())) {
                self.tray.watch_active(true);
                self.directory_request = Some(DirectoryRequest {
                    id,
                    path: path.clone(),
                    origin,
                    shell_origin,
                    mode,
                    flags,
                });
                return Outcome::Accepted;
            }
            return Outcome::Rejected;
        }
        self.directory_request = None;
        let change = self.controller.open(mode, path);
        self.change(change, origin, flags)
    }

    fn change(&mut self, change: Change, origin: isize, flags: Flags) -> Outcome {
        self.apply_route(change, origin, flags, None)
    }

    fn apply_route(
        &mut self,
        change: Change,
        origin: isize,
        flags: Flags,
        viewer: Option<String>,
    ) -> Outcome {
        match change {
            Change::None => Outcome::NoChange,
            Change::Close(id) => {
                if let Some(window) = self.windows.remove(&id) {
                    self.log("close_acknowledged", Some(window.request), None);
                    drop(window);
                }
                self.tray
                    .watch_active(!self.windows.is_empty() || self.workers.busy());
                Outcome::Applied
            }
            Change::Load { request, path } => {
                let cancel = Arc::new(AtomicBool::new(false));
                let title = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                let started = Instant::now();
                if let Some(previous) = self.windows.get(&request.window) {
                    previous.cancel.store(true, Ordering::Release);
                }
                // Results stay queued until this UI dispatch completes. Start I/O
                // before HWND creation, styling and first paint.
                let queued = self.workers.render(Work::Load {
                    id: request,
                    path: path.clone(),
                    cancel: Arc::clone(&cancel),
                    viewer,
                    hydrate: flags.hydrate,
                    password: self
                        .windows
                        .get(&request.window)
                        .and_then(|w| w.ui.pdf_password(flags.pdf_page)),
                    pdf_page: flags.pdf_page,
                    catalog: Arc::clone(&self.catalog),
                });
                let activate_table = document::matches(&path, &["csv", "tsv", "psv"])
                    && (origin == 0 || foreground() == origin);
                let prompt_origin = if origin == 0 { foreground() } else { origin };
                let created = if let Some(window) = self.windows.get_mut(&request.window) {
                    window.prompt_origin = prompt_origin;
                    window.share.take();
                    window.cancel = Arc::clone(&cancel);
                    window.request = request;
                    window.started = started;
                    window.checking = false;
                    window.stamp = None;
                    window.ui.set_actions(request, Vec::new());
                    window.ui.set_picture(None, false, None);
                    window.ui.set_content(&title, "Loading…");
                    if flags.topmost {
                        window.ui.set_topmost(true);
                    }
                    false
                } else {
                    let options = PreviewOptions {
                        topmost: flags.topmost || self.settings.topmost,
                        focus_on_open: self.settings.focus_on_open,
                        show_in_taskbar: self.settings.show_in_taskbar,
                        close_on_lost_focus: self.settings.close_on_lost_focus,
                        show_transition: self.settings.show_transition,
                        show_reload: self.settings.show_reload,
                        theme: self.settings.theme,
                    };
                    let Ok(ui) = PreviewWindow::create(
                        origin,
                        request.window,
                        self.previews.clone(),
                        options,
                    ) else {
                        cancel.store(true, Ordering::Release);
                        self.controller.close(request.window);
                        return Outcome::Rejected;
                    };
                    ui.set_actions(request, Vec::new());
                    ui.set_content(&title, "Loading…");
                    self.windows.insert(
                        request.window,
                        Window {
                            prompt_origin,
                            ui,
                            request,
                            cancel: Arc::clone(&cancel),
                            stamp: None,
                            checking: false,
                            started,
                            share: None,
                        },
                    );
                    true
                };
                if flags.pinned && !self.controller.is_pinned(request.window) {
                    self.pin(request.window);
                }
                if created && let Some(window) = self.windows.get(&request.window) {
                    window.ui.show();
                }
                if activate_table
                    && (created || origin != 0)
                    && let Some(window) = self.windows.get(&request.window)
                {
                    window.ui.activate_table();
                }
                self.log("preview_visible", Some(request), Some(started.elapsed()));
                self.tray.watch_active(true);
                if !queued {
                    if let Some(window) = self.windows.get(&request.window) {
                        window.ui.set_content(
                            "Preview unavailable",
                            "The preview queue is busy. Press F5 to try again.",
                        );
                    }
                    return Outcome::Rejected;
                }
                Outcome::Applied
            }
        }
    }

    fn tick(&mut self) {
        self.workers.check_deadlines(Instant::now());
        self.tray
            .watch_active(!self.windows.is_empty() || self.workers.busy());
        if self.controller.active().is_some() {
            self.select(foreground(), OpenMode::Switch, Flags::default(), true);
        }
        if !self.settings.auto_reload {
            return;
        }
        for (&id, window) in &mut self.windows {
            if !window.checking
                && !window.cancel.load(Ordering::Acquire)
                && self.controller.is_ready(id)
                && let Some(path) = self.controller.path(id)
                && !is_virtual(path)
            {
                window.checking = self.workers.render(Work::Check(
                    window.request,
                    path.to_owned(),
                    Arc::clone(&window.cancel),
                ));
            }
        }
    }

    fn preview_event(&mut self, event: PreviewEvent) {
        let result = match event {
            PreviewEvent::Unlock(request) => {
                if self.controller.accepts(request)
                    && self
                        .windows
                        .get(&request.window)
                        .is_some_and(|w| w.ui.prompt_active())
                {
                    let change = self.controller.reload(request.window);
                    self.change(
                        change,
                        0,
                        Flags {
                            pdf_page: 1,
                            ..Default::default()
                        },
                    );
                }
                Ok(())
            }
            PreviewEvent::Playback(request, stage) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get(&request.window)
                {
                    self.log(stage, Some(request), Some(window.started.elapsed()));
                }
                Ok(())
            }
            PreviewEvent::MediaStatus(request, ok) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get(&request.window)
                {
                    self.log(
                        if ok { "media_ready" } else { "media_failed" },
                        Some(request),
                        Some(window.started.elapsed()),
                    );
                }
                Ok(())
            }
            PreviewEvent::WebReady(request) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get(&request.window)
                {
                    self.log(
                        "navigation_completed",
                        Some(request),
                        Some(window.started.elapsed()),
                    );
                }
                Ok(())
            }
            PreviewEvent::External(request, u) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get(&request.window)
                {
                    window.ui.confirm_link(u);
                }
                Ok(())
            }
            PreviewEvent::Close(id) | PreviewEvent::Closed(id) => {
                self.close(id);
                Ok(())
            }
            PreviewEvent::Pin(id) => {
                self.pin(id);
                Ok(())
            }
            PreviewEvent::Hydrate(request) => {
                if self.controller.accepts(request)
                    && let Some(window) = self.windows.get(&request.window)
                    && window.ui.is_online_only()
                {
                    let change = self.controller.reload(request.window);
                    self.change(
                        change,
                        0,
                        Flags {
                            hydrate: true,
                            ..Default::default()
                        },
                    );
                }
                Ok(())
            }
            PreviewEvent::TextOptions(request, options) => {
                if self.controller.accepts(request) {
                    self.settings.text = options;
                    if self.settings.write(&self.settings_path).is_err() {
                        self.log("settings_write_failed", None, None);
                    }
                }
                Ok(())
            }
            PreviewEvent::Viewer(request, action) => {
                let reply = self.viewer_action(request, action);
                let event = match reply.status {
                    ActionStatus::Applied => "viewer_action_applied",
                    ActionStatus::Stale => "viewer_action_stale",
                    ActionStatus::Unavailable => "viewer_action_unavailable",
                };
                self.log(event, Some(reply.request), None);
                Ok(())
            }
            PreviewEvent::Fullscreen(id) => {
                if let Some(window) = self.windows.get(&id) {
                    window.ui.toggle_fullscreen();
                }
                Ok(())
            }
            PreviewEvent::Share(request) => {
                if !self.controller.accepts(request) {
                    return;
                }
                let id = request.window;
                if let (Some(path), Some(window)) =
                    (self.controller.path(id), self.windows.get_mut(&id))
                {
                    window.share.take();
                    share::show(window.ui.hwnd(), path).map(|request| window.share = Some(request))
                } else {
                    Ok(())
                }
            }
        };
        if result.is_err() {
            self.log("system_action_unavailable", None, None);
        }
    }

    fn viewer_action(&mut self, request: RequestId, action: ViewerAction) -> ActionReply {
        let status = if !self.controller.accepts(request) {
            ActionStatus::Stale
        } else if self.perform_action(request.window, &action) {
            ActionStatus::Applied
        } else {
            ActionStatus::Unavailable
        };
        ActionReply {
            request,
            action,
            status,
        }
    }

    fn perform_action(&mut self, id: WindowId, action: &ViewerAction) -> bool {
        match action {
            ViewerAction::Open => self.open_target(id) == Outcome::Applied,
            ViewerAction::OpenWith => self.with_target(id, open_with).is_ok(),
            ViewerAction::CopyPath => self.with_target(id, copy_path).is_ok(),
            ViewerAction::Reload => self.reload(id) == Outcome::Applied,
            ViewerAction::Reopen { viewer } => {
                if self.controller.active() == Some(id) {
                    self.selection = None;
                    self.directory_request = None;
                }
                let change = self.controller.reload(id);
                self.apply_route(change, 0, Flags::default(), Some(viewer.clone()))
                    == Outcome::Applied
            }
            ViewerAction::Navigate {
                target: NavigationTarget::Line { number },
            } => self
                .windows
                .get(&id)
                .is_some_and(|window| window.ui.go_to_line(*number)),
            ViewerAction::Navigate {
                target: NavigationTarget::Page { number },
            } if self
                .windows
                .get(&id)
                .is_some_and(|w| w.ui.has_page(*number)) =>
            {
                let change = self.controller.reload(id);
                self.change(
                    change,
                    0,
                    Flags {
                        pdf_page: *number,
                        ..Default::default()
                    },
                ) == Outcome::Applied
            }
            ViewerAction::Navigate { .. } => false,
        }
    }

    fn with_target(
        &self,
        id: WindowId,
        action: impl FnOnce(isize, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        if let (Some(path), Some(window)) = (self.controller.path(id), self.windows.get(&id)) {
            action(window.ui.hwnd(), path)
        } else {
            Ok(())
        }
    }

    fn open_target(&mut self, id: WindowId) -> Outcome {
        match self.with_target(id, shell_open) {
            Ok(()) => {
                self.close(id);
                Outcome::Applied
            }
            Err(_) => {
                self.log("default_open_unavailable", None, None);
                Outcome::Rejected
            }
        }
    }

    fn pin(&mut self, id: WindowId) {
        if let Some(window) = self.windows.get(&id) {
            let is_pinned = self.controller.pin(id);
            window.ui.set_pinned(is_pinned);
            let request = window.request;
            self.log(
                if is_pinned {
                    "preview_pinned"
                } else {
                    "preview_unpinned"
                },
                Some(request),
                None,
            );
        }
    }

    fn close(&mut self, id: WindowId) {
        self.directory_request = None;
        let change = self.controller.close(id);
        self.change(change, 0, Flags::default());
    }

    fn reload(&mut self, id: WindowId) -> Outcome {
        if self.controller.active() == Some(id) {
            self.selection = None;
            self.directory_request = None;
        }
        let change = self.controller.reload(id);
        self.change(change, 0, Flags::default())
    }

    fn tray_action(&mut self, action: usize) {
        match action {
            tray::CHOOSE => {
                if let Some(path) = self.tray.choose() {
                    self.open(
                        OpenMode::Invoke,
                        Some(path),
                        foreground(),
                        None,
                        Flags::default(),
                    );
                }
            }
            tray::SETTINGS => {
                if !self.settings_path.exists() {
                    let _ = self.settings.write(&self.settings_path);
                }
                let _ = shell_open(0, &self.settings_path);
            }
            tray::RELOAD_SETTINGS => {
                self.reload_settings();
            }
            tray::STARTUP => {
                if tray::toggle_startup().is_err() {
                    self.log("startup_setting_unavailable", None, None);
                }
            }
            tray::MUTE_VIDEOS | tray::AUTO_RELOAD | tray::CLOSE_ON_FOCUS | tray::TOPMOST => {
                match action {
                    tray::MUTE_VIDEOS => self.settings.mute_videos = !self.settings.mute_videos,
                    tray::AUTO_RELOAD => self.settings.auto_reload = !self.settings.auto_reload,
                    tray::CLOSE_ON_FOCUS => {
                        self.settings.close_on_lost_focus = !self.settings.close_on_lost_focus
                    }
                    _ => self.settings.topmost = !self.settings.topmost,
                }
                if self.settings.write(&self.settings_path).is_err() {
                    self.log("settings_write_failed", None, None);
                }
                self.apply_live_settings();
            }
            tray::UPDATES => {
                static SHOWING: AtomicBool = AtomicBool::new(false);
                if !SHOWING.swap(true, Ordering::AcqRel) {
                    // The dialog's modal loop must not block selection, IPC or tray handling.
                    let shown = std::thread::Builder::new()
                        .name("quicklook-about".into())
                        .spawn(|| {
                            let version = concat!(
                                "Rusty Quicklook ",
                                env!("CARGO_PKG_VERSION"),
                                "\r\nPortable development build"
                            );
                            // SAFETY: the message strings live through the modal dialog.
                            unsafe {
                                MessageBoxW(
                                    null_mut(),
                                    wide(version).as_ptr(),
                                    wide("About Rusty Quicklook").as_ptr(),
                                    MB_OK | MB_ICONINFORMATION,
                                )
                            };
                            SHOWING.store(false, Ordering::Release);
                        });
                    if shown.is_err() {
                        SHOWING.store(false, Ordering::Release);
                    }
                }
            }
            tray::RESTART => {
                let started = std::env::current_exe().and_then(|exe| {
                    std::process::Command::new(exe)
                        .arg("--restart-wait")
                        .spawn()
                });
                if started.is_ok() {
                    self.exit = true;
                } else {
                    self.log("restart_failed", None, None);
                }
            }
            tray::QUIT => self.exit = true,
            _ => {}
        }
    }

    fn reload_settings(&mut self) -> Outcome {
        match Settings::read(&self.settings_path) {
            Ok(settings) => {
                if let Some(directory) = self.settings_path.parent() {
                    self.catalog = Arc::new(Catalog::new(&settings, directory));
                }
                self.settings = settings;
                self.tray.show_icon(self.settings.show_tray);
                self.directory_request = None;
                self.apply_live_settings();
                Outcome::Applied
            }
            Err(_) => {
                self.log("settings_recovery", None, None);
                Outcome::Rejected
            }
        }
    }

    fn apply_live_settings(&self) {
        for window in self.windows.values() {
            window.ui.set_live_preferences(
                self.settings.topmost,
                self.settings.close_on_lost_focus,
                self.settings.show_reload,
                self.settings.show_transition,
                self.settings.theme,
            );
        }
    }

    fn log(&mut self, name: &str, request: Option<RequestId>, duration: Option<Duration>) {
        if let Some(file) = &mut self.trace {
            let _ = writeln!(
                file,
                "{}",
                serde_json::json!({
                    "event": name,
                    "time_us": self.started.elapsed().as_micros(),
                    "window": request.map(|id| id.window),
                    "generation": request.map(|id| id.generation),
                    "duration_us": duration.map(|duration| duration.as_micros()),
                })
            );
        }
    }
}

fn trace_file(directory: &Path) -> Option<File> {
    if std::env::var_os("QUICKLOOK_WRUST_TRACE").as_deref() != Some(OsStr::new("1")) {
        return None;
    }
    fs::create_dir_all(directory).ok()?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("preview-trace.jsonl"))
        .ok()
}

fn parse_arguments(arguments: impl IntoIterator<Item = OsString>) -> io::Result<Option<Request>> {
    let mut arguments = arguments.into_iter();
    let Some(first) = arguments.next() else {
        return Ok(None);
    };
    let command = match first.to_str() {
        Some("--startup" | "/autorun") => return Ok(None),
        Some("--quit") => Command::Quit,
        Some("--settings") => Command::Settings,
        Some("--reload-settings") => Command::ReloadSettings,
        Some("--close") => Command::Close,
        Some("--reload") => Command::Reload,
        Some("--fullscreen") => Command::Fullscreen,
        Some("--open") => Command::Open,
        Some("--forget") => Command::Forget,
        Some("--toggle") => Command::Toggle,
        Some("--switch") => Command::Switch,
        Some("--invoke") => Command::Invoke,
        Some(value) if value.starts_with("--") => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown argument",
            ));
        }
        _ => {
            let path = safe_path(Path::new(&first))?;
            let mut request = Request::new(Command::Toggle);
            request.path = path.as_os_str().encode_wide().collect();
            for argument in arguments {
                match argument.to_str() {
                    Some("--top" | "top") => request.topmost = true,
                    Some("--pin" | "pin") => request.pinned = true,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "unexpected path option",
                        ));
                    }
                }
            }
            return Ok(Some(request));
        }
    };
    let mut request = Request::new(command);
    if let Some(path) = arguments.next() {
        if !matches!(command, Command::Toggle | Command::Switch | Command::Invoke)
            || arguments.next().is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected command argument",
            ));
        }
        request.path = safe_path(Path::new(&path))?
            .as_os_str()
            .encode_wide()
            .collect();
    }
    Ok(Some(request))
}

fn safe_path(path: &Path) -> io::Result<PathBuf> {
    if is_virtual(path) {
        return Ok(path.to_owned());
    }
    let absolute = std::path::absolute(path)?;
    let path_text = absolute.as_os_str().to_string_lossy();
    let normalized = path_text.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with(r"\\.\")
        || lower.starts_with(r"\\?\globalroot\")
        || lower.starts_with(r"\\?\pipe\")
        || normalized.trim_end_matches('\\').is_empty()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported device path",
        ));
    }
    Ok(absolute)
}

fn is_virtual(path: &Path) -> bool {
    let Some(path) = path.as_os_str().to_str() else {
        return false;
    };
    let Some(guid) = path.strip_prefix("::{").and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    guid.len() == 36
        && guid.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn shell_open(hwnd: isize, path: &Path) -> io::Result<()> {
    let path = os_wide(path.as_os_str());
    // SAFETY: the shell copies the terminated path during the call.
    let result = unsafe {
        ShellExecuteW(
            hwnd as HWND,
            null(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(io::Error::other("Windows could not open this item"))
    }
}

fn open_with(hwnd: isize, path: &Path) -> io::Result<()> {
    let path = os_wide(path.as_os_str());
    let options = OPENASINFO {
        pcszFile: path.as_ptr(),
        pcszClass: null(),
        oaifInFlags: OAIF_EXEC,
    };
    // SAFETY: the HWND and Open With options remain live through the modal dialog.
    let result = unsafe { SHOpenWithDialog(hwnd as HWND, &options) };
    if result >= 0 {
        Ok(())
    } else {
        Err(io::Error::other("Open With is unavailable"))
    }
}

fn copy_path(hwnd: isize, path: &Path) -> io::Result<()> {
    let mut data = vec![b'"' as u16];
    data.extend(path.as_os_str().encode_wide());
    data.extend([b'"' as u16, 0]);
    // SAFETY: clipboard is closed after OpenClipboard, and HGLOBAL transfers ownership only on success.
    unsafe {
        if OpenClipboard(hwnd as HWND) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let destination = GlobalLock(memory).cast::<u16>();
            if destination.is_null() {
                let error = io::Error::last_os_error();
                windows_sys::Win32::Foundation::GlobalFree(memory);
                return Err(error);
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), destination, data.len());
            GlobalUnlock(memory);
            if EmptyClipboard() == 0
                || SetClipboardData(CF_UNICODETEXT as u32, memory as HANDLE).is_null()
            {
                let error = io::Error::last_os_error();
                windows_sys::Win32::Foundation::GlobalFree(memory);
                return Err(error);
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

fn foreground() -> isize {
    // SAFETY: this borrows the current window identity without using it as memory.
    unsafe { GetForegroundWindow() as isize }
}

fn app_icon() -> HICON {
    // SAFETY: 101 is the ICON resource ordinal in windows.rc. Both icon handles
    // are shared by Win32 and stay valid for the lifetime of the process.
    unsafe {
        let icon = LoadIconW(GetModuleHandleW(null()), std::ptr::without_provenance(101));
        if icon.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            icon
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn os_wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_preserves_quoted_and_unicode_paths_and_rejects_invalid_trailing_arguments() {
        let args = [r"C:\example files\Türkçe.txt", "--top", "--pin"]
            .into_iter()
            .map(OsString::from);
        let parsed = parse_arguments(args).unwrap().unwrap();
        assert!(parsed.topmost && parsed.pinned);
        assert_eq!(
            OsString::from_wide(&parsed.path),
            r"C:\example files\Türkçe.txt"
        );
        assert!(parse_arguments(["--quit", "unexpected"].into_iter().map(OsString::from)).is_err());
    }

    #[test]
    fn rejects_device_names_and_recognizes_shell_namespace() {
        assert!(safe_path(Path::new(r"\\.\pipe\test")).is_err());
        assert!(safe_path(Path::new(r"\\?\GLOBALROOT\Device\test")).is_err());
        assert!(is_virtual(Path::new(
            "::{645FF040-5081-101B-9F08-00AA002F954E}"
        )));
        assert!(!is_virtual(Path::new("::{not-a-guid}")));
    }

    #[test]
    fn an_expired_command_cannot_be_claimed_for_execution() {
        let (reply, _response) = mpsc::sync_channel(1);
        let state = Arc::new(AtomicU8::new(WAITING));
        let pending = ControlRequest {
            request: Request::new(Command::Quit),
            reply,
            state: Arc::clone(&state),
        };
        assert!(
            state
                .compare_exchange(WAITING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        );
        assert!(!pending.claim());
    }
}
