//! HTML's attribute-value microsyntaxes used by the rendering rules:
//!
//! - numbers: HTML §2.3.4.1 "rules for parsing integers", §2.3.4.2 "rules
//!   for parsing non-negative integers", §2.3.4.4 "rules for parsing
//!   dimension values" and "rules for parsing nonzero dimension values"
//!   (<https://html.spec.whatwg.org/multipage/common-microsyntaxes.html#numbers>);
//! - colors: HTML §2.3.6 "rules for parsing a legacy color value"
//!   (<https://html.spec.whatwg.org/multipage/common-microsyntaxes.html#colours>);
//! - HTML §15.3.4 "rules for parsing a legacy font size".
//!
//! Every function takes hostile input: work is linear in the input, nothing
//! allocates more than a bounded buffer, and numbers are saturated or
//! clamped instead of overflowing (the spec's numbers are unbounded).

use std::fmt::Write as _;

/// ASCII whitespace (Infra): TAB, LF, FF, CR, SPACE.
#[inline]
pub(crate) fn is_ascii_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
}

#[inline]
fn skip_ascii_ws(s: &str) -> &str {
    s.trim_start_matches(is_ascii_ws)
}

/// Strip leading and trailing ASCII whitespace.
#[inline]
pub(crate) fn strip_ascii_ws(s: &str) -> &str {
    s.trim_matches(is_ascii_ws)
}

/// HTML §2.3.4.1 "rules for parsing integers". `None` is the spec's
/// "error". Values beyond the `i64` range saturate.
pub fn parse_integer(input: &str) -> Option<i64> {
    // Steps 3-4: skip ASCII whitespace.
    let s = skip_ascii_ws(input);
    let mut bytes = s.bytes().peekable();
    // Steps 5-6: sign.
    let negative = match bytes.peek() {
        None => return None,
        Some(b'-') => {
            bytes.next();
            true
        }
        Some(b'+') => {
            bytes.next();
            false
        }
        Some(_) => false,
    };
    // Steps 7-8: at least one digit, then all the digits.
    let mut value: i64 = 0;
    let mut any = false;
    while let Some(&b) = bytes.peek() {
        if !b.is_ascii_digit() {
            break;
        }
        any = true;
        value = value.saturating_mul(10).saturating_add(i64::from(b - b'0'));
        bytes.next();
    }
    if !any {
        return None;
    }
    // Step 9. `value` is in 0..=i64::MAX, so negation cannot overflow.
    Some(if negative { -value } else { value })
}

/// HTML §2.3.4.2 "rules for parsing non-negative integers".
pub fn parse_non_negative_integer(input: &str) -> Option<i64> {
    parse_integer(input).filter(|&v| v >= 0)
}

/// The result of the dimension-value rules (HTML §2.3.4.4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dimension {
    /// A length in CSS pixels.
    Length(f64),
    /// A percentage (0–100 scale).
    Percentage(f64),
}

impl Dimension {
    pub fn value(self) -> f64 {
        match self {
            Dimension::Length(v) | Dimension::Percentage(v) => v,
        }
    }

    /// CSS text: `<n>px` or `<n>%`, clamped to [`MAX_HINT_NUMBER`].
    pub fn to_css(self) -> String {
        match self {
            Dimension::Length(v) => px(v),
            Dimension::Percentage(v) => {
                let mut s = number(v);
                s.push('%');
                s
            }
        }
    }
}

/// HTML §2.3.4.4 "rules for parsing dimension values". `None` is failure.
/// Huge values are kept finite (they saturate at `f64::MAX`; callers
/// format them through [`px`] / [`Dimension::to_css`], which clamp).
pub fn parse_dimension(input: &str) -> Option<Dimension> {
    // Steps 2-3.
    let b = skip_ascii_ws(input).as_bytes();
    // Step 4: a digit must follow.
    if !b.first()?.is_ascii_digit() {
        return None;
    }
    // Step 5: the integer part.
    let mut pos = 0;
    let mut value = 0.0f64;
    while let Some(&c) = b.get(pos) {
        if !c.is_ascii_digit() {
            break;
        }
        value = (value * 10.0 + f64::from(c - b'0')).min(f64::MAX);
        pos += 1;
    }
    // Step 6.
    let Some(&c) = b.get(pos) else {
        return Some(Dimension::Length(value));
    };
    // Step 7: a fractional part.
    if c == b'.' {
        pos += 1;
        match b.get(pos) {
            Some(d) if d.is_ascii_digit() => {}
            _ => return Some(current_dimension(value, b, pos)),
        }
        let mut divisor = 1.0f64;
        loop {
            // Once the divisor overflows to infinity the remaining digits
            // add zero; the loop stays linear in the input.
            divisor *= 10.0;
            if let Some(&d) = b.get(pos) {
                value += f64::from(d - b'0') / divisor;
            }
            pos += 1;
            match b.get(pos) {
                None => return Some(Dimension::Length(value)),
                Some(d) if !d.is_ascii_digit() => break,
                Some(_) => {}
            }
        }
    }
    // Step 8.
    Some(current_dimension(value, b, pos))
}

