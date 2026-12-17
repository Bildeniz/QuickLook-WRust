//! Bounded decoding in the disposable AppContainer worker.
use crate::thumbnail::{FRAME_LIMIT, OUTPUT_LIMIT, PIXEL_LIMIT, SOURCE_LIMIT, image_size};
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader,
    codecs::{gif::GifDecoder, jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder},
    metadata::{LoopCount, Orientation},
};
use std::io::{self, Cursor, Write};

pub struct Output {
    source: (u32, u32),
    size: (u32, u32),
    orientation: Orientation,
    frames: Vec<(u32, Vec<u8>)>,
    loops: u32,
    limited: bool,
}

fn allowed((w, h): (u32, u32)) -> bool {
    w.max(h) <= 65535 && (1..=SOURCE_LIMIT).contains(&(u64::from(w) * u64::from(h)))
}

impl Output {
    fn new(source: (u32, u32), orientation: Orientation) -> Option<Self> {
        allowed(source).then(|| Self {
            source,
            size: (0, 0),
            orientation,
            frames: vec![],
            loops: 0,
            limited: false,
        })
    }

    fn push(&mut self, mut img: DynamicImage, ms: u32) -> Option<()> {
        if !allowed((img.width(), img.height())) {
            return None;
        }
        img.apply_orientation(self.orientation);
        let size = (img.width(), img.height());
        let mut img = if image_size(size.0, size.1).is_none() {
            img.thumbnail(3840, 2160)
        } else {
            img
        }
        .into_rgba8();
        if !self.frames.is_empty() && self.size != img.dimensions() {
            return None;
        }
        self.size = img.dimensions();
        for pixel in img.pixels_mut() {
            pixel.0.swap(0, 2);
            let a = u16::from(pixel[3]);
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
        self.frames.push((ms, img.into_raw()));
        Some(())
    }

    pub fn write(self, mut w: impl Write) -> io::Result<()> {
        for field in [
            self.size.0,
            self.size.1,
            self.source.0,
            self.source.1,
            self.orientation.to_exif().into(),
            self.frames.len() as u32,
            self.loops,
            self.limited.into(),
        ] {
            w.write_all(&field.to_le_bytes())?;
        }
        for (ms, pixels) in self.frames {
            w.write_all(&ms.to_le_bytes())?;
            w.write_all(&pixels)?;
        }
        Ok(())
    }
}

fn animated<'a>(mut output: Output, decoder: impl AnimationDecoder<'a>) -> Option<Output> {
    output.loops = match decoder.loop_count() {
        LoopCount::Infinite => 0,
        LoopCount::Finite(n) => n.get(),
    };
    for frame in decoder.into_frames() {
        if let Some((_, pixels)) = output.frames.first()
            && (output.frames.len() >= FRAME_LIMIT
                || 32 + (pixels.len() + 4) * (output.frames.len() + 1) > OUTPUT_LIMIT)
        {
            output.limited = true;
            output.frames.truncate(1);
            break;
        }
        let frame = frame.ok()?;
        let (n, d) = frame.delay().numer_denom_ms();
        output.push(
            DynamicImage::ImageRgba8(frame.into_buffer()),
            n.checked_div(d)?.clamp(20, 60000),
        )?;
    }
    (!output.frames.is_empty()).then_some(output)
}

fn vector(data: &[u8]) -> Option<Output> {
    use resvg::{tiny_skia, usvg};
    if data.len() > 2 * 1024 * 1024 || data.starts_with(&[31, 139]) {
        return None;
    }
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(data, &options).ok()?;
    let size = tree.size().to_int_size();
    let mut out = Output::new((size.width(), size.height()), Orientation::NoTransforms)?;
    let scale = (2048.0 / tree.size().width().max(tree.size().height())).clamp(0.01, 4.0);
    out.size = (
        ((tree.size().width() * scale).round() as u32).max(1),
        ((tree.size().height() * scale).round() as u32).max(1),
    );
    image_size(out.size.0, out.size.1)?;
    let mut pixels = tiny_skia::Pixmap::new(out.size.0, out.size.1)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    for pixel in pixels.data_mut().as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    out.frames.push((0, pixels.take()));
    Some(out)
}

