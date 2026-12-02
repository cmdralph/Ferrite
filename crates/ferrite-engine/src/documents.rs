//! Building documents from responses (HTML §7.5 "Loading web pages":
//! "load a document" picks the loader from the response's MIME type).

use encoding_rs::Encoding;
use ferrite_dom::{Document, QuirksMode};
use ferrite_html::{ParseOptions, parse_document, parse_document_bytes};
use ferrite_net::MimeType;
use url::Url;

/// How a response is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContentKind {
    /// `text/html`.
    Html,
    /// `application/xhtml+xml` and other XML types, parsed as HTML (no XML
    /// parser before a later milestone; reported to the compat log).
    Xhtml,
    /// HTML §7.5.4 "loading text documents": text/plain, text/css,
    /// JavaScript, JSON and other textual types.
    Text,
    /// HTML §7.5.6 "loading media documents": an image document.
    Image,
    /// Anything else would be a download (Milestone 6).
    Unsupported(String),
}

/// Parse options for every document: no script runs before Milestone 4,
/// so the parser's scripting flag is off and `<noscript>` content renders,
/// as in a browser with scripting disabled (HTML §13.2.4.5).
pub(crate) fn parse_options() -> ParseOptions {
    ParseOptions { scripting: false }
}

/// Decide how to show a response, from its MIME type and (when the type is
/// missing or unknown, MIME Sniffing §7.1) its first bytes.
pub(crate) fn classify(mime: Option<&MimeType>, body: &[u8], is_file: bool) -> ContentKind {
    let essence = mime.map(MimeType::essence).unwrap_or_default();
    let unknown = matches!(
        essence.as_str(),
        "" | "unknown/unknown" | "application/unknown" | "*/*"
    ) || (is_file && essence == "application/octet-stream");
    if unknown {
        return sniff(body);
    }
    classify_essence(&essence, mime)
}

fn classify_essence(essence: &str, mime: Option<&MimeType>) -> ContentKind {
    if essence == "text/html" {
        return ContentKind::Html;
    }
    if essence == "application/xhtml+xml" {
        return ContentKind::Xhtml;
    }
    if mime.is_some_and(MimeType::is_javascript)
        || essence == "text/plain"
        || essence == "text/css"
        || essence == "text/csv"
        || essence == "text/markdown"
        || essence == "text/vtt"
        || essence == "application/json"
        || essence.ends_with("+json")
        || essence == "application/xml"
        || essence == "text/xml"
        || (essence.ends_with("+xml") && !essence.starts_with("image/"))
        || essence.starts_with("text/")
    {
        return ContentKind::Text;
    }
    if essence.starts_with("image/") {
        return ContentKind::Image;
    }
    ContentKind::Unsupported(essence.to_string())
}

