//! Clipping effects of an element on itself and its descendants:
//!
//! - `clip` (CSS 2.1 §11.1.2, CSS Masking 1 §6.1): a rectangle relative to
//!   the border box of an absolutely positioned element;
//! - `clip-path` basic shapes and reference boxes (CSS Masking 1 §5.1,
//!   CSS Shapes 1 §3), built as [`ClipPath`] paths in page coordinates.
//!
//! Both clip "any aspect of an element (e.g. content, children,
//! background, borders, text decoration, outline and visible scrolling
//! mechanism)" (Masking 1 §6.1). How the builder applies them is described
//! in `stacking` (painting-tree nodes) and `paint` (emission).

use ferrite_css::values::{
    BasicShape, ClipPathValue, FillRule as CssFillRule, GeometryBox, PathCommand, ShapeRadius,
};
use ferrite_gfx::{CornerRadii, Point, Rect, Size};
use ferrite_layout::fragment::BoxFragment;

use crate::border::{BoxGeom, outset_radii};
use crate::display_list::{ClipPath, FillRule, PathVerb};
use crate::util::{Reporter, finite_or};

/// Coordinates are clamped to this magnitude (hostile values).
const MAX_COORD: f32 = 1.0e7;
/// Cubic Bézier control-point factor for a quarter ellipse.
const KAPPA: f32 = 0.552_284_8;

fn clamp_coord(v: f32) -> f32 {
    finite_or(v, 0.0).clamp(-MAX_COORD, MAX_COORD)
}

/// The `clip` rectangle of a box at absolute border-box origin `origin`,
/// or `None` when `clip` is `auto` or does not apply (only absolutely
/// positioned boxes are clipped, CSS 2.1 §11.1.2). An inverted rectangle
/// (right < left or bottom < top) clips everything.
pub(crate) fn css_clip_rect(b: &BoxFragment, origin: Point) -> Option<Rect> {
    let bx = &b.style.box_;
    let c = bx.clip?;
    if !bx.position.is_absolutely_positioned() {
        return None;
    }
    let (l, t, r, btm) = c.resolve(b.border_box.width(), b.border_box.height());
    let (l, t, r, btm) = (
        clamp_coord(l),
        clamp_coord(t),
        clamp_coord(r),
        clamp_coord(btm),
    );
    Some(Rect::new(
        origin.x + l,
        origin.y + t,
        (r - l).max(0.0),
        (btm - t).max(0.0),
    ))
}

/// Builds path verbs with conservative bounds.
#[derive(Default)]
struct PathBuilder {
    verbs: Vec<PathVerb>,
    min: Point,
    max: Point,
    any: bool,
}

impl PathBuilder {
    fn p(&mut self, x: f32, y: f32) -> Point {
        let p = Point::new(clamp_coord(x), clamp_coord(y));
        if self.any {
            self.min = Point::new(self.min.x.min(p.x), self.min.y.min(p.y));
            self.max = Point::new(self.max.x.max(p.x), self.max.y.max(p.y));
        } else {
            self.min = p;
            self.max = p;
            self.any = true;
        }
        p
    }

    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.verbs.push(PathVerb::MoveTo(p));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.verbs.push(PathVerb::LineTo(p));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let c = self.p(x1, y1);
        let p = self.p(x, y);
        self.verbs.push(PathVerb::QuadTo(c, p));
    }

    fn cubic_to(&mut self, c1: (f32, f32), c2: (f32, f32), to: (f32, f32)) {
        let a = self.p(c1.0, c1.1);
        let b = self.p(c2.0, c2.1);
        let p = self.p(to.0, to.1);
        self.verbs.push(PathVerb::CubicTo(a, b, p));
    }

    fn close(&mut self) {
        self.verbs.push(PathVerb::Close);
    }

    /// A rectangle with elliptical corners (clockwise from the top-left).
    fn rounded_rect(&mut self, r: Rect, radii: &CornerRadii) {
        let (x0, y0, x1, y1) = (r.min_x(), r.min_y(), r.max_x(), r.max_y());
        let tl = radii.top_left;
        let tr = radii.top_right;
        let br = radii.bottom_right;
        let bl = radii.bottom_left;
        let k = 1.0 - KAPPA;
        self.move_to(x0 + tl.width, y0);
        self.line_to(x1 - tr.width, y0);
        if tr.width > 0.0 && tr.height > 0.0 {
            self.cubic_to(
                (x1 - tr.width * k, y0),
                (x1, y0 + tr.height * k),
                (x1, y0 + tr.height),
            );
        }
        self.line_to(x1, y1 - br.height);
        if br.width > 0.0 && br.height > 0.0 {
            self.cubic_to(
                (x1, y1 - br.height * k),
                (x1 - br.width * k, y1),
                (x1 - br.width, y1),
            );
        }
        self.line_to(x0 + bl.width, y1);
        if bl.width > 0.0 && bl.height > 0.0 {
            self.cubic_to(
                (x0 + bl.width * k, y1),
                (x0, y1 - bl.height * k),
                (x0, y1 - bl.height),
            );
        }
        self.line_to(x0, y0 + tl.height);
        if tl.width > 0.0 && tl.height > 0.0 {
            self.cubic_to(
                (x0, y0 + tl.height * k),
                (x0 + tl.width * k, y0),
                (x0 + tl.width, y0),
            );
        }
        self.close();
    }

    /// An axis-aligned ellipse centered at `c`.
    fn ellipse(&mut self, c: Point, rx: f32, ry: f32) {
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        self.move_to(c.x + rx, c.y);
        self.cubic_to((c.x + rx, c.y + ky), (c.x + kx, c.y + ry), (c.x, c.y + ry));
        self.cubic_to((c.x - kx, c.y + ry), (c.x - rx, c.y + ky), (c.x - rx, c.y));
        self.cubic_to((c.x - rx, c.y - ky), (c.x - kx, c.y - ry), (c.x, c.y - ry));
        self.cubic_to((c.x + kx, c.y - ry), (c.x + rx, c.y - ky), (c.x + rx, c.y));
        self.close();
    }

    fn finish(self, fill_rule: FillRule) -> ClipPath {
        let bounds = if self.any {
            Rect::from_points(self.min, self.max)
        } else {
            Rect::ZERO
        };
        ClipPath {
            verbs: self.verbs,
            fill_rule,
            bounds,
        }
    }
}

