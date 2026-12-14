//! Navigation: `Location` (HTML §7.2.4), `History` (§7.2.5) and the
//! events of §7.4 (`popstate`, `hashchange`), as the document's script
//! sees them.
//!
//! **Shared session history.** The engine owns the tab's session history
//! and shares it with the realm ([`attach`], a [`HistoryHandle`]; both
//! live on the tab thread), so `history.pushState()`, `history.length`,
//! `history.state`, `location.hash = …` and `document.URL` are right on
//! the next line of script. What only the engine can do, it does after the
//! script returns (`Engine::apply_navigation_requests`): tell the UI the
//! URL and history changed (one notification however many calls ran), and
//! carry out cross-document navigations, reloads and traversals.
//!
//! **Requests.** `location.href = …`, `assign`, `replace`, `reload` and
//! `history.go()` do not act on their own: they record a [`NavigationRequest`]. The
//! last request wins over earlier ones and over an earlier hyperlink
//! activation that navigates to another document ([`cancel_request`] is the
//! other half), like a later navigation cancels an earlier one; a link to a
//! fragment of the document or a `javascript:` URL cancels nothing and is
//! not cancelled (the engine follows it first, then carries out the
//! request); consecutive traversals add up
//! (`back(); back()` goes back two entries). A script navigation is
//! ignored while the document's unload counter is raised (HTML §7.4.2.2
//! "navigate"). `history.go(n)` and friends are requests too (HTML §7.2.5
//! "go" queues the traversal on the history traversal task source; the
//! engine performs it as soon as the calling script and its microtasks
//! are done, which keeps "the last call wins" in call order, as browsers
//! do), so `history.length` and `location` are unchanged until then.
//!
//! **Same-document steps.** Fragment navigations and traversals between
//! entries of one document run HTML §7.4.6.3 "update document for history
//! step application" ([`update_document`]): `popstate` at the Window with
//! the entry's state, then a task for `hashchange` if the fragments
//! differ. `pushState()` and `replaceState()` fire neither.
//!
//! Not provided: `Location.ancestorOrigins` (a `DOMStringList`, which does
//! not exist yet; the attribute is left undefined, which feature
//! detection sees), the `Navigation` API, and `javascript:` URLs
//! (navigating to one is a compatibility note, as for links).

mod history;
mod location;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::Duration;

use ferrite_dom::events::EventTarget;
use ferrite_gfx::Point;
use ferrite_script::{AttributeDef, CallArgs, ErrorKind, Object, PropertyDef, Realm, Throw, Value};
use url::Url;

use super::dom_exception::dom_exception;
use super::events::{self, EventInit, Flags};
use super::geometry;
use super::interaction::fire_event;
use super::structured_clone;
use super::wrap::{node_object, this_node};
use super::{Task, define_members, host, window, with_doc, with_page};
use crate::history::{HistoryEntry, HistoryHandle, display_title, equal_except_fragment};
use crate::page::{DocKind, Indicated};
use crate::script::event_loop::TaskSource;
use crate::script::{ConsoleLevel, DocumentReadyState, ScriptHost};

/// `pushState()` and `replaceState()` calls allowed per
/// [`STATE_CALL_WINDOW`]; further calls are ignored (Chrome throttles the
/// same way, so a loop cannot flood the session history or the UI).
const MAX_STATE_CALLS: usize = 200;
const STATE_CALL_WINDOW: Duration = Duration::from_secs(10);

/// The most traversal steps `history.go()` calls may add up to.
const MAX_TRAVERSAL: isize = 1_000_000;

/// A cross-document navigation or traversal a script asked for, carried out
/// by the engine once the script returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavigationRequest {
    /// Navigate to `url` (a different document, not a fragment of this
    /// one), replacing the current entry if `replace`.
    Navigate { url: Url, replace: bool },
    /// Reload the current entry (`location.reload()`, `history.go(0)`).
    Reload,
    /// Traverse the session history by this many entries.
    Traverse(isize),
}

