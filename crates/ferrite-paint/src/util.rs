//! Small helpers shared by the display-list builder: compat reporting with
//! local de-duplication, color math, and hostile-value sanitizing.

use std::collections::HashSet;

use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Color, Point, Rect, SideOffsets, Size};

/// Records unsupported or approximated features in the `ferrite://compat`
/// log ([`ferrite_gfx::compat::report`]) at most once per build, so a page
/// with 50 000 instances of one feature takes the log lock once.
#[derive(Debug, Default)]
pub(crate) struct Reporter {
    seen: HashSet<&'static str>,
}

impl Reporter {
    pub(crate) fn report(&mut self, feature: &'static str, detail: &str) {
        if self.seen.insert(feature) {
            compat::report(CompatArea::Paint, feature, detail);
        }
    }
}

/// `v` if finite, else `fallback`.
#[inline]
pub(crate) fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[inline]
pub(crate) fn point_finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

#[inline]
pub(crate) fn add(a: Point, b: Point) -> Point {
    Point::new(a.x + b.x, a.y + b.y)
}

/// A rectangle at `origin` with `size`.
#[inline]
pub(crate) fn rect_at(origin: Point, size: Size) -> Rect {
    Rect { origin, size }
}

/// Sum of two per-side offsets.
pub(crate) fn sides_add(a: &SideOffsets, b: &SideOffsets) -> SideOffsets {
    SideOffsets::new(
        a.top + b.top,
        a.right + b.right,
        a.bottom + b.bottom,
        a.left + b.left,
    )
}

/// Per-side offsets with non-finite or negative values replaced by 0.
pub(crate) fn sanitize_sides(s: &SideOffsets) -> SideOffsets {
    let f = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    SideOffsets::new(f(s.top), f(s.right), f(s.bottom), f(s.left))
}

/// Straight-alpha color to premultiplied components.
#[inline]
pub(crate) fn premul(c: Color) -> [f32; 4] {
    let c = c.sanitized();
    [c.r * c.a, c.g * c.a, c.b * c.a, c.a]
}

/// Premultiplied components back to a straight-alpha color.
#[inline]
pub(crate) fn unpremul(p: [f32; 4]) -> Color {
    let a = p[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return Color::TRANSPARENT;
    }
    Color::new(
        (p[0] / a).clamp(0.0, 1.0),
        (p[1] / a).clamp(0.0, 1.0),
        (p[2] / a).clamp(0.0, 1.0),
        a,
    )
}

/// Interpolate between two colors in premultiplied sRGB (CSS Images 4
/// §3.5.2 / CSS Color 4 §12.3: gradients interpolate premultiplied).
pub(crate) fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = finite_or(t, 0.0).clamp(0.0, 1.0);
    let (pa, pb) = (premul(a), premul(b));
    let mut out = [0.0; 4];
    for i in 0..4 {
        out[i] = pa[i] + (pb[i] - pa[i]) * t;
    }
    unpremul(out)
}

/// `c` composited over opaque white (the UA's backdrop behind a
/// non-opaque canvas, CSS Backgrounds 3 §2.11.1).
pub(crate) fn over_white(c: Color) -> Color {
    let c = c.sanitized();
    let a = c.a;
    Color::new(
        c.r * a + (1.0 - a),
        c.g * a + (1.0 - a),
        c.b * a + (1.0 - a),
        1.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_lerp_keeps_hue_through_transparent() {
        let red = Color::new(1.0, 0.0, 0.0, 1.0);
        let mid = lerp_color(red, Color::TRANSPARENT, 0.5);
        assert!((mid.r - 1.0).abs() < 1e-6 && (mid.a - 0.5).abs() < 1e-6);
        assert_eq!(over_white(Color::TRANSPARENT), Color::WHITE);
    }
}
