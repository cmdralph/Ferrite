//! Events: listener registries and the dispatch algorithm (DOM §2).
//!
//! Everything here is script-engine neutral. Listener callbacks are an opaque
//! type `C` (the bindings use JS function handles), and the dispatch algorithm
//! never holds a borrow of the listener registry, the tree or the event
//! across a callback invocation: it talks to its environment through the
//! [`DispatchHost`] trait, one call at a time, so a listener may add or remove
//! listeners and mutate the tree while an event is being dispatched.
//!
//! Ferrite has no shadow DOM, so the retargeting steps of DOM §2.5 are the
//! identity, no node's root is a shadow root and "clearTargets" is always
//! false (DOM §2.9 "dispatch" step 5.12).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::document::Document;
use crate::node::{NodeData, NodeId};

/// Anything an event can be dispatched to (DOM §2.7 "EventTarget").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventTarget {
    /// A node of the document whose listener registry is in use.
    Node(NodeId),
    /// The document's relevant global object (HTML §7.2 "Window").
    Window,
    /// Any other target (XMLHttpRequest, AbortSignal, MediaQueryList, ...),
    /// identified by an id the bindings allocate.
    Object(u64),
}

/// DOM §2.2 "EventInit".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventInit {
    pub bubbles: bool,
    pub cancelable: bool,
    pub composed: bool,
}

/// One struct of an event's path (DOM §2.2 "path"). The shadow-tree members
/// ("invocation-target-in-shadow-tree", "root-of-closed-tree",
/// "slot-in-closed-tree", "touch target list") are always false/empty in
/// Ferrite and are not stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathEntry {
    pub invocation_target: EventTarget,
    /// Non-null for the original target and for targets reached through a
    /// non-node, non-Window parent (DOM §2.9 "dispatch" step 5.9.6).
    pub shadow_adjusted_target: Option<EventTarget>,
    pub related_target: Option<EventTarget>,
}

/// An event object's state (DOM §2.2 "Interface Event").
///
/// Subclass data (MouseEvent coordinates, CustomEvent detail, ...) lives in
/// the bindings; the only subclass fact the dispatch algorithm needs is
/// [`Event::is_mouse_event`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    type_: String,
    target: Option<EventTarget>,
    related_target: Option<EventTarget>,
    current_target: Option<EventTarget>,
    path: Vec<PathEntry>,
    event_phase: u16,
    stop_propagation: bool,
    stop_immediate_propagation: bool,
    canceled: bool,
    in_passive_listener: bool,
    composed: bool,
    initialized: bool,
    dispatch: bool,
    bubbles: bool,
    cancelable: bool,
    is_trusted: bool,
    time_stamp: f64,
    /// True if the event object implements MouseEvent (or a subclass such as
    /// PointerEvent). Together with the type "click" this makes the event an
    /// activation event (DOM §2.9 "dispatch" step 5.3, "isActivationEvent").
    pub is_mouse_event: bool,
}

impl Event {
    /// DOM §2.2 `Event.NONE`.
    pub const NONE: u16 = 0;
    /// DOM §2.2 `Event.CAPTURING_PHASE`.
    pub const CAPTURING_PHASE: u16 = 1;
    /// DOM §2.2 `Event.AT_TARGET`.
    pub const AT_TARGET: u16 = 2;
    /// DOM §2.2 `Event.BUBBLING_PHASE`.
    pub const BUBBLING_PHASE: u16 = 3;

    /// DOM §2.2 "inner event creation steps" (the `Event` constructor and
    /// "create an event"): initialized, untrusted, timestamped with
    /// `time_stamp` (milliseconds relative to the relevant global's time
    /// origin, supplied by the caller).
    pub fn new(type_: impl Into<String>, init: EventInit, time_stamp: f64) -> Self {
        Self {
            type_: type_.into(),
            bubbles: init.bubbles,
            cancelable: init.cancelable,
            composed: init.composed,
            initialized: true,
            time_stamp,
            ..Self::default()
        }
    }

    /// An event created by the user agent (DOM §2.10 "fire an event"):
    /// like [`Event::new`] with `isTrusted` set.
    pub fn new_trusted(type_: impl Into<String>, init: EventInit, time_stamp: f64) -> Self {
        let mut e = Self::new(type_, init, time_stamp);
        e.is_trusted = true;
        e
    }

    /// An event whose initialized flag is unset, as returned by
    /// `document.createEvent()` (DOM §4.5 "createEvent()" step 4 creates it
    /// with the flag unset); [`Event::init_event`] initializes it.
    pub fn new_uninitialized(time_stamp: f64) -> Self {
        Self {
            time_stamp,
            ..Self::default()
        }
    }

