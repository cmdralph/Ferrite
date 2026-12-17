//! Web Storage (HTML §12.2): the `Storage` interface and the Window's
//! `localStorage` and `sessionStorage`.
//!
//! `Storage` is a legacy platform object with named properties: `getter`,
//! `setter` and `deleter` on string keys over the area's entries, the
//! supported property names being its keys (WebIDL §3.9). It does not have
//! `[LegacyOverrideBuiltIns]`, so the methods and `length` shadow stored
//! keys of the same name when read, while assignment (`[[Set]]`) always
//! stores the key.
//!
//! The areas live outside the document: `localStorage` in the shared
//! [`WebStorage`] (one area per origin, every tab; for a tab in its own
//! process the browser's, behind a pipe), `sessionStorage` in the
//! tab's [`SessionStorage`] (one area per origin, surviving navigations
//! and a crash recovery). The engine hands the document its
//! [`StorageEnv`] when it commits ([`attach`]); a change to `localStorage`
//! is broadcast to the other tabs, whose engines call [`receive`] to queue
//! the `storage` event (HTML §12.2.4) at their same-origin document. The
//! originating document never gets the event.
//!
//! Opaque origins (`data:`, `about:blank`, `file:` documents) have no
//! storage: the accessors throw a `SecurityError` (HTML §12.2.2/§12.2.3).
//! Disk errors never reach script: [`ferrite_store`] logs them and keeps
//! the change in memory; script sees a `QuotaExceededError` only when an
//! area is full.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ferrite_dom::events::EventTarget;
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{
    AttributeDef, CallArgs, HostData, InterfaceDef, LegacyHooks, MethodDef, Object, Realm, Throw,
    Value,
};
use ferrite_store::{SessionStorage, StorageChange, StorageError};

use super::dom_exception::dom_exception;
use super::events::{EventInit, Flags, fire};
use super::webidl::{dom_string, require_args, this_data, unsigned_long};
use super::window::{GlobalAttribute, define_window_members, readonly, this_window};
use super::{Task, host, with_page};
use crate::messages::TabId;
use crate::script::ScriptHost;
use crate::script::event_loop::TaskSource;
use crate::web_storage::{Delivery, StorageNotice, WebStorage};

/// What a document needs to reach its storage areas, handed over by the
/// engine when the document commits.
pub(crate) struct StorageEnv {
    /// The tab (its own changes are not announced back to it).
    pub tab: TabId,
    pub web: Arc<WebStorage>,
    pub session: Rc<RefCell<SessionStorage>>,
}

/// The storage state of a realm: its environment and the two `Storage`
/// objects, created on first use so `window.localStorage ===
/// window.localStorage`.
#[derive(Default)]
pub(crate) struct StorageState {
    env: RefCell<Option<Rc<StorageEnv>>>,
    local: RefCell<Option<Object>>,
    session: RefCell<Option<Object>>,
}

/// Connect a newly committed document to its storage.
pub(crate) fn attach(host: &ScriptHost, env: StorageEnv) {
    *host.bindings.storage.env.borrow_mut() = Some(Rc::new(env));
}

/// Which area a `Storage` object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Local,
    Session,
}

/// The host data of a `Storage` object: its area (the document's origin
/// is fixed, so it is kept here).
#[derive(Debug)]
pub(crate) struct StorageData {
    kind: Kind,
    origin: String,
}

impl StorageEnv {
    fn get(&self, data: &StorageData, key: &str) -> Option<String> {
        match data.kind {
            Kind::Local => self.web.get(&data.origin, key),
            Kind::Session => self.session.borrow().get(&data.origin, key),
        }
    }

    fn len(&self, data: &StorageData) -> usize {
        match data.kind {
            Kind::Local => self.web.len(&data.origin),
            Kind::Session => self.session.borrow().len(&data.origin),
        }
    }

    fn key(&self, data: &StorageData, index: usize) -> Option<String> {
        match data.kind {
            Kind::Local => self.web.key(&data.origin, index),
            Kind::Session => self.session.borrow().key(&data.origin, index),
        }
    }

    fn keys(&self, data: &StorageData) -> Vec<String> {
        match data.kind {
            Kind::Local => self.web.keys(&data.origin),
            Kind::Session => self.session.borrow().keys(&data.origin),
        }
    }

    fn set(
        &self,
        data: &StorageData,
        key: &str,
        value: &str,
    ) -> Result<Option<StorageChange>, StorageError> {
        match data.kind {
            Kind::Local => self.web.set(&data.origin, key, value),
            Kind::Session => self.session.borrow_mut().set(&data.origin, key, value),
        }
    }

    fn remove(&self, data: &StorageData, key: &str) -> Option<StorageChange> {
        match data.kind {
            Kind::Local => self.web.remove(&data.origin, key),
            Kind::Session => self.session.borrow_mut().remove(&data.origin, key),
        }
    }

    fn clear(&self, data: &StorageData) -> Option<StorageChange> {
        match data.kind {
            Kind::Local => self.web.clear(&data.origin),
            Kind::Session => self.session.borrow_mut().clear(&data.origin),
        }
    }
}

