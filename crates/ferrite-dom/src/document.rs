//! The node arena and tree mutation (DOM §4.2.3 "mutation algorithms", minus
//! scripting-visible side effects which `ferrite-script` layers on top).

use std::num::NonZeroU32;

use crate::atom::{Atom, atoms};
use crate::node::{
    Attribute, DoctypeData, ElementData, Namespace, Node, NodeData, NodeFlags, NodeId, QualName,
    QuirksMode,
};

/// A document and every node it owns (including detached nodes, `<template>`
/// contents and fragments). Nodes are never freed individually; dropping the
/// document frees them all.
#[derive(Clone, Debug)]
pub struct Document {
    nodes: Vec<Node>,
    quirks_mode: QuirksMode,
    /// Incremented on every mutation; cheap "did anything change" check.
    generation: u64,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// Error for tree operations that would corrupt the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HierarchyError {
    #[error("node would become its own ancestor")]
    Cycle,
    #[error("reference node is not a child of the parent")]
    NotAChild,
    #[error("the document node cannot be inserted")]
    DocumentNode,
}

impl Document {
    /// Create a document containing only the Document node.
    pub fn new() -> Self {
        let mut d = Self {
            nodes: Vec::with_capacity(256),
            quirks_mode: QuirksMode::NoQuirks,
            generation: 0,
        };
        d.alloc(NodeData::Document);
        d
    }

