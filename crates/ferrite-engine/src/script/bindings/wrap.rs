//! Node wrappers (WebIDL §3.8 "platform objects"): one JavaScript object
//! per node, created on first use with the interface the node implements,
//! carrying a [`NodeRef`], and cached by node so `a.firstChild ===
//! a.firstChild` and expando properties persist.

use std::rc::Rc;

use ferrite_dom::{Document, Namespace, NodeData, NodeId};
use ferrite_script::{CallArgs, ErrorKind, LegacyHooks, Object, Realm, Throw, Value};

use super::webidl::data_of;
use super::{host, html_elements, node, with_doc};

/// The host data of a node wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeRef(pub NodeId);

/// How to create a node's wrapper: the most derived interface it
/// implements, and the indexed/named property hooks when that interface
/// makes it a legacy platform object (WebIDL §3.9: `HTMLDocument`'s named
/// getter, `HTMLFormElement`, `HTMLSelectElement`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WrapperKind {
    pub interface: &'static str,
    pub legacy: Option<&'static LegacyHooks>,
}

/// The wrapper kind of `node`; `None` if it does not exist.
pub(crate) fn wrapper_kind(doc: &Document, node: NodeId) -> Option<WrapperKind> {
    let data = &doc.get(node)?.data;
    let interface = interface_for(doc, node)?;
    let legacy = match data {
        NodeData::Document => node::document_legacy_hooks(doc, node),
        NodeData::Element(e) if e.name.ns == Namespace::Html => {
            html_elements::legacy_hooks(&e.name.local)
        }
        _ => None,
    };
    Some(WrapperKind { interface, legacy })
}

/// The most derived interface `node` implements.
pub(crate) fn interface_for(doc: &Document, node: NodeId) -> Option<&'static str> {
    Some(match &doc.get(node)?.data {
        // DOM §4.5: HTML documents are `HTMLDocument`s in every engine
        // (HTML §3.1.1 keeps the name as an alias of `Document`'s HTML
        // flavour); XML documents are `XMLDocument`s. Each Document node
        // has its own type (documents script created share the arena).
        // `new Document()` documents implement `Document` itself, which
        // [`node_object`] knows from the realm's state.
        NodeData::Document => match doc.document_info(node).kind {
            ferrite_dom::DocumentKind::Html => "HTMLDocument",
            ferrite_dom::DocumentKind::Xml => "XMLDocument",
        },
        NodeData::DocumentFragment => "DocumentFragment",
        NodeData::Doctype(_) => "DocumentType",
        NodeData::Text(_) => "Text",
        NodeData::Comment(_) => "Comment",
        NodeData::ProcessingInstruction { .. } => "ProcessingInstruction",
        NodeData::Element(e) => match e.name.ns {
            Namespace::Html => html_elements::interface_name(&e.name.local),
            Namespace::Svg => "SVGElement",
            Namespace::MathMl => "MathMLElement",
            _ => "Element",
        },
    })
}

/// The wrapper of `node`, created on first use.
pub(crate) fn node_object(realm: &mut dyn Realm, node: NodeId) -> Result<Object, Throw> {
    let host = host(realm)?;
    if let Some(object) = host.bindings.wrappers.borrow().get(&node) {
        return Ok(object.clone());
    }
    let Some(mut kind) = with_doc(realm, |doc| wrapper_kind(doc, node))? else {
        return Err(realm.new_error(ErrorKind::TypeError, "The node no longer exists."));
    };
    if host.bindings.node.is_plain_document(node) {
        kind = WrapperKind {
            interface: "Document",
            legacy: None,
        };
    }
    let data = Rc::new(NodeRef(node));
    let object = match kind.legacy {
        Some(hooks) => realm.new_legacy_platform_object(kind.interface, data, hooks)?,
        None => realm.new_platform_object(kind.interface, data)?,
    };
    host.bindings
        .wrappers
        .borrow_mut()
        .insert(node, object.clone());
    Ok(object)
}

/// The wrapper of `node`, just created by the constructor of `interface`
/// (`new Text()`, `new Document()`, …), which becomes its cached wrapper.
/// Its prototype comes from NewTarget (WebIDL §3.7.1 "internally create a
/// new object implementing the interface"), so subclasses work.
pub(crate) fn construct_node_object(
    realm: &mut dyn Realm,
    node: NodeId,
    new_target: Option<&Object>,
    interface: &'static str,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let proto = match new_target {
        Some(target) => match realm.get(target, "prototype")? {
            Value::Object(p) => Some(p),
            _ => None,
        },
        None => None,
    };
    let data = Rc::new(NodeRef(node));
    let object = match proto.or_else(|| realm.interface_prototype(interface)) {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object(interface, data)?,
    };
    host.bindings
        .wrappers
        .borrow_mut()
        .insert(node, object.clone());
    Ok(object)
}

/// `node`'s wrapper, or `null` (nullable `Node?` return values).
pub(crate) fn node_value(realm: &mut dyn Realm, node: Option<NodeId>) -> Result<Value, Throw> {
    match node {
        Some(node) => node_object(realm, node).map(Value::Object),
        None => Ok(Value::Null),
    }
}

/// A list of wrappers as a JavaScript array (static `sequence<Node>`
/// results).
pub(crate) fn node_array(realm: &mut dyn Realm, nodes: &[NodeId]) -> Result<Object, Throw> {
    let mut items = Vec::with_capacity(nodes.len());
    for &node in nodes {
        items.push(Value::Object(node_object(realm, node)?));
    }
    Ok(realm.new_array(items))
}

/// The node a value wraps, if it is a node wrapper.
pub(crate) fn node_of(realm: &dyn Realm, v: &Value) -> Option<NodeId> {
    data_of::<NodeRef>(realm, v).map(|r| r.0)
}

/// The node `this` wraps: TypeError "Illegal invocation" otherwise.
pub(crate) fn this_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    match node_of(realm, args.this) {
        Some(node) => Ok(node),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

/// Argument `i` converted to `Node` (WebIDL §3.2.21 interface types):
/// TypeError naming the operation when it is not a node.
pub(crate) fn node_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    i: usize,
    operation: &str,
) -> Result<NodeId, Throw> {
    match node_of(realm, args.arg(i)) {
        Some(node) => Ok(node),
        None => {
            let message = format!(
                "Failed to execute '{operation}': parameter {} is not of type 'Node'.",
                i + 1
            );
            Err(realm.new_error(ErrorKind::TypeError, &message))
        }
    }
}

/// Argument `i` converted to `Node?`: `null`/`undefined` are `None`.
pub(crate) fn nullable_node_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    i: usize,
    operation: &str,
) -> Result<Option<NodeId>, Throw> {
    if args.arg(i).is_nullish() {
        return Ok(None);
    }
    node_arg(realm, args, i, operation).map(Some)
}
