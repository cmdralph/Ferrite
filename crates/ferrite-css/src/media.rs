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
//! [`MediaList::text`] is the CSSOM serialization of the list; every part
//! of a query that is not evaluated (unknown features, `<general-enclosed>`)
//! keeps its text in the parsed form so that the serialization parses back
//! to an equal list.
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
use crate::syntax::{
    BlockKind, ComponentValue, Numeric, Token, serialize_component_values, serialize_ident,
    serialize_token,
};

/// A parsed `<media-query-list>`. An empty list matches every device.
/// Cheap to clone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaList {
    queries: Arc<[MediaQuery]>,
    /// The serialized list (CSSOM "serialize a media query list"), for
    /// `MediaQueryList.media` and devtools.
    text: Arc<str>,
}

#[derive(Clone, Debug, PartialEq)]
struct MediaQuery {
    /// A query that did not parse is `not all` (MQ4 §3.2).
    parsed: ParsedQuery,
}

#[derive(Clone, Debug, PartialEq)]
struct ParsedQuery {
    negated: bool,
    /// The `only` keyword (ignored when evaluating; kept for serializing).
    only: bool,
    media_type: MediaType,
    condition: Option<Condition>,
}

impl ParsedQuery {
    /// What an invalid query stands for (MQ4 §3.2).
    fn not_all() -> ParsedQuery {
        ParsedQuery {
            negated: true,
            only: false,
            media_type: MediaType::All,
            condition: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum MediaType {
    All,
    Screen,
    Print,
    /// Valid but matching nothing (`tv`, `handheld`, unknown types): the
    /// name in ASCII lowercase.
    Other(Box<str>),
}

#[derive(Clone, Debug, PartialEq)]
enum Condition {
    Not(Box<Condition>),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    /// A known feature with its serialization, parentheses included.
    Feature(FeatureQuery, Box<str>),
    /// `<general-enclosed>`: unknown. The text is its serialization.
    Unknown(Box<str>),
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
    /// The `<mf-comparison>` delimiter(s).
    fn symbol(self) -> &'static str {
        match self {
            Cmp::Lt => "<",
            Cmp::Le => "<=",
            Cmp::Gt => ">",
            Cmp::Ge => ">=",
            Cmp::Eq => "=",
        }
    }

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
                text: Arc::from(""),
            };
        }
        for g in groups {
            queries.push(MediaQuery {
                parsed: parse_query(g).unwrap_or_else(ParsedQuery::not_all),
            });
        }
        let text: Arc<str> = Arc::from(serialize_list(&queries));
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
        self.queries
            .iter()
            .any(|q| eval_query(&q.parsed, device) == Tri::True)
    }

    /// The serialized list (CSSOM "serialize a media query list"): queries
    /// joined with `, `, types and keywords in ASCII lowercase, features
    /// as `(name: value)` or `(a <= name < b)`, an invalid query as
    /// `not all`, the empty list as `""`. Parsing it gives an equal list.
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// CSSOM "serialize a media query list": the queries joined with `, `.
fn serialize_list(queries: &[MediaQuery]) -> String {
    let mut out = String::new();
    for (i, q) in queries.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        serialize_query(&q.parsed, &mut out);
    }
    out
}

/// CSSOM "serialize a media query": `not` or `only`, the media type, and
/// the condition. A plain condition has no media type, and neither does
/// `all and <condition>` (they parse to the same query).
fn serialize_query(q: &ParsedQuery, out: &mut String) {
    if q.negated {
        out.push_str("not ");
    } else if q.only {
        out.push_str("only ");
    }
    let bare = !q.negated && !q.only && q.media_type == MediaType::All && q.condition.is_some();
    if !bare {
        match &q.media_type {
            MediaType::All => out.push_str("all"),
            MediaType::Screen => out.push_str("screen"),
            MediaType::Print => out.push_str("print"),
            MediaType::Other(name) => serialize_ident(name, out),
        }
        if q.condition.is_some() {
            out.push_str(" and ");
        }
    }
    match &q.condition {
        // After a media type only `<media-condition-without-or>` is valid.
        Some(c @ Condition::Or(_)) if !bare => serialize_in_parens(c, out),
        Some(c) => serialize_condition(c, out),
        None => {}
    }
}

