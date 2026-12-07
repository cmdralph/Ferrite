//! `Attr` (DOM §4.9.2) and `NamedNodeMap` (DOM §4.9.1), and
//! `Document.createAttribute(NS)` (DOM §4.5).
//!
//! Attributes are not arena nodes: an element's attribute list lives in
//! its `ElementData`. An `Attr` object therefore carries its own state
//! ([`AttrData`]): its owner element (or none), its name, and its value
//! while it has no owner (an owned `Attr` reads and writes the element's
//! attribute). One `Attr` object is cached per (element, namespace, local
//! name) for as long as the attribute exists, so `el.attributes[0] ===
//! el.getAttributeNode(name)` holds; removing the attribute drops the
//! cache entry and leaves the object detached with the old value and a
//! null `ownerElement`, as DOM §4.9 "remove an attribute" does.
//!
//! An attribute can also disappear through bindings of other areas (a
//! reflected IDL attribute, `classList`, `dataset`). An owned `Attr`
//! therefore checks its attribute still exists whenever it is used and
//! detaches itself (keeping the value it last saw) when it does not;
//! stale cache entries are swept when the cache doubles, so the cache
//! stays proportional to the attributes scripts actually hold.
//!
//! Deviation (documented): `Attr` inherits from `Node` (DOM §4.9.2), but
//! `Node.prototype`'s accessors brand-check arena nodes and would throw on
//! an `Attr`. `Attr.prototype` therefore defines its own `Node` members
//! (`nodeType` 2, `nodeName`, `nodeValue`, `textContent`, `ownerDocument`,
//! `parentNode` null, an empty `childNodes`, …) that shadow `Node`'s. The
//! `Node` members not shadowed here (`compareDocumentPosition`, the
//! `EventTarget` methods) throw "Illegal invocation" on an `Attr`, and an
//! `Attr` passed where a `Node` is expected is not recognized as one
//! (`appendChild(attr)` throws a TypeError instead of a
//! HierarchyRequestError).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ferrite_dom::error::DomError;
use ferrite_dom::names::{self, NameContext, qualified_name, qualified_name_is};
use ferrite_dom::{Atom, Document, DocumentKind, Namespace, NodeData, NodeId, QualName};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, MethodDef, Object,
    Realm, Throw, Value,
};

use super::super::collections;
use super::super::dom_exception::{dom_exception, throw_dom_error};
use super::super::webidl::{
    data_of, dom_string, nullable_dom_string, require_args, this_data, unsigned_long,
};
use super::super::wrap::node_value;
use super::super::{define_members, host, node, with_doc};
use super::{
    attribute_changed, find_attribute_by_name, find_attribute_ns, lowercases_names, namespace_arg,
    remove_attribute_named, this_element, this_node_of,
};

/// Below this many cached `Attr`s the cache is never swept.
const SWEEP_MIN: usize = 64;

/// The cache key of an owned `Attr`.
type AttrKey = (NodeId, Namespace, Atom);

/// The per-realm `Attr` and `NamedNodeMap` caches
/// ([`super::ElementState`]).
#[derive(Default)]
pub(super) struct AttrCache {
    /// The `Attr` object of each attribute script has seen.
    attrs: HashMap<AttrKey, Object>,
    /// Sweep stale entries when `attrs` reaches this size.
    sweep_at: usize,
    /// `element.attributes` (`[SameObject]`).
    maps: HashMap<NodeId, Object>,
}

/// The state of an `Attr` (DOM §4.9.2).
#[derive(Clone, Debug)]
struct AttrState {
    /// The node document.
    document: NodeId,
    /// The element whose attribute list holds the attribute.
    owner: Option<NodeId>,
    name: QualName,
    /// The value while there is no owner; for an owned `Attr`, the value
    /// last seen (kept when the attribute disappears behind its back).
    value: String,
}

/// The host data of an `Attr` object.
pub(super) struct AttrData {
    state: RefCell<AttrState>,
    /// `childNodes`: an empty `NodeList`, created on first use.
    child_nodes: RefCell<Option<Object>>,
}

/// The host data of a `NamedNodeMap`: its element, and where the first
/// attribute of each qualified name is.
struct NamedNodeMapData {
    element: NodeId,
    index: RefCell<Option<NameIndex>>,
}

/// The position of the first attribute with each qualified name in the
/// element's attribute list, built for one [`collections::attributes_key`]:
/// looking each supported property name up (as `Object.keys()` does,
/// once per name) then costs O(1), not a pass over every attribute.
struct NameIndex {
    key: (NodeId, u64),
    positions: HashMap<String, usize>,
}

