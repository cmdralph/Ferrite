//! Character classes of XML 1.0 (Fifth Edition) §2.2 and §2.3, and the
//! NCName / QName productions of Namespaces in XML 1.0 (Third Edition) §3
//! and §4.

/// XML 1.0 §2.2 production \[2\] `Char`: any Unicode character, excluding
/// the surrogate blocks (never present in a Rust `str`), U+FFFE and U+FFFF.
#[inline]
pub(crate) fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

/// XML 1.0 §2.3 production \[3\] `S`: one white space character.
#[inline]
pub(crate) fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// [`is_space`] for a byte.
#[inline]
pub(crate) fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// XML 1.0 §2.3 production \[4\] `NameStartChar` (Fifth Edition ranges).
#[inline]
pub(crate) fn is_name_start_char(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}'
        | '\u{D8}'..='\u{F6}'
        | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}'
        | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}'
        | '\u{2C00}'..='\u{2FEF}'
        | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}'
        | '\u{FDF0}'..='\u{FFFD}'
        | '\u{10000}'..='\u{EFFFF}')
}

/// XML 1.0 §2.3 production \[4a\] `NameChar`.
#[inline]
pub(crate) fn is_name_char(c: char) -> bool {
    is_name_start_char(c)
        || matches!(c,
            '-' | '.' | '0'..='9' | '\u{B7}'
            | '\u{300}'..='\u{36F}'
            | '\u{203F}'..='\u{2040}')
}

/// XML 1.0 §2.3 production \[5\] `Name`.
pub(crate) fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_name_start_char) && chars.all(is_name_char)
}

/// Namespaces in XML 1.0 §3 production \[4\] `NCName`: a `Name` without
/// colons.
pub(crate) fn is_ncname(s: &str) -> bool {
    !s.contains(':') && is_name(s)
}

/// Namespaces in XML 1.0 §4 production \[7\] `QName`, split into
/// `(prefix, local part)`. `None` if `s` is not a QName (more than one
/// colon, or an empty prefix or local part).
pub(crate) fn split_qname(s: &str) -> Option<(Option<&str>, &str)> {
    match s.split_once(':') {
        None => is_ncname(s).then_some((None, s)),
        Some((prefix, local)) => {
            (is_ncname(prefix) && is_ncname(local)).then_some((Some(prefix), local))
        }
    }
}

/// XML 1.0 §2.3 production \[13\] `PubidChar`.
#[inline]
pub(crate) fn is_pubid_char(c: char) -> bool {
    matches!(c,
        ' ' | '\r' | '\n' | 'a'..='z' | 'A'..='Z' | '0'..='9'
        | '-' | '\'' | '(' | ')' | '+' | ',' | '.' | '/' | ':' | '=' | '?'
        | ';' | '!' | '*' | '#' | '@' | '$' | '_' | '%')
}

/// The first byte offset in `s` of a character that is not an XML `Char`.
/// A byte scan: in UTF-8 the only non-`Char`s are the C0 controls other
/// than tab, LF and CR, and U+FFFE / U+FFFF (`EF BF BE` / `EF BF BF`).
pub(crate) fn first_invalid_char(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c < 0x20 {
            if !matches!(c, b'\t' | b'\n' | b'\r') {
                return Some(i);
            }
        } else if c == 0xEF
            && b.get(i + 1) == Some(&0xBF)
            && matches!(b.get(i + 2), Some(0xBE | 0xBF))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert!(is_xml_char('\t') && is_xml_char('\u{10FFFF}'));
        assert!(!is_xml_char('\0') && !is_xml_char('\u{FFFE}') && !is_xml_char('\u{1F}'));
        assert!(is_name("a") && is_name(":a") && is_name("_x.-1") && is_name("é"));
        assert!(!is_name("1a") && !is_name("-a") && !is_name(""));
        assert_eq!(split_qname("a:b"), Some((Some("a"), "b")));
        assert_eq!(split_qname("b"), Some((None, "b")));
        assert_eq!(split_qname("a:b:c"), None);
        assert_eq!(split_qname(":b"), None);
        assert_eq!(split_qname("a:"), None);
        assert_eq!(split_qname("a:1"), None);
        assert_eq!(first_invalid_char("ab\u{1}"), Some(2));
        assert_eq!(first_invalid_char("a\u{FFFF}"), Some(1));
        assert_eq!(first_invalid_char("a\u{FFFD}\t\n"), None);
    }
}
