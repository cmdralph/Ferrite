//! Building documents from responses (HTML §7.5 "Loading web pages":
//! "load a document" picks the loader from the response's MIME type).

use encoding_rs::Encoding;
use ferrite_dom::{Atom, Attribute, Document, Namespace, NodeData, NodeId, QualName, QuirksMode};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_html::{ParseOptions, parse_document, parse_document_bytes};
use ferrite_net::MimeType;
use ferrite_xml::{XmlError, XmlParseOptions, parse_xml_document};
use url::Url;

/// How a response is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContentKind {
    /// `text/html`.
    Html,
    /// An XML document (HTML §7.5.2 "loading XML documents"):
    /// `application/xhtml+xml`, `application/xml`, `text/xml` and the other
    /// `+xml` types, parsed with `ferrite-xml`.
    Xml,
    /// `image/svg+xml` navigated to: parsed as XML, but SVG rendering is
    /// unsupported, so an informative document is shown.
    Svg,
    /// HTML §7.5.4 "loading text documents": text/plain, text/css,
    /// JavaScript, JSON and other textual types.
    Text,
    /// HTML §7.5.6 "loading media documents": an image document.
    Image,
    /// Anything else would be a download (Milestone 6).
    Unsupported(String),
}

/// Parse options for documents parsed in one go, which are the ones that
/// run no script (scripting disabled, internal and error pages): the
/// parser's scripting flag is off and `<noscript>` content renders, as in a
/// browser with scripting disabled (HTML §13.2.4.5). Documents that run
/// script are parsed incrementally by `crate::script::parse`.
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
    if essence == "image/svg+xml" {
        return ContentKind::Svg;
    }
    // MIME Sniffing §4.6 "XML MIME type"; HTML §7.5 "load a document"
    // loads every one as an XML document.
    if essence == "application/xml" || essence == "text/xml" || essence.ends_with("+xml") {
        return ContentKind::Xml;
    }
    if mime.is_some_and(MimeType::is_javascript)
        || essence == "text/plain"
        || essence == "text/css"
        || essence == "text/csv"
        || essence == "text/markdown"
        || essence == "text/vtt"
        || essence == "application/json"
        || essence.ends_with("+json")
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
    // MIME Sniffing §7.1: the "<?xml" pattern means text/xml.
    if rest.starts_with(b"<?xml") {
        return ContentKind::Xml;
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

/// An XML response turned into the document to show.
pub(crate) struct XmlLoad {
    pub doc: Document,
    pub encoding: &'static Encoding,
    /// Title for generated documents (source view, SVG notice).
    pub title: Option<String>,
    pub error: Option<XmlError>,
}

/// Style of the well-formedness error banner (after Chromium's).
const ERROR_BANNER_STYLE: &str = "display: block; white-space: pre-wrap; \
    border: 2px solid #c77; padding: 0 1em; margin: 1em; \
    background-color: #fdd; color: black";

/// HTML §7.5.2 "loading XML documents": parse with the XML parser
/// (`ferrite-xml`). A well-formedness error keeps the document parsed so
/// far and adds an error banner at its top, as Chromium does, and is
/// reported to the compat log. A document with no style information (no
/// `xml-stylesheet` processing instruction and nothing in the XHTML, SVG
/// or MathML namespaces) is shown as its source, as browsers show such
/// documents as a tree.
pub(crate) fn xml_document(bytes: &[u8], charset: Option<&str>, url: &Url) -> XmlLoad {
    let options = XmlParseOptions {
        transport_charset: charset.map(str::to_string),
    };
    let result = parse_xml_document(bytes, &options);
    let mut doc = result.document;
    if let Some(e) = &result.error {
        report(
            CompatArea::Html,
            "XML well-formedness error (partial document shown)",
            &format!(
                "{}: {e}",
                crate::internal_pages::ellipsize(url.as_str(), 200)
            ),
        );
    }
    if !has_style_information(&doc) {
        return XmlLoad {
            doc: xml_source_document(&doc, result.error.as_ref()),
            encoding: result.encoding,
            title: Some(file_name_title(url)),
            error: result.error,
        };
    }
    if let Some(e) = &result.error {
        insert_error_banner(&mut doc, e);
    }
    XmlLoad {
        doc,
        encoding: result.encoding,
        title: None,
        error: result.error,
    }
}

/// An SVG document navigated to (`image/svg+xml`): parsed, then shown as a
/// notice, since SVG rendering is not implemented (reported to the compat
/// log).
pub(crate) fn svg_document(bytes: &[u8], charset: Option<&str>, url: &Url) -> XmlLoad {
    let options = XmlParseOptions {
        transport_charset: charset.map(str::to_string),
    };
    let result = parse_xml_document(bytes, &options);
    report(
        CompatArea::Image,
        "SVG document (not rendered)",
        &crate::internal_pages::ellipsize(url.as_str(), 200),
    );
    let mut doc = Document::new();
    let body = html_skeleton(&mut doc, SOURCE_STYLE);
    let h1 = doc.create_html_element("h1", &[]);
    let _ = doc.append_child(body, h1);
    let _ = doc.append_text(h1, "SVG document");
    let p = doc.create_html_element("p", &[]);
    let _ = doc.append_child(body, p);
    let _ = doc.append_text(
        p,
        "Ferrite cannot render SVG yet (SVG support is planned for Milestone 10).",
    );
    if let Some(e) = &result.error {
        let err = doc.create_html_element("p", &[("class", "error")]);
        let _ = doc.append_child(body, err);
        let _ = doc.append_text(err, &error_line(e));
    }
    XmlLoad {
        doc,
        encoding: result.encoding,
        title: Some(file_name_title(url)),
        error: result.error,
    }
}

/// The error line of the banner and source view.
fn error_line(e: &XmlError) -> String {
    format!(
        "error on line {} at column {}: {}",
        e.line, e.column, e.message
    )
}

/// Whether an XML document can be rendered with CSS: it links a style
/// sheet, or uses a vocabulary with built-in rendering.
fn has_style_information(doc: &Document) -> bool {
    let root = doc.root();
    if doc.children(root).any(|n| {
        matches!(doc.data(n), NodeData::ProcessingInstruction { target, .. } if target == "xml-stylesheet")
    }) {
        return true;
    }
    doc.descendants(root).any(|n| {
        doc.element(n).is_some_and(|e| {
            matches!(
                e.name.ns,
                Namespace::Html | Namespace::Svg | Namespace::MathMl
            )
        })
    })
}

/// Style of generated XML documents (source view, SVG notice).
const SOURCE_STYLE: &str = "body { font-family: sans-serif; margin: 1em; } \
    pre { white-space: pre-wrap; overflow-wrap: break-word; font-family: monospace; \
    border-top: 1px solid #ccc; padding-top: 1em; } \
    .note { color: #555; } .error { color: #b00; font-family: monospace; }";

/// A no-quirks HTML document `<html><head><style>…</style></head><body>`;
/// returns the body.
fn html_skeleton(doc: &mut Document, style_text: &str) -> NodeId {
    doc.set_quirks_mode(QuirksMode::NoQuirks);
    let root = doc.root();
    let html = doc.create_html_element("html", &[]);
    let head = doc.create_html_element("head", &[]);
    let style = doc.create_html_element("style", &[]);
    let body = doc.create_html_element("body", &[]);
    let _ = doc.append_child(root, html);
    let _ = doc.append_child(html, head);
    let _ = doc.append_child(head, style);
    let _ = doc.append_text(style, style_text);
    let _ = doc.append_child(html, body);
    body
}

/// The source view of an XML document without style information: the
/// serialized document under a notice (and the error, if any).
fn xml_source_document(xml: &Document, error: Option<&XmlError>) -> Document {
    let mut doc = Document::new();
    let body = html_skeleton(&mut doc, SOURCE_STYLE);
    let note = doc.create_html_element("p", &[("class", "note")]);
    let _ = doc.append_child(body, note);
    let _ = doc.append_text(
        note,
        "This XML file does not appear to have any style information associated with it. \
         The document tree is shown below.",
    );
    if let Some(e) = error {
        let p = doc.create_html_element("p", &[("class", "error")]);
        let _ = doc.append_child(body, p);
        let _ = doc.append_text(p, &error_line(e));
    }
    let pre = doc.create_html_element("pre", &[]);
    let _ = doc.append_child(body, pre);
    let source = ferrite_xml::serialize_document(xml);
    if !source.is_empty() {
        let _ = doc.append_text(pre, &source);
    }
    doc
}

/// Insert the well-formedness error banner at the top of the rendering: at
/// the start of the XHTML `body` (or the end of the XHTML `html` element
/// when it has none), else first in the document element, else as a new
/// XHTML document element.
fn insert_error_banner(doc: &mut Document, e: &XmlError) {
    let xhtml = |local: &str| QualName::new(None, Namespace::Html, Atom::from(local));
    let style = Attribute::new(QualName::attr(Atom::from("style")), ERROR_BANNER_STYLE);
    let banner = doc.create_element(xhtml("parsererror"), vec![style]);
    let heading = doc.create_element(xhtml("h3"), Vec::new());
    let _ = doc.append_text(heading, "This page contains the following errors:");
    let message = doc.create_element(
        xhtml("div"),
        vec![Attribute::new(
            QualName::attr(Atom::from("style")),
            "font-family: monospace; font-size: 12px",
        )],
    );
    let _ = doc.append_text(message, &error_line(e));
    let footer = doc.create_element(xhtml("h3"), Vec::new());
    let _ = doc.append_text(
        footer,
        "Below is a rendering of the page up to the first error.",
    );
    for child in [heading, message, footer] {
        let _ = doc.append_child(banner, child);
    }
    let root = doc.root();
    match doc.document_element() {
        None => {
            let html = doc.create_element(xhtml("html"), Vec::new());
            let body = doc.create_element(xhtml("body"), Vec::new());
            let _ = doc.append_child(root, html);
            let _ = doc.append_child(html, body);
            let _ = doc.append_child(body, banner);
        }
        Some(el) if doc.is_html_element(el, &ferrite_dom::atoms::HTML) => match doc.body() {
            Some(body) => {
                let first = doc.first_child(body);
                let _ = doc.insert_before(body, banner, first);
            }
            None => {
                let _ = doc.append_child(el, banner);
            }
        },
        Some(el) => {
            let first = doc.first_child(el);
            let _ = doc.insert_before(el, banner, first);
        }
    }
}

/// The style sheet of an `xml-stylesheet` processing instruction (CSSOM
/// §6.3.2 "The xml-stylesheet processing instruction"; Associating Style
/// Sheets with XML documents 1.0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XmlStylesheet {
    pub href: String,
    pub media: Option<String>,
    pub title: String,
    pub alternate: bool,
}

