//! Node documents (DOM §4.4 "node document") and the documents script
//! creates.
//!
//! The arena's root is the document the engine loaded; every other
//! Document node in the arena was created by script (`new Document()`,
//! `DOMImplementation.createHTMLDocument()`, cloning a document) and has
//! its type, content type, URL and mode here. Each node's node document is
//! the root unless recorded otherwise, so the common case — no script
//! documents — costs nothing.
//!
//! Invariant: every node of a tree shares one node document. Insertion
//! keeps it ([`Document::insert_before`] adopts the inserted subtree into
//! the parent's node document, DOM §4.2.3 "insert" step 7.1), and so do
//! [`Document::adopt_node`] and cloning.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Document, DocumentKind};
use crate::atom::{Atom, atoms};
use crate::error::DomError;
use crate::names::{NameContext, is_valid_element_local_name, validate_and_extract};
use crate::node::{NodeData, NodeId, QualName, QuirksMode};

/// The per-document state of a Document node (DOM §4.5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentInfo {
    /// The document's type.
    pub kind: DocumentKind,
    /// The document's content type; `None` is the default for the type
    /// (`text/html`, `application/xml`).
    pub content_type: Option<Arc<str>>,
    /// The document's URL; `None` is `about:blank`.
    pub url: Option<Arc<str>>,
    /// The document's mode.
    pub quirks_mode: QuirksMode,
}

impl DocumentInfo {
    /// The content type, with the type's default filled in (DOM §4.5).
    pub fn content_type(&self) -> &str {
        match (&self.content_type, self.kind) {
            (Some(t), _) => t,
            (None, DocumentKind::Html) => "text/html",
            (None, DocumentKind::Xml) => "application/xml",
        }
    }

    /// Whether `createElement` creates HTML-namespace elements (DOM §4.5
    /// `createElement()` step 4: HTML documents, and documents whose
    /// content type is `application/xhtml+xml`).
    pub fn creates_html_elements(&self) -> bool {
        self.kind == DocumentKind::Html
            || self
                .content_type()
                .eq_ignore_ascii_case("application/xhtml+xml")
    }
}

/// The bookkeeping behind [`Document::node_document`].
#[derive(Clone, Debug, Default)]
pub(super) struct Owners {
    /// The node document of every node whose node document is not the
    /// arena's root.
    nodes: HashMap<NodeId, NodeId>,
    /// The Document nodes other than the root.
    documents: HashMap<NodeId, DocumentInfo>,
    /// Each document's associated inert template document (HTML §4.12.3).
    inert: HashMap<NodeId, NodeId>,
    /// The inert template documents.
    inert_documents: HashSet<NodeId>,
}

impl Owners {
    pub(super) fn add_document(&mut self, document: NodeId, info: DocumentInfo) {
        self.documents.insert(document, info);
    }
}

impl Document {
    /// Whether `id` is a Document node (the root or one script created).
    pub fn is_document(&self, id: NodeId) -> bool {
        self.get(id)
            .is_some_and(|n| matches!(n.data, NodeData::Document))
    }

    /// Create a Document node with `info` (a document script created; it
    /// starts empty and is its own node document).
    pub fn create_document(&mut self, info: DocumentInfo) -> NodeId {
        let id = self.alloc(NodeData::Document);
        self.owners.add_document(id, info);
        id
    }

    /// DOM §4.4 "node document" of `id`. A Document is its own node
    /// document. O(1).
    pub fn node_document(&self, id: NodeId) -> NodeId {
        if self.is_document(id) {
            return id;
        }
        if self.owners.nodes.is_empty() {
            return self.root();
        }
        self.owners
            .nodes
            .get(&id)
            .copied()
            .unwrap_or_else(|| self.root())
    }

    /// The type, content type, URL and mode of the Document node
    /// `document` (the root's come from the document's own fields).
    pub fn document_info(&self, document: NodeId) -> DocumentInfo {
        if document == self.root() {
            return DocumentInfo {
                kind: self.kind,
                content_type: self.content_type.clone(),
                url: self.url.clone(),
                quirks_mode: self.quirks_mode(),
            };
        }
        self.owners
            .documents
            .get(&document)
            .cloned()
            .unwrap_or_default()
    }

