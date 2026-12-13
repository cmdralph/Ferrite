//! CSSOM View §4 `MediaQueryList` (`window.matchMedia()`) and its change
//! events (`MediaQueryListEvent`, defined with the other event interfaces).
//!
//! A list evaluates its queries against the page's [`Device`] whenever
//! `matches` is read. Change notification (§4.2 "evaluate media queries and
//! report changes") needs no registry of lists: a list only matters while
//! it has listeners or an `onchange` handler, which keeps its object in
//! the events area, and [`evaluate_media_queries`] asks that area for the
//! listening objects when the device has changed. A list nobody listens to
//! is garbage like any other object and never keeps the realm busy.

use std::rc::Rc;

use ferrite_css::{Device, MediaList};
use ferrite_dom::events::EventTarget;
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use crate::script::ScriptHost;
use crate::script::bindings::events::handlers::{event_handler_value, set_event_handler_value};
use crate::script::bindings::events::target::{new_object_target, object_target_state};
use crate::script::bindings::events::{self, EventInit, Flags};
use crate::script::bindings::interaction::fire_event;
use crate::script::bindings::webidl::{callback_interface, dom_string, require_args};
use crate::script::bindings::window::this_window;
use crate::script::bindings::{host, with_page};

/// The state of a `MediaQueryList`: its parsed queries.
struct MediaQueryList {
    media: MediaList,
}

/// Built-ins the legacy `addListener`/`removeListener` call, captured
/// before any page script runs so redefining `addEventListener` cannot
/// change what they do.
pub(super) struct Originals {
    add_event_listener: Object,
    remove_event_listener: Object,
}

const MEDIA_QUERY_LIST: InterfaceDef = InterfaceDef {
    name: "MediaQueryList",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "addListener",
            length: 1,
            f: add_listener,
        },
        MethodDef {
            name: "removeListener",
            length: 1,
            f: remove_listener,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "media",
            get: get_media,
            set: None,
        },
        AttributeDef {
            name: "matches",
            get: get_matches,
            set: None,
        },
        AttributeDef {
            name: "onchange",
            get: get_onchange,
            set: Some(set_onchange),
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `MediaQueryList` and capture the `EventTarget` methods.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    let Some(proto) = realm.interface_prototype("EventTarget") else {
        return Err(realm.new_error(ErrorKind::TypeError, "EventTarget is not defined."));
    };
    let (Value::Object(add_event_listener), Value::Object(remove_event_listener)) = (
        realm.get(&proto, "addEventListener")?,
        realm.get(&proto, "removeEventListener")?,
    ) else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "EventTarget has no addEventListener or removeEventListener.",
        ));
    };
    let host = host(realm)?;
    *host.bindings.cssom.originals.borrow_mut() = Some(Originals {
        add_event_listener,
        remove_event_listener,
    });
    realm.define_interface(&MEDIA_QUERY_LIST)
}

/// `window.matchMedia(query)` (CSSOM View §4.1): a `MediaQueryList` for
/// the parsed query.
pub(super) fn match_media(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "matchMedia")?;
    let query = dom_string(realm, args.arg(0))?;
    let list = MediaQueryList {
        media: MediaList::parse(&query),
    };
    // The device lists are compared against when it changes starts here.
    let host = host(realm)?;
    let device = with_page(realm, |page| page.device().clone())?;
    host.bindings
        .cssom
        .evaluated
        .borrow_mut()
        .get_or_insert(device);
    let (object, _) = new_object_target(realm, "MediaQueryList", None, Some(Rc::new(list)))?;
    Ok(Value::Object(object))
}

fn this_list(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<(u64, Rc<MediaQueryList>), Throw> {
    match object_target_state::<MediaQueryList>(realm, args.this) {
        Some(found) => Ok(found),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

fn get_media(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (_, list) = this_list(realm, args)?;
    Ok(list.media.text().into())
}

/// `matches`: whether the queries match the page's device now.
fn get_matches(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (_, list) = this_list(realm, args)?;
    let matches = with_page(realm, |page| list.media.evaluate(page.device()))?;
    Ok(matches.into())
}

fn get_onchange(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (id, _) = this_list(realm, args)?;
    event_handler_value(realm, EventTarget::Object(id), "onchange")
}

fn set_onchange(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (id, _) = this_list(realm, args)?;
    require_args(realm, args, 1, "onchange")?;
    let object = args.this.as_object().cloned();
    set_event_handler_value(
        realm,
        EventTarget::Object(id),
        object.as_ref(),
        "onchange",
        args.arg(0),
    )?;
    Ok(Value::Undefined)
}

/// `addListener(callback)` and `removeListener(callback)` (CSSOM View
/// §4.2): "add or remove an event listener" for `change` with the callback
/// and no options, which is what `addEventListener("change", callback)`
/// does (`null` adds nothing).
fn legacy_listener(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    add: bool,
    operation: &str,
) -> Result<Value, Throw> {
    this_list(realm, args)?;
    require_args(realm, args, 1, operation)?;
    let callback = callback_interface(realm, args.arg(0))?;
    let host = host(realm)?;
    let method = {
        let originals = host.bindings.cssom.originals.borrow();
        originals.as_ref().map(|o| {
            if add {
                o.add_event_listener.clone()
            } else {
                o.remove_event_listener.clone()
            }
        })
    };
    let Some(method) = method else {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    };
    let callback = callback.map_or(Value::Null, Value::Object);
    realm.call(
        &Value::Object(method),
        args.this,
        &[Value::from("change"), callback],
    )?;
    Ok(Value::Undefined)
}

fn add_listener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    legacy_listener(realm, args, true, "addListener")
}

fn remove_listener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    legacy_listener(realm, args, false, "removeListener")
}

/// CSSOM View §4.2 "evaluate media queries and report changes": when the
/// device changed since the last call, fire `change` at every
/// `MediaQueryList` with listeners whose result differs between the old
/// and the new device. The engine calls this from "update the rendering"
/// and when the viewport or pixel ratio changes, with no page borrow held.
pub(crate) fn evaluate_media_queries(
    realm: &mut dyn Realm,
    host: &ScriptHost,
) -> Result<(), Throw> {
    let Some(new) = host.page().try_borrow().map(|p| p.device().clone()) else {
        return Ok(());
    };
    let old = {
        let mut evaluated = host.bindings.cssom.evaluated.borrow_mut();
        match evaluated.replace(new.clone()) {
            Some(old) if old != new => old,
            _ => return Ok(()),
        }
    };
    // "Run the following steps for each MediaQueryList object in order of
    // creation": the ids of event targets are handed out in that order.
    let mut changed: Vec<(u64, MediaList, bool)> = Vec::new();
    for object in events::listening_objects(host) {
        let value = Value::Object(object);
        let Some((id, list)) = object_target_state::<MediaQueryList>(realm, &value) else {
            continue;
        };
        let after = list.media.evaluate(&new);
        if list.media.evaluate(&old) != after {
            changed.push((id, list.media.clone(), after));
        }
    }
    changed.sort_by_key(|(id, ..)| *id);
    for (id, media, matches) in changed {
        let init = EventInit::MediaQueryListEvent {
            media: media.text().to_owned(),
            matches,
        };
        fire_event(
            realm,
            host,
            EventTarget::Object(id),
            "change",
            Flags::default(),
            init,
        );
    }
    Ok(())
}

/// The device the media queries were last evaluated for (see
/// [`evaluate_media_queries`]).
pub(super) type Evaluated = Option<Device>;
