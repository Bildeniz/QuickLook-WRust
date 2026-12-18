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

use crate::windows::design::Image;
use std::collections::VecDeque;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
        Shell::DefSubclassProc,
        WindowsAndMessaging::*,
    },
};

pub(super) struct Picture {
    full: bool,
    opaque: bool,
    frames: VecDeque<(u32, Rc<Bitmap>)>,
    delay: u32,
    loops: u32,
    frame: usize,
    pub(super) playing: bool,
    pan: (i32, i32),
    drag: Option<(i32, i32)>,
    pub(super) light: bool,

    source: Rc<Bitmap>,
    background: Option<u32>,
    pixels: Vec<u8>,
    pub(super) inverted: bool,
    zoom: f32,
}

impl Picture {
    pub(super) fn new(bitmap: Bitmap) -> Option<Self> {
        if crate::thumbnail::image_size(bitmap.width, bitmap.height) != Some(bitmap.bgra.len()) {
            return None;
        }
        Some(Self {
            full: false,
            opaque: false,
            frames: VecDeque::new(),
            delay: 0,
            loops: 0,
            frame: 0,
            playing: false,
            pan: (0, 0),
            drag: None,
            light: false,
            source: Rc::new(bitmap),
            background: None,
            pixels: vec![],
            inverted: false,
            zoom: 1.0,
        })
    }

    pub(super) fn image(image: Image) -> Option<Self> {
        let mut frames = image.frames.into_iter();
        let (delay, first) = frames.next()?;
        let mut p = Self::new(first)?;
        p.full = true;
        p.opaque = image.opaque;
        p.frames = frames.map(|(ms, b)| (ms, Rc::new(b))).collect();
        p.delay = delay;
        p.loops = image.loops;
        let mut motion = 0i32;
        // SAFETY: Windows writes a BOOL to the local variable.
        unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut motion).cast(), 0);
        }
        p.playing = !p.frames.is_empty() && motion != 0;
        Some(p)
    }
    pub(super) fn animated(&self) -> bool {
        !self.frames.is_empty()
    }
    fn advance(&mut self) {
        if self.frame == self.frames.len() {
            if self.loops == 1 {
                self.loops = 0;
                self.playing = false;
                return;
            }
            self.loops = self.loops.saturating_sub(1);
            self.frame = 0;
        } else {
            self.frame += 1
        }
        if let Some((delay, source)) = self.frames.pop_front() {
            self.frames
                .push_back((self.delay, std::mem::replace(&mut self.source, source)));
            self.delay = delay;
            self.background = None;
        }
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
            FIT => {
                p.zoom = 1.0;
                p.pan = (0, 0);
            }
            20 if p.animated() => p.playing = !p.playing,
            21 if p.full => {
                p.light = !p.light;
                p.background = None;
            }
            INVERT if !p.animated() => p.invert(),
            COPY_IMAGE | SAVE_IMAGE => (),
            _ => return,
        }
        Rc::clone(&p.source)
    };
    if command == 20 {
        schedule(state);
    }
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
                w!("Rusty Quicklook"),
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
    if p.full {
        return (rect(x, y, w, h), RECT::default());
    }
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
        let background = if p.light { 0xffffff } else { background };
        if !p.opaque {
            p.composite(background);
        }
        let dx = ((dw - w) / 2).max(0);
        let dy = ((dh - h) / 2).max(0);
        p.pan = (p.pan.0.clamp(-dx, dx), p.pan.1.clamp(-dy, dy));
        let saved = SaveDC(dc);
        SetDCBrushColor(dc, background);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
        let paint = || {
            StretchDIBits(
                dc,
                rect.left + (w - dw) / 2 + p.pan.0,
                rect.top + (h - dh) / 2 + p.pan.1,
                dw,
                dh,
                0,
                0,
                width,
                height,
                if p.opaque {
                    p.source.bgra.as_ptr()
                } else {
                    p.pixels.as_ptr()
                }
                .cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        // Some display drivers reject high-quality scaling. Retry the
        // same source and destination with the driver's basic stretch mode.
        if matches!(paint(), 0 | -1) {
            SetStretchBltMode(dc, windows_sys::Win32::Graphics::Gdi::COLORONCOLOR);
            paint();
        }
        if saved != 0 {
            RestoreDC(dc, saved);
        }
    }
}

pub(super) fn full(state: &WindowState) -> bool {
    state.picture.borrow().as_ref().is_some_and(|p| p.full)
}

