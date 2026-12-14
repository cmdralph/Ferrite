//! `EventTarget`, `Event` and its subclasses (DOM §2, UI Events), the
//! realm's [`ferrite_dom::events::DispatchHost`], event handler IDL and
//! content attributes (HTML §8.1.8), and firing events from the engine.
//!
//! Layout:
//! - [`target`]: the `EventTarget` interface (DOM §2.7), mapping JavaScript
//!   values to [`EventTarget`]s and back, and event targets that are
//!   neither nodes nor the Window ([`ObjectTarget`]).
//! - [`event`]: the `Event` interface (DOM §2.2), the host data of every
//!   event object ([`event::EventData`]) and `document.createEvent()`.
//! - [`ui`]: `UIEvent` and its subclasses (UI Events, Pointer Events,
//!   CSSOM View's `MouseEvent` extensions).
//! - [`misc`]: `CustomEvent` and the HTML/XHR event interfaces.
//! - [`abort`]: `AbortController` and `AbortSignal` (DOM §3).
//! - [`dispatch`]: the realm's dispatch host — listener invocation,
//!   `window.event`, activation behaviour.
//! - [`handlers`]: event handlers (HTML §8.1.8).
//!
//! Listener lists live in the realm's [`super::State::listeners`] registry
//! keyed by target. A target that is neither a node nor the Window keeps
//! its JavaScript object in [`EventsState`] only while it has listeners or
//! event handlers (the object is the listeners' `this`), so an
//! `EventTarget` nobody listens to is never retained.
//!
//! Approximations:
//! - `MouseEvent.pageX`/`pageY` add the root scroll position the engine
//!   reports with [`set_root_scroll`]; `offsetX`/`offsetY` use the
//!   target's first box in the last layout (no layout is forced).
//! - Event handler content attributes have no source line (the parser
//!   does not record attribute positions): errors in them report lines
//!   relative to the attribute value, attributed to the document URL.
//! - A hyperlink's activation behaviour does not navigate by itself: it
//!   records the hyperlink ([`take_link_activation`]) for the engine,
//!   which follows it; `ismap` coordinates are not appended.

pub(crate) mod abort;
mod dispatch;
mod event;
pub(crate) mod handlers;
mod misc;
mod storage_event;
pub(crate) mod target;
mod ui;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ferrite_dom::events::{DispatchOptions, EventTarget};
use ferrite_dom::{Atom, NodeId};
use ferrite_script::{Object, Realm, Throw, Value};
use url::Url;

use super::{host, webidl, with_doc};
use crate::messages::Modifiers;
use crate::script::ScriptHost;

/// Define `EventTarget`, `Event` and the event interfaces,
/// `AbortController` and `AbortSignal`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    target::install(realm)?;
    event::install(realm)?;
    ui::install(realm)?;
    misc::install(realm)?;
    storage_event::install(realm)?;
    abort::install(realm)?;
    capture_originals(realm)
}

/// Add the `GlobalEventHandlers`/`WindowEventHandlers` IDL attributes
/// (`onclick`, `onload`, …) to `HTMLElement`, `SVGElement`,
/// `MathMLElement`, `Document` and `Window` (and `HTMLBodyElement`/
/// `HTMLFrameSetElement` where those interfaces exist), `window.event`,
/// and `document.createEvent()`.
pub(crate) fn install_event_handlers(realm: &mut dyn Realm) -> Result<(), Throw> {
    handlers::install(realm)?;
    dispatch::install_window_event(realm)?;
    event::install_create_event(realm)
}

/// Built-ins captured before any page script runs, so that page scripts
/// replacing them cannot change what the bindings do.
struct Originals {
    /// `%Function%`, used to check that an event handler content
    /// attribute is a valid function body on its own.
    function: Object,
    /// `%Object.freeze%` (WebIDL `FrozenArray` values).
    freeze: Object,
    /// `%Object.defineProperty%`, for the event handler IDL attributes
    /// (accessors that carry their handler's name).
    define_property: Object,
    /// The callback stored in the listener registry for an event handler
    /// whose value is not an object (an uncompiled content attribute, or
    /// null after a compile error).
    placeholder: Object,
}

