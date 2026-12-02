//! Fast drawing of axis-aligned images: bilinear resampling straight into
//! the target pixmap.
//!
//! Most images are drawn with a scale + translate transform onto whole
//! device pixels (the compositor snaps image destinations, see
//! `geom::snap_rect`). For those, tiny-skia's general pattern pipeline
//! (per pixel: inverse transform, bilinear gather in floating point,
//! coverage, blend) costs several times more than needed, which shows on
//! image-heavy pages and in fallback layers. Here every destination column
//! and row is mapped to its two source texels and an 8-bit weight once,
//! and pixels are filtered and blended (source-over, premultiplied) with
//! integer arithmetic.
//!
//! Sampling follows tiny-skia's bilinear filter (texel centers at
//! `i + 0.5`, edge texels repeated: `SpreadMode::Pad`), so results match
//! the general path to within rounding.

use tiny_skia::{Mask, Pixmap, PixmapRef};

use super::geom::IRect;

/// Fractional bits of the filter weights.
const WEIGHT_BITS: u32 = 8;
const ONE: u32 = 1 << WEIGHT_BITS;

/// One destination column (or row): its two source texels and the weight
/// of the second.
#[derive(Clone, Copy)]
struct Tap {
    a: usize,
    b: usize,
    w: u32,
}

/// Taps for destination pixels `start..end` of an axis on which the image
/// spans device `[d0, d1)` and has `len` texels.
fn taps(start: i32, end: i32, d0: f32, d1: f32, len: u32) -> Vec<Tap> {
    let last = len.saturating_sub(1) as usize;
    let scale = len as f32 / (d1 - d0);
    (start..end)
        .map(|p| {
            let s = (p as f32 + 0.5 - d0) * scale - 0.5;
            let base = s.floor();
            let frac = s - base;
            let clamp = |v: f32| (v.max(0.0) as usize).min(last);
            let w = ((frac * ONE as f32).round() as u32).min(ONE);
            Tap {
                a: clamp(base),
                b: clamp(base + 1.0),
                w,
            }
        })
        .collect()
}

/// Draw `src` (premultiplied) stretched over the device rect `dest` =
/// `(x0, y0, x1, y1)` (top-layer pixels, may extend beyond `area`) into
/// `dst`, touching only the pixels of `area` (already clipped to the layer
/// and the clip bounds), modulated by `mask` when given (same size as
/// `dst`). Returns false (drawing nothing) when the inputs do not fit, so
/// the caller can take the general path.
pub(crate) fn draw_image(
    dst: &mut Pixmap,
    mask: Option<&Mask>,
    src: PixmapRef<'_>,
    dest: (f32, f32, f32, f32),
    area: IRect,
) -> bool {
    let (x0, y0, x1, y1) = dest;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
        || x1 <= x0
        || y1 <= y0
        || src.width() == 0
        || src.height() == 0
    {
        return false;
    }
    let (dw, dh) = (dst.width(), dst.height());
    if mask.is_some_and(|m| m.width() != dw || m.height() != dh) {
        return false;
    }
    let area = area.intersect(&IRect::from_size(dw, dh));
    if area.is_empty() {
        return true;
    }
    let cols = taps(area.x0, area.x1, x0, x1, src.width());
    let rows = taps(area.y0, area.y1, y0, y1, src.height());
    let src_stride = src.width() as usize * 4;
    let src_data = src.data();
    let dst_stride = dw as usize * 4;
    let mask_data = mask.map(Mask::data);
    let x_start = area.x0.max(0) as usize;
    // Separable filter: source rows filtered horizontally once (cached:
    // when magnifying, consecutive destination rows share source rows),
    // then blended vertically per destination pixel.
    let mut cache: [(Option<usize>, Vec<[u32; 4]>); 2] = [
        (None, Vec::with_capacity(cols.len())),
        (None, Vec::with_capacity(cols.len())),
    ];
    let filter_row = |row: usize, out: &mut Vec<[u32; 4]>| {
        out.clear();
        let line = src_data
            .get(row * src_stride..(row + 1) * src_stride)
            .unwrap_or(&[]);
        let texel = |col: usize| -> [u32; 4] {
            match line.get(col * 4..col * 4 + 4) {
                Some(p) => [p[0].into(), p[1].into(), p[2].into(), p[3].into()],
                None => [0; 4],
            }
        };
        out.extend(cols.iter().map(|c| {
            let (a, b) = (texel(c.a), texel(c.b));
            let mut v = [0u32; 4];
            for ch in 0..4 {
                v[ch] = a[ch] * (ONE - c.w) + b[ch] * c.w;
            }
            v
        }));
    };
    for (ry, row) in rows.iter().enumerate() {
        // Make sure both source rows are filtered, keeping a buffer that is
        // still needed.
        for needed in [row.a, row.b] {
            if cache.iter().any(|(r, _)| *r == Some(needed)) {
                continue;
            }
            let keep = if needed == row.a { row.b } else { row.a };
            let slot = usize::from(cache[0].0 == Some(keep));
            filter_row(needed, &mut cache[slot].1);
            cache[slot].0 = Some(needed);
        }
        let find = |r: usize| usize::from(cache[0].0 != Some(r));
        let (top, bottom) = (&cache[find(row.a)].1, &cache[find(row.b)].1);
        let y = area.y0.max(0) as usize + ry;
        let line = y * dst_stride;
        let Some(out) = dst.data_mut().get_mut(line..line + dst_stride) else {
            continue;
        };
        let wy = row.w;
        let mask_row = mask_data.and_then(|m| m.get(y * dw as usize..(y + 1) * dw as usize));
        for (rx, (t, b)) in top.iter().zip(bottom).enumerate() {
            let x = x_start + rx;
            let coverage = match mask_row {
                Some(m) => u32::from(m.get(x).copied().unwrap_or(0)),
                None => 255,
            };
            if coverage == 0 {
                continue;
            }
            let mut s = [0u32; 4];
            for c in 0..4 {
                let v = t[c] * (ONE - wy) + b[c] * wy;
                s[c] = (v + (1 << (2 * WEIGHT_BITS - 1))) >> (2 * WEIGHT_BITS);
            }
            if coverage < 255 {
                for v in &mut s {
                    *v = mul255(*v, coverage);
                }
            }
            let sa = s[3].min(255);
            let Some(d) = out.get_mut(x * 4..x * 4 + 4) else {
                continue;
            };
            if sa == 255 {
                for c in 0..4 {
                    d[c] = s[c].min(255) as u8;
                }
                continue;
            }
            if sa == 0 && s[..3].iter().all(|&v| v == 0) {
                continue;
            }
            let inv = 255 - sa;
            for c in 0..4 {
                // Premultiplied source-over; a channel never exceeds alpha.
                let v = s[c].min(sa) + mul255(u32::from(d[c]), inv);
                d[c] = v.min(255) as u8;
            }
        }
    }
    true
}