/// A `<media-condition>`: the nesting depth is bounded by the parser's
/// [`crate::parser::MAX_NESTING_DEPTH`].
fn serialize_condition(c: &Condition, out: &mut String) {
    match c {
        Condition::Not(inner) => {
            out.push_str("not ");
            serialize_in_parens(inner, out);
        }
        Condition::And(items) | Condition::Or(items) => {
            let word = if matches!(c, Condition::And(_)) {
                " and "
            } else {
                " or "
            };
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(word);
                }
                serialize_in_parens(item, out);
            }
        }
        Condition::Feature(_, text) | Condition::Unknown(text) => out.push_str(text),
    }
}

/// A `<media-in-parens>`: features and `<general-enclosed>` carry their
/// own parentheses, a nested condition gets them here.
fn serialize_in_parens(c: &Condition, out: &mut String) {
    if matches!(c, Condition::Feature(..) | Condition::Unknown(_)) {
        serialize_condition(c, out);
    } else {
        out.push('(');
        serialize_condition(c, out);
        out.push(')');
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
            only: false,
            media_type: MediaType::All,
            condition: Some(condition),
        });
    }
    let mut i = 0;
    let mut negated = false;
    let mut only = false;
    if is_kw(parts.first(), "not") {
        negated = true;
        i = 1;
    } else if is_kw(parts.first(), "only") {
        only = true;
        i = 1;
    }
    let ty = ident(parts.get(i))?;
    let media_type = match ty.to_ascii_lowercase().as_str() {
        "all" => MediaType::All,
        "screen" => MediaType::Screen,
        "print" => MediaType::Print,
        // Reserved words are not media types (MQ4 §2.3).
        "only" | "not" | "and" | "or" | "layer" => return None,
        other => MediaType::Other(other.into()),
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
        only,
        media_type,
        condition,
    })
}

/// Whether `parts` alternate `<media-in-parens>` and a single kind of
/// `and` (or `or`, when allowed), or are `not <media-in-parens>`, without
/// looking inside the blocks.
fn is_condition_shape(parts: &[&ComponentValue], allow_or: bool) -> bool {
    let in_parens = |v: Option<&&ComponentValue>| {
        matches!(
            v,
            Some(
                ComponentValue::Block {
                    kind: BlockKind::Paren,
                    ..
                } | ComponentValue::Function { .. }
            )
        )
    };
    if is_kw(parts.first(), "not") {
        return parts.len() == 2 && in_parens(parts.get(1));
    }
    if parts.len().is_multiple_of(2) || !in_parens(parts.first()) {
        return false;
    }
    let mut op: Option<bool> = None; // Some(true) = and, Some(false) = or
    for i in (1..parts.len()).step_by(2) {
        let is_and = if is_kw(parts.get(i), "and") {
            true
        } else if allow_or && is_kw(parts.get(i), "or") {
            false
        } else {
            return false;
        };
        if op.is_some_and(|o| o != is_and) || !in_parens(parts.get(i + 1)) {
            return false;
        }
        op = Some(is_and);
    }
    true
}

/// `<media-condition>` (or `-without-or`) over significant parts.
fn parse_condition(parts: &[&ComponentValue], allow_or: bool) -> Option<Condition> {
    // Check the shape first: a parent that cannot be a condition must not
    // parse (and serialize) the blocks inside it, or every level of a deep
    // failing nest would repeat the work of the levels below.
    if !is_condition_shape(parts, allow_or) {
        return None;
    }
    if is_kw(parts.first(), "not") {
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
                Some((f, text)) if !matches!(f, FeatureQuery::Unknown) => {
                    Condition::Feature(f, text)
                }
                _ => general_enclosed(v),
            })
        }
        ComponentValue::Function { .. } => Some(general_enclosed(v)),
        _ => None,
    }
}

