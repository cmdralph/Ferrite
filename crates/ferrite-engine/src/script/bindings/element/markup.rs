//! Markup insertion and serialization on elements (HTML "DOM parsing and
//! serialization APIs": `innerHTML`, `outerHTML`, `insertAdjacentHTML`).
//!
//! - Serializing (the "fragment serializing algorithm steps"): HTML
//!   documents use the HTML fragment serialization algorithm
//!   ([`ferrite_html::serialize_children`]; a `template` serializes its
//!   template contents), other documents the XML serialization
//!   ([`ferrite_xml::serialize_children`]). Deviation: the XML serializer
//!   runs with the "require well-formed" flag unset, so a tree that is
//!   not well-formed serializes instead of throwing InvalidStateError.
//! - Parsing (the "fragment parsing algorithm steps"): HTML documents run
//!   the HTML fragment parsing algorithm (HTML §13.4) with the context
//!   element. XML documents run the XML fragment parsing algorithm: the
//!   markup is parsed inside a start tag that declares every namespace
//!   prefix in scope on the context element (and its default namespace),
//!   and a markup string that is not well-formed is a SyntaxError.
//!   ferrite_xml has no fragment entry point, so the wrapped markup is
//!   parsed as a document of its own and its nodes are copied into the
//!   page's arena.
//! - The parsed nodes are built with the mutation journal suspended (they
//!   are detached), and every `script` element among them is marked
//!   "already started" so it never runs (HTML §13.4 for the HTML fragment
//!   parser; the XML fragment parsing algorithm likewise). Inserting the
//!   fragment then records one childList mutation (`replace_all` for
//!   `innerHTML`, `replace_child` for `outerHTML`).

use std::collections::HashSet;

use ferrite_dom::error::DomError;
use ferrite_dom::tree::AdjacentPosition;
use ferrite_dom::{Document, DocumentKind, NodeData, NodeId, QualName, atoms};
use ferrite_html::ParseOptions;
use ferrite_script::{CallArgs, Realm, Throw, Value};
use ferrite_xml::XmlParseOptions;

use super::super::dom_exception::dom_exception;
use super::super::webidl::{dom_string, dom_string_null_empty, require_args};
use super::super::{node, post_insert, with_doc, with_page};
use super::{adjacent_position, doc_try, this_element};

/// The fragment serializing algorithm for `node`'s children (`outer`:
/// for `node` itself, as `outerHTML` serializes a fictional parent).
fn serialize(doc: &Document, node: NodeId, outer: bool) -> String {
    match (doc.kind_of(node), outer) {
        (DocumentKind::Html, false) => ferrite_html::serialize_children(doc, node),
        (DocumentKind::Html, true) => ferrite_html::serialize_node(doc, node),
        (DocumentKind::Xml, false) => ferrite_xml::serialize_children(doc, node),
        (DocumentKind::Xml, true) => ferrite_xml::serialize_node(doc, node),
    }
}

/// The HTML script elements of `root`'s subtree, including those inside
/// template contents.
fn script_elements(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut scripts = Vec::new();
    let mut roots = vec![root];
    while let Some(r) = roots.pop() {
        for n in doc.descendants(r) {
            if doc.is_html_element(n, &atoms::SCRIPT) {
                scripts.push(n);
            }
            if let Some(contents) = doc.template_contents(n) {
                roots.push(contents);
            }
        }
    }
    scripts
}

/// HTML's "fragment parsing algorithm steps" for `markup` with `context`
/// (an element): a new detached DocumentFragment holding the parsed nodes,
/// whose scripts are marked "already started". SyntaxError for markup
/// that is not well-formed in an XML document.
///
/// The HTML fragment parsing algorithm (HTML §13.4) takes the context's
/// node document's mode (the tree builder reads it from the context) and
/// its scripting flag: scripting is enabled only for the page's document,
/// the one document with a browsing context, so `noscript` in a document
/// script created holds markup, not text.
fn parse_fragment(realm: &mut dyn Realm, context: NodeId, markup: &str) -> Result<NodeId, Throw> {
    let parsed = with_page(realm, |page| {
        let options = ParseOptions {
            scripting: page.scripts.enabled() && page.doc.node_document(context) == page.doc.root(),
        };
        let fragment = match page.doc.kind_of(context) {
            DocumentKind::Html => page
                .doc
                .without_recording(|d| ferrite_html::parse_fragment(d, context, markup, &options)),
            DocumentKind::Xml => page
                .doc
                .without_recording(|d| parse_xml_fragment(d, context, markup))?,
        };
        for script in script_elements(&page.doc, fragment) {
            page.mark_fragment_script(script);
        }
        Some(fragment)
    })?;
    match parsed {
        Some(fragment) => Ok(fragment),
        None => Err(dom_exception(
            realm,
            "SyntaxError",
            "The markup is not well-formed XML.",
        )),
    }
}

