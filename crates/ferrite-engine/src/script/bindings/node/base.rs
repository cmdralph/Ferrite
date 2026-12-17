//! DOM §4.4 interface `Node`: the node tree accessors, `textContent`,
//! cloning, comparison, namespace lookups and the mutation methods.

use ferrite_dom::names::qualified_name;
use ferrite_dom::{Document, DocumentKind, Namespace, NodeData, NodeId, atoms};
use ferrite_script::{CallArgs, InterfaceDef, Realm, Throw, Value};

use super::{document, mark_already_started, scripts};
use crate::script::bindings::dom_exception::throw_dom_error;
use crate::script::bindings::webidl::{
    boolean, dictionary_member, fits_string, nullable_dom_string, require_args, string_too_long,
};
use crate::script::bindings::wrap::{node_arg, node_value, nullable_node_arg, this_node};
use crate::script::bindings::{collections, host, post_insert, with_doc, with_page};

macro_rules! constants {
    ($($name:ident = $value:expr),* $(,)?) => {
        &[$(::ferrite_script::ConstantDef { name: stringify!($name), value: $value as f64 }),*]
    };
}

macro_rules! methods {
    ($($name:literal / $length:literal => $f:ident),* $(,)?) => {
        &[$(::ferrite_script::MethodDef { name: $name, length: $length, f: $f }),*]
    };
}

macro_rules! attributes {
    ($($name:literal => $get:ident $(/ $set:ident)?),* $(,)?) => {
        &[$(::ferrite_script::AttributeDef { name: $name, get: $get, set: attributes!(@set $($set)?) }),*]
    };
    (@set) => { None };
    (@set $set:ident) => { Some($set) };
}

pub(super) use {attributes, methods};

/// DOM §4.4 `Node`.
pub(crate) const NODE: InterfaceDef = InterfaceDef {
    name: "Node",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: methods![
        "getRootNode" / 0 => get_root_node,
        "hasChildNodes" / 0 => has_child_nodes,
        "normalize" / 0 => normalize,
        "cloneNode" / 0 => clone_node,
        "isEqualNode" / 1 => is_equal_node,
        "isSameNode" / 1 => is_same_node,
        "compareDocumentPosition" / 1 => compare_document_position,
        "contains" / 1 => contains,
        "lookupPrefix" / 1 => lookup_prefix,
        "lookupNamespaceURI" / 1 => lookup_namespace_uri,
        "isDefaultNamespace" / 1 => is_default_namespace,
        "insertBefore" / 2 => insert_before,
        "appendChild" / 1 => append_child,
        "replaceChild" / 2 => replace_child,
        "removeChild" / 1 => remove_child,
    ],
    attributes: attributes![
        "nodeType" => node_type,
        "nodeName" => node_name,
        "baseURI" => base_uri,
        "isConnected" => is_connected,
        "ownerDocument" => owner_document,
        "parentNode" => parent_node,
        "parentElement" => parent_element,
        "childNodes" => child_nodes,
        "firstChild" => first_child,
        "lastChild" => last_child,
        "previousSibling" => previous_sibling,
        "nextSibling" => next_sibling,
        "nodeValue" => node_value_get / node_value_set,
        "textContent" => text_content_get / text_content_set,
    ],
    constants: constants![
        ELEMENT_NODE = 1,
        ATTRIBUTE_NODE = 2,
        TEXT_NODE = 3,
        CDATA_SECTION_NODE = 4,
        ENTITY_REFERENCE_NODE = 5,
        ENTITY_NODE = 6,
        PROCESSING_INSTRUCTION_NODE = 7,
        COMMENT_NODE = 8,
        DOCUMENT_NODE = 9,
        DOCUMENT_TYPE_NODE = 10,
        DOCUMENT_FRAGMENT_NODE = 11,
        NOTATION_NODE = 12,
        DOCUMENT_POSITION_DISCONNECTED = 0x01,
        DOCUMENT_POSITION_PRECEDING = 0x02,
        DOCUMENT_POSITION_FOLLOWING = 0x04,
        DOCUMENT_POSITION_CONTAINS = 0x08,
        DOCUMENT_POSITION_CONTAINED_BY = 0x10,
        DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC = 0x20,
    ],
    static_methods: &[],
    global: true,
};