    /// DOM §2.2 `type`.
    pub fn type_(&self) -> &str {
        &self.type_
    }

    /// DOM §2.2 `target` (and the legacy alias `srcElement`).
    pub fn target(&self) -> Option<EventTarget> {
        self.target
    }

    /// The related target (UI Events `relatedTarget`; DOM §2.2 "relatedTarget").
    pub fn related_target(&self) -> Option<EventTarget> {
        self.related_target
    }

    /// Set the related target before dispatch (MouseEvent/FocusEvent init).
    pub fn set_related_target(&mut self, target: Option<EventTarget>) {
        self.related_target = target;
    }

    /// DOM §2.2 `currentTarget`.
    pub fn current_target(&self) -> Option<EventTarget> {
        self.current_target
    }

    /// DOM §2.2 `eventPhase`: one of [`Event::NONE`],
    /// [`Event::CAPTURING_PHASE`], [`Event::AT_TARGET`],
    /// [`Event::BUBBLING_PHASE`].
    pub fn event_phase(&self) -> u16 {
        self.event_phase
    }

    /// DOM §2.2 `bubbles`.
    pub fn bubbles(&self) -> bool {
        self.bubbles
    }

    /// DOM §2.2 `cancelable`.
    pub fn cancelable(&self) -> bool {
        self.cancelable
    }

    /// DOM §2.2 `composed` (the composed flag).
    pub fn composed(&self) -> bool {
        self.composed
    }

    /// DOM §2.2 `isTrusted`.
    pub fn is_trusted(&self) -> bool {
        self.is_trusted
    }

    /// Set `isTrusted` (user-agent dispatch only; script dispatch unsets it,
    /// see [`dispatch_event`]).
    pub fn set_trusted(&mut self, trusted: bool) {
        self.is_trusted = trusted;
    }

    /// DOM §2.2 `timeStamp`.
    pub fn time_stamp(&self) -> f64 {
        self.time_stamp
    }

    /// DOM §2.2 `defaultPrevented`: the canceled flag.
    pub fn default_prevented(&self) -> bool {
        self.canceled
    }

    /// The initialized flag (DOM §2.2).
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// The dispatch flag (DOM §2.2): set while the event is being dispatched.
    pub fn is_dispatching(&self) -> bool {
        self.dispatch
    }

    /// The stop propagation flag (DOM §2.2).
    pub fn propagation_stopped(&self) -> bool {
        self.stop_propagation
    }

    /// The stop immediate propagation flag (DOM §2.2).
    pub fn immediate_propagation_stopped(&self) -> bool {
        self.stop_immediate_propagation
    }

    /// The in passive listener flag (DOM §2.2).
    pub fn in_passive_listener(&self) -> bool {
        self.in_passive_listener
    }

    /// The event's path (DOM §2.2); empty outside dispatch.
    pub fn path(&self) -> &[PathEntry] {
        &self.path
    }

    /// DOM §2.2 `stopPropagation()`.
    pub fn stop_propagation(&mut self) {
        self.stop_propagation = true;
    }

    /// DOM §2.2 `stopImmediatePropagation()`.
    pub fn stop_immediate_propagation(&mut self) {
        self.stop_propagation = true;
        self.stop_immediate_propagation = true;
    }

    /// DOM §2.2 legacy `cancelBubble` getter: the stop propagation flag.
    pub fn cancel_bubble(&self) -> bool {
        self.stop_propagation
    }

    /// DOM §2.2 legacy `cancelBubble` setter: setting it to true sets the
    /// stop propagation flag; setting it to false does nothing.
    pub fn set_cancel_bubble(&mut self, value: bool) {
        if value {
            self.stop_propagation = true;
        }
    }

    /// DOM §2.2 legacy `returnValue` getter: false if the canceled flag is set.
    pub fn return_value(&self) -> bool {
        !self.canceled
    }

    /// DOM §2.2 legacy `returnValue` setter: setting it to false sets the
    /// canceled flag (subject to cancelable/passive); true does nothing.
    pub fn set_return_value(&mut self, value: bool) {
        if !value {
            self.set_canceled_flag();
        }
    }

    /// DOM §2.2 `preventDefault()`.
    pub fn prevent_default(&mut self) {
        self.set_canceled_flag();
    }

    /// DOM §2.2 "set the canceled flag": only cancelable events outside
    /// passive listeners can be canceled.
    fn set_canceled_flag(&mut self) {
        if self.cancelable && !self.in_passive_listener {
            self.canceled = true;
        }
    }

