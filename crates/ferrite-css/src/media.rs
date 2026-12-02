//! Media queries (Media Queries 4 <https://drafts.csswg.org/mediaqueries-4/>
//! and the Level 5 features), evaluated against a [`Device`].
//!
//! ```text
//! <media-query-list> = <media-query>#
//! <media-query> = <media-condition>
//!               | [ not | only ]? <media-type> [ and <media-condition-without-or> ]?
//! <media-condition> = <media-not> | <media-in-parens> [ <media-and>* | <media-or>* ]
//! <media-in-parens> = ( <media-condition> ) | ( <media-feature> ) | <general-enclosed>
//! <media-feature> = ( <mf-plain> | <mf-boolean> | <mf-range> )
//! ```
//!
//! Evaluation uses MQ4's three-valued logic (§3.1): `<general-enclosed>`
//! and unknown feature names are *unknown*, which is false at the top
//! level. A query that does not match the grammar becomes `not all`
//! (§3.2) without affecting the other queries of the list.
//!
//! Environment values that the [`Device`] does not carry are fixed for a
//! desktop browser without scripting (Milestone 2): `hover: hover`,
//! `pointer: fine`, `color: 8`, `color-gamut: srgb`, `scripting: none`,
//! `display-mode: browser`, `forced-colors: none`, and so on. The
//! deprecated `device-*` features map to the viewport.

use std::sync::Arc;

use ferrite_gfx::compat::{self, CompatArea};

use crate::parser::{parse_component_values, split_on_commas};
use crate::stylist::Device;
use crate::syntax::{BlockKind, ComponentValue, Numeric, Token, serialize_component_values};

/// A parsed `<media-query-list>`. An empty list matches every device.
/// Cheap to clone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaList {
    queries: Arc<[MediaQuery]>,
    /// The source text, for devtools and CSSOM.
    text: Arc<str>,
}

#[derive(Clone, Debug, PartialEq)]
struct MediaQuery {
    /// `None` = the query did not parse (`not all`).
    parsed: Option<ParsedQuery>,
}

#[derive(Clone, Debug, PartialEq)]
struct ParsedQuery {
    negated: bool,
    media_type: MediaType,
    condition: Option<Condition>,
}

#[derive(Clone, Debug, PartialEq)]
enum MediaType {
    All,
    Screen,
    Print,
    /// Valid but matching nothing (`tv`, `handheld`, unknown types).
    Other,
}

