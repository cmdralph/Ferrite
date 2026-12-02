//! Document source preprocessing: XHTML as HTML, and the root-relative URL
//! mapping (see [`crate::paths`]).
//!
//! Ferrite has no XML parser yet, so XHTML reftests (`.xht`, `.xhtml`;
//! most of `css/CSS2`) are parsed with the HTML parser. Parsed naively,
//! XHTML differs from its XML parse in ways that change renderings, so the
//! harness first converts the source to the HTML serialization of the same
//! tree:
//!
//! - **Decoding** (XML 1.0 §4.3.3 and Appendix F): a BOM, else the XML
//!   declaration's `encoding`, else UTF-8.
//! - **No quirks mode**: an XML document is never in quirks mode (HTML
//!   "Document › quirks mode" is only set by the HTML parser), but the HTML
//!   parser puts documents without a DOCTYPE in quirks mode and the XHTML 1.0
//!   Transitional/Frameset DOCTYPEs in limited-quirks mode. Any DOCTYPE
//!   (including an internal subset) is replaced by `<!DOCTYPE html>`, and
//!   one is inserted when missing.
//! - **Self-closing tags** (XML 1.0 §3.1 empty-element tags): `<div/>` is an
//!   empty element in XML but an unclosed start tag in HTML; non-void
//!   elements become `<div></div>` (`<script/>`, `<textarea/>` and
//!   `<iframe/>` would otherwise swallow the rest of the document).
//! - **CDATA sections** (XML 1.0 §2.7): their content is character data.
//!   In `<style>`/`<script>` the markers are removed; elsewhere the content
//!   is escaped. (Left alone, `<style><![CDATA[ … ]]></style>` hides every
//!   rule inside a CSS simple block.)
//! - **`<style>` / `<script>` content** is parsed markup in XML: character
//!   references are decoded and comments are removed (`<style><!-- … -->`
//!   is an empty style sheet in XHTML).
//! - **`<?xml-stylesheet?>`** processing instructions (Associating Style
//!   Sheets with XML documents 1.0) become `<link rel=stylesheet>`; other
//!   processing instructions and the XML declaration are dropped (HTML would
//!   turn them into comments, which render nothing either).
//!
//! Not converted (recorded as an XHTML-as-HTML limitation): element names
//! are case-folded by the HTML parser; `tbody` is implied for `tr` in HTML
//! but not in XML; prefixed elements (`svg:rect`) stay in the HTML
//! namespace; attribute-value normalization; undefined entities.
//!
//! Root-relative URL mapping (both XHTML and HTML documents): the values of
//! `href`, `src`, `data`, `poster` and `xlink:href` attributes, and
//! `url(…)` / `@import "…"` references in `<style>` elements and `style`
//! attributes, that start with a single `/` are rewritten to `file:` URLs
//! under the WPT root ([`Locations::map_root_relative`]).
//!
//! The scanner is linear in the input and never panics on malformed
//! markup: unterminated constructs are copied through unchanged.

use encoding_rs::{Encoding, UTF_8};
use url::Url;

use crate::paths::Locations;

/// Elements whose start tag is never closed (HTML §13.1.2 "void elements",
/// plus the legacy ones the parser treats the same way).
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// HTML raw text / RCDATA elements (HTML §13.1.2.1) whose content the
/// scanner must not interpret as markup.
const HTML_RAW_ELEMENTS: &[&str] = &[
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
];

/// Attributes whose values are URLs.
const URL_ATTRIBUTES: &[&str] = &["href", "src", "data", "poster", "xlink:href"];

/// What kind of source a document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Html,
    Xhtml,
}

/// The result of [`preprocess`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preprocessed {
    pub html: String,
    /// Number of root-relative references rewritten.
    pub mapped_urls: usize,
    /// Number of XHTML constructs converted (self-closing tags, CDATA
    /// sections, DOCTYPE, processing instructions).
    pub xhtml_conversions: usize,
}