    /// The Document node.
    #[inline]
    pub fn root(&self) -> NodeId {
        NodeId(NonZeroU32::MIN)
    }

    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        self.quirks_mode = mode;
        self.bump();
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[inline]
    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn alloc(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node::new(data));
        // Arena length is bounded far below u32::MAX by memory; saturate defensively.
        let n = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        NodeId(NonZeroU32::new(n).unwrap_or(NonZeroU32::MAX))
    }

    // ------------------------------------------------------------------
    // Creation
    // ------------------------------------------------------------------

    /// Create a detached element. A `<template>` in the HTML namespace gets
    /// its contents fragment created automatically.
    pub fn create_element(&mut self, name: QualName, attrs: Vec<Attribute>) -> NodeId {
        let is_template = name.is_html(&atoms::TEMPLATE);
        let id = self.alloc(NodeData::Element(ElementData::new(name, attrs)));
        if is_template {
            let frag = self.alloc(NodeData::DocumentFragment);
            if let Some(e) = self.nodes[id.index()].as_element_mut() {
                e.template_contents = Some(frag);
            }
        }
        id
    }

    /// Convenience: HTML element with un-namespaced attributes.
    pub fn create_html_element(&mut self, local: &str, attrs: &[(&str, &str)]) -> NodeId {
        let attrs = attrs
            .iter()
            .map(|(k, v)| Attribute::new(QualName::attr(Atom::from(*k)), *v))
            .collect();
        self.create_element(QualName::html(Atom::from(local)), attrs)
    }

    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc(NodeData::Text(text.into()))
    }

    pub fn create_comment(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc(NodeData::Comment(text.into()))
    }

    pub fn create_doctype(
        &mut self,
        name: impl Into<String>,
        public_id: impl Into<String>,
        system_id: impl Into<String>,
    ) -> NodeId {
        self.alloc(NodeData::Doctype(DoctypeData {
            name: name.into(),
            public_id: public_id.into(),
            system_id: system_id.into(),
        }))
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc(NodeData::DocumentFragment)
    }

    pub fn create_processing_instruction(
        &mut self,
        target: impl Into<String>,
        data: impl Into<String>,
    ) -> NodeId {
        self.alloc(NodeData::ProcessingInstruction {
            target: target.into(),
            data: data.into(),
        })
    }

    // ------------------------------------------------------------------
    // Access
    // ------------------------------------------------------------------

    /// Panics only if `id` came from a different document (programming error,
    /// not reachable from web content: ids are only minted by this arena).
    #[inline]
    #[allow(clippy::indexing_slicing)]
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    #[inline]
    #[allow(clippy::indexing_slicing)]
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.bump();
        &mut self.nodes[id.index()]
    }

    /// Fallible lookup for ids that came from outside (e.g. script, IPC).
    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.index())
    }

    pub fn data(&self, id: NodeId) -> &NodeData {
        &self.node(id).data
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        self.node(id).as_element()
    }

    /// Mutable element access; marks the node style-dirty (attributes may change).
    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        self.mark_dirty(id, NodeFlags::STYLE_DIRTY | NodeFlags::CONTENT_DIRTY);
        self.nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        self.node(id).as_text()
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        self.node(id).is_element()
    }

    /// True if `id` is an element in namespace `ns` with local name `local`.
    pub fn is_element_named(&self, id: NodeId, ns: &Namespace, local: &Atom) -> bool {
        self.element(id)
            .is_some_and(|e| &e.name.ns == ns && &e.name.local == local)
    }

    pub fn is_html_element(&self, id: NodeId, local: &Atom) -> bool {
        self.is_element_named(id, &Namespace::Html, local)
    }

    pub fn template_contents(&self, id: NodeId) -> Option<NodeId> {
        self.element(id).and_then(|e| e.template_contents)
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent
    }
    pub fn first_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).first_child
    }
    pub fn last_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).last_child
    }
    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).next_sibling
    }
    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).prev_sibling
    }

    /// Nearest ancestor (exclusive) that is an element.
    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.parent(id).filter(|&p| self.is_element(p))
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            doc: self,
            next: self.first_child(id),
        }
    }

    pub fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.children(id).filter(|&c| self.is_element(c))
    }

    /// Inclusive ancestors, starting with `id`.
    pub fn ancestors(&self, id: NodeId) -> Ancestors<'_> {
        Ancestors {
            doc: self,
            next: Some(id),
        }
    }

    /// Pre-order traversal of `id`'s subtree, including `id`.
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants {
            doc: self,
            root: id,
            next: Some(id),
        }
    }

    /// True if `ancestor` is an inclusive ancestor of `node`.
    pub fn is_inclusive_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        self.ancestors(node).any(|a| a == ancestor)
    }

    /// True if the node is connected to the document root.
    pub fn is_connected(&self, id: NodeId) -> bool {
        self.ancestors(id).last() == Some(self.root())
    }

    /// The `<html>` element (document element), if any.
    pub fn document_element(&self) -> Option<NodeId> {
        self.element_children(self.root()).next()
    }

    /// First `<body>` or `<frameset>` child of the document element (HTML §3.1.3 "the body element").
    pub fn body(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.element_children(html).find(|&c| {
            self.is_html_element(c, &atoms::BODY) || self.is_html_element(c, &atoms::FRAMESET)
        })
    }

    pub fn head(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.element_children(html)
            .find(|&c| self.is_html_element(c, &atoms::HEAD))
    }

    /// Concatenated data of all Text descendants (DOM `textContent` for elements).
    pub fn text_content(&self, id: NodeId) -> String {
        match &self.node(id).data {
            NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
            NodeData::ProcessingInstruction { data, .. } => data.clone(),
            NodeData::Document | NodeData::Doctype(_) => String::new(),
            NodeData::Element(_) | NodeData::DocumentFragment => {
                let mut s = String::new();
                for d in self.descendants(id) {
                    if let NodeData::Text(t) = &self.node(d).data {
                        s.push_str(t);
                    }
                }
                s
            }
        }
    }

    /// First element in tree order with the given id attribute.
    pub fn get_element_by_id(&self, root: NodeId, id: &str) -> Option<NodeId> {
        self.descendants(root).find(|&n| {
            self.element(n)
                .and_then(|e| e.id.as_ref())
                .is_some_and(|i| i.as_str() == id)
        })
    }

    // ------------------------------------------------------------------
    // Mutation
    // ------------------------------------------------------------------

    /// Set `flags` on `id` and the matching "descendant dirty" marker on ancestors.
    pub fn mark_dirty(&mut self, id: NodeId, flags: NodeFlags) {
        self.bump();
        let Some(node) = self.nodes.get_mut(id.index()) else {
            return;
        };
        node.flags.insert(flags);
        let mut up = NodeFlags::default();
        if flags.intersects(NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY) {
            up.insert(NodeFlags::DESCENDANT_STYLE_DIRTY);
        }
        if flags.intersects(
            NodeFlags::LAYOUT_DIRTY
                | NodeFlags::DESCENDANT_LAYOUT_DIRTY
                | NodeFlags::CHILDREN_DIRTY,
        ) {
            up.insert(NodeFlags::DESCENDANT_LAYOUT_DIRTY);
        }
        if up.is_empty() {
            return;
        }
        let mut cur = node.parent;
        while let Some(p) = cur {
            let Some(pn) = self.nodes.get_mut(p.index()) else {
                break;
            };
            if pn.flags.contains(up) {
                break; // already marked up the chain
            }
            pn.flags.insert(up);
            cur = pn.parent;
        }
    }

    /// Clear dirty bits on a whole subtree (after restyle/relayout).
    pub fn clear_dirty(&mut self, root: NodeId, flags: NodeFlags) {
        let ids: Vec<NodeId> = self.descendants(root).collect();
        for id in ids {
            if let Some(n) = self.nodes.get_mut(id.index()) {
                n.flags.remove(flags);
            }
        }
    }

    fn check_insert(&self, parent: NodeId, child: NodeId) -> Result<(), HierarchyError> {
        if child == self.root() {
            return Err(HierarchyError::DocumentNode);
        }
        if self.is_inclusive_ancestor(child, parent) {
            return Err(HierarchyError::Cycle);
        }
        Ok(())
    }

    /// Remove `child` from its parent (no-op if detached).
    pub fn detach(&mut self, child: NodeId) {
        let (parent, prev, next) = {
            let n = self.node(child);
            (n.parent, n.prev_sibling, n.next_sibling)
        };
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.nodes[p.index()].next_sibling = next,
            None => self.nodes[parent.index()].first_child = next,
        }
        match next {
            Some(n) => self.nodes[n.index()].prev_sibling = prev,
            None => self.nodes[parent.index()].last_child = prev,
        }
        let c = &mut self.nodes[child.index()];
        c.parent = None;
        c.prev_sibling = None;
        c.next_sibling = None;
        self.mark_dirty(parent, NodeFlags::CHILDREN_DIRTY | NodeFlags::STYLE_DIRTY);
    }

    /// Insert `child` into `parent` before `reference` (append when `None`).
    /// `child` is first removed from wherever it is. A DocumentFragment
    /// `child` inserts its children instead (DOM §4.2.3 "insert").
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), HierarchyError> {
        if let Some(r) = reference
            && self.parent(r) != Some(parent)
        {
            return Err(HierarchyError::NotAChild);
        }
        if matches!(self.node(child).data, NodeData::DocumentFragment) {
            let kids: Vec<NodeId> = self.children(child).collect();
            for k in kids {
                self.insert_before(parent, k, reference)?;
            }
            return Ok(());
        }
        self.check_insert(parent, child)?;
        // Inserting a node before itself: DOM says reference becomes its next sibling.
        let reference = if reference == Some(child) {
            self.next_sibling(child)
        } else {
            reference
        };
        self.detach(child);
        let prev = match reference {
            Some(r) => self.nodes[r.index()].prev_sibling,
            None => self.nodes[parent.index()].last_child,
        };
        {
            let c = &mut self.nodes[child.index()];
            c.parent = Some(parent);
            c.prev_sibling = prev;
            c.next_sibling = reference;
        }
        match prev {
            Some(p) => self.nodes[p.index()].next_sibling = Some(child),
            None => self.nodes[parent.index()].first_child = Some(child),
        }
        match reference {
            Some(r) => self.nodes[r.index()].prev_sibling = Some(child),
            None => self.nodes[parent.index()].last_child = Some(child),
        }
        self.mark_dirty(parent, NodeFlags::CHILDREN_DIRTY | NodeFlags::STYLE_DIRTY);
        self.mark_dirty(child, NodeFlags::STYLE_DIRTY | NodeFlags::LAYOUT_DIRTY);
        Ok(())
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), HierarchyError> {
        self.insert_before(parent, child, None)
    }

    /// Replace `old` (a child of `parent`) with `new`.
    pub fn replace_child(
        &mut self,
        parent: NodeId,
        new: NodeId,
        old: NodeId,
    ) -> Result<(), HierarchyError> {
        if self.parent(old) != Some(parent) {
            return Err(HierarchyError::NotAChild);
        }
        if new == old {
            return Ok(());
        }
        self.check_insert(parent, new)?;
        let reference = self.next_sibling(old);
        let reference = if reference == Some(new) {
            self.next_sibling(new)
        } else {
            reference
        };
        self.detach(old);
        self.insert_before(parent, new, reference)
    }

    /// Move all children of `from` to the end of `to`, preserving order.
    pub fn reparent_children(&mut self, from: NodeId, to: NodeId) -> Result<(), HierarchyError> {
        while let Some(c) = self.first_child(from) {
            self.append_child(to, c)?;
        }
        Ok(())
    }

    /// Insert text at a position, merging into an adjacent Text node when the
    /// node immediately before the insertion point is Text (HTML §13.2.6.1
    /// "insert a character"). Returns the Text node that received the data.
    pub fn insert_text_before(
        &mut self,
        parent: NodeId,
        text: &str,
        reference: Option<NodeId>,
    ) -> Result<NodeId, HierarchyError> {
        let before = match reference {
            Some(r) => {
                if self.parent(r) != Some(parent) {
                    return Err(HierarchyError::NotAChild);
                }
                self.prev_sibling(r)
            }
            None => self.last_child(parent),
        };
        if let Some(prev) = before
            && let NodeData::Text(t) = &mut self.nodes[prev.index()].data
        {
            t.push_str(text);
            self.mark_dirty(prev, NodeFlags::CONTENT_DIRTY | NodeFlags::LAYOUT_DIRTY);
            return Ok(prev);
        }
        let t = self.create_text(text);
        self.insert_before(parent, t, reference)?;
        Ok(t)
    }

    pub fn append_text(&mut self, parent: NodeId, text: &str) -> Result<NodeId, HierarchyError> {
        self.insert_text_before(parent, text, None)
    }

    /// Replace the data of a Text/Comment/PI node.
    pub fn set_character_data(&mut self, id: NodeId, value: String) {
        match &mut self.nodes[id.index()].data {
            NodeData::Text(t) | NodeData::Comment(t) => *t = value,
            NodeData::ProcessingInstruction { data, .. } => *data = value,
            _ => return,
        }
        self.mark_dirty(id, NodeFlags::CONTENT_DIRTY | NodeFlags::LAYOUT_DIRTY);
    }

    /// Remove all children and insert a single Text node (DOM "string replace all").
    pub fn replace_all_with_text(&mut self, parent: NodeId, text: &str) {
        while let Some(c) = self.first_child(parent) {
            self.detach(c);
        }
        if !text.is_empty() {
            let t = self.create_text(text);
            // Cannot fail: fresh node, parent is not its descendant.
            let _ = self.append_child(parent, t);
        }
    }

    /// Deep (or shallow) clone of `id` into a new detached subtree (DOM "clone a node").
    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        let data = match &self.node(id).data {
            NodeData::Element(e) => {
                NodeData::Element(ElementData::new(e.name.clone(), e.attrs.clone()))
            }
            other => other.clone(),
        };
        let is_template = matches!(&data, NodeData::Element(e) if e.name.is_html(&atoms::TEMPLATE));
        let copy = self.alloc(data);
        if is_template {
            let frag = self.alloc(NodeData::DocumentFragment);
            if let Some(e) = self.nodes[copy.index()].as_element_mut() {
                e.template_contents = Some(frag);
            }
            if deep && let Some(src) = self.template_contents(id) {
                let kids: Vec<NodeId> = self.children(src).collect();
                for k in kids {
                    let kc = self.clone_node(k, true);
                    let _ = self.append_child(frag, kc);
                }
            }
        }
        if deep {
            let kids: Vec<NodeId> = self.children(id).collect();
            for k in kids {
                let kc = self.clone_node(k, true);
                let _ = self.append_child(copy, kc);
            }
        }
        copy
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.doc.next_sibling(cur);
        Some(cur)
    }
}

