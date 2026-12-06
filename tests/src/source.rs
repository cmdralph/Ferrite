//! Document source preprocessing: the root-relative URL mapping (see
//! [`crate::paths`]) for HTML and XML documents.
//!
//! XML documents (XHTML `.xht`/`.xhtml`, `.xml`, `.svg`; most of
//! `css/CSS2`) go through the engine's XML parser (`ferrite-xml`), as a
//! browser would load them: by URL when they need no mapping, else as
//! bytes with their XML content type
//! (`ferrite_engine::HeadlessPage::load_bytes`). Only the URL mapping below
//! touches their source; nothing is converted.
//!
//! Root-relative URL mapping (both kinds): the values of `href`, `src`,
//! `data`, `poster` and `xlink:href` attributes, the `href` pseudo-attribute
//! of `<?xml-stylesheet?>` (XML), and `url(…)` / `@import "…"` references
//! in `<style>` elements and `style` attributes, that start with a single
//! `/` are rewritten to `file:` URLs under the WPT root
//! ([`Locations::map_root_relative`]). In XML sources the rewritten
//! attribute values are escaped for XML, and only `style` elements have
//! text content that is scanned as CSS (XML has no raw text elements; a
//! CDATA section or comment inside `<style>` is scanned as part of the
//! style sheet text, which only affects `url(…)` and `@import` values).
//!
//! The scanner is linear in the input and never panics on malformed
//! markup: unterminated constructs are copied through unchanged.

use encoding_rs::{Encoding, UTF_8};
use url::Url;

use crate::paths::Locations;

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
    /// An XML document (XHTML, generic XML, SVG).
    Xhtml,
}

/// The result of [`preprocess`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preprocessed {
    /// The rewritten source (HTML or XML, as given).
    pub html: String,
    /// Number of root-relative references rewritten.
    pub mapped_urls: usize,
}

/// Decode an XML document's bytes: BOM, then the XML declaration's
/// encoding, then UTF-8 (XML 1.0 §4.3.3). Used before URL mapping; the
/// mapped text is handed to the engine as UTF-8.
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

/// The `Content-Type` an XML document is served with, by extension (as
/// `file:` URLs are).
pub fn xml_content_type(id: &str) -> &'static str {
    let lower = id.to_ascii_lowercase();
    if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".xml") {
        "application/xml"
    } else {
        "application/xhtml+xml"
    }
}

/// Whether a source has root-relative references the engine could not
/// resolve from a `file:` URL, other than `/fonts/…` (see
/// [`crate::paths`]). Cheap: a scan with the same tokenizer as
/// [`preprocess`], without building output.
pub fn needs_root_mapping(source: &str, kind: SourceKind, locations: &Locations) -> bool {
    let mut probe = Scanner::new(source, kind, Some(locations), true);
    probe.run();
    probe.mapped_non_font > 0
}

