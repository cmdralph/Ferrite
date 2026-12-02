//! Conversions between Ferrite's display-list vocabulary and GPUI's
//! primitives: colors, geometry, pixel formats, and the math that maps CSS
//! gradients and shadows onto GPUI's shaders. These are pure functions, so
//! they are unit-tested without a window.

use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size, Transform2D};
use gpui::{Bounds, Corners, Hsla, Pixels, point, px, size};

/// Largest image edge uploaded to GPUI's sprite atlas. Atlas textures are
/// capped at 16384 px on every platform; larger images are downsampled to
/// fit this edge before upload (see [`downsample_rgba`]).
pub const MAX_IMAGE_EDGE: u32 = 8192;

/// sRGB straight-alpha color → GPUI color, with `opacity` folded into alpha.
pub fn hsla(color: Color, opacity: f32) -> Hsla {
    let c = color.sanitized();
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    gpui::Rgba {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a * opacity,
    }
    .into()
}

/// Window-space rect (logical px) → GPUI bounds.
pub fn bounds(rect: Rect) -> Bounds<Pixels> {
    Bounds {
        origin: point(px(rect.x()), px(rect.y())),
        size: size(px(rect.width().max(0.0)), px(rect.height().max(0.0))),
    }
}

/// GPUI bounds → window-space rect.
pub fn rect_from_bounds(b: Bounds<Pixels>) -> Rect {
    Rect::new(
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    )
}

/// The axis-aligned part of a transform: `x' = sx·x + tx`, `y' = sy·y + ty`.
/// The GPUI backend only receives translations and axis-aligned scales (its
/// capabilities say so), so `b` and `c` are zero in practice. A transform that
/// violates the contract is reduced to its axis-aligned part and mapped
/// through bounding boxes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisTransform {
    pub sx: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
    /// False when `b`/`c` were non-zero (contract violation).
    pub exact: bool,
}

impl AxisTransform {
    pub fn from_transform(t: &Transform2D) -> Self {
        Self {
            sx: t.a,
            sy: t.d,
            tx: t.e,
            ty: t.f,
            exact: t.is_axis_aligned(),
        }
    }

    pub fn map_point(&self, p: Point) -> Point {
        Point::new(self.sx * p.x + self.tx, self.sy * p.y + self.ty)
    }

    /// Image of `r` (normalized, so negative scales flip into a valid rect).
    pub fn map_rect(&self, r: &Rect) -> Rect {
        let a = self.map_point(r.origin);
        let b = self.map_point(r.max());
        Rect::from_points(
            Point::new(a.x.min(b.x), a.y.min(b.y)),
            Point::new(a.x.max(b.x), a.y.max(b.y)),
        )
    }

    /// Uniform factor for lengths that cannot be scaled per axis (circular
    /// radii, blur, font size). Exact for uniform scales; for non-uniform
    /// scales this picks the smaller factor, so that shapes never grow
    /// beyond their mapped box.
    pub fn uniform_scale(&self) -> f32 {
        let s = self.sx.abs().min(self.sy.abs());
        if s.is_finite() { s } else { 0.0 }
    }
}

/// Corner radii for a GPUI quad of local size `local`. Radii are first
/// reduced so adjacent corners never overlap (CSS Backgrounds 3 §4.5
/// "Overlapping Curves"); GPUI would otherwise draw sharp seams. The display
/// list only routes circular radii here (`elliptical_radii` is unsupported),
/// so the horizontal radius is used.
pub fn corners(radii: &CornerRadii, local: Size, scale: f32) -> Corners<Pixels> {
    let n = radii.normalized_for(local);
    let r = |s: Size| {
        let v = s.width.min(s.height).max(0.0) * scale;
        px(if v.is_finite() { v } else { 0.0 })
    };
    Corners {
        top_left: r(n.top_left),
        top_right: r(n.top_right),
        bottom_right: r(n.bottom_right),
        bottom_left: r(n.bottom_left),
    }
}

