//! `MutationObserver` and `MutationRecord` (DOM §4.3).
//!
//! The document queues records as it mutates ([`ferrite_dom::document::observers`]):
//! registrations and queues are plain data keyed by node and observer id.
//! This module is the JavaScript side: the observer objects, the
//! `MutationRecord` objects built at delivery, and the mutation observer
//! microtask (DOM §4.3.3 "notify mutation observers").
//!
//! Scheduling. Mutations happen inside [`super::with_doc`] and
//! [`super::with_page`] closures, which must not call the realm, so those
//! check the document's pending flag after their closure ([`flush`]), as
//! does the start of every microtask checkpoint (for changes the parser or
//! the engine made). [`flush`] queues one microtask through
//! [`Realm::queue_microtask`]; records queued by callbacks are delivered
//! by a new microtask in the same checkpoint.
//!
//! Lifetime. An observer with a registration is kept alive by
//! [`MutationObserverState::registered`] (DOM §4.3.1: the node list keeps
//! it); nodes live as long as the document, so nothing else needs to.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ferrite_dom::NodeId;
use ferrite_dom::document::observers::{
    ObserveOptions, ObserverEvents, ObserverId, ObserverRecord,
};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, Microtask, Object, Realm,
    Throw, Value,
};

use super::collections::static_node_list;
use super::webidl::{
    boolean, callback_function, dictionary_member, dom_string, require_args, sequence, this_data,
};
use super::wrap::{node_arg, node_object, node_value};
use super::{host, with_doc};
use crate::script::ScriptHost;

/// The most names `attributeFilter` takes.
const MAX_ATTRIBUTE_FILTER: usize = 1 << 20;

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct MutationObserverState {
    next_id: Cell<ObserverId>,
    /// Observers with at least one registration, by id.
    registered: RefCell<HashMap<ObserverId, Object>>,
}

/// The host data of a `MutationObserver`.
struct ObserverData {
    id: ObserverId,
    callback: Object,
}

/// The host data of a `MutationRecord`: the record, and the `NodeList`s
/// made on first use so `record.addedNodes === record.addedNodes`.
struct RecordData {
    record: ObserverRecord,
    added: OnceCell<Object>,
    removed: OnceCell<Object>,
}

// ----- MutationObserver -----

/// `new MutationObserver(callback)` (DOM §4.3.1), honouring NewTarget.
fn construct_observer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "MutationObserver")?;
    let callback = callback_function(realm, args.arg(0))?;
    let host = host(realm)?;
    let state = &host.bindings.mutation_observer;
    let id = state.next_id.get().saturating_add(1);
    state.next_id.set(id);
    let proto = match args.new_target {
        Some(target) => match realm.get(target, "prototype")? {
            Value::Object(proto) => Some(proto),
            _ => None,
        },
        None => None,
    };
    let data: HostData = Rc::new(ObserverData { id, callback });
    let object = match proto.or_else(|| realm.interface_prototype("MutationObserver")) {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object("MutationObserver", data)?,
    };
    Ok(Value::Object(object))
}

fn type_error(realm: &mut dyn Realm, message: &str) -> Throw {
    realm.new_error(ErrorKind::TypeError, message)
}

