//! Shared private protocol for the bundled design thumbnail decoder.
pub const INPUT_LIMIT: usize = 32 * 1024 * 1024;
pub const MAX_EDGE: u32 = 512;
pub const FORMATS: &[&str] = &[
    "cdr", "fig", "kra", "pdn", "pip", "pix", "sketch", "xd", "xmind",
];

pub fn valid_pixels(width: u32, height: u32, bytes: usize) -> bool {
    (1..=MAX_EDGE).contains(&width)
        && (1..=MAX_EDGE).contains(&height)
        && bytes == (width * height * 4) as usize
}

// Image replies contain eight little-endian u32 fields and a delay per frame.
pub const IMAGES: &[&str] = &[
    "png", "apng", "jpg", "jpeg", "jfif", "jpe", "gif", "webp", "bmp", "ico", "tif", "tiff", "pnm",
    "pbm", "pgm", "ppm", "pam", "tga", "hdr", "qoi", "dds", "ff", "svg", "dng", "cr2", "cr3",
    "nef", "arw", "raf", "rw2", "orf", "pef", "srw",
];
pub const FRAME_LIMIT: usize = 120;
pub const PIXEL_LIMIT: u64 = 4096 * 2160;
pub const SOURCE_LIMIT: u64 = 36_000_000;
pub const OUTPUT_LIMIT: usize = 36 * 1024 * 1024;
pub fn image_size(w: u32, h: u32) -> Option<usize> {
    let pixels = u64::from(w) * u64::from(h);
    (w.max(h) <= 16384 && (1..=PIXEL_LIMIT).contains(&pixels)).then(|| pixels as usize * 4)
}
