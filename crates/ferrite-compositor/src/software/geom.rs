//! Geometry helpers shared by the software backend: integer pixel rects,
//! transform conversion, rounded-rectangle paths with elliptical corners,
//! corner-radius normalization and robust device-space path preparation.

use ferrite_gfx::{CornerRadii, Point, Rect, SideOffsets, Size, Transform2D};
use tiny_skia::{Path, PathBuilder, PathSegment, Transform};

/// Cubic Bézier control-point factor for a quarter ellipse: `4/3 · (√2 − 1)`.
pub(crate) const KAPPA: f32 = 0.552_284_8;

/// Device coordinates are clamped to this magnitude before any integer
/// conversion so that pixel arithmetic can never overflow `i32`.
const COORD_LIMIT: f32 = (1 << 24) as f32;

/// Paths whose device bounds exceed the visible area by more than this are
/// clipped to it before rasterization (keeps the rasterizer's fixed-point
/// math in range for hostile geometry).
const SAFE_MARGIN: i32 = 4096;

/// Integer pixel rectangle `[x0, x1) × [y0, y1)`. May be empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub const EMPTY: IRect = IRect {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    };

    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn from_size(width: u32, height: u32) -> Self {
        let w = i32::try_from(width).unwrap_or(i32::MAX);
        let h = i32::try_from(height).unwrap_or(i32::MAX);
        Self::new(0, 0, w, h)
    }

    /// Smallest pixel rect covering the float bounds (floor/ceil). `None` for
    /// non-finite input.
    pub fn round_out(min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Option<Self> {
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return None;
        }
        let c = |v: f32| v.clamp(-COORD_LIMIT, COORD_LIMIT);
        Some(Self::new(
            c(min_x).floor() as i32,
            c(min_y).floor() as i32,
            c(max_x).ceil() as i32,
            c(max_y).ceil() as i32,
        ))
    }

    pub fn from_ts_rect(r: &tiny_skia::Rect) -> Option<Self> {
        Self::round_out(r.left(), r.top(), r.right(), r.bottom())
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub fn width(&self) -> u32 {
        u32::try_from(self.x1.saturating_sub(self.x0)).unwrap_or(0)
    }

    pub fn height(&self) -> u32 {
        u32::try_from(self.y1.saturating_sub(self.y0)).unwrap_or(0)
    }

    pub fn area(&self) -> u64 {
        if self.is_empty() {
            0
        } else {
            u64::from(self.width()) * u64::from(self.height())
        }
    }

    pub fn intersect(&self, o: &IRect) -> IRect {
        let r = IRect::new(
            self.x0.max(o.x0),
            self.y0.max(o.y0),
            self.x1.min(o.x1),
            self.y1.min(o.y1),
        );
        if r.is_empty() { IRect::EMPTY } else { r }
    }

    /// Smallest rect containing both (empty rects are ignored).
    pub fn union(&self, o: &IRect) -> IRect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        IRect::new(
            self.x0.min(o.x0),
            self.y0.min(o.y0),
            self.x1.max(o.x1),
            self.y1.max(o.y1),
        )
    }

    /// True when `o` lies entirely inside `self` (empty `o` is always contained).
    pub fn contains(&self, o: &IRect) -> bool {
        o.is_empty() || (o.x0 >= self.x0 && o.y0 >= self.y0 && o.x1 <= self.x1 && o.y1 <= self.y1)
    }

    pub fn inflate(&self, d: i32) -> IRect {
        if self.is_empty() {
            return *self;
        }
        let r = IRect::new(
            self.x0.saturating_sub(d),
            self.y0.saturating_sub(d),
            self.x1.saturating_add(d),
            self.y1.saturating_add(d),
        );
        if r.is_empty() { IRect::EMPTY } else { r }
    }
}

/// Our column-vector affine transform → tiny-skia's (same layout).
pub(crate) fn to_ts(t: &Transform2D) -> Transform {
    Transform::from_row(t.a, t.b, t.c, t.d, t.e, t.f)
}

/// A transform drawing can use: finite and invertible.
pub(crate) fn is_usable(ts: &Transform) -> bool {
    ts.is_finite() && ts.invert().is_some()
}

