//! Serialization of specified values (CSSOM 6.7.2 "serialize a CSS value"
//! and the serialization rules of CSS Values 4, CSS Color 4 and the
//! property specs).
//!
//! [`serialize`] is an exhaustive match over [`Specified`]. The output is
//! canonical (what the parser stored, not what the author wrote): absolute
//! lengths are px, colors are sRGB, `right: 10px` positions are `calc()`s.
//! Re-parsing the output yields the same [`Specified`] value.

use std::fmt::Write as _;
use std::sync::Arc;

use ferrite_gfx::{Color, FamilyName, FontStyle, GenericFamily};

use crate::computed::GridTemplateAreas;
use crate::properties::border_image::{SpecBiOutset, SpecBiWidth};
use crate::properties::color::{ColorMix, SpecColor};
use crate::properties::content::{SpecContent, SpecContentItem, SpecCounter};
use crate::properties::effects::{SpecFilter, SpecShadow, SpecTransform};
use crate::properties::font::{
    ABSOLUTE_SIZES, STRETCH_KEYWORDS, SpecFontSize, SpecFontWeight, SpecLineHeight,
};
use crate::properties::grid::{SpecBreadth, SpecGridTemplate, SpecTrackItem, SpecTrackSize};
use crate::properties::image::{
    SpecGradient, SpecGradientItem, SpecGradientKind, SpecImage, SpecLinearDir, SpecRadialSize,
};
use crate::properties::longhands::{
    SizeValue, SpecBgSize, SpecVerticalAlign, Specified, TabSizeValue,
};
use crate::properties::numeric::{
    CalcNode, DEG_PER_RAD, NumberOrPercent, RAD_PER_DEG, SpecLength, SpecNumber, TrigFn,
};
use crate::properties::shapes::{SpecClipPath, SpecRadius, SpecShape};
use crate::syntax::{Token, serialize_token};
use crate::values::*;

/// Append a `<number>` (CSS Values 4 §5.1): shortest form, at most six
/// decimals, no exponent, never `-0`.
pub(crate) fn push_number(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v:.6}");
    if out[start..].contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}

/// Append an `f32` `<number>`: the shortest decimal text that reads back as
/// the same `f32` (so `33.3` and not the widened `33.299999`), cut to six
/// decimals as CSSOM asks. Integers are written exactly.
pub(crate) fn push_f32(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v}");
    let decimals = out[start..]
        .find('.')
        .map_or(0, |dot| out.len() - start - dot - 1);
    if decimals > 6 {
        out.truncate(start);
        push_number(out, f64::from(v));
    } else if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}

fn dimension(out: &mut String, v: f32, unit: &str) {
    push_f32(out, v);
    out.push_str(unit);
}

/// CSSOM 2.1 "serialize a string".
pub(crate) fn push_string(out: &mut String, s: &str) {
    serialize_token(&Token::String(Arc::from(s)), out);
}

/// CSSOM 2.1 "serialize an identifier".
pub(crate) fn push_ident(out: &mut String, s: &str) {
    serialize_token(&Token::Ident(Arc::from(s)), out);
}

/// CSSOM 2.1 "serialize a URL": `url("…")`.
pub(crate) fn push_url(out: &mut String, s: &str) {
    out.push_str("url(");
    push_string(out, s);
    out.push(')');
}

fn push_sep<T>(out: &mut String, items: &[T], sep: &str, mut f: impl FnMut(&mut String, &T)) {
    for (k, it) in items.iter().enumerate() {
        if k > 0 {
            out.push_str(sep);
        }
        f(out, it);
    }
}

// ---------------------------------------------------------------------------
// Math functions (CSS Values 4 §10.12)
// ---------------------------------------------------------------------------

/// Where a node sits, to decide on parentheses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A function argument, or the top of a `calc()`.
    Arg,
    /// A term of a sum.
    Term,
    /// The subtrahend of a subtraction.
    Sub,
    /// A factor of a product, or a divisor.
    Factor,
}

