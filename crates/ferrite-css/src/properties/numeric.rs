//! Numeric values (CSS Values & Units 4): `<number>`, `<integer>`,
//! `<percentage>`, `<length>` (§6), `<angle>`, `<time>`, `<frequency>`,
//! `<resolution>` (§7), `<flex>` (CSS Grid §7.2.4), and the mathematical
//! functions of §10 (`calc()`, `min()`, `max()`, `clamp()`, `round()`,
//! `mod()`, `rem()`, `abs()`, `sign()`, trigonometric and exponential
//! functions, numeric constants).
//!
//! Math functions are type-checked while parsing (§10.7) and folded to a
//! single value when they contain no relative lengths and no percentages.
//! Otherwise they are kept as a [`CalcNode`] tree and resolved at
//! computed-value time ([`CalcNode::eval`]), or turned into a
//! [`CalcExpr`] for layout when percentages remain ([`CalcNode::to_expr`]).

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::ParseCx;
use super::input::{Input, PResult, ParseError};
use crate::syntax::{BlockKind, ComponentValue, Token};
use crate::values::{CalcExpr, LengthPercentage, MathFunction, RoundingStrategy};

/// Largest magnitude a computed length may have, in px. Infinite and huge
/// results are clamped here (CSS Values 4 §10.9: "clamp to the range
/// supported by the UA") so layout arithmetic stays finite.
pub(crate) const MAX_LENGTH: f32 = 33_554_428.0;

/// Maximum nesting of math functions and parentheses.
const MAX_CALC_DEPTH: usize = 32;
/// Maximum number of nodes in one math expression.
const MAX_CALC_NODES: usize = 1024;

/// Length units kept until computed-value time. Absolute units are
/// converted to px while parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LengthUnit {
    Px,
    Em,
    Rem,
    Ex,
    Rex,
    Ch,
    Rch,
    Cap,
    Rcap,
    Ic,
    Ric,
    Lh,
    Rlh,
    Vw,
    Vh,
    Vi,
    Vb,
    Vmin,
    Vmax,
}

impl LengthUnit {
    /// The unit's CSS name.
    pub(crate) fn as_css(self) -> &'static str {
        match self {
            LengthUnit::Px => "px",
            LengthUnit::Em => "em",
            LengthUnit::Rem => "rem",
            LengthUnit::Ex => "ex",
            LengthUnit::Rex => "rex",
            LengthUnit::Ch => "ch",
            LengthUnit::Rch => "rch",
            LengthUnit::Cap => "cap",
            LengthUnit::Rcap => "rcap",
            LengthUnit::Ic => "ic",
            LengthUnit::Ric => "ric",
            LengthUnit::Lh => "lh",
            LengthUnit::Rlh => "rlh",
            LengthUnit::Vw => "vw",
            LengthUnit::Vh => "vh",
            LengthUnit::Vi => "vi",
            LengthUnit::Vb => "vb",
            LengthUnit::Vmin => "vmin",
            LengthUnit::Vmax => "vmax",
        }
    }
}

/// `(unit, px factor or relative unit)`. Viewport variants (`sv*`, `lv*`,
/// `dv*`) all resolve against the one desktop viewport (CSS Values 4
/// §6.1.2: without dynamic UI the small, large and dynamic viewports are
/// the same). Container query units (§6.1.3 of CSS Conditional 5) fall
/// back to the small viewport, as specified when no eligible container
/// exists; container queries themselves are not supported.
const LENGTH_UNITS: &[(&str, f32, LengthUnit)] = &[
    ("px", 1.0, LengthUnit::Px),
    ("em", 1.0, LengthUnit::Em),
    ("rem", 1.0, LengthUnit::Rem),
    ("%", 1.0, LengthUnit::Px), // never matched: percentages are their own token
    ("vw", 1.0, LengthUnit::Vw),
    ("vh", 1.0, LengthUnit::Vh),
    ("pt", 4.0 / 3.0, LengthUnit::Px),
    ("ex", 1.0, LengthUnit::Ex),
    ("ch", 1.0, LengthUnit::Ch),
    ("vmin", 1.0, LengthUnit::Vmin),
    ("vmax", 1.0, LengthUnit::Vmax),
    ("cm", 96.0 / 2.54, LengthUnit::Px),
    ("mm", 96.0 / 25.4, LengthUnit::Px),
    ("q", 96.0 / 101.6, LengthUnit::Px),
    ("in", 96.0, LengthUnit::Px),
    ("pc", 16.0, LengthUnit::Px),
    ("rex", 1.0, LengthUnit::Rex),
    ("rch", 1.0, LengthUnit::Rch),
    ("cap", 1.0, LengthUnit::Cap),
    ("rcap", 1.0, LengthUnit::Rcap),
    ("ic", 1.0, LengthUnit::Ic),
    ("ric", 1.0, LengthUnit::Ric),
    ("lh", 1.0, LengthUnit::Lh),
    ("rlh", 1.0, LengthUnit::Rlh),
    ("vi", 1.0, LengthUnit::Vi),
    ("vb", 1.0, LengthUnit::Vb),
    ("svw", 1.0, LengthUnit::Vw),
    ("svh", 1.0, LengthUnit::Vh),
    ("svi", 1.0, LengthUnit::Vi),
    ("svb", 1.0, LengthUnit::Vb),
    ("svmin", 1.0, LengthUnit::Vmin),
    ("svmax", 1.0, LengthUnit::Vmax),
    ("lvw", 1.0, LengthUnit::Vw),
    ("lvh", 1.0, LengthUnit::Vh),
    ("lvi", 1.0, LengthUnit::Vi),
    ("lvb", 1.0, LengthUnit::Vb),
    ("lvmin", 1.0, LengthUnit::Vmin),
    ("lvmax", 1.0, LengthUnit::Vmax),
    ("dvw", 1.0, LengthUnit::Vw),
    ("dvh", 1.0, LengthUnit::Vh),
    ("dvi", 1.0, LengthUnit::Vi),
    ("dvb", 1.0, LengthUnit::Vb),
    ("dvmin", 1.0, LengthUnit::Vmin),
    ("dvmax", 1.0, LengthUnit::Vmax),
];

const CONTAINER_UNITS: &[(&str, LengthUnit)] = &[
    ("cqw", LengthUnit::Vw),
    ("cqh", LengthUnit::Vh),
    ("cqi", LengthUnit::Vi),
    ("cqb", LengthUnit::Vb),
    ("cqmin", LengthUnit::Vmin),
    ("cqmax", LengthUnit::Vmax),
];

pub(crate) fn length_unit(unit: &str) -> Option<(f32, LengthUnit)> {
    if let Some(&(_, f, u)) = LENGTH_UNITS
        .iter()
        .find(|(n, _, _)| unit.eq_ignore_ascii_case(n))
    {
        return Some((f, u));
    }
    let &(name, u) = CONTAINER_UNITS
        .iter()
        .find(|(n, _)| unit.eq_ignore_ascii_case(n))?;
    report(
        CompatArea::Css,
        "container query length units",
        &format!("{name} resolved against the small viewport"),
    );
    Some((1.0, u))
}

/// Base dimensions of CSS Values 4 §10.7.1 (`percent` is the last slot of
/// [`CalcType`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dim {
    Length = 0,
    Angle = 1,
    Time = 2,
    Frequency = 3,
    Resolution = 4,
    Flex = 5,
}

const PERCENT_SLOT: usize = 6;

/// A math-expression type (§10.7.1): exponents of each base type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct CalcType([i8; 7]);

impl CalcType {
    const NUMBER: CalcType = CalcType([0; 7]);

    fn of(dim: Dim) -> Self {
        let mut t = [0; 7];
        t[dim as usize] = 1;
        CalcType(t)
    }

