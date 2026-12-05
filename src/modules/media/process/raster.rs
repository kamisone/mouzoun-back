//! Raster images: decoding (with the megapixel guard), EXIF orientation, conversion to sRGB,
//! the cleaned master (metadata stripped), the measured facts and the generated variants.
//! CPU-bound: the worker runs it on a blocking thread.

use std::io::Cursor;

use chrono::{DateTime, NaiveDateTime, Utc};
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageEncoder, ImageReader, Limits, RgbImage,
    RgbaImage,
    codecs::{gif::GifDecoder, jpeg::JpegEncoder, png::PngEncoder, webp::WebPDecoder},
    imageops::FilterType,
};

use super::ProcessError;
use crate::modules::media::variants::{
    self, AVIF_QUALITY, AVIF_SPEED, Crop, EMAIL_WIDTH, JPEG_QUALITY, MASTER_JPEG_QUALITY, OG,
    SQUARE, WEBP_QUALITY,
};

/// A decoded image, oriented and in sRGB, with what was read before the metadata was dropped.
pub struct Decoded {
    pub image: DynamicImage,
    pub animated: bool,
    pub taken_at: Option<DateTime<Utc>>,
    pub camera: Option<String>,
}

/// Width × height from the header only: checked against the limit before anything is decoded
/// (decompression bombs).
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), ProcessError> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ProcessError::unreadable())?
        .into_dimensions()
        .map_err(|_| ProcessError::unreadable())
}

pub fn check_megapixels(width: u32, height: u32, max_megapixels: u64) -> Result<(), ProcessError> {
    if u64::from(width) * u64::from(height) > max_megapixels * 1_000_000 {
        return Err(ProcessError::Rejected(format!(
            "Image trop grande ({width} × {height} px). La limite est de {max_megapixels} mégapixels : réduisez-la avant de la téléverser."
        )));
    }
    Ok(())
}

pub fn decode(bytes: &[u8], max_megapixels: u64) -> Result<Decoded, ProcessError> {
    let (w, h) = dimensions(bytes)?;
    check_megapixels(w, h, max_megapixels)?;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ProcessError::unreadable())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    // RGBA at 16 bits per channel, plus room for the decoder.
    limits.max_alloc = Some(u64::from(w) * u64::from(h) * 8 + 64 * 1024 * 1024);
    reader.limits(limits);
    let format = reader.format();
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| ProcessError::unreadable())?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let icc = decoder.icc_profile().ok().flatten();
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| ProcessError::unreadable())?;
    image.apply_orientation(orientation);
    if let Some(icc) = icc {
        image = to_srgb(image, &icc);
    }
    let animated = match format {
        Some(image::ImageFormat::Gif) => GifDecoder::new(Cursor::new(bytes))
            .map(|d| d.into_frames().take(2).count() > 1)
            .unwrap_or(false),
        Some(image::ImageFormat::WebP) => WebPDecoder::new(Cursor::new(bytes))
            .map(|d| d.has_animation())
            .unwrap_or(false),
        _ => false,
    };
    let (taken_at, camera) = exif_facts(bytes);
    Ok(Decoded {
        image,
        animated,
        taken_at,
        camera,
    })
}

/// Converts pixels described by an embedded ICC profile (Display P3, Adobe RGB...) to sRGB.
fn to_srgb(image: DynamicImage, icc: &[u8]) -> DynamicImage {
    let Some(input) = qcms::Profile::new_from_slice(icc, false) else {
        return image;
    };
    let mut output = qcms::Profile::new_sRGB();
    output.precache_output_transform();
    let has_alpha = image.color().has_alpha();
    let (data_type, mut pixels, w, h) = if has_alpha {
        let rgba = image.to_rgba8();
        let (w, h) = rgba.dimensions();
        (qcms::DataType::RGBA8, rgba.into_raw(), w, h)
    } else {
        let rgb = image.to_rgb8();
        let (w, h) = rgb.dimensions();
        (qcms::DataType::RGB8, rgb.into_raw(), w, h)
    };
    let Some(transform) =
        qcms::Transform::new(&input, &output, data_type, qcms::Intent::Perceptual)
    else {
        return image;
    };
    transform.apply(&mut pixels);
    if has_alpha {
        RgbaImage::from_raw(w, h, pixels).map_or(image, DynamicImage::ImageRgba8)
    } else {
        RgbImage::from_raw(w, h, pixels).map_or(image, DynamicImage::ImageRgb8)
    }
}