impl NameIndex {
    fn build(doc: &Document, element: NodeId) -> Self {
        let mut positions = HashMap::new();
        if let Some(e) = doc.element(element) {
            for (i, a) in e.attrs.iter().enumerate() {
                positions.entry(qualified_name(&a.name)).or_insert(i);
            }
        }
        Self {
            key: collections::attributes_key(doc, element),
            positions,
        }
    }
}

// ----------------------------------------------------------------------
// Interfaces
// ----------------------------------------------------------------------

const ATTR: InterfaceDef = InterfaceDef {
    name: "Attr",
    parent: Some("Node"),
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "hasChildNodes",
            length: 0,
            f: attr_false,
        },
        MethodDef {
            name: "normalize",
            length: 0,
            f: attr_normalize,
        },
        MethodDef {
            name: "cloneNode",
            length: 0,
            f: attr_clone_node,
        },
        MethodDef {
            name: "isEqualNode",
            length: 1,
            f: attr_is_equal_node,
        },
        MethodDef {
            name: "isSameNode",
            length: 1,
            f: attr_is_same_node,
        },
        MethodDef {
            name: "contains",
            length: 1,
            f: attr_is_same_node,
        },
        MethodDef {
            name: "getRootNode",
            length: 0,
            f: attr_this,
        },
        MethodDef {
            name: "lookupPrefix",
            length: 1,
            f: attr_lookup_prefix,
        },
        MethodDef {
            name: "lookupNamespaceURI",
            length: 1,
            f: attr_lookup_namespace_uri,
        },
        MethodDef {
            name: "isDefaultNamespace",
            length: 1,
            f: attr_is_default_namespace,
        },
        MethodDef {
            name: "insertBefore",
            length: 2,
            f: attr_hierarchy_error,
        },
        MethodDef {
            name: "appendChild",
            length: 1,
            f: attr_hierarchy_error,
        },
        MethodDef {
            name: "replaceChild",
            length: 2,
            f: attr_hierarchy_error,
        },
        MethodDef {
            name: "removeChild",
            length: 1,
            f: attr_remove_child,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "namespaceURI",
            get: attr_namespace_uri,
            set: None,
        },
        AttributeDef {
            name: "prefix",
            get: attr_prefix,
            set: None,
        },
        AttributeDef {
            name: "localName",
            get: attr_local_name,
            set: None,
        },
        AttributeDef {
            name: "name",
            get: attr_name,
            set: None,
        },
        AttributeDef {
            name: "value",
            get: attr_value,
            set: Some(attr_set_value),
        },
        AttributeDef {
            name: "ownerElement",
            get: attr_owner_element,
            set: None,
        },
        AttributeDef {
            name: "specified",
            get: attr_true,
            set: None,
        },
        // `Node` members, shadowing `Node.prototype`'s (module docs).
        AttributeDef {
            name: "nodeType",
            get: attr_node_type,
            set: None,
        },
        AttributeDef {
            name: "nodeName",
            get: attr_name,
            set: None,
        },
        AttributeDef {
            name: "nodeValue",
            get: attr_value,
            set: Some(attr_set_nullable_value),
        },
        AttributeDef {
            name: "textContent",
            get: attr_value,
            set: Some(attr_set_nullable_value),
        },
        AttributeDef {
            name: "ownerDocument",
            get: attr_owner_document,
            set: None,
        },
        AttributeDef {
            name: "baseURI",
            get: attr_base_uri,
            set: None,
        },
        AttributeDef {
            name: "isConnected",
            get: attr_false,
            set: None,
        },
        AttributeDef {
            name: "parentNode",
            get: attr_null,
            set: None,
        },
        AttributeDef {
            name: "parentElement",
            get: attr_null,
            set: None,
        },
        AttributeDef {
            name: "childNodes",
            get: attr_child_nodes,
            set: None,
        },
        AttributeDef {
            name: "firstChild",
            get: attr_null,
            set: None,
        },
        AttributeDef {
            name: "lastChild",
            get: attr_null,
            set: None,
        },
        AttributeDef {
            name: "previousSibling",
            get: attr_null,
            set: None,
        },
        AttributeDef {
            name: "nextSibling",
            get: attr_null,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

const NAMED_NODE_MAP: InterfaceDef = InterfaceDef {
    name: "NamedNodeMap",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "item",
            length: 1,
            f: map_item,
        },
        MethodDef {
            name: "getNamedItem",
            length: 1,
            f: map_get_named_item,
        },
        MethodDef {
            name: "getNamedItemNS",
            length: 2,
            f: map_get_named_item_ns,
        },
        MethodDef {
            name: "setNamedItem",
            length: 1,
            f: map_set_named_item,
        },
        MethodDef {
            name: "setNamedItemNS",
            length: 1,
            f: map_set_named_item_ns,
        },
        MethodDef {
            name: "removeNamedItem",
            length: 1,
            f: map_remove_named_item,
        },
        MethodDef {
            name: "removeNamedItemNS",
            length: 2,
            f: map_remove_named_item_ns,
        },
    ],
    attributes: &[AttributeDef {
        name: "length",
        get: map_length,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// `NamedNodeMap`'s indexed and named properties (DOM §4.9.1:
/// `[LegacyUnenumerableNamedProperties]`, getters only).
static MAP_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(hook_count),
    index_get: Some(hook_index),
    index_set: None,
    names: Some(hook_names),
    named_get: Some(hook_named),
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&ATTR)?;
    realm.define_interface(&NAMED_NODE_MAP)?;
    realm.define_indexed_iteration("NamedNodeMap", false)
}

