//! The node mixins (DOM §4.2.4 `NonElementParentNode`, §4.2.6
//! `ParentNode`, §4.2.7 `NonDocumentTypeChildNode`, §4.2.8 `ChildNode`),
//! added to the interfaces that include them with [`define_members`].
//!
//! The insertion methods follow DOM's steps in order: compute what must be
//! known before the arguments are moved (the viable siblings), "convert
//! nodes into a node", then (re)insert. Between converting and inserting
//! the node is adopted into the target's node document
//! ([`node::adopt_into`]); afterwards the inserted nodes get their
//! post-insertion steps ([`post_insert`]).

use std::collections::HashSet;

use ferrite_css::query;
use ferrite_dom::error::DomError;
use ferrite_dom::tree::NodeOrString;
use ferrite_dom::{Document, NodeData, NodeId};
use ferrite_script::{AttributeDef, CallArgs, MethodDef, Realm, Throw, Value};

use super::super::collections::{self, Filter};
use super::super::webidl::{dom_string, require_args};
use super::super::wrap::{node_of, node_value};
use super::super::{define_members, host, node, post_insert, with_doc};
use super::{doc_try, this_node_of};

fn is_parent_node(d: &NodeData) -> bool {
    matches!(
        d,
        NodeData::Document | NodeData::DocumentFragment | NodeData::Element(_)
    )
}

fn is_child_node(d: &NodeData) -> bool {
    matches!(
        d,
        NodeData::Doctype(_)
            | NodeData::Element(_)
            | NodeData::Text(_)
            | NodeData::Comment(_)
            | NodeData::ProcessingInstruction { .. }
    )
}

fn is_non_document_type_child_node(d: &NodeData) -> bool {
    matches!(
        d,
        NodeData::Element(_)
            | NodeData::Text(_)
            | NodeData::Comment(_)
            | NodeData::ProcessingInstruction { .. }
    )
}

fn is_non_element_parent_node(d: &NodeData) -> bool {
    matches!(d, NodeData::Document | NodeData::DocumentFragment)
}

const PARENT_NODE_METHODS: &[MethodDef] = &[
    MethodDef {
        name: "prepend",
        length: 0,
        f: prepend,
    },
    MethodDef {
        name: "append",
        length: 0,
        f: append,
    },
    MethodDef {
        name: "replaceChildren",
        length: 0,
        f: replace_children,
    },
    MethodDef {
        name: "querySelector",
        length: 1,
        f: query_selector,
    },
    MethodDef {
        name: "querySelectorAll",
        length: 1,
        f: query_selector_all,
    },
];

const PARENT_NODE_ATTRIBUTES: &[AttributeDef] = &[
    AttributeDef {
        name: "children",
        get: children,
        set: None,
    },
    AttributeDef {
        name: "firstElementChild",
        get: first_element_child,
        set: None,
    },
    AttributeDef {
        name: "lastElementChild",
        get: last_element_child,
        set: None,
    },
    AttributeDef {
        name: "childElementCount",
        get: child_element_count,
        set: None,
    },
];

const CHILD_NODE_METHODS: &[MethodDef] = &[
    MethodDef {
        name: "before",
        length: 0,
        f: before,
    },
    MethodDef {
        name: "after",
        length: 0,
        f: after,
    },
    MethodDef {
        name: "replaceWith",
        length: 0,
        f: replace_with,
    },
    MethodDef {
        name: "remove",
        length: 0,
        f: remove,
    },
];

const NON_DOCUMENT_TYPE_CHILD_NODE_ATTRIBUTES: &[AttributeDef] = &[
    AttributeDef {
        name: "previousElementSibling",
        get: previous_element_sibling,
        set: None,
    },
    AttributeDef {
        name: "nextElementSibling",
        get: next_element_sibling,
        set: None,
    },
];