/// Geometric-mean scale of the linear part (`√|det|`): the isotropic scale
/// used for blur radii, glyph rasterization sizes and tessellation tolerances.
pub(crate) fn uniform_scale(ts: &Transform) -> f32 {
    let det = ts.sx * ts.sy - ts.kx * ts.ky;
    let s = det.abs().sqrt();
    if s.is_finite() { s } else { 0.0 }
}

/// True for scale + translate transforms (no rotation or skew).
pub(crate) fn is_axis_aligned(ts: &Transform) -> bool {
    ts.kx == 0.0 && ts.ky == 0.0
}

pub(crate) fn map_point(ts: &Transform, x: f32, y: f32) -> (f32, f32) {
    (ts.sx * x + ts.kx * y + ts.tx, ts.ky * x + ts.sy * y + ts.ty)
}

/// Rounds to the nearest integer, halves toward zero: the rounding GPUI
/// snaps quads and sprites to device pixels with (`round_half_toward_zero`
/// in GPUI's `util.rs`).
pub(crate) fn round_half_toward_zero(v: f32) -> f32 {
    (v.abs() - 0.5).ceil().copysign(v)
}

/// Device-space distance below which a coordinate counts as on the pixel
/// grid when rounding outward.
const SNAP_EPSILON: f32 = 1.0 / 256.0;

/// How [`snap_rect`] moves edges onto the device pixel grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Snap {
    /// Each edge to the nearest device pixel (halves toward zero), as GPUI
    /// snaps quads and image sprites (and browsers snap box backgrounds and
    /// borders).
    Nearest,
    /// Near edges down and far edges up: the smallest pixel-aligned rect
    /// covering the input, as GPUI snaps content masks.
    Cover,
}

/// `rect` (local space) with the edges of its device image under `ts`
/// moved onto whole device pixels, so that both compositor backends put
/// axis-aligned edges on the same pixels: the GPUI backend's quads, sprites
/// and content masks are snapped by GPUI, and fractional edges anti-aliased
/// here would differ from them by up to a pixel of partial coverage.
/// Unchanged when `ts` rotates or skews, or anything is not finite.
pub(crate) fn snap_rect(rect: &Rect, ts: &Transform, mode: Snap) -> Rect {
    if !is_axis_aligned(ts) || !rect.is_finite() || ts.sx == 0.0 || ts.sy == 0.0 {
        return *rect;
    }
    let (ax, ay) = map_point(ts, rect.min_x(), rect.min_y());
    let (bx, by) = map_point(ts, rect.max_x(), rect.max_y());
    let snap = |a: f32, b: f32| {
        let (lo, hi) = (a.min(b), a.max(b));
        match mode {
            Snap::Nearest => {
                let lo = round_half_toward_zero(lo);
                (lo, round_half_toward_zero(hi).max(lo))
            }
            // Float noise (20.000002 from 10.000001 × 2) must not grow the
            // rect by a whole pixel.
            Snap::Cover => (
                (lo + SNAP_EPSILON).floor(),
                (hi - SNAP_EPSILON).ceil().max(lo.floor()),
            ),
        }
    };
    let (x0, x1) = snap(ax, bx);
    let (y0, y1) = snap(ay, by);
    // Back to local space (axis-aligned: per-axis affine).
    let (lx0, lx1) = ((x0 - ts.tx) / ts.sx, (x1 - ts.tx) / ts.sx);
    let (ly0, ly1) = ((y0 - ts.ty) / ts.sy, (y1 - ts.ty) / ts.sy);
    let snapped = Rect::new(
        lx0.min(lx1),
        ly0.min(ly1),
        (lx1 - lx0).abs(),
        (ly1 - ly0).abs(),
    );
    if snapped.is_finite() { snapped } else { *rect }
}

/// A stroke width (local units along an axis whose device scale is
/// `scale`) rounded to whole device pixels, at least one pixel unless it is
/// zero: GPUI's rule for border widths (`round_stroke_to_device_pixel`), so
/// thin borders neither vanish nor blur.
pub(crate) fn snap_stroke(width: f32, scale: f32) -> f32 {
    let scale = scale.abs();
    if !(width.is_finite() && width > 0.0 && scale.is_finite() && scale > 0.0) {
        return width;
    }
    round_half_toward_zero(width * scale).max(1.0) / scale
}