/// A small subset of MIME Sniffing §7.1 "rules for identifying an unknown
/// MIME type": HTML signatures, image signatures, binary vs text.
fn sniff(body: &[u8]) -> ContentKind {
    let head = body.get(..body.len().min(1445)).unwrap_or(&[]);
    let start = head
        .iter()
        .position(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .unwrap_or(head.len());
    let rest = head.get(start..).unwrap_or(&[]);
    const HTML_SIGNATURES: &[&[u8]] = &[
        b"<!doctype html",
        b"<html",
        b"<head",
        b"<script",
        b"<iframe",
        b"<h1",
        b"<div",
        b"<font",
        b"<table",
        b"<a",
        b"<style",
        b"<title",
        b"<b",
        b"<body",
        b"<br",
        b"<p",
        b"<!--",
    ];
    for sig in HTML_SIGNATURES {
        if rest.len() > sig.len()
            && rest
                .get(..sig.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(sig))
            && rest
                .get(sig.len())
                .is_some_and(|&b| b == b' ' || b == b'>' || (sig == b"<!--" && b != 0))
        {
            return ContentKind::Html;
        }
    }
    let image_signatures: &[&[u8]] = &[
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"GIF87a",
        b"GIF89a",
        b"BM",
        b"\0\0\x01\0",
    ];
    if image_signatures.iter().any(|s| body.starts_with(s))
        || (body.starts_with(b"RIFF") && body.get(8..14) == Some(b"WEBPVP"))
    {
        return ContentKind::Image;
    }
    // MIME Sniffing §7.1 step 8-9: binary data bytes mean "not text".
    let binary = head
        .iter()
        .any(|&b| matches!(b, 0x00..=0x08 | 0x0b | 0x0e..=0x1a | 0x1c..=0x1f));
    if binary {
        ContentKind::Unsupported("application/octet-stream".into())
    } else {
        ContentKind::Text
    }
}

/// Parse an HTML document from its bytes with the transport charset.
/// Returns the document and its character encoding.
pub(crate) fn html_document(bytes: &[u8], charset: Option<&str>) -> (Document, &'static Encoding) {
    parse_document_bytes(bytes, charset, &parse_options())
}

/// Parse an internal (generated) HTML page.
pub(crate) fn internal_document(html: &str) -> Document {
    parse_document(html, &parse_options())
}

/// Style added to plain-text documents (HTML §7.5.4 lets the UA add head
/// content): wrap long lines like other browsers do.
const TEXT_STYLE: &str = "pre { white-space: pre-wrap; overflow-wrap: break-word; }";

/// HTML §7.5.4 "loading text documents": a no-quirks document whose body
/// is one `pre` element holding the decoded text (equivalent to the
/// parser receiving `<pre>` and a newline, then switching to PLAINTEXT).
/// Returns the document and the encoding the text was decoded with.
pub(crate) fn text_document(bytes: &[u8], charset: Option<&str>) -> (Document, &'static Encoding) {
    let encoding = charset
        .and_then(|c| Encoding::for_label(c.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    // `decode` sniffs a BOM first (Encoding §6 "decode").
    let (text, used, _) = encoding.decode(bytes);
    // Input stream preprocessing (HTML §13.2.3.5): CR LF / CR → LF; the
    // PLAINTEXT state turns U+0000 into U+FFFD.
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\n');
            }
            '\0' => normalized.push('\u{FFFD}'),
            c => normalized.push(c),
        }
    }
    let mut doc = Document::new();
    doc.set_quirks_mode(QuirksMode::NoQuirks);
    let root = doc.root();
    let html = doc.create_html_element("html", &[]);
    let head = doc.create_html_element("head", &[]);
    let style = doc.create_html_element("style", &[]);
    let body = doc.create_html_element("body", &[]);
    let pre = doc.create_html_element("pre", &[]);
    let _ = doc.append_child(root, html);
    let _ = doc.append_child(html, head);
    let _ = doc.append_child(head, style);
    let _ = doc.append_text(style, TEXT_STYLE);
    let _ = doc.append_child(html, body);
    let _ = doc.append_child(body, pre);
    if !normalized.is_empty() {
        let _ = doc.append_text(pre, &normalized);
    }
    (doc, used)
}

/// Style for image documents: the image centred on a neutral canvas.
const IMAGE_STYLE: &str =
    "body { margin: 0; background: #222; } img { display: block; margin: auto; }";

/// HTML §7.5.6 "loading media documents" for an image.
pub(crate) fn image_document(url: &Url) -> Document {
    let mut doc = Document::new();
    doc.set_quirks_mode(QuirksMode::NoQuirks);
    let root = doc.root();
    let html = doc.create_html_element("html", &[]);
    let head = doc.create_html_element("head", &[]);
    let style = doc.create_html_element("style", &[]);
    let body = doc.create_html_element("body", &[]);
    let img = doc.create_html_element("img", &[("src", url.as_str())]);
    let _ = doc.append_child(root, html);
    let _ = doc.append_child(html, head);
    let _ = doc.append_child(head, style);
    let _ = doc.append_text(style, IMAGE_STYLE);
    let _ = doc.append_child(html, body);
    let _ = doc.append_child(body, img);
    doc
}

