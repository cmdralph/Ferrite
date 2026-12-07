//! The document-level algorithms behind `Document`'s attributes that need
//! no realm: `title` (HTML §3.1.3), `dir` (HTML §3.2.6.4), `domain`
//! (HTML §7.5.2), `lastModified` (HTML §3.1.3), the document base URL of
//! documents script created (HTML §2.4.1), the fixed collections
//! (`images`, `forms`, …) and the XML `Name` production.

use std::time::{SystemTime, UNIX_EPOCH};

use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId, atoms};
use url::{Host, Url};

use crate::page::{child_text_content, collapse_whitespace};

/// `document.title` (HTML §3.1.3): the child text content of the first SVG
/// `title` child of an SVG `svg` document element, else of the first HTML
/// `title` element in tree order; ASCII whitespace stripped and collapsed.
pub(super) fn title(doc: &Document, document: NodeId) -> String {
    let root = doc.document_element_of(document);
    let element = match root {
        Some(svg) if doc.is_element_named(svg, &Namespace::Svg, &atoms::SVG) => doc
            .element_children(svg)
            .find(|&c| doc.is_element_named(c, &Namespace::Svg, &atoms::TITLE)),
        _ => title_element(doc, document),
    };
    element.map_or_else(String::new, |e| {
        collapse_whitespace(&child_text_content(doc, e))
    })
}

/// HTML §3.1.3 "the title element": the first HTML `title` element in
/// tree order.
fn title_element(doc: &Document, document: NodeId) -> Option<NodeId> {
    doc.descendants(document)
        .find(|&n| doc.is_html_element(n, &atoms::TITLE))
}

/// Where setting `document.title` puts the text.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TitleTarget {
    /// Replace the children of this title element.
    Existing(NodeId),
    /// Create an SVG `title` element as the first child of this `svg`
    /// document element.
    NewSvg(NodeId),
    /// Create an HTML `title` element at the end of this `head`.
    NewHtml(NodeId),
    /// Nothing happens.
    Nowhere,
}

/// The setter's steps 1–3 (HTML §3.1.3).
pub(super) fn title_target(doc: &Document, document: NodeId) -> TitleTarget {
    let Some(root) = doc.document_element_of(document) else {
        return TitleTarget::Nowhere;
    };
    if doc.is_element_named(root, &Namespace::Svg, &atoms::SVG) {
        return match doc
            .element_children(root)
            .find(|&c| doc.is_element_named(c, &Namespace::Svg, &atoms::TITLE))
        {
            Some(t) => TitleTarget::Existing(t),
            None => TitleTarget::NewSvg(root),
        };
    }
    if doc
        .element(root)
        .is_none_or(|e| e.name.ns != Namespace::Html)
    {
        return TitleTarget::Nowhere;
    }
    match (title_element(doc, document), doc.head_of(document)) {
        (Some(t), _) => TitleTarget::Existing(t),
        (None, Some(head)) => TitleTarget::NewHtml(head),
        (None, None) => TitleTarget::Nowhere,
    }
}

/// The `dir` attribute's local name.
pub(super) fn dir_attribute() -> Atom {
    Atom::from("dir")
}

/// The `html` element `document.dir` reflects on (HTML §3.1.3: the
/// document element when it is an HTML `html` element).
pub(super) fn html_element(doc: &Document, document: NodeId) -> Option<NodeId> {
    doc.document_element_of(document)
        .filter(|&e| doc.is_html_element(e, &atoms::HTML))
}

/// `dir` limited to only known values (HTML §2.6.1, §3.2.6.4): `ltr`,
/// `rtl` or `auto` in canonical case, else the empty string.
pub(super) fn known_dir(value: Option<&str>) -> &'static str {
    match value {
        Some(v) if v.eq_ignore_ascii_case("ltr") => "ltr",
        Some(v) if v.eq_ignore_ascii_case("rtl") => "rtl",
        Some(v) if v.eq_ignore_ascii_case("auto") => "auto",
        _ => "",
    }
}

