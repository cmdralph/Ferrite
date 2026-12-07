//! Box shadows (CSS Backgrounds 3 §6.1 "Drop Shadows: the box-shadow
//! property"; §7.1 in the 2014 CR numbering).
//!
//! - §6.1.1 Shadow shape: the border box (outer) or padding box (inset),
//!   offset, outset (inset: inset) by the spread distance, with corner radii
//!   adjusted by the spread using the `1 + (r/spread − 1)³` rule
//!   ([`spread_radii`]). Outer shadows are clipped to *outside* the border box
//!   shape and inset shadows to *inside* the padding box shape ("knockout").
//! - §6.1.2 Blur: a Gaussian with standard deviation equal to half the blur
//!   radius, computed on an A8 coverage mask ([`blur_a8`]). Above
//!   [`LOW_RES_SIGMA`] the shape is rasterized and blurred at a fraction of
//!   the resolution and upsampled only where the shadow is visible, like
//!   the filters' [`super::blur::blur_large`]: the blurred area grows with
//!   3σ on every side, so a full-resolution mask costs O((visible + 6σ)²)
//!   per shadow (seconds for a page of `box-shadow: 0 0 2000px`).
//!
//! The result is a premultiplied pixmap covering only the visible part of the
//! shadow, ready to be composited source-over.

use ferrite_gfx::Rect;
use ferrite_paint::BoxShadow;
use tiny_skia::{FillRule, Mask, Pixmap, Transform};

use super::blur::{Edge, blur_a8, blur_extent};
use super::geom::{
    IRect, device_bounds, rrect_path, safe_device_path, spread_radii, uniform_scale, used_radii,
};
use super::gradient::{premul, to_u8};
use super::target::mul255;

/// Largest shadow blur standard deviation honoured, in device pixels.
pub(crate) const MAX_SHADOW_SIGMA: f32 = 400.0;
/// Largest scratch mask (pixels) a single shadow may allocate.
const MAX_SHADOW_MASK_PIXELS: u64 = 1 << 26;
/// Above this σ (device px) the coverage is rasterized and blurred at
/// reduced resolution ([`low_res_coverage`]). High enough that ordinary
/// shadows (blur radius up to 64 px at scale 1) keep the exact
/// full-resolution path.
pub(crate) const LOW_RES_SIGMA: f32 = 32.0;

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Fill a rounded rect (local space, mapped by `ts`) into `mask`.
fn fill_shape(mask: &mut Mask, rect: &Rect, radii: &ferrite_gfx::CornerRadii, ts: &Transform) {
    let Some(path) = rrect_path(rect, radii).and_then(|p| p.transform(*ts)) else {
        return;
    };
    let extent = IRect::from_size(mask.width(), mask.height());
    if let Some(path) = safe_device_path(path, &extent) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
}

/// Render `s` (local space mapped to layer pixels by `ts`) restricted to the
/// layer clip bounds `clip`. Returns the shadow pixels and where they go.
pub(crate) fn render(s: &BoxShadow, ts: &Transform, clip: &IRect) -> Option<(Pixmap, IRect)> {
    render_with(s, ts, clip, LOW_RES_SIGMA)
}