#[derive(Clone, Debug, PartialEq)]
enum Condition {
    Not(Box<Condition>),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    Feature(FeatureQuery),
    /// `<general-enclosed>`: unknown.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

impl Cmp {
    fn flip(self) -> Cmp {
        match self {
            Cmp::Lt => Cmp::Gt,
            Cmp::Le => Cmp::Ge,
            Cmp::Gt => Cmp::Lt,
            Cmp::Ge => Cmp::Le,
            Cmp::Eq => Cmp::Eq,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Number(f64),
    /// CSS px.
    Length(f64),
    /// dppx.
    Resolution(f64),
    Ratio(f64, f64),
    Ident(Box<str>),
}

#[derive(Clone, Debug, PartialEq)]
enum FeatureQuery {
    Boolean(Feature),
    /// `feature cmp value` constraints (one, or two for `a < f < b`).
    Range(Feature, Vec<(Cmp, Value)>),
    /// An unknown feature or invalid value: unknown.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feature {
    Width,
    Height,
    AspectRatio,
    Resolution,
    DevicePixelRatio,
    Color,
    ColorIndex,
    Monochrome,
    Grid,
    Orientation,
    Scan,
    Update,
    OverflowBlock,
    OverflowInline,
    ColorGamut,
    DynamicRange,
    VideoDynamicRange,
    PrefersColorScheme,
    PrefersReducedMotion,
    PrefersContrast,
    PrefersReducedTransparency,
    PrefersReducedData,
    ForcedColors,
    InvertedColors,
    Hover,
    AnyHover,
    Pointer,
    AnyPointer,
    DisplayMode,
    Scripting,
    EnvironmentBlending,
    NavControls,
    WebkitTransform3d,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueType {
    Length,
    Ratio,
    Resolution,
    Integer,
    /// `-webkit-device-pixel-ratio`: a plain number of dppx.
    Number,
    Discrete,
}

impl Feature {
    /// Feature by name, with whether a `min-`/`max-` prefix was used.
    fn from_name(name: &str) -> Option<(Feature, Option<Cmp>)> {
        let lower = name.to_ascii_lowercase();
        let (prefix, base) = if let Some(b) = lower.strip_prefix("min-") {
            (Some(Cmp::Ge), b)
        } else if let Some(b) = lower.strip_prefix("max-") {
            (Some(Cmp::Le), b)
        } else if let Some(b) = lower.strip_prefix("-webkit-min-") {
            (Some(Cmp::Ge), b)
        } else if let Some(b) = lower.strip_prefix("-webkit-max-") {
            (Some(Cmp::Le), b)
        } else {
            (None, lower.as_str())
        };
        let webkit_prefixed = lower.starts_with("-webkit-");
        let f = match base {
            "width" | "device-width" => Feature::Width,
            "height" | "device-height" => Feature::Height,
            "aspect-ratio" | "device-aspect-ratio" => Feature::AspectRatio,
            "resolution" => Feature::Resolution,
            "-webkit-device-pixel-ratio" | "device-pixel-ratio" => Feature::DevicePixelRatio,
            "color" => Feature::Color,
            "color-index" => Feature::ColorIndex,
            "monochrome" => Feature::Monochrome,
            "grid" => Feature::Grid,
            "orientation" => Feature::Orientation,
            "scan" => Feature::Scan,
            "update" => Feature::Update,
            "overflow-block" => Feature::OverflowBlock,
            "overflow-inline" => Feature::OverflowInline,
            "color-gamut" => Feature::ColorGamut,
            "dynamic-range" => Feature::DynamicRange,
            "video-dynamic-range" => Feature::VideoDynamicRange,
            "prefers-color-scheme" => Feature::PrefersColorScheme,
            "prefers-reduced-motion" => Feature::PrefersReducedMotion,
            "prefers-contrast" => Feature::PrefersContrast,
            "prefers-reduced-transparency" => Feature::PrefersReducedTransparency,
            "prefers-reduced-data" => Feature::PrefersReducedData,
            "forced-colors" => Feature::ForcedColors,
            "inverted-colors" => Feature::InvertedColors,
            "hover" => Feature::Hover,
            "any-hover" => Feature::AnyHover,
            "pointer" => Feature::Pointer,
            "any-pointer" => Feature::AnyPointer,
            "display-mode" => Feature::DisplayMode,
            "scripting" => Feature::Scripting,
            "environment-blending" => Feature::EnvironmentBlending,
            "nav-controls" => Feature::NavControls,
            "-webkit-transform-3d" => Feature::WebkitTransform3d,
            _ => return None,
        };
        // `-webkit-min-`/`-webkit-max-` only exist for the pixel ratio
        // (Compat Standard §3.4); `device-pixel-ratio` only prefixed.
        let is_dpr = f == Feature::DevicePixelRatio;
        if is_dpr != webkit_prefixed && !(f == Feature::WebkitTransform3d) {
            return None;
        }
        if prefix.is_some() && f.value_type() == ValueType::Discrete {
            return None;
        }
        Some((f, prefix))
    }

    fn value_type(self) -> ValueType {
        match self {
            Feature::Width | Feature::Height => ValueType::Length,
            Feature::AspectRatio => ValueType::Ratio,
            Feature::Resolution => ValueType::Resolution,
            Feature::DevicePixelRatio => ValueType::Number,
            Feature::Color | Feature::ColorIndex | Feature::Monochrome => ValueType::Integer,
            _ => ValueType::Discrete,
        }
    }
}

/// Three-valued logic (MQ4 §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tri {
    True,
    False,
    Unknown,
}

impl Tri {
    fn from(b: bool) -> Tri {
        if b { Tri::True } else { Tri::False }
    }
    fn not(self) -> Tri {
        match self {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }
    }
}

impl MediaList {
    /// Parse a `<media-query-list>` (`<link media>`, `<style media>`,
    /// `@media`, `@import`). Never fails: invalid queries become `not all`.
    pub fn parse(text: &str) -> MediaList {
        Self::parse_values(&parse_component_values(text))
    }

    /// Parse from component values.
    pub fn parse_values(values: &[ComponentValue]) -> MediaList {
        let text: Arc<str> = Arc::from(serialize_component_values(values).trim());
        let groups = split_on_commas(values);
        let mut queries = Vec::new();
        if groups
            .iter()
            .all(|g| g.iter().all(ComponentValue::is_whitespace))
            && groups.len() <= 1
        {
            // Empty list: matches all.
            return MediaList {
                queries: Arc::from(queries),
                text,
            };
        }
        for g in groups {
            queries.push(MediaQuery {
                parsed: parse_query(g),
            });
        }
        MediaList {
            queries: Arc::from(queries),
            text,
        }
    }

    /// True for the empty list (always matches).
    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }

    /// Whether the list matches `device` (MQ4 §2.1: any query matches; an
    /// empty list matches).
    pub fn evaluate(&self, device: &Device) -> bool {
        if self.queries.is_empty() {
            return true;
        }
        self.queries.iter().any(|q| {
            q.parsed
                .as_ref()
                .is_some_and(|p| eval_query(p, device) == Tri::True)
        })
    }

    /// The source text.
    pub fn text(&self) -> &str {
        &self.text
    }
}

fn significant(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values.iter().filter(|v| !v.is_whitespace()).collect()
}

fn ident<'a>(v: Option<&&'a ComponentValue>) -> Option<&'a str> {
    match v {
        Some(ComponentValue::Token(Token::Ident(s))) => Some(s),
        _ => None,
    }
}

fn is_kw(v: Option<&&ComponentValue>, kw: &str) -> bool {
    ident(v).is_some_and(|s| s.eq_ignore_ascii_case(kw))
}

