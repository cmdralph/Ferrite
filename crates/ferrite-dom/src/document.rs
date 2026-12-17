//! The node arena and tree mutation (DOM §4.2.3 "mutation algorithms", minus
//! scripting-visible side effects which `ferrite-script` layers on top).
//!
//! The arena's root is the document the engine loaded. Script can create
//! more documents (`document.implementation.createHTMLDocument()`, `new
//! Document()`): they are further Document nodes in the same arena, so
//! node ids and script wrappers stay valid when nodes move between
//! documents ([`owners`]). Lookups by `id` and `name` attribute value go
//! through an exact index ([`attr_index`]).

mod attr_index;
mod changes;
pub mod observers;
mod owners;

pub use changes::ChangeStamps;
pub use owners::DocumentInfo;

use std::num::NonZeroU32;

use crate::atom::{Atom, atoms};
use crate::mutation::{Journal, Mutation};
use crate::node::{
    Attribute, DoctypeData, ElementData, Namespace, Node, NodeData, NodeFlags, NodeId, QualName,
    QuirksMode,
};

/// Above this many elements with the id inside the root,
/// [`Document::get_element_by_id`] walks the tree rather than ordering
/// them (each comparison costs a walk to their common ancestor).
const MAX_ID_CANDIDATES: usize = 8;

/// The length in bytes that a Text node can reach by text that is added to
/// it: a string that scripts can read (2^29 - 24 UTF-16 code units, of which
/// UTF-8 needs at least as many bytes). One allocation stays bounded by it,
/// however often a page writes (`document.write`).
pub const MAX_TEXT_BYTES: usize = (1 << 29) - 24;

/// A document and every node it owns (including detached nodes, `<template>`
/// contents and fragments). Nodes are never freed individually; dropping the
/// document frees them all.
#[derive(Clone, Debug)]
pub struct Document {
    nodes: Vec<Node>,
    quirks_mode: QuirksMode,
    /// Incremented on every mutation; cheap "did anything change" check.
    generation: u64,
    /// Incremented by tree changes only (a node inserted, removed or moved
    /// between documents): what a filter over element names in a subtree
    /// depends on. Attribute and text changes leave it alone.
    tree_generation: u64,
    /// Incremented whenever a node is removed from a parent: the only
    /// mutation that can change the root of a node whose root is a Document
    /// or DocumentFragment (which never gain a parent).
    detach_count: u64,
    /// The document's URL (DOM §4.5 "URL"), set by the engine. `None` for
    /// documents not created by navigation (fragments, tests).
    pub url: Option<std::sync::Arc<str>>,
    /// The document base URL (HTML §2.4.1: the first `<base href>` resolved
    /// against the URL, else the URL), kept up to date by the engine. Used
    /// to resolve URLs in presentational hints and inline styles.
    pub base_url: Option<std::sync::Arc<str>>,
    /// HTML or XML document (DOM §4.5 "type"). Selectors, attribute-name
    /// matching and the HTML-only rendering rules apply their HTML-document
    /// behaviour only to HTML documents.
    pub kind: DocumentKind,
    /// The document's content type (DOM §4.5 "content type"), set by the
    /// engine. `None` means the default for [`Self::kind`]: `text/html` for
    /// HTML documents, `application/xml` for XML documents. Only
    /// `application/xhtml+xml` changes DOM behaviour (`createElement`
    /// creates HTML-namespace elements in it, DOM §4.5).
    pub content_type: Option<std::sync::Arc<str>>,
    /// The mutation journal (see [`crate::mutation`]).
    pub(crate) journal: Journal,
    /// `MutationObserver` registrations and queues ([`observers`]).
    pub(crate) observers: observers::Observers,
    /// Node documents and the documents script created ([`owners`]).
    owners: owners::Owners,
    /// Elements by `id` and `name` attribute value ([`attr_index`]).
    attr_index: attr_index::AttrIndex,
    /// What changed in which document ([`changes`]).
    changes: changes::Changes,
}

