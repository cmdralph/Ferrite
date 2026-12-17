//! The spec-level mutation algorithms (DOM §4.2.3, §4.2.6–§4.2.8, §4.4, §4.10, §4.11), with validity
//! checks, DOMException errors and spec-shaped mutation records.
//!
//! These are what script-visible methods (`appendChild`, `insertBefore`,
//! `replaceChild`, `append()`, `textContent`, `data`, `splitText`, …)
//! call. They are layered on the primitives in [`crate::document`]: each
//! primitive step runs with recording suspended
//! ([`Document::without_recording`], DOM's "suppress observers flag") and
//! the algorithm records the combined [`Mutation::ChildList`] that DOM §4.3.2
//! "queue a tree mutation record" would queue. Removing a moved node from
//! its old parent ("adopt", DOM §4.5) records its own removal record first,
//! as in the specification.
//!
//! Everything here is iterative: script-built trees can be arbitrarily
//! deep.

use std::collections::HashSet;

use crate::document::{Document, MAX_TEXT_BYTES};
use crate::error::DomError;
use crate::mutation::Mutation;
use crate::node::{Attribute, Namespace, NodeData, NodeId};

/// `Node.DOCUMENT_POSITION_DISCONNECTED` (DOM §4.4).
pub const DOCUMENT_POSITION_DISCONNECTED: u16 = 0x01;
/// `Node.DOCUMENT_POSITION_PRECEDING` (DOM §4.4).
pub const DOCUMENT_POSITION_PRECEDING: u16 = 0x02;
/// `Node.DOCUMENT_POSITION_FOLLOWING` (DOM §4.4).
pub const DOCUMENT_POSITION_FOLLOWING: u16 = 0x04;
/// `Node.DOCUMENT_POSITION_CONTAINS` (DOM §4.4).
pub const DOCUMENT_POSITION_CONTAINS: u16 = 0x08;
/// `Node.DOCUMENT_POSITION_CONTAINED_BY` (DOM §4.4).
pub const DOCUMENT_POSITION_CONTAINED_BY: u16 = 0x10;
/// `Node.DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC` (DOM §4.4).
pub const DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: u16 = 0x20;

/// Above this many attributes, [`Document::is_equal_node`] compares
/// attribute lists through a hash set instead of pairwise.
const PAIRWISE_ATTR_EQUAL_LIMIT: usize = 16;

/// An argument of the ParentNode/ChildNode methods (`append()`,
/// `before()`, …): `(Node or DOMString)` (DOM §4.2.6, §4.2.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeOrString {
    Node(NodeId),
    /// Becomes a new Text node ("convert nodes into a node" step 1).
    String(String),
}

/// The `where` argument of `insertAdjacentElement()`/`insertAdjacentText()`
/// (DOM §4.9 "insert adjacent").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdjacentPosition {
    BeforeBegin,
    AfterBegin,
    BeforeEnd,
    AfterEnd,
}

impl AdjacentPosition {
    /// Match `where` ASCII case-insensitively; anything else is a
    /// SyntaxError (DOM §4.9 "insert adjacent", last step).
    pub fn parse(where_: &str) -> Result<AdjacentPosition, DomError> {
        const NAMES: [(&str, AdjacentPosition); 4] = [
            ("beforebegin", AdjacentPosition::BeforeBegin),
            ("afterbegin", AdjacentPosition::AfterBegin),
            ("beforeend", AdjacentPosition::BeforeEnd),
            ("afterend", AdjacentPosition::AfterEnd),
        ];
        NAMES
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(where_))
            .map(|&(_, p)| p)
            .ok_or(DomError::Syntax)
    }
}

fn is_document(d: &NodeData) -> bool {
    matches!(d, NodeData::Document)
}

fn is_fragment(d: &NodeData) -> bool {
    matches!(d, NodeData::DocumentFragment)
}

fn is_doctype(d: &NodeData) -> bool {
    matches!(d, NodeData::Doctype(_))
}

fn is_element(d: &NodeData) -> bool {
    matches!(d, NodeData::Element(_))
}

fn is_text(d: &NodeData) -> bool {
    matches!(d, NodeData::Text(_))
}

/// Length of `s` in UTF-16 code units (DOM §4.10 "length").
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Byte index of the UTF-16 offset `units` in `s`, or `None` when it falls
/// inside a surrogate pair or past the end.
fn utf16_to_byte(s: &str, units: usize) -> Option<usize> {
    let mut u = 0usize;
    for (i, c) in s.char_indices() {
        if u == units {
            return Some(i);
        }
        if u > units {
            return None;
        }
        u += c.len_utf16();
    }
    (u == units).then_some(s.len())
}

