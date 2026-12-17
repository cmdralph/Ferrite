//! DOM §4.5 `Document` with HTML §3.1's partial interface (`title`,
//! `body`, the collections, `write()`, …), and its subclasses
//! `HTMLDocument` and `XMLDocument`.
//!
//! The page's own Document is the arena's root; documents script created
//! are other Document nodes with no browsing context: `defaultView` is
//! null, `readyState` is "complete", `visibilityState` is "hidden",
//! `currentScript` is null, `write()` does nothing (it would need
//! `document.open()`), and their URL is `about:blank`.

use std::time::SystemTime;

use ferrite_dom::document::DocumentInfo;
use ferrite_dom::{
    Document, DocumentKind, Namespace, NodeData, NodeId, QualName, QuirksMode, atoms,
};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{CallArgs, ErrorKind, InterfaceDef, Realm, Throw, Value};

use super::base::{Insertion, attributes, insert, methods};
use super::cookie::{cookie_get, cookie_set};
use super::{fields, implementation, mark_already_started, scripts};
use crate::script::DocumentWriteError;
use crate::script::bindings::collections::{self, ComputeMembers, Filter};
use crate::script::bindings::dom_exception::{dom_exception, throw_dom_error};
use crate::script::bindings::webidl::{
    boolean, dictionary_member, dom_string, nullable_dom_string, require_args,
};
use crate::script::bindings::wrap::{
    construct_node_object, node_arg, node_of, node_value, this_node,
};
use crate::script::bindings::{attribute_changed, host, post_insert, with_doc, with_page};

pub(super) use fields::script_document_base_url;

/// DOM §4.5 `Document`.
pub(crate) const DOCUMENT: InterfaceDef = InterfaceDef {
    name: "Document",
    parent: Some("Node"),
    constructor: Some(construct),
    constructor_length: 0,
    methods: methods![
        "getElementsByTagName" / 1 => get_elements_by_tag_name,
        "getElementsByTagNameNS" / 2 => get_elements_by_tag_name_ns,
        "getElementsByClassName" / 1 => get_elements_by_class_name,
        "createElement" / 1 => create_element,
        "createElementNS" / 2 => create_element_ns,
        "createDocumentFragment" / 0 => create_document_fragment,
        "createTextNode" / 1 => create_text_node,
        "createCDATASection" / 1 => create_cdata_section,
        "createComment" / 1 => create_comment,
        "createProcessingInstruction" / 2 => create_processing_instruction,
        "importNode" / 1 => import_node,
        "adoptNode" / 1 => adopt_node,
        "getElementsByName" / 1 => get_elements_by_name,
        "write" / 0 => write,
        "writeln" / 0 => writeln,
    ],
    attributes: attributes![
        "implementation" => implementation,
        "URL" => url,
        "documentURI" => url,
        "compatMode" => compat_mode,
        "characterSet" => character_set,
        "charset" => character_set,
        "inputEncoding" => character_set,
        "contentType" => content_type,
        "doctype" => doctype,
        "documentElement" => document_element,
        "domain" => domain_get / domain_set,
        "cookie" => cookie_get / cookie_set,
        "referrer" => referrer,
        "lastModified" => last_modified,
        "readyState" => ready_state,
        "title" => title_get / title_set,
        "dir" => dir_get / dir_set,
        "body" => body_get / body_set,
        "head" => head,
        "images" => images,
        "embeds" => embeds,
        "plugins" => embeds,
        "links" => links,
        "forms" => forms,
        "scripts" => scripts_collection,
        "anchors" => anchors,
        "applets" => applets,
        "currentScript" => current_script,
        "defaultView" => default_view,
        "visibilityState" => visibility_state,
        "hidden" => hidden,
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// HTML §3.1.1: the HTML flavour of `Document` (every HTML document's
/// interface in browsers).
pub(crate) const HTML_DOCUMENT: InterfaceDef = InterfaceDef {
    name: "HTMLDocument",
    parent: Some("Document"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// DOM §4.6 `XMLDocument`.
pub(crate) const XML_DOCUMENT: InterfaceDef = InterfaceDef {
    name: "XMLDocument",
    parent: Some("Document"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// The Document node `this` wraps: "Illegal invocation" for other nodes.
pub(super) fn this_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    let node = this_node(realm, args)?;
    if with_doc(realm, |doc| doc.is_document(node))? {
        Ok(node)
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// Whether `document` is the page's own document (the one with a
/// browsing context).
fn is_page_document(realm: &mut dyn Realm, document: NodeId) -> Result<bool, Throw> {
    with_doc(realm, |doc| document == doc.root())
}

/// `new Document()` (DOM §4.5): an empty XML document whose interface is
/// `Document` itself.
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = with_doc(realm, |doc| {
        doc.create_document(DocumentInfo {
            kind: DocumentKind::Xml,
            content_type: None,
            url: None,
            quirks_mode: QuirksMode::NoQuirks,
        })
    })?;
    host(realm)?.bindings.node.mark_plain_document(document);
    let object = construct_node_object(realm, document, args.new_target, "Document")?;
    Ok(Value::Object(object))
}

/// A getter reading one string about the document.
fn string_of(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: fn(&Document, NodeId) -> String,
) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    Ok(Value::String(with_doc(realm, |doc| f(doc, document))?))
}

/// A getter reading one optional node of the document.
fn node_of_document(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: fn(&Document, NodeId) -> Option<NodeId>,
) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let node = with_doc(realm, |doc| f(doc, document))?;
    node_value(realm, node)
}

fn implementation(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    Ok(Value::Object(implementation::of(realm, document)?))
}

/// `URL`/`documentURI`.
fn url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let url = with_page(realm, |page| {
        if document == page.doc.root() {
            page.url.to_string()
        } else {
            fields::script_document_url(&page.doc, document)
        }
    })?;
    Ok(Value::String(url))
}

fn compat_mode(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    string_of(realm, args, |doc, d| {
        match doc.quirks_mode_of(d) {
            QuirksMode::Quirks => "BackCompat",
            _ => "CSS1Compat",
        }
        .to_owned()
    })
}

/// `characterSet` (and its aliases): the page's encoding; UTF-8 for
/// documents script created.
fn character_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let name = with_page(realm, |page| {
        if document == page.doc.root() {
            page.encoding().name()
        } else {
            "UTF-8"
        }
    })?;
    Ok(Value::from(name))
}

fn content_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    string_of(realm, args, |doc, d| {
        doc.document_info(d).content_type().to_owned()
    })
}

fn doctype(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    node_of_document(realm, args, fields::doctype)
}

fn document_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    node_of_document(realm, args, |doc, d| doc.document_element_of(d))
}