    /// The type of `id`'s node document: what the "is an HTML document"
    /// checks of DOM algorithms on `id` look at.
    pub fn kind_of(&self, id: NodeId) -> DocumentKind {
        let document = self.node_document(id);
        if document == self.root() {
            return self.kind;
        }
        self.owners
            .documents
            .get(&document)
            .map_or(DocumentKind::Xml, |info| info.kind)
    }

    /// The mode (quirks, limited-quirks, no-quirks) of `id`'s node
    /// document.
    pub fn quirks_mode_of(&self, id: NodeId) -> QuirksMode {
        let document = self.node_document(id);
        if document == self.root() {
            return self.quirks_mode();
        }
        self.owners
            .documents
            .get(&document)
            .map_or(QuirksMode::NoQuirks, |info| info.quirks_mode)
    }

    /// Set the node document of `id` and its descendants to `document`,
    /// and that of the template contents in the subtree (and their
    /// descendants) to `document`'s template contents owner document (HTML
    /// §4.12.3 adopting steps). Iterative; O(subtree).
    pub(super) fn set_subtree_owner(&mut self, id: NodeId, document: NodeId) {
        let root = self.root();
        let mut stack = vec![(id, document)];
        while let Some((n, owner)) = stack.pop() {
            if owner == root {
                self.owners.nodes.remove(&n);
            } else {
                self.owners.nodes.insert(n, owner);
            }
            let Some(contents) = self.template_contents(n) else {
                self.push_children(n, owner, &mut stack);
                continue;
            };
            let inert = self.template_contents_owner(owner);
            stack.push((contents, inert));
            self.push_children(n, owner, &mut stack);
        }
        self.bump_tree();
    }

    /// Push `(child, owner)` for each child of `n`.
    fn push_children(&self, n: NodeId, owner: NodeId, stack: &mut Vec<(NodeId, NodeId)>) {
        let mut child = self.get(n).and_then(|k| k.first_child());
        while let Some(c) = child {
            stack.push((c, owner));
            child = self.get(c).and_then(|k| k.next_sibling());
        }
    }

    /// HTML §4.12.3 "the appropriate template contents owner document" for
    /// a template whose node document is `document`: `document` itself if
    /// it is an inert template document, else its associated inert
    /// template document, created on first use: a Document without a
    /// browsing context, an HTML document if `document` is one, in
    /// no-quirks mode. Template contents belong to it, so they are not
    /// "fully active" (no event handlers, no scripts) and adopting a
    /// template adopts its contents into the new document's.
    pub fn template_contents_owner(&mut self, document: NodeId) -> NodeId {
        if self.owners.inert_documents.contains(&document) {
            return document;
        }
        if let Some(&inert) = self.owners.inert.get(&document) {
            return inert;
        }
        let info = DocumentInfo {
            kind: self.document_info(document).kind,
            ..DocumentInfo::default()
        };
        let inert = self.create_document(info);
        self.owners.inert.insert(document, inert);
        self.owners.inert_documents.insert(inert);
        inert
    }

    /// Whether `document` is an inert template document (see
    /// [`Self::template_contents_owner`]): the nodes whose node document
    /// it is are in template contents.
    pub fn is_inert_template_document(&self, document: NodeId) -> bool {
        self.owners.inert_documents.contains(&document)
    }

    /// DOM §4.5 "adopt" `id` into `document`: remove it from its parent
    /// (recorded), then make `document` the node document of its subtree.
    /// Insertion adopts by itself; this is `document.adoptNode()` and the
    /// creation of nodes for a document script created. A Document node
    /// is never adopted.
    pub fn adopt_node(&mut self, id: NodeId, document: NodeId) {
        if self.is_document(id) || !self.is_document(document) {
            return;
        }
        self.detach(id);
        if self.node_document(id) != document {
            self.set_subtree_owner(id, document);
            // Caches over the subtree now follow `document`'s stamps, and
            // how names and classes match in it may have changed. (The
            // old document's caches cannot see a parentless subtree; the
            // removal above was a change of its own.)
            self.record_document_change(document, super::changes::Change::Tree);
        }
    }

