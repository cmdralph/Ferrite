//! Encoding sniffing and decoding (WHATWG HTML §13.2.3).
//!
//! - [`sniff`] is the encoding sniffing algorithm (§13.2.3.2): BOM sniffing,
//!   the transport-layer charset, the `<meta>` prescan, then the default
//!   (windows-1252, the suggested default for "all other locales").
//! - [`prescan`] is "prescan a byte stream to determine its encoding",
//!   including "get an attribute" and "get an XML encoding".
//! - [`extract_character_encoding_from_meta`] is §2.5.3 "the algorithm for
//!   extracting a character encoding from a meta element", which the tree
//!   builder also needs for `<meta http-equiv=content-type content=...>`.
//! - [`meta_declared_encoding`] and [`change_the_encoding`] are the pieces
//!   the tree builder needs when a `<meta>` declares an encoding while the
//!   confidence is tentative (§13.2.6.4.4, §13.2.3.4).
//! - [`decode`] / [`StreamDecoder`] decode to UTF-8 with the Encoding
//!   standard's BOM handling (a BOM overrides the given encoding and is
//!   stripped) and malformed-sequence replacement, via `encoding_rs`.
//!
//! Out of scope here (they need state this module does not have): a user
//! override of the encoding, the parent-document and last-visit steps, and
//! frequency-analysis autodetection (§13.2.3.2 steps 2, 6–8). Callers that
//! have that information can consult it before falling back to [`sniff`]'s
//! default.

use encoding_rs::{CoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED};

/// §13.2.3 confidence in the chosen encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Confidence {
    /// The encoding may still change (a `<meta>` found while parsing can
    /// trigger "change the encoding", §13.2.3.4).
    Tentative,
    /// The encoding is final (BOM, transport layer, or a confirmed change).
    Certain,
    /// The input is already Unicode (e.g. a string fed directly).
    Irrelevant,
}

/// How many leading bytes the prescan examines. §13.2.3.2 encourages user
/// agents to prescan only the first 1024 bytes (the conformance limit for
/// character encoding declarations).
pub const PRESCAN_LIMIT: usize = 1024;

/// The fallback encoding: §13.2.3.2's suggested default for locales without
/// a more specific legacy default.
pub const DEFAULT_ENCODING: &Encoding = WINDOWS_1252;

/// The encoding sniffing algorithm (§13.2.3.2), given the bytes available so
/// far and the transport layer's charset label (e.g. the `charset` parameter
/// of `Content-Type`), if any.
pub fn sniff(bytes: &[u8], transport_charset: Option<&str>) -> (&'static Encoding, Confidence) {
    // Step 1: BOM sniffing.
    if let Some(encoding) = bom_sniff(bytes) {
        return (encoding, Confidence::Certain);
    }
    // Step 4: the transport layer's encoding, if it is a supported label.
    if let Some(encoding) =
        transport_charset.and_then(|label| Encoding::for_label(label.as_bytes()))
    {
        return (encoding, Confidence::Certain);
    }
    // Step 5: prescan the first PRESCAN_LIMIT bytes.
    let head = bytes.get(..PRESCAN_LIMIT).unwrap_or(bytes);
    if let Some(encoding) = prescan(head) {
        return (encoding, Confidence::Tentative);
    }
    // Step 9: the default.
    (DEFAULT_ENCODING, Confidence::Tentative)
}

/// BOM sniffing (Encoding standard): UTF-8, UTF-16BE or UTF-16LE when
/// `bytes` starts with the corresponding byte order mark.
pub fn bom_sniff(bytes: &[u8]) -> Option<&'static Encoding> {
    Encoding::for_bom(bytes).map(|(encoding, _bom_length)| encoding)
}

/// Decodes a complete byte stream to UTF-8 (the Encoding standard's
/// "decode": a leading BOM overrides `encoding` and is removed; malformed
/// sequences become U+FFFD).
pub fn decode(bytes: &[u8], encoding: &'static Encoding) -> String {
    let (text, _encoding_used, _had_errors) = encoding.decode(bytes);
    text.into_owned()
}