    /// DOM §2.2 `initEvent()`: does nothing while the event is dispatched.
    pub fn init_event(&mut self, type_: impl Into<String>, bubbles: bool, cancelable: bool) {
        if self.dispatch {
            return;
        }
        // DOM §2.2 "initialize".
        self.initialized = true;
        self.stop_propagation = false;
        self.stop_immediate_propagation = false;
        self.canceled = false;
        self.is_trusted = false;
        self.target = None;
        self.type_ = type_.into();
        self.bubbles = bubbles;
        self.cancelable = cancelable;
    }

    /// DOM §2.2 `composedPath()`. With no shadow trees (so no closed-tree
    /// hiding) this is every invocation target of the path, target first;
    /// empty outside dispatch.
    pub fn composed_path(&self) -> Vec<EventTarget> {
        if self.path.is_empty() {
            return Vec::new();
        }
        self.path.iter().map(|s| s.invocation_target).collect()
    }
}

/// DOM §2.7 "AddEventListenerOptions" (minus `signal`, which the bindings
/// wire up by calling [`ListenerRegistry::remove_listener`] from the
/// signal's abort steps).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListenerOptions {
    pub capture: bool,
    /// `None` resolves to the default passive value (DOM §2.7).
    pub passive: Option<bool>,
    pub once: bool,
}

/// DOM §2.7 "event listener".
#[derive(Debug)]
pub struct Listener<C> {
    type_: String,
    callback: RefCell<C>,
    capture: bool,
    passive: bool,
    once: bool,
    event_handler: bool,
    removed: Cell<bool>,
}

impl<C: Clone> Listener<C> {
    fn new(type_: &str, callback: C, capture: bool, passive: bool, once: bool) -> Self {
        Self {
            type_: type_.to_owned(),
            callback: RefCell::new(callback),
            capture,
            passive,
            once,
            event_handler: false,
            removed: Cell::new(false),
        }
    }

    /// The listener's type.
    pub fn type_(&self) -> &str {
        &self.type_
    }

    /// The callback. For an event handler's listener (see
    /// [`Listener::is_event_handler`]) this is the handler's current value:
    /// the bindings run HTML §8.1.8.1 "the event handler processing
    /// algorithm" with it instead of calling `handleEvent`.
    pub fn callback(&self) -> C {
        self.callback.borrow().clone()
    }

    pub fn capture(&self) -> bool {
        self.capture
    }

    /// The resolved passive value.
    pub fn passive(&self) -> bool {
        self.passive
    }

    pub fn once(&self) -> bool {
        self.once
    }

    /// True for the listener backing an event handler IDL/content attribute
    /// (HTML §8.1.8.1 "event handler" listener).
    pub fn is_event_handler(&self) -> bool {
        self.event_handler
    }

    /// The removed flag: set once the listener leaves its target's list, so
    /// in-flight dispatches skip it (DOM §2.9 "inner invoke" step 2).
    pub fn removed(&self) -> bool {
        self.removed.get()
    }
}

/// DOM §2.7 "default passive value": true for touchstart, touchmove, wheel
/// and mousewheel listeners on the Window, the Document, the document
/// element or the body element. `doc` is the node document of `target` when
/// `target` is a node.
pub fn default_passive_value(type_: &str, target: EventTarget, doc: Option<&Document>) -> bool {
    if !matches!(type_, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    match target {
        EventTarget::Window => true,
        EventTarget::Node(id) => doc.is_some_and(|d| {
            id == d.root() || Some(id) == d.document_element() || Some(id) == d.body()
        }),
        EventTarget::Object(_) => false,
    }
}

#[derive(Debug)]
struct TargetListeners<C> {
    /// DOM §2.7 "event listener list", in registration order.
    list: Vec<Rc<Listener<C>>>,
    /// HTML §8.1.8.1 event handlers with a non-null value: (event type, the
    /// handler's listener, which is also in `list`).
    handlers: Vec<(String, Rc<Listener<C>>)>,
}

impl<C> Default for TargetListeners<C> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            handlers: Vec::new(),
        }
    }
}

/// Event listener lists and event handlers for every target of one realm
/// (DOM §2.7, HTML §8.1.8.1). [`EventTarget::Node`] ids refer to a single
/// [`Document`].
#[derive(Debug)]
pub struct ListenerRegistry<C> {
    targets: HashMap<EventTarget, TargetListeners<C>>,
}

impl<C> Default for ListenerRegistry<C> {
    fn default() -> Self {
        Self {
            targets: HashMap::new(),
        }
    }
}

impl<C: Clone + PartialEq> ListenerRegistry<C> {
    pub fn new() -> Self {
        Self::default()
    }