/// `createAttribute` and `createAttributeNS` on `Document` (DOM §4.5).
pub(super) fn install_document_members(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(
        realm,
        "Document",
        &[
            MethodDef {
                name: "createAttribute",
                length: 1,
                f: create_attribute,
            },
            MethodDef {
                name: "createAttributeNS",
                length: 2,
                f: create_attribute_ns,
            },
        ],
        &[],
    )
}

// ----------------------------------------------------------------------
// The cache
// ----------------------------------------------------------------------

fn attr_data_of(realm: &dyn Realm, object: &Object) -> Option<Rc<AttrData>> {
    realm.host_data(object)?.downcast::<AttrData>().ok()
}

fn new_attr(
    realm: &mut dyn Realm,
    document: NodeId,
    owner: Option<NodeId>,
    name: QualName,
    value: String,
) -> Result<Object, Throw> {
    let data = Rc::new(AttrData {
        state: RefCell::new(AttrState {
            document,
            owner,
            name,
            value,
        }),
        child_nodes: RefCell::new(None),
    });
    realm.new_platform_object("Attr", data)
}

/// The `Attr` object of `element`'s attribute `name` (whose current value
/// is `value`), created and cached on first use.
pub(super) fn attr_object(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &QualName,
    value: String,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let key = (element, name.ns.clone(), name.local.clone());
    if let Some(object) = host.bindings.element.attrs.borrow().attrs.get(&key) {
        return Ok(object.clone());
    }
    let document = node::node_document(realm, element)?;
    let object = new_attr(realm, document, Some(element), name.clone(), value)?;
    let sweep = {
        let mut cache = host.bindings.element.attrs.borrow_mut();
        cache.attrs.insert(key, object.clone());
        cache.attrs.len() >= cache.sweep_at.max(SWEEP_MIN)
    };
    if sweep {
        sweep_stale(realm)?;
    }
    Ok(object)
}

/// Drop the cache entries of attributes that no longer exist (removed by
/// another area's binding), detaching their `Attr`s, and schedule the
/// next sweep at twice the remaining size.
fn sweep_stale(realm: &mut dyn Realm) -> Result<(), Throw> {
    let host = host(realm)?;
    let keys: Vec<AttrKey> = host
        .bindings
        .element
        .attrs
        .borrow()
        .attrs
        .keys()
        .cloned()
        .collect();
    let stale: Vec<AttrKey> = with_doc(realm, |d| {
        keys.into_iter()
            .filter(|(element, ns, local)| find_attribute_ns(d, *element, ns, local).is_none())
            .collect()
    })?;
    let mut cache = host.bindings.element.attrs.borrow_mut();
    for key in stale {
        if let Some(object) = cache.attrs.remove(&key)
            && let Some(data) = attr_data_of(realm, &object)
        {
            data.state.borrow_mut().owner = None;
        }
    }
    cache.sweep_at = cache.attrs.len().saturating_mul(2).max(SWEEP_MIN);
    Ok(())
}

/// `element`'s attribute `name` was removed (its value was `old`): drop
/// its cached `Attr`, which keeps `old` and loses its owner.
pub(super) fn detach(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &QualName,
    old: Option<String>,
) -> Result<(), Throw> {
    let host = host(realm)?;
    let key = (element, name.ns.clone(), name.local.clone());
    let removed = host.bindings.element.attrs.borrow_mut().attrs.remove(&key);
    if let Some(object) = removed
        && let Some(data) = attr_data_of(realm, &object)
    {
        let mut state = data.state.borrow_mut();
        state.owner = None;
        if let Some(old) = old {
            state.value = old;
        }
    }
    Ok(())
}