/// Incremental decoder for bytes arriving in chunks (BOM-aware, like
/// [`decode`]). Multi-byte sequences may be split across chunks.
pub struct StreamDecoder {
    decoder: encoding_rs::Decoder,
    /// Set once a chunk with `last = true` was decoded; encoding_rs panics
    /// if a finished decoder is used again.
    finished: bool,
}

impl std::fmt::Debug for StreamDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDecoder")
            .field("encoding", &self.decoder.encoding().name())
            .finish()
    }
}

impl StreamDecoder {
    pub fn new(encoding: &'static Encoding) -> Self {
        Self {
            decoder: encoding.new_decoder(),
            finished: false,
        }
    }

    /// The encoding in use (a BOM seen at the start may have changed it).
    pub fn encoding(&self) -> &'static Encoding {
        self.decoder.encoding()
    }

    /// Decodes the next chunk. Pass `last = true` with the final chunk (it
    /// may be empty) so an incomplete trailing sequence becomes U+FFFD.
    ///
    /// After the final chunk the decoder is finished: further calls return
    /// an empty string (input after end-of-stream is ignored).
    pub fn decode_chunk(&mut self, bytes: &[u8], last: bool) -> String {
        if self.finished {
            return String::new();
        }
        self.finished = last;
        let mut out = String::new();
        let mut input = bytes;
        loop {
            let needed = self
                .decoder
                .max_utf8_buffer_length(input.len())
                .unwrap_or(input.len());
            out.reserve(needed.max(16));
            let (result, read, _had_errors) = self.decoder.decode_to_string(input, &mut out, last);
            input = input.get(read..).unwrap_or_default();
            match result {
                CoderResult::InputEmpty => return out,
                CoderResult::OutputFull => continue,
            }
        }
    }
}

/// The encoding a parsed `<meta>` element declares, per the "in head"
/// insertion mode rules for a `meta` start tag (§13.2.6.4.4): the `charset`
/// attribute if getting an encoding from it succeeds, otherwise
/// `http-equiv="Content-Type"` with a `content` attribute run through
/// [`extract_character_encoding_from_meta`]. The caller applies the result
/// with [`change_the_encoding`] only while the confidence is tentative.
pub fn meta_declared_encoding(
    charset: Option<&str>,
    http_equiv: Option<&str>,
    content: Option<&str>,
) -> Option<&'static Encoding> {
    if let Some(encoding) = charset.and_then(|label| Encoding::for_label(label.as_bytes())) {
        return Some(encoding);
    }
    if http_equiv.is_some_and(|v| v.eq_ignore_ascii_case("content-type")) {
        return content.and_then(extract_character_encoding_from_meta);
    }
    None
}

/// What "change the encoding" (§13.2.3.4) decides when the parser finds an
/// encoding declaration while the confidence is tentative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodingChange {
    /// Keep decoding as before; the confidence becomes certain (steps 1, 4).
    Keep,
    /// Switch to this encoding with confidence certain: on the fly if every
    /// byte decoded so far means the same in both encodings, otherwise by
    /// re-parsing the document (steps 5, 6).
    Switch(&'static Encoding),
}

/// Steps 1–4 of "change the encoding" (§13.2.3.4): UTF-16 input ignores the
/// declaration, UTF-16 declarations mean UTF-8, x-user-defined means
/// windows-1252, and a declaration of the current encoding just confirms
/// it.
pub fn change_the_encoding(current: &'static Encoding, new: &'static Encoding) -> EncodingChange {
    if current == UTF_16BE || current == UTF_16LE {
        return EncodingChange::Keep;
    }
    let mut new = utf16_to_utf8(new);
    if new == X_USER_DEFINED {
        new = WINDOWS_1252;
    }
    if new == current {
        EncodingChange::Keep
    } else {
        EncodingChange::Switch(new)
    }
}