    fn percent() -> Self {
        let mut t = [0; 7];
        t[PERCENT_SLOT] = 1;
        CalcType(t)
    }

    fn is_number(self) -> bool {
        self == Self::NUMBER
    }

    fn mul(self, o: CalcType) -> Option<CalcType> {
        let mut t = self.0;
        for (a, b) in t.iter_mut().zip(o.0) {
            *a = a.checked_add(b)?;
            if a.abs() > 8 {
                return None;
            }
        }
        Some(CalcType(t))
    }

    fn inv(self) -> CalcType {
        let mut t = self.0;
        for a in &mut t {
            *a = -*a;
        }
        CalcType(t)
    }
}

/// How percentages behave inside a math function (§10.7.2 "percent hint").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PctMode {
    /// Percentages are not allowed.
    Forbidden,
    /// Percentages resolve against the context's base type (e.g.
    /// `<length-percentage>`): typed as that dimension.
    Resolves,
    /// `<number> | <percentage>`-style contexts: a percentage is its own
    /// type.
    Separate,
}

/// Trigonometric functions of §10.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrigFn {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
}

/// A parsed, type-checked math expression. Angles are in degrees, times
/// in seconds, frequencies in Hz, resolutions in dppx, flex in fr. Trig
/// arguments are converted to radians while parsing and inverse-trig
/// results back to degrees, so evaluation needs no type information.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CalcNode {
    Number(f32),
    /// 0–100 scale.
    Percent(f32),
    Length(f32, LengthUnit),
    /// Canonical value of a non-length dimension.
    Dimension(f32),
    Sum(Vec<CalcNode>),
    Product(Vec<CalcNode>),
    Negate(Box<CalcNode>),
    Invert(Box<CalcNode>),
    Min(Vec<CalcNode>),
    Max(Vec<CalcNode>),
    Clamp(Option<Box<CalcNode>>, Box<CalcNode>, Option<Box<CalcNode>>),
    Round(RoundingStrategy, Box<CalcNode>, Box<CalcNode>),
    Mod(Box<CalcNode>, Box<CalcNode>),
    Rem(Box<CalcNode>, Box<CalcNode>),
    Abs(Box<CalcNode>),
    Sign(Box<CalcNode>),
    Hypot(Vec<CalcNode>),
    Trig(TrigFn, Box<CalcNode>),
    /// Result in radians.
    Atan2(Box<CalcNode>, Box<CalcNode>),
    Pow(Box<CalcNode>, Box<CalcNode>),
    Sqrt(Box<CalcNode>),
    Log(Box<CalcNode>, Option<Box<CalcNode>>),
    Exp(Box<CalcNode>),
}

/// Resolves relative length units to px at computed-value time.
pub(crate) trait UnitResolver {
    /// px per one `unit` (never called for `Px`).
    fn px_per(&self, unit: LengthUnit) -> f32;
}

/// A resolver for contexts without relative units (folding at parse time).
pub(crate) struct NoRelativeUnits;

impl UnitResolver for NoRelativeUnits {
    fn px_per(&self, _unit: LengthUnit) -> f32 {
        0.0
    }
}

pub(crate) fn resolve_length(value: f32, unit: LengthUnit, r: &dyn UnitResolver) -> f32 {
    match unit {
        LengthUnit::Px => value,
        u => value * r.px_per(u),
    }
}

impl CalcNode {
    fn count(&self) -> usize {
        let mut n = 0;
        self.visit(&mut |_| n += 1);
        n
    }

    fn visit(&self, f: &mut dyn FnMut(&CalcNode)) {
        f(self);
        match self {
            CalcNode::Number(_)
            | CalcNode::Percent(_)
            | CalcNode::Length(..)
            | CalcNode::Dimension(_) => {}
            CalcNode::Sum(v)
            | CalcNode::Product(v)
            | CalcNode::Min(v)
            | CalcNode::Max(v)
            | CalcNode::Hypot(v) => v.iter().for_each(|c| c.visit(f)),
            CalcNode::Negate(a)
            | CalcNode::Invert(a)
            | CalcNode::Abs(a)
            | CalcNode::Sign(a)
            | CalcNode::Trig(_, a)
            | CalcNode::Sqrt(a)
            | CalcNode::Exp(a) => a.visit(f),
            CalcNode::Round(_, a, b)
            | CalcNode::Mod(a, b)
            | CalcNode::Rem(a, b)
            | CalcNode::Atan2(a, b)
            | CalcNode::Pow(a, b) => {
                a.visit(f);
                b.visit(f);
            }
            CalcNode::Clamp(a, b, c) => {
                if let Some(a) = a {
                    a.visit(f);
                }
                b.visit(f);
                if let Some(c) = c {
                    c.visit(f);
                }
            }
            CalcNode::Log(a, b) => {
                a.visit(f);
                if let Some(b) = b {
                    b.visit(f);
                }
            }
        }
    }

    pub(crate) fn has_percent(&self) -> bool {
        let mut found = false;
        self.visit(&mut |n| found |= matches!(n, CalcNode::Percent(_)));
        found
    }

    pub(crate) fn has_relative_units(&self) -> bool {
        let mut found = false;
        self.visit(&mut |n| found |= matches!(n, CalcNode::Length(_, u) if *u != LengthUnit::Px));
        found
    }

    /// Evaluate in canonical units, with percentages resolved against
    /// `pct_basis` (in the canonical unit of the context; 0 when absent).
    pub(crate) fn eval(&self, r: &dyn UnitResolver, pct_basis: f64) -> f64 {
        let ev = |n: &CalcNode| n.eval(r, pct_basis);
        match self {
            CalcNode::Number(v) | CalcNode::Dimension(v) => f64::from(*v),
            CalcNode::Percent(p) => f64::from(*p) / 100.0 * pct_basis,
            CalcNode::Length(v, u) => f64::from(resolve_length(*v, *u, r)),
            CalcNode::Sum(v) => v.iter().map(ev).sum(),
            CalcNode::Product(v) => v.iter().map(ev).product(),
            CalcNode::Negate(a) => -ev(a),
            CalcNode::Invert(a) => 1.0 / ev(a),
            CalcNode::Min(v) => v.iter().map(ev).fold(f64::INFINITY, nan_min),
            CalcNode::Max(v) => v.iter().map(ev).fold(f64::NEG_INFINITY, nan_max),
            CalcNode::Clamp(lo, v, hi) => {
                let mut x = ev(v);
                if let Some(hi) = hi {
                    x = nan_min(x, ev(hi));
                }
                if let Some(lo) = lo {
                    x = nan_max(x, ev(lo));
                }
                x
            }
            CalcNode::Round(s, a, b) => math_round(*s, ev(a), ev(b)),
            CalcNode::Mod(a, b) => math_mod(ev(a), ev(b)),
            CalcNode::Rem(a, b) => math_rem(ev(a), ev(b)),
            CalcNode::Abs(a) => ev(a).abs(),
            CalcNode::Sign(a) => math_sign(ev(a)),
            CalcNode::Hypot(v) => v.iter().map(|n| ev(n).powi(2)).sum::<f64>().sqrt(),
            CalcNode::Trig(f, a) => {
                let x = ev(a);
                match f {
                    TrigFn::Sin => x.sin(),
                    TrigFn::Cos => x.cos(),
                    TrigFn::Tan => x.tan(),
                    TrigFn::Asin => x.asin(),
                    TrigFn::Acos => x.acos(),
                    TrigFn::Atan => x.atan(),
                }
            }
            CalcNode::Atan2(a, b) => ev(a).atan2(ev(b)),
            CalcNode::Pow(a, b) => ev(a).powf(ev(b)),
            CalcNode::Sqrt(a) => ev(a).sqrt(),
            CalcNode::Log(a, b) => match b {
                Some(b) => ev(a).ln() / ev(b).ln(),
                None => ev(a).ln(),
            },
            CalcNode::Exp(a) => ev(a).exp(),
        }
    }