/// Pixel bounds of `rect` mapped through `ts` (its transformed bounding box).
pub(crate) fn device_bounds(ts: &Transform, rect: &Rect) -> Option<IRect> {
    if !rect.is_finite() {
        return None;
    }
    let pts = [
        map_point(ts, rect.min_x(), rect.min_y()),
        map_point(ts, rect.max_x(), rect.min_y()),
        map_point(ts, rect.min_x(), rect.max_y()),
        map_point(ts, rect.max_x(), rect.max_y()),
    ];
    let mut min = pts[0];
    let mut max = pts[0];
    for p in &pts[1..] {
        min.0 = min.0.min(p.0);
        min.1 = min.1.min(p.1);
        max.0 = max.0.max(p.0);
        max.1 = max.1.max(p.1);
    }
    IRect::round_out(min.0, min.1, max.0, max.1)
}

/// Replace NaN/negative radius components with zero, and make a corner square
/// when either of its radii is zero (CSS Backgrounds 3 §4.1: "If either length
/// is zero, the corner is square, not rounded").
pub(crate) fn sanitize_radii(r: &CornerRadii) -> CornerRadii {
    let s = |c: Size| {
        let w = if c.width.is_finite() { c.width } else { 0.0 };
        let h = if c.height.is_finite() { c.height } else { 0.0 };
        if w > 0.0 && h > 0.0 {
            Size::new(w, h)
        } else {
            Size::ZERO
        }
    };
    CornerRadii {
        top_left: s(r.top_left),
        top_right: s(r.top_right),
        bottom_right: s(r.bottom_right),
        bottom_left: s(r.bottom_left),
    }
}

/// Used radii for a box of `size`: sanitized, then proportionally reduced so
/// adjacent curves never overlap (CSS Backgrounds 3 §4.5 "Overlapping Curves",
/// §5.5 in the 2014 CR numbering: `f = min(Lᵢ/Sᵢ)`, all radii × `f` when
/// `f < 1`).
pub(crate) fn used_radii(r: &CornerRadii, size: Size) -> CornerRadii {
    let r = sanitize_radii(r);
    if r.is_zero() {
        return CornerRadii::ZERO;
    }
    let size = Size::new(size.width.max(0.0), size.height.max(0.0));
    sanitize_radii(&r.normalized_for(size))
}

/// Shadow-shape corner radius after expanding the box by `e` (outer shadows:
/// `e = spread`; inner shadows: `e = −spread`). CSS Backgrounds 3 §6.1.1: the
/// radius grows by `e`, but when `r < e` the expansion is first multiplied by
/// `1 + (r/e − 1)³` so small radii stay sharp; shrinking floors at zero.
pub(crate) fn spread_radius(r: f32, e: f32) -> f32 {
    if r.is_nan() || r <= 0.0 || !e.is_finite() {
        return if r > 0.0 && r.is_finite() { r } else { 0.0 };
    }
    let mut e = e;
    if e > 0.0 && r < e {
        let ratio = r / e - 1.0;
        e *= 1.0 + ratio * ratio * ratio;
    }
    (r + e).max(0.0)
}

/// Radii of a shadow shape whose box was expanded by `e` (see [`spread_radius`]).
pub(crate) fn spread_radii(r: &CornerRadii, e: f32) -> CornerRadii {
    let s = |c: Size| Size::new(spread_radius(c.width, e), spread_radius(c.height, e));
    sanitize_radii(&CornerRadii {
        top_left: s(r.top_left),
        top_right: s(r.top_right),
        bottom_right: s(r.bottom_right),
        bottom_left: s(r.bottom_left),
    })
}

/// Sanitized per-side widths (NaN / negative → 0).
pub(crate) fn sanitize_offsets(s: &SideOffsets) -> SideOffsets {
    let f = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    SideOffsets::new(f(s.top), f(s.right), f(s.bottom), f(s.left))
}