/// What script did that only the engine can finish, taken by
/// [`take_pending`].
#[derive(Debug, Default)]
pub(crate) struct Pending {
    pub request: Option<NavigationRequest>,
    /// The URL or the session history changed (`pushState`, a fragment
    /// navigation): the UI has to be told, once.
    pub committed: bool,
    /// A fragment navigation scrolled (HTML §7.4.2.3.3): a scroll position
    /// still waiting to be restored is void.
    pub scrolled_to_fragment: bool,
    /// ... but the fragment named nothing (yet) and the document is still
    /// being parsed (its ready state was "loading" at the call): the engine
    /// tries again after the next layouts.
    pub fragment_unresolved: bool,
    /// The request came from a listener of a trusted input event (a user
    /// gesture).
    pub activated: bool,
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct NavigationState {
    /// The tab's session history (set by [`attach`]).
    history: RefCell<Option<HistoryHandle>>,
    /// The realm's one `Location` object and `History` object.
    location: RefCell<Option<Object>>,
    history_object: RefCell<Option<Object>>,
    pending: RefCell<Pending>,
    /// `history.state` for the entry with this serial, deserialized once
    /// so `history.state === history.state`.
    state_cache: RefCell<Option<(u64, Value)>>,
    /// When the recent `pushState`/`replaceState` calls were made.
    state_calls: RefCell<VecDeque<std::time::Instant>>,
    /// The throttling warning was logged for the current flood.
    throttled: Cell<bool>,
    /// The `load` event is being fired: the document is not yet "completely
    /// loaded" (HTML §7.4.1).
    in_load_event: Cell<bool>,
}

/// Give the document its session history. The engine calls this when it
/// creates the document's realm.
pub(crate) fn attach(host: &ScriptHost, history: HistoryHandle) {
    *host.bindings.navigation.history.borrow_mut() = Some(history);
}

/// Whether following the hyperlink to `url` starts a navigation to another
/// document: not for a `javascript:` URL (which is not supported, and
/// `void(0)` does not navigate anyway) and not for a fragment of this
/// document (HTML §7.4.2.2 "navigate": a fragment navigation does not
/// replace a navigation that is going on).
pub(crate) fn starts_navigation(page: &crate::page::Page, url: &Url) -> bool {
    url.scheme() != "javascript"
        && !(url.fragment().is_some()
            && page.kind != DocKind::Error
            && equal_except_fragment(url, &page.url))
}

/// Forget the navigation the script requested (an hyperlink activated
/// later that navigates replaces it).
pub(crate) fn cancel_request(host: &ScriptHost) {
    host.bindings.navigation.pending.borrow_mut().request = None;
}

/// Whether script left something for the engine: a navigation request, a
/// change to tell the UI about, or a hyperlink activation. The engine takes
/// another event loop turn for it (so a listener that keeps asking for
/// traversals cannot recurse the engine's stack: each round is one turn).
pub(crate) fn has_pending(host: &ScriptHost) -> bool {
    let pending = host.bindings.navigation.pending.borrow();
    pending.request.is_some() || pending.committed || events::has_link_activation(host)
}

/// Marks the `load` event as being fired until dropped (HTML §7.4.1
/// "completely loaded" is after the event).
pub(crate) struct LoadEvent<'a>(&'a ScriptHost);

impl Drop for LoadEvent<'_> {
    fn drop(&mut self) {
        self.0.bindings.navigation.in_load_event.set(false);
    }
}

pub(crate) fn during_load_event(host: &ScriptHost) -> LoadEvent<'_> {
    host.bindings.navigation.in_load_event.set(true);
    LoadEvent(host)
}

/// Take what script left for the engine.
pub(crate) fn take_pending(host: &ScriptHost) -> Pending {
    std::mem::take(&mut *host.bindings.navigation.pending.borrow_mut())
}

/// Record `request`: it replaces the earlier request (consecutive
/// traversals add up) and any hyperlink activation not followed yet that
/// navigates.
fn request(realm: &dyn Realm, host: &ScriptHost, request: NavigationRequest) {
    let activated = events::handling_user_input_event(realm, host);
    {
        let mut pending = host.bindings.navigation.pending.borrow_mut();
        pending.activated = activated;
        pending.request = match (pending.request.take(), request) {
            (Some(NavigationRequest::Traverse(a)), NavigationRequest::Traverse(b)) => {
                Some(NavigationRequest::Traverse(
                    a.saturating_add(b).clamp(-MAX_TRAVERSAL, MAX_TRAVERSAL),
                ))
            }
            (_, request) => Some(request),
        };
    }
    events::cancel_navigating_link_activation(host);
}

