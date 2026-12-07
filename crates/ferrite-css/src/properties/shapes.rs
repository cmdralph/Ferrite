//! `clip-path` (CSS Masking 1 §5.1) and the `<basic-shape>` functions of
//! CSS Shapes 1 §3.1 (current Editor's Draft): `inset()`, `xywh()`,
//! `rect()`, `circle()`, `ellipse()`, `polygon()` and `path()`, plus an
//! SVG 2 path-data parser (SVG 2 §9.3, with elliptical arcs converted to
//! cubic Béziers per SVG 2 Appendix B.2.4).
//!
//! `rect()` and `xywh()` compute to the equivalent `inset()` (CSS Shapes 1
//! §3.1: "computes to an equivalent inset() function").

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::CompCx;
use super::ParseCx;
use super::image::{SpecPosition, from_far_edge, parse_position, parse_url, spec_to_node};
use super::input::{Input, PResult, ParseError};
use super::numeric::{CalcNode, Range, SpecLength, parse_length_percentage};
use crate::values::{
    BasicShape, ClipPathValue, CornerRadius, FillRule, GeometryBox, PathCommand, ShapeRadius,
};

/// Most commands one `path()` may hold (hostile pages).
pub(crate) const MAX_PATH_COMMANDS: usize = 65_536;
/// Most vertices one `polygon()` may hold (hostile pages; a longer one is
/// invalid and reported to the compat log).
const MAX_POLYGON_POINTS: usize = 65_536;

/// `round` radii of `inset()`: (horizontal, vertical) per corner.
type SpecRadii = [(SpecLength, SpecLength); 4];

/// A specified `<shape-radius>`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecRadius {
    Length(SpecLength),
    ClosestSide,
    FarthestSide,
}

/// A specified `<basic-shape>` (`rect()`/`xywh()` already as `inset()`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecShape {
    Inset {
        offsets: [SpecLength; 4],
        /// `round` radii (horizontal, vertical) per corner.
        radii: Option<Box<SpecRadii>>,
    },
    Circle {
        radius: SpecRadius,
        position: SpecPosition,
    },
    Ellipse {
        rx: SpecRadius,
        ry: SpecRadius,
        position: SpecPosition,
    },
    Polygon {
        fill_rule: FillRule,
        points: Arc<[(SpecLength, SpecLength)]>,
    },
    Path {
        fill_rule: FillRule,
        commands: Arc<[PathCommand]>,
    },
}

/// A specified `clip-path`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecClipPath {
    None,
    Url(Arc<str>),
    Shape(Option<Arc<SpecShape>>, GeometryBox),
}

const GEOMETRY_BOXES: &[(&str, GeometryBox)] = &[
    ("border-box", GeometryBox::BorderBox),
    ("padding-box", GeometryBox::PaddingBox),
    ("content-box", GeometryBox::ContentBox),
    ("margin-box", GeometryBox::MarginBox),
    ("fill-box", GeometryBox::FillBox),
    ("stroke-box", GeometryBox::StrokeBox),
    ("view-box", GeometryBox::ViewBox),
];