/// `s` with UTF-16 code units `offset..offset + count` replaced by `data`.
/// Both bounds must be within `s`. A bound that splits a surrogate pair
/// leaves a lone surrogate, which the UTF-8 storage cannot hold: it becomes
/// U+FFFD.
fn splice_utf16(s: &str, offset: usize, count: usize, data: &str) -> String {
    let end = offset.saturating_add(count);
    if let (Some(a), Some(b)) = (utf16_to_byte(s, offset), utf16_to_byte(s, end)) {
        let mut out = String::with_capacity(s.len() - (b - a) + data.len());
        out.push_str(s.get(..a).unwrap_or_default());
        out.push_str(data);
        out.push_str(s.get(b..).unwrap_or_default());
        return out;
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len() + data.len());
    out.extend_from_slice(units.get(..offset).unwrap_or_default());
    out.extend(data.encode_utf16());
    out.extend_from_slice(units.get(end..).unwrap_or_default());
    String::from_utf16_lossy(&out)
}

/// UTF-16 code units `offset..offset + count` of `s` (clamped to the end);
/// a split surrogate pair becomes U+FFFD.
fn substring_utf16(s: &str, offset: usize, count: usize, length: usize) -> String {
    let end = offset.saturating_add(count).min(length);
    if let (Some(a), Some(b)) = (utf16_to_byte(s, offset), utf16_to_byte(s, end)) {
        return s.get(a..b).unwrap_or_default().to_owned();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    String::from_utf16_lossy(units.get(offset..end).unwrap_or_default())
}

impl Document {
    // ------------------------------------------------------------------
    // Insertion and removal (DOM §4.2.3)
    // ------------------------------------------------------------------

    /// Whether `node` is a host-including inclusive ancestor of `parent`
    /// (DOM §4.8), skipping the O(depth) walk when `node` provably is an
    /// ancestor of nothing but itself: no children and no non-empty
    /// template contents.
    fn would_create_cycle(&self, node: NodeId, parent: NodeId) -> bool {
        if node == parent {
            return true;
        }
        let n = self.node(node);
        if n.first_child().is_none() {
            match n.as_element().and_then(|e| e.template_contents) {
                None => return false,
                Some(c) if c != parent && self.first_child(c).is_none() => return false,
                Some(_) => {}
            }
        }
        self.is_host_including_inclusive_ancestor(node, parent)
    }

    /// The shared steps 1, 2 and 4 of "ensure pre-insertion validity" and
    /// "replace" (DOM §4.2.3), plus step 5 (Text into a document, doctype
    /// into a non-document).
    fn check_parent_and_node(&self, node: NodeId, parent: NodeId) -> Result<(), DomError> {
        let pdata = &self.node(parent).data;
        if !(is_document(pdata) || is_fragment(pdata) || is_element(pdata)) {
            return Err(DomError::HierarchyRequest);
        }
        if self.would_create_cycle(node, parent) {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    /// Steps 4–5 of "ensure pre-insertion validity" / "replace": the kind of
    /// node that may be inserted at all, and Text/doctype placement.
    fn check_node_kind(&self, node: NodeId, parent: NodeId) -> Result<(), DomError> {
        let ndata = &self.node(node).data;
        if is_document(ndata) {
            return Err(DomError::HierarchyRequest);
        }
        let parent_is_doc = is_document(&self.node(parent).data);
        if (is_text(ndata) && parent_is_doc) || (is_doctype(ndata) && !parent_is_doc) {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    /// (element children, has a Text child) of a DocumentFragment.
    fn fragment_shape(&self, frag: NodeId) -> (usize, bool) {
        let mut elements = 0usize;
        let mut text = false;
        for c in self.children(frag) {
            match &self.node(c).data {
                NodeData::Element(_) => elements += 1,
                NodeData::Text(_) => text = true,
                _ => {}
            }
        }
        (elements, text)
    }

    fn has_child_matching(
        &self,
        parent: NodeId,
        except: Option<NodeId>,
        f: fn(&NodeData) -> bool,
    ) -> bool {
        self.children(parent)
            .any(|c| Some(c) != except && f(&self.node(c).data))
    }

    /// Whether a sibling after `child` matches `f` (for document children,
    /// whose following nodes in tree order that can be doctypes are
    /// exactly their following siblings).
    fn following_sibling_matches(&self, child: NodeId, f: fn(&NodeData) -> bool) -> bool {
        let mut cur = self.next_sibling(child);
        while let Some(c) = cur {
            if f(&self.node(c).data) {
                return true;
            }
            cur = self.next_sibling(c);
        }
        false
    }

    fn preceding_sibling_matches(&self, child: NodeId, f: fn(&NodeData) -> bool) -> bool {
        let mut cur = self.prev_sibling(child);
        while let Some(c) = cur {
            if f(&self.node(c).data) {
                return true;
            }
            cur = self.prev_sibling(c);
        }
        false
    }

    /// DOM §4.2.3 "ensure pre-insertion validity" of `node` into `parent`
    /// before `child`, all six steps (including the rules that keep a
    /// document to at most one doctype and one element, in that order).
    pub fn ensure_pre_insertion_validity(
        &self,
        node: NodeId,
        parent: NodeId,
        child: Option<NodeId>,
    ) -> Result<(), DomError> {
        // Steps 1–2.
        self.check_parent_and_node(node, parent)?;
        // Step 3.
        if let Some(c) = child
            && self.parent(c) != Some(parent)
        {
            return Err(DomError::NotFound);
        }
        // Steps 4–5.
        self.check_node_kind(node, parent)?;
        // Step 6.
        if !is_document(&self.node(parent).data) {
            return Ok(());
        }
        let child_is_doctype = child.is_some_and(|c| is_doctype(&self.node(c).data));
        let doctype_follows = child.is_some_and(|c| self.following_sibling_matches(c, is_doctype));
        let bad = match &self.node(node).data {
            NodeData::DocumentFragment => {
                let (elements, text) = self.fragment_shape(node);
                elements > 1
                    || text
                    || (elements == 1
                        && (self.has_child_matching(parent, None, is_element)
                            || child_is_doctype
                            || doctype_follows))
            }
            NodeData::Element(_) => {
                self.has_child_matching(parent, None, is_element)
                    || child_is_doctype
                    || doctype_follows
            }
            NodeData::Doctype(_) => {
                self.has_child_matching(parent, None, is_doctype)
                    || match child {
                        Some(c) => self.preceding_sibling_matches(c, is_element),
                        None => self.has_child_matching(parent, None, is_element),
                    }
            }
            _ => false,
        };
        if bad {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    /// DOM §4.2.3 "insert" `node` into `parent` before `child`, after the
    /// caller established validity. A DocumentFragment's children move
    /// with one removal record on the fragment; each other node is first
    /// removed from its old parent with its own record ("adopt"). With
    /// `suppress` unset, one record on `parent` lists every added node.
    pub(crate) fn insert_node(
        &mut self,
        node: NodeId,
        parent: NodeId,
        child: Option<NodeId>,
        suppress: bool,
    ) -> Result<(), DomError> {
        let frag = is_fragment(&self.node(node).data);
        let nodes: Vec<NodeId> = if frag {
            self.children(node).collect()
        } else {
            vec![node]
        };
        if nodes.is_empty() {
            return Ok(());
        }
        if frag {
            self.without_recording(|d| {
                for &n in &nodes {
                    d.detach(n);
                }
            });
            self.record(Mutation::ChildList {
                parent: node,
                added: Vec::new(),
                removed: nodes.clone(),
                prev: None,
                next: None,
            });
        }
        let prev = match child {
            Some(c) => self.prev_sibling(c),
            None => self.last_child(parent),
        };
        for &n in &nodes {
            // "Adopt" (DOM §4.5): removal from the old parent is observable.
            self.detach(n);
            self.without_recording(|d| d.insert_before(parent, n, child))?;
        }
        if !suppress {
            self.record(Mutation::ChildList {
                parent,
                added: nodes,
                removed: Vec::new(),
                prev,
                next: child,
            });
        }
        Ok(())
    }

    /// DOM §4.2.3 "pre-insert" `node` into `parent` before `child`
    /// (`insertBefore()`). Returns `node`.
    pub fn pre_insert(
        &mut self,
        node: NodeId,
        parent: NodeId,
        child: Option<NodeId>,
    ) -> Result<NodeId, DomError> {
        self.ensure_pre_insertion_validity(node, parent, child)?;
        let reference = if child == Some(node) {
            self.next_sibling(node)
        } else {
            child
        };
        self.insert_node(node, parent, reference, false)?;
        Ok(node)
    }

    /// DOM §4.2.3 "append" (`appendChild()`): pre-insert before null.
    pub fn pre_append(&mut self, node: NodeId, parent: NodeId) -> Result<NodeId, DomError> {
        self.pre_insert(node, parent, None)
    }

    /// DOM §4.2.3 "replace" `child` with `node` within `parent`
    /// (`replaceChild(node, child)`). Records one ChildList record with
    /// both the added nodes and `child` as removed (plus the usual
    /// fragment/old-parent removal records). Returns `child`.
    pub fn replace_child_checked(
        &mut self,
        child: NodeId,
        node: NodeId,
        parent: NodeId,
    ) -> Result<NodeId, DomError> {
        // Steps 1–2.
        self.check_parent_and_node(node, parent)?;
        // Step 3.
        if self.parent(child) != Some(parent) {
            return Err(DomError::NotFound);
        }
        // Steps 4–5.
        self.check_node_kind(node, parent)?;
        // Step 6.
        if is_document(&self.node(parent).data) {
            let doctype_follows = self.following_sibling_matches(child, is_doctype);
            let other_element = self.has_child_matching(parent, Some(child), is_element);
            let bad = match &self.node(node).data {
                NodeData::DocumentFragment => {
                    let (elements, text) = self.fragment_shape(node);
                    elements > 1 || text || (elements == 1 && (other_element || doctype_follows))
                }
                NodeData::Element(_) => other_element || doctype_follows,
                NodeData::Doctype(_) => {
                    self.has_child_matching(parent, Some(child), is_doctype)
                        || self.preceding_sibling_matches(child, is_element)
                }
                _ => false,
            };
            if bad {
                return Err(DomError::HierarchyRequest);
            }
        }
        // Steps 7–8.
        let mut reference = self.next_sibling(child);
        if reference == Some(node) {
            reference = self.next_sibling(node);
        }
        // Step 9.
        let prev = self.prev_sibling(child);
        // Steps 10–11.
        self.without_recording(|d| d.detach(child));
        // Step 12.
        let nodes: Vec<NodeId> = if is_fragment(&self.node(node).data) {
            self.children(node).collect()
        } else {
            vec![node]
        };
        // Steps 13–14.
        self.insert_node(node, parent, reference, true)?;
        self.record(Mutation::ChildList {
            parent,
            added: nodes,
            removed: vec![child],
            prev,
            next: reference,
        });
        Ok(child)
    }

    /// DOM §4.2.3 "pre-remove" `child` from `parent` (`removeChild()`).
    pub fn pre_remove(&mut self, child: NodeId, parent: NodeId) -> Result<NodeId, DomError> {
        if self.parent(child) != Some(parent) {
            return Err(DomError::NotFound);
        }
        self.remove(child);
        Ok(child)
    }

    /// DOM §4.2.3 "remove" `node` from its parent, recording one removal
    /// record; a no-op for a node without a parent (also ChildNode's
    /// `remove()`, DOM §4.2.8).
    pub fn remove(&mut self, node: NodeId) {
        self.detach(node);
    }

    /// DOM §4.2.3 "replace all" with `node` within `parent`: every child is
    /// removed and `node` (a fragment's children) inserted, under one
    /// record (`prev`/`next` null) when anything changed. Validity is the
    /// caller's.
    pub fn replace_all(&mut self, node: Option<NodeId>, parent: NodeId) -> Result<(), DomError> {
        let removed: Vec<NodeId> = self.children(parent).collect();
        let added: Vec<NodeId> = match node {
            Some(n) if is_fragment(&self.node(n).data) => self.children(n).collect(),
            Some(n) => vec![n],
            None => Vec::new(),
        };
        self.without_recording(|d| {
            for &c in &removed {
                d.detach(c);
            }
        });
        if let Some(n) = node {
            self.insert_node(n, parent, None, true)?;
        }
        if !added.is_empty() || !removed.is_empty() {
            self.record(Mutation::ChildList {
                parent,
                added,
                removed,
                prev: None,
                next: None,
            });
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // ParentNode / ChildNode mixins (DOM §4.2.6, §4.2.8)
    // ------------------------------------------------------------------

    /// DOM §4.2.6 "convert nodes into a node" given `document` (the node
    /// document of the node the method was called on): strings become new
    /// Text nodes; a single node is returned as is, several are appended
    /// to a new DocumentFragment (which can throw, e.g. for a Document
    /// node). The Text nodes and the fragment belong to `document`, so
    /// the nodes appended to the fragment are adopted into it, and stay
    /// there if the insertion that follows fails.
    pub fn convert_nodes_into_node(
        &mut self,
        nodes: &[NodeOrString],
        document: NodeId,
    ) -> Result<NodeId, DomError> {
        let ids: Vec<NodeId> = nodes
            .iter()
            .map(|n| match n {
                NodeOrString::Node(id) => *id,
                NodeOrString::String(s) => {
                    let text = self.create_text(s.as_str());
                    self.assign_to_document(text, document);
                    text
                }
            })
            .collect();
        if let [only] = ids.as_slice() {
            return Ok(*only);
        }
        let frag = self.create_fragment();
        self.assign_to_document(frag, document);
        for id in ids {
            self.pre_append(id, frag)?;
        }
        Ok(frag)
    }

    fn node_set(nodes: &[NodeOrString]) -> HashSet<NodeId> {
        nodes
            .iter()
            .filter_map(|n| match n {
                NodeOrString::Node(id) => Some(*id),
                NodeOrString::String(_) => None,
            })
            .collect()
    }

    /// ParentNode `prepend(...nodes)` (DOM §4.2.6).
    pub fn prepend(&mut self, parent: NodeId, nodes: &[NodeOrString]) -> Result<(), DomError> {
        let node = self.convert_nodes_into_node(nodes, self.node_document(parent))?;
        let first = self.first_child(parent);
        self.pre_insert(node, parent, first)?;
        Ok(())
    }

    /// ParentNode `append(...nodes)` (DOM §4.2.6).
    pub fn append(&mut self, parent: NodeId, nodes: &[NodeOrString]) -> Result<(), DomError> {
        let node = self.convert_nodes_into_node(nodes, self.node_document(parent))?;
        self.pre_append(node, parent)?;
        Ok(())
    }

    /// ParentNode `replaceChildren(...nodes)` (DOM §4.2.6).
    pub fn replace_children(
        &mut self,
        parent: NodeId,
        nodes: &[NodeOrString],
    ) -> Result<(), DomError> {
        let node = self.convert_nodes_into_node(nodes, self.node_document(parent))?;
        self.ensure_pre_insertion_validity(node, parent, None)?;
        self.replace_all(Some(node), parent)
    }

    /// ChildNode `before(...nodes)` (DOM §4.2.8).
    pub fn before(&mut self, this: NodeId, nodes: &[NodeOrString]) -> Result<(), DomError> {
        let Some(parent) = self.parent(this) else {
            return Ok(());
        };
        let set = Self::node_set(nodes);
        let mut viable_prev = self.prev_sibling(this);
        while let Some(p) = viable_prev
            && set.contains(&p)
        {
            viable_prev = self.prev_sibling(p);
        }
        let node = self.convert_nodes_into_node(nodes, self.node_document(this))?;
        let reference = match viable_prev {
            None => self.first_child(parent),
            Some(p) => self.next_sibling(p),
        };
        self.pre_insert(node, parent, reference)?;
        Ok(())
    }

    /// The first following sibling of `this` not in `set` (DOM §4.2.8
    /// "viable next sibling").
    fn viable_next_sibling(&self, this: NodeId, set: &HashSet<NodeId>) -> Option<NodeId> {
        let mut next = self.next_sibling(this);
        while let Some(n) = next
            && set.contains(&n)
        {
            next = self.next_sibling(n);
        }
        next
    }

    /// ChildNode `after(...nodes)` (DOM §4.2.8).
    pub fn after(&mut self, this: NodeId, nodes: &[NodeOrString]) -> Result<(), DomError> {
        let Some(parent) = self.parent(this) else {
            return Ok(());
        };
        let set = Self::node_set(nodes);
        let viable_next = self.viable_next_sibling(this, &set);
        let node = self.convert_nodes_into_node(nodes, self.node_document(this))?;
        self.pre_insert(node, parent, viable_next)?;
        Ok(())
    }

    /// ChildNode `replaceWith(...nodes)` (DOM §4.2.8).
    pub fn replace_with(&mut self, this: NodeId, nodes: &[NodeOrString]) -> Result<(), DomError> {
        let Some(parent) = self.parent(this) else {
            return Ok(());
        };
        let set = Self::node_set(nodes);
        let viable_next = self.viable_next_sibling(this, &set);
        let node = self.convert_nodes_into_node(nodes, self.node_document(this))?;
        if self.parent(this) == Some(parent) {
            self.replace_child_checked(this, node, parent)?;
        } else {
            self.pre_insert(node, parent, viable_next)?;
        }
        Ok(())
    }

    /// DOM §4.9 "insert adjacent" `node` relative to `element`
    /// (`insertAdjacentElement()`; `insertAdjacentText()` passes a new
    /// Text node). Returns the inserted node, or `None` for
    /// `beforebegin`/`afterend` on a parentless element. A bad `where_` is
    /// a SyntaxError.
    pub fn insert_adjacent(
        &mut self,
        element: NodeId,
        where_: &str,
        node: NodeId,
    ) -> Result<Option<NodeId>, DomError> {
        match AdjacentPosition::parse(where_)? {
            AdjacentPosition::BeforeBegin => match self.parent(element) {
                None => Ok(None),
                Some(p) => self.pre_insert(node, p, Some(element)).map(Some),
            },
            AdjacentPosition::AfterBegin => {
                let first = self.first_child(element);
                self.pre_insert(node, element, first).map(Some)
            }
            AdjacentPosition::BeforeEnd => self.pre_insert(node, element, None).map(Some),
            AdjacentPosition::AfterEnd => match self.parent(element) {
                None => Ok(None),
                Some(p) => {
                    let next = self.next_sibling(element);
                    self.pre_insert(node, p, next).map(Some)
                }
            },
        }
    }

    // ------------------------------------------------------------------
    // CharacterData (DOM §4.10) and Text (DOM §4.11)
    // ------------------------------------------------------------------
    //
    // Offsets and counts are UTF-16 code units, as script sees them. Data is
    // stored as UTF-8, so an edit whose offset splits a surrogate pair
    // cannot keep the lone surrogate: it becomes U+FFFD (as do the halves
    // `substringData` returns).

    /// DOM §4.10 "length" of a Text, Comment or ProcessingInstruction node
    /// in UTF-16 code units (0 for other nodes).
    pub fn length_utf16(&self, node: NodeId) -> usize {
        self.character_data(node).map_or(0, utf16_len)
    }

    /// DOM §4.10 "substring data". IndexSizeError when `offset` is past the
    /// end; `count` is clamped to the end. InvalidNodeTypeError for nodes
    /// that are not CharacterData (not reachable from script).
    pub fn substring_data(
        &self,
        node: NodeId,
        offset: usize,
        count: usize,
    ) -> Result<String, DomError> {
        let data = self.character_data(node).ok_or(DomError::InvalidNodeType)?;
        let length = utf16_len(data);
        if offset > length {
            return Err(DomError::IndexSize);
        }
        Ok(substring_utf16(data, offset, count, length))
    }

    /// DOM §4.10 "replace data": replace `count` code units at `offset`
    /// with `data`, recording one CharacterData record with the old value
    /// (never coalesced with a neighbouring record, so each call is one
    /// observable record). IndexSizeError when `offset` is past the end.
    pub fn replace_data(
        &mut self,
        node: NodeId,
        offset: usize,
        count: usize,
        data: &str,
    ) -> Result<(), DomError> {
        let old = self.character_data(node).ok_or(DomError::InvalidNodeType)?;
        let length = utf16_len(old);
        if offset > length {
            return Err(DomError::IndexSize);
        }
        let count = count.min(length - offset);
        let new = splice_utf16(old, offset, count, data);
        self.record_character_data(node, true);
        self.without_recording(|d| d.set_character_data(node, new));
        Ok(())
    }

    /// `appendData(data)` (DOM §4.10).
    pub fn append_data(&mut self, node: NodeId, data: &str) -> Result<(), DomError> {
        let length = self.length_utf16(node);
        self.replace_data(node, length, 0, data)
    }

    /// `insertData(offset, data)` (DOM §4.10).
    pub fn insert_data(&mut self, node: NodeId, offset: usize, data: &str) -> Result<(), DomError> {
        self.replace_data(node, offset, 0, data)
    }

    /// `deleteData(offset, count)` (DOM §4.10).
    pub fn delete_data(
        &mut self,
        node: NodeId,
        offset: usize,
        count: usize,
    ) -> Result<(), DomError> {
        self.replace_data(node, offset, count, "")
    }

    /// DOM §4.11 "split a Text node" at `offset`: the data after `offset`
    /// moves to a new Text node inserted after `node` (one insertion
    /// record), then `node` is truncated (one CharacterData record).
    /// Returns the new node.
    pub fn split_text(&mut self, node: NodeId, offset: usize) -> Result<NodeId, DomError> {
        if !self.node(node).is_text() {
            return Err(DomError::InvalidNodeType);
        }
        let length = self.length_utf16(node);
        if offset > length {
            return Err(DomError::IndexSize);
        }
        let count = length - offset;
        let new_data = self.substring_data(node, offset, count)?;
        let new = self.create_text(new_data);
        if let Some(parent) = self.parent(node) {
            let next = self.next_sibling(node);
            self.insert_node(new, parent, next, false)?;
        }
        self.replace_data(node, offset, count, "")?;
        Ok(new)
    }

    // ------------------------------------------------------------------
    // Node (DOM §4.4)
    // ------------------------------------------------------------------

    /// Setting `textContent` (DOM §4.4): elements and fragments "string
    /// replace all" (one record; an empty string leaves no Text node);
    /// CharacterData replaces its data; other nodes are unchanged. `None`
    /// (null) is the empty string.
    pub fn set_text_content(&mut self, node: NodeId, value: Option<&str>) {
        let value = value.unwrap_or("");
        match &self.node(node).data {
            NodeData::Element(_) | NodeData::DocumentFragment => {
                let text = (!value.is_empty()).then(|| self.create_text(value));
                // Cannot fail: a fresh Text node is nobody's ancestor and
                // elements and fragments accept Text children.
                let _ = self.replace_all(text, node);
            }
            NodeData::Text(_) | NodeData::Comment(_) | NodeData::ProcessingInstruction { .. } => {
                let length = self.length_utf16(node);
                // Cannot fail: offset 0 is never past the end.
                let _ = self.replace_data(node, 0, length, value);
            }
            NodeData::Document | NodeData::Doctype(_) => {}
        }
    }

    /// `normalize()` (DOM §4.4): remove empty descendant Text nodes and
    /// merge each run of adjacent Text nodes into its first. Like browsers,
    /// a Text node with no Text sibling to absorb is left alone without a
    /// (no-op) CharacterData record. A run longer than [`MAX_TEXT_BYTES`]
    /// becomes several nodes.
    pub fn normalize(&mut self, node: NodeId) {
        self.normalize_up_to(node, MAX_TEXT_BYTES);
    }

    fn normalize_up_to(&mut self, node: NodeId, max_bytes: usize) {
        let texts: Vec<NodeId> = self
            .descendants(node)
            .skip(1)
            .filter(|&n| self.node(n).is_text())
            .collect();
        let mut gone: HashSet<NodeId> = HashSet::new();
        for t in texts {
            if gone.contains(&t) {
                continue;
            }
            let length = self.length_utf16(t);
            if length == 0 {
                self.remove(t);
                gone.insert(t);
                continue;
            }
            let own_bytes = self.text(t).map_or(0, str::len);
            let mut data = String::new();
            let mut following = Vec::new();
            let mut cur = self.next_sibling(t);
            while let Some(c) = cur
                && let Some(s) = self.text(c)
                && own_bytes.saturating_add(data.len()).saturating_add(s.len()) <= max_bytes
            {
                data.push_str(s);
                following.push(c);
                cur = self.next_sibling(c);
            }
            if following.is_empty() {
                continue;
            }
            // Cannot fail: `length` is the current length.
            let _ = self.replace_data(t, length, 0, &data);
            for f in following {
                self.remove(f);
                gone.insert(f);
            }
        }
    }

    /// Whether two attribute lists hold the same (namespace, local name,
    /// value) triples (DOM §4.4 "equals" for elements).
    fn attrs_equal(a: &[Attribute], b: &[Attribute]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        if a.len() <= PAIRWISE_ATTR_EQUAL_LIMIT {
            return a.iter().all(|x| {
                b.iter().any(|y| {
                    x.name.ns == y.name.ns && x.name.local == y.name.local && x.value == y.value
                })
            });
        }
        let set: HashSet<(&Namespace, &str, &str)> = b
            .iter()
            .map(|y| (&y.name.ns, y.name.local.as_str(), y.value.as_str()))
            .collect();
        a.iter()
            .all(|x| set.contains(&(&x.name.ns, x.name.local.as_str(), x.value.as_str())))
    }

    fn shallow_equal(&self, a: NodeId, b: NodeId) -> bool {
        match (&self.node(a).data, &self.node(b).data) {
            (NodeData::Document, NodeData::Document)
            | (NodeData::DocumentFragment, NodeData::DocumentFragment) => true,
            (NodeData::Doctype(x), NodeData::Doctype(y)) => x == y,
            (NodeData::Element(x), NodeData::Element(y)) => {
                x.name.ns == y.name.ns
                    && x.name.prefix == y.name.prefix
                    && x.name.local == y.name.local
                    && Self::attrs_equal(&x.attrs, &y.attrs)
            }
            (NodeData::Text(x), NodeData::Text(y))
            | (NodeData::Comment(x), NodeData::Comment(y)) => x == y,
            (
                NodeData::ProcessingInstruction {
                    target: t1,
                    data: d1,
                },
                NodeData::ProcessingInstruction {
                    target: t2,
                    data: d2,
                },
            ) => t1 == t2 && d1 == d2,
            _ => false,
        }
    }

    /// `isEqualNode()` (DOM §4.4 "equals"): same type and fields, equal
    /// attribute sets, and pairwise equal children. Iterative.
    pub fn is_equal_node(&self, a: NodeId, b: NodeId) -> bool {
        let mut stack = vec![(a, b)];
        while let Some((x, y)) = stack.pop() {
            if !self.shallow_equal(x, y) {
                return false;
            }
            let (mut cx, mut cy) = (self.first_child(x), self.first_child(y));
            loop {
                match (cx, cy) {
                    (None, None) => break,
                    (Some(p), Some(q)) => {
                        stack.push((p, q));
                        cx = self.next_sibling(p);
                        cy = self.next_sibling(q);
                    }
                    _ => return false,
                }
            }
        }
        true
    }

    /// Whether sibling `x` comes before sibling `y` (searching both
    /// directions from `x`, so the cost is the distance between them).
    fn sibling_precedes(&self, x: NodeId, y: NodeId) -> bool {
        let (mut fwd, mut back) = (self.next_sibling(x), self.prev_sibling(x));
        loop {
            if fwd.is_none() && back.is_none() {
                return false;
            }
            if fwd == Some(y) {
                return true;
            }
            if back == Some(y) {
                return false;
            }
            fwd = fwd.and_then(|n| self.next_sibling(n));
            back = back.and_then(|n| self.prev_sibling(n));
        }
    }

    /// `reference.compareDocumentPosition(other)` (DOM §4.4). Nodes in
    /// different trees get DISCONNECTED | IMPLEMENTATION_SPECIFIC plus
    /// PRECEDING or FOLLOWING by the arena order of their roots, which is
    /// consistent (swapping the arguments swaps the direction).
    pub fn compare_document_position(&self, reference: NodeId, other: NodeId) -> u16 {
        if reference == other {
            return 0;
        }
        let ra: Vec<NodeId> = self.ancestors(reference).collect();
        let oa: Vec<NodeId> = self.ancestors(other).collect();
        let (Some(&r_root), Some(&o_root)) = (ra.last(), oa.last()) else {
            return DOCUMENT_POSITION_DISCONNECTED | DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC;
        };
        if r_root != o_root {
            let dir = if o_root < r_root {
                DOCUMENT_POSITION_PRECEDING
            } else {
                DOCUMENT_POSITION_FOLLOWING
            };
            return DOCUMENT_POSITION_DISCONNECTED
                | DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC
                | dir;
        }
        if ra.contains(&other) {
            return DOCUMENT_POSITION_CONTAINS | DOCUMENT_POSITION_PRECEDING;
        }
        if oa.contains(&reference) {
            return DOCUMENT_POSITION_CONTAINED_BY | DOCUMENT_POSITION_FOLLOWING;
        }
        // Walk down from the shared root to the first differing ancestors,
        // which are siblings.
        let (mut i, mut j) = (ra.len(), oa.len());
        while i > 1 && j > 1 && ra.get(i - 2) == oa.get(j - 2) {
            i -= 1;
            j -= 1;
        }
        match (ra.get(i.wrapping_sub(2)), oa.get(j.wrapping_sub(2))) {
            (Some(&a), Some(&b)) if self.sibling_precedes(b, a) => DOCUMENT_POSITION_PRECEDING,
            _ => DOCUMENT_POSITION_FOLLOWING,
        }
    }

    /// `contains(other)` (DOM §4.4): `other` is an inclusive descendant of
    /// `node`.
    pub fn contains(&self, node: NodeId, other: NodeId) -> bool {
        self.is_inclusive_ancestor(node, other)
    }

    /// `getRootNode()` (DOM §4.4, no shadow trees): the topmost inclusive
    /// ancestor.
    pub fn root_node(&self, node: NodeId) -> NodeId {
        self.ancestors(node).last().unwrap_or(node)
    }

    /// The element the namespace lookups start from (DOM §4.4 "locate a
    /// namespace" / "locate a namespace prefix", switch on the node).
    fn lookup_start(&self, node: NodeId) -> Option<NodeId> {
        match &self.node(node).data {
            NodeData::Element(_) => Some(node),
            NodeData::Document => self.element_children(node).next(),
            NodeData::Doctype(_) | NodeData::DocumentFragment => None,
            _ => self.parent_element(node),
        }
    }

    /// DOM §4.4 "locate a namespace" for `prefix` (`None`: the default
    /// namespace), walking up the element ancestors iteratively.
    fn locate_namespace(&self, node: NodeId, prefix: Option<&str>) -> Option<String> {
        let mut cur = self.lookup_start(node);
        while let Some(e) = cur {
            let d = self.element(e)?;
            if prefix == Some("xml") {
                return Some(Namespace::XML_URL.to_owned());
            }
            if prefix == Some("xmlns") {
                return Some(Namespace::XMLNS_URL.to_owned());
            }
            if d.name.ns != Namespace::None && d.name.prefix.as_deref() == prefix {
                return Some(d.name.ns.url().to_owned());
            }
            let declared = d.attrs.iter().find(|a| {
                a.name.ns == Namespace::Xmlns
                    && match prefix {
                        Some(p) => {
                            a.name.prefix.as_deref() == Some("xmlns") && a.name.local.as_str() == p
                        }
                        None => a.name.prefix.is_none() && a.name.local.as_str() == "xmlns",
                    }
            });
            if let Some(a) = declared {
                return (!a.value.is_empty()).then(|| a.value.clone());
            }
            cur = self.parent_element(e);
        }
        None
    }

    /// `lookupNamespaceURI(prefix)` (DOM §4.4); an empty prefix is null.
    pub fn lookup_namespace_uri(&self, node: NodeId, prefix: Option<&str>) -> Option<String> {
        let prefix = prefix.filter(|p| !p.is_empty());
        self.locate_namespace(node, prefix)
    }

    /// `isDefaultNamespace(namespace)` (DOM §4.4); an empty namespace is
    /// null.
    pub fn is_default_namespace(&self, node: NodeId, namespace: Option<&str>) -> bool {
        let namespace = namespace.filter(|n| !n.is_empty());
        self.locate_namespace(node, None).as_deref() == namespace
    }

    /// `lookupPrefix(namespace)` (DOM §4.4 "locate a namespace prefix").
    pub fn lookup_prefix(&self, node: NodeId, namespace: Option<&str>) -> Option<String> {
        let namespace = namespace.filter(|n| !n.is_empty())?;
        let mut cur = self.lookup_start(node);
        while let Some(e) = cur {
            let d = self.element(e)?;
            if d.name.ns != Namespace::None
                && d.name.ns.url() == namespace
                && let Some(p) = &d.name.prefix
            {
                return Some(p.as_str().to_owned());
            }
            if let Some(a) = d
                .attrs
                .iter()
                .find(|a| a.name.prefix.as_deref() == Some("xmlns") && a.value == namespace)
            {
                return Some(a.name.local.as_str().to_owned());
            }
            cur = self.parent_element(e);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DOM §4.4 `normalize()`, with the limit of `insert_text_before`.
    #[test]
    fn normalize_keeps_the_limit_of_a_text_node() {
        let mut d = Document::new();
        let p = d.create_html_element("p", &[]);
        for text in ["ab", "c", "", "de", "f", "ghijkl", "m", ""] {
            let t = d.create_text(text);
            d.append_child(p, t).unwrap();
        }
        d.normalize_up_to(p, 5);
        let texts: Vec<_> = d.children(p).map(|t| d.text(t).unwrap_or("")).collect();
        assert_eq!(texts, ["abcde", "f", "ghijkl", "m"]);
        d.normalize(p);
        assert_eq!(d.text(d.first_child(p).unwrap()), Some("abcdefghijklm"));
    }

    #[test]
    fn utf16_helpers() {
        let s = "a\u{1F600}b";
        assert_eq!(utf16_len(s), 4);
        assert_eq!(utf16_to_byte(s, 1), Some(1));
        assert_eq!(utf16_to_byte(s, 2), None);
        assert_eq!(utf16_to_byte(s, 3), Some(5));
        assert_eq!(utf16_to_byte(s, 4), Some(6));
        assert_eq!(utf16_to_byte(s, 5), None);
        assert_eq!(splice_utf16(s, 1, 2, "x"), "axb");
        assert_eq!(splice_utf16(s, 2, 0, "x"), "a\u{FFFD}x\u{FFFD}b");
        assert_eq!(substring_utf16(s, 1, 1, 4), "\u{FFFD}");
        assert_eq!(substring_utf16(s, 1, 10, 4), "\u{1F600}b");
    }

    #[test]
    fn adjacent_position_parse() {
        assert_eq!(
            AdjacentPosition::parse("BeforeBegin"),
            Ok(AdjacentPosition::BeforeBegin)
        );
        assert_eq!(AdjacentPosition::parse("before"), Err(DomError::Syntax));
    }
}