fn mark_committed(host: &ScriptHost) {
    host.bindings.navigation.pending.borrow_mut().committed = true;
}

/// The session history of the realm's document.
fn history_handle(realm: &mut dyn Realm) -> Result<HistoryHandle, Throw> {
    let host = host(realm)?;
    let handle = host.bindings.navigation.history.borrow().clone();
    match handle {
        Some(handle) => Ok(handle),
        None => Err(dom_exception(
            realm,
            "SecurityError",
            "The document has no session history.",
        )),
    }
}

/// HTML §7.4.1.1 "save persisted state" of the current entry, which is
/// about to be left or replaced: the root scroll position as script sees it
/// (which the engine may not have taken over yet). Returns the position.
fn save_scroll_position(host: &ScriptHost, history: &HistoryHandle) -> Point {
    let view = host.bindings.window.view.get();
    let position = Point::new(view.scroll_x as f32, view.scroll_y as f32);
    if let Some(mut entry) = history.current_mut() {
        entry.scroll = position;
    }
    position
}

/// `history.state`: the current entry's state, deserialized into the realm
/// once per entry version (HTML §7.2.5 "state": the history object's
/// state is restored from the entry when the entry changes).
fn current_state(realm: &mut dyn Realm, host: &ScriptHost) -> Result<Value, Throw> {
    let Some(history) = host.bindings.navigation.history.borrow().clone() else {
        return Ok(Value::Null);
    };
    let (serial, state) = match history.current() {
        Some(entry) => (entry.serial, entry.state.clone()),
        None => return Ok(Value::Null),
    };
    if let Some((cached, value)) = &*host.bindings.navigation.state_cache.borrow()
        && *cached == serial
    {
        return Ok(value.clone());
    }
    let value = match state {
        Some(state) => structured_clone::deserialize(realm, &state)?,
        None => Value::Null,
    };
    *host.bindings.navigation.state_cache.borrow_mut() = Some((serial, value.clone()));
    Ok(value)
}

fn forget_state(host: &ScriptHost) {
    host.bindings.navigation.state_cache.borrow_mut().take();
}

/// Whether `pushState`, `replaceState`, a fragment navigation or a
/// traversal a script asks for may happen now (HTML §7.2.5 "shared history
/// push/replace state steps" step 3 allows throttling): at most
/// [`MAX_STATE_CALLS`] per [`STATE_CALL_WINDOW`] of the document's clock.
/// The first call refused in a flood logs a warning.
fn state_call_allowed(host: &ScriptHost) -> bool {
    let state = &host.bindings.navigation;
    let now = window::now(host);
    let mut calls = state.state_calls.borrow_mut();
    while calls
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) >= STATE_CALL_WINDOW)
    {
        calls.pop_front();
    }
    if calls.len() >= MAX_STATE_CALLS {
        drop(calls);
        if !state.throttled.replace(true) {
            host.console_message(
                ConsoleLevel::Warn,
                "Throttling navigation to prevent the browser from hanging: too many \
                 history.pushState() or history.replaceState() calls.",
            );
        }
        return false;
    }
    calls.push_back(now);
    state.throttled.set(false);
    true
}

/// HTML §7.4.2.2 "navigate" for a navigation a script started to `url`
/// (a URL it parsed against the document base URL): a fragment navigation
/// of this document happens at once, anything else becomes a [`NavigationRequest`].
/// `replace`: the navigation replaces the current entry (`location.replace`);
/// it also does when `url` is the document's URL or the document has not
/// finished loading (HTML §7.2.4 "Location-object navigate").
pub(super) fn navigate(realm: &mut dyn Realm, url: Url, replace: bool) -> Result<(), Throw> {
    let host = host(realm)?;
    if events::unloading(&host) {
        return Ok(());
    }
    let (current, ready, error_page) = with_page(realm, |page| {
        (
            page.url.clone(),
            page.ready_state(),
            page.kind == DocKind::Error,
        )
    })?;
    // HTML §7.2.4 "Location-object navigate": a document that is not
    // completely loaded replaces its entry unless the navigation comes
    // from user activation (here: the listener of a trusted input event).
    let loaded =
        ready == DocumentReadyState::Complete && !host.bindings.navigation.in_load_event.get();
    let activated = events::handling_user_input_event(realm, &host);
    let replace = replace || (!loaded && !activated) || url == current;
    if url.fragment().is_some() && !error_page && equal_except_fragment(&url, &current) {
        return navigate_to_fragment(realm, &host, url, replace);
    }
    request(realm, &host, NavigationRequest::Navigate { url, replace });
    Ok(())
}

