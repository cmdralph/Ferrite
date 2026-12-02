//! Decoding stylesheet bytes: CSS Syntax 3 §3.2 ("The input byte stream").
//!
//! <https://drafts.csswg.org/css-syntax-3/#input-byte-stream>

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};

/// "Decode a stylesheet's stream of bytes into a stream of code points"
/// (§3.2): determine the fallback encoding (transport label, then the
/// `@charset "…";` byte pattern, then the referring document's environment
/// encoding, then UTF-8) and run the Encoding Standard's *decode* with it,
/// which gives a BOM precedence over everything.
///
/// Returns the decoded text and the encoding actually used. Malformed
/// sequences become U+FFFD; this never fails.
pub fn decode_stylesheet_bytes(
    bytes: &[u8],
    transport_charset: Option<&str>,
    environment_encoding: Option<&'static Encoding>,
) -> (String, &'static Encoding) {
    let fallback = fallback_encoding(bytes, transport_charset, environment_encoding);
    let (text, used, _had_errors) = fallback.decode(bytes);
    (text.into_owned(), used)
}

/// "Determine the fallback encoding" of a stylesheet (§3.2).
pub fn fallback_encoding(
    bytes: &[u8],
    transport_charset: Option<&str>,
    environment_encoding: Option<&'static Encoding>,
) -> &'static Encoding {
    if let Some(enc) = transport_charset.and_then(|label| Encoding::for_label(label.as_bytes())) {
        return enc;
    }
    if let Some(label) = charset_label(bytes)
        && let Some(enc) = Encoding::for_label(label)
    {
        if enc == UTF_16BE || enc == UTF_16LE {
            return UTF_8;
        }
        return enc;
    }
    environment_encoding.unwrap_or(UTF_8)
}

/// The label of an `@charset "…";` declaration: the first 1024 bytes must
/// begin with `40 63 68 61 72 73 65 74 20 22 XX* 22 3B`, each XX in
/// 0x00–0x21 or 0x23–0x7F.
fn charset_label(bytes: &[u8]) -> Option<&[u8]> {
    const PREFIX: &[u8] = b"@charset \"";
    let head = bytes.get(..bytes.len().min(1024))?;
    let rest = head.strip_prefix(PREFIX)?;
    let end = rest
        .iter()
        .position(|&b| !matches!(b, 0x00..=0x21 | 0x23..=0x7F))?;
    if rest.get(end) == Some(&b'"') && rest.get(end + 1) == Some(&b';') {
        rest.get(..end)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence() {
        let (s, e) = decode_stylesheet_bytes(b"\xEF\xBB\xBFa", Some("iso-8859-5"), None);
        assert_eq!((s.as_str(), e), ("a", UTF_8));
        let (s, e) = decode_stylesheet_bytes(b"@charset \"iso-8859-5\"; \xE9", None, None);
        assert!(s.ends_with('щ'));
        assert_eq!(e.name(), "ISO-8859-5");
        let (_, e) = decode_stylesheet_bytes(b"@charset \"utf-16\";", None, None);
        assert_eq!(e, UTF_8);
        let (_, e) = decode_stylesheet_bytes(b"a", None, Some(encoding_rs::WINDOWS_1252));
        assert_eq!(e, encoding_rs::WINDOWS_1252);
        let (_, e) = decode_stylesheet_bytes(b"@charset 'x';", Some("bogus"), None);
        assert_eq!(e, UTF_8);
    }
}