/// `a × b / 255`, rounded.
fn mul255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{FilterQuality, Paint, PathBuilder, Pattern, SpreadMode, Transform};

    fn checker(w: u32, h: u32) -> Pixmap {
        let mut pm = Pixmap::new(w, h).expect("pixmap");
        for (i, px) in pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let v = ((x * 37 + y * 91) % 256) as u8;
            let a: u8 = if (x + y).is_multiple_of(3) { 255 } else { 160 };
            let pre = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
            *px = [pre(v), pre(255 - v), pre(v / 2), a];
        }
        pm
    }

    /// The same draw through tiny-skia's pattern pipeline.
    fn reference(dst: &mut Pixmap, src: &Pixmap, dest: (f32, f32, f32, f32)) {
        let (x0, y0, x1, y1) = dest;
        let t = Transform::from_row(
            (x1 - x0) / src.width() as f32,
            0.0,
            0.0,
            (y1 - y0) / src.height() as f32,
            x0,
            y0,
        );
        let paint = Paint {
            shader: Pattern::new(
                src.as_ref(),
                SpreadMode::Pad,
                FilterQuality::Bilinear,
                1.0,
                t,
            ),
            anti_alias: true,
            ..Paint::default()
        };
        let rect = tiny_skia::Rect::from_ltrb(x0, y0, x1, y1).expect("rect");
        dst.fill_path(
            &PathBuilder::from_rect(rect),
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    fn max_delta(a: &Pixmap, b: &Pixmap) -> u8 {
        a.data()
            .iter()
            .zip(b.data())
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn matches_tiny_skia_bilinear_when_magnifying_minifying_and_at_1x() {
        let src = checker(13, 9);
        for dest in [
            (3.0, 2.0, 16.0, 11.0),   // 1x
            (0.0, 0.0, 52.0, 27.0),   // magnified 4x / 3x
            (5.0, 4.0, 11.0, 8.0),    // minified
            (-7.0, -3.0, 70.0, 50.0), // partly outside the target
        ] {
            let mut a = Pixmap::new(48, 40).expect("pixmap");
            a.fill(tiny_skia::Color::from_rgba8(240, 240, 240, 255));
            let mut b = a.clone();
            let area = IRect::round_out(dest.0, dest.1, dest.2, dest.3).expect("area");
            assert!(draw_image(&mut a, None, src.as_ref(), dest, area));
            reference(&mut b, &src, dest);
            let delta = max_delta(&a, &b);
            assert!(delta <= 2, "{dest:?}: max channel delta {delta}");
        }
    }

    #[test]
    fn respects_the_area_and_the_mask() {
        let src = checker(4, 4);
        let mut dst = Pixmap::new(20, 20).expect("pixmap");
        let mut mask = Mask::new(20, 20).expect("mask");
        // Left half fully covered, right half not at all.
        for (i, m) in mask.data_mut().iter_mut().enumerate() {
            *m = if i % 20 < 10 { 255 } else { 0 };
        }
        let area = IRect::new(0, 0, 20, 10);
        assert!(draw_image(
            &mut dst,
            Some(&mask),
            src.as_ref(),
            (0.0, 0.0, 20.0, 20.0),
            area
        ));
        let alpha = |x: u32, y: u32| dst.pixel(x, y).map_or(0, |p| p.alpha());
        assert!(alpha(5, 5) > 0);
        assert_eq!(alpha(15, 5), 0, "masked out");
        assert_eq!(alpha(5, 15), 0, "outside the area");
    }

    #[test]
    fn hostile_inputs_are_refused_or_clamped() {
        let src = checker(2, 2);
        let mut dst = Pixmap::new(8, 8).expect("pixmap");
        let area = IRect::new(0, 0, 8, 8);
        for dest in [
            (f32::NAN, 0.0, 4.0, 4.0),
            (0.0, 0.0, 0.0, 4.0),
            (4.0, 0.0, 0.0, 4.0),
            (0.0, 0.0, f32::INFINITY, 4.0),
        ] {
            assert!(!draw_image(&mut dst, None, src.as_ref(), dest, area));
        }
        // Huge but finite: clamped to the target.
        assert!(draw_image(
            &mut dst,
            None,
            src.as_ref(),
            (-1.0e9, -1.0e9, 1.0e9, 1.0e9),
            IRect::new(-100, -100, 100, 100)
        ));
        let wrong_mask = Mask::new(4, 4).expect("mask");
        assert!(!draw_image(
            &mut dst,
            Some(&wrong_mask),
            src.as_ref(),
            (0.0, 0.0, 4.0, 4.0),
            area
        ));
    }
}