/// "The current dimension value" (HTML §2.3.4.4).
fn current_dimension(value: f64, b: &[u8], pos: usize) -> Dimension {
    match b.get(pos) {
        Some(b'%') => Dimension::Percentage(value),
        _ => Dimension::Length(value),
    }
}

/// HTML §2.3.4.4 "rules for parsing nonzero dimension values".
pub fn parse_nonzero_dimension(input: &str) -> Option<Dimension> {
    parse_dimension(input).filter(|d| d.value() != 0.0)
}

/// Largest number written into a hint (CSS px, percent, or ratio term).
/// Larger attribute values are clamped: they are far beyond any layout
/// size, and clamping keeps the generated CSS short and finite.
pub const MAX_HINT_NUMBER: f64 = 1.0e7;

/// Format a non-negative number for CSS: clamped to
/// [0, [`MAX_HINT_NUMBER`]], rounded to 6 decimals, no exponent.
pub(crate) fn number(v: f64) -> String {
    let v = if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, MAX_HINT_NUMBER)
    };
    let rounded = (v * 1.0e6).round() / 1.0e6;
    let mut s = String::new();
    let _ = write!(s, "{rounded}");
    s
}

/// `<n>px`, through [`number`].
pub(crate) fn px(v: f64) -> String {
    let mut s = number(v);
    s.push_str("px");
    s
}

/// `<n>px` for an integer (clamped like [`number`]).
pub(crate) fn px_int(v: i64) -> String {
    // i64 -> f64 is exact for every value below the clamp.
    px(v as f64)
}

/// Serialize `s` as a CSS `<string>` (CSSOM "serialize a string"), for
/// putting attribute text into `url("...")` safely.
pub(crate) fn css_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '\u{1}'..='\u{1F}' | '\u{7F}' => {
                let _ = write!(out, "\\{:x} ", u32::from(c));
            }
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// An sRGB color from the legacy color rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// `#rrggbb`.
    pub fn to_css(self) -> String {
        let mut s = String::with_capacity(7);
        let _ = write!(s, "#{:02x}{:02x}{:02x}", self.0, self.1, self.2);
        s
    }
}

/// Inputs longer than this many code points are truncated (step 8).
const LEGACY_COLOR_MAX_LEN: usize = 128;

