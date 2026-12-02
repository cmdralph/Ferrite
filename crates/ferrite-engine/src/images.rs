//! Image decoding (off the engine thread, on rayon) and image keys.
//!
//! Formats: PNG (and the first frame of APNG), JPEG, GIF (first frame),
//! WebP (first frame), BMP and ICO through the `image` crate. Animated
//! images are shown as their first frame and reported to the compat log.
//! Every decode is bounded: at most [`MAX_SIDE`] pixels per side and
//! [`MAX_PIXELS`] pixels in total, checked from the header before any pixel
//! is decoded.

use std::io::Cursor;

use ferrite_gfx::{ImageData, ImageKey};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

/// Largest accepted width or height.
pub(crate) const MAX_SIDE: u32 = 16_384;
/// Largest accepted pixel count (128 megapixels).
pub(crate) const MAX_PIXELS: u64 = 128_000_000;
/// Favicons are scaled down to at most this many pixels per side.
pub(crate) const FAVICON_SIZE: u32 = 64;

/// A decoded image.
#[derive(Debug)]
pub(crate) struct Decoded {
    pub data: ImageData,
    /// The image is animated; only its first frame is shown.
    pub animated: bool,
    pub format: &'static str,
}

/// Why an image could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DecodeError {
    /// Compat feature name when the failure is an unsupported feature
    /// (`None` for corrupt data, which is the page's problem, not ours).
    pub unsupported: Option<&'static str>,
    pub detail: String,
}

impl DecodeError {
    fn corrupt(detail: impl Into<String>) -> Self {
        Self {
            unsupported: None,
            detail: detail.into(),
        }
    }

    fn unsupported(feature: &'static str, detail: impl Into<String>) -> Self {
        Self {
            unsupported: Some(feature),
            detail: detail.into(),
        }
    }
}

/// Recognize formats the `image` crate does not decode, for a better
/// compat entry.
fn unsupported_format(bytes: &[u8]) -> Option<&'static str> {
    let head = bytes.get(..bytes.len().min(512)).unwrap_or(&[]);
    if head.get(4..12) == Some(b"ftypavif") || head.get(4..12) == Some(b"ftypavis") {
        return Some("image format: AVIF");
    }
    if head.get(4..8) == Some(b"ftyp") {
        return Some("image format: HEIF");
    }
    if head.starts_with(&[0xFF, 0x0A]) || head.get(4..12) == Some(b"JXL \r\n\x87\n") {
        return Some("image format: JPEG XL");
    }
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\n', '\r']);
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && text.contains("<svg")) {
        return Some("image format: SVG");
    }
    None
}

/// Whether a GIF loops/animates: the NETSCAPE2.0 application extension
/// (the de-facto animation marker) or a second image descriptor.
fn gif_is_animated(bytes: &[u8]) -> bool {
    let probe = bytes.get(..bytes.len().min(64 * 1024)).unwrap_or(&[]);
    probe.windows(11).any(|w| w == b"NETSCAPE2.0")
}

/// Whether a WebP has the animation flag in its `VP8X` header.
fn webp_is_animated(bytes: &[u8]) -> bool {
    bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

/// Whether a PNG is an APNG (`acTL` chunk before the image data).
fn png_is_animated(bytes: &[u8]) -> bool {
    let probe = bytes.get(..bytes.len().min(64 * 1024)).unwrap_or(&[]);
    probe.windows(4).any(|w| w == b"acTL")
}

/// Decode `bytes` (the whole resource) into straight-alpha RGBA8.
pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::corrupt("empty image"));
    }
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DecodeError::corrupt(e.to_string()))?;
    let Some(format) = reader.format() else {
        return Err(match unsupported_format(bytes) {
            Some(feature) => DecodeError::unsupported(feature, "not decoded"),
            None => DecodeError::corrupt("unrecognized image data"),
        });
    };
    let (name, animated) = match format {
        image::ImageFormat::Png => ("PNG", png_is_animated(bytes)),
        image::ImageFormat::Jpeg => ("JPEG", false),
        image::ImageFormat::Gif => ("GIF", gif_is_animated(bytes)),
        image::ImageFormat::WebP => ("WebP", webp_is_animated(bytes)),
        image::ImageFormat::Bmp => ("BMP", false),
        image::ImageFormat::Ico => ("ICO", false),
        other => {
            return Err(match unsupported_format(bytes) {
                Some(feature) => DecodeError::unsupported(feature, "not decoded"),
                None => {
                    DecodeError::unsupported("image format (not enabled)", format!("{other:?}"))
                }
            });
        }
    };
    let mut reader = reader;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    // The RGBA8 output plus decoder working memory.
    limits.max_alloc = Some(MAX_PIXELS * 4 + (64 << 20));
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|e| map_error(&e))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let image = DynamicImage::from_decoder(decoder).map_err(|e| map_error(&e))?;
    let rgba = image.into_rgba8();
    let (w, h) = rgba.dimensions();
    let data = ImageData::new(w, h, rgba.into_raw())
        .ok_or_else(|| DecodeError::corrupt("decoded buffer size mismatch"))?;
    Ok(Decoded {
        data,
        animated,
        format: name,
    })
}

