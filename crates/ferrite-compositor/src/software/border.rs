//! Border geometry (CSS Backgrounds 3 §3 "Borders" and §4 "Rounded Corners";
//! §4 and §5 in the 2014 CR numbering).
//!
//! The border area is the ring between the border edge (outer rounded rect)
//! and the padding edge (inner rounded rect, radii = outer radii − widths,
//! §4.2 "Corner Shaping"). Each side owns a region of that ring bounded by
//! two corner split lines. Per §4.4 "Color and Style Transitions" a
//! transition must stay inside the box spanned by the corner's radii and the
//! inner-curve center; we split each corner along the diagonal of that
//! corner box (outer corner → corner of `max(radius, width)` box), which is
//! the 45°/width-ratio miter for square corners, and give the whole corner to
//! the other side when one side has zero width.
//!
//! Styles (§3.2 "Line Patterns"): `solid`, `double` (two lines of a third of
//! the width each), `groove`/`ridge` (two halves shaded oppositely),
//! `inset`/`outset` (whole side shaded), `dashed` (square-ended dashes laid
//! along the side's center line with a full dash at both ends) and `dotted`
//! (round dots centered on the center line, one at each end). Shading uses
//! the Gecko/WebRender model: the dark variant is `rgb × 2/3`, the light
//! variant is the color itself, and black maps to 30 % / 70 % gray.

use ferrite_gfx::{Color, CornerRadii, Point, Rect, SideOffsets, Size};
use ferrite_paint::{Border, BorderSide, BorderStyle};
use tiny_skia::{FillRule, Path, PathBuilder, Stroke};

use super::geom::{arc_segments, push_rrect, sample_arc, sanitize_offsets, sin_cos, used_radii};

/// Most dashes / dots emitted per side (longer sides stretch the pattern).
const MAX_MARKS_PER_SIDE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

pub(crate) const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

/// Resolved border geometry in local (CSS px) space.
pub(crate) struct BorderGeometry {
    pub rect: Rect,
    pub radii: CornerRadii,
    pub widths: SideOffsets,
}

impl BorderGeometry {
    /// `None` for empty / non-finite boxes. Widths that together exceed the
    /// box are scaled down proportionally (cannot happen for layout output).
    pub fn new(border: &Border) -> Option<Self> {
        let rect = border.rect;
        if !rect.is_finite() || rect.is_empty() {
            return None;
        }
        let mut w = sanitize_offsets(&border.widths());
        let hsum = w.left + w.right;
        if hsum > rect.width() {
            let f = rect.width() / hsum;
            w.left *= f;
            w.right *= f;
        }
        let vsum = w.top + w.bottom;
        if vsum > rect.height() {
            let f = rect.height() / vsum;
            w.top *= f;
            w.bottom *= f;
        }
        Some(Self {
            rect,
            radii: used_radii(&border.radii, rect.size),
            widths: w,
        })
    }

    pub fn width_of(&self, side: Side) -> f32 {
        match side {
            Side::Top => self.widths.top,
            Side::Right => self.widths.right,
            Side::Bottom => self.widths.bottom,
            Side::Left => self.widths.left,
        }
    }

    /// The border box inset by `f` × the border widths, with radii shrunk
    /// accordingly (§4.2); `None` once it becomes empty.
    fn inset(&self, f: f32) -> Option<(Rect, CornerRadii)> {
        if f <= 0.0 {
            return Some((self.rect, self.radii));
        }
        let s = SideOffsets::new(
            self.widths.top * f,
            self.widths.right * f,
            self.widths.bottom * f,
            self.widths.left * f,
        );
        let r = self.rect.inset(&s);
        if r.is_empty() {
            return None;
        }
        // The inner radii fit by construction except when an outer curve's
        // center lies past the opposite padding edge (§4.2 note); normalize
        // so the contour stays simple.
        Some((r, used_radii(&self.radii.shrink(&s), r.size)))
    }

