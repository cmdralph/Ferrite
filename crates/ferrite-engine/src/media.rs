//! Media query evaluation for the engine's own uses: `<link media>`,
//! `<style media>`, `<source media>` and the conditions of `sizes`.
//!
//! STOPGAP, isolated here on purpose: `ferrite-css` owns media queries
//! (Media Queries 4) and its API replaces [`media_list_matches`] and
//! [`media_condition_matches`] when it is available. Until then this
//! evaluates the subset that decides whether a sheet or image source
//! applies on real sites:
//!
//! - media types (`all`, `screen`, `print`, ... with `not` / `only`),
//! - `and` / `or` / `not` conditions over parenthesized features,
//! - `width`, `height`, `device-width`, `device-height` (with `min-`/`max-`
//!   prefixes and the MQ4 range syntax `(width >= 600px)`,
//!   `(400px < width < 800px)`), `orientation`, `aspect-ratio`,
//!   `resolution` / `-webkit-device-pixel-ratio`, `prefers-color-scheme`,
//!   `prefers-reduced-motion`, `hover`, `pointer`, `any-hover`,
//!   `any-pointer`, `color`, `monochrome`, `scripting`, `forced-colors`,
//!   `prefers-contrast`.
//!
//! Anything this cannot parse or does not know is treated as matching
//! (so a sheet is never dropped because of this stopgap) and reported to
//! the compat log.

use ferrite_css::Device;
use ferrite_gfx::compat::{CompatArea, report};

/// Root font size used for `em`/`rem` in media queries (Media Queries 4
/// §1.3: relative units are based on the initial value of `font-size`).
const MQ_FONT_SIZE: f32 = 16.0;

/// Maximum length of a media attribute that is evaluated (longer lists
/// are treated as matching).
const MAX_MEDIA_LEN: usize = 4096;

/// Whether a media query list (the value of a `media` attribute) matches
/// `device`. An empty list matches (HTML §2.4.? "valid media query list":
/// the default is `all`).
pub(crate) fn media_list_matches(list: &str, device: &Device) -> bool {
    let list = list.trim();
    if list.is_empty() {
        return true;
    }
    if list.len() > MAX_MEDIA_LEN {
        report(
            CompatArea::Css,
            "media query list too long (assumed to match)",
            "",
        );
        return true;
    }
    let lower = list.to_ascii_lowercase();
    let queries = split_top_level(&lower, ',');
    let mut any_parsed = false;
    for query in &queries {
        match eval_query(query.trim(), device) {
            Some(true) => return true,
            Some(false) => any_parsed = true,
            None => {
                report(
                    CompatArea::Css,
                    "media query (unsupported syntax, assumed to match)",
                    query.trim(),
                );
                return true;
            }
        }
    }
    // MQ4 §2.1: a list of only empty queries is "all".
    !any_parsed
}

/// Evaluate a `<media-condition>` (as used by `sizes`). `None` when it does
/// not parse.
pub(crate) fn media_condition_matches(condition: &str, device: &Device) -> Option<bool> {
    let lower = condition.trim().to_ascii_lowercase();
    let tokens = tokenize(&lower)?;
    let mut p = CondParser {
        tokens: &tokens,
        pos: 0,
        device,
    };
    let result = p.condition()?;
    (p.pos == tokens.len()).then_some(result)
}

/// Split at `sep` outside parentheses.
fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(s.get(start..i).unwrap_or(""));
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s.get(start..).unwrap_or(""));
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Open,
    Close,
    Colon,
    /// `<`, `<=`, `>`, `>=`, `=`.
    Op(&'static str),
    /// A number with an optional unit (`600px`, `2`, `1.5dppx`).
    Num(f32, String),
    Slash,
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match b {
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' => i += 1,
            b'(' => {
                out.push(Tok::Open);
                i += 1;
            }
            b')' => {
                out.push(Tok::Close);
                i += 1;
            }
            b':' => {
                out.push(Tok::Colon);
                i += 1;
            }
            b'/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            b'<' | b'>' | b'=' => {
                let eq = bytes.get(i + 1) == Some(&b'=');
                let op = match (b, eq) {
                    (b'<', true) => "<=",
                    (b'<', false) => "<",
                    (b'>', true) => ">=",
                    (b'>', false) => ">",
                    _ => "=",
                };
                out.push(Tok::Op(op));
                i += if eq && b != b'=' { 2 } else { 1 };
            }
            b'0'..=b'9' | b'.' | b'+' => {
                let start = i;
                i += 1;
                while bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'.' || *c == b'e')
                {
                    i += 1;
                }
                let num: f32 = s.get(start..i)?.parse().ok()?;
                let unit_start = i;
                while bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'%')
                {
                    i += 1;
                }
                out.push(Tok::Num(num, s.get(unit_start..i)?.to_string()));
            }
            b'-' if bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_digit() || *c == b'.') =>
            {
                let start = i;
                i += 1;
                while bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'.')
                {
                    i += 1;
                }
                let num: f32 = s.get(start..i)?.parse().ok()?;
                let unit_start = i;
                while bytes.get(i).is_some_and(|c| c.is_ascii_alphabetic()) {
                    i += 1;
                }
                out.push(Tok::Num(num, s.get(unit_start..i)?.to_string()));
            }
            c if c.is_ascii_alphabetic() || c == b'-' || c == b'_' => {
                let start = i;
                while bytes
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
                {
                    i += 1;
                }
                out.push(Tok::Ident(s.get(start..i)?.to_string()));
            }
            _ => return None,
        }
        if out.len() > 512 {
            return None;
        }
    }
    Some(out)
}