    /// Convert to a layout-time [`CalcExpr`]: lengths resolved to px,
    /// subtrees without percentages folded to constants.
    pub(crate) fn to_expr(&self, r: &dyn UnitResolver) -> CalcExpr {
        if !self.has_percent() {
            return CalcExpr::Px(finite(self.eval(r, 0.0)));
        }
        let ex = |n: &CalcNode| n.to_expr(r);
        let bx = |n: &CalcNode| Box::new(n.to_expr(r));
        match self {
            CalcNode::Percent(p) => CalcExpr::Percent(*p),
            CalcNode::Sum(v) => {
                let mut px = 0.0;
                let mut pct = 0.0;
                let mut rest = Vec::new();
                for e in v.iter().map(ex) {
                    match e {
                        CalcExpr::Px(x) => px += x,
                        CalcExpr::Percent(p) => pct += p,
                        other => rest.push(other),
                    }
                }
                if pct != 0.0 || rest.is_empty() {
                    rest.insert(0, CalcExpr::Percent(pct));
                }
                if px != 0.0 {
                    rest.push(CalcExpr::Px(px));
                }
                if rest.len() == 1 {
                    rest.pop().unwrap_or(CalcExpr::Px(0.0))
                } else {
                    CalcExpr::Sum(rest)
                }
            }
            CalcNode::Product(v) => {
                let mut k = 1.0f32;
                let mut rest: Vec<CalcExpr> = Vec::new();
                for e in v.iter().map(ex) {
                    match e {
                        CalcExpr::Px(x) => k *= x,
                        other => rest.push(other),
                    }
                }
                let mut it = rest.into_iter();
                let Some(first) = it.next() else {
                    return CalcExpr::Px(finite(f64::from(k)));
                };
                let prod = it.fold(first, |a, b| CalcExpr::Math(MathFunction::Mul, vec![a, b]));
                scale_expr(prod, k)
            }
            CalcNode::Negate(a) => scale_expr(ex(a), -1.0),
            CalcNode::Invert(a) => {
                CalcExpr::Math(MathFunction::Div, vec![CalcExpr::Px(1.0), ex(a)])
            }
            CalcNode::Min(v) => CalcExpr::Min(v.iter().map(ex).collect()),
            CalcNode::Max(v) => CalcExpr::Max(v.iter().map(ex).collect()),
            CalcNode::Clamp(lo, v, hi) => match (lo, hi) {
                (Some(lo), Some(hi)) => CalcExpr::Clamp(bx(lo), bx(v), bx(hi)),
                (Some(lo), None) => CalcExpr::Max(vec![ex(lo), ex(v)]),
                (None, Some(hi)) => CalcExpr::Min(vec![ex(v), ex(hi)]),
                (None, None) => ex(v),
            },
            CalcNode::Round(s, a, b) => CalcExpr::Math(MathFunction::Round(*s), vec![ex(a), ex(b)]),
            CalcNode::Mod(a, b) => CalcExpr::Math(MathFunction::Mod, vec![ex(a), ex(b)]),
            CalcNode::Rem(a, b) => CalcExpr::Math(MathFunction::Rem, vec![ex(a), ex(b)]),
            CalcNode::Abs(a) => CalcExpr::Math(MathFunction::Abs, vec![ex(a)]),
            CalcNode::Sign(a) => CalcExpr::Math(MathFunction::Sign, vec![ex(a)]),
            CalcNode::Hypot(v) => CalcExpr::Math(MathFunction::Hypot, v.iter().map(ex).collect()),
            CalcNode::Trig(f, a) => {
                let f = match f {
                    TrigFn::Sin => MathFunction::Sin,
                    TrigFn::Cos => MathFunction::Cos,
                    TrigFn::Tan => MathFunction::Tan,
                    TrigFn::Asin => MathFunction::Asin,
                    TrigFn::Acos => MathFunction::Acos,
                    TrigFn::Atan => MathFunction::Atan,
                };
                CalcExpr::Math(f, vec![ex(a)])
            }
            CalcNode::Atan2(a, b) => CalcExpr::Math(MathFunction::Atan2, vec![ex(a), ex(b)]),
            CalcNode::Pow(a, b) => CalcExpr::Math(MathFunction::Pow, vec![ex(a), ex(b)]),
            CalcNode::Sqrt(a) => CalcExpr::Math(MathFunction::Sqrt, vec![ex(a)]),
            CalcNode::Log(a, b) => {
                let mut args = vec![ex(a)];
                if let Some(b) = b {
                    args.push(ex(b));
                }
                CalcExpr::Math(MathFunction::Log, args)
            }
            CalcNode::Exp(a) => CalcExpr::Math(MathFunction::Exp, vec![ex(a)]),
            // Leaves without percentages were folded above.
            CalcNode::Number(_) | CalcNode::Length(..) | CalcNode::Dimension(_) => {
                CalcExpr::Px(finite(self.eval(r, 0.0)))
            }
        }
    }
}

fn scale_expr(e: CalcExpr, k: f32) -> CalcExpr {
    if k == 1.0 {
        return e;
    }
    match e {
        CalcExpr::Px(x) => CalcExpr::Px(x * k),
        CalcExpr::Percent(p) => CalcExpr::Percent(p * k),
        CalcExpr::Product(inner, k2) => CalcExpr::Product(inner, k * k2),
        other => CalcExpr::Product(Box::new(other), k),
    }
}

/// `min()`/`max()` propagate NaN (§10.9).
fn nan_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

fn nan_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// `round()` (§10.3).
pub(crate) fn math_round(s: RoundingStrategy, a: f64, b: f64) -> f64 {
    if b == 0.0 || a.is_infinite() && b.is_infinite() {
        return f64::NAN;
    }
    if a.is_infinite() {
        return a;
    }
    if b.is_infinite() {
        return match s {
            RoundingStrategy::Up if a > 0.0 => f64::INFINITY,
            RoundingStrategy::Down if a < 0.0 => f64::NEG_INFINITY,
            _ => 0.0f64.copysign(a),
        };
    }
    let b = b.abs();
    let q = a / b;
    let r = match s {
        RoundingStrategy::Nearest => {
            // Halfway rounds towards +infinity.
            (q + 0.5).floor()
        }
        RoundingStrategy::Up => q.ceil(),
        RoundingStrategy::Down => q.floor(),
        RoundingStrategy::ToZero => q.trunc(),
    };
    r * b
}

/// `mod()`: result has the sign of B (§10.3).
pub(crate) fn math_mod(a: f64, b: f64) -> f64 {
    if b == 0.0 || a.is_infinite() {
        return f64::NAN;
    }
    if b.is_infinite() {
        return if a == 0.0 || a.signum() == b.signum() {
            a
        } else {
            f64::NAN
        };
    }
    let r = a % b;
    if r != 0.0 && (r < 0.0) != (b < 0.0) {
        r + b
    } else {
        r
    }
}

/// `rem()`: result has the sign of A (§10.3).
pub(crate) fn math_rem(a: f64, b: f64) -> f64 {
    if b == 0.0 || a.is_infinite() {
        return f64::NAN;
    }
    if b.is_infinite() {
        return a;
    }
    a % b
}

pub(crate) fn math_sign(a: f64) -> f64 {
    if a.is_nan() || a == 0.0 {
        a
    } else {
        a.signum()
    }
}

/// Top-level result handling (§10.9): NaN becomes 0, infinities clamp to
/// the largest representable value.
pub(crate) fn finite(v: f64) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32
    }
}

