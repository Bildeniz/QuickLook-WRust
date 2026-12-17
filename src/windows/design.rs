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
    parse(request(path, size, cancel, extension(path)?)?)
}

pub(super) fn request(path: &Path, size: u64, cancel: &AtomicBool, ext: &str) -> Option<Vec<u8>> {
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
    sandbox::run_thumbnail(&exe, request, cancel).ok()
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

pub(super) struct Image {
    pub frames: Vec<(u32, Bitmap)>,
    pub metadata: String,
    pub loops: u32,
    pub opaque: bool,
}

pub(super) fn image_ext(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    crate::thumbnail::IMAGES
        .iter()
        .copied()
        .find(|item| item.eq_ignore_ascii_case(ext))
}

pub(super) fn image(path: &Path, size: u64, cancel: &AtomicBool) -> Option<Image> {
    let ext = image_ext(path)?;
    let data = request(path, size, cancel, ext)?;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    parse_image(data, ext)
}

fn parse_image(mut bytes: Vec<u8>, ext: &str) -> Option<Image> {
    use crate::thumbnail::*;
    let mut data = bytes.as_slice();
    fn read(data: &mut &[u8]) -> Option<u32> {
        let (head, rest) = data.split_at_checked(4)?;
        *data = rest;
        Some(u32::from_le_bytes(head.try_into().ok()?))
    }
    let width = read(&mut data)?;
    let height = read(&mut data)?;
    let w = read(&mut data)?;
    let h = read(&mut data)?;
    let orientation = read(&mut data)?;
    let n = read(&mut data)? as usize;
    let loops = read(&mut data)?;
    let limited = read(&mut data)?;
    let len = image_size(width, height)?;
    if bytes.len() > OUTPUT_LIMIT
        || !(1..=FRAME_LIMIT).contains(&n)
        || data.len() != n * (len + 4)
        || !(1..=SOURCE_LIMIT).contains(&(u64::from(w) * u64::from(h)))
        || !(1..=8).contains(&orientation)
        || limited > 1
    {
        return None;
    }
    let mut frames = Vec::with_capacity(n);
    if n == 1 {
        let delay = read(&mut data)?;
        // Keep a still image in its pipe buffer rather than allocating a second surface.
        bytes.drain(..36);
        frames.push((
            delay.clamp(20, 60000),
            Bitmap {
                width,
                height,
                thumbnail: true,
                bgra: bytes,
            },
        ));
    } else {
        for _ in 0..n {
            let delay = read(&mut data)?;
            let (frame, rest) = data.split_at(len);
            frames.push((
                delay.clamp(20, 60000),
                Bitmap {
                    width,
                    height,
                    thumbnail: true,
                    bgra: frame.to_vec(),
                },
            ));
            data = rest;
        }
    }
    let opaque = frames.iter().all(|(_, bitmap)| {
        bitmap
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255)
    });
    let mut metadata = format!(
        "{} · {w} × {h} · EXIF orientation {orientation}",
        ext.to_ascii_uppercase()
    );
    if width != w || height != h {
        metadata.push_str(&format!(" · Preview {width} × {height}"))
    }
    if n > 1 {
        metadata.push_str(&format!(" · {n} frames"))
    }
    if limited == 1 {
        metadata.push_str(" · First frame only")
    }
    Some(Image {
        opaque,
        frames,
        metadata,
        loops,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_frames_require_an_exact_bounded_envelope() {
        let mut bytes: Vec<_> = [1u32, 1, 1, 1, 1, 1, 0, 0, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        bytes.extend_from_slice(&[12, 34, 56, 255]);
        assert!(parse_image(bytes.clone(), "png").unwrap().opaque);
        for i in 0..bytes.len() {
            assert!(parse_image(bytes[..i].to_vec(), "png").is_none());
        }
        for field in [0, 1, 2, 3, 4, 5, 7] {
            let mut bad = bytes.clone();
            bad[field * 4..field * 4 + 4].fill(255);
            assert!(parse_image(bad, "png").is_none());
        }
        bytes.push(0);
        assert!(parse_image(bytes, "png").is_none());
    }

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
