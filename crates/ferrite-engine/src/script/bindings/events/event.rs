//! The `Event` interface (DOM §2.2), the host data of every event object
//! ([`EventData`]), creating events (constructors, DOM §4.5
//! `document.createEvent()`, and the engine's trusted events), and the
//! conversions the event init dictionaries share.

use std::cell::RefCell;
use std::rc::Rc;

use ferrite_dom::events::{Event, EventTarget};
use ferrite_dom::{NodeData, NodeId};
use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, ErrorKind, InterfaceDef, MethodDef, Object, PropertyDef,
    Realm, Throw, Value,
};

use super::super::dom_exception::dom_exception;
use super::super::webidl::{boolean, dictionary_member, dom_string, require_args, this_data};
use super::super::wrap::this_node;
use super::super::{define_members, host, with_doc};
use super::misc::{Message, freeze};
use super::storage_event::Storage;
use super::ui::{
    Keyboard, Modifiers, Mouse, Pointer, Ui, Wheel, legacy_char_code, legacy_key_code,
};
use super::{EventInit, Flags, target_value};
use crate::script::ScriptHost;

/// The most object targets an event remembers (its target and related
/// target, across re-dispatches).
const MAX_REMEMBERED_OBJECTS: usize = 4;

/// The interface-specific state of an event object: which interface it
/// implements and that interface's attributes.
pub(super) enum Fields {
    Plain,
    Custom {
        detail: Value,
    },
    Ui(Ui),
    Focus(Ui, Option<EventTarget>),
    Mouse(Ui, Mouse),
    Pointer(Ui, Mouse, Pointer),
    Wheel(Ui, Mouse, Wheel),
    Keyboard(Ui, Keyboard),
    Input {
        ui: Ui,
        data: Option<String>,
        input_type: String,
        is_composing: bool,
    },
    Composition(Ui, String),
    Error {
        message: String,
        filename: String,
        lineno: u32,
        colno: u32,
        error: Value,
    },
    PromiseRejection {
        promise: Option<Object>,
        reason: Value,
    },
    PageTransition {
        persisted: bool,
    },
    BeforeUnload {
        return_value: String,
    },
    HashChange {
        old_url: String,
        new_url: String,
    },
    PopState {
        state: Value,
        has_ua_visual_transition: bool,
    },
    Progress {
        length_computable: bool,
        loaded: f64,
        total: f64,
    },
    Message(Message),
    Storage(Storage),
    /// CSSOM View `MediaQueryListEvent`.
    MediaQuery {
        media: String,
        matches: bool,
    },
}