/// `<general-enclosed>`: unknown, kept as written (whitespace collapsed,
/// comments dropped) so that it serializes back to itself.
fn general_enclosed(v: &ComponentValue) -> Condition {
    Condition::Unknown(serialize_component_values(std::slice::from_ref(v)).into())
}

#[derive(Debug)]
enum Item {
    Name(Box<str>),
    /// A value with its serialization.
    Value(Value, String),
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
                    let text = format!(
                        "{} / {}",
                        token_text(&Token::Number(*n)),
                        token_text(&Token::Number(*d))
                    );
                    items.push(Item::Value(Value::Ratio(n.value, d.value), text));
                    i = k + 1;
                } else {
                    let text = token_text(&Token::Number(*n));
                    items.push(Item::Value(Value::Number(n.value), text));
                    i += 1;
                }
            }
            ComponentValue::Token(Token::Dimension(n, unit)) => {
                let value = dimension(n, unit)?;
                let text = token_text(&Token::Dimension(*n, unit.to_ascii_lowercase().into()));
                items.push(Item::Value(value, text));
                i += 1;
            }
            ComponentValue::Function { name, args } => {
                let value = math_function(name, args)?;
                let mut text = String::new();
                serialize_ident(&name.to_ascii_lowercase(), &mut text);
                text.push('(');
                text.push_str(serialize_component_values(args).trim());
                text.push(')');
                items.push(Item::Value(value, text));
                i += 1;
            }
            _ => return None,
        }
    }
    Some(items)
}

fn token_text(t: &Token) -> String {
    let mut s = String::new();
    serialize_token(t, &mut s);
    s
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

/// A `<media-feature>`'s contents, with the feature's serialization
/// including parentheses (empty for an unknown one, which is handled as
/// `<general-enclosed>`): `(name)`, `(name: value)` or a range in the
/// order written, with names, units and keywords in ASCII lowercase.
fn parse_feature(contents: &[ComponentValue]) -> Option<(FeatureQuery, Box<str>)> {
    let unknown = || Some((FeatureQuery::Unknown, Box::from("")));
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
            return unknown();
        };
        let (value, value_text) = match value {
            Item::Value(v, t) => (v.clone(), t.clone()),
            Item::Name(n) => (Value::Ident(n.to_ascii_lowercase().into()), ident_text(n)),
            Item::Op(_) => return None,
        };
        let Some((feature, prefix)) = Feature::from_name(name) else {
            report_unknown(name);
            return unknown();
        };
        if !value_fits(feature, &value) {
            return unknown();
        }
        let text = format!("({}: {value_text})", ident_text(name));
        return Some((
            FeatureQuery::Range(feature, vec![(prefix.unwrap_or(Cmp::Eq), value)]),
            text.into(),
        ));
    }
    let items = lex_feature(contents)?;
    let query = match items.as_slice() {
        [Item::Name(name)] => match Feature::from_name(name) {
            Some((f, None)) => FeatureQuery::Boolean(f),
            Some((_, Some(_))) => FeatureQuery::Unknown,
            None => {
                report_unknown(name);
                FeatureQuery::Unknown
            }
        },
        [Item::Name(name), Item::Op(op), Item::Value(v, _)] => {
            range_query(name, vec![(*op, v.clone())])
        }
        [Item::Value(v, _), Item::Op(op), Item::Name(name)] => {
            range_query(name, vec![(op.flip(), v.clone())])
        }
        [
            Item::Value(a, _),
            Item::Op(op1),
            Item::Name(name),
            Item::Op(op2),
            Item::Value(b, _),
        ] => {
            let lt = |o: &Cmp| matches!(o, Cmp::Lt | Cmp::Le);
            let gt = |o: &Cmp| matches!(o, Cmp::Gt | Cmp::Ge);
            if !(lt(op1) && lt(op2) || gt(op1) && gt(op2)) {
                return None;
            }
            range_query(name, vec![(op1.flip(), a.clone()), (*op2, b.clone())])
        }
        _ => return None,
    };
    if matches!(query, FeatureQuery::Unknown) {
        return unknown();
    }
    let mut text = String::from("(");
    for (n, item) in items.iter().enumerate() {
        if n > 0 {
            text.push(' ');
        }
        match item {
            Item::Name(name) => text.push_str(&ident_text(name)),
            Item::Op(op) => text.push_str(op.symbol()),
            Item::Value(_, t) => text.push_str(t),
        }
    }
    text.push(')');
    Some((query, text.into()))
}

