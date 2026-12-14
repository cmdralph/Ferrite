//! The realm's [`DispatchHost`]: DOM §2.9 "dispatch" with JavaScript
//! listeners, HTML event handlers, `window.event` (DOM §2.3) and the
//! activation behaviour of hyperlinks.
//!
//! While an event is dispatched the algorithm owns its DOM state (the
//! [`Event`] moved out of the wrapper's [`EventData`]); for each listener
//! call the state moves back into the wrapper, so script reading or
//! changing the event during the call sees and changes the real thing.
//! All listeners of one dispatch share one wrapper object.

use std::mem;
use std::rc::Rc;

use ferrite_dom::events::{
    CallOutcome, DispatchHost, DispatchOptions, DispatchOutcome, Event, EventTarget, Listener,
    dispatch_with_options, node_get_the_parent,
};
use ferrite_dom::{Namespace, atoms};
use ferrite_script::{CallArgs, ErrorKind, Object, PropertyDef, Realm, Throw, Value};

use super::super::dom_exception::dom_exception;
use super::super::webidl::{call_user_object_operation, dom_string, require_args};
use super::super::{host, with_doc, with_page};
use super::event::{self, EventData, Fields};
use super::{LinkActivation, forget_if_unused, handlers, in_active_document, target_value};
use crate::script::ScriptHost;

/// Who dispatches.
pub(super) enum How {
    /// `dispatchEvent()` (DOM §2.7): InvalidStateError for an event being
    /// dispatched or not initialized; `isTrusted` is unset.
    Script,
    /// The engine fires the event (DOM §2.10).
    Engine(DispatchOptions),
}

/// Dispatch `data`'s event at `target` (`target_object` is the target's
/// JavaScript object when it is an object target; `wrapper` the event's
/// object, if it has one already).
pub(super) fn dispatch(
    realm: &mut dyn Realm,
    target: EventTarget,
    target_object: Option<Object>,
    data: &Rc<EventData>,
    wrapper: Option<Object>,
    how: How,
) -> Result<DispatchOutcome, Throw> {
    let host = host(realm)?;
    let options = match how {
        How::Script => {
            let invalid = {
                let core = data.core.borrow();
                core.is_dispatching() || !core.is_initialized()
            };
            if invalid {
                return Err(dom_exception(
                    realm,
                    "InvalidStateError",
                    "The event is already being dispatched or was not initialized.",
                ));
            }
            data.core.borrow_mut().set_trusted(false);
            DispatchOptions::default()
        }
        How::Engine(options) => options,
    };
    if let (EventTarget::Object(id), Some(object)) = (target, target_object) {
        data.remember(id, object);
    }
    let mut core = mem::take(&mut *data.core.borrow_mut());
    let mut host_impl = RealmDispatch {
        realm,
        host,
        data: Rc::clone(data),
        wrapper,
    };
    let outcome = dispatch_with_options(&mut host_impl, target, &mut core, options);
    *data.core.borrow_mut() = core;
    Ok(outcome)
}

/// The [`DispatchHost`] of one dispatch.
struct RealmDispatch<'a> {
    realm: &'a mut dyn Realm,
    host: Rc<ScriptHost>,
    data: Rc<EventData>,
    wrapper: Option<Object>,
}