/// One media query: `[not|only] <type> [and <condition>]` or `<condition>`.
fn eval_query(query: &str, device: &Device) -> Option<bool> {
    if query.is_empty() {
        // An empty query in a non-empty list is "not all" (MQ4 §3).
        return Some(false);
    }
    let tokens = tokenize(query)?;
    let mut p = CondParser {
        tokens: &tokens,
        pos: 0,
        device,
    };
    if matches!(tokens.first(), Some(Tok::Open))
        || matches!(tokens.first(), Some(Tok::Ident(n)) if n == "not")
            && matches!(tokens.get(1), Some(Tok::Open))
    {
        let r = p.condition()?;
        return (p.pos == tokens.len()).then_some(r);
    }
    let mut negate = false;
    if let Some(Tok::Ident(w)) = p.peek() {
        if w == "not" {
            negate = true;
            p.pos += 1;
        } else if w == "only" {
            p.pos += 1;
        }
    }
    let Some(Tok::Ident(media_type)) = p.next() else {
        return None;
    };
    let type_matches = match media_type.as_str() {
        "all" => true,
        "screen" => !device.media_type_print,
        "print" => device.media_type_print,
        // Deprecated media types match nothing (MQ4 §2.3).
        "tty" | "tv" | "projection" | "handheld" | "braille" | "embossed" | "aural" | "speech" => {
            false
        }
        _ => false,
    };
    let mut result = type_matches;
    if let Some(Tok::Ident(w)) = p.peek()
        && w == "and"
    {
        p.pos += 1;
        let cond = p.condition_without_or()?;
        result = result && cond;
    }
    if p.pos != tokens.len() {
        return None;
    }
    Some(result != negate)
}

struct CondParser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    device: &'a Device,
}

impl CondParser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&Tok> {
        let t = self.tokens.get(self.pos);
        self.pos += 1;
        t
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(w)) if w == word)
    }

    /// `<media-condition>`: `not <in-parens>` | `<in-parens> [and|or ...]*`.
    fn condition(&mut self) -> Option<bool> {
        if self.is_word("not") {
            self.pos += 1;
            return self.in_parens().map(|v| !v);
        }
        let mut value = self.in_parens()?;
        if self.is_word("and") {
            while self.is_word("and") {
                self.pos += 1;
                let next = self.in_parens()?;
                value = value && next;
            }
        } else if self.is_word("or") {
            while self.is_word("or") {
                self.pos += 1;
                let next = self.in_parens()?;
                value = value || next;
            }
        }
        Some(value)
    }

    /// `<media-condition-without-or>`.
    fn condition_without_or(&mut self) -> Option<bool> {
        if self.is_word("not") {
            self.pos += 1;
            return self.in_parens().map(|v| !v);
        }
        let mut value = self.in_parens()?;
        while self.is_word("and") {
            self.pos += 1;
            let next = self.in_parens()?;
            value = value && next;
        }
        Some(value)
    }

    /// `( <condition> )` or `( <feature> )`.
    fn in_parens(&mut self) -> Option<bool> {
        if self.next()? != &Tok::Open {
            return None;
        }
        let nested = matches!(self.peek(), Some(Tok::Open))
            || (self.is_word("not") && matches!(self.tokens.get(self.pos + 1), Some(Tok::Open)));
        let value = if nested {
            self.condition()?
        } else {
            self.feature()?
        };
        if self.next()? != &Tok::Close {
            return None;
        }
        Some(value)
    }

    /// A media feature, from just after `(` to just before `)`.
    fn feature(&mut self) -> Option<bool> {
        let start = self.pos;
        let mut end = start;
        while self.tokens.get(end).is_some_and(|t| *t != Tok::Close) {
            end += 1;
        }
        let parts = self.tokens.get(start..end)?;
        self.pos = end;
        let device = self.device;
        match parts {
            [Tok::Ident(name)] => Some(boolean_feature(name, device)),
            [Tok::Ident(name), Tok::Colon, value @ ..] => plain_feature(name, value, device),
            [Tok::Ident(name), Tok::Op(op), value @ ..] => {
                let v = feature_value(name, device)?;
                let x = value_number(name, value)?;
                Some(compare(v, op, x))
            }
            [value @ .., Tok::Op(op), Tok::Ident(name)] if !value.is_empty() => {
                let v = feature_value(name, device)?;
                let x = value_number(name, value)?;
                Some(compare(x, op, v))
            }
            _ => range_between(parts, device),
        }
    }
}

