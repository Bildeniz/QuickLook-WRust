//! The GUI owns only validated pixels. Keep the original alpha for copy and
//! export, and composite a display surface only when the background changes.
use super::{Bitmap, COPY_IMAGE, FIT, INVERT, SAVE_IMAGE, WindowState, ZOOM_IN, ZOOM_OUT, scaled};
use crate::windows::image_actions;
use std::{ptr::null, rc::Rc};
use windows_sys::{
    Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, COLOR_WINDOW, DC_BRUSH, DIB_RGB_COLORS, FillRect,
            GetStockObject, GetSysColor, HALFTONE, InvalidateRect, RestoreDC, SRCCOPY, SaveDC,
            SetBrushOrgEx, SetDCBrushColor, SetStretchBltMode, StretchDIBits,
        },
        UI::{
            Controls::DRAWITEMSTRUCT,
            WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        },
    },
    w,
};

pub(super) struct Picture {
    source: Rc<Bitmap>,
    background: Option<u32>,
    pixels: Vec<u8>,
    pub(super) inverted: bool,
    zoom: f32,
}

impl Picture {
    pub(super) fn new(bitmap: Bitmap) -> Option<Self> {
        if !crate::thumbnail::valid_pixels(bitmap.width, bitmap.height, bitmap.bgra.len()) {
            return None;
        }
        Some(Self {
            source: Rc::new(bitmap),
            background: None,
            pixels: vec![],
            inverted: false,
            zoom: 1.0,
        })
    }

    fn invert(&mut self) {
        let source = Rc::get_mut(&mut self.source);
        if let Some(bitmap) = source {
            for pixel in bitmap.bgra.as_chunks_mut::<4>().0 {
                for channel in 0..3 {
                    pixel[channel] = pixel[3].saturating_sub(pixel[channel]);
                }
            }
            self.inverted = !self.inverted;
            self.background = None;
        }
    }

    fn composite(&mut self, background: u32) {
        if self.background == Some(background) {
            return;
        }
        self.pixels.clone_from(&self.source.bgra);
        let [red, green, blue, _] = background.to_le_bytes();
        for pixel in self.pixels.as_chunks_mut::<4>().0 {
            let transparent = u16::from(255 - pixel[3]);
            for (channel, base) in pixel.iter_mut().zip([blue, green, red]) {
                *channel =
                    channel.saturating_add(((u16::from(base) * transparent + 127) / 255) as u8);
            }
            pixel[3] = 255;
        }
        self.background = Some(background);
    }
}

pub(super) fn has_thumbnail(state: &WindowState) -> bool {
    state
        .picture
        .borrow()
        .as_ref()
        .is_some_and(|p| p.source.thumbnail)
}

pub(super) fn command(state: &WindowState, command: usize) {
    let image = {
        let mut picture = state.picture.borrow_mut();
        let Some(p) = picture.as_mut().filter(|p| p.source.thumbnail) else {
            return;
        };
        match command {
            ZOOM_IN => p.zoom = (p.zoom * 1.25).min(8.0),
            ZOOM_OUT => p.zoom = (p.zoom / 1.25).max(0.125),
            FIT => p.zoom = 1.0,
            INVERT => p.invert(),
            COPY_IMAGE | SAVE_IMAGE => (),
            _ => return,
        }
        Rc::clone(&p.source)
    };
    // Do not hold a RefCell borrow over the modal file dialog.
    let hwnd = state.hwnd.get();
    let result = match command {
        COPY_IMAGE => image_actions::copy(hwnd, image.width, image.height, &image.bgra),
        SAVE_IMAGE => image_actions::save(hwnd, image.width, image.height, &image.bgra),
        _ => {
            // SAFETY: the active preview owns this child.
            unsafe { InvalidateRect(state.controls.get().art, null(), 0) };
            Ok(())
        }
    };
    if result.is_err() {
        // SAFETY: strings have static lifetime and the window is owned by this thread.
        unsafe {
            MessageBoxW(
                hwnd,
                w!("The image could not be copied or saved."),
                w!("QuickLook-WRust"),
                MB_OK | MB_ICONERROR,
            )
        };
    }
}

pub(super) fn bounds(state: &WindowState, x: i32, y: i32, w: i32, h: i32) -> (RECT, RECT) {
    let rect = |x, y, w: i32, h: i32| RECT {
        left: x,
        top: y,
        right: x + w.max(0),
        bottom: y + h.max(0),
    };
    let image = state.picture.borrow();
    let Some(p) = image.as_ref() else {
        return (RECT::default(), rect(x, y, w, h));
    };
    let px = |v| scaled(v, state.dpi.get());
    let gap = px(12);
    if p.source.thumbnail && w < px(520) && h >= px(240) {
        let split = h - px(122);
        return (rect(x, y, w, split - gap), rect(x, y + split, w, h - split));
    }
    let group = if p.source.thumbnail {
        w
    } else {
        w.min(px(470))
    };
    let left = x + (w - group) / 2;
    let icon_width = if p.source.thumbnail {
        group * 3 / 5
    } else {
        (group / 3).min(px(135))
    };
    let height = h.min(px(142));
    let top = y + (h - height) / 2;
    (
        rect(left, y, icon_width, h),
        rect(
            left + icon_width + gap,
            top,
            group - icon_width - gap,
            height,
        ),
    )
}

pub(super) unsafe fn paint(state: &WindowState, item: &DRAWITEMSTRUCT) {
    let mut picture = state.picture.borrow_mut();
    let Some(p) = picture.as_mut() else { return };
    let dc = item.hDC;
    let rect = item.rcItem;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w < 1 || h < 1 {
        return;
    }
    let width = p.source.width as i32;
    let height = p.source.height as i32;
    let fit = (w as f32 / width as f32).min(h as f32 / height as f32);
    let factor = if p.source.thumbnail {
        fit * p.zoom
    } else {
        fit.min(scaled(72, state.dpi.get()) as f32 / width.max(height) as f32)
    };
    let dw = (width as f32 * factor).round().max(1.0) as i32;
    let dh = (height as f32 * factor).round().max(1.0) as i32;
    let info = BITMAPINFO {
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
    // SAFETY: the owner-draw DC is borrowed for this message. The validated
    // buffer has exactly four bytes per pixel and uses a top-down row order.
    unsafe {
        let background = state
            .palette
            .get()
            .map_or_else(|| GetSysColor(COLOR_WINDOW), |p| p.canvas);
        p.composite(background);
        let saved = SaveDC(dc);
        SetDCBrushColor(dc, background);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
        StretchDIBits(
            dc,
            rect.left + (w - dw) / 2,
            rect.top + (h - dh) / 2,
            dw,
            dh,
            0,
            0,
            width,
            height,
            p.pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        if saved != 0 {
            RestoreDC(dc, saved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compositing_preserves_source_and_inversion_is_reversible() {
        let mut p = Picture::new(Bitmap {
            width: 1,
            height: 1,
            bgra: vec![12, 32, 128, 128],
            thumbnail: true,
        })
        .unwrap();
        p.composite(0xffffff);
        assert_eq!(p.pixels, [139, 159, 255, 255]);
        p.invert();
        p.composite(0);
        assert_eq!(p.pixels, [116, 96, 0, 255]);
        p.invert();
        assert_eq!(p.source.bgra, [12, 32, 128, 128]);
    }
}
