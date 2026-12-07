//! The `EventTarget` interface (DOM §2.7): `new EventTarget()`,
//! `addEventListener`, `removeEventListener` and `dispatchEvent`, and the
//! mapping between JavaScript values and [`EventTarget`]s.

use std::any::Any;
use std::rc::Rc;

use ferrite_dom::events::{EventTarget, ListenerOptions};
use ferrite_script::{CallArgs, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw, Value};

use super::super::webidl::{
    boolean, callback_interface, data_of, dictionary_member, dom_string, require_args,
};
use super::super::wrap::node_of;
use super::super::{host, with_doc};
use super::abort::{self, AbortAlgorithm, SignalRef};
use super::dispatch::{self, How};
use super::event::EventData;
use super::{handlers, remember_object};

/// The host data of an event target that is neither a node nor the
/// Window: `new EventTarget()`, `AbortSignal`, and the event targets of
/// later Web APIs (XMLHttpRequest, MediaQueryList, …), which put their own
/// state in [`ObjectTarget::state`].
pub(crate) struct ObjectTarget {
    /// The [`EventTarget::Object`] id.
    pub id: u64,
    /// The interface's own state; `None` for a plain `EventTarget`.
    pub state: Option<Rc<dyn Any>>,
}

/// A new platform object implementing `interface` (an interface that
/// inherits from `EventTarget`) that is an event target with a fresh id,
/// carrying `state`. `proto` overrides the prototype (constructors
/// honouring NewTarget).
pub(crate) fn new_object_target(
    realm: &mut dyn Realm,
    interface: &str,
    proto: Option<&Object>,
    state: Option<Rc<dyn Any>>,
) -> Result<(Object, u64), Throw> {
    let host = host(realm)?;
    let id = host.bindings.events.next_object_id();
    let data = Rc::new(ObjectTarget { id, state });
    let object = match proto {
        Some(proto) => realm.new_platform_object_with_proto(proto, data),
        None => realm.new_platform_object(interface, data)?,
    };
    Ok((object, id))
}

/// The id and state of an object target whose state is a `T`.
pub(crate) fn object_target_state<T: 'static>(
    realm: &dyn Realm,
    value: &Value,
) -> Option<(u64, Rc<T>)> {
    let target = data_of::<ObjectTarget>(realm, value)?;
    let state = target.state.clone()?.downcast::<T>().ok()?;
    Some((target.id, state))
}

/// The event target `value` is, with its object when it is an object
/// target. `None` when `value` is not an event target.
pub(super) fn target_of(realm: &dyn Realm, value: &Value) -> Option<(EventTarget, Option<Object>)> {
    if let Some(node) = node_of(realm, value) {
        return Some((EventTarget::Node(node), None));
    }
    let Value::Object(object) = value else {
        return None;
    };
    if *object == realm.global() {
        return Some((EventTarget::Window, None));
    }
    let target = data_of::<ObjectTarget>(realm, value)?;
    Some((EventTarget::Object(target.id), Some(object.clone())))
}

/// The event target `this` is. WebIDL "create an operation function": a
/// `null`/`undefined` `this` is the global object; anything that is not
/// an event target is a TypeError ("Illegal invocation").
pub(super) fn this_target(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<(EventTarget, Option<Object>), Throw> {
    let found = if args.this.is_nullish() {
        Some((EventTarget::Window, None))
    } else {
        target_of(realm, args.this)
    };
    found.ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// `EventTarget?` arguments and dictionary members: `null`/`undefined` are
/// `None`, anything else must be an event target.
pub(super) fn nullable_target(
    realm: &mut dyn Realm,
    value: &Value,
    what: &str,
) -> Result<Option<(EventTarget, Option<Object>)>, Throw> {
    if value.is_nullish() {
        return Ok(None);
    }
    match target_of(realm, value) {
        Some(found) => Ok(Some(found)),
        None => {
            let message = format!("{what} is not of type 'EventTarget'.");
            Err(realm.new_error(ErrorKind::TypeError, &message))
        }
    }
}

/// `new EventTarget()` (DOM §2.7), honouring NewTarget so subclasses
/// (`class Emitter extends EventTarget`) work.
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let proto = super::event::prototype_from(realm, args, "EventTarget")?;
    let (object, _) = new_object_target(realm, "EventTarget", proto.as_ref(), None)?;
    Ok(Value::Object(object))
}

/// DOM §2.7 "flatten more" of `AddEventListenerOptions or boolean`.
struct AddOptions {
    capture: bool,
    once: bool,
    passive: Option<bool>,
    signal: Option<SignalRef>,
}

/// DOM §2.7 "flatten": the capture flag of `EventListenerOptions or
/// boolean` (WebIDL union type conversion: objects and `null`/
/// `undefined` are dictionaries, anything else is ToBoolean).
fn flatten(realm: &mut dyn Realm, options: &Value) -> Result<bool, Throw> {
    match options {
        Value::Undefined | Value::Null | Value::Object(_) => {
            Ok(boolean(&dictionary_member(realm, options, "capture")?))
        }
        other => Ok(boolean(other)),
    }
}

/// DOM §2.7 "flatten more": dictionary members in WebIDL order (the
/// inherited `capture` first, then `once`, `passive`, `signal`).
fn flatten_more(realm: &mut dyn Realm, options: &Value) -> Result<AddOptions, Throw> {
    if !matches!(options, Value::Undefined | Value::Null | Value::Object(_)) {
        return Ok(AddOptions {
            capture: boolean(options),
            once: false,
            passive: None,
            signal: None,
        });
    }
    let capture = boolean(&dictionary_member(realm, options, "capture")?);
    let once = boolean(&dictionary_member(realm, options, "once")?);
    let passive = match dictionary_member(realm, options, "passive")? {
        Value::Undefined => None,
        v => Some(boolean(&v)),
    };
    let signal = match dictionary_member(realm, options, "signal")? {
        Value::Undefined => None,
        v => match abort::signal_of(realm, &v) {
            Some(signal) => Some(signal),
            None => {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to read the 'signal' property from 'AddEventListenerOptions': \
                     The provided value is not of type 'AbortSignal'.",
                ));
            }
        },
    };
    Ok(AddOptions {
        capture,
        once,
        passive,
        signal,
    })
}

