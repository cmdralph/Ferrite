//! Recognizing clip paths that are rectangles or rounded rectangles, so
//! backends without path clips (GPUI) draw `clip-path: inset(...)`,
//! `circle()`, `ellipse()` and rectangular `polygon()`s with their ordinary
//! clips instead of a fallback layer, and both backends treat them the same
//! way (pixel-snapped rectangular clips, CSS Masking 1 §5).

use ferrite_gfx::{CornerRadii, Point, Rect, Size};
use ferrite_paint::display_list::{ClipPath, PathVerb};

/// Paths with more verbs are never rectangles (a rounded rectangle needs at
/// most 10: a move, four lines, four arcs and a close).
const MAX_VERBS: usize = 16;

/// Control points of a quarter-ellipse arc lie this fraction of the radius
/// from the arc's ends towards the corner (`4/3 · (√2 − 1)`)...
const KAPPA: f32 = 0.552_284_8;
/// ...give or take this much (paint may round differently).
const KAPPA_TOLERANCE: f32 = 0.02;

#[derive(Clone, Copy, Debug)]
enum Segment {
    Line(Point, Point),
    Cubic(Point, Point, Point, Point),
}

/// The four corners, clockwise from the top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Corner {
    TopLeft = 0,
    TopRight = 1,
    BottomRight = 2,
    BottomLeft = 3,
}

/// The rectangle and corner radii `path` is exactly the outline of (as one
/// closed contour, in either direction, from any starting point): a
/// rectangle of four axis-aligned edges, or a rounded rectangle whose
/// corners are quarter ellipses drawn as one cubic Bézier each (the standard
/// approximation, as `circle()`, `ellipse()` and `inset(... round ...)`
/// produce). Either fill rule gives the same region for such a contour.
/// `None` for anything else, including non-finite or empty paths.
pub fn clip_path_as_rounded_rect(path: &ClipPath) -> Option<(Rect, CornerRadii)> {
    if path.verbs.len() > MAX_VERBS {
        return None;
    }
    let segments = contour(&path.verbs)?;
    let rect = bounds(&segments)?;
    let scale = rect
        .min_x()
        .abs()
        .max(rect.min_y().abs())
        .max(rect.max_x().abs())
        .max(rect.max_y().abs());
    let eps = (1e-3f32).max(scale * 1e-5);
    let near = |a: f32, b: f32| (a - b).abs() <= eps;
    let (x0, y0, x1, y1) = (rect.min_x(), rect.min_y(), rect.max_x(), rect.max_y());
    let corner_at = |p: Point| -> Option<Corner> {
        match (near(p.x, x0), near(p.x, x1), near(p.y, y0), near(p.y, y1)) {
            (true, _, true, _) => Some(Corner::TopLeft),
            (_, true, true, _) => Some(Corner::TopRight),
            (_, true, _, true) => Some(Corner::BottomRight),
            (true, _, _, true) => Some(Corner::BottomLeft),
            _ => None,
        }
    };
    let corner_point = |c: Corner| match c {
        Corner::TopLeft => Point::new(x0, y0),
        Corner::TopRight => Point::new(x1, y0),
        Corner::BottomRight => Point::new(x1, y1),
        Corner::BottomLeft => Point::new(x0, y1),
    };
    // Per corner: the arc's radii (zero: a sharp corner).
    let mut radii: [Option<Size>; 4] = [None; 4];
    // Straight runs per edge (top, right, bottom, left) as intervals along
    // the edge.
    let mut runs: [Vec<(f32, f32)>; 4] = Default::default();
    for segment in &segments {
        match *segment {
            Segment::Line(a, b) => {
                let edge = if near(a.y, b.y) && near(a.y, y0) {
                    0
                } else if near(a.x, b.x) && near(a.x, x1) {
                    1
                } else if near(a.y, b.y) && near(a.y, y1) {
                    2
                } else if near(a.x, b.x) && near(a.x, x0) {
                    3
                } else {
                    return None;
                };
                let (lo, hi) = if edge % 2 == 0 {
                    (a.x, b.x)
                } else {
                    (a.y, b.y)
                };
                runs[edge].push((lo.min(hi), lo.max(hi)));
            }
            Segment::Cubic(a, c1, c2, b) => {
                // A corner arc runs from a point on one edge to a point on
                // the adjacent edge, bulging towards their shared corner.
                let k = corner_shared(a, b, &near, (x0, y0, x1, y1))?;
                let kp = corner_point(k);
                if !control_point_ok(a, c1, kp, eps) || !control_point_ok(b, c2, kp, eps) {
                    return None;
                }
                let rx = (kp.x - a.x).abs().max((kp.x - b.x).abs());
                let ry = (kp.y - a.y).abs().max((kp.y - b.y).abs());
                let slot = &mut radii[k as usize];
                if slot.is_some() || rx <= eps || ry <= eps {
                    return None;
                }
                *slot = Some(Size::new(rx, ry));
            }
        }
    }
    // Sharp corners: the contour must pass through the corner point itself.
    for (i, slot) in radii.iter_mut().enumerate() {
        if slot.is_none() {
            let corner = [
                Corner::TopLeft,
                Corner::TopRight,
                Corner::BottomRight,
                Corner::BottomLeft,
            ][i];
            let touches = segments.iter().any(|s| match *s {
                Segment::Line(a, b) => corner_at(a) == Some(corner) || corner_at(b) == Some(corner),
                Segment::Cubic(..) => false,
            });
            if !touches {
                return None;
            }
            *slot = Some(Size::new(0.0, 0.0));
        }
    }
    let [tl, tr, br, bl] = radii.map(|r| r.unwrap_or(Size::new(0.0, 0.0)));
    // Each edge's straight part (between its corners' arcs) is covered by
    // the lines on it exactly once.
    let straight = [
        (x0 + tl.width, x1 - tr.width),
        (y0 + tr.height, y1 - br.height),
        (x0 + bl.width, x1 - br.width),
        (y0 + tl.height, y1 - bl.height),
    ];
    for (runs, (from, to)) in runs.iter_mut().zip(straight) {
        if to < from - eps {
            return None;
        }
        runs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut at = from;
        for &(lo, hi) in runs.iter() {
            if !near(lo, at) {
                return None;
            }
            at = hi;
        }
        if !near(at, to.max(from)) {
            return None;
        }
    }
    Some((
        rect,
        CornerRadii {
            top_left: tl,
            top_right: tr,
            bottom_right: br,
            bottom_left: bl,
        },
    ))
}