/// `a < width < b`.
fn range_between(parts: &[Tok], device: &Device) -> Option<bool> {
    let name_at = parts
        .iter()
        .position(|t| matches!(t, Tok::Ident(n) if feature_value(n, device).is_some()))?;
    let Some(Tok::Ident(name)) = parts.get(name_at) else {
        return None;
    };
    let (Some(Tok::Op(op1)), Some(Tok::Op(op2))) =
        (parts.get(name_at.checked_sub(1)?), parts.get(name_at + 1))
    else {
        return None;
    };
    let low = value_number(name, parts.get(..name_at - 1)?)?;
    let high = value_number(name, parts.get(name_at + 2..)?)?;
    let v = feature_value(name, device)?;
    Some(compare(low, op1, v) && compare(v, op2, high))
}

fn compare(a: f32, op: &str, b: f32) -> bool {
    const EPS: f32 = 1e-4;
    match op {
        "<" => a < b - EPS,
        "<=" => a <= b + EPS,
        ">" => a > b + EPS,
        ">=" => a >= b - EPS,
        _ => (a - b).abs() <= EPS,
    }
}

/// Numeric value of a range feature on `device`.
fn feature_value(name: &str, device: &Device) -> Option<f32> {
    let w = device.viewport.width;
    let h = device.viewport.height;
    Some(match name {
        "width" | "device-width" => w,
        "height" | "device-height" => h,
        "aspect-ratio" | "device-aspect-ratio" => {
            if h > 0.0 {
                w / h
            } else {
                0.0
            }
        }
        "resolution" | "device-pixel-ratio" | "-webkit-device-pixel-ratio" => {
            device.device_pixel_ratio
        }
        "color" => 8.0,
        "monochrome" | "color-index" | "grid" => 0.0,
        _ => return None,
    })
}

/// Parse the value side of a range feature into the feature's canonical
/// unit (px for lengths, dppx for resolution).
fn value_number(name: &str, value: &[Tok]) -> Option<f32> {
    match value {
        [Tok::Num(n, unit)] => {
            if name.contains("resolution") {
                resolution(*n, unit)
            } else if name.contains("ratio") {
                unit.is_empty().then_some(*n)
            } else if matches!(name, "color" | "monochrome" | "color-index" | "grid") {
                Some(*n)
            } else {
                length_px(*n, unit)
            }
        }
        [Tok::Num(a, u1), Tok::Slash, Tok::Num(b, u2)]
            if u1.is_empty() && u2.is_empty() && *b != 0.0 =>
        {
            Some(a / b)
        }
        _ => None,
    }
}

/// A length in CSS px (absolute units and font-relative units against the
/// initial font size; viewport units are not allowed in media queries).
pub(crate) fn length_px(n: f32, unit: &str) -> Option<f32> {
    let px = match unit {
        "px" => n,
        "" if n == 0.0 => 0.0,
        "em" | "rem" => n * MQ_FONT_SIZE,
        "ex" | "ch" => n * MQ_FONT_SIZE / 2.0,
        "in" => n * 96.0,
        "cm" => n * 96.0 / 2.54,
        "mm" => n * 96.0 / 25.4,
        "q" => n * 96.0 / 101.6,
        "pt" => n * 96.0 / 72.0,
        "pc" => n * 16.0,
        _ => return None,
    };
    px.is_finite().then_some(px)
}

fn resolution(n: f32, unit: &str) -> Option<f32> {
    match unit {
        "dppx" | "x" | "" => Some(n),
        "dpi" => Some(n / 96.0),
        "dpcm" => Some(n * 2.54 / 96.0),
        _ => None,
    }
}

/// `(name)` in boolean context (MQ4 §2.4.2).
fn boolean_feature(name: &str, device: &Device) -> bool {
    match name {
        "hover" | "any-hover" | "pointer" | "any-pointer" | "color" | "width" | "height" => true,
        "monochrome" | "grid" | "color-index" | "prefers-reduced-transparency" => false,
        "prefers-reduced-motion" => device.prefers_reduced_motion,
        "forced-colors" | "inverted-colors" | "prefers-contrast" => false,
        _ => {
            report(
                CompatArea::Css,
                "media feature (unknown, assumed to match)",
                name,
            );
            true
        }
    }
}

