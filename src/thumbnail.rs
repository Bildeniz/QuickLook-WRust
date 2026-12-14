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
