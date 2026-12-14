//! Design-file thumbnail extraction for the one-shot sandbox process.
//! No member is written to disk and the decoder never opens a path.

use super::{
    shell_art::Bitmap,
    thumbnail::{INPUT_LIMIT, MAX_EDGE},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use png::{ColorType, Decoder, Limits, Transformations};
use std::io::{Cursor, Read};
use zip::ZipArchive;

const MAX_ENTRIES: usize = 8192;
const MAX_DIRECTORY: usize = 2 * 1024 * 1024;
const MAX_PNG: usize = 12 * 1024 * 1024;
const MAX_SOURCE_EDGE: u32 = 16_384;
const MAX_PIXELS: u32 = 16 * 1024 * 1024;

pub(super) fn extract(prefix: &[u8], extension: &str) -> Option<Bitmap> {
    if prefix.len() > INPUT_LIMIT || extension.len() > 16 {
        return None;
    }
    let ext = extension.trim_start_matches('.').to_ascii_lowercase();
    if ext == "pdn" {
        return decode_png(&pdn_thumbnail(prefix)?);
    }

    let count = directory_count(prefix)?;
    let mut archive = ZipArchive::new(Cursor::new(prefix)).ok()?;
    if archive.len() != count || archive.has_duplicate_names() || archive.offset() != 0 {
        return None;
    }
    // At most two exact candidates. A damaged small preview may have a
    // second representation, but arbitrary other embedded files are ignored.
    let mut candidates = [None; 2];
    for (index, name) in archive.file_names_raw().enumerate() {
        if let Some(rank) = candidate(&ext, name) {
            candidates[rank].get_or_insert(index);
        }
    }
    candidates.into_iter().flatten().find_map(|index| {
        let mut file = archive.by_index(index).ok()?;
        let size = usize::try_from(file.size()).ok()?;
        if !file.is_file()
            || file.encrypted()
            || !(1..=MAX_PNG).contains(&size)
            || file.compressed_size() > INPUT_LIMIT as u64
        {
            return None;
        }
        let mut png = vec![0; size];
        file.read_exact(&mut png).ok()?;
        // Require both checksum verification and the exact advertised length.
        if file.read(&mut [0]).ok()? != 0 {
            return None;
        }
        decode_png(&png)
    })
}

// Bound work before the ZIP reader allocates its central-directory index.
// Ordinary, single-volume ZIP containers suffice for this thumbnail path.
fn directory_count(data: &[u8]) -> Option<usize> {
    const FOOTER: usize = 22;
    let start = data.len().saturating_sub(FOOTER + u16::MAX as usize);
    let pos = start + data[start..].windows(4).rposition(|s| s == b"PK\x05\x06")?;
    let end = data.get(pos..pos + FOOTER)?;
    let entries = u16::from_le_bytes(end[10..12].try_into().ok()?) as usize;
    let size = u32::from_le_bytes(end[12..16].try_into().ok()?) as usize;
    let offset = u32::from_le_bytes(end[16..20].try_into().ok()?) as usize;
    let comment = u16::from_le_bytes(end[20..22].try_into().ok()?) as usize;
    (end[4..8] == [0; 4]
        && end[8..10] == end[10..12]
        && (1..=MAX_ENTRIES).contains(&entries)
        && (entries * 46..=MAX_DIRECTORY).contains(&size)
        && offset.checked_add(size)? == pos
        && pos + FOOTER + comment == data.len()
        && !data[pos.saturating_sub(20)..pos].starts_with(b"PK\x06\x07"))
    .then_some(entries)
}

fn candidate(ext: &str, name: &[u8]) -> Option<usize> {
    if name.len() > 1024
        || name.contains(&0)
        || name.contains(&b'\\')
        || name
            .split(|&b| b == b'/')
            .any(|s| matches!(s, b"" | b"." | b".."))
    {
        return None;
    }
    let path = name.to_ascii_lowercase();
    match (ext, path.as_slice()) {
        ("cdr", b"previews/thumbnail.png")
        | ("fig", b"thumbnail.png")
        | ("xmind", b"thumbnails/thumbnail.png")
        | ("kra" | "xd", b"preview.png") => Some(0),
        ("kra", b"mergedimage.png") | ("xd", b"thumbnail.png") => Some(1),
        ("sketch", p) if p == b"previews/preview.png" || p.ends_with(b"/previews/preview.png") => {
            Some(0)
        }
        ("pip" | "pix", p) if p.ends_with(b".thumb.png") => Some(0),
        _ => None,
    }
}

fn pdn_thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    // PDN3 begins with a 24-bit little-endian byte count for an XML header.
    // Limit the search to that header. No image layers or XML entities are read.
    let [b'P', b'D', b'N', b'3', a, b, c, rest @ ..] = data else {
        return None;
    };
    let size = u32::from_le_bytes([*a, *b, *c, 0]) as usize;
    if size > 1024 * 1024 {
        return None;
    }
    let header = std::str::from_utf8(rest.get(..size)?).ok()?;
    let (_, tag) = header.split_once("<thumb")?;
    let (tag, _) = tag.split_once('>')?;
    if !tag.starts_with(char::is_whitespace) {
        return None;
    }
    let (at, _) = tag
        .match_indices("png")
        .find(|(at, _)| tag[..*at].ends_with(char::is_whitespace))?;
    let encoded = &tag[at + 3..];
    let encoded = encoded.trim_start().strip_prefix('=')?.trim_start();
    let quote = encoded.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let (payload, _) = encoded[1..].split_once(quote)?;
    STANDARD.decode(payload).ok()
}