impl Fields {
    /// The interface an event with these fields implements.
    pub(super) fn interface(&self) -> &'static str {
        match self {
            Fields::Plain => "Event",
            Fields::Custom { .. } => "CustomEvent",
            Fields::Ui(_) => "UIEvent",
            Fields::Focus(..) => "FocusEvent",
            Fields::Mouse(..) => "MouseEvent",
            Fields::Pointer(..) => "PointerEvent",
            Fields::Wheel(..) => "WheelEvent",
            Fields::Keyboard(..) => "KeyboardEvent",
            Fields::Input { .. } => "InputEvent",
            Fields::Composition(..) => "CompositionEvent",
            Fields::Error { .. } => "ErrorEvent",
            Fields::PromiseRejection { .. } => "PromiseRejectionEvent",
            Fields::PageTransition { .. } => "PageTransitionEvent",
            Fields::BeforeUnload { .. } => "BeforeUnloadEvent",
            Fields::HashChange { .. } => "HashChangeEvent",
            Fields::PopState { .. } => "PopStateEvent",
            Fields::Progress { .. } => "ProgressEvent",
            Fields::Message(_) => "MessageEvent",
            Fields::Storage(_) => "StorageEvent",
            Fields::MediaQuery { .. } => "MediaQueryListEvent",
        }
    }

    pub(super) fn ui(&self) -> Option<&Ui> {
        match self {
            Fields::Ui(ui)
            | Fields::Focus(ui, _)
            | Fields::Mouse(ui, _)
            | Fields::Pointer(ui, ..)
            | Fields::Wheel(ui, ..)
            | Fields::Keyboard(ui, _)
            | Fields::Input { ui, .. }
            | Fields::Composition(ui, _) => Some(ui),
            _ => None,
        }
    }

    pub(super) fn ui_mut(&mut self) -> Option<&mut Ui> {
        match self {
            Fields::Ui(ui)
            | Fields::Focus(ui, _)
            | Fields::Mouse(ui, _)
            | Fields::Pointer(ui, ..)
            | Fields::Wheel(ui, ..)
            | Fields::Keyboard(ui, _)
            | Fields::Input { ui, .. }
            | Fields::Composition(ui, _) => Some(ui),
            _ => None,
        }
    }

    pub(super) fn mouse(&self) -> Option<&Mouse> {
        match self {
            Fields::Mouse(_, m) | Fields::Pointer(_, m, _) | Fields::Wheel(_, m, _) => Some(m),
            _ => None,
        }
    }

    pub(super) fn mouse_mut(&mut self) -> Option<&mut Mouse> {
        match self {
            Fields::Mouse(_, m) | Fields::Pointer(_, m, _) | Fields::Wheel(_, m, _) => Some(m),
            _ => None,
        }
    }

    /// The event is a `MouseEvent` (DOM §2.9 "dispatch": click events that
    /// are `MouseEvent`s are activation events).
    pub(super) fn is_mouse(&self) -> bool {
        self.mouse().is_some()
    }

    /// The related target (`MouseEvent`/`FocusEvent.relatedTarget`).
    pub(super) fn related(&self) -> Option<EventTarget> {
        match self {
            Fields::Focus(_, related) => *related,
            _ => self.mouse().and_then(|m| m.related),
        }
    }
}

/// The host data of an event object.
pub(super) struct EventData {
    /// The DOM state. While the dispatch algorithm runs it owns the state
    /// and moves it back here only for the duration of each listener call
    /// (see [`super::dispatch`]).
    pub(super) core: RefCell<Event>,
    pub(super) fields: RefCell<Fields>,
    /// The JavaScript objects of the object targets this event refers to
    /// (its target and related target), by id.
    objects: RefCell<Vec<(u64, Object)>>,
}

impl EventData {
    pub(super) fn new(core: Event, fields: Fields) -> Self {
        Self {
            core: RefCell::new(core),
            fields: RefCell::new(fields),
            objects: RefCell::new(Vec::new()),
        }
    }

    /// Remember the object of object target `id`.
    pub(super) fn remember(&self, id: u64, object: Object) {
        let mut objects = self.objects.borrow_mut();
        objects.retain(|(i, _)| *i != id);
        if objects.len() >= MAX_REMEMBERED_OBJECTS {
            objects.remove(0);
        }
        objects.push((id, object));
    }

    pub(super) fn object(&self, id: u64) -> Option<Object> {
        self.objects
            .borrow()
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, o)| o.clone())
    }
}

/// The current time as a `DOMHighResTimeStamp` relative to the realm's
/// time origin (DOM §2.2 "inner event creation steps": the event's
/// `timeStamp`), on the document's clock as `performance.now()`.
pub(super) fn now(host: &ScriptHost) -> f64 {
    let now = super::super::window::now(host);
    host.bindings.event_loop.borrow().now_ms(now)
}

/// The prototype for a constructor's new object: `NewTarget.prototype`
/// when it is an object (subclasses), else `interface`'s prototype
/// (WebIDL "internally create a new object implementing the interface",
/// GetPrototypeFromConstructor).
pub(super) fn prototype_from(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
) -> Result<Option<Object>, Throw> {
    if let Some(new_target) = args.new_target
        && let Value::Object(proto) = realm.get(new_target, "prototype")?
    {
        return Ok(Some(proto));
    }
    Ok(realm.interface_prototype(interface))
}

