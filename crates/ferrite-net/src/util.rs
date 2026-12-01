//! Small shared helpers: poison-tolerant locks, percent-decoding, header
//! utilities and string predicates from the WHATWG Infra/Fetch standards.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use http::HeaderMap;

/// Locks `mutex`, recovering the data if another thread panicked while
/// holding it (the protected structures stay internally consistent because
/// every mutation completes before the guard is released).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read-locks `rwlock`, tolerating poisoning (see [`lock`]).
pub(crate) fn read<T>(rwlock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rwlock
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Write-locks `rwlock`, tolerating poisoning (see [`lock`]).
pub(crate) fn write<T>(rwlock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rwlock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes `input` (WHATWG URL §1.3 "percent-decode"): `%XY` with
/// two hex digits becomes the byte 0xXY; every other byte, including a `%`
/// not followed by two hex digits, is copied unchanged.
pub(crate) fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while let Some(&byte) = input.get(i) {
        if byte == b'%'
            && let (Some(hi), Some(lo)) = (
                input.get(i + 1).copied().and_then(hex_value),
                input.get(i + 2).copied().and_then(hex_value),
            )
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(byte);
        i += 1;
    }
    out
}

/// Isomorphic decode (WHATWG Infra §4.5): each byte becomes the code point
/// with the same value.
pub(crate) fn isomorphic_decode(input: &[u8]) -> String {
    input.iter().map(|&b| char::from(b)).collect()
}

/// HTTP whitespace (Fetch §2.2): U+000A LF, U+000D CR, U+0009 TAB, U+0020.
pub(crate) fn is_http_whitespace(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\t' | ' ')
}

/// HTTP tab or space (Fetch §2.2).
pub(crate) fn is_http_tab_or_space(c: char) -> bool {
    matches!(c, '\t' | ' ')
}

/// ASCII whitespace (WHATWG Infra §4.6): TAB, LF, FF, CR, SPACE.
pub(crate) fn is_ascii_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
}

/// An HTTP token code point (Fetch §2.2, RFC 9110 `tchar`).
pub(crate) fn is_http_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

/// An HTTP quoted-string token code point (MIME Sniffing §2.1): U+0009,
/// U+0020–U+007E and U+0080–U+00FF.
pub(crate) fn is_http_quoted_string_token_char(c: char) -> bool {
    matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{FF}')
}

/// Every value of header `name`, isomorphic-decoded and joined with ", "
/// (Fetch §2.2 "get" a header's combined value). `None` if absent.
pub(crate) fn combined_header(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut out: Option<String> = None;
    for value in headers.get_all(name) {
        let decoded = isomorphic_decode(value.as_bytes());
        match &mut out {
            Some(existing) => {
                existing.push_str(", ");
                existing.push_str(&decoded);
            }
            None => out = Some(decoded),
        }
    }
    out
}

/// Fetch §2.2.2 "get, decode, and split": the combined value of `name` split
/// on commas that are not inside quoted strings, each item stripped of HTTP
/// tab or space. `None` if the header is absent.
pub(crate) fn get_decode_split(headers: &HeaderMap, name: &str) -> Option<Vec<String>> {
    let input = combined_header(headers, name)?;
    let mut values = Vec::new();
    let mut temporary = String::new();
    let mut chars = input.chars().peekable();
    loop {
        // Step 5.1: collect code points that are not '"' or ','.
        while let Some(&c) = chars.peek() {
            if c == '"' || c == ',' {
                break;
            }
            temporary.push(c);
            chars.next();
        }
        // Step 5.2: a quoted string is appended verbatim (extract-value
        // false), and collection continues after it.
        if chars.peek() == Some(&'"') {
            temporary.push('"');
            chars.next();
            loop {
                match chars.next() {
                    None => break,
                    Some('\\') => {
                        temporary.push('\\');
                        match chars.next() {
                            Some(c) => temporary.push(c),
                            None => break,
                        }
                    }
                    Some('"') => {
                        temporary.push('"');
                        break;
                    }
                    Some(c) => temporary.push(c),
                }
            }
            if chars.peek().is_some() {
                continue;
            }
        }
        // Steps 5.3-5.5.
        values.push(temporary.trim_matches(is_http_tab_or_space).to_string());
        temporary.clear();
        // Steps 5.6-5.8: stop at the end, otherwise skip the ','.
        if chars.next().is_none() {
            return Some(values);
        }
    }
}

/// Escapes `&`, `<`, `>`, `"` and `'` for inclusion in HTML text or
/// attribute values.
pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode(b"a%20b"), b"a b");
        assert_eq!(percent_decode(b"%"), b"%");
        assert_eq!(percent_decode(b"%2"), b"%2");
        assert_eq!(percent_decode(b"%zz%41"), b"%zzA");
        assert_eq!(percent_decode(b"%ff"), [0xff]);
    }

    #[test]
    fn decode_split() {
        let mut headers = HeaderMap::new();
        headers.append("x", HeaderValue::from_static("a, \"b,c\", d"));
        headers.append("x", HeaderValue::from_static("e"));
        assert_eq!(
            get_decode_split(&headers, "x"),
            Some(vec![
                "a".to_string(),
                "\"b,c\"".to_string(),
                "d".to_string(),
                "e".to_string()
            ])
        );
        let mut empty = HeaderMap::new();
        empty.append("x", HeaderValue::from_static(""));
        assert_eq!(get_decode_split(&empty, "x"), Some(vec![String::new()]));
        assert_eq!(get_decode_split(&empty, "y"), None);
    }

    #[test]
    fn html_escaping() {
        assert_eq!(
            escape_html("<a href='x'>&</a>"),
            "&lt;a href=&#39;x&#39;&gt;&amp;&lt;/a&gt;"
        );
    }
}