const NON_ELEMENT_PARENT_NODE_METHODS: &[MethodDef] = &[MethodDef {
    name: "getElementById",
    length: 1,
    f: get_element_by_id,
}];

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for interface in ["Document", "DocumentFragment", "Element"] {
        define_members(
            realm,
            interface,
            PARENT_NODE_METHODS,
            PARENT_NODE_ATTRIBUTES,
        )?;
    }
    for interface in ["DocumentType", "Element", "CharacterData"] {
        define_members(realm, interface, CHILD_NODE_METHODS, &[])?;
    }
    for interface in ["Element", "CharacterData"] {
        define_members(
            realm,
            interface,
            &[],
            NON_DOCUMENT_TYPE_CHILD_NODE_ATTRIBUTES,
        )?;
    }
    for interface in ["Document", "DocumentFragment"] {
        define_members(realm, interface, NON_ELEMENT_PARENT_NODE_METHODS, &[])?;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Converting and inserting
// ----------------------------------------------------------------------

/// The `(Node or DOMString)...` arguments (WebIDL §3.2.23 union
/// conversion: a node wrapper is a Node, anything else is converted to a
/// string), converted in order before anything happens.
fn nodes_or_strings(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Vec<NodeOrString>, Throw> {
    let mut nodes = Vec::with_capacity(args.args.len());
    for v in args.args {
        nodes.push(match node_of(realm, v) {
            Some(node) => NodeOrString::Node(node),
            None => NodeOrString::String(dom_string(realm, v)?),
        });
    }
    Ok(nodes)
}

/// DOM §4.2.6 "convert nodes into a node" given `target`'s node document
/// (the node the method was called on shares it), adopt the result into
/// it, then `insert` it; finally run the post-insertion steps for the
/// inserted nodes.
fn convert_and_insert(
    realm: &mut dyn Realm,
    target: NodeId,
    nodes: &[NodeOrString],
    insert: impl FnOnce(&mut Document, NodeId) -> Result<(), DomError>,
) -> Result<(), Throw> {
    let node = doc_try(realm, |d| {
        let document = d.node_document(target);
        d.convert_nodes_into_node(nodes, document)
    })?;
    node::adopt_into(realm, node, target)?;
    let inserted = doc_try(realm, |d| {
        let inserted: Vec<NodeId> = if matches!(d.data(node), NodeData::DocumentFragment) {
            d.children(node).collect()
        } else {
            vec![node]
        };
        insert(d, node).map(|()| inserted)
    })?;
    post_insert(realm, &inserted)
}

/// The nodes among `nodes` (DOM §4.2.8 "node set").
fn node_set(nodes: &[NodeOrString]) -> HashSet<NodeId> {
    nodes
        .iter()
        .filter_map(|n| match n {
            NodeOrString::Node(id) => Some(*id),
            NodeOrString::String(_) => None,
        })
        .collect()
}

// ----------------------------------------------------------------------
// ParentNode (DOM §4.2.6)
// ----------------------------------------------------------------------

fn this_parent_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    this_node_of(realm, args, is_parent_node)
}

/// `[SameObject] children`.
fn children(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    Ok(collections::html_collection(realm, this, Filter::Children)?.into())
}

fn first_element_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let found = with_doc(realm, |d| d.element_children(this).next())?;
    node_value(realm, found)
}

fn last_element_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let found = with_doc(realm, |d| {
        let mut cur = d.last_child(this);
        while let Some(c) = cur {
            if d.is_element(c) {
                return Some(c);
            }
            cur = d.prev_sibling(c);
        }
        None
    })?;
    node_value(realm, found)
}

fn child_element_count(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let count = with_doc(realm, |d| d.element_children(this).count())?;
    Ok(Value::Number(count as f64))
}

/// `prepend(...nodes)`: insert before the first child.
fn prepend(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    convert_and_insert(realm, this, &nodes, |d, node| {
        let first = d.first_child(this);
        d.pre_insert(node, this, first).map(drop)
    })?;
    Ok(Value::Undefined)
}

/// `append(...nodes)`.
fn append(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    convert_and_insert(realm, this, &nodes, |d, node| {
        d.pre_append(node, this).map(drop)
    })?;
    Ok(Value::Undefined)
}

/// `replaceChildren(...nodes)`: "ensure pre-insertion validity", then
/// "replace all" (one combined mutation record).
fn replace_children(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_parent_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    convert_and_insert(realm, this, &nodes, |d, node| {
        d.ensure_pre_insertion_validity(node, this, None)?;
        d.replace_all(Some(node), this)
    })?;
    Ok(Value::Undefined)
}

fn selectors_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    operation: &str,
) -> Result<(NodeId, String), Throw> {
    let this = this_parent_node(realm, args)?;
    require_args(realm, args, 1, operation)?;
    let selectors = dom_string(realm, args.arg(0))?;
    Ok((this, selectors))
}

/// `querySelector(selectors)` (DOM §4.2.6 "scope-match a selectors
/// string"; an invalid string is a SyntaxError).
fn query_selector(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (this, selectors) = selectors_arg(realm, args, "querySelector")?;
    let host = host(realm)?;
    let found = doc_try(realm, |d| {
        let mut cache = host.bindings.selectors.borrow_mut();
        query::query_selector_cached(d, this, &selectors, &mut cache).map_err(DomError::from)
    })?;
    node_value(realm, found)
}