/// DOM §4.5: a document's type is "xml" or "html".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DocumentKind {
    /// Created by the HTML parser (or `about:blank`).
    #[default]
    Html,
    /// Created by the XML parser (`application/xhtml+xml`, `image/svg+xml`,
    /// generic XML).
    Xml,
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
            tree_generation: 0,
            detach_count: 0,
            url: None,
            base_url: None,
            kind: DocumentKind::Html,
            content_type: None,
            journal: Journal::default(),
            observers: observers::Observers::default(),
            owners: owners::Owners::default(),
            attr_index: attr_index::AttrIndex::default(),
            changes: changes::Changes::default(),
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
        self.record_document_change(self.root(), changes::Change::All);
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The tree generation: changes when a node is inserted, removed or
    /// adopted into another document, and on nothing else. Results that
    /// depend only on the tree's shape and element names (child lists,
    /// `getElementsByTagName`) stay valid while it is unchanged.
    pub fn tree_generation(&self) -> u64 {
        self.tree_generation
    }

    #[inline]
    fn bump_tree(&mut self) {
        self.tree_generation = self.tree_generation.wrapping_add(1);
    }

    /// How many times a node has been removed from its parent. While it is
    /// unchanged, no node whose root is the Document or a DocumentFragment
    /// has changed root, so callers can memoize such roots.
    pub fn detach_count(&self) -> u64 {
        self.detach_count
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
        let id = NodeId(NonZeroU32::new(n).unwrap_or(NonZeroU32::MAX));
        if let Some(e) = self.nodes.last().and_then(Node::as_element) {
            self.attr_index.add_element(id, e);
        }
        id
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
            self.attach_template_contents(id);
        }
        id
    }

    /// Create the template contents fragment of the template element `id`
    /// (HTML §4.12.3: its host is the template, its node document the
    /// template's node document's template contents owner document).
    fn attach_template_contents(&mut self, id: NodeId) -> NodeId {
        let frag = self.alloc(NodeData::DocumentFragment);
        if let Some(f) = self.nodes.get_mut(frag.index()) {
            f.host = Some(id);
        }
        let owner = self.template_contents_owner(self.node_document(id));
        self.set_subtree_owner(frag, owner);
        if let Some(e) = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)
        {
            e.template_contents = Some(frag);
        }
        frag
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

    /// Mutable node access, for flags. Attribute changes go through
    /// [`Self::element_mut`] or [`Self::set_attribute`], which keep the
    /// `id`/`name` index current.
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

    /// Add `attrs` to element `id`, none of which it has yet (the HTML
    /// tree builder's "add the attribute if it is not already present" for
    /// `html` and `body` start tags). Unlike [`Self::element_mut`], the
    /// `id`/`name` index is updated from `attrs` alone, so the cost does not
    /// grow with the element's attribute count: a hostile document that
    /// merges attributes onto one element thousands of times stays linear.
    pub fn append_new_attributes(&mut self, id: NodeId, attrs: Vec<Attribute>) {
        if attrs.is_empty() || !self.is_element(id) {
            return;
        }
        self.mark_dirty(id, NodeFlags::STYLE_DIRTY | NodeFlags::CONTENT_DIRTY);
        self.record_change(id, changes::Change::Element);
        self.settle_attr_index();
        for attr in &attrs {
            if attr.name.ns == Namespace::None {
                self.attr_index
                    .attribute_changed(id, &attr.name.local, None, Some(&attr.value));
            }
        }
        // DOM §4.9 "append an attribute" queues a mutation record per
        // attribute (consumers such as event handler content attributes
        // need the parser's merges too).
        let names: Vec<QualName> = if self.journal.accepts() || self.observers.queuing() {
            attrs.iter().map(|a| a.name.clone()).collect()
        } else {
            Vec::new()
        };
        if let Some(element) = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)
        {
            element.append_new_attrs(attrs);
        }
        for name in names {
            self.record_attribute(id, name, None);
        }
    }

    /// Mutable element access; marks the node style-dirty (attributes may
    /// change, so the element is re-indexed by `id` and `name` on the next
    /// lookup).
    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        self.mark_dirty(id, NodeFlags::STYLE_DIRTY | NodeFlags::CONTENT_DIRTY);
        if self.is_element(id) {
            self.record_change(id, changes::Change::Element);
        }
        self.settle_attr_index();
        let element = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)?;
        self.attr_index.suspect(id, element);
        Some(element)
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

    /// True if `ancestor` is a host-including inclusive ancestor of `node`
    /// (DOM §4.8): an inclusive ancestor, or one of the host of `node`'s
    /// root (a template contents fragment's template), recursively.
    pub fn is_host_including_inclusive_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut cur = Some(node);
        // Parent and host links form a forest (insertion refuses cycles);
        // the bound only guards against a corrupted arena looping forever.
        for _ in 0..=self.nodes.len() {
            let Some(n) = cur else {
                return false;
            };
            if n == ancestor {
                return true;
            }
            let Some(node) = self.nodes.get(n.index()) else {
                return false;
            };
            cur = node.parent.or(node.host);
        }
        false
    }

    /// True if the node is connected to the document root (its root is
    /// the arena's root Document). O(1).
    pub fn is_connected(&self, id: NodeId) -> bool {
        self.in_document_tree(id) && self.node_document(id) == self.root()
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

    /// First child of the document element that is an HTML `body` element:
    /// unlike [`Document::body`] a `frameset` does not count. The element
    /// whose overflow and background CSS may propagate to the viewport
    /// (CSS Overflow 3 §3.3, CSS Backgrounds 3 §2.11.2).
    pub fn body_child(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.element_children(html)
            .find(|&c| self.is_html_element(c, &atoms::BODY))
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

    /// First element in tree order with the given id attribute among the
    /// inclusive descendants of `root` (DOM §4.2.4 `getElementById()`).
    ///
    /// Answered from the attribute index: the elements with that id are
    /// filtered by tree (O(1) each when `root` is a Document, else an
    /// ancestor walk) and, when several remain, ordered. Past
    /// [`MAX_ID_CANDIDATES`] of them it walks `root`'s subtree instead.
    pub fn get_element_by_id(&self, root: NodeId, id: &str) -> Option<NodeId> {
        let root_is_document = self.is_document(root);
        let mut found: Vec<NodeId> = Vec::new();
        for candidate in self.elements_with_id(id) {
            let inside = if root_is_document {
                self.in_document_tree(candidate) && self.node_document(candidate) == root
            } else {
                self.is_inclusive_ancestor(root, candidate)
            };
            if !inside {
                continue;
            }
            if found.len() == MAX_ID_CANDIDATES {
                return self.descendants(root).find(|&n| {
                    self.element(n)
                        .and_then(|e| e.id.as_ref())
                        .is_some_and(|i| i.as_str() == id)
                });
            }
            found.push(candidate);
        }
        found.into_iter().reduce(|first, other| {
            let position = self.compare_document_position(first, other);
            if position & crate::tree::DOCUMENT_POSITION_PRECEDING != 0 {
                other
            } else {
                first
            }
        })
    }

    // ------------------------------------------------------------------
    // Mutation
    // ------------------------------------------------------------------

    /// Set `flags` on `id` and the matching "descendant dirty" marker on ancestors.
    /// Replace an element's [`ElementState`], returning the previous state
    /// (`None` for non-elements). This does *not* invalidate styles by
    /// itself: the caller passes the old and new state to
    /// `Stylist::invalidate_state_change`, which knows which selectors
    /// depend on which bits (most state changes restyle nothing).
    pub fn set_element_state(
        &mut self,
        id: NodeId,
        state: crate::ElementState,
    ) -> Option<crate::ElementState> {
        // Not `element_mut`: that marks the element style-dirty, which is
        // exactly what state changes must not do unconditionally.
        let element = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)?;
        let old = element.state;
        element.state = state;
        if old != state {
            self.record_change(id, changes::Change::Element);
        }
        Some(old)
    }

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

    /// Clear dirty bits on one node only (O(1); the incremental restyle
    /// clears exactly the nodes it visited). Like [`Self::clear_dirty`],
    /// this is bookkeeping, not a mutation: the generation is unchanged.
    pub fn clear_node_flags(&mut self, id: NodeId, flags: NodeFlags) {
        if let Some(n) = self.nodes.get_mut(id.index()) {
            n.flags.remove(flags);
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

    /// The cycle check of DOM §4.2.3 "ensure pre-insertion validity" step
    /// 2: `child` must not be a host-including inclusive ancestor of
    /// `parent` (so a template can never end up inside its own contents).
    ///
    /// The ancestor walk is O(depth); it is skipped when `child` provably
    /// is an ancestor of nothing but itself: it has no children and hosts no
    /// non-empty template contents. Every node the parser creates is such a
    /// leaf when inserted, so building a deep tree stays linear.
    fn check_insert(&self, parent: NodeId, child: NodeId) -> Result<(), HierarchyError> {
        if matches!(self.node(child).data, NodeData::Document) {
            return Err(HierarchyError::DocumentNode);
        }
        if child == parent {
            return Err(HierarchyError::Cycle);
        }
        let c = self.node(child);
        let leaf = c.first_child.is_none()
            && c.as_element()
                .and_then(|e| e.template_contents)
                .is_none_or(|contents| {
                    contents != parent
                        && self
                            .nodes
                            .get(contents.index())
                            .is_some_and(|f| f.first_child.is_none())
                });
        if !leaf && self.is_host_including_inclusive_ancestor(child, parent) {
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
        // DOM §4.2.3 "remove" steps 15–16: transient registered observers
        // (even with observers suppressed), then the record.
        if self.observers.live() {
            self.observers.add_transients(&self.nodes, parent, child);
        }
        if self.wants_records() {
            self.record(Mutation::ChildList {
                parent,
                added: Vec::new(),
                removed: vec![child],
                prev,
                next,
            });
        }
        self.detach_count = self.detach_count.wrapping_add(1);
        self.bump_tree();
        self.record_child_list_change(parent);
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
        if c.in_document {
            self.set_subtree_in_document(child, false);
        }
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
            // Validate before moving anything, so a refused insertion leaves
            // the fragment intact (DOM §4.2.3 "ensure pre-insertion validity").
            self.check_insert(parent, child)?;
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
        if self.wants_records() {
            self.record(Mutation::ChildList {
                parent,
                added: vec![child],
                removed: Vec::new(),
                prev,
                next: reference,
            });
        }
        self.bump_tree();
        self.record_child_list_change(parent);
        let connected = self.nodes[parent.index()].in_document;
        if self.nodes[child.index()].in_document != connected {
            self.set_subtree_in_document(child, connected);
        }
        // DOM §4.2.3 "insert" step 7.1: the node (with its subtree) is
        // adopted into the parent's node document.
        let document = self.node_document(parent);
        if self.node_document(child) != document {
            self.set_subtree_owner(child, document);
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
    ///
    /// A Text node that would grow beyond [`MAX_TEXT_BYTES`] is left as it
    /// is, and `text` becomes a Text node after it. HTML ("Conformance
    /// classes") allows such limits "to prevent denial of service attacks,
    /// to guard against running out of memory". Nothing is lost, and the
    /// parser goes on as with any other Text node.
    pub fn insert_text_before(
        &mut self,
        parent: NodeId,
        text: &str,
        reference: Option<NodeId>,
    ) -> Result<NodeId, HierarchyError> {
        self.insert_text_up_to(parent, text, reference, MAX_TEXT_BYTES)
    }

    fn insert_text_up_to(
        &mut self,
        parent: NodeId,
        text: &str,
        reference: Option<NodeId>,
        max_bytes: usize,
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
            && let NodeData::Text(t) = &self.nodes[prev.index()].data
            && t.len().saturating_add(text.len()) <= max_bytes
        {
            self.record_character_data(prev, false);
            if let NodeData::Text(t) = &mut self.nodes[prev.index()].data {
                t.push_str(text);
            }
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
        self.record_character_data(id, false);
        match &mut self.nodes[id.index()].data {
            NodeData::Text(t) | NodeData::Comment(t) => *t = value,
            NodeData::ProcessingInstruction { data, .. } => *data = value,
            _ => return,
        }
        self.mark_dirty(id, NodeFlags::CONTENT_DIRTY | NodeFlags::LAYOUT_DIRTY);
    }

    /// Remove all children and insert a single Text node (DOM "string replace all").
    pub fn replace_all_with_text(&mut self, parent: NodeId, text: &str) {
        let removed: Vec<NodeId> = self.children(parent).collect();
        let mut added = Vec::new();
        self.without_recording(|d| {
            for &c in &removed {
                d.detach(c);
            }
            if !text.is_empty() {
                let t = d.create_text(text);
                // Cannot fail: fresh node, parent is not its descendant.
                if d.append_child(parent, t).is_ok() {
                    added.push(t);
                }
            }
        });
        if !added.is_empty() || !removed.is_empty() {
            self.record(Mutation::ChildList {
                parent,
                added,
                removed,
                prev: None,
                next: None,
            });
        }
    }

    /// Set (or add) attribute `name` on element `id`, recording the change
    /// (DOM §4.9 "change an attribute" / "append an attribute"). Returns the
    /// old value; `None` also when `id` is not an element. Matching is on
    /// `(namespace, local name)`. Style invalidation is the caller's: the
    /// engine feeds the journal record to the stylist, which knows which
    /// selectors depend on the attribute.
    pub fn set_attribute(&mut self, id: NodeId, name: QualName, value: String) -> Option<String> {
        self.settle_attr_index();
        let element = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)?;
        let old = if name.ns == Namespace::None {
            element.set_attr(name.local.clone(), value)
        } else {
            element.set_attr_ns(name.clone(), value)
        };
        if name.ns == Namespace::None {
            let new = element.get_attr(&name.local);
            self.attr_index
                .attribute_changed(id, &name.local, old.as_deref(), new);
        }
        self.record_change(id, changes::Change::Attribute(&name.ns, &name.local));
        self.record_attribute(id, name, old.as_deref());
        old
    }

    /// Remove attribute `(ns, local)` from element `id`, recording the
    /// change (DOM §4.9 "remove an attribute"). Returns the removed value.
    pub fn remove_attribute(&mut self, id: NodeId, ns: &Namespace, local: &Atom) -> Option<String> {
        self.settle_attr_index();
        let element = self
            .nodes
            .get_mut(id.index())
            .and_then(Node::as_element_mut)?;
        let pos = element
            .attrs
            .iter()
            .position(|a| &a.name.ns == ns && &a.name.local == local)?;
        let name = element.attrs[pos].name.clone();
        let old = if *ns == Namespace::None {
            element.remove_attr(local)
        } else {
            Some(element.attrs.remove(pos).value)
        };
        if *ns == Namespace::None {
            self.attr_index
                .attribute_changed(id, local, old.as_deref(), None);
        }
        self.record_change(id, changes::Change::Attribute(ns, local));
        self.record_attribute(id, name, old.as_deref());
        old
    }

    /// Deep (or shallow) clone of `id` into a new detached subtree (DOM
    /// §4.4 "clone a node", with the HTML template cloning steps: a deep
    /// clone of a `<template>` also clones its template contents).
    ///
    /// Iterative (an explicit work stack), so script-built trees of any
    /// depth cannot overflow the call stack. Nodes are allocated in tree
    /// order.
    ///
    /// The copy's node document is the original's (a copied Document is
    /// its own node document, with the original's type, content type, URL
    /// and mode).
    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        let copy = self.clone_one(id);
        if deep {
            // (source node, parent of its copy), in pop order.
            let mut work: Vec<(NodeId, NodeId)> = Vec::new();
            self.push_clone_work(id, copy, &mut work);
            while let Some((src, dst_parent)) = work.pop() {
                let c = self.clone_one(src);
                self.append_fresh(dst_parent, c);
                self.push_clone_work(src, c, &mut work);
            }
        }
        let owner = if self.is_document(copy) {
            copy
        } else {
            self.node_document(id)
        };
        if owner != self.root() {
            self.set_subtree_owner(copy, owner);
        }
        copy
    }

    /// Queue the children (and template contents) of `src` for cloning
    /// under `dst`, so they pop in tree order: template contents first, as
    /// in the recursive formulation.
    fn push_clone_work(&self, src: NodeId, dst: NodeId, work: &mut Vec<(NodeId, NodeId)>) {
        let start = work.len();
        if let (Some(from), Some(to)) = (self.template_contents(src), self.template_contents(dst)) {
            work.extend(self.children(from).map(|k| (k, to)));
        }
        work.extend(self.children(src).map(|k| (k, dst)));
        if let Some(pending) = work.get_mut(start..) {
            pending.reverse();
        }
    }

    /// Clone one node (no children): DOM §4.4 "clone a node" steps 2–4.
    /// Elements copy namespace, prefix, local name and the attribute list
    /// in order; doctypes their name, public and system ids; text,
    /// comments and processing instructions their data (and target).
    /// Parser-only bookkeeping (form owner, integration-point flag) is not
    /// copied. A cloned HTML template gets its own, empty, template
    /// contents (HTML §4.12.3 "cloning steps" fill it for deep clones), and
    /// a cloned `<input>` keeps its checkedness and dirty value flag (HTML
    /// §4.10.5 "cloning steps").
    fn clone_one(&mut self, id: NodeId) -> NodeId {
        let data = match &self.node(id).data {
            NodeData::Element(e) => {
                let mut copy = ElementData::new(e.name.clone(), e.attrs.clone());
                if e.name.is_html(&atoms::INPUT) {
                    let keep = crate::ElementState::CHECKED | crate::ElementState::DIRTY_VALUE;
                    copy.state = crate::ElementState(e.state.0 & keep.0);
                }
                NodeData::Element(copy)
            }
            other => other.clone(),
        };
        let is_template = matches!(&data, NodeData::Element(e) if e.name.is_html(&atoms::TEMPLATE));
        let is_document = matches!(data, NodeData::Document);
        let copy = self.alloc(data);
        if is_template {
            self.attach_template_contents(copy);
        }
        if is_document {
            let info = self.document_info(id);
            self.owners.add_document(copy, info);
        }
        copy
    }

    /// Append `child`, a node created by this call chain that has never
    /// been inserted, as the last child of `parent`, a node of the same new
    /// subtree. No validity check is needed: a fresh node is nobody's
    /// ancestor.
    fn append_fresh(&mut self, parent: NodeId, child: NodeId) {
        let prev = self.nodes.get(parent.index()).and_then(|p| p.last_child);
        let connected = self.in_document_tree(parent);
        // The tree shares the parent's node document (template contents
        // copied into a copy's contents belong to its inert document).
        let document = self.node_document(parent);
        if document != self.node_document(child) {
            self.set_subtree_owner(child, document);
        }
        if let Some(c) = self.nodes.get_mut(child.index()) {
            c.parent = Some(parent);
            c.prev_sibling = prev;
            c.next_sibling = None;
            c.in_document = connected;
        }
        match prev.and_then(|p| self.nodes.get_mut(p.index())) {
            Some(p) => p.next_sibling = Some(child),
            None => {
                if let Some(p) = self.nodes.get_mut(parent.index()) {
                    p.first_child = Some(child);
                }
            }
        }
        self.bump_tree();
        self.bump();
        let at = self.generation;
        if let Some(p) = self.nodes.get_mut(parent.index()) {
            p.last_child = Some(child);
            p.children_changed = at;
        }
        self.mark_dirty(parent, NodeFlags::CHILDREN_DIRTY | NodeFlags::STYLE_DIRTY);
        self.mark_dirty(child, NodeFlags::STYLE_DIRTY | NodeFlags::LAYOUT_DIRTY);
    }

    /// The template element hosting the DocumentFragment `id`, if `id` is a
    /// template's contents.
    pub fn fragment_host(&self, id: NodeId) -> Option<NodeId> {
        self.get(id).and_then(Node::host)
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

    /// HTML §13.2.6.1 "insert a character", with a limit for the node.
    #[test]
    fn long_text_goes_on_in_another_node() {
        let mut d = Document::new();
        let root = d.root();
        let p = d.create_html_element("p", &[]);
        d.append_child(root, p).unwrap();
        let first = d.insert_text_up_to(p, "abc", None, 5).unwrap();
        assert_eq!(d.insert_text_up_to(p, "de", None, 5), Ok(first));
        let second = d.insert_text_up_to(p, "f", None, 5).unwrap();
        assert_ne!(second, first);
        // The same in front of a node, where only the last one can grow.
        let b = d.create_html_element("b", &[]);
        d.append_child(p, b).unwrap();
        assert_eq!(
            d.insert_text_up_to(p, "\u{e9}\u{e9}", Some(b), 5),
            Ok(second)
        );
        let third = d
            .insert_text_up_to(p, "longer than five", Some(b), 5)
            .unwrap();
        assert_eq!(d.next_sibling(second), Some(third));
        assert_eq!(d.next_sibling(third), Some(b));
        assert_eq!(d.text(first), Some("abcde"));
        assert_eq!(d.text_content(p), "abcdef\u{e9}\u{e9}longer than five");
    }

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
        assert_eq!(d.body_child(), Some(body));
        let frameset = d.create_html_element("frameset", &[]);
        d.insert_before(html, frameset, Some(body)).unwrap();
        assert_eq!(d.body(), Some(frameset), "document.body takes a frameset");
        assert_eq!(d.body_child(), Some(body), "CSS looks for a body only");
        d.detach(frameset);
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
    fn template_cannot_enter_its_own_contents() {
        let mut d = Document::new();
        let t = d.create_html_element("template", &[]);
        let contents = d.template_contents(t).unwrap();
        assert_eq!(d.fragment_host(contents), Some(t));
        // Directly, and through a nested template's contents.
        assert_eq!(d.append_child(contents, t), Err(HierarchyError::Cycle));
        let inner = d.create_html_element("template", &[]);
        d.append_child(contents, inner).unwrap();
        let inner_contents = d.template_contents(inner).unwrap();
        let div = d.create_html_element("div", &[]);
        d.append_child(inner_contents, div).unwrap();
        assert_eq!(d.append_child(div, t), Err(HierarchyError::Cycle));
        assert_eq!(
            d.append_child(inner_contents, t),
            Err(HierarchyError::Cycle)
        );
        assert!(d.is_host_including_inclusive_ancestor(t, div));
        assert!(!d.is_inclusive_ancestor(t, div));
        // A clone's contents have the clone as their host.
        let c = d.clone_node(t, true);
        let cc = d.template_contents(c).unwrap();
        assert_eq!(d.fragment_host(cc), Some(c));
        assert_eq!(d.append_child(cc, c), Err(HierarchyError::Cycle));
    }

    #[test]
    fn refused_fragment_insertion_moves_nothing() {
        let mut d = Document::new();
        let frag = d.create_fragment();
        let a = d.create_html_element("a", &[]);
        let b = d.create_html_element("b", &[]);
        d.append_child(frag, a).unwrap();
        d.append_child(frag, b).unwrap();
        assert_eq!(d.append_child(b, frag), Err(HierarchyError::Cycle));
        assert_eq!(d.children(frag).collect::<Vec<_>>(), vec![a, b]);
        let div = d.create_html_element("div", &[]);
        d.append_child(div, frag).unwrap();
        assert_eq!(d.children(div).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(d.first_child(frag), None);
    }

    #[test]
    fn deep_insertion_is_linear_and_clone_is_iterative() {
        // Appending below the deepest node used to walk every ancestor.
        let started = std::time::Instant::now();
        let mut d = Document::new();
        let top = d.create_html_element("div", &[]);
        d.append_child(d.root(), top).unwrap();
        let mut cur = top;
        for _ in 0..100_000 {
            let el = d.create_html_element("div", &[("class", "x")]);
            d.append_child(cur, el).unwrap();
            cur = el;
        }
        d.append_text(cur, "leaf").unwrap();
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        // Moving a node with children still checks for cycles.
        assert_eq!(d.append_child(cur, top), Err(HierarchyError::Cycle));
        // Deep clone, text_content and descendants on a tiny stack.
        let (count, text) = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || {
                let copy = d.clone_node(top, true);
                (d.descendants(copy).count(), d.text_content(copy))
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(count, 100_002);
        assert_eq!(text, "leaf");
    }

    #[test]
    fn clone_preserves_order_and_template_contents() {
        let mut d = Document::new();
        let root = d.create_html_element("div", &[("id", "r")]);
        let t = d.create_html_element("template", &[]);
        d.append_child(root, t).unwrap();
        let contents = d.template_contents(t).unwrap();
        d.append_text(contents, "c1").unwrap();
        let span = d.create_html_element("span", &[]);
        d.append_child(contents, span).unwrap();
        d.append_text(span, "c2").unwrap();
        d.append_text(root, "after").unwrap();
        let copy = d.clone_node(root, true);
        assert_eq!(d.element(copy).unwrap().id.as_deref(), Some("r"));
        let kids: Vec<NodeId> = d.children(copy).collect();
        assert_eq!(kids.len(), 2);
        assert_eq!(d.text(kids[1]), Some("after"));
        let tc = d.template_contents(kids[0]).unwrap();
        assert_ne!(tc, contents);
        assert_eq!(d.text_content(tc), "c1c2");
        let shallow = d.clone_node(root, false);
        assert_eq!(d.first_child(shallow), None);
    }

    #[test]
    fn attribute_merging_is_linear() {
        let mut d = Document::new();
        let html = d.create_html_element("html", &[]);
        let first: Vec<Attribute> = (0..50_000)
            .map(|i| Attribute::new(QualName::attr(Atom::from(format!("a{i}"))), "1"))
            .collect();
        let second: Vec<Attribute> = (25_000..75_000)
            .map(|i| Attribute::new(QualName::attr(Atom::from(format!("a{i}"))), "2"))
            .chain([Attribute::new(QualName::attr(atoms::ID), "late")])
            .collect();
        let started = std::time::Instant::now();
        let e = d.element_mut(html).unwrap();
        assert!(e.add_attrs_if_missing(first));
        assert!(e.add_attrs_if_missing(second));
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        assert_eq!(e.attrs.len(), 75_001);
        assert_eq!(e.get_attr(&Atom::from("a30000")), Some("1"));
        assert_eq!(e.id.as_deref(), Some("late"));
        // The id/class caches follow every kind of change.
        e.set_attr(atoms::CLASS, "p q");
        assert!(e.has_class(&Atom::from("q")));
        e.set_attr(Atom::from("title"), "t");
        assert!(e.has_class(&Atom::from("p")));
        e.remove_attr(&atoms::CLASS);
        assert!(!e.has_class(&Atom::from("p")));
        e.set_attr_ns(QualName::attr(atoms::ID), "again");
        assert_eq!(e.id.as_deref(), Some("again"));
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