/// The file name shown as the title of text and image documents: the last
/// non-empty path segment, percent-decoded, else the host.
pub(crate) fn file_name_title(url: &Url) -> String {
    let segment = url
        .path_segments()
        .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
        .map(|seg| String::from_utf8_lossy(&percent_decode(seg)).into_owned());
    match segment {
        Some(s) if !s.is_empty() => s,
        _ => url.host_str().unwrap_or(url.as_str()).to_string(),
    }
}

/// URL Standard §1.3 "percent-decode" a string.
pub(crate) fn percent_decode(input: &str) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b%zz%4"), b"a b%zz%4");
        assert_eq!(percent_decode("%C3%A9"), "é".as_bytes());
    }

    fn mime(s: &str) -> Option<MimeType> {
        MimeType::parse(s)
    }

    #[test]
    fn classification() {
        use ContentKind::*;
        let cases: &[(&str, ContentKind)] = &[
            ("text/html; charset=utf-8", Html),
            ("application/xhtml+xml", Xhtml),
            ("text/plain", Text),
            ("text/css", Text),
            ("text/javascript", Text),
            ("application/javascript", Text),
            ("application/json", Text),
            ("application/ld+json", Text),
            ("text/x-rust", Text),
            ("image/png", Image),
            ("image/svg+xml", Image),
            ("application/pdf", Unsupported("application/pdf".into())),
            ("application/zip", Unsupported("application/zip".into())),
        ];
        for (m, expected) in cases {
            assert_eq!(&classify(mime(m).as_ref(), b"", false), expected, "{m}");
        }
    }

    #[test]
    fn sniffing() {
        assert_eq!(
            classify(None, b"  <!DOCTYPE html><p>", false),
            ContentKind::Html
        );
        assert_eq!(classify(None, b"<HTML><body>", false), ContentKind::Html);
        assert_eq!(
            classify(None, b"\x89PNG\r\n\x1a\n....", false),
            ContentKind::Image
        );
        assert_eq!(classify(None, b"just text", false), ContentKind::Text);
        assert!(matches!(
            classify(None, b"\x00\x01\x02bin", false),
            ContentKind::Unsupported(_)
        ));
        let octet = mime("application/octet-stream");
        assert_eq!(classify(octet.as_ref(), b"<html>", true), ContentKind::Html);
        assert!(matches!(
            classify(octet.as_ref(), b"<html>", false),
            ContentKind::Unsupported(_)
        ));
    }

    #[test]
    fn text_documents() {
        let (doc, encoding) = text_document(b"a\r\nb\rc\0<b>", None);
        assert_eq!(encoding, encoding_rs::UTF_8);
        let pre = doc
            .descendants(doc.root())
            .find(|&n| doc.is_html_element(n, &ferrite_dom::atoms::PRE))
            .unwrap();
        assert_eq!(doc.text_content(pre), "a\nb\nc\u{FFFD}<b>");
        let (latin1, encoding) = text_document(b"caf\xe9", Some("iso-8859-1"));
        assert!(doc_text(&latin1).contains("café"));
        assert_eq!(encoding, encoding_rs::WINDOWS_1252);
        let (bom, encoding) = text_document(b"\xef\xbb\xbfhi", Some("iso-8859-1"));
        assert!(doc_text(&bom).ends_with("hi"));
        assert_eq!(encoding, encoding_rs::UTF_8);
    }

    fn doc_text(doc: &Document) -> String {
        doc.text_content(doc.body().unwrap())
    }

    #[test]
    fn titles() {
        let u = |s| Url::parse(s).unwrap();
        assert_eq!(
            file_name_title(&u("https://a.test/x/My%20File.png")),
            "My File.png"
        );
        assert_eq!(file_name_title(&u("https://a.test/x/a+b.txt")), "a+b.txt");
        assert_eq!(file_name_title(&u("https://a.test/dir/")), "dir");
        assert_eq!(file_name_title(&u("https://a.test/")), "a.test");
    }
}