fn capture_originals(realm: &mut dyn Realm) -> Result<(), Throw> {
    let global = realm.global();
    let function = realm.get(&global, "Function")?;
    let object = realm.get(&global, "Object")?;
    let (freeze, define_property) = match &object {
        Value::Object(o) => (realm.get(o, "freeze")?, realm.get(o, "defineProperty")?),
        _ => (Value::Undefined, Value::Undefined),
    };
    let (Value::Object(function), Value::Object(freeze), Value::Object(define_property)) =
        (function, freeze, define_property)
    else {
        return Err(realm.new_error(
            ferrite_script::ErrorKind::TypeError,
            "The realm has no Function, Object.freeze or Object.defineProperty.",
        ));
    };
    let placeholder = realm.new_object();
    let host = host(realm)?;
    *host.bindings.events.originals.borrow_mut() = Some(Originals {
        function,
        freeze,
        define_property,
        placeholder,
    });
    Ok(())
}

/// A hyperlink whose activation behaviour ran (HTML §4.6.4 "follow the
/// hyperlink"): the engine follows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkActivation {
    /// The `a` or `area` element.
    pub link: NodeId,
    /// Its `href`, parsed against the document base URL when it was
    /// activated.
    pub url: Url,
    /// `MouseEvent.button` of the activating event (0 for other events).
    pub button: i16,
    /// The activating event's modifier keys.
    pub modifiers: Modifiers,
    /// The activating event was trusted (HTML "user navigation
    /// involvement" is "activation").
    pub user_activated: bool,
    /// The user's doing: [`Self::user_activated`], or a script's
    /// `click()` while the document has transient activation.
    pub gesture: bool,
    /// Following it starts a navigation to another document, which
    /// replaces a navigation a script requested (a fragment of this
    /// document or a `javascript:` URL does not).
    pub navigates: bool,
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct EventsState {
    /// The last id handed to an [`ObjectTarget`].
    last_object_id: Cell<u64>,
    /// The JavaScript objects of object targets that have listeners or
    /// event handlers, by id (the listeners' `this`).
    objects: RefCell<HashMap<u64, Object>>,
    /// Elements whose event handler content attributes have been turned
    /// into event handlers (see [`handlers`]).
    processed: RefCell<HashSet<NodeId>>,
    /// Event handlers whose value is an internal raw uncompiled handler
    /// (HTML §8.1.8.1): (target, event type) → the attribute's value.
    raw: RefCell<HashMap<(EventTarget, String), handlers::RawHandler>>,
    /// The Window's "current event" (DOM §2.3, `window.event`).
    current_event: RefCell<Option<Object>>,
    originals: RefCell<Option<Originals>>,
    /// The root scroll position in CSS px (`MouseEvent.pageX`).
    root_scroll: Cell<(f64, f64)>,
    /// The last hyperlink activated and not yet followed that starts a
    /// navigation to another document, and the last one that does not (a
    /// fragment of this document, `javascript:`): the latter cancels
    /// nothing and is not cancelled, so a listener's `link.click()` is not
    /// lost to the no-op link it runs in.
    activation: RefCell<Option<LinkActivation>>,
    local_activation: RefCell<Option<LinkActivation>>,
    /// When the last trusted event that triggers activation was dispatched
    /// to the document ([`has_transient_activation`]).
    last_activation_trigger: Cell<Option<Instant>>,
    /// HTML §7.4.6.1 the document's "unload counter": raised while its
    /// `beforeunload`, `pagehide` and `unload` listeners run (see
    /// [`with_unload_counter`]).
    unload_counter: Cell<u32>,
}

impl EventsState {
    /// A fresh object target id.
    fn next_object_id(&self) -> u64 {
        let id = self.last_object_id.get().saturating_add(1);
        self.last_object_id.set(id);
        id
    }
}

/// Tell the bindings where the root scroller is (CSS px, page
/// coordinates of the viewport's top-left). The engine calls this when
/// the root scroll position changes.
pub(crate) fn set_root_scroll(host: &ScriptHost, x: f64, y: f64) {
    let clean = |v: f64| if v.is_finite() { v } else { 0.0 };
    host.bindings.events.root_scroll.set((clean(x), clean(y)));
}

