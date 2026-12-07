//! User interaction in the DOM: focus (HTML §6.6 "focus":
//! `HTMLElement.focus()`/`blur()`, `document.activeElement`,
//! `document.hasFocus()`), `HTMLElement.click()` (HTML "activation
//! behavior of elements"), and the engine's input turned into DOM events
//! (UI Events: mouse, wheel, keyboard and focus events) with their default
//! actions.
//!
//! - [`focus`]: the focused element of the document (its "focused area"),
//!   the focusing and unfocusing steps with their focus events, and the
//!   `:focus`/`:focus-within`/`:focus-visible` element states.
//! - [`input`]: the events the engine's input functions fire
//!   (`crate::engine`), and the per-document pointer state they need
//!   (hovered element, pressed buttons, click targets).
//!
//! Events are fired with [`fire_event`], which also cleans up after the
//! listeners ran (their DOM changes are applied and, when no script is
//! running, a microtask checkpoint is performed).
//!
//! Following a hyperlink needs the engine (it starts a navigation): the
//! activation behaviour of a hyperlink calls [`follow_hyperlink`], which
//! records the request, and the engine takes it with
//! [`take_hyperlink_activations`] after the dispatch.

pub(crate) mod focus;
pub(crate) mod input;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Namespace, NodeData, NodeId};
use ferrite_script::{AttributeDef, CallArgs, MethodDef, Object, Realm, Throw, Value};

use super::events::{self, EventInit, Flags};
use super::{define_members, host, with_doc, wrap};
use crate::messages::Modifiers;
use crate::script::ScriptHost;

/// Hyperlink activations kept for the engine between two looks; a script
/// calling `a.click()` in a loop only ever navigates to the last ones.
const MAX_PENDING_ACTIVATIONS: usize = 16;

/// A hyperlink whose activation behaviour asked to follow it (HTML §4.6.4
/// "follow the hyperlink"), waiting for the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HyperlinkActivation {
    /// The `a`, `area` or SVG `a` element.
    pub link: NodeId,
    /// The activation came from a trusted event (the user clicked), not
    /// from script (`click()`, `dispatchEvent`): HTML "user navigation
    /// involvement" is "activation".
    pub user_involved: bool,
}

/// The original `EventTarget.prototype.dispatchEvent` and the
/// `PointerEvent` (or `MouseEvent`) interface object, captured before any
/// page script runs, for `click()`'s synthetic pointer event.
#[derive(Clone)]
struct SyntheticClick {
    dispatch: Object,
    constructor: Object,
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct InteractionState {
    // ----- focus ([`focus`]) -----
    /// HTML "focused area of the document": the focused element, `None`
    /// for the viewport.
    focused: Cell<Option<NodeId>>,
    /// The elements that have `FOCUS_WITHIN` set (the focused element and
    /// its ancestors when it was focused), innermost first.
    focus_chain: RefCell<Vec<NodeId>>,
    /// The focused element has `FOCUS_VISIBLE` set (`:focus-visible`).
    focus_visible: Cell<bool>,
    /// Nested runs of the focus update steps (focus event listeners that
    /// move the focus again).
    focus_depth: Cell<u32>,
    /// HTML "locked for focus": elements whose `focus()` is running.
    locked_for_focus: RefCell<HashSet<NodeId>>,
    /// The last user interaction was with a pointing device (the
    /// `:focus-visible` heuristic; keyboard input clears it).
    pointer_modality: Cell<bool>,

    // ----- click() -----
    /// HTML "click in progress flag" of each element whose `click()` is
    /// running.
    clicks_in_progress: RefCell<HashSet<NodeId>>,
    synthetic_click: RefCell<Option<SyntheticClick>>,
    /// Hyperlinks to follow, oldest first.
    activations: RefCell<VecDeque<HyperlinkActivation>>,

    // ----- pointer and keyboard ([`input`]) -----
    /// The element under the pointer (the target of the last mouse event).
    pointer_target: Cell<Option<NodeId>>,
    /// Its inclusive element ancestors, innermost first (`mouseenter` and
    /// `mouseleave` go to the part of the chain that changed).
    pointer_chain: RefCell<Vec<NodeId>>,
    /// UI Events `buttons`: the buttons held down.
    buttons: Cell<u16>,
    /// The `mousedown` target of each button (by UI Events `button`), for
    /// the `click` target.
    down_targets: RefCell<[Option<NodeId>; 5]>,
    /// The click count of the last `mousedown` (`detail` of `click`).
    click_count: Cell<u32>,
    /// The modifier keys of the last input event ("the current state of
    /// the key input device").
    modifiers: Cell<Modifiers>,
}

/// Add the interaction members to `HTMLElement`, `SVGElement` and
/// `Document`. Runs after every interface is defined.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    capture_synthetic_click(realm)?;
    define_members(
        realm,
        "HTMLElement",
        &[
            MethodDef {
                name: "focus",
                length: 0,
                f: focus::focus,
            },
            MethodDef {
                name: "blur",
                length: 0,
                f: focus::blur,
            },
            MethodDef {
                name: "click",
                length: 0,
                f: click,
            },
        ],
        &[],
    )?;
    // HTML §3.2.8 `HTMLOrSVGElement` (MathML Core adds it to
    // `MathMLElement` too).
    for interface in ["SVGElement", "MathMLElement"] {
        define_members(
            realm,
            interface,
            &[
                MethodDef {
                    name: "focus",
                    length: 0,
                    f: focus::focus,
                },
                MethodDef {
                    name: "blur",
                    length: 0,
                    f: focus::blur,
                },
            ],
            &[],
        )?;
    }
    define_members(
        realm,
        "Document",
        &[MethodDef {
            name: "hasFocus",
            length: 0,
            f: focus::has_focus,
        }],
        &[AttributeDef {
            name: "activeElement",
            get: focus::active_element,
            set: None,
        }],
    )
}