/// `querySelectorAll(selectors)`: a static `NodeList`.
fn query_selector_all(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (this, selectors) = selectors_arg(realm, args, "querySelectorAll")?;
    let host = host(realm)?;
    let found = doc_try(realm, |d| {
        let mut cache = host.bindings.selectors.borrow_mut();
        query::query_selector_all_cached(d, this, &selectors, &mut cache).map_err(DomError::from)
    })?;
    Ok(collections::static_node_list(realm, found)?.into())
}

// ----------------------------------------------------------------------
// NonElementParentNode (DOM §4.2.4)
// ----------------------------------------------------------------------

/// `getElementById(elementId)`: the first element in tree order among the
/// descendants whose ID is `elementId` (an element with an empty `id`
/// attribute has no ID, so `""` finds nothing).
fn get_element_by_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_node_of(realm, args, is_non_element_parent_node)?;
    require_args(realm, args, 1, "getElementById")?;
    let id = dom_string(realm, args.arg(0))?;
    let found = with_doc(realm, |d| d.get_element_by_id(this, &id))?;
    node_value(realm, found)
}

// ----------------------------------------------------------------------
// NonDocumentTypeChildNode (DOM §4.2.7)
// ----------------------------------------------------------------------

fn element_sibling(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    step: fn(&Document, NodeId) -> Option<NodeId>,
) -> Result<Value, Throw> {
    let this = this_node_of(realm, args, is_non_document_type_child_node)?;
    let found = with_doc(realm, |d| {
        let mut cur = step(d, this);
        while let Some(c) = cur {
            if d.is_element(c) {
                return Some(c);
            }
            cur = step(d, c);
        }
        None
    })?;
    node_value(realm, found)
}

fn previous_element_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    element_sibling(realm, args, Document::prev_sibling)
}

fn next_element_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    element_sibling(realm, args, Document::next_sibling)
}

// ----------------------------------------------------------------------
// ChildNode (DOM §4.2.8)
// ----------------------------------------------------------------------

fn this_child_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    this_node_of(realm, args, is_child_node)
}

/// The first following sibling of `this` not in `set` ("viable next
/// sibling").
fn viable_next_sibling(doc: &Document, this: NodeId, set: &HashSet<NodeId>) -> Option<NodeId> {
    let mut next = doc.next_sibling(this);
    while let Some(n) = next
        && set.contains(&n)
    {
        next = doc.next_sibling(n);
    }
    next
}

/// `before(...nodes)`.
fn before(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_child_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    // Steps 1–3: the parent and the viable previous sibling, before the
    // arguments move.
    let found = with_doc(realm, |d| {
        let parent = d.parent(this)?;
        let set = node_set(&nodes);
        let mut viable_prev = d.prev_sibling(this);
        while let Some(p) = viable_prev
            && set.contains(&p)
        {
            viable_prev = d.prev_sibling(p);
        }
        Some((parent, viable_prev))
    })?;
    let Some((parent, viable_prev)) = found else {
        return Ok(Value::Undefined);
    };
    // Steps 4–6.
    convert_and_insert(realm, parent, &nodes, |d, node| {
        let reference = match viable_prev {
            None => d.first_child(parent),
            Some(p) => d.next_sibling(p),
        };
        d.pre_insert(node, parent, reference).map(drop)
    })?;
    Ok(Value::Undefined)
}

/// `after(...nodes)`.
fn after(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_child_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    let found = with_doc(realm, |d| {
        let parent = d.parent(this)?;
        Some((parent, viable_next_sibling(d, this, &node_set(&nodes))))
    })?;
    let Some((parent, viable_next)) = found else {
        return Ok(Value::Undefined);
    };
    convert_and_insert(realm, parent, &nodes, |d, node| {
        d.pre_insert(node, parent, viable_next).map(drop)
    })?;
    Ok(Value::Undefined)
}

/// `replaceWith(...nodes)`: replace `this` if it is still a child of its
/// parent after converting, else insert before the viable next sibling.
fn replace_with(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_child_node(realm, args)?;
    let nodes = nodes_or_strings(realm, args)?;
    let found = with_doc(realm, |d| {
        let parent = d.parent(this)?;
        Some((parent, viable_next_sibling(d, this, &node_set(&nodes))))
    })?;
    let Some((parent, viable_next)) = found else {
        return Ok(Value::Undefined);
    };
    convert_and_insert(realm, parent, &nodes, |d, node| {
        if d.parent(this) == Some(parent) {
            d.replace_child_checked(this, node, parent).map(drop)
        } else {
            d.pre_insert(node, parent, viable_next).map(drop)
        }
    })?;
    Ok(Value::Undefined)
}

/// `remove()`: a no-op without a parent.
fn remove(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_child_node(realm, args)?;
    with_doc(realm, |d| d.remove(this))?;
    Ok(Value::Undefined)
}