/// The wrapper object of `data`: a platform object implementing its
/// interface (or with `proto`), with the `[LegacyUnforgeable] isTrusted`
/// attribute as an own property (WebIDL: unforgeable attributes live on
/// the instance, non-configurable, so a page cannot fake trust through
/// the prototype).
pub(super) fn wrap(
    realm: &mut dyn Realm,
    proto: Option<Object>,
    data: Rc<EventData>,
) -> Result<Object, Throw> {
    let interface = data.fields.borrow().interface();
    let object = match proto {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object(interface, data)?,
    };
    realm.define_property(
        &object,
        "isTrusted",
        PropertyDef::Accessor {
            get: Some(get_is_trusted),
            set: None,
            enumerable: true,
            configurable: false,
        },
    )?;
    Ok(object)
}

/// The constructor steps every event interface shares (DOM §2.5 "inner
/// event creation steps"): an initialized, untrusted event named `type_`
/// with `init`'s flags and `fields`, wrapped with NewTarget's prototype.
pub(super) fn construct_event(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
    type_: String,
    init: Flags,
    fields: Fields,
) -> Result<Value, Throw> {
    let host = host(realm)?;
    let mut core = Event::new(
        type_,
        ferrite_dom::events::EventInit {
            bubbles: init.bubbles,
            cancelable: init.cancelable,
            composed: init.composed,
        },
        now(&host),
    );
    core.is_mouse_event = fields.is_mouse();
    core.set_related_target(fields.related());
    let proto = prototype_from(realm, args, interface)?;
    let data = Rc::new(EventData::new(core, fields));
    Ok(Value::Object(wrap(realm, proto, data)?))
}

/// The `type` argument every event constructor starts with.
pub(super) fn type_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
) -> Result<String, Throw> {
    require_args(realm, args, 1, interface)?;
    dom_string(realm, args.arg(0))
}

/// The `EventInit` members (DOM §2.2) of dictionary `dict`, in WebIDL
/// order: `bubbles`, `cancelable`, `composed`. Dictionaries that inherit
/// from `EventInit` read these first.
pub(super) fn event_init(realm: &mut dyn Realm, dict: &Value) -> Result<Flags, Throw> {
    let bubbles = boolean(&dictionary_member(realm, dict, "bubbles")?);
    let cancelable = boolean(&dictionary_member(realm, dict, "cancelable")?);
    let composed = boolean(&dictionary_member(realm, dict, "composed")?);
    Ok(Flags {
        bubbles,
        cancelable,
        composed,
    })
}

/// The event data `this` carries ("Illegal invocation" otherwise).
pub(super) fn this_event(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Rc<EventData>, Throw> {
    this_data::<EventData>(realm, args)
}

/// Read a subclass attribute: `f` returns `None` when `this` is an event
/// of another interface ("Illegal invocation").
pub(super) fn with_fields<R>(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: impl FnOnce(&Fields) -> Option<R>,
) -> Result<R, Throw> {
    let data = this_event(realm, args)?;
    let result = f(&data.fields.borrow());
    result.ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

fn with_core<R>(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: impl FnOnce(&mut Event) -> R,
) -> Result<R, Throw> {
    let data = this_event(realm, args)?;
    let result = f(&mut data.core.borrow_mut());
    Ok(result)
}

/// The DOM §2.2 "initialize" steps of the legacy `init*Event()` methods:
/// false (nothing to do) while the event is being dispatched.
pub(super) fn initialize(data: &EventData, type_: String, bubbles: bool, cancelable: bool) -> bool {
    let mut core = data.core.borrow_mut();
    if core.is_dispatching() {
        return false;
    }
    core.init_event(type_, bubbles, cancelable);
    true
}

fn get_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::from(e.type_()))
}

fn get_target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    let target = data.core.borrow().target();
    match target {
        Some(t) => target_value(realm, Some(&data), t),
        None => Ok(Value::Null),
    }
}

fn get_current_target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    let target = data.core.borrow().current_target();
    match target {
        Some(t) => target_value(realm, Some(&data), t),
        None => Ok(Value::Null),
    }
}

/// `composedPath()` (DOM §2.2): the invocation targets of the path while
/// the event is dispatched, else an empty array.
fn composed_path(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    let path = data.core.borrow().composed_path();
    let mut items = Vec::with_capacity(path.len());
    for target in path {
        let value = target_value(realm, Some(&data), target)?;
        if !value.is_nullish() {
            items.push(value);
        }
    }
    Ok(Value::Object(realm.new_array(items)))
}