/// Another binding changed or removed `element`'s attribute `local` (no
/// namespace): bring its cached `Attr`, if any, up to date, so it keeps
/// the right value when it is later detached, and detach it now if the
/// attribute is gone (a re-added attribute then gets a new `Attr`, DOM
/// §4.9.2).
pub(super) fn sync(realm: &mut dyn Realm, element: NodeId, local: &Atom) -> Result<(), Throw> {
    let host = host(realm)?;
    let key = (element, Namespace::None, local.clone());
    let Some(object) = host
        .bindings
        .element
        .attrs
        .borrow()
        .attrs
        .get(&key)
        .cloned()
    else {
        return Ok(());
    };
    let Some(data) = attr_data_of(realm, &object) else {
        return Ok(());
    };
    refresh(realm, &data).map(drop)
}

/// Bring an owned `Attr` up to date: read its value from the element, or
/// detach it if the attribute is gone (removed by another area's
/// binding). Returns the up-to-date state.
fn refresh(realm: &mut dyn Realm, data: &Rc<AttrData>) -> Result<AttrState, Throw> {
    let state = data.state.borrow().clone();
    let Some(owner) = state.owner else {
        return Ok(state);
    };
    let current = with_doc(realm, |d| {
        find_attribute_ns(d, owner, &state.name.ns, state.name.local.as_str())
            .map(|(_, value)| (value, d.node_document(owner)))
    })?;
    match current {
        // An attribute's node document is its element's: adopting the
        // element adopts its attributes (DOM §4.5 "adopt" step 3.1.1).
        Some((value, document)) => {
            {
                let mut s = data.state.borrow_mut();
                s.value.clone_from(&value);
                s.document = document;
            }
            Ok(AttrState {
                value,
                document,
                ..state
            })
        }
        None => {
            let host = host(realm)?;
            let key = (owner, state.name.ns.clone(), state.name.local.clone());
            let mut cache = host.bindings.element.attrs.borrow_mut();
            let cached_is_this = cache
                .attrs
                .get(&key)
                .and_then(|o| attr_data_of(realm, o))
                .is_some_and(|d| Rc::ptr_eq(&d, data));
            if cached_is_this {
                cache.attrs.remove(&key);
            }
            drop(cache);
            data.state.borrow_mut().owner = None;
            Ok(AttrState {
                owner: None,
                ..state
            })
        }
    }
}

// ----------------------------------------------------------------------
// Element members (DOM §4.9)
// ----------------------------------------------------------------------

/// `element.attributes` (`[SameObject]`).
pub(super) fn get_attributes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let host = host(realm)?;
    if let Some(map) = host.bindings.element.attrs.borrow().maps.get(&element) {
        return Ok(map.clone().into());
    }
    let map = realm.new_legacy_platform_object(
        "NamedNodeMap",
        Rc::new(NamedNodeMapData {
            element,
            index: RefCell::new(None),
        }),
        &MAP_HOOKS,
    )?;
    host.bindings
        .element
        .attrs
        .borrow_mut()
        .maps
        .insert(element, map.clone());
    Ok(map.into())
}

/// The `Attr` of `element`'s attribute found by qualified name, or null.
fn attr_by_name(realm: &mut dyn Realm, element: NodeId, qualified: &str) -> Result<Value, Throw> {
    let found = with_doc(realm, |d| {
        let name = find_attribute_by_name(d, element, qualified)?;
        let value = find_attribute_ns(d, element, &name.ns, name.local.as_str())?.1;
        Some((name, value))
    })?;
    match found {
        Some((name, value)) => Ok(attr_object(realm, element, &name, value)?.into()),
        None => Ok(Value::Null),
    }
}

/// The `Attr` of `element`'s attribute (`namespace`, `local`), or null.
fn attr_by_ns(
    realm: &mut dyn Realm,
    element: NodeId,
    namespace: &Namespace,
    local: &str,
) -> Result<Value, Throw> {
    match with_doc(realm, |d| find_attribute_ns(d, element, namespace, local))? {
        Some((name, value)) => Ok(attr_object(realm, element, &name, value)?.into()),
        None => Ok(Value::Null),
    }
}

pub(super) fn get_attribute_node(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "getAttributeNode")?;
    let qualified = dom_string(realm, args.arg(0))?;
    attr_by_name(realm, element, &qualified)
}