    /// The band of the ring between insets `f0 < f1` (0 = border edge,
    /// 1 = padding edge), to be filled with the even-odd rule.
    pub fn band(&self, f0: f32, f1: f32) -> Option<Path> {
        let (outer, outer_r) = self.inset(f0)?;
        let mut pb = PathBuilder::new();
        push_rrect(&mut pb, &outer, &outer_r);
        if let Some((inner, inner_r)) = self.inset(f1) {
            push_rrect(&mut pb, &inner, &inner_r);
        }
        pb.finish()
    }

    /// Corner boxes `(w, h)` for TL, TR, BR, BL: `max(radius, adjacent width)`
    /// per axis, scaled so opposite boxes on a side never overlap.
    fn corner_boxes(&self) -> [Size; 4] {
        let r = &self.radii;
        let w = &self.widths;
        let mut b = [
            Size::new(r.top_left.width.max(w.left), r.top_left.height.max(w.top)),
            Size::new(
                r.top_right.width.max(w.right),
                r.top_right.height.max(w.top),
            ),
            Size::new(
                r.bottom_right.width.max(w.right),
                r.bottom_right.height.max(w.bottom),
            ),
            Size::new(
                r.bottom_left.width.max(w.left),
                r.bottom_left.height.max(w.bottom),
            ),
        ];
        let (bw, bh) = (self.rect.width(), self.rect.height());
        let mut fit = |i: usize, j: usize, horizontal: bool| {
            let (a, c) = if horizontal {
                (b[i].width, b[j].width)
            } else {
                (b[i].height, b[j].height)
            };
            let len = if horizontal { bw } else { bh };
            if a + c > len && a + c > 0.0 {
                let f = len / (a + c);
                if horizontal {
                    b[i].width *= f;
                    b[j].width *= f;
                } else {
                    b[i].height *= f;
                    b[j].height *= f;
                }
            }
        };
        fit(0, 1, true);
        fit(3, 2, true);
        fit(0, 3, false);
        fit(1, 2, false);
        b
    }