/// The reference box of a `<geometry-box>` and its corner radii (CSS
/// Masking 1 §5.1: `fill-box` is the content box and `stroke-box` /
/// `view-box` the border box for boxes with a CSS layout box).
fn reference_box(b: &BoxFragment, g: &BoxGeom, which: GeometryBox) -> (Rect, CornerRadii) {
    match which {
        GeometryBox::BorderBox | GeometryBox::StrokeBox | GeometryBox::ViewBox => {
            (g.border_box, g.radii)
        }
        GeometryBox::PaddingBox => (g.padding_box, g.inner),
        GeometryBox::ContentBox | GeometryBox::FillBox => (g.content_box, g.content_radii),
        GeometryBox::MarginBox => {
            let m = &b.margin;
            let f = |v: f32| finite_or(v, 0.0);
            let rect = Rect::new(
                g.border_box.x() - f(m.left),
                g.border_box.y() - f(m.top),
                (g.border_box.width() + f(m.left) + f(m.right)).max(0.0),
                (g.border_box.height() + f(m.top) + f(m.bottom)).max(0.0),
            );
            // The margin edge's radii grow by the margin (Backgrounds 3
            // §5.2 applied outward, as shape-outside does).
            let grow = f(m.top).max(f(m.right)).max(f(m.bottom)).max(f(m.left));
            (
                rect,
                outset_radii(&g.radii, grow.max(0.0)).normalized_for(rect.size),
            )
        }
    }
}

fn fill_rule(r: CssFillRule) -> FillRule {
    match r {
        CssFillRule::NonZero => FillRule::NonZero,
        CssFillRule::EvenOdd => FillRule::EvenOdd,
    }
}

/// Resolve a `<shape-radius>` along one axis: distances from the center
/// to the reference box's sides, and the percentage basis.
fn shape_radius(r: &ShapeRadius, near: f32, far: f32, basis: f32) -> f32 {
    let v = match r {
        ShapeRadius::Length(l) => l.resolve(basis),
        ShapeRadius::ClosestSide => near.min(far),
        ShapeRadius::FarthestSide => near.max(far),
    };
    finite_or(v, 0.0).max(0.0)
}

