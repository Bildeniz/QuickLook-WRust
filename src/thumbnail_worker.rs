//! One-shot decoder. Only the file extension and bounded file bytes enter this process.
use std::io::{self, Read, Write};

#[path = "windows/embedded.rs"]
mod embedded;
mod raster;
mod thumbnail;
mod unpack;

mod shell_art {
    pub struct Bitmap {
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
        pub thumbnail: bool,
    }
}

fn main() -> io::Result<()> {
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take((thumbnail::INPUT_LIMIT + 17) as u64)
        .read_to_end(&mut request)?;
    let Some(end) = request.iter().take(16).position(|byte| *byte == 0) else {
        return Ok(());
    };
    let ext = std::str::from_utf8(&request[..end]).unwrap_or_default();
    let data = &request[end + 1..];
    if data.len() <= thumbnail::INPUT_LIMIT && rusty_quicklook::archive::FORMATS.contains(&ext) {
        if let Some(reply) = unpack::list(data, ext) {
            io::stdout().lock().write_all(&reply)?;
        }
        return Ok(());
    }
    if data.len() <= thumbnail::INPUT_LIMIT && thumbnail::IMAGES.contains(&ext) {
        if let Some(image) = raster::decode(data, ext) {
            image.write(io::stdout().lock())?;
        }
        return Ok(());
    }
    if !thumbnail::FORMATS.contains(&ext) || data.len() > thumbnail::INPUT_LIMIT {
        return Ok(());
    }
    if let Some(image) = embedded::extract(data, ext)
        && image.thumbnail
        && thumbnail::valid_pixels(image.width, image.height, image.bgra.len())
    {
        let mut out = io::stdout().lock();
        out.write_all(&image.width.to_le_bytes())?;
        out.write_all(&image.height.to_le_bytes())?;
        out.write_all(&image.bgra)?;
    }
    Ok(())
}
