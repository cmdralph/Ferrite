//! The spec-level mutation algorithms of `ferrite_dom::tree` (DOM §4.2.3,
//! §4.2.6, §4.2.8, §4.4, §4.9, §4.10, §4.11): validity errors and the
//! shape of the mutation records they produce.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_dom::error::DomError;
use ferrite_dom::tree::{
    DOCUMENT_POSITION_CONTAINED_BY, DOCUMENT_POSITION_CONTAINS, DOCUMENT_POSITION_DISCONNECTED,
    DOCUMENT_POSITION_FOLLOWING, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC,
    DOCUMENT_POSITION_PRECEDING, NodeOrString,
};
use ferrite_dom::{Atom, Document, ElementState, Mutation, Namespace, NodeId, QualName};

fn child_list(
    parent: NodeId,
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
) -> Mutation {
    Mutation::ChildList {
        parent,
        added,
        removed,
        prev,
        next,
    }
}

fn kids(d: &Document, p: NodeId) -> Vec<NodeId> {
    d.children(p).collect()
}

/// A document with `<html>` holding a `<body>`.
fn html_doc() -> (Document, NodeId, NodeId) {
    let mut d = Document::new();
    let html = d.create_html_element("html", &[]);
    let body = d.create_html_element("body", &[]);
    d.append_child(d.root(), html).unwrap();
    d.append_child(html, body).unwrap();
    (d, html, body)
}

#[test]
fn appending_a_fragment_records_two_records() {
    let (mut d, _, body) = html_doc();
    let frag = d.create_fragment();
    let a = d.create_html_element("a", &[]);
    let b = d.create_html_element("b", &[]);
    let t = d.create_text("t");
    for n in [a, b, t] {
        d.append_child(frag, n).unwrap();
    }
    let existing = d.create_html_element("p", &[]);
    d.append_child(body, existing).unwrap();
    d.set_recording(true);
    assert_eq!(d.pre_append(frag, body), Ok(frag));
    let m = d.take_mutations();
    assert_eq!(
        m.records,
        vec![
            child_list(frag, vec![], vec![a, b, t], None, None),
            child_list(body, vec![a, b, t], vec![], Some(existing), None),
        ]
    );
    assert_eq!(kids(&d, body), vec![existing, a, b, t]);
    assert_eq!(d.first_child(frag), None);
}

#[test]
fn moving_a_node_records_removal_then_insertion() {
    let (mut d, _, body) = html_doc();
    let x = d.create_html_element("div", &[]);
    let y = d.create_html_element("div", &[]);
    let n = d.create_html_element("span", &[]);
    d.append_child(body, x).unwrap();
    d.append_child(body, y).unwrap();
    d.append_child(x, n).unwrap();
    d.set_recording(true);
    d.pre_insert(n, body, Some(y)).unwrap();
    assert_eq!(
        d.take_mutations().records,
        vec![
            child_list(x, vec![], vec![n], None, None),
            child_list(body, vec![n], vec![], Some(x), Some(y)),
        ]
    );
    // Inserting a node before itself keeps it in place.
    d.pre_insert(n, body, Some(n)).unwrap();
    assert_eq!(kids(&d, body), vec![x, n, y]);
}

#[test]
fn pre_insertion_validity_errors() {
    let (mut d, html, body) = html_doc();
    let root = d.root();
    let text = d.create_text("t");
    let div = d.create_html_element("div", &[]);
    // Step 1: the parent must be a document, fragment or element.
    assert_eq!(d.pre_append(div, text), Err(DomError::HierarchyRequest));
    // Step 2: no cycles (including the node itself).
    assert_eq!(d.pre_append(html, body), Err(DomError::HierarchyRequest));
    assert_eq!(d.pre_append(body, body), Err(DomError::HierarchyRequest));
    // Step 3: the reference child must be a child of the parent.
    assert_eq!(d.pre_insert(div, body, Some(html)), Err(DomError::NotFound));
    // Step 4: documents cannot be inserted.
    assert_eq!(d.pre_append(root, body), Err(DomError::HierarchyRequest));
    // Step 5: Text into a document; doctype into an element.
    assert_eq!(d.pre_append(text, root), Err(DomError::HierarchyRequest));
    let doctype = d.create_doctype("html", "", "");
    assert_eq!(d.pre_append(doctype, body), Err(DomError::HierarchyRequest));
    // Step 6: a second document element.
    assert_eq!(d.pre_append(div, root), Err(DomError::HierarchyRequest));
    // Doctype: may not follow the element; may precede it.
    assert_eq!(d.pre_append(doctype, root), Err(DomError::HierarchyRequest));
    d.pre_insert(doctype, root, Some(html)).unwrap();
    let doctype2 = d.create_doctype("html", "", "");
    assert_eq!(
        d.pre_insert(doctype2, root, Some(doctype)),
        Err(DomError::HierarchyRequest)
    );
    // Comments are fine anywhere in a document.
    let c = d.create_comment("c");
    d.pre_insert(c, root, Some(doctype)).unwrap();
    assert_eq!(kids(&d, root), vec![c, doctype, html]);
}