impl RealmDispatch<'_> {
    /// The event's object, created on first use.
    fn wrapper(&mut self) -> Result<Object, Throw> {
        if let Some(wrapper) = &self.wrapper {
            return Ok(wrapper.clone());
        }
        let wrapper = event::wrap(self.realm, None, Rc::clone(&self.data))?;
        self.wrapper = Some(wrapper.clone());
        Ok(wrapper)
    }

    /// Report an exception a listener threw (DOM §2.9 "inner invoke" step
    /// 2.11).
    fn report(&mut self, thrown: &Throw) -> CallOutcome {
        self.host.report_exception(self.realm, thrown, false);
        CallOutcome::Threw
    }

    /// WebIDL "call a user object's operation" `handleEvent` with the
    /// event.
    fn call_listener(&mut self, callback: &Object, this: &Value, wrapper: &Object) -> CallOutcome {
        let host = Rc::clone(&self.host);
        let result = host.run_callback(self.realm, |realm| {
            call_user_object_operation(
                realm,
                callback,
                "handleEvent",
                this,
                &[Value::Object(wrapper.clone())],
            )
        });
        match result {
            Ok(_) => CallOutcome::Completed,
            Err(thrown) => self.report(&thrown),
        }
    }

    /// HTML §8.1.8.1 "the event handler processing algorithm" for the
    /// handler of `type_` on `current`.
    fn call_handler(
        &mut self,
        current: EventTarget,
        type_: &str,
        this: &Value,
        wrapper: &Object,
    ) -> CallOutcome {
        // Step 1: the current value, compiling a content attribute.
        let callback = match handlers::current_value(self.realm, current, type_) {
            Ok(Some(callback)) => callback,
            Ok(None) => return CallOutcome::Completed,
            Err(thrown) => return self.report(&thrown),
        };
        // Step 3: special error event handling.
        let (special, before_unload) = {
            let fields = self.data.fields.borrow();
            (
                matches!(&*fields, Fields::Error { .. })
                    && type_ == "error"
                    && current == EventTarget::Window,
                matches!(&*fields, Fields::BeforeUnload { .. }) && type_ == "beforeunload",
            )
        };
        let args = if special {
            match &*self.data.fields.borrow() {
                Fields::Error {
                    message,
                    filename,
                    lineno,
                    colno,
                    error,
                } => vec![
                    Value::from(message.as_str()),
                    Value::from(filename.as_str()),
                    Value::from(*lineno),
                    Value::from(*colno),
                    error.clone(),
                ],
                _ => Vec::new(),
            }
        } else {
            vec![Value::Object(wrapper.clone())]
        };
        // Step 4: `[LegacyTreatNonObjectAsNull]` callbacks that are not
        // callable return undefined.
        let host = Rc::clone(&self.host);
        let function = Value::Object(callback);
        let result = host.run_callback(self.realm, |realm| {
            if realm.is_callable(&function) {
                realm.call(&function, this, &args)
            } else {
                Ok(Value::Undefined)
            }
        });
        let value = match result {
            Ok(value) => value,
            Err(thrown) => return self.report(&thrown),
        };
        // Step 5: process the return value.
        if before_unload {
            // OnBeforeUnloadEventHandler returns `DOMString?`.
            if value.is_nullish() {
                return CallOutcome::Completed;
            }
            let text = match dom_string(self.realm, &value) {
                Ok(text) => text,
                Err(thrown) => return self.report(&thrown),
            };
            self.data.core.borrow_mut().prevent_default();
            if let Fields::BeforeUnload { return_value } = &mut *self.data.fields.borrow_mut()
                && return_value.is_empty()
            {
                *return_value = text;
            }
        } else if special {
            if matches!(value, Value::Bool(true)) {
                self.data.core.borrow_mut().prevent_default();
            }
        } else if matches!(value, Value::Bool(false)) {
            self.data.core.borrow_mut().prevent_default();
        }
        CallOutcome::Completed
    }
}

