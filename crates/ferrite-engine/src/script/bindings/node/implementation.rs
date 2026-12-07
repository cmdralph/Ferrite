//! DOM §4.5.1 `DOMImplementation`: creating doctypes and documents.
//!
//! Documents created here are Document nodes in the page's arena with no
//! browsing context; their origin is the page's.

use std::rc::Rc;

use ferrite_dom::document::DocumentInfo;
use ferrite_dom::error::DomError;
use ferrite_dom::names::is_valid_doctype_name;
use ferrite_dom::{Document, DocumentKind, Namespace, NodeData, NodeId, QuirksMode};
use ferrite_script::{CallArgs, ErrorKind, InterfaceDef, Object, Realm, Throw, Value};

use super::base::methods;
use crate::script::bindings::dom_exception::throw_dom_error;
use crate::script::bindings::webidl::{
    dom_string, dom_string_null_empty, nullable_dom_string, require_args, this_data,
};
use crate::script::bindings::wrap::{node_of, node_value};
use crate::script::bindings::{host, with_doc};

/// The host data of a `DOMImplementation`: its document.
struct ImplementationData(NodeId);

pub(crate) const DOM_IMPLEMENTATION: InterfaceDef = InterfaceDef {
    name: "DOMImplementation",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: methods![
        "createDocumentType" / 3 => create_document_type,
        "createDocument" / 2 => create_document,
        "createHTMLDocument" / 0 => create_html_document,
        "hasFeature" / 0 => has_feature,
    ],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// `document.implementation`: one object per document (`[SameObject]`).
pub(super) fn of(realm: &mut dyn Realm, document: NodeId) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.node;
    if let Some(object) = state.implementations.borrow().get(&document) {
        return Ok(object.clone());
    }
    let object =
        realm.new_platform_object("DOMImplementation", Rc::new(ImplementationData(document)))?;
    state
        .implementations
        .borrow_mut()
        .insert(document, object.clone());
    Ok(object)
}

fn this_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    Ok(this_data::<ImplementationData>(realm, args)?.0)
}

/// `createDocumentType(qualifiedName, publicId, systemId)`:
/// InvalidCharacterError unless the name is a valid doctype name.
fn create_document_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 3, "DOMImplementation.createDocumentType")?;
    let name = dom_string(realm, args.arg(0))?;
    let public_id = dom_string(realm, args.arg(1))?;
    let system_id = dom_string(realm, args.arg(2))?;
    if !is_valid_doctype_name(&name) {
        return Err(throw_dom_error(realm, &DomError::InvalidCharacter));
    }
    let doctype = with_doc(realm, |doc| {
        let doctype = doc.create_doctype(name, public_id, system_id);
        doc.assign_to_document(doctype, document);
        doctype
    })?;
    node_value(realm, Some(doctype))
}

/// `createDocument(namespace, qualifiedName, doctype)`: an
/// `XMLDocument` holding the doctype and an element named
/// `qualifiedName` (none for the empty string), whose content type
/// follows the namespace.
fn create_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    require_args(realm, args, 2, "DOMImplementation.createDocument")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let qualified = dom_string_null_empty(realm, args.arg(1))?;
    // `optional DocumentType? doctype = null`.
    let doctype = match args.arg(2) {
        Value::Undefined | Value::Null => None,
        v => {
            let node = node_of(realm, v);
            let is_doctype = match node {
                Some(n) => with_doc(realm, |doc| matches!(doc.data(n), NodeData::Doctype(_)))?,
                None => false,
            };
            if !is_doctype {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to execute 'createDocument' on 'DOMImplementation': parameter 3 is not of type 'DocumentType'.",
                ));
            }
            node
        }
    };
    let created = with_doc(realm, |doc| {
        new_xml_document(doc, namespace.as_deref(), &qualified, doctype)
    })?
    .map_err(|e| throw_dom_error(realm, &e))?;
    node_value(realm, Some(created))
}

/// DOM §4.5.1 `createDocument()` steps 1–7.
fn new_xml_document(
    doc: &mut Document,
    namespace: Option<&str>,
    qualified: &str,
    doctype: Option<NodeId>,
) -> Result<NodeId, DomError> {
    let content_type = match namespace {
        Some(Namespace::HTML_URL) => "application/xhtml+xml",
        Some(Namespace::SVG_URL) => "image/svg+xml",
        _ => "application/xml",
    };
    let document = doc.create_document(DocumentInfo {
        kind: DocumentKind::Xml,
        content_type: Some(content_type.into()),
        url: None,
        quirks_mode: QuirksMode::NoQuirks,
    });
    let element = if qualified.is_empty() {
        None
    } else {
        Some(doc.create_element_ns_in(document, namespace, qualified)?)
    };
    if let Some(doctype) = doctype {
        doc.pre_append(doctype, document)?;
    }
    if let Some(element) = element {
        doc.pre_append(element, document)?;
    }
    Ok(document)
}

/// `createHTMLDocument(title)`: an HTML document with a doctype, `html`,
/// `head` (with a `title` when one is given) and `body`. An `undefined`
/// title is missing (WebIDL §3.7.6).
fn create_html_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    let title = match args.arg(0) {
        Value::Undefined => None,
        v => Some(dom_string(realm, v)?),
    };
    let created = with_doc(realm, |doc| new_html_document(doc, title))?
        .map_err(|e| throw_dom_error(realm, &e))?;
    node_value(realm, Some(created))
}

/// DOM §4.5.1 `createHTMLDocument()` steps 1–7.
fn new_html_document(doc: &mut Document, title: Option<String>) -> Result<NodeId, DomError> {
    let document = doc.create_document(DocumentInfo {
        kind: DocumentKind::Html,
        content_type: None,
        url: None,
        quirks_mode: QuirksMode::NoQuirks,
    });
    let doctype = doc.create_doctype("html", "", "");
    doc.assign_to_document(doctype, document);
    doc.pre_append(doctype, document)?;
    let html = doc.create_element_in(document, "html")?;
    doc.pre_append(html, document)?;
    let head = doc.create_element_in(document, "head")?;
    doc.pre_append(head, html)?;
    if let Some(title) = title {
        let element = doc.create_element_in(document, "title")?;
        doc.pre_append(element, head)?;
        let text = doc.create_text(title);
        doc.pre_append(text, element)?;
    }
    let body = doc.create_element_in(document, "body")?;
    doc.pre_append(body, html)?;
    Ok(document)
}

/// `hasFeature()`: always true (DOM §4.5.1, a legacy no-op).
fn has_feature(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    Ok(Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_documents_have_their_own_type_and_tree() {
        let mut doc = Document::new();
        let html_doc = new_html_document(&mut doc, Some("T".into())).unwrap();
        assert_eq!(doc.document_info(html_doc).kind, DocumentKind::Html);
        let body = doc.body_of(html_doc).unwrap();
        assert_eq!(doc.node_document(body), html_doc);
        assert!(doc.head_of(html_doc).is_some());
        assert!(!doc.is_connected(body));

        let svg = new_xml_document(&mut doc, Some(Namespace::SVG_URL), "svg", None).unwrap();
        assert_eq!(doc.document_info(svg).content_type(), "image/svg+xml");
        let root = doc.document_element_of(svg).unwrap();
        assert_eq!(doc.node_document(root), svg);

        let empty = new_xml_document(&mut doc, None, "", None).unwrap();
        assert!(doc.first_child(empty).is_none());
        assert_eq!(
            new_xml_document(&mut doc, None, "a:b", None),
            Err(DomError::Namespace)
        );
    }
}