/// The `clip-path` of a box at absolute border-box origin `origin` as a
/// path in page coordinates, or `None` when there is none (or it is an
/// unsupported `url()` reference, which is reported).
pub(crate) fn clip_path(b: &BoxFragment, origin: Point, rep: &mut Reporter) -> Option<ClipPath> {
    let (shape, which) = match &b.style.box_.clip_path {
        ClipPathValue::None => return None,
        ClipPathValue::Url(u) => {
            rep.report(
                "clip-path: url()",
                &format!("SVG <clipPath> references are not supported ({u}); painted unclipped"),
            );
            return None;
        }
        ClipPathValue::Shape { shape, reference } => (shape.as_deref(), *reference),
    };
    let g = BoxGeom::new(b, origin);
    let (r, radii) = reference_box(b, &g, which);
    let mut pb = PathBuilder::default();
    let Some(shape) = shape else {
        pb.rounded_rect(r, &radii);
        return Some(pb.finish(FillRule::NonZero));
    };
    let (w, h) = (r.width(), r.height());
    let rule = match shape {
        BasicShape::Inset { offsets, radii } => {
            let [t, ri, bo, l] = offsets;
            let mut t = finite_or(t.resolve(h), 0.0);
            let mut bo = finite_or(bo.resolve(h), 0.0);
            let mut l = finite_or(l.resolve(w), 0.0);
            let mut ri = finite_or(ri.resolve(w), 0.0);
            // CSS Shapes 1 §3.1: insets summing to more than the used
            // dimension are reduced proportionally to their sum.
            if l + ri > w && l + ri > 0.0 {
                let k = w / (l + ri);
                l *= k;
                ri *= k;
            }
            if t + bo > h && t + bo > 0.0 {
                let k = h / (t + bo);
                t *= k;
                bo *= k;
            }
            let rect = Rect::new(
                r.x() + l,
                r.y() + t,
                (w - l - ri).max(0.0),
                (h - t - bo).max(0.0),
            );
            let corner = |c: &ferrite_css::values::CornerRadius| -> Size {
                let x = finite_or(c.horizontal.resolve(w), 0.0).max(0.0);
                let y = finite_or(c.vertical.resolve(h), 0.0).max(0.0);
                if x > 0.0 && y > 0.0 {
                    Size::new(x, y)
                } else {
                    Size::ZERO
                }
            };
            let cr = CornerRadii {
                top_left: corner(&radii[0]),
                top_right: corner(&radii[1]),
                bottom_right: corner(&radii[2]),
                bottom_left: corner(&radii[3]),
            }
            .normalized_for(rect.size);
            pb.rounded_rect(rect, &cr);
            FillRule::NonZero
        }
        BasicShape::Circle { radius, position } => {
            let cx = finite_or(position.x.resolve(w), w / 2.0);
            let cy = finite_or(position.y.resolve(h), h / 2.0);
            let rad = match radius {
                ShapeRadius::Length(len) => {
                    // §3.1: percentages are of sqrt(w² + h²) / sqrt(2).
                    let basis = (w * w + h * h).sqrt() / std::f32::consts::SQRT_2;
                    finite_or(len.resolve(basis), 0.0).max(0.0)
                }
                ShapeRadius::ClosestSide => cx
                    .abs()
                    .min((w - cx).abs())
                    .min(cy.abs().min((h - cy).abs())),
                ShapeRadius::FarthestSide => cx
                    .abs()
                    .max((w - cx).abs())
                    .max(cy.abs().max((h - cy).abs())),
            };
            pb.ellipse(Point::new(r.x() + cx, r.y() + cy), rad, rad);
            FillRule::NonZero
        }
        BasicShape::Ellipse { rx, ry, position } => {
            let cx = finite_or(position.x.resolve(w), w / 2.0);
            let cy = finite_or(position.y.resolve(h), h / 2.0);
            let rx = shape_radius(rx, cx.abs(), (w - cx).abs(), w);
            let ry = shape_radius(ry, cy.abs(), (h - cy).abs(), h);
            pb.ellipse(Point::new(r.x() + cx, r.y() + cy), rx, ry);
            FillRule::NonZero
        }
        BasicShape::Polygon {
            fill_rule: fr,
            points,
        } => {
            for (k, (px, py)) in points.iter().enumerate() {
                let x = r.x() + finite_or(px.resolve(w), 0.0);
                let y = r.y() + finite_or(py.resolve(h), 0.0);
                if k == 0 {
                    pb.move_to(x, y);
                } else {
                    pb.line_to(x, y);
                }
            }
            if !points.is_empty() {
                pb.close();
            }
            fill_rule(*fr)
        }
        BasicShape::Path {
            fill_rule: fr,
            commands,
        } => {
            let (ox, oy) = (r.x(), r.y());
            for c in commands.iter() {
                match *c {
                    PathCommand::MoveTo(x, y) => pb.move_to(ox + x, oy + y),
                    PathCommand::LineTo(x, y) => pb.line_to(ox + x, oy + y),
                    PathCommand::QuadTo(x1, y1, x, y) => {
                        pb.quad_to(ox + x1, oy + y1, ox + x, oy + y)
                    }
                    PathCommand::CubicTo(x1, y1, x2, y2, x, y) => {
                        pb.cubic_to((ox + x1, oy + y1), (ox + x2, oy + y2), (ox + x, oy + y))
                    }
                    PathCommand::Close => pb.close(),
                }
            }
            fill_rule(*fr)
        }
    };
    Some(pb.finish(rule))
}