// ----------------------------------------------------------------------
// The XML fragment parsing algorithm
// ----------------------------------------------------------------------

/// The local name of the element the markup is parsed inside. It is
/// never part of the result.
const WRAPPER: &str = "fragment";

/// Whether `s` is an XML `NCName` as far as matters here (Namespaces in
/// XML 1.0 §3): a prefix that is not one cannot be declared, and markup
/// using it fails to parse anyway.
fn is_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let non_ascii = |c: char| c as u32 >= 0x80;
    (first.is_ascii_alphabetic() || first == '_' || non_ascii(first))
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') || non_ascii(c))
}

/// `value` escaped for a double-quoted XML attribute value (tab, line
/// feed and carriage return as character references, so attribute-value
/// normalization keeps them).
fn escape_attribute(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
}

/// The start tag the XML fragment parsing algorithm feeds first: it
/// declares every namespace prefix in scope on `context` (one for which
/// `lookupNamespaceURI` is non-null) and the default namespace in scope,
/// if any.
fn wrapper_start_tag(doc: &Document, context: NodeId) -> String {
    let mut prefixes: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cur = Some(context);
    while let Some(e) = cur {
        let Some(data) = doc.element(e) else { break };
        let candidates = data
            .name
            .prefix
            .iter()
            .map(|p| p.as_str().to_owned())
            .chain(data.attrs.iter().filter_map(
                |a| match a.name.prefix.as_ref().map(|p| p.as_str()) {
                    Some("xmlns") => Some(a.name.local.as_str().to_owned()),
                    Some(p) => Some(p.to_owned()),
                    None => None,
                },
            ));
        for p in candidates {
            if seen.insert(p.clone()) {
                prefixes.push(p);
            }
        }
        cur = doc.parent_element(e);
    }
    let mut tag = format!("<{WRAPPER}");
    if let Some(ns) = doc.lookup_namespace_uri(context, None) {
        tag.push_str(" xmlns=\"");
        escape_attribute(&ns, &mut tag);
        tag.push('"');
    }
    for p in prefixes {
        if p == "xml" || p == "xmlns" || !is_ncname(&p) {
            continue;
        }
        if let Some(ns) = doc.lookup_namespace_uri(context, Some(&p)) {
            tag.push_str(" xmlns:");
            tag.push_str(&p);
            tag.push_str("=\"");
            escape_attribute(&ns, &mut tag);
            tag.push('"');
        }
    }
    tag.push('>');
    tag
}

/// The XML fragment parsing algorithm (DOM Parsing and Serialization
/// "XML fragment parsing algorithm", now in HTML's "DOM parsing and
/// serialization APIs"): `markup` parsed in `context`'s namespace scope,
/// as a new detached fragment of `doc`; `None` when it is not
/// well-formed.
fn parse_xml_fragment(doc: &mut Document, context: NodeId, markup: &str) -> Option<NodeId> {
    let mut source = wrapper_start_tag(doc, context);
    source.reserve(markup.len() + WRAPPER.len() + 3);
    source.push_str(markup);
    source.push_str("</");
    source.push_str(WRAPPER);
    source.push('>');
    let parsed = ferrite_xml::parse_xml_document(source.as_bytes(), &XmlParseOptions::default());
    if parsed.error.is_some() {
        return None;
    }
    let src = &parsed.document;
    let root = src.document_element()?;
    let fragment = doc.create_fragment();
    import_children(src, root, doc, fragment);
    Some(fragment)
}

