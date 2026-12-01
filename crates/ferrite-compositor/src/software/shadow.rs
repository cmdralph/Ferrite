//! Box shadows (CSS Backgrounds 3 §6.1 "Drop Shadows: the box-shadow
//! property"; §7.1 in the 2014 CR numbering).
//!
//! - §6.1.1 Shadow shape: the border box (outer) or padding box (inset),
//!   offset, outset (inset: inset) by the spread distance, with corner radii
//!   adjusted by the spread using the `1 + (r/spread − 1)³` rule
//!   ([`spread_radii`]). Outer shadows are clipped to *outside* the border box
//!   shape and inset shadows to *inside* the padding box shape ("knockout").
//! - §6.1.2 Blur: a Gaussian with standard deviation equal to half the blur
//!   radius, computed on an A8 coverage mask ([`blur_a8`]).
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
    let (aw, ah) = (area.width() as usize, area.height() as usize);
    let area_ts = ts.post_translate(-(area.x0 as f32), -(area.y0 as f32));
    let mut cov = Mask::new(area.width(), area.height())?;
    if !shape.is_empty() {
        fill_shape(&mut cov, &shape, &shape_radii, &area_ts);
    }
    if s.inset {
        // Inset shadows are cast by everything outside the hole.
        cov.invert();
    }
    if blur_extent(sigma) > 0 {
        blur_a8(cov.data_mut(), aw, ah, sigma, sigma, Edge::Clamp);
    }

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
    let (ox, oy) = (
        (visible.x0 - area.x0) as usize,
        (visible.y0 - area.y0) as usize,
    );
    let cdata = cov.data();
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
