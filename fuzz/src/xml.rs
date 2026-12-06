//! Harness for `ferrite-xml`: the XML parser and the XML serializer.

use std::collections::HashSet;

use ferrite_dom::{Document, DocumentKind, NodeData, NodeId, QuirksMode};
use ferrite_xml::{MAX_DOM_DEPTH, XmlParseOptions, parse_xml_document, serialize_document};

/// Transport charsets the first input byte picks from.
const TRANSPORT: [Option<&str>; 7] = [
    None,
    None,
    Some("utf-8"),
    Some("utf-16le"),
    Some("iso-8859-1"),
    Some("shift_jis"),
    Some("bogus"),
];

/// Depth slack over [`MAX_DOM_DEPTH`] measured from the Document node: the
/// document level, the empty element inserted at the limit, its text.
const DEPTH_SLACK: usize = 4;

/// `xml_parser`. Input: byte 0 picks the transport charset
/// (`TRANSPORT[b % 7]`); the rest is the document's bytes.
///
/// Beyond "no panic, no hang, bounded memory" (libFuzzer's `-timeout` and
/// `-rss_limit_mb`), it checks:
/// - the result is an XML, no-quirks document; error positions are 1-based;
/// - arena consistency (parent, sibling and last-child links, no cycles,
///   detached template contents), DOM depth within [`MAX_DOM_DEPTH`], no
///   duplicate attributes, a document with at most one doctype and one
///   element (doctype first) and no text;
/// - serializing the tree and parsing the text again gives the same tree
///   (well-formed whenever the tree has a document element), and the
///   second serialization equals the first.
pub fn parser(data: &[u8]) {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let transport = TRANSPORT
        .get(usize::from(first) % TRANSPORT.len())
        .copied()
        .flatten();
    let options = XmlParseOptions {
        transport_charset: transport.map(str::to_string),
    };
    let result = parse_xml_document(body, &options);
    let doc = &result.document;
    assert_eq!(doc.kind, DocumentKind::Xml);
    assert_eq!(doc.quirks_mode(), QuirksMode::NoQuirks);
    if let Some(e) = &result.error {
        assert!(e.line >= 1 && e.column >= 1, "bad error position {e:?}");
        assert!(!e.message.is_empty());
    }
    check_structure(doc);

    let text = serialize_document(doc);
    let again = parse_xml_document(text.as_bytes(), &XmlParseOptions::default());
    if doc.document_element().is_some() {
        assert!(
            again.error.is_none(),
            "the serialization of a parsed tree is not well-formed: {:?}\n{text:?}",
            again.error
        );
    }
    if let Err(diff) = same_tree(doc, &again.document) {
        panic!("serializing and reparsing changed the tree: {diff}\n{text:?}");
    }
    assert_eq!(
        serialize_document(&again.document),
        text,
        "serialization is not idempotent"
    );
}

/// Arena and document-shape invariants of a parsed XML tree.
fn check_structure(doc: &Document) {
    let limit = doc.len();
    let root = doc.root();
    let mut visited = 0usize;
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        visited += 1;
        assert!(
            visited <= limit,
            "the tree visits more nodes than the arena holds"
        );
        assert!(
            depth <= MAX_DOM_DEPTH + DEPTH_SLACK,
            "depth {depth} exceeds MAX_DOM_DEPTH ({MAX_DOM_DEPTH}) + {DEPTH_SLACK}"
        );
        let mut prev: Option<NodeId> = None;
        let mut child = doc.first_child(node);
        while let Some(c) = child {
            assert_eq!(
                doc.parent(c),
                Some(node),
                "child {c:?} has the wrong parent"
            );
            assert_eq!(doc.prev_sibling(c), prev, "prev_sibling of {c:?} is wrong");
            stack.push((c, depth + 1));
            prev = Some(c);
            child = doc.next_sibling(c);
        }
        assert_eq!(
            doc.last_child(node),
            prev,
            "last_child of {node:?} is wrong"
        );
        if let NodeData::Element(e) = doc.data(node) {
            let mut seen = HashSet::with_capacity(e.attrs.len());
            for a in &e.attrs {
                assert!(
                    seen.insert((&a.name.ns, &a.name.local)),
                    "duplicate attribute {:?} on {:?}",
                    a.name,
                    e.name
                );
            }
            if let Some(contents) = e.template_contents {
                assert!(matches!(doc.data(contents), NodeData::DocumentFragment));
                assert_eq!(doc.parent(contents), None, "template contents is attached");
                stack.push((contents, depth));
            }
        }
    }
    let mut elements = 0;
    let mut doctype_after_element = false;
    for c in doc.children(root) {
        match doc.data(c) {
            NodeData::Element(_) => elements += 1,
            NodeData::Doctype(_) => doctype_after_element |= elements > 0,
            NodeData::Text(t) => panic!("text {t:?} under the document node"),
            _ => {}
        }
    }
    assert!(elements <= 1, "{elements} document elements");
    assert!(!doctype_after_element, "doctype after the document element");
}

/// Compare the trees of `a` and `b` (names, attributes in order, character
/// data, doctype fields, template contents), in lockstep.
fn same_tree(a: &Document, b: &Document) -> Result<(), String> {
    let mut stack = vec![(a.root(), b.root())];
    while let Some((x, y)) = stack.pop() {
        match (a.data(x), b.data(y)) {
            (NodeData::Element(ex), NodeData::Element(ey)) => {
                if ex.name != ey.name {
                    return Err(format!("element {:?} became {:?}", ex.name, ey.name));
                }
                if ex.attrs != ey.attrs {
                    return Err(format!(
                        "attributes of {:?}: {:?} became {:?}",
                        ex.name, ex.attrs, ey.attrs
                    ));
                }
                match (ex.template_contents, ey.template_contents) {
                    (Some(cx), Some(cy)) => stack.push((cx, cy)),
                    (None, None) => {}
                    _ => return Err(format!("template contents of {:?} differ", ex.name)),
                }
            }
            (dx, dy) => {
                if dx != dy {
                    return Err(format!("{dx:?} became {dy:?}"));
                }
            }
        }
        let kx: Vec<NodeId> = a.children(x).collect();
        let ky: Vec<NodeId> = b.children(y).collect();
        if kx.len() != ky.len() {
            return Err(format!(
                "{:?} has {} children, then {}",
                a.data(x),
                kx.len(),
                ky.len()
            ));
        }
        stack.extend(kx.into_iter().zip(ky));
    }
    Ok(())
}