/// How [`insert`] places a node.
pub(super) enum Insertion {
    /// DOM §4.2.3 "pre-insert" before the child (or at the end).
    Before(Option<NodeId>),
    /// DOM §4.2.3 "replace" the child.
    Replace(NodeId),
}

/// Insert `node` into `parent`, with the steps every inserting binding
/// takes: adoption (the scripts' side of [`super::adopt_into`], decided
/// once the insertion succeeded, so a failed insertion marks nothing),
/// then the post-insertion steps (so an inserted script runs before this
/// returns).
pub(super) fn insert(
    realm: &mut dyn Realm,
    node: NodeId,
    parent: NodeId,
    how: Insertion,
) -> Result<(), Throw> {
    let result = with_doc(realm, |doc| {
        let inserted: Vec<NodeId> = match doc.data(node) {
            NodeData::DocumentFragment => doc.children(node).collect(),
            _ => vec![node],
        };
        let done = match how {
            Insertion::Before(child) => doc.pre_insert(node, parent, child).map(drop),
            Insertion::Replace(child) => doc.replace_child_checked(child, node, parent).map(drop),
        };
        done.map(|()| {
            let started = scripts::started_by_inserted(doc, parent, &inserted);
            (inserted, started)
        })
    })?;
    let (inserted, started) = result.map_err(|e| throw_dom_error(realm, &e))?;
    mark_already_started(realm, &started)?;
    post_insert(realm, &inserted)
}

/// After the data of `node` changed: when it is a child of a script
/// element, that element's children changed, which may prepare it (HTML
/// §4.12.1.1), so the change is applied now rather than when the running
/// script ends.
pub(super) fn character_data_changed(realm: &mut dyn Realm, node: NodeId) -> Result<(), Throw> {
    let in_script = with_doc(realm, |doc| {
        doc.parent(node)
            .is_some_and(|p| doc.is_html_element(p, &atoms::SCRIPT))
    })?;
    if in_script {
        post_insert(realm, &[node])?;
    }
    Ok(())
}

/// The data of a CharacterData node (`None` for other nodes).
pub(super) fn character_data(doc: &Document, node: NodeId) -> Option<&str> {
    match doc.data(node) {
        NodeData::Text(s)
        | NodeData::Comment(s)
        | NodeData::ProcessingInstruction { data: s, .. } => Some(s),
        _ => None,
    }
}

/// DOM §4.4 `nodeName`: an element's HTML-uppercased qualified name
/// (DOM §4.9 `tagName`), the doctype's name, the target of a processing
/// instruction, or a `#` name.
fn name_of(doc: &Document, node: NodeId) -> String {
    match doc.data(node) {
        NodeData::Element(e) => {
            let q = qualified_name(&e.name);
            if e.name.ns == Namespace::Html && doc.kind_of(node) == DocumentKind::Html {
                q.to_ascii_uppercase()
            } else {
                q
            }
        }
        NodeData::Text(_) => "#text".to_owned(),
        NodeData::Comment(_) => "#comment".to_owned(),
        NodeData::ProcessingInstruction { target, .. } => target.clone(),
        NodeData::Document => "#document".to_owned(),
        NodeData::Doctype(d) => d.name.clone(),
        NodeData::DocumentFragment => "#document-fragment".to_owned(),
    }
}

/// A getter reading one optional node relative to `this`.
fn related(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: fn(&Document, NodeId) -> Option<NodeId>,
) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let related = with_doc(realm, |doc| f(doc, node))?;
    node_value(realm, related)
}

fn node_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let t = with_doc(realm, |doc| doc.data(node).node_type())?;
    Ok(Value::from(u32::from(t)))
}

fn node_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    Ok(Value::String(with_doc(realm, |doc| name_of(doc, node))?))
}

/// `baseURI`: the node document's document base URL (HTML §2.4.1).
fn base_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let url = with_page(realm, |page| {
        let document = page.doc.node_document(node);
        if document == page.doc.root() {
            page.base_url.to_string()
        } else {
            document::script_document_base_url(&page.doc, document)
        }
    })?;
    Ok(Value::String(url))
}