/// The segments of `verbs` if they form exactly one contour (a leading
/// `MoveTo`, lines and cubics, an optional final `Close`), closed
/// implicitly as filling does; zero-length lines are dropped.
fn contour(verbs: &[PathVerb]) -> Option<Vec<Segment>> {
    let mut iter = verbs.iter();
    let PathVerb::MoveTo(start) = *iter.next()? else {
        return None;
    };
    let mut segments = Vec::with_capacity(verbs.len());
    let mut at = start;
    let mut closed = false;
    for verb in iter {
        if closed {
            return None;
        }
        match *verb {
            PathVerb::LineTo(p) => {
                segments.push(Segment::Line(at, p));
                at = p;
            }
            PathVerb::CubicTo(c1, c2, p) => {
                segments.push(Segment::Cubic(at, c1, c2, p));
                at = p;
            }
            PathVerb::Close => closed = true,
            PathVerb::MoveTo(_) | PathVerb::QuadTo(..) => return None,
        }
    }
    if at != start {
        segments.push(Segment::Line(at, start));
    }
    segments.retain(|s| !matches!(s, Segment::Line(a, b) if a == b));
    (!segments.is_empty()).then_some(segments)
}

/// Bounds of every point (control points included); `None` when one is not
/// finite or the box is empty.
fn bounds(segments: &[Segment]) -> Option<Rect> {
    let mut min = Point::new(f32::INFINITY, f32::INFINITY);
    let mut max = Point::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut add = |p: Point| {
        min = Point::new(min.x.min(p.x), min.y.min(p.y));
        max = Point::new(max.x.max(p.x), max.y.max(p.y));
        p.x.is_finite() && p.y.is_finite()
    };
    for s in segments {
        let ok = match *s {
            Segment::Line(a, b) => add(a) & add(b),
            Segment::Cubic(a, c1, c2, b) => add(a) & add(c1) & add(c2) & add(b),
        };
        if !ok {
            return None;
        }
    }
    let rect = Rect::from_points(min, max);
    (rect.is_finite() && !rect.is_empty()).then_some(rect)
}