/// HTML §7.4.2.3.3 "navigate to a fragment": the document's URL and the
/// session history change now, "update document for history step
/// application" fires `popstate` and queues `hashchange`, and the document
/// scrolls to the fragment; the engine tells the UI afterwards.
fn navigate_to_fragment(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    url: Url,
    replace: bool,
) -> Result<(), Throw> {
    if !state_call_allowed(host) {
        return Ok(());
    }
    let history = history_handle(realm)?;
    let scroll = save_scroll_position(host, &history);
    let (old, title, doc_id) = with_page(realm, |page| {
        let old = page.url.clone();
        page.set_url(url.clone());
        (old, display_title(page), page.id)
    })?;
    let mut entry = HistoryEntry::new(url.clone(), title, scroll, doc_id);
    if let Some(current) = history.current() {
        entry.scroll_restoration = current.scroll_restoration;
    }
    if replace {
        history.replace(entry);
    } else {
        history.push(entry);
    }
    {
        let mut pending = host.bindings.navigation.pending.borrow_mut();
        pending.committed = true;
        pending.scrolled_to_fragment = true;
    }
    update_document(realm, host, &old, &url);
    scroll_to_fragment(realm)
}

/// HTML §7.4.6.4 "scroll to the fragment" of the document's URL (a
/// `popstate` listener may have changed it again): `:target` becomes the
/// indicated element, which scrolls into view (the top of the document if
/// the fragment means that).
fn scroll_to_fragment(realm: &mut dyn Realm) -> Result<(), Throw> {
    let (indicated, parsing) = with_page(realm, |page| {
        let indicated = page.indicated_part(page.url.fragment().unwrap_or(""));
        page.set_target(match indicated {
            Indicated::Element(node) => Some(node),
            Indicated::Top | Indicated::Nothing => None,
        });
        (indicated, page.ready_state() == DocumentReadyState::Loading)
    })?;
    match indicated {
        Indicated::Element(node) => geometry::scroll_element_into_view(realm, node),
        Indicated::Top => geometry::scroll_to_top(realm),
        Indicated::Nothing => {
            // HTML §7.4.6.4 "try to scroll to the fragment" keeps trying
            // only while the document is still being parsed: a loaded
            // document is looked at once, so an element that appears later
            // does not move the page. (Decided here, where the parser
            // state at the time of the call is known; the engine's hook
            // runs after the script, perhaps after the parser finished.)
            host(realm)?
                .bindings
                .navigation
                .pending
                .borrow_mut()
                .fragment_unresolved = parsing;
            Ok(())
        }
    }
}

/// HTML §7.4.6.3 "update document for history step application", for a
/// step within the document whose URL went from `old` to `new` and whose
/// current entry just changed: restore the history object's state, fire
/// `popstate` at the Window with it, and, if the fragments differ, queue a
/// task on the DOM manipulation task source that fires `hashchange`.
/// (Restoring the scroll position is the engine's job.)
pub(crate) fn update_document(realm: &mut dyn Realm, host: &ScriptHost, old: &Url, new: &Url) {
    forget_state(host);
    let state = match current_state(realm, host) {
        Ok(state) => state,
        Err(thrown) => {
            let report = realm.error_report(&thrown);
            tracing::warn!(message = %report.message, "restoring history.state failed");
            Value::Null
        }
    };
    let flags = Flags {
        bubbles: true,
        ..Flags::default()
    };
    fire_event(
        realm,
        host,
        EventTarget::Window,
        "popstate",
        flags,
        EventInit::PopStateEvent {
            state,
            has_ua_visual_transition: false,
        },
    );
    if old.fragment() != new.fragment() {
        let (old_url, new_url) = (old.to_string(), new.to_string());
        let task: Task = Box::new(move |realm, host| {
            fire_event(
                realm,
                host,
                EventTarget::Window,
                "hashchange",
                flags,
                EventInit::HashChangeEvent { old_url, new_url },
            );
        });
        host.bindings
            .event_loop
            .borrow_mut()
            .queue_task(TaskSource::DomManipulation, task);
    }
}