/// `asin()`, `acos()`, `atan()` and `atan2()` are stored as the function
/// (in radians) times `180/π`, so that they are angles in degrees. The
/// function itself, when `node` is that product.
fn inverse_trig(node: &CalcNode) -> Option<&CalcNode> {
    match node {
        CalcNode::Product(f) => match f.as_slice() {
            [
                inner @ (CalcNode::Trig(TrigFn::Asin | TrigFn::Acos | TrigFn::Atan, _)
                | CalcNode::Atan2(..)),
                CalcNode::Number(k),
            ] if k.to_bits() == DEG_PER_RAD.to_bits() => Some(inner),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `node` is a number expression made of an angle: it has a
/// dimension leaf or an inverse trigonometric function, which is what the
/// parser turns into radians for `sin()`, `cos()` and `tan()`.
fn is_angle(node: &CalcNode, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    let any = |items: &[CalcNode]| items.iter().any(|n| is_angle(n, depth + 1));
    match node {
        CalcNode::Dimension(_) => true,
        n if inverse_trig(n).is_some() => true,
        CalcNode::Sum(v) | CalcNode::Product(v) | CalcNode::Min(v) | CalcNode::Max(v) => any(v),
        CalcNode::Negate(a) | CalcNode::Invert(a) | CalcNode::Abs(a) => is_angle(a, depth + 1),
        CalcNode::Clamp(lo, v, hi) => {
            is_angle(v, depth + 1)
                || lo.as_deref().is_some_and(|n| is_angle(n, depth + 1))
                || hi.as_deref().is_some_and(|n| is_angle(n, depth + 1))
        }
        CalcNode::Round(_, a, b) | CalcNode::Mod(a, b) | CalcNode::Rem(a, b) => {
            is_angle(a, depth + 1) || is_angle(b, depth + 1)
        }
        _ => false,
    }
}

/// The angle (in degrees) a `sin()`, `cos()` or `tan()` argument was
/// converted from: `x * π/180`.
fn trig_angle(arg: &CalcNode) -> Option<&CalcNode> {
    match arg {
        CalcNode::Product(f) => match f.as_slice() {
            [x, CalcNode::Number(k)] if k.to_bits() == RAD_PER_DEG.to_bits() && is_angle(x, 0) => {
                Some(x)
            }
            _ => None,
        },
        _ => None,
    }
}

/// A number inside a math function: `infinity` and `NaN` are keywords
/// there, not the `0` a plain number falls back to.
fn push_calc_number(out: &mut String, v: f32) {
    if v.is_nan() {
        out.push_str("NaN");
    } else if v == f32::INFINITY {
        out.push_str("infinity");
    } else if v == f32::NEG_INFINITY {
        out.push_str("-infinity");
    } else {
        push_f32(out, v);
    }
}

/// A dimension inside a math function; a non-finite one is written as the
/// number times one unit.
fn calc_dimension(out: &mut String, v: f32, unit: &str) {
    if v.is_finite() {
        dimension(out, v, unit);
    } else {
        out.push('(');
        push_calc_number(out, v);
        out.push_str(" * 1");
        out.push_str(unit);
        out.push(')');
    }
}

/// Serialize a specified math expression. `unit` is appended to
/// canonical-unit dimension leaves (`deg` in angle contexts).
pub(crate) fn push_calc(out: &mut String, node: &CalcNode, unit: &str) {
    let node = inverse_trig(node).unwrap_or(node);
    match node {
        CalcNode::Sum(_)
        | CalcNode::Product(_)
        | CalcNode::Negate(_)
        | CalcNode::Invert(_)
        | CalcNode::Number(_)
        | CalcNode::Percent(_)
        | CalcNode::Length(..)
        | CalcNode::Dimension(_) => {
            out.push_str("calc(");
            push_node(out, node, Slot::Arg, unit);
            out.push(')');
        }
        _ => push_node(out, node, Slot::Arg, unit),
    }
}

fn push_func(out: &mut String, name: &str, args: &[&CalcNode], unit: &str) {
    out.push_str(name);
    out.push('(');
    for (k, a) in args.iter().enumerate() {
        if k > 0 {
            out.push_str(", ");
        }
        push_node(out, a, Slot::Arg, unit);
    }
    out.push(')');
}

fn push_node(out: &mut String, node: &CalcNode, slot: Slot, unit: &str) {
    if let Some(inner) = inverse_trig(node) {
        return push_node(out, inner, slot, unit);
    }
    match node {
        CalcNode::Number(v) => push_calc_number(out, *v),
        CalcNode::Percent(v) => calc_dimension(out, *v, "%"),
        CalcNode::Length(v, u) => calc_dimension(out, *v, u.as_css()),
        CalcNode::Dimension(v) => calc_dimension(out, *v, unit),
        CalcNode::Sum(terms) => {
            let paren = matches!(slot, Slot::Factor | Slot::Sub | Slot::Term);
            if paren {
                out.push('(');
            }
            for (k, t) in terms.iter().enumerate() {
                match t {
                    CalcNode::Negate(inner) if k > 0 => {
                        out.push_str(" - ");
                        push_node(out, inner, Slot::Sub, unit);
                    }
                    _ => {
                        if k > 0 {
                            out.push_str(" + ");
                        }
                        push_node(out, t, if k > 0 { Slot::Term } else { Slot::Arg }, unit);
                    }
                }
            }
            if paren {
                out.push(')');
            }
        }
        CalcNode::Product(factors) => {
            let paren = slot == Slot::Factor;
            if paren {
                out.push('(');
            }
            for (k, f) in factors.iter().enumerate() {
                match f {
                    CalcNode::Invert(inner) if k > 0 => {
                        out.push_str(" / ");
                        push_node(out, inner, Slot::Factor, unit);
                    }
                    _ => {
                        if k > 0 {
                            out.push_str(" * ");
                        }
                        push_node(out, f, Slot::Factor, unit);
                    }
                }
            }
            if paren {
                out.push(')');
            }
        }
        CalcNode::Negate(a) => {
            let paren = slot == Slot::Factor;
            if paren {
                out.push('(');
            }
            out.push_str("-1 * ");
            push_node(out, a, Slot::Factor, unit);
            if paren {
                out.push(')');
            }
        }
        CalcNode::Invert(a) => {
            let paren = slot == Slot::Factor;
            if paren {
                out.push('(');
            }
            out.push_str("1 / ");
            push_node(out, a, Slot::Factor, unit);
            if paren {
                out.push(')');
            }
        }
        CalcNode::Min(v) => push_list(out, "min", v, unit),
        CalcNode::Max(v) => push_list(out, "max", v, unit),
        CalcNode::Hypot(v) => push_list(out, "hypot", v, unit),
        CalcNode::Clamp(lo, v, hi) => {
            out.push_str("clamp(");
            match lo {
                Some(lo) => push_node(out, lo, Slot::Arg, unit),
                None => out.push_str("none"),
            }
            out.push_str(", ");
            push_node(out, v, Slot::Arg, unit);
            out.push_str(", ");
            match hi {
                Some(hi) => push_node(out, hi, Slot::Arg, unit),
                None => out.push_str("none"),
            }
            out.push(')');
        }
        CalcNode::Round(s, a, b) => {
            out.push_str("round(");
            match s {
                RoundingStrategy::Nearest => {}
                RoundingStrategy::Up => out.push_str("up, "),
                RoundingStrategy::Down => out.push_str("down, "),
                RoundingStrategy::ToZero => out.push_str("to-zero, "),
            }
            push_node(out, a, Slot::Arg, unit);
            out.push_str(", ");
            push_node(out, b, Slot::Arg, unit);
            out.push(')');
        }
        CalcNode::Mod(a, b) => push_func(out, "mod", &[a, b], unit),
        CalcNode::Rem(a, b) => push_func(out, "rem", &[a, b], unit),
        CalcNode::Abs(a) => push_func(out, "abs", &[a], unit),
        CalcNode::Sign(a) => push_func(out, "sign", &[a], unit),
        CalcNode::Trig(f, a) => {
            let name = match f {
                TrigFn::Sin => "sin",
                TrigFn::Cos => "cos",
                TrigFn::Tan => "tan",
                TrigFn::Asin => "asin",
                TrigFn::Acos => "acos",
                TrigFn::Atan => "atan",
            };
            match trig_angle(a) {
                Some(angle) if matches!(f, TrigFn::Sin | TrigFn::Cos | TrigFn::Tan) => {
                    push_func(out, name, &[angle], "deg");
                }
                _ => push_func(out, name, &[a], ""),
            }
        }
        CalcNode::Atan2(a, b) => push_func(out, "atan2", &[a, b], unit),
        CalcNode::Pow(a, b) => push_func(out, "pow", &[a, b], unit),
        CalcNode::Sqrt(a) => push_func(out, "sqrt", &[a], unit),
        CalcNode::Log(a, b) => match b {
            Some(b) => push_func(out, "log", &[a, b], unit),
            None => push_func(out, "log", &[a], unit),
        },
        CalcNode::Exp(a) => push_func(out, "exp", &[a], unit),
    }
}

fn push_list(out: &mut String, name: &str, items: &[CalcNode], unit: &str) {
    out.push_str(name);
    out.push('(');
    push_sep(out, items, ", ", |o, n| push_node(o, n, Slot::Arg, unit));
    out.push(')');
}

// ---------------------------------------------------------------------------
// Lengths, numbers
// ---------------------------------------------------------------------------

pub(crate) fn push_length(out: &mut String, l: &SpecLength) {
    match l {
        SpecLength::Length(v, u) => dimension(out, *v, u.as_css()),
        SpecLength::Percent(p) => dimension(out, *p, "%"),
        SpecLength::Calc(node, _) => push_calc(out, node, ""),
    }
}

pub(crate) fn push_number_value(out: &mut String, n: &SpecNumber) {
    match n {
        SpecNumber::Value(v) => push_f32(out, *v),
        SpecNumber::Int(v) => {
            let _ = write!(out, "{v}");
        }
        SpecNumber::Calc(node, _) => push_calc(out, node, ""),
    }
}

/// An `<angle>` stored in degrees.
fn push_angle(out: &mut String, n: &SpecNumber) {
    match n {
        SpecNumber::Value(v) => dimension(out, *v, "deg"),
        SpecNumber::Int(v) => dimension(out, *v as f32, "deg"),
        SpecNumber::Calc(node, _) => push_calc(out, node, "deg"),
    }
}

fn push_number_or_percent(out: &mut String, n: &NumberOrPercent) {
    match n {
        NumberOrPercent::Number(n) => push_number_value(out, n),
        NumberOrPercent::Percent(p) => match p {
            SpecNumber::Value(v) => dimension(out, *v, "%"),
            SpecNumber::Int(v) => dimension(out, *v as f32, "%"),
            SpecNumber::Calc(node, _) => push_calc(out, node, "%"),
        },
    }
}

fn push_opt_length(out: &mut String, l: &Option<SpecLength>, none: &str) {
    match l {
        Some(l) => push_length(out, l),
        None => out.push_str(none),
    }
}

// ---------------------------------------------------------------------------
// Colors (CSS Color 4 §15)
// ---------------------------------------------------------------------------

fn channel(c: f32) -> u32 {
    (c * 255.0).round().clamp(0.0, 255.0) as u32
}

/// Append an sRGB color the legacy way: `rgb(r, g, b)`, or
/// `rgba(r, g, b, a)` when not opaque (CSS Color 4 §15.2).
pub(crate) fn push_rgb(out: &mut String, c: Color) {
    let a = c.a.clamp(0.0, 1.0);
    let opaque = channel(a) == 255;
    out.push_str(if opaque { "rgb(" } else { "rgba(" });
    let _ = write!(out, "{}, {}, {}", channel(c.r), channel(c.g), channel(c.b));
    if !opaque {
        out.push_str(", ");
        // As many decimals as needed to round-trip the 8-bit alpha, at
        // least two (the way browsers write it).
        let a8 = channel(a);
        let two = (f64::from(a) * 100.0).round() / 100.0;
        if (two * 255.0).round() as u32 == a8 {
            push_number(out, two);
        } else {
            push_number(out, (f64::from(a) * 1000.0).round() / 1000.0);
        }
    }
    out.push(')');
}

pub(crate) fn push_color(out: &mut String, c: &SpecColor) {
    match c {
        SpecColor::Abs(c) => push_rgb(out, *c),
        SpecColor::Keyword(_, k) => out.push_str(k.name()),
        SpecColor::CurrentColor => out.push_str("currentcolor"),
        SpecColor::LightDark(l, d) => {
            out.push_str("light-dark(");
            push_color(out, l);
            out.push_str(", ");
            push_color(out, d);
            out.push(')');
        }
        SpecColor::Mix(m) => push_mix(out, m),
    }
}

/// `color-mix()` (CSS Color 5 §3): weights are written as the percentages
/// that normalise to the stored ones.
fn push_mix(out: &mut String, m: &ColorMix) {
    out.push_str("color-mix(in ");
    out.push_str(m.method.space.css_name());
    if m.method.space.is_polar() && m.method.hue != crate::properties::color::HueMethod::Shorter {
        out.push(' ');
        out.push_str(m.method.hue.css_name());
        out.push_str(" hue");
    }
    out.push_str(", ");
    push_color(out, &m.a);
    out.push(' ');
    dimension(out, m.weight_a * m.alpha_mult * 100.0, "%");
    out.push_str(", ");
    push_color(out, &m.b);
    out.push(' ');
    dimension(out, (1.0 - m.weight_a) * m.alpha_mult * 100.0, "%");
    out.push(')');
}

// ---------------------------------------------------------------------------
// Position, images
// ---------------------------------------------------------------------------

fn push_pair(out: &mut String, a: &SpecLength, b: &SpecLength) {
    push_length(out, a);
    out.push(' ');
    push_length(out, b);
}

pub(crate) fn push_image(out: &mut String, img: &SpecImage) {
    match img {
        SpecImage::Url(u) => push_url(out, u),
        SpecImage::Gradient(g) => push_gradient(out, g),
        SpecImage::ImageSet(cands) => {
            out.push_str("image-set(");
            push_sep(out, cands, ", ", |o, (img, res)| {
                push_image(o, img);
                o.push(' ');
                dimension(o, *res, "x");
            });
            out.push(')');
        }
    }
}

fn corner_keywords(h: i8, v: i8) -> String {
    let mut s = String::from("to");
    match v.signum() {
        -1 => s.push_str(" top"),
        1 => s.push_str(" bottom"),
        _ => {}
    }
    match h.signum() {
        -1 => s.push_str(" left"),
        1 => s.push_str(" right"),
        _ => {}
    }
    s
}

fn push_gradient(out: &mut String, g: &SpecGradient) {
    let name = match (&g.kind, g.repeating) {
        (SpecGradientKind::Linear(_), false) => "linear-gradient(",
        (SpecGradientKind::Linear(_), true) => "repeating-linear-gradient(",
        (SpecGradientKind::Radial { .. }, false) => "radial-gradient(",
        (SpecGradientKind::Radial { .. }, true) => "repeating-radial-gradient(",
        (SpecGradientKind::Conic { .. }, false) => "conic-gradient(",
        (SpecGradientKind::Conic { .. }, true) => "repeating-conic-gradient(",
    };
    out.push_str(name);
    let mut first = true;
    let mut lead = |out: &mut String, s: &dyn Fn(&mut String)| {
        if !first {
            out.push(' ');
        }
        first = false;
        s(out);
    };
    match &g.kind {
        SpecGradientKind::Linear(dir) => match dir {
            // The default direction, `to bottom`.
            SpecLinearDir::Corner(0, 1) => {}
            SpecLinearDir::Corner(h, v) => lead(out, &|o| o.push_str(&corner_keywords(*h, *v))),
            SpecLinearDir::Angle(a) => lead(out, &|o| push_angle(o, a)),
        },
        SpecGradientKind::Radial {
            shape,
            size,
            position,
        } => {
            let explicit = matches!(size, SpecRadialSize::Explicit(..));
            let default_size = matches!(size, SpecRadialSize::FarthestCorner);
            if *shape == RadialShape::Circle {
                lead(out, &|o| o.push_str("circle"));
            } else if !explicit && !(default_size) {
                // An ellipse with a keyword size keeps its shape implicit.
            }
            match size {
                SpecRadialSize::ClosestSide => lead(out, &|o| o.push_str("closest-side")),
                SpecRadialSize::FarthestSide => lead(out, &|o| o.push_str("farthest-side")),
                SpecRadialSize::ClosestCorner => lead(out, &|o| o.push_str("closest-corner")),
                SpecRadialSize::FarthestCorner => {}
                SpecRadialSize::Explicit(a, b) => lead(out, &|o| {
                    if *shape == RadialShape::Circle {
                        push_length(o, a);
                    } else {
                        push_pair(o, a, b);
                    }
                }),
            }
            if *position != crate::properties::image::SpecPosition::center() {
                lead(out, &|o| {
                    o.push_str("at ");
                    push_pair(o, &position.x, &position.y);
                });
            }
        }
        SpecGradientKind::Conic { from, position } => {
            if *from != SpecNumber::Value(0.0) {
                lead(out, &|o| {
                    o.push_str("from ");
                    push_angle(o, from);
                });
            }
            if *position != crate::properties::image::SpecPosition::center() {
                lead(out, &|o| {
                    o.push_str("at ");
                    push_pair(o, &position.x, &position.y);
                });
            }
        }
    }
    if !first {
        out.push_str(", ");
    }
    push_sep(out, &g.items, ", ", |o, it| match it {
        SpecGradientItem::Stop { color, position } => {
            push_color(o, color);
            if let Some(p) = position {
                o.push(' ');
                push_length(o, p);
            }
        }
        SpecGradientItem::Hint(p) => push_length(o, p),
    });
    out.push(')');
}

fn push_image_or_none(out: &mut String, img: &Option<SpecImage>) {
    match img {
        Some(i) => push_image(out, i),
        None => out.push_str("none"),
    }
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

fn generic_name(g: GenericFamily) -> &'static str {
    match g {
        GenericFamily::Serif => "serif",
        GenericFamily::SansSerif => "sans-serif",
        GenericFamily::Monospace => "monospace",
        GenericFamily::Cursive => "cursive",
        GenericFamily::Fantasy => "fantasy",
        GenericFamily::SystemUi => "system-ui",
        GenericFamily::Math => "math",
        GenericFamily::Emoji => "emoji",
    }
}

/// Keywords a family name written as identifiers would be confused with.
const RESERVED_FAMILY_WORDS: &[&str] = &[
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "math",
    "emoji",
    "ui-sans-serif",
    "ui-rounded",
    "ui-serif",
    "ui-monospace",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
    "default",
    "none",
    // Written bare, the parser reads these as the system font generic.
    "-apple-system",
    "BlinkMacSystemFont",
];

/// Whether a family name can be written without quotes (CSS Fonts 4
/// §2.1.2: a sequence of identifiers).
fn family_is_ident_sequence(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if RESERVED_FAMILY_WORDS
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k))
    {
        return false;
    }
    // The parser refuses these as the first word of an unquoted name.
    let first_word = name.split(' ').next().unwrap_or("");
    if [
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "default",
    ]
    .iter()
    .any(|k| first_word.eq_ignore_ascii_case(k))
    {
        return false;
    }
    name.split(' ').all(|word| {
        let mut chars = word.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        let second = chars.next();
        let starts_ok = first.is_alphabetic()
            || first == '_'
            || !first.is_ascii() && first != '\u{FFFD}'
            || (first == '-' && second.is_some_and(|c| c.is_alphabetic() || c == '_' || c == '-'));
        starts_ok
            && word
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
    })
}

pub(crate) fn push_family(out: &mut String, f: &FamilyName) {
    match f {
        FamilyName::Generic(g) => out.push_str(generic_name(*g)),
        FamilyName::Named(n) => {
            if family_is_ident_sequence(n) {
                push_sep(out, &n.split(' ').collect::<Vec<_>>(), " ", |o, w| {
                    push_ident(o, w)
                });
            } else {
                push_string(out, n);
            }
        }
    }
}

fn push_font_size(out: &mut String, s: &SpecFontSize) {
    match s {
        SpecFontSize::Keyword(k) => out.push_str(
            ABSOLUTE_SIZES
                .iter()
                .find(|(_, v)| v == k)
                .map_or("medium", |(n, _)| n),
        ),
        SpecFontSize::Larger => out.push_str("larger"),
        SpecFontSize::Smaller => out.push_str("smaller"),
        SpecFontSize::Length(l) => push_length(out, l),
    }
}

fn push_font_weight(out: &mut String, w: &SpecFontWeight) {
    match w {
        SpecFontWeight::Absolute(n) => push_number_value(out, n),
        SpecFontWeight::Bolder => out.push_str("bolder"),
        SpecFontWeight::Lighter => out.push_str("lighter"),
    }
}

fn push_line_height(out: &mut String, h: &SpecLineHeight) {
    match h {
        SpecLineHeight::Normal => out.push_str("normal"),
        SpecLineHeight::Number(n) => push_number_value(out, n),
        SpecLineHeight::Length(l) => push_length(out, l),
    }
}

fn push_font_stretch(out: &mut String, pct: f32) {
    match STRETCH_KEYWORDS.iter().find(|(_, v)| *v == pct) {
        Some((k, _)) => out.push_str(k),
        None => dimension(out, pct, "%"),
    }
}

// ---------------------------------------------------------------------------
// Effects
// ---------------------------------------------------------------------------

fn push_shadow(out: &mut String, s: &SpecShadow, spread: bool) {
    if let Some(c) = &s.color {
        push_color(out, c);
        out.push(' ');
    }
    push_pair(out, &s.x, &s.y);
    let zero = |l: &SpecLength| *l == SpecLength::ZERO;
    let show_spread = spread && !zero(&s.spread);
    if !zero(&s.blur) || show_spread {
        out.push(' ');
        push_length(out, &s.blur);
    }
    if show_spread {
        out.push(' ');
        push_length(out, &s.spread);
    }
    if s.inset {
        out.push_str(" inset");
    }
}

fn push_shadows(out: &mut String, list: &[SpecShadow], spread: bool) {
    if list.is_empty() {
        out.push_str("none");
    }
    push_sep(out, list, ", ", |o, s| push_shadow(o, s, spread));
}

fn push_matrix_args(out: &mut String, name: &str, m: &[f32]) {
    out.push_str(name);
    out.push('(');
    push_sep(out, m, ", ", |o, v| push_f32(o, *v));
    out.push(')');
}

/// One transform function of the `transform` property.
fn push_transform_function(out: &mut String, t: &SpecTransform) {
    match t {
        SpecTransform::Matrix(m) => push_matrix_args(out, "matrix", m),
        SpecTransform::Matrix3d(m) => push_matrix_args(out, "matrix3d", &m[..]),
        SpecTransform::Translate(x, y, z) => {
            match z {
                Some(z) => {
                    out.push_str("translate3d(");
                    push_length(out, x);
                    out.push_str(", ");
                    push_length(out, y);
                    out.push_str(", ");
                    push_length(out, z);
                }
                None => {
                    out.push_str("translate(");
                    push_length(out, x);
                    out.push_str(", ");
                    push_length(out, y);
                }
            }
            out.push(')');
        }
        SpecTransform::Scale(x, y, z) => {
            match z {
                Some(z) => {
                    out.push_str("scale3d(");
                    push_f32(out, *x);
                    out.push_str(", ");
                    push_f32(out, *y);
                    out.push_str(", ");
                    push_f32(out, *z);
                }
                None => {
                    out.push_str("scale(");
                    push_f32(out, *x);
                    out.push_str(", ");
                    push_f32(out, *y);
                }
            }
            out.push(')');
        }
        SpecTransform::Rotate(a) => {
            out.push_str("rotate(");
            push_angle(out, a);
            out.push(')');
        }
        SpecTransform::Rotate3d(x, y, z, a) => {
            out.push_str("rotate3d(");
            push_f32(out, *x);
            out.push_str(", ");
            push_f32(out, *y);
            out.push_str(", ");
            push_f32(out, *z);
            out.push_str(", ");
            push_angle(out, a);
            out.push(')');
        }
        SpecTransform::Skew(a, b) => {
            out.push_str("skew(");
            push_angle(out, a);
            out.push_str(", ");
            push_angle(out, b);
            out.push(')');
        }
        SpecTransform::Perspective(p) => {
            out.push_str("perspective(");
            push_opt_length(out, p, "none");
            out.push(')');
        }
    }
}

/// `translate`, `rotate`, `scale` (CSS Transforms 2 §6): the value syntax of
/// each individual property.
fn push_individual_transform(out: &mut String, t: &Option<SpecTransform>) {
    let Some(t) = t else {
        out.push_str("none");
        return;
    };
    match t {
        SpecTransform::Translate(x, y, z) => {
            push_length(out, x);
            if z.is_some() || *y != SpecLength::ZERO {
                out.push(' ');
                push_length(out, y);
            }
            if let Some(z) = z {
                out.push(' ');
                push_length(out, z);
            }
        }
        SpecTransform::Scale(x, y, z) => {
            push_f32(out, *x);
            if z.is_some() || x != y {
                out.push(' ');
                push_f32(out, *y);
            }
            if let Some(z) = z {
                out.push(' ');
                push_f32(out, *z);
            }
        }
        SpecTransform::Rotate(a) => push_angle(out, a),
        SpecTransform::Rotate3d(x, y, z, a) => {
            let _ = write!(out, "");
            push_f32(out, *x);
            out.push(' ');
            push_f32(out, *y);
            out.push(' ');
            push_f32(out, *z);
            out.push(' ');
            push_angle(out, a);
        }
        other => push_transform_function(out, other),
    }
}

fn push_filter(out: &mut String, f: &SpecFilter) {
    let amount = |out: &mut String, name: &str, v: f32| {
        out.push_str(name);
        out.push('(');
        push_f32(out, v);
        out.push(')');
    };
    match f {
        SpecFilter::Blur(l) => {
            out.push_str("blur(");
            push_length(out, l);
            out.push(')');
        }
        SpecFilter::Brightness(v) => amount(out, "brightness", *v),
        SpecFilter::Contrast(v) => amount(out, "contrast", *v),
        SpecFilter::DropShadow(s) => {
            out.push_str("drop-shadow(");
            push_shadow(out, s, false);
            out.push(')');
        }
        SpecFilter::Grayscale(v) => amount(out, "grayscale", *v),
        SpecFilter::HueRotate(a) => {
            out.push_str("hue-rotate(");
            push_angle(out, a);
            out.push(')');
        }
        SpecFilter::Invert(v) => amount(out, "invert", *v),
        SpecFilter::Opacity(v) => amount(out, "opacity", *v),
        SpecFilter::Saturate(v) => amount(out, "saturate", *v),
        SpecFilter::Sepia(v) => amount(out, "sepia", *v),
        SpecFilter::Url(u) => push_url(out, u),
    }
}

// ---------------------------------------------------------------------------
// Grid
// ---------------------------------------------------------------------------

fn push_line_names(out: &mut String, names: &[Arc<str>]) {
    out.push('[');
    push_sep(out, names, " ", |o, n| push_ident(o, n));
    out.push(']');
}

fn push_breadth(out: &mut String, b: &SpecBreadth) {
    match b {
        SpecBreadth::Length(l) => push_length(out, l),
        SpecBreadth::Fr(v) => dimension(out, *v, "fr"),
        SpecBreadth::MinContent => out.push_str("min-content"),
        SpecBreadth::MaxContent => out.push_str("max-content"),
        SpecBreadth::Auto => out.push_str("auto"),
    }
}

pub(crate) fn push_track_size(out: &mut String, t: &SpecTrackSize) {
    match t {
        SpecTrackSize::Breadth(b) => push_breadth(out, b),
        SpecTrackSize::MinMax(a, b) => {
            out.push_str("minmax(");
            push_breadth(out, a);
            out.push_str(", ");
            push_breadth(out, b);
            out.push(')');
        }
        SpecTrackSize::FitContent(l) => {
            out.push_str("fit-content(");
            push_length(out, l);
            out.push(')');
        }
    }
}

fn push_track_items(out: &mut String, items: &[SpecTrackItem]) {
    push_sep(out, items, " ", |o, it| match it {
        SpecTrackItem::LineNames(n) => push_line_names(o, n),
        SpecTrackItem::Track(t) => push_track_size(o, t),
        SpecTrackItem::Repeat(count, inner) => {
            o.push_str("repeat(");
            match count {
                RepeatCount::Count(n) => {
                    let _ = write!(o, "{n}");
                }
                RepeatCount::AutoFill => o.push_str("auto-fill"),
                RepeatCount::AutoFit => o.push_str("auto-fit"),
            }
            o.push_str(", ");
            push_track_items(o, inner);
            o.push(')');
        }
    });
}

pub(crate) fn push_grid_template(out: &mut String, t: &SpecGridTemplate) {
    match t {
        SpecGridTemplate::None => out.push_str("none"),
        SpecGridTemplate::Tracks(items) => push_track_items(out, items),
        SpecGridTemplate::Subgrid(names) => {
            out.push_str("subgrid");
            for n in names {
                out.push(' ');
                match n {
                    SubgridLineNames::Names(names) => push_line_names(out, names),
                    SubgridLineNames::AutoFill(lists) => {
                        out.push_str("repeat(auto-fill,");
                        for l in lists {
                            out.push(' ');
                            push_line_names(out, l);
                        }
                        out.push(')');
                    }
                }
            }
        }
    }
}

pub(crate) fn push_grid_areas(out: &mut String, a: &Option<GridTemplateAreas>) {
    let Some(rows) = a else {
        out.push_str("none");
        return;
    };
    push_sep(out, rows, " ", |o, row| {
        let mut s = String::new();
        push_sep(&mut s, row, " ", |s, cell| match cell {
            Some(n) => s.push_str(n),
            None => s.push('.'),
        });
        push_string(o, &s);
    });
}

pub(crate) fn push_grid_line(out: &mut String, l: &GridLine) {
    match l {
        GridLine::Auto => out.push_str("auto"),
        GridLine::Line(0, Some(name)) => push_ident(out, name),
        GridLine::Line(n, name) => {
            let _ = write!(out, "{n}");
            if let Some(name) = name {
                out.push(' ');
                push_ident(out, name);
            }
        }
        GridLine::Span(n, name) => {
            out.push_str("span");
            if *n != 1 || name.is_none() {
                let _ = write!(out, " {n}");
            }
            if let Some(name) = name {
                out.push(' ');
                push_ident(out, name);
            }
        }
    }
}

fn push_align(out: &mut String, a: Align, safe: bool) {
    if safe {
        out.push_str("safe ");
    }
    out.push_str(a.as_css());
}

// ---------------------------------------------------------------------------
// Generated content
// ---------------------------------------------------------------------------

fn push_list_style_type(out: &mut String, t: &ListStyleType) {
    match t {
        ListStyleType::String(s) => push_string(out, s),
        ListStyleType::Other(n) => push_ident(out, n),
        other => out.push_str(other.keyword().unwrap_or("disc")),
    }
}

fn push_content_item(out: &mut String, it: &SpecContentItem) {
    match it {
        SpecContentItem::Image(i) => push_image(out, i),
        SpecContentItem::Plain(p) => match p {
            ContentItem::String(s) => push_string(out, s),
            ContentItem::Attr(a) => {
                out.push_str("attr(");
                push_ident(out, a);
                out.push(')');
            }
            ContentItem::Counter(n, style) => {
                out.push_str("counter(");
                push_ident(out, n);
                if *style != ListStyleType::Decimal {
                    out.push_str(", ");
                    push_list_style_type(out, style);
                }
                out.push(')');
            }
            ContentItem::Counters(n, sep, style) => {
                out.push_str("counters(");
                push_ident(out, n);
                out.push_str(", ");
                push_string(out, sep);
                if *style != ListStyleType::Decimal {
                    out.push_str(", ");
                    push_list_style_type(out, style);
                }
                out.push(')');
            }
            ContentItem::OpenQuote => out.push_str("open-quote"),
            ContentItem::CloseQuote => out.push_str("close-quote"),
            ContentItem::NoOpenQuote => out.push_str("no-open-quote"),
            ContentItem::NoCloseQuote => out.push_str("no-close-quote"),
            ContentItem::Image(_) => {}
        },
    }
}

fn push_counters(out: &mut String, list: &[SpecCounter]) {
    if list.is_empty() {
        out.push_str("none");
    }
    push_sep(out, list, " ", |o, c| {
        if c.reversed {
            o.push_str("reversed(");
            push_ident(o, &c.name);
            o.push(')');
        } else {
            push_ident(o, &c.name);
        }
        if let Some(v) = &c.value {
            o.push(' ');
            push_number_value(o, v);
        }
    });
}

// ---------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------

fn push_shape_radius(out: &mut String, r: &SpecRadius) {
    match r {
        SpecRadius::Length(l) => push_length(out, l),
        SpecRadius::ClosestSide => out.push_str("closest-side"),
        SpecRadius::FarthestSide => out.push_str("farthest-side"),
    }
}

fn push_path_data(out: &mut String, commands: &[PathCommand]) {
    let mut d = String::new();
    for (k, c) in commands.iter().enumerate() {
        if k > 0 {
            d.push(' ');
        }
        let nums: &[f32] = match c {
            PathCommand::MoveTo(x, y) => {
                d.push_str("M ");
                &[*x, *y][..]
            }
            PathCommand::LineTo(x, y) => {
                d.push_str("L ");
                &[*x, *y][..]
            }
            PathCommand::QuadTo(a, b, c, e) => {
                d.push_str("Q ");
                &[*a, *b, *c, *e][..]
            }
            PathCommand::CubicTo(a, b, c, e, f, g) => {
                d.push_str("C ");
                &[*a, *b, *c, *e, *f, *g][..]
            }
            PathCommand::Close => {
                d.push('Z');
                &[][..]
            }
        };
        push_sep(&mut d, nums, " ", |o, v| push_f32(o, *v));
    }
    push_string(out, &d);
}

fn push_shape(out: &mut String, s: &SpecShape) {
    match s {
        SpecShape::Inset { offsets, radii } => {
            out.push_str("inset(");
            push_four(out, offsets, push_length);
            if let Some(r) = radii {
                out.push_str(" round ");
                let h = [&r[0].0, &r[1].0, &r[2].0, &r[3].0];
                let v = [&r[0].1, &r[1].1, &r[2].1, &r[3].1];
                push_four(out, &h, |o, l| push_length(o, l));
                if h != v {
                    out.push_str(" / ");
                    push_four(out, &v, |o, l| push_length(o, l));
                }
            }
            out.push(')');
        }
        SpecShape::Circle { radius, position } => {
            out.push_str("circle(");
            push_shape_radius(out, radius);
            out.push_str(" at ");
            push_pair(out, &position.x, &position.y);
            out.push(')');
        }
        SpecShape::Ellipse { rx, ry, position } => {
            out.push_str("ellipse(");
            push_shape_radius(out, rx);
            out.push(' ');
            push_shape_radius(out, ry);
            out.push_str(" at ");
            push_pair(out, &position.x, &position.y);
            out.push(')');
        }
        SpecShape::Polygon { fill_rule, points } => {
            out.push_str("polygon(");
            if *fill_rule == FillRule::EvenOdd {
                out.push_str("evenodd, ");
            }
            push_sep(out, points, ", ", |o, (x, y)| push_pair(o, x, y));
            out.push(')');
        }
        SpecShape::Path {
            fill_rule,
            commands,
        } => {
            out.push_str("path(");
            if *fill_rule == FillRule::EvenOdd {
                out.push_str("evenodd, ");
            }
            push_path_data(out, commands);
            out.push(')');
        }
    }
}

/// Four values of a box shorthand, collapsed as far as they repeat
/// (CSS Box 4 §6: top right bottom left).
pub(crate) fn push_four<T: PartialEq>(
    out: &mut String,
    v: &[T; 4],
    mut f: impl FnMut(&mut String, &T),
) {
    let [top, right, bottom, left] = v;
    f(out, top);
    if top == bottom && right == left && top == right {
        return;
    }
    out.push(' ');
    f(out, right);
    if top == bottom && right == left {
        return;
    }
    out.push(' ');
    f(out, bottom);
    if right == left {
        return;
    }
    out.push(' ');
    f(out, left);
}

// ---------------------------------------------------------------------------
// Border images
// ---------------------------------------------------------------------------

fn push_bi_width(out: &mut String, w: &SpecBiWidth) {
    match w {
        SpecBiWidth::Number(n) => push_number_value(out, n),
        SpecBiWidth::Length(l) => push_length(out, l),
        SpecBiWidth::Auto => out.push_str("auto"),
    }
}

fn push_bi_outset(out: &mut String, w: &SpecBiOutset) {
    match w {
        SpecBiOutset::Number(n) => push_number_value(out, n),
        SpecBiOutset::Length(l) => push_length(out, l),
    }
}

// ---------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------

pub(crate) fn push_display(out: &mut String, d: &Display) {
    use DisplayInside as In;
    use DisplayOutside as Out;
    match d {
        Display::None => out.push_str("none"),
        Display::Contents => out.push_str("contents"),
        Display::Internal(i) => out.push_str(i.as_css()),
        Display::Normal {
            outside,
            inside,
            list_item,
        } => {
            let single = match (outside, inside, list_item) {
                (Out::Block, In::Flow, false) => Some("block"),
                (Out::Inline, In::Flow, false) => Some("inline"),
                (Out::Inline, In::FlowRoot, false) => Some("inline-block"),
                (Out::Block, In::Flow, true) => Some("list-item"),
                (Out::Block, In::FlowRoot, false) => Some("flow-root"),
                (Out::Block, In::Flex, false) => Some("flex"),
                (Out::Inline, In::Flex, false) => Some("inline-flex"),
                (Out::Block, In::Grid, false) => Some("grid"),
                (Out::Inline, In::Grid, false) => Some("inline-grid"),
                (Out::Block, In::Table, false) => Some("table"),
                (Out::Inline, In::Table, false) => Some("inline-table"),
                (Out::Inline, In::Ruby, false) => Some("ruby"),
                (Out::RunIn, In::Flow, false) => Some("run-in"),
                _ => None,
            };
            match single {
                Some(k) => out.push_str(k),
                None => {
                    out.push_str(outside.as_css());
                    if !(*inside == In::Flow && *list_item) {
                        out.push(' ');
                        out.push_str(inside.as_css());
                    }
                    if *list_item {
                        out.push_str(" list-item");
                    }
                }
            }
        }
    }
}

fn push_decoration_line(out: &mut String, l: TextDecorationLine) {
    if l.is_none() && l.0 & TextDecorationLine::BLINK.0 == 0 {
        out.push_str("none");
        return;
    }
    let mut first = true;
    for (bit, name) in [
        (TextDecorationLine::UNDERLINE, "underline"),
        (TextDecorationLine::OVERLINE, "overline"),
        (TextDecorationLine::LINE_THROUGH, "line-through"),
        (TextDecorationLine::BLINK, "blink"),
    ] {
        if l.contains(bit) {
            if !first {
                out.push(' ');
            }
            first = false;
            out.push_str(name);
        }
    }
}

fn push_font_style(out: &mut String, s: FontStyle) {
    out.push_str(match s {
        FontStyle::Normal => "normal",
        FontStyle::Italic => "italic",
        FontStyle::Oblique => "oblique",
    });
}

fn push_size(out: &mut String, s: &SizeValue) {
    match s {
        SizeValue::Auto => out.push_str("auto"),
        SizeValue::None => out.push_str("none"),
        SizeValue::Length(l) => push_length(out, l),
        SizeValue::MinContent => out.push_str("min-content"),
        SizeValue::MaxContent => out.push_str("max-content"),
        SizeValue::Content => out.push_str("content"),
        SizeValue::FitContent(None) => out.push_str("fit-content"),
        SizeValue::FitContent(Some(l)) => {
            out.push_str("fit-content(");
            push_length(out, l);
            out.push(')');
        }
        SizeValue::Stretch => out.push_str("stretch"),
    }
}

// ---------------------------------------------------------------------------
// The exhaustive match
// ---------------------------------------------------------------------------

/// Serialize a specified longhand value. Returns `None` for
/// [`Specified::Unstored`], which carries no value (the declaration block
/// keeps its component values instead).
pub(crate) fn serialize(v: &Specified) -> Option<String> {
    let mut out = String::new();
    push_specified(&mut out, v)?;
    Some(out)
}

fn push_specified(out: &mut String, v: &Specified) -> Option<()> {
    use Specified as S;
    match v {
        S::Unstored => return None,
        S::Color(c) => push_color(out, c),
        S::AutoColor(c) => match c {
            Some(c) => push_color(out, c),
            None => out.push_str("auto"),
        },
        S::Length(l) => push_length(out, l),
        S::LengthOrAuto(l) => push_opt_length(out, l, "auto"),
        S::LengthOrNormal(l) => push_opt_length(out, l, "normal"),
        S::Size(s) => push_size(out, s),
        S::Number(n) => push_number_value(out, n),
        S::NumberOrPercent(n) => push_number_or_percent(out, n),
        S::Integer(n) => push_number_value(out, n),
        S::IntegerOrAuto(n) => match n {
            Some(n) => push_number_value(out, n),
            None => out.push_str("auto"),
        },
        S::Display(d) => push_display(out, d),
        S::FontFamily(f) => push_sep(out, f, ", ", push_family),
        S::FontSize(s) => push_font_size(out, s),
        S::FontWeight(w) => push_font_weight(out, w),
        S::FontStretch(p) => push_font_stretch(out, *p),
        S::FontStyle(s) => push_font_style(out, *s),
        S::LineHeight(h) => push_line_height(out, h),
        S::Shadows(list) => {
            // `box-shadow` and `text-shadow` differ only in the spread.
            push_shadows(out, list, true);
        }
        S::Transform(list) => {
            if list.is_empty() {
                out.push_str("none");
            }
            push_sep(out, list, " ", push_transform_function);
        }
        S::IndividualTransform(t) => push_individual_transform(out, t),
        S::Pair(a, b) => push_pair(out, a, b),
        S::Filters(list) => {
            if list.is_empty() {
                out.push_str("none");
            }
            push_sep(out, list, " ", push_filter);
        }
        S::Images(list) => push_sep(out, list, ", ", push_image_or_none),
        S::Image(i) => push_image_or_none(out, i),
        S::LengthList(list) => push_sep(out, list, ", ", push_length),
        S::BgSizes(list) => push_sep(out, list, ", ", |o, s| match s {
            SpecBgSize::Cover => o.push_str("cover"),
            SpecBgSize::Contain => o.push_str("contain"),
            SpecBgSize::Explicit(a, b) => {
                push_opt_length(o, a, "auto");
                if b.is_some() {
                    o.push(' ');
                    push_opt_length(o, b, "auto");
                }
            }
        }),
        S::Repeats(list) => push_sep(out, list, ", ", |o, (x, y)| match (x, y) {
            (BackgroundRepeatKeyword::Repeat, BackgroundRepeatKeyword::NoRepeat) => {
                o.push_str("repeat-x")
            }
            (BackgroundRepeatKeyword::NoRepeat, BackgroundRepeatKeyword::Repeat) => {
                o.push_str("repeat-y")
            }
            (x, y) if x == y => o.push_str(x.as_css()),
            (x, y) => {
                o.push_str(x.as_css());
                o.push(' ');
                o.push_str(y.as_css());
            }
        }),
        S::Attachments(list) => push_sep(out, list, ", ", |o, a| o.push_str(a.as_css())),
        S::Boxes(list) => push_sep(out, list, ", ", |o, b| o.push_str(b.as_css())),
        S::Content(c) => match c {
            SpecContent::Normal => out.push_str("normal"),
            SpecContent::None => out.push_str("none"),
            SpecContent::Items(items) => push_sep(out, items, " ", push_content_item),
        },
        S::Counters(c) => push_counters(out, c),
        S::Quotes(q) => match q {
            None => out.push_str("auto"),
            Some(pairs) if pairs.is_empty() => out.push_str("none"),
            Some(pairs) => push_sep(out, pairs, " ", |o, (a, b)| {
                push_string(o, a);
                o.push(' ');
                push_string(o, b);
            }),
        },
        S::DecorationLine(l) => push_decoration_line(out, *l),
        S::DecorationThickness(t) => push_opt_length(out, t, "auto"),
        S::Align(a) => push_align(out, *a, false),
        S::SafeAlign(a) => push_align(out, *a, true),
        S::GridTemplate(t) => push_grid_template(out, t),
        S::TrackSizes(t) => push_sep(out, t, " ", push_track_size),
        S::GridLine(l) => push_grid_line(out, l),
        S::GridAreas(a) => push_grid_areas(out, a),
        S::GridAutoFlow(f) => {
            out.push_str(if f.column { "column" } else { "row" });
            if f.dense {
                out.push_str(" dense");
            }
        }
        S::Cursor(c) => out.push_str(c.as_css()),
        S::ListStyleType(t) => push_list_style_type(out, t),
        S::AspectRatio(auto, ratio) => {
            if *auto {
                out.push_str("auto");
            }
            if let Some((a, b)) = ratio {
                if *auto {
                    out.push(' ');
                }
                push_f32(out, *a);
                out.push_str(" / ");
                push_f32(out, *b);
            }
        }
        S::VerticalAlign(v) => match v {
            SpecVerticalAlign::Keyword(k) => out.push_str(k.keyword().unwrap_or("baseline")),
            SpecVerticalAlign::Length(l) => push_length(out, l),
        },
        S::BorderSpacing(h, v) => {
            push_length(out, h);
            if h != v {
                out.push(' ');
                push_length(out, v);
            }
        }
        S::Radius(h, v) => {
            push_length(out, h);
            if h != v {
                out.push(' ');
                push_length(out, v);
            }
        }
        S::Contain(paint, layout) => match (layout, paint) {
            (false, false) => out.push_str("none"),
            (true, false) => out.push_str("layout"),
            (false, true) => out.push_str("paint"),
            (true, true) => out.push_str("layout paint"),
        },
        S::ColorScheme(c) => {
            if !c.light && !c.dark {
                out.push_str("normal");
            } else {
                let mut parts: Vec<&str> = Vec::new();
                if c.light {
                    parts.push("light");
                }
                if c.dark {
                    parts.push("dark");
                }
                if c.only {
                    parts.push("only");
                }
                out.push_str(&parts.join(" "));
            }
        }
        S::TabSize(t) => match t {
            TabSizeValue::Spaces(n) => push_number_value(out, n),
            TabSizeValue::Length(l) => push_length(out, l),
        },
        S::LineWidth(l) => push_length(out, l),
        S::Position(p) => out.push_str(p.as_css()),
        S::Float(f) => out.push_str(f.as_css()),
        S::Clear(c) => out.push_str(c.as_css()),
        S::Overflow(o) => out.push_str(o.as_css()),
        S::Visibility(v) => out.push_str(v.as_css()),
        S::BoxSizing(b) => out.push_str(b.as_css()),
        S::LineStyle(l) => out.push_str(l.as_css()),
        S::OutlineStyle(o) => out.push_str(o.as_css()),
        S::TextAlign(t) => out.push_str(t.as_css()),
        S::TextAlignCenterOrInherit => out.push_str("-internal-center-or-inherit"),
        S::WhiteSpaceCollapse(w) => out.push_str(w.as_css()),
        S::TextWrapMode(w) => out.push_str(w.as_css()),
        S::TextTransform(t) => out.push_str(t.as_css()),
        S::Direction(d) => out.push_str(d.as_css()),
        S::WritingMode(w) => out.push_str(w.as_css()),
        S::WordBreak(w) => out.push_str(w.as_css()),
        S::OverflowWrap(w) => out.push_str(w.as_css()),
        S::PointerEvents(p) => out.push_str(p.as_css()),
        S::ListStylePosition(p) => out.push_str(p.as_css()),
        S::BorderCollapse(b) => out.push_str(b.as_css()),
        S::CaptionSide(c) => out.push_str(c.as_css()),
        S::EmptyCells(e) => out.push_str(e.as_css()),
        S::ImageRendering(i) => out.push_str(i.as_css()),
        S::TextDecorationStyle(t) => out.push_str(t.as_css()),
        S::UnicodeBidi(u) => out.push_str(u.as_css()),
        S::TextOverflow(t) => out.push_str(t.as_css()),
        S::FlexDirection(f) => out.push_str(f.as_css()),
        S::FlexWrap(f) => out.push_str(f.as_css()),
        S::BlendMode(b) => out.push_str(b.as_css()),
        S::Isolation(i) => out.push_str(if *i { "isolate" } else { "auto" }),
        S::ObjectFit(o) => out.push_str(o.as_css()),
        S::UserSelect(u) => out.push_str(u.as_css()),
        S::TableLayout(t) => out.push_str(t.as_css()),
        S::FontVariantCaps(c) => out.push_str(match c {
            crate::computed::FontVariantCaps::Normal => "normal",
            crate::computed::FontVariantCaps::SmallCaps => "small-caps",
        }),
        S::Appearance(a) => out.push_str(a.as_css()),
        S::ClipRect(r) => match r {
            None => out.push_str("auto"),
            Some(sides) => {
                out.push_str("rect(");
                push_sep(out, sides, ", ", |o, s| push_opt_length(o, s, "auto"));
                out.push(')');
            }
        },
        S::ClipPath(c) => match c {
            SpecClipPath::None => out.push_str("none"),
            SpecClipPath::Url(u) => push_url(out, u),
            SpecClipPath::Shape(shape, reference) => {
                if let Some(s) = shape {
                    push_shape(out, s);
                }
                // A bare geometry box is the only value without a shape;
                // `border-box` is the default next to a shape.
                if shape.is_none() || *reference != GeometryBox::BorderBox {
                    if shape.is_some() {
                        out.push(' ');
                    }
                    out.push_str(reference.as_css());
                }
            }
        },
        S::BorderImageSlice(v, fill) => {
            push_four(out, v, push_number_or_percent);
            if *fill {
                out.push_str(" fill");
            }
        }
        S::BorderImageWidth(v) => push_four(out, v, push_bi_width),
        S::BorderImageOutset(v) => push_four(out, v, push_bi_outset),
        S::BorderImageRepeat(h, v) => {
            out.push_str(h.as_css());
            if h != v {
                out.push(' ');
                out.push_str(v.as_css());
            }
        }
        S::UnderlinePosition(p) => {
            let mut parts: Vec<&str> = Vec::new();
            if p.from_font {
                parts.push("from-font");
            }
            if p.under {
                parts.push("under");
            }
            match p.side {
                Some(false) => parts.push("left"),
                Some(true) => parts.push("right"),
                None => {}
            }
            if parts.is_empty() {
                out.push_str("auto");
            } else {
                out.push_str(&parts.join(" "));
            }
        }
        S::SkipInk(s) => out.push_str(s.as_css()),
        S::BoxDecorationBreak(b) => out.push_str(b.as_css()),
    }
    Some(())
}
