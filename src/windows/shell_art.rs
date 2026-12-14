//! A content worker owns the COM apartment and all native handles. Only bounded
//! top-down, premultiplied BGRA pixels leave this module.

use std::{os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows::{
    Win32::{
        Foundation::SIZE,
        UI::Shell::{
            IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_INCACHEONLY,
            SIIGBF_THUMBNAILONLY,
        },
    },
    core::PCWSTR,
};
use windows_sys::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{
        Shell::{
            SHFILEINFOW, SHGFI_ICON, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGetFileInfoW,
            SHGetStockIconInfo, SHSTOCKICONID, SHSTOCKICONINFO, SIID_DOCNOASSOC, SIID_DRIVEFIXED,
            SIID_FOLDER,
        },
        WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
    },
};

const MAX_SIDE: i32 = 512;

pub(super) struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub thumbnail: bool,
}

/// For offline or inaccessible items even creating a shell item can invoke the
/// provider. Use stock artwork without passing the path to any Shell function.
pub(super) fn load(path: &Path, folder: bool, cached_only: bool) -> Option<Bitmap> {
    // SAFETY: called synchronously on a worker. S_OK and S_FALSE each require
    // one CoUninitialize, after the temporary shell interfaces have been dropped.
    let status = unsafe {
        CoInitializeEx(
            null_mut(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if status < 0 {
        return None;
    }
    let result = artwork(path, folder, cached_only);
    // SAFETY: balances the successful initialization above on the same thread.
    unsafe { CoUninitialize() };
    result
}

fn artwork(path: &Path, folder: bool, cached_only: bool) -> Option<Bitmap> {
    if !cached_only {
        if let Some(image) = cached_thumbnail(path) {
            return Some(image);
        }
        if !folder && let Some(image) = association_icon(path) {
            return Some(image);
        }
    }
    let stock = if !folder {
        SIID_DOCNOASSOC
    } else if path.has_root() && path.parent().is_none() {
        SIID_DRIVEFIXED
    } else {
        SIID_FOLDER
    };
    stock_icon(stock)
}

fn cached_thumbnail(path: &Path) -> Option<Bitmap> {
    if !path.is_absolute() {
        return None;
    }
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the absolute filesystem path is NUL terminated. Cache-only
    // retrieval does not ask the Shell to run a thumbnail extractor on a miss.
    let handle = unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        factory
            .GetImage(
                SIZE {
                    cx: MAX_SIDE,
                    cy: MAX_SIDE,
                },
                SIIGBF_INCACHEONLY | SIIGBF_THUMBNAILONLY,
            )
            .ok()?
    };
    let mut image = OwnedBitmap(handle.0).read()?;
    image.thumbnail = true;
    image.normalize_alpha(None);
    Some(image)
}

fn association_icon(path: &Path) -> Option<Bitmap> {
    let extension = path.extension()?.to_str()?;
    if extension.is_empty()
        || extension.len() > 32
        || !extension
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'+'))
    {
        return None;
    }
    // Query the file type, never a per-file executable or a shortcut target.
    let suffix: Vec<_> = format!(".{extension}\0").encode_utf16().collect();
    let mut info = SHFILEINFOW::default();
    // SAFETY: the suffix and output buffer live through the call. USEFILEATTRIBUTES
    // instructs Windows to use the supplied attributes without looking up a file.
    let ok = unsafe {
        SHGetFileInfoW(
            suffix.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_ICON,
        )
    };
    if ok == 0 {
        return None;
    }
    take_icon(info.hIcon)
}

fn stock_icon(kind: SHSTOCKICONID) -> Option<Bitmap> {
    let mut info = SHSTOCKICONINFO {
        cbSize: size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the initialized buffer has the requested size. We own the returned icon.
    if unsafe { SHGetStockIconInfo(kind, SHGSI_ICON, &mut info) } < 0 {
        return None;
    }
    take_icon(info.hIcon)
}

fn take_icon(icon: HICON) -> Option<Bitmap> {
    if icon.is_null() {
        return None;
    }
    let mut info = ICONINFO::default();
    // SAFETY: both Shell functions return an owned HICON. GetIconInfo gives
    // us independent copies of the color and mask bitmaps on success.
    let ok = unsafe {
        let ok = GetIconInfo(icon, &mut info);
        DestroyIcon(icon);
        ok
    };
    if ok == 0 {
        return None;
    }
    let mask = OwnedBitmap(info.hbmMask);
    let mut image = OwnedBitmap(info.hbmColor).read()?;
    image.normalize_alpha(Some(&mask));
    Some(image)
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this handle is owned and was never selected into a DC.
            unsafe { DeleteObject(self.0) };
        }
    }
}

