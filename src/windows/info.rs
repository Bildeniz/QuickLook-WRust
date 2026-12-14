//! File information runs on the content worker. Only formatted snapshots cross to the UI.

use std::{
    fmt::Write,
    fs::{self, Metadata},
    io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, GetDiskFreeSpaceExW,
    },
    System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
};

fn modified(ticks: u64) -> String {
    let filetime = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all buffers are live and null selects the system time zone.
    if ticks == 0
        || unsafe {
            FileTimeToSystemTime(&filetime, &mut utc) == 0
                || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0
        }
    {
        return "Unavailable".into();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
    )
}

fn size(bytes: u128) -> String {
    if bytes < 1024 {
        return if bytes == 1 {
            "1 byte".into()
        } else {
            format!("{bytes} bytes")
        };
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = "KiB";
    for next in ["MiB", "GiB", "TiB", "PiB", "EiB"] {
        if value < 1024.0 {
            break;
        }
        unit = next;
        value /= 1024.0;
    }
    format!("{value:.2} {unit} ({bytes} bytes)")
}

fn root(path: &Path) -> bool {
    path.has_root() && path.parent().is_none()
}

fn space(path: &Path) -> Option<(u64, u64)> {
    let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if !wide.ends_with(&[b'\\' as u16]) && !wide.ends_with(&[b'/' as u16]) {
        wide.push(b'\\' as u16);
    }
    wide.push(0);
    let (mut free, mut total) = (0, 0);
    // SAFETY: the path is terminated and both outputs are valid. Use the caller's
    // available bytes to respect storage quotas on local and network volumes.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, null_mut()) };
    (ok != 0).then_some((free, total))
}

fn skip(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_REPARSE_POINT)
        != 0
}

pub(super) fn should_scan(path: &Path, metadata: &Metadata) -> bool {
    metadata.is_dir() && !root(path) && !skip(metadata.file_attributes())
}

pub(super) fn describe(path: &Path, metadata: &Metadata, scan: Option<&Scan>) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let mut text = format!("{name}\r\n\r\n");
    if metadata.is_dir() && root(path) {
        text.push_str("Kind: Drive");
        if let Some((free, total)) = space(path) {
            let _ = write!(
                text,
                "\r\nFree space: {}\r\nTotal space: {}",
                size(free.into()),
                size(total.into())
            );
        } else {
            text.push_str("\r\nFree space: Unavailable\r\nTotal space: Unavailable");
        }
        return text;
    }
    if metadata.is_dir() {
        text.push_str("Kind: Folder");
        if let Some(scan) = scan {
            scan.append_to(&mut text);
        } else if should_scan(path, metadata) {
            text.push_str("\r\nSize: Calculating…");
        } else {
            text.push_str("\r\nSize: Unavailable");
        }
    } else {
        let _ = write!(text, "Kind: File\r\nSize: {}", size(metadata.len().into()));
    }
    let _ = write!(
        text,
        "\r\nModified: {}",
        modified(metadata.last_write_time())
    );
    text
}

#[derive(Default)]
pub(super) struct Scan {
    files: usize,
    folders: usize,
    bytes: u128,
    skipped: usize,
    denied: usize,
    limited: bool,
    complete: bool,
}

impl Scan {
    fn error(&mut self, error: io::Error) {
        self.skipped += 1;
        self.denied += usize::from(error.kind() == io::ErrorKind::PermissionDenied);
    }

    fn append_to(&self, text: &mut String) {
        let suffix = |n: usize| if n == 1 { "" } else { "s" };
        if self.files + self.folders == 0 && (self.skipped > 0 || self.limited) {
            text.push_str("\r\nSize: Unavailable");
        } else {
            let _ = write!(
                text,
                "\r\nContains: {} file{}, {} folder{}\r\nSize: {}",
                self.files,
                suffix(self.files),
                self.folders,
                suffix(self.folders),
                size(self.bytes)
            );
        }
        if !self.complete {
            text.push_str("\r\nCalculating…");
        } else if self.limited {
            text.push_str("\r\nPartial results (scan limit reached)");
        }
        if self.skipped > 0 {
            let _ = write!(text, "\r\nSkipped: {}", self.skipped);
            if self.denied > 0 {
                let _ = write!(text, " (access denied: {})", self.denied);
            }
        }
    }
}

struct Limits {
    entries: usize,
    depth: usize,
    elapsed: Duration,
    update: Duration,
}

const LIMITS: Limits = Limits {
    entries: 100_000,
    depth: 32,
    elapsed: Duration::from_secs(3),
    update: Duration::from_millis(150),
};

pub(super) fn scan(path: &Path, cancel: &AtomicBool, progress: impl FnMut(&Scan)) -> Option<Scan> {
    scan_limited(path, cancel, progress, LIMITS)
}