/// Parameters for GPUI's 2-stop `linear_gradient` background that reproduce a
/// CSS gradient line from `start` to `end` with stops at `offsets` (fractions
/// of that line).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientMapping {
    /// GPUI angle in degrees (0 = towards the top, clockwise).
    pub angle: f32,
    /// GPUI stop percentages. They may fall outside `0..=1`; the shader
    /// clamps the interpolation parameter, which yields CSS's clamped extend.
    pub from: f32,
    pub to: f32,
}

/// Maps a gradient line onto GPUI's linear-gradient model.
///
/// CSS (Images 3 §3.1 "Linear Gradients") colors a point by its projection
/// onto the gradient line: `t = (p − start)·g / |g|²` with `g = end − start`.
/// GPUI's shader (`background_color`, tag 1, in each platform's shader
/// source) computes `u = (p − center)·d̂ / extent + ½`, where `d` is the unit
/// vector of `angle − 90°` with its short-side component scaled by the
/// rect's aspect ratio, and `extent` is the rect's width or height. It
/// interpolates by `(u − from) / (to − from)`.
///
/// Choosing `angle` so that `d̂ ∥ g` makes `u` an affine function of `t`:
/// `u = (|g|·t + k) / extent + ½` with `k = (start − center)·ĝ`. Mapping both
/// stop offsets through it preserves the interpolation exactly. Returns
/// `None` for a zero-length gradient line or an empty rect.
pub fn gradient_mapping(
    rect: &Rect,
    start: Point,
    end: Point,
    offsets: (f32, f32),
) -> Option<GradientMapping> {
    let (w, h) = (rect.width(), rect.height());
    let (gx, gy) = (end.x - start.x, end.y - start.y);
    let len = (gx * gx + gy * gy).sqrt();
    if !(w > 0.0 && h > 0.0 && len.is_finite() && len > 1e-6) {
        return None;
    }
    let (ux, uy) = (gx / len, gy / len);
    // Undo the shader's aspect squash so the squashed direction is ∥ g.
    let (px_, py_) = if w > h {
        (gx, gy * (w / h))
    } else {
        (gx * (h / w), gy)
    };
    let theta = py_.atan2(px_);
    let angle = (theta.to_degrees() + 90.0).rem_euclid(360.0);
    // Recompute the shader's extent from the angle it will see.
    let radians = (angle - 90.0).to_radians();
    let (mut dx, mut dy) = (radians.cos(), radians.sin());
    if w > h {
        dy *= h / w;
    } else {
        dx *= w / h;
    }
    let extent = if dx.abs() > dy.abs() { w } else { h };
    let c = rect.center();
    let k = (start.x - c.x) * ux + (start.y - c.y) * uy;
    let map = |o: f32| (len * o + k) / extent + 0.5;
    let mapping = GradientMapping {
        angle,
        from: map(offsets.0),
        to: map(offsets.1),
    };
    (mapping.angle.is_finite() && mapping.from.is_finite() && mapping.to.is_finite())
        .then_some(mapping)
}

/// Corner radius of a spread outer shadow (CSS Backgrounds 3 §6.1.1 "Shadow
/// Shape, Spread, and Knockout"): the border radius grows by the spread,
/// except that when the radius is smaller than the spread, the spread is
/// first multiplied by `1 + (r − 1)³`, where `r` is radius / spread, so that
/// sharp corners stay sharp. A negative spread shrinks the radius, floored at
/// zero.
pub fn spread_shadow_radius(radius: f32, spread: f32) -> f32 {
    if !(radius.is_finite() && spread.is_finite()) || radius <= 0.0 {
        return 0.0;
    }
    if spread >= 0.0 {
        if radius >= spread {
            radius + spread
        } else {
            let r = radius / spread - 1.0;
            radius + spread * (1.0 + r * r * r)
        }
    } else {
        (radius + spread).max(0.0)
    }
}