impl DispatchHost<Object> for RealmDispatch<'_> {
    fn get_the_parent(&mut self, target: EventTarget, event: &Event) -> Option<EventTarget> {
        match target {
            // DOM §4.5: the realm's document is its Window's active
            // document; the documents script creates have no browsing
            // context, so their events stop at the document.
            EventTarget::Node(node) => with_doc(self.realm, |doc| {
                node_get_the_parent(doc, node, event, node == doc.root())
            })
            .ok()
            .flatten(),
            EventTarget::Window | EventTarget::Object(_) => None,
        }
    }

    fn listeners(&mut self, target: EventTarget) -> Vec<Rc<Listener<Object>>> {
        // A failure here (the page is busy) only leaves content attributes
        // inactive for this dispatch.
        if handlers::ensure_handlers(self.realm, target).is_err() {
            tracing::debug!("event handler content attributes unavailable");
        }
        self.host.bindings.listeners.borrow().listeners(target)
    }

    fn remove_listener(&mut self, target: EventTarget, listener: &Rc<Listener<Object>>) {
        self.host
            .bindings
            .listeners
            .borrow_mut()
            .remove_listener(target, listener);
        forget_if_unused(&self.host, target);
    }

    fn call(&mut self, listener: &Listener<Object>, event: &mut Event) -> CallOutcome {
        let Some(current) = event.current_target() else {
            return CallOutcome::Completed;
        };
        let wrapper = match self.wrapper() {
            Ok(wrapper) => wrapper,
            Err(thrown) => return self.report(&thrown),
        };
        let this = match target_value(self.realm, Some(&self.data), current) {
            Ok(this) => this,
            Err(thrown) => return self.report(&thrown),
        };
        // The event's state lives in its wrapper for the call.
        mem::swap(event, &mut *self.data.core.borrow_mut());
        // DOM §2.9 "inner invoke" step 2.8: the Window's current event.
        let previous = self
            .host
            .bindings
            .events
            .current_event
            .replace(Some(wrapper.clone()));
        let outcome = if listener.is_event_handler() {
            self.call_handler(current, listener.type_(), &this, &wrapper)
        } else {
            self.call_listener(&listener.callback(), &this, &wrapper)
        };
        // Step 2.13.
        *self.host.bindings.events.current_event.borrow_mut() = previous;
        mem::swap(event, &mut *self.data.core.borrow_mut());
        outcome
    }

    /// HTML §4.6.4: `a` and `area` elements (and SVG `a` elements) with an
    /// `href` have activation behaviour, whether or not it parses as a URL
    /// ("follow the hyperlink" then does nothing). Only the node itself is
    /// looked at: the dispatch asks for every node of the event path.
    fn has_activation_behavior(&mut self, target: EventTarget) -> bool {
        let EventTarget::Node(node) = target else {
            return false;
        };
        with_doc(self.realm, |doc| {
            doc.element(node).is_some_and(|e| match e.name.ns {
                Namespace::Html => {
                    (e.local_name() == &atoms::A || e.local_name() == &atoms::AREA)
                        && e.has_attr(&atoms::HREF)
                }
                Namespace::Svg => {
                    e.local_name() == &atoms::A
                        && (e.has_attr(&atoms::HREF)
                            || e.get_attr_ns(&Namespace::XLink, &atoms::HREF).is_some())
                }
                _ => false,
            })
        })
        .unwrap_or(false)
    }

    /// HTML §4.6.4 "follow the hyperlink", left to the engine: record the
    /// hyperlink, its URL, and the activating event's button and modifier
    /// keys. Nothing is recorded when the link cannot navigate (HTML §7.4
    /// "cannot navigate": its node document is not fully active, or it is
    /// an `area` element that is not connected), when its URL does not
    /// parse (step 4), or while the document's unload counter is raised
    /// (HTML §7.4.2.2 "navigate": the listeners of `beforeunload`,
    /// `pagehide` and `unload` cannot start a navigation).
    fn activation_behavior(&mut self, target: EventTarget, event: &mut Event) {
        let EventTarget::Node(node) = target else {
            return;
        };
        if self.host.bindings.events.unload_counter.get() > 0 {
            return;
        }
        let found = with_page(self.realm, |page| {
            let can_navigate = in_active_document(&page.doc, node)
                && (page.doc.is_connected(node)
                    || page.doc.element(node).is_some_and(|e| {
                        e.local_name() != &atoms::AREA || e.name.ns != Namespace::Html
                    }));
            page.link_for(node)
                .filter(|(link, _)| *link == node && can_navigate)
                .map(|(link, url)| {
                    let navigates = super::super::navigation::starts_navigation(page, &url);
                    (link, url, navigates)
                })
        });
        let Ok(Some((link, url, navigates))) = found else {
            return;
        };
        let (button, modifiers) = self
            .data
            .fields
            .borrow()
            .mouse()
            .map_or((0, Default::default()), |m| {
                (m.button, m.modifiers.to_keys())
            });
        super::record_link_activation(
            &self.host,
            LinkActivation {
                link,
                url,
                button,
                modifiers,
                user_activated: event.is_trusted(),
                gesture: event.is_trusted() || super::has_transient_activation(&self.host),
                navigates,
            },
        );
        // A later navigation replaces an earlier one a script requested,
        // if it is a navigation to another document: the listener of
        // `<a href="#" onclick="location.href = '/next'">` still navigates.
        if navigates {
            super::super::navigation::cancel_request(&self.host);
        }
    }
}

// ----- window.event -----

/// The `this` of a Window attribute: the global object (or
/// `null`/`undefined`, which stand for it).
fn check_window(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    let ok = match args.this {
        Value::Undefined | Value::Null => true,
        Value::Object(o) => *o == realm.global(),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// DOM §2.3 `window.event`: the Window's current event, or undefined.
fn get_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    check_window(realm, args)?;
    let host = host(realm)?;
    let current = host.bindings.events.current_event.borrow().clone();
    Ok(current.map_or(Value::Undefined, Value::Object))
}

/// `[Replaceable]`: assigning `window.event` replaces the accessor with a
/// data property.
fn set_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    check_window(realm, args)?;
    require_args(realm, args, 1, "event")?;
    let global = realm.global();
    realm.define_property(
        &global,
        "event",
        PropertyDef::Data {
            value: args.arg(0).clone(),
            writable: true,
            enumerable: true,
            configurable: true,
        },
    )?;
    Ok(Value::Undefined)
}

/// Define `window.event` (an attribute of the `[Global]` Window, so an
/// own property of the global object).
pub(super) fn install_window_event(realm: &mut dyn Realm) -> Result<(), Throw> {
    let global = realm.global();
    realm.define_property(
        &global,
        "event",
        PropertyDef::Accessor {
            get: Some(get_event),
            set: Some(set_event),
            enumerable: true,
            configurable: true,
        },
    )
}
