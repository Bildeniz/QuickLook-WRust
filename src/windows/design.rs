//! Host half of the private thumbnail channel. Untrusted archive and image
//! decoding runs in the bundled isolated worker, never on the UI thread.
use super::{sandbox, shell_art::Bitmap};
use crate::thumbnail::{FORMATS, INPUT_LIMIT, valid_pixels};
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    FORMATS
        .iter()
        .copied()
        .find(|item| item.eq_ignore_ascii_case(ext))
}

pub(super) fn load(path: &Path, size: u64, cancel: &AtomicBool) -> Option<Bitmap> {
    let ext = extension(path)?;
    if size == 0 || size > INPUT_LIMIT as u64 || cancel.load(Ordering::Acquire) {
        return None;
    }
    let worker = std::env::current_exe()
        .ok()?
        .with_file_name("rusty-quicklook-thumbnail.exe");
    let mut exe = Vec::new();
    File::open(worker)
        .ok()?
        .take(sandbox::MAX_EXECUTABLE_BYTES as u64 + 1)
        .read_to_end(&mut exe)
        .ok()?;
    if exe.is_empty() || exe.len() > sandbox::MAX_EXECUTABLE_BYTES {
        return None;
    }
    let mut file = File::open(path).ok()?.take(size + 1);
    let mut request = Vec::with_capacity(size as usize + ext.len() + 2);
    request.extend_from_slice(ext.as_bytes());
    request.push(0);
    let mut buffer = [0; 32 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..count]);
    }
    if request.len() != size as usize + ext.len() + 1 {
        return None;
    }
    parse(sandbox::run_thumbnail(&exe, request, cancel).ok()?)
}

fn parse(mut bytes: Vec<u8>) -> Option<Bitmap> {
    let width = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    if !valid_pixels(width, height, bytes.len() - 8) {
        return None;
    }
    bytes.drain(..8);
    Some(Bitmap {
        width,
        height,
        bgra: bytes,
        thumbnail: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_pixels_require_exact_bounds_and_length() {
        let valid = vec![1, 0, 0, 0, 1, 0, 0, 0, 12, 34, 56, 255];
        for len in 0..valid.len() {
            assert!(parse(valid[..len].to_vec()).is_none());
        }
        assert!(parse(vec![255; 12]).is_none());
        assert_eq!(parse(valid).unwrap().bgra, [12, 34, 56, 255]);
        assert_eq!(extension(Path::new("one.KRA")), Some("kra"));
        assert!(extension(Path::new("one.kra.txt")).is_none());
    }
}
