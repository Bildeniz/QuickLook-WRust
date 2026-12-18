use super::{
    Event, WakeSender, design, info, selection, shell_art,
    viewers::{Catalog, Display, MenuAction},
};
use rusty_quicklook::controller::RequestId;
use rusty_quicklook::viewer::{ItemKind, ProbeLimits, ViewerInput};
use std::{
    collections::VecDeque,
    fs::{self, File, Metadata},
    io::{self, Read},
    os::windows::fs::MetadataExt,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    },
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    System::IO::CancelSynchronousIo,
    System::Threading::{CreateEventW, INFINITE, SetEvent},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
        PeekMessageW, QS_ALLINPUT, TranslateMessage,
    },
};

pub(super) const MAX_TEXT: u64 = 5 * 1024 * 1024;
const MAX_WORD: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stamp {
    created: u64,
    modified: u64,
    size: u64,
    attributes: u32,
}

#[derive(Default)]
pub struct Content {
    pub password_prompt: bool,
    pub text: bool,
    pub title: String,
    pub body: String,
    pub stamp: Option<Stamp>,
    pub actions: Vec<MenuAction>,
    pub picture: Option<shell_art::Bitmap>,
    pub image: Option<design::Image>,
    pub web: Option<Box<super::document::Page>>,
    pub table: Option<Box<super::table::Table>>,
    pub archive: Option<Box<super::archive::Tree>>,
    pub online: bool,
}

pub enum Work {
    Load {
        id: RequestId,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
        catalog: Arc<Catalog>,
        viewer: Option<String>,
        password: Option<super::pdf::Password>,
        pdf_page: u32,
        hydrate: bool,
    },
    Check(RequestId, PathBuf, Arc<AtomicBool>),
    CheckDirectory(u64, PathBuf),
}

pub struct Workers {
    select: Option<SyncSender<(u64, selection::ShellOrigin)>>,
    select_event: Arc<OwnedHandle>,
    selector: Option<JoinHandle<()>>,
    events: WakeSender,
    queue: VecDeque<Work>,
    next_worker: u64,
    renderers: Vec<Renderer>,
    retiring: Vec<JoinHandle<()>>,
}

const RENDERERS: usize = 2;
const QUEUE_CAPACITY: usize = 32;
const JOB_LIMIT: Duration = Duration::from_secs(8);

// Each lane has at most one assigned request. The UI owns the waiting queue,
// so retiring a lane cannot lose requests or deliver a late completion.
struct Renderer {
    number: u64,
    sender: SyncSender<Work>,
    thread: JoinHandle<()>,
    active: Option<(Instant, Pending)>,
}

enum Pending {
    Load(RequestId, Arc<AtomicBool>),
    Check(RequestId),
    Directory(u64),
}

impl Work {
    fn pending(&self) -> Pending {
        match self {
            Self::Load { id, cancel, .. } => Pending::Load(*id, Arc::clone(cancel)),
            Self::Check(id, ..) => Pending::Check(*id),
            Self::CheckDirectory(id, _) => Pending::Directory(*id),
        }
    }
}

impl Pending {
    fn expire(self) -> Event {
        match self {
            Self::Load(id, cancel) => {
                cancel.store(true, Ordering::Release);
                Event::Content(
                    id,
                    Content {
                        title: "Preview unavailable".into(),
                        body: "The preview timed out. Press F5 to retry.".into(),
                        ..Content::default()
                    },
                )
            }
            Self::Check(id) => Event::CheckExpired(id),
            Self::Directory(id) => Event::DirectoryAdmission(id, false),
        }
    }
}

impl Workers {
    pub fn start(events: WakeSender) -> io::Result<Self> {
        let (select, select_rx) = mpsc::sync_channel(8);
        // SAFETY: creates a private auto-reset event owned by this process.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW returned a fresh CloseHandle-owned kernel handle.
        let select_event = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
        let selection_events = events.clone();
        let ready_event = Arc::clone(&select_event);
        let selector = thread::Builder::new()
            .name("quicklook-shell-sta".into())
            .spawn(move || select_loop(select_rx, ready_event, selection_events))?;
        let mut workers = Self {
            select: Some(select),
            select_event,
            selector: Some(selector),
            events,
            queue: VecDeque::new(),
            next_worker: 0,
            renderers: Vec::new(),
            retiring: Vec::new(),
        };
        workers.replenish()?;
        Ok(workers)
    }