/// `domain` (HTML §7.5.2): the effective domain of the origin, which
/// documents script created share with the page.
fn domain_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    let domain = with_page(realm, |page| fields::effective_domain(&page.url))?;
    Ok(Value::String(domain.unwrap_or_default()))
}

/// Setting `domain`: SecurityError without a browsing context, for an
/// opaque origin, or for a value that is neither the effective domain nor
/// a registrable suffix of it. Agent clusters are origin-keyed here (as
/// in current browsers), so a valid value changes nothing.
fn domain_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.domain")?;
    let value = dom_string(realm, args.arg(0))?;
    let allowed = with_page(realm, |page| {
        if document != page.doc.root() {
            return false;
        }
        fields::effective_domain(&page.url)
            .is_some_and(|d| fields::is_registrable_suffix_or_equal(&value, &d))
    })?;
    if !allowed {
        let message = format!("Assignment of '{value}' to document.domain is not allowed.");
        return Err(dom_exception(realm, "SecurityError", &message));
    }
    Ok(Value::Undefined)
}

/// `referrer`: the engine does not keep the referrer a navigation was
/// made with, so it is the empty string ("no referrer").
fn referrer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    Ok(Value::from(""))
}

/// `lastModified`: the modification time is not known (no
/// `Last-Modified` is kept), so it is the current time.
fn last_modified(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_document(realm, args)?;
    Ok(Value::String(fields::last_modified(SystemTime::now())))
}

/// `readyState`: the page's document readiness; documents script created
/// are "complete" (HTML §3.1.3: the initial readiness).
fn ready_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    if !is_page_document(realm, document)? {
        return Ok(Value::from("complete"));
    }
    Ok(Value::from(host(realm)?.ready_state().as_str()))
}

fn title_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    string_of(realm, args, fields::title)
}

/// Setting `title` (HTML §3.1.3): replace the title element's children
/// with the text, creating the element when the document has a place for
/// it.
fn title_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.title")?;
    let value = dom_string(realm, args.arg(0))?;
    let target = with_doc(realm, |doc| fields::title_target(doc, document))?;
    let element = match target {
        fields::TitleTarget::Nowhere => return Ok(Value::Undefined),
        fields::TitleTarget::Existing(element) => element,
        fields::TitleTarget::NewSvg(svg) => {
            let element = with_doc(realm, |doc| {
                doc.create_element_ns_in(document, Some(Namespace::SVG_URL), "title")
            })?
            .map_err(|e| throw_dom_error(realm, &e))?;
            let first = with_doc(realm, |doc| doc.first_child(svg))?;
            insert(realm, element, svg, Insertion::Before(first))?;
            element
        }
        fields::TitleTarget::NewHtml(head) => {
            let element = with_doc(realm, |doc| doc.create_element_in(document, "title"))?
                .map_err(|e| throw_dom_error(realm, &e))?;
            insert(realm, element, head, Insertion::Before(None))?;
            element
        }
    };
    let text = with_doc(realm, |doc| {
        doc.set_text_content(element, Some(&value));
        doc.first_child(element)
    })?;
    if let Some(text) = text {
        post_insert(realm, &[text])?;
    }
    Ok(Value::Undefined)
}

