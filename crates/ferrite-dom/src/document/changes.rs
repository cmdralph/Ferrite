//! What changed where, for caches over part of the arena.
//!
//! [`Document::generation`] changes on every mutation anywhere in the
//! arena, so a cache keyed on it (a live collection) is thrown away by
//! changes it cannot see: an attribute it does not read, a node in
//! another document. This module keeps narrower stamps, all values of the
//! generation counter (so a later change always has a larger stamp):
//!
//! - per document, [`ChangeStamps`]: when its tree, its elements'
//!   attributes, or the `class`/`id`/`name` attributes in particular last
//!   changed;
//! - per node, when its child list last changed
//!   ([`Document::children_changed`]).
//!
//! It also keeps each node's "connected" bit (its root is a Document),
//! updated over the moved subtree only when an insertion or removal
//! changes it, so [`Document::is_connected`] is O(1).

use std::collections::HashMap;

use super::Document;
use crate::atom::{Atom, atoms};
use crate::node::{Namespace, NodeId};

/// When the nodes of one document (the nodes whose node document it is,
/// connected or not) last changed, by kind of change. Each field is the
/// [`Document::generation`] of the latest such change, 0 if none yet. A
/// cache over a document's nodes is valid while the fields it depends on
/// are unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChangeStamps {
    /// A node inserted or removed, a subtree adopted into or out of the
    /// document, or the document's mode changed: anything that changes
    /// which nodes a tree holds, or how names and classes match in it.
    pub tree: u64,
    /// Any attribute or state of one of its elements.
    pub elements: u64,
    /// The `class` attribute (no namespace) of one of its elements.
    pub class: u64,
    /// The `id` attribute (no namespace) of one of its elements.
    pub id: u64,
    /// The `name` attribute (no namespace) of one of its elements.
    pub name: u64,
}

impl ChangeStamps {
    /// Every kind of change at `at`.
    fn all(at: u64) -> Self {
        Self {
            tree: at,
            elements: at,
            class: at,
            id: at,
            name: at,
        }
    }
}

/// A kind of change to record.
pub(super) enum Change<'a> {
    /// See [`ChangeStamps::tree`].
    Tree,
    /// The attribute `(namespace, local)` of an element.
    Attribute(&'a Namespace, &'a Atom),
    /// Any of an element's attributes or its state.
    Element,
    /// Everything at once.
    All,
}

/// The per-document stamps.
#[derive(Clone, Debug, Default)]
pub(super) struct Changes {
    /// The arena root's.
    root: ChangeStamps,
    /// The other documents'.
    others: HashMap<NodeId, ChangeStamps>,
}

impl Document {
    /// The latest changes to the nodes whose node document is `document`
    /// (see [`ChangeStamps`]). Changes to other documents' nodes leave
    /// them alone.
    pub fn changes(&self, document: NodeId) -> ChangeStamps {
        if document == self.root() {
            return self.changes.root;
        }
        self.changes
            .others
            .get(&document)
            .copied()
            .unwrap_or_default()
    }

    /// The [`Document::generation`] at which `id`'s child list last
    /// changed (0 if never): what `childNodes` and `children` depend on.
    pub fn children_changed(&self, id: NodeId) -> u64 {
        self.get(id).map_or(0, |n| n.children_changed)
    }

    /// Record `change` to `node` (in its node document's stamps), with a
    /// fresh generation.
    pub(super) fn record_change(&mut self, node: NodeId, change: Change<'_>) {
        let document = self.node_document(node);
        self.record_document_change(document, change);
    }

    /// Record `change` to the nodes of `document`.
    pub(super) fn record_document_change(&mut self, document: NodeId, change: Change<'_>) {
        self.bump();
        let at = self.generation;
        let stamps = if document == self.root() {
            &mut self.changes.root
        } else {
            self.changes.others.entry(document).or_default()
        };
        match change {
            Change::Tree => stamps.tree = at,
            Change::Attribute(ns, local) => {
                stamps.elements = at;
                if *ns == Namespace::None {
                    if *local == atoms::CLASS {
                        stamps.class = at;
                    } else if *local == atoms::ID {
                        stamps.id = at;
                    } else if *local == atoms::NAME {
                        stamps.name = at;
                    }
                }
            }
            Change::Element => {
                let tree = stamps.tree;
                *stamps = ChangeStamps::all(at);
                stamps.tree = tree;
            }
            Change::All => *stamps = ChangeStamps::all(at),
        }
    }