/// Request a reload of the document (HTML §7.2.4 "reload").
fn request_reload(realm: &dyn Realm, host: &ScriptHost) {
    if !events::unloading(host) {
        request(realm, host, NavigationRequest::Reload);
    }
}

// ----------------------------------------------------------------------
// Installation
// ----------------------------------------------------------------------

/// Define `Location` and `History`, the realm's one object of each, and
/// the `location` and `history` attributes of `Window` and (for
/// `location`) `Document`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&location::LOCATION)?;
    realm.define_interface(&history::HISTORY)?;
    let host = host(realm)?;
    *host.bindings.navigation.location.borrow_mut() = Some(location::new_object(realm)?);
    *host.bindings.navigation.history_object.borrow_mut() = Some(history::new_object(realm)?);

    window::define_window_members(
        realm,
        &[],
        &[
            window::unforgeable_forwarding("location", window_location, set_window_location),
            window::readonly("history", window_history),
        ],
    )?;

    // `[PutForwards=href, LegacyUnforgeable] readonly attribute Location?
    // location` of `Document`: own and non-configurable on the document of
    // this realm; on the prototype for the documents without a browsing
    // context, whose `location` is null.
    define_members(
        realm,
        "Document",
        &[],
        &[AttributeDef {
            name: "location",
            get: document_location,
            set: Some(set_document_location),
        }],
    )?;
    let root = with_doc(realm, |doc| doc.root())?;
    let document = node_object(realm, root)?;
    realm.define_property(
        &document,
        "location",
        PropertyDef::Accessor {
            get: Some(document_location),
            set: Some(set_document_location),
            enumerable: true,
            configurable: false,
        },
    )?;
    Ok(())
}

fn location_object(realm: &mut dyn Realm) -> Result<Object, Throw> {
    let host = host(realm)?;
    let object = host.bindings.navigation.location.borrow().clone();
    object.ok_or_else(|| realm.new_error(ErrorKind::TypeError, "The realm has no location."))
}

/// `window.location`.
fn window_location(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    window::this_window(realm, args)?;
    Ok(Value::Object(location_object(realm)?))
}

/// `window.location = value` (`[PutForwards=href]`).
fn set_window_location(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    window::this_window(realm, args)?;
    location::set_href_steps(realm, args.arg(0))?;
    Ok(Value::Undefined)
}

/// The document `this` of a `Document` member (TypeError otherwise) and
/// whether it is the realm's own document, the one with a browsing
/// context.
fn this_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<bool, Throw> {
    let node = this_node(realm, args)?;
    let (is_document, own) = with_doc(realm, |doc| (doc.is_document(node), node == doc.root()))?;
    if is_document {
        Ok(own)
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// `document.location`: the Window's location, or null for a document
/// without a browsing context.
fn document_location(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    if this_document(realm, args)? {
        Ok(Value::Object(location_object(realm)?))
    } else {
        Ok(Value::Null)
    }
}

/// `document.location = value` (`[PutForwards=href]`): forwards to the
/// `href` of the location, which a document without one cannot do (WebIDL
/// §3.7.7: TypeError when the forwarding target is not an object).
fn set_document_location(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    if !this_document(realm, args)? {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "The document has no location to forward to.",
        ));
    }
    location::set_href_steps(realm, args.arg(0))?;
    Ok(Value::Undefined)
}

/// `window.history`.
fn window_history(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    window::this_window(realm, args)?;
    let host = host(realm)?;
    let object = host.bindings.navigation.history_object.borrow().clone();
    match object {
        Some(object) => Ok(Value::Object(object)),
        None => Err(realm.new_error(ErrorKind::TypeError, "The realm has no history.")),
    }
}