/// The environment of the realm's document.
fn env(realm: &mut dyn Realm) -> Result<Rc<StorageEnv>, Throw> {
    let host = host(realm)?;
    let env = host.bindings.storage.env.borrow().clone();
    match env {
        Some(env) => Ok(env),
        None => Err(dom_exception(
            realm,
            "SecurityError",
            "Web Storage is not available for this document.",
        )),
    }
}

/// The serialized origin of the realm's document and its URL; `None` for
/// an opaque origin.
fn document_origin(realm: &mut dyn Realm) -> Result<(Option<String>, String), Throw> {
    with_page(realm, |page| {
        let origin = page.url.origin();
        let serialized = origin.is_tuple().then(|| origin.ascii_serialization());
        (serialized, page.url.to_string())
    })
}

/// HTML §12.2.2 / §12.2.3 `localStorage` and `sessionStorage`: the
/// document's one `Storage` object for the area, or a `SecurityError` for
/// an opaque origin.
fn storage_object(realm: &mut dyn Realm, kind: Kind) -> Result<Object, Throw> {
    let (origin, _) = document_origin(realm)?;
    let host = host(realm)?;
    let name = match kind {
        Kind::Local => "localStorage",
        Kind::Session => "sessionStorage",
    };
    let Some(origin) = origin else {
        let message = format!(
            "Failed to read the '{name}' property from 'Window': Storage is disabled inside \
             'data:' URLs and for other documents with an opaque origin."
        );
        return Err(dom_exception(realm, "SecurityError", &message));
    };
    env(realm)?;
    let slot = match kind {
        Kind::Local => &host.bindings.storage.local,
        Kind::Session => &host.bindings.storage.session,
    };
    if let Some(object) = slot.borrow().clone() {
        return Ok(object);
    }
    let data: HostData = Rc::new(StorageData { kind, origin });
    let object = realm.new_legacy_platform_object("Storage", data, &HOOKS)?;
    *slot.borrow_mut() = Some(object.clone());
    Ok(object)
}

fn get_local_storage(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    storage_object(realm, Kind::Local).map(Value::Object)
}

fn get_session_storage(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    storage_object(realm, Kind::Session).map(Value::Object)
}

/// Announce a change made through `localStorage` to the other tabs
/// (HTML §12.2.4 "broadcast"); `sessionStorage` changes stay in the tab.
fn announce(realm: &mut dyn Realm, env: &StorageEnv, data: &StorageData, change: StorageChange) {
    if data.kind != Kind::Local {
        return;
    }
    let url = document_origin(realm)
        .map(|(_, url)| url)
        .unwrap_or_default();
    env.web.broadcast(
        env.tab,
        StorageNotice {
            origin: data.origin.clone(),
            key: change.key,
            old_value: change.old,
            new_value: change.new,
            url,
        },
    );
}

/// HTML §12.2.1 `setItem(key, value)` (also the named property setter).
fn set_item(
    realm: &mut dyn Realm,
    data: &StorageData,
    key: &str,
    value: &str,
) -> Result<(), Throw> {
    let env = env(realm)?;
    match env.set(data, key, value) {
        Ok(Some(change)) => announce(realm, &env, data, change),
        Ok(None) => {}
        Err(StorageError::QuotaExceeded) => {
            let message = format!(
                "Failed to execute 'setItem' on 'Storage': Setting the value of '{key}' \
                 exceeded the quota."
            );
            return Err(dom_exception(realm, "QuotaExceededError", &message));
        }
    }
    Ok(())
}

/// HTML §12.2.1 `removeItem(key)` (also the named property deleter).
fn remove_item(realm: &mut dyn Realm, data: &StorageData, key: &str) -> Result<(), Throw> {
    let env = env(realm)?;
    if let Some(change) = env.remove(data, key) {
        announce(realm, &env, data, change);
    }
    Ok(())
}

// ----- the interface -----

fn get_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    let env = env(realm)?;
    Ok(Value::from(
        u32::try_from(env.len(&data)).unwrap_or(u32::MAX),
    ))
}

fn key(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    require_args(realm, args, 1, "key")?;
    let index = unsigned_long(realm, args.arg(0))?;
    let env = env(realm)?;
    Ok(Value::from(env.key(&data, index as usize)))
}

fn get_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    require_args(realm, args, 1, "getItem")?;
    let key = dom_string(realm, args.arg(0))?;
    let env = env(realm)?;
    Ok(Value::from(env.get(&data, &key)))
}

fn set_item_method(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    require_args(realm, args, 2, "setItem")?;
    let key = dom_string(realm, args.arg(0))?;
    let value = dom_string(realm, args.arg(1))?;
    set_item(realm, &data, &key, &value)?;
    Ok(Value::Undefined)
}

fn remove_item_method(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    require_args(realm, args, 1, "removeItem")?;
    let key = dom_string(realm, args.arg(0))?;
    remove_item(realm, &data, &key)?;
    Ok(Value::Undefined)
}