    fn replenish(&mut self) -> io::Result<()> {
        self.retiring.retain(|thread| !thread.is_finished());
        // A driver may ignore cancellation. Limit the number of such threads
        // even if every replacement encounters the same inaccessible volume.
        while self.renderers.len() < RENDERERS
            && self.renderers.len() + self.retiring.len() < RENDERERS * 2
        {
            let (sender, rx) = mpsc::sync_channel(1);
            let events = self.events.clone();
            self.next_worker += 1;
            let number = self.next_worker;
            let thread = thread::Builder::new()
                .name(format!("quicklook-content-{number}"))
                .spawn(move || {
                    let _cleanup = super::sandbox::RendererCleanup;
                    while let Some(job) = design::next_job(&rx) {
                        let result = process(job, &events);
                        if !events.send(Event::RenderDone(number, Box::new(result))) {
                            break;
                        }
                        super::sandbox::after_delivery();
                    }
                })?;
            self.renderers.push(Renderer {
                number,
                sender,
                thread,
                active: None,
            });
        }
        Ok(())
    }

    pub fn select(&self, id: u64, origin: selection::ShellOrigin) -> bool {
        if self
            .select
            .as_ref()
            .is_some_and(|queue| queue.try_send((id, origin)).is_ok())
        {
            // SAFETY: the event remains live on both sides until the worker exits.
            unsafe { SetEvent(self.select_event.as_raw_handle()) != 0 }
        } else {
            false
        }
    }

    pub fn render(&mut self, job: Work) -> bool {
        if self.renderers.is_empty() {
            let _ = self.replenish();
        }
        if self.queue.len() >= QUEUE_CAPACITY || self.renderers.is_empty() {
            return false;
        }
        self.queue.push_back(job);
        self.dispatch();
        true
    }

    fn dispatch(&mut self) {
        for worker in &mut self.renderers {
            if worker.active.is_some() {
                continue;
            }
            let Some(job) = self.queue.pop_front() else {
                break;
            };
            let pending = job.pending();
            if worker.sender.try_send(job).is_ok() {
                worker.active = Some((Instant::now(), pending));
            } else {
                self.events.send(pending.expire());
            }
        }
    }

    pub fn completed(&mut self, number: u64) -> bool {
        let Some(worker) = self
            .renderers
            .iter_mut()
            .find(|worker| worker.number == number)
        else {
            return false;
        };
        worker.active.take();
        self.dispatch();
        true
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_empty() || self.renderers.iter().any(|worker| worker.active.is_some())
    }

    pub fn check_deadlines(&mut self, now: Instant) {
        for index in (0..self.renderers.len()).rev() {
            let worker = &self.renderers[index];
            if !worker.thread.is_finished()
                && worker
                    .active
                    .as_ref()
                    .is_none_or(|(start, _)| now.saturating_duration_since(*start) < JOB_LIMIT)
            {
                continue;
            }
            let worker = self.renderers.swap_remove(index);
            if let Some((_, pending)) = worker.active {
                self.events.send(pending.expire());
                // SAFETY: the owned handle identifies only this retired worker.
                unsafe { CancelSynchronousIo(worker.thread.as_raw_handle()) };
            }
            self.retiring.push(worker.thread);
        }
        let _ = self.replenish();
        if self.renderers.is_empty() {
            for job in self.queue.drain(..) {
                self.events.send(job.pending().expire());
            }
        }
        self.dispatch();
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.select.take();
        // SAFETY: wake the selector so it can observe the disconnected queue.
        unsafe { SetEvent(self.select_event.as_raw_handle()) };
        self.queue.clear();
        for renderer in self.renderers.drain(..) {
            if let Some((_, Pending::Load(_, cancel))) = renderer.active {
                cancel.store(true, Ordering::Release);
            }
            self.retiring.push(renderer.thread);
        }
        self.retiring.extend(self.selector.take());
        // Let a cancelled dedicated worker drain and delete its staging copy
        // before the resident instance hands off to a subsequent process.
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self.retiring.iter().any(|thread| !thread.is_finished()) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        for thread in self.retiring.drain(..).filter(JoinHandle::is_finished) {
            let _ = thread.join();
        }
    }
}