impl OwnedBitmap {
    fn read(&self) -> Option<Bitmap> {
        if self.0.is_null() {
            return None;
        }
        let mut native = BITMAP::default();
        let size = size_of::<BITMAP>() as i32;
        // SAFETY: the caller owns a live HBITMAP. The buffer is exactly size bytes.
        let copied = unsafe { GetObjectW(self.0, size, (&raw mut native).cast()) };
        if copied != size {
            return None;
        }
        let (width, height) = (native.bmWidth, native.bmHeight);
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0; (width * height * 4) as usize];
        // SAFETY: each 32-bit scanline is DWORD aligned. Negative height requests
        // top-down output. The memory DC is destroyed even on a failed read.
        let lines = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let lines = GetDIBits(
                dc,
                self.0,
                0,
                height as u32,
                bgra.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            DeleteDC(dc);
            lines
        };
        (lines == height).then_some(Bitmap {
            width: width as u32,
            height: height as u32,
            bgra,
            thumbnail: false,
        })
    }
}

impl Bitmap {
    fn normalize_alpha(&mut self, mask: Option<&OwnedBitmap>) {
        let pixels = self.bgra.as_chunks_mut::<4>().0;
        if pixels.iter().all(|p| p[3] == 0) {
            // Legacy icons have a separate AND mask. RGB thumbnails can have
            // an unused fourth byte, in which case they are opaque.
            let mask = mask
                .and_then(OwnedBitmap::read)
                .filter(|m| m.width == self.width && m.height == self.height);
            for (index, pixel) in pixels.iter_mut().enumerate() {
                if mask.as_ref().is_some_and(|m| m.bgra[index * 4] != 0) {
                    *pixel = [0; 4];
                } else {
                    pixel[3] = 255;
                }
            }
        } else if pixels.iter().any(|p| p[..3].iter().any(|&c| c > p[3])) {
            // Some providers supply straight alpha. Avoid double multiplying
            // Shell bitmaps that are already premultiplied.
            for [blue, green, red, alpha] in pixels {
                for channel in [blue, green, red] {
                    *channel = ((u16::from(*channel) * u16::from(*alpha) + 127) / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_thumbnails_are_bounded_and_copied_top_down() {
        use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection};

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 1,
                biHeight: 2,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        // SAFETY: the positive height requests two bottom-up 32-bit rows.
        // The initialized bytes fit in the DIB and outlive the readback.
        let source = unsafe {
            let source = OwnedBitmap(CreateDIBSection(
                null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            ));
            assert!(!bits.is_null());
            bits.cast::<[u8; 8]>().write([1, 2, 3, 255, 4, 5, 6, 255]);
            source
        };
        let mut result = source.read().unwrap();
        result.normalize_alpha(None);
        assert_eq!(result.bgra, [4, 5, 6, 255, 1, 2, 3, 255]);

        // SAFETY: no initial pixel buffer, and the owned handle is released on drop.
        let wide = OwnedBitmap(unsafe { CreateBitmap(MAX_SIDE + 1, 1, 1, 32, std::ptr::null()) });
        assert!(!wide.0.is_null());
        assert!(wide.read().is_none());
    }

    #[test]
    fn stock_icons_survive_missing_or_unavailable_items() {
        for (path, folder, cached_only) in [
            (r"C:\", true, true),
            (r"C:\missing\folder", true, true),
            (r"\\offline\share\cloud.txt", false, true),
            (r"missing.file", false, false),
        ] {
            let image = load(Path::new(path), folder, cached_only).expect("shell icon");
            assert!(!image.thumbnail);
            assert!(image.width > 0 && image.height > 0);
            assert_eq!(image.bgra.len(), (image.width * image.height * 4) as usize);
            let pixels = image.bgra.as_chunks::<4>().0;
            assert!(pixels.iter().any(|p| p[3] != 0));
            assert!(pixels.iter().all(|p| p[..3].iter().all(|&c| c <= p[3])));
        }
    }

    #[test]
    fn preserves_premultiplied_pixels_and_converts_opaque_and_straight_alpha() {
        let mut image = Bitmap {
            width: 2,
            height: 1,
            bgra: vec![16, 32, 64, 0, 10, 20, 30, 0],
            thumbnail: true,
        };
        image.normalize_alpha(None);
        assert_eq!(image.bgra, [16, 32, 64, 255, 10, 20, 30, 255]);
        image.bgra = vec![64, 128, 255, 128, 1, 2, 3, 0];
        image.normalize_alpha(None);
        assert_eq!(image.bgra, [32, 64, 128, 128, 0, 0, 0, 0]);
        image.normalize_alpha(None);
        assert_eq!(image.bgra, [32, 64, 128, 128, 0, 0, 0, 0]);
    }
}