fn get_event_phase(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::from(u32::from(e.event_phase())))
}

fn stop_propagation(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| e.stop_propagation())?;
    Ok(Value::Undefined)
}

fn get_cancel_bubble(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.cancel_bubble()))
}

fn set_cancel_bubble(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    require_args(realm, args, 1, "cancelBubble")?;
    let value = boolean(args.arg(0));
    data.core.borrow_mut().set_cancel_bubble(value);
    Ok(Value::Undefined)
}

fn stop_immediate_propagation(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| e.stop_immediate_propagation())?;
    Ok(Value::Undefined)
}

fn get_bubbles(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.bubbles()))
}

fn get_cancelable(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.cancelable()))
}

fn get_return_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.return_value()))
}

fn set_return_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    require_args(realm, args, 1, "returnValue")?;
    let value = boolean(args.arg(0));
    data.core.borrow_mut().set_return_value(value);
    Ok(Value::Undefined)
}

fn prevent_default(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| e.prevent_default())?;
    Ok(Value::Undefined)
}

fn get_default_prevented(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.default_prevented()))
}

fn get_composed(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.composed()))
}

fn get_is_trusted(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Bool(e.is_trusted()))
}

fn get_time_stamp(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_core(realm, args, |e| Value::Number(e.time_stamp()))
}

/// `initEvent(type, bubbles = false, cancelable = false)` (DOM §2.2).
fn init_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    require_args(realm, args, 1, "initEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    initialize(&data, type_, bubbles, cancelable);
    Ok(Value::Undefined)
}

/// `new Event(type, eventInitDict)` (DOM §2.2).
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "Event")?;
    let init = event_init(realm, args.arg(1))?;
    construct_event(realm, args, "Event", type_, init, Fields::Plain)
}

/// DOM §2.2 `Event`.
const EVENT: InterfaceDef = InterfaceDef {
    name: "Event",
    parent: None,
    constructor: Some(construct),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "composedPath",
            length: 0,
            f: composed_path,
        },
        MethodDef {
            name: "stopPropagation",
            length: 0,
            f: stop_propagation,
        },
        MethodDef {
            name: "stopImmediatePropagation",
            length: 0,
            f: stop_immediate_propagation,
        },
        MethodDef {
            name: "preventDefault",
            length: 0,
            f: prevent_default,
        },
        MethodDef {
            name: "initEvent",
            length: 1,
            f: init_event,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "type",
            get: get_type,
            set: None,
        },
        AttributeDef {
            name: "target",
            get: get_target,
            set: None,
        },
        AttributeDef {
            name: "srcElement",
            get: get_target,
            set: None,
        },
        AttributeDef {
            name: "currentTarget",
            get: get_current_target,
            set: None,
        },
        AttributeDef {
            name: "eventPhase",
            get: get_event_phase,
            set: None,
        },
        AttributeDef {
            name: "cancelBubble",
            get: get_cancel_bubble,
            set: Some(set_cancel_bubble),
        },
        AttributeDef {
            name: "bubbles",
            get: get_bubbles,
            set: None,
        },
        AttributeDef {
            name: "cancelable",
            get: get_cancelable,
            set: None,
        },
        AttributeDef {
            name: "returnValue",
            get: get_return_value,
            set: Some(set_return_value),
        },
        AttributeDef {
            name: "defaultPrevented",
            get: get_default_prevented,
            set: None,
        },
        AttributeDef {
            name: "composed",
            get: get_composed,
            set: None,
        },
        AttributeDef {
            name: "timeStamp",
            get: get_time_stamp,
            set: None,
        },
    ],
    constants: &[
        ConstantDef {
            name: "NONE",
            value: 0.0,
        },
        ConstantDef {
            name: "CAPTURING_PHASE",
            value: 1.0,
        },
        ConstantDef {
            name: "AT_TARGET",
            value: 2.0,
        },
        ConstantDef {
            name: "BUBBLING_PHASE",
            value: 3.0,
        },
    ],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&EVENT)
}

// ----- document.createEvent() -----

