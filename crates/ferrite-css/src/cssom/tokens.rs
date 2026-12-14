//! The token path: values the style system validates but does not store
//! (the longhands that parse to `Specified::Unstored`) keep their component
//! values. They are serialized normalised: keywords and function names
//! lower-cased, whitespace collapsed, a single space after each comma.
//! Splitting a shorthand's tokens into those longhands is token-based
//! (`transition`, `animation`, the box-like `scroll-*` shorthands, ...).

use std::sync::Arc;

use crate::parser::split_on_commas;
use crate::properties::longhands::L;
use crate::syntax::{ComponentValue, Token, serialize_component_values};

/// Longhands whose identifiers are author-defined names (case-sensitive).
fn keeps_idents(l: L) -> bool {
    matches!(
        l,
        L::TransitionProperty | L::AnimationName | L::ContainerName | L::WillChange
    )
}

/// Largest nesting the normaliser descends (the parser's own bound).
const MAX_DEPTH: usize = crate::parser::MAX_NESTING_DEPTH;

fn normalize_values(values: &[ComponentValue], lower: bool, depth: usize) -> Vec<ComponentValue> {
    let mut out: Vec<ComponentValue> = Vec::with_capacity(values.len());
    let mut space = false;
    for v in values {
        let item = match v {
            ComponentValue::Token(Token::Whitespace) => {
                space = true;
                continue;
            }
            ComponentValue::Token(Token::Comma) => {
                out.push(ComponentValue::Token(Token::Comma));
                space = true;
                continue;
            }
            ComponentValue::Token(Token::Ident(s)) if lower && !s.starts_with("--") => {
                ComponentValue::Token(Token::Ident(Arc::from(s.to_ascii_lowercase())))
            }
            ComponentValue::Token(Token::Dimension(n, unit)) => {
                ComponentValue::Token(Token::Dimension(*n, Arc::from(unit.to_ascii_lowercase())))
            }
            ComponentValue::Token(t) => ComponentValue::Token(t.clone()),
            ComponentValue::Function { name, args } => ComponentValue::Function {
                name: Arc::from(name.to_ascii_lowercase()),
                args: if depth < MAX_DEPTH {
                    normalize_values(args, lower, depth + 1)
                } else {
                    args.clone()
                },
            },
            ComponentValue::Block { kind, contents } => ComponentValue::Block {
                kind: *kind,
                contents: if depth < MAX_DEPTH {
                    normalize_values(contents, lower, depth + 1)
                } else {
                    contents.clone()
                },
            },
        };
        if space && !out.is_empty() {
            out.push(ComponentValue::Token(Token::Whitespace));
        }
        space = false;
        out.push(item);
    }
    out
}

/// Normalised text of the value of longhand `l`.
pub(crate) fn normalized_text(values: &[ComponentValue], l: L) -> String {
    serialize_component_values(&normalize_values(values, !keeps_idents(l), 0))
}

/// Text of a value as written, trimmed (custom properties, `var()`).
pub(crate) fn trimmed_text(values: &[ComponentValue]) -> String {
    let start = values
        .iter()
        .position(|v| !v.is_whitespace())
        .unwrap_or(values.len());
    let end = values
        .iter()
        .rposition(|v| !v.is_whitespace())
        .map_or(start, |e| e + 1);
    serialize_component_values(values.get(start..end).unwrap_or(&[]))
}

/// Text of a shorthand's whole value, normalised for the "declared as a
/// whole" fallback.
pub(crate) fn shorthand_text(values: &[ComponentValue]) -> String {
    serialize_component_values(&normalize_values(values, true, 0))
}

/// Split a top-level, comma-separated list into items; each item is its
/// non-whitespace component values.
fn items(values: &[ComponentValue]) -> Vec<Vec<&ComponentValue>> {
    split_on_commas(values)
        .into_iter()
        .map(|g| g.iter().filter(|v| !v.is_whitespace()).collect())
        .collect()
}

fn text_of(v: &ComponentValue, lower: bool) -> String {
    serialize_component_values(&normalize_values(std::slice::from_ref(v), lower, 0))
}

