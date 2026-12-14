//! `<url>` (CSS Values 4 §4.5), `<position>` (§8.3), `<image>` (CSS
//! Images 3/4): gradients (§3), `image-set()` (Images 4 §2.4), and the
//! legacy `-webkit-` gradient aliases of the Compatibility Standard §3.3.

use std::cell::RefCell;
use std::sync::{Arc, LazyLock};

use ferrite_gfx::compat::{CompatArea, report};

use super::color::{SpecColor, parse_color, parse_interpolation};
use super::input::{Input, PResult, ParseError};
use super::numeric::{
    CalcNode, Range, SpecLength, SpecNumber, parse_angle, parse_length_percentage,
    parse_percentage, parse_resolution,
};
use super::{CompCx, ParseCx};
use crate::syntax::{ComponentValue, Token};
use crate::values::{
    Gradient, GradientItem, ImageValue, LengthPercentage, LinearDirection, PositionValue,
    RadialShape, RadialSize,
};

// ---------------------------------------------------------------------------
// url()
// ---------------------------------------------------------------------------

thread_local! {
    /// The last parsed base URL: stylesheets resolve many `url()`s against
    /// the same base.
    static BASE_CACHE: RefCell<Option<(Arc<str>, url::Url)>> = const { RefCell::new(None) };
}

/// The base URL that keeps every `url()` as the author wrote it (the
/// object model reads specified values back unresolved, CSSOM 6.7.2; a
/// computed value is the absolute URL). Compared by identity.
pub(crate) static URL_AS_WRITTEN: LazyLock<Arc<str>> =
    LazyLock::new(|| Arc::from("about:ferrite-url-as-written"));

/// Resolve `s` against `base` (CSS Values 4 §4.5.1). An empty URL must
/// not resolve to the base document, so it becomes `about:invalid`.
pub(crate) fn resolve_url(s: &str, base: Option<&Arc<str>>) -> Arc<str> {
    if base.is_some_and(|b| Arc::ptr_eq(b, &URL_AS_WRITTEN)) {
        return Arc::from(s);
    }
    if s.trim().is_empty() {
        return Arc::from("about:invalid");
    }
    let Some(base) = base else {
        return match url::Url::parse(s) {
            Ok(u) => Arc::from(u.as_str()),
            Err(_) => Arc::from(s),
        };
    };
    BASE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let hit = cache
            .as_ref()
            .is_some_and(|(b, _)| Arc::ptr_eq(b, base) || **b == **base);
        if !hit {
            *cache = url::Url::parse(base).ok().map(|u| (Arc::clone(base), u));
        }
        match cache.as_ref() {
            Some((_, b)) => match b.join(s) {
                Ok(u) => Arc::from(u.as_str()),
                Err(_) => Arc::from(s),
            },
            None => match url::Url::parse(s) {
                Ok(u) => Arc::from(u.as_str()),
                Err(_) => Arc::from(s),
            },
        }
    })
}

/// `<url> = url( <string> <url-modifier>* ) | src( <string>
/// <url-modifier>* ) | <url-token>`, resolved against the parser context's
/// base URL.
pub(crate) fn parse_url(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Arc<str>> {
    i.try_parse(|i| match i.next() {
        Some(ComponentValue::Token(Token::Url(s))) => Ok(resolve_url(s, cx.ctx.base_url.as_ref())),
        Some(ComponentValue::Function { name, args })
            if name.eq_ignore_ascii_case("url") || name.eq_ignore_ascii_case("src") =>
        {
            let mut a = Input::new(args);
            let s = a.expect_string()?;
            if !a.is_exhausted() {
                report(CompatArea::Css, "url() modifiers", "ignored");
            }
            Ok(resolve_url(s, cx.ctx.base_url.as_ref()))
        }
        _ => Err(ParseError),
    })
}

// ---------------------------------------------------------------------------
// <position>
// ---------------------------------------------------------------------------

/// A specified position: each axis an offset from the left/top edge
/// (`right 10px` is kept as `calc(100% - 10px)`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpecPosition {
    pub x: SpecLength,
    pub y: SpecLength,
}