/// The corner an arc from `a` to `b` turns around: one end on a horizontal
/// edge, the other on the adjacent vertical edge.
fn corner_shared(
    a: Point,
    b: Point,
    near: &impl Fn(f32, f32) -> bool,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
) -> Option<Corner> {
    let horizontal = |p: Point| {
        if near(p.y, y0) {
            Some(0)
        } else if near(p.y, y1) {
            Some(1)
        } else {
            None
        }
    };
    let vertical = |p: Point| {
        if near(p.x, x0) {
            Some(0)
        } else if near(p.x, x1) {
            Some(1)
        } else {
            None
        }
    };
    // Which end lies on a horizontal edge (y fixed) and which on a vertical
    // one (x fixed); an end on both is a corner point, not an arc end.
    let pick = |h: Point, v: Point| -> Option<(u8, u8)> {
        let hy = horizontal(h)?;
        let vx = vertical(v)?;
        if vertical(h).is_some() || horizontal(v).is_some() {
            return None;
        }
        Some((hy, vx))
    };
    let (hy, vx) = pick(a, b).or_else(|| pick(b, a))?;
    Some(match (hy, vx) {
        (0, 0) => Corner::TopLeft,
        (0, _) => Corner::TopRight,
        (_, 0) => Corner::BottomLeft,
        _ => Corner::BottomRight,
    })
}

