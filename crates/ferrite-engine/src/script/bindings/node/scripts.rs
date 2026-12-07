//! Script elements that move between documents or are cloned: which of
//! them carry the "already started" flag (HTML §4.12.1.1).
//!
//! The flag itself lives with the page's script state; these functions
//! only decide which elements to mark.

use ferrite_dom::{Atom, Document, NodeId, atoms};

/// Whether `node` is an HTML `script` element.
fn is_script(doc: &Document, node: NodeId) -> bool {
    doc.is_html_element(node, &atoms::SCRIPT)
}

/// Whether "prepare the script element" would reach step 11 ("set el's
/// already started to true") for the connected `script`: it has a `src`
/// attribute or child text (step 6) and its type is a classic, module or
/// import map script (steps 8–9, decided by the page's script loading).
fn would_start(doc: &Document, script: NodeId) -> bool {
    let Some(e) = doc.element(script) else {
        return false;
    };
    let has_source = e.has_attr(&atoms::SRC)
        || doc
            .children(script)
            .any(|c| doc.text(c).is_some_and(|t| !t.is_empty()));
    if !has_source {
        return false;
    }
    crate::script::loading::is_startable_type(
        e.get_attr(&atoms::TYPE),
        e.get_attr(&Atom::from("language")),
    )
}

/// Whether `parent` is in the tree of a document script created (where
/// insertions connect nodes to a document without a browsing context).
/// A node in a document's tree has that document as its node document, and
/// whether its root is a document is a bit the tree keeps: O(1).
fn in_script_document(doc: &Document, parent: NodeId) -> bool {
    doc.node_document(parent) != doc.root() && doc.in_document_tree(parent)
}

/// The script elements in the subtrees of `roots` that preparing would
/// mark already started.
fn starting_scripts(doc: &Document, roots: &[NodeId]) -> Vec<NodeId> {
    roots
        .iter()
        .flat_map(|&r| doc.descendants(r))
        .filter(|&n| is_script(doc, n) && would_start(doc, n))
        .collect()
}

/// The script elements that inserting `node` into `parent` will connect
/// to a document script created (a fragment's children's subtrees, or
/// `node`'s own), when the insertion is valid: preparing them there marks
/// them already started and then stops, scripting being disabled in a
/// document without a browsing context (steps 11 and 14). For bindings
/// that report insertions before making them ([`super::adopt_into`]).
pub(super) fn started_by_insertion(doc: &Document, node: NodeId, parent: NodeId) -> Vec<NodeId> {
    if !in_script_document(doc, parent)
        || doc
            .ensure_pre_insertion_validity(node, parent, None)
            .is_err()
    {
        return Vec::new();
    }
    starting_scripts(doc, &[node])
}

/// [`started_by_insertion`] after the fact: the script elements that the
/// insertion of `inserted` into `parent` connected to a document script
/// created.
pub(super) fn started_by_inserted(
    doc: &Document,
    parent: NodeId,
    inserted: &[NodeId],
) -> Vec<NodeId> {
    if !in_script_document(doc, parent) {
        return Vec::new();
    }
    starting_scripts(doc, inserted)
}

/// The script elements of the copy `clone` of `original` (a deep copy
/// when `deep`, template contents included) whose originals are already
/// started (`started`: the element's real flag): the cloning steps copy
/// the flag (HTML §4.12.1), so a script the fragment parser created
/// (`innerHTML`), or one that ran and was removed, does not run when its
/// copy is inserted.
pub(super) fn started_in_clone(
    doc: &Document,
    original: NodeId,
    clone: NodeId,
    deep: bool,
    started: impl Fn(NodeId) -> bool,
) -> Vec<NodeId> {
    let started = |n: NodeId| is_script(doc, n) && started(n);
    if !deep {
        return if started(original) {
            vec![clone]
        } else {
            Vec::new()
        };
    }
    // The copy has the original's shape, template contents too (HTML
    // §4.12.3 cloning steps), so the two walk in step.
    let mut copies = Vec::new();
    let mut pairs = vec![(original, clone)];
    while let Some((from, to)) = pairs.pop() {
        for (o, c) in doc.descendants(from).zip(doc.descendants(to)) {
            if started(o) {
                copies.push(c);
            }
            if let (Some(oc), Some(cc)) = (doc.template_contents(o), doc.template_contents(c)) {
                pairs.push((oc, cc));
            }
        }
    }
    copies
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_dom::document::DocumentInfo;

    fn script(doc: &mut Document, attrs: &[(&str, &str)], text: &str) -> NodeId {
        let s = doc.create_html_element("script", attrs);
        if !text.is_empty() {
            let t = doc.create_text(text);
            doc.append_child(s, t).unwrap();
        }
        s
    }

    #[test]
    fn script_types_that_start() {
        let mut doc = Document::new();
        type Case = (&'static [(&'static str, &'static str)], &'static str, bool);
        let cases: &[Case] = &[
            (&[], "x", true),
            (&[], "", false),
            (&[("src", "a.js")], "", true),
            (&[("type", "")], "x", true),
            (&[("type", " TEXT/JavaScript ")], "x", true),
            (&[("type", "module")], "x", true),
            (&[("type", "importmap")], "x", true),
            (&[("type", "text/template")], "x", false),
            (&[("language", "JavaScript")], "x", true),
            (&[("language", "vbscript")], "x", false),
            (&[("language", "")], "x", true),
        ];
        for (attrs, text, expected) in cases {
            let s = script(&mut doc, attrs, text);
            assert_eq!(would_start(&doc, s), *expected, "{attrs:?} {text:?}");
        }
    }

    #[test]
    fn only_insertions_into_script_documents_start_scripts() {
        let mut doc = Document::new();
        let html = doc.create_html_element("html", &[]);
        doc.append_child(doc.root(), html).unwrap();
        let other = doc.create_document(DocumentInfo::default());
        let other_html = doc.create_element_in(other, "html").unwrap();
        doc.append_child(other, other_html).unwrap();
        let s = script(&mut doc, &[], "x = 1");
        assert!(started_by_insertion(&doc, s, html).is_empty());
        assert_eq!(started_by_insertion(&doc, s, other_html), vec![s]);
        // A disconnected parent in the other document connects nothing.
        let detached = doc.create_element_in(other, "div").unwrap();
        assert!(started_by_insertion(&doc, s, detached).is_empty());
        // An invalid insertion marks nothing.
        assert!(started_by_insertion(&doc, other_html, s).is_empty());
        // After the fact: the inserted subtrees' scripts.
        let wrapper = doc.create_element_in(other, "div").unwrap();
        doc.append_child(wrapper, s).unwrap();
        doc.append_child(other_html, wrapper).unwrap();
        assert_eq!(started_by_inserted(&doc, other_html, &[wrapper]), vec![s]);
        assert!(started_by_inserted(&doc, html, &[wrapper]).is_empty());
    }
}