    /// DOM §2.7 "add an event listener": a listener with the same type,
    /// callback and capture as an existing one is not added (returns
    /// `None`). Returns the new listener so the bindings can attach an
    /// AbortSignal's abort steps to it. `doc` is the node document for node
    /// targets (for the default passive value).
    pub fn add_event_listener(
        &mut self,
        doc: Option<&Document>,
        target: EventTarget,
        type_: &str,
        callback: C,
        options: ListenerOptions,
    ) -> Option<Rc<Listener<C>>> {
        let passive = options
            .passive
            .unwrap_or_else(|| default_passive_value(type_, target, doc));
        let entry = self.targets.entry(target).or_default();
        let duplicate = entry.list.iter().any(|l| {
            !l.event_handler
                && l.type_ == type_
                && l.capture == options.capture
                && *l.callback.borrow() == callback
        });
        if duplicate {
            return None;
        }
        let listener = Rc::new(Listener::new(
            type_,
            callback,
            options.capture,
            passive,
            options.once,
        ));
        entry.list.push(Rc::clone(&listener));
        Some(listener)
    }

    /// DOM §2.7 `removeEventListener()`: removes the listener with this
    /// type, callback and capture, if any. Returns whether one was removed.
    pub fn remove_event_listener(
        &mut self,
        target: EventTarget,
        type_: &str,
        callback: &C,
        capture: bool,
    ) -> bool {
        let Some(entry) = self.targets.get_mut(&target) else {
            return false;
        };
        let Some(pos) = entry.list.iter().position(|l| {
            !l.event_handler
                && l.type_ == type_
                && l.capture == capture
                && *l.callback.borrow() == *callback
        }) else {
            return false;
        };
        let listener = entry.list.remove(pos);
        listener.removed.set(true);
        self.prune(target);
        true
    }

    /// DOM §2.7 "remove an event listener" for a known listener (used for
    /// `once` listeners and AbortSignal removal). An event handler's
    /// listener removed this way also deactivates the handler.
    pub fn remove_listener(&mut self, target: EventTarget, listener: &Rc<Listener<C>>) {
        listener.removed.set(true);
        if let Some(entry) = self.targets.get_mut(&target) {
            entry.list.retain(|l| !Rc::ptr_eq(l, listener));
            entry.handlers.retain(|(_, l)| !Rc::ptr_eq(l, listener));
        }
        self.prune(target);
    }

    /// Forget `target`'s entry once its list is empty, so a target that
    /// had listeners once costs nothing afterwards.
    fn prune(&mut self, target: EventTarget) {
        if self.targets.get(&target).is_some_and(|e| e.list.is_empty()) {
            self.targets.remove(&target);
        }
    }

    /// True if `target` has any event listener or active event handler.
    pub fn has_any(&self, target: EventTarget) -> bool {
        self.targets.contains_key(&target)
    }

    /// The number of targets with listeners or active event handlers.
    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    /// DOM §2.7 "remove all event listeners", also clearing the target's
    /// event handlers (HTML §7.4.4 "erase all event listeners and handlers").
    pub fn remove_all(&mut self, target: EventTarget) {
        if let Some(entry) = self.targets.remove(&target) {
            for l in &entry.list {
                l.removed.set(true);
            }
        }
    }

    /// A clone of the target's event listener list (DOM §2.9 "invoke" step 6).
    pub fn listeners(&self, target: EventTarget) -> Vec<Rc<Listener<C>>> {
        self.targets
            .get(&target)
            .map(|e| e.list.clone())
            .unwrap_or_default()
    }

    /// True if the target has a listener (or event handler) for `type_`;
    /// lets the engine skip building events nobody observes.
    pub fn has_listeners_for(&self, target: EventTarget, type_: &str) -> bool {
        self.targets
            .get(&target)
            .is_some_and(|e| e.list.iter().any(|l| l.type_ == type_))
    }

    /// HTML §8.1.8.1 setting an event handler's value. A non-null value on a
    /// handler without a listener adds a listener at the end of the list
    /// ("activate an event handler"); a non-null value on an active handler
    /// only replaces the value, so the listener keeps its position; `None`
    /// removes the listener ("deactivate an event handler"), so a later
    /// non-null value is appended at the end again.
    pub fn set_event_handler(
        &mut self,
        doc: Option<&Document>,
        target: EventTarget,
        type_: &str,
        value: Option<C>,
    ) {
        let existing = self.targets.get(&target).and_then(|e| {
            e.handlers
                .iter()
                .find(|(t, _)| t == type_)
                .map(|(_, l)| Rc::clone(l))
        });
        match (existing, value) {
            (Some(listener), Some(value)) => {
                *listener.callback.borrow_mut() = value;
            }
            (Some(listener), None) => self.remove_listener(target, &listener),
            (None, Some(value)) => {
                let passive = default_passive_value(type_, target, doc);
                let mut listener = Listener::new(type_, value, false, passive, false);
                listener.event_handler = true;
                let listener = Rc::new(listener);
                let entry = self.targets.entry(target).or_default();
                entry.list.push(Rc::clone(&listener));
                entry.handlers.push((type_.to_owned(), listener));
            }
            (None, None) => {}
        }
    }