pub(super) fn get_attribute_node_ns(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 2, "getAttributeNodeNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    attr_by_ns(realm, element, &namespace, &local)
}

/// DOM §4.9 "set an attribute" `attr` (argument 0) on `element`
/// (`setAttributeNode`, `setAttributeNodeNS`, `setNamedItem`,
/// `setNamedItemNS`). Returns the replaced `Attr`, or null.
///
/// Deviation: replacing an attribute of the same namespace and local name
/// but a different prefix keeps the existing prefix (ferrite_dom matches
/// on namespace and local name and keeps the stored name); the inserted
/// `Attr` then reports that prefix.
fn set_attribute_node_on(
    realm: &mut dyn Realm,
    element: NodeId,
    args: &CallArgs<'_>,
    operation: &str,
) -> Result<Value, Throw> {
    require_args(realm, args, 1, operation)?;
    let arg = args.arg(0);
    let (Value::Object(attr), Some(data)) = (arg, data_of::<AttrData>(realm, arg)) else {
        let message =
            format!("Failed to execute '{operation}': parameter 1 is not of type 'Attr'.");
        return Err(realm.new_error(ErrorKind::TypeError, &message));
    };
    let state = refresh(realm, &data)?;
    // Steps 1 and 3: an `Attr` owned by another element is in use; one
    // owned by this element is already in its list.
    match state.owner {
        Some(owner) if owner != element => {
            return Err(dom_exception(
                realm,
                "InUseAttributeError",
                "The attribute is in use by another element.",
            ));
        }
        Some(_) => return Ok(arg.clone()),
        None => {}
    }
    // Step 2.
    let old = with_doc(realm, |d| {
        find_attribute_ns(d, element, &state.name.ns, state.name.local.as_str())
    })?;
    let old_attr = match &old {
        Some((name, value)) => Some(attr_object(realm, element, name, value.clone())?),
        None => None,
    };
    let document = node::node_document(realm, element)?;
    // Steps 4–5: replace or append.
    let stored = with_doc(realm, |d| {
        d.set_attribute(element, state.name.clone(), state.value.clone());
        find_attribute_ns(d, element, &state.name.ns, state.name.local.as_str())
            .map_or_else(|| state.name.clone(), |(name, _)| name)
    })?;
    if let Some((name, value)) = old {
        detach(realm, element, &name, Some(value))?;
    }
    {
        let mut s = data.state.borrow_mut();
        s.owner = Some(element);
        s.document = document;
        s.name = stored.clone();
    }
    let host = host(realm)?;
    host.bindings.element.attrs.borrow_mut().attrs.insert(
        (element, stored.ns.clone(), stored.local.clone()),
        attr.clone(),
    );
    attribute_changed(realm, element, &stored)?;
    Ok(old_attr.map_or(Value::Null, Value::Object))
}

pub(super) fn set_attribute_node(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    set_attribute_node_on(realm, element, args, "setAttributeNode")
}

pub(super) fn set_attribute_node_ns(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    set_attribute_node_on(realm, element, args, "setAttributeNodeNS")
}

/// DOM §4.9 `removeAttributeNode(attr)`: NotFoundError unless `attr` is
/// in this element's attribute list.
pub(super) fn remove_attribute_node(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    require_args(realm, args, 1, "removeAttributeNode")?;
    let arg = args.arg(0);
    let Some(data) = data_of::<AttrData>(realm, arg) else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'removeAttributeNode': parameter 1 is not of type 'Attr'.",
        ));
    };
    let state = refresh(realm, &data)?;
    if state.owner != Some(element) {
        return Err(throw_dom_error(realm, &DomError::NotFound));
    }
    remove_attribute_named(realm, element, &state.name)?;
    Ok(arg.clone())
}

// ----------------------------------------------------------------------
// Document members (DOM §4.5)
// ----------------------------------------------------------------------

fn is_document(d: &NodeData) -> bool {
    matches!(d, NodeData::Document)
}

/// DOM §4.5 `createAttribute(localName)`.
fn create_attribute(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_node_of(realm, args, is_document)?;
    require_args(realm, args, 1, "createAttribute")?;
    let local = dom_string(realm, args.arg(0))?;
    if !names::is_valid_attribute_local_name(&local) {
        return Err(throw_dom_error(realm, &DomError::InvalidCharacter));
    }
    let html = with_doc(realm, |d| d.kind_of(document) == DocumentKind::Html)?;
    let local = if html {
        Atom::from_ascii_lowercase(&local)
    } else {
        Atom::from(local.as_str())
    };
    Ok(new_attr(realm, document, None, QualName::attr(local), String::new())?.into())
}

