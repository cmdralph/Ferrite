//! Character encoding of an XML document entity: detection (XML 1.0 §4.3.3
//! and Appendix F, with the precedence browsers use), decoding with
//! `encoding_rs`, and end-of-line handling (§2.11).
//!
//! Precedence, as in browsers (the Encoding Standard's "decode" lets a byte
//! order mark win, and RFC 7303 §3.6 puts the transport charset above the
//! encoding declaration):
//! 1. a UTF-8, UTF-16BE or UTF-16LE byte order mark;
//! 2. the `charset` parameter of the transport `Content-Type`, when it is a
//!    known label;
//! 3. Appendix F detection of the first four bytes: `00 3C 00 3F` /
//!    `3C 00 3F 00` are UTF-16 without a BOM; UCS-4 and EBCDIC patterns are
//!    unsupported (fatal); otherwise the encoding declaration of an
//!    ASCII-compatible `<?xml … ?>`;
//! 4. UTF-8.
//!
//! An encoding declaration naming an unknown encoding is a fatal error (the
//! processor cannot read the entity, §4.3.3). One naming UTF-16 in a
//! document that Appendix F found to be 8-bit is read as UTF-8, as the HTML
//! standard's "get an XML encoding" does. Byte sequences that are malformed
//! in the chosen encoding are a fatal error (§4.3.3): they decode to
//! U+FFFD so the text after them stays aligned, and the parser reports the
//! error at the first one as soon as it gets there (errors earlier in the
//! document are reported first, as a streaming parser would).

use encoding_rs::{DecoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE};

/// Longest prefix examined for the encoding declaration.
const DECLARATION_PREFIX: usize = 1024;

/// The decoded, newline-normalized document text.
#[derive(Debug)]
pub(crate) struct Decoded {
    pub text: String,
    pub encoding: &'static Encoding,
    /// The first decoding error: its byte offset in `text` and a message.
    pub error: Option<(usize, String)>,
}

/// Decode `bytes` (a whole document entity). Never fails: an unsupported
/// encoding yields empty text and an error.
pub(crate) fn decode_document(bytes: &[u8], transport: Option<&str>) -> Decoded {
    let (encoding, bom_len) = match detect(bytes, transport) {
        Ok(found) => found,
        Err(message) => {
            return Decoded {
                text: String::new(),
                encoding: UTF_8,
                error: Some((0, message)),
            };
        }
    };
    let body = bytes.get(bom_len..).unwrap_or(&[]);
    let (raw, malformed_at) = decode_marking_errors(encoding, body);
    let error = malformed_at.map(|at| {
        // The offset after newline normalization: the prefix normalizes on
        // its own (the character at `at` is U+FFFD, never LF).
        let prefix = raw.get(..at).unwrap_or("").to_string();
        (
            normalize_newlines(prefix).len(),
            format!(
                "byte sequence not valid in the document's encoding ({})",
                encoding.name()
            ),
        )
    });
    Decoded {
        text: normalize_newlines(raw),
        encoding,
        error,
    }
}

/// The encoding and the length of its byte order mark, or an error message
/// for encodings this processor cannot read.
pub(crate) fn detect(
    bytes: &[u8],
    transport: Option<&str>,
) -> Result<(&'static Encoding, usize), String> {
    if let Some(found) = Encoding::for_bom(bytes) {
        return Ok(found);
    }
    if let Some(label) = transport
        && let Some(encoding) = Encoding::for_label(label.trim().as_bytes())
    {
        if encoding == encoding_rs::REPLACEMENT {
            return Err(format!("unsupported encoding \"{}\"", label.trim()));
        }
        return Ok((encoding, 0));
    }
    match bytes.get(..4) {
        Some([0, 0, 0, 0x3C] | [0x3C, 0, 0, 0] | [0, 0, 0x3C, 0] | [0, 0x3C, 0, 0]) => {
            return Err("unsupported encoding (UCS-4)".into());
        }
        Some([0x4C, 0x6F, 0xA7, 0x94]) => return Err("unsupported encoding (EBCDIC)".into()),
        // Appendix F: UTF-16 without a byte order mark. The declaration
        // can only name a UTF-16 form here; the detected one is used.
        Some([0, 0x3C, 0, 0x3F]) => return Ok((UTF_16BE, 0)),
        Some([0x3C, 0, 0x3F, 0]) => return Ok((UTF_16LE, 0)),
        _ => {}
    }
    match declared_encoding(bytes) {
        None => Ok((UTF_8, 0)),
        Some(label) => match Encoding::for_label(label.as_bytes()) {
            None => Err(format!("unsupported encoding \"{label}\"")),
            Some(e) if e == encoding_rs::REPLACEMENT => {
                Err(format!("unsupported encoding \"{label}\""))
            }
            Some(e) if e == UTF_16BE || e == UTF_16LE => Ok((UTF_8, 0)),
            Some(e) => Ok((e, 0)),
        },
    }
}

