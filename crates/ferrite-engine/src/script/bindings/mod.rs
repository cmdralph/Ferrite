//! The DOM and Web API bindings: WebIDL interfaces implemented with the
//! engine-neutral [`Realm`] contract (never a JavaScript engine's own
//! types), reaching the page through the realm's [`ScriptHost`].
//!
//! Layout: one module per area, each with an `install` function that
//! defines its interfaces (WebIDL §3.7) and, where an area adds members to
//! another area's interfaces (mixins, `GlobalEventHandlers`), a later
//! install step that adds them with [`define_members`]. [`install`] runs
//! them in dependency order (parents before children).
//!
//! Rules every binding follows:
//! - Convert arguments with [`webidl`] in declaration order before acting.
//! - Reach the document only through [`with_doc`]/[`with_page`], which
//!   borrow the page for the closure's duration; never call into
//!   JavaScript inside them (the [`crate::page::PageRef`] invariant).
//! - DOM algorithm errors become `DOMException`s
//!   ([`dom_exception::throw_dom_error`]); never panic on script input.

pub(crate) mod blob;
pub(crate) mod body;
pub(crate) mod collections;
pub(crate) mod console;
pub(crate) mod cssom;
pub(crate) mod dom_exception;
pub(crate) mod element;
pub(crate) mod encoding;
pub(crate) mod events;
pub(crate) mod fetch;
pub(crate) mod form_data;
pub(crate) mod geometry;
pub(crate) mod html_elements;
pub(crate) mod interaction;
pub(crate) mod iterable;
pub(crate) mod mutation_observer;
pub(crate) mod navigation;
pub(crate) mod node;
pub(crate) mod storage;
pub(crate) mod structured_clone;
pub(crate) mod url;
pub(crate) mod webidl;
pub(crate) mod window;
pub(crate) mod wrap;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferrite_css::query::SelectorCache;
use ferrite_dom::events::ListenerRegistry;
use ferrite_dom::{Atom, Document, NodeId};
use ferrite_script::{
    AttributeDef, ErrorKind, MethodDef, Object, PropertyDef, Realm, Throw, Value,
};

use super::ScriptHost;
use super::event_loop::EventLoop;
use crate::page::Page;

/// A timer or animation frame callback (HTML §8.6 `TimerHandler`, §8.10
/// `FrameRequestCallback`) and the arguments to call it with.
#[derive(Clone, Debug)]
pub(crate) struct Callback {
    /// A function, or (timers only) a string of code to compile.
    pub handler: Value,
    pub args: Vec<Value>,
}

/// A queued task (HTML §8.1.7.1): host code run with the realm.
pub(crate) type Task = Box<dyn FnOnce(&mut dyn Realm, &Rc<ScriptHost>)>;

/// Per-realm binding state, owned by the [`ScriptHost`]. Each field is
/// borrowed only briefly and never across a call into JavaScript.
pub(crate) struct State {
    /// Node wrappers by node, created on first use and kept for the
    /// realm's lifetime so identity and expando properties hold
    /// (ARCHITECTURE.md §6a).
    pub wrappers: RefCell<HashMap<NodeId, Object>>,
    /// Event listeners of every event target in the realm, keyed by
    /// target (DOM §2.6). Callbacks are JavaScript objects.
    pub listeners: RefCell<ListenerRegistry<Object>>,
    /// Parsed selectors for `querySelector*`, `matches` and `closest`.
    pub selectors: RefCell<SelectorCache>,
    /// Tasks, timers and animation frame callbacks (HTML §8.1.7).
    pub event_loop: RefCell<EventLoop<Callback, Task>>,
    /// Each area's own state, defined (and only touched) by its module.
    pub node: node::NodeState,
    pub collections: collections::CollectionsState,
    pub element: element::ElementState,
    pub html: html_elements::HtmlState,
    pub events: events::EventsState,
    pub window: window::WindowState,
    pub console: console::ConsoleState,
    pub interaction: interaction::InteractionState,
    pub body: body::BodyState,
    pub fetch: fetch::FetchState,
    pub mutation_observer: mutation_observer::MutationObserverState,
    pub geometry: geometry::GeometryState,
    pub navigation: navigation::NavigationState,
    pub storage: storage::StorageState,
    pub cssom: cssom::CssomState,
}

impl State {
    pub(crate) fn new(event_loop: EventLoop<Callback, Task>) -> Self {
        Self {
            wrappers: RefCell::new(HashMap::new()),
            listeners: RefCell::new(ListenerRegistry::new()),
            selectors: RefCell::new(SelectorCache::default()),
            event_loop: RefCell::new(event_loop),
            node: node::NodeState::default(),
            collections: collections::CollectionsState::default(),
            element: element::ElementState::default(),
            html: html_elements::HtmlState::default(),
            events: events::EventsState::default(),
            window: window::WindowState::default(),
            console: console::ConsoleState::default(),
            interaction: interaction::InteractionState::default(),
            body: body::BodyState::default(),
            fetch: fetch::FetchState::default(),
            mutation_observer: mutation_observer::MutationObserverState::default(),
            geometry: geometry::GeometryState::default(),
            navigation: navigation::NavigationState::default(),
            storage: storage::StorageState::default(),
            cssom: cssom::CssomState::default(),
        }
    }
}