/// Bytes the prescan treats as whitespace (TAB, LF, FF, CR, SPACE).
fn is_space(b: u8) -> bool {
    matches!(b, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

/// "UTF-16BE/LE" → UTF-8, as the prescan's processing step and "get an XML
/// encoding" require.
fn utf16_to_utf8(encoding: &'static Encoding) -> &'static Encoding {
    if encoding == UTF_16BE || encoding == UTF_16LE {
        UTF_8
    } else {
        encoding
    }
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let tail = haystack.get(from..)?;
    if needle.is_empty() {
        return Some(from);
    }
    tail.windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

/// "Prescan a byte stream to determine its encoding" (§13.2.3.2), applied to
/// exactly `bytes` (the caller applies the end condition, normally
/// [`PRESCAN_LIMIT`]). Running out of bytes aborts the `<meta>` scan and
/// falls back to "get an XML encoding".
pub fn prescan(bytes: &[u8]) -> Option<&'static Encoding> {
    match prescan_meta(bytes) {
        Ok(encoding) => Some(encoding),
        Err(OutOfBytes) => xml_encoding(bytes),
    }
}

/// The prescan ran past the end of the available bytes.
struct OutOfBytes;

fn byte_at(bytes: &[u8], pos: usize) -> Result<u8, OutOfBytes> {
    bytes.get(pos).copied().ok_or(OutOfBytes)
}

/// The main loop of the prescan. `Err` means the prescan was aborted (it
/// only returns once an encoding is found).
fn prescan_meta(bytes: &[u8]) -> Result<&'static Encoding, OutOfBytes> {
    // Prescan for UTF-16 XML declarations.
    if bytes.starts_with(&[0x3C, 0x00, 0x3F, 0x00, 0x78, 0x00]) {
        return Ok(UTF_16LE);
    }
    if bytes.starts_with(&[0x00, 0x3C, 0x00, 0x3F, 0x00, 0x78]) {
        return Ok(UTF_16BE);
    }
    let mut pos = 0usize;
    loop {
        let rest = bytes.get(pos..).ok_or(OutOfBytes)?;
        if rest.is_empty() {
            return Err(OutOfBytes);
        }
        if rest.starts_with(b"<!--") {
            // Point at the '>' of the first "-->" after the '<' (its dashes
            // may be the ones of "<!--").
            let end = find(bytes, b"-->", pos + 2).ok_or(OutOfBytes)?;
            pos = end + 2;
        } else if is_meta_start(rest) {
            pos += 5; // the space or slash after "<meta"
            if let Some(encoding) = meta_charset(bytes, &mut pos)? {
                return Ok(encoding);
            }
        } else if is_tag_start(rest) {
            // Point at the next whitespace or '>' byte.
            pos = bytes
                .get(pos..)
                .and_then(|r| r.iter().position(|&b| is_space(b) || b == b'>'))
                .map(|i| i + pos)
                .ok_or(OutOfBytes)?;
            while get_attribute(bytes, &mut pos)?.is_some() {}
        } else if rest.starts_with(b"<!") || rest.starts_with(b"</") || rest.starts_with(b"<?") {
            // Point at the first '>' after the '<'.
            pos = find(bytes, b">", pos + 1).ok_or(OutOfBytes)?;
        }
        // "Next byte".
        pos += 1;
    }
}

/// `<meta` (ASCII case-insensitive) followed by whitespace or `/`.
fn is_meta_start(rest: &[u8]) -> bool {
    match rest.get(..6) {
        Some([b'<', m, e, t, a, sep]) => {
            m.eq_ignore_ascii_case(&b'm')
                && e.eq_ignore_ascii_case(&b'e')
                && t.eq_ignore_ascii_case(&b't')
                && a.eq_ignore_ascii_case(&b'a')
                && (is_space(*sep) || *sep == b'/')
        }
        _ => false,
    }
}

/// `<`, an optional `/`, then an ASCII letter.
fn is_tag_start(rest: &[u8]) -> bool {
    matches!(rest, [b'<', b'/', c, ..] | [b'<', c, ..] if c.is_ascii_alphabetic())
}

/// The `<meta` branch of the prescan loop: collects the attributes and runs
/// the "processing" steps. `Ok(None)` continues with the next byte.
fn meta_charset(bytes: &[u8], pos: &mut usize) -> Result<Option<&'static Encoding>, OutOfBytes> {
    let mut attribute_list: Vec<Vec<u8>> = Vec::new();
    let mut got_pragma = false;
    let mut need_pragma: Option<bool> = None;
    // None: null; Some(None): failure; Some(Some(e)): an encoding.
    let mut charset: Option<Option<&'static Encoding>> = None;
    while let Some((name, value)) = get_attribute(bytes, pos)? {
        if attribute_list.contains(&name) {
            continue;
        }
        match name.as_slice() {
            b"http-equiv" => {
                if value == b"content-type" {
                    got_pragma = true;
                }
            }
            b"content" => {
                if let Some(encoding) = extract_encoding_from_meta_bytes(&value)
                    && charset.is_none()
                {
                    charset = Some(Some(encoding));
                    need_pragma = Some(true);
                }
            }
            b"charset" => {
                charset = Some(Encoding::for_label(&value));
                need_pragma = Some(false);
            }
            _ => {}
        }
        attribute_list.push(name);
    }
    // Processing.
    let Some(need_pragma) = need_pragma else {
        return Ok(None);
    };
    if need_pragma && !got_pragma {
        return Ok(None);
    }
    let Some(Some(encoding)) = charset else {
        return Ok(None);
    };
    let encoding = utf16_to_utf8(encoding);
    Ok(Some(if encoding == X_USER_DEFINED {
        WINDOWS_1252
    } else {
        encoding
    }))
}

/// A prescanned attribute: lowercased `(name, value)` bytes.
type Attribute = (Vec<u8>, Vec<u8>);

/// "Get an attribute" (§13.2.3.2). Returns the lowercased name and value as
/// bytes (only ASCII bytes matter for encoding detection), `Ok(None)` when
/// there is no further attribute (at `>`), or `Err` when out of bytes.
fn get_attribute(bytes: &[u8], pos: &mut usize) -> Result<Option<Attribute>, OutOfBytes> {
    // Skip whitespace and slashes.
    loop {
        let b = byte_at(bytes, *pos)?;
        if is_space(b) || b == b'/' {
            *pos += 1;
        } else {
            break;
        }
    }
    if byte_at(bytes, *pos)? == b'>' {
        return Ok(None);
    }
    let mut name = Vec::new();
    // Attribute name.
    loop {
        let b = byte_at(bytes, *pos)?;
        if b == b'=' && !name.is_empty() {
            *pos += 1;
            return get_attribute_value(bytes, pos, name).map(Some);
        }
        if is_space(b) {
            break;
        }
        if b == b'/' || b == b'>' {
            return Ok(Some((name, Vec::new())));
        }
        name.push(b.to_ascii_lowercase());
        *pos += 1;
    }
    // Spaces.
    while is_space(byte_at(bytes, *pos)?) {
        *pos += 1;
    }
    if byte_at(bytes, *pos)? != b'=' {
        return Ok(Some((name, Vec::new())));
    }
    *pos += 1;
    get_attribute_value(bytes, pos, name).map(Some)
}

/// The "value" steps of "get an attribute".
fn get_attribute_value(
    bytes: &[u8],
    pos: &mut usize,
    name: Vec<u8>,
) -> Result<Attribute, OutOfBytes> {
    let mut value = Vec::new();
    while is_space(byte_at(bytes, *pos)?) {
        *pos += 1;
    }
    let b = byte_at(bytes, *pos)?;
    if b == b'"' || b == b'\'' {
        loop {
            *pos += 1;
            let c = byte_at(bytes, *pos)?;
            if c == b {
                *pos += 1;
                return Ok((name, value));
            }
            value.push(c.to_ascii_lowercase());
        }
    }
    if b == b'>' {
        return Ok((name, value));
    }
    value.push(b.to_ascii_lowercase());
    *pos += 1;
    loop {
        let c = byte_at(bytes, *pos)?;
        if is_space(c) || c == b'>' {
            return Ok((name, value));
        }
        value.push(c.to_ascii_lowercase());
        *pos += 1;
    }
}

/// "Get an XML encoding" (§13.2.3.2): the `encoding` pseudo-attribute of a
/// leading `<?xml ...>` declaration.
pub fn xml_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    if !bytes.starts_with(b"<?xml") {
        return None;
    }
    let declaration_end = find(bytes, b">", 0)?;
    let declaration = bytes.get(..declaration_end)?;
    let mut pos = find(declaration, b"encoding", 0)? + b"encoding".len();
    while *bytes.get(pos)? <= 0x20 {
        pos += 1;
    }
    if *bytes.get(pos)? != b'=' {
        return None;
    }
    pos += 1;
    while *bytes.get(pos)? <= 0x20 {
        pos += 1;
    }
    let quote = *bytes.get(pos)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    pos += 1;
    let end = find(bytes, &[quote], pos)?;
    let potential = bytes.get(pos..end)?;
    if potential.iter().any(|&b| b <= 0x20) {
        return None;
    }
    Encoding::for_label(potential).map(utf16_to_utf8)
}

