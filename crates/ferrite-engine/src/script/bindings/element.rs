//! `Element` (DOM §4.9), `Attr` (§4.9.2) and `NamedNodeMap` (§4.9.1), the
//! `ParentNode`/`NonElementParentNode`/`NonDocumentTypeChildNode`/
//! `ChildNode` mixins (DOM §4.2.4, §4.2.6–§4.2.8), and markup insertion
//! (`innerHTML`, `outerHTML`, `insertAdjacentHTML`; HTML "DOM parsing and
//! serialization APIs").
//!
//! Layout:
//! - this file: the `Element` interface's own members (names, reflected
//!   `id`/`className`/`slot`, the attribute methods, selectors, the
//!   `getElementsBy*` collections, `insertAdjacentElement`/`Text`), the
//!   install steps and the area's state;
//! - [`attr`]: `Attr` objects (one per element attribute, cached) and
//!   `NamedNodeMap`, plus `Document.createAttribute(NS)`;
//! - [`mixins`]: the node mixins, added to the interfaces that include
//!   them in [`install_mixins`];
//! - [`markup`]: fragment parsing and serialization.
//!
//! Every attribute change goes through ferrite_dom's journaled
//! `set_attribute`/`remove_attribute` and is followed by
//! [`super::attribute_changed`] for attributes in no namespace (HTML
//! §8.1.8.1: only those are event handler content attributes); every
//! insertion adopts the inserted node first ([`node::adopt_into`]) and
//! runs [`post_insert`] afterwards.
//!
//! Not in this pass (absent rather than faked): shadow DOM
//! (`attachShadow`, `shadowRoot`), `animate`, `requestFullscreen`,
//! `getHTML`/`setHTMLUnsafe`. Geometry (`getBoundingClientRect`,
//! `client*`, `scroll*`) is [`super::geometry`].

mod attr;
mod markup;
mod mixins;

use std::cell::RefCell;

use ferrite_css::query;
use ferrite_dom::error::DomError;
use ferrite_dom::names::{self, NameContext, qualified_name, qualified_name_is};
use ferrite_dom::tree::AdjacentPosition;
use ferrite_dom::{Atom, Document, DocumentKind, Namespace, NodeData, NodeId, QualName, atoms};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Realm, Throw, Value,
};

use super::collections::{self, Filter};
use super::dom_exception::throw_dom_error;
use super::webidl::{boolean, dom_string, nullable_dom_string, require_args};
use super::wrap::{node_arg, node_value, this_node};
use super::{host, node, post_insert, with_doc};