/// Clamp a computed length to [`MAX_LENGTH`].
pub(crate) fn clamp_length(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_LENGTH, MAX_LENGTH)
    }
}

// ---------------------------------------------------------------------------
// Specified values
// ---------------------------------------------------------------------------

/// Allowed range of a numeric value. Literal values outside it are
/// invalid; math functions are clamped at computed-value time (§10.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Range {
    All,
    NonNegative,
}

/// A specified `<length>` or `<length-percentage>`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecLength {
    /// Absolute or relative length.
    Length(f32, LengthUnit),
    /// 0–100 scale.
    Percent(f32),
    /// A math function that needs computed-value-time information.
    Calc(Arc<CalcNode>, Range),
}

impl SpecLength {
    pub(crate) const ZERO: SpecLength = SpecLength::Length(0.0, LengthUnit::Px);

    pub(crate) fn px(v: f32) -> Self {
        SpecLength::Length(v, LengthUnit::Px)
    }

    /// Computed `<length-percentage>`.
    pub(crate) fn compute(&self, r: &dyn UnitResolver) -> LengthPercentage {
        match self {
            SpecLength::Length(v, u) => {
                LengthPercentage::Px(clamp_length(resolve_length(*v, *u, r)))
            }
            SpecLength::Percent(p) => LengthPercentage::Percent(clamp_length(*p)),
            SpecLength::Calc(node, range) => {
                if !node.has_percent() {
                    let v = clamp_length(finite(node.eval(r, 0.0)));
                    return LengthPercentage::Px(apply_range(v, *range));
                }
                let expr = node.to_expr(r);
                let expr = match (expr, range) {
                    (CalcExpr::Percent(p), Range::NonNegative) => {
                        return LengthPercentage::Percent(p.max(0.0));
                    }
                    (CalcExpr::Percent(p), Range::All) => return LengthPercentage::Percent(p),
                    (CalcExpr::Px(v), _) => {
                        return LengthPercentage::Px(apply_range(clamp_length(v), *range));
                    }
                    (e, Range::NonNegative) => CalcExpr::Max(vec![e, CalcExpr::Px(0.0)]),
                    (e, Range::All) => e,
                };
                LengthPercentage::Calc(Arc::new(expr))
            }
        }
    }

    /// Computed `<length>` in px (percentages, which the grammar excluded,
    /// resolve against 0).
    pub(crate) fn compute_px(&self, r: &dyn UnitResolver) -> f32 {
        match self {
            SpecLength::Length(v, u) => clamp_length(resolve_length(*v, *u, r)),
            SpecLength::Percent(_) => 0.0,
            SpecLength::Calc(node, range) => {
                apply_range(clamp_length(finite(node.eval(r, 0.0))), *range)
            }
        }
    }

    /// Resolve with a known percentage basis (px).
    pub(crate) fn compute_px_with_basis(&self, r: &dyn UnitResolver, basis: f32) -> f32 {
        match self {
            SpecLength::Percent(p) => clamp_length(p / 100.0 * basis),
            SpecLength::Calc(node, range) => {
                apply_range(clamp_length(finite(node.eval(r, f64::from(basis)))), *range)
            }
            other => other.compute_px(r),
        }
    }
}

fn apply_range(v: f32, range: Range) -> f32 {
    match range {
        Range::NonNegative => v.max(0.0),
        Range::All => v,
    }
}

/// A specified `<number>` (or `<integer>`, `<angle>` in degrees, `<time>`
/// in seconds, `<resolution>` in dppx, `<percentage>` on the 0–100 scale:
/// the context knows which).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecNumber {
    Value(f32),
    /// An `<integer>` literal that an `f32` cannot hold exactly (beyond
    /// 2^24), such as a large `z-index`.
    Int(i32),
    Calc(Arc<CalcNode>, Range),
}

impl SpecNumber {
    pub(crate) fn compute(&self, r: &dyn UnitResolver) -> f32 {
        match self {
            SpecNumber::Value(v) => *v,
            SpecNumber::Int(v) => *v as f32,
            SpecNumber::Calc(node, range) => apply_range(finite(node.eval(r, 0.0)), *range),
        }
    }

    /// The value when known at parse time.
    pub(crate) fn constant(&self) -> Option<f32> {
        match self {
            SpecNumber::Value(v) => Some(*v),
            SpecNumber::Int(v) => Some(*v as f32),
            SpecNumber::Calc(..) => None,
        }
    }
}

/// `<number> | <percentage>` where the percentage maps to a number
/// (`100%` = `scale`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum NumberOrPercent {
    Number(SpecNumber),
    Percent(SpecNumber),
}

impl NumberOrPercent {
    /// Computed number, with `100%` = `scale`.
    pub(crate) fn compute(&self, r: &dyn UnitResolver, scale: f32) -> f32 {
        match self {
            NumberOrPercent::Number(n) => n.compute(r),
            NumberOrPercent::Percent(p) => p.compute(r) / 100.0 * scale,
        }
    }

