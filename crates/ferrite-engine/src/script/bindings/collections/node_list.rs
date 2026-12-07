//! DOM §4.2.10.1 `NodeList`: `length`, `item()`, indexed properties and
//! `iterable<Node>`.

use std::rc::Rc;

use ferrite_script::{
    AttributeDef, CallArgs, HostData, InterfaceDef, LegacyHooks, MethodDef, Object, Realm, Throw,
    Value,
};

use super::Members;
use crate::script::bindings::webidl::{require_args, this_data, unsigned_long};
use crate::script::bindings::with_doc;
use crate::script::bindings::wrap::{node_object, node_value};

/// The host data of a `NodeList`.
pub(super) struct NodeListData(pub(super) Members);

const NODE_LIST: InterfaceDef = InterfaceDef {
    name: "NodeList",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "item",
        length: 1,
        f: item,
    }],
    attributes: &[AttributeDef {
        name: "length",
        get: length,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Indexed properties only (no named getter).
static HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(index_count),
    index_get: Some(index_get),
    index_set: None,
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&NODE_LIST)?;
    // `iterable<Node>` with an indexed getter: a value iterator whose
    // members are %Array.prototype%'s (WebIDL §3.7.10).
    realm.define_indexed_iteration("NodeList", true)
}

pub(super) fn new(realm: &mut dyn Realm, members: Members) -> Result<Object, Throw> {
    realm.new_legacy_platform_object("NodeList", Rc::new(NodeListData(members)), &HOOKS)
}

/// `length`: the number of nodes.
fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = this_data::<NodeListData>(realm, args)?;
    let n = with_doc(realm, |doc| list.0.len(doc))?;
    Ok(Value::from(n))
}

/// `item(index)`: the index-th node, or null.
fn item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = this_data::<NodeListData>(realm, args)?;
    require_args(realm, args, 1, "NodeList.item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    let node = with_doc(realm, |doc| list.0.get(doc, index))?;
    node_value(realm, node)
}

fn index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    match data.downcast_ref::<NodeListData>() {
        Some(list) => with_doc(realm, |doc| list.0.len(doc)),
        None => Ok(0),
    }
}

fn index_get(realm: &mut dyn Realm, data: &HostData, index: u32) -> Result<Option<Value>, Throw> {
    let Some(list) = data.downcast_ref::<NodeListData>() else {
        return Ok(None);
    };
    match with_doc(realm, |doc| list.0.get(doc, index))? {
        Some(node) => Ok(Some(Value::Object(node_object(realm, node)?))),
        None => Ok(None),
    }
}
