use super::{Event, WakeSender, selection};
use quicklook_wrust::controller::RequestId;
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    os::windows::fs::MetadataExt,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
    System::Threading::{CreateEventW, INFINITE, SetEvent},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
        PeekMessageW, QS_ALLINPUT, TranslateMessage,
    },
};

const MAX_TEXT: u64 = 256 * 1024;
const MAX_WORD: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stamp {
    created: u64,
    modified: u64,
    size: u64,
    attributes: u32,
}

#[derive(Debug)]
pub struct Content {
    pub title: String,
    pub body: String,
    pub stamp: Option<Stamp>,
}

pub enum Work {
    Load(RequestId, PathBuf, Arc<AtomicBool>),
    Check(RequestId, PathBuf, Arc<AtomicBool>),
    CheckDirectory(u64, PathBuf),
}

pub struct Workers {
    select: Option<SyncSender<(u64, selection::ShellOrigin)>>,
    select_event: Arc<OwnedHandle>,
    render: Option<SyncSender<Work>>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    pub fn start(events: WakeSender) -> io::Result<Self> {
        let (select, select_rx) = mpsc::sync_channel(8);
        let (render, render_rx) = mpsc::sync_channel(32);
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
        let render_rx = Arc::new(Mutex::new(render_rx));
        let mut workers = Self {
            select: Some(select),
            select_event,
            render: Some(render),
            threads: vec![selector],
        };
        for index in 0..2 {
            let queue = Arc::clone(&render_rx);
            let renderer_events = events.clone();
            workers.threads.push(
                thread::Builder::new()
                    .name(format!("quicklook-content-{index}"))
                    .spawn(move || render_loop(&queue, renderer_events))?,
            );
        }
        Ok(workers)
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

    pub fn render(&self, job: Work) -> bool {
        self.render
            .as_ref()
            .is_some_and(|queue| queue.try_send(job).is_ok())
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.select.take();
        // SAFETY: wake the selector so it can observe the disconnected queue.
        unsafe { SetEvent(self.select_event.as_raw_handle()) };
        self.render.take();
        let deadline = Instant::now() + Duration::from_millis(250);
        while self.threads.iter().any(|thread| !thread.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        for thread in self.threads.drain(..).filter(JoinHandle::is_finished) {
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

fn render_loop(rx: &Mutex<Receiver<Work>>, events: WakeSender) {
    loop {
        let job = {
            let Ok(receiver) = rx.lock() else { break };
            let Ok(job) = receiver.recv() else { break };
            job
        };
        match job {
            Work::Load(id, path, cancel) => {
                if !cancel.load(Ordering::Acquire) {
                    let content = inspect(&path, &cancel);
                    if !cancel.load(Ordering::Acquire) {
                        let _ = events.send(Event::Content(id, content));
                    } else {
                        let _ = events.send(Event::Cancelled(id));
                    }
                } else {
                    let _ = events.send(Event::Cancelled(id));
                }
            }
            Work::Check(id, path, cancel) => {
                if !cancel.load(Ordering::Acquire) {
                    let current = fs::metadata(path).ok().map(|metadata| stamp(&metadata));
                    let _ = events.send(Event::FileStamp(id, current));
                }
            }
            Work::CheckDirectory(id, path) => {
                let is_directory = fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
                let _ = events.send(Event::DirectoryAdmission(id, is_directory));
            }
        }
    }
}

fn inspect(path: &Path, cancel: &AtomicBool) -> Content {
    let title = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    if super::is_virtual(path) {
        return Content {
            title,
            body: "Windows shell item\r\nOpen the item in Explorer.".into(),
            stamp: None,
        };
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return Content {
                title,
                body: match error.kind() {
                    io::ErrorKind::NotFound => "This item is no longer available.",
                    io::ErrorKind::PermissionDenied => "Access to this item was denied.",
                    _ => "The item could not be read.",
                }
                .into(),
                stamp: None,
            };
        }
    };
    let file_stamp = stamp(&metadata);
    let attributes = metadata.file_attributes();
    if attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
    {
        return Content {
            title,
            body: "The item is online-only. Open it to make it available locally.".into(),
            stamp: Some(file_stamp),
        };
    }

    let body = if metadata.is_dir() {
        "Folder\r\n\r\nOpen in Explorer to browse its contents.".into()
    } else if metadata.is_file() {
        let text = if cancel.load(Ordering::Acquire) {
            None
        } else {
            read_text(path, metadata.len(), cancel).ok().flatten()
        };
        text.unwrap_or_else(|| {
            format!(
                "File\r\n\r\nSize: {} bytes\r\nOpen with an installed application.",
                metadata.len()
            )
        })
    } else {
        "This item has no file preview.".into()
    };
    Content {
        title,
        body,
        stamp: Some(file_stamp),
    }
}

fn read_text(path: &Path, size: u64, cancel: &AtomicBool) -> io::Result<Option<String>> {
    let capture_size = size.min(MAX_TEXT);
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
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(mut text) = decode_text(&bytes, size > MAX_TEXT) else {
        return Ok(None);
    };
    if size > MAX_TEXT {
        text.push_str("\r\n\r\n[Preview limited to the first 256 KiB]");
    }
    Ok(Some(windows_lines(&break_long_words(&text))))
}

/// A native edit control wraps an unbroken run in quadratic time, which freezes the UI
/// thread for minified or binary-like text, so long runs are broken for display.
fn break_long_words(text: &str) -> String {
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

fn decode_text(bytes: &[u8], clipped: bool) -> Option<String> {
    for (marker, little_endian) in [([0xff, 0xfe], true), ([0xfe, 0xff], false)] {
        if let Some(rest) = bytes.strip_prefix(&marker) {
            let mut units: Vec<_> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    if little_endian {
                        u16::from_le_bytes(*pair)
                    } else {
                        u16::from_be_bytes(*pair)
                    }
                })
                .collect();
            if clipped
                && units
                    .last()
                    .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
            {
                units.pop();
            }
            return Some(String::from_utf16_lossy(&units).replace('\0', "�"));
        }
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if bytes
        .iter()
        .any(|byte| *byte < 0x20 && !b"\t\r\n\x0c".contains(byte))
    {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.into()),
        Err(error) if clipped && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .ok()
                .map(String::from)
        }
        Err(_) => None,
    }
}

fn windows_lines(text: &str) -> String {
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