/// `isConnected`: the root is a document (no shadow trees here); O(1).
fn is_connected(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let connected = with_doc(realm, |doc| doc.in_document_tree(node))?;
    Ok(Value::Bool(connected))
}

/// `ownerDocument`: null for a document, else the node document.
fn owner_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| {
        (!doc.is_document(n)).then(|| doc.node_document(n))
    })
}

/// `getRootNode(options)`: without shadow trees, `composed` does not
/// matter (it is still read, as the dictionary conversion requires; its
/// boolean conversion has no side effects).
fn get_root_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    dictionary_member(realm, args.arg(0), "composed")?;
    let root = with_doc(realm, |doc| doc.root_node(node))?;
    node_value(realm, Some(root))
}

fn parent_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.parent(n))
}

fn parent_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.parent_element(n))
}

fn has_child_nodes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let has = with_doc(realm, |doc| doc.first_child(node).is_some())?;
    Ok(Value::Bool(has))
}

fn child_nodes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    Ok(Value::Object(collections::child_nodes(realm, node)?))
}

fn first_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.first_child(n))
}

fn last_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.last_child(n))
}

fn previous_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.prev_sibling(n))
}

fn next_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related(realm, args, |doc, n| doc.next_sibling(n))
}

/// `nodeValue`: the data of CharacterData nodes, else null.
fn node_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let value = with_doc(realm, |doc| character_data(doc, node).map(str::to_owned))?;
    Ok(value.map_or(Value::Null, Value::String))
}

/// Setting `nodeValue`: null is the empty string; CharacterData nodes
/// "replace data", other nodes ignore it.
fn node_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let value = nullable_dom_string(realm, args.arg(0))?.unwrap_or_default();
    let changed = with_doc(realm, |doc| {
        if character_data(doc, node).is_none() {
            return false;
        }
        let length = doc.length_utf16(node);
        doc.replace_data(node, 0, length, &value).is_ok()
    })?;
    if changed {
        character_data_changed(realm, node)?;
    }
    Ok(Value::Undefined)
}

/// `textContent`: the descendant text content of elements and fragments,
/// the data of CharacterData nodes, null for documents and doctypes.
fn text_content_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let value = with_doc(realm, |doc| match doc.data(node) {
        NodeData::Element(_) | NodeData::DocumentFragment => Some(doc.text_content(node)),
        NodeData::Document | NodeData::Doctype(_) => None,
        _ => character_data(doc, node).map(str::to_owned),
    })?;
    Ok(value.map_or(Value::Null, Value::String))
}

/// Setting `textContent` (DOM §4.4): "string replace all" for elements
/// and fragments, "replace data" for CharacterData.
fn text_content_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let value = nullable_dom_string(realm, args.arg(0))?.unwrap_or_default();
    let (inserted, data_changed) = with_doc(realm, |doc| {
        let is_data = character_data(doc, node).is_some();
        doc.set_text_content(node, Some(&value));
        let parent_like = matches!(
            doc.data(node),
            NodeData::Element(_) | NodeData::DocumentFragment
        );
        let inserted = if parent_like && !value.is_empty() {
            doc.first_child(node)
        } else {
            None
        };
        (inserted, is_data)
    })?;
    if let Some(text) = inserted {
        post_insert(realm, &[text])?;
    }
    if data_changed {
        character_data_changed(realm, node)?;
    }
    Ok(Value::Undefined)
}

fn normalize(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    // Cloned nodes merged again and again would double without a limit.
    let fits = with_doc(realm, |doc| {
        doc.descendants(node).skip(1).all(|first| {
            let text = |n: &NodeId| doc.text(*n).is_some();
            if !text(&first) || doc.prev_sibling(first).as_ref().is_some_and(text) {
                return true;
            }
            let run = std::iter::successors(Some(first), |&n| doc.next_sibling(n).filter(text));
            fits_string(run.filter_map(|n| doc.text(n)))
        })
    })?;
    if !fits {
        return Err(string_too_long(realm));
    }
    with_doc(realm, |doc| doc.normalize(node))?;
    Ok(Value::Undefined)
}