/// DOM §4.9 `Element`.
pub(crate) const ELEMENT: InterfaceDef = InterfaceDef {
    name: "Element",
    parent: Some("Node"),
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "hasAttributes",
            length: 0,
            f: has_attributes,
        },
        MethodDef {
            name: "getAttributeNames",
            length: 0,
            f: get_attribute_names,
        },
        MethodDef {
            name: "getAttribute",
            length: 1,
            f: get_attribute,
        },
        MethodDef {
            name: "getAttributeNS",
            length: 2,
            f: get_attribute_ns,
        },
        MethodDef {
            name: "setAttribute",
            length: 2,
            f: set_attribute,
        },
        MethodDef {
            name: "setAttributeNS",
            length: 3,
            f: set_attribute_ns,
        },
        MethodDef {
            name: "removeAttribute",
            length: 1,
            f: remove_attribute,
        },
        MethodDef {
            name: "removeAttributeNS",
            length: 2,
            f: remove_attribute_ns,
        },
        MethodDef {
            name: "toggleAttribute",
            length: 1,
            f: toggle_attribute,
        },
        MethodDef {
            name: "hasAttribute",
            length: 1,
            f: has_attribute,
        },
        MethodDef {
            name: "hasAttributeNS",
            length: 2,
            f: has_attribute_ns,
        },
        MethodDef {
            name: "getAttributeNode",
            length: 1,
            f: attr::get_attribute_node,
        },
        MethodDef {
            name: "getAttributeNodeNS",
            length: 2,
            f: attr::get_attribute_node_ns,
        },
        MethodDef {
            name: "setAttributeNode",
            length: 1,
            f: attr::set_attribute_node,
        },
        MethodDef {
            name: "setAttributeNodeNS",
            length: 1,
            f: attr::set_attribute_node_ns,
        },
        MethodDef {
            name: "removeAttributeNode",
            length: 1,
            f: attr::remove_attribute_node,
        },
        MethodDef {
            name: "closest",
            length: 1,
            f: closest,
        },
        MethodDef {
            name: "matches",
            length: 1,
            f: matches,
        },
        MethodDef {
            name: "webkitMatchesSelector",
            length: 1,
            f: webkit_matches_selector,
        },
        MethodDef {
            name: "getElementsByTagName",
            length: 1,
            f: get_elements_by_tag_name,
        },
        MethodDef {
            name: "getElementsByTagNameNS",
            length: 2,
            f: get_elements_by_tag_name_ns,
        },
        MethodDef {
            name: "getElementsByClassName",
            length: 1,
            f: get_elements_by_class_name,
        },
        MethodDef {
            name: "insertAdjacentElement",
            length: 2,
            f: insert_adjacent_element,
        },
        MethodDef {
            name: "insertAdjacentText",
            length: 2,
            f: insert_adjacent_text,
        },
        MethodDef {
            name: "insertAdjacentHTML",
            length: 2,
            f: markup::insert_adjacent_html,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "namespaceURI",
            get: get_namespace_uri,
            set: None,
        },
        AttributeDef {
            name: "prefix",
            get: get_prefix,
            set: None,
        },
        AttributeDef {
            name: "localName",
            get: get_local_name,
            set: None,
        },
        AttributeDef {
            name: "tagName",
            get: get_tag_name,
            set: None,
        },
        AttributeDef {
            name: "id",
            get: get_id,
            set: Some(set_id),
        },
        AttributeDef {
            name: "className",
            get: get_class_name,
            set: Some(set_class_name),
        },
        AttributeDef {
            name: "classList",
            get: get_class_list,
            set: Some(set_class_list),
        },
        AttributeDef {
            name: "slot",
            get: get_slot,
            set: Some(set_slot),
        },
        AttributeDef {
            name: "attributes",
            get: attr::get_attributes,
            set: None,
        },
        AttributeDef {
            name: "innerHTML",
            get: markup::get_inner_html,
            set: Some(markup::set_inner_html),
        },
        AttributeDef {
            name: "outerHTML",
            get: markup::get_outer_html,
            set: Some(markup::set_outer_html),
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `Element`, `Attr` and `NamedNodeMap`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&ELEMENT)?;
    attr::install(realm)
}

/// Add the mixin members to `Document`, `DocumentFragment`, `Element`,
/// `DocumentType` and `CharacterData`, and `createAttribute(NS)` to
/// `Document`.
pub(crate) fn install_mixins(realm: &mut dyn Realm) -> Result<(), Throw> {
    mixins::install(realm)?;
    attr::install_document_members(realm)
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct ElementState {
    /// `Attr` and `NamedNodeMap` objects, cached for identity.
    attrs: RefCell<attr::AttrCache>,
}

// ----------------------------------------------------------------------
// Shared helpers
// ----------------------------------------------------------------------

fn illegal_invocation(realm: &mut dyn Realm) -> Throw {
    realm.new_error(ErrorKind::TypeError, "Illegal invocation")
}

/// The node `this` wraps, if its kind passes `accept` (the brand check of
/// members shared by several node interfaces): TypeError "Illegal
/// invocation" otherwise.
fn this_node_of(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    accept: fn(&NodeData) -> bool,
) -> Result<NodeId, Throw> {
    let node = this_node(realm, args)?;
    if with_doc(realm, |d| d.get(node).is_some_and(|n| accept(&n.data)))? {
        Ok(node)
    } else {
        Err(illegal_invocation(realm))
    }
}

fn is_element_data(d: &NodeData) -> bool {
    matches!(d, NodeData::Element(_))
}

/// The element `this` wraps (brand check of `Element` members).
fn this_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    this_node_of(realm, args, is_element_data)
}

