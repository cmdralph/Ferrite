//! Favicon conversion: an engine [`ImageData`] (straight-alpha RGBA8, any
//! size) to the small straight-alpha BGRA8 bitmap GPUI's `RenderImage`
//! takes. Large icons are box-filtered down to [`MAX_EDGE`] px with a fixed
//! number of samples per output pixel, so a hostile multi-megapixel "icon"
//! costs the UI thread a bounded amount of work.

use ferrite_gfx::ImageData;

/// Largest favicon edge kept, in pixels (16 logical px at up to 4× scale).
pub const MAX_EDGE: u32 = 64;
/// Samples per axis averaged for each output pixel when downscaling.
const SAMPLES: u32 = 4;

/// The favicon as `(width, height, bgra)`, or `None` when the image data is
/// inconsistent (its fields are public, so it is validated here).
pub fn favicon_bgra(image: &ImageData) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (image.width, image.height);
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if w == 0 || h == 0 || image.rgba.len() != expected {
        return None;
    }
    let longest = w.max(h);
    let (ow, oh) = if longest <= MAX_EDGE {
        (w, h)
    } else {
        let scale = f64::from(longest) / f64::from(MAX_EDGE);
        let fit = |v: u32| ((f64::from(v) / scale).round() as u32).clamp(1, MAX_EDGE);
        (fit(w), fit(h))
    };
    let mut out = Vec::with_capacity(ow as usize * oh as usize * 4);
    let texel = |x: u32, y: u32| -> [f64; 4] {
        let i = (y as usize * w as usize + x as usize) * 4;
        match image.rgba.get(i..i + 4) {
            Some(&[r, g, b, a]) => {
                let a = f64::from(a) / 255.0;
                [f64::from(r) * a, f64::from(g) * a, f64::from(b) * a, a]
            }
            _ => [0.0; 4],
        }
    };
    for oy in 0..oh {
        for ox in 0..ow {
            if (ow, oh) == (w, h) {
                let [r, g, b, a] = texel(ox, oy);
                let un = |c: f64| if a > 0.0 { (c / a).round() as u8 } else { 0 };
                out.extend([un(b), un(g), un(r), (a * 255.0).round() as u8]);
                continue;
            }
            let mut acc = [0.0f64; 4];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let fx = (f64::from(ox) + (f64::from(sx) + 0.5) / f64::from(SAMPLES))
                        * f64::from(w)
                        / f64::from(ow);
                    let fy = (f64::from(oy) + (f64::from(sy) + 0.5) / f64::from(SAMPLES))
                        * f64::from(h)
                        / f64::from(oh);
                    let t = texel((fx as u32).min(w - 1), (fy as u32).min(h - 1));
                    for (a, v) in acc.iter_mut().zip(t) {
                        *a += v;
                    }
                }
            }
            let n = f64::from(SAMPLES * SAMPLES);
            let a = acc[3] / n;
            let un = |c: f64| {
                if a > 0.0 {
                    (c / n / a).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                }
            };
            out.extend([
                un(acc[2]),
                un(acc[1]),
                un(acc[0]),
                (a * 255.0).round() as u8,
            ]);
        }
    }
    Some((ow, oh, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> ImageData {
        ImageData {
            width: w,
            height: h,
            rgba: px.repeat(w as usize * h as usize),
        }
    }

    #[test]
    fn small_icons_are_swizzled() {
        let Some((w, h, bgra)) = favicon_bgra(&solid(16, 16, [10, 20, 30, 255])) else {
            panic!("valid icon rejected");
        };
        assert_eq!((w, h), (16, 16));
        assert_eq!(&bgra[..4], &[30, 20, 10, 255]);
        assert_eq!(bgra.len(), 16 * 16 * 4);
    }

    #[test]
    fn large_icons_are_downscaled_with_bounded_work() {
        let Some((w, h, bgra)) = favicon_bgra(&solid(4000, 1000, [200, 100, 50, 128])) else {
            panic!("valid icon rejected");
        };
        assert_eq!((w, h), (64, 16));
        assert_eq!(bgra.len(), 64 * 16 * 4);
        assert_eq!(&bgra[..4], &[50, 100, 200, 128]);
        let tall = favicon_bgra(&solid(1, 5000, [1, 2, 3, 4]));
        assert_eq!(tall.map(|(w, h, _)| (w, h)), Some((1, 64)));
    }

    #[test]
    fn transparent_texels_do_not_darken_edges() {
        // Left half opaque red, right half transparent black.
        let mut img = solid(128, 128, [0, 0, 0, 0]);
        for y in 0..128 {
            for x in 0..64 {
                let i = (y * 128 + x) * 4;
                img.rgba[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
        let Some((_, _, bgra)) = favicon_bgra(&img) else {
            panic!("valid icon rejected");
        };
        // Every visible output pixel stays pure red.
        for px in bgra.chunks(4) {
            if px[3] > 0 {
                assert_eq!(&px[..3], &[0, 0, 255]);
            }
        }
    }

    #[test]
    fn inconsistent_data_is_rejected() {
        let bad = ImageData {
            width: 10,
            height: 10,
            rgba: vec![0; 12],
        };
        assert!(favicon_bgra(&bad).is_none());
        let zero = ImageData {
            width: 0,
            height: 4,
            rgba: Vec::new(),
        };
        assert!(favicon_bgra(&zero).is_none());
        let huge = ImageData {
            width: u32::MAX,
            height: u32::MAX,
            rgba: Vec::new(),
        };
        assert!(favicon_bgra(&huge).is_none());
    }
}