/// `cloneNode(deep)` (DOM §4.4 "clone a node"): the copy keeps the node
/// document, a copied `new Document()` stays a plain `Document`, and
/// copied script elements keep "already started".
fn clone_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let deep = boolean(args.arg(0));
    let (copy, started) = with_page(realm, |page| {
        let copy = page.doc.clone_node(node, deep);
        let started = scripts::started_in_clone(&page.doc, node, copy, deep, |n| {
            page.script_already_started(n)
        });
        (copy, started)
    })?;
    let host = host(realm)?;
    if host.bindings.node.is_plain_document(node) {
        host.bindings.node.mark_plain_document(copy);
    }
    mark_already_started(realm, &started)?;
    node_value(realm, Some(copy))
}

fn is_equal_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.isEqualNode")?;
    let other = nullable_node_arg(realm, args, 0, "Node.isEqualNode")?;
    let equal = match other {
        Some(other) => with_doc(realm, |doc| doc.is_equal_node(node, other))?,
        None => false,
    };
    Ok(Value::Bool(equal))
}

fn is_same_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.isSameNode")?;
    let other = nullable_node_arg(realm, args, 0, "Node.isSameNode")?;
    Ok(Value::Bool(other == Some(node)))
}

fn compare_document_position(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.compareDocumentPosition")?;
    let other = node_arg(realm, args, 0, "Node.compareDocumentPosition")?;
    let position = with_doc(realm, |doc| doc.compare_document_position(node, other))?;
    Ok(Value::from(u32::from(position)))
}

fn contains(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.contains")?;
    let other = nullable_node_arg(realm, args, 0, "Node.contains")?;
    let contains = match other {
        Some(other) => with_doc(realm, |doc| doc.contains(node, other))?,
        None => false,
    };
    Ok(Value::Bool(contains))
}

fn lookup_prefix(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.lookupPrefix")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let prefix = with_doc(realm, |doc| doc.lookup_prefix(node, namespace.as_deref()))?;
    Ok(prefix.map_or(Value::Null, Value::String))
}

fn lookup_namespace_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.lookupNamespaceURI")?;
    let prefix = nullable_dom_string(realm, args.arg(0))?;
    let namespace = with_doc(realm, |doc| {
        doc.lookup_namespace_uri(node, prefix.as_deref())
    })?;
    Ok(namespace.map_or(Value::Null, Value::String))
}

fn is_default_namespace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.isDefaultNamespace")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let is_default = with_doc(realm, |doc| {
        doc.is_default_namespace(node, namespace.as_deref())
    })?;
    Ok(Value::Bool(is_default))
}

/// `insertBefore(node, child)`: returns `node`.
fn insert_before(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let parent = this_node(realm, args)?;
    require_args(realm, args, 2, "Node.insertBefore")?;
    let node = node_arg(realm, args, 0, "Node.insertBefore")?;
    let child = nullable_node_arg(realm, args, 1, "Node.insertBefore")?;
    insert(realm, node, parent, Insertion::Before(child))?;
    Ok(args.arg(0).clone())
}

/// `appendChild(node)`: returns `node`.
fn append_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let parent = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.appendChild")?;
    let node = node_arg(realm, args, 0, "Node.appendChild")?;
    insert(realm, node, parent, Insertion::Before(None))?;
    Ok(args.arg(0).clone())
}

/// `replaceChild(node, child)`: returns `child`.
fn replace_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let parent = this_node(realm, args)?;
    require_args(realm, args, 2, "Node.replaceChild")?;
    let node = node_arg(realm, args, 0, "Node.replaceChild")?;
    let child = node_arg(realm, args, 1, "Node.replaceChild")?;
    insert(realm, node, parent, Insertion::Replace(child))?;
    Ok(args.arg(1).clone())
}

/// `removeChild(child)`: returns `child`.
fn remove_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let parent = this_node(realm, args)?;
    require_args(realm, args, 1, "Node.removeChild")?;
    let child = node_arg(realm, args, 0, "Node.removeChild")?;
    with_doc(realm, |doc| doc.pre_remove(child, parent))?
        .map_err(|e| throw_dom_error(realm, &e))?;
    Ok(args.arg(0).clone())
}