/// `clip-path: <clip-source> | [ <basic-shape> || <geometry-box> ] | none`
/// (CSS Masking 1 §5.1).
pub(crate) fn parse_clip_path(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecClipPath> {
    if i.try_ident("none") {
        return Ok(SpecClipPath::None);
    }
    if let Ok(u) = parse_url(i, cx) {
        return Ok(SpecClipPath::Url(u));
    }
    let mut shape = None;
    let mut reference = None;
    for _ in 0..2 {
        if shape.is_none() && i.peek_function_name().is_some() {
            shape = Some(Arc::new(parse_basic_shape(i, cx)?));
            continue;
        }
        if reference.is_none()
            && let Some(b) = i.try_keyword(GEOMETRY_BOXES)
        {
            reference = Some(b);
            continue;
        }
        break;
    }
    if shape.is_none() && reference.is_none() {
        return Err(ParseError);
    }
    Ok(SpecClipPath::Shape(
        shape,
        reference.unwrap_or(GeometryBox::BorderBox),
    ))
}

/// `<basic-shape>` (CSS Shapes 1 §3.1).
pub(crate) fn parse_basic_shape(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let (name, args) = i.expect_function()?;
    let name = name.to_ascii_lowercase();
    Input::parse_nested(args, |a| match name.as_str() {
        "inset" => parse_inset(a, cx),
        "xywh" => parse_xywh(a, cx),
        "rect" => parse_rect(a, cx),
        "circle" => parse_circle(a, cx),
        "ellipse" => parse_ellipse(a, cx),
        "polygon" => parse_polygon(a, cx),
        "path" => parse_path_fn(a),
        "shape" => {
            report(
                CompatArea::Css,
                "clip-path: shape()",
                "the shape() function is not supported",
            );
            Err(ParseError)
        }
        _ => Err(ParseError),
    })
}

/// Expand 1–4 values to `[top, right, bottom, left]` (or corners).
fn four<T: Clone>(v: &[T]) -> Option<[T; 4]> {
    let a = v.first()?.clone();
    let b = v.get(1).cloned().unwrap_or_else(|| a.clone());
    let c = v.get(2).cloned().unwrap_or_else(|| a.clone());
    let d = v.get(3).cloned().unwrap_or_else(|| b.clone());
    Some([a, b, c, d])
}

/// `[ round <'border-radius'> ]?` at the end of `inset()`/`xywh()`/`rect()`.
fn parse_round(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Option<Box<SpecRadii>>> {
    if !i.try_ident("round") {
        return Ok(None);
    }
    let set = |i: &mut Input<'_>| -> PResult<[SpecLength; 4]> {
        let mut v = Vec::new();
        while v.len() < 4 {
            match parse_length_percentage(i, cx, Range::NonNegative) {
                Ok(l) => v.push(l),
                Err(_) => break,
            }
        }
        four(&v).ok_or(ParseError)
    };
    let h = set(i)?;
    let v = if i.try_delim('/') { set(i)? } else { h.clone() };
    let [h0, h1, h2, h3] = h;
    let [v0, v1, v2, v3] = v;
    Ok(Some(Box::new([(h0, v0), (h1, v1), (h2, v2), (h3, v3)])))
}

/// `inset( <length-percentage>{1,4} [ round <'border-radius'> ]? )`.
fn parse_inset(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let mut v = Vec::new();
    while v.len() < 4 {
        match parse_length_percentage(a, cx, Range::All) {
            Ok(l) => v.push(l),
            Err(_) => break,
        }
    }
    let offsets = four(&v).ok_or(ParseError)?;
    let radii = parse_round(a, cx)?;
    Ok(SpecShape::Inset { offsets, radii })
}

/// `calc(100% - a - b)`.
fn from_far_edge2(a: SpecLength, b: SpecLength) -> SpecLength {
    SpecLength::Calc(
        Arc::new(CalcNode::Sum(vec![
            CalcNode::Percent(100.0),
            CalcNode::Negate(Box::new(spec_to_node(a))),
            CalcNode::Negate(Box::new(spec_to_node(b))),
        ])),
        Range::All,
    )
}

/// `xywh( <length-percentage>{2} <length-percentage [0,∞]>{2} [ round
/// <'border-radius'> ]? )`, as `inset(y, 100% - x - w, 100% - y - h, x)`.
fn parse_xywh(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let x = parse_length_percentage(a, cx, Range::All)?;
    let y = parse_length_percentage(a, cx, Range::All)?;
    let w = parse_length_percentage(a, cx, Range::NonNegative)?;
    let h = parse_length_percentage(a, cx, Range::NonNegative)?;
    let radii = parse_round(a, cx)?;
    Ok(SpecShape::Inset {
        offsets: [
            y.clone(),
            from_far_edge2(x.clone(), w),
            from_far_edge2(y, h),
            x,
        ],
        radii,
    })
}

/// `rect( [ <length-percentage> | auto ]{4} [ round <'border-radius'> ]? )`
/// with edges measured from the top/left edges, as `inset(top, 100% -
/// right, 100% - bottom, left)`; `auto` is the matching edge itself.
fn parse_rect(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let mut v: Vec<Option<SpecLength>> = Vec::with_capacity(4);
    for _ in 0..4 {
        if a.try_ident("auto") {
            v.push(None);
        } else {
            v.push(Some(parse_length_percentage(a, cx, Range::All)?));
        }
    }
    let radii = parse_round(a, cx)?;
    let mut it = v.into_iter();
    let mut next = || it.next().flatten();
    let (t, r, b, l) = (next(), next(), next(), next());
    Ok(SpecShape::Inset {
        offsets: [
            t.unwrap_or(SpecLength::ZERO),
            r.map_or(SpecLength::ZERO, from_far_edge),
            b.map_or(SpecLength::ZERO, from_far_edge),
            l.unwrap_or(SpecLength::ZERO),
        ],
        radii,
    })
}

/// `<shape-radius> = <length-percentage [0,∞]> | closest-side |
/// farthest-side`.
fn parse_radius(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecRadius> {
    if a.try_ident("closest-side") {
        return Ok(SpecRadius::ClosestSide);
    }
    if a.try_ident("farthest-side") {
        return Ok(SpecRadius::FarthestSide);
    }
    parse_length_percentage(a, cx, Range::NonNegative).map(SpecRadius::Length)
}

/// `[ at <position> ]?`, defaulting to the center.
fn parse_at(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecPosition> {
    if a.try_ident("at") {
        parse_position(a, cx, false)
    } else {
        Ok(SpecPosition::center())
    }
}

/// `circle( <shape-radius>? [ at <position> ]? )`.
fn parse_circle(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let radius = a
        .try_parse(|a| parse_radius(a, cx))
        .unwrap_or(SpecRadius::ClosestSide);
    let position = parse_at(a, cx)?;
    Ok(SpecShape::Circle { radius, position })
}

/// `ellipse( [ <shape-radius>{2} ]? [ at <position> ]? )`.
fn parse_ellipse(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let (rx, ry) = match a.try_parse(|a| parse_radius(a, cx)) {
        Ok(rx) => (rx, parse_radius(a, cx)?),
        Err(_) => (SpecRadius::ClosestSide, SpecRadius::ClosestSide),
    };
    let position = parse_at(a, cx)?;
    Ok(SpecShape::Ellipse { rx, ry, position })
}

fn parse_fill_rule(a: &mut Input<'_>) -> Option<FillRule> {
    a.try_keyword(&[
        ("nonzero", FillRule::NonZero),
        ("evenodd", FillRule::EvenOdd),
    ])
}

/// `polygon( <'fill-rule'>? , [ <length-percentage> <length-percentage> ]# )`.
fn parse_polygon(a: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecShape> {
    let fill_rule = match parse_fill_rule(a) {
        Some(r) => {
            a.expect_comma()?;
            r
        }
        None => FillRule::NonZero,
    };
    let mut points = Vec::new();
    loop {
        let x = parse_length_percentage(a, cx, Range::All)?;
        let y = parse_length_percentage(a, cx, Range::All)?;
        points.push((x, y));
        if points.len() > MAX_POLYGON_POINTS {
            // A resource limit (CSS Shapes 1 sets none): the declaration is
            // dropped, which the page can see, so it is reported.
            report(
                CompatArea::Css,
                "polygon() with more than 65,536 points",
                "the declaration is dropped",
            );
            return Err(ParseError);
        }
        if !a.try_comma() {
            break;
        }
    }
    Ok(SpecShape::Polygon {
        fill_rule,
        points: Arc::from(points),
    })
}

/// `path( <'fill-rule'>? , <string> )`.
fn parse_path_fn(a: &mut Input<'_>) -> PResult<SpecShape> {
    let fill_rule = match parse_fill_rule(a) {
        Some(r) => {
            a.expect_comma()?;
            r
        }
        None => FillRule::NonZero,
    };
    let data = a.expect_string()?;
    let commands = parse_path_data(data).ok_or(ParseError)?;
    Ok(SpecShape::Path {
        fill_rule,
        commands: Arc::from(commands),
    })
}

impl SpecRadius {
    fn compute(&self, cx: &CompCx<'_>) -> ShapeRadius {
        match self {
            SpecRadius::Length(l) => ShapeRadius::Length(l.compute(cx.units)),
            SpecRadius::ClosestSide => ShapeRadius::ClosestSide,
            SpecRadius::FarthestSide => ShapeRadius::FarthestSide,
        }
    }
}

impl SpecShape {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> BasicShape {
        match self {
            SpecShape::Inset { offsets, radii } => {
                let [t, r, b, l] = offsets;
                let corner = |k: usize| -> CornerRadius {
                    match radii.as_deref().and_then(|r| r.get(k)) {
                        Some((h, v)) => CornerRadius {
                            horizontal: h.compute(cx.units),
                            vertical: v.compute(cx.units),
                        },
                        None => CornerRadius::default(),
                    }
                };
                BasicShape::Inset {
                    offsets: [
                        t.compute(cx.units),
                        r.compute(cx.units),
                        b.compute(cx.units),
                        l.compute(cx.units),
                    ],
                    radii: [corner(0), corner(1), corner(2), corner(3)],
                }
            }
            SpecShape::Circle { radius, position } => BasicShape::Circle {
                radius: radius.compute(cx),
                position: position.compute(cx),
            },
            SpecShape::Ellipse { rx, ry, position } => BasicShape::Ellipse {
                rx: rx.compute(cx),
                ry: ry.compute(cx),
                position: position.compute(cx),
            },
            SpecShape::Polygon { fill_rule, points } => BasicShape::Polygon {
                fill_rule: *fill_rule,
                points: points
                    .iter()
                    .map(|(x, y)| (x.compute(cx.units), y.compute(cx.units)))
                    .collect(),
            },
            SpecShape::Path {
                fill_rule,
                commands,
            } => BasicShape::Path {
                fill_rule: *fill_rule,
                commands: Arc::clone(commands),
            },
        }
    }
}

impl SpecClipPath {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> ClipPathValue {
        match self {
            SpecClipPath::None => ClipPathValue::None,
            SpecClipPath::Url(u) => ClipPathValue::Url(Arc::clone(u)),
            SpecClipPath::Shape(shape, reference) => ClipPathValue::Shape {
                shape: shape.as_ref().map(|s| Arc::new(s.compute(cx))),
                reference: *reference,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// SVG path data (SVG 2 §9.3)
// ---------------------------------------------------------------------------

struct PathLexer<'a> {
    s: &'a [u8],
    pos: usize,
}

impl PathLexer<'_> {
    fn skip_wsp(&mut self) {
        while self
            .s
            .get(self.pos)
            .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c'))
        {
            self.pos += 1;
        }
    }

    /// Whitespace and at most one comma.
    fn skip_comma_wsp(&mut self) {
        self.skip_wsp();
        if self.s.get(self.pos) == Some(&b',') {
            self.pos += 1;
            self.skip_wsp();
        }
    }

    fn at_end(&mut self) -> bool {
        self.skip_wsp();
        self.pos >= self.s.len()
    }

    /// The next command letter, if the next token is one.
    fn command(&mut self) -> Option<u8> {
        self.skip_wsp();
        let c = *self.s.get(self.pos)?;
        if c.is_ascii_alphabetic() && !matches!(c, b'e' | b'E') {
            self.pos += 1;
            Some(c)
        } else {
            None
        }
    }

    /// Does a number start here (after whitespace)?
    fn number_follows(&mut self) -> bool {
        self.skip_wsp();
        self.s
            .get(self.pos)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.'))
    }

    /// An SVG `number` (sign, digits, fraction, exponent).
    fn number(&mut self) -> Option<f32> {
        self.skip_wsp();
        let start = self.pos;
        let at = |p: usize| self.s.get(p).copied();
        let mut p = self.pos;
        if matches!(at(p), Some(b'+' | b'-')) {
            p += 1;
        }
        let mut digits = 0;
        while at(p).is_some_and(|c| c.is_ascii_digit()) {
            p += 1;
            digits += 1;
        }
        if at(p) == Some(b'.') {
            p += 1;
            while at(p).is_some_and(|c| c.is_ascii_digit()) {
                p += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        if matches!(at(p), Some(b'e' | b'E')) {
            let mut q = p + 1;
            if matches!(at(q), Some(b'+' | b'-')) {
                q += 1;
            }
            if at(q).is_some_and(|c| c.is_ascii_digit()) {
                while at(q).is_some_and(|c| c.is_ascii_digit()) {
                    q += 1;
                }
                p = q;
            }
        }
        let text = std::str::from_utf8(self.s.get(start..p)?).ok()?;
        let v: f32 = text.parse().ok()?;
        self.pos = p;
        let v = if v.is_finite() { v } else { return None };
        self.skip_comma_wsp();
        Some(v)
    }

    /// An arc flag: a single `0` or `1`.
    fn flag(&mut self) -> Option<bool> {
        self.skip_wsp();
        let c = *self.s.get(self.pos)?;
        let v = match c {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.pos += 1;
        self.skip_comma_wsp();
        Some(v)
    }
}

/// Parse SVG path data into absolute commands. `None` when the data is
/// invalid (the `path()` function is then invalid), or longer than
/// [`MAX_PATH_COMMANDS`].
pub(crate) fn parse_path_data(data: &str) -> Option<Vec<PathCommand>> {
    let mut lx = PathLexer {
        s: data.as_bytes(),
        pos: 0,
    };
    let mut out: Vec<PathCommand> = Vec::new();
    if lx.at_end() {
        return Some(out);
    }
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // Last control point of a cubic (for S) or quadratic (for T).
    let mut last_cubic: Option<(f32, f32)> = None;
    let mut last_quad: Option<(f32, f32)> = None;
    let mut cmd = lx.command()?;
    if !matches!(cmd, b'M' | b'm') {
        return None;
    }
    loop {
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        let mut cubic_ctrl = None;
        let mut quad_ctrl = None;
        match cmd.to_ascii_uppercase() {
            b'Z' => {
                out.push(PathCommand::Close);
                cx = sx;
                cy = sy;
            }
            b'M' => {
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::MoveTo(x, y));
                (cx, cy, sx, sy) = (x, y, x, y);
                // Further pairs are implicit line-tos.
                while lx.number_follows() {
                    let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
                    let x = lx.number()? + ox;
                    let y = lx.number()? + oy;
                    out.push(PathCommand::LineTo(x, y));
                    (cx, cy) = (x, y);
                    if out.len() > MAX_PATH_COMMANDS {
                        return None;
                    }
                }
                last_cubic = None;
                last_quad = None;
                if lx.at_end() {
                    break;
                }
                cmd = lx.command()?;
                continue;
            }
            b'L' => {
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::LineTo(x, y));
                (cx, cy) = (x, y);
            }
            b'H' => {
                let x = lx.number()? + ox;
                out.push(PathCommand::LineTo(x, cy));
                cx = x;
            }
            b'V' => {
                let y = lx.number()? + oy;
                out.push(PathCommand::LineTo(cx, y));
                cy = y;
            }
            b'C' => {
                let x1 = lx.number()? + ox;
                let y1 = lx.number()? + oy;
                let x2 = lx.number()? + ox;
                let y2 = lx.number()? + oy;
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::CubicTo(x1, y1, x2, y2, x, y));
                cubic_ctrl = Some((x2, y2));
                (cx, cy) = (x, y);
            }
            b'S' => {
                // The first control point reflects the previous cubic's
                // second one (or is the current point).
                let (x1, y1) =
                    last_cubic.map_or((cx, cy), |(px, py)| (2.0 * cx - px, 2.0 * cy - py));
                let x2 = lx.number()? + ox;
                let y2 = lx.number()? + oy;
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::CubicTo(x1, y1, x2, y2, x, y));
                cubic_ctrl = Some((x2, y2));
                (cx, cy) = (x, y);
            }
            b'Q' => {
                let x1 = lx.number()? + ox;
                let y1 = lx.number()? + oy;
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::QuadTo(x1, y1, x, y));
                quad_ctrl = Some((x1, y1));
                (cx, cy) = (x, y);
            }
            b'T' => {
                let (x1, y1) =
                    last_quad.map_or((cx, cy), |(px, py)| (2.0 * cx - px, 2.0 * cy - py));
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                out.push(PathCommand::QuadTo(x1, y1, x, y));
                quad_ctrl = Some((x1, y1));
                (cx, cy) = (x, y);
            }
            b'A' => {
                let rx = lx.number()?;
                let ry = lx.number()?;
                let rot = lx.number()?;
                let large = lx.flag()?;
                let sweep = lx.flag()?;
                let x = lx.number()? + ox;
                let y = lx.number()? + oy;
                arc_to_cubics((cx, cy), (rx, ry), rot, large, sweep, (x, y), &mut out);
                (cx, cy) = (x, y);
            }
            _ => return None,
        }
        last_cubic = cubic_ctrl;
        last_quad = quad_ctrl;
        if out.len() > MAX_PATH_COMMANDS {
            return None;
        }
        if lx.at_end() {
            break;
        }
        // A command letter, or implicit repetition of the current one
        // (not after Z, whose repetition needs the letter).
        if let Some(c) = lx.command() {
            cmd = c;
        } else if cmd.eq_ignore_ascii_case(&b'Z') || !lx.number_follows() {
            return None;
        }
    }
    Some(out)
}

/// An elliptical arc as cubic Béziers (SVG 2 Appendix B.2.4 "conversion
/// from endpoint to center parameterization", B.2.5 "correction of
/// out-of-range radii"), in segments of at most 90°.
fn arc_to_cubics(
    from: (f32, f32),
    radii: (f32, f32),
    rotation_deg: f32,
    large_arc: bool,
    sweep: bool,
    to: (f32, f32),
    out: &mut Vec<PathCommand>,
) {
    let (x1, y1) = (f64::from(from.0), f64::from(from.1));
    let (x2, y2) = (f64::from(to.0), f64::from(to.1));
    let mut rx = f64::from(radii.0).abs();
    let mut ry = f64::from(radii.1).abs();
    // B.2.5: identical endpoints draw nothing; a zero radius is a line.
    if x1 == x2 && y1 == y2 {
        return;
    }
    if rx == 0.0 || ry == 0.0 || !rx.is_finite() || !ry.is_finite() {
        out.push(PathCommand::LineTo(to.0, to.1));
        return;
    }
    let phi = f64::from(rotation_deg).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx = (x1 - x2) / 2.0;
    let dy = (y1 - y2) / 2.0;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut coef = if den > 0.0 {
        (num / den).max(0.0).sqrt()
    } else {
        0.0
    };
    if large_arc == sweep {
        coef = -coef;
    }
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) / 2.0;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) / 2.0;
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        if len == 0.0 {
            return 0.0;
        }
        let a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -a } else { a }
    };
    let theta1 = angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dtheta = angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    let tau = std::f64::consts::TAU;
    if !sweep && dtheta > 0.0 {
        dtheta -= tau;
    } else if sweep && dtheta < 0.0 {
        dtheta += tau;
    }
    if !(theta1.is_finite() && dtheta.is_finite()) {
        out.push(PathCommand::LineTo(to.0, to.1));
        return;
    }
    let segments = (dtheta.abs() / (tau / 4.0)).ceil().clamp(1.0, 4.0) as usize;
    let delta = dtheta / segments as f64;
    let k = 4.0 / 3.0 * (delta / 4.0).tan();
    let point = |t: f64| -> (f64, f64) {
        let (s, c) = t.sin_cos();
        (
            cx + rx * c * cos_phi - ry * s * sin_phi,
            cy + rx * c * sin_phi + ry * s * cos_phi,
        )
    };
    let deriv = |t: f64| -> (f64, f64) {
        let (s, c) = t.sin_cos();
        (
            -rx * s * cos_phi - ry * c * sin_phi,
            -rx * s * sin_phi + ry * c * cos_phi,
        )
    };
    let mut t = theta1;
    for n in 0..segments {
        let t2 = t + delta;
        let p1 = point(t);
        let d1 = deriv(t);
        let p2 = if n + 1 == segments {
            (x2, y2)
        } else {
            point(t2)
        };
        let d2 = deriv(t2);
        out.push(PathCommand::CubicTo(
            (p1.0 + k * d1.0) as f32,
            (p1.1 + k * d1.1) as f32,
            (p2.0 - k * d2.0) as f32,
            (p2.1 - k * d2.1) as f32,
            p2.0 as f32,
            p2.1 as f32,
        ));
        t = t2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_data_absolute_relative_and_implicit() {
        let p = parse_path_data("M10 20 l 5,5 5 -5 H 0 v10 z").unwrap();
        assert_eq!(
            p,
            vec![
                PathCommand::MoveTo(10.0, 20.0),
                PathCommand::LineTo(15.0, 25.0),
                PathCommand::LineTo(20.0, 20.0),
                PathCommand::LineTo(0.0, 20.0),
                PathCommand::LineTo(0.0, 30.0),
                PathCommand::Close,
            ]
        );
        // Implicit line-tos after a move, compact numbers.
        let p = parse_path_data("m1-2.5.5 3e1").unwrap();
        assert_eq!(
            p,
            vec![
                PathCommand::MoveTo(1.0, -2.5),
                PathCommand::LineTo(1.5, 27.5)
            ]
        );
        assert_eq!(parse_path_data(""), Some(vec![]));
        assert!(parse_path_data("L 1 2").is_none(), "must start with a move");
        assert!(parse_path_data("M 1").is_none());
        assert!(parse_path_data("M 1 2 X").is_none());
        assert!(parse_path_data("M 1 2 z 3").is_none());
    }

    #[test]
    fn smooth_curves_reflect_control_points() {
        let p = parse_path_data("M0 0 C 0 10 10 10 10 0 S 20 -10 20 0").unwrap();
        assert_eq!(
            p.last(),
            Some(&PathCommand::CubicTo(10.0, -10.0, 20.0, -10.0, 20.0, 0.0))
        );
        let p = parse_path_data("M0 0 Q 5 10 10 0 T 20 0").unwrap();
        assert_eq!(p.last(), Some(&PathCommand::QuadTo(15.0, -10.0, 20.0, 0.0)));
    }

    #[test]
    fn arcs_become_cubics_ending_at_the_endpoint() {
        // A half circle of radius 10 from (0,0) to (20,0): two 90° pieces.
        let p = parse_path_data("M0 0 A 10 10 0 0 1 20 0").unwrap();
        assert_eq!(p.len(), 3);
        let Some(PathCommand::CubicTo(_, _, _, _, x, y)) = p.last() else {
            panic!("{p:?}")
        };
        assert_eq!((*x, *y), (20.0, 0.0));
        // The midpoint of the arc is at the top (sweep = 1 is clockwise in
        // y-down coordinates: through (10, -10)).
        let Some(PathCommand::CubicTo(_, _, _, _, mx, my)) = p.get(1) else {
            panic!()
        };
        assert!(
            (mx - 10.0).abs() < 1e-3 && (my + 10.0).abs() < 1e-3,
            "{mx} {my}"
        );
        // Flags without separators, zero radius as a line.
        let p = parse_path_data("M0 0a5 5 0 1120 0a0 5 0 0 0 5 5").unwrap();
        assert_eq!(p.last(), Some(&PathCommand::LineTo(25.0, 5.0)));
    }
}