/// Run a DOM algorithm on the document, turning its error into a
/// `DOMException`.
fn doc_try<R>(
    realm: &mut dyn Realm,
    f: impl FnOnce(&mut Document) -> Result<R, DomError>,
) -> Result<R, Throw> {
    match with_doc(realm, f)? {
        Ok(v) => Ok(v),
        Err(e) => Err(throw_dom_error(realm, &e)),
    }
}

/// Run the attribute change steps for attribute `name` of `element`
/// ([`super::attribute_changed`]); the areas that have them only care
/// about attributes in no namespace.
fn attribute_changed(realm: &mut dyn Realm, element: NodeId, name: &QualName) -> Result<(), Throw> {
    if name.ns == Namespace::None {
        super::attribute_changed(realm, element, &name.local)
    } else {
        Ok(())
    }
}

/// Another area changed `element`'s attribute `local` (no namespace):
/// keep its cached `Attr` in step ([`attr::sync`]).
pub(crate) fn sync_attr(realm: &mut dyn Realm, element: NodeId, local: &Atom) -> Result<(), Throw> {
    attr::sync(realm, element, local)
}

/// Whether `element` is an HTML-namespace element in an HTML document:
/// the by-name attribute methods lowercase their argument for those (DOM
/// §4.9 "get an attribute by name" step 1).
fn lowercases_names(doc: &Document, element: NodeId) -> bool {
    doc.kind_of(element) == DocumentKind::Html
        && doc
            .element(element)
            .is_some_and(|e| e.name.ns == Namespace::Html)
}

/// DOM §4.9 "get an attribute by name": the name of `element`'s first
/// attribute whose qualified name is `qualified` (ASCII-lowercased first
/// for HTML elements in HTML documents).
fn find_attribute_by_name(doc: &Document, element: NodeId, qualified: &str) -> Option<QualName> {
    let lowered;
    let q = if lowercases_names(doc, element) && qualified.bytes().any(|b| b.is_ascii_uppercase()) {
        lowered = qualified.to_ascii_lowercase();
        lowered.as_str()
    } else {
        qualified
    };
    doc.element(element)?
        .attrs
        .iter()
        .find(|a| qualified_name_is(&a.name, q))
        .map(|a| a.name.clone())
}

/// DOM §4.9 "get an attribute by namespace and local name": the name and
/// value of `element`'s attribute (`namespace`, `local`).
fn find_attribute_ns(
    doc: &Document,
    element: NodeId,
    namespace: &Namespace,
    local: &str,
) -> Option<(QualName, String)> {
    doc.element(element)?
        .attrs
        .iter()
        .find(|a| &a.name.ns == namespace && a.name.local.as_str() == local)
        .map(|a| (a.name.clone(), a.value.clone()))
}

/// `DOMString? namespace`: the empty string is null (DOM §4.9, every
/// `*NS` method).
fn namespace_arg(realm: &mut dyn Realm, v: &Value) -> Result<Namespace, Throw> {
    Ok(Namespace::from_url(
        nullable_dom_string(realm, v)?.as_deref().unwrap_or(""),
    ))
}

/// Remove `element`'s attribute `name` (journaled), detach its cached
/// `Attr` with the old value, and run the attribute change steps.
/// Returns the old value, `None` when the attribute was absent.
fn remove_attribute_named(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &QualName,
) -> Result<Option<String>, Throw> {
    let old = with_doc(realm, |d| {
        d.remove_attribute(element, &name.ns, &name.local)
    })?;
    if old.is_some() {
        attr::detach(realm, element, name, old.clone())?;
        attribute_changed(realm, element, name)?;
    }
    Ok(old)
}

// ----------------------------------------------------------------------
// Names
// ----------------------------------------------------------------------

fn element_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<QualName, Throw> {
    let element = this_element(realm, args)?;
    match with_doc(realm, |d| d.element(element).map(|e| e.name.clone()))? {
        Some(name) => Ok(name),
        None => Err(illegal_invocation(realm)),
    }
}

fn get_namespace_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = element_name(realm, args)?;
    Ok(match name.ns {
        Namespace::None => Value::Null,
        ns => ns.url().into(),
    })
}