fn parse_query(values: &[ComponentValue]) -> Option<ParsedQuery> {
    let parts = significant(values);
    let first = parts.first()?;
    let starts_condition = match first {
        ComponentValue::Block {
            kind: BlockKind::Paren,
            ..
        }
        | ComponentValue::Function { .. } => true,
        ComponentValue::Token(Token::Ident(s)) if s.eq_ignore_ascii_case("not") => {
            !matches!(parts.get(1), Some(ComponentValue::Token(Token::Ident(_))))
        }
        _ => false,
    };
    if starts_condition {
        let condition = parse_condition(&parts, true)?;
        return Some(ParsedQuery {
            negated: false,
            media_type: MediaType::All,
            condition: Some(condition),
        });
    }
    let mut i = 0;
    let mut negated = false;
    if is_kw(parts.first(), "not") {
        negated = true;
        i = 1;
    } else if is_kw(parts.first(), "only") {
        i = 1;
    }
    let ty = ident(parts.get(i))?;
    let media_type = match ty.to_ascii_lowercase().as_str() {
        "all" => MediaType::All,
        "screen" => MediaType::Screen,
        "print" => MediaType::Print,
        // Reserved words are not media types (MQ4 §2.3).
        "only" | "not" | "and" | "or" | "layer" => return None,
        _ => MediaType::Other,
    };
    i += 1;
    let condition = if i < parts.len() {
        if !is_kw(parts.get(i), "and") {
            return None;
        }
        Some(parse_condition(parts.get(i + 1..)?, false)?)
    } else {
        None
    };
    Some(ParsedQuery {
        negated,
        media_type,
        condition,
    })
}

/// `<media-condition>` (or `-without-or`) over significant parts.
fn parse_condition(parts: &[&ComponentValue], allow_or: bool) -> Option<Condition> {
    if is_kw(parts.first(), "not") {
        if parts.len() != 2 {
            return None;
        }
        return Some(Condition::Not(Box::new(parse_in_parens(parts.get(1)?)?)));
    }
    let first = parse_in_parens(parts.first()?)?;
    if parts.len() == 1 {
        return Some(first);
    }
    let mut items = vec![first];
    let mut op: Option<bool> = None; // Some(true) = and, Some(false) = or
    let mut i = 1;
    while i < parts.len() {
        let is_and = if is_kw(parts.get(i), "and") {
            true
        } else if is_kw(parts.get(i), "or") && allow_or {
            false
        } else {
            return None;
        };
        if op.is_some_and(|o| o != is_and) {
            return None;
        }
        op = Some(is_and);
        items.push(parse_in_parens(parts.get(i + 1)?)?);
        i += 2;
    }
    Some(if op == Some(false) {
        Condition::Or(items)
    } else {
        Condition::And(items)
    })
}

/// `<media-in-parens>`.
fn parse_in_parens(v: &ComponentValue) -> Option<Condition> {
    match v {
        ComponentValue::Block {
            kind: BlockKind::Paren,
            contents,
        } => {
            let parts = significant(contents);
            if let Some(c) = parse_condition(&parts, true) {
                return Some(c);
            }
            Some(match parse_feature(contents) {
                Some(f) => Condition::Feature(f),
                None => Condition::Unknown,
            })
        }
        ComponentValue::Function { .. } => Some(Condition::Unknown),
        _ => None,
    }
}

#[derive(Debug)]
enum Item {
    Name(Box<str>),
    Value(Value),
    Op(Cmp),
}

/// Lex the inside of `( … )` into names, values and comparison operators.
/// `None` if something else appears.
fn lex_feature(contents: &[ComponentValue]) -> Option<Vec<Item>> {
    let mut items = Vec::new();
    let mut i = 0;
    let get = |i: usize| contents.get(i);
    while let Some(v) = get(i) {
        match v {
            ComponentValue::Token(Token::Whitespace) => i += 1,
            ComponentValue::Token(Token::Delim(c @ ('<' | '>' | '='))) => {
                let or_equal = *c != '='
                    && matches!(get(i + 1), Some(ComponentValue::Token(Token::Delim('='))));
                items.push(Item::Op(match (c, or_equal) {
                    ('<', false) => Cmp::Lt,
                    ('<', true) => Cmp::Le,
                    ('>', false) => Cmp::Gt,
                    ('>', true) => Cmp::Ge,
                    _ => Cmp::Eq,
                }));
                i += if or_equal { 2 } else { 1 };
            }
            ComponentValue::Token(Token::Ident(s)) => {
                items.push(Item::Name(s.as_ref().into()));
                i += 1;
            }
            ComponentValue::Token(Token::Number(n)) => {
                // A ratio: <number> / <number>.
                let mut j = i + 1;
                while get(j).is_some_and(ComponentValue::is_whitespace) {
                    j += 1;
                }
                if matches!(get(j), Some(ComponentValue::Token(Token::Delim('/')))) {
                    let mut k = j + 1;
                    while get(k).is_some_and(ComponentValue::is_whitespace) {
                        k += 1;
                    }
                    let Some(ComponentValue::Token(Token::Number(d))) = get(k) else {
                        return None;
                    };
                    items.push(Item::Value(Value::Ratio(n.value, d.value)));
                    i = k + 1;
                } else {
                    items.push(Item::Value(Value::Number(n.value)));
                    i += 1;
                }
            }
            ComponentValue::Token(Token::Dimension(n, unit)) => {
                items.push(Item::Value(dimension(n, unit)?));
                i += 1;
            }
            ComponentValue::Function { name, args } => {
                items.push(Item::Value(math_function(name, args)?));
                i += 1;
            }
            _ => return None,
        }
    }
    Some(items)
}