/// Record `activation`, as the engine follows it: a later one replaces an
/// earlier one of its kind (as a later navigation cancels an earlier one),
/// but one that does not navigate to another document does not replace
/// one that does.
pub(super) fn record_link_activation(host: &ScriptHost, activation: LinkActivation) {
    let slot = if activation.navigates {
        &host.bindings.events.activation
    } else {
        &host.bindings.events.local_activation
    };
    *slot.borrow_mut() = Some(activation);
}

/// The hyperlink activated by the last dispatched event that starts a
/// navigation to another document, or else the one that does not, if the
/// engine has not followed it yet.
pub(crate) fn take_link_activation(host: &ScriptHost) -> Option<LinkActivation> {
    let events = &host.bindings.events;
    let navigating = events.activation.borrow_mut().take();
    navigating.or_else(|| events.local_activation.borrow_mut().take())
}

/// The hyperlink activation that does not start a navigation to another
/// document (it neither cancels nor is cancelled by a navigation a script
/// requested): the engine follows it first.
pub(crate) fn take_local_link_activation(host: &ScriptHost) -> Option<LinkActivation> {
    host.bindings.events.local_activation.borrow_mut().take()
}

/// Forget the hyperlink activation not followed yet, if following it
/// would start a navigation to another document: a navigation a script
/// requests later replaces it.
pub(crate) fn cancel_navigating_link_activation(host: &ScriptHost) {
    host.bindings.events.activation.borrow_mut().take();
}

/// Whether a hyperlink activation waits for the engine.
pub(crate) fn has_link_activation(host: &ScriptHost) -> bool {
    let events = &host.bindings.events;
    events.activation.borrow().is_some() || events.local_activation.borrow().is_some()
}

/// HTML §6.4.2 "transient activation duration": how long after a trusted
/// activation-triggering event the document has transient activation.
const TRANSIENT_ACTIVATION_DURATION: Duration = Duration::from_secs(5);

/// HTML §6.4.2 "activation triggering input event": a `keydown` other than
/// Escape, `mousedown`, `pointerdown` of a mouse (the engine's only
/// pointer), and `click`. `pointerup` counts only for other pointers: the
/// release of the mouse's Back button must not give the page a gesture
/// against the traversal its press started. Only the events the engine
/// fires are trusted.
fn is_activation_trigger(type_: &str, init: &EventInit) -> bool {
    match init {
        EventInit::KeyboardEvent(key) => type_ == "keydown" && key.key != "Escape",
        EventInit::PointerEvent(_) => matches!(type_, "pointerdown" | "click"),
        EventInit::MouseEvent(_) => type_ == "mousedown",
        _ => false,
    }
}

/// Whether the document has transient activation (HTML §6.4.2 "has
/// transient activation"): a trusted activation-triggering event was
/// dispatched to it within the last [`TRANSIENT_ACTIVATION_DURATION`] of
/// its clock, and no browser-initiated navigation started since
/// ([`clear_transient_activation`]). This is what lets a navigation or a
/// hyperlink activation a script starts count as the user's, also from a
/// synthetic `click()` or after an `await`.
pub(crate) fn has_transient_activation(host: &ScriptHost) -> bool {
    host.bindings
        .events
        .last_activation_trigger
        .get()
        .is_some_and(|at| {
            super::window::now(host).saturating_duration_since(at) < TRANSIENT_ACTIVATION_DURATION
        })
}

/// Forget the document's transient activation: the user started a
/// navigation from the browser's own UI, and what they did on the page
/// before is not a gesture a script may use against that navigation.
pub(crate) fn clear_transient_activation(host: &ScriptHost) {
    host.bindings.events.last_activation_trigger.set(None);
}

/// Whether the listener running now handles a trusted event the user's
/// input caused (a click, a key press, a touch or a submission): what
/// `Location`'s "not completely loaded, so replace unless the user acted"
/// rule asks (an approximation of HTML "history-action activation").
/// Whether a script's navigation counts as the user's against one the
/// browser started is [`has_transient_activation`]'s question instead.
/// Trusted events the user agent fires on its own (`load`, `popstate`, ...)
/// do not count.
pub(crate) fn handling_user_input_event(realm: &dyn Realm, host: &ScriptHost) -> bool {
    const INPUT: &[&str] = &[
        "click",
        "auxclick",
        "dblclick",
        "mousedown",
        "mouseup",
        "pointerdown",
        "pointerup",
        "keydown",
        "keyup",
        "touchend",
        "submit",
    ];
    let current = host.bindings.events.current_event.borrow().clone();
    current
        .and_then(|event| webidl::data_of::<event::EventData>(realm, &Value::Object(event)))
        .is_some_and(|data| {
            data.core
                .try_borrow()
                .is_ok_and(|core| core.is_trusted() && INPUT.contains(&core.type_()))
        })
}

