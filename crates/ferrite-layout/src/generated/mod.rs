//! Generated content: list markers, `::before`/`::after` content strings
//! and counters (CSS Lists 3, CSS Generated Content 3, CSS 2.1 §12).
//!
//! FIRST VERSION. Interface used by the box builder:
//! - [`list_start`] / [`list_item_value`]: list-item ordinals from HTML
//!   `<ol start reversed>` / `<li value>` (HTML §4.4.8, §4.4.5). Real CSS
//!   counters (`counter-reset`/`counter-increment`/`counter-set` and the
//!   implicit `list-item` counter, CSS Lists 3 §4) replace this.
//! - [`marker_text`]: the marker string for a `list-style-type`
//!   (CSS Counter Styles 3 predefined styles; disc, circle, square, decimal,
//!   roman and alphabetic are implemented, others fall back to decimal).
//! - [`content_text`]: the text of a `content` value (strings, `attr()`,
//!   quotes; counters render as their decimal value 1 until counters exist).
//!
//! Outside markers are boxes with [`crate::box_tree::Outer::OutsideMarker`]
//! and are positioned by block layout ([`crate::flow`]) next to the list
//! item's first line box, as `BoxFragmentKind::Marker` fragments.

use ferrite_css::values::{Content, ContentItem, ListStyleType};
use ferrite_dom::{Document, NodeId, atoms};
use ferrite_gfx::compat::{self, CompatArea};

/// Initial ordinal and step for list items that are children of `element`.
pub(crate) fn list_start(doc: &Document, element: NodeId) -> (i64, i64) {
    let Some(el) = doc.element(element) else {
        return (1, 1);
    };
    if !doc.is_html_element(element, &atoms::OL) {
        return (1, 1);
    }
    let reversed = el.has_attr(&atoms::REVERSED);
    let start = el.get_attr(&atoms::START).and_then(parse_int);
    if reversed {
        let count = doc
            .children(element)
            .filter(|&c| doc.is_html_element(c, &atoms::LI))
            .count() as i64;
        (start.unwrap_or(count), -1)
    } else {
        (start.unwrap_or(1), 1)
    }
}

/// `<li value>` (HTML §4.4.8).
pub(crate) fn list_item_value(doc: &Document, li: NodeId) -> Option<i64> {
    if !doc.is_html_element(li, &atoms::LI) {
        return None;
    }
    doc.element(li)?.get_attr(&atoms::VALUE).and_then(parse_int)
}

fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    s.get(..end)?
        .parse::<i64>()
        .ok()
        .map(|v| v.clamp(-1_000_000_000, 1_000_000_000))
}

/// Marker string (including the suffix) for a list item with `ordinal`
/// (CSS Counter Styles 3 §6–7). `None` for `list-style-type: none`.
pub(crate) fn marker_text(ty: &ListStyleType, ordinal: i64) -> Option<String> {
    Some(match ty {
        ListStyleType::None => return None,
        ListStyleType::Disc => "\u{2022} ".to_owned(),
        ListStyleType::Circle => "\u{25e6} ".to_owned(),
        ListStyleType::Square => "\u{25aa} ".to_owned(),
        ListStyleType::DisclosureOpen => "\u{25be} ".to_owned(),
        ListStyleType::DisclosureClosed => "\u{25b8} ".to_owned(),
        ListStyleType::String(s) => s.to_string(),
        ListStyleType::Decimal => format!("{ordinal}. "),
        ListStyleType::DecimalLeadingZero => {
            if (0..10).contains(&ordinal) {
                format!("0{ordinal}. ")
            } else {
                format!("{ordinal}. ")
            }
        }
        ListStyleType::LowerRoman => format!("{}. ", roman(ordinal).to_lowercase()),
        ListStyleType::UpperRoman => format!("{}. ", roman(ordinal)),
        ListStyleType::LowerAlpha | ListStyleType::LowerLatin => {
            format!("{}. ", alphabetic(ordinal, b'a'))
        }
        ListStyleType::UpperAlpha | ListStyleType::UpperLatin => {
            format!("{}. ", alphabetic(ordinal, b'A'))
        }
        ListStyleType::LowerGreek => format!("{}. ", greek(ordinal)),
        ListStyleType::Other(name) => {
            compat::report(
                CompatArea::Layout,
                "list-style-type (unsupported counter style, decimal used)",
                name,
            );
            format!("{ordinal}. ")
        }
    })
}

/// Roman numerals for 1..=3999; decimal outside that range (the `upper-roman`
/// range, CSS Counter Styles 3 §6.1).
fn roman(n: i64) -> String {
    if !(1..=3999).contains(&n) {
        return n.to_string();
    }
    const T: [(i64, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut n = n;
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

/// Alphabetic counter system (CSS Counter Styles 3 §3.1.4).
fn alphabetic(n: i64, base: u8) -> String {
    if n < 1 {
        return n.to_string();
    }
    let mut n = n;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(base + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn greek(n: i64) -> String {
    const G: [char; 24] = [
        'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ', 'ν', 'ξ', 'ο', 'π', 'ρ', 'σ',
        'τ', 'υ', 'φ', 'χ', 'ψ', 'ω',
    ];
    if n < 1 {
        return n.to_string();
    }
    let mut n = n;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(G[(n % 24) as usize]);
        n /= 24;
    }
    out.iter().rev().collect()
}

/// The text of a `content` value for `element`'s `::before`/`::after`.
pub(crate) fn content_text(doc: &Document, element: NodeId, content: &Content) -> String {
    let Content::Items(items) = content else {
        return String::new();
    };
    let mut s = String::new();
    for item in items {
        match item {
            ContentItem::String(t) => s.push_str(t),
            ContentItem::Attr(name) => {
                if let Some(el) = doc.element(element) {
                    let atom = ferrite_dom::Atom::from(&**name);
                    if let Some(v) = el.get_attr(&atom) {
                        s.push_str(v);
                    }
                }
            }
            ContentItem::OpenQuote => s.push('\u{201c}'),
            ContentItem::CloseQuote => s.push('\u{201d}'),
            ContentItem::NoOpenQuote | ContentItem::NoCloseQuote => {}
            ContentItem::Counter(..) | ContentItem::Counters(..) => {
                compat::report(
                    CompatArea::Layout,
                    "content: counter() (not yet implemented)",
                    "counters render as 1",
                );
                s.push('1');
            }
            ContentItem::Image(_) => compat::report(
                CompatArea::Layout,
                "content: <image> (not yet implemented)",
                "",
            ),
        }
        if s.len() > 1 << 20 {
            break;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_styles() {
        assert_eq!(roman(1994), "MCMXCIV");
        assert_eq!(alphabetic(1, b'a'), "a");
        assert_eq!(alphabetic(27, b'a'), "aa");
        assert_eq!(
            marker_text(&ListStyleType::Decimal, 3).as_deref(),
            Some("3. ")
        );
        assert_eq!(marker_text(&ListStyleType::None, 3), None);
    }
}