/// Decode an XHTML document's bytes: BOM, then the XML declaration's
/// encoding, then UTF-8 (XML 1.0 §4.3.3).
pub fn decode_xml(bytes: &[u8]) -> String {
    let encoding = ferrite_html::encoding::bom_sniff(bytes)
        .or_else(|| ferrite_html::encoding::xml_encoding(bytes))
        .unwrap_or(UTF_8);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

/// Decode an HTML document's bytes with the HTML encoding sniffing
/// algorithm (HTML §13.2.3.2, without a transport charset).
pub fn decode_html(bytes: &[u8]) -> (String, &'static Encoding) {
    let (encoding, _) = ferrite_html::encoding::sniff(bytes, None);
    let (text, used, _) = encoding.decode(bytes);
    (text.into_owned(), used)
}

/// Whether an HTML source has root-relative references the engine could
/// not resolve from a `file:` URL, other than `/fonts/…` (see
/// [`crate::paths`]). Cheap: a scan with the same tokenizer as
/// [`preprocess`], without building output.
pub fn needs_root_mapping(source: &str, locations: &Locations) -> bool {
    let mut probe = Scanner::new(source, SourceKind::Html, Some(locations), true);
    probe.run();
    probe.mapped_non_font > 0
}

/// Convert `source` for loading with `HeadlessPage::load_html`: XHTML
/// conversion for [`SourceKind::Xhtml`], root-relative URL mapping for
/// both kinds (when `locations` is given).
pub fn preprocess(source: &str, kind: SourceKind, locations: Option<&Locations>) -> Preprocessed {
    let mut s = Scanner::new(source, kind, locations, false);
    s.run();
    Preprocessed {
        html: s.out,
        mapped_urls: s.mapped,
        xhtml_conversions: s.conversions,
    }
}

struct Scanner<'a> {
    src: &'a str,
    pos: usize,
    kind: SourceKind,
    locations: Option<&'a Locations>,
    out: String,
    /// Only count, do not build output.
    dry: bool,
    mapped: usize,
    mapped_non_font: usize,
    conversions: usize,
    saw_doctype: bool,
    /// `<link>`s converted from `<?xml-stylesheet?>`; emitted after the
    /// DOCTYPE (anything before it would put the HTML parser in quirks
    /// mode).
    pending_links: String,
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.as_bytes()
            .get(..prefix.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let n = needle.len();
    if n == 0 || hay.len() < n {
        return None;
    }
    let nb = needle.as_bytes();
    let first = nb[0].to_ascii_lowercase();
    let hb = hay.as_bytes();
    let mut i = 0;
    while i + n <= hb.len() {
        if hb[i].to_ascii_lowercase() == first && hb[i..i + n].eq_ignore_ascii_case(nb) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Escape character data for HTML text content.
fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// Decode XML character references and the predefined entities (XML 1.0
/// §4.1, §4.6); anything else is kept verbatim.
fn decode_xml_references(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // References are short: look for `;` in the next 12 bytes only
        // (keeps the scan linear on `&&&&…`).
        let Some(end) = rest.bytes().take(13).position(|b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let decoded = match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let num = if let Some(hex) = name.strip_prefix("#x").or(name.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = name.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    None
                };
                num.and_then(char::from_u32)
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A parsed attribute of a start tag: name and raw value (without quotes).
struct Attr<'a> {
    name: &'a str,
    value: Option<&'a str>,
    quote: Option<char>,
}

/// Parse the inside of a start tag after the name: attributes and whether
/// it ends with `/`. `inner` excludes the final `>`.
fn parse_attrs(inner: &str) -> (Vec<Attr<'_>>, bool) {
    let b = inner.as_bytes();
    let mut i = 0;
    let mut attrs = Vec::new();
    let mut self_closing = false;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'/' {
            i += 1;
            let rest_blank = inner[i..].bytes().all(|c| c.is_ascii_whitespace());
            if rest_blank {
                self_closing = true;
                break;
            }
            continue;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if i == start {
            // A stray `=`: skip it.
            i += 1;
            continue;
        }
        let name = &inner[start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vstart = i + 1;
                let vend = inner[vstart..]
                    .bytes()
                    .position(|c| c == q)
                    .map_or(b.len(), |p| vstart + p);
                attrs.push(Attr {
                    name,
                    value: Some(&inner[vstart..vend]),
                    quote: Some(q as char),
                });
                i = (vend + 1).min(b.len());
            } else {
                let vstart = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                attrs.push(Attr {
                    name,
                    value: Some(&inner[vstart..i]),
                    quote: None,
                });
            }
        } else {
            attrs.push(Attr {
                name,
                value: None,
                quote: None,
            });
        }
    }
    (attrs, self_closing)
}

/// Find the `>` that ends a tag starting at `from`, skipping quoted
/// attribute values.
fn tag_end(s: &str, from: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => {
                // Quotes only delimit values right after `=` (possibly
                // with spaces); elsewhere they are ordinary characters.
                let prev = s[..i].trim_end_matches(|ch: char| ch.is_ascii_whitespace());
                if prev.ends_with('=') {
                    quote = Some(c);
                }
            }
            None if c == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str, kind: SourceKind, locations: Option<&'a Locations>, dry: bool) -> Self {
        Self {
            src,
            pos: 0,
            kind,
            locations,
            out: if dry {
                String::new()
            } else {
                String::with_capacity(src.len() + 64)
            },
            dry,
            mapped: 0,
            mapped_non_font: 0,
            conversions: 0,
            saw_doctype: false,
            pending_links: String::new(),
        }
    }

    fn emit(&mut self, s: &str) {
        if !self.dry {
            self.out.push_str(s);
        }
    }

    fn xhtml(&self) -> bool {
        self.kind == SourceKind::Xhtml
    }

    /// Map a URL value if root-relative.
    fn map_url(&mut self, value: &str) -> Option<String> {
        let locations = self.locations?;
        let url: Url = locations.map_root_relative(value)?;
        self.mapped += 1;
        let trimmed = value.trim_start();
        if !trimmed.starts_with("/fonts/") {
            self.mapped_non_font += 1;
        }
        Some(url.to_string())
    }

    /// Rewrite `url(/…)` and `@import "/…"` references in CSS text.
    fn map_css(&mut self, css: &str) -> String {
        if self.locations.is_none() || !css.contains('/') {
            return css.to_string();
        }
        // One forward scan: linear in the style sheet.
        let mut out = String::with_capacity(css.len());
        let b = css.as_bytes();
        let mut copied = 0usize;
        let mut i = 0usize;
        while i < b.len() {
            let skip = if matches!(b[i], b'u' | b'U') && starts_with_ci(&css[i..], "url(") {
                4
            } else if b[i] == b'@' && starts_with_ci(&css[i..], "@import") {
                7
            } else {
                i += 1;
                continue;
            };
            // Whitespace and an optional quote, then the URL.
            let mut j = i + skip;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let quote = b.get(j).copied().filter(|c| *c == b'"' || *c == b'\'');
            if quote.is_some() {
                j += 1;
            } else if skip == 7 {
                // `@import url(…)`: the `url(` is handled next.
                i = j;
                continue;
            }
            let end = css[j..]
                .find(|c: char| match quote {
                    Some(q) => c == char::from(q),
                    None => c == ')' || c.is_ascii_whitespace(),
                })
                .map_or(b.len(), |e| j + e);
            if let Some(mapped) = self.map_url(&css[j..end]) {
                out.push_str(&css[copied..j]);
                out.push_str(&mapped);
                copied = end;
            }
            i = end.max(i + 1);
        }
        out.push_str(&css[copied..]);
        out
    }

    fn run(&mut self) {
        while self.pos < self.src.len() {
            let rest = &self.src[self.pos..];
            let Some(lt) = rest.find('<') else {
                self.emit(rest);
                self.pos = self.src.len();
                break;
            };
            self.emit(&rest[..lt]);
            self.pos += lt;
            self.markup();
        }
        if self.xhtml() {
            if !self.saw_doctype {
                self.conversions += 1;
            }
            if !self.dry {
                let head = format!("<!DOCTYPE html>{}", self.pending_links);
                self.out.insert_str(0, &head);
            }
        }
    }

    /// Handle the markup construct at `self.pos` (which is at a `<`).
    fn markup(&mut self) {
        let rest = &self.src[self.pos..];
        if let Some(body) = rest.strip_prefix("<!--") {
            let end = body.find("-->").map_or(rest.len(), |e| e + 7);
            self.emit(&rest[..end]);
            self.pos += end;
        } else if rest.starts_with("<![CDATA[") && self.xhtml() {
            let (content, end) = match rest[9..].find("]]>") {
                Some(e) => (&rest[9..9 + e], 9 + e + 3),
                None => (&rest[9..], rest.len()),
            };
            if !self.dry {
                escape_text(content, &mut self.out);
            }
            self.conversions += 1;
            self.pos += end;
        } else if rest.starts_with("<?") && self.xhtml() {
            let end = rest.find("?>").map_or(rest.len(), |e| e + 2);
            let pi = &rest[..end];
            self.processing_instruction(pi);
            self.pos += end;
        } else if starts_with_ci(rest, "<!doctype") {
            let end = doctype_end(rest);
            if self.xhtml() {
                // Re-emitted as `<!DOCTYPE html>` at the start (see `run`).
                self.conversions += 1;
            } else {
                self.emit(&rest[..end]);
            }
            self.saw_doctype = true;
            self.pos += end;
        } else if rest.starts_with("</") {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            self.emit(&rest[..end]);
            self.pos += end;
        } else if rest
            .as_bytes()
            .get(1)
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            self.start_tag();
        } else {
            self.emit("<");
            self.pos += 1;
        }
    }

    fn processing_instruction(&mut self, pi: &str) {
        self.conversions += 1;
        let Some(body) = pi.strip_prefix("<?xml-stylesheet") else {
            // The XML declaration and other processing instructions.
            return;
        };
        let body = body.strip_suffix("?>").unwrap_or(body);
        let (attrs, _) = parse_attrs(body);
        let get = |n: &str| {
            attrs
                .iter()
                .find(|a| a.name == n)
                .and_then(|a| a.value)
                .map(decode_xml_references)
        };
        let Some(href) = get("href") else { return };
        if get("type").is_some_and(|t| !t.trim().eq_ignore_ascii_case("text/css")) {
            return;
        }
        let href = self.map_url(&href).unwrap_or(href);
        let rel = if get("alternate").is_some_and(|a| a.trim() == "yes") {
            "alternate stylesheet"
        } else {
            "stylesheet"
        };
        let mut tag = format!("<link rel=\"{rel}\" href=\"{}\"", attr_escape(&href));
        for extra in ["media", "title"] {
            if let Some(v) = get(extra) {
                tag.push_str(&format!(" {extra}=\"{}\"", attr_escape(&v)));
            }
        }
        tag.push('>');
        self.pending_links.push_str(&tag);
    }

    fn start_tag(&mut self) {
        let rest = &self.src[self.pos..];
        let Some(end) = tag_end(rest, 1) else {
            self.emit(rest);
            self.pos = self.src.len();
            return;
        };
        let tag = &rest[..=end];
        let inner = &rest[1..end];
        let name_len = inner
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(inner.len());
        let name = &inner[..name_len];
        let lname = name.to_ascii_lowercase();
        let (attrs, self_closing) = parse_attrs(&inner[name_len..]);
        let is_void = VOID_ELEMENTS.contains(&lname.as_str());
        let expand = self.xhtml() && self_closing && !is_void;

        // Rebuild the tag only when something changes.
        let mut changed = expand;
        let mut rebuilt: Vec<(String, Option<String>, Option<char>)> = Vec::new();
        for a in &attrs {
            let lower = a.name.to_ascii_lowercase();
            let mut value = a.value.map(str::to_string);
            if let Some(v) = a.value {
                if URL_ATTRIBUTES.contains(&lower.as_str()) {
                    let decoded = if self.xhtml() {
                        decode_xml_references(v)
                    } else {
                        v.to_string()
                    };
                    if let Some(mapped) = self.map_url(&decoded) {
                        value = Some(mapped);
                        changed = true;
                    }
                } else if lower == "style" {
                    let mapped = self.map_css(v);
                    if mapped != v {
                        value = Some(mapped);
                        changed = true;
                    }
                }
            }
            rebuilt.push((a.name.to_string(), value, a.quote));
        }
        if changed && !self.dry {
            let mut t = String::with_capacity(tag.len() + 32);
            t.push('<');
            t.push_str(name);
            for (n, v, q) in &rebuilt {
                t.push(' ');
                t.push_str(n);
                if let Some(v) = v {
                    match q {
                        Some('\'') => {
                            t.push_str("='");
                            t.push_str(v);
                            t.push('\'');
                        }
                        _ => {
                            t.push_str("=\"");
                            t.push_str(&v.replace('"', "&quot;"));
                            t.push('"');
                        }
                    }
                }
            }
            if self_closing && !expand {
                t.push_str(" /");
            }
            t.push('>');
            if expand {
                t.push_str("</");
                t.push_str(name);
                t.push('>');
            }
            self.out.push_str(&t);
        } else {
            self.emit(tag);
        }
        if expand {
            self.conversions += 1;
        }
        self.pos += end + 1;
        if expand || (self_closing && self.xhtml()) {
            return;
        }
        if HTML_RAW_ELEMENTS.contains(&lname.as_str()) {
            self.raw_content(&lname);
        }
    }

    /// Content of a raw text / RCDATA element, up to its end tag.
    fn raw_content(&mut self, lname: &str) {
        let rest = &self.src[self.pos..];
        let close = format!("</{lname}");
        let end = if self.xhtml() {
            rest.find(&close)
        } else {
            find_ci(rest, &close)
        }
        .unwrap_or(rest.len());
        let content = &rest[..end];
        let is_css = lname == "style";
        let xml_text = self.xhtml() && (is_css || lname == "script");
        let text = if xml_text {
            // XML: CDATA sections are character data, comments are
            // removed, references are decoded.
            let mut text = String::with_capacity(content.len());
            let mut r = content;
            // One forward scan from `<` to `<` (linear).
            let mut search = 0usize;
            while let Some(lt) = r[search..].find('<').map(|p| search + p) {
                let (marker, close) = if r[lt..].starts_with("<![CDATA[") {
                    ("<![CDATA[", "]]>")
                } else if r[lt..].starts_with("<!--") {
                    ("<!--", "-->")
                } else {
                    search = lt + 1;
                    continue;
                };
                text.push_str(&decode_xml_references(&r[..lt]));
                let body = &r[lt + marker.len()..];
                let e = body.find(close).unwrap_or(body.len());
                if marker == "<![CDATA[" {
                    text.push_str(&body[..e]);
                }
                r = body.get(e + close.len()..).unwrap_or("");
                search = 0;
                self.conversions += 1;
            }
            text.push_str(&decode_xml_references(r));
            text
        } else {
            content.to_string()
        };
        let text = if is_css { self.map_css(&text) } else { text };
        self.emit(&text);
        self.pos += end;
    }
}

/// The end of a DOCTYPE starting at `s[0]`, honouring an internal subset
/// (`<!DOCTYPE html [ … ]>`).
fn doctype_end(s: &str) -> usize {
    let b = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    for (i, &c) in b.iter().enumerate().skip(2) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'>' if depth == 0 => return i + 1,
                _ => {}
            },
        }
    }
    s.len()
}