impl SpecPosition {
    pub(crate) fn center() -> Self {
        SpecPosition {
            x: SpecLength::Percent(50.0),
            y: SpecLength::Percent(50.0),
        }
    }

    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> PositionValue {
        PositionValue {
            x: self.x.compute(cx.units),
            y: self.y.compute(cx.units),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PosKw {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

const POS_KEYWORDS: &[(&str, PosKw)] = &[
    ("left", PosKw::Left),
    ("right", PosKw::Right),
    ("top", PosKw::Top),
    ("bottom", PosKw::Bottom),
    ("center", PosKw::Center),
];

#[derive(Clone, Debug)]
enum PosItem {
    Kw(PosKw),
    Len(SpecLength),
}

/// `calc(100% - v)`.
pub(crate) fn from_far_edge(v: SpecLength) -> SpecLength {
    match v {
        SpecLength::Percent(p) => SpecLength::Percent(100.0 - p),
        SpecLength::Length(0.0, _) => SpecLength::Percent(100.0),
        other => SpecLength::Calc(
            Arc::new(CalcNode::Sum(vec![
                CalcNode::Percent(100.0),
                CalcNode::Negate(Box::new(spec_to_node(other))),
            ])),
            Range::All,
        ),
    }
}

pub(crate) fn spec_to_node(v: SpecLength) -> CalcNode {
    match v {
        SpecLength::Length(x, u) => CalcNode::Length(x, u),
        SpecLength::Percent(p) => CalcNode::Percent(p),
        SpecLength::Calc(n, _) => (*n).clone(),
    }
}

fn kw_offset(kw: PosKw, offset: Option<SpecLength>) -> SpecLength {
    let off = offset.unwrap_or(SpecLength::ZERO);
    match kw {
        PosKw::Left | PosKw::Top => off,
        PosKw::Right | PosKw::Bottom => from_far_edge(off),
        PosKw::Center => SpecLength::Percent(50.0),
    }
}

fn is_x(k: PosKw) -> bool {
    matches!(k, PosKw::Left | PosKw::Right | PosKw::Center)
}

fn is_y(k: PosKw) -> bool {
    matches!(k, PosKw::Top | PosKw::Bottom | PosKw::Center)
}

/// `<position>` (CSS Values 4 §8.3); with `three_value` also the
/// three-value form of `<bg-position>` (Backgrounds 3 §2.6). Takes the
/// longest prefix of keywords and lengths that forms a valid position.
pub(crate) fn parse_position(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    three_value: bool,
) -> PResult<SpecPosition> {
    let start = i.position();
    let mut items: Vec<(PosItem, usize)> = Vec::with_capacity(4);
    while items.len() < 4 {
        if let Some(k) = i.try_keyword(POS_KEYWORDS) {
            items.push((PosItem::Kw(k), i.position()));
        } else if let Ok(l) = parse_length_percentage(i, cx, Range::All) {
            items.push((PosItem::Len(l), i.position()));
        } else {
            break;
        }
    }
    while !items.is_empty() {
        let only: Vec<PosItem> = items.iter().map(|(it, _)| it.clone()).collect();
        if let Some(p) = interpret_position(&only, three_value) {
            if let Some((_, end)) = items.last() {
                i.reset(*end);
            }
            return Ok(p);
        }
        items.pop();
    }
    i.reset(start);
    Err(ParseError)
}

fn interpret_position(items: &[PosItem], three_value: bool) -> Option<SpecPosition> {
    use PosItem::{Kw, Len};
    let center = || SpecLength::Percent(50.0);
    match items {
        [Kw(k)] => Some(if *k == PosKw::Top || *k == PosKw::Bottom {
            SpecPosition {
                x: center(),
                y: kw_offset(*k, None),
            }
        } else {
            SpecPosition {
                x: kw_offset(*k, None),
                y: center(),
            }
        }),
        [Len(l)] => Some(SpecPosition {
            x: l.clone(),
            y: center(),
        }),
        [a, b] => {
            // [x-ish] [y-ish], or keywords in either order.
            let x_first = match (a, b) {
                (Kw(ka), Kw(kb)) => {
                    if is_x(*ka) && is_y(*kb) {
                        true
                    } else if is_y(*ka) && is_x(*kb) {
                        false
                    } else {
                        return None;
                    }
                }
                (Kw(ka), Len(_)) => {
                    if !is_x(*ka) {
                        return None;
                    }
                    true
                }
                (Len(_), Kw(kb)) => {
                    if !is_y(*kb) {
                        return None;
                    }
                    true
                }
                (Len(_), Len(_)) => true,
            };
            let (xi, yi) = if x_first { (a, b) } else { (b, a) };
            let axis = |it: &PosItem| match it {
                Kw(k) => kw_offset(*k, None),
                Len(l) => l.clone(),
            };
            Some(SpecPosition {
                x: axis(xi),
                y: axis(yi),
            })
        }
        [_, _, _] if !three_value => None,
        [_, _, _] | [_, _, _, _] => {
            // Groups of keyword + optional offset.
            let mut groups: Vec<(PosKw, Option<SpecLength>)> = Vec::new();
            let mut it = items.iter().peekable();
            while let Some(item) = it.next() {
                let Kw(k) = item else { return None };
                let off = match it.peek() {
                    Some(Len(l)) => {
                        let l = l.clone();
                        it.next();
                        Some(l)
                    }
                    _ => None,
                };
                if off.is_some() && *k == PosKw::Center {
                    return None;
                }
                groups.push((*k, off));
            }
            let [(k1, o1), (k2, o2)] = <[_; 2]>::try_from(groups).ok()?;
            let ((kx, ox), (ky, oy)) = if is_x(k1) && is_y(k2) {
                if k1 == PosKw::Center && matches!(k2, PosKw::Left | PosKw::Right) {
                    ((k2, o2), (k1, o1))
                } else {
                    ((k1, o1), (k2, o2))
                }
            } else if is_y(k1) && is_x(k2) {
                ((k2, o2), (k1, o1))
            } else {
                return None;
            };
            if !is_x(kx) || !is_y(ky) {
                return None;
            }
            Some(SpecPosition {
                x: kw_offset(kx, ox),
                y: kw_offset(ky, oy),
            })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// <image>
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecLinearDir {
    /// Degrees, clockwise from "to top".
    Angle(SpecNumber),
    Corner(i8, i8),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecRadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    Explicit(SpecLength, SpecLength),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecGradientKind {
    Linear(SpecLinearDir),
    Radial {
        shape: RadialShape,
        size: SpecRadialSize,
        position: SpecPosition,
    },
    Conic {
        /// Degrees.
        from: SpecNumber,
        position: SpecPosition,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecGradientItem {
    Stop {
        color: SpecColor,
        position: Option<SpecLength>,
    },
    Hint(SpecLength),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpecGradient {
    pub kind: SpecGradientKind,
    pub items: Vec<SpecGradientItem>,
    pub repeating: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecImage {
    Url(Arc<str>),
    Gradient(Arc<SpecGradient>),
    /// `image-set()` candidates: (image, resolution in dppx).
    ImageSet(Arc<[(SpecImage, f32)]>),
}

impl SpecImage {
    /// Computed `<image>`: gradients get absolute lengths and colors, and
    /// `image-set()` selects the candidate for the device pixel ratio
    /// (Images 4 §2.4.1: the smallest resolution at least the DPR, else
    /// the largest).
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> Option<ImageValue> {
        match self {
            SpecImage::Url(u) => Some(ImageValue::Url(Arc::clone(u))),
            SpecImage::Gradient(g) => Some(ImageValue::Gradient(Arc::new(g.compute(cx)))),
            SpecImage::ImageSet(cands) => {
                let dpr = cx.dpr;
                let best = cands
                    .iter()
                    .filter(|(_, r)| *r >= dpr)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .or_else(|| cands.iter().max_by(|a, b| a.1.total_cmp(&b.1)))?;
                best.0.compute(cx)
            }
        }
    }
}

impl SpecGradient {
    fn compute(&self, cx: &CompCx<'_>) -> Gradient {
        let items: Vec<GradientItem> = self
            .items
            .iter()
            .map(|it| match it {
                SpecGradientItem::Stop { color, position } => GradientItem::Stop {
                    color: color.compute(cx.dark, cx.current_color),
                    position: position.as_ref().map(|p| p.compute(cx.units)),
                },
                SpecGradientItem::Hint(p) => GradientItem::Hint(p.compute(cx.units)),
            })
            .collect();
        let repeating = self.repeating;
        match &self.kind {
            SpecGradientKind::Linear(dir) => Gradient::Linear {
                direction: match dir {
                    SpecLinearDir::Angle(a) => {
                        LinearDirection::Angle(a.compute(cx.units).to_radians())
                    }
                    SpecLinearDir::Corner(h, v) => LinearDirection::Corner(*h, *v),
                },
                items,
                repeating,
            },
            SpecGradientKind::Radial {
                shape,
                size,
                position,
            } => Gradient::Radial {
                shape: *shape,
                size: match size {
                    SpecRadialSize::ClosestSide => RadialSize::ClosestSide,
                    SpecRadialSize::FarthestSide => RadialSize::FarthestSide,
                    SpecRadialSize::ClosestCorner => RadialSize::ClosestCorner,
                    SpecRadialSize::FarthestCorner => RadialSize::FarthestCorner,
                    SpecRadialSize::Explicit(a, b) => RadialSize::Explicit(
                        nonneg(a.compute(cx.units)),
                        nonneg(b.compute(cx.units)),
                    ),
                },
                position: position.compute(cx),
                items,
                repeating,
            },
            SpecGradientKind::Conic { from, position } => Gradient::Conic {
                from_angle: from.compute(cx.units).to_radians(),
                position: position.compute(cx),
                items,
                repeating,
            },
        }
    }
}

fn nonneg(l: LengthPercentage) -> LengthPercentage {
    match l {
        LengthPercentage::Px(v) => LengthPercentage::Px(v.max(0.0)),
        LengthPercentage::Percent(p) => LengthPercentage::Percent(p.max(0.0)),
        other => other,
    }
}

/// `<image>`: `<url>`, gradients, `image-set()`. `cross-fade()`,
/// `element()` and `paint()` are reported and rejected, so cascade
/// fallbacks apply.
pub(crate) fn parse_image(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecImage> {
    parse_image_depth(i, cx, 0)
}

fn parse_image_depth(i: &mut Input<'_>, cx: &ParseCx<'_>, depth: u32) -> PResult<SpecImage> {
    if depth > 4 {
        return Err(ParseError);
    }
    if let Ok(u) = parse_url(i, cx) {
        return Ok(SpecImage::Url(u));
    }
    i.try_parse(|i| {
        let (name, args) = i.expect_function()?;
        let lname = name.to_ascii_lowercase();
        let (base, prefixed) = match lname
            .strip_prefix("-webkit-")
            .or_else(|| lname.strip_prefix("-moz-"))
        {
            Some(rest) => (rest, true),
            None => (lname.as_str(), false),
        };
        match base {
            "linear-gradient" | "repeating-linear-gradient" => Input::parse_nested(args, |a| {
                parse_linear(a, cx, base.starts_with("repeating"), prefixed)
            }),
            "radial-gradient" | "repeating-radial-gradient" => Input::parse_nested(args, |a| {
                parse_radial(a, cx, base.starts_with("repeating"), prefixed)
            }),
            "conic-gradient" | "repeating-conic-gradient" if !prefixed => {
                Input::parse_nested(args, |a| parse_conic(a, cx, base.starts_with("repeating")))
            }
            "image-set" => Input::parse_nested(args, |a| parse_image_set(a, cx, depth)),
            "gradient" if prefixed => {
                report(
                    CompatArea::Css,
                    "-webkit-gradient()",
                    "legacy WebKit gradient syntax",
                );
                Err(ParseError)
            }
            "cross-fade" | "element" | "paint" | "canvas" => {
                report(CompatArea::Css, "unsupported <image> function", name);
                Err(ParseError)
            }
            _ => Err(ParseError),
        }
    })
}

/// `image-set( <image-set-option># )` (Images 4 §2.4).
fn parse_image_set(i: &mut Input<'_>, cx: &ParseCx<'_>, depth: u32) -> PResult<SpecImage> {
    let mut out: Vec<(SpecImage, f32)> = Vec::new();
    let opts = i.parse_comma_list(|i| {
        let img = match i.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
            Ok(s) => SpecImage::Url(resolve_url(&s, cx.ctx.base_url.as_ref())),
            Err(_) => parse_image_depth(i, cx, depth + 1)?,
        };
        let mut res: Option<f32> = None;
        let mut supported = true;
        for _ in 0..2 {
            if res.is_none()
                && let Ok(r) = parse_resolution(i, cx)
            {
                res = Some(r.constant().ok_or(ParseError)?);
                continue;
            }
            if let Some("type") = i
                .peek_function_name()
                .map(|n| n.to_ascii_lowercase())
                .as_deref()
            {
                let (_, args) = i.expect_function()?;
                let t = Input::parse_nested(args, |a| {
                    a.expect_string().map(|s| s.to_ascii_lowercase())
                })?;
                supported = matches!(
                    t.as_str(),
                    "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
                );
            }
        }
        Ok((img, res.unwrap_or(1.0), supported))
    })?;
    for (img, r, ok) in opts {
        if ok {
            out.push((img, r));
        }
    }
    if out.is_empty() {
        report(CompatArea::Css, "image-set() without a supported type", "");
        return Err(ParseError);
    }
    Ok(SpecImage::ImageSet(Arc::from(out)))
}

const SIDES: &[(&str, (i8, i8))] = &[
    ("left", (-1, 0)),
    ("right", (1, 0)),
    ("top", (0, -1)),
    ("bottom", (0, 1)),
];

/// `<side-or-corner> = [ left | right ] || [ top | bottom ]`.
fn parse_side_or_corner(i: &mut Input<'_>) -> PResult<(i8, i8)> {
    let (h1, v1) = i.try_keyword(SIDES).ok_or(ParseError)?;
    let second = i.try_parse(|i| {
        let (h2, v2) = i.try_keyword(SIDES).ok_or(ParseError)?;
        // One horizontal and one vertical.
        if (h1 != 0 && h2 != 0) || (v1 != 0 && v2 != 0) {
            Err(ParseError)
        } else {
            Ok((h2, v2))
        }
    });
    Ok(match second {
        Ok((h2, v2)) => (h1 + h2, v1 + v2),
        Err(_) => (h1, v1),
    })
}

fn report_interpolation(space: super::color::Space) {
    if space != super::color::Space::Srgb {
        report(
            CompatArea::Css,
            "gradient interpolation color space",
            "gradients interpolate in sRGB",
        );
    }
}

/// `linear-gradient( [ <angle> | <zero> | to <side-or-corner> ] ||
/// <color-interpolation-method> ]?, <color-stop-list> )` (Images 4
/// §3.1), or the legacy prefixed form where the direction names the
/// starting side and angles run counter-clockwise from east (Images 3
/// 2011 WD, Compat §3.3).
fn parse_linear(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    repeating: bool,
    legacy: bool,
) -> PResult<SpecImage> {
    let mut dir = None;
    let mut interp = None;
    for _ in 0..2 {
        if dir.is_none() {
            if legacy {
                if let Ok(a) = parse_angle(i, cx, true) {
                    let a = a.constant().ok_or(ParseError)?;
                    dir = Some(SpecLinearDir::Angle(SpecNumber::Value(90.0 - a)));
                    continue;
                }
                if let Ok((h, v)) = parse_side_or_corner(i) {
                    dir = Some(SpecLinearDir::Corner(-h, -v));
                    continue;
                }
            } else {
                if let Ok(a) = parse_angle(i, cx, true) {
                    dir = Some(SpecLinearDir::Angle(a));
                    continue;
                }
                if i.try_ident("to") {
                    let (h, v) = parse_side_or_corner(i)?;
                    dir = Some(SpecLinearDir::Corner(h, v));
                    continue;
                }
            }
        }
        if interp.is_none()
            && !legacy
            && let Ok(m) = parse_interpolation(i)
        {
            interp = Some(m);
            continue;
        }
        break;
    }
    if dir.is_some() || interp.is_some() {
        i.expect_comma()?;
    }
    if let Some(m) = interp {
        report_interpolation(m.space);
    }
    if legacy {
        report(
            CompatArea::Css,
            "prefixed gradient",
            "legacy -webkit- gradient syntax",
        );
    }
    let items = parse_stops(i, cx, false)?;
    Ok(SpecImage::Gradient(Arc::new(SpecGradient {
        kind: SpecGradientKind::Linear(dir.unwrap_or(SpecLinearDir::Corner(0, 1))),
        items,
        repeating,
    })))
}

const EXTENTS: &[(&str, u8)] = &[
    ("closest-side", 0),
    ("farthest-side", 1),
    ("closest-corner", 2),
    ("farthest-corner", 3),
    ("contain", 0),
    ("cover", 3),
];

fn extent(k: u8) -> SpecRadialSize {
    match k {
        0 => SpecRadialSize::ClosestSide,
        1 => SpecRadialSize::FarthestSide,
        2 => SpecRadialSize::ClosestCorner,
        _ => SpecRadialSize::FarthestCorner,
    }
}

/// `[ <radial-shape> || <radial-size> ]` (Images 4 §3.2.1).
fn parse_shape_and_size(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    legacy: bool,
) -> PResult<(Option<RadialShape>, Option<SpecRadialSize>)> {
    let mut shape = None;
    let mut size: Option<SpecRadialSize> = None;
    let mut lengths = 0;
    for _ in 0..3 {
        if shape.is_none()
            && let Some(s) = i.try_keyword(&[
                ("circle", RadialShape::Circle),
                ("ellipse", RadialShape::Ellipse),
            ])
        {
            shape = Some(s);
            continue;
        }
        if size.is_none() {
            let table = if legacy { EXTENTS } else { &EXTENTS[..4] };
            if let Some(k) = i.try_keyword(table) {
                size = Some(extent(k));
                continue;
            }
            if !legacy && let Ok(a) = parse_length_percentage(i, cx, Range::NonNegative) {
                if let Ok(b) = parse_length_percentage(i, cx, Range::NonNegative) {
                    lengths = 2;
                    size = Some(SpecRadialSize::Explicit(a, b));
                } else {
                    lengths = 1;
                    size = Some(SpecRadialSize::Explicit(a.clone(), a));
                }
                continue;
            }
        }
        break;
    }
    // A single length means a circle (and must not be a percentage); two
    // mean an ellipse.
    match (shape, lengths) {
        (Some(RadialShape::Circle), 2) | (Some(RadialShape::Ellipse), 1) => return Err(ParseError),
        (_, 1) => {
            if let Some(SpecRadialSize::Explicit(SpecLength::Percent(_), _)) = size {
                return Err(ParseError);
            }
            shape = Some(RadialShape::Circle);
        }
        (_, 2) => shape = Some(RadialShape::Ellipse),
        _ => {}
    }
    Ok((shape, size))
}

/// `radial-gradient( [ <radial-shape> || <radial-size> ]? [ at <position>
/// ]? || <color-interpolation-method> ]?, <color-stop-list> )` (Images 4
/// §3.2), or the legacy prefixed form `( <position>?, [ <shape> || <size>
/// ]?, stops )`.
fn parse_radial(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    repeating: bool,
    legacy: bool,
) -> PResult<SpecImage> {
    let mut shape = None;
    let mut size = None;
    let mut position = None;
    let mut interp = None;
    if legacy {
        report(
            CompatArea::Css,
            "prefixed gradient",
            "legacy -webkit- gradient syntax",
        );
        if let Ok(p) = parse_position(i, cx, false) {
            position = Some(p);
            i.expect_comma()?;
        }
        let (s, z) = parse_shape_and_size(i, cx, true)?;
        if s.is_some() || z.is_some() {
            shape = s;
            size = z;
            i.expect_comma()?;
        }
    } else {
        let mut any = false;
        for _ in 0..2 {
            if interp.is_none()
                && let Ok(m) = parse_interpolation(i)
            {
                interp = Some(m);
                any = true;
                continue;
            }
            if shape.is_none() && size.is_none() && position.is_none() {
                let (s, z) = parse_shape_and_size(i, cx, false)?;
                shape = s;
                size = z;
                if i.try_ident("at") {
                    position = Some(parse_position(i, cx, false)?);
                }
                if shape.is_some() || size.is_some() || position.is_some() {
                    any = true;
                    continue;
                }
            }
            break;
        }
        if any {
            i.expect_comma()?;
        }
    }
    if let Some(m) = interp {
        report_interpolation(m.space);
    }
    let items = parse_stops(i, cx, false)?;
    Ok(SpecImage::Gradient(Arc::new(SpecGradient {
        kind: SpecGradientKind::Radial {
            shape: shape.unwrap_or(RadialShape::Ellipse),
            size: size.unwrap_or(SpecRadialSize::FarthestCorner),
            position: position.unwrap_or_else(SpecPosition::center),
        },
        items,
        repeating,
    })))
}

/// `conic-gradient( [ [ from <angle> ]? [ at <position> ]? ] ||
/// <color-interpolation-method> ]?, <angular-color-stop-list> )`
/// (Images 4 §3.3). Stop positions become fractions of a turn.
fn parse_conic(i: &mut Input<'_>, cx: &ParseCx<'_>, repeating: bool) -> PResult<SpecImage> {
    let mut from = None;
    let mut position = None;
    let mut interp = None;
    let mut any = false;
    for _ in 0..2 {
        if interp.is_none()
            && let Ok(m) = parse_interpolation(i)
        {
            interp = Some(m);
            any = true;
            continue;
        }
        if from.is_none() && position.is_none() {
            if i.try_ident("from") {
                from = Some(parse_angle(i, cx, true)?);
            }
            if i.try_ident("at") {
                position = Some(parse_position(i, cx, false)?);
            }
            if from.is_some() || position.is_some() {
                any = true;
                continue;
            }
        }
        break;
    }
    if any {
        i.expect_comma()?;
    }
    if let Some(m) = interp {
        report_interpolation(m.space);
    }
    let items = parse_stops(i, cx, true)?;
    Ok(SpecImage::Gradient(Arc::new(SpecGradient {
        kind: SpecGradientKind::Conic {
            from: from.unwrap_or(SpecNumber::Value(0.0)),
            position: position.unwrap_or_else(SpecPosition::center),
        },
        items,
        repeating,
    })))
}

/// A stop position: `<length-percentage>`, or for conic gradients an
/// `<angle-percentage>` converted to a percentage of a turn.
fn parse_stop_position(i: &mut Input<'_>, cx: &ParseCx<'_>, angular: bool) -> PResult<SpecLength> {
    if angular {
        if let Ok(a) = parse_angle(i, cx, true) {
            let deg = a.constant().ok_or(ParseError)?;
            return Ok(SpecLength::Percent(deg / 3.6));
        }
        return parse_percentage(i, cx, Range::All)
            .and_then(|p| p.constant().map(SpecLength::Percent).ok_or(ParseError));
    }
    parse_length_percentage(i, cx, Range::All)
}

/// `<color-stop-list> = <linear-color-stop> , [ <linear-color-hint>? ,
/// <linear-color-stop> ]#?` (Images 4 §3.4); a stop with two positions
/// becomes two stops.
fn parse_stops(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    angular: bool,
) -> PResult<Vec<SpecGradientItem>> {
    let mut items: Vec<SpecGradientItem> = Vec::new();
    let mut last_was_hint = true;
    loop {
        // A hint is a lone position followed by a comma.
        let hint = if !last_was_hint {
            i.try_parse(|i| {
                let p = parse_stop_position(i, cx, angular)?;
                if !matches!(i.peek(), Some(ComponentValue::Token(Token::Comma))) {
                    return Err(ParseError);
                }
                Ok(p)
            })
            .ok()
        } else {
            None
        };
        if let Some(h) = hint {
            items.push(SpecGradientItem::Hint(h));
            last_was_hint = true;
        } else {
            let color = parse_color(i, cx)?;
            let p1 = parse_stop_position(i, cx, angular).ok();
            let p2 = if p1.is_some() {
                parse_stop_position(i, cx, angular).ok()
            } else {
                None
            };
            items.push(SpecGradientItem::Stop {
                color: color.clone(),
                position: p1,
            });
            if let Some(p2) = p2 {
                items.push(SpecGradientItem::Stop {
                    color,
                    position: Some(p2),
                });
            }
            last_was_hint = false;
        }
        if items.len() > super::input::MAX_LIST_ITEMS {
            return Err(ParseError);
        }
        if !i.try_comma() {
            break;
        }
    }
    if last_was_hint || items.is_empty() {
        return Err(ParseError);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn image(s: &str) -> Option<SpecImage> {
        let ctx = ParserContext {
            base_url: Some(Arc::from("https://example.org/css/site.css")),
            quirks: false,
            ..ParserContext::default()
        };
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = parse_image(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(r)
    }

    fn pos(s: &str, three: bool) -> Option<SpecPosition> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = parse_position(&mut i, &cx, three).ok()?;
        i.is_exhausted().then_some(r)
    }

    #[test]
    fn urls_resolve() {
        assert_eq!(
            image("url(img/a.png)"),
            Some(SpecImage::Url(Arc::from(
                "https://example.org/css/img/a.png"
            )))
        );
        assert_eq!(
            image("url('/b.png')"),
            Some(SpecImage::Url(Arc::from("https://example.org/b.png")))
        );
        assert_eq!(
            image("url('')"),
            Some(SpecImage::Url(Arc::from("about:invalid")))
        );
    }

    #[test]
    fn positions() {
        let p = pos("right 10px top", true).unwrap();
        assert_eq!(p.y, SpecLength::ZERO);
        assert!(matches!(p.x, SpecLength::Calc(..)));
        assert_eq!(pos("top left", false).unwrap().x, SpecLength::ZERO);
        assert_eq!(pos("center", false), Some(SpecPosition::center()));
        assert_eq!(pos("bottom", false).unwrap().y, SpecLength::Percent(100.0));
        assert_eq!(pos("25% 75%", false).unwrap().y, SpecLength::Percent(75.0));
        assert!(
            pos("right 10px top", false).is_none(),
            "three values only for <bg-position>"
        );
        assert!(pos("left right", false).is_none());
        assert!(pos("right 10px bottom 20px", false).is_some());
    }

    #[test]
    fn gradients() {
        assert!(image("linear-gradient(red, blue)").is_some());
        assert!(image("linear-gradient(to right bottom, red, blue)").is_some());
        assert!(image("linear-gradient(45deg, red 10% 20%, 50%, blue)").is_some());
        assert!(image("linear-gradient(0, red, blue)").is_some());
        assert!(image("linear-gradient(in oklab, red, blue)").is_some());
        assert!(
            image("linear-gradient(red, 50%)").is_none(),
            "hint must be followed by a stop"
        );
        assert!(image("radial-gradient(circle 10px at center, red, blue)").is_some());
        assert!(image("radial-gradient(10px 20px, red, blue)").is_some());
        assert!(image("radial-gradient(circle 10%, red, blue)").is_none());
        assert!(
            image("repeating-radial-gradient(farthest-side at 10% 20%, red, blue 20px)").is_some()
        );
        assert!(
            image("conic-gradient(from 90deg at 50% 50%, red, blue 0.25turn, green 75%)").is_some()
        );
        assert!(image("-webkit-linear-gradient(top, red, blue)").is_some());
        assert!(image("-webkit-radial-gradient(center, circle cover, red, blue)").is_some());
        assert!(
            image("-webkit-gradient(linear, left top, left bottom, from(red), to(blue))").is_none()
        );
        assert!(image("cross-fade(url(a.png), url(b.png))").is_none());
        let Some(SpecImage::Gradient(g)) = image("-webkit-linear-gradient(top, red, blue)") else {
            panic!()
        };
        assert_eq!(
            g.kind,
            SpecGradientKind::Linear(SpecLinearDir::Corner(0, 1))
        );
    }

    #[test]
    fn image_set_picks_by_dpr() {
        let img =
            image("image-set('a.png' 1x, 'b.png' 2x, url(c.avif) type('image/avif') 3x)").unwrap();
        let SpecImage::ImageSet(c) = &img else {
            panic!()
        };
        assert_eq!(c.len(), 2, "unsupported types are dropped");
        let units = super::super::numeric::NoRelativeUnits;
        let mk = |dpr| CompCx {
            units: &units,
            dark: false,
            current_color: ferrite_gfx::Color::BLACK,
            dpr,
        };
        assert_eq!(
            img.compute(&mk(2.0)),
            Some(ImageValue::Url(Arc::from("https://example.org/css/b.png")))
        );
        assert_eq!(
            img.compute(&mk(1.0)),
            Some(ImageValue::Url(Arc::from("https://example.org/css/a.png")))
        );
        assert_eq!(
            img.compute(&mk(4.0)),
            Some(ImageValue::Url(Arc::from("https://example.org/css/b.png")))
        );
    }
}