/// The effective domain of `url`'s origin (HTML §7.1.1.1): its host for a
/// tuple origin, `None` for an opaque one.
pub(super) fn effective_domain(url: &Url) -> Option<String> {
    match url.origin() {
        url::Origin::Tuple(_, host, _) => Some(host.to_string()),
        url::Origin::Opaque(_) => None,
    }
}

/// HTML §7.5.2 "is a registrable domain suffix of or is equal to":
/// `suffix` parses as a host that equals `original`, or is a domain that
/// `original` ends with (after a dot) and is not a public suffix.
/// Without a public suffix list, single-label hosts (`com`, `test`) count
/// as public suffixes.
pub(super) fn is_registrable_suffix_or_equal(suffix: &str, original: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    let (Ok(host), Ok(original)) = (Host::parse(suffix), Host::parse(original)) else {
        return false;
    };
    if host == original {
        return true;
    }
    let (Host::Domain(host), Host::Domain(original)) = (host, original) else {
        return false;
    };
    let dotted = format!(".{host}");
    original.ends_with(&dotted) && host.contains('.')
}

/// `document.lastModified` for an unknown modification time (HTML §3.1.3:
/// the current time), as `MM/DD/YYYY hh:mm:ss`. UTC stands in for the
/// user's time zone, which the engine does not know.
pub(super) fn last_modified(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{month:02}/{day:02}/{year:04} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The proleptic Gregorian (year, month, day) of a day count since
/// 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// The document base URL of a document script created (HTML §2.4.1): the
/// first HTML `base` element with an `href` that parses as an absolute
/// URL (relative ones cannot resolve against `about:blank`), else the
/// document's URL.
pub(super) fn script_document_base_url(doc: &Document, document: NodeId) -> String {
    let base = doc
        .descendants(document)
        .find(|&n| {
            doc.is_html_element(n, &atoms::BASE)
                && doc.element(n).is_some_and(|e| e.has_attr(&atoms::HREF))
        })
        .and_then(|n| doc.element(n)?.get_attr(&atoms::HREF))
        .and_then(|href| Url::parse(href.trim()).ok())
        .filter(|u| !matches!(u.scheme(), "data" | "javascript"));
    match base {
        Some(url) => url.into(),
        None => script_document_url(doc, document),
    }
}

/// The URL of a document script created (`about:blank` unless given).
pub(super) fn script_document_url(doc: &Document, document: NodeId) -> String {
    doc.document_info(document)
        .url
        .as_deref()
        .unwrap_or("about:blank")
        .to_owned()
}

/// The HTML elements named `local` under `root`, in tree order.
fn html_elements(doc: &Document, root: NodeId, local: &Atom) -> Vec<NodeId> {
    doc.descendants(root)
        .filter(|&n| doc.is_html_element(n, local))
        .collect()
}

/// `document.images`: `img` elements.
pub(super) fn images(doc: &Document, root: NodeId) -> Vec<NodeId> {
    html_elements(doc, root, &atoms::IMG)
}

/// `document.embeds` (and `plugins`): `embed` elements.
pub(super) fn embeds(doc: &Document, root: NodeId) -> Vec<NodeId> {
    html_elements(doc, root, &atoms::EMBED)
}

/// `document.forms`: `form` elements.
pub(super) fn forms(doc: &Document, root: NodeId) -> Vec<NodeId> {
    html_elements(doc, root, &atoms::FORM)
}

/// `document.scripts`: `script` elements.
pub(super) fn scripts(doc: &Document, root: NodeId) -> Vec<NodeId> {
    html_elements(doc, root, &atoms::SCRIPT)
}

/// `document.links`: `a` and `area` elements with an `href` attribute.
pub(super) fn links(doc: &Document, root: NodeId) -> Vec<NodeId> {
    doc.descendants(root)
        .filter(|&n| {
            (doc.is_html_element(n, &atoms::A) || doc.is_html_element(n, &atoms::AREA))
                && doc.element(n).is_some_and(|e| e.has_attr(&atoms::HREF))
        })
        .collect()
}

/// `document.anchors`: `a` elements with a `name` attribute.
pub(super) fn anchors(doc: &Document, root: NodeId) -> Vec<NodeId> {
    doc.descendants(root)
        .filter(|&n| {
            doc.is_html_element(n, &atoms::A)
                && doc.element(n).is_some_and(|e| e.has_attr(&atoms::NAME))
        })
        .collect()
}

/// `document.applets`: always empty (HTML §16.3.4).
pub(super) fn applets(_doc: &Document, _root: NodeId) -> Vec<NodeId> {
    Vec::new()
}

/// The doctype child of `document`.
pub(super) fn doctype(doc: &Document, document: NodeId) -> Option<NodeId> {
    doc.children(document)
        .find(|&c| matches!(doc.data(c), NodeData::Doctype(_)))
}

/// XML 1.0 §2.3 `Name` (`createProcessingInstruction()`'s target check).
pub(super) fn is_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_name_start_char) && chars.all(is_name_char)
}