const BASE_FONT_SIZE: f64 = 16.0;

fn dimension(n: &Numeric, unit: &str) -> Option<Value> {
    let v = n.value;
    let u = unit.to_ascii_lowercase();
    let px = match u.as_str() {
        "px" => v,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "in" => v * 96.0,
        "pt" => v * 96.0 / 72.0,
        "pc" => v * 16.0,
        // Relative units use the initial values (MQ4 §1.3).
        "em" | "rem" | "cap" | "rcap" | "ic" | "ric" => v * BASE_FONT_SIZE,
        "ex" | "rex" | "ch" | "rch" => v * BASE_FONT_SIZE / 2.0,
        "lh" | "rlh" => v * BASE_FONT_SIZE * 1.2,
        "dppx" | "x" => return Some(Value::Resolution(v)),
        "dpi" => return Some(Value::Resolution(v / 96.0)),
        "dpcm" => return Some(Value::Resolution(v * 2.54 / 96.0)),
        _ => return viewport_unit(v, &u),
    };
    Some(Value::Length(px))
}

/// Viewport-relative lengths are resolved at evaluation time; encode
/// them as a pseudo-ident the evaluator understands.
fn viewport_unit(v: f64, unit: &str) -> Option<Value> {
    let base = unit
        .trim_start_matches(['s', 'l', 'd'])
        .trim_start_matches("cq");
    match base {
        "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" | "w" | "h" | "i" | "b" | "min" | "max" => {
            Some(Value::Ident(format!("{v}{base}").into()))
        }
        _ => None,
    }
}

/// `calc()`, `min()`, `max()`, `clamp()` over lengths, numbers and
/// resolutions with initial-value relative units.
fn math_function(name: &str, args: &[ComponentValue]) -> Option<Value> {
    let lower = name.to_ascii_lowercase();
    let groups = split_on_commas(args);
    let vals: Vec<(f64, u8)> = match lower.as_str() {
        "calc" => vec![calc_sum(args, 0)?],
        "min" | "max" | "clamp" => {
            let mut v = Vec::new();
            for g in groups {
                v.push(calc_sum(g, 0)?);
            }
            v
        }
        _ => return None,
    };
    let kind = vals.first()?.1;
    if vals.iter().any(|(_, k)| *k != kind) {
        return None;
    }
    let nums = vals.iter().map(|(v, _)| *v);
    let v = match lower.as_str() {
        "calc" => vals.first()?.0,
        "min" => nums.fold(f64::INFINITY, f64::min),
        "max" => nums.fold(f64::NEG_INFINITY, f64::max),
        _ => {
            let [lo, mid, hi] = vals.as_slice() else {
                return None;
            };
            mid.0.min(hi.0).max(lo.0)
        }
    };
    if !v.is_finite() {
        return None;
    }
    Some(match kind {
        0 => Value::Number(v),
        1 => Value::Length(v),
        _ => Value::Resolution(v),
    })
}

/// Kind: 0 number, 1 length (px), 2 resolution (dppx).
fn calc_leaf(v: &ComponentValue, depth: usize) -> Option<(f64, u8)> {
    match v {
        ComponentValue::Token(Token::Number(n)) => Some((n.value, 0)),
        ComponentValue::Token(Token::Dimension(n, unit)) => match dimension(n, unit)? {
            Value::Length(px) => Some((px, 1)),
            Value::Resolution(r) => Some((r, 2)),
            _ => None,
        },
        ComponentValue::Block {
            kind: BlockKind::Paren,
            contents,
        } => calc_sum(contents, depth + 1),
        ComponentValue::Function { name, args } => match math_function(name, args)? {
            Value::Number(n) => Some((n, 0)),
            Value::Length(l) => Some((l, 1)),
            Value::Resolution(r) => Some((r, 2)),
            _ => None,
        },
        _ => None,
    }
}

fn calc_sum(values: &[ComponentValue], depth: usize) -> Option<(f64, u8)> {
    if depth > 32 {
        return None;
    }
    // Split into terms at top-level + and - delimiters (which CSS requires
    // to be surrounded by whitespace), then products.
    let mut total: Option<(f64, u8)> = None;
    let mut sign = 1.0;
    let mut term: Vec<&ComponentValue> = Vec::new();
    let flush = |term: &mut Vec<&ComponentValue>, sign: f64, total: &mut Option<(f64, u8)>| {
        let (v, k) = calc_product(term, depth)?;
        term.clear();
        *total = Some(match *total {
            None => (sign * v, k),
            Some((t, tk)) if tk == k => (t + sign * v, k),
            Some(_) => return None,
        });
        Some(())
    };
    for v in values {
        match v {
            ComponentValue::Token(Token::Delim(c @ ('+' | '-'))) => {
                flush(&mut term, sign, &mut total)?;
                sign = if *c == '-' { -1.0 } else { 1.0 };
            }
            ComponentValue::Token(Token::Whitespace) => {}
            other => term.push(other),
        }
    }
    flush(&mut term, sign, &mut total)?;
    total
}