// Camera containers often contain several JPEGs. Bound the number of header
// probes and select the largest eligible preview without decoding sensor data.
fn camera(data: &[u8]) -> Option<Output> {
    let jpeg = data
        .windows(3)
        .enumerate()
        .filter(|(_, w)| *w == [255, 216, 255])
        .take(16)
        .filter_map(|(i, _)| {
            let jpeg = &data[i..];
            let dim = JpegDecoder::new(Cursor::new(jpeg)).ok()?.dimensions();
            allowed(dim).then(|| (dim.0 * dim.1, jpeg))
        })
        .max_by_key(|(area, _)| *area)?
        .1;
    decode(jpeg, "jpg")
}

pub fn decode(data: &[u8], ext: &str) -> Option<Output> {
    if ext == "svg" {
        return vector(data);
    }
    if matches!(
        ext,
        "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "rw2" | "orf" | "pef" | "srw"
    ) {
        return camera(data);
    }
    let format = image::guess_format(data)
        .ok()
        .or_else(|| (ext == "tga").then_some(ImageFormat::Tga))?;
    let cursor = Cursor::new(data);
    match format {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(cursor).ok()?;
            return animated(
                Output::new(decoder.dimensions(), Orientation::NoTransforms)?,
                decoder,
            );
        }
        ImageFormat::Png => {
            let mut decoder = PngDecoder::new(cursor).ok()?;
            let out = Output::new(decoder.dimensions(), decoder.orientation().ok()?)?;
            if decoder.is_apng().ok()? {
                return animated(out, decoder.apng().ok()?);
            }
            return still(out, decoder);
        }
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(cursor).ok()?;
            let out = Output::new(decoder.dimensions(), decoder.orientation().ok()?)?;
            if decoder.has_animation() {
                return animated(out, decoder);
            }
            return still(out, decoder);
        }
        _ => {}
    }
    let mut decoder = ImageReader::with_format(cursor, format)
        .into_decoder()
        .ok()?;
    let output = Output::new(decoder.dimensions(), decoder.orientation().ok()?)?;
    still(output, decoder)
}