    /// Inner endpoints of the four corner split lines (TL, TR, BR, BL).
    fn split_points(&self) -> [Point; 4] {
        let b = self.corner_boxes();
        let (x0, y0, x1, y1) = (
            self.rect.min_x(),
            self.rect.min_y(),
            self.rect.max_x(),
            self.rect.max_y(),
        );
        let w = &self.widths;
        // (horizontal side width, vertical side width) per corner.
        let adj = [
            (w.top, w.left),
            (w.top, w.right),
            (w.bottom, w.right),
            (w.bottom, w.left),
        ];
        let sign = [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
        let outer = [
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ];
        let mut out = [Point::ZERO; 4];
        for i in 0..4 {
            let (wh, wv) = adj[i];
            let (mut cw, mut ch) = (b[i].width, b[i].height);
            // §4.4: "If one of these borders is zero-width, then the other
            // border takes up the entire transitional area."
            if wv <= 0.0 && wh > 0.0 {
                cw = 0.0;
            } else if wh <= 0.0 && wv > 0.0 {
                ch = 0.0;
            }
            out[i] = Point::new(outer[i].x + sign[i].0 * cw, outer[i].y + sign[i].1 * ch);
        }
        out
    }

    /// The region of the plane owned by `side`: a quad between the two
    /// corner split lines, pushed at least `bleed` units outside the border
    /// box so anti-aliasing at the box edge is not applied twice. Each split
    /// line is extended beyond its outer corner along its own direction, so
    /// the color transition stays on the line from the outer corner to the
    /// split point however unequal the adjoining widths are (CSS
    /// Backgrounds 3 §4.4); only an axis-parallel split (one side without
    /// width) is pushed out diagonally instead.
    pub fn side_region(&self, side: Side, bleed: f32) -> Option<Path> {
        let inner = self.split_points();
        let (x0, y0, x1, y1) = (
            self.rect.min_x(),
            self.rect.min_y(),
            self.rect.max_x(),
            self.rect.max_y(),
        );
        let corners = [
            (Point::new(x0, y0), (-1.0, -1.0)),
            (Point::new(x1, y0), (1.0, -1.0)),
            (Point::new(x1, y1), (1.0, 1.0)),
            (Point::new(x0, y1), (-1.0, 1.0)),
        ];
        let o: [Point; 4] = std::array::from_fn(|i| {
            let (corner, (sx, sy)) = corners[i];
            let (dx, dy) = (corner.x - inner[i].x, corner.y - inner[i].y);
            let shortest = dx.abs().min(dy.abs());
            if shortest > 1e-6 && (dx * sx) > 0.0 && (dy * sy) > 0.0 {
                let k = (bleed / shortest).min(1000.0);
                let p = Point::new(corner.x + dx * k, corner.y + dy * k);
                if p.x.is_finite() && p.y.is_finite() {
                    return p;
                }
            }
            Point::new(corner.x + sx * bleed, corner.y + sy * bleed)
        });
        let quad = match side {
            Side::Top => [o[0], o[1], inner[1], inner[0]],
            Side::Right => [o[1], o[2], inner[2], inner[1]],
            Side::Bottom => [o[2], o[3], inner[3], inner[2]],
            Side::Left => [o[3], o[0], inner[0], inner[3]],
        };
        let mut pb = PathBuilder::new();
        pb.move_to(quad[0].x, quad[0].y);
        for p in &quad[1..] {
            pb.line_to(p.x, p.y);
        }
        pb.close();
        pb.finish()
    }

    /// Center line of `side` as a polyline, running clockwise from the
    /// corner split point at its start to the one at its end (through the
    /// center curves of rounded corners). `scale` is device px per unit.
    pub fn center_line(&self, side: Side, scale: f32) -> Vec<Point> {
        let (first, second) = match side {
            Side::Top => (0, 1),
            Side::Right => (1, 2),
            Side::Bottom => (2, 3),
            Side::Left => (3, 0),
        };
        let mut pts = Vec::new();
        // Corner arcs run clockwise too, so the side owns the part of its
        // first corner's arc after the split and of its second corner's arc
        // before the split.
        for (corner, owns_tail) in [(first, true), (second, false)] {
            match self.center_corner(corner) {
                CenterCorner::Square(q) => pts.push(q),
                CenterCorner::Arc {
                    center,
                    rx,
                    ry,
                    range,
                    split,
                } => {
                    let (a0, a1) = if owns_tail {
                        (split, range.1)
                    } else {
                        (range.0, split)
                    };
                    let (s, c) = sin_cos(f64::from(a0));
                    pts.push(Point::new(center.x + rx * c, center.y + ry * s));
                    let n = arc_segments(a1 - a0, rx.max(ry), scale);
                    sample_arc(&mut pts, center, rx, ry, a0, a1, n);
                }
            }
        }
        pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6);
        pts
    }