fn select_loop(
    rx: Receiver<(u64, selection::ShellOrigin)>,
    ready: Arc<OwnedHandle>,
    events: WakeSender,
) {
    // SAFETY: COM is initialized and finalized on this worker thread.
    let status = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if status < 0 {
        for (id, _) in rx {
            let _ = events.send(Event::Selection(
                id,
                Err(io::Error::other("Shell STA unavailable")),
            ));
        }
        return;
    }
    loop {
        let mut message = MSG::default();
        // SAFETY: this thread owns its message queue and message is live.
        unsafe {
            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        match rx.try_recv() {
            Ok((mut id, mut origin)) => {
                while let Ok((new_id, new_origin)) = rx.try_recv() {
                    id = new_id;
                    origin = new_origin;
                }
                let result =
                    selection::resolve_captured(origin).map(|paths| paths.into_iter().next());
                let _ = events.send(Event::Selection(id, result));
            }
            Err(mpsc::TryRecvError::Empty) => {
                let handle = ready.as_raw_handle();
                // SAFETY: the STA waits on its live event and queues for incoming COM/window messages.
                unsafe {
                    MsgWaitForMultipleObjectsEx(
                        1,
                        &handle,
                        INFINITE,
                        QS_ALLINPUT,
                        MWMO_INPUTAVAILABLE,
                    )
                };
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
        }
    }
    // SAFETY: balances the successful initialization on this thread.
    unsafe { CoUninitialize() };
}

fn process(job: Work, events: &WakeSender) -> Event {
    match job {
        Work::Load {
            id,
            path,
            cancel,
            catalog,
            viewer,
            password,
            pdf_page,
            hydrate,
        } => {
            if !cancel.load(Ordering::Acquire) {
                let content = inspect(
                    &path,
                    id,
                    &cancel,
                    &catalog,
                    (
                        viewer.as_deref(),
                        pdf_page,
                        password.as_ref().map_or("", |s| s.as_str()),
                    ),
                    hydrate,
                    |body| {
                        if !cancel.load(Ordering::Acquire) {
                            events.send(Event::Progress(id, body));
                        }
                    },
                );
                if !cancel.load(Ordering::Acquire) {
                    return Event::Content(id, content);
                }
            }
            Event::Cancelled(id)
        }
        Work::Check(id, path, cancel) => {
            if !cancel.load(Ordering::Acquire) {
                let current = fs::metadata(path).ok().map(|metadata| stamp(&metadata));
                return Event::FileStamp(id, current);
            }
            Event::Cancelled(id)
        }
        Work::CheckDirectory(id, path) => {
            let is_directory = fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
            Event::DirectoryAdmission(id, is_directory)
        }
    }
}

fn inspect(
    path: &Path,
    id: RequestId,
    cancel: &Arc<AtomicBool>,
    catalog: &Catalog,
    (viewer, pdf_page, password): (Option<&str>, u32, &str),
    hydrate: bool,
    progress: impl Fn(String),
) -> Content {
    let title = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    if super::is_virtual(path) {
        return Content {
            title,
            body: "Windows shell item\r\nOpen the item in Explorer.".into(),
            ..Content::default()
        };
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return Content {
                title,
                body: unavailable(&error).into(),
                ..Content::default()
            };
        }
    };
    let file_stamp = stamp(&metadata);
    let attributes = metadata.file_attributes();
    let offline = online_only(attributes);
    if offline && !(hydrate && metadata.is_file()) {
        let mut body = info::describe(path, &metadata, None);
        body.push_str(if metadata.is_file() {
            "\r\n\r\nOnline-only file. Choose Download and preview in More to fetch it."
        } else {
            "\r\n\r\nOnline-only folder. Make it available locally in Explorer."
        });
        return Content {
            title,
            body,
            picture: shell_art::load(path, metadata.is_dir(), true),
            online: metadata.is_file(),
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }

    if offline {
        progress("Downloading preview data…".into());
    }
    let (kind, bytes) = if metadata.is_file() {
        let probe_size = metadata.len().min(ProbeLimits::default().max_bytes as u64);
        match read_prefix(path, probe_size, cancel) {
            Ok(bytes) => (ItemKind::File, bytes),
            Err(error) => {
                return Content {
                    title,
                    body: format!(
                        "{}\r\n\r\n{}",
                        info::describe(path, &metadata, None),
                        unavailable(&error)
                    ),
                    picture: shell_art::load(path, false, true),
                    online: offline,
                    stamp: Some(file_stamp),
                    ..Content::default()
                };
            }
        }
    } else if metadata.is_dir() {
        (ItemKind::Directory, Vec::new())
    } else {
        (ItemKind::Unknown, Vec::new())
    };
    let input = ViewerInput {
        path,
        kind,
        size: Some(metadata.len()),
        prefix: &bytes,
    };
    let rendered = catalog.render(id, input, viewer, Arc::clone(cancel));
    let mut body = rendered.body;
    if matches!(rendered.display, Display::Media | Display::Tags) {
        let (body, player) = super::media::load(
            path,
            metadata.len(),
            &bytes,
            cancel,
            rendered.display == Display::Media,
        );
        return Content {
            title,
            web: player.map(|p| Box::new(super::document::Page::Media(p))),
            body,
            actions: rendered.actions,
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }
    if rendered.display == Display::Pdf && viewer.is_none() && bytes.starts_with(b"%PDF-") {
        let n = pdf_page.max(1);
        let (image, total) = match super::pdf::render(path, n, password, cancel) {
            Some(super::pdf::Preview::Page(image, total)) => (image, total),
            Some(super::pdf::Preview::Locked) => {
                return Content {
                    title,
                    password_prompt: true,
                    body: if password.is_empty() {
                        "Enter the PDF password."
                    } else {
                        "Incorrect password. Try again."
                    }
                    .into(),
                    ..Content::default()
                };
            }
            None => {
                return Content {
                    title,
                    body: "Unable to preview this PDF.".into(),
                    actions: super::pdf::actions(1, 1),
                    ..Content::default()
                };
            }
        };
        let mut actions = super::pdf::actions(n, total);
        actions.extend(rendered.actions);
        return Content {
            title: format!("Page {n} of {total}  ·  {title}"),
            body: String::from("PDF"),
            image: Some(image),
            actions,
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }
    if matches!(rendered.display, Display::Web | Display::Pdf) {
        let page = if rendered.display == Display::Pdf {
            if bytes.starts_with(b"%PDF-") {
                Ok(super::document::Page::Pdf(path.to_owned()))
            } else {
                Err("Invalid PDF header. The document may be damaged.")
            }
        } else {
            super::document::load(path, metadata.len(), cancel, viewer.is_none())
        };
        let mut actions = rendered.actions;
        if matches!(&page, Ok(super::document::Page::Markdown(_))) {
            actions.insert(
                0,
                MenuAction {
                    label: "Full Markdown view…".into(),
                    action: rusty_quicklook::sdk::Action::Reopen {
                        viewer: "builtin.web".into(),
                    },
                },
            );
        }
        let (web, body) = match page {
            Ok(p) => (Some(Box::new(p)), String::new()),
            Err(e) => (None, e.into()),
        };
        return Content {
            title,
            web,
            body,
            actions,
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }
    if rendered.display == Display::Table {
        let table = super::table::load(path, metadata.len(), cancel);
        return Content {
            title,
            table: table.map(Box::new),
            body: "Table unavailable. Reopen as Text to inspect the source.".into(),
            actions: rendered.actions,
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }
    if rendered.display == Display::Archive {
        progress("Reading archive…".into());
        let result = super::archive::load(path, metadata.len(), cancel);
        let (body, archive) = match result {
            Ok(tree) if tree.is_empty() => (tree.summary.clone(), None),
            Ok(tree) => (tree.summary.clone(), Some(Box::new(tree))),
            Err(message) => (
                format!("{}\r\n\r\n{message}", info::describe(path, &metadata, None)),
                None,
            ),
        };
        return Content {
            title,
            body,
            archive,
            actions: rendered.actions,
            stamp: Some(file_stamp),
            ..Content::default()
        };
    }
    let mut picture = None;
    let image = if rendered.display == Display::Image {
        design::image(path, metadata.len(), cancel)
    } else {
        None
    };
    if let Some(image) = &image {
        body = image.metadata.clone();
    }
    if image.is_none()
        && matches!(
            rendered.display,
            Display::Image | Display::Information | Display::Thumbnail
        )
        && !cancel.load(Ordering::Acquire)
    {
        body = info::describe(path, &metadata, None);
        progress(body.clone());
        if rendered.display == Display::Thumbnail && metadata.is_file() {
            picture = design::load(path, metadata.len(), cancel);
        }
        if picture.is_none() && !cancel.load(Ordering::Acquire) {
            picture = shell_art::load(path, metadata.is_dir(), false);
        }
        if info::should_scan(path, &metadata)
            && let Some(scan) = info::scan(path, cancel, |snapshot| {
                progress(info::describe(path, &metadata, Some(snapshot)));
            })
        {
            body = info::describe(path, &metadata, Some(&scan));
        }
        if rendered.display == Display::Image {
            body.push_str("\r\n\r\nImage unavailable or exceeds preview limits.");
        }
        if rendered.display == Display::Thumbnail && !picture.as_ref().is_some_and(|p| p.thumbnail)
        {
            body.push_str("\r\n\r\nNo thumbnail available.");
        }
    }
    Content {
        password_prompt: false,
        title,
        body,
        image,
        web: None,
        table: None,
        archive: None,
        actions: rendered.actions,
        text: rendered.display == Display::Text,
        picture,
        online: false,
        stamp: Some(file_stamp),
    }
}

fn online_only(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

fn unavailable(error: &io::Error) -> &'static str {
    use windows_sys::Win32::Foundation::{
        ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_NETNAME_DELETED, ERROR_NOT_CONNECTED,
        ERROR_NOT_READY,
    };
    if matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(
            ERROR_BAD_NETPATH
                | ERROR_BAD_NET_NAME
                | ERROR_NETNAME_DELETED
                | ERROR_NOT_CONNECTED
                | ERROR_NOT_READY
        )
    ) {
        return "This location is unavailable.";
    }
    match error.kind() {
        io::ErrorKind::NotFound => "This item is no longer available.",
        io::ErrorKind::PermissionDenied => "Access to this item was denied.",
        io::ErrorKind::NotConnected
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::TimedOut => "This location is unavailable.",
        _ => "The item could not be read.",
    }
}

pub(super) fn read_prefix(
    path: &Path,
    capture_size: u64,
    cancel: &AtomicBool,
) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?.take(capture_size);
    let mut bytes = Vec::with_capacity(capture_size as usize);
    let mut chunk = [0; 8192];
    while !cancel.load(Ordering::Acquire) {
        let size = file.read(&mut chunk)?;
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..size]);
    }
    Ok(bytes)
}

/// A native edit control wraps an unbroken run in quadratic time, which freezes the UI
/// thread for minified or binary-like text, so long runs are broken for display.
pub(super) fn break_long_words(text: &str) -> String {
    let mut result = String::with_capacity(text.len() + text.len() / MAX_WORD);
    let mut run = 0;
    for character in text.chars() {
        if character.is_whitespace() {
            run = 0;
        } else {
            if run == MAX_WORD {
                result.push('\n');
                run = 0;
            }
            run += 1;
        }
        result.push(character);
    }
    result
}

pub(super) fn decode_text(bytes: &[u8], clipped: bool) -> Option<String> {
    use encoding_rs::{UTF_16BE, UTF_16LE};
    let sample = &bytes[..bytes.len().min(16384)];
    let pairs = sample.as_chunks::<2>().0;
    let zeros = |i: usize| {
        pairs.len() >= 3
            && pairs.iter().filter(|p| p[i] == 0 && p[1 - i] != 0).count() * 3 >= pairs.len() * 2
    };
    let valid = |text: String| {
        (!text
            .chars()
            .any(|c| c < ' ' && !matches!(c, '\t' | '\n' | '\r' | '\x0c')))
        .then_some(text)
    };
    if bytes.starts_with(&[255, 254, 0, 0]) || bytes.starts_with(&[0, 0, 254, 255]) {
        let (words, tail) = bytes[4..].as_chunks::<4>();
        if !clipped && !tail.is_empty() {
            return None;
        }
        return valid(
            words
                .iter()
                .map(|w| {
                    char::from_u32(if bytes[0] == 255 {
                        u32::from_le_bytes(*w)
                    } else {
                        u32::from_be_bytes(*w)
                    })
                })
                .collect::<Option<String>>()?,
        );
    }
    let wide = if bytes.starts_with(&[255, 254]) {
        Some((UTF_16LE, 2))
    } else if bytes.starts_with(&[254, 255]) {
        Some((UTF_16BE, 2))
    } else if zeros(1) {
        Some((UTF_16LE, 0))
    } else if zeros(0) {
        Some((UTF_16BE, 0))
    } else {
        None
    };
    let (encoding, data) = if let Some((encoding, skip)) = wide {
        (encoding, &bytes[skip..])
    } else {
        if bytes.iter().any(|b| *b < 32 && !b"\r\n\t\x0c".contains(b)) {
            return None;
        }
        let raw = bytes.strip_prefix(&[239, 187, 191]).unwrap_or(bytes);
        match std::str::from_utf8(raw) {
            Ok(s) => return Some(s.into()),
            Err(e) if clipped && e.error_len().is_none() => {
                return Some(std::str::from_utf8(&raw[..e.valid_up_to()]).ok()?.into());
            }
            Err(_) if raw.len() != bytes.len() => return None,
            Err(_) => {}
        }
        let mut detector = chardetng::EncodingDetector::new();
        detector.feed(sample, !clipped && sample.len() == bytes.len());
        (detector.guess(None, false), bytes)
    };
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(decoder.max_utf8_buffer_length(data.len())?);
    let (result, _, errors) = decoder.decode_to_string(data, &mut text, !clipped);
    if errors || !matches!(result, encoding_rs::CoderResult::InputEmpty) {
        return None;
    }
    valid(text)
}

pub(super) fn windows_lines(text: &str) -> String {
    if !text.contains('\n') {
        return text.into();
    }
    let mut result = String::with_capacity(text.len());
    let mut previous = '\0';
    for character in text.chars() {
        if character == '\n' && previous != '\r' {
            result.push('\r');
        }
        result.push(character);
        previous = character;
    }
    result
}

fn stamp(metadata: &Metadata) -> Stamp {
    Stamp {
        created: metadata.creation_time(),
        modified: metadata.last_write_time(),
        size: metadata.file_size(),
        attributes: metadata.file_attributes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_drives_and_denied_files_have_distinct_outcomes() {
        use windows_sys::Win32::Foundation::{ERROR_BAD_NETPATH, ERROR_NOT_READY};
        for code in [ERROR_BAD_NETPATH, ERROR_NOT_READY] {
            assert_eq!(
                unavailable(&io::Error::from_raw_os_error(code as i32)),
                "This location is unavailable."
            );
        }
        assert_eq!(
            unavailable(&io::ErrorKind::PermissionDenied.into()),
            "Access to this item was denied."
        );
        assert!(!online_only(0));
        for flag in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert!(online_only(flag));
        }
    }

    #[test]
    fn expired_lanes_are_retired_without_losing_the_queue_or_accepting_late_replies() {
        let (reliable, rx) = mpsc::channel();
        let (input, _keys) = mpsc::sync_channel(2);
        let events = WakeSender {
            thread: 0,
            reliable,
            input,
            wake_posted: Arc::new(AtomicBool::new(true)),
            input_overflow: Arc::new(AtomicBool::new(false)),
        };
        let mut workers = Workers::start(events).unwrap();
        let id = RequestId {
            window: 7,
            generation: 3,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let catalog = Arc::new(Catalog::new(
            &rusty_quicklook::settings::Settings::default(),
            Path::new("."),
        ));
        assert!(workers.render(Work::Load {
            id,
            path: PathBuf::from("Cargo.toml"),
            cancel: cancel.clone(),
            catalog,
            viewer: None,
            password: None,
            pdf_page: 0,
            hydrate: false,
        }));
        assert!(workers.render(Work::CheckDirectory(2, PathBuf::from("."))));
        assert!(workers.render(Work::CheckDirectory(3, PathBuf::from("."))));
        // Hold completions in the owner queue beyond the deadline, then release
        // them in arbitrary order. Both expired lanes must have a defined result.
        workers.check_deadlines(Instant::now() + JOB_LIMIT);
        assert!(cancel.load(Ordering::Acquire));
        let mut expired = [false; 2];
        let mut recovered = false;
        while !expired.iter().all(|done| *done) || !recovered {
            match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                Event::Content(request, content) => {
                    assert_eq!(request, id);
                    assert!(content.body.contains("timed out"));
                    expired[0] = true;
                }
                Event::DirectoryAdmission(2, false) => expired[1] = true,
                Event::RenderDone(number, result) if workers.completed(number) => {
                    assert!(matches!(*result, Event::DirectoryAdmission(3, true)));
                    recovered = true;
                }
                Event::RenderDone(..) => {}
                _ => panic!("unexpected worker reply"),
            }
        }
        assert!(!workers.busy());
    }

    #[test]
    fn text_encodings_and_clipped_multibyte_sequences() {
        for bytes in [b"A\0B\0C\0".as_slice(), b"\0A\0B\0C"] {
            assert_eq!(decode_text(bytes, false).as_deref(), Some("ABC"));
        }
        assert_eq!(
            decode_text(b"\xff\xfeA\0\x3d\xd8", true).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode_text(b"\0\0\xfe\xff\0\0\0A", false).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode_text(b"\xef\xbb\xbfhello", false).as_deref(),
            Some("hello")
        );
        let original="İstanbul, Türkiye'de yaşayan öğrenciler için güzel bir şehir. Şehirde yağış bekleniyor.".repeat(8);
        let (bytes, _, _) = encoding_rs::WINDOWS_1254.encode(&original);
        assert_eq!(decode_text(&bytes, false).unwrap(), original);
        for binary in [
            b"MZ\x90\0\0".as_slice(),
            b"PK\x03\x04",
            b"\xff\xfe\x01\0",
            b"png\0binary",
        ] {
            assert!(decode_text(binary, false).is_none());
        }
    }

    #[test]
    fn text_sniff_handles_unicode_and_keeps_binary_out() {
        assert_eq!(
            decode_text(&[0xff, 0xfe, 65, 0], false).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode_text(&[0xfe, 0xff, 0, 66], false).as_deref(),
            Some("B")
        );
        assert_eq!(decode_text(&[97, 0], false), None);
        assert_eq!(decode_text(&[97, 0xc3], true).as_deref(), Some("a"));
        assert_eq!(windows_lines("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn long_unbroken_runs_are_broken_but_ordinary_text_is_untouched() {
        let prose = "word ".repeat(200);
        assert_eq!(break_long_words(&prose), prose);
        let run = "é".repeat(MAX_WORD * 2 + 1);
        let broken = break_long_words(&run);
        assert_eq!(
            broken
                .lines()
                .map(|line| line.chars().count())
                .collect::<Vec<_>>(),
            [MAX_WORD, MAX_WORD, 1]
        );
        assert_eq!(broken.replace('\n', ""), run);
    }
}