/// `MutationObserverInit` (DOM §4.3.1) converted member by member in
/// lexicographic order (WebIDL §3.2.17), then validated by `observe()`
/// steps 1–6.
fn convert_options(realm: &mut dyn Realm, init: &Value) -> Result<ObserveOptions, Throw> {
    let member = |realm: &mut dyn Realm, key: &str| dictionary_member(realm, init, key);
    let value = member(realm, "attributeFilter")?;
    let attribute_filter = if value.is_undefined() {
        None
    } else {
        let names = sequence(realm, &value, MAX_ATTRIBUTE_FILTER)?;
        let mut filter: HashSet<Box<str>> = HashSet::with_capacity(names.len());
        for name in &names {
            filter.insert(dom_string(realm, name)?.into_boxed_str());
        }
        Some(filter)
    };
    let attribute_old_value = member(realm, "attributeOldValue")?;
    let attributes = member(realm, "attributes")?;
    let character_data = member(realm, "characterData")?;
    let character_data_old_value = member(realm, "characterDataOldValue")?;
    let child_list = boolean(&member(realm, "childList")?);
    let subtree = boolean(&member(realm, "subtree")?);

    // Steps 1–2: asking for old values or a filter implies the kind.
    let attributes_present = !attributes.is_undefined();
    let mut attributes_on = boolean(&attributes);
    if !attributes_present && (!attribute_old_value.is_undefined() || attribute_filter.is_some()) {
        attributes_on = true;
    }
    let mut character_data_on = boolean(&character_data);
    if character_data.is_undefined() && !character_data_old_value.is_undefined() {
        character_data_on = true;
    }
    let attribute_old_value = boolean(&attribute_old_value);
    let character_data_old_value = boolean(&character_data_old_value);
    // Steps 3–6.
    if !(child_list || attributes_on || character_data_on) {
        return Err(type_error(
            realm,
            "The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.",
        ));
    }
    if attribute_old_value && !attributes_on {
        return Err(type_error(
            realm,
            "The options object may only set 'attributeOldValue' to true when 'attributes' is true or not present.",
        ));
    }
    if attribute_filter.is_some() && !attributes_on {
        return Err(type_error(
            realm,
            "The options object may only set 'attributeFilter' when 'attributes' is true or not present.",
        ));
    }
    if character_data_old_value && !character_data_on {
        return Err(type_error(
            realm,
            "The options object may only set 'characterDataOldValue' to true when 'characterData' is true or not present.",
        ));
    }
    Ok(ObserveOptions {
        child_list,
        subtree,
        attributes: attributes_on,
        attribute_old_value,
        attribute_filter,
        character_data: character_data_on,
        character_data_old_value,
    })
}

/// `observe(target, options)` (DOM §4.3.1).
fn observer_observe(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let observer = this_data::<ObserverData>(realm, args)?;
    require_args(realm, args, 1, "observe")?;
    let target = node_arg(realm, args, 0, "observe")?;
    let options = convert_options(realm, args.arg(1))?;
    with_doc(realm, |d| d.observer_observe(observer.id, target, options))?;
    if let Value::Object(this) = args.this {
        let host = host(realm)?;
        host.bindings
            .mutation_observer
            .registered
            .borrow_mut()
            .insert(observer.id, this.clone());
    }
    Ok(Value::Undefined)
}

/// `disconnect()` (DOM §4.3.1).
fn observer_disconnect(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let observer = this_data::<ObserverData>(realm, args)?;
    with_doc(realm, |d| d.observer_disconnect(observer.id))?;
    let host = host(realm)?;
    host.bindings
        .mutation_observer
        .registered
        .borrow_mut()
        .remove(&observer.id);
    Ok(Value::Undefined)
}

/// `takeRecords()` (DOM §4.3.1).
fn observer_take_records(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let observer = this_data::<ObserverData>(realm, args)?;
    let records = with_doc(realm, |d| d.observer_take_records(observer.id))?;
    Ok(Value::Object(record_array(realm, records)?))
}

/// The array of `MutationRecord` objects for `records`.
fn record_array(realm: &mut dyn Realm, records: Vec<ObserverRecord>) -> Result<Object, Throw> {
    let mut items = Vec::with_capacity(records.len());
    for record in records {
        let data: HostData = Rc::new(RecordData {
            record,
            added: OnceCell::new(),
            removed: OnceCell::new(),
        });
        items.push(Value::Object(
            realm.new_platform_object("MutationRecord", data)?,
        ));
    }
    Ok(realm.new_array(items))
}

const MUTATION_OBSERVER: InterfaceDef = InterfaceDef {
    name: "MutationObserver",
    parent: None,
    constructor: Some(construct_observer),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "observe",
            length: 1,
            f: observer_observe,
        },
        MethodDef {
            name: "disconnect",
            length: 0,
            f: observer_disconnect,
        },
        MethodDef {
            name: "takeRecords",
            length: 0,
            f: observer_take_records,
        },
    ],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- MutationRecord -----

fn record_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    Ok(data.record.kind.as_str().into())
}

fn record_target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    node_object(realm, data.record.target).map(Value::Object)
}