fn is_name_start_char(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start_char(c)
        || matches!(c,
            '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn last_modified_formats_utc() {
        assert_eq!(last_modified(UNIX_EPOCH), "01/01/1970 00:00:00");
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400 + 3_723);
        assert_eq!(last_modified(t), "02/29/2000 01:02:03");
        let t = UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        assert_eq!(last_modified(t), "12/31/2026 23:59:59");
    }

    #[test]
    fn registrable_suffixes() {
        assert!(is_registrable_suffix_or_equal(
            "example.test",
            "example.test"
        ));
        assert!(is_registrable_suffix_or_equal(
            "EXAMPLE.test",
            "example.test"
        ));
        assert!(is_registrable_suffix_or_equal(
            "example.test",
            "a.b.example.test"
        ));
        assert!(!is_registrable_suffix_or_equal("test", "example.test"));
        assert!(!is_registrable_suffix_or_equal(
            "ample.test",
            "example.test"
        ));
        assert!(!is_registrable_suffix_or_equal(
            "other.test",
            "example.test"
        ));
        assert!(!is_registrable_suffix_or_equal("", "example.test"));
        assert!(!is_registrable_suffix_or_equal("0.1", "127.0.0.1"));
        assert!(is_registrable_suffix_or_equal("127.0.0.1", "127.0.0.1"));
        assert!(!is_registrable_suffix_or_equal(
            "exa mple.test",
            "example.test"
        ));
    }

    #[test]
    fn dir_and_names() {
        assert_eq!(known_dir(Some("RTL")), "rtl");
        assert_eq!(known_dir(Some("sideways")), "");
        assert_eq!(known_dir(None), "");
        assert!(is_xml_name("xml-stylesheet"));
        assert!(is_xml_name("a:b.c"));
        assert!(!is_xml_name("1a"));
        assert!(!is_xml_name(""));
        assert!(!is_xml_name("a b"));
    }

    #[test]
    fn titles_follow_the_document_element() {
        let mut doc = Document::new();
        let root = doc.root();
        assert_eq!(title_target(&doc, root), TitleTarget::Nowhere);
        let html = doc.create_html_element("html", &[]);
        doc.append_child(root, html).unwrap();
        assert_eq!(title_target(&doc, root), TitleTarget::Nowhere);
        let head = doc.create_html_element("head", &[]);
        doc.append_child(html, head).unwrap();
        assert_eq!(title_target(&doc, root), TitleTarget::NewHtml(head));
        let t = doc.create_html_element("title", &[]);
        doc.append_child(head, t).unwrap();
        let text = doc.create_text("  a \n b  ");
        doc.append_child(t, text).unwrap();
        assert_eq!(title(&doc, root), "a b");
        assert_eq!(title_target(&doc, root), TitleTarget::Existing(t));
    }
}