fn ident_of(v: &ComponentValue) -> Option<String> {
    match v {
        ComponentValue::Token(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

fn is_time(v: &ComponentValue) -> bool {
    matches!(v, ComponentValue::Token(Token::Dimension(_, u))
        if u.eq_ignore_ascii_case("s") || u.eq_ignore_ascii_case("ms"))
        || matches!(v, ComponentValue::Function { name, .. }
            if ["calc", "min", "max", "clamp"].iter().any(|f| name.eq_ignore_ascii_case(f)))
}

const EASING_KEYWORDS: &[&str] = &[
    "ease",
    "linear",
    "ease-in",
    "ease-out",
    "ease-in-out",
    "step-start",
    "step-end",
];

fn is_easing(v: &ComponentValue) -> bool {
    match v {
        ComponentValue::Token(Token::Ident(s)) => {
            EASING_KEYWORDS.iter().any(|k| s.eq_ignore_ascii_case(k))
        }
        ComponentValue::Function { name, .. } => ["cubic-bezier", "steps", "linear"]
            .iter()
            .any(|f| name.eq_ignore_ascii_case(f)),
        _ => false,
    }
}

type Split = Vec<(L, String)>;

/// Join per-item values into per-longhand comma lists.
fn join(columns: &[(L, Vec<String>)]) -> Split {
    columns.iter().map(|(l, v)| (*l, v.join(", "))).collect()
}

/// `transition` into its five longhands (CSS Transitions 2 §2.3).
pub(crate) fn split_transition(values: &[ComponentValue]) -> Option<Split> {
    let mut prop = Vec::new();
    let mut dur = Vec::new();
    let mut ease = Vec::new();
    let mut delay = Vec::new();
    let mut beh = Vec::new();
    for item in items(values) {
        let (mut p, mut d, mut e, mut dl, mut b) = (None, None, None, None, None);
        for v in item {
            if is_time(v) {
                if d.is_none() {
                    d = Some(text_of(v, true));
                } else if dl.is_none() {
                    dl = Some(text_of(v, true));
                } else {
                    return None;
                }
            } else if is_easing(v) && e.is_none() {
                e = Some(text_of(v, true));
            } else if let Some(id) = ident_of(v)
                && (id == "normal" || id == "allow-discrete")
                && b.is_none()
            {
                b = Some(id);
            } else if p.is_none() {
                p = Some(text_of(v, false));
            } else {
                return None;
            }
        }
        prop.push(p.unwrap_or_else(|| "all".into()));
        dur.push(d.unwrap_or_else(|| "0s".into()));
        ease.push(e.unwrap_or_else(|| "ease".into()));
        delay.push(dl.unwrap_or_else(|| "0s".into()));
        beh.push(b.unwrap_or_else(|| "normal".into()));
    }
    Some(join(&[
        (L::TransitionProperty, prop),
        (L::TransitionDuration, dur),
        (L::TransitionTimingFunction, ease),
        (L::TransitionDelay, delay),
        (L::TransitionBehavior, beh),
    ]))
}

/// `animation` into its eight longhands (CSS Animations 1 §3.9).
pub(crate) fn split_animation(values: &[ComponentValue]) -> Option<Split> {
    let mut cols: [Vec<String>; 8] = Default::default();
    for item in items(values) {
        let mut name = None;
        let (mut d, mut e, mut dl, mut it, mut dir, mut fill, mut play) =
            (None, None, None, None, None, None, None);
        for v in item {
            let id = ident_of(v);
            let idr = id.as_deref();
            if is_time(v) {
                if d.is_none() {
                    d = Some(text_of(v, true));
                } else if dl.is_none() {
                    dl = Some(text_of(v, true));
                } else {
                    return None;
                }
            } else if is_easing(v) && e.is_none() {
                e = Some(text_of(v, true));
            } else if matches!(v, ComponentValue::Token(Token::Number(_))) && it.is_none() {
                it = Some(text_of(v, true));
            } else if idr == Some("infinite") && it.is_none() {
                it = Some("infinite".into());
            } else if matches!(
                idr,
                Some("normal" | "reverse" | "alternate" | "alternate-reverse")
            ) && dir.is_none()
            {
                dir = id.clone();
            } else if matches!(idr, Some("forwards" | "backwards" | "both")) && fill.is_none() {
                fill = id.clone();
            } else if matches!(idr, Some("running" | "paused")) && play.is_none() {
                play = id.clone();
            } else if idr == Some("none") && name.is_none() {
                name = Some("none".to_string());
            } else if idr == Some("none") && fill.is_none() {
                fill = Some("none".to_string());
            } else if name.is_none() {
                name = Some(match v {
                    ComponentValue::Token(Token::String(_)) => text_of(v, false),
                    _ => text_of(v, false),
                });
            } else {
                return None;
            }
        }
        let defaults = ["none", "0s", "ease", "0s", "1", "normal", "none", "running"];
        let got = [name, d, e, dl, it, dir, fill, play];
        for ((col, g), dflt) in cols.iter_mut().zip(got).zip(defaults) {
            col.push(g.unwrap_or_else(|| dflt.to_string()));
        }
    }
    let [name, dur, ease, delay, iter, dir, fill, play] = cols;
    Some(join(&[
        (L::AnimationName, name),
        (L::AnimationDuration, dur),
        (L::AnimationTimingFunction, ease),
        (L::AnimationDelay, delay),
        (L::AnimationIterationCount, iter),
        (L::AnimationDirection, dir),
        (L::AnimationFillMode, fill),
        (L::AnimationPlayState, play),
    ]))
}

/// A one-to-four value box shorthand (`scroll-margin`, `scroll-padding`)
/// into its four sides.
pub(crate) fn split_box(values: &[ComponentValue], sides: &[L]) -> Option<Split> {
    let vals: Vec<String> = values
        .iter()
        .filter(|v| !v.is_whitespace())
        .map(|v| text_of(v, true))
        .collect();
    let [t, r, b, l] = match vals.as_slice() {
        [a] => [a, a, a, a],
        [a, b] => [a, b, a, b],
        [a, b, c] => [a, b, c, b],
        [a, b, c, d] => [a, b, c, d],
        _ => return None,
    };
    let texts = [t, r, b, l];
    Some(
        sides
            .iter()
            .zip(texts)
            .map(|(l, t)| (*l, t.clone()))
            .collect(),
    )
}

/// A one-or-two value shorthand (`overscroll-behavior`).
pub(crate) fn split_pair(values: &[ComponentValue], sides: &[L]) -> Option<Split> {
    let vals: Vec<String> = values
        .iter()
        .filter(|v| !v.is_whitespace())
        .map(|v| text_of(v, true))
        .collect();
    let (a, b) = match vals.as_slice() {
        [a] => (a, a),
        [a, b] => (a, b),
        _ => return None,
    };
    match sides {
        [x, y] => Some(vec![(*x, a.clone()), (*y, b.clone())]),
        _ => None,
    }
}

/// `contain-intrinsic-size: [ auto? [ none | <length> ] ]{1,2}`: an `auto`
/// belongs to the value after it.
pub(crate) fn split_contain_intrinsic(values: &[ComponentValue], sides: &[L]) -> Option<Split> {
    let mut groups: Vec<String> = Vec::with_capacity(2);
    let mut auto = false;
    for v in values.iter().filter(|v| !v.is_whitespace()) {
        let text = text_of(v, true);
        if !auto && text == "auto" {
            auto = true;
            continue;
        }
        groups.push(if auto { format!("auto {text}") } else { text });
        auto = false;
    }
    if auto {
        return None;
    }
    let (a, b) = match groups.as_slice() {
        [a] => (a, a),
        [a, b] => (a, b),
        _ => return None,
    };
    match sides {
        [x, y] => Some(vec![(*x, a.clone()), (*y, b.clone())]),
        _ => None,
    }
}

/// `columns: <'column-width'> || <'column-count'>`.
pub(crate) fn split_columns(values: &[ComponentValue]) -> Option<Split> {
    let vals: Vec<&ComponentValue> = values.iter().filter(|v| !v.is_whitespace()).collect();
    let (mut width, mut count) = (None, None);
    for v in &vals {
        let is_auto = ident_of(v).as_deref() == Some("auto");
        if matches!(v, ComponentValue::Token(Token::Number(_))) {
            count = Some(text_of(v, true));
        } else if is_auto {
            // `auto` fills whichever side is still free.
            if width.is_none() && count.is_some() {
                width = Some("auto".to_string());
            } else if count.is_none() && width.is_some() {
                count = Some("auto".to_string());
            } else if width.is_none() {
                width = Some("auto".to_string());
            } else {
                count = Some("auto".to_string());
            }
        } else {
            width = Some(text_of(v, true));
        }
    }
    Some(vec![
        (L::ColumnWidth, width.unwrap_or_else(|| "auto".into())),
        (L::ColumnCount, count.unwrap_or_else(|| "auto".into())),
    ])
}

/// `column-rule: <width> || <style> || <color>`.
pub(crate) fn split_column_rule(values: &[ComponentValue]) -> Option<Split> {
    const STYLES: &[&str] = &[
        "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset",
        "outset",
    ];
    const WIDTHS: &[&str] = &["thin", "medium", "thick"];
    let (mut w, mut s, mut c) = (None, None, None);
    for v in values.iter().filter(|v| !v.is_whitespace()) {
        let id = ident_of(v);
        match v {
            ComponentValue::Token(Token::Dimension(..) | Token::Number(_))
            | ComponentValue::Function { .. }
                if w.is_none()
                    && !matches!(v, ComponentValue::Function { name, .. }
                        if is_color_function(name)) =>
            {
                w = Some(text_of(v, true));
            }
            _ => match id.as_deref() {
                Some(k) if WIDTHS.contains(&k) && w.is_none() => w = Some(k.to_string()),
                Some(k) if STYLES.contains(&k) && s.is_none() => s = Some(k.to_string()),
                _ if c.is_none() => c = Some(text_of(v, true)),
                _ => return None,
            },
        }
    }
    Some(vec![
        (L::ColumnRuleWidth, w.unwrap_or_else(|| "medium".into())),
        (L::ColumnRuleStyle, s.unwrap_or_else(|| "none".into())),
        (
            L::ColumnRuleColor,
            c.unwrap_or_else(|| "currentcolor".into()),
        ),
    ])
}

fn is_color_function(name: &str) -> bool {
    [
        "rgb",
        "rgba",
        "hsl",
        "hsla",
        "hwb",
        "lab",
        "lch",
        "oklab",
        "oklch",
        "color",
        "color-mix",
        "light-dark",
    ]
    .iter()
    .any(|f| name.eq_ignore_ascii_case(f))
}

/// `overscroll-behavior` etc. keep their own longhands; `page-break-*`
/// map onto the `break-*` longhand (CSS Fragmentation 3 §3.4.1).
pub(crate) fn split_page_break(values: &[ComponentValue], l: L) -> Option<Split> {
    let v = values
        .iter()
        .find(|v| !v.is_whitespace())
        .and_then(ident_of)?;
    let mapped = match v.as_str() {
        "always" => "page".to_string(),
        other => other.to_string(),
    };
    Some(vec![(l, mapped)])
}

/// `container: <name># / <type>`.
pub(crate) fn split_container(values: &[ComponentValue]) -> Option<Split> {
    let mut name = Vec::new();
    let mut ty = Vec::new();
    let mut after_slash = false;
    for v in values.iter().filter(|v| !v.is_whitespace()) {
        if matches!(v, ComponentValue::Token(Token::Delim('/'))) {
            after_slash = true;
        } else if after_slash {
            ty.push(text_of(v, true));
        } else {
            name.push(text_of(v, false));
        }
    }
    Some(vec![
        (L::ContainerName, name.join(" ")),
        (
            L::ContainerType,
            if ty.is_empty() {
                "normal".to_string()
            } else {
                ty.join(" ")
            },
        ),
    ])
}