/// A `[SameObject]` static `NodeList` of `nodes`, made on first use.
fn node_list_of(
    realm: &mut dyn Realm,
    cell: &OnceCell<Object>,
    nodes: &[NodeId],
) -> Result<Value, Throw> {
    if let Some(list) = cell.get() {
        return Ok(Value::Object(list.clone()));
    }
    let list = static_node_list(realm, nodes.to_vec())?;
    Ok(Value::Object(cell.get_or_init(|| list).clone()))
}

fn record_added_nodes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    node_list_of(realm, &data.added, &data.record.added)
}

fn record_removed_nodes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    node_list_of(realm, &data.removed, &data.record.removed)
}

fn record_previous_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    node_value(realm, data.record.previous_sibling)
}

fn record_next_sibling(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    node_value(realm, data.record.next_sibling)
}

fn record_attribute_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    Ok(data
        .record
        .attribute_name
        .as_ref()
        .map(|name| name.as_str())
        .into())
}

fn record_attribute_namespace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    Ok(data
        .record
        .attribute_namespace
        .as_ref()
        .map(|ns| ns.url())
        .into())
}

fn record_old_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RecordData>(realm, args)?;
    Ok(data.record.old_value.as_deref().into())
}

const MUTATION_RECORD: InterfaceDef = InterfaceDef {
    name: "MutationRecord",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "type",
            get: record_type,
            set: None,
        },
        AttributeDef {
            name: "target",
            get: record_target,
            set: None,
        },
        AttributeDef {
            name: "addedNodes",
            get: record_added_nodes,
            set: None,
        },
        AttributeDef {
            name: "removedNodes",
            get: record_removed_nodes,
            set: None,
        },
        AttributeDef {
            name: "previousSibling",
            get: record_previous_sibling,
            set: None,
        },
        AttributeDef {
            name: "nextSibling",
            get: record_next_sibling,
            set: None,
        },
        AttributeDef {
            name: "attributeName",
            get: record_attribute_name,
            set: None,
        },
        AttributeDef {
            name: "attributeNamespace",
            get: record_attribute_namespace,
            set: None,
        },
        AttributeDef {
            name: "oldValue",
            get: record_old_value,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- Notification -----

/// Act on what the document's observers need after a mutation (DOM
/// §4.3.1 "queue a mutation observer microtask"): queue the notification
/// microtask if none is queued, and note a queue that overflowed. A
/// field read when there is nothing to do.
pub(crate) fn flush(realm: &mut dyn Realm, host: &ScriptHost) {
    let Some(events) = host.with_document(|d| {
        if d.observer_attention() {
            d.take_observer_events()
        } else {
            ObserverEvents::default()
        }
    }) else {
        return;
    };
    if events.overflow {
        report(
            CompatArea::Script,
            "MutationObserver queue limit",
            "a MutationObserver's record queue is full (more than 1,000,000 records, 64 MiB of old values or 16 MiB of node lists); \
             further records are dropped until it is read",
        );
    }
    if events.schedule {
        realm.queue_microtask(Microtask::Host(Box::new(notify)));
    }
}

/// DOM §4.3.3 "notify mutation observers": deliver each observer's
/// records to its callback in creation order, reporting exceptions.
fn notify(realm: &mut dyn Realm) {
    let Ok(host) = host(realm) else { return };
    let Some(observers) = host.with_document(|d| d.observers_begin_notification()) else {
        return;
    };
    for id in observers {
        let Some(records) = host.with_document(|d| d.observer_take_for_notification(id)) else {
            return;
        };
        if records.is_empty() {
            continue;
        }
        let object = host
            .bindings
            .mutation_observer
            .registered
            .borrow()
            .get(&id)
            .cloned();
        let Some(object) = object else { continue };
        let this = Value::Object(object);
        let Some(data) = super::webidl::data_of::<ObserverData>(realm, &this) else {
            continue;
        };
        let result = match record_array(realm, records) {
            Ok(array) => {
                let callback = Value::Object(data.callback.clone());
                host.run_callback(realm, |realm| {
                    realm.call(&callback, &this, &[Value::Object(array), this.clone()])
                })
            }
            Err(thrown) => Err(thrown),
        };
        if let Err(thrown) = result {
            host.report_exception(realm, &thrown, false);
        }
    }
    flush(realm, &host);
}

/// Define the interfaces.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&MUTATION_RECORD)?;
    realm.define_interface(&MUTATION_OBSERVER)
}