/// Copy the children of `src`'s `from` (with their subtrees and template
/// contents) to the end of `dst`'s `to`. Iterative; the copies are new
/// detached nodes of `dst`.
fn import_children(src: &Document, from: NodeId, dst: &mut Document, to: NodeId) {
    // (source node, parent of its copy), in pop order.
    let mut work: Vec<(NodeId, NodeId)> = Vec::new();
    let push_children = |work: &mut Vec<(NodeId, NodeId)>, from: NodeId, to: NodeId| {
        let start = work.len();
        work.extend(src.children(from).map(|c| (c, to)));
        work[start..].reverse();
    };
    push_children(&mut work, from, to);
    while let Some((node, parent)) = work.pop() {
        let copy = match &src.node(node).data {
            NodeData::Element(e) => dst.create_element(e.name.clone(), e.attrs.clone()),
            NodeData::Text(t) => dst.create_text(t.as_str()),
            NodeData::Comment(t) => dst.create_comment(t.as_str()),
            NodeData::ProcessingInstruction { target, data } => {
                dst.create_processing_instruction(target.as_str(), data.as_str())
            }
            // Not possible inside an element.
            NodeData::Document | NodeData::DocumentFragment | NodeData::Doctype(_) => continue,
        };
        if dst.append_child(parent, copy).is_err() {
            continue;
        }
        push_children(&mut work, node, copy);
        if let (Some(from), Some(to)) = (src.template_contents(node), dst.template_contents(copy)) {
            push_children(&mut work, from, to);
        }
    }
}

// ----------------------------------------------------------------------
// innerHTML
// ----------------------------------------------------------------------

pub(super) fn get_inner_html(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    Ok(with_doc(realm, |d| serialize(d, element, false))?.into())
}