/// §2.5.3 "the algorithm for extracting a character encoding from a meta
/// element" (e.g. on the `content` attribute of
/// `<meta http-equiv="Content-Type">`).
pub fn extract_character_encoding_from_meta(s: &str) -> Option<&'static Encoding> {
    extract_encoding_from_meta_bytes(s.as_bytes())
}

fn extract_encoding_from_meta_bytes(s: &[u8]) -> Option<&'static Encoding> {
    let mut position = 0usize;
    loop {
        // Loop: the first "charset" (ASCII case-insensitive) after position.
        let found = s
            .get(position..)?
            .windows(7)
            .position(|w| w.eq_ignore_ascii_case(b"charset"))?;
        let mut p = position + found + 7;
        while s.get(p).is_some_and(|&b| is_space(b)) {
            p += 1;
        }
        if s.get(p) != Some(&b'=') {
            // Resume just before that next character.
            position = p;
            continue;
        }
        p += 1;
        while s.get(p).is_some_and(|&b| is_space(b)) {
            p += 1;
        }
        return match s.get(p) {
            None => None,
            Some(&q @ (b'"' | b'\'')) => {
                let start = p + 1;
                let end = find(s, &[q], start)?;
                Encoding::for_label(s.get(start..end)?)
            }
            Some(_) => {
                let end = s
                    .get(p..)?
                    .iter()
                    .position(|&b| is_space(b) || b == b';')
                    .map_or(s.len(), |i| i + p);
                Encoding::for_label(s.get(p..end)?)
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{EUC_JP, ISO_8859_2, SHIFT_JIS};

    #[test]
    fn stream_decoder_after_last_chunk_is_inert() {
        // Fuzz regression `html_encoding/stream-decoder-reuse`: encoding_rs
        // panics when a finished decoder is reused.
        let mut d = StreamDecoder::new(UTF_8);
        assert_eq!(d.decode_chunk(b"ab", true), "ab");
        assert_eq!(d.decode_chunk(b"cd", false), "");
        assert_eq!(d.decode_chunk(b"", true), "");
    }

    #[test]
    fn bom_wins() {
        assert_eq!(
            sniff(b"\xEF\xBB\xBF<meta charset=iso-8859-2>", Some("euc-jp")),
            (UTF_8, Confidence::Certain)
        );
        assert_eq!(sniff(b"\xFF\xFEa\0", None), (UTF_16LE, Confidence::Certain));
        assert_eq!(sniff(b"\xFE\xFF\0a", None), (UTF_16BE, Confidence::Certain));
    }

    #[test]
    fn transport_then_prescan_then_default() {
        assert_eq!(
            sniff(b"<meta charset=iso-8859-2>", Some(" Shift_JIS ")),
            (SHIFT_JIS, Confidence::Certain)
        );
        assert_eq!(
            sniff(b"<meta charset=iso-8859-2>", Some("bogus")),
            (ISO_8859_2, Confidence::Tentative)
        );
        assert_eq!(
            sniff(b"<p>hello", None),
            (WINDOWS_1252, Confidence::Tentative)
        );
    }

    #[test]
    fn prescan_limit() {
        let mut doc = vec![b' '; PRESCAN_LIMIT];
        doc.extend_from_slice(b"<meta charset=euc-jp>");
        assert_eq!(sniff(&doc, None).0, WINDOWS_1252);
        doc.drain(..30);
        assert_eq!(sniff(&doc, None).0, EUC_JP);
    }

    #[test]
    fn meta_variants() {
        assert_eq!(prescan(b"<meta charset='euc-jp'>"), Some(EUC_JP));
        assert_eq!(prescan(b"<META CHARSET=EUC-JP>"), Some(EUC_JP));
        assert_eq!(prescan(b"<meta/charset=euc-jp>"), Some(EUC_JP));
        assert_eq!(
            prescan(b"<meta http-equiv=Content-Type content='text/html; charset=euc-jp'>"),
            Some(EUC_JP)
        );
        // content without the pragma is ignored
        assert_eq!(prescan(b"<meta content='text/html; charset=euc-jp'>"), None);
        // the first of duplicate attributes wins
        assert_eq!(
            prescan(b"<meta charset=euc-jp charset=iso-8859-2>"),
            Some(EUC_JP)
        );
        assert_eq!(prescan(b"<meta charset=utf-16le>"), Some(UTF_8));
        assert_eq!(
            prescan(b"<meta charset=x-user-defined>"),
            Some(WINDOWS_1252)
        );
        // unknown labels are failures and scanning continues
        assert_eq!(
            prescan(b"<meta charset=nonsense><meta charset=euc-jp>"),
            Some(EUC_JP)
        );
        // comments and other markup are skipped
        assert_eq!(
            prescan(b"<!-- <meta charset=iso-8859-2> --><meta charset=euc-jp>"),
            Some(EUC_JP)
        );
        assert_eq!(
            prescan(b"<p title='<meta charset=iso-8859-2>'><meta charset=euc-jp>"),
            Some(EUC_JP)
        );
        assert_eq!(prescan(b"<meta charset=euc-jp"), None);
    }

    #[test]
    fn xml_declarations() {
        assert_eq!(
            prescan(b"<?xml version='1.0' encoding='euc-jp'?>"),
            Some(EUC_JP)
        );
        assert_eq!(
            prescan(b"<?xml version=\"1.0\" encoding = \"utf-16\"?>"),
            Some(UTF_8)
        );
        assert_eq!(prescan(b"<?xml version='1.0'?>"), None);
        assert_eq!(prescan(b"<?xml encoding='euc jp'?>"), None);
        assert_eq!(prescan(b"<\0?\0x\0m\0l\0"), Some(UTF_16LE));
        assert_eq!(prescan(b"\0<\0?\0x\0m\0l"), Some(UTF_16BE));
    }

    #[test]
    fn meta_content_extraction() {
        let e = extract_character_encoding_from_meta;
        assert_eq!(e("text/html; charset=euc-jp"), Some(EUC_JP));
        assert_eq!(e("text/html; CHARSET = \"euc-jp\""), Some(EUC_JP));
        assert_eq!(e("charset='euc-jp"), None);
        assert_eq!(e("charsetcharset=euc-jp;x"), Some(EUC_JP));
        assert_eq!(e("charset"), None);
        assert_eq!(e("charset="), None);
        assert_eq!(e("text/html"), None);
    }

    #[test]
    fn meta_declarations_and_changes() {
        assert_eq!(
            meta_declared_encoding(Some("euc-jp"), None, None),
            Some(EUC_JP)
        );
        assert_eq!(
            meta_declared_encoding(
                Some("bogus"),
                Some("Content-TYPE"),
                Some("text/html;charset=euc-jp")
            ),
            Some(EUC_JP)
        );
        assert_eq!(
            meta_declared_encoding(None, None, Some("text/html;charset=euc-jp")),
            None
        );
        assert_eq!(change_the_encoding(UTF_16LE, EUC_JP), EncodingChange::Keep);
        assert_eq!(
            change_the_encoding(WINDOWS_1252, UTF_16BE),
            EncodingChange::Switch(UTF_8)
        );
        assert_eq!(
            change_the_encoding(WINDOWS_1252, X_USER_DEFINED),
            EncodingChange::Keep
        );
        assert_eq!(
            change_the_encoding(WINDOWS_1252, EUC_JP),
            EncodingChange::Switch(EUC_JP)
        );
    }

    #[test]
    fn decoding() {
        assert_eq!(decode(b"caf\xE9", WINDOWS_1252), "café");
        assert_eq!(decode(b"\xEF\xBB\xBFcaf\xC3\xA9", WINDOWS_1252), "café");
        assert_eq!(decode(b"\xFF", UTF_8), "\u{FFFD}");
        let mut d = StreamDecoder::new(UTF_8);
        let mut s = d.decode_chunk(b"\xEF\xBB", false);
        s.push_str(&d.decode_chunk(b"\xBFcaf\xC3", false));
        s.push_str(&d.decode_chunk(b"\xA9", false));
        s.push_str(&d.decode_chunk(b"\xC3", true));
        assert_eq!(s, "café\u{FFFD}");
    }
}