fn get_prefix(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = element_name(realm, args)?;
    Ok(name.prefix.map(|p| p.as_str().to_owned()).into())
}

fn get_local_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(element_name(realm, args)?.local.as_str().into())
}

/// DOM §4.9 `tagName`: the HTML-uppercased qualified name (uppercased for
/// HTML-namespace elements in HTML documents).
fn get_tag_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = element_name(realm, args)?;
    let element = this_element(realm, args)?;
    let html_document = with_doc(realm, |d| d.kind_of(element) == DocumentKind::Html)?;
    let q = qualified_name(&name);
    Ok(if html_document && name.ns == Namespace::Html {
        q.to_ascii_uppercase().into()
    } else {
        q.into()
    })
}

// ----------------------------------------------------------------------
// Reflected attributes (DOM §4.9: `id`, `className`, `slot` reflect the
// `id`, `class` and `slot` content attributes)
// ----------------------------------------------------------------------

fn reflect_get(realm: &mut dyn Realm, args: &CallArgs<'_>, local: &Atom) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let value = with_doc(realm, |d| {
        d.element(element)
            .and_then(|e| e.get_attr(local))
            .unwrap_or_default()
            .to_owned()
    })?;
    Ok(value.into())
}

fn reflect_set(realm: &mut dyn Realm, args: &CallArgs<'_>, local: &Atom) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let value = dom_string(realm, args.arg(0))?;
    let name = QualName::attr(local.clone());
    with_doc(realm, |d| d.set_attribute(element, name.clone(), value))?;
    attribute_changed(realm, element, &name)?;
    Ok(Value::Undefined)
}

fn get_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_get(realm, args, &atoms::ID)
}

fn set_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_set(realm, args, &atoms::ID)
}

fn get_class_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_get(realm, args, &atoms::CLASS)
}

fn set_class_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_set(realm, args, &atoms::CLASS)
}

fn get_slot(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_get(realm, args, &atoms::SLOT)
}

fn set_slot(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect_set(realm, args, &atoms::SLOT)
}

/// `[SameObject, PutForwards=value] readonly attribute DOMTokenList
/// classList`.
fn get_class_list(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    Ok(collections::token_list(realm, element, "class", None)?.into())
}

/// `[PutForwards=value]` (WebIDL §3.7.6): `el.classList = v` sets
/// `el.classList.value = v`.
fn set_class_list(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let list = collections::token_list(realm, element, "class", None)?;
    realm.set(&list, "value", args.arg(0).clone())?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Attributes (DOM §4.9)
// ----------------------------------------------------------------------

fn has_attributes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let has = with_doc(realm, |d| {
        d.element(element).is_some_and(|e| !e.attrs.is_empty())
    })?;
    Ok(has.into())
}

fn get_attribute_names(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let names = with_doc(realm, |d| d.attribute_qualified_names(element))?;
    let items = names.into_iter().map(Value::String).collect();
    Ok(realm.new_array(items).into())
}

fn get_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "getAttribute")?;
    let qualified = dom_string(realm, args.arg(0))?;
    let value = with_doc(realm, |d| {
        d.get_attribute_by_name(element, &qualified)
            .map(str::to_owned)
    })?;
    Ok(value.into())
}

fn get_attribute_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "getAttributeNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    let value = with_doc(realm, |d| {
        find_attribute_ns(d, element, &namespace, &local).map(|(_, v)| v)
    })?;
    Ok(value.into())
}

/// DOM §4.9 `setAttribute(qualifiedName, value)`.
fn set_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "setAttribute")?;
    let qualified = dom_string(realm, args.arg(0))?;
    let value = dom_string(realm, args.arg(1))?;
    let name = doc_try(realm, |d| {
        d.set_attribute_by_name(element, &qualified, &value)?;
        Ok(find_attribute_by_name(d, element, &qualified))
    })?;
    if let Some(name) = name {
        attribute_changed(realm, element, &name)?;
    }
    Ok(Value::Undefined)
}