fn calc_product(items: &[&ComponentValue], depth: usize) -> Option<(f64, u8)> {
    let mut acc: Option<(f64, u8)> = None;
    let mut op = '*';
    for v in items {
        if let ComponentValue::Token(Token::Delim(c @ ('*' | '/'))) = v {
            op = *c;
            continue;
        }
        let (x, k) = calc_leaf(v, depth)?;
        acc = Some(match acc {
            None => (x, k),
            Some((a, ak)) => match op {
                '*' if ak == 0 || k == 0 => (a * x, ak.max(k)),
                '/' if k == 0 && x != 0.0 => (a / x, ak),
                _ => return None,
            },
        });
    }
    acc
}

fn parse_feature(contents: &[ComponentValue]) -> Option<FeatureQuery> {
    // `name: value` (plain).
    let sig = significant(contents);
    if let (
        Some(ComponentValue::Token(Token::Ident(name))),
        Some(ComponentValue::Token(Token::Colon)),
    ) = (sig.first(), sig.get(1))
    {
        let colon = contents
            .iter()
            .position(|v| matches!(v, ComponentValue::Token(Token::Colon)))?;
        let items = lex_feature(contents.get(colon + 1..)?)?;
        let [value] = items.as_slice() else {
            return Some(FeatureQuery::Unknown);
        };
        let value = match value {
            Item::Value(v) => v.clone(),
            Item::Name(n) => Value::Ident(n.clone()),
            Item::Op(_) => return None,
        };
        let Some((feature, prefix)) = Feature::from_name(name) else {
            report_unknown(name);
            return Some(FeatureQuery::Unknown);
        };
        if !value_fits(feature, &value) {
            return Some(FeatureQuery::Unknown);
        }
        return Some(FeatureQuery::Range(
            feature,
            vec![(prefix.unwrap_or(Cmp::Eq), value)],
        ));
    }
    let items = lex_feature(contents)?;
    match items.as_slice() {
        [Item::Name(name)] => match Feature::from_name(name) {
            Some((f, None)) => Some(FeatureQuery::Boolean(f)),
            Some((_, Some(_))) => Some(FeatureQuery::Unknown),
            None => {
                report_unknown(name);
                Some(FeatureQuery::Unknown)
            }
        },
        [Item::Name(name), Item::Op(op), Item::Value(v)] => {
            Some(range_query(name, vec![(*op, v.clone())]))
        }
        [Item::Value(v), Item::Op(op), Item::Name(name)] => {
            Some(range_query(name, vec![(op.flip(), v.clone())]))
        }
        [
            Item::Value(a),
            Item::Op(op1),
            Item::Name(name),
            Item::Op(op2),
            Item::Value(b),
        ] => {
            let lt = |o: &Cmp| matches!(o, Cmp::Lt | Cmp::Le);
            let gt = |o: &Cmp| matches!(o, Cmp::Gt | Cmp::Ge);
            if !(lt(op1) && lt(op2) || gt(op1) && gt(op2)) {
                return None;
            }
            Some(range_query(
                name,
                vec![(op1.flip(), a.clone()), (*op2, b.clone())],
            ))
        }
        _ => None,
    }
}

fn report_unknown(name: &str) {
    compat::report(
        CompatArea::Css,
        &format!("media feature {}", name.to_ascii_lowercase()),
        "",
    );
}

fn range_query(name: &str, constraints: Vec<(Cmp, Value)>) -> FeatureQuery {
    let Some((feature, prefix)) = Feature::from_name(name) else {
        report_unknown(name);
        return FeatureQuery::Unknown;
    };
    if prefix.is_some()
        || feature.value_type() == ValueType::Discrete
        || !constraints.iter().all(|(_, v)| value_fits(feature, v))
    {
        return FeatureQuery::Unknown;
    }
    FeatureQuery::Range(feature, constraints)
}

fn value_fits(feature: Feature, v: &Value) -> bool {
    match (feature.value_type(), v) {
        (ValueType::Length, Value::Length(_)) => true,
        (ValueType::Length, Value::Number(n)) => *n == 0.0,
        (ValueType::Length, Value::Ident(s)) => {
            s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.')
        }
        (ValueType::Ratio, Value::Ratio(a, b)) => *a >= 0.0 && *b >= 0.0,
        (ValueType::Ratio, Value::Number(n)) => *n >= 0.0,
        (ValueType::Resolution, Value::Resolution(r)) => *r >= 0.0,
        (ValueType::Resolution, Value::Ident(s)) => s.eq_ignore_ascii_case("infinite"),
        (ValueType::Integer, Value::Number(n)) => n.fract() == 0.0 && *n >= 0.0,
        (ValueType::Number, Value::Number(n)) => *n >= 0.0,
        (ValueType::Discrete, Value::Ident(_)) => true,
        (ValueType::Discrete, Value::Number(n)) => {
            feature == Feature::Grid && (*n == 0.0 || *n == 1.0)
        }
        _ => false,
    }
}