pub(super) fn schedule(state: &WindowState) {
    let hwnd = state.hwnd.get();
    let id = state.animation.get();
    // SAFETY: timers are scoped to this UI-owned HWND. Use a fresh ID for
    // each arm so queued ticks from replaced or paused images cannot advance it.
    unsafe {
        if id != 0 {
            KillTimer(hwnd, id);
        }
        let next = id.wrapping_add(1).max(1);
        state.animation.set(next);
        if let Some(p) = state.picture.borrow().as_ref().filter(|p| p.playing) {
            SetTimer(hwnd, next, p.delay, None);
        }
    }
}

pub(super) fn tick(state: &WindowState, id: usize) {
    if state.animation.get() != id {
        return;
    }
    if let Some(p) = state.picture.borrow_mut().as_mut().filter(|p| p.playing) {
        // SAFETY: WM_TIMER runs on the owning preview thread.
        unsafe {
            if IsIconic(state.hwnd.get()) == 0 {
                p.advance();
                InvalidateRect(state.controls.get().art, null(), 0);
            }
        }
    }
    schedule(state);
}

pub(super) unsafe extern "system" fn mouse(
    hwnd: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _id: usize,
    _data: usize,
) -> isize {
    // SAFETY: installed only on the preview's own artwork child. The parent
    // clears its state pointer on destruction. Capture may dispatch synchronously.
    unsafe {
        let parent = GetParent(hwnd);
        let state = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const WindowState;
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_NCHITTEST
        ) && let Some(state) = state.as_ref()
            && has_thumbnail(state)
        {
            let pos = (l as i16 as i32, (l >> 16) as i16 as i32);
            match msg {
                WM_NCHITTEST => return HTCLIENT as isize,
                WM_LBUTTONDOWN => {
                    if let Some(p) = state.picture.borrow_mut().as_mut() {
                        p.drag = Some(pos)
                    }
                    SetCapture(hwnd);
                }
                WM_MOUSEMOVE => {
                    if let Some(p) = state.picture.borrow_mut().as_mut()
                        && let Some(prev) = p.drag
                    {
                        p.pan.0 += pos.0 - prev.0;
                        p.pan.1 += pos.1 - prev.1;
                        p.drag = Some(pos);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                _ => {
                    if let Some(p) = state.picture.borrow_mut().as_mut() {
                        p.drag = None
                    }
                    if msg == WM_LBUTTONUP {
                        ReleaseCapture();
                    }
                }
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_ignores_stale_ticks_and_resets_pan() {
        use super::super::{PreviewOptions, PreviewWindow};
        let (tx, _) = std::sync::mpsc::channel();
        let ui = PreviewWindow::create(0, 2, tx, PreviewOptions::default()).unwrap();
        let image = || Image {
            frames: [0, 255]
                .into_iter()
                .map(|c| {
                    (
                        120,
                        Bitmap {
                            width: 1,
                            height: 1,
                            thumbnail: true,
                            bgra: vec![c, 0, 0, 255],
                        },
                    )
                })
                .collect(),
            metadata: String::new(),
            loops: 0,
            opaque: true,
        };
        ui.set_picture(None, false, Some(image()));
        let old = ui.state.animation.get();
        command(&ui.state, ZOOM_IN);
        let art = ui.state.controls.get().art;
        // SAFETY: the hidden fixture owns this child and dispatches synchronously.
        unsafe {
            SendMessageW(art, WM_LBUTTONDOWN, 1, 0);
            SendMessageW(art, WM_MOUSEMOVE, 1, 12 | (8 << 16));
            SendMessageW(art, WM_LBUTTONUP, 0, 0);
        }
        assert_eq!(ui.state.picture.borrow().as_ref().unwrap().pan, (12, 8));
        command(&ui.state, FIT);
        assert_eq!(ui.state.picture.borrow().as_ref().unwrap().pan, (0, 0));
        ui.set_picture(None, false, Some(image()));
        ui.state.picture.borrow_mut().as_mut().unwrap().playing = true;
        tick(&ui.state, old);
        assert_eq!(ui.state.picture.borrow().as_ref().unwrap().frame, 0);
    }

    #[test]
    fn finite_playback_stops_on_last_frame() {
        let bitmap = |c| Bitmap {
            width: 1,
            height: 1,
            thumbnail: true,
            bgra: vec![0, 0, c, 255],
        };
        let mut p = Picture::new(bitmap(0)).unwrap();
        p.frames.push_back((120, Rc::new(bitmap(255))));
        p.delay = 30;
        p.playing = true;
        p.loops = 2;
        p.advance();
        assert_eq!((p.delay, p.source.bgra[2]), (120, 255));
        p.advance();
        assert_eq!((p.delay, p.source.bgra[2]), (30, 0));
        p.advance();
        p.advance();
        assert!(!p.playing);
        assert_eq!(p.source.bgra[2], 255);
    }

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
