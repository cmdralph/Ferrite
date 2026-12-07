//! `EventTarget`, `Event` and its subclasses (DOM §2, UI Events), the
//! realm's [`ferrite_dom::events::DispatchHost`], event handler IDL and
//! content attributes (HTML §8.1.8), and firing events from the engine.

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Atom, NodeId};
use ferrite_script::{InterfaceDef, Object, Realm, Throw, Value};

use crate::messages::Modifiers;

/// DOM §2.7 `EventTarget`.
pub(crate) const EVENT_TARGET: InterfaceDef = InterfaceDef {
    name: "EventTarget",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `EventTarget`, `Event` and the event interfaces.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&EVENT_TARGET)
}

/// Add the `GlobalEventHandlers`/`WindowEventHandlers` IDL attributes
/// (`onclick`, `onload`, …) to `HTMLElement`, `Document` and `Window`.
pub(crate) fn install_event_handlers(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct EventsState {}

/// HTML §8.1.8.1: an attribute of `element` named `local` (no namespace)
/// was set, changed or removed by script. Every binding that changes
/// attributes calls this afterwards, so `on*` content attributes activate,
/// replace or deactivate the element's event handler in order.
pub(crate) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &Atom,
) -> Result<(), Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-C before merge.
    let _ = (realm, element, local);
    Ok(())
}

/// How an event the engine fires propagates (DOM §2.2 `EventInit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    pub bubbles: bool,
    pub cancelable: bool,
    pub composed: bool,
}

/// `MouseEvent` state (UI Events §5.3 `MouseEventInit`), also used for
/// `PointerEvent` and `WheelEvent`. Coordinates are CSS px.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MouseInit {
    /// Relative to the viewport.
    pub client_x: f64,
    pub client_y: f64,
    /// Relative to the screen (the viewport position when unknown).
    pub screen_x: f64,
    pub screen_y: f64,
    /// UI Events `button`: 0 primary, 1 auxiliary, 2 secondary, …
    pub button: i16,
    /// UI Events `buttons` bit mask of the buttons held.
    pub buttons: u16,
    pub modifiers: Modifiers,
    pub related_target: Option<NodeId>,
    /// `UIEvent.detail`: the click count for click events.
    pub detail: i32,
}

/// `WheelEvent` deltas (UI Events §5.4), in CSS px (`DOM_DELTA_PIXEL`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WheelInit {
    pub delta_x: f64,
    pub delta_y: f64,
}

/// `KeyboardEvent` state (UI Events §5.6 `KeyboardEventInit`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyboardInit {
    pub key: String,
    pub code: String,
    pub location: u32,
    pub repeat: bool,
    pub modifiers: Modifiers,
}

/// The interface and subclass state of an event the engine fires.
#[derive(Clone, Debug)]
pub(crate) enum EventInit {
    /// `Event`.
    Plain,
    MouseEvent(MouseInit),
    PointerEvent(MouseInit),
    WheelEvent(MouseInit, WheelInit),
    KeyboardEvent(KeyboardInit),
    /// `FocusEvent` with its related target.
    FocusEvent(Option<NodeId>),
    /// `ErrorEvent` (HTML §8.1.4.7 "report an exception").
    ErrorEvent {
        message: String,
        filename: String,
        lineno: u32,
        colno: u32,
        error: Value,
    },
    /// `PromiseRejectionEvent` (HTML §8.1.4.7 unhandled rejections).
    PromiseRejectionEvent {
        promise: Object,
        reason: Value,
    },
    /// `PageTransitionEvent` (`pageshow`/`pagehide`).
    PageTransitionEvent {
        persisted: bool,
    },
}

/// DOM §2.10 "fire an event": create a trusted event of `init`'s interface
/// named `type_` with `flags`, dispatch it at `target` (the realm's
/// [`ferrite_dom::events::DispatchHost`], running listeners and event
/// handlers, with activation behaviour for clicks), and return whether it
/// was not canceled. Engine code calls this with no page borrow held.
pub(crate) fn fire(
    realm: &mut dyn Realm,
    target: EventTarget,
    type_: &str,
    flags: Flags,
    init: EventInit,
) -> Result<bool, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-C before merge.
    let _ = (target, type_, flags, init);
    Err(realm.new_error(
        ferrite_script::ErrorKind::TypeError,
        "firing events is not implemented",
    ))
}