    /// HTML §8.1.8.1 getting an event handler's value (`None` = null).
    pub fn event_handler(&self, target: EventTarget, type_: &str) -> Option<C> {
        self.targets.get(&target).and_then(|e| {
            e.handlers
                .iter()
                .find(|(t, _)| t == type_)
                .map(|(_, l)| l.callback())
        })
    }
}

/// Result of invoking one listener callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    Completed,
    /// The callback threw; the host has already reported the exception
    /// (HTML §8.1.4.6 "report an exception").
    Threw,
}

/// The environment the dispatch algorithm runs in. Every method is called
/// with no borrow held by the algorithm, so implementations may run script.
pub trait DispatchHost<C> {
    /// DOM §2.7 "get the parent". For nodes see [`node_get_the_parent`];
    /// Window and most other targets return `None`. Must terminate: the
    /// chain of parents may not cycle.
    fn get_the_parent(&mut self, target: EventTarget, event: &Event) -> Option<EventTarget>;

    /// A clone of `target`'s event listener list (see
    /// [`ListenerRegistry::listeners`]).
    fn listeners(&mut self, target: EventTarget) -> Vec<Rc<Listener<C>>>;

    /// DOM §2.7 "remove an event listener" (see
    /// [`ListenerRegistry::remove_listener`]); used for `once` listeners.
    fn remove_listener(&mut self, target: EventTarget, listener: &Rc<Listener<C>>);

    /// DOM §2.9 "inner invoke" step 2.11: call `listener`'s callback with
    /// `event` and `event.current_target()` as `this`, reporting any
    /// exception. The host also maintains `window.event` (steps 2.8 and
    /// 2.13). Script may access the event during the call; a host that keeps
    /// the event state in its script wrapper can move it there for the
    /// duration of the call (e.g. `std::mem::take`) and back afterwards.
    fn call(&mut self, listener: &Listener<C>, event: &mut Event) -> CallOutcome;

    /// DOM §2.7 "activation behavior": whether `target` has one.
    fn has_activation_behavior(&mut self, _target: EventTarget) -> bool {
        false
    }

    /// DOM §2.7 "legacy-pre-activation behavior" (checkbox/radio toggling).
    fn legacy_pre_activation_behavior(&mut self, _target: EventTarget, _event: &mut Event) {}

    /// DOM §2.7 "legacy-canceled-activation behavior" (undo the toggle).
    fn legacy_canceled_activation_behavior(&mut self, _target: EventTarget, _event: &mut Event) {}

    /// DOM §2.7 "activation behavior" (follow the link, submit the form...).
    fn activation_behavior(&mut self, _target: EventTarget, _event: &mut Event) {}
}

/// DOM §4.2 / §4.5 "get the parent" for a node of `doc`: a node's parent
/// (no slots in Ferrite); for the Document, the Window unless the event is
/// "load" or the document has no browsing context. Template contents
/// fragments and other DocumentFragments without a parent return `None`.
/// Ids foreign to `doc` return `None`.
pub fn node_get_the_parent(
    doc: &Document,
    node: NodeId,
    event: &Event,
    has_browsing_context: bool,
) -> Option<EventTarget> {
    let n = doc.get(node)?;
    match n.data {
        NodeData::Document => {
            (event.type_() != "load" && has_browsing_context).then_some(EventTarget::Window)
        }
        _ => n.parent().map(EventTarget::Node),
    }
}

/// Error for script-initiated dispatch (DOM §2.7 `dispatchEvent()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    /// The event is already being dispatched or was never initialized; the
    /// bindings throw an "InvalidStateError" DOMException.
    #[error("event is being dispatched or is not initialized")]
    InvalidState,
}

/// Options for [`dispatch_with_options`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchOptions {
    /// DOM §2.9 "legacy target override flag": when dispatching to the
    /// Window, HTML passes the associated Document here so that it, not the
    /// Window, is the event's target (e.g. the Window `load` event).
    pub legacy_target_override: Option<EventTarget>,
}

/// What [`dispatch_with_options`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchOutcome {
    /// False if the event's canceled flag was set (the dispatch return value).
    pub not_canceled: bool,
    /// DOM §2.9 "legacyOutputDidListenersThrowFlag" (used by IndexedDB).
    pub listeners_threw: bool,
}