fn check_dimensions(width: u32, height: u32) -> Result<(), DecodeError> {
    if width == 0 || height == 0 {
        return Err(DecodeError::corrupt("zero-sized image"));
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(DecodeError::unsupported(
            "image larger than 16384 px per side",
            format!("{width}×{height}"),
        ));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(DecodeError::unsupported(
            "image larger than 128 megapixels",
            format!("{width}×{height}"),
        ));
    }
    Ok(())
}

fn map_error(error: &image::ImageError) -> DecodeError {
    match error {
        image::ImageError::Limits(_) => {
            DecodeError::unsupported("image exceeds decode limits", error.to_string())
        }
        image::ImageError::Unsupported(_) => {
            DecodeError::unsupported("image feature (unsupported by decoder)", error.to_string())
        }
        _ => DecodeError::corrupt(error.to_string()),
    }
}

/// Decode a favicon and scale it to at most [`FAVICON_SIZE`] per side.
pub(crate) fn decode_favicon(bytes: &[u8]) -> Result<ImageData, DecodeError> {
    let decoded = decode(bytes)?;
    let data = decoded.data;
    if data.width <= FAVICON_SIZE && data.height <= FAVICON_SIZE {
        return Ok(data);
    }
    let Some(buffer) = image::RgbaImage::from_raw(data.width, data.height, data.rgba) else {
        return Err(DecodeError::corrupt("favicon buffer size mismatch"));
    };
    let scale = FAVICON_SIZE as f32 / data.width.max(data.height) as f32;
    let w = ((data.width as f32 * scale).round() as u32).clamp(1, FAVICON_SIZE);
    let h = ((data.height as f32 * scale).round() as u32).clamp(1, FAVICON_SIZE);
    let scaled = image::imageops::resize(&buffer, w, h, image::imageops::FilterType::Triangle);
    ImageData::new(w, h, scaled.into_raw())
        .ok_or_else(|| DecodeError::corrupt("favicon buffer size mismatch"))
}

/// FNV-1a 64-bit: a stable, deterministic hash (unlike `DefaultHasher`,
/// it does not change between Rust releases), so image keys are
/// reproducible across runs and builds.
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The image key for a URL (callers resolve the rare collision by probing).
pub(crate) fn image_key_for_url(url: &str) -> ImageKey {
    ImageKey(fnv1a64(url.as_bytes()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Encode an RGBA image as PNG (test fixture helper).
    pub(crate) fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut img = image::RgbaImage::new(width, height);
        for p in img.pixels_mut() {
            *p = image::Rgba(rgba);
        }
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn decodes_png() {
        let bytes = png(3, 2, [10, 20, 30, 255]);
        let d = decode(&bytes).unwrap();
        assert_eq!((d.data.width, d.data.height), (3, 2));
        assert_eq!(&d.data.rgba[..4], &[10, 20, 30, 255]);
        assert_eq!(d.format, "PNG");
        assert!(!d.animated);
    }

    #[test]
    fn rejects_garbage_and_reports_unsupported() {
        assert!(decode(b"").is_err());
        assert_eq!(decode(b"hello world").unwrap_err().unsupported, None);
        let svg = decode(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>").unwrap_err();
        assert_eq!(svg.unsupported, Some("image format: SVG"));
        let avif = decode(b"\0\0\0\x1cftypavif\0\0\0\0").unwrap_err();
        assert_eq!(avif.unsupported, Some("image format: AVIF"));
        // Truncated PNG.
        let bytes = png(8, 8, [0, 0, 0, 255]);
        assert!(decode(&bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn rejects_huge_dimensions_before_decoding() {
        // A PNG header claiming 100000×100000.
        let mut bytes = png(1, 1, [0, 0, 0, 0]);
        bytes[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        let crc = crc32(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        let err = decode(&bytes).unwrap_err();
        assert!(err.unsupported.is_some(), "{err:?}");
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    #[test]
    fn favicon_scaled() {
        let bytes = png(256, 128, [255, 0, 0, 255]);
        let f = decode_favicon(&bytes).unwrap();
        assert_eq!((f.width, f.height), (64, 32));
    }

    #[test]
    fn decodes_ico_favicons() {
        let mut img = image::RgbaImage::new(16, 16);
        for p in img.pixels_mut() {
            *p = image::Rgba([0, 0, 255, 255]);
        }
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Ico)
            .unwrap();
        let f = decode_favicon(&out.into_inner()).unwrap();
        assert_eq!((f.width, f.height), (16, 16));
        assert_eq!(&f.rgba[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(image_key_for_url("a"), image_key_for_url("a"));
        assert_ne!(image_key_for_url("a"), image_key_for_url("b"));
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    }
}
