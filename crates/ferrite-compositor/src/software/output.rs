//! Output helpers: straight-alpha RGBA images, PNG encode/decode and image
//! diffing for reftests and the GPUI-vs-software comparison.

use std::fmt;

use image::{ExtendedColorType, ImageEncoder, ImageFormat, codecs::png::PngEncoder};
use tiny_skia::Pixmap;

/// A straight (non-premultiplied) alpha RGBA8 image, row-major, no padding.
#[derive(Clone, PartialEq, Eq)]
pub struct Rgba8Image {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub data: Vec<u8>,
}

impl fmt::Debug for Rgba8Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rgba8Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Errors from PNG encoding / decoding.
#[derive(Debug)]
pub enum PngError {
    /// The pixel buffer length does not match the dimensions.
    InvalidSize,
    Encode(String),
    Decode(String),
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PngError::InvalidSize => write!(f, "pixel buffer does not match image dimensions"),
            PngError::Encode(e) => write!(f, "PNG encoding failed: {e}"),
            PngError::Decode(e) => write!(f, "PNG decoding failed: {e}"),
        }
    }
}

impl std::error::Error for PngError {}

/// Premultiplied → straight alpha for one pixel.
#[inline]
fn demultiply(p: &[u8], out: &mut [u8]) {
    let a = u32::from(p[3]);
    if a == 0 {
        out.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        out[c] = ((u32::from(p[c]) * 255 + a / 2) / a).min(255) as u8;
    }
    out[3] = p[3];
}

impl Rgba8Image {
    /// A fully transparent image. Sizes whose byte length would overflow
    /// `usize` produce an empty 0×0 image.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4));
        match len {
            Some(len) => Self {
                width,
                height,
                data: vec![0; len],
            },
            None => Self {
                width: 0,
                height: 0,
                data: Vec::new(),
            },
        }
    }

    /// Convert a premultiplied tiny-skia pixmap (unpremultiplying).
    pub fn from_pixmap(pm: &Pixmap) -> Self {
        let mut data = vec![0u8; pm.data().len()];
        for (s, d) in pm
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(data.as_chunks_mut::<4>().0.iter_mut())
        {
            demultiply(s, d);
        }
        Self {
            width: pm.width(),
            height: pm.height(),
            data,
        }
    }

    /// The `[r, g, b, a]` pixel at `(x, y)`, or `None` outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let p = self.data.get(i..i.checked_add(4)?)?;
        Some([p[0], p[1], p[2], p[3]])
    }

    fn is_valid(&self) -> bool {
        (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))
            == Some(self.data.len())
    }

    /// Encode as an 8-bit RGBA PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>, PngError> {
        if !self.is_valid() || self.width == 0 || self.height == 0 {
            return Err(PngError::InvalidSize);
        }
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(
                &self.data,
                self.width,
                self.height,
                ExtendedColorType::Rgba8,
            )
            .map_err(|e| PngError::Encode(e.to_string()))?;
        Ok(out)
    }

    /// Decode a PNG (any color type) into straight RGBA8.
    pub fn decode_png(bytes: &[u8]) -> Result<Self, PngError> {
        let img = image::load_from_memory_with_format(bytes, ImageFormat::Png)
            .map_err(|e| PngError::Decode(e.to_string()))?
            .to_rgba8();
        Ok(Self {
            width: img.width(),
            height: img.height(),
            data: img.into_raw(),
        })
    }
}

/// Result of [`diff_images`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffStats {
    /// Largest per-channel absolute difference over all pixels.
    pub max_channel_delta: u8,
    /// Pixels with any channel differing by more than the tolerance.
    pub differing_pixels: u64,
    /// The images have different dimensions (every pixel counts as differing).
    pub size_mismatch: bool,
}

impl DiffStats {
    pub fn is_match(&self) -> bool {
        !self.size_mismatch && self.differing_pixels == 0
    }
}

/// Compare two straight-alpha images channel by channel. Two fully
/// transparent pixels are equal whatever their color channels hold.
pub fn diff_images(a: &Rgba8Image, b: &Rgba8Image, tolerance: u8) -> DiffStats {
    if a.width != b.width || a.height != b.height || !a.is_valid() || !b.is_valid() {
        let area = |i: &Rgba8Image| u64::from(i.width) * u64::from(i.height);
        return DiffStats {
            max_channel_delta: 255,
            differing_pixels: area(a).max(area(b)),
            size_mismatch: true,
        };
    }
    let mut stats = DiffStats::default();
    for (pa, pb) in a
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.data.as_chunks::<4>().0.iter())
    {
        if pa[3] == 0 && pb[3] == 0 {
            continue;
        }
        let mut worst = 0u8;
        for c in 0..4 {
            worst = worst.max(pa[c].abs_diff(pb[c]));
        }
        stats.max_channel_delta = stats.max_channel_delta.max(worst);
        if worst > tolerance {
            stats.differing_pixels += 1;
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_and_diff() {
        let mut img = Rgba8Image::new(3, 2);
        img.data[0..4].copy_from_slice(&[10, 20, 30, 40]);
        let png = img.encode_png().unwrap();
        let back = Rgba8Image::decode_png(&png).unwrap();
        assert_eq!(back, img);
        let mut other = img.clone();
        other.data[4..8].copy_from_slice(&[0, 0, 5, 255]);
        let d = diff_images(&img, &other, 0);
        assert_eq!(d.differing_pixels, 1);
        assert_eq!(d.max_channel_delta, 255);
        assert!(diff_images(&img, &Rgba8Image::new(2, 2), 0).size_mismatch);
    }

    #[test]
    fn demultiplies() {
        let mut pm = Pixmap::new(1, 1).unwrap();
        pm.data_mut().copy_from_slice(&[64, 0, 32, 128]);
        let img = Rgba8Image::from_pixmap(&pm);
        assert_eq!(img.pixel(0, 0), Some([128, 0, 64, 128]));
    }
}