    /// Make the Document node `document` the node document of the new,
    /// parentless node `id` (and its template contents, `document`'s
    /// template contents owner document). The creation methods of a
    /// document script created use this. (No cache can cover a new node,
    /// so this is not recorded as a change.)
    pub fn assign_to_document(&mut self, id: NodeId, document: NodeId) {
        if self.parent(id).is_none()
            && !self.is_document(id)
            && self.is_document(document)
            && self.node_document(id) != document
        {
            self.set_subtree_owner(id, document);
        }
    }

    /// DOM §4.5 `createElement(localName)` on the Document node
    /// `document`: InvalidCharacterError unless `local` is a valid element
    /// local name; lowercased in HTML documents; in the HTML namespace in
    /// HTML and XHTML documents, else in no namespace. The element's node
    /// document is `document`.
    pub fn create_element_in(&mut self, document: NodeId, local: &str) -> Result<NodeId, DomError> {
        if !is_valid_element_local_name(local) {
            return Err(DomError::InvalidCharacter);
        }
        let info = self.document_info(document);
        let local = if info.kind == DocumentKind::Html {
            Atom::from_ascii_lowercase(local)
        } else {
            Atom::from(local)
        };
        let ns = if info.creates_html_elements() {
            crate::node::Namespace::Html
        } else {
            crate::node::Namespace::None
        };
        let id = self.create_element(QualName::new(None, ns, local), Vec::new());
        self.assign_to_document(id, document);
        Ok(id)
    }

    /// DOM §4.5 `createElementNS(namespace, qualifiedName)` on the Document
    /// node `document` ("internal createElementNS steps": validate and
    /// extract, then create as given).
    pub fn create_element_ns_in(
        &mut self,
        document: NodeId,
        namespace: Option<&str>,
        qualified: &str,
    ) -> Result<NodeId, DomError> {
        let (ns, prefix, local) = validate_and_extract(namespace, qualified, NameContext::Element)?;
        let id = self.create_element(QualName::new(prefix, ns, local), Vec::new());
        self.assign_to_document(id, document);
        Ok(id)
    }

    /// The document element of the Document node `document`: its element
    /// child.
    pub fn document_element_of(&self, document: NodeId) -> Option<NodeId> {
        self.element_children(document).next()
    }

    /// HTML §3.1.3 "the head element" of `document`: the first `head`
    /// child of an `html` document element.
    pub fn head_of(&self, document: NodeId) -> Option<NodeId> {
        let html = self.document_element_of(document)?;
        if !self.is_html_element(html, &atoms::HTML) {
            return None;
        }
        self.element_children(html)
            .find(|&c| self.is_html_element(c, &atoms::HEAD))
    }