#[test]
fn document_fragment_rules() {
    let mut d = Document::new();
    let root = d.root();
    let frag = d.create_fragment();
    let a = d.create_html_element("a", &[]);
    let b = d.create_html_element("b", &[]);
    d.append_child(frag, a).unwrap();
    d.append_child(frag, b).unwrap();
    // Two elements into a document.
    assert_eq!(d.pre_append(frag, root), Err(DomError::HierarchyRequest));
    assert_eq!(
        kids(&d, frag),
        vec![a, b],
        "refused insertion moves nothing"
    );
    d.detach(b);
    let t = d.create_text("x");
    d.append_child(frag, t).unwrap();
    // A Text child into a document.
    assert_eq!(d.pre_append(frag, root), Err(DomError::HierarchyRequest));
    d.detach(t);
    // One element: fine, but not before a doctype.
    let doctype = d.create_doctype("html", "", "");
    d.pre_append(doctype, root).unwrap();
    assert_eq!(
        d.pre_insert(frag, root, Some(doctype)),
        Err(DomError::HierarchyRequest)
    );
    d.pre_append(frag, root).unwrap();
    assert_eq!(kids(&d, root), vec![doctype, a]);
    // An empty fragment inserts nothing and records nothing.
    d.set_recording(true);
    let empty = d.create_fragment();
    d.pre_append(empty, a).unwrap();
    assert!(!d.has_mutations());
}

#[test]
fn replace_child_records_one_record() {
    let (mut d, _, body) = html_doc();
    let a = d.create_html_element("a", &[]);
    let b = d.create_html_element("b", &[]);
    let c = d.create_html_element("i", &[]);
    for n in [a, b, c] {
        d.append_child(body, n).unwrap();
    }
    let new = d.create_html_element("em", &[]);
    d.set_recording(true);
    assert_eq!(d.replace_child_checked(b, new, body), Ok(b));
    assert_eq!(
        d.take_mutations().records,
        vec![child_list(body, vec![new], vec![b], Some(a), Some(c))]
    );
    assert_eq!(kids(&d, body), vec![a, new, c]);
    assert_eq!(d.parent(b), None);
    // A fragment replacement: one record on the fragment, one on the parent.
    let frag = d.create_fragment();
    let x = d.create_text("x");
    let y = d.create_text("y");
    d.append_child(frag, x).unwrap();
    d.append_child(frag, y).unwrap();
    d.take_mutations();
    d.replace_child_checked(new, frag, body).unwrap();
    assert_eq!(
        d.take_mutations().records,
        vec![
            child_list(frag, vec![], vec![x, y], None, None),
            child_list(body, vec![x, y], vec![new], Some(a), Some(c)),
        ]
    );
    // Replacing a node with its next sibling.
    d.replace_child_checked(x, y, body).unwrap();
    assert_eq!(kids(&d, body), vec![a, y, c]);
    // Errors.
    let stray = d.create_html_element("p", &[]);
    assert_eq!(
        d.replace_child_checked(stray, a, body),
        Err(DomError::NotFound)
    );
    assert_eq!(
        d.replace_child_checked(a, body, body),
        Err(DomError::HierarchyRequest)
    );
}