/// Append a closed, clockwise rounded-rectangle contour. `radii` must already
/// be the used (normalized) radii for `rect`. Corners are quarter ellipses
/// approximated by one cubic each (max radial error ≈ 0.03 % of the radius).
pub(crate) fn push_rrect(pb: &mut PathBuilder, rect: &Rect, radii: &CornerRadii) {
    let (x0, y0, x1, y1) = (rect.min_x(), rect.min_y(), rect.max_x(), rect.max_y());
    let tl = radii.top_left;
    let tr = radii.top_right;
    let br = radii.bottom_right;
    let bl = radii.bottom_left;
    let k = KAPPA;
    pb.move_to(x0 + tl.width, y0);
    pb.line_to(x1 - tr.width, y0);
    if tr.width > 0.0 && tr.height > 0.0 {
        pb.cubic_to(
            x1 - tr.width + tr.width * k,
            y0,
            x1,
            y0 + tr.height - tr.height * k,
            x1,
            y0 + tr.height,
        );
    }
    pb.line_to(x1, y1 - br.height);
    if br.width > 0.0 && br.height > 0.0 {
        pb.cubic_to(
            x1,
            y1 - br.height + br.height * k,
            x1 - br.width + br.width * k,
            y1,
            x1 - br.width,
            y1,
        );
    }
    pb.line_to(x0 + bl.width, y1);
    if bl.width > 0.0 && bl.height > 0.0 {
        pb.cubic_to(
            x0 + bl.width - bl.width * k,
            y1,
            x0,
            y1 - bl.height + bl.height * k,
            x0,
            y1 - bl.height,
        );
    }
    pb.line_to(x0, y0 + tl.height);
    if tl.width > 0.0 && tl.height > 0.0 {
        pb.cubic_to(
            x0,
            y0 + tl.height - tl.height * k,
            x0 + tl.width - tl.width * k,
            y0,
            x0 + tl.width,
            y0,
        );
    }
    pb.close();
}

/// Rounded-rectangle path (radii are normalized here). `None` for empty or
/// non-finite rectangles.
pub(crate) fn rrect_path(rect: &Rect, radii: &CornerRadii) -> Option<Path> {
    if !rect.is_finite() || rect.is_empty() {
        return None;
    }
    let radii = used_radii(radii, rect.size);
    let mut pb = PathBuilder::new();
    push_rrect(&mut pb, rect, &radii);
    pb.finish()
}

/// Most verbs a clip path may have; longer (hostile) paths clip to their
/// bounds instead (reported to `ferrite://compat`).
pub(crate) const MAX_CLIP_PATH_VERBS: usize = 1 << 16;

/// A display-list clip path as a tiny-skia path in the same (local) space.
/// `None` when it has a non-finite point or encloses nothing. A path that
/// does not start with `MoveTo` starts at its first point; after `Close`,
/// drawing continues from the closed subpath's start (SVG 2 §9.3.4).
pub(crate) fn clip_path_to_ts(path: &ferrite_paint::display_list::ClipPath) -> Option<Path> {
    use ferrite_paint::display_list::PathVerb;
    let finite = |p: &Point| p.x.is_finite() && p.y.is_finite();
    let mut pb = PathBuilder::new();
    let mut started = false;
    let start = |pb: &mut PathBuilder, started: &mut bool, p: &Point| {
        if !*started {
            pb.move_to(p.x, p.y);
            *started = true;
        }
    };
    for verb in &path.verbs {
        match verb {
            PathVerb::MoveTo(p) => {
                if !finite(p) {
                    return None;
                }
                pb.move_to(p.x, p.y);
                started = true;
            }
            PathVerb::LineTo(p) => {
                if !finite(p) {
                    return None;
                }
                start(&mut pb, &mut started, p);
                pb.line_to(p.x, p.y);
            }
            PathVerb::QuadTo(c, p) => {
                if !(finite(c) && finite(p)) {
                    return None;
                }
                start(&mut pb, &mut started, c);
                pb.quad_to(c.x, c.y, p.x, p.y);
            }
            PathVerb::CubicTo(c1, c2, p) => {
                if !(finite(c1) && finite(c2) && finite(p)) {
                    return None;
                }
                start(&mut pb, &mut started, c1);
                pb.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y);
            }
            PathVerb::Close => pb.close(),
        }
    }
    pb.finish()
}