/// DOM §4.9 `setAttributeNS(namespace, qualifiedName, value)`.
fn set_attribute_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 3, "setAttributeNS")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let qualified = dom_string(realm, args.arg(1))?;
    let value = dom_string(realm, args.arg(2))?;
    let (ns, _, local) =
        match names::validate_and_extract(namespace.as_deref(), &qualified, NameContext::Attribute)
        {
            Ok(parts) => parts,
            Err(e) => return Err(throw_dom_error(realm, &e)),
        };
    doc_try(realm, |d| {
        d.set_attribute_ns(element, namespace.as_deref(), &qualified, &value)
    })?;
    attribute_changed(realm, element, &QualName::new(None, ns, local))?;
    Ok(Value::Undefined)
}

/// DOM §4.9 `removeAttribute(qualifiedName)`.
fn remove_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "removeAttribute")?;
    let qualified = dom_string(realm, args.arg(0))?;
    if let Some(name) = with_doc(realm, |d| find_attribute_by_name(d, element, &qualified))? {
        remove_attribute_named(realm, element, &name)?;
    }
    Ok(Value::Undefined)
}

/// DOM §4.9 `removeAttributeNS(namespace, localName)`.
fn remove_attribute_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "removeAttributeNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    let found = with_doc(realm, |d| find_attribute_ns(d, element, &namespace, &local))?;
    if let Some((name, _)) = found {
        remove_attribute_named(realm, element, &name)?;
    }
    Ok(Value::Undefined)
}

/// DOM §4.9 `toggleAttribute(qualifiedName, force)`.
fn toggle_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "toggleAttribute")?;
    let qualified = dom_string(realm, args.arg(0))?;
    // `optional boolean force`: undefined means "not given".
    let force = match args.arg(1) {
        Value::Undefined => None,
        v => Some(boolean(v)),
    };
    if !names::is_valid_attribute_local_name(&qualified) {
        return Err(throw_dom_error(realm, &DomError::InvalidCharacter));
    }
    let existing = with_doc(realm, |d| find_attribute_by_name(d, element, &qualified))?;
    match existing {
        Some(name) => {
            if force == Some(true) {
                return Ok(true.into());
            }
            remove_attribute_named(realm, element, &name)?;
            Ok(false.into())
        }
        None => {
            if force == Some(false) {
                return Ok(false.into());
            }
            let present = doc_try(realm, |d| {
                d.toggle_attribute(element, &qualified, Some(true))
            })?;
            let added = with_doc(realm, |d| find_attribute_by_name(d, element, &qualified))?;
            if let Some(name) = added {
                attribute_changed(realm, element, &name)?;
            }
            Ok(present.into())
        }
    }
}

fn has_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "hasAttribute")?;
    let qualified = dom_string(realm, args.arg(0))?;
    Ok(with_doc(realm, |d| d.has_attribute_by_name(element, &qualified))?.into())
}

fn has_attribute_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "hasAttributeNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    let has = with_doc(realm, |d| {
        find_attribute_ns(d, element, &namespace, &local).is_some()
    })?;
    Ok(has.into())
}

// ----------------------------------------------------------------------
// Selectors (DOM §4.9 `closest`, `matches`)
// ----------------------------------------------------------------------

fn selectors_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    operation: &str,
) -> Result<(NodeId, String), Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, operation)?;
    let selectors = dom_string(realm, args.arg(0))?;
    Ok((element, selectors))
}

fn closest(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (element, selectors) = selectors_arg(realm, args, "closest")?;
    let host = host(realm)?;
    let found = doc_try(realm, |d| {
        let mut cache = host.bindings.selectors.borrow_mut();
        query::closest_cached(d, element, &selectors, &mut cache).map_err(DomError::from)
    })?;
    node_value(realm, found)
}

fn matches_impl(realm: &mut dyn Realm, args: &CallArgs<'_>, op: &str) -> Result<Value, Throw> {
    let (element, selectors) = selectors_arg(realm, args, op)?;
    let host = host(realm)?;
    let matched = doc_try(realm, |d| {
        let mut cache = host.bindings.selectors.borrow_mut();
        query::matches_cached(d, element, &selectors, &mut cache).map_err(DomError::from)
    })?;
    Ok(matched.into())
}

fn matches(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    matches_impl(realm, args, "matches")
}