#[test]
fn replace_child_in_document() {
    let mut d = Document::new();
    let root = d.root();
    let doctype = d.create_doctype("html", "", "");
    let html = d.create_html_element("html", &[]);
    d.pre_append(doctype, root).unwrap();
    d.pre_append(html, root).unwrap();
    // Replacing the document element with another element is fine.
    let other = d.create_html_element("svg", &[]);
    d.replace_child_checked(html, other, root).unwrap();
    // Replacing the doctype with an element: there is one already.
    let el = d.create_html_element("p", &[]);
    assert_eq!(
        d.replace_child_checked(doctype, el, root),
        Err(DomError::HierarchyRequest)
    );
    // Replacing the element with a doctype: one exists that is not it.
    let doctype2 = d.create_doctype("x", "", "");
    assert_eq!(
        d.replace_child_checked(other, doctype2, root),
        Err(DomError::HierarchyRequest)
    );
    // Replacing the doctype by a doctype is fine.
    d.replace_child_checked(doctype, doctype2, root).unwrap();
    // Text cannot replace into a document.
    let t = d.create_text("t");
    assert_eq!(
        d.replace_child_checked(other, t, root),
        Err(DomError::HierarchyRequest)
    );
}

#[test]
fn pre_remove_and_remove() {
    let (mut d, html, body) = html_doc();
    let p = d.create_html_element("p", &[]);
    assert_eq!(d.pre_remove(p, body), Err(DomError::NotFound));
    d.pre_append(p, body).unwrap();
    d.set_recording(true);
    assert_eq!(d.pre_remove(p, body), Ok(p));
    d.remove(p);
    assert_eq!(
        d.take_mutations().records,
        vec![child_list(body, vec![], vec![p], None, None)]
    );
    assert_eq!(kids(&d, html), vec![body]);
}

#[test]
fn replace_all_and_text_content() {
    let (mut d, _, body) = html_doc();
    let a = d.create_html_element("a", &[]);
    let t = d.create_text("x");
    d.append_child(body, a).unwrap();
    d.append_child(body, t).unwrap();
    d.set_recording(true);
    d.set_text_content(body, Some("hello"));
    let m = d.take_mutations().records;
    assert_eq!(m.len(), 1);
    let Mutation::ChildList {
        parent,
        added,
        removed,
        prev,
        next,
    } = &m[0]
    else {
        panic!("expected childList");
    };
    assert_eq!(
        (*parent, removed.clone(), *prev, *next),
        (body, vec![a, t], None, None)
    );
    assert_eq!(added.len(), 1);
    assert_eq!(d.text_content(body), "hello");
    // Empty string: no Text node.
    d.set_text_content(body, None);
    assert_eq!(d.first_child(body), None);
    assert_eq!(d.take_mutations().records.len(), 1);
    // Nothing to remove and nothing to add: no record.
    d.set_text_content(body, Some(""));
    assert!(!d.has_mutations());
    // CharacterData replaces its data.
    let c = d.create_comment("old");
    d.set_text_content(c, Some("new"));
    assert_eq!(
        d.take_mutations().records,
        vec![Mutation::CharacterData {
            node: c,
            old: "old".into()
        }]
    );
    // Documents and doctypes ignore it.
    let root = d.root();
    d.set_text_content(root, Some("x"));
    assert!(!d.has_mutations());
}

#[test]
fn replace_all_with_fragment() {
    let (mut d, _, body) = html_doc();
    let old = d.create_html_element("p", &[]);
    d.append_child(body, old).unwrap();
    let frag = d.create_fragment();
    let a = d.create_html_element("a", &[]);
    d.append_child(frag, a).unwrap();
    d.set_recording(true);
    d.replace_all(Some(frag), body).unwrap();
    assert_eq!(
        d.take_mutations().records,
        vec![
            child_list(frag, vec![], vec![a], None, None),
            child_list(body, vec![a], vec![old], None, None),
        ]
    );
}

fn s(v: &str) -> NodeOrString {
    NodeOrString::String(v.to_owned())
}