/// Keep the built-ins `click()` dispatches with, before page script can
/// replace them.
fn capture_synthetic_click(realm: &mut dyn Realm) -> Result<(), Throw> {
    let constructor = realm
        .interface_object("PointerEvent")
        .or_else(|| realm.interface_object("MouseEvent"));
    let dispatch = match realm.interface_prototype("EventTarget") {
        Some(proto) => match realm.get(&proto, "dispatchEvent")? {
            Value::Object(f) => Some(f),
            _ => None,
        },
        None => None,
    };
    let host = host(realm)?;
    if let (Some(constructor), Some(dispatch)) = (constructor, dispatch) {
        *host.bindings.interaction.synthetic_click.borrow_mut() = Some(SyntheticClick {
            dispatch,
            constructor,
        });
    }
    Ok(())
}

/// DOM §2.10 "fire an event" from engine or binding code
/// ([`events::fire`]), then clean up after the listeners: apply the DOM
/// changes they made and, when no script is running, perform a microtask
/// checkpoint (HTML §8.1.4.4 "clean up after running a callback"). While
/// the listeners run the host counts as running script, so scripts they
/// insert or events they cause do not check point in the middle.
///
/// Returns whether the event was not canceled, or `None` when it could not
/// be fired (logged; a backend or binding bug, not page script's).
pub(crate) fn fire_event(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    target: EventTarget,
    type_: &str,
    flags: Flags,
    init: EventInit,
) -> Option<bool> {
    host.depth.set(host.depth.get().saturating_add(1));
    let result = events::fire(realm, target, type_, flags, init);
    host.depth.set(host.depth.get().saturating_sub(1));
    let outcome = match result {
        Ok(not_canceled) => Some(not_canceled),
        Err(thrown) => {
            let report = realm.error_report(&thrown);
            tracing::warn!(event = type_, message = %report.message, "firing an event failed");
            None
        }
    };
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.apply_mutations();
    }
    if host.depth.get() == 0 {
        host.microtask_checkpoint(realm);
    }
    outcome
}

/// HTML §4.6.4 "follow the hyperlink" for `link`, requested by the
/// activation behaviour of an `a`, `area` or SVG `a` element (DOM §2.9
/// "dispatch": activation behaviour runs once the `click` event was not
/// canceled). `user_involved`: the click event was trusted. The engine
/// starts the navigation after the dispatch
/// ([`take_hyperlink_activations`]).
pub(crate) fn follow_hyperlink(
    realm: &mut dyn Realm,
    link: NodeId,
    user_involved: bool,
) -> Result<(), Throw> {
    let host = host(realm)?;
    let mut queue = host.bindings.interaction.activations.borrow_mut();
    if queue.len() >= MAX_PENDING_ACTIVATIONS {
        queue.pop_front();
    }
    queue.push_back(HyperlinkActivation {
        link,
        user_involved,
    });
    Ok(())
}

/// The hyperlinks to follow, oldest first (see [`follow_hyperlink`]).
pub(crate) fn take_hyperlink_activations(host: &ScriptHost) -> Vec<HyperlinkActivation> {
    host.bindings
        .interaction
        .activations
        .borrow_mut()
        .drain(..)
        .collect()
}

/// Whether `node` is a form control that is disabled (HTML §4.10.18.5
/// "enabling and disabling form controls": `button`, `fieldset`, `input`,
/// `select` and `textarea` that are "actually disabled"; `fieldset`
/// itself also when an ancestor `fieldset` disables it).
pub(crate) fn is_disabled_form_control(doc: &ferrite_dom::Document, node: NodeId) -> bool {
    use ferrite_dom::atoms;
    let Some(el) = doc.element(node) else {
        return false;
    };
    if el.name.ns != Namespace::Html {
        return false;
    }
    let local = el.local_name();
    if !(local == &atoms::BUTTON
        || local == &atoms::INPUT
        || local == &atoms::SELECT
        || local == &atoms::TEXTAREA
        || local == &atoms::FIELDSET)
    {
        return false;
    }
    if el.has_attr(&atoms::DISABLED) {
        return true;
    }
    // A descendant of a disabled `fieldset`, unless inside that
    // fieldset's first `legend` child.
    let mut child = node;
    for ancestor in doc.ancestors(node).skip(1) {
        if doc.is_html_element(ancestor, &atoms::FIELDSET)
            && doc
                .element(ancestor)
                .is_some_and(|f| f.has_attr(&atoms::DISABLED))
        {
            let first_legend = doc
                .element_children(ancestor)
                .find(|&c| doc.is_html_element(c, &atoms::LEGEND));
            if first_legend != Some(child) {
                return true;
            }
        }
        child = ancestor;
    }
    false
}