    pub(crate) fn constant(&self, scale: f32) -> Option<f32> {
        match self {
            NumberOrPercent::Number(n) => n.constant(),
            NumberOrPercent::Percent(p) => p.constant().map(|p| p / 100.0 * scale),
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// What a numeric grammar accepts.
#[derive(Clone, Copy, Debug)]
struct Want {
    /// `None` = `<number>`.
    dim: Option<Dim>,
    pct: PctMode,
}

/// Channel keywords for relative color syntax (CSS Color 5 §4): idents
/// that stand for numbers inside the color function.
pub(crate) type Channels<'a> = &'a [(&'a str, f32)];

/// A parsed numeric component: either a literal or a type-checked math
/// expression.
enum Parsed {
    Number(f32, bool),
    Percent(f32),
    Length(f32, LengthUnit),
    Dimension(Dim, f32),
    Calc(CalcNode, CalcType),
}

fn dimension_of(unit: &str) -> Option<(Dim, f32, Option<LengthUnit>)> {
    if let Some((f, u)) = length_unit(unit) {
        return Some((Dim::Length, f, Some(u)));
    }
    const OTHER: &[(&str, Dim, f32)] = &[
        ("deg", Dim::Angle, 1.0),
        ("rad", Dim::Angle, 180.0 / std::f32::consts::PI),
        ("grad", Dim::Angle, 0.9),
        ("turn", Dim::Angle, 360.0),
        ("s", Dim::Time, 1.0),
        ("ms", Dim::Time, 0.001),
        ("hz", Dim::Frequency, 1.0),
        ("khz", Dim::Frequency, 1000.0),
        ("dppx", Dim::Resolution, 1.0),
        ("x", Dim::Resolution, 1.0),
        ("dpi", Dim::Resolution, 1.0 / 96.0),
        ("dpcm", Dim::Resolution, 2.54 / 96.0),
        ("fr", Dim::Flex, 1.0),
    ];
    OTHER
        .iter()
        .find(|(n, _, _)| unit.eq_ignore_ascii_case(n))
        .map(|&(_, d, f)| (d, f, None))
}

fn to_f32(v: f64) -> f32 {
    finite(v)
}

/// Is `name` a math function (CSS Values 4 §10)?
pub(crate) fn is_math_function(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "calc",
        "-webkit-calc",
        "min",
        "max",
        "clamp",
        "round",
        "mod",
        "rem",
        "abs",
        "sign",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "pow",
        "sqrt",
        "hypot",
        "log",
        "exp",
    ];
    NAMES.iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// Parse one numeric component value according to `want`.
fn parse_one(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    want: Want,
    channels: Option<Channels<'_>>,
) -> PResult<Parsed> {
    let v = i.next().ok_or(ParseError)?;
    match v {
        ComponentValue::Token(Token::Number(n)) => {
            Ok(Parsed::Number(to_f32(n.value), n.is_integer))
        }
        ComponentValue::Token(Token::Percentage(n)) => Ok(Parsed::Percent(to_f32(n.value))),
        ComponentValue::Token(Token::Dimension(n, unit)) => {
            let (dim, f, lu) = dimension_of(unit).ok_or(ParseError)?;
            let v = to_f32(n.value * f64::from(f));
            Ok(match lu {
                Some(u) => Parsed::Length(v, u),
                None => Parsed::Dimension(dim, v),
            })
        }
        ComponentValue::Token(Token::Ident(name)) => {
            let ch = channels.ok_or(ParseError)?;
            let &(_, value) = ch
                .iter()
                .find(|(k, _)| name.eq_ignore_ascii_case(k))
                .ok_or(ParseError)?;
            Ok(Parsed::Number(value, false))
        }
        ComponentValue::Function { name, args } if is_math_function(name) => {
            let mut p = CalcParser {
                want,
                depth: 0,
                nodes: 0,
                channels,
            };
            let (node, ty) = p.function(name, args)?;
            if node.count() > MAX_CALC_NODES {
                return Err(ParseError);
            }
            let _ = cx;
            Ok(Parsed::Calc(node, ty))
        }
        _ => Err(ParseError),
    }
}

/// Fold a type-checked expression to a constant if it has no relative
/// units and no percentages.
fn fold(node: CalcNode) -> Result<f32, CalcNode> {
    if node.has_relative_units() || node.has_percent() {
        Err(node)
    } else {
        Ok(finite(node.eval(&NoRelativeUnits, 0.0)))
    }
}

/// `<length>` (CSS Values 4 §6), with unitless zero and, in quirks mode
/// for the properties of Values 4 Appendix C, unitless numbers as px.
pub(crate) fn parse_length(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
) -> PResult<SpecLength> {
    i.try_parse(|i| parse_length_inner(i, cx, range, PctMode::Forbidden))
}

/// `<length-percentage>`.
pub(crate) fn parse_length_percentage(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
) -> PResult<SpecLength> {
    i.try_parse(|i| parse_length_inner(i, cx, range, PctMode::Resolves))
}

fn parse_length_inner(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
    pct: PctMode,
) -> PResult<SpecLength> {
    let want = Want {
        dim: Some(Dim::Length),
        pct,
    };
    let check = |v: f32| -> PResult<f32> {
        if range == Range::NonNegative && v < 0.0 {
            Err(ParseError)
        } else {
            Ok(v)
        }
    };
    match parse_one(i, cx, want, None)? {
        Parsed::Number(0.0, _) => Ok(SpecLength::ZERO),
        Parsed::Number(v, _) if cx.quirky_length => Ok(SpecLength::px(check(v)?)),
        Parsed::Length(v, u) => Ok(SpecLength::Length(check(v)?, u)),
        Parsed::Percent(p) if pct == PctMode::Resolves => Ok(SpecLength::Percent(check(p)?)),
        Parsed::Calc(node, ty) => {
            if ty != CalcType::of(Dim::Length) {
                return Err(ParseError);
            }
            match fold(node) {
                Ok(v) => Ok(SpecLength::px(apply_range(clamp_length(v), range))),
                Err(node) => Ok(SpecLength::Calc(Arc::new(node), range)),
            }
        }
        _ => Err(ParseError),
    }
}

/// `<number>`.
pub(crate) fn parse_number(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
) -> PResult<SpecNumber> {
    parse_number_channels(i, cx, range, None)
}

/// `<number>` with relative-color channel keywords in scope.
pub(crate) fn parse_number_channels(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
    channels: Option<Channels<'_>>,
) -> PResult<SpecNumber> {
    i.try_parse(|i| {
        let want = Want {
            dim: None,
            pct: PctMode::Forbidden,
        };
        match parse_one(i, cx, want, channels)? {
            Parsed::Number(v, _) => {
                if range == Range::NonNegative && v < 0.0 {
                    return Err(ParseError);
                }
                Ok(SpecNumber::Value(v))
            }
            Parsed::Calc(node, ty) if ty.is_number() => Ok(match fold(node) {
                Ok(v) => SpecNumber::Value(apply_range(v, range)),
                Err(node) => SpecNumber::Calc(Arc::new(node), range),
            }),
            _ => Err(ParseError),
        }
    })
}

/// `<integer>` (math functions round to the nearest integer, §10.9).
pub(crate) fn parse_integer(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    min: Option<i32>,
) -> PResult<SpecNumber> {
    i.try_parse(|i| {
        let want = Want {
            dim: None,
            pct: PctMode::Forbidden,
        };
        let check = |v: f32| -> PResult<f32> {
            match min {
                Some(m) if v < m as f32 => Err(ParseError),
                _ => Ok(v),
            }
        };
        // Integers beyond 2^24 are not exact as an f32.
        let exact = i.try_parse(|i| match i.next() {
            Some(ComponentValue::Token(Token::Number(n)))
                if n.is_integer
                    && n.value.abs() > 16_777_216.0
                    && n.value >= f64::from(i32::MIN)
                    && n.value <= f64::from(i32::MAX)
                    && min.is_none_or(|m| n.value >= f64::from(m)) =>
            {
                Ok(n.value as i32)
            }
            _ => Err(ParseError),
        });
        if let Ok(v) = exact {
            return Ok(SpecNumber::Int(v));
        }
        match parse_one(i, cx, want, None)? {
            Parsed::Number(v, true) => Ok(SpecNumber::Value(check(v)?)),
            Parsed::Calc(node, ty) if ty.is_number() => match fold(node) {
                Ok(v) => {
                    let v = (v + 0.5).floor();
                    Ok(SpecNumber::Value(min.map_or(v, |m| v.max(m as f32))))
                }
                Err(node) => Ok(SpecNumber::Calc(
                    Arc::new(CalcNode::Round(
                        RoundingStrategy::Nearest,
                        Box::new(node),
                        Box::new(CalcNode::Number(1.0)),
                    )),
                    if min == Some(0) {
                        Range::NonNegative
                    } else {
                        Range::All
                    },
                )),
            },
            _ => Err(ParseError),
        }
    })
}

/// `<percentage>` (0–100 scale).
pub(crate) fn parse_percentage(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
) -> PResult<SpecNumber> {
    i.try_parse(|i| {
        let want = Want {
            dim: None,
            pct: PctMode::Separate,
        };
        match parse_one(i, cx, want, None)? {
            Parsed::Percent(p) => {
                if range == Range::NonNegative && p < 0.0 {
                    return Err(ParseError);
                }
                Ok(SpecNumber::Value(p))
            }
            Parsed::Calc(node, ty) if ty == CalcType::percent() => {
                // Percent-typed math: evaluate with a basis of 100 to get
                // the 0–100 value.
                if node.has_relative_units() {
                    return Err(ParseError);
                }
                Ok(SpecNumber::Value(apply_range(
                    finite(node.eval(&NoRelativeUnits, 100.0)),
                    range,
                )))
            }
            _ => Err(ParseError),
        }
    })
}

/// `<number> | <percentage>`.
pub(crate) fn parse_number_or_percentage(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
) -> PResult<NumberOrPercent> {
    parse_number_or_percentage_channels(i, cx, range, None)
}

pub(crate) fn parse_number_or_percentage_channels(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    range: Range,
    channels: Option<Channels<'_>>,
) -> PResult<NumberOrPercent> {
    if let Ok(n) = parse_number_channels(i, cx, range, channels) {
        return Ok(NumberOrPercent::Number(n));
    }
    parse_percentage(i, cx, range).map(NumberOrPercent::Percent)
}

/// `<angle>` in degrees; `allow_zero` accepts a unitless `0` (legacy
/// contexts: transform functions, gradients, CSS Values 4 §7.1).
pub(crate) fn parse_angle(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    allow_zero: bool,
) -> PResult<SpecNumber> {
    parse_dimension(i, cx, Dim::Angle, allow_zero, None)
}

/// `<angle>` or channel keyword / number (hue in color functions).
pub(crate) fn parse_hue(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    channels: Option<Channels<'_>>,
) -> PResult<f32> {
    if let Ok(n) = parse_number_channels(i, cx, Range::All, channels) {
        return n.constant().ok_or(ParseError);
    }
    parse_dimension(i, cx, Dim::Angle, false, channels)?
        .constant()
        .ok_or(ParseError)
}

/// `<time>` in seconds.
pub(crate) fn parse_time(i: &mut Input<'_>, cx: &ParseCx<'_>, range: Range) -> PResult<SpecNumber> {
    let t = parse_dimension(i, cx, Dim::Time, false, None)?;
    if range == Range::NonNegative && t.constant().is_some_and(|v| v < 0.0) {
        return Err(ParseError);
    }
    Ok(t)
}

/// `<resolution>` in dppx.
pub(crate) fn parse_resolution(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecNumber> {
    let r = parse_dimension(i, cx, Dim::Resolution, false, None)?;
    if r.constant().is_some_and(|v| v < 0.0) {
        return Err(ParseError);
    }
    Ok(r)
}

/// `<flex>` (CSS Grid 2 §7.2.4): a literal `fr` dimension, never in math
/// functions.
pub(crate) fn parse_flex(i: &mut Input<'_>) -> PResult<f32> {
    i.try_parse(|i| match i.next() {
        Some(ComponentValue::Token(Token::Dimension(n, unit)))
            if unit.eq_ignore_ascii_case("fr") && n.value >= 0.0 =>
        {
            Ok(to_f32(n.value))
        }
        _ => Err(ParseError),
    })
}

fn parse_dimension(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    dim: Dim,
    allow_zero: bool,
    channels: Option<Channels<'_>>,
) -> PResult<SpecNumber> {
    i.try_parse(|i| {
        let want = Want {
            dim: Some(dim),
            pct: PctMode::Forbidden,
        };
        match parse_one(i, cx, want, channels)? {
            Parsed::Number(v, _) if allow_zero && v == 0.0 => Ok(SpecNumber::Value(0.0)),
            Parsed::Dimension(d, v) if d == dim => Ok(SpecNumber::Value(v)),
            Parsed::Calc(node, ty) if ty == CalcType::of(dim) => Ok(match fold(node) {
                Ok(v) => SpecNumber::Value(v),
                Err(node) => SpecNumber::Calc(Arc::new(node), Range::All),
            }),
            _ => Err(ParseError),
        }
    })
}

// ---------------------------------------------------------------------------
// Math function parser (CSS Values 4 §10.1, type checking §10.7)
// ---------------------------------------------------------------------------

struct CalcParser<'c> {
    want: Want,
    depth: usize,
    nodes: usize,
    channels: Option<Channels<'c>>,
}

type Typed = (CalcNode, CalcType);

fn skip_ws(v: &[ComponentValue], i: &mut usize) -> bool {
    let start = *i;
    while v.get(*i).is_some_and(ComponentValue::is_whitespace) {
        *i += 1;
    }
    *i > start
}

fn same_type(items: &[Typed]) -> PResult<CalcType> {
    let first = items.first().ok_or(ParseError)?.1;
    if items.iter().all(|(_, t)| *t == first) {
        Ok(first)
    } else {
        Err(ParseError)
    }
}

impl CalcParser<'_> {
    fn bump(&mut self) -> PResult<()> {
        self.nodes += 1;
        if self.nodes > MAX_CALC_NODES {
            Err(ParseError)
        } else {
            Ok(())
        }
    }

    fn enter(&mut self) -> PResult<()> {
        self.depth += 1;
        if self.depth > MAX_CALC_DEPTH {
            Err(ParseError)
        } else {
            Ok(())
        }
    }

    /// A whole argument: `<calc-sum>` spanning `v`.
    fn sum_all(&mut self, v: &[ComponentValue]) -> PResult<Typed> {
        let mut i = 0;
        let r = self.sum(v, &mut i)?;
        skip_ws(v, &mut i);
        if i != v.len() {
            return Err(ParseError);
        }
        Ok(r)
    }

    /// `<calc-sum> = <calc-product> [ [ '+' | '-' ] <calc-product> ]*`,
    /// with whitespace required on both sides of the operator (§10.1).
    fn sum(&mut self, v: &[ComponentValue], i: &mut usize) -> PResult<Typed> {
        skip_ws(v, i);
        let first = self.product(v, i)?;
        let mut terms = vec![first];
        loop {
            let save = *i;
            let ws_before = skip_ws(v, i);
            let op = match v.get(*i) {
                Some(ComponentValue::Token(Token::Delim(c @ ('+' | '-')))) if ws_before => *c,
                _ => {
                    *i = save;
                    break;
                }
            };
            *i += 1;
            if !skip_ws(v, i) {
                return Err(ParseError);
            }
            let (node, ty) = self.product(v, i)?;
            self.bump()?;
            terms.push(if op == '-' {
                (CalcNode::Negate(Box::new(node)), ty)
            } else {
                (node, ty)
            });
        }
        if terms.len() == 1 {
            return terms.pop().ok_or(ParseError);
        }
        let ty = same_type(&terms)?;
        Ok((
            CalcNode::Sum(terms.into_iter().map(|(n, _)| n).collect()),
            ty,
        ))
    }

    /// `<calc-product> = <calc-value> [ [ '*' | '/' ] <calc-value> ]*`.
    fn product(&mut self, v: &[ComponentValue], i: &mut usize) -> PResult<Typed> {
        let (first, mut ty) = self.value(v, i)?;
        let mut factors = vec![first];
        loop {
            let save = *i;
            skip_ws(v, i);
            let op = match v.get(*i) {
                Some(ComponentValue::Token(Token::Delim(c @ ('*' | '/')))) => *c,
                _ => {
                    *i = save;
                    break;
                }
            };
            *i += 1;
            skip_ws(v, i);
            let (node, t) = self.value(v, i)?;
            self.bump()?;
            if op == '*' {
                ty = ty.mul(t).ok_or(ParseError)?;
                factors.push(node);
            } else {
                ty = ty.mul(t.inv()).ok_or(ParseError)?;
                factors.push(CalcNode::Invert(Box::new(node)));
            }
        }
        if factors.len() == 1 {
            return Ok((factors.pop().ok_or(ParseError)?, ty));
        }
        Ok((CalcNode::Product(factors), ty))
    }

    /// `<calc-value>`: a number, dimension, percentage, constant,
    /// parenthesized sum or math function.
    fn value(&mut self, v: &[ComponentValue], i: &mut usize) -> PResult<Typed> {
        self.bump()?;
        let cv = v.get(*i).ok_or(ParseError)?;
        *i += 1;
        match cv {
            ComponentValue::Token(Token::Number(n)) => {
                Ok((CalcNode::Number(to_f32(n.value)), CalcType::NUMBER))
            }
            ComponentValue::Token(Token::Percentage(n)) => {
                let ty = match (self.want.pct, self.want.dim) {
                    (PctMode::Forbidden, _) => return Err(ParseError),
                    (PctMode::Resolves, Some(d)) => CalcType::of(d),
                    (PctMode::Resolves, None) => CalcType::NUMBER,
                    (PctMode::Separate, _) => CalcType::percent(),
                };
                Ok((CalcNode::Percent(to_f32(n.value)), ty))
            }
            ComponentValue::Token(Token::Dimension(n, unit)) => {
                let (dim, f, lu) = dimension_of(unit).ok_or(ParseError)?;
                if dim == Dim::Flex {
                    // <flex> values cannot appear in math functions (Grid §7.2.4).
                    return Err(ParseError);
                }
                let val = to_f32(n.value * f64::from(f));
                Ok(match lu {
                    Some(u) => (CalcNode::Length(val, u), CalcType::of(Dim::Length)),
                    None => (CalcNode::Dimension(val), CalcType::of(dim)),
                })
            }
            ComponentValue::Token(Token::Ident(name)) => {
                let c = match &**name {
                    n if n.eq_ignore_ascii_case("e") => std::f32::consts::E,
                    n if n.eq_ignore_ascii_case("pi") => std::f32::consts::PI,
                    n if n.eq_ignore_ascii_case("infinity") => f32::INFINITY,
                    n if n.eq_ignore_ascii_case("-infinity") => f32::NEG_INFINITY,
                    n if n.eq_ignore_ascii_case("nan") => f32::NAN,
                    n => {
                        let ch = self.channels.ok_or(ParseError)?;
                        ch.iter()
                            .find(|(k, _)| n.eq_ignore_ascii_case(k))
                            .map(|(_, v)| *v)
                            .ok_or(ParseError)?
                    }
                };
                Ok((CalcNode::Number(c), CalcType::NUMBER))
            }
            ComponentValue::Block {
                kind: BlockKind::Paren,
                contents,
            } => {
                self.enter()?;
                let r = self.sum_all(contents);
                self.depth -= 1;
                r
            }
            ComponentValue::Function { name, args } if is_math_function(name) => {
                self.function(name, args)
            }
            _ => Err(ParseError),
        }
    }

    fn args(&mut self, args: &[ComponentValue]) -> PResult<Vec<Typed>> {
        let groups = crate::parser::split_on_commas(args);
        let mut out = Vec::with_capacity(groups.len());
        for g in groups {
            out.push(self.sum_all(g)?);
        }
        Ok(out)
    }

    fn function(&mut self, name: &str, args: &[ComponentValue]) -> PResult<Typed> {
        self.enter()?;
        let r = self.function_inner(name, args);
        self.depth -= 1;
        r
    }

    fn function_inner(&mut self, name: &str, args: &[ComponentValue]) -> PResult<Typed> {
        let lname = name.to_ascii_lowercase();
        let one = |p: &mut Self| -> PResult<Typed> {
            let mut a = p.args(args)?;
            if a.len() != 1 {
                return Err(ParseError);
            }
            a.pop().ok_or(ParseError)
        };
        let two = |p: &mut Self| -> PResult<(Typed, Typed)> {
            let mut a = p.args(args)?;
            if a.len() != 2 {
                return Err(ParseError);
            }
            let b = a.pop().ok_or(ParseError)?;
            let a = a.pop().ok_or(ParseError)?;
            Ok((a, b))
        };
        let bx = Box::new;
        match lname.as_str() {
            "calc" | "-webkit-calc" => one(self),
            "min" | "max" => {
                let a = self.args(args)?;
                let ty = same_type(&a)?;
                let nodes = a.into_iter().map(|(n, _)| n).collect();
                Ok((
                    if lname == "min" {
                        CalcNode::Min(nodes)
                    } else {
                        CalcNode::Max(nodes)
                    },
                    ty,
                ))
            }
            "clamp" => {
                let groups = crate::parser::split_on_commas(args);
                if groups.len() != 3 {
                    return Err(ParseError);
                }
                let mut parts: Vec<Option<Typed>> = Vec::with_capacity(3);
                for (k, g) in groups.iter().enumerate() {
                    let is_none = k != 1 && {
                        let mut it = Input::new(g);
                        it.try_ident("none") && it.is_exhausted()
                    };
                    parts.push(if is_none {
                        None
                    } else {
                        Some(self.sum_all(g)?)
                    });
                }
                let ty = same_type(&parts.iter().flatten().cloned().collect::<Vec<_>>())?;
                let mut it = parts.into_iter();
                let lo = it.next().flatten().map(|(n, _)| bx(n));
                let val = it.next().flatten().ok_or(ParseError)?.0;
                let hi = it.next().flatten().map(|(n, _)| bx(n));
                Ok((CalcNode::Clamp(lo, bx(val), hi), ty))
            }
            "round" => {
                let groups = crate::parser::split_on_commas(args);
                let mut strategy = RoundingStrategy::Nearest;
                let mut rest: &[&[ComponentValue]] = &groups;
                if let Some(first) = groups.first() {
                    let mut it = Input::new(first);
                    if let Some(s) = it.try_keyword(&[
                        ("nearest", RoundingStrategy::Nearest),
                        ("up", RoundingStrategy::Up),
                        ("down", RoundingStrategy::Down),
                        ("to-zero", RoundingStrategy::ToZero),
                    ]) && it.is_exhausted()
                    {
                        strategy = s;
                        rest = &groups[1..];
                    }
                }
                let (a, b) = match rest {
                    [a] => {
                        let a = self.sum_all(a)?;
                        if !a.1.is_number() {
                            return Err(ParseError);
                        }
                        (a, (CalcNode::Number(1.0), CalcType::NUMBER))
                    }
                    [a, b] => (self.sum_all(a)?, self.sum_all(b)?),
                    _ => return Err(ParseError),
                };
                if a.1 != b.1 {
                    return Err(ParseError);
                }
                Ok((CalcNode::Round(strategy, bx(a.0), bx(b.0)), a.1))
            }
            "mod" | "rem" => {
                let (a, b) = two(self)?;
                if a.1 != b.1 {
                    return Err(ParseError);
                }
                let node = if lname == "mod" {
                    CalcNode::Mod(bx(a.0), bx(b.0))
                } else {
                    CalcNode::Rem(bx(a.0), bx(b.0))
                };
                Ok((node, a.1))
            }
            "abs" => {
                let (a, t) = one(self)?;
                Ok((CalcNode::Abs(bx(a)), t))
            }
            "sign" => {
                let (a, _) = one(self)?;
                Ok((CalcNode::Sign(bx(a)), CalcType::NUMBER))
            }
            "hypot" => {
                let a = self.args(args)?;
                let ty = same_type(&a)?;
                Ok((CalcNode::Hypot(a.into_iter().map(|(n, _)| n).collect()), ty))
            }
            "sin" | "cos" | "tan" => {
                let (a, t) = one(self)?;
                let a = if t.is_number() {
                    a
                } else if t == CalcType::of(Dim::Angle) {
                    CalcNode::Product(vec![a, CalcNode::Number(RAD_PER_DEG)])
                } else {
                    return Err(ParseError);
                };
                let f = match lname.as_str() {
                    "sin" => TrigFn::Sin,
                    "cos" => TrigFn::Cos,
                    _ => TrigFn::Tan,
                };
                Ok((CalcNode::Trig(f, bx(a)), CalcType::NUMBER))
            }
            "asin" | "acos" | "atan" => {
                let (a, t) = one(self)?;
                if !t.is_number() {
                    return Err(ParseError);
                }
                let f = match lname.as_str() {
                    "asin" => TrigFn::Asin,
                    "acos" => TrigFn::Acos,
                    _ => TrigFn::Atan,
                };
                Ok((
                    to_degrees(CalcNode::Trig(f, bx(a))),
                    CalcType::of(Dim::Angle),
                ))
            }
            "atan2" => {
                let (a, b) = two(self)?;
                if a.1 != b.1 {
                    return Err(ParseError);
                }
                Ok((
                    to_degrees(CalcNode::Atan2(bx(a.0), bx(b.0))),
                    CalcType::of(Dim::Angle),
                ))
            }
            "pow" => {
                let (a, b) = two(self)?;
                if !a.1.is_number() || !b.1.is_number() {
                    return Err(ParseError);
                }
                Ok((CalcNode::Pow(bx(a.0), bx(b.0)), CalcType::NUMBER))
            }
            "sqrt" | "exp" => {
                let (a, t) = one(self)?;
                if !t.is_number() {
                    return Err(ParseError);
                }
                Ok((
                    if lname == "sqrt" {
                        CalcNode::Sqrt(bx(a))
                    } else {
                        CalcNode::Exp(bx(a))
                    },
                    CalcType::NUMBER,
                ))
            }
            "log" => {
                let mut a = self.args(args)?;
                if a.is_empty() || a.len() > 2 || a.iter().any(|(_, t)| !t.is_number()) {
                    return Err(ParseError);
                }
                let base = if a.len() == 2 {
                    a.pop().map(|(n, _)| bx(n))
                } else {
                    None
                };
                let v = a.pop().ok_or(ParseError)?.0;
                Ok((CalcNode::Log(bx(v), base), CalcType::NUMBER))
            }
            _ => Err(ParseError),
        }
    }
}

/// Degrees per radian and radians per degree: the factors the parser puts
/// around the trigonometric functions of angles (which work in radians),
/// so that an angle is stored in degrees. The serializer takes them out
/// again by comparing exactly.
pub(crate) const DEG_PER_RAD: f32 = 180.0 / std::f32::consts::PI;
pub(crate) const RAD_PER_DEG: f32 = std::f32::consts::PI / 180.0;

fn to_degrees(n: CalcNode) -> CalcNode {
    CalcNode::Product(vec![n, CalcNode::Number(DEG_PER_RAD)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn cx(ctx: &ParserContext) -> ParseCx<'_> {
        ParseCx::new(ctx)
    }

    fn lp(s: &str) -> Option<SpecLength> {
        let ctx = ParserContext::default();
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = parse_length_percentage(&mut i, &cx(&ctx), Range::All).ok()?;
        i.is_exhausted().then_some(r)
    }

    fn num(s: &str) -> Option<f32> {
        let ctx = ParserContext::default();
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = parse_number(&mut i, &cx(&ctx), Range::All).ok()?;
        i.is_exhausted().then_some(r.constant()?)
    }

    struct Em16;
    impl UnitResolver for Em16 {
        fn px_per(&self, u: LengthUnit) -> f32 {
            match u {
                LengthUnit::Em => 16.0,
                LengthUnit::Vw => 10.0,
                _ => 8.0,
            }
        }
    }

    #[test]
    fn units() {
        assert_eq!(lp("1in"), Some(SpecLength::px(96.0)));
        assert_eq!(lp("12pt"), Some(SpecLength::px(16.0)));
        assert_eq!(lp("2em"), Some(SpecLength::Length(2.0, LengthUnit::Em)));
        assert_eq!(lp("3DVH"), Some(SpecLength::Length(3.0, LengthUnit::Vh)));
        assert_eq!(lp("50%"), Some(SpecLength::Percent(50.0)));
        assert_eq!(lp("0"), Some(SpecLength::ZERO));
        assert_eq!(lp("5"), None, "unitless non-zero lengths need quirks");
        assert_eq!(lp("5foo"), None);
    }

    #[test]
    fn calc_folds_and_type_checks() {
        // CSS Values 4 §10.1 examples.
        assert_eq!(lp("calc(1px + 2px)"), Some(SpecLength::px(3.0)));
        assert_eq!(lp("calc(1px+2px)"), None, "+ needs whitespace");
        assert_eq!(lp("calc(1px - -2px)"), Some(SpecLength::px(3.0)));
        assert_eq!(lp("calc(2 * 3px / 2)"), Some(SpecLength::px(3.0)));
        assert_eq!(lp("calc(1px + 2)"), None, "length + number is a type error");
        assert_eq!(lp("calc(1px * 2px)"), None);
        assert_eq!(lp("calc(10px / 2px * 1px)"), Some(SpecLength::px(5.0)));
        assert_eq!(lp("min(10px, 5px, 20px)"), Some(SpecLength::px(5.0)));
        assert_eq!(lp("clamp(1px, 50px, 20px)"), Some(SpecLength::px(20.0)));
        assert_eq!(lp("clamp(none, 50px, 20px)"), Some(SpecLength::px(20.0)));
        assert_eq!(lp("round(up, 7px, 5px)"), Some(SpecLength::px(10.0)));
        assert_eq!(lp("round(17px, 5px)"), Some(SpecLength::px(15.0)));
        assert_eq!(lp("round(17px)"), None, "B is required for lengths");
        assert_eq!(lp("mod(-7px, 5px)"), Some(SpecLength::px(3.0)));
        assert_eq!(lp("rem(-7px, 5px)"), Some(SpecLength::px(-2.0)));
        assert_eq!(lp("abs(-3px)"), Some(SpecLength::px(3.0)));
        assert_eq!(lp("calc(sign(-3px) * 2px)"), Some(SpecLength::px(-2.0)));
        assert_eq!(lp("hypot(3px, 4px)"), Some(SpecLength::px(5.0)));
        assert_eq!(lp("calc((1px + 1px) * 3)"), Some(SpecLength::px(6.0)));
        assert_eq!(lp("calc(1px * infinity)"), Some(SpecLength::px(MAX_LENGTH)));
        assert_eq!(lp("calc(1px * NaN)"), Some(SpecLength::px(0.0)));
        assert_eq!(lp("-webkit-calc(1px + 1px)"), Some(SpecLength::px(2.0)));
        assert_eq!(num("calc(2 * pi)"), Some(2.0 * std::f32::consts::PI));
        assert!((num("sin(90deg)").unwrap() - 1.0).abs() < 1e-6);
        assert!((num("cos(0)").unwrap() - 1.0).abs() < 1e-6);
        assert!((num("calc(atan2(1, 1) / 1deg)").unwrap() - 45.0).abs() < 1e-4);
        assert_eq!(num("pow(2, 10)"), Some(1024.0));
        assert_eq!(num("sqrt(16)"), Some(4.0));
        assert!((num("log(8, 2)").unwrap() - 3.0).abs() < 1e-6);
        assert!((num("exp(0)").unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(num("round(2.5)"), Some(3.0));
        assert_eq!(num("round(-2.5)"), Some(-2.0));
    }

    #[test]
    fn calc_with_percent_and_relative_units() {
        let v = lp("calc(50% - 2em)").unwrap();
        let c = v.compute(&Em16);
        assert_eq!(c.resolve(200.0), 68.0);
        let v = lp("calc(2em + 10vw)").unwrap();
        assert_eq!(v.compute(&Em16), LengthPercentage::Px(132.0));
        let v = lp("calc(100% / 3)").unwrap();
        assert!((v.compute(&Em16).resolve(300.0) - 100.0).abs() < 1e-3);
        let v = lp("max(50%, 100px)").unwrap();
        let c = v.compute(&Em16);
        assert_eq!(c.resolve(100.0), 100.0);
        assert_eq!(c.resolve(400.0), 200.0);
        let v = lp("calc(abs(50% - 100px))").unwrap();
        assert_eq!(v.compute(&Em16).resolve(100.0), 50.0);
    }

    #[test]
    fn hostile_math() {
        let deep = format!("{}1px{}", "calc(".repeat(100), ")".repeat(100));
        assert_eq!(lp(&deep), None);
        let wide = format!("calc({}1px)", "1px + ".repeat(5000));
        assert_eq!(lp(&wide), None);
        assert_eq!(lp("calc(1e39px)"), Some(SpecLength::px(MAX_LENGTH)));
    }
}