pub struct Ancestors<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Ancestors<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.doc.parent(cur);
        Some(cur)
    }
}

pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = if let Some(c) = self.doc.first_child(cur) {
            Some(c)
        } else {
            let mut n = cur;
            loop {
                if n == self.root {
                    break None;
                }
                if let Some(s) = self.doc.next_sibling(n) {
                    break Some(s);
                }
                match self.doc.parent(n) {
                    Some(p) => n = p,
                    None => break None,
                }
            }
        };
        Some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_detach_and_iterate() {
        let mut d = Document::new();
        let html = d.create_html_element("html", &[]);
        let body = d.create_html_element("body", &[("class", "a  b")]);
        d.append_child(d.root(), html).unwrap();
        d.append_child(html, body).unwrap();
        let t1 = d.append_text(body, "hello").unwrap();
        let t2 = d.append_text(body, " world").unwrap();
        assert_eq!(t1, t2, "adjacent text merges");
        assert_eq!(d.text_content(html), "hello world");
        assert_eq!(d.body(), Some(body));
        assert!(d.element(body).unwrap().has_class(&Atom::from("b")));
        let div = d.create_html_element("div", &[]);
        d.insert_before(body, div, Some(t1)).unwrap();
        assert_eq!(d.children(body).collect::<Vec<_>>(), vec![div, t1]);
        assert_eq!(d.descendants(d.root()).count(), 5);
        assert_eq!(d.append_child(div, html), Err(HierarchyError::Cycle));
        d.detach(div);
        assert_eq!(d.children(body).collect::<Vec<_>>(), vec![t1]);
        assert!(!d.is_connected(div));
    }

    #[test]
    fn template_gets_contents() {
        let mut d = Document::new();
        let t = d.create_html_element("template", &[]);
        assert!(d.template_contents(t).is_some());
        let c = d.clone_node(t, true);
        assert_ne!(d.template_contents(c), d.template_contents(t));
    }

    #[test]
    fn dirty_propagates() {
        let mut d = Document::new();
        let a = d.create_html_element("div", &[]);
        let b = d.create_html_element("div", &[]);
        d.append_child(d.root(), a).unwrap();
        d.append_child(a, b).unwrap();
        d.clear_dirty(d.root(), NodeFlags(u16::MAX));
        d.mark_dirty(b, NodeFlags::STYLE_DIRTY);
        assert!(d.node(a).flags.contains(NodeFlags::DESCENDANT_STYLE_DIRTY));
        assert!(
            d.node(d.root())
                .flags
                .contains(NodeFlags::DESCENDANT_STYLE_DIRTY)
        );
    }
}