/// The `encoding` pseudo-attribute of an ASCII-compatible XML declaration
/// at the very start of `bytes` (XML 1.0 §4.3.3 production \[80\]). Only
/// locates the label; the parser checks the declaration's syntax.
fn declared_encoding(bytes: &[u8]) -> Option<String> {
    let head = bytes.get(..bytes.len().min(DECLARATION_PREFIX))?;
    let rest = head.strip_prefix(b"<?xml")?;
    if !rest
        .first()
        .is_some_and(|&b| crate::chars::is_space_byte(b))
    {
        return None;
    }
    let end = rest.windows(2).position(|w| w == b"?>")?;
    let decl = rest.get(..end)?;
    let at = decl.windows(8).position(|w| w == b"encoding")?;
    let mut i = at + 8;
    let skip = |i: &mut usize| {
        while decl
            .get(*i)
            .is_some_and(|&b| crate::chars::is_space_byte(b))
        {
            *i += 1;
        }
    };
    skip(&mut i);
    if decl.get(i) != Some(&b'=') {
        return None;
    }
    i += 1;
    skip(&mut i);
    let quote = *decl.get(i).filter(|&&q| q == b'"' || q == b'\'')?;
    let start = i + 1;
    let len = decl.get(start..)?.iter().position(|&b| b == quote)?;
    // The parser checks the `EncName` syntax (production [81]) later.
    let label = decl.get(start..start + len)?;
    Some(String::from_utf8_lossy(label).into_owned())
}

/// Decode `body`, replacing malformed sequences with U+FFFD. Returns the
/// text and the byte offset of the first replacement made for an error.
fn decode_marking_errors(encoding: &'static Encoding, body: &[u8]) -> (String, Option<usize>) {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut out = String::with_capacity(body.len().saturating_add(16));
    let mut input = body;
    let mut first_error = None;
    loop {
        let (result, read) = decoder.decode_to_string_without_replacement(input, &mut out, true);
        input = input.get(read..).unwrap_or(&[]);
        match result {
            DecoderResult::InputEmpty => return (out, first_error),
            DecoderResult::Malformed(_, _) => {
                first_error.get_or_insert(out.len());
                out.push('\u{FFFD}');
            }
            DecoderResult::OutputFull => {
                out.reserve(input.len().saturating_mul(2).saturating_add(16));
            }
        }
    }
}

/// XML 1.0 §2.11: CR LF and lone CR become LF.
pub(crate) fn normalize_newlines(text: String) -> String {
    if !text.contains('\r') {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find('\r') {
        out.push_str(rest.get(..i).unwrap_or(""));
        out.push('\n');
        rest = rest.get(i + 1..).unwrap_or("");
        if let Some(r) = rest.strip_prefix('\n') {
            rest = r;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(bytes: &[u8], transport: Option<&str>) -> &'static str {
        match detect(bytes, transport) {
            Ok((e, _)) => e.name(),
            Err(_) => "error",
        }
    }

    #[test]
    fn detection_precedence() {
        assert_eq!(enc(b"<a/>", None), "UTF-8");
        assert_eq!(enc(b"\xEF\xBB\xBF<a/>", Some("iso-8859-1")), "UTF-8");
        assert_eq!(enc(b"\xFE\xFF\0<", None), "UTF-16BE");
        assert_eq!(enc(b"\xFF\xFE<\0", None), "UTF-16LE");
        assert_eq!(
            enc(b"<?xml version='1.0' encoding='ISO-8859-1'?><a/>", None),
            "windows-1252"
        );
        assert_eq!(
            enc(
                b"<?xml version='1.0' encoding='ISO-8859-1'?><a/>",
                Some("utf-8")
            ),
            "UTF-8"
        );
        assert_eq!(
            enc(
                b"<?xml version='1.0' encoding='ISO-8859-1'?><a/>",
                Some("bogus")
            ),
            "windows-1252"
        );
        assert_eq!(enc(b"\0<\0?\0x", None), "UTF-16BE");
        assert_eq!(enc(b"<\0?\0x\0", None), "UTF-16LE");
        assert_eq!(
            enc(b"<?xml version='1.0' encoding='UTF-16'?><a/>", None),
            "UTF-8"
        );
        assert_eq!(enc(b"<?xml version='1.0' encoding='nope'?>", None), "error");
        assert_eq!(enc(b"\0\0\0<", None), "error");
        assert_eq!(enc(b"\x4C\x6F\xA7\x94", None), "error");
        assert_eq!(
            enc(b"<?xml version='1.0' encoding='iso-2022-kr'?>", None),
            "error"
        );
    }

    #[test]
    fn malformed_bytes_are_marked() {
        let d = decode_document(b"<a>\r\nok\xFF</a>", None);
        assert_eq!(d.text, "<a>\nok\u{FFFD}</a>");
        assert_eq!(d.error.map(|e| e.0), Some(6));
        let d = decode_document(b"\xFF\xFE<\0a\0/\0>\0", None);
        assert_eq!(d.text, "<a/>");
        assert!(d.error.is_none());
    }

    #[test]
    fn newlines() {
        assert_eq!(
            normalize_newlines("a\r\nb\rc\n\r\r\n".into()),
            "a\nb\nc\n\n\n"
        );
        assert_eq!(normalize_newlines("plain".into()), "plain");
    }
}