/// Spread radii for an outer shadow (applied per corner, circular).
pub fn spread_shadow_radii(radii: &CornerRadii, spread: f32) -> CornerRadii {
    let f = |s: Size| {
        let r = spread_shadow_radius(s.width.min(s.height), spread);
        Size::new(r, r)
    };
    CornerRadii {
        top_left: f(radii.top_left),
        top_right: f(radii.top_right),
        bottom_right: f(radii.bottom_right),
        bottom_left: f(radii.bottom_left),
    }
}

/// Content masks that cover `extent` minus the border box (CSS Backgrounds 3
/// §6.1.1: an outer shadow "is drawn outside the border edge only: it is
/// clipped inside the border-box of the element").
///
/// GPUI masks are rectangles, so the region is covered by four strips around
/// the border box. For a rounded border box, the corner squares (one radius
/// on each side) are added as well, because part of each square lies outside
/// the curve. Inside those squares the shadow is not knocked out, so a
/// transparent element shows the shadow behind its rounded corners. An
/// element with a background covers that area anyway.
pub fn outer_shadow_masks(border_box: &Rect, extent: &Rect, radii: [f32; 4]) -> Vec<Rect> {
    let b = border_box;
    let e = extent;
    let mut masks = Vec::with_capacity(8);
    let mut push = |x0: f32, y0: f32, x1: f32, y1: f32| {
        if x1 > x0 && y1 > y0 {
            masks.push(Rect::from_points(Point::new(x0, y0), Point::new(x1, y1)));
        }
    };
    if b.is_empty() {
        push(e.min_x(), e.min_y(), e.max_x(), e.max_y());
        return masks;
    }
    let top = b.min_y().clamp(e.min_y(), e.max_y());
    let bottom = b.max_y().clamp(e.min_y(), e.max_y());
    let left = b.min_x().clamp(e.min_x(), e.max_x());
    let right = b.max_x().clamp(e.min_x(), e.max_x());
    push(e.min_x(), e.min_y(), e.max_x(), top);
    push(e.min_x(), bottom, e.max_x(), e.max_y());
    push(e.min_x(), top, left, bottom);
    push(right, top, e.max_x(), bottom);
    let [tl, tr, br, bl] = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
    let mut corner = |x0: f32, y0: f32, x1: f32, y1: f32| {
        if let Some(r) = Rect::from_points(Point::new(x0, y0), Point::new(x1, y1)).intersection(e) {
            masks.push(r);
        }
    };
    if tl > 0.0 {
        corner(b.min_x(), b.min_y(), b.min_x() + tl, b.min_y() + tl);
    }
    if tr > 0.0 {
        corner(b.max_x() - tr, b.min_y(), b.max_x(), b.min_y() + tr);
    }
    if br > 0.0 {
        corner(b.max_x() - br, b.max_y() - br, b.max_x(), b.max_y());
    }
    if bl > 0.0 {
        corner(b.min_x(), b.max_y() - bl, b.min_x() + bl, b.max_y());
    }
    masks
}

/// The device pixel boundary nearest to logical coordinate `v`, rounding
/// halves toward zero like GPUI's `snap_bounds` (so it agrees with where GPUI
/// puts the edges of quads it snaps).
pub fn device_edge(v: f32, scale: f32) -> f32 {
    let scaled = v * scale;
    (scaled.abs() - 0.5).ceil().copysign(scaled)
}