/// Whether control point `c` of an arc ending at `end` sits on the segment
/// from `end` to the corner `k`, at [`KAPPA`] of its length.
fn control_point_ok(end: Point, c: Point, k: Point, eps: f32) -> bool {
    let (dx, dy) = (k.x - end.x, k.y - end.y);
    let len2 = dx * dx + dy * dy;
    if !(len2.is_finite() && len2 > 0.0) {
        return false;
    }
    let (cx, cy) = (c.x - end.x, c.y - end.y);
    let t = (cx * dx + cy * dy) / len2;
    // Distance of `c` from the line through `end` and `k`.
    let off = (cx * dy - cy * dx).abs() / len2.sqrt();
    (t - KAPPA).abs() <= KAPPA_TOLERANCE && off <= eps.max(len2.sqrt() * 1e-3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_paint::display_list::FillRule;

    fn path(verbs: Vec<PathVerb>) -> ClipPath {
        ClipPath {
            verbs,
            fill_rule: FillRule::NonZero,
            bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
        }
    }

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    /// An ellipse as four cubics, the way `ellipse()` is usually drawn.
    fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32, clockwise: bool) -> Vec<PathVerb> {
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        let mut v = vec![PathVerb::MoveTo(p(cx + rx, cy))];
        if clockwise {
            v.push(PathVerb::CubicTo(
                p(cx + rx, cy + ky),
                p(cx + kx, cy + ry),
                p(cx, cy + ry),
            ));
            v.push(PathVerb::CubicTo(
                p(cx - kx, cy + ry),
                p(cx - rx, cy + ky),
                p(cx - rx, cy),
            ));
            v.push(PathVerb::CubicTo(
                p(cx - rx, cy - ky),
                p(cx - kx, cy - ry),
                p(cx, cy - ry),
            ));
            v.push(PathVerb::CubicTo(
                p(cx + kx, cy - ry),
                p(cx + rx, cy - ky),
                p(cx + rx, cy),
            ));
        } else {
            v.push(PathVerb::CubicTo(
                p(cx + rx, cy - ky),
                p(cx + kx, cy - ry),
                p(cx, cy - ry),
            ));
            v.push(PathVerb::CubicTo(
                p(cx - kx, cy - ry),
                p(cx - rx, cy - ky),
                p(cx - rx, cy),
            ));
            v.push(PathVerb::CubicTo(
                p(cx - rx, cy + ky),
                p(cx - kx, cy + ry),
                p(cx, cy + ry),
            ));
            v.push(PathVerb::CubicTo(
                p(cx + kx, cy + ry),
                p(cx + rx, cy + ky),
                p(cx + rx, cy),
            ));
        }
        v.push(PathVerb::Close);
        v
    }

    #[test]
    fn rectangles_in_any_direction() {
        let cw = path(vec![
            PathVerb::MoveTo(p(10.0, 20.0)),
            PathVerb::LineTo(p(60.0, 20.0)),
            PathVerb::LineTo(p(60.0, 50.0)),
            PathVerb::LineTo(p(10.0, 50.0)),
            PathVerb::Close,
        ]);
        let expected = Some((Rect::new(10.0, 20.0, 50.0, 30.0), CornerRadii::ZERO));
        assert_eq!(clip_path_as_rounded_rect(&cw), expected);
        // Counter-clockwise, from another corner, without Close.
        let ccw = path(vec![
            PathVerb::MoveTo(p(60.0, 50.0)),
            PathVerb::LineTo(p(60.0, 20.0)),
            PathVerb::LineTo(p(10.0, 20.0)),
            PathVerb::LineTo(p(10.0, 50.0)),
        ]);
        assert_eq!(clip_path_as_rounded_rect(&ccw), expected);
        // A collinear extra vertex on an edge is still a rectangle.
        let split = path(vec![
            PathVerb::MoveTo(p(10.0, 20.0)),
            PathVerb::LineTo(p(30.0, 20.0)),
            PathVerb::LineTo(p(60.0, 20.0)),
            PathVerb::LineTo(p(60.0, 50.0)),
            PathVerb::LineTo(p(10.0, 50.0)),
            PathVerb::Close,
        ]);
        assert_eq!(clip_path_as_rounded_rect(&split), expected);
    }

    #[test]
    fn other_polygons_are_not_rectangles() {
        let triangle = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(100.0, 0.0)),
            PathVerb::LineTo(p(0.0, 100.0)),
            PathVerb::Close,
        ]);
        assert!(clip_path_as_rounded_rect(&triangle).is_none());
        // An L shape has only axis-aligned edges but is no rectangle.
        let l_shape = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(50.0, 0.0)),
            PathVerb::LineTo(p(50.0, 50.0)),
            PathVerb::LineTo(p(100.0, 50.0)),
            PathVerb::LineTo(p(100.0, 100.0)),
            PathVerb::LineTo(p(0.0, 100.0)),
            PathVerb::Close,
        ]);
        assert!(clip_path_as_rounded_rect(&l_shape).is_none());
        // A rectangle traced twice over one edge.
        let doubled = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(100.0, 0.0)),
            PathVerb::LineTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(100.0, 0.0)),
            PathVerb::LineTo(p(100.0, 100.0)),
            PathVerb::LineTo(p(0.0, 100.0)),
            PathVerb::Close,
        ]);
        assert!(clip_path_as_rounded_rect(&doubled).is_none());
        // Two contours.
        let two = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(10.0, 0.0)),
            PathVerb::LineTo(p(10.0, 10.0)),
            PathVerb::Close,
            PathVerb::MoveTo(p(20.0, 20.0)),
            PathVerb::LineTo(p(30.0, 20.0)),
        ]);
        assert!(clip_path_as_rounded_rect(&two).is_none());
        let nan = path(vec![
            PathVerb::MoveTo(p(f32::NAN, 0.0)),
            PathVerb::LineTo(p(100.0, 0.0)),
            PathVerb::LineTo(p(100.0, 100.0)),
            PathVerb::LineTo(p(0.0, 100.0)),
        ]);
        assert!(clip_path_as_rounded_rect(&nan).is_none());
        assert!(clip_path_as_rounded_rect(&path(vec![])).is_none());
    }

    #[test]
    fn circles_ellipses_and_rounded_rectangles() {
        for clockwise in [true, false] {
            let circle = path(ellipse(50.0, 40.0, 30.0, 30.0, clockwise));
            assert_eq!(
                clip_path_as_rounded_rect(&circle),
                Some((
                    Rect::new(20.0, 10.0, 60.0, 60.0),
                    CornerRadii::uniform(30.0)
                ))
            );
            let e = path(ellipse(50.0, 40.0, 40.0, 20.0, clockwise));
            let (rect, radii) = clip_path_as_rounded_rect(&e).unwrap_or_else(|| panic!("ellipse"));
            assert_eq!(rect, Rect::new(10.0, 20.0, 80.0, 40.0));
            assert_eq!(radii.top_left, Size::new(40.0, 20.0));
            assert_eq!(radii.bottom_right, Size::new(40.0, 20.0));
        }
        // inset(0 round 8px 0 0 0) on 100x50: one rounded corner.
        let k = 8.0 * KAPPA;
        let rr = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(92.0, 0.0)),
            PathVerb::CubicTo(p(92.0 + k, 0.0), p(100.0, 8.0 - k), p(100.0, 8.0)),
            PathVerb::LineTo(p(100.0, 50.0)),
            PathVerb::LineTo(p(0.0, 50.0)),
            PathVerb::Close,
        ]);
        let (rect, radii) = clip_path_as_rounded_rect(&rr).unwrap_or_else(|| panic!("rrect"));
        assert_eq!(rect, Rect::new(0.0, 0.0, 100.0, 50.0));
        assert_eq!(radii.top_right, Size::new(8.0, 8.0));
        assert!(radii.top_left.width == 0.0 && radii.bottom_left.width == 0.0);
        // A cubic bulging the wrong way (control points away from the
        // corner) is not an arc of this rectangle.
        let bad = path(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(92.0, 0.0)),
            PathVerb::CubicTo(p(92.0, 8.0 - k), p(100.0 - k, 8.0), p(100.0, 8.0)),
            PathVerb::LineTo(p(100.0, 50.0)),
            PathVerb::LineTo(p(0.0, 50.0)),
            PathVerb::Close,
        ]);
        assert!(clip_path_as_rounded_rect(&bad).is_none());
    }
}