/// Run `f` (firing `beforeunload`, or `pagehide` and `unload`) with the
/// document's unload counter raised: HTML §7.4.2.3 "checking if unloading
/// is canceled" and §7.4.6.3 "unload a document" increase it around those
/// events, and §7.4.2.2 "navigate" ignores navigations started while it is
/// above 0, so a listener activating a hyperlink cannot replace the
/// navigation that is unloading the document.
pub(crate) fn with_unload_counter<R>(host: &ScriptHost, f: impl FnOnce() -> R) -> R {
    let counter = &host.bindings.events.unload_counter;
    counter.set(counter.get().saturating_add(1));
    let result = f();
    counter.set(counter.get().saturating_sub(1));
    result
}

/// Whether the document's unload counter is raised: its `beforeunload`,
/// `pagehide` or `unload` listeners are running, and navigations they
/// start are ignored (HTML §7.4.2.2 "navigate").
pub(crate) fn unloading(host: &ScriptHost) -> bool {
    host.bindings.events.unload_counter.get() > 0
}

/// Whether `node`'s node document is the realm's document, its Window's
/// active (and fully active) document, rather than a document script
/// created (`createHTMLDocument()`, `new Document()`) or a template's
/// contents (HTML §4.12.3: their node document is the inert "template
/// contents owner document"; Ferrite gives template contents their
/// template's node document, so they are recognized by their tree root).
/// O(depth).
fn in_active_document(doc: &ferrite_dom::Document, node: NodeId) -> bool {
    if doc.node_document(node) != doc.root() {
        return false;
    }
    let Some(top) = doc.ancestors(node).last() else {
        return false;
    };
    !doc.fragment_host(top)
        .is_some_and(|template| doc.template_contents(template) == Some(top))
}

/// HTML §8.1.8.1: an attribute of `element` named `local` (no namespace)
/// was set, changed or removed by script. Every binding that changes
/// attributes calls this afterwards, so `on*` content attributes activate,
/// replace or deactivate the element's event handler in order.
pub(crate) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &Atom,
) -> Result<(), Throw> {
    handlers::attribute_changed(realm, element, local)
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
#[expect(
    dead_code,
    reason = "history, XHR, messaging and text input fire the remaining kinds from \
              Milestone 4 pass 3 on; this expectation then fails and goes"
)]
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
    /// `BeforeUnloadEvent` (HTML "unloading documents", `beforeunload`);
    /// see [`fire`] for what its result means.
    BeforeUnloadEvent,
    /// `HashChangeEvent` (`hashchange`).
    HashChangeEvent {
        old_url: String,
        new_url: String,
    },
    /// `PopStateEvent` (`popstate`).
    PopStateEvent {
        state: Value,
        has_ua_visual_transition: bool,
    },
    /// `ProgressEvent` (XMLHttpRequest "interface ProgressEvent").
    ProgressEvent {
        length_computable: bool,
        loaded: f64,
        total: f64,
    },
    /// `MessageEvent` (HTML "the MessageEvent interface"); `source_window`:
    /// the source is the Window (otherwise null).
    MessageEvent {
        data: Value,
        origin: String,
        last_event_id: String,
        source_window: bool,
    },
    /// `StorageEvent` (HTML §12.2.4 "the storage event"): `localStorage`
    /// changed in another document.
    StorageEvent {
        key: Option<String>,
        old_value: Option<String>,
        new_value: Option<String>,
        url: String,
        storage_area: Object,
    },
    /// `MediaQueryListEvent` (CSSOM View "evaluate media queries and
    /// report changes").
    MediaQueryListEvent {
        media: String,
        matches: bool,
    },
    /// `CustomEvent` with its `detail`.
    CustomEvent {
        detail: Value,
    },
    /// `InputEvent` (`beforeinput`/`input`).
    InputEvent {
        data: Option<String>,
        input_type: String,
        is_composing: bool,
    },
    /// `CompositionEvent` (`compositionstart`/`update`/`end`).
    CompositionEvent {
        data: String,
    },
}