/// `dir`: the `html` element's `dir`, limited to known values.
fn dir_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    string_of(realm, args, |doc, d| {
        let value = fields::html_element(doc, d)
            .and_then(|e| doc.element(e)?.get_attr(&fields::dir_attribute()));
        fields::known_dir(value).to_owned()
    })
}

/// Setting `dir`: sets the `html` element's attribute; nothing without
/// one.
fn dir_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.dir")?;
    let value = dom_string(realm, args.arg(0))?;
    let local = fields::dir_attribute();
    let element = with_doc(realm, |doc| {
        let element = fields::html_element(doc, document)?;
        doc.set_attribute(element, QualName::attr(local.clone()), value);
        Some(element)
    })?;
    if let Some(element) = element {
        attribute_changed(realm, element, &local)?;
    }
    Ok(Value::Undefined)
}

fn body_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    node_of_document(realm, args, |doc, d| doc.body_of(d))
}

/// Setting `body` (HTML §3.1.3): the value must be a `body` or `frameset`
/// element; it replaces the body element, or is appended to the document
/// element.
fn body_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.body")?;
    // `HTMLElement?`.
    let value = match args.arg(0) {
        Value::Null | Value::Undefined => None,
        v => {
            let element = node_of(realm, v);
            let html = match element {
                Some(e) => with_doc(realm, |doc| {
                    doc.element(e).is_some_and(|d| d.name.ns == Namespace::Html)
                })?,
                None => false,
            };
            if !html {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to set 'body' on 'Document': The provided value is not of type 'HTMLElement'.",
                ));
            }
            element
        }
    };
    let plan = with_doc(realm, |doc| {
        let new = value.filter(|&v| {
            doc.is_html_element(v, &atoms::BODY) || doc.is_html_element(v, &atoms::FRAMESET)
        })?;
        let old = doc.body_of(document);
        Some((new, old, doc.document_element_of(document)))
    })?;
    let Some((new, old, root)) = plan else {
        return Err(hierarchy_error(realm));
    };
    match (old, root) {
        (Some(old), _) if old == new => Ok(Value::Undefined),
        (Some(old), _) => {
            let parent = with_doc(realm, |doc| doc.parent(old))?;
            if let Some(parent) = parent {
                insert(realm, new, parent, Insertion::Replace(old))?;
            }
            Ok(Value::Undefined)
        }
        (None, Some(root)) => {
            insert(realm, new, root, Insertion::Before(None))?;
            Ok(Value::Undefined)
        }
        (None, None) => Err(hierarchy_error(realm)),
    }
}

fn hierarchy_error(realm: &mut dyn Realm) -> Throw {
    throw_dom_error(realm, &ferrite_dom::error::DomError::HierarchyRequest)
}

fn head(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    node_of_document(realm, args, |doc, d| doc.head_of(d))
}

/// A fixed collection rooted at the document.
fn fixed(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    name: &'static str,
    compute: ComputeMembers,
) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let c = collections::html_collection(realm, document, Filter::Custom { name, compute })?;
    Ok(Value::Object(c))
}

fn images(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "images", fields::images)
}

/// `embeds` and `plugins` (the same object).
fn embeds(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "embeds", fields::embeds)
}

fn links(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "links", fields::links)
}

fn forms(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "forms", fields::forms)
}

fn scripts_collection(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "scripts", fields::scripts)
}

fn anchors(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "anchors", fields::anchors)
}

fn applets(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    fixed(realm, args, "applets", fields::applets)
}

/// `currentScript`: the running script element of the page; null in
/// documents script created.
fn current_script(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    if !is_page_document(realm, document)? {
        return Ok(Value::Null);
    }
    let script = host(realm)?.current_script();
    node_value(realm, script)
}

/// `defaultView`: the window of the page's document; null for documents
/// without a browsing context.
fn default_view(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    if is_page_document(realm, document)? {
        Ok(Value::Object(realm.global()))
    } else {
        Ok(Value::Null)
    }
}