    /// The center curve of corner `i` and where the side split crosses it.
    fn center_corner(&self, i: usize) -> CenterCorner {
        use std::f32::consts::{FRAC_PI_2, PI};
        let (x0, y0, x1, y1) = (
            self.rect.min_x(),
            self.rect.min_y(),
            self.rect.max_x(),
            self.rect.max_y(),
        );
        let w = &self.widths;
        let (r, wh, wv, outer, sx, sy, range) = match i {
            0 => (
                self.radii.top_left,
                w.top,
                w.left,
                Point::new(x0, y0),
                1.0,
                1.0,
                (PI, 1.5 * PI),
            ),
            1 => (
                self.radii.top_right,
                w.top,
                w.right,
                Point::new(x1, y0),
                -1.0,
                1.0,
                (1.5 * PI, 2.0 * PI),
            ),
            2 => (
                self.radii.bottom_right,
                w.bottom,
                w.right,
                Point::new(x1, y1),
                -1.0,
                -1.0,
                (0.0, FRAC_PI_2),
            ),
            _ => (
                self.radii.bottom_left,
                w.bottom,
                w.left,
                Point::new(x0, y1),
                1.0,
                -1.0,
                (FRAC_PI_2, PI),
            ),
        };
        let square =
            CenterCorner::Square(Point::new(outer.x + sx * wv / 2.0, outer.y + sy * wh / 2.0));
        let rx = r.width - wv / 2.0;
        let ry = r.height - wh / 2.0;
        if !(rx > 0.0 && ry > 0.0) {
            return square;
        }
        let center = Point::new(outer.x + sx * r.width, outer.y + sy * r.height);
        // Intersect the split line outer → inner with the center ellipse.
        let inner = self.split_points()[i];
        let (dx, dy) = (inner.x - outer.x, inner.y - outer.y);
        let ux = (outer.x - center.x) / rx;
        let uy = (outer.y - center.y) / ry;
        let vx = dx / rx;
        let vy = dy / ry;
        let a = vx * vx + vy * vy;
        let b = ux * vx + uy * vy;
        let c = ux * ux + uy * uy - 1.0;
        let disc = b * b - a * c;
        let split = if a > 1e-12 && disc >= 0.0 {
            let t = (-b - disc.sqrt()) / a;
            let px = ux + t * vx;
            let py = uy + t * vy;
            let mut phi = f64::from(py).atan2(f64::from(px)) as f32;
            if phi < range.0 - 1e-4 {
                phi += 2.0 * PI;
            }
            phi.clamp(range.0, range.1)
        } else {
            (range.0 + range.1) / 2.0
        };
        CenterCorner::Arc {
            center,
            rx,
            ry,
            range,
            split,
        }
    }
}

/// A corner of a side's center line.
enum CenterCorner {
    /// Square (or too tight to curve): the center lines meet at a point.
    Square(Point),
    /// Elliptical center curve; `range` is the corner's parametric angle
    /// range (clockwise) and `split` where the side split crosses it.
    Arc {
        center: Point,
        rx: f32,
        ry: f32,
        range: (f32, f32),
        split: f32,
    },
}

/// Gecko/WebRender 3D shading: dark = rgb × 2/3, light = rgb; black → 30 %/70 % gray.
pub(crate) fn shade(color: Color, lighter: bool) -> Color {
    let c = color.sanitized();
    if c.r != 0.0 || c.g != 0.0 || c.b != 0.0 {
        if lighter {
            c
        } else {
            Color::new(c.r * 2.0 / 3.0, c.g * 2.0 / 3.0, c.b * 2.0 / 3.0, c.a)
        }
    } else {
        let v = if lighter { 0.7 } else { 0.3 };
        Color::new(v, v, v, c.a)
    }
}

/// One filled band of a side: `(f0, f1, color)` in inset fractions.
pub(crate) type Band = (f32, f32, Color);

/// How a side is painted.
pub(crate) enum SidePaint {
    Bands(Vec<Band>),
    Dashes,
    Dots,
}

/// The paint recipe for one side (§3.2 "Line Patterns").
pub(crate) fn side_paint(side: Side, s: &BorderSide, width: f32) -> SidePaint {
    let top_left = matches!(side, Side::Top | Side::Left);
    let c = s.color;
    match s.style {
        BorderStyle::None | BorderStyle::Hidden => SidePaint::Bands(Vec::new()),
        BorderStyle::Solid => SidePaint::Bands(vec![(0.0, 1.0, c)]),
        BorderStyle::Double => {
            if width < 3.0 {
                SidePaint::Bands(vec![(0.0, 1.0, c)])
            } else {
                SidePaint::Bands(vec![(0.0, 1.0 / 3.0, c), (2.0 / 3.0, 1.0, c)])
            }
        }
        // groove: "carved in": outer half dark on top/left, light on bottom/right.
        BorderStyle::Groove => SidePaint::Bands(vec![
            (0.0, 0.5, shade(c, !top_left)),
            (0.5, 1.0, shade(c, top_left)),
        ]),
        BorderStyle::Ridge => SidePaint::Bands(vec![
            (0.0, 0.5, shade(c, top_left)),
            (0.5, 1.0, shade(c, !top_left)),
        ]),
        BorderStyle::Inset => SidePaint::Bands(vec![(0.0, 1.0, shade(c, !top_left))]),
        BorderStyle::Outset => SidePaint::Bands(vec![(0.0, 1.0, shade(c, top_left))]),
        BorderStyle::Dashed => SidePaint::Dashes,
        BorderStyle::Dotted => SidePaint::Dots,
    }
}