/// HTML §2.3.6 "rules for parsing a legacy color value". `None` is
/// failure (empty input and `transparent`).
pub fn parse_legacy_color(input: &str) -> Option<Rgb> {
    // Step 2: the empty string fails (before stripping).
    if input.is_empty() {
        return None;
    }
    // Step 3.
    let input = strip_ascii_ws(input);
    // Step 4.
    if input.eq_ignore_ascii_case("transparent") {
        return None;
    }
    // Step 5: CSS named colors (not system colors).
    if let Some(rgb) = named_color(input) {
        return Some(rgb);
    }
    // Step 6: `#rgb`.
    let mut chars = input.chars();
    if let (Some('#'), Some(r), Some(g), Some(b), None) = (
        chars.next(),
        chars.next(),
        chars.next(),
        chars.next(),
        chars.next(),
    ) && let (Some(r), Some(g), Some(b)) = (r.to_digit(16), g.to_digit(16), b.to_digit(16))
    {
        // Each digit is at most 15, so ×17 fits in a u8.
        return Some(Rgb((r * 17) as u8, (g * 17) as u8, (b * 17) as u8));
    }
    // Steps 7-10 in one pass over at most 128 code points: non-BMP code
    // points become "00" (step 7), the input is truncated to 128 code
    // points (step 8), a leading '#' is removed (step 9), and every other
    // non-hex-digit becomes '0' (step 10).
    let mut buf: Vec<u8> = Vec::with_capacity(LEGACY_COLOR_MAX_LEN);
    for c in input.chars() {
        if buf.len() >= LEGACY_COLOR_MAX_LEN {
            break;
        }
        if u32::from(c) > 0xFFFF {
            buf.push(b'0');
            if buf.len() < LEGACY_COLOR_MAX_LEN {
                buf.push(b'0');
            }
        } else if c == '#' {
            buf.push(b'#');
        } else if c.is_ascii_hexdigit() {
            buf.push(c as u8);
        } else {
            buf.push(b'0');
        }
    }
    if buf.first() == Some(&b'#') {
        buf.remove(0);
    }
    for b in &mut buf {
        if *b == b'#' {
            *b = b'0';
        }
    }
    // Step 11.
    while buf.is_empty() || !buf.len().is_multiple_of(3) {
        buf.push(b'0');
    }
    // Step 12.
    let mut length = buf.len() / 3;
    let (r, rest) = buf.split_at(length);
    let (g, b) = rest.split_at(length);
    let mut comps = [r, g, b];
    // Step 13: keep the last 8 characters of each component.
    if length > 8 {
        for c in &mut comps {
            *c = c.get(length - 8..).unwrap_or_default();
        }
        length = 8;
    }
    // Step 14: drop leading zeros common to all components.
    while length > 2 && comps.iter().all(|c| c.first() == Some(&b'0')) {
        for c in &mut comps {
            *c = c.get(1..).unwrap_or_default();
        }
        length -= 1;
    }
    // Step 15: keep the first two characters.
    if length > 2 {
        for c in &mut comps {
            *c = c.get(..2).unwrap_or_default();
        }
    }
    // Steps 16-19.
    let [r, g, b] = comps.map(hex_value);
    Some(Rgb(r, g, b))
}

/// A component of at most two hex digits as a number.
fn hex_value(digits: &[u8]) -> u8 {
    digits.iter().fold(0u8, |acc, &d| {
        let v = char::from(d).to_digit(16).unwrap_or(0) as u8;
        acc.wrapping_mul(16).wrapping_add(v)
    })
}

/// A CSS named color (CSS Color 4 §6.1), ASCII case-insensitive.
pub fn named_color(name: &str) -> Option<Rgb> {
    // The longest name is "lightgoldenrodyellow" (20 bytes).
    if name.len() > 20 || !name.is_ascii() {
        return None;
    }
    let mut lower = [0u8; 20];
    let lower = lower.get_mut(..name.len())?;
    for (dst, src) in lower.iter_mut().zip(name.bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let i = NAMED_COLORS
        .binary_search_by(|(n, _)| n.as_bytes().cmp(lower))
        .ok()?;
    let &(_, rgb) = NAMED_COLORS.get(i)?;
    Some(Rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8))
}