/// DOM §2.10 "fire an event": create a trusted event of `init`'s interface
/// named `type_` with `flags`, dispatch it at `target` (the realm's
/// [`ferrite_dom::events::DispatchHost`], running listeners and event
/// handlers, with activation behaviour for clicks), and return whether it
/// was not canceled. Engine code calls this with no page borrow held.
///
/// Firing `load` or a `PageTransitionEvent` at the Window sets the legacy
/// target override flag (HTML §13.2.7 "the end", "fire a page transition
/// event", "unload a document"): the Document is the event's target. For a
/// `BeforeUnloadEvent` the result is false also when a listener set
/// `returnValue` to a non-empty string (HTML "checking if unloading is
/// canceled").
pub(crate) fn fire(
    realm: &mut dyn Realm,
    target: EventTarget,
    type_: &str,
    flags: Flags,
    init: EventInit,
) -> Result<bool, Throw> {
    let host = host(realm)?;
    let legacy_override = target == EventTarget::Window
        && (matches!(type_, "load" | "unload")
            || matches!(init, EventInit::PageTransitionEvent { .. }));
    let before_unload = matches!(init, EventInit::BeforeUnloadEvent);
    if is_activation_trigger(type_, &init) {
        host.bindings
            .events
            .last_activation_trigger
            .set(Some(super::window::now(&host)));
    }
    let data = event::trusted_event(realm, &host, type_, flags, init)?;
    let options = if legacy_override {
        let document = with_doc(realm, |doc| doc.root())?;
        DispatchOptions {
            legacy_target_override: Some(EventTarget::Node(document)),
        }
    } else {
        DispatchOptions::default()
    };
    let target_object = match target {
        EventTarget::Object(id) => host.bindings.events.objects.borrow().get(&id).cloned(),
        _ => None,
    };
    let outcome = dispatch::dispatch(
        realm,
        target,
        target_object,
        &data,
        None,
        dispatch::How::Engine(options),
    )?;
    let mut not_canceled = outcome.not_canceled;
    if before_unload && let event::Fields::BeforeUnload { return_value } = &*data.fields.borrow() {
        not_canceled &= return_value.is_empty();
    }
    Ok(not_canceled)
}

/// The JavaScript value of `target` as `event`'s listeners see it: a
/// node's wrapper, the global object, or an object target's object
/// (`null` when it is unknown, which happens only for object targets
/// nobody can observe).
fn target_value(
    realm: &mut dyn Realm,
    event: Option<&event::EventData>,
    target: EventTarget,
) -> Result<Value, Throw> {
    match target {
        EventTarget::Node(node) => match super::wrap::node_object(realm, node) {
            Ok(object) => Ok(Value::Object(object)),
            Err(_) => Ok(Value::Null),
        },
        EventTarget::Window => Ok(Value::Object(realm.global())),
        EventTarget::Object(id) => {
            if let Some(object) = event.and_then(|e| e.object(id)) {
                return Ok(Value::Object(object));
            }
            let host = host(realm)?;
            let object = host.bindings.events.objects.borrow().get(&id).cloned();
            Ok(object.map_or(Value::Null, Value::Object))
        }
    }
}

/// The JavaScript objects of the object targets that have listeners or
/// event handlers (for areas that must notify their own event targets,
/// such as `MediaQueryList`).
pub(crate) fn listening_objects(host: &ScriptHost) -> Vec<Object> {
    host.bindings
        .events
        .objects
        .borrow()
        .values()
        .cloned()
        .collect()
}

/// Forget an object target's JavaScript object once it has no listeners
/// or event handlers left.
fn forget_if_unused(host: &ScriptHost, target: EventTarget) {
    if let EventTarget::Object(id) = target
        && !host.bindings.listeners.borrow().has_any(target)
    {
        host.bindings.events.objects.borrow_mut().remove(&id);
    }
}

/// Remember an object target's JavaScript object while it has listeners.
fn remember_object(host: &ScriptHost, target: EventTarget, object: Option<&Object>) {
    if let (EventTarget::Object(id), Some(object)) = (target, object)
        && host.bindings.listeners.borrow().has_any(target)
    {
        host.bindings
            .events
            .objects
            .borrow_mut()
            .insert(id, object.clone());
    }
}