/// DOM §2.7 `dispatchEvent()`: fails if the event is being dispatched or not
/// initialized; otherwise unsets `isTrusted` and dispatches. Returns false if
/// the event was canceled.
pub fn dispatch_event<C, H: DispatchHost<C> + ?Sized>(
    host: &mut H,
    target: EventTarget,
    event: &mut Event,
) -> Result<bool, DispatchError> {
    if event.dispatch || !event.initialized {
        return Err(DispatchError::InvalidState);
    }
    event.is_trusted = false;
    Ok(dispatch(host, target, event))
}

/// DOM §2.9 "dispatch" `event` to `target`. Returns false if the event's
/// canceled flag is set afterwards.
pub fn dispatch<C, H: DispatchHost<C> + ?Sized>(
    host: &mut H,
    target: EventTarget,
    event: &mut Event,
) -> bool {
    dispatch_with_options(host, target, event, DispatchOptions::default()).not_canceled
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Capturing,
    Bubbling,
}

/// DOM §2.9 "dispatch" with the legacy target override flag and the
/// legacyOutputDidListenersThrowFlag.
pub fn dispatch_with_options<C, H: DispatchHost<C> + ?Sized>(
    host: &mut H,
    target: EventTarget,
    event: &mut Event,
    options: DispatchOptions,
) -> DispatchOutcome {
    // Step 1.
    event.dispatch = true;
    // Step 2.
    let target_override = options.legacy_target_override.unwrap_or(target);
    // Step 3.
    let mut activation_target: Option<EventTarget> = None;
    // Step 4: retargeting is the identity without shadow trees.
    let related_target = event.related_target;
    let mut threw = false;

    // Step 5: "target is not relatedTarget or target is event's
    // relatedTarget" always holds when relatedTarget is not retargeted.
    let mut target = target;
    event.path.clear();
    // Step 5.2: append to an event path.
    event.path.push(PathEntry {
        invocation_target: target,
        shadow_adjusted_target: Some(target_override),
        related_target,
    });
    // Step 5.3.
    let is_activation_event = event.is_mouse_event && event.type_ == "click";
    // Step 5.4.
    if is_activation_event && host.has_activation_behavior(target) {
        activation_target = Some(target);
    }
    // Step 5.7.
    let mut parent = host.get_the_parent(target, event);
    // Step 5.9.
    while let Some(p) = parent {
        match p {
            // Step 5.9.4: a Window, or a node in target's tree (always the
            // case for a node parent without shadow trees).
            EventTarget::Window | EventTarget::Node(_) => {
                if is_activation_event
                    && event.bubbles
                    && activation_target.is_none()
                    && host.has_activation_behavior(p)
                {
                    activation_target = Some(p);
                }
                event.path.push(PathEntry {
                    invocation_target: p,
                    shadow_adjusted_target: None,
                    related_target,
                });
            }
            // Step 5.9.5.
            EventTarget::Object(_) if Some(p) == related_target => {
                parent = None;
            }
            // Step 5.9.6.
            EventTarget::Object(_) => {
                target = p;
                if is_activation_event
                    && activation_target.is_none()
                    && host.has_activation_behavior(target)
                {
                    activation_target = Some(target);
                }
                event.path.push(PathEntry {
                    invocation_target: p,
                    shadow_adjusted_target: Some(target),
                    related_target,
                });
            }
        }
        // Step 5.9.7.
        if let Some(p) = parent {
            parent = host.get_the_parent(p, event);
        }
    }

    // Step 5.11.
    if let Some(at) = activation_target {
        host.legacy_pre_activation_behavior(at, event);
    }

    // "Invoke" step 1 for every struct, in one pass: the nearest
    // shadow-adjusted target at or before each.
    let mut targets = Vec::with_capacity(event.path.len());
    let mut nearest = None;
    for entry in &event.path {
        if entry.shadow_adjusted_target.is_some() {
            nearest = entry.shadow_adjusted_target;
        }
        targets.push(nearest);
    }

    // Step 5.13: capture, from the root down to the target.
    for i in (0..event.path.len()).rev() {
        let Some(entry) = event.path.get(i).copied() else {
            continue;
        };
        event.event_phase = if entry.shadow_adjusted_target.is_some() {
            Event::AT_TARGET
        } else {
            Event::CAPTURING_PHASE
        };
        let target = targets.get(i).copied().flatten();
        threw |= invoke(host, i, target, event, Phase::Capturing);
    }

    // Step 5.14: target, then bubble up to the root.
    for i in 0..event.path.len() {
        let Some(entry) = event.path.get(i).copied() else {
            continue;
        };
        if entry.shadow_adjusted_target.is_some() {
            event.event_phase = Event::AT_TARGET;
        } else {
            if !event.bubbles {
                continue;
            }
            event.event_phase = Event::BUBBLING_PHASE;
        }
        let target = targets.get(i).copied().flatten();
        threw |= invoke(host, i, target, event, Phase::Bubbling);
    }

    // Steps 6-9. Step 10 (clearTargets) never applies without shadow roots,
    // so target and relatedTarget stay readable after dispatch.
    event.event_phase = Event::NONE;
    event.current_target = None;
    event.path.clear();
    event.dispatch = false;
    event.stop_propagation = false;
    event.stop_immediate_propagation = false;

    // Step 11.
    if let Some(at) = activation_target {
        if !event.canceled {
            host.activation_behavior(at, event);
        } else {
            host.legacy_canceled_activation_behavior(at, event);
        }
    }

    // Step 12.
    DispatchOutcome {
        not_canceled: !event.canceled,
        listeners_threw: threw,
    }
}

