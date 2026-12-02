//! Image comparison for reftests.
//!
//! Differences are measured as wptrunner does (`get_differences`): both
//! images as opaque RGB, `max_difference` = the largest absolute
//! per-channel difference over all pixels, `differing_pixels` = the pixels
//! with any channel differing. Renders are opaque (the harness paints a
//! white canvas first), so ignoring alpha loses nothing.

use ferrite_compositor::software::Rgba8Image;

/// Measured differences between two renders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Difference {
    pub max_difference: u64,
    pub differing_pixels: u64,
    /// The images have different sizes (every pixel counts as differing).
    pub size_mismatch: bool,
}

impl Difference {
    pub fn is_identical(&self) -> bool {
        !self.size_mismatch && self.differing_pixels == 0
    }
}

/// Compare two renders.
pub fn difference(a: &Rgba8Image, b: &Rgba8Image) -> Difference {
    let valid = |i: &Rgba8Image| (i.width as usize) * (i.height as usize) * 4 == i.data.len();
    if a.width != b.width || a.height != b.height || !valid(a) || !valid(b) {
        let area = |i: &Rgba8Image| u64::from(i.width) * u64::from(i.height);
        return Difference {
            max_difference: 255,
            differing_pixels: area(a).max(area(b)),
            size_mismatch: true,
        };
    }
    let mut d = Difference::default();
    for (pa, pb) in a
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.data.as_chunks::<4>().0)
    {
        let m = pa[0]
            .abs_diff(pb[0])
            .max(pa[1].abs_diff(pb[1]))
            .max(pa[2].abs_diff(pb[2]));
        if m > 0 {
            d.differing_pixels += 1;
            d.max_difference = d.max_difference.max(u64::from(m));
        }
    }
    d
}

/// Whether every pixel is the white canvas: what an engine that paints
/// nothing produces.
pub fn is_blank(image: &Rgba8Image) -> bool {
    image
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[0] == 255 && p[1] == 255 && p[2] == 255)
}

/// A visualization of the difference: differing pixels in red (brighter
/// for larger differences), identical ones as a faded copy of `a`.
pub fn diff_image(a: &Rgba8Image, b: &Rgba8Image) -> Rgba8Image {
    let width = a.width.max(b.width);
    let height = a.height.max(b.height);
    let mut out = Rgba8Image::new(width, height);
    if out.data.is_empty() {
        return out;
    }
    for y in 0..height {
        for x in 0..width {
            let pa = a.pixel(x, y);
            let pb = b.pixel(x, y);
            let px = match (pa, pb) {
                (Some(pa), Some(pb)) => {
                    let m = pa[0]
                        .abs_diff(pb[0])
                        .max(pa[1].abs_diff(pb[1]))
                        .max(pa[2].abs_diff(pb[2]));
                    if m == 0 {
                        let fade = |c: u8| 191 + c / 4;
                        [fade(pa[0]), fade(pa[1]), fade(pa[2]), 255]
                    } else {
                        [128 + m / 2, 0, 0, 255]
                    }
                }
                _ => [255, 0, 255, 255],
            };
            let i = ((y as usize) * (width as usize) + x as usize) * 4;
            if let Some(dst) = out.data.get_mut(i..i + 4) {
                dst.copy_from_slice(&px);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> Rgba8Image {
        let mut i = Rgba8Image::new(w, h);
        for p in i.data.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        i
    }

    #[test]
    fn measures_like_wptrunner() {
        let a = solid(4, 4, [255, 255, 255]);
        let mut b = a.clone();
        assert!(difference(&a, &b).is_identical());
        b.data[0..4].copy_from_slice(&[250, 255, 200, 255]);
        b.data[4..8].copy_from_slice(&[255, 254, 255, 255]);
        let d = difference(&a, &b);
        assert_eq!(d.differing_pixels, 2);
        assert_eq!(d.max_difference, 55);
        // Alpha is ignored (renders are opaque).
        let mut c = a.clone();
        c.data[3] = 0;
        assert!(difference(&a, &c).is_identical());
        let s = difference(&a, &solid(4, 5, [255, 255, 255]));
        assert!(s.size_mismatch);
        assert_eq!(s.differing_pixels, 20);
    }

    #[test]
    fn blank_and_diff_images() {
        let white = solid(3, 2, [255, 255, 255]);
        assert!(is_blank(&white));
        let mut red = white.clone();
        red.data[0..4].copy_from_slice(&[255, 0, 0, 255]);
        assert!(!is_blank(&red));
        let d = diff_image(&white, &red);
        assert_eq!(d.pixel(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(d.pixel(1, 0), Some([254, 254, 254, 255]));
        let mismatch = diff_image(&white, &solid(4, 2, [0, 0, 0]));
        assert_eq!(mismatch.width, 4);
        assert_eq!(mismatch.pixel(3, 0), Some([255, 0, 255, 255]));
    }
}