fn scan_limited(
    path: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&Scan),
    limits: Limits,
) -> Option<Scan> {
    let started = Instant::now();
    let mut last_update = started;
    let mut result = Scan::default();
    let mut remaining = limits.entries;
    let mut stack = Vec::new();
    let mut next = Some(path.to_owned());
    // A depth-first stack bounds open directory handles and memory independently
    // of folder width. Deadlines are cooperative between filesystem calls. The
    // content worker watchdog handles a blocked filesystem driver.
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if started.elapsed() >= limits.elapsed {
            result.limited = true;
            break;
        }
        if last_update.elapsed() >= limits.update {
            progress(&result);
            last_update = Instant::now();
            if cancel.load(Ordering::Acquire) {
                return None;
            }
        }
        if let Some(directory) = next.take() {
            // The initial UI metadata lookup may have followed a junction.
            // Recheck each directory without resolving its final component.
            match fs::symlink_metadata(&directory) {
                Ok(meta) if should_scan(&directory, &meta) => match fs::read_dir(&directory) {
                    Ok(entries) => stack.push(entries),
                    Err(error) => result.error(error),
                },
                Ok(_) => result.skipped += 1,
                Err(error) => result.error(error),
            }
            continue;
        }
        let Some(entries) = stack.last_mut() else {
            break;
        };
        let Some(entry) = entries.next() else {
            stack.pop();
            continue;
        };
        if remaining == 0 {
            result.limited = true;
            break;
        }
        remaining -= 1;
        let (entry, metadata) = match entry.and_then(|e| e.metadata().map(|m| (e, m))) {
            Ok(pair) => pair,
            Err(error) => {
                result.error(error);
                continue;
            }
        };
        if skip(metadata.file_attributes()) {
            result.skipped += 1;
        } else if metadata.is_dir() {
            result.folders += 1;
            if stack.len() < limits.depth {
                next = Some(entry.path());
            } else {
                result.limited = true;
                result.skipped += 1;
            }
        } else if metadata.is_file() {
            result.files += 1;
            result.bytes += u128::from(metadata.len());
        } else {
            result.skipped += 1;
        }
    }
    result.complete = true;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::PathBuf, sync::atomic::AtomicUsize};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "wrust-info-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn zero_bytes_empty_directory_and_nested_totals() {
        let fixture = Fixture::new();
        let path = &fixture.0;
        let meta = fs::metadata(path).unwrap();
        assert!(should_scan(path, &meta));
        assert!(describe(path, &meta, None).contains("Calculating"));
        let run = || scan(path, &AtomicBool::new(false), |_| {}).unwrap();
        let text = describe(path, &meta, Some(&run()));
        assert!(text.contains("0 files, 0 folders\r\nSize: 0 bytes"));

        let empty = path.join("İstanbul 🪟.data");
        fs::write(&empty, []).unwrap();
        let meta_file = fs::metadata(&empty).unwrap();
        assert!(!should_scan(&empty, &meta_file));
        let text = describe(&empty, &meta_file, None);
        assert!(
            text.starts_with("İstanbul 🪟.data\r\n\r\nKind: File\r\nSize: 0 bytes\r\nModified: ")
        );
        fs::create_dir(path.join("child")).unwrap();
        fs::write(path.join("child").join("bin"), [1; 1024]).unwrap();
        let text = describe(path, &meta, Some(&run()));
        assert!(text.contains("2 files, 1 folder\r\nSize: 1.00 KiB (1024 bytes)"));
        assert!(!text.contains("Calculating"));
        assert_eq!(size(1), "1 byte");
    }

    #[test]
    fn cancellation_and_limits_stop_enumeration_and_release_handles() {
        let fixture = Fixture::new();
        let path = &fixture.0;
        let subdir = path.join("child");
        fs::create_dir(&subdir).unwrap();
        fs::write(subdir.join("x"), [1]).unwrap();
        let cancel = AtomicBool::new(false);
        let result = scan_limited(
            path,
            &cancel,
            |s| {
                if s.folders == 1 {
                    cancel.store(true, Ordering::Release);
                }
            },
            Limits {
                update: Duration::ZERO,
                ..LIMITS
            },
        );
        assert!(result.is_none());
        assert!(scan(path, &cancel, |_| panic!("cancelled")).is_none());

        cancel.store(false, Ordering::Release);
        for limits in [
            Limits {
                entries: 1,
                ..LIMITS
            },
            Limits { depth: 1, ..LIMITS },
            Limits {
                elapsed: Duration::ZERO,
                ..LIMITS
            },
        ] {
            let result = scan_limited(path, &cancel, |_| {}, limits).unwrap();
            assert!(result.limited && result.complete);
            assert_eq!(result.files, 0);
        }
        fs::remove_file(subdir.join("x")).unwrap();
        fs::remove_dir(subdir).unwrap();
    }

    #[test]
    fn inaccessible_and_skipped_entries_are_not_reported_as_empty() {
        for attr in [
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert!(skip(attr));
        }
        let fixture = Fixture::new();
        let missing = fixture.0.join("missing");
        let mut result = scan(&missing, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(result.skipped, 1);
        result.error(io::ErrorKind::PermissionDenied.into());
        let mut text = String::new();
        result.append_to(&mut text);
        assert!(text.contains("Size: Unavailable"));
        assert!(text.contains("Skipped: 2 (access denied: 1)"));
    }

    #[test]
    fn drive_and_share_roots_use_space_instead_of_recursive_enumeration() {
        assert!(root(Path::new(r"C:\")));
        assert!(root(Path::new(r"\\server\share\")));
        assert!(!root(Path::new(r"C:\child")));
        let fixture = Fixture::new();
        let drive = fixture.0.ancestors().last().unwrap();
        let metadata = fs::metadata(&fixture.0).unwrap();
        assert!(!should_scan(drive, &metadata));
        let text = describe(drive, &metadata, None);
        assert!(text.contains("Kind: Drive\r\nFree space: "));
        assert!(text.contains("\r\nTotal space: "));
        assert!(!text.contains("Calculating"));
    }
}
