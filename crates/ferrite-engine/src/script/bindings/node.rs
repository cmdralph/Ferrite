//! `Node` and the non-element node interfaces: `Document`
//! (`HTMLDocument`, `XMLDocument`), `DOMImplementation`,
//! `DocumentFragment`, `DocumentType`, `CharacterData`, `Text`,
//! `CDATASection`, `Comment`, `ProcessingInstruction` (DOM §4.4–§4.14),
//! and named access on the Document and Window (HTML §3.1.6, §7.2.2.3).
//!
//! Documents script creates (`new Document()`,
//! `document.implementation.createHTMLDocument()`, …) are Document nodes
//! in the page's arena ([`Document::create_document`]): they have no
//! browsing context, so their scripts never run, their images never load
//! and they are never rendered (the engine only acts on nodes connected to
//! the page's own Document).
//!
//! Layout: [`base`] (`Node`), [`document`] (`Document` and its
//! subclasses), [`implementation`] (`DOMImplementation`),
//! [`character_data`] (the other node interfaces), [`fields`] (document
//! algorithms that need no realm), [`named`] (named
//! properties), [`scripts`] (script elements moving between documents).

mod base;
mod character_data;
mod cookie;
mod document;
mod fields;
mod implementation;
mod named;
mod scripts;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use ferrite_dom::{Document, NodeId};
use ferrite_script::{InterfaceDef, LegacyHooks, Object, Realm, Throw};

use super::{host, with_doc};

pub(crate) use named::{install_window_named_properties, named_elements};

/// In definition order (parents first).
pub(crate) const INTERFACES: &[InterfaceDef] = &[
    base::NODE,
    document::DOCUMENT,
    document::HTML_DOCUMENT,
    document::XML_DOCUMENT,
    character_data::DOCUMENT_FRAGMENT,
    character_data::DOCUMENT_TYPE,
    character_data::CHARACTER_DATA,
    character_data::TEXT,
    character_data::CDATA_SECTION,
    character_data::COMMENT,
    character_data::PROCESSING_INSTRUCTION,
    implementation::DOM_IMPLEMENTATION,
];

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in INTERFACES {
        realm.define_interface(def)?;
    }
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct NodeState {
    /// Documents whose interface is `Document` itself rather than
    /// `HTMLDocument`/`XMLDocument`: those `new Document()` created, and
    /// their clones (DOM §4.5: a clone "implements the same interfaces").
    plain_documents: RefCell<HashSet<NodeId>>,
    /// `document.implementation` by document (`[SameObject]`).
    implementations: RefCell<HashMap<NodeId, Object>>,
}

impl NodeState {
    /// Whether `document`'s wrapper implements `Document` itself.
    pub(crate) fn is_plain_document(&self, document: NodeId) -> bool {
        self.plain_documents.borrow().contains(&document)
    }

    fn mark_plain_document(&self, document: NodeId) {
        self.plain_documents.borrow_mut().insert(document);
    }
}

/// The named property hooks of the wrapper of the Document node
/// `document`: HTML §3.1.6 "named access" (`[LegacyOverrideBuiltIns]`)
/// for HTML documents (`HTMLDocument`), as in browsers; `None` for XML
/// documents.
pub(crate) fn document_legacy_hooks(
    doc: &Document,
    document: NodeId,
) -> Option<&'static LegacyHooks> {
    named::document_hooks(doc, document)
}

/// The node document of `node` (DOM §4.4): the page's document, unless
/// the node was created for or adopted into a document that script
/// created (`document.implementation.createHTMLDocument()`, `new
/// Document()`), which live in the same arena as other `Document` nodes.
pub(crate) fn node_document(realm: &mut dyn Realm, node: NodeId) -> Result<NodeId, Throw> {
    with_doc(realm, |doc| doc.node_document(node))
}

/// DOM §4.5 "adopt" `node` into the node document of `parent` (no-op when
/// they already match): every binding that inserts a node calls this
/// before inserting.
///
/// The tree change itself (removal from the old parent, the new node
/// document) happens in the insertion, once it is known to be valid.
/// What this adds is the script elements' side of the move: a script that
/// becomes connected in a document script created is prepared there,
/// which marks it "already started" before it finds scripting disabled
/// (HTML §4.12.1.1 steps 7–14), so it never runs, even when it is moved
/// into the page later.
pub(crate) fn adopt_into(realm: &mut dyn Realm, node: NodeId, parent: NodeId) -> Result<(), Throw> {
    let started = with_doc(realm, |doc| {
        scripts::started_by_insertion(doc, node, parent)
    })?;
    mark_already_started(realm, &started)
}

/// Mark `scripts` "already started".
fn mark_already_started(realm: &mut dyn Realm, scripts: &[NodeId]) -> Result<(), Throw> {
    if scripts.is_empty() {
        return Ok(());
    }
    let host = host(realm)?;
    for &script in scripts {
        host.mark_script_already_started(script);
    }
    Ok(())
}