/// When the photo was taken and with what camera (EXIF), read before the metadata is dropped.
/// GPS coordinates are never read.
pub fn exif_facts(bytes: &[u8]) -> (Option<DateTime<Utc>>, Option<String>) {
    let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) else {
        return (None, None);
    };
    let text = |tag: exif::Tag| -> Option<String> {
        let field = exif.get_field(tag, exif::In::PRIMARY)?;
        match &field.value {
            exif::Value::Ascii(parts) => parts
                .first()
                .map(|p| {
                    String::from_utf8_lossy(p)
                        .trim()
                        .trim_end_matches('\0')
                        .to_string()
                })
                .filter(|s| !s.is_empty()),
            _ => None,
        }
    };
    let taken_at = text(exif::Tag::DateTimeOriginal)
        .or_else(|| text(exif::Tag::DateTime))
        .and_then(|raw| {
            let naive = NaiveDateTime::parse_from_str(&raw, "%Y:%m:%d %H:%M:%S").ok()?;
            match text(exif::Tag::OffsetTimeOriginal)
                .and_then(|o| chrono::FixedOffset::from_str_offset(&o))
            {
                Some(offset) => naive
                    .and_local_timezone(offset)
                    .single()
                    .map(|t| t.with_timezone(&Utc)),
                None => Some(naive.and_utc()),
            }
        });
    let make = text(exif::Tag::Make);
    let model = text(exif::Tag::Model);
    let camera = match (make, model) {
        (Some(make), Some(model)) if model.starts_with(&make) => Some(model),
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => make.or(model),
    }
    .map(|c| c.chars().take(120).collect());
    (taken_at, camera)
}

trait FromStrOffset: Sized {
    fn from_str_offset(s: &str) -> Option<Self>;
}

impl FromStrOffset for chrono::FixedOffset {
    /// `+02:00` / `-05:30`.
    fn from_str_offset(s: &str) -> Option<Self> {
        let s = s.trim();
        let sign = match s.chars().next()? {
            '+' => 1,
            '-' => -1,
            _ => return None,
        };
        let (h, m) = s[1..].split_once(':')?;
        let secs = h.parse::<i32>().ok()? * 3600 + m.parse::<i32>().ok()? * 60;
        chrono::FixedOffset::east_opt(sign * secs)
    }
}

/// Facts measured on the decoded image.
pub struct Facts {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub dominant_color: String,
    pub blurhash: Option<String>,
}

pub fn facts(image: &DynamicImage) -> Facts {
    let has_alpha = image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p.0[3] < 255);
    let one = flatten(&image.resize_exact(1, 1, FilterType::Triangle));
    let [r, g, b] = one.get_pixel(0, 0).0;
    let small = image.thumbnail(32, 32).to_rgba8();
    let blurhash = blurhash::encode(4, 3, small.width(), small.height(), small.as_raw()).ok();
    Facts {
        width: image.width(),
        height: image.height(),
        has_alpha,
        dominant_color: format!("#{r:02x}{g:02x}{b:02x}"),
        blurhash,
    }
}

/// Transparent pixels on white (JPEG has no alpha).
pub fn flatten(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let blend =
            |c: u8| ((u16::from(c) * u16::from(a) + 255 * (255 - u16::from(a))) / 255) as u8;
        image::Rgb([blend(r), blend(g), blend(b)])
    })
}

// ---- Encoders ----------------------------------------------------------------------------------

pub fn encode_jpeg(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, ProcessError> {
    let rgb = flatten(image);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&rgb)
        .map_err(ProcessError::encode)?;
    Ok(out)
}