/// `addEventListener(type, callback, options)` (DOM §2.7 "add an event
/// listener").
fn add_event_listener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (target, object) = this_target(realm, args)?;
    require_args(realm, args, 2, "addEventListener")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let callback = callback_interface(realm, args.arg(1))?;
    let options = flatten_more(realm, args.arg(2))?;
    // Step 2: an aborted signal adds nothing.
    if options.signal.as_ref().is_some_and(SignalRef::aborted) {
        return Ok(Value::Undefined);
    }
    // Step 3.
    let Some(callback) = callback else {
        return Ok(Value::Undefined);
    };
    // Event handler content attributes present before this call come
    // first in the list (HTML §8.1.8.1 "activate an event handler").
    handlers::ensure_handlers(realm, target)?;
    let host = host(realm)?;
    // Every node of the realm is in its document, the one DOM §2.7
    // "default passive value" looks at.
    let listener = with_doc(realm, |doc| {
        host.bindings.listeners.borrow_mut().add_event_listener(
            Some(doc),
            target,
            &type_,
            callback,
            ListenerOptions {
                capture: options.capture,
                passive: options.passive,
                once: options.once,
            },
        )
    })?;
    let Some(listener) = listener else {
        return Ok(Value::Undefined);
    };
    remember_object(&host, target, object.as_ref());
    // Step 6: the signal's abort steps remove the listener.
    if let Some(signal) = options.signal {
        signal.add_algorithm(AbortAlgorithm::RemoveListener { target, listener });
    }
    Ok(Value::Undefined)
}

/// `removeEventListener(type, callback, options)` (DOM §2.7).
fn remove_event_listener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (target, _) = this_target(realm, args)?;
    require_args(realm, args, 2, "removeEventListener")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let callback = callback_interface(realm, args.arg(1))?;
    let capture = flatten(realm, args.arg(2))?;
    let Some(callback) = callback else {
        return Ok(Value::Undefined);
    };
    let host = host(realm)?;
    let removed = host
        .bindings
        .listeners
        .borrow_mut()
        .remove_event_listener(target, &type_, &callback, capture);
    if removed {
        super::forget_if_unused(&host, target);
    }
    Ok(Value::Undefined)
}

/// `dispatchEvent(event)` (DOM §2.7): InvalidStateError when the event is
/// being dispatched or was never initialized; otherwise `isTrusted` is
/// unset and the event dispatched. Returns false if it was canceled.
fn dispatch_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (target, object) = this_target(realm, args)?;
    require_args(realm, args, 1, "dispatchEvent")?;
    let Some(data) = data_of::<EventData>(realm, args.arg(0)) else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'dispatchEvent': parameter 1 is not of type 'Event'.",
        ));
    };
    let wrapper = args.arg(0).as_object().cloned();
    let outcome = dispatch::dispatch(realm, target, object, &data, wrapper, How::Script)?;
    Ok(Value::Bool(outcome.not_canceled))
}

/// DOM §2.7 `EventTarget`.
pub(crate) const EVENT_TARGET: InterfaceDef = InterfaceDef {
    name: "EventTarget",
    parent: None,
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "addEventListener",
            length: 2,
            f: add_event_listener,
        },
        MethodDef {
            name: "removeEventListener",
            length: 2,
            f: remove_event_listener,
        },
        MethodDef {
            name: "dispatchEvent",
            length: 1,
            f: dispatch_event,
        },
    ],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&EVENT_TARGET)
}
