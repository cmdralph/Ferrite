//! `image-rendering: pixelated` scaling (CSS Images 3 §5.2 "Determining How
//! To Scale an Image: the image-rendering property"), shared by both
//! backends:
//!
//! > For each axis independently, first determine the integer multiple of
//! > its natural size that puts it closest to the target size and is greater
//! > than zero. Scale it to this integer-multiple size as for crisp-edges
//! > [nearest neighbor], then scale it the rest of the way to the target size
//! > as for smooth.
//!
//! Both backends upscale the image once by the per-axis integer factors
//! (cached), then sample that copy smoothly. Target sizes are measured in
//! device pixels, so the pixelation survives HiDPI scaling. A minified image
//! has factor 1 on both axes and is drawn exactly like a smooth one.

/// Largest edge of an integer-upscaled copy, in texels.
pub const MAX_UPSCALED_EDGE: u32 = 8192;
/// Largest integer-upscaled copy, in texels (64 MiB of RGBA8).
pub const MAX_UPSCALED_TEXELS: u64 = 1 << 24;

/// The integer factor along one axis for an image `natural` texels long drawn
/// `target` device pixels long: the positive multiple closest to the target,
/// reduced so that the copy stays within [`MAX_UPSCALED_EDGE`].
pub fn axis_factor(natural: u32, target: f32) -> u32 {
    if natural == 0 || !(target.is_finite() && target > 0.0) {
        return 1;
    }
    let k = (target / natural as f32).round();
    let k = if k.is_finite() && k >= 1.0 {
        k.min(u32::MAX as f32) as u32
    } else {
        1
    };
    k.min((MAX_UPSCALED_EDGE / natural).max(1))
}

/// Per-axis integer factors for drawing a `width × height` image into a
/// `target_w × target_h` device-pixel box, reduced (keeping their ratio
/// roughly) so the copy stays within [`MAX_UPSCALED_TEXELS`].
pub fn factors(width: u32, height: u32, target_w: f32, target_h: f32) -> (u32, u32) {
    let mut kx = axis_factor(width, target_w);
    let mut ky = axis_factor(height, target_h);
    let texels =
        |kx: u32, ky: u32| u64::from(width) * u64::from(kx) * u64::from(height) * u64::from(ky);
    while texels(kx, ky) > MAX_UPSCALED_TEXELS && (kx > 1 || ky > 1) {
        if kx >= ky {
            kx = (kx / 2).max(1);
        } else {
            ky = (ky / 2).max(1);
        }
    }
    (kx, ky)
}

/// Nearest-neighbour upscale of a `width × height` image of 4-byte texels by
/// integer factors. `None` when the input is inconsistent or the copy would
/// exceed the limits.
pub fn upscale_nearest(src: &[u8], width: u32, height: u32, kx: u32, ky: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || kx == 0 || ky == 0 || src.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let ow = w.checked_mul(kx as usize)?;
    let oh = h.checked_mul(ky as usize)?;
    if ow > MAX_UPSCALED_EDGE as usize
        || oh > MAX_UPSCALED_EDGE as usize
        || (ow as u64) * (oh as u64) > MAX_UPSCALED_TEXELS
    {
        return None;
    }
    let mut out = Vec::with_capacity(ow.checked_mul(oh)?.checked_mul(4)?);
    let mut row = Vec::with_capacity(ow * 4);
    for src_row in src.chunks_exact(w * 4) {
        row.clear();
        for texel in src_row.as_chunks::<4>().0 {
            for _ in 0..kx {
                row.extend_from_slice(texel);
            }
        }
        for _ in 0..ky {
            out.extend_from_slice(&row);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factors_follow_the_spec() {
        // 16 px drawn at 64 device px: exactly 4×.
        assert_eq!(axis_factor(16, 64.0), 4);
        // Closest multiple: 100 / 16 = 6.25 → 6.
        assert_eq!(axis_factor(16, 100.0), 6);
        // Minified or barely magnified: 1× (then smooth).
        assert_eq!(axis_factor(16, 8.0), 1);
        assert_eq!(axis_factor(16, 20.0), 1);
        assert_eq!(axis_factor(16, f32::NAN), 1);
        assert_eq!(axis_factor(0, 10.0), 1);
        // Capped edge.
        assert_eq!(axis_factor(1000, 1.0e9), 8);
        // Capped area.
        let (kx, ky) = factors(4096, 4096, 16384.0, 16384.0);
        assert!(4096 * u64::from(kx) * 4096 * u64::from(ky) <= MAX_UPSCALED_TEXELS);
        assert_eq!(factors(2, 3, 8.0, 3.0), (4, 1));
    }

    #[test]
    fn nearest_upscale_replicates_texels() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8];
        let up = upscale_nearest(&src, 2, 1, 2, 2).unwrap();
        assert_eq!(
            up,
            [
                1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8, //
                1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8,
            ]
        );
        assert!(upscale_nearest(&src, 3, 1, 2, 2).is_none());
        assert!(upscale_nearest(&src, 2, 1, 0, 2).is_none());
        assert!(upscale_nearest(&src, 2, 1, 1 << 20, 1).is_none());
    }
}