/// `visibilityState` (HTML §6.2.1): the page is shown while it runs
/// script; documents without a browsing context are "hidden".
fn visibility_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let visible = is_page_document(realm, document)?;
    Ok(Value::from(if visible { "visible" } else { "hidden" }))
}

fn hidden(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    Ok(Value::Bool(!is_page_document(realm, document)?))
}

fn get_elements_by_tag_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.getElementsByTagName")?;
    let name = dom_string(realm, args.arg(0))?;
    let c = collections::html_collection(realm, document, Filter::TagName(&name))?;
    Ok(Value::Object(c))
}

fn get_elements_by_tag_name_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 2, "Document.getElementsByTagNameNS")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    let filter = Filter::TagNameNs(namespace.as_deref().filter(|n| !n.is_empty()), &local);
    Ok(Value::Object(collections::html_collection(
        realm, document, filter,
    )?))
}

fn get_elements_by_class_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.getElementsByClassName")?;
    let names = dom_string(realm, args.arg(0))?;
    let c = collections::html_collection(realm, document, Filter::ClassNames(&names))?;
    Ok(Value::Object(c))
}

/// `getElementsByName(elementName)` (HTML §3.1.5): a new live NodeList.
fn get_elements_by_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.getElementsByName")?;
    let name = dom_string(realm, args.arg(0))?;
    Ok(Value::Object(collections::elements_by_name_list(
        realm, document, &name,
    )?))
}

/// The `(DOMString or ElementCreationOptions) options` argument (DOM
/// §4.5): a dictionary for objects, null and undefined, else a string.
/// Its `is` value names a customized built-in element, which needs a
/// custom element definition; there are none, so it is converted and
/// otherwise ignored.
fn element_creation_options(realm: &mut dyn Realm, options: &Value) -> Result<(), Throw> {
    match options {
        Value::Object(_) => {
            let is = dictionary_member(realm, options, "is")?;
            if !is.is_undefined() {
                dom_string(realm, &is)?;
            }
        }
        Value::Undefined | Value::Null => {}
        v => {
            dom_string(realm, v)?;
        }
    }
    Ok(())
}

/// `createElement(localName, options)`.
fn create_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.createElement")?;
    let local = dom_string(realm, args.arg(0))?;
    element_creation_options(realm, args.arg(1))?;
    let element = with_doc(realm, |doc| doc.create_element_in(document, &local))?
        .map_err(|e| throw_dom_error(realm, &e))?;
    node_value(realm, Some(element))
}

/// `createElementNS(namespace, qualifiedName, options)`.
fn create_element_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 2, "Document.createElementNS")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let qualified = dom_string(realm, args.arg(1))?;
    element_creation_options(realm, args.arg(2))?;
    let element = with_doc(realm, |doc| {
        doc.create_element_ns_in(document, namespace.as_deref(), &qualified)
    })?
    .map_err(|e| throw_dom_error(realm, &e))?;
    node_value(realm, Some(element))
}

/// Create a node with `create` and make `document` its node document.
fn create_in(
    realm: &mut dyn Realm,
    document: NodeId,
    create: impl FnOnce(&mut Document) -> NodeId,
) -> Result<Value, Throw> {
    let node = with_doc(realm, |doc| {
        let node = create(doc);
        doc.assign_to_document(node, document);
        node
    })?;
    node_value(realm, Some(node))
}

fn create_document_fragment(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    create_in(realm, document, Document::create_fragment)
}

fn create_text_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.createTextNode")?;
    let data = dom_string(realm, args.arg(0))?;
    create_in(realm, document, |doc| doc.create_text(data))
}

/// `createCDATASection(data)`: NotSupportedError in HTML documents;
/// InvalidCharacterError for data containing `]]>`. CDATASection nodes
/// do not exist in this DOM, so XML documents cannot create one either.
fn create_cdata_section(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.createCDATASection")?;
    let data = dom_string(realm, args.arg(0))?;
    let kind = with_doc(realm, |doc| doc.document_info(document).kind)?;
    if kind == DocumentKind::Html {
        return Err(dom_exception(
            realm,
            "NotSupportedError",
            "CDATA sections cannot be created in HTML documents.",
        ));
    }
    if data.contains("]]>") {
        return Err(dom_exception(
            realm,
            "InvalidCharacterError",
            "CDATA section data cannot contain ']]>'.",
        ));
    }
    report(
        CompatArea::Script,
        "Document.createCDATASection",
        "CDATASection nodes are not supported",
    );
    Err(dom_exception(
        realm,
        "NotSupportedError",
        "CDATASection nodes are not supported.",
    ))
}