/// The legacy alias of `matches` (DOM §4.9 `webkitMatchesSelector`).
fn webkit_matches_selector(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    matches_impl(realm, args, "webkitMatchesSelector")
}

// ----------------------------------------------------------------------
// Collections (DOM §4.9, §4.4 "list of elements with …")
// ----------------------------------------------------------------------

fn get_elements_by_tag_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "getElementsByTagName")?;
    let qualified = dom_string(realm, args.arg(0))?;
    Ok(collections::html_collection(realm, element, Filter::TagName(&qualified))?.into())
}

fn get_elements_by_tag_name_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "getElementsByTagNameNS")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?.filter(|n| !n.is_empty());
    let local = dom_string(realm, args.arg(1))?;
    let filter = Filter::TagNameNs(namespace.as_deref(), &local);
    Ok(collections::html_collection(realm, element, filter)?.into())
}

fn get_elements_by_class_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "getElementsByClassName")?;
    let names = dom_string(realm, args.arg(0))?;
    Ok(collections::html_collection(realm, element, Filter::ClassNames(&names))?.into())
}

// ----------------------------------------------------------------------
// Insert adjacent (DOM §4.9)
// ----------------------------------------------------------------------

/// `where` parsed as DOM §4.9 "insert adjacent" does (SyntaxError
/// otherwise).
fn adjacent_position(realm: &mut dyn Realm, where_: &str) -> Result<AdjacentPosition, Throw> {
    AdjacentPosition::parse(where_).map_err(|e| throw_dom_error(realm, &e))
}

/// The parent a node inserted at `position` of `element` gets: the
/// element itself, or its parent (`None` when it has none).
fn adjacent_parent(doc: &Document, element: NodeId, position: AdjacentPosition) -> Option<NodeId> {
    match position {
        AdjacentPosition::BeforeBegin | AdjacentPosition::AfterEnd => doc.parent(element),
        AdjacentPosition::AfterBegin | AdjacentPosition::BeforeEnd => Some(element),
    }
}

/// DOM §4.9 "insert adjacent" `node` (adopting it first) and run the
/// post-insertion steps. Returns the node, or `None` when `element` has
/// no parent for `beforebegin`/`afterend`.
fn insert_adjacent_node(
    realm: &mut dyn Realm,
    element: NodeId,
    where_: &str,
    position: AdjacentPosition,
    node: NodeId,
) -> Result<Option<NodeId>, Throw> {
    let Some(parent) = with_doc(realm, |d| adjacent_parent(d, element, position))? else {
        return Ok(None);
    };
    node::adopt_into(realm, node, parent)?;
    let inserted = doc_try(realm, |d| d.insert_adjacent(element, where_, node))?;
    if let Some(node) = inserted {
        post_insert(realm, &[node])?;
    }
    Ok(inserted)
}

/// DOM §4.9 `insertAdjacentElement(where, element)`.
fn insert_adjacent_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_element(realm, args)?;
    require_args(realm, args, 2, "insertAdjacentElement")?;
    let where_ = dom_string(realm, args.arg(0))?;
    let element = node_arg(realm, args, 1, "insertAdjacentElement")?;
    if !with_doc(realm, |d| d.is_element(element))? {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'insertAdjacentElement': parameter 2 is not of type 'Element'.",
        ));
    }
    let position = adjacent_position(realm, &where_)?;
    let inserted = insert_adjacent_node(realm, this, &where_, position, element)?;
    node_value(realm, inserted)
}

/// DOM §4.9 `insertAdjacentText(where, data)`.
fn insert_adjacent_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_element(realm, args)?;
    require_args(realm, args, 2, "insertAdjacentText")?;
    let where_ = dom_string(realm, args.arg(0))?;
    let data = dom_string(realm, args.arg(1))?;
    // The new Text node is unobservable when `where` is invalid, so the
    // position is checked before creating it.
    let position = adjacent_position(realm, &where_)?;
    if with_doc(realm, |d| adjacent_parent(d, this, position))?.is_none() {
        return Ok(Value::Undefined);
    }
    let text = with_doc(realm, |d| d.create_text(data))?;
    insert_adjacent_node(realm, this, &where_, position, text)?;
    Ok(Value::Undefined)
}