    /// HTML §3.1.3 "the body element" of `document`: the first `body` or
    /// `frameset` child of an `html` document element.
    pub fn body_of(&self, document: NodeId) -> Option<NodeId> {
        let html = self.document_element_of(document)?;
        if !self.is_html_element(html, &atoms::HTML) {
            return None;
        }
        self.element_children(html).find(|&c| {
            self.is_html_element(c, &atoms::BODY) || self.is_html_element(c, &atoms::FRAMESET)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml_info() -> DocumentInfo {
        DocumentInfo {
            kind: DocumentKind::Xml,
            ..DocumentInfo::default()
        }
    }

    #[test]
    fn insertion_adopts_into_the_parents_document() {
        let mut d = Document::new();
        let other = d.create_document(xml_info());
        assert_eq!(d.node_document(other), other);
        assert_eq!(d.kind_of(other), DocumentKind::Xml);
        let div = d.create_html_element("div", &[]);
        let span = d.create_html_element("span", &[]);
        d.append_child(div, span).unwrap();
        assert_eq!(d.node_document(span), d.root());
        let generation = d.tree_generation();
        d.append_child(other, div).unwrap();
        assert!(d.tree_generation() != generation);
        assert_eq!(d.node_document(div), other);
        assert_eq!(d.node_document(span), other);
        assert_eq!(d.kind_of(span), DocumentKind::Xml);
        // Moving back into the root document clears the records.
        let body = d.create_html_element("body", &[]);
        d.append_child(d.root(), body).unwrap();
        d.append_child(body, div).unwrap();
        assert_eq!(d.node_document(span), d.root());
        assert!(d.owners.nodes.is_empty());
    }

    #[test]
    fn documents_cannot_be_inserted_and_adopt_detaches() {
        let mut d = Document::new();
        let other = d.create_document(DocumentInfo::default());
        let div = d.create_html_element("div", &[]);
        assert!(d.append_child(div, other).is_err());
        let p = d.create_html_element("p", &[]);
        d.append_child(div, p).unwrap();
        d.adopt_node(p, other);
        assert_eq!(d.parent(p), None);
        assert_eq!(d.node_document(p), other);
        // Template contents belong to the template's document's inert
        // template document, and follow their template into the new
        // document's.
        let t = d.create_html_element("template", &[]);
        let contents = d.template_contents(t).unwrap();
        let inner = d.create_html_element("b", &[]);
        d.append_child(contents, inner).unwrap();
        let page_inert = d.template_contents_owner(d.root());
        assert!(d.is_inert_template_document(page_inert));
        assert_eq!(d.node_document(contents), page_inert);
        assert_eq!(d.node_document(inner), page_inert);
        assert_eq!(d.template_contents_owner(page_inert), page_inert);
        d.adopt_node(t, other);
        let other_inert = d.template_contents_owner(other);
        assert_ne!(other_inert, page_inert);
        assert_eq!(d.node_document(t), other);
        assert_eq!(d.node_document(inner), other_inert);
        // Moving a node out of the contents adopts it back.
        let body = d.create_html_element("body", &[]);
        d.append_child(d.root(), body).unwrap();
        d.append_child(body, inner).unwrap();
        assert_eq!(d.node_document(inner), d.root());
        // Copies of the contents (and of templates) get the same owners.
        let copy = d.clone_node(contents, true);
        assert_eq!(d.node_document(copy), other_inert);
        let t2 = d.create_html_element("template", &[]);
        let i2 = d.create_html_element("i", &[]);
        d.append_child(d.template_contents(t2).unwrap(), i2)
            .unwrap();
        let t2_copy = d.clone_node(t2, true);
        let i2_copy = d
            .first_child(d.template_contents(t2_copy).unwrap())
            .unwrap();
        assert_eq!(d.node_document(i2_copy), page_inert);
    }

    #[test]
    fn clones_keep_their_document() {
        let mut d = Document::new();
        let other = d.create_document(xml_info());
        let div = d.create_html_element("div", &[]);
        let b = d.create_html_element("b", &[]);
        d.append_child(div, b).unwrap();
        d.adopt_node(div, other);
        let copy = d.clone_node(div, true);
        let b_copy = d.first_child(copy).unwrap();
        assert_eq!(d.node_document(copy), other);
        assert_eq!(d.node_document(b_copy), other);
        d.append_child(other, div).unwrap();
        let doc_copy = d.clone_node(other, true);
        assert!(d.is_document(doc_copy));
        assert_eq!(d.document_info(doc_copy).kind, DocumentKind::Xml);
        let element = d.document_element_of(doc_copy).unwrap();
        assert_eq!(d.node_document(element), doc_copy);
    }

    #[test]
    fn head_and_body_of_a_script_document() {
        let mut d = Document::new();
        let other = d.create_document(DocumentInfo::default());
        let html = d.create_html_element("html", &[]);
        let head = d.create_html_element("head", &[]);
        let body = d.create_html_element("body", &[]);
        d.append_child(other, html).unwrap();
        d.append_child(html, head).unwrap();
        d.append_child(html, body).unwrap();
        assert_eq!(d.document_element_of(other), Some(html));
        assert_eq!(d.head_of(other), Some(head));
        assert_eq!(d.body_of(other), Some(body));
        assert_eq!(d.body(), None);
        assert_eq!(
            DocumentInfo::default().content_type(),
            "text/html",
            "the default content type follows the type"
        );
        assert_eq!(xml_info().content_type(), "application/xml");
        assert!(!xml_info().creates_html_elements());
    }
}