fn eval_query(q: &ParsedQuery, device: &Device) -> Tri {
    let type_ok = match q.media_type {
        MediaType::All => true,
        MediaType::Screen => !device.media_type_print,
        MediaType::Print => device.media_type_print,
        MediaType::Other => false,
    };
    let mut r = if type_ok { Tri::True } else { Tri::False };
    if r == Tri::True
        && let Some(c) = &q.condition
    {
        r = eval_condition(c, device);
    }
    if q.negated { r.not() } else { r }
}

fn eval_condition(c: &Condition, device: &Device) -> Tri {
    match c {
        Condition::Not(inner) => eval_condition(inner, device).not(),
        Condition::And(items) => {
            let mut r = Tri::True;
            for i in items {
                match eval_condition(i, device) {
                    Tri::False => return Tri::False,
                    Tri::Unknown => r = Tri::Unknown,
                    Tri::True => {}
                }
            }
            r
        }
        Condition::Or(items) => {
            let mut r = Tri::False;
            for i in items {
                match eval_condition(i, device) {
                    Tri::True => return Tri::True,
                    Tri::Unknown => r = Tri::Unknown,
                    Tri::False => {}
                }
            }
            r
        }
        Condition::Feature(f) => eval_feature(f, device),
        Condition::Unknown => Tri::Unknown,
    }
}

/// The device's value of a discrete feature.
fn discrete_value(f: Feature, d: &Device) -> &'static str {
    match f {
        Feature::Orientation => {
            if d.viewport.height >= d.viewport.width {
                "portrait"
            } else {
                "landscape"
            }
        }
        Feature::Scan => "",
        Feature::Update => {
            if d.media_type_print {
                "none"
            } else {
                "fast"
            }
        }
        Feature::OverflowBlock => {
            if d.media_type_print {
                "paged"
            } else {
                "scroll"
            }
        }
        Feature::OverflowInline => {
            if d.media_type_print {
                "none"
            } else {
                "scroll"
            }
        }
        Feature::ColorGamut => "srgb",
        Feature::DynamicRange | Feature::VideoDynamicRange => "standard",
        Feature::PrefersColorScheme => {
            if d.prefers_dark {
                "dark"
            } else {
                "light"
            }
        }
        Feature::PrefersReducedMotion => {
            if d.prefers_reduced_motion {
                "reduce"
            } else {
                "no-preference"
            }
        }
        Feature::PrefersContrast
        | Feature::PrefersReducedTransparency
        | Feature::PrefersReducedData => "no-preference",
        Feature::ForcedColors | Feature::InvertedColors => "none",
        Feature::Hover | Feature::AnyHover => "hover",
        Feature::Pointer | Feature::AnyPointer => "fine",
        Feature::DisplayMode => "browser",
        Feature::Scripting => "none",
        Feature::EnvironmentBlending => "opaque",
        Feature::NavControls => "back",
        Feature::Grid => "0",
        _ => "",
    }
}

/// Values that make a discrete feature false in a boolean context.
fn discrete_is_false(v: &str) -> bool {
    matches!(v, "" | "none" | "no-preference" | "0")
}

fn numeric_value(f: Feature, d: &Device) -> f64 {
    let w = f64::from(d.viewport.width);
    let h = f64::from(d.viewport.height);
    match f {
        Feature::Width => w,
        Feature::Height => h,
        Feature::AspectRatio => {
            if h > 0.0 {
                w / h
            } else {
                f64::INFINITY
            }
        }
        Feature::Resolution | Feature::DevicePixelRatio => f64::from(d.device_pixel_ratio),
        Feature::Color => 8.0,
        _ => 0.0,
    }
}

fn eval_feature(q: &FeatureQuery, d: &Device) -> Tri {
    match q {
        FeatureQuery::Unknown => Tri::Unknown,
        FeatureQuery::Boolean(f) => match f.value_type() {
            ValueType::Discrete => match f {
                Feature::WebkitTransform3d => Tri::False,
                Feature::PrefersColorScheme | Feature::ColorGamut => Tri::True,
                _ => Tri::from(!discrete_is_false(discrete_value(*f, d))),
            },
            _ => Tri::from(numeric_value(*f, d) != 0.0),
        },
        FeatureQuery::Range(f, constraints) => {
            let mut all = true;
            for (cmp, v) in constraints {
                match compare(*f, *cmp, v, d) {
                    Some(r) => all &= r,
                    None => return Tri::Unknown,
                }
            }
            Tri::from(all)
        }
    }
}

fn cmp_f64(a: f64, cmp: Cmp, b: f64) -> bool {
    // Tolerate float noise from unit conversions.
    let eps = 1e-6 * a.abs().max(b.abs()).max(1.0);
    match cmp {
        Cmp::Lt => a < b - eps,
        Cmp::Le => a <= b + eps,
        Cmp::Gt => a > b + eps,
        Cmp::Ge => a >= b - eps,
        Cmp::Eq => (a - b).abs() <= eps,
    }
}

fn viewport_relative(s: &str, d: &Device) -> Option<f64> {
    let split = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = s.split_at(split);
    let v: f64 = num.parse().ok()?;
    let w = f64::from(d.viewport.width);
    let h = f64::from(d.viewport.height);
    let base = match unit {
        "vw" | "vi" | "w" | "i" => w,
        "vh" | "vb" | "h" | "b" => h,
        "vmin" | "min" => w.min(h),
        "vmax" | "max" => w.max(h),
        _ => return None,
    };
    Some(v * base / 100.0)
}