/// `(name: value)`.
fn plain_feature(name: &str, value: &[Tok], device: &Device) -> Option<bool> {
    let ident = match value {
        [Tok::Ident(v)] => Some(v.as_str()),
        _ => None,
    };
    let (prefix, base) = if let Some(b) = name.strip_prefix("min-") {
        (Some(">="), b)
    } else if let Some(b) = name.strip_prefix("max-") {
        (Some("<="), b)
    } else if let Some(b) = name.strip_prefix("-webkit-min-") {
        (Some(">="), b)
    } else if let Some(b) = name.strip_prefix("-webkit-max-") {
        (Some("<="), b)
    } else {
        (None, name)
    };
    if let Some(v) = feature_value(base, device) {
        let x = value_number(base, value)?;
        return Some(compare(v, prefix.unwrap_or("="), x));
    }
    if prefix.is_some() {
        report(
            CompatArea::Css,
            "media feature (unknown, assumed to match)",
            name,
        );
        return Some(true);
    }
    let ident = ident?;
    Some(match name {
        "orientation" => {
            let portrait = device.viewport.height >= device.viewport.width;
            match ident {
                "portrait" => portrait,
                "landscape" => !portrait,
                _ => return None,
            }
        }
        "prefers-color-scheme" => match ident {
            "dark" => device.prefers_dark,
            "light" => !device.prefers_dark,
            _ => return None,
        },
        "prefers-reduced-motion" => match ident {
            "reduce" => device.prefers_reduced_motion,
            "no-preference" => !device.prefers_reduced_motion,
            _ => return None,
        },
        "hover" | "any-hover" => ident == "hover",
        "pointer" | "any-pointer" => ident == "fine",
        // No script execution until Milestone 4.
        "scripting" => ident == "none",
        "forced-colors" | "inverted-colors" => ident == "none",
        "prefers-contrast" | "prefers-reduced-transparency" | "prefers-reduced-data" => {
            ident == "no-preference"
        }
        "display-mode" => ident == "browser",
        "update" => ident == "fast",
        "overflow-block" => ident == "scroll",
        "overflow-inline" => ident == "scroll",
        "color-gamut" => ident == "srgb",
        "dynamic-range" | "video-dynamic-range" => ident == "standard",
        _ => {
            report(
                CompatArea::Css,
                "media feature (unknown, assumed to match)",
                name,
            );
            true
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::Size;

    fn device(w: f32, h: f32) -> Device {
        Device {
            viewport: Size::new(w, h),
            ..Device::default()
        }
    }

    #[test]
    fn media_types_and_features() {
        let d = device(1000.0, 800.0);
        for (list, expected) in [
            ("", true),
            ("all", true),
            ("screen", true),
            ("print", false),
            ("only screen", true),
            ("not print", true),
            ("not screen", false),
            ("print, screen", true),
            ("speech", false),
            ("screen and (min-width: 600px)", true),
            ("screen and (min-width: 1200px)", false),
            ("(max-width: 999px)", false),
            ("(max-width: 1000px)", true),
            ("(min-width: 40em)", true),
            ("(width >= 1000px)", true),
            ("(width < 1000px)", false),
            ("(500px <= width <= 1200px)", true),
            ("(500px < width < 900px)", false),
            ("(orientation: landscape)", true),
            ("(orientation: portrait)", false),
            ("(prefers-color-scheme: dark)", false),
            ("(prefers-color-scheme: light)", true),
            ("(min-resolution: 2dppx)", false),
            ("(-webkit-min-device-pixel-ratio: 1)", true),
            ("(min-aspect-ratio: 16/9)", false),
            ("(hover: hover) and (pointer: fine)", true),
            ("not (min-width: 600px)", false),
            ("(max-width: 500px), (min-width: 900px)", true),
            ("((min-width: 600px) and (max-width: 1100px))", true),
            ("(scripting: none)", true),
        ] {
            assert_eq!(media_list_matches(list, &d), expected, "{list:?}");
        }
    }

    #[test]
    fn unsupported_syntax_matches() {
        let d = device(100.0, 100.0);
        assert!(media_list_matches("screen and (foo-bar: baz)", &d));
        assert!(media_list_matches("@@@", &d));
        assert!(media_list_matches(&"(".repeat(10_000), &d));
    }

    #[test]
    fn conditions_for_sizes() {
        let d = device(500.0, 800.0);
        assert_eq!(
            media_condition_matches("(max-width: 600px)", &d),
            Some(true)
        );
        assert_eq!(
            media_condition_matches("(min-width: 600px)", &d),
            Some(false)
        );
        assert_eq!(media_condition_matches("garbage (", &d), None);
    }
}