/// DOM §2.9 "invoke" for `event.path[index]`, whose nearest
/// shadow-adjusted target at or before it is `target`. Returns true if a
/// listener threw.
fn invoke<C, H: DispatchHost<C> + ?Sized>(
    host: &mut H,
    index: usize,
    target: Option<EventTarget>,
    event: &mut Event,
    phase: Phase,
) -> bool {
    let Some(entry) = event.path.get(index).copied() else {
        return false;
    };
    // Step 1: the nearest shadow-adjusted target at or before this struct
    // (computed once per dispatch by the caller, so a dispatch is linear in
    // the path's length).
    event.target = target;
    // Step 2.
    event.related_target = entry.related_target;
    // Step 4.
    if event.stop_propagation {
        return false;
    }
    // Step 5.
    event.current_target = Some(entry.invocation_target);
    // Step 6: listeners added from here on are not run for this target.
    let listeners = host.listeners(entry.invocation_target);
    // Step 7.
    let (found, mut threw) = inner_invoke(host, event, &listeners, phase);
    // Step 8: legacy prefixed types for trusted animation/transition events.
    if !found && event.is_trusted {
        let legacy = match event.type_.as_str() {
            "animationend" => "webkitAnimationEnd",
            "animationiteration" => "webkitAnimationIteration",
            "animationstart" => "webkitAnimationStart",
            "transitionend" => "webkitTransitionEnd",
            _ => return threw,
        };
        let original = std::mem::replace(&mut event.type_, legacy.to_owned());
        threw |= inner_invoke(host, event, &listeners, phase).1;
        event.type_ = original;
    }
    threw
}