/// DOM §4.5 `createEvent()`'s table of legacy interface names (ASCII
/// lowercase) and the interfaces they create; `None` for interfaces
/// Ferrite does not implement (NotSupportedError).
fn create_event_interface(name: &str) -> Option<Option<&'static str>> {
    let interface = match name {
        "beforeunloadevent" => Some("BeforeUnloadEvent"),
        "compositionevent" => Some("CompositionEvent"),
        "customevent" => Some("CustomEvent"),
        "event" | "events" | "htmlevents" | "svgevents" => Some("Event"),
        "focusevent" => Some("FocusEvent"),
        "hashchangeevent" => Some("HashChangeEvent"),
        "keyboardevent" => Some("KeyboardEvent"),
        "messageevent" => Some("MessageEvent"),
        "mouseevent" | "mouseevents" => Some("MouseEvent"),
        "storageevent" => Some("StorageEvent"),
        "uievent" | "uievents" => Some("UIEvent"),
        // DeviceMotionEvent, DeviceOrientationEvent, DragEvent, TextEvent
        // and TouchEvent are not implemented.
        "devicemotionevent"
        | "deviceorientationevent"
        | "dragevent"
        | "textevent"
        | "touchevent" => None,
        _ => return None,
    };
    Some(interface)
}

/// The default fields of a new event of `interface` (attributes at their
/// initial values, before any `init*Event()` call).
fn default_fields(realm: &mut dyn Realm, interface: &str) -> Result<Fields, Throw> {
    Ok(match interface {
        "BeforeUnloadEvent" => Fields::BeforeUnload {
            return_value: String::new(),
        },
        "CompositionEvent" => Fields::Composition(Ui::default(), String::new()),
        "CustomEvent" => Fields::Custom {
            detail: Value::Null,
        },
        "FocusEvent" => Fields::Focus(Ui::default(), None),
        "HashChangeEvent" => Fields::HashChange {
            old_url: String::new(),
            new_url: String::new(),
        },
        "KeyboardEvent" => Fields::Keyboard(Ui::default(), Keyboard::default()),
        "MessageEvent" => Fields::Message(Message::empty(realm)?),
        "MouseEvent" => Fields::Mouse(Ui::default(), Mouse::default()),
        "StorageEvent" => Fields::Storage(Storage::empty()),
        "UIEvent" => Fields::Ui(Ui::default()),
        _ => Fields::Plain,
    })
}

/// `document.createEvent(interface)` (DOM §4.5).
fn create_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_node(realm, args)?;
    let is_document = with_doc(realm, |doc| {
        matches!(doc.get(node).map(|n| &n.data), Some(NodeData::Document))
    })?;
    if !is_document {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "createEvent")?;
    let name = dom_string(realm, args.arg(0))?.to_ascii_lowercase();
    let Some(Some(interface)) = create_event_interface(&name) else {
        let message = format!("The provided event type ('{name}') is invalid.");
        return Err(dom_exception(realm, "NotSupportedError", &message));
    };
    let fields = default_fields(realm, interface)?;
    let host = host(realm)?;
    let mut core = Event::new_uninitialized(now(&host));
    core.is_mouse_event = fields.is_mouse();
    let data = Rc::new(EventData::new(core, fields));
    Ok(Value::Object(wrap(realm, None, data)?))
}

/// Add `createEvent` to `Document`.
pub(super) fn install_create_event(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(
        realm,
        "Document",
        &[MethodDef {
            name: "createEvent",
            length: 1,
            f: create_event,
        }],
        &[],
    )
}

// ----- trusted events -----