/// Define every interface and global property of a document realm.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    dom_exception::install(realm)?;
    events::install(realm)?;
    node::install(realm)?;
    collections::install(realm)?;
    element::install(realm)?;
    html_elements::install(realm)?;
    window::install(realm)?;
    console::install(realm)?;
    // Members that several areas' interfaces share, added once all the
    // interfaces exist.
    element::install_mixins(realm)?;
    events::install_event_handlers(realm)?;
    interaction::install(realm)?;
    body::install(realm)?;
    fetch::install(realm)?;
    mutation_observer::install(realm)?;
    geometry::install(realm)?;
    navigation::install(realm)?;
    structured_clone::install(realm)?;
    storage::install(realm)?;
    cssom::install(realm)?;
    // The named properties object (`window.someId`) between
    // `Window.prototype` and `EventTarget.prototype` (WebIDL §3.7.4).
    node::install_window_named_properties(realm)?;
    Ok(())
}

/// The [`ScriptHost`] of `realm` (TypeError if the realm is not a
/// document realm, which only a backend bug could cause).
pub(crate) fn host(realm: &mut dyn Realm) -> Result<Rc<ScriptHost>, Throw> {
    match ScriptHost::from_realm(realm) {
        Some(host) => Ok(host),
        None => Err(realm.new_error(ErrorKind::TypeError, "No document for this realm.")),
    }
}

/// Run `f` on the document. Throws (rather than panicking) if the page is
/// already borrowed, which the [`crate::page::PageRef`] invariant rules out.
pub(crate) fn with_doc<R>(
    realm: &mut dyn Realm,
    f: impl FnOnce(&mut Document) -> R,
) -> Result<R, Throw> {
    with_page(realm, |page| f(&mut page.doc))
}

/// Run `f` on the page (layout queries, loading). Same rules as
/// [`with_doc`].
pub(crate) fn with_page<R>(
    realm: &mut dyn Realm,
    f: impl FnOnce(&mut Page) -> R,
) -> Result<R, Throw> {
    let host = host(realm)?;
    let Some(mut page) = host.page().try_borrow_mut() else {
        return Err(realm.new_error(ErrorKind::TypeError, "The document is busy."));
    };
    let result = f(&mut page);
    // A mutation observer microtask may be due (it cannot be queued while
    // the page is borrowed).
    let observers_due = page.doc.observer_attention();
    drop(page);
    if observers_due {
        mutation_observer::flush(realm, &host);
    }
    Ok(result)
}

/// The attribute change steps of every area for attribute `local` (no
/// namespace) of `element`, which script just set, changed or removed:
/// event handler content attributes (HTML §8.1.8.1), form control and
/// option state and the nonce slot ([`html_elements::attribute_changed`]),
/// and the element's cached `Attr`. Every binding that changes attributes
/// calls this afterwards.
pub(crate) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &Atom,
) -> Result<(), Throw> {
    events::attribute_changed(realm, element, local)?;
    html_elements::attribute_changed(realm, element, local)?;
    element::sync_attr(realm, element, local)
}

/// Run the post-connection steps for nodes a binding just inserted (DOM
/// §4.2.3 "insert"; HTML §4.12.1.1: a script element that becomes
/// connected is prepared then, so an inline script inserted by
/// `appendChild` runs before `appendChild` returns). Every binding that
/// inserts nodes calls this once afterwards with the inserted nodes (a
/// fragment's former children), whether or not they contain scripts.
pub(crate) fn post_insert(realm: &mut dyn Realm, nodes: &[NodeId]) -> Result<(), Throw> {
    let host = host(realm)?;
    // The insertion steps of the inserted nodes run before any script
    // they bring (the post-connection steps), which run in any case.
    let inserted = html_elements::inserted(realm, nodes);
    super::loading::post_insert(realm, &host, nodes);
    inserted
}

/// Add operations and attributes to an already defined interface's
/// prototype, as WebIDL §3.7.3 would have (mixins and partial interfaces
/// defined by another area: `ParentNode`, `GlobalEventHandlers`, …).
pub(crate) fn define_members(
    realm: &mut dyn Realm,
    interface: &str,
    methods: &[MethodDef],
    attributes: &[AttributeDef],
) -> Result<(), Throw> {
    let Some(proto) = realm.interface_prototype(interface) else {
        let message = format!("Unknown interface '{interface}'.");
        return Err(realm.new_error(ErrorKind::TypeError, &message));
    };
    for m in methods {
        let f = realm.new_function(m.name, m.length, m.f, None);
        realm.define_property(
            &proto,
            m.name,
            PropertyDef::Data {
                value: Value::Object(f),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    for a in attributes {
        realm.define_property(
            &proto,
            a.name,
            PropertyDef::Accessor {
                get: Some(a.get),
                set: a.set,
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    Ok(())
}