/// Snap a content mask so that GPUI covers exactly the device pixels between
/// the nearest device boundaries of its edges.
///
/// GPUI expands each content mask outward to whole device pixels (floor of
/// the near edges, ceil of the far edges). Masks that tile a region (the
/// shadow strips of [`outer_shadow_masks`]) would then overlap by a pixel
/// wherever a shared edge is fractional, and that row would be drawn twice.
/// Exact logical values for device boundaries do not exist at every scale
/// (`l × 1.75` cannot always hit an integer in f32), so each edge is instead
/// placed a quarter device pixel *inside* its boundary: GPUI's floor/ceil then
/// lands exactly on the boundary. Non-finite input is returned unchanged.
pub fn snap_rect_to_device(r: &Rect, scale: f32) -> Rect {
    if !(r.is_finite() && scale.is_finite() && scale > 0.0) {
        return *r;
    }
    let near = |v: f32| (device_edge(v, scale) + 0.25) / scale;
    let far = |v: f32| (device_edge(v, scale) - 0.25) / scale;
    // Width/height become negative (empty) when both edges snap to the same
    // boundary; the mask then covers no pixels.
    Rect::new(
        near(r.min_x()),
        near(r.min_y()),
        far(r.max_x()) - near(r.min_x()),
        far(r.max_y()) - near(r.min_y()),
    )
}

/// Straight RGBA8 → straight BGRA8 laid out for GPUI's bilinear sprite
/// sampling, so a scaled image filters the way CSS images (and the software
/// backend) do:
///
/// 1. **Clamp to edge.** GPUI samples atlas tiles without clamping: at a
///    magnified image's edge the outer half texel blends with whatever lies
///    next to the tile (usually transparent atlas space), fading the edge.
///    The result therefore has a one-texel border that repeats the edge
///    texels; drawing it one texel larger than the image's destination puts
///    the real texels exactly where they belong and the border outside it.
/// 2. **No dark fringes.** GPUI filters straight-alpha texels, so a fully
///    transparent texel's stored color (often black) leaks into soft edges.
///    Premultiplied filtering, which CSS compositing implies, ignores it.
///    Each fully transparent texel therefore takes the alpha-weighted mean
///    color of its non-transparent neighbors (it stays transparent), which
///    makes straight filtering agree with premultiplied filtering between a
///    transparent texel and its neighbors.
///
/// Returns `(width + 2, height + 2, bgra)`, or `None` when `rgba` does not
/// hold `width × height` pixels.
pub fn clamped_bgra(width: u32, height: u32, rgba: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(4)? != rgba.len() {
        return None;
    }
    let texel = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * w + x) * 4;
        match rgba.get(i..i + 4) {
            Some(p) => [p[0], p[1], p[2], p[3]],
            None => [0; 4],
        }
    };
    // Color of a texel after bleeding (alpha unchanged), in RGBA order.
    let bled = |x: usize, y: usize| -> [u8; 4] {
        let p = texel(x, y);
        if p[3] != 0 {
            return p;
        }
        let mut acc = [0u32; 3];
        let mut weight = 0u32;
        for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
            for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                let q = texel(nx, ny);
                let a = u32::from(q[3]);
                for c in 0..3 {
                    acc[c] += u32::from(q[c]) * a;
                }
                weight += a;
            }
        }
        if weight == 0 {
            return p;
        }
        let mean = |c: usize| ((acc[c] + weight / 2) / weight).min(255) as u8;
        [mean(0), mean(1), mean(2), 0]
    };
    let (out_w, out_h) = (w.checked_add(2)?, h.checked_add(2)?);
    let out_stride = out_w.checked_mul(4)?;
    let mut out = vec![0u8; out_h.checked_mul(out_stride)?];
    // Every output texel copies its nearest interior texel, so the border
    // repeats the edges. Each source row is converted once, into its output
    // row; the border rows are copies of the first and last.
    let swizzle = |p: &[u8; 4]| [p[2], p[1], p[0], p[3]];
    for (sy, line) in rgba.chunks_exact(w * 4).enumerate() {
        let Some(dst) = out.get_mut((sy + 1) * out_stride..(sy + 2) * out_stride) else {
            continue;
        };
        let interior = &mut dst[4..out_stride - 4];
        let texels = line.as_chunks::<4>().0;
        if texels.iter().all(|p| p[3] != 0) {
            // Common case (opaque photos): a plain channel swizzle.
            for (d, p) in interior.as_chunks_mut::<4>().0.iter_mut().zip(texels) {
                *d = swizzle(p);
            }
        } else {
            for (x, d) in interior.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *d = swizzle(&bled(x, sy));
            }
        }
        let first: [u8; 4] = [dst[4], dst[5], dst[6], dst[7]];
        dst[..4].copy_from_slice(&first);
        let n = out_stride;
        let last: [u8; 4] = [dst[n - 8], dst[n - 7], dst[n - 6], dst[n - 5]];
        dst[n - 4..].copy_from_slice(&last);
    }
    let (top, rest) = out.split_at_mut(out_stride);
    top.copy_from_slice(rest.get(..out_stride)?);
    let bottom = (out_h - 1) * out_stride;
    let (rest, last) = out.split_at_mut(bottom);
    last.copy_from_slice(rest.get(bottom - out_stride..)?);
    Some((u32::try_from(out_w).ok()?, u32::try_from(out_h).ok()?, out))
}