/// [`render`] with σ above `low_res_sigma` blurred at reduced resolution.
fn render_with(
    s: &BoxShadow,
    ts: &Transform,
    clip: &IRect,
    low_res_sigma: f32,
) -> Option<(Pixmap, IRect)> {
    let color = to_u8(premul(s.color));
    if color[3] == 0 || !s.rect.is_finite() {
        return None;
    }
    let offset = (finite_or_zero(s.offset.x), finite_or_zero(s.offset.y));
    let blur = finite_or_zero(s.blur_radius).max(0.0);
    let spread = finite_or_zero(s.spread);
    let scale = uniform_scale(ts);
    let sigma = (blur / 2.0 * scale).min(MAX_SHADOW_SIGMA);
    let margin = blur_extent(sigma) + 1;
    let base_radii = used_radii(&s.radii, s.rect.size);

    // The knockout shape (outer: border box; inset: padding box) and the
    // shape whose coverage gets blurred.
    let (shape, shape_radii) = if s.inset {
        let hole = s
            .rect
            .translate(offset.0, offset.1)
            .inflate(-spread, -spread);
        (
            hole,
            used_radii(&spread_radii(&base_radii, -spread), hole.size),
        )
    } else {
        let sh = s.rect.translate(offset.0, offset.1).inflate(spread, spread);
        (sh, used_radii(&spread_radii(&base_radii, spread), sh.size))
    };

    let visible = if s.inset {
        if s.rect.is_empty() {
            return None;
        }
        device_bounds(ts, &s.rect)?.inflate(1).intersect(clip)
    } else {
        if shape.is_empty() {
            return None;
        }
        device_bounds(ts, &shape)?.inflate(margin).intersect(clip)
    };
    if visible.is_empty() {
        return None;
    }
    let mut area = visible.inflate(margin);
    if area.area() > MAX_SHADOW_MASK_PIXELS {
        area = visible;
        if area.area() > MAX_SHADOW_MASK_PIXELS {
            tracing::warn!("box-shadow too large to rasterize; skipped");
            return None;
        }
    }
    let area_ts = ts.post_translate(-(area.x0 as f32), -(area.y0 as f32));
    // Blurred coverage, `aw` wide, with `visible`'s top-left at (ox, oy).
    let low;
    let mut full;
    let (cdata, aw, (ox, oy)): (&[u8], usize, (usize, usize)) = if sigma > low_res_sigma {
        low = low_res_coverage(
            &shape,
            &shape_radii,
            s.inset,
            &area_ts,
            &area,
            &visible,
            sigma,
        )?;
        (&low, visible.width() as usize, (0, 0))
    } else {
        let (aw, ah) = (area.width() as usize, area.height() as usize);
        full = Mask::new(area.width(), area.height())?;
        if !shape.is_empty() {
            fill_shape(&mut full, &shape, &shape_radii, &area_ts);
        }
        if s.inset {
            // Inset shadows are cast by everything outside the hole.
            full.invert();
        }
        if blur_extent(sigma) > 0 {
            blur_a8(full.data_mut(), aw, ah, sigma, sigma, Edge::Clamp);
        }
        let offset = (
            (visible.x0 - area.x0) as usize,
            (visible.y0 - area.y0) as usize,
        );
        (full.data(), aw, offset)
    };

    // Knockout mask over the visible area: inside the padding box (inset) or
    // inside the border box (outer, inverted below).
    let vis_ts = ts.post_translate(-(visible.x0 as f32), -(visible.y0 as f32));
    let mut knock = Mask::new(visible.width(), visible.height())?;
    if !s.rect.is_empty() {
        fill_shape(&mut knock, &s.rect, &base_radii, &vis_ts);
    }
    if !s.inset {
        knock.invert();
    }

    let mut out = Pixmap::new(visible.width(), visible.height())?;
    let (vw, vh) = (visible.width() as usize, visible.height() as usize);
    let kdata = knock.data();
    for (y, row) in out.data_mut().chunks_exact_mut(vw * 4).enumerate().take(vh) {
        let crow = (y + oy) * aw + ox;
        let krow = y * vw;
        let (Some(c_row), Some(k_row)) = (cdata.get(crow..crow + vw), kdata.get(krow..krow + vw))
        else {
            continue;
        };
        for ((px, &c), &k) in row.as_chunks_mut::<4>().0.iter_mut().zip(c_row).zip(k_row) {
            let a = mul255(u32::from(c), u32::from(k));
            if a == 0 {
                continue;
            }
            for ch in 0..4 {
                px[ch] = mul255(u32::from(color[ch]), a) as u8;
            }
        }
    }
    Some((out, visible))
}