#[test]
fn parent_node_mixin() {
    let (mut d, _, body) = html_doc();
    let a = d.create_html_element("a", &[]);
    d.append(body, &[NodeOrString::Node(a)]).unwrap();
    d.set_recording(true);
    d.append(body, &[s("x"), s("y")]).unwrap();
    let m = d.take_mutations().records;
    // Two Text nodes go into a fresh fragment (two records), the fragment
    // records their removal, and the body records both additions.
    assert_eq!(m.len(), 4);
    let Mutation::ChildList { parent, added, .. } = &m[3] else {
        panic!("expected childList");
    };
    assert_eq!(*parent, body);
    assert_eq!(added.len(), 2);
    assert_eq!(d.text_content(body), "xy");
    d.prepend(body, &[s("0")]).unwrap();
    assert_eq!(d.text_content(body), "0xy");
    assert_eq!(d.next_sibling(d.first_child(body).unwrap()), Some(a));
    d.take_mutations();
    // replaceChildren: one record.
    let b = d.create_html_element("b", &[]);
    d.replace_children(body, &[NodeOrString::Node(b)]).unwrap();
    assert_eq!(kids(&d, body), vec![b]);
    let m = d.take_mutations().records;
    assert_eq!(m.len(), 1);
    // Validity is checked before anything is removed.
    let root = d.root();
    assert_eq!(
        d.replace_children(b, &[NodeOrString::Node(root)]),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(kids(&d, body), vec![b]);
    // Converting several nodes, one of them a Document, throws.
    assert_eq!(
        d.append(b, &[s("x"), NodeOrString::Node(root)]),
        Err(DomError::HierarchyRequest)
    );
    // Empty list: nothing happens.
    d.take_mutations();
    d.append(b, &[]).unwrap();
    assert!(!d.has_mutations());
}

#[test]
fn child_node_mixin() {
    let (mut d, _, body) = html_doc();
    let a = d.create_html_element("a", &[]);
    let b = d.create_html_element("b", &[]);
    let c = d.create_html_element("i", &[]);
    for n in [a, b, c] {
        d.append_child(body, n).unwrap();
    }
    // before() with the previous sibling among the arguments.
    d.before(b, &[NodeOrString::Node(a), s("t")]).unwrap();
    let k = kids(&d, body);
    assert_eq!(k.len(), 4);
    assert_eq!(k[0], a);
    assert_eq!(d.text(k[1]), Some("t"));
    assert_eq!(&k[2..], &[b, c]);
    // after() with the next sibling among the arguments.
    d.after(b, &[NodeOrString::Node(c), NodeOrString::Node(a)])
        .unwrap();
    let k = kids(&d, body);
    assert_eq!(k[1..], [b, c, a]);
    // replaceWith() including itself.
    d.replace_with(b, &[s("r"), NodeOrString::Node(b)]).unwrap();
    let k = kids(&d, body);
    assert_eq!(d.text(k[1]), Some("r"));
    assert_eq!(k[2], b);
    d.replace_with(b, &[s("gone")]).unwrap();
    assert_eq!(d.parent(b), None);
    // Parentless: no-ops.
    d.before(b, &[s("x")]).unwrap();
    d.after(b, &[s("x")]).unwrap();
    d.replace_with(b, &[s("x")]).unwrap();
    d.remove(b);
    assert_eq!(d.first_child(b), None);
}

#[test]
fn insert_adjacent_positions() {
    let (mut d, _, body) = html_doc();
    let el = d.create_html_element("div", &[]);
    let inner = d.create_html_element("span", &[]);
    d.append_child(el, inner).unwrap();
    let x = d.create_html_element("x", &[]);
    // Parentless element: before/after begin/end of nothing.
    assert_eq!(d.insert_adjacent(el, "beforebegin", x), Ok(None));
    assert_eq!(d.insert_adjacent(el, "afterend", x), Ok(None));
    d.append_child(body, el).unwrap();
    let nodes: Vec<NodeId> = (0..4).map(|_| d.create_html_element("n", &[])).collect();
    assert_eq!(
        d.insert_adjacent(el, "BeforeBegin", nodes[0]),
        Ok(Some(nodes[0]))
    );
    assert_eq!(
        d.insert_adjacent(el, "afterbegin", nodes[1]),
        Ok(Some(nodes[1]))
    );
    assert_eq!(
        d.insert_adjacent(el, "beforeend", nodes[2]),
        Ok(Some(nodes[2]))
    );
    assert_eq!(
        d.insert_adjacent(el, "AFTEREND", nodes[3]),
        Ok(Some(nodes[3]))
    );
    assert_eq!(kids(&d, body), vec![nodes[0], el, nodes[3]]);
    assert_eq!(kids(&d, el), vec![nodes[1], inner, nodes[2]]);
    assert_eq!(d.insert_adjacent(el, "middle", x), Err(DomError::Syntax));
    // insertAdjacentText: a Text node.
    let t = d.create_text("t");
    d.insert_adjacent(el, "afterbegin", t).unwrap();
    assert_eq!(d.first_child(el), Some(t));
}

#[test]
fn character_data_utf16_offsets() {
    let mut d = Document::new();
    let t = d.create_text("a\u{1F600}b");
    assert_eq!(d.length_utf16(t), 4);
    assert_eq!(d.substring_data(t, 1, 2).unwrap(), "\u{1F600}");
    assert_eq!(d.substring_data(t, 3, 100).unwrap(), "b");
    assert_eq!(d.substring_data(t, 4, 1).unwrap(), "");
    assert_eq!(d.substring_data(t, 5, 0), Err(DomError::IndexSize));
    // Splitting a surrogate pair leaves U+FFFD halves.
    assert_eq!(d.substring_data(t, 2, 1).unwrap(), "\u{FFFD}");
    d.set_recording(true);
    d.append_data(t, "c").unwrap();
    d.append_data(t, "d").unwrap();
    assert_eq!(d.text(t), Some("a\u{1F600}bcd"));
    // One record per call, never coalesced.
    assert_eq!(
        d.take_mutations().records,
        vec![
            Mutation::CharacterData {
                node: t,
                old: "a\u{1F600}b".into()
            },
            Mutation::CharacterData {
                node: t,
                old: "a\u{1F600}bc".into()
            },
        ]
    );
    d.insert_data(t, 0, "<").unwrap();
    d.delete_data(t, 1, 1).unwrap();
    assert_eq!(d.text(t), Some("<\u{1F600}bcd"));
    d.replace_data(t, 1, 2, "E").unwrap();
    assert_eq!(d.text(t), Some("<Ebcd"));
    d.replace_data(t, 2, 1000, "").unwrap();
    assert_eq!(d.text(t), Some("<E"));
    assert_eq!(d.insert_data(t, 3, "x"), Err(DomError::IndexSize));
    assert_eq!(d.delete_data(t, 9, 1), Err(DomError::IndexSize));
    // Insertion inside a surrogate pair.
    let u = d.create_text("\u{1F600}");
    d.insert_data(u, 1, "x").unwrap();
    assert_eq!(d.text(u), Some("\u{FFFD}x\u{FFFD}"));
    // Comments and processing instructions too; elements are not CharacterData.
    let c = d.create_comment("abc");
    d.delete_data(c, 1, 1).unwrap();
    assert_eq!(d.length_utf16(c), 2);
    let el = d.create_html_element("p", &[]);
    assert_eq!(d.append_data(el, "x"), Err(DomError::InvalidNodeType));
    assert_eq!(d.length_utf16(el), 0);
}

#[test]
fn split_text_records() {
    let (mut d, _, body) = html_doc();
    let t = d.create_text("hello world");
    d.append_child(body, t).unwrap();
    let after = d.create_html_element("b", &[]);
    d.append_child(body, after).unwrap();
    d.set_recording(true);
    let n = d.split_text(t, 5).unwrap();
    assert_eq!(d.text(t), Some("hello"));
    assert_eq!(d.text(n), Some(" world"));
    assert_eq!(kids(&d, body), vec![t, n, after]);
    assert_eq!(
        d.take_mutations().records,
        vec![
            child_list(body, vec![n], vec![], Some(t), Some(after)),
            Mutation::CharacterData {
                node: t,
                old: "hello world".into()
            },
        ]
    );
    assert_eq!(d.split_text(t, 6), Err(DomError::IndexSize));
    // Parentless: the new node stays detached.
    let lone = d.create_text("ab");
    let tail = d.split_text(lone, 2).unwrap();
    assert_eq!((d.text(lone), d.text(tail)), (Some("ab"), Some("")));
    assert_eq!(d.parent(tail), None);
    let c = d.create_comment("x");
    assert_eq!(d.split_text(c, 0), Err(DomError::InvalidNodeType));
}

#[test]
fn normalize_merges_and_drops_empty_text() {
    let (mut d, _, body) = html_doc();
    let t1 = d.create_text("a");
    let t2 = d.create_text("");
    let t3 = d.create_text("b");
    let span = d.create_html_element("span", &[]);
    let t4 = d.create_text("");
    let t5 = d.create_text("c");
    let t6 = d.create_text("d");
    for n in [t1, t2, t3, span, t4] {
        d.append_child(body, n).unwrap();
    }
    d.append_child(span, t5).unwrap();
    d.append_child(span, t6).unwrap();
    d.set_recording(true);
    d.normalize(body);
    assert_eq!(kids(&d, body), vec![t1, span]);
    assert_eq!(d.text(t1), Some("ab"));
    assert_eq!(kids(&d, span), vec![t5]);
    assert_eq!(d.text(t5), Some("cd"));
    let m = d.take_mutations().records;
    assert_eq!(
        m,
        vec![
            Mutation::CharacterData {
                node: t1,
                old: "a".into()
            },
            child_list(body, vec![], vec![t2], Some(t1), Some(t3)),
            child_list(body, vec![], vec![t3], Some(t1), Some(span)),
            Mutation::CharacterData {
                node: t5,
                old: "c".into()
            },
            child_list(span, vec![], vec![t6], Some(t5), None),
            child_list(body, vec![], vec![t4], Some(span), None),
        ]
    );
    // Already normal: no records.
    d.normalize(body);
    assert!(!d.has_mutations());
}

#[test]
fn normalize_is_iterative() {
    let mut d = Document::new();
    let top = d.create_html_element("div", &[]);
    let mut cur = top;
    for _ in 0..50_000 {
        let el = d.create_html_element("div", &[]);
        d.append_child(cur, el).unwrap();
        cur = el;
    }
    let a = d.create_text("a");
    let b = d.create_text("b");
    d.append_child(cur, a).unwrap();
    d.append_child(cur, b).unwrap();
    let copy = d.clone_node(top, true);
    let d = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            d.normalize(top);
            assert!(d.is_equal_node(top, top));
            assert!(!d.is_equal_node(top, copy));
            d
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(d.text(a), Some("ab"));
}

#[test]
fn is_equal_node_compares_deeply() {
    let mut d = Document::new();
    let a = d.create_html_element("p", &[("x", "1"), ("y", "2")]);
    let b = d.create_html_element("p", &[("y", "2"), ("x", "1")]);
    assert!(d.is_equal_node(a, b), "attribute order does not matter");
    d.append_text(a, "t").unwrap();
    assert!(!d.is_equal_node(a, b));
    d.append_text(b, "t").unwrap();
    assert!(d.is_equal_node(a, b));
    let c = d.create_html_element("p", &[("x", "1"), ("y", "3")]);
    d.append_text(c, "t").unwrap();
    assert!(!d.is_equal_node(a, c));
    let svg_p = d.create_element(QualName::new(None, Namespace::Svg, Atom::from("p")), vec![]);
    let plain = d.create_html_element("p", &[]);
    assert!(!d.is_equal_node(svg_p, plain));
    let t = d.create_text("t");
    let cm = d.create_comment("t");
    assert!(!d.is_equal_node(t, cm));
    let dt1 = d.create_doctype("html", "a", "b");
    let dt2 = d.create_doctype("html", "a", "c");
    assert!(!d.is_equal_node(dt1, dt2));
    let pi1 = d.create_processing_instruction("x", "y");
    let pi2 = d.create_processing_instruction("x", "y");
    assert!(d.is_equal_node(pi1, pi2));
    // Many attributes go through the hashed comparison.
    let many: Vec<(String, String)> = (0..40).map(|i| (format!("a{i}"), i.to_string())).collect();
    let fwd: Vec<(&str, &str)> = many.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let rev: Vec<(&str, &str)> = fwd.iter().rev().copied().collect();
    let m1 = d.create_html_element("p", &fwd);
    let m2 = d.create_html_element("p", &rev);
    assert!(d.is_equal_node(m1, m2));
}

#[test]
fn compare_document_position_cases() {
    let (mut d, html, body) = html_doc();
    let a = d.create_html_element("a", &[]);
    let b = d.create_html_element("b", &[]);
    let a1 = d.create_html_element("i", &[]);
    d.append_child(body, a).unwrap();
    d.append_child(body, b).unwrap();
    d.append_child(a, a1).unwrap();
    assert_eq!(d.compare_document_position(a, a), 0);
    assert_eq!(
        d.compare_document_position(a1, html),
        DOCUMENT_POSITION_CONTAINS | DOCUMENT_POSITION_PRECEDING
    );
    assert_eq!(
        d.compare_document_position(html, a1),
        DOCUMENT_POSITION_CONTAINED_BY | DOCUMENT_POSITION_FOLLOWING
    );
    assert_eq!(
        d.compare_document_position(a, b),
        DOCUMENT_POSITION_FOLLOWING
    );
    assert_eq!(
        d.compare_document_position(b, a1),
        DOCUMENT_POSITION_PRECEDING
    );
    assert_eq!(
        d.compare_document_position(a1, b),
        DOCUMENT_POSITION_FOLLOWING
    );
    // Disconnected: consistent and opposite.
    let lone = d.create_html_element("x", &[]);
    let p = d.compare_document_position(a, lone);
    let q = d.compare_document_position(lone, a);
    let both = DOCUMENT_POSITION_DISCONNECTED | DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC;
    assert_eq!(p & both, both);
    assert_eq!(q & both, both);
    let dir = DOCUMENT_POSITION_PRECEDING | DOCUMENT_POSITION_FOLLOWING;
    assert_ne!(p & dir, 0);
    assert_eq!((p & dir) ^ (q & dir), dir);
    assert_eq!(p, d.compare_document_position(a1, lone));
    assert!(d.contains(body, a1));
    assert!(d.contains(a1, a1));
    assert!(!d.contains(a1, body));
    assert_eq!(d.root_node(a1), d.root());
    assert_eq!(d.root_node(lone), lone);
}

#[test]
fn namespace_lookups() {
    let mut d = Document::new();
    d.kind = ferrite_dom::DocumentKind::Xml;
    let root = d.root();
    let outer = d
        .create_element_ns_checked(Some("urn:outer"), "o:outer")
        .unwrap();
    d.set_attribute_ns(outer, Some(Namespace::XMLNS_URL), "xmlns:p", "urn:p")
        .unwrap();
    d.set_attribute_ns(outer, Some(Namespace::XMLNS_URL), "xmlns", "urn:default")
        .unwrap();
    d.pre_append(outer, root).unwrap();
    let inner = d.create_element_ns_checked(None, "inner").unwrap();
    d.pre_append(inner, outer).unwrap();
    let t = d.create_text("t");
    d.pre_append(t, inner).unwrap();

    assert_eq!(
        d.lookup_namespace_uri(t, Some("o")).as_deref(),
        Some("urn:outer")
    );
    assert_eq!(
        d.lookup_namespace_uri(t, Some("p")).as_deref(),
        Some("urn:p")
    );
    assert_eq!(
        d.lookup_namespace_uri(t, None).as_deref(),
        Some("urn:default")
    );
    assert_eq!(
        d.lookup_namespace_uri(t, Some("")).as_deref(),
        Some("urn:default")
    );
    assert_eq!(
        d.lookup_namespace_uri(inner, Some("xml")).as_deref(),
        Some(Namespace::XML_URL)
    );
    assert_eq!(d.lookup_namespace_uri(inner, Some("zz")), None);
    assert_eq!(
        d.lookup_namespace_uri(root, Some("o")).as_deref(),
        Some("urn:outer")
    );
    assert!(d.is_default_namespace(inner, Some("urn:default")));
    assert!(!d.is_default_namespace(inner, Some("urn:p")));
    assert_eq!(d.lookup_prefix(t, Some("urn:outer")).as_deref(), Some("o"));
    assert_eq!(d.lookup_prefix(t, Some("urn:p")).as_deref(), Some("p"));
    assert_eq!(d.lookup_prefix(t, Some("")), None);
    assert_eq!(d.lookup_prefix(t, None), None);
    let frag = d.create_fragment();
    assert_eq!(d.lookup_namespace_uri(frag, Some("xml")), None);
    // A detached text node has no element to ask.
    let lone = d.create_text("x");
    assert_eq!(d.lookup_namespace_uri(lone, Some("xml")), None);
    // An empty xmlns declaration resets the default namespace.
    d.set_attribute_ns(inner, Some(Namespace::XMLNS_URL), "xmlns", "")
        .unwrap();
    assert_eq!(d.lookup_namespace_uri(t, None), None);
    assert!(d.is_default_namespace(t, None));
}

#[test]
fn clone_node_copies_spec_fields() {
    let mut d = Document::new();
    let el = d.create_element(
        QualName::new(Some(Atom::from("s")), Namespace::Svg, Atom::from("rect")),
        vec![],
    );
    d.set_attribute_ns(el, Some(Namespace::XLINK_URL), "xl:href", "#a")
        .unwrap();
    d.set_attribute_by_name(el, "b", "2").unwrap();
    let c = d.clone_node(el, false);
    assert!(d.is_equal_node(el, c));
    assert_eq!(d.attribute_qualified_names(c), vec!["xl:href", "b"]);
    assert_eq!(d.element(c).unwrap().name.prefix.as_deref(), Some("s"));
    let dt = d.create_doctype("html", "pub", "sys");
    let dtc = d.clone_node(dt, false);
    assert!(d.is_equal_node(dt, dtc));
    let pi = d.create_processing_instruction("target", "data");
    let pic = d.clone_node(pi, false);
    assert!(d.is_equal_node(pi, pic));
    // Shallow template clones get empty contents; deep ones copy them.
    let t = d.create_html_element("template", &[]);
    let contents = d.template_contents(t).unwrap();
    d.append_text(contents, "x").unwrap();
    let shallow = d.clone_node(t, false);
    assert_eq!(d.first_child(d.template_contents(shallow).unwrap()), None);
    let deep = d.clone_node(t, true);
    assert_eq!(d.text_content(d.template_contents(deep).unwrap()), "x");
    // Input checkedness survives cloning; other state does not.
    let input = d.create_html_element("input", &[]);
    d.set_element_state(input, ElementState::CHECKED | ElementState::HOVER);
    let ic = d.clone_node(input, false);
    assert_eq!(d.element(ic).unwrap().state, ElementState::CHECKED);
    // Cloning records nothing.
    d.set_recording(true);
    d.clone_node(t, true);
    assert!(!d.has_mutations());
}

#[test]
fn get_element_by_id_finds_the_first_in_tree_order_within_the_root() {
    let (mut d, _, body) = html_doc();
    let root = d.root();
    let a = d.create_html_element("div", &[]);
    let b = d.create_html_element("div", &[("id", "x")]);
    let c = d.create_html_element("span", &[("id", "x")]);
    d.append_child(body, a).unwrap();
    d.append_child(a, c).unwrap();
    d.append_child(body, b).unwrap();
    // Created later but earlier in tree order.
    let first = d.create_html_element("p", &[("id", "x")]);
    d.insert_before(body, first, Some(a)).unwrap();
    assert_eq!(d.get_element_by_id(root, "x"), Some(first));
    assert_eq!(d.get_element_by_id(a, "x"), Some(c));
    assert_eq!(d.get_element_by_id(c, "x"), Some(c));
    assert_eq!(d.get_element_by_id(b, "nope"), None);
    assert_eq!(d.get_element_by_id(root, ""), None);
    // Detached elements and other documents' elements are outside.
    let loose = d.create_html_element("i", &[("id", "y")]);
    assert_eq!(d.get_element_by_id(root, "y"), None);
    let frag = d.create_fragment();
    d.append_child(frag, loose).unwrap();
    assert_eq!(d.get_element_by_id(frag, "y"), Some(loose));
    let other = d.create_document(ferrite_dom::document::DocumentInfo::default());
    let html = d.create_element_in(other, "html").unwrap();
    d.append_child(other, html).unwrap();
    d.set_attribute(html, QualName::attr(Atom::from("id")), "x".into());
    assert_eq!(d.get_element_by_id(other, "x"), Some(html));
    assert_eq!(d.get_element_by_id(root, "x"), Some(first));
    // Many elements sharing the id: still the first in tree order.
    let many: Vec<NodeId> = (0..40)
        .map(|_| d.create_html_element("b", &[("id", "m")]))
        .collect();
    for &m in many.iter().rev() {
        let first_child = d.first_child(body);
        d.insert_before(body, m, first_child).unwrap();
    }
    assert_eq!(d.get_element_by_id(root, "m"), Some(many[0]));
    // Changes through `element_mut` are seen.
    if let Some(e) = d.element_mut(b) {
        e.set_attr(Atom::from("id"), "z");
    }
    assert_eq!(d.get_element_by_id(root, "z"), Some(b));
}

#[test]
fn converted_nodes_belong_to_the_given_document() {
    let mut d = Document::new();
    let other = d.create_document(ferrite_dom::document::DocumentInfo::default());
    let html = d.create_element_in(other, "html").unwrap();
    d.append_child(other, html).unwrap();
    let a = d.create_element_in(other, "a").unwrap();
    let b = d.create_element_in(other, "b").unwrap();
    // DOM §4.2.8: a refused before() leaves its arguments in the
    // fragment of this's node document, not the page's.
    assert_eq!(
        d.before(html, &[NodeOrString::Node(a), NodeOrString::Node(b)]),
        Err(DomError::HierarchyRequest)
    );
    assert_eq!(d.node_document(a), other);
    assert_eq!(d.node_document(b), other);
    let node = d
        .convert_nodes_into_node(&[s("t"), NodeOrString::Node(a)], other)
        .unwrap();
    assert_eq!(d.node_document(node), other);
    let text = d.first_child(node).unwrap();
    assert_eq!(d.node_document(text), other);
}