/// An identifier in ASCII lowercase, escaped as needed.
fn ident_text(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    serialize_ident(&name.to_ascii_lowercase(), &mut s);
    s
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
        MediaType::Other(_) => false,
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
        Condition::Feature(f, _) => eval_feature(f, device),
        Condition::Unknown(_) => Tri::Unknown,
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

    /// CSSOM "serialize a media query list" (as `MediaQueryList.media`
    /// reads it).
    #[test]
    fn serialization() {
        for (input, want) in [
            ("", ""),
            ("   ", ""),
            ("all", "all"),
            ("ALL", "all"),
            ("(min-width:700px)", "(min-width: 700px)"),
            ("( min-width :  700px )", "(min-width: 700px)"),
            ("SCREEN and (Min-Width:1px)", "screen and (min-width: 1px)"),
            ("(MIN-WIDTH: 40EM)", "(min-width: 40em)"),
            ("(width: 1.50px)", "(width: 1.5px)"),
            ("(min-width: 50VW)", "(min-width: 50vw)"),
            ("(min-width: 0)", "(min-width: 0)"),
            ("(color)", "(color)"),
            ("(COLOR)", "(color)"),
            ("(min-color: 8)", "(min-color: 8)"),
            ("(grid: 1)", "(grid: 1)"),
            ("(orientation:LANDSCAPE)", "(orientation: landscape)"),
            (
                "(prefers-color-scheme:Dark)",
                "(prefers-color-scheme: dark)",
            ),
            (
                "(-webkit-min-device-pixel-ratio:2)",
                "(-webkit-min-device-pixel-ratio: 2)",
            ),
            // Invalid queries.
            ("screen and", "not all"),
            ("garbage ((", "not all"),
            ("only", "not all"),
            (
                "(min-width: 1px) and (max-width: 2px) or (color)",
                "not all",
            ),
            ("screen,", "screen, not all"),
            (",screen", "not all, screen"),
            // Types and keywords.
            ("not print", "not print"),
            ("NOT PRINT", "not print"),
            ("only screen", "only screen"),
            ("ONLY SCREEN AND (COLOR)", "only screen and (color)"),
            ("not screen and (color)", "not screen and (color)"),
            ("not all and (color)", "not all and (color)"),
            ("all and (min-width:1px)", "(min-width: 1px)"),
            ("all and not (color)", "not (color)"),
            ("TV, Print", "tv, print"),
            ("screen,(min-width:1px)", "screen, (min-width: 1px)"),
            ("screen , print ,  (color)", "screen, print, (color)"),
            // Ranges.
            ("(400px <= width < 700px)", "(400px <= width < 700px)"),
            ("(400px<width<=700px)", "(400px < width <= 700px)"),
            ("(700px>=width>400px)", "(700px >= width > 400px)"),
            ("(width>=600px)", "(width >= 600px)"),
            ("(WIDTH = 600PX)", "(width = 600px)"),
            ("(700px>width)", "(700px > width)"),
            ("(height <= 30em)", "(height <= 30em)"),
            // Logic and nesting.
            ("not (color)", "not (color)"),
            ("(color) and (monochrome)", "(color) and (monochrome)"),
            (
                "(COLOR) OR (monochrome) or (grid)",
                "(color) or (monochrome) or (grid)",
            ),
            (
                "((min-width:1px) and (max-width:2px)) or (color)",
                "((min-width: 1px) and (max-width: 2px)) or (color)",
            ),
            (
                "not ((color) or (monochrome))",
                "not ((color) or (monochrome))",
            ),
            ("((((color))))", "(color)"),
            ("((not (color)))", "not (color)"),
            ("((not (color))) and (grid)", "(not (color)) and (grid)"),
            (
                "(color) and ((color) and (monochrome))",
                "(color) and ((color) and (monochrome))",
            ),
            ("screen and not (color)", "screen and not (color)"),
            (
                "screen and ((color) and (grid))",
                "screen and (color) and (grid)",
            ),
            // `<media-condition-without-or>`: a nested `or` keeps its parentheses.
            (
                "screen and ((color) or (grid))",
                "screen and ((color) or (grid))",
            ),
            (
                "NOT print and ((color) or (monochrome))",
                "not print and ((color) or (monochrome))",
            ),
            (
                "only screen and ((color) or (grid))",
                "only screen and ((color) or (grid))",
            ),
            ("all and ((color) or (grid))", "(color) or (grid)"),
            (
                "screen and (color) and ((a) or (b))",
                "screen and (color) and ((a) or (b))",
            ),
            // Media types are identifiers.
            ("\\31 tv", "\\31 tv"),
            ("\\31 tv and (color)", "\\31 tv and (color)"),
            ("T\\56  and (color)", "tv and (color)"),
            // Unknown features and `<general-enclosed>` stay as written.
            ("(foo)", "(foo)"),
            ("(Foo:Bar)", "(Foo:Bar)"),
            ("( foo:   bar )", "( foo: bar )"),
            ("(width: foo)", "(width: foo)"),
            ("(min-orientation: portrait)", "(min-orientation: portrait)"),
            ("(unknown) or (color)", "(unknown) or (color)"),
            ("(400px < width > 300px)", "(400px < width > 300px)"),
            ("foo(bar)", "foo(bar)"),
            ("screen and foo(bar)", "screen and foo(bar)"),
            ("not (unknown-feature)", "not (unknown-feature)"),
            // Ratios.
            ("(aspect-ratio:16/9)", "(aspect-ratio: 16 / 9)"),
            ("(MIN-ASPECT-RATIO:  4  /3)", "(min-aspect-ratio: 4 / 3)"),
            ("(aspect-ratio >= 1/1)", "(aspect-ratio >= 1 / 1)"),
            (
                "(device-aspect-ratio: 16/9)",
                "(device-aspect-ratio: 16 / 9)",
            ),
            ("(aspect-ratio: 1.5)", "(aspect-ratio: 1.5)"),
            // Resolutions.
            ("(min-resolution:2DPPX)", "(min-resolution: 2dppx)"),
            ("(resolution>=192dpi)", "(resolution >= 192dpi)"),
            ("(min-resolution: 2x)", "(min-resolution: 2x)"),
            ("(max-resolution: 1.5dppx)", "(max-resolution: 1.5dppx)"),
            ("(resolution: infinite)", "(resolution: infinite)"),
            ("(resolution: INFINITE)", "(resolution: infinite)"),
            // calc() and the other math functions.
            (
                "(min-width:calc( 500px  +  20em ))",
                "(min-width: calc(500px + 20em))",
            ),
            ("(min-width: CALC(1px*2))", "(min-width: calc(1px*2))"),
            ("(width: min(10px,20px))", "(width: min(10px,20px))"),
            (
                "(width: clamp(1px, 5px, 9px))",
                "(width: clamp(1px, 5px, 9px))",
            ),
            (
                "(100px < width < calc(100px + 1em))",
                "(100px < width < calc(100px + 1em))",
            ),
            (
                "(min-resolution: calc(1dppx + 1dppx))",
                "(min-resolution: calc(1dppx + 1dppx))",
            ),
            (
                "(min-width: calc(1px + 2dppx))",
                "(min-width: calc(1px + 2dppx))",
            ),
        ] {
            let list = MediaList::parse(input);
            assert_eq!(list.text(), want, "serializing {input:?}");
        }
    }

    /// The serialization parses back to an equal list that serializes the
    /// same way.
    #[test]
    fn serialization_round_trips() {
        let d = dev(1000.0, 800.0);
        for input in [
            "",
            "all",
            "(min-width:700px)",
            "SCREEN and (Min-Width:1px)",
            "screen and",
            "screen,",
            ",",
            "garbage ((",
            "only screen and (color), not print, tv",
            "(400px <= width < 700px), (700px>width)",
            "(700px>=width>400px)",
            "not ((color) or (monochrome))",
            "((min-width:1px) and (max-width:2px)) or (color)",
            "(color) and ((color) and (monochrome))",
            "all and not (color)",
            "(Foo:Bar), foo(bar), ( foo:   bar )",
            "(min-width: 1e400px), (max-width: 1e400px)",
            "(aspect-ratio:16/9), (min-aspect-ratio: 4 / 3), (aspect-ratio >= 1/1)",
            "(min-resolution:2DPPX), (resolution>=192dpi), (resolution: infinite)",
            "(min-width:calc( 500px  +  20em )), (width: min(10px,20px)), (min-width: 50vw)",
            "(width: 1.50px), (grid: 1), (min-color: 8), (orientation:LANDSCAPE)",
            "(-webkit-min-device-pixel-ratio:1), (min-width: 0)",
            "(width: calc(1px + (2px * 3))), (width: calc((((1px)))))",
            "(max-width: 25.4cm), (max-width: 27CM), (min-width: 3Q)",
            "screen and ((color) or (grid)), not print and ((a) or (b))",
            "\\31 tv, \\31 tv and (color), x\\ y",
        ] {
            let a = MediaList::parse(input);
            let b = MediaList::parse(a.text());
            assert_eq!(a, b, "{input:?} -> {:?}", a.text());
            assert_eq!(a.text(), b.text(), "{input:?}");
            assert_eq!(a.evaluate(&d), b.evaluate(&d), "{input:?}");
        }
    }

    /// A block that fails to parse as a condition is kept as written once,
    /// not once per enclosing level.
    #[test]
    fn failing_nesting_is_not_serialized_per_level() {
        let payload = "x ".repeat(100_000);
        let depth = 250;
        let q = format!("{}({payload}){}", "(".repeat(depth), " and)".repeat(depth));
        let start = std::time::Instant::now();
        let a = MediaList::parse(&q);
        let elapsed = start.elapsed();
        assert_eq!(MediaList::parse(a.text()), a);
        assert!(a.text().len() < 2 * q.len(), "{}", a.text().len());
        assert!(elapsed.as_millis() < 500, "{elapsed:?}");
    }

    #[test]
    fn serialization_of_hostile_nesting() {
        // Beyond the parser's nesting limit the contents are dropped; the
        // result still serializes and parses back.
        for depth in [10, 200, 300, 5000] {
            let deep = format!("{}(color){}", "(".repeat(depth), ")".repeat(depth));
            let a = MediaList::parse(&deep);
            assert_eq!(MediaList::parse(a.text()), a, "depth {depth}");
            let nots = format!("{}(color){}", "not (".repeat(depth), ")".repeat(depth));
            let a = MediaList::parse(&nots);
            assert_eq!(MediaList::parse(a.text()), a, "depth {depth}");
        }
        let a = MediaList::parse(&format!("{}1px{}", "calc(".repeat(300), ")".repeat(300)));
        assert_eq!(MediaList::parse(a.text()), a);
    }
}