/// Sample the ellipse arc `θ ∈ [a0, a1]` (`x = cx + rx·cosθ`, `y = cy + ry·sinθ`,
/// y down) into `out` as a polyline, excluding the start point. `segments`
/// must be ≥ 1.
pub(crate) fn sample_arc(
    out: &mut Vec<Point>,
    center: Point,
    rx: f32,
    ry: f32,
    a0: f32,
    a1: f32,
    segments: usize,
) {
    let n = segments.max(1);
    for i in 1..=n {
        let t = f64::from(a0) + f64::from(a1 - a0) * (i as f64 / n as f64);
        let (s, c) = sin_cos(t);
        out.push(Point::new(center.x + rx * c, center.y + ry * s));
    }
}

/// `(sin, cos)` evaluated in f64 and rounded to f32, so results agree across
/// platform math libraries (an f64 ulp difference practically never changes
/// the rounded f32), keeping output bit-identical everywhere.
pub(crate) fn sin_cos(t: f64) -> (f32, f32) {
    let (s, c) = t.sin_cos();
    (s as f32, c as f32)
}

/// Number of polyline segments for an arc of `angle` radians on an ellipse
/// with largest radius `r`, at `scale` device px per unit (~1.5 device px per
/// segment, bounded).
pub(crate) fn arc_segments(angle: f32, r: f32, scale: f32) -> usize {
    let len = (angle.abs() * r.abs() * scale.max(0.0)) / 1.5;
    if len.is_finite() {
        (len.ceil() as usize).clamp(2, 256)
    } else {
        2
    }
}