pub fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, ProcessError> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        encoder.write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
    } else {
        let rgb = image.to_rgb8();
        encoder.write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
    }
    .map_err(ProcessError::encode)?;
    Ok(out)
}

pub fn encode_webp(image: &DynamicImage, quality: f32) -> Result<Vec<u8>, ProcessError> {
    let rgba = image.to_rgba8();
    let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
    Ok(encoder.encode(quality).to_vec())
}

pub fn encode_avif(image: &DynamicImage, quality: f32) -> Result<Vec<u8>, ProcessError> {
    use rgb::FromSlice;
    let encoder = ravif::Encoder::new()
        .with_quality(quality)
        .with_alpha_quality(quality)
        .with_speed(AVIF_SPEED);
    let encoded = if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        encoder.encode_rgba(ravif::Img::new(
            rgba.as_raw().as_rgba(),
            rgba.width() as usize,
            rgba.height() as usize,
        ))
    } else {
        let rgb = image.to_rgb8();
        encoder.encode_rgb(ravif::Img::new(
            rgb.as_raw().as_rgb(),
            rgb.width() as usize,
            rgb.height() as usize,
        ))
    }
    .map_err(|e| ProcessError::Failed(format!("AVIF: {e}")))?;
    Ok(encoded.avif_file)
}

// ---- Variants ----------------------------------------------------------------------------------

/// Which generated file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Avif(u32),
    Webp(u32),
    Og,
    Email,
    Square,
    Poster,
}

impl Slot {
    /// Object name inside the version folder, extension and content type.
    pub fn file(self) -> (String, &'static str, &'static str) {
        match self {
            Self::Avif(w) => (format!("w{w}"), "avif", "image/avif"),
            Self::Webp(w) => (format!("w{w}"), "webp", "image/webp"),
            Self::Og => ("og".into(), "jpg", "image/jpeg"),
            Self::Email => ("email".into(), "jpg", "image/jpeg"),
            Self::Square => ("square".into(), "webp", "image/webp"),
            Self::Poster => ("poster".into(), "jpg", "image/jpeg"),
        }
    }
}

#[derive(Debug)]
pub struct Generated {
    pub slot: Slot,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// What to generate from one image.
#[derive(Debug, Clone, Copy)]
pub struct Wanted {
    pub responsive: bool,
    pub email: bool,
    /// `og` and `square` (the focal-point crops).
    pub crops: bool,
    pub poster: bool,
}

impl Wanted {
    pub const ALL: Self = Self {
        responsive: true,
        email: true,
        crops: true,
        poster: false,
    };
    pub const CROPS_ONLY: Self = Self {
        responsive: false,
        email: false,
        crops: true,
        poster: false,
    };
}

fn resize_to_width(image: &DynamicImage, width: u32) -> DynamicImage {
    if width >= image.width() {
        return image.clone();
    }
    let height = variants::scaled_height(image.width(), image.height(), width);
    image.resize_exact(width, height, FilterType::Lanczos3)
}

fn focal_crop(image: &DynamicImage, crop: Crop, focal: (f64, f64)) -> DynamicImage {
    let (x, y, w, h) = variants::crop_rect(
        image.width(),
        image.height(),
        crop.width,
        crop.height,
        focal.0,
        focal.1,
    );
    let cropped = image.crop_imm(x, y, w, h);
    // Never upscale: a small source gives a smaller crop.
    if w > crop.width {
        cropped.resize_exact(crop.width, crop.height, FilterType::Lanczos3)
    } else {
        cropped
    }
}

pub fn generate(
    image: &DynamicImage,
    focal: (f64, f64),
    wanted: Wanted,
) -> Result<Vec<Generated>, ProcessError> {
    let mut out = Vec::new();
    // One downscale of very large sources first: every smaller size is computed from it.
    let largest = variants::WIDTHS[variants::WIDTHS.len() - 1].1;
    let base = resize_to_width(image, largest);
    if wanted.responsive {
        for width in variants::widths_for(image.width()) {
            let resized = resize_to_width(&base, width);
            out.push(Generated {
                slot: Slot::Avif(width),
                bytes: encode_avif(&resized, AVIF_QUALITY)?,
                width: resized.width(),
                height: resized.height(),
            });
            out.push(Generated {
                slot: Slot::Webp(width),
                bytes: encode_webp(&resized, WEBP_QUALITY)?,
                width: resized.width(),
                height: resized.height(),
            });
        }
    }
    if wanted.email {
        let resized = resize_to_width(&base, EMAIL_WIDTH);
        out.push(Generated {
            slot: Slot::Email,
            bytes: encode_jpeg(&resized, JPEG_QUALITY)?,
            width: resized.width(),
            height: resized.height(),
        });
    }
    if wanted.crops {
        let og = focal_crop(&base, OG, focal);
        out.push(Generated {
            slot: Slot::Og,
            bytes: encode_jpeg(&og, JPEG_QUALITY)?,
            width: og.width(),
            height: og.height(),
        });
        let square = focal_crop(&base, SQUARE, focal);
        out.push(Generated {
            slot: Slot::Square,
            bytes: encode_webp(&square, WEBP_QUALITY)?,
            width: square.width(),
            height: square.height(),
        });
    }
    if wanted.poster {
        out.push(Generated {
            slot: Slot::Poster,
            bytes: encode_jpeg(&base, JPEG_QUALITY)?,
            width: base.width(),
            height: base.height(),
        });
    }
    Ok(out)
}

/// The cleaned master in the upload's own format (HEIC → JPEG): pixels only, no metadata.
pub fn master(image: &DynamicImage, content_type: &str) -> Result<Vec<u8>, ProcessError> {
    match content_type {
        "image/png" => encode_png(image),
        "image/webp" => encode_webp(image, 92.0),
        "image/avif" => encode_avif(image, 80.0),
        _ => encode_jpeg(image, MASTER_JPEG_QUALITY),
    }
}

#[cfg(test)]
pub mod tests {
    use image::GenericImageView;