fn still(mut out: Output, decoder: impl ImageDecoder) -> Option<Output> {
    if decoder.total_bytes() > PIXEL_LIMIT * 16 {
        return None;
    }
    out.push(DynamicImage::from_decoder(decoder).ok()?, 0)?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{
        Delay, Frame, Rgba, RgbaImage,
        codecs::gif::{GifEncoder, Repeat},
    };

    #[test]
    fn alpha_orientation_and_limits() {
        let mut out = Output::new((2, 1), Orientation::Rotate90).unwrap();
        let img = RgbaImage::from_raw(2, 1, vec![255, 0, 0, 128, 0, 255, 0, 255]).unwrap();
        out.push(img.into(), 0).unwrap();
        assert_eq!(out.size, (1, 2));
        assert_eq!(out.frames[0].1, [0, 0, 128, 128, 0, 255, 0, 255]);
        assert!(!allowed((0, 2)));
        assert!(!allowed((6001, 6000)));
        assert!(decode(b"broken", "png").is_none());
        assert!(decode(b"<svg", "svg").is_none());
    }

    #[test]
    fn animated_gif_honors_delays_and_falls_back_above_budget() {
        let mut bytes = Vec::new();
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..=FRAME_LIMIT {
            let img = RgbaImage::from_pixel(2, 2, Rgba([i as u8, 0, 0, 255]));
            enc.encode_frame(Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(120, 1),
            ))
            .unwrap();
        }
        drop(enc);
        let out = decode(&bytes, "gif").unwrap();
        assert!(out.limited);
        assert_eq!(out.frames.len(), 1);
        assert_eq!(out.frames[0].0, 120);
        let mut bytes = Vec::new();
        let mut enc = GifEncoder::new(&mut bytes);
        for c in [0, 255] {
            enc.encode_frame(Frame::new(RgbaImage::from_pixel(
                2,
                2,
                Rgba([c, 0, 0, 255]),
            )))
            .unwrap();
        }
        drop(enc);
        let out = decode(&bytes, "gif").unwrap();
        assert_eq!(out.frames.len(), 2);
        assert_ne!(out.frames[0].1, out.frames[1].1);
    }

    #[test]
    fn jpeg_exif_rotation_is_applied_before_transfer() {
        use image::ImageEncoder;
        let mut bytes = vec![];
        let mut jpeg = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        // Little-endian TIFF IFD with one orientation SHORT set to 6.
        jpeg.set_exif_metadata(
            b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
        )
        .unwrap();
        jpeg.encode(&[100; 18], 3, 2, image::ExtendedColorType::Rgb8)
            .unwrap();
        let result = decode(&bytes, "jpg").unwrap();
        assert_eq!(result.orientation.to_exif(), 6);
        assert_eq!(result.source, (3, 2));
        assert_eq!(result.size, (2, 3));
    }

    #[test]
    fn camera_container_uses_embedded_jpeg() {
        let mut data = b"II*\0".to_vec();
        image::codecs::jpeg::JpegEncoder::new(&mut data)
            .encode(&[200; 18], 3, 2, image::ExtendedColorType::Rgb8)
            .unwrap();
        let out = decode(&data, "nef").unwrap();
        assert_eq!(out.size, (3, 2));
        assert!(decode(&data[..6], "nef").is_none());
    }

    #[test]
    fn configured_bitmap_codecs_read_real_encoded_frames() {
        for format in [
            ImageFormat::Jpeg,
            ImageFormat::Png,
            ImageFormat::WebP,
            ImageFormat::Bmp,
            ImageFormat::Ico,
            ImageFormat::Tiff,
            ImageFormat::Qoi,
            ImageFormat::Farbfeld,
            ImageFormat::Pnm,
            ImageFormat::Tga,
            ImageFormat::Hdr,
        ] {
            let mut buf = Cursor::new(Vec::new());
            let source = match format {
                ImageFormat::Farbfeld => DynamicImage::new_rgba16(16, 16),
                ImageFormat::Hdr => DynamicImage::new_rgb32f(16, 16),
                ImageFormat::Ico => DynamicImage::new_rgba8(16, 16),
                _ => DynamicImage::new_rgb8(16, 16),
            };
            source.write_to(&mut buf, format).unwrap();
            let out = decode(buf.get_ref(), format.extensions_str()[0])
                .unwrap_or_else(|| panic!("{format:?}"));
            assert_eq!(out.size, (16, 16));
        }
    }

    #[test]
    fn animated_png_keeps_frame_colors() {
        let mut data = vec![];
        let mut enc = png::Encoder::new(&mut data, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_animated(2, 0).unwrap();
        let mut output = enc.write_header().unwrap();
        output.write_image_data(&[255, 0, 0, 255]).unwrap();
        output.write_image_data(&[0, 255, 0, 255]).unwrap();
        output.finish().unwrap();
        let out = decode(&data, "apng").unwrap();
        assert_eq!(out.frames.len(), 2);
        assert_eq!(out.frames[1].1, [0, 255, 0, 255]);
    }

    #[test]
    fn large_raster_scales_before_transfer() {
        let mut out = Output::new((4096, 2304), Orientation::NoTransforms).unwrap();
        out.push(DynamicImage::new_rgb8(4096, 2304), 0).unwrap();
        assert_eq!(out.size, (3840, 2160));
        assert_eq!(out.frames[0].1.len(), 3840 * 2160 * 4);
    }
}