/// The event data of a trusted event the engine fires (DOM §2.10 "fire an
/// event" steps 1–3).
pub(super) fn trusted_event(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    type_: &str,
    flags: Flags,
    init: EventInit,
) -> Result<Rc<EventData>, Throw> {
    let scroll = host.bindings.events.root_scroll.get();
    let window_ui = Ui {
        view: true,
        ..Ui::default()
    };
    let fields = match init {
        EventInit::Plain => Fields::Plain,
        EventInit::MouseEvent(m) => Fields::Mouse(mouse_ui(&m), Mouse::trusted(&m, scroll)),
        EventInit::PointerEvent(m) => Fields::Pointer(
            mouse_ui(&m),
            Mouse::trusted(&m, scroll),
            Pointer::mouse(m.buttons),
        ),
        EventInit::WheelEvent(m, w) => Fields::Wheel(
            mouse_ui(&m),
            Mouse::trusted(&m, scroll),
            Wheel {
                delta_x: w.delta_x,
                delta_y: w.delta_y,
                delta_z: 0.0,
                delta_mode: 0,
            },
        ),
        EventInit::KeyboardEvent(k) => {
            let key_code = legacy_key_code(type_, &k.key, &k.code);
            let char_code = legacy_char_code(type_, &k.key);
            Fields::Keyboard(
                window_ui,
                Keyboard {
                    key: k.key,
                    code: k.code,
                    location: k.location,
                    repeat: k.repeat,
                    is_composing: false,
                    modifiers: Modifiers::from_keys(&k.modifiers),
                    char_code,
                    key_code,
                },
            )
        }
        EventInit::FocusEvent(related) => Fields::Focus(window_ui, related.map(EventTarget::Node)),
        EventInit::ErrorEvent {
            message,
            filename,
            lineno,
            colno,
            error,
        } => Fields::Error {
            message,
            filename,
            lineno,
            colno,
            error,
        },
        EventInit::PromiseRejectionEvent { promise, reason } => Fields::PromiseRejection {
            promise: Some(promise),
            reason,
        },
        EventInit::PageTransitionEvent { persisted } => Fields::PageTransition { persisted },
        EventInit::BeforeUnloadEvent => Fields::BeforeUnload {
            return_value: String::new(),
        },
        EventInit::HashChangeEvent { old_url, new_url } => Fields::HashChange { old_url, new_url },
        EventInit::PopStateEvent {
            state,
            has_ua_visual_transition,
        } => Fields::PopState {
            state,
            has_ua_visual_transition,
        },
        EventInit::ProgressEvent {
            length_computable,
            loaded,
            total,
        } => Fields::Progress {
            length_computable,
            loaded,
            total,
        },
        EventInit::MessageEvent {
            data,
            origin,
            last_event_id,
            source_window,
        } => {
            let mut message = Message::empty(realm)?;
            message.data = data;
            message.origin = origin;
            message.last_event_id = last_event_id;
            message.source_window = source_window;
            Fields::Message(message)
        }
        EventInit::StorageEvent {
            key,
            old_value,
            new_value,
            url,
            storage_area,
        } => Fields::Storage(Storage {
            key,
            old_value,
            new_value,
            url,
            storage_area: Some(storage_area),
        }),
        EventInit::CustomEvent { detail } => Fields::Custom { detail },
        EventInit::MediaQueryListEvent { media, matches } => Fields::MediaQuery { media, matches },
        EventInit::InputEvent {
            data,
            input_type,
            is_composing,
        } => Fields::Input {
            ui: window_ui,
            data,
            input_type,
            is_composing,
        },
        EventInit::CompositionEvent { data } => Fields::Composition(window_ui, data),
    };
    let mut core = Event::new_trusted(
        type_,
        ferrite_dom::events::EventInit {
            bubbles: flags.bubbles,
            cancelable: flags.cancelable,
            composed: flags.composed,
        },
        now(host),
    );
    core.is_mouse_event = fields.is_mouse();
    core.set_related_target(fields.related());
    Ok(Rc::new(EventData::new(core, fields)))
}

/// The `UIEvent` state of a trusted mouse event: the Window as its view,
/// the click count as its detail.
fn mouse_ui(m: &super::MouseInit) -> Ui {
    Ui {
        view: true,
        detail: m.detail,
        which: 0,
    }
}

/// A frozen empty array (an empty WebIDL `FrozenArray<T>` value).
pub(super) fn frozen_empty_array(realm: &mut dyn Realm) -> Result<Object, Throw> {
    let array = realm.new_array(Vec::new());
    freeze(realm, &array)?;
    Ok(array)
}

/// The node a node event target stands for.
pub(super) fn target_node(target: Option<EventTarget>) -> Option<NodeId> {
    match target {
        Some(EventTarget::Node(node)) => Some(node),
        _ => None,
    }
}