/// `this` as an element node (the methods live on `HTMLElement`,
/// `SVGElement` and `MathMLElement` prototypes): TypeError "Illegal
/// invocation" for any other value.
fn this_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    let node = wrap::this_node(realm, args)?;
    let is_element = with_doc(realm, |doc| {
        doc.get(node)
            .is_some_and(|n| matches!(n.data, NodeData::Element(_)))
    })?;
    if is_element {
        Ok(node)
    } else {
        Err(realm.new_error(ferrite_script::ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// `HTMLElement.click()` (HTML "activation behavior of elements": the
/// `click()` method steps): fire a synthetic pointer event named `click`
/// at the element, with the not trusted flag set, unless it is a disabled
/// form control or its click is already in progress.
fn click(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    // Step 1.
    if with_doc(realm, |doc| is_disabled_form_control(doc, node))? {
        return Ok(Value::Undefined);
    }
    let host = host(realm)?;
    let state = &host.bindings.interaction;
    // Steps 2–3.
    if !state.clicks_in_progress.borrow_mut().insert(node) {
        return Ok(Value::Undefined);
    }
    // Step 4.
    let result = fire_synthetic_click(realm, &host, node);
    // Step 5.
    state.clicks_in_progress.borrow_mut().remove(&node);
    result.map(|_| Value::Undefined)
}

/// HTML "fire a synthetic pointer event" named `click` at `node` with the
/// not trusted flag: a `PointerEvent` that bubbles, is cancelable and
/// composed, with the current modifier keys and `view` set to the window,
/// dispatched as `dispatchEvent` would (so `isTrusted` is false and the
/// activation behaviour runs).
fn fire_synthetic_click(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    node: NodeId,
) -> Result<(), Throw> {
    let Some(synthetic) = host.bindings.interaction.synthetic_click.borrow().clone() else {
        // No event interfaces in this realm: nothing can observe a click.
        return Ok(());
    };
    let modifiers = host.bindings.interaction.modifiers.get();
    let init = realm.new_object();
    let window = realm.global();
    for (key, value) in [
        ("bubbles", Value::Bool(true)),
        ("cancelable", Value::Bool(true)),
        ("composed", Value::Bool(true)),
        ("view", Value::Object(window)),
        ("ctrlKey", Value::Bool(modifiers.control)),
        ("shiftKey", Value::Bool(modifiers.shift)),
        ("altKey", Value::Bool(modifiers.alt)),
        ("metaKey", Value::Bool(modifiers.platform)),
    ] {
        realm.set(&init, key, value)?;
    }
    let event = realm.construct(
        &synthetic.constructor,
        &[Value::from("click"), Value::Object(init)],
    )?;
    let target = wrap::node_object(realm, node)?;
    host.depth.set(host.depth.get().saturating_add(1));
    let result = realm.call(
        &Value::Object(synthetic.dispatch),
        &Value::Object(target),
        &[Value::Object(event)],
    );
    host.depth.set(host.depth.get().saturating_sub(1));
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.apply_mutations();
    }
    if host.depth.get() == 0 {
        host.microtask_checkpoint(realm);
    }
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(html: &str) -> ferrite_dom::Document {
        ferrite_html::parse_document(html, &ferrite_html::ParseOptions::default())
    }

    fn by_id(doc: &ferrite_dom::Document, id: &str) -> NodeId {
        doc.get_element_by_id(doc.root(), id)
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    #[test]
    fn disabled_form_controls_follow_fieldsets_and_legends() {
        let d = doc("<button id=b disabled></button><input id=i>\
             <fieldset disabled id=f><legend><input id=in_legend></legend>\
             <legend><input id=second_legend></legend><select id=s></select>\
             <fieldset id=inner></fieldset></fieldset><a id=a href=x></a>");
        assert!(is_disabled_form_control(&d, by_id(&d, "b")));
        assert!(!is_disabled_form_control(&d, by_id(&d, "i")));
        assert!(is_disabled_form_control(&d, by_id(&d, "f")));
        assert!(!is_disabled_form_control(&d, by_id(&d, "in_legend")));
        assert!(is_disabled_form_control(&d, by_id(&d, "second_legend")));
        assert!(is_disabled_form_control(&d, by_id(&d, "s")));
        assert!(is_disabled_form_control(&d, by_id(&d, "inner")));
        assert!(!is_disabled_form_control(&d, by_id(&d, "a")));
    }
}
