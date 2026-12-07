//! `Node` and the non-element node interfaces: `Document`
//! (`HTMLDocument`, `XMLDocument`), `DocumentFragment`, `DocumentType`,
//! `CharacterData`, `Text`, `CDATASection`, `Comment`,
//! `ProcessingInstruction` (DOM §4.4–§4.14).

use ferrite_dom::{Document, NodeId};
use ferrite_script::{InterfaceDef, LegacyHooks, Realm, Throw};

use super::with_doc;

const fn interface(name: &'static str, parent: &'static str) -> InterfaceDef {
    InterfaceDef {
        name,
        parent: Some(parent),
        constructor: None,
        constructor_length: 0,
        methods: &[],
        attributes: &[],
        constants: &[],
        static_methods: &[],
        global: true,
    }
}

/// In definition order (parents first).
pub(crate) const INTERFACES: &[InterfaceDef] = &[
    interface("Node", "EventTarget"),
    interface("Document", "Node"),
    interface("HTMLDocument", "Document"),
    interface("XMLDocument", "Document"),
    interface("DocumentFragment", "Node"),
    interface("DocumentType", "Node"),
    interface("CharacterData", "Node"),
    interface("Text", "CharacterData"),
    interface("CDATASection", "Text"),
    interface("Comment", "CharacterData"),
    interface("ProcessingInstruction", "CharacterData"),
];

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in INTERFACES {
        realm.define_interface(def)?;
    }
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct NodeState {}

/// Create the realm's named properties object (`Window` §7.2.2.3 "named
/// access on the Window object") and insert it into the global's prototype
/// chain. Runs after `Window` is installed.
pub(crate) fn install_window_named_properties(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// The named property hooks of `doc`'s wrapper: HTML §3.1.6 "named
/// access" on `HTMLDocument` (`[LegacyOverrideBuiltIns]`); `None` for XML
/// documents.
pub(crate) fn document_legacy_hooks(_doc: &Document) -> Option<&'static LegacyHooks> {
    None
}

/// The node document of `node` (DOM §4.4): the page's document, unless
/// the node was created for or adopted into a document that script
/// created (`document.implementation.createHTMLDocument()`, `new
/// Document()`), which live in the same arena as other `Document` nodes.
pub(crate) fn node_document(realm: &mut dyn Realm, node: NodeId) -> Result<NodeId, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = node;
    with_doc(realm, |doc| doc.root())
}

/// DOM §4.5 "adopt" `node` into the node document of `parent` (no-op when
/// they already match): every binding that inserts a node calls this
/// before inserting.
pub(crate) fn adopt_into(realm: &mut dyn Realm, node: NodeId, parent: NodeId) -> Result<(), Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = (realm, node, parent);
    Ok(())
}