/// Premultiplied RGBA8 (software layers) → straight BGRA8 (GPUI), with
/// `opacity` multiplied into alpha.
pub fn premultiplied_rgba_to_bgra(rgba: &[u8], opacity: f32) -> Vec<u8> {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut out = vec![0u8; rgba.len() - rgba.len() % 4];
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0)
    {
        let a = src[3];
        if a == 0 {
            continue;
        }
        let un = |c: u8| ((u32::from(c.min(a)) * 255 + u32::from(a) / 2) / u32::from(a)) as u8;
        dst[0] = un(src[2]);
        dst[1] = un(src[1]);
        dst[2] = un(src[0]);
        dst[3] = (f32::from(a) * opacity).round() as u8;
    }
    out
}

/// Downsample straight RGBA8 by an integer `factor` with an alpha-weighted
/// box filter, so transparent pixels do not darken edges. Used for images
/// whose edge exceeds [`MAX_IMAGE_EDGE`]. Returns `(width, height, pixels)`.
pub fn downsample_rgba(width: u32, height: u32, rgba: &[u8], factor: u32) -> (u32, u32, Vec<u8>) {
    let factor = factor.max(1);
    let out_w = width.div_ceil(factor).max(1);
    let out_h = height.div_ceil(factor).max(1);
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    for oy in 0..out_h {
        for ox in 0..out_w {
            let mut acc = [0u64; 4];
            let mut count = 0u64;
            for sy in oy * factor..((oy + 1) * factor).min(height) {
                for sx in ox * factor..((ox + 1) * factor).min(width) {
                    let i = (sy as usize * width as usize + sx as usize) * 4;
                    let Some(p) = rgba.get(i..i + 4) else {
                        continue;
                    };
                    let a = u64::from(p[3]);
                    acc[0] += u64::from(p[0]) * a;
                    acc[1] += u64::from(p[1]) * a;
                    acc[2] += u64::from(p[2]) * a;
                    acc[3] += a;
                    count += 1;
                }
            }
            let o = (oy as usize * out_w as usize + ox as usize) * 4;
            if let Some(dst) = out.get_mut(o..o + 4)
                && count > 0
                && acc[3] > 0
            {
                dst[0] = (acc[0] / acc[3]) as u8;
                dst[1] = (acc[1] / acc[3]) as u8;
                dst[2] = (acc[2] / acc[3]) as u8;
                dst[3] = (acc[3] / count) as u8;
            }
        }
    }
    (out_w, out_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GPUI's shader interpolation parameter (before clamping), transcribed
    /// from `background_color` tag 1.
    fn shader_t(rect: &Rect, m: &GradientMapping, p: Point) -> f32 {
        let (w, h) = (rect.width(), rect.height());
        let radians = (m.angle.rem_euclid(360.0) - 90.0).to_radians();
        let (mut dx, mut dy) = (radians.cos(), radians.sin());
        if w > h {
            dy *= h / w;
        } else {
            dx *= w / h;
        }
        let extent = if dx.abs() > dy.abs() { w } else { h };
        let len = (dx * dx + dy * dy).sqrt();
        let span = m.to - m.from;
        let c = rect.center();
        let dot = (p.x - c.x) * dx + (p.y - c.y) * dy;
        dot / (len * extent * span) + (0.5 - m.from) / span
    }

    /// CSS interpolation parameter for stops at `offsets`.
    fn css_t(start: Point, end: Point, offsets: (f32, f32), p: Point) -> f32 {
        let (gx, gy) = (end.x - start.x, end.y - start.y);
        let t = ((p.x - start.x) * gx + (p.y - start.y) * gy) / (gx * gx + gy * gy);
        (t - offsets.0) / (offsets.1 - offsets.0)
    }

    #[test]
    fn horizontal_gradient_maps_to_ninety_degrees() {
        let r = Rect::new(0.0, 0.0, 200.0, 100.0);
        let m = gradient_mapping(
            &r,
            Point::new(0.0, 50.0),
            Point::new(200.0, 50.0),
            (0.0, 1.0),
        )
        .unwrap_or_else(|| panic!("mapping"));
        assert!((m.angle - 90.0).abs() < 1e-4, "{m:?}");
        assert!(m.from.abs() < 1e-5 && (m.to - 1.0).abs() < 1e-5, "{m:?}");
    }

    #[test]
    fn arbitrary_gradient_lines_match_css_projection() {
        let rects = [
            Rect::new(10.0, 20.0, 300.0, 80.0),
            Rect::new(-5.0, 0.0, 60.0, 240.0),
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ];
        let lines = [
            (Point::new(0.0, 0.0), Point::new(300.0, 100.0)),
            (Point::new(50.0, 200.0), Point::new(40.0, 10.0)),
            (Point::new(-30.0, 5.0), Point::new(90.0, 5.0)),
            (Point::new(20.0, 20.0), Point::new(20.0, 90.0)),
        ];
        let offsets = [(0.0, 1.0), (0.25, 0.6), (-0.5, 1.5)];
        for r in &rects {
            for (s, e) in lines {
                for o in offsets {
                    let m = gradient_mapping(r, s, e, o).unwrap_or_else(|| panic!("mapping"));
                    for (fx, fy) in [(0.0, 0.0), (1.0, 1.0), (0.3, 0.8), (0.9, 0.1), (0.5, 0.5)] {
                        let p = Point::new(r.x() + fx * r.width(), r.y() + fy * r.height());
                        let a = shader_t(r, &m, p);
                        let b = css_t(s, e, o, p);
                        assert!(
                            (a - b).abs() < 1e-3,
                            "{r:?} {s:?}->{e:?} {o:?} at {p:?}: {a} vs {b}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn degenerate_gradients_are_rejected() {
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        let p = Point::new(3.0, 3.0);
        assert!(gradient_mapping(&r, p, p, (0.0, 1.0)).is_none());
        assert!(gradient_mapping(&Rect::ZERO, p, Point::new(9.0, 9.0), (0.0, 1.0)).is_none());
        let nan = Point::new(f32::NAN, 0.0);
        assert!(gradient_mapping(&r, nan, p, (0.0, 1.0)).is_none());
    }

    #[test]
    fn spread_radius_rules() {
        // Radius ≥ spread: plain addition.
        assert_eq!(spread_shadow_radius(20.0, 10.0), 30.0);
        // Sharp corners stay sharp.
        assert_eq!(spread_shadow_radius(0.0, 10.0), 0.0);
        // r = 0.5 → proportion 1 + (−0.5)³ = 0.875.
        assert!((spread_shadow_radius(5.0, 10.0) - (5.0 + 8.75)).abs() < 1e-5);
        // Negative spread shrinks, floored at zero.
        assert_eq!(spread_shadow_radius(8.0, -3.0), 5.0);
        assert_eq!(spread_shadow_radius(2.0, -3.0), 0.0);
        assert_eq!(spread_shadow_radius(f32::NAN, 1.0), 0.0);
    }

    #[test]
    fn shadow_masks_exclude_the_border_box() {
        let b = Rect::new(10.0, 10.0, 100.0, 50.0);
        let e = Rect::new(0.0, 0.0, 130.0, 80.0);
        let masks = outer_shadow_masks(&b, &e, [0.0; 4]);
        assert_eq!(masks.len(), 4);
        let area: f32 = masks.iter().map(|m| m.width() * m.height()).sum();
        assert!((area - (130.0 * 80.0 - 100.0 * 50.0)).abs() < 1e-3);
        for m in &masks {
            assert!(
                m.intersection(&b).is_none(),
                "{m:?} overlaps the border box"
            );
        }
        let rounded = outer_shadow_masks(&b, &e, [8.0, 0.0, 8.0, 0.0]);
        assert_eq!(rounded.len(), 6);
        // Extent entirely inside the border box: nothing to draw.
        assert!(outer_shadow_masks(&b, &Rect::new(20.0, 20.0, 10.0, 10.0), [0.0; 4]).is_empty());
    }

    #[test]
    fn snapped_masks_tile_exactly() {
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 3.0] {
            for i in 0..2000 {
                let edge = i as f32 * 0.137 - 50.0;
                let a = snap_rect_to_device(&Rect::new(edge - 40.0, 0.0, 40.0, 10.0), scale);
                let b = snap_rect_to_device(&Rect::new(edge, 0.0, 30.0, 10.0), scale);
                // GPUI's cover_bounds: floor the near edge, ceil the far edge.
                let a_end = (a.max_x() * scale).ceil();
                let b_start = (b.min_x() * scale).floor();
                assert_eq!(a_end, b_start, "edge {edge} at scale {scale}");
                assert_eq!(b_start, device_edge(edge, scale));
            }
        }
        // Edges that snap to the same boundary give an empty mask.
        assert!(snap_rect_to_device(&Rect::new(10.1, 0.0, 0.2, 5.0), 1.0).is_empty());
        let nan = Rect::new(f32::NAN, 0.0, 1.0, 1.0);
        assert!(snap_rect_to_device(&nan, 2.0).x().is_nan());
    }

    #[test]
    fn pixel_format_conversions() {
        // Premultiplied (64, 0, 128, 128) → straight BGRA (255, 0, 128, 128).
        let out = premultiplied_rgba_to_bgra(&[64, 0, 128, 128, 0, 0, 0, 0, 9, 9, 9, 255], 1.0);
        assert_eq!(out, [255, 0, 128, 128, 0, 0, 0, 0, 9, 9, 9, 255]);
        // Malformed premultiplied data (color > alpha) is clamped.
        assert_eq!(
            premultiplied_rgba_to_bgra(&[200, 0, 0, 100], 0.5),
            [0, 0, 255, 50]
        );
        // Trailing partial pixels are dropped.
        assert_eq!(premultiplied_rgba_to_bgra(&[1, 2, 3], 1.0).len(), 0);
    }

    #[test]
    fn clamped_images_repeat_edges_and_bleed_color_into_transparency() {
        // 2×1: opaque red, then transparent black.
        let (w, h, px) = clamped_bgra(2, 1, &[255, 0, 0, 255, 0, 0, 0, 0]).unwrap();
        assert_eq!((w, h), (4, 3));
        let red = [0, 0, 255, 255];
        // The transparent texel takes its neighbor's color, keeping alpha 0.
        let clear_red = [0, 0, 255, 0];
        for row in px.chunks(16) {
            assert_eq!(row[0..4], red, "left border repeats the edge");
            assert_eq!(row[4..8], red);
            assert_eq!(row[8..12], clear_red);
            assert_eq!(row[12..16], clear_red, "right border repeats the edge");
        }
        // Isolated transparency keeps its color; semi-transparent texels are
        // untouched.
        let (_, _, px) = clamped_bgra(1, 1, &[10, 20, 30, 0]).unwrap();
        assert_eq!(px[16..20], [30, 20, 10, 0]);
        let (_, _, px) = clamped_bgra(1, 1, &[10, 20, 30, 40]).unwrap();
        assert_eq!(px[16..20], [30, 20, 10, 40]);
        // Malformed input.
        assert!(clamped_bgra(2, 2, &[0; 15]).is_none());
        assert!(clamped_bgra(0, 2, &[]).is_none());
    }

    #[test]
    fn clamped_conversion_matches_the_texel_by_texel_definition() {
        // Every output texel is the bled nearest interior texel, swizzled
        // (the definition the row-wise conversion must keep).
        let (w, h) = (7usize, 5usize);
        let mut seed = 0x2545_f491u32;
        let rgba: Vec<u8> = (0..w * h * 4)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let v = (seed >> 16) as u8;
                // Rows 1 and 3 have transparent texels; the rest are opaque.
                match (i % 4, (i / 4) / w) {
                    (3, 1 | 3) if v.is_multiple_of(3) => 0,
                    (3, _) => v.max(1),
                    _ => v,
                }
            })
            .collect();
        let (ow, oh, out) = clamped_bgra(w as u32, h as u32, &rgba).unwrap();
        assert_eq!((ow, oh), (w as u32 + 2, h as u32 + 2));
        let texel = |x: usize, y: usize| {
            let i = (y * w + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        let bled = |x: usize, y: usize| {
            let p = texel(x, y);
            if p[3] != 0 {
                return p;
            }
            let (mut acc, mut weight) = ([0u32; 3], 0u32);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let q = texel(nx, ny);
                    for c in 0..3 {
                        acc[c] += u32::from(q[c]) * u32::from(q[3]);
                    }
                    weight += u32::from(q[3]);
                }
            }
            if weight == 0 {
                return p;
            }
            let mean = |c: usize| ((acc[c] + weight / 2) / weight).min(255) as u8;
            [mean(0), mean(1), mean(2), 0]
        };
        for oy in 0..h + 2 {
            for ox in 0..w + 2 {
                let p = bled(
                    ox.saturating_sub(1).min(w - 1),
                    oy.saturating_sub(1).min(h - 1),
                );
                let o = (oy * (w + 2) + ox) * 4;
                assert_eq!(
                    out[o..o + 4],
                    [p[2], p[1], p[0], p[3]],
                    "texel ({ox}, {oy})"
                );
            }
        }
    }

    #[test]
    fn downsampling_weights_by_alpha() {
        // 2×1 image: opaque red + fully transparent green → opaque-ish red.
        let (w, h, px) = downsample_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 0], 2);
        assert_eq!((w, h), (1, 1));
        assert_eq!(px, [255, 0, 0, 127]);
        let (w, h, _) = downsample_rgba(5, 3, &[0; 60], 2);
        assert_eq!((w, h), (3, 2));
        // Short buffers do not panic.
        let _ = downsample_rgba(4, 4, &[0; 7], 2);
    }

    #[test]
    fn axis_transform_maps_and_normalizes() {
        let t = AxisTransform::from_transform(&Transform2D::new(-2.0, 0.0, 0.0, 3.0, 10.0, 5.0));
        let r = t.map_rect(&Rect::new(1.0, 1.0, 2.0, 2.0));
        assert_eq!(r, Rect::new(4.0, 8.0, 4.0, 6.0));
        assert_eq!(t.uniform_scale(), 2.0);
        assert!(t.exact);
    }

    #[test]
    fn corners_are_normalized_and_scaled() {
        let c = corners(&CornerRadii::uniform(80.0), Size::new(100.0, 100.0), 2.0);
        assert_eq!(f32::from(c.top_left), 100.0);
    }
}