    /// Record that `parent`'s child list changed: in the parent itself and
    /// as a tree change of its document.
    pub(super) fn record_child_list_change(&mut self, parent: NodeId) {
        self.record_change(parent, Change::Tree);
        let at = self.generation;
        if let Some(p) = self.nodes.get_mut(parent.index()) {
            p.children_changed = at;
        }
    }

    /// Whether `id`'s root is a Document node (DOM §4.2.1 "connected";
    /// there are no shadow trees), in any document. O(1).
    pub fn in_document_tree(&self, id: NodeId) -> bool {
        self.get(id).is_some_and(|n| n.in_document)
    }

    /// Give `id` and its descendants (not template contents, which are
    /// never connected) the connected bit `value`. Iterative; O(subtree).
    pub(super) fn set_subtree_in_document(&mut self, id: NodeId, value: bool) {
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let Some(node) = self.nodes.get_mut(n.index()) else {
                continue;
            };
            node.in_document = value;
            let mut child = node.first_child;
            while let Some(c) = child {
                stack.push(c);
                child = self.nodes.get(c.index()).and_then(|k| k.next_sibling);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Document;
    use crate::atom::{Atom, atoms};
    use crate::document::DocumentInfo;
    use crate::node::QualName;

    #[test]
    fn stamps_follow_the_kind_of_change_and_the_document() {
        let mut d = Document::new();
        let root = d.root();
        let other = d.create_document(DocumentInfo::default());
        let div = d.create_html_element("div", &[]);
        let span = d.create_html_element("span", &[]);
        let before = d.changes(root);
        d.append_child(div, span).unwrap();
        let after = d.changes(root);
        assert!(after.tree > before.tree);
        assert_eq!(after.class, before.class);
        assert_eq!(d.children_changed(div), after.tree);
        assert_eq!(d.children_changed(span), 0);
        // An attribute other filters do not read moves only `elements`.
        d.set_attribute(span, QualName::attr(Atom::from("data-x")), "1".into());
        let attr = d.changes(root);
        assert!(attr.elements > after.elements);
        assert_eq!(
            (attr.tree, attr.class, attr.id),
            (after.tree, after.class, after.id)
        );
        d.set_attribute(span, QualName::attr(atoms::CLASS), "c".into());
        assert!(d.changes(root).class > attr.class);
        // Changes in another document leave this one's stamps alone.
        let mine = d.changes(root);
        let p = d.create_element_in(other, "p").unwrap();
        let b = d.create_element_in(other, "b").unwrap();
        d.append_child(p, b).unwrap();
        d.set_attribute(b, QualName::attr(atoms::ID), "x".into());
        assert_eq!(d.changes(root), mine);
        assert!(d.changes(other).id > mine.id);
        // Adoption is a tree change of the new document (the old one's
        // caches cannot see a parentless subtree).
        d.adopt_node(div, other);
        assert_eq!(d.changes(root), mine);
        assert!(d.changes(other).tree > mine.tree);
        // Taking a node out of its parent is a change of the old one.
        d.adopt_node(span, root);
        assert!(d.changes(other).tree > mine.tree);
        assert!(d.children_changed(div) > after.tree);
    }

    #[test]
    fn connected_bit_follows_insertion_and_removal() {
        let mut d = Document::new();
        let html = d.create_html_element("html", &[]);
        let div = d.create_html_element("div", &[]);
        let span = d.create_html_element("span", &[]);
        let t = d.create_html_element("template", &[]);
        let inner = d.create_html_element("b", &[]);
        d.append_child(div, span).unwrap();
        d.append_child(span, t).unwrap();
        d.append_child(d.template_contents(t).unwrap(), inner)
            .unwrap();
        assert!(d.in_document_tree(d.root()));
        assert!(!d.is_connected(span));
        d.append_child(d.root(), html).unwrap();
        d.append_child(html, div).unwrap();
        assert!(d.is_connected(span) && d.is_connected(t));
        assert!(
            !d.is_connected(inner),
            "template contents are never connected"
        );
        d.detach(div);
        assert!(!d.is_connected(span) && !d.is_connected(t));
        // A document script created: connected to it, not to the page.
        let other = d.create_document(DocumentInfo::default());
        d.append_child(other, div).unwrap();
        assert!(d.in_document_tree(span) && !d.is_connected(span));
        let copy = d.clone_node(other, true);
        let copied_span = d.descendants(copy).nth(2).unwrap();
        assert!(d.in_document_tree(copied_span));
        let detached_copy = d.clone_node(div, true);
        assert!(!d.in_document_tree(detached_copy));
    }
}