/// DOM §4.5 `createAttributeNS(namespace, qualifiedName)`.
fn create_attribute_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_node_of(realm, args, is_document)?;
    require_args(realm, args, 2, "createAttributeNS")?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let qualified = dom_string(realm, args.arg(1))?;
    let (ns, prefix, local) =
        match names::validate_and_extract(namespace.as_deref(), &qualified, NameContext::Attribute)
        {
            Ok(parts) => parts,
            Err(e) => return Err(throw_dom_error(realm, &e)),
        };
    let name = QualName::new(prefix, ns, local);
    Ok(new_attr(realm, document, None, name, String::new())?.into())
}

// ----------------------------------------------------------------------
// Attr members (DOM §4.9.2)
// ----------------------------------------------------------------------

fn this_attr(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Rc<AttrData>, Throw> {
    this_data::<AttrData>(realm, args)
}

fn attr_namespace_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let state = data.state.borrow();
    Ok(match &state.name.ns {
        Namespace::None => Value::Null,
        ns => ns.url().into(),
    })
}

fn attr_prefix(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let state = data.state.borrow();
    Ok(state.name.prefix.as_ref().map(|p| p.as_str()).into())
}

fn attr_local_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let state = data.state.borrow();
    Ok(state.name.local.as_str().into())
}

/// `name` and `nodeName`: the qualified name.
fn attr_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let state = data.state.borrow();
    Ok(qualified_name(&state.name).into())
}

/// `value`, `nodeValue` and `textContent`.
fn attr_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    Ok(refresh(realm, &data)?.value.into())
}

/// DOM §4.9.2 "set an existing attribute value".
fn set_value(realm: &mut dyn Realm, data: &Rc<AttrData>, value: String) -> Result<(), Throw> {
    let state = refresh(realm, data)?;
    match state.owner {
        None => data.state.borrow_mut().value = value,
        Some(owner) => {
            data.state.borrow_mut().value.clone_from(&value);
            with_doc(realm, |d| d.set_attribute(owner, state.name.clone(), value))?;
            attribute_changed(realm, owner, &state.name)?;
        }
    }
    Ok(())
}

fn attr_set_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let value = dom_string(realm, args.arg(0))?;
    set_value(realm, &data, value)?;
    Ok(Value::Undefined)
}

/// The `DOMString?` setters `nodeValue` and `textContent`: null is the
/// empty string (DOM §4.4).
fn attr_set_nullable_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let value = nullable_dom_string(realm, args.arg(0))?.unwrap_or_default();
    set_value(realm, &data, value)?;
    Ok(Value::Undefined)
}

fn attr_owner_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let owner = refresh(realm, &data)?.owner;
    node_value(realm, owner)
}

/// DOM §4.4 `ownerDocument`: the node document, which for an attribute
/// of an element is the element's (it follows the element's adoption).
fn attr_owner_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let document = refresh(realm, &data)?.document;
    node_value(realm, Some(document))
}

/// DOM §4.4 `baseURI`: the node document's document base URL.
fn attr_base_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    let url = with_doc(realm, |d| {
        d.base_url
            .as_ref()
            .or(d.url.as_ref())
            .map_or_else(|| "about:blank".to_owned(), |u| u.to_string())
    })?;
    Ok(url.into())
}

fn attr_node_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    // DOM §4.4 `ATTRIBUTE_NODE`.
    Ok(2.into())
}

fn attr_true(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(true.into())
}

fn attr_false(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(false.into())
}

fn attr_null(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(Value::Null)
}

fn attr_this(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(args.this.clone())
}

fn attr_normalize(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(Value::Undefined)
}

/// `[SameObject] childNodes`: always empty.
fn attr_child_nodes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    if let Some(list) = data.child_nodes.borrow().as_ref() {
        return Ok(list.clone().into());
    }
    let list = collections::static_node_list(realm, Vec::new())?;
    *data.child_nodes.borrow_mut() = Some(list.clone());
    Ok(list.into())
}

/// DOM §4.4 "clone a node" for an `Attr`: same name and value, no owner.
fn attr_clone_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let state = refresh(realm, &data)?;
    Ok(new_attr(realm, state.document, None, state.name, state.value)?.into())
}

/// DOM §4.4 "equals" for `Attr`s: namespace, local name and value.
fn attr_is_equal_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_attr(realm, args)?;
    let Some(other) = data_of::<AttrData>(realm, args.arg(0)) else {
        return Ok(false.into());
    };
    let a = refresh(realm, &data)?;
    let b = refresh(realm, &other)?;
    Ok((a.name.ns == b.name.ns && a.name.local == b.name.local && a.value == b.value).into())
}