/// The blurred coverage of `shape` over `visible` (row-major, `visible`'s
/// size) for a large σ: the shape is filled into a mask covering `area` at
/// 1/k of the resolution (anti-aliased coverage is the k×k box average),
/// blurred with the σ′ that makes box average, blur and bilinear upsample
/// add up to σ (σ′² ≈ σ²/k² − 1/4, as in `blur_large`), and sampled
/// bilinearly at the visible pixels only. The result is smooth, within a
/// few units of the full-resolution blur, at a cost independent of σ
/// (CSS Backgrounds 3 §6.1.2 asks for an approximation of a Gaussian:
/// "the resulting shadow must approximate the image that would be
/// generated by applying to the shadow a Gaussian blur").
fn low_res_coverage(
    shape: &Rect,
    radii: &ferrite_gfx::CornerRadii,
    inset: bool,
    area_ts: &Transform,
    area: &IRect,
    visible: &IRect,
    sigma: f32,
) -> Option<Vec<u8>> {
    let k = ((sigma / 6.0).floor() as u32).clamp(2, 64);
    let kf = k as f32;
    let (lw, lh) = (area.width().div_ceil(k), area.height().div_ceil(k));
    let mut low = Mask::new(lw, lh)?;
    if !shape.is_empty() {
        fill_shape(
            &mut low,
            shape,
            radii,
            &area_ts.post_scale(1.0 / kf, 1.0 / kf),
        );
    }
    if inset {
        low.invert();
    }
    let low_sigma = ((sigma / kf).powi(2) - 0.25).max(0.25).sqrt();
    let (lw, lh) = (lw as usize, lh as usize);
    blur_a8(low.data_mut(), lw, lh, low_sigma, low_sigma, Edge::Clamp);
    let data = low.data();
    // Low texel coordinates of visible pixel centers (in area space):
    // (i + 0.5) / k − 0.5, as (i0, i1, weight of i1 in 1/256).
    let coords = |first: i32, n: u32, ln: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                let f = (((first + i as i32) as f32 + 0.5) / kf - 0.5).max(0.0);
                let i0 = (f.floor() as usize).min(ln - 1);
                let i1 = (i0 + 1).min(ln - 1);
                let t = ((f - i0 as f32).clamp(0.0, 1.0) * 256.0).round() as u32;
                (i0, i1, t)
            })
            .collect()
    };
    let xs = coords(visible.x0 - area.x0, visible.width(), lw);
    let ys = coords(visible.y0 - area.y0, visible.height(), lh);
    let mut out = Vec::with_capacity(xs.len() * ys.len());
    for &(y0, y1, ty) in &ys {
        for &(x0, x1, tx) in &xs {
            let at = |yy: usize, xx: usize| u32::from(data[yy * lw + xx]);
            let top = at(y0, x0) * (256 - tx) + at(y0, x1) * tx;
            let bottom = at(y1, x0) * (256 - tx) + at(y1, x1) * tx;
            out.push(((top * (256 - ty) + bottom * ty + (1 << 15)) >> 16).min(255) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::{Color, CornerRadii, Point};

    fn shadow(blur: f32, inset: bool, radius: f32) -> BoxShadow {
        BoxShadow {
            rect: Rect::new(150.0, 120.0, 100.0, 60.0),
            radii: CornerRadii::uniform(radius),
            offset: Point::new(7.0, -5.0),
            blur_radius: blur,
            spread: 3.0,
            color: Color::BLACK,
            inset,
        }
    }

    #[test]
    fn low_resolution_blur_matches_the_full_resolution_one() {
        let clip = IRect::new(0, 0, 400, 300);
        for blur in [66.0, 100.0, 240.0] {
            for (inset, radius) in [(false, 0.0), (false, 20.0), (true, 0.0), (true, 12.0)] {
                let s = shadow(blur, inset, radius);
                let ts = Transform::identity();
                let (full, at_full) = render_with(&s, &ts, &clip, f32::INFINITY).unwrap();
                let (low, at_low) = render_with(&s, &ts, &clip, LOW_RES_SIGMA).unwrap();
                assert_eq!(at_full, at_low);
                let worst = full
                    .data()
                    .iter()
                    .zip(low.data())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                // A smooth approximation of the same Gaussian: within a
                // few units everywhere (the three-box approximation of the
                // full-resolution path is itself within ~3 % of a Gaussian).
                assert!(
                    worst <= 8,
                    "blur {blur}, inset {inset}, radius {radius}: max delta {worst}"
                );
            }
        }
    }

    #[test]
    fn huge_blurs_cost_little() {
        // Fuzz finding (layout_flex_grid, compositor_display_list): σ is
        // capped at MAX_SHADOW_SIGMA, but the full-resolution mask still
        // covered the visible part plus 3σ on every side (2656² px for a
        // 256×192 viewport), about 65 ms per shadow.
        let clip = IRect::new(0, 0, 256, 192);
        let start = std::time::Instant::now();
        for i in 0..200 {
            let mut s = shadow(1.0e30, i % 2 == 0, 8.0);
            s.rect = Rect::new(i as f32, 20.0, 10.0, 10.0);
            assert!(render(&s, &Transform::identity(), &clip).is_some());
        }
        let limit = if cfg!(debug_assertions) { 20.0 } else { 2.0 };
        assert!(
            start.elapsed().as_secs_f32() < limit,
            "{:?}",
            start.elapsed()
        );
    }
}