/// CSS Color 4 §6.1 named colors, sorted for binary search.
pub(crate) const NAMED_COLORS: [(&str, u32); 148] = [
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

/// HTML §15.3.4 "rules for parsing a legacy font size": the `font-size`
/// keyword for `<font size>`, or `None` for "no presentational hint".
pub fn parse_legacy_font_size(input: &str) -> Option<&'static str> {
    // Steps 2-4.
    let s = skip_ascii_ws(input);
    let mut bytes = s.bytes().peekable();
    // Step 5.
    #[derive(PartialEq)]
    enum Mode {
        RelativePlus,
        RelativeMinus,
        Absolute,
    }
    let mode = match bytes.peek()? {
        b'+' => {
            bytes.next();
            Mode::RelativePlus
        }
        b'-' => {
            bytes.next();
            Mode::RelativeMinus
        }
        _ => Mode::Absolute,
    };
    // Steps 6-8 (saturating: anything large clamps to 7 below).
    let mut value: i64 = 0;
    let mut any = false;
    while let Some(&b) = bytes.peek() {
        if !b.is_ascii_digit() {
            break;
        }
        any = true;
        value = value.saturating_mul(10).saturating_add(i64::from(b - b'0'));
        bytes.next();
    }
    if !any {
        return None;
    }
    // Step 9.
    let value = match mode {
        Mode::RelativePlus => value.saturating_add(3),
        Mode::RelativeMinus => 3i64.saturating_sub(value),
        Mode::Absolute => value,
    };
    // Steps 10-12.
    Some(match value.clamp(1, 7) {
        1 => "x-small",
        2 => "small",
        3 => "medium",
        4 => "large",
        5 => "x-large",
        6 => "xx-large",
        _ => "xxx-large",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers() {
        assert_eq!(parse_integer("42"), Some(42));
        assert_eq!(parse_integer("  \t\n-17abc"), Some(-17));
        assert_eq!(parse_integer("+5"), Some(5));
        assert_eq!(parse_integer("-0"), Some(0));
        assert_eq!(parse_integer("007"), Some(7));
        assert_eq!(parse_integer("3.9"), Some(3));
        assert_eq!(parse_integer(""), None);
        assert_eq!(parse_integer("   "), None);
        assert_eq!(parse_integer("-"), None);
        assert_eq!(parse_integer("+"), None);
        assert_eq!(parse_integer("--1"), None);
        assert_eq!(parse_integer("x1"), None);
        assert_eq!(
            parse_integer("\u{A0}1"),
            None,
            "NBSP is not ASCII whitespace"
        );
        assert_eq!(parse_integer(&"9".repeat(100_000)), Some(i64::MAX));
        assert_eq!(
            parse_integer(&format!("-{}", "9".repeat(50))),
            Some(-i64::MAX)
        );
    }

    #[test]
    fn non_negative_integers() {
        assert_eq!(parse_non_negative_integer("12px"), Some(12));
        assert_eq!(parse_non_negative_integer("-0"), Some(0));
        assert_eq!(parse_non_negative_integer("-1"), None);
        assert_eq!(parse_non_negative_integer("abc"), None);
    }

    #[test]
    fn dimensions() {
        use Dimension::*;
        assert_eq!(parse_dimension("100"), Some(Length(100.0)));
        assert_eq!(parse_dimension(" 100px"), Some(Length(100.0)));
        assert_eq!(parse_dimension("50%"), Some(Percentage(50.0)));
        assert_eq!(parse_dimension("12.5"), Some(Length(12.5)));
        assert_eq!(parse_dimension("12.5%"), Some(Percentage(12.5)));
        assert_eq!(parse_dimension("12.5.3"), Some(Length(12.5)));
        assert_eq!(parse_dimension("5.%"), Some(Percentage(5.0)));
        assert_eq!(parse_dimension("5."), Some(Length(5.0)));
        assert_eq!(parse_dimension("5 %"), Some(Length(5.0)));
        assert_eq!(parse_dimension("0"), Some(Length(0.0)));
        assert_eq!(parse_dimension(".5"), None);
        assert_eq!(parse_dimension("-5"), None);
        assert_eq!(parse_dimension("+5"), None);
        assert_eq!(parse_dimension(""), None);
        assert_eq!(parse_dimension("auto"), None);
        // Hostile: thousands of digits stay finite.
        let big = parse_dimension(&"9".repeat(10_000)).map(Dimension::value);
        assert!(big.is_some_and(f64::is_finite));
        let frac = parse_dimension(&format!("1.{}", "3".repeat(10_000)));
        assert!(frac.is_some_and(|d| (d.value() - 1.333_333).abs() < 1e-3));
        assert_eq!(parse_dimension("1e999"), Some(Length(1.0)));
    }

    #[test]
    fn nonzero_dimensions() {
        assert_eq!(parse_nonzero_dimension("0"), None);
        assert_eq!(parse_nonzero_dimension("0%"), None);
        assert_eq!(parse_nonzero_dimension("0.0"), None);
        assert_eq!(parse_nonzero_dimension("0.5"), Some(Dimension::Length(0.5)));
        assert_eq!(
            parse_nonzero_dimension("10%"),
            Some(Dimension::Percentage(10.0))
        );
    }

    #[test]
    fn number_formatting() {
        assert_eq!(px(100.0), "100px");
        assert_eq!(px(12.5), "12.5px");
        assert_eq!(px(1.0 + 0.1 + 0.05), "1.15px");
        assert_eq!(px(f64::MAX), "10000000px");
        assert_eq!(px(f64::INFINITY), "10000000px");
        assert_eq!(px(f64::NAN), "0px");
        assert_eq!(px(-3.0), "0px");
        assert_eq!(px_int(i64::MAX), "10000000px");
        assert_eq!(Dimension::Percentage(50.0).to_css(), "50%");
    }

    #[test]
    fn css_strings() {
        assert_eq!(css_string("a.png"), "\"a.png\"");
        assert_eq!(css_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(css_string("a\nb\0"), "\"a\\a b\u{FFFD}\"");
        assert_eq!(css_string("x) ; color: red"), "\"x) ; color: red\"");
    }

    fn color(s: &str) -> Option<String> {
        parse_legacy_color(s).map(Rgb::to_css)
    }

    #[test]
    fn legacy_colors() {
        // The well-known examples of the algorithm.
        assert_eq!(color("chucknorris").as_deref(), Some("#c00000"));
        assert_eq!(color("ninjaturtle").as_deref(), Some("#00a000"));
        assert_eq!(color("grass").as_deref(), Some("#00a000"));
        assert_eq!(color("crap").as_deref(), Some("#c0a000"));
        assert_eq!(color("sick").as_deref(), Some("#00c000"));
        // Named colors, any case, surrounding whitespace.
        assert_eq!(color("red").as_deref(), Some("#ff0000"));
        assert_eq!(color(" LightGoldenRodYellow\n").as_deref(), Some("#fafad2"));
        assert_eq!(color("RebeccaPurple").as_deref(), Some("#663399"));
        // System colors are not recognized: hex rules apply.
        assert_eq!(color("buttonface").as_deref(), Some("#b000ce"));
        // #rgb, #rrggbb, without '#'.
        assert_eq!(color("#abc").as_deref(), Some("#aabbcc"));
        assert_eq!(color("#ABC").as_deref(), Some("#aabbcc"));
        assert_eq!(color("abc").as_deref(), Some("#0a0b0c"));
        assert_eq!(color("#123456").as_deref(), Some("#123456"));
        assert_eq!(color("123456").as_deref(), Some("#123456"));
        assert_eq!(color("#1234567").as_deref(), Some("#124570"));
        // Long values keep the last 8 digits, then drop common zeros.
        assert_eq!(
            color("#0123456789abcdef0123456789").as_deref(),
            Some("#12ab34")
        );
        assert_eq!(
            color("#000000001111111122222222").as_deref(),
            Some("#001122")
        );
        assert_eq!(color("#001100220033").as_deref(), Some("#112233"));
        // Failure cases.
        assert_eq!(color(""), None);
        assert_eq!(color("transparent"), None);
        assert_eq!(color(" TRANSPARENT "), None);
        // Whitespace-only is not the empty string: it becomes black.
        assert_eq!(color("   ").as_deref(), Some("#000000"));
        // Non-BMP code points count as "00"; others as '0'.
        assert_eq!(color("#😀😀😀").as_deref(), Some("#000000"));
        assert_eq!(color("é1é1é1").as_deref(), Some("#010101"));
        // The '#' is only stripped at the start.
        assert_eq!(color("1#2#3#").as_deref(), Some("#102030"));
        // Hostile length: truncated to 128 code points.
        let long = "f".repeat(1_000_000);
        assert_eq!(color(&long).as_deref(), Some("#ffffff"));
    }

    #[test]
    fn named_color_table_is_sorted_and_complete() {
        assert_eq!(NAMED_COLORS.len(), 148);
        for w in NAMED_COLORS.windows(2) {
            assert!(w[0].0 < w[1].0, "{} !< {}", w[0].0, w[1].0);
        }
        for (name, _) in NAMED_COLORS {
            assert!(named_color(name).is_some());
            assert!(named_color(&name.to_ascii_uppercase()).is_some());
        }
        assert_eq!(named_color("transparent"), None);
        assert_eq!(named_color("currentcolor"), None);
        assert_eq!(named_color("lightgoldenrodyellowx"), None);
    }

    #[test]
    fn legacy_font_sizes() {
        assert_eq!(parse_legacy_font_size("1"), Some("x-small"));
        assert_eq!(parse_legacy_font_size("3"), Some("medium"));
        assert_eq!(parse_legacy_font_size("7"), Some("xxx-large"));
        assert_eq!(parse_legacy_font_size("0"), Some("x-small"));
        assert_eq!(
            parse_legacy_font_size("99999999999999999999"),
            Some("xxx-large")
        );
        assert_eq!(parse_legacy_font_size("+1"), Some("large"));
        assert_eq!(parse_legacy_font_size("+4"), Some("xxx-large"));
        assert_eq!(parse_legacy_font_size("-1"), Some("small"));
        assert_eq!(parse_legacy_font_size("-2"), Some("x-small"));
        assert_eq!(parse_legacy_font_size("-9"), Some("x-small"));
        assert_eq!(parse_legacy_font_size(" 5px"), Some("x-large"));
        assert_eq!(parse_legacy_font_size("+"), None);
        assert_eq!(parse_legacy_font_size(""), None);
        assert_eq!(parse_legacy_font_size("  "), None);
        assert_eq!(parse_legacy_font_size("large"), None);
        assert_eq!(parse_legacy_font_size("+-1"), None);
    }
}