/// `isSameNode(other)`, and `contains(other)` (an `Attr`'s only inclusive
/// descendant is itself).
fn attr_is_same_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Ok(args.this.strict_equals(args.arg(0)).into())
}

/// The owner element, the start of an `Attr`'s namespace lookups (DOM
/// §4.4 "locate a namespace" / "locate a namespace prefix": an `Attr`
/// without an element finds nothing).
fn lookup_owner(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Option<NodeId>, Throw> {
    let data = this_attr(realm, args)?;
    Ok(refresh(realm, &data)?.owner)
}

fn attr_lookup_prefix(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let owner = lookup_owner(realm, args)?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let Some(owner) = owner else {
        return Ok(Value::Null);
    };
    Ok(with_doc(realm, |d| d.lookup_prefix(owner, namespace.as_deref()))?.into())
}

fn attr_lookup_namespace_uri(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let owner = lookup_owner(realm, args)?;
    let prefix = nullable_dom_string(realm, args.arg(0))?;
    let Some(owner) = owner else {
        return Ok(Value::Null);
    };
    Ok(with_doc(realm, |d| d.lookup_namespace_uri(owner, prefix.as_deref()))?.into())
}

fn attr_is_default_namespace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let owner = lookup_owner(realm, args)?;
    let namespace = nullable_dom_string(realm, args.arg(0))?;
    let Some(owner) = owner else {
        // "locate a namespace" for null is null.
        return Ok(namespace.as_deref().is_none_or(str::is_empty).into());
    };
    Ok(with_doc(realm, |d| {
        d.is_default_namespace(owner, namespace.as_deref())
    })?
    .into())
}

/// `insertBefore`/`appendChild`/`replaceChild` on an `Attr`: DOM §4.2.3
/// "ensure pre-insertion validity" step 1 (an `Attr` cannot be a parent).
fn attr_hierarchy_error(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Err(throw_dom_error(realm, &DomError::HierarchyRequest))
}

/// `removeChild` on an `Attr`: DOM §4.2.3 "pre-remove" step 1 (it has no
/// children).
fn attr_remove_child(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_attr(realm, args)?;
    Err(throw_dom_error(realm, &DomError::NotFound))
}

// ----------------------------------------------------------------------
// NamedNodeMap (DOM §4.9.1)
// ----------------------------------------------------------------------

fn map_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    Ok(this_data::<NamedNodeMapData>(realm, args)?.element)
}

fn hook_element(data: &HostData) -> Option<NodeId> {
    data.downcast_ref::<NamedNodeMapData>().map(|d| d.element)
}

fn attribute_count(doc: &Document, element: NodeId) -> u32 {
    doc.element(element)
        .map_or(0, |e| u32::try_from(e.attrs.len()).unwrap_or(u32::MAX))
}

/// The `Attr` at `index` of `element`'s attribute list.
fn attr_at(realm: &mut dyn Realm, element: NodeId, index: u32) -> Result<Option<Object>, Throw> {
    let found = with_doc(realm, |d| {
        let i = usize::try_from(index).ok()?;
        let a = d.element(element)?.attrs.get(i)?;
        Some((a.name.clone(), a.value.clone()))
    })?;
    match found {
        Some((name, value)) => attr_object(realm, element, &name, value).map(Some),
        None => Ok(None),
    }
}

fn hook_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    let Some(element) = hook_element(data) else {
        return Ok(0);
    };
    with_doc(realm, |d| attribute_count(d, element))
}

fn hook_index(realm: &mut dyn Realm, data: &HostData, index: u32) -> Result<Option<Value>, Throw> {
    let Some(element) = hook_element(data) else {
        return Ok(None);
    };
    Ok(attr_at(realm, element, index)?.map(Value::Object))
}

/// DOM §4.9.1 supported property names: the qualified names of the
/// attributes, without duplicates; for an HTML element in an HTML
/// document, only names without ASCII upper alphas (such names are
/// unreachable by the lowercasing getter).
fn supported_names(doc: &Document, element: NodeId) -> Vec<String> {
    let Some(e) = doc.element(element) else {
        return Vec::new();
    };
    let lowercase_only = lowercases_names(doc, element);
    let mut names: Vec<String> = Vec::with_capacity(e.attrs.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(e.attrs.len());
    for a in &e.attrs {
        let q = qualified_name(&a.name);
        if lowercase_only && q.bytes().any(|b| b.is_ascii_uppercase()) {
            continue;
        }
        if seen.insert(q.clone()) {
            names.push(q);
        }
    }
    names
}

fn hook_names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(element) = hook_element(data) else {
        return Ok(Vec::new());
    };
    with_doc(realm, |d| supported_names(d, element))
}