/// Map root-relative URLs in `source` (when `locations` is given).
pub fn preprocess(source: &str, kind: SourceKind, locations: Option<&Locations>) -> Preprocessed {
    let mut s = Scanner::new(source, kind, locations, false);
    s.run();
    Preprocessed {
        html: s.out,
        mapped_urls: s.mapped,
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
                let num = if let Some(hex) = name.strip_prefix("#x") {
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

/// Escape a value for an XML attribute delimited by `quote`.
fn xml_attr_escape(s: &str, quote: char) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' if quote == '"' => out.push_str("&quot;"),
            '\'' if quote == '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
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
        }
    }

    fn emit(&mut self, s: &str) {
        if !self.dry {
            self.out.push_str(s);
        }
    }

    fn xml(&self) -> bool {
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
    }

    /// Copy the construct at `self.pos` through `close` (or to the end).
    fn copy_through(&mut self, open_len: usize, close: &str) {
        let rest = &self.src[self.pos..];
        let end = rest[open_len.min(rest.len())..]
            .find(close)
            .map_or(rest.len(), |e| open_len + e + close.len());
        self.emit(&rest[..end]);
        self.pos += end;
    }

    /// Handle the markup construct at `self.pos` (which is at a `<`).
    fn markup(&mut self) {
        let rest = &self.src[self.pos..];
        if rest.starts_with("<!--") {
            self.copy_through(4, "-->");
        } else if rest.starts_with("<![CDATA[") && self.xml() {
            self.copy_through(9, "]]>");
        } else if rest.starts_with("<?") && self.xml() {
            let end = rest.find("?>").map_or(rest.len(), |e| e + 2);
            let pi = &rest[..end];
            self.processing_instruction(pi);
            self.pos += end;
        } else if starts_with_ci(rest, "<!doctype") {
            let end = doctype_end(rest);
            self.emit(&rest[..end]);
            self.pos += end;
        } else if rest.starts_with("</") {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            self.emit(&rest[..end]);
            self.pos += end;
        } else if rest[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || (self.xml() && (c == '_' || !c.is_ascii())))
        {
            self.start_tag();
        } else {
            self.emit("<");
            self.pos += 1;
        }
    }

    /// `<?xml-stylesheet href="/…"?>` gets its `href` mapped; every other
    /// processing instruction is copied.
    fn processing_instruction(&mut self, pi: &str) {
        let body = pi
            .strip_prefix("<?xml-stylesheet")
            .filter(|b| b.starts_with(|c: char| c.is_ascii_whitespace()));
        let Some(body) = body else {
            self.emit(pi);
            return;
        };
        let body = body.strip_suffix("?>").unwrap_or(body);
        let (attrs, _) = parse_attrs(body);
        let mut changed = false;
        let mut rebuilt = String::from("<?xml-stylesheet");
        for a in &attrs {
            let mut value = a.value.map(decode_xml_references).unwrap_or_default();
            if a.name == "href"
                && let Some(mapped) = self.map_url(&value)
            {
                value = mapped;
                changed = true;
            }
            rebuilt.push(' ');
            rebuilt.push_str(a.name);
            rebuilt.push_str("=\"");
            rebuilt.push_str(&xml_attr_escape(&value, '"'));
            rebuilt.push('"');
        }
        rebuilt.push_str("?>");
        if changed {
            self.emit(&rebuilt);
        } else {
            self.emit(pi);
        }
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
        let (attrs, self_closing) = parse_attrs(&inner[name_len..]);

        // Rebuild the tag only when a value changes.
        let mut changed = false;
        let mut rebuilt: Vec<(String, Option<String>, Option<char>)> = Vec::new();
        for a in &attrs {
            let attr_name = if self.xml() {
                a.name.to_string()
            } else {
                a.name.to_ascii_lowercase()
            };
            let mut value = a.value.map(str::to_string);
            if let Some(v) = a.value {
                if URL_ATTRIBUTES.contains(&attr_name.as_str()) {
                    let decoded = if self.xml() {
                        decode_xml_references(v)
                    } else {
                        v.to_string()
                    };
                    if let Some(mapped) = self.map_url(&decoded) {
                        value = Some(mapped);
                        changed = true;
                    }
                } else if attr_name == "style" {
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
            let xml = self.xml();
            let mut t = String::with_capacity(tag.len() + 32);
            t.push('<');
            t.push_str(name);
            for (n, v, q) in &rebuilt {
                t.push(' ');
                t.push_str(n);
                if let Some(v) = v {
                    // Unchanged XML values are re-escaped too: they were
                    // decoded only for URL attributes, so escape exactly
                    // those (a changed or decoded value).
                    let quote = if *q == Some('\'') { '\'' } else { '"' };
                    t.push('=');
                    t.push(quote);
                    if xml && URL_ATTRIBUTES.contains(&n.as_str()) {
                        t.push_str(&xml_attr_escape(v, quote));
                    } else if quote == '"' {
                        t.push_str(&v.replace('"', "&quot;"));
                    } else {
                        t.push_str(v);
                    }
                    t.push(quote);
                }
            }
            if self_closing {
                t.push_str(" /");
            }
            t.push('>');
            self.out.push_str(&t);
        } else {
            self.emit(tag);
        }
        self.pos += end + 1;
        if self_closing && self.xml() {
            return;
        }
        if self.xml() {
            // XML has no raw text elements; only style sheets are scanned.
            if name == "style" {
                self.raw_content("style");
            }
        } else {
            let lname = name.to_ascii_lowercase();
            if HTML_RAW_ELEMENTS.contains(&lname.as_str()) {
                self.raw_content(&lname);
            }
        }
    }

    /// Content of a raw text / RCDATA element (HTML) or `style` element
    /// (XML), up to its end tag; `style` content is mapped as CSS.
    fn raw_content(&mut self, lname: &str) {
        let rest = &self.src[self.pos..];
        let close = format!("</{lname}");
        let end = if self.xml() {
            rest.find(&close)
        } else {
            find_ci(rest, &close)
        }
        .unwrap_or(rest.len());
        let content = &rest[..end];
        let text = if lname == "style" {
            self.map_css(content)
        } else {
            content.to_string()
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn xml(s: &str, l: &Locations) -> String {
        preprocess(s, SourceKind::Xhtml, Some(l)).html
    }

    #[test]
    fn xml_sources_are_not_converted() {
        let src = "<?xml version=\"1.0\"?>\n<!DOCTYPE html [<!ENTITY x \"]>\">]><html xmlns=\"http://www.w3.org/1999/xhtml\"><div/><script/><![CDATA[<b>]]><style><![CDATA[p{}]]></style></html>";
        let p = preprocess(src, SourceKind::Xhtml, None);
        assert_eq!(p.html, src);
        assert_eq!(p.mapped_urls, 0);
    }

    #[test]
    fn xml_root_relative_urls_are_mapped_and_escaped() {
        let l = Locations::from_env().unwrap();
        let root = l.wpt_root_url().to_string();
        let src = "<?xml-stylesheet href=\"/css/a.css\" type=\"text/css\"?><r xmlns:x=\"http://www.w3.org/1999/xlink\"><img src='/images/a&amp;b.png'/><x:use x:href=\"/s.svg\"/><style>p { background: url(/b.png) }</style><p style=\"background: url(/c.png)\">/d</p></r>";
        let p = preprocess(src, SourceKind::Xhtml, Some(&l));
        assert_eq!(p.mapped_urls, 4);
        assert!(p.html.starts_with(&format!(
            "<?xml-stylesheet href=\"{root}css/a.css\" type=\"text/css\"?>"
        )));
        assert!(
            p.html
                .contains(&format!("src='{root}images/a&amp;b.png' />")),
            "{}",
            p.html
        );
        assert!(p.html.contains(&format!("url({root}b.png)")));
        assert!(p.html.contains(&format!("url({root}c.png)")));
        assert!(p.html.contains("<x:use x:href=\"/s.svg\"/>"));
        assert!(needs_root_mapping(src, SourceKind::Xhtml, &l));
        assert!(!needs_root_mapping(
            "<link href=\"/fonts/ahem.css\"/>",
            SourceKind::Xhtml,
            &l
        ));
        // The mapped document is still well-formed XML.
        let parsed = ferrite_xml::parse_xml_document(
            xml(src, &l).as_bytes(),
            &ferrite_xml::XmlParseOptions::default(),
        );
        assert!(parsed.error.is_none(), "{:?}", parsed.error);
    }

    #[test]
    fn html_sources_are_left_alone_without_locations() {
        let src = "<!doctype html><div/><style><![CDATA[x]]></style><p>a</p>";
        let p = preprocess(src, SourceKind::Html, None);
        assert_eq!(p.html, src);
        assert_eq!(p.mapped_urls, 0);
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
        assert!(needs_root_mapping(src, SourceKind::Html, &l));
        assert!(!needs_root_mapping(
            "<link href=\"/fonts/ahem.css\">",
            SourceKind::Html,
            &l
        ));
        assert!(!needs_root_mapping(
            "<p>/css/support/x</p>",
            SourceKind::Html,
            &l
        ));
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
            "<?xml-stylesheet",
            "<?xml-stylesheet href='/a",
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
        assert_eq!(xml_content_type("css/a.xht"), "application/xhtml+xml");
        assert_eq!(xml_content_type("css/a.SVG"), "image/svg+xml");
        assert_eq!(xml_content_type("css/a.xml"), "application/xml");
    }
}