/// DOM §2.9 "inner invoke". Returns (found, a listener threw).
fn inner_invoke<C, H: DispatchHost<C> + ?Sized>(
    host: &mut H,
    event: &mut Event,
    listeners: &[Rc<Listener<C>>],
    phase: Phase,
) -> (bool, bool) {
    let mut found = false;
    let mut threw = false;
    for listener in listeners {
        // Step 2: skip listeners removed since the list was cloned.
        if listener.removed.get() {
            continue;
        }
        // Step 2.1.
        if listener.type_ != event.type_ {
            continue;
        }
        // Step 2.2.
        found = true;
        // Steps 2.3-2.4.
        match phase {
            Phase::Capturing if !listener.capture => continue,
            Phase::Bubbling if listener.capture => continue,
            _ => {}
        }
        // Step 2.5.
        if listener.once
            && let Some(current) = event.current_target
        {
            host.remove_listener(current, listener);
        }
        // Step 2.9.
        if listener.passive {
            event.in_passive_listener = true;
        }
        // Step 2.11.
        if host.call(listener, event) == CallOutcome::Threw {
            threw = true;
        }
        // Step 2.12.
        event.in_passive_listener = false;
        // Step 2.14.
        if event.stop_immediate_propagation {
            break;
        }
    }
    (found, threw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prevent_default_requires_cancelable_and_not_passive() {
        let mut e = Event::new("x", EventInit::default(), 0.0);
        e.prevent_default();
        assert!(!e.default_prevented());

        let mut e = Event::new(
            "x",
            EventInit {
                cancelable: true,
                ..EventInit::default()
            },
            0.0,
        );
        e.in_passive_listener = true;
        e.set_return_value(false);
        assert!(e.return_value());
        e.in_passive_listener = false;
        e.set_return_value(true);
        assert!(!e.default_prevented());
        e.set_return_value(false);
        assert!(e.default_prevented());
        assert!(!e.return_value());
    }

    #[test]
    fn cancel_bubble_only_sets() {
        let mut e = Event::new("x", EventInit::default(), 0.0);
        e.set_cancel_bubble(false);
        assert!(!e.cancel_bubble());
        e.set_cancel_bubble(true);
        assert!(e.cancel_bubble());
        e.set_cancel_bubble(false);
        assert!(e.cancel_bubble());
        assert!(!e.immediate_propagation_stopped());
        e.stop_immediate_propagation();
        assert!(e.immediate_propagation_stopped());
    }

    #[test]
    fn init_event_resets_flags_but_not_during_dispatch() {
        let mut e = Event::new_uninitialized(5.0);
        assert!(!e.is_initialized());
        e.init_event("foo", true, true);
        assert!(e.is_initialized());
        assert_eq!(e.type_(), "foo");
        assert!(e.bubbles() && e.cancelable());
        e.prevent_default();
        e.stop_propagation();
        e.set_trusted(true);
        e.init_event("bar", false, false);
        assert!(!e.default_prevented());
        assert!(!e.propagation_stopped());
        assert!(!e.is_trusted());
        assert_eq!(e.time_stamp(), 5.0);

        e.dispatch = true;
        e.init_event("baz", true, true);
        assert_eq!(e.type_(), "bar");
    }

    #[test]
    fn composed_path_is_empty_outside_dispatch() {
        let e = Event::new("x", EventInit::default(), 0.0);
        assert!(e.composed_path().is_empty());
    }

    #[test]
    fn registry_dedupes_and_removes() {
        let mut r: ListenerRegistry<u32> = ListenerRegistry::new();
        let t = EventTarget::Object(1);
        let opts = ListenerOptions::default();
        let a = r.add_event_listener(None, t, "x", 1, opts);
        assert!(a.is_some());
        assert!(r.add_event_listener(None, t, "x", 1, opts).is_none());
        let capture = ListenerOptions {
            capture: true,
            ..opts
        };
        assert!(r.add_event_listener(None, t, "x", 1, capture).is_some());
        assert!(r.add_event_listener(None, t, "y", 1, opts).is_some());
        assert_eq!(r.listeners(t).len(), 3);
        assert!(r.remove_event_listener(t, "x", &1, false));
        assert!(!r.remove_event_listener(t, "x", &1, false));
        assert!(a.is_some_and(|l| l.removed()));
        assert_eq!(r.listeners(t).len(), 2);
        r.remove_all(t);
        assert!(r.listeners(t).is_empty());
        assert!(!r.has_any(t));
    }

    #[test]
    fn registry_forgets_targets_without_listeners() {
        let mut r: ListenerRegistry<u32> = ListenerRegistry::new();
        let t = EventTarget::Object(7);
        let opts = ListenerOptions::default();
        let l = r.add_event_listener(None, t, "x", 1, opts);
        r.add_event_listener(None, t, "y", 2, opts);
        assert!(r.has_any(t));
        assert!(r.remove_event_listener(t, "y", &2, false));
        assert!(r.has_any(t));
        if let Some(l) = l {
            r.remove_listener(t, &l);
        }
        assert!(!r.has_any(t));
        assert_eq!(r.target_count(), 0);

        r.set_event_handler(None, t, "x", Some(3));
        assert!(r.has_any(t));
        assert_eq!(r.event_handler(t, "x"), Some(3));
        r.set_event_handler(None, t, "x", None);
        assert!(!r.has_any(t));
        assert_eq!(r.event_handler(t, "x"), None);
    }

    #[test]
    fn default_passive_values() {
        let mut doc = Document::new();
        let html = doc.create_html_element("html", &[]);
        let body = doc.create_html_element("body", &[]);
        let div = doc.create_html_element("div", &[]);
        let root = doc.root();
        doc.append_child(root, html).ok();
        doc.append_child(html, body).ok();
        doc.append_child(body, div).ok();
        let d = Some(&doc);
        assert!(default_passive_value("wheel", EventTarget::Window, None));
        assert!(default_passive_value(
            "touchstart",
            EventTarget::Node(root),
            d
        ));
        assert!(default_passive_value(
            "touchmove",
            EventTarget::Node(html),
            d
        ));
        assert!(default_passive_value(
            "mousewheel",
            EventTarget::Node(body),
            d
        ));
        assert!(!default_passive_value("wheel", EventTarget::Node(div), d));
        assert!(!default_passive_value("click", EventTarget::Window, None));
        assert!(!default_passive_value(
            "wheel",
            EventTarget::Object(3),
            None
        ));

        let mut r: ListenerRegistry<u8> = ListenerRegistry::new();
        let l = r.add_event_listener(
            d,
            EventTarget::Node(body),
            "wheel",
            0,
            ListenerOptions::default(),
        );
        assert!(l.is_some_and(|l| l.passive()));
        let l = r.add_event_listener(
            d,
            EventTarget::Node(body),
            "wheel",
            1,
            ListenerOptions {
                passive: Some(false),
                ..ListenerOptions::default()
            },
        );
        assert!(l.is_some_and(|l| !l.passive()));
    }
}