    use super::*;

    /// A JPEG with an EXIF block: orientation 6 (rotate 90° clockwise), camera, date and GPS.
    pub fn jpeg_with_exif(width: u32, height: u32) -> Vec<u8> {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, _| {
            if x < width / 2 {
                image::Rgb([200, 30, 30])
            } else {
                image::Rgb([30, 30, 200])
            }
        }));
        let plain = encode_jpeg(&img, 90).unwrap();
        let exif = exif_block();
        // APP1 right after SOI.
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let len = (exif.len() + 2) as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&exif);
        out.extend_from_slice(&plain[2..]);
        out
    }

    /// Little-endian TIFF: IFD0 {Make, Model, Orientation=6, ExifIFD, GPSIFD},
    /// Exif IFD {DateTimeOriginal}, GPS IFD {GPSLatitudeRef=N}.
    fn exif_block() -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32) {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        let make = b"Apple\0";
        let model = b"iPhone 15\0";
        let date = b"2026:03:21 18:42:07\0";
        // Layout: header(8) | IFD0 (2 + 5*12 + 4 = 66) | Exif IFD (2 + 12 + 4 = 18) |
        // GPS IFD (18) | strings.
        let ifd0 = 8u32;
        let exif_ifd = ifd0 + 66;
        let gps_ifd = exif_ifd + 18;
        let strings = gps_ifd + 18;
        let (make_at, model_at, date_at) = (
            strings,
            strings + make.len() as u32,
            strings + (make.len() + model.len()) as u32,
        );
        let mut t = Vec::new();
        t.extend_from_slice(b"II*\0");
        t.extend_from_slice(&ifd0.to_le_bytes());
        t.extend_from_slice(&5u16.to_le_bytes());
        entry(&mut t, 0x010F, 2, make.len() as u32, make_at);
        entry(&mut t, 0x0110, 2, model.len() as u32, model_at);
        entry(&mut t, 0x0112, 3, 1, 6);
        entry(&mut t, 0x8769, 4, 1, exif_ifd);
        entry(&mut t, 0x8825, 4, 1, gps_ifd);
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&1u16.to_le_bytes());
        entry(&mut t, 0x9003, 2, date.len() as u32, date_at);
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&1u16.to_le_bytes());
        entry(&mut t, 0x0001, 2, 2, u32::from_le_bytes([b'N', 0, 0, 0]));
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(make);
        t.extend_from_slice(model);
        t.extend_from_slice(date);
        let mut out = b"Exif\0\0".to_vec();
        out.extend_from_slice(&t);
        out
    }

    #[test]
    fn exif_orientation_is_applied_and_metadata_dropped() {
        let source = jpeg_with_exif(64, 32);
        assert!(
            exif::Reader::new()
                .read_from_container(&mut Cursor::new(&source))
                .unwrap()
                .get_field(exif::Tag::GPSLatitudeRef, exif::In::PRIMARY)
                .is_some(),
            "the fixture carries GPS"
        );
        let decoded = decode(&source, 50).unwrap();
        // Rotated 90°: portrait now, the red half on top.
        assert_eq!(decoded.image.dimensions(), (32, 64));
        let top = decoded.image.to_rgb8().get_pixel(16, 4).0;
        assert!(top[0] > 150 && top[2] < 100, "red on top: {top:?}");
        assert_eq!(decoded.camera.as_deref(), Some("Apple iPhone 15"));
        assert_eq!(
            decoded.taken_at.unwrap().to_rfc3339(),
            "2026-03-21T18:42:07+00:00"
        );
        // The master carries no EXIF at all (no GPS, no orientation).
        let master = master(&decoded.image, "image/jpeg").unwrap();
        assert!(
            exif::Reader::new()
                .read_from_container(&mut Cursor::new(&master))
                .is_err()
        );
        assert_eq!(dimensions(&master).unwrap(), (32, 64));
    }

    #[test]
    fn decompression_bombs_are_refused_from_the_header() {
        // A 20000 × 20000 PNG header (400 Mpx) followed by nothing: refused before decoding.
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&20_000u32.to_be_bytes());
        ihdr.extend_from_slice(&20_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let crc = {
            let mut c = 0xFFFF_FFFFu32;
            for b in &ihdr {
                c ^= u32::from(*b);
                for _ in 0..8 {
                    c = if c & 1 == 1 {
                        (c >> 1) ^ 0xEDB8_8320
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        };
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\r".to_vec();
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc.to_be_bytes());
        // An empty IDAT: the header reader stops at the first image data chunk.
        png.extend_from_slice(b"\0\0\0\0IDAT\x35\xaf\x06\x1e");
        assert_eq!(dimensions(&png).unwrap(), (20_000, 20_000));
        let err = decode(&png, 50).err().unwrap();
        assert!(matches!(err, ProcessError::Rejected(m) if m.contains("50 mégapixels")));
    }

    #[test]
    fn variants_follow_the_spec_without_upscaling() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_fn(1200, 800, |x, y| {
            image::Rgba([
                (x % 255) as u8,
                (y % 255) as u8,
                90,
                if x < 10 { 0 } else { 255 },
            ])
        }));
        let f = facts(&img);
        assert!(f.has_alpha && f.blurhash.is_some() && f.dominant_color.starts_with('#'));
        let files = generate(&img, (0.5, 0.5), Wanted::ALL).unwrap();
        let widths: Vec<u32> = files
            .iter()
            .filter_map(|g| match g.slot {
                Slot::Avif(w) => Some(w),
                _ => None,
            })
            .collect();
        assert_eq!(widths, vec![320, 640, 960, 1200]);
        let get = |slot| files.iter().find(|g| g.slot == slot).unwrap();
        assert_eq!((get(Slot::Og).width, get(Slot::Og).height), (1200, 630));
        assert_eq!(
            (get(Slot::Square).width, get(Slot::Square).height),
            (400, 400)
        );
        assert_eq!(get(Slot::Email).width, 1200);
        assert_eq!(dimensions(&get(Slot::Webp(320)).bytes).unwrap(), (320, 213));
        assert!(get(Slot::Avif(320)).bytes.len() > 100);
    }
}
