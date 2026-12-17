//! User-initiated exports of the displayed, premultiplied BGRA thumbnail.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HWND},
        Graphics::Gdi::{BI_BITFIELDS, BITMAPV5HEADER, LCS_GM_IMAGES},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_DIBV5,
        },
        UI::{
            Controls::Dialogs::{
                CommDlgExtendedError, GetSaveFileNameW, OFN_EXPLORER, OFN_HIDEREADONLY,
                OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        },
    },
    w,
};

fn validate(width: u32, height: u32, bgra: &[u8]) -> io::Result<()> {
    if crate::thumbnail::image_size(width, height) != Some(bgra.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid image size.",
        ));
    }
    Ok(())
}

fn straight_alpha(pixels: &mut [u8], rgba: bool) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                let value = (u32::from(*channel) * 255 + alpha / 2) / alpha;
                *channel = value.min(255) as u8;
            }
        }
        if rgba {
            pixel.swap(0, 2);
        }
    }
}

fn header(width: u32, height: u32) -> BITMAPV5HEADER {
    BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: width as i32,
        bV5Height: -(height as i32),
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: width * height * 4,
        bV5RedMask: 0x00ff_0000,
        bV5GreenMask: 0x0000_ff00,
        bV5BlueMask: 0x0000_00ff,
        bV5AlphaMask: 0xff00_0000,
        bV5CSType: u32::from_be_bytes(*b"sRGB"),
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    }
}

pub(super) fn copy(owner: HWND, width: u32, height: u32, bgra: &[u8]) -> io::Result<()> {
    validate(width, height, bgra)?;
    // SAFETY: HGLOBAL provides aligned storage for the header and exact image
    // payload. The clipboard owns it only after a successful SetClipboardData.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, size_of::<BITMAPV5HEADER>() + bgra.len());
        if block.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ptr = GlobalLock(block).cast::<BITMAPV5HEADER>();
        if ptr.is_null() {
            let error = io::Error::last_os_error();
            GlobalFree(block);
            return Err(error);
        }
        ptr.write(header(width, height));
        let pixels = ptr.add(1).cast::<u8>();
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), pixels, bgra.len());
        straight_alpha(std::slice::from_raw_parts_mut(pixels, bgra.len()), false);
        GlobalUnlock(block);

        if OpenClipboard(owner) == 0 {
            let error = io::Error::last_os_error();
            GlobalFree(block);
            return Err(error);
        }
        let result = if EmptyClipboard() == 0 || SetClipboardData(CF_DIBV5.into(), block).is_null()
        {
            let error = io::Error::last_os_error();
            GlobalFree(block);
            Err(error)
        } else {
            Ok(())
        };
        CloseClipboard();
        result
    }
}

fn destination(owner: HWND) -> io::Result<Option<PathBuf>> {
    let mut name = vec![0u16; 32_768];
    for (unit, ch) in name.iter_mut().zip("Preview.png".encode_utf16()) {
        *unit = ch;
    }
    let mut options = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrTitle: w!("Save preview as PNG"),
        lpstrFilter: w!("PNG image (*.png)\0*.png\0"),
        nFilterIndex: 1,
        lpstrDefExt: w!("png"),
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: the owner and UTF-16 buffers remain live throughout the modal call.
    if unsafe { GetSaveFileNameW(&mut options) } == 0 {
        // SAFETY: read the status on the same thread as the failed dialog.
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog failed ({code:#x}).")))
        };
    }
    let length = name
        .iter()
        .position(|&ch| ch == 0)
        .ok_or_else(|| io::Error::other("Invalid save path."))?;
    let path = PathBuf::from(OsString::from_wide(&name[..length]));
    // Never change the destination after the native overwrite check.
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a .png file.",
        ));
    }
    Ok(Some(path))
}

fn encode(output: impl Write, width: u32, height: u32, mut pixels: Vec<u8>) -> io::Result<()> {
    straight_alpha(&mut pixels, true);
    let mut encoder = png::Encoder::new(output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(())
}

fn export(path: &Path, width: u32, height: u32, pixels: Vec<u8>) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let staged = path.with_file_name(format!(
        ".quicklook-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Leave an existing destination intact if encoding or writing fails.
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staged)?;
    let result = encode(file, width, height, pixels).and_then(|()| fs::rename(&staged, path));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

static SAVING: AtomicBool = AtomicBool::new(false);
struct SaveSlot;

impl Drop for SaveSlot {
    fn drop(&mut self) {
        SAVING.store(false, Ordering::Release);
    }
}

pub(super) fn save(owner: HWND, width: u32, height: u32, bgra: &[u8]) -> io::Result<()> {
    validate(width, height, bgra)?;
    if SAVING.swap(true, Ordering::AcqRel) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "A preview is being saved.",
        ));
    }
    let slot = SaveSlot;
    let Some(path) = destination(owner)? else {
        return Ok(());
    };
    let pixels = bgra.to_vec();
    thread::Builder::new()
        .name("quicklook-save-png".into())
        .spawn(move || {
            let _slot = slot;
            if export(&path, width, height, pixels).is_err() {
                // SAFETY: static text, no borrowed window handle. The original preview
                // may have closed or switched while the save was in progress.
                unsafe {
                    MessageBoxW(
                        null_mut(),
                        w!("Could not save the PNG. Check the destination and try again."),
                        w!("Rusty Quicklook"),
                        MB_OK | MB_ICONERROR,
                    );
                }
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_images_are_rejected_before_opening_any_ui() {
        for (w, h) in [(0, 0), (513, 1), (1, 513), (u32::MAX, u32::MAX), (1, 1)] {
            assert!(validate(w, h, &[]).is_err());
        }
        assert!(validate(1, 1, &[0; 4]).is_ok());
    }

    #[test]
    fn dib_is_top_down_bgra_with_an_explicit_alpha_mask() {
        let dib = header(1, 2);
        assert_eq!(dib.bV5Size, 124);
        assert_eq!(dib.bV5Height, -2);
        assert_eq!(dib.bV5SizeImage, 8);
        assert_eq!(dib.bV5AlphaMask, 0xff00_0000);
        let mut pixels = [64, 32, 128, 128, 255, 255, 255, 0];
        straight_alpha(&mut pixels, false);
        assert_eq!(pixels, [128, 64, 255, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn png_round_trip_preserves_order_and_transparency() {
        let mut encoded = vec![];
        encode(&mut encoded, 1, 2, vec![10, 20, 30, 255, 64, 32, 128, 128]).unwrap();
        let mut decoder = png::Decoder::new(io::Cursor::new(encoded))
            .read_info()
            .unwrap();
        let mut output = [0; 8];
        let frame = decoder.next_frame(&mut output).unwrap();
        assert_eq!((frame.width, frame.height), (1, 2));
        assert_eq!(output, [30, 20, 10, 255, 255, 64, 128, 128]);
    }

    #[test]
    fn failed_export_preserves_existing_file_and_cleans_up_staging() {
        let dir = std::env::temp_dir().join(format!("wrust-export-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Türkçe image.png");
        fs::write(&path, b"original").unwrap();
        assert!(export(&path, 1, 1, vec![]).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        export(&path, 1, 1, vec![0, 0, 0, 255]).unwrap();
        assert!(fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        fs::remove_file(&path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