/// Prepare a device-space path for rasterization: when it extends far beyond
/// `visible` (e.g. hostile 1e30 geometry), flatten it and clip every contour to
/// a safe window around `visible` (Sutherland–Hodgman against a rectangle,
/// which preserves the winding number of every point inside the window), so
/// the rasterizer only ever sees coordinates in a small range.
pub(crate) fn safe_device_path(path: Path, visible: &IRect) -> Option<Path> {
    let window = visible.inflate(SAFE_MARGIN);
    let b = path.bounds();
    let inside = b.left() >= window.x0 as f32
        && b.top() >= window.y0 as f32
        && b.right() <= window.x1 as f32
        && b.bottom() <= window.y1 as f32;
    if inside {
        return Some(path);
    }
    if window.is_empty() {
        return None;
    }
    let (wx0, wy0, wx1, wy1) = (
        window.x0 as f32,
        window.y0 as f32,
        window.x1 as f32,
        window.y1 as f32,
    );
    let mut contours: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let mut last = (0.0f32, 0.0f32);
    const MAX_POINTS: usize = 1 << 16;
    let mut total = 0usize;
    let push_curve = |cur: &mut Vec<(f32, f32)>, total: &mut usize, pts: &[(f32, f32)]| {
        // Flatten a quadratic / cubic Bézier by uniform subdivision (the
        // control polygon length bounds the curve length).
        let mut extent: f32 = 0.0;
        for w in pts.windows(2) {
            extent += ((w[1].0 - w[0].0).abs() + (w[1].1 - w[0].1).abs()).min(1e9);
        }
        let n = ((extent / 4.0).sqrt().ceil() as usize).clamp(1, 512);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let p = match *pts {
                [a, b, c] => (
                    u * u * a.0 + 2.0 * u * t * b.0 + t * t * c.0,
                    u * u * a.1 + 2.0 * u * t * b.1 + t * t * c.1,
                ),
                [a, b, c, d] => (
                    u * u * u * a.0
                        + 3.0 * u * u * t * b.0
                        + 3.0 * u * t * t * c.0
                        + t * t * t * d.0,
                    u * u * u * a.1
                        + 3.0 * u * u * t * b.1
                        + 3.0 * u * t * t * c.1
                        + t * t * t * d.1,
                ),
                _ => return,
            };
            if *total < MAX_POINTS {
                cur.push(p);
                *total += 1;
            }
        }
    };
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                if cur.len() >= 3 {
                    contours.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
                cur.push((p.x, p.y));
                last = (p.x, p.y);
            }
            PathSegment::LineTo(p) => {
                if total < MAX_POINTS {
                    cur.push((p.x, p.y));
                    total += 1;
                }
                last = (p.x, p.y);
            }
            PathSegment::QuadTo(p1, p) => {
                push_curve(&mut cur, &mut total, &[last, (p1.x, p1.y), (p.x, p.y)]);
                last = (p.x, p.y);
            }
            PathSegment::CubicTo(p1, p2, p) => {
                push_curve(
                    &mut cur,
                    &mut total,
                    &[last, (p1.x, p1.y), (p2.x, p2.y), (p.x, p.y)],
                );
                last = (p.x, p.y);
            }
            PathSegment::Close => {
                if cur.len() >= 3 {
                    contours.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
        }
    }
    if cur.len() >= 3 {
        contours.push(cur);
    }
    let mut pb = PathBuilder::new();
    for c in contours {
        let mut poly = c;
        // Clip against the four window edges in turn.
        for edge in 0..4 {
            let inside = |p: &(f32, f32)| match edge {
                0 => p.0 >= wx0,
                1 => p.0 <= wx1,
                2 => p.1 >= wy0,
                _ => p.1 <= wy1,
            };
            let cross = |a: &(f32, f32), b: &(f32, f32)| -> (f32, f32) {
                let (bound, horizontal) = match edge {
                    0 => (wx0, true),
                    1 => (wx1, true),
                    2 => (wy0, false),
                    _ => (wy1, false),
                };
                if horizontal {
                    let d = b.0 - a.0;
                    let t = if d != 0.0 { (bound - a.0) / d } else { 0.0 };
                    (bound, a.1 + (b.1 - a.1) * t)
                } else {
                    let d = b.1 - a.1;
                    let t = if d != 0.0 { (bound - a.1) / d } else { 0.0 };
                    (a.0 + (b.0 - a.0) * t, bound)
                }
            };
            let mut out = Vec::with_capacity(poly.len() + 4);
            let n = poly.len();
            for i in 0..n {
                let cur_p = poly[i];
                let prev = poly[(i + n - 1) % n];
                let ci = inside(&cur_p);
                let pi = inside(&prev);
                if ci {
                    if !pi {
                        out.push(cross(&prev, &cur_p));
                    }
                    out.push(cur_p);
                } else if pi {
                    out.push(cross(&prev, &cur_p));
                }
            }
            poly = out;
            if poly.len() < 3 {
                break;
            }
        }
        if poly.len() < 3 {
            continue;
        }
        let mut first = true;
        for (x, y) in poly {
            let (x, y) = (x.clamp(wx0, wx1), y.clamp(wy0, wy1));
            if first {
                pb.move_to(x, y);
                first = false;
            } else {
                pb.line_to(x, y);
            }
        }
        pb.close();
    }
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_radius_matches_spec_example() {
        // CSS Backgrounds 3 §6.1.1: r = 10px, spread 20px → 27.5px.
        assert!((spread_radius(10.0, 20.0) - 27.5).abs() < 1e-4);
        assert_eq!(spread_radius(0.0, 20.0), 0.0);
        assert_eq!(spread_radius(30.0, 20.0), 50.0);
        assert_eq!(spread_radius(10.0, -20.0), 0.0);
    }

    #[test]
    fn irect_ops() {
        let a = IRect::new(0, 0, 10, 10);
        assert_eq!(
            a.intersect(&IRect::new(5, 5, 20, 20)),
            IRect::new(5, 5, 10, 10)
        );
        assert!(a.intersect(&IRect::new(20, 20, 30, 30)).is_empty());
        assert!(a.contains(&IRect::new(1, 1, 2, 2)));
        assert_eq!(
            IRect::round_out(0.5, 0.5, 1.5, 1.5),
            Some(IRect::new(0, 0, 2, 2))
        );
        assert_eq!(IRect::round_out(f32::NAN, 0.0, 1.0, 1.0), None);
    }

    #[test]
    fn huge_paths_are_clipped_to_a_safe_window() {
        let p =
            PathBuilder::from_rect(tiny_skia::Rect::from_ltrb(-1e30, -1e30, 1e30, 1e30).unwrap());
        let safe = safe_device_path(p, &IRect::new(0, 0, 100, 100)).unwrap();
        let b = safe.bounds();
        assert!(b.left() >= -5000.0 && b.right() <= 5200.0);
    }
}