fn attr_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xhtml(s: &str) -> String {
        preprocess(s, SourceKind::Xhtml, None).html
    }

    #[test]
    fn xhtml_doctypes_become_no_quirks() {
        let src = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n<html><body/></html>";
        let out = xhtml(src);
        assert!(out.starts_with("<!DOCTYPE html>\n\n<html>"), "{out}");
        assert!(!out.contains("<?xml"));
        assert!(xhtml("<html><p>x</p></html>").starts_with("<!DOCTYPE html><html>"));
        let subset = xhtml("<!DOCTYPE html [<!ENTITY x \"]>\">]><html/>");
        assert_eq!(subset, "<!DOCTYPE html><html></html>");
    }

    #[test]
    fn self_closing_non_void_elements_are_closed() {
        let out =
            xhtml("<!DOCTYPE html><div id=\"a\"/><br/><span class='x' /><img src=\"a.png\"/>");
        assert_eq!(
            out,
            "<!DOCTYPE html><div id=\"a\"></div><br/><span class='x'></span><img src=\"a.png\"/>"
        );
        // Raw text elements must not swallow the document.
        let out = xhtml("<!DOCTYPE html><script src=\"a.js\"/><p>after</p>");
        assert_eq!(
            out,
            "<!DOCTYPE html><script src=\"a.js\"></script><p>after</p>"
        );
        // A `/` inside a quoted value is not a self-closing marker.
        let out = xhtml("<!DOCTYPE html><a href=\"x/\">t</a>");
        assert_eq!(out, "<!DOCTYPE html><a href=\"x/\">t</a>");
        // A `>` inside a quoted value does not end the tag.
        let out = xhtml("<!DOCTYPE html><div title=\">\"/>");
        assert_eq!(out, "<!DOCTYPE html><div title=\">\"></div>");
        // Unquoted values are taken whole (`x/` is not self-closing).
        let out = xhtml("<!DOCTYPE html><a href=x/>t</a>");
        assert_eq!(out, "<!DOCTYPE html><a href=x/>t</a>");
    }

    #[test]
    fn cdata_and_comments_in_style_follow_xml() {
        let out = xhtml(
            "<!DOCTYPE html><style type=\"text/css\"><![CDATA[ p > b { color: green } ]]></style>",
        );
        assert_eq!(
            out,
            "<!DOCTYPE html><style type=\"text/css\"> p > b { color: green } </style>"
        );
        let out = xhtml("<!DOCTYPE html><style><!-- p { color: red } -->div &gt; p {}</style>");
        assert_eq!(out, "<!DOCTYPE html><style>div > p {}</style>");
        let out = xhtml("<!DOCTYPE html><p><![CDATA[<b>&]]></p>");
        assert_eq!(out, "<!DOCTYPE html><p>&lt;b&gt;&amp;</p>");
    }

    #[test]
    fn xml_stylesheet_pis_become_links() {
        let out = xhtml(
            "<?xml-stylesheet href=\"a.css\" type=\"text/css\"?><?xml-stylesheet href=\"b.xsl\" type=\"text/xsl\"?><!DOCTYPE html><html/>",
        );
        assert_eq!(
            out,
            "<!DOCTYPE html><link rel=\"stylesheet\" href=\"a.css\"><html></html>"
        );
    }

    #[test]
    fn html_sources_are_left_alone_without_locations() {
        let src = "<!doctype html><div/><style><![CDATA[x]]></style><p>a</p>";
        let p = preprocess(src, SourceKind::Html, None);
        assert_eq!(p.html, src);
        assert_eq!(p.mapped_urls, 0);
        assert_eq!(p.xhtml_conversions, 0);
    }

    #[test]
    fn root_relative_urls_are_mapped() {
        let l = Locations::from_env().unwrap();
        let root = l.wpt_root_url().to_string();
        let src = "<!doctype html><link rel=stylesheet href=/css/support/grid.css><img src='/images/a.png'><div style=\"background: url(/css/support/b.png)\"></div><style>@import \"/css/support/c.css\"; p { background: url('/x.png') } q { background: url(rel.png) }</style><a href=\"//host/x\">";
        let p = preprocess(src, SourceKind::Html, Some(&l));
        assert_eq!(p.mapped_urls, 5);
        assert!(
            p.html
                .contains(&format!("href=\"{root}css/support/grid.css\""))
        );
        assert!(p.html.contains(&format!("src='{root}images/a.png'")));
        assert!(p.html.contains(&format!("url({root}css/support/b.png)")));
        assert!(
            p.html
                .contains(&format!("@import \"{root}css/support/c.css\""))
        );
        assert!(p.html.contains(&format!("url('{root}x.png')")));
        assert!(p.html.contains("url(rel.png)"));
        assert!(p.html.contains("href=\"//host/x\""));
        assert!(needs_root_mapping(src, &l));
        assert!(!needs_root_mapping("<link href=\"/fonts/ahem.css\">", &l));
        assert!(!needs_root_mapping("<p>/css/support/x</p>", &l));
    }

    #[test]
    fn hostile_markup_never_panics() {
        let inputs = [
            "<",
            "<a",
            "<a href=\"",
            "<!--",
            "<![CDATA[",
            "<?",
            "<!DOCTYPE [[[",
            "</",
            "<style>",
            "<style><![CDATA[",
            "<style><!--",
            "&#xFFFFFFFF;",
            "<a =x>",
            "<a b='c",
            "<é/>",
            "<div/ x>",
            "<a href=/",
            "<style>url(",
            "<style>@import",
            "<a style='url(/'>",
        ];
        let l = Locations::from_env().unwrap();
        for s in inputs {
            for kind in [SourceKind::Html, SourceKind::Xhtml] {
                let _ = preprocess(s, kind, Some(&l));
                let _ = preprocess(&s.repeat(1000), kind, Some(&l));
            }
        }
        assert_eq!(
            decode_xml_references("&#x41;&lt;&bogus;&#99999999;&"),
            "A<&bogus;&#99999999;&"
        );
    }

    /// Multi-megabyte pathological sources stay linear: a quadratic scan
    /// would take minutes at this size.
    #[test]
    fn hostile_markup_is_linear() {
        let l = Locations::from_env().unwrap();
        let n = 100_000;
        let cases = [
            format!("<style>{}", "url(/a) ".repeat(n)),
            format!("<style>{}", "url(\"".repeat(n)),
            format!("<style>{}", "@import ".repeat(n)),
            format!("<style>{}", "<!-- x -->".repeat(n)),
            format!("<style>{}", "<![CDATA[".repeat(n)),
            format!("<style>{}", "&".repeat(n * 4)),
            format!("<a {}>", "/ ".repeat(n)),
            format!("<a {}>", "x=' ".repeat(n)),
            "<div/>".repeat(n),
            "<a href=/x>".repeat(n),
            "<!DOCTYPE [".repeat(n),
            "<![CDATA[".repeat(n),
            "<!--".repeat(n),
            "<?xml-stylesheet href='/a.css'?>".repeat(n / 4),
        ];
        let start = std::time::Instant::now();
        for s in &cases {
            for kind in [SourceKind::Html, SourceKind::Xhtml] {
                let p = preprocess(s, kind, Some(&l));
                assert!(p.html.len() <= s.len() * 64 + 1024);
            }
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn decoding_follows_xml_and_html_rules() {
        assert_eq!(
            decode_xml("<?xml version=\"1.0\"?><p>é</p>".as_bytes()),
            "<?xml version=\"1.0\"?><p>é</p>"
        );
        let latin1 = b"<?xml version=\"1.0\" encoding=\"iso-8859-1\"?><p>\xe9</p>";
        assert!(decode_xml(latin1).contains('é'));
        let (text, enc) = decode_html(b"<meta charset=\"windows-1252\"><p>\xe9</p>");
        assert!(text.contains('é'));
        assert_eq!(enc.name(), "windows-1252");
    }
}