fn create_comment(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.createComment")?;
    let data = dom_string(realm, args.arg(0))?;
    create_in(realm, document, |doc| doc.create_comment(data))
}

/// `createProcessingInstruction(target, data)`: InvalidCharacterError
/// unless `target` is an XML `Name` and `data` lacks `?>`.
fn create_processing_instruction(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 2, "Document.createProcessingInstruction")?;
    let target = dom_string(realm, args.arg(0))?;
    let data = dom_string(realm, args.arg(1))?;
    if !fields::is_xml_name(&target) || data.contains("?>") {
        return Err(throw_dom_error(
            realm,
            &ferrite_dom::error::DomError::InvalidCharacter,
        ));
    }
    create_in(realm, document, |doc| {
        doc.create_processing_instruction(target, data)
    })
}

/// The `(boolean or ImportNodeOptions) options = false` argument of
/// `importNode()`: whether to copy the subtree. A dictionary (an object,
/// null) copies it unless `selfOnly`; other values convert to boolean.
fn import_subtree(realm: &mut dyn Realm, options: &Value) -> Result<bool, Throw> {
    match options {
        Value::Undefined => Ok(false),
        Value::Object(_) | Value::Null => {
            let self_only = dictionary_member(realm, options, "selfOnly")?;
            Ok(!boolean(&self_only))
        }
        v => Ok(boolean(v)),
    }
}

/// `importNode(node, options)` (DOM §4.5): NotSupportedError for
/// documents; otherwise a copy whose node document is this document.
fn import_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.importNode")?;
    let node = node_arg(realm, args, 0, "Document.importNode")?;
    let deep = import_subtree(realm, args.arg(1))?;
    let copied = with_page(realm, |page| {
        if page.doc.is_document(node) {
            return None;
        }
        let copy = page.doc.clone_node(node, deep);
        page.doc.assign_to_document(copy, document);
        let started = scripts::started_in_clone(&page.doc, node, copy, deep, |n| {
            page.script_already_started(n)
        });
        Some((copy, started))
    })?;
    let Some((copy, started)) = copied else {
        return Err(throw_dom_error(
            realm,
            &ferrite_dom::error::DomError::NotSupported,
        ));
    };
    mark_already_started(realm, &started)?;
    node_value(realm, Some(copy))
}

/// `adoptNode(node)` (DOM §4.5): NotSupportedError for documents; a
/// template's contents stay with their template; anything else moves to
/// this document.
fn adopt_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.adoptNode")?;
    let node = node_arg(realm, args, 0, "Document.adoptNode")?;
    let adopted = with_doc(realm, |doc| {
        if doc.is_document(node) {
            return false;
        }
        let hosted = matches!(doc.data(node), NodeData::DocumentFragment)
            && doc.fragment_host(node).is_some();
        if !hosted {
            doc.adopt_node(node, document);
        }
        true
    })?;
    if !adopted {
        return Err(throw_dom_error(
            realm,
            &ferrite_dom::error::DomError::NotSupported,
        ));
    }
    Ok(args.arg(0).clone())
}

/// `write(...text)`.
fn write(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    write_steps(realm, args, false)
}

/// `writeln(...text)`: `write` with a trailing newline.
fn writeln(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    write_steps(realm, args, true)
}

/// HTML §8.4.3 "document write steps": InvalidStateError for XML
/// documents; the page's document writes at its parser's insertion point;
/// documents script created have no parser, so writing would need
/// `document.open()`, which is not supported: the call is ignored.
fn write_steps(realm: &mut dyn Realm, args: &CallArgs<'_>, newline: bool) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let mut text = String::new();
    for v in args.args {
        text.push_str(&dom_string(realm, v)?);
    }
    if newline {
        text.push('\n');
    }
    let (page, kind) = with_doc(realm, |doc| {
        (document == doc.root(), doc.document_info(document).kind)
    })?;
    if kind == DocumentKind::Xml {
        return Err(invalid_write(realm));
    }
    if !page {
        report(
            CompatArea::Script,
            "document.write on a document without a browsing context (document.open is not supported; ignored)",
            "",
        );
        return Ok(Value::Undefined);
    }
    let host = host(realm)?;
    match host.document_write(realm, &text) {
        Ok(()) => Ok(Value::Undefined),
        Err(DocumentWriteError::InvalidState) => Err(invalid_write(realm)),
    }
}

fn invalid_write(realm: &mut dyn Realm) -> Throw {
    dom_exception(
        realm,
        "InvalidStateError",
        "document.write() is not allowed in XML documents.",
    )
}