/// The CSS style sheet `node` links, if it is an `xml-stylesheet`
/// processing instruction of an XML document with valid pseudo-attributes,
/// a CSS (or absent) `type` and a non-empty `href`, and is not an untitled
/// alternate. The caller only passes processing instructions of the
/// prolog (children of the document before the document element).
pub(crate) fn xml_stylesheet(doc: &Document, node: NodeId) -> Option<XmlStylesheet> {
    if doc.kind != ferrite_dom::DocumentKind::Xml {
        return None;
    }
    let NodeData::ProcessingInstruction { target, data } = doc.data(node) else {
        return None;
    };
    if target != "xml-stylesheet" {
        return None;
    }
    let attrs = ferrite_xml::parse_pseudo_attributes(data)?;
    let get = |name: &str| {
        attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    if let Some(t) = get("type") {
        let essence = t.split(';').next().unwrap_or("").trim();
        if !essence.eq_ignore_ascii_case("text/css") {
            return None;
        }
    }
    let href = get("href").filter(|h| !h.trim().is_empty())?.to_string();
    let alternate = get("alternate") == Some("yes");
    let title = get("title").unwrap_or("").to_string();
    if alternate && title.is_empty() {
        return None;
    }
    Some(XmlStylesheet {
        href,
        media: get("media").map(str::to_string),
        title,
        alternate,
    })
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
            ("application/xhtml+xml", Xml),
            ("application/xml", Xml),
            ("text/xml", Xml),
            ("application/rss+xml", Xml),
            ("image/svg+xml", Svg),
            ("text/plain", Text),
            ("text/css", Text),
            ("text/javascript", Text),
            ("application/javascript", Text),
            ("application/json", Text),
            ("application/ld+json", Text),
            ("text/x-rust", Text),
            ("image/png", Image),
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
        assert_eq!(
            classify(None, b"\n<?xml version='1.0'?><r/>", false),
            ContentKind::Xml
        );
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

    const XHTML: &str = "http://www.w3.org/1999/xhtml";

    #[test]
    fn xml_documents_parse_with_the_xml_parser() {
        let url = Url::parse("https://a.test/x.xht").unwrap();
        let src = format!("<html xmlns='{XHTML}'><body><div/><P>x</P></body></html>");
        let loaded = xml_document(src.as_bytes(), None, &url);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.doc.kind, ferrite_dom::DocumentKind::Xml);
        let body = loaded.doc.body().unwrap();
        let kids: Vec<String> = loaded
            .doc
            .element_children(body)
            .map(|n| loaded.doc.element(n).unwrap().name.local.to_string())
            .collect();
        // `<div/>` is empty and `P` keeps its case.
        assert_eq!(kids, ["div", "P"]);
        assert!(loaded.title.is_none());
    }

    #[test]
    fn well_formedness_errors_keep_the_partial_document_with_a_banner() {
        let url = Url::parse("https://a.test/x.xht").unwrap();
        let src = format!("<html xmlns='{XHTML}'><body><p>one</p><p>two</body></html>");
        let loaded = xml_document(src.as_bytes(), None, &url);
        let e = loaded.error.unwrap();
        assert!(e.message.contains("mismatched"), "{e}");
        let doc = &loaded.doc;
        let body = doc.body().unwrap();
        let first = doc.first_child(body).unwrap();
        assert_eq!(
            doc.element(first).unwrap().name.local.as_str(),
            "parsererror"
        );
        let banner = doc.text_content(first);
        assert!(banner.contains("error on line 1 at column"), "{banner}");
        assert!(doc.text_content(body).contains("onetwo"));
        // No document element at all: the banner becomes one.
        let loaded = xml_document(b"<!-- only a comment -->", None, &url);
        assert!(loaded.error.is_some());
        assert!(loaded.doc.body().is_some());
    }

    #[test]
    fn unstyled_xml_shows_its_source() {
        let url = Url::parse("https://a.test/feed.xml").unwrap();
        let loaded = xml_document(b"<feed><entry>a &amp; b</entry></feed>", None, &url);
        let doc = &loaded.doc;
        assert_eq!(doc.kind, ferrite_dom::DocumentKind::Html);
        assert!(doc_text(doc).contains("<feed><entry>a &amp; b</entry></feed>"));
        assert_eq!(loaded.title.as_deref(), Some("feed.xml"));
        // A style sheet PI or a known vocabulary keeps the CSS rendering.
        let styled = xml_document(b"<?xml-stylesheet href='a.css'?><feed/>", None, &url);
        assert_eq!(styled.doc.kind, ferrite_dom::DocumentKind::Xml);
    }

    #[test]
    fn svg_documents_show_a_notice() {
        let url = Url::parse("https://a.test/i.svg").unwrap();
        let loaded = svg_document(
            b"<svg xmlns='http://www.w3.org/2000/svg'><rect/></svg>",
            None,
            &url,
        );
        assert!(loaded.error.is_none());
        assert!(doc_text(&loaded.doc).contains("cannot render SVG"));
    }

    #[test]
    fn xml_stylesheet_processing_instructions() {
        let url = Url::parse("https://a.test/x.xml").unwrap();
        let src = "<?xml-stylesheet href='a.css' media='print' title='T'?>\
                   <?xml-stylesheet type='text/xsl' href='b.xsl'?>\
                   <?xml-stylesheet alternate='yes' href='c.css'?>\
                   <?xml-stylesheet href=d.css?>\
                   <?xml-stylesheet alternate='yes' title='A' href='e.css'?><r/>";
        let doc = xml_document(src.as_bytes(), None, &url).doc;
        let sheets: Vec<Option<XmlStylesheet>> = doc
            .children(doc.root())
            .filter(|&n| !doc.is_element(n))
            .map(|n| xml_stylesheet(&doc, n))
            .collect();
        assert_eq!(
            sheets,
            vec![
                Some(XmlStylesheet {
                    href: "a.css".into(),
                    media: Some("print".into()),
                    title: "T".into(),
                    alternate: false,
                }),
                None,
                None,
                None,
                Some(XmlStylesheet {
                    href: "e.css".into(),
                    media: None,
                    title: "A".into(),
                    alternate: true,
                }),
            ]
        );
        // Only XML documents have them.
        let html = parse_document("<?xml-stylesheet href='a.css'?>", &parse_options());
        assert!(
            html.children(html.root())
                .all(|n| xml_stylesheet(&html, n).is_none())
        );
    }

    /// End to end: an XHTML document through `HeadlessPage::load_bytes`:
    /// XML case rules in selectors, `<div/>` empty, `xml-stylesheet`
    /// applied.
    #[test]
    fn xhtml_renders_through_the_xml_path() {
        use std::sync::Arc;
        let lime = ferrite_gfx::Color::from_rgba8(0, 255, 0, 255);
        let red = ferrite_gfx::Color::from_rgba8(255, 0, 0, 255);
        let rects = |list: &ferrite_paint::DisplayList, c: ferrite_gfx::Color| {
            list.items
                .iter()
                .filter(
                    |i| matches!(i, ferrite_paint::DisplayItem::Rect { color, .. } if *color == c),
                )
                .count()
        };
        let src = format!(
            "<?xml-stylesheet href='data:text/css,%23s%7Bbackground:lime%7D'?>\
             <html xmlns='{XHTML}'><head><style>\
             div {{ height: 10px; background: lime }} DIV {{ background: red }}\
             [ID=x] {{ background: red }}\
             </style></head><body><div id='x'/><p id='s'>s</p></body></html>"
        );
        let mut page = crate::HeadlessPage::new(
            Arc::new(ferrite_gfx::test_font::AhemFont),
            None,
            ferrite_gfx::Size::new(800.0, 600.0),
        );
        page.load_bytes(
            src.as_bytes(),
            "application/xhtml+xml",
            "https://a.test/t.xht",
        );
        assert_eq!(page.document().kind, ferrite_dom::DocumentKind::Xml);
        let list = page.render();
        assert_eq!(rects(&list, red), 0);
        // The div and the paragraph styled by the PI's sheet.
        assert_eq!(rects(&list, lime), 2);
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