fn hook_named(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<Option<Value>, Throw> {
    let Some(map) = data.downcast_ref::<NamedNodeMapData>() else {
        return Ok(None);
    };
    let element = map.element;
    let found = with_doc(realm, |d| {
        if lowercases_names(d, element) && name.bytes().any(|b| b.is_ascii_uppercase()) {
            return None;
        }
        let attrs = &d.element(element)?.attrs;
        let Ok(mut index) = map.index.try_borrow_mut() else {
            return attrs
                .iter()
                .find(|a| qualified_name_is(&a.name, name))
                .map(|a| (a.name.clone(), a.value.clone()));
        };
        let key = collections::attributes_key(d, element);
        let index = match index.take() {
            Some(i) if i.key == key => index.insert(i),
            _ => index.insert(NameIndex::build(d, element)),
        };
        let a = attrs.get(*index.positions.get(name)?)?;
        Some((a.name.clone(), a.value.clone()))
    })?;
    match found {
        Some((qname, value)) => Ok(Some(attr_object(realm, element, &qname, value)?.into())),
        None => Ok(None),
    }
}

fn map_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    Ok(with_doc(realm, |d| attribute_count(d, element))?.into())
}

fn map_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    require_args(realm, args, 1, "item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    Ok(attr_at(realm, element, index)?.map_or(Value::Null, Value::Object))
}

fn map_get_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    require_args(realm, args, 1, "getNamedItem")?;
    let qualified = dom_string(realm, args.arg(0))?;
    attr_by_name(realm, element, &qualified)
}

fn map_get_named_item_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    require_args(realm, args, 2, "getNamedItemNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    attr_by_ns(realm, element, &namespace, &local)
}

fn map_set_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    set_attribute_node_on(realm, element, args, "setNamedItem")
}

fn map_set_named_item_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    set_attribute_node_on(realm, element, args, "setNamedItemNS")
}

/// Remove the attribute whose `Attr` is `attr` (a value from
/// `attr_by_name`/`attr_by_ns`), returning it; NotFoundError for null.
fn remove_found(realm: &mut dyn Realm, element: NodeId, attr: Value) -> Result<Value, Throw> {
    let Some(data) = attr.as_object().and_then(|o| attr_data_of(realm, o)) else {
        return Err(throw_dom_error(realm, &DomError::NotFound));
    };
    let name = data.state.borrow().name.clone();
    remove_attribute_named(realm, element, &name)?;
    Ok(attr)
}

/// DOM §4.9.1 `removeNamedItem(qualifiedName)`.
fn map_remove_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    require_args(realm, args, 1, "removeNamedItem")?;
    let qualified = dom_string(realm, args.arg(0))?;
    let attr = attr_by_name(realm, element, &qualified)?;
    remove_found(realm, element, attr)
}

/// DOM §4.9.1 `removeNamedItemNS(namespace, localName)`.
fn map_remove_named_item_ns(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = map_element(realm, args)?;
    require_args(realm, args, 2, "removeNamedItemNS")?;
    let namespace = namespace_arg(realm, args.arg(0))?;
    let local = dom_string(realm, args.arg(1))?;
    let attr = attr_by_ns(realm, element, &namespace, &local)?;
    remove_found(realm, element, attr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_names_skip_uppercase_and_duplicates_for_html() {
        let mut doc = Document::new();
        let el = doc.create_html_element("div", &[("id", "a")]);
        doc.set_attribute(
            el,
            QualName::new(Some(Atom::from("x")), Namespace::XLink, Atom::from("Href")),
            "1".into(),
        );
        doc.set_attribute(
            el,
            QualName::new(Some(Atom::from("x")), Namespace::Svg, Atom::from("Href")),
            "2".into(),
        );
        doc.set_attribute(
            el,
            QualName::new(Some(Atom::from("y")), Namespace::Svg, Atom::from("b")),
            "3".into(),
        );
        // `Document::new` is an HTML document.
        assert_eq!(doc.kind, DocumentKind::Html);
        assert_eq!(supported_names(&doc, el), vec!["id", "y:b"]);
        doc.kind = DocumentKind::Xml;
        assert_eq!(supported_names(&doc, el), vec!["id", "x:Href", "y:b"]);
    }
}