/// Cumulative arc lengths of a polyline.
fn arc_lengths(pts: &[Point]) -> Vec<f32> {
    let mut out = Vec::with_capacity(pts.len());
    let mut acc = 0.0f32;
    out.push(0.0);
    for w in pts.windows(2) {
        acc += ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt();
        out.push(acc);
    }
    out
}

fn point_at(pts: &[Point], cum: &[f32], s: f32) -> Point {
    let i = cum
        .partition_point(|&c| c < s)
        .clamp(1, pts.len().saturating_sub(1).max(1));
    let (Some(a), Some(b), Some(ca), Some(cb)) =
        (pts.get(i - 1), pts.get(i), cum.get(i - 1), cum.get(i))
    else {
        return pts.first().copied().unwrap_or(Point::ZERO);
    };
    let seg = cb - ca;
    let u = if seg > 0.0 {
        ((s - ca) / seg).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Point::new(a.x + (b.x - a.x) * u, a.y + (b.y - a.y) * u)
}

/// The sub-polyline between arc lengths `s0 < s1`.
fn sub_polyline(pts: &[Point], cum: &[f32], s0: f32, s1: f32) -> Vec<Point> {
    let mut out = vec![point_at(pts, cum, s0)];
    for (p, &c) in pts.iter().zip(cum) {
        if c > s0 && c < s1 {
            out.push(*p);
        }
    }
    out.push(point_at(pts, cum, s1));
    out
}

fn unit(dx: f32, dy: f32) -> Option<(f32, f32)> {
    let l = (dx * dx + dy * dy).sqrt();
    (l > 1e-9 && l.is_finite()).then(|| (dx / l, dy / l))
}

/// Outline of the dashes of a dashed side (filled with the winding rule).
/// Dashes are `2w` long with `w` gaps (`3w` / `2w` below 3 px), the gap is
/// stretched so whole dashes end exactly at both corners (Blink's
/// `SelectBestDashGap`), and the end dashes are extended past the corner
/// points so the side region clip, not the dash end, shapes the corner.
/// Returns `None` when the side is too short for dashes (painted solid).
pub(crate) fn dash_outline(line: &[Point], width: f32, res_scale: f32) -> Option<Option<Path>> {
    if line.len() < 2 || width.is_nan() || width <= 0.0 {
        return Some(None);
    }
    let cum = arc_lengths(line);
    let total = cum.last().copied().unwrap_or(0.0);
    let (mut dash, mut gap) = if width >= 3.0 {
        (2.0 * width, width)
    } else {
        (3.0 * width, 2.0 * width)
    };
    if total.is_nan() || total <= 2.0 * dash {
        return None;
    }
    let mut n = ((total + gap) / (dash + gap)).round().max(2.0) as usize;
    if n > MAX_MARKS_PER_SIDE {
        n = MAX_MARKS_PER_SIDE;
        let ratio = gap / dash;
        dash = total / (n as f32 + (n as f32 - 1.0) * ratio);
    }
    gap = (total - n as f32 * dash) / (n as f32 - 1.0);
    while gap < 0.0 && n > 2 {
        n -= 1;
        gap = (total - n as f32 * dash) / (n as f32 - 1.0);
    }
    let stroke = Stroke {
        width,
        line_cap: tiny_skia::LineCap::Butt,
        line_join: tiny_skia::LineJoin::Round,
        ..Stroke::default()
    };
    let mut pb = PathBuilder::new();
    let ext = width;
    for k in 0..n {
        let s0 = k as f32 * (dash + gap);
        let s1 = (s0 + dash).min(total);
        let mut seg = sub_polyline(line, &cum, s0, s1);
        if k == 0
            && let (Some(a), Some(b)) = (line.first(), line.get(1))
            && let Some((ux, uy)) = unit(b.x - a.x, b.y - a.y)
        {
            seg.insert(0, Point::new(a.x - ux * ext, a.y - uy * ext));
        }
        if k + 1 == n
            && let (Some(b), Some(a)) = (line.last(), line.get(line.len().saturating_sub(2)))
            && let Some((ux, uy)) = unit(b.x - a.x, b.y - a.y)
        {
            seg.push(Point::new(b.x + ux * ext, b.y + uy * ext));
        }
        let mut sp = PathBuilder::new();
        let mut first = true;
        for p in &seg {
            if first {
                sp.move_to(p.x, p.y);
                first = false;
            } else {
                sp.line_to(p.x, p.y);
            }
        }
        if let Some(path) = sp.finish()
            && let Some(outline) = path.stroke(&stroke, res_scale)
        {
            pb.push_path(&outline);
        }
    }
    Some(pb.finish())
}

/// Round dots of diameter `width` centered on the side's center line, one
/// at each end and evenly spaced about `2w` apart in between.
pub(crate) fn dot_outline(line: &[Point], width: f32) -> Option<Path> {
    if line.is_empty() || width.is_nan() || width <= 0.0 {
        return None;
    }
    let cum = arc_lengths(line);
    let total = cum.last().copied().unwrap_or(0.0);
    let r = width / 2.0;
    let mut pb = PathBuilder::new();
    if total.is_nan() || total <= 0.0 {
        let p = line.first().copied().unwrap_or(Point::ZERO);
        pb.push_circle(p.x, p.y, r);
        return pb.finish();
    }
    let intervals = ((total / (2.0 * width)).round().max(1.0) as usize).min(MAX_MARKS_PER_SIDE);
    let spacing = total / intervals as f32;
    for k in 0..=intervals {
        let p = point_at(line, &cum, k as f32 * spacing);
        pb.push_circle(p.x, p.y, r);
    }
    pb.finish()
}

/// Fill rule for [`BorderGeometry::band`] paths.
pub(crate) const BAND_RULE: FillRule = FillRule::EvenOdd;

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(w: f32, r: f32) -> BorderGeometry {
        let side = BorderSide {
            width: w,
            color: Color::BLACK,
            style: BorderStyle::Solid,
        };
        BorderGeometry::new(&Border {
            rect: Rect::new(0.0, 0.0, 100.0, 60.0),
            radii: CornerRadii::uniform(r),
            top: side,
            right: side,
            bottom: side,
            left: side,
        })
        .unwrap()
    }

    #[test]
    fn square_corner_center_line_runs_corner_center_to_corner_center() {
        let g = geom(10.0, 0.0);
        let l = g.center_line(Side::Top, 1.0);
        assert_eq!(l.first().copied(), Some(Point::new(5.0, 5.0)));
        assert_eq!(l.last().copied(), Some(Point::new(95.0, 5.0)));
    }

    #[test]
    fn rounded_center_line_splits_at_45_degrees_for_equal_widths() {
        let g = geom(4.0, 20.0);
        let l = g.center_line(Side::Top, 1.0);
        let p = l[0];
        // Center ellipse radius 18 around (20, 20): 45° point.
        let d = 18.0 / std::f32::consts::SQRT_2;
        assert!(
            (p.x - (20.0 - d)).abs() < 0.05 && (p.y - (20.0 - d)).abs() < 0.05,
            "{p:?}"
        );
    }

    #[test]
    fn dots_have_both_ends() {
        let line = [Point::new(5.0, 5.0), Point::new(95.0, 5.0)];
        let p = dot_outline(&line, 10.0).unwrap();
        let b = p.bounds();
        assert!((b.left() - 0.0).abs() < 0.01 && (b.right() - 100.0).abs() < 0.01);
    }
}
