//! DOM §4.2.10.2 `HTMLCollection`: `length`, `item()`, `namedItem()`,
//! indexed properties, and `[LegacyUnenumerableNamedProperties]` named
//! properties.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferrite_dom::{Document, Namespace, NodeId, atoms};
use ferrite_script::{
    AttributeDef, CallArgs, HostData, InterfaceDef, LegacyHooks, MethodDef, Object, Realm, Throw,
    Value,
};

use super::{Members, Subclass};
use crate::script::bindings::webidl::{dom_string, require_args, this_data, unsigned_long};
use crate::script::bindings::with_doc;
use crate::script::bindings::wrap::{node_object, node_value};

/// The host data of an `HTMLCollection`.
pub(super) struct CollectionData {
    members: Members,
    /// The HTML subclass the collection implements, if any.
    subclass: Option<&'static Subclass>,
    /// The supported property names and the element each stands for,
    /// rebuilt when the document changes.
    names: RefCell<Option<NameMap>>,
}

/// DOM §4.2.10.2 "supported property names" with the element `namedItem`
/// returns for each.
struct NameMap {
    /// The members' key ([`Members::key`]) and the latest `id`/`name`
    /// change of their document when this was built.
    key: (u64, u64),
    first: HashMap<Box<str>, NodeId>,
    order: Vec<Box<str>>,
}

impl NameMap {
    /// For each member in order: its ID unless already present, then (HTML
    /// elements) its non-empty `name` unless already present. The first
    /// member contributing a name is the one `namedItem` returns.
    fn build(doc: &Document, key: (u64, u64), members: &[NodeId]) -> Self {
        let mut map = NameMap {
            key,
            first: HashMap::new(),
            order: Vec::new(),
        };
        for &el in members {
            let Some(e) = doc.element(el) else { continue };
            let id = e.id.as_ref().map(|a| a.as_str()).filter(|s| !s.is_empty());
            let name = if e.name.ns == Namespace::Html {
                e.get_attr(&atoms::NAME).filter(|s| !s.is_empty())
            } else {
                None
            };
            for key in [id, name].into_iter().flatten() {
                if !map.first.contains_key(key) {
                    map.first.insert(key.into(), el);
                    map.order.push(key.into());
                }
            }
        }
        map
    }
}

impl CollectionData {
    /// Run `f` on the current name map.
    fn with_names<R>(&self, doc: &Document, f: impl FnOnce(&NameMap) -> R) -> R {
        let key = (self.members.key(doc), self.members.names_key(doc));
        let mut names = self.names.borrow_mut();
        let map = match names.take() {
            Some(map) if map.key == key => map,
            _ => self.members.with(doc, |m| NameMap::build(doc, key, m)),
        };
        let result = f(&map);
        *names = Some(map);
        result
    }

    /// `namedItem(key)`: null for the empty string.
    fn named_item(&self, doc: &Document, key: &str) -> Option<NodeId> {
        if key.is_empty() {
            return None;
        }
        self.with_names(doc, |m| m.first.get(key).copied())
    }
}

const HTML_COLLECTION: InterfaceDef = InterfaceDef {
    name: "HTMLCollection",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "item",
            length: 1,
            f: item,
        },
        MethodDef {
            name: "namedItem",
            length: 1,
            f: named_item,
        },
    ],
    attributes: &[AttributeDef {
        name: "length",
        get: length,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// `HTMLCollection`'s indexed and named properties (subclasses extend
/// them).
pub(super) const BASE_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(index_count),
    index_get: Some(index_get),
    index_set: None,
    names: Some(names),
    named_get: Some(named_get),
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: true,
};

static HOOKS: LegacyHooks = BASE_HOOKS;

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&HTML_COLLECTION)?;
    // An indexed getter without `iterable<>`: only `@@iterator`
    // (WebIDL §3.7.9).
    realm.define_indexed_iteration("HTMLCollection", false)
}

pub(super) fn new(realm: &mut dyn Realm, members: Members) -> Result<Object, Throw> {
    let data = Rc::new(CollectionData {
        members,
        subclass: None,
        names: RefCell::new(None),
    });
    realm.new_legacy_platform_object("HTMLCollection", data, &HOOKS)
}

/// A collection implementing `subclass`.
pub(super) fn new_subclass(
    realm: &mut dyn Realm,
    members: Members,
    subclass: &'static Subclass,
) -> Result<Object, Throw> {
    let data = Rc::new(CollectionData {
        members,
        subclass: Some(subclass),
        names: RefCell::new(None),
    });
    realm.new_legacy_platform_object(subclass.interface, data, subclass.hooks)
}

/// The root of the collection with host data `data`, when it implements
/// `subclass`.
pub(super) fn subclass_root(data: &HostData, subclass: &'static Subclass) -> Option<NodeId> {
    let c = data.downcast_ref::<CollectionData>()?;
    if c.subclass.is_some_and(|s| std::ptr::eq(s, subclass)) {
        c.members.root
    } else {
        None
    }
}

fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let c = this_data::<CollectionData>(realm, args)?;
    let n = with_doc(realm, |doc| c.members.len(doc))?;
    Ok(Value::from(n))
}

fn item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let c = this_data::<CollectionData>(realm, args)?;
    require_args(realm, args, 1, "HTMLCollection.item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    let node = with_doc(realm, |doc| c.members.get(doc, index))?;
    node_value(realm, node)
}

fn named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let c = this_data::<CollectionData>(realm, args)?;
    require_args(realm, args, 1, "HTMLCollection.namedItem")?;
    let key = dom_string(realm, args.arg(0))?;
    let node = with_doc(realm, |doc| c.named_item(doc, &key))?;
    node_value(realm, node)
}

fn index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    match data.downcast_ref::<CollectionData>() {
        Some(c) => with_doc(realm, |doc| c.members.len(doc)),
        None => Ok(0),
    }
}

fn index_get(realm: &mut dyn Realm, data: &HostData, index: u32) -> Result<Option<Value>, Throw> {
    let Some(c) = data.downcast_ref::<CollectionData>() else {
        return Ok(None);
    };
    match with_doc(realm, |doc| c.members.get(doc, index))? {
        Some(node) => Ok(Some(Value::Object(node_object(realm, node)?))),
        None => Ok(None),
    }
}

fn names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(c) = data.downcast_ref::<CollectionData>() else {
        return Ok(Vec::new());
    };
    with_doc(realm, |doc| {
        c.with_names(doc, |m| m.order.iter().map(|n| n.to_string()).collect())
    })
}

fn named_get(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<Option<Value>, Throw> {
    let Some(c) = data.downcast_ref::<CollectionData>() else {
        return Ok(None);
    };
    match with_doc(realm, |doc| c.named_item(doc, name))? {
        Some(node) => Ok(Some(Value::Object(node_object(realm, node)?))),
        None => Ok(None),
    }
}