fn clear(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<StorageData>(realm, args)?;
    let env = env(realm)?;
    if let Some(change) = env.clear(&data) {
        announce(realm, &env, &data, change);
    }
    Ok(Value::Undefined)
}

const STORAGE: InterfaceDef = InterfaceDef {
    name: "Storage",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "key",
            length: 1,
            f: key,
        },
        MethodDef {
            name: "getItem",
            length: 1,
            f: get_item,
        },
        MethodDef {
            name: "setItem",
            length: 2,
            f: set_item_method,
        },
        MethodDef {
            name: "removeItem",
            length: 1,
            f: remove_item_method,
        },
        MethodDef {
            name: "clear",
            length: 0,
            f: clear,
        },
    ],
    attributes: &[AttributeDef {
        name: "length",
        get: get_length,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- the named properties (WebIDL §3.9) -----

/// The data of a `Storage` object's hooks (`None` for a foreign object,
/// which cannot happen: the hooks are installed on our objects only).
fn data_of(data: &HostData) -> Option<Rc<StorageData>> {
    Rc::clone(data).downcast::<StorageData>().ok()
}

fn named_names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(data) = data_of(data) else {
        return Ok(Vec::new());
    };
    Ok(env(realm)?.keys(&data))
}

fn named_get(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<Option<Value>, Throw> {
    let Some(data) = data_of(data) else {
        return Ok(None);
    };
    Ok(env(realm)?.get(&data, name).map(Value::from))
}

fn named_set(
    realm: &mut dyn Realm,
    data: &HostData,
    name: &str,
    value: &Value,
) -> Result<(), Throw> {
    let Some(data) = data_of(data) else {
        return Ok(());
    };
    let value = dom_string(realm, value)?;
    set_item(realm, &data, name, &value)
}

fn named_delete(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<bool, Throw> {
    let Some(data) = data_of(data) else {
        return Ok(false);
    };
    remove_item(realm, &data, name)?;
    Ok(true)
}

/// `Storage` has a named getter, setter and deleter, and no indexed
/// properties; no `[LegacyOverrideBuiltIns]`, and the names are enumerable.
static HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(named_names),
    named_get: Some(named_get),
    named_set: Some(named_set),
    named_delete: Some(named_delete),
    override_builtins: false,
    unenumerable_names: false,
};

/// The `Storage` object of `value` (`Storage?` conversion of a
/// `StorageEvent`'s `storageArea`): `None` unless it is one.
pub(crate) fn is_storage(realm: &dyn Realm, value: &Value) -> bool {
    super::webidl::data_of::<StorageData>(realm, value).is_some()
}

// ----- storage events (HTML §12.2.4) -----

/// Another tab changed `localStorage`: if this document has the same
/// origin, queue a task on the DOM manipulation task source that fires a
/// `storage` event at its Window. The task shares the notice; its strings
/// are copied only when the event is made. The delivery also holds the
/// tab's room for pending notices until the task has run or is dropped.
pub(crate) fn receive(host: &ScriptHost, delivery: Delivery) {
    // The service sends by the origin of the document at the time; this
    // one may have replaced it since.
    let same_origin = host.page().try_borrow_mut().is_some_and(|page| {
        let origin = page.url.origin();
        origin.is_tuple() && origin.ascii_serialization() == delivery.notice().origin
    });
    if !same_origin {
        return;
    }
    let task: Task = Box::new(move |realm, host| fire_storage_event(realm, host, delivery));
    host.bindings
        .event_loop
        .borrow_mut()
        .queue_task(TaskSource::DomManipulation, task);
}

/// Record that `storage` events were dropped for the current document
/// (see `WebStorage::broadcast`).
pub(crate) fn report_overflow() {
    report(
        CompatArea::Script,
        "storage event backlog",
        "storage events were dropped: this document did not process them fast enough",
    );
}

/// The task of [`receive`]: HTML §12.2.4 steps "fire an event named
/// storage at the Window", with the document's own `localStorage` as
/// `storageArea`.
fn fire_storage_event(realm: &mut dyn Realm, host: &Rc<ScriptHost>, delivery: Delivery) {
    let Ok(storage_area) = storage_object(realm, Kind::Local) else {
        return;
    };
    let notice = delivery.notice();
    let init = EventInit::StorageEvent {
        key: notice.key.clone(),
        old_value: notice.old_value.clone(),
        new_value: notice.new_value.clone(),
        url: notice.url.clone(),
        storage_area,
    };
    if let Err(thrown) = fire(
        realm,
        EventTarget::Window,
        "storage",
        Flags::default(),
        init,
    ) {
        host.report_exception(realm, &thrown, false);
    }
}

const ATTRIBUTES: &[GlobalAttribute] = &[
    readonly("localStorage", get_local_storage),
    readonly("sessionStorage", get_session_storage),
];

/// Define `Storage`, `window.localStorage` and `window.sessionStorage`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&STORAGE)?;
    define_window_members(realm, &[], ATTRIBUTES)
}