/// `innerHTML` setter: parse with the element as context, then "replace
/// all" within the element (a `template`'s template contents).
pub(super) fn set_inner_html(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let markup = dom_string_null_empty(realm, args.arg(0))?;
    let fragment = parse_fragment(realm, element, &markup)?;
    let target = with_doc(realm, |d| d.template_contents(element).unwrap_or(element))?;
    node::adopt_into(realm, fragment, target)?;
    let inserted = doc_try(realm, |d| {
        let inserted: Vec<NodeId> = d.children(fragment).collect();
        d.replace_all(Some(fragment), target).map(|()| inserted)
    })?;
    post_insert(realm, &inserted)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// outerHTML
// ----------------------------------------------------------------------

pub(super) fn get_outer_html(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    Ok(with_doc(realm, |d| serialize(d, element, true))?.into())
}

/// A new `body` element to parse in (HTML: "a new body element whose node
/// document is this's node document"): its node document decides between
/// the HTML and XML fragment parsers.
fn new_body(doc: &mut Document, this: NodeId) -> NodeId {
    let body = doc.create_element(QualName::html(atoms::BODY), Vec::new());
    let document = doc.node_document(this);
    doc.assign_to_document(body, document);
    body
}

/// `outerHTML` setter: NoModificationAllowedError when the parent is a
/// Document; a DocumentFragment parent parses with a `body` context;
/// without a parent nothing happens.
pub(super) fn set_outer_html(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let markup = dom_string_null_empty(realm, args.arg(0))?;
    let context = doc_try(realm, |d| {
        let Some(parent) = d.parent(element) else {
            return Ok(None);
        };
        match d.data(parent) {
            NodeData::Document => Err(DomError::NoModificationAllowed),
            NodeData::DocumentFragment => Ok(Some((parent, new_body(d, element)))),
            _ => Ok(Some((parent, parent))),
        }
    })?;
    let Some((parent, context)) = context else {
        return Ok(Value::Undefined);
    };
    let fragment = parse_fragment(realm, context, &markup)?;
    node::adopt_into(realm, fragment, parent)?;
    let inserted = doc_try(realm, |d| {
        let Some(parent) = d.parent(element) else {
            return Ok(Vec::new());
        };
        let inserted: Vec<NodeId> = d.children(fragment).collect();
        d.replace_child_checked(element, fragment, parent)
            .map(|_| inserted)
    })?;
    post_insert(realm, &inserted)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// insertAdjacentHTML
// ----------------------------------------------------------------------

/// `insertAdjacentHTML(position, string)`.
pub(super) fn insert_adjacent_html(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "insertAdjacentHTML")?;
    let position = dom_string(realm, args.arg(0))?;
    let markup = dom_string(realm, args.arg(1))?;
    // Step 2: the context, by position (SyntaxError for anything else).
    let position = adjacent_position(realm, &position)?;
    let (parent, context) = doc_try(realm, |d| {
        let parent = match position {
            AdjacentPosition::BeforeBegin | AdjacentPosition::AfterEnd => match d.parent(element) {
                Some(p) if !matches!(d.data(p), NodeData::Document) => p,
                _ => return Err(DomError::NoModificationAllowed),
            },
            AdjacentPosition::AfterBegin | AdjacentPosition::BeforeEnd => element,
        };
        // Step 3: a context that is not an element, or the root `html`
        // element of an HTML document, parses as `body`.
        let needs_body = !d.is_element(parent)
            || (d.kind_of(parent) == DocumentKind::Html && d.is_html_element(parent, &atoms::HTML));
        let context = if needs_body {
            new_body(d, element)
        } else {
            parent
        };
        Ok((parent, context))
    })?;
    let fragment = parse_fragment(realm, context, &markup)?;
    node::adopt_into(realm, fragment, parent)?;
    // Step 5.
    let inserted = doc_try(realm, |d| {
        let inserted: Vec<NodeId> = d.children(fragment).collect();
        let (parent, reference) = match position {
            AdjacentPosition::BeforeBegin => match d.parent(element) {
                Some(p) => (p, Some(element)),
                None => return Ok(Vec::new()),
            },
            AdjacentPosition::AfterBegin => (element, d.first_child(element)),
            AdjacentPosition::BeforeEnd => (element, None),
            AdjacentPosition::AfterEnd => match d.parent(element) {
                Some(p) => (p, d.next_sibling(element)),
                None => return Ok(Vec::new()),
            },
        };
        d.pre_insert(fragment, parent, reference).map(|_| inserted)
    })?;
    post_insert(realm, &inserted)?;
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_dom::{Atom, Attribute, Namespace};

    #[test]
    fn ncnames() {
        assert!(is_ncname("svg"));
        assert!(is_ncname("_a-b.c9"));
        assert!(!is_ncname(""));
        assert!(!is_ncname("1a"));
        assert!(!is_ncname("a:b"));
        assert!(!is_ncname("a b"));
    }

    #[test]
    fn attribute_escaping_round_trips_whitespace() {
        let mut out = String::new();
        escape_attribute("a&b<\"c\"\t\n\r>", &mut out);
        assert_eq!(out, "a&amp;b&lt;&quot;c&quot;&#9;&#10;&#13;>");
    }

    #[test]
    fn wrapper_declares_in_scope_namespaces() {
        let mut doc = Document::new();
        let root = doc.create_element(
            QualName::new(None, Namespace::Html, Atom::from("html")),
            vec![Attribute::new(
                QualName::new(Some(Atom::from("xmlns")), Namespace::Xmlns, Atom::from("s")),
                Namespace::SVG_URL,
            )],
        );
        let child = doc.create_element(
            QualName::new(Some(Atom::from("m")), Namespace::MathMl, Atom::from("math")),
            Vec::new(),
        );
        doc.append_child(root, child).unwrap();
        let tag = wrapper_start_tag(&doc, child);
        assert!(tag.starts_with("<fragment"), "{tag}");
        assert!(
            tag.contains(" xmlns:m=\"http://www.w3.org/1998/Math/MathML\""),
            "{tag}"
        );
        assert!(
            tag.contains(" xmlns:s=\"http://www.w3.org/2000/svg\""),
            "{tag}"
        );
        // The default namespace in scope on `m:math` comes from its
        // unprefixed HTML-namespace parent.
        assert!(
            tag.contains(" xmlns=\"http://www.w3.org/1999/xhtml\""),
            "{tag}"
        );
    }

    #[test]
    fn xml_fragments_parse_in_scope_and_reject_bad_markup() {
        let mut doc = Document::new();
        doc.kind = DocumentKind::Xml;
        let context = doc.create_element(
            QualName::new(None, Namespace::Html, Atom::from("div")),
            Vec::new(),
        );
        let frag =
            parse_xml_fragment(&mut doc, context, "<p a=\"1\">x</p>t<!--c--><?pi d?>").unwrap();
        let kids: Vec<NodeId> = doc.children(frag).collect();
        assert_eq!(kids.len(), 4);
        let p = doc.element(kids[0]).unwrap();
        assert_eq!(p.name.ns, Namespace::Html);
        assert_eq!(p.name.local.as_str(), "p");
        assert_eq!(p.get_attr(&Atom::from("a")), Some("1"));
        assert_eq!(doc.text_content(kids[0]), "x");
        assert_eq!(doc.text(kids[1]), Some("t"));
        assert!(parse_xml_fragment(&mut doc, context, "<p>").is_none());
        assert!(parse_xml_fragment(&mut doc, context, "</fragment><fragment>").is_none());
        assert!(parse_xml_fragment(&mut doc, context, "<x:y/>").is_none());
        assert!(parse_xml_fragment(&mut doc, context, "&nbsp;").is_none());
        let empty = parse_xml_fragment(&mut doc, context, "").unwrap();
        assert_eq!(doc.children(empty).count(), 0);
    }
}