fn decode_png(bytes: &[u8]) -> Option<Bitmap> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_limits(Limits {
        bytes: 8 * 1024 * 1024,
    });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let header = decoder.read_header_info().ok()?;
    let (w, h) = (header.width, header.height);
    let longest = w.max(h);
    if w == 0 || h == 0 || longest > MAX_SOURCE_EDGE || w.checked_mul(h)? > MAX_PIXELS {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    if reader.info().animation_control.is_some() {
        return None;
    }
    let len = reader.output_buffer_size()?;
    if len > (MAX_PIXELS as usize) * 4 {
        return None;
    }
    let mut pixels = vec![0; len];
    let frame = reader.next_frame(&mut pixels).ok()?;
    reader.finish().ok()?;
    let channels = frame.color_type.samples();
    if frame.width != w
        || frame.height != h
        || frame.bit_depth != png::BitDepth::Eight
        || frame.color_type == ColorType::Indexed
        || pixels.len() != (w * h) as usize * channels
    {
        return None;
    }

    let scaled = |n: u32| ((n * MAX_EDGE + longest / 2) / longest).clamp(1, n);
    let (width, height) = (scaled(w), scaled(h));
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    // Average in premultiplied space so hidden RGB under transparent pixels
    // cannot bleed into visible pixels when making a smaller preview.
    for y in 0..height {
        let rows = y * h / height..(y + 1) * h / height;
        for x in 0..width {
            let cols = x * w / width..(x + 1) * w / width;
            let count = (cols.len() * rows.len()) as u32;
            let mut sum = [0u32; 4];
            for row in rows.clone() {
                let from = ((row * w + cols.start) as usize) * channels;
                let to = ((row * w + cols.end) as usize) * channels;
                for pixel in pixels[from..to].chunks_exact(channels) {
                    let (r, g, b, a) = match *pixel {
                        [l] => (l, l, l, 255),
                        [l, a] => (l, l, l, a),
                        [r, g, b] => (r, g, b, 255),
                        [r, g, b, a] => (r, g, b, a),
                        _ => return None,
                    };
                    let a = u32::from(a);
                    sum[0] += u32::from(b) * a;
                    sum[1] += u32::from(g) * a;
                    sum[2] += u32::from(r) * a;
                    sum[3] += 255 * a;
                }
            }
            let denominator = 255 * count;
            bgra.extend(sum.map(|value| ((value + denominator / 2) / denominator) as u8));
        }
    }
    Some(Bitmap {
        width,
        height,
        bgra,
        thumbnail: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut data = vec![];
        let mut encoder = png::Encoder::new(&mut data, width, height);
        encoder.set_color(ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        data
    }

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, contents) in files {
            zip.start_file(name, options).unwrap();
            zip.write_all(contents).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn extracts_only_expected_design_members_and_premultiplies_alpha() {
        let png = rgba(1, 1, &[255, 64, 0, 128]);
        for (extension, path) in [
            ("cdr", "Previews/Thumbnail.png"),
            (".FIG", "thumbnail.png"),
            ("kra", "mergedimage.png"),
            ("kra", "preview.png"),
            ("pip", "design/1.thumb.png"),
            ("pix", "1.thumb.png"),
            ("sketch", "Previews/Preview.png"),
            ("xd", "preview.png"),
            ("xd", "thumbnail.png"),
            ("xmind", "Thumbnails/thumbnail.png"),
        ] {
            let zip = archive(&[("unrelated.png", &png), (path, &png)]);
            let bitmap = extract(&zip, extension).expect(path);
            assert_eq!((bitmap.width, bitmap.height), (1, 1));
            assert_eq!(bitmap.bgra, [0, 32, 128, 128]);
        }
        let zip = archive(&[("unrelated.png", &png), ("../thumbnail.png", &png)]);
        assert!(extract(&zip, "fig").is_none());
        let zip = archive(&[("preview.png", b"broken"), ("thumbnail.png", &png)]);
        assert!(extract(&zip, "xd").is_some());
        assert!(extract(&zip, "cdr").is_none());
        assert!(extract(&zip, "other").is_none());
    }

    #[test]
    fn paint_dot_net_reads_only_the_declared_header() {
        let png = rgba(1, 1, &[4, 8, 12, 255]);
        let xml = format!(
            "<pdnImage><custom><thumb png=\"{}\" /></custom></pdnImage>",
            STANDARD.encode(png)
        );
        let mut pdn = b"PDN3".to_vec();
        pdn.extend_from_slice(&(xml.len() as u32).to_le_bytes()[..3]);
        pdn.extend_from_slice(xml.as_bytes());
        assert_eq!(extract(&pdn, "pdn").unwrap().bgra, [12, 8, 4, 255]);
        pdn[4..7].fill(0);
        assert!(extract(&pdn, "pdn").is_none());
        pdn[4..7].fill(255);
        assert!(extract(&pdn, "pdn").is_none());
        assert!(extract(b"PDN3", "pdn").is_none());
    }

    #[test]
    fn fits_large_thumbnails_and_preserves_alpha_on_edges() {
        let source = [255, 0, 0, 255, 0, 255, 0, 0].repeat(2048);
        let reduced = decode_png(&rgba(1024, 4, &source)).unwrap();
        assert_eq!((reduced.width, reduced.height), (512, 2));
        assert_eq!(reduced.bgra, [0, 0, 128, 128].repeat(512 * 2));
    }

    #[test]
    fn rejects_oversize_declarations_and_truncated_archives() {
        let png = rgba(1, 1, &[0; 4]);
        let zip = archive(&[("thumbnail.png", &png)]);
        assert!(extract(&zip[..zip.len() - 1], "fig").is_none());
        let end = zip.len() - 22;
        let mut inflated = zip.clone();
        let directory = u32::from_le_bytes(zip[end + 16..end + 20].try_into().unwrap()) as usize;
        inflated[directory + 24..directory + 28]
            .copy_from_slice(&(MAX_PNG as u32 + 1).to_le_bytes());
        assert!(extract(&inflated, "fig").is_none());
        let mut malformed = zip;
        malformed[end + 8..end + 12].fill(0xff);
        assert!(extract(&malformed, "fig").is_none());
        let width = MAX_SOURCE_EDGE + 1;
        assert!(decode_png(&rgba(width, 1, &vec![0; 4 * width as usize])).is_none());
        assert!(decode_png(&png[..png.len() / 2]).is_none());
    }
}