/// `feature cmp value` for the device; `None` when not comparable.
fn compare(f: Feature, cmp: Cmp, v: &Value, d: &Device) -> Option<bool> {
    match f.value_type() {
        ValueType::Discrete => {
            let want = match v {
                Value::Ident(s) => s.to_ascii_lowercase(),
                Value::Number(n) => format!("{n}"),
                _ => return None,
            };
            let valid = match f {
                Feature::Orientation => ["portrait", "landscape"].as_slice(),
                Feature::Scan => &["interlace", "progressive"],
                Feature::Update => &["none", "slow", "fast"],
                Feature::OverflowBlock => &["none", "scroll", "paged"],
                Feature::OverflowInline => &["none", "scroll"],
                Feature::ColorGamut => &["srgb", "p3", "rec2020"],
                Feature::DynamicRange | Feature::VideoDynamicRange => &["standard", "high"],
                Feature::PrefersColorScheme => &["light", "dark"],
                Feature::PrefersReducedMotion
                | Feature::PrefersReducedTransparency
                | Feature::PrefersReducedData => &["no-preference", "reduce"],
                Feature::PrefersContrast => &["no-preference", "more", "less", "custom"],
                Feature::ForcedColors => &["none", "active"],
                Feature::InvertedColors => &["none", "inverted"],
                Feature::Hover | Feature::AnyHover => &["none", "hover"],
                Feature::Pointer | Feature::AnyPointer => &["none", "coarse", "fine"],
                Feature::DisplayMode => &[
                    "fullscreen",
                    "standalone",
                    "minimal-ui",
                    "browser",
                    "picture-in-picture",
                ],
                Feature::Scripting => &["none", "initial-only", "enabled"],
                Feature::EnvironmentBlending => &["opaque", "additive", "subtractive"],
                Feature::NavControls => &["none", "back"],
                Feature::Grid => &["0", "1"],
                _ => &[],
            };
            if !valid.contains(&want.as_str()) {
                return None;
            }
            let have = discrete_value(f, d);
            // color-gamut: sRGB also "matches" nothing wider.
            Some(cmp == Cmp::Eq && have == want)
        }
        ValueType::Ratio => {
            let (a, b) = match v {
                Value::Ratio(a, b) => (*a, *b),
                Value::Number(n) => (*n, 1.0),
                _ => return None,
            };
            // A degenerate ratio (a zero term) matches nothing (CSS Values 4 §5.2.4).
            if a == 0.0 || b == 0.0 {
                return Some(false);
            }
            // Compare w/h against a/b by cross-multiplication (degenerate
            // ratios with a zero term compare as infinite or zero).
            let w = f64::from(d.viewport.width);
            let h = f64::from(d.viewport.height);
            Some(cmp_f64(w * b, cmp, a * h))
        }
        ValueType::Length => {
            let px = match v {
                Value::Length(px) => *px,
                Value::Number(n) if *n == 0.0 => 0.0,
                Value::Ident(s) => viewport_relative(s, d)?,
                _ => return None,
            };
            Some(cmp_f64(numeric_value(f, d), cmp, px))
        }
        ValueType::Resolution => {
            let r = match v {
                Value::Resolution(r) => *r,
                Value::Ident(s) if s.eq_ignore_ascii_case("infinite") => f64::INFINITY,
                _ => return None,
            };
            let have = numeric_value(f, d);
            if r.is_infinite() {
                return Some(matches!(cmp, Cmp::Lt | Cmp::Le));
            }
            Some(cmp_f64(have, cmp, r))
        }
        ValueType::Integer | ValueType::Number => {
            let n = match v {
                Value::Number(n) => *n,
                _ => return None,
            };
            Some(cmp_f64(numeric_value(f, d), cmp, n))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::Size;

    fn dev(w: f32, h: f32) -> Device {
        Device {
            viewport: Size::new(w, h),
            ..Device::default()
        }
    }

    fn m(q: &str, d: &Device) -> bool {
        MediaList::parse(q).evaluate(d)
    }

    #[test]
    fn types_and_keywords() {
        let d = dev(1000.0, 800.0);
        assert!(m("", &d));
        assert!(m("all", &d));
        assert!(m("screen", &d));
        assert!(m("SCREEN", &d));
        assert!(!m("print", &d));
        assert!(m("not print", &d));
        assert!(m("only screen", &d));
        assert!(!m("tv", &d));
        assert!(m("tv, screen", &d));
        assert!(!m("only", &d));
        assert!(!m("not", &d));
        assert!(!m("screen and", &d));
        assert!(!m("screen or (color)", &d));
        assert!(!m("layer", &d));
        let p = Device {
            media_type_print: true,
            ..d.clone()
        };
        assert!(m("print", &p));
        assert!(!m("screen", &p));
    }

    #[test]
    fn width_features() {
        let d = dev(1000.0, 800.0);
        assert!(m("(min-width: 800px)", &d));
        assert!(!m("(min-width: 1001px)", &d));
        assert!(m("(max-width: 1000px)", &d));
        assert!(m("(width: 1000px)", &d));
        assert!(m("screen and (min-width: 50em)", &d));
        assert!(!m("screen and (min-width: 63em)", &d));
        assert!(m("(width >= 1000px)", &d));
        assert!(!m("(width > 1000px)", &d));
        assert!(m("(400px < width <= 1000px)", &d));
        assert!(!m("(400px < width < 1000px)", &d));
        assert!(m("(1200px > width > 999px)", &d));
        assert!(!m("(400px < width > 300px)", &d));
        assert!(m("(800px <= width)", &d));
        assert!(m("(min-width: calc(500px + 20em))", &d));
        assert!(!m("(min-width: calc(500px + 40em))", &d));
        assert!(m("(min-width: 0)", &d));
        assert!(!m("(min-width: 10)", &d));
        assert!(m("(width)", &d));
        assert!(m("(height: 800px)", &d));
        assert!(m("(device-width: 1000px)", &d));
        assert!(m("(min-width: 50vw)", &d));
        assert!(m("(max-width: 27cm)", &d));
        assert!(!m("(max-width: 25.4cm)", &d));
    }

    #[test]
    fn logic_and_unknowns() {
        let d = dev(1000.0, 800.0);
        assert!(m("(min-width: 1px) and (max-width: 2000px)", &d));
        assert!(m("(min-width: 5000px) or (orientation: landscape)", &d));
        assert!(!m("(min-width: 1px) and (orientation: portrait)", &d));
        assert!(m("not (orientation: portrait)", &d));
        assert!(m("((width > 1px) and (height > 1px))", &d));
        assert!(!m("(width > 1px) and (height > 1px) or (color)", &d));
        assert!(!m("(unknown-feature)", &d));
        assert!(!m("not (unknown-feature)", &d));
        assert!(m("(unknown-feature) or (color)", &d));
        assert!(!m("(min-orientation: portrait)", &d));
        assert!(!m("(width: foo)", &d));
        assert!(!m("foo(bar)", &d));
        assert!(m("foo(bar), screen", &d));
        assert!(!m("screen and foo(bar)", &d));
        assert!(!m("not screen and (unknown)", &d));
    }

    #[test]
    fn environment_features() {
        let d = dev(1000.0, 800.0);
        assert!(m("(orientation: landscape)", &d));
        assert!(m("(aspect-ratio: 5/4)", &d));
        assert!(!m("(min-aspect-ratio: 16 / 10)", &d));
        assert!(m("(min-aspect-ratio: 1/1)", &d));
        assert!(m("(resolution: 1dppx)", &d));
        assert!(m("(min-resolution: 96dpi)", &d));
        assert!(!m("(min-resolution: 2x)", &d));
        assert!(m("(-webkit-min-device-pixel-ratio: 1)", &d));
        assert!(!m("(-webkit-min-device-pixel-ratio: 1.5)", &d));
        assert!(!m("(min-device-pixel-ratio: 1)", &d));
        assert!(m("(prefers-color-scheme: light)", &d));
        assert!(!m("(prefers-color-scheme: dark)", &d));
        let dark = Device {
            prefers_dark: true,
            prefers_reduced_motion: true,
            device_pixel_ratio: 2.0,
            ..d.clone()
        };
        assert!(m("(prefers-color-scheme: dark)", &dark));
        assert!(m("(prefers-reduced-motion: reduce)", &dark));
        assert!(m("(prefers-reduced-motion)", &dark));
        assert!(!m("(prefers-reduced-motion)", &d));
        assert!(m("(min-resolution: 2dppx)", &dark));
        assert!(m("(hover: hover) and (pointer: fine)", &d));
        assert!(!m("(any-pointer: coarse)", &d));
        assert!(m("(color)", &d));
        assert!(m("(min-color: 8)", &d));
        assert!(!m("(monochrome)", &d));
        assert!(m("(color-gamut: srgb)", &d));
        assert!(!m("(color-gamut: p3)", &d));
        assert!(m("(scripting: none)", &d));
        assert!(!m("(scripting)", &d));
        assert!(!m("(forced-colors: active)", &d));
        assert!(m("(display-mode: browser)", &d));
        assert!(!m("(prefers-contrast: more)", &d));
        assert!(!m("(-webkit-transform-3d)", &d));
        assert!(m("(update: fast)", &d));
        assert!(!m("(grid)", &d));
        assert!(!m("(hover: bogus)", &d));
    }

    #[test]
    fn hostile_values() {
        let d = dev(1000.0, 800.0);
        assert!(!m("(min-width: 1e400px)", &d));
        assert!(m("(max-width: 1e400px)", &d));
        assert!(!m("(aspect-ratio: 0/0)", &d));
        let zero = dev(0.0, 0.0);
        assert!(m("(aspect-ratio: 1/1)", &zero));
        assert!(!m("(min-aspect-ratio: 1/0)", &d));
        let deep = format!("{}(color){}", "(".repeat(500), ")".repeat(500));
        let _ = m(&deep, &d);
        let _ = m(
            &format!("(min-width: {}1px{})", "calc(".repeat(300), ")".repeat(300)),
            &d,
        );
    }
}
