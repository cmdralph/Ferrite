//! CSSOM View §6–§7 scrolling: `scrollTop`/`scrollLeft`, `scroll()`,
//! `scrollTo()`, `scrollBy()` and `scrollIntoView()` on elements, the
//! same operations on the `Window`, and the scroll and resize events
//! (CSSOM View §13.1 "run the scroll steps", HTML §8.1.7.3 "run the
//! resize steps").
//!
//! Scrolling the root is visible to script at once (the window's
//! [`View`] changes, so `scrollY` and `getBoundingClientRect()` agree on
//! the next line), clamped to the scrollable range after a layout flush.
//! The request is recorded for the engine ([`take_root_scroll_request`]),
//! which takes it over after the script ran and tells the UI; the
//! engine's own scroll position is the only authority, so a user scroll
//! arriving later simply replaces it. Scrolling a nested scroll container
//! changes the page's scroll offsets (which paint and hit testing read)
//! and repaints.
//!
//! Every scroll of the root or of an element marks its target once for
//! the next "update the rendering" ([`note_root_scrolled`],
//! [`note_element_scrolled`]); then `scroll` (bubbling at the Document,
//! not at an element) and `scrollend` events fire before the animation
//! frame callbacks run ([`run_steps`]). Targets nobody could listen to
//! are not marked at all (the listener registry and the content
//! attributes are checked first), so plain scrolling costs nothing and
//! asks for no frame.
//!
//! `behavior: "smooth"` is accepted and scrolls at once.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Namespace, NodeId, QuirksMode};
use ferrite_gfx::Point;
use ferrite_script::{AttributeDef, CallArgs, ErrorKind, MethodDef, Realm, Throw, Value};

use super::element::{Index, measure, this_element};
use super::rect::unrestricted;
use crate::page::Page;
use crate::script::ScriptHost;
use crate::script::bindings::events::{self, EventInit, Flags};
use crate::script::bindings::interaction::fire_event;
use crate::script::bindings::webidl::{dictionary_member, dom_string};
use crate::script::bindings::window::{View, define_window_members, this_window};
use crate::script::bindings::{define_members, host};

/// Scroll state of the realm ([`super::GeometryState`]).
#[derive(Default)]
pub(crate) struct ScrollState {
    /// The root position a script scrolled to, until the engine takes
    /// it over.
    root_request: Cell<Option<Point>>,
    pending: RefCell<Pending>,
    /// The viewport was resized since the last "run the resize steps".
    resized: Cell<bool>,
}

/// The targets whose scroll events wait for the next rendering update:
/// once each, in the order they scrolled.
#[derive(Default)]
struct Pending {
    order: Vec<Target>,
    seen: HashSet<Target>,
}

/// Where scroll and resize events go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Target {
    Window,
    Document,
    Element(NodeId),
}

// ----------------------------------------------------------------------
// The engine's side
// ----------------------------------------------------------------------

/// The root scroll position a script asked for since the last call.
pub(crate) fn take_root_scroll_request(host: &ScriptHost) -> Option<Point> {
    host.bindings.geometry.scroll.root_request.take()
}

/// The root scrolled (by the user, the engine or script): its `scroll`
/// event waits for the next rendering update, if someone could listen.
pub(crate) fn note_root_scrolled(host: &ScriptHost) {
    mark(host, Target::Document);
}

/// A scroll container scrolled (see [`note_root_scrolled`]).
pub(crate) fn note_element_scrolled(host: &ScriptHost, element: NodeId) {
    mark(host, Target::Element(element));
}

/// The viewport's size changed: a `resize` event waits for the next
/// rendering update, if someone could listen.
pub(crate) fn note_resized(host: &ScriptHost) {
    if could_listen(host, Target::Window, &["resize"]) {
        host.bindings.geometry.scroll.resized.set(true);
    }
}

/// Whether the next rendering update has resize or scroll events to
/// fire (so it needs a frame even without animation frame callbacks).
pub(crate) fn steps_pending(host: &ScriptHost) -> bool {
    let state = &host.bindings.geometry.scroll;
    state.resized.get() || !state.pending.borrow().order.is_empty()
}

fn mark(host: &ScriptHost, target: Target) {
    if !could_listen(host, target, &["scroll", "scrollend"]) {
        return;
    }
    let mut pending = host.bindings.geometry.scroll.pending.borrow_mut();
    if pending.seen.insert(target) {
        pending.order.push(target);
    }
}

/// Whether an event of one of `types` fired at `target` could reach a
/// listener: one on the target, on the Document or the Window (which see
/// the events of every element in the capture phase, and the Document's
/// own bubbling ones), or on an element between them; or an event handler
/// content attribute (`onscroll`, `<body onresize>`), which is not in
/// the registry until something dispatches there.
fn could_listen(host: &ScriptHost, target: Target, types: &[&str]) -> bool {
    let Some(page) = host.page().try_borrow() else {
        return true;
    };
    let doc = &page.doc;
    let listeners = host.bindings.listeners.borrow();
    let has = |t: EventTarget| types.iter().any(|ty| listeners.has_listeners_for(t, ty));
    let has_attribute = |element: NodeId| {
        doc.element(element).is_some_and(|data| {
            data.attrs.iter().any(|a| {
                a.name.ns == Namespace::None
                    && a.name
                        .local
                        .as_str()
                        .strip_prefix("on")
                        .is_some_and(|ty| types.contains(&ty))
            })
        })
    };
    if has(EventTarget::Window) || has(EventTarget::Node(doc.root())) {
        return true;
    }
    match target {
        Target::Window | Target::Document => doc.body().is_some_and(has_attribute),
        Target::Element(element) => {
            if has_attribute(element) {
                return true;
            }
            let mut current = Some(element);
            while let Some(n) = current {
                if has(EventTarget::Node(n)) {
                    return true;
                }
                current = doc.parent(n);
            }
            false
        }
    }
}

/// "Run the resize steps" then "run the scroll steps" (HTML §8.1.7.3
/// "update the rendering" steps; CSSOM View §13.1): `resize` at the
/// Window if the viewport changed; `scroll` at every target that
/// scrolled, then `scrollend`. The targets are taken first, so a
/// listener that scrolls again queues its events for the next update.
pub(crate) fn run_steps(realm: &mut dyn Realm, host: &ScriptHost) {
    let state = &host.bindings.geometry.scroll;
    if state.resized.replace(false) && could_listen(host, Target::Window, &["resize"]) {
        fire_event(
            realm,
            host,
            EventTarget::Window,
            "resize",
            Flags::default(),
            EventInit::Plain,
        );
    }
    let targets = {
        let mut pending = state.pending.borrow_mut();
        pending.seen.clear();
        std::mem::take(&mut pending.order)
    };
    for type_ in ["scroll", "scrollend"] {
        for &target in &targets {
            if !could_listen(host, target, &[type_]) {
                continue;
            }
            let (event_target, bubbles) = match target {
                Target::Document => match host.page().try_borrow() {
                    Some(page) => (EventTarget::Node(page.doc.root()), true),
                    None => continue,
                },
                Target::Element(node) => (EventTarget::Node(node), false),
                Target::Window => (EventTarget::Window, false),
            };
            fire_event(
                realm,
                host,
                event_target,
                type_,
                Flags {
                    bubbles,
                    ..Flags::default()
                },
                EventInit::Plain,
            );
        }
    }
}

// ----------------------------------------------------------------------
// Scrolling operations
// ----------------------------------------------------------------------

/// What scrolling an element does.
#[derive(Clone, Copy, Debug)]
enum Plan {
    /// It stands for the viewport (the root element, or the body in
    /// quirks mode).
    Viewport,
    /// A scroll container: its id in `Page::scroll_offsets` and its
    /// largest offset.
    Container(u64, Point),
    /// Nothing scrolls (no box, not a scroll container, the root element
    /// in quirks mode); its position reads 0.
    Nothing,
}

/// CSSOM View §7 `scrollTop`/`scroll()` steps: which scrolling box the
/// element stands for.
fn plan_for(page: &Page, index: &Index, node: NodeId) -> Plan {
    let doc = &page.doc;
    let Some(first) = index.first(node) else {
        return Plan::Nothing;
    };
    let quirks = doc.quirks_mode() == QuirksMode::Quirks;
    if doc.document_element() == Some(node) {
        return if quirks {
            Plan::Nothing
        } else {
            Plan::Viewport
        };
    }
    match first.scroll_max {
        Some(max) => Plan::Container(u64::from(node.to_u32()), max),
        // The body of a quirks mode document stands for the viewport
        // unless it scrolls by itself.
        None if quirks && doc.body() == Some(node) => Plan::Viewport,
        None => Plan::Nothing,
    }
}

/// The scroll position of `plan` as the attributes report it.
fn position(page: &Page, view: &View, plan: Plan) -> (f64, f64) {
    match plan {
        Plan::Viewport => (view.scroll_x, view.scroll_y),
        Plan::Container(id, max) => {
            let o = page.scroll_offsets.get(&id).copied().unwrap_or(Point::ZERO);
            (
                f64::from(o.x.min(max.x).max(0.0)),
                f64::from(o.y.min(max.y).max(0.0)),
            )
        }
        Plan::Nothing => (0.0, 0.0),
    }
}

/// CSSOM View "normalize non-finite values": NaN and infinities are 0.
fn normalize(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// A finite value as an `f32` offset (huge values saturate instead of
/// becoming infinite).
fn clamp_f32(v: f64) -> f32 {
    v.clamp(-1.0e9, 1.0e9) as f32
}

/// Scroll the root to `p` for script (already clamped): the window's
/// view changes at once and the engine is asked to take the position
/// over.
fn set_root_position(host: &ScriptHost, p: Point) {
    let mut view = host.bindings.window.view.get();
    let (x, y) = (f64::from(p.x), f64::from(p.y));
    let changed = view.scroll_x != x || view.scroll_y != y;
    view.scroll_x = x;
    view.scroll_y = y;
    host.bindings.window.view.set(view);
    events::set_root_scroll(host, x, y);
    host.bindings.geometry.scroll.root_request.set(Some(p));
    if changed {
        note_root_scrolled(host);
    }
}

/// What a scroll did.
enum Outcome {
    Nothing,
    Root(Point),
    Element(bool),
}

/// Set the offset of container `id` (clamped to `max`), repainting if it
/// moved; whether it did.
fn set_container_offset(page: &mut Page, id: u64, max: Point, x: f64, y: f64) -> bool {
    let target = Point::new(
        clamp_f32(x).clamp(0.0, max.x),
        clamp_f32(y).clamp(0.0, max.y),
    );
    let current = page.scroll_offsets.get(&id).copied().unwrap_or(Point::ZERO);
    if target == current {
        return false;
    }
    if target == Point::ZERO {
        page.scroll_offsets.remove(&id);
    } else {
        page.scroll_offsets.insert(id, target);
    }
    page.invalidate_paint();
    true
}

/// The arguments of `scroll()`, `scrollTo()` and `scrollBy()` after
/// normalization.
#[derive(Clone, Copy)]
struct ScrollArgs {
    left: Option<f64>,
    top: Option<f64>,
}

/// Convert the `ScrollToOptions` members and the `(x, y)` overload
/// (CSSOM View §6: with two or more arguments the second overload runs;
/// one argument must be a dictionary). Members are read in WebIDL order
/// (`behavior` of `ScrollOptions`, then `left`, `top`); `unrestricted
/// double`s are normalized (non-finite values become 0).
fn scroll_args(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<ScrollArgs, Throw> {
    if args.args.len() >= 2 {
        let left = normalize(unrestricted(realm, args.arg(0))?);
        let top = normalize(unrestricted(realm, args.arg(1))?);
        return Ok(ScrollArgs {
            left: Some(left),
            top: Some(top),
        });
    }
    let options = args.arg(0);
    let behavior = dictionary_member(realm, options, "behavior")?;
    check_behavior(realm, &behavior)?;
    let member = |realm: &mut dyn Realm, name: &str| -> Result<Option<f64>, Throw> {
        let v = dictionary_member(realm, options, name)?;
        if v.is_undefined() {
            Ok(None)
        } else {
            Ok(Some(normalize(unrestricted(realm, &v)?)))
        }
    };
    let left = member(realm, "left")?;
    let top = member(realm, "top")?;
    Ok(ScrollArgs { left, top })
}

/// `ScrollBehavior` (CSSOM View §6): a value outside the enumeration is
/// a TypeError. The behaviour itself is always instant.
fn check_behavior(realm: &mut dyn Realm, v: &Value) -> Result<(), Throw> {
    if v.is_undefined() {
        return Ok(());
    }
    let s = dom_string(realm, v)?;
    if matches!(s.as_str(), "auto" | "instant" | "smooth") {
        Ok(())
    } else {
        let message =
            format!("The provided value '{s}' is not a valid enum value of type ScrollBehavior.");
        Err(realm.new_error(ErrorKind::TypeError, &message))
    }
}

/// Scroll `node`'s scrolling box (the viewport for `None`) to the
/// position `request` describes: absent coordinates keep the current
/// one, `relative` ones add to it.
fn scroll_node(
    realm: &mut dyn Realm,
    node: Option<NodeId>,
    request: ScrollArgs,
    relative: bool,
) -> Result<(), Throw> {
    let outcome = measure(realm, |page, index, view| {
        let plan = node.map_or(Plan::Viewport, |n| plan_for(page, index, n));
        let (cx, cy) = position(page, view, plan);
        let target = |current: f64, wanted: Option<f64>| match wanted {
            Some(v) if relative => current + v,
            Some(v) => v,
            None => current,
        };
        let (x, y) = (target(cx, request.left), target(cy, request.top));
        match plan {
            Plan::Viewport => {
                Outcome::Root(page.clamp_scroll(Point::new(clamp_f32(x), clamp_f32(y))))
            }
            Plan::Container(id, max) => Outcome::Element(set_container_offset(page, id, max, x, y)),
            Plan::Nothing => Outcome::Nothing,
        }
    })?;
    finish(realm, node, outcome)
}

fn finish(realm: &mut dyn Realm, node: Option<NodeId>, outcome: Outcome) -> Result<(), Throw> {
    let host = host(realm)?;
    match outcome {
        Outcome::Nothing | Outcome::Element(false) => {}
        Outcome::Root(p) => set_root_position(&host, p),
        Outcome::Element(true) => {
            if let Some(node) = node {
                note_element_scrolled(&host, node);
            }
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Element members
// ----------------------------------------------------------------------

const ELEMENT_METHODS: &[MethodDef] = &[
    MethodDef {
        name: "scroll",
        length: 0,
        f: element_scroll,
    },
    MethodDef {
        name: "scrollTo",
        length: 0,
        f: element_scroll,
    },
    MethodDef {
        name: "scrollBy",
        length: 0,
        f: element_scroll_by,
    },
    MethodDef {
        name: "scrollIntoView",
        length: 0,
        f: scroll_into_view,
    },
];

const ELEMENT_ATTRIBUTES: &[AttributeDef] = &[
    AttributeDef {
        name: "scrollTop",
        get: scroll_top,
        set: Some(set_scroll_top),
    },
    AttributeDef {
        name: "scrollLeft",
        get: scroll_left,
        set: Some(set_scroll_left),
    },
];

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(realm, "Element", ELEMENT_METHODS, ELEMENT_ATTRIBUTES)?;
    define_window_members(
        realm,
        &[
            ("scroll", 0, window_scroll),
            ("scrollTo", 0, window_scroll),
            ("scrollBy", 0, window_scroll_by),
        ],
        &[],
    )
}

/// `scrollTop`: the vertical scroll position of a scroll container (the
/// viewport's for the root element, or the body in quirks mode), else 0.
fn scroll_top(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    scroll_position(realm, args, false)
}

fn scroll_left(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    scroll_position(realm, args, true)
}

fn scroll_position(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    horizontal: bool,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = measure(realm, |page, index, view| {
        let (x, y) = position(page, view, plan_for(page, index, node));
        if horizontal { x } else { y }
    })?;
    Ok(Value::Number(v))
}

/// `scrollTop = y`: scroll to `(scrollLeft, y)`; a non-finite `y` is 0.
fn set_scroll_top(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_scroll_position(realm, args, false)
}

fn set_scroll_left(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_scroll_position(realm, args, true)
}

fn set_scroll_position(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    horizontal: bool,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = normalize(unrestricted(realm, args.arg(0))?);
    let request = if horizontal {
        ScrollArgs {
            left: Some(v),
            top: None,
        }
    } else {
        ScrollArgs {
            left: None,
            top: Some(v),
        }
    };
    scroll_node(realm, Some(node), request, false)?;
    Ok(Value::Undefined)
}

/// `scroll()` and `scrollTo()` of an element.
fn element_scroll(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let request = scroll_args(realm, args)?;
    scroll_node(realm, Some(node), request, false)?;
    Ok(Value::Undefined)
}

/// `scrollBy()` of an element.
fn element_scroll_by(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let request = scroll_args(realm, args)?;
    scroll_node(realm, Some(node), request, true)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Window members
// ----------------------------------------------------------------------

/// `window.scroll()` and `window.scrollTo()`.
fn window_scroll(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let request = scroll_args(realm, args)?;
    scroll_node(realm, None, request, false)?;
    Ok(Value::Undefined)
}

/// `window.scrollBy()`.
fn window_scroll_by(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let request = scroll_args(realm, args)?;
    scroll_node(realm, None, request, true)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// scrollIntoView
// ----------------------------------------------------------------------

/// `ScrollLogicalPosition` (CSSOM View §6).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Logical {
    Start,
    Center,
    End,
    Nearest,
}

fn logical(realm: &mut dyn Realm, v: &Value, default: Logical) -> Result<Logical, Throw> {
    if v.is_undefined() {
        return Ok(default);
    }
    let s = dom_string(realm, v)?;
    match s.as_str() {
        "start" => Ok(Logical::Start),
        "center" => Ok(Logical::Center),
        "end" => Ok(Logical::End),
        "nearest" => Ok(Logical::Nearest),
        _ => {
            let message = format!(
                "The provided value '{s}' is not a valid enum value of type ScrollLogicalPosition."
            );
            Err(realm.new_error(ErrorKind::TypeError, &message))
        }
    }
}

/// How far the element (spanning `es..ee`) must move to be aligned in the
/// scrollport (spanning `ps..pe`) as `how` says (CSSOM View §6 "scroll an
/// element into view" steps 9–10): the change of the scroll position.
fn alignment(how: Logical, es: f64, ee: f64, ps: f64, pe: f64) -> f64 {
    match how {
        Logical::Start => es - ps,
        Logical::End => ee - pe,
        Logical::Center => (es + ee) / 2.0 - (ps + pe) / 2.0,
        Logical::Nearest => {
            let (size, port) = (ee - es, pe - ps);
            if es < ps && ee > pe {
                0.0
            } else if (es < ps && size <= port) || (ee > pe && size > port) {
                es - ps
            } else if (es < ps && size > port) || (ee > pe && size <= port) {
                ee - pe
            } else {
                0.0
            }
        }
    }
}

/// `scrollIntoView(arg)`: `arg` is a boolean (`true`: block `start`,
/// `false`: block `end`; inline `nearest`) or `ScrollIntoViewOptions`
/// (`block` defaults to `start`, `inline` to `nearest`). Every scroll
/// container around the element scrolls, innermost first, then the
/// viewport (unless the element is fixed). Inline `start` and `end` mean
/// left and right: right-to-left text is not taken into account.
fn scroll_into_view(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let arg = args.arg(0);
    let (block, inline) = match arg {
        Value::Undefined | Value::Null | Value::Object(_) => {
            let behavior = dictionary_member(realm, arg, "behavior")?;
            check_behavior(realm, &behavior)?;
            let block = dictionary_member(realm, arg, "block")?;
            let block = logical(realm, &block, Logical::Start)?;
            let inline = dictionary_member(realm, arg, "inline")?;
            (block, logical(realm, &inline, Logical::Nearest)?)
        }
        other => (
            if other.to_boolean() {
                Logical::Start
            } else {
                Logical::End
            },
            Logical::Nearest,
        ),
    };
    scroll_node_into_view(realm, node, block, inline)?;
    Ok(Value::Undefined)
}

/// Scroll `node` into view with its start at the top of the viewport, as a
/// fragment navigation does (HTML §7.4.6.4 "scroll to the fragment").
pub(crate) fn scroll_element_into_view(realm: &mut dyn Realm, node: NodeId) -> Result<(), Throw> {
    scroll_node_into_view(realm, node, Logical::Start, Logical::Nearest)
}

/// Scroll the viewport to the top of the document.
pub(crate) fn scroll_to_top(realm: &mut dyn Realm) -> Result<(), Throw> {
    let top = ScrollArgs {
        left: Some(0.0),
        top: Some(0.0),
    };
    scroll_node(realm, None, top, false)
}

/// CSSOM View §6 "scroll an element into view".
fn scroll_node_into_view(
    realm: &mut dyn Realm,
    node: NodeId,
    block: Logical,
    inline: Logical,
) -> Result<(), Throw> {
    let (moved, root) = measure(realm, |page, index, view| {
        let Some(first) = index.first(node) else {
            return (Vec::new(), None);
        };
        let fixed = index.is_fixed(node);
        // The containers around the element, innermost first, and for each
        // where scrolling the ones around *it* moved it. Containers scroll
        // innermost first, so those shifts are still current when their
        // turn comes. Work is the pieces once (the rectangle), plus the
        // containers.
        let mut chain = Vec::new();
        let mut container = first.container;
        while let Some(c) = index.containers.get(container as usize) {
            chain.push(c);
            container = c.parent;
        }
        let mut outer = vec![(0.0f64, 0.0f64); chain.len()];
        let mut above = (0.0f64, 0.0f64);
        for (c, slot) in chain.iter().zip(outer.iter_mut()).rev() {
            *slot = above;
            let (x, y) = index.container_shift(c, &page.scroll_offsets);
            above = (above.0 + x, above.1 + y);
        }
        let mut rect = index.bounding_rect(node, &page.scroll_offsets, view);
        let mut moved = Vec::new();
        for (c, outer) in chain.into_iter().zip(outer) {
            let port = index.port_rect(c, outer, view);
            let (dx, dy) = deltas(rect, port, block, inline);
            let current = page
                .scroll_offsets
                .get(&c.id)
                .copied()
                .unwrap_or(Point::ZERO);
            if set_container_offset(
                page,
                c.id,
                c.max,
                f64::from(current.x) + dx,
                f64::from(current.y) + dy,
            ) {
                moved.push(c.id);
            }
            // Scrolling the container moved the element by what it moved
            // the contents of the container by.
            let now = page
                .scroll_offsets
                .get(&c.id)
                .copied()
                .unwrap_or(Point::ZERO);
            let (sx, sy) = index.shift_by(
                c,
                f64::from(now.x) - f64::from(current.x),
                f64::from(now.y) - f64::from(current.y),
            );
            rect[0] += sx;
            rect[1] += sy;
        }
        let root = (!fixed).then(|| {
            let port = [0.0, 0.0, view.width, view.height];
            let (dx, dy) = deltas(rect, port, block, inline);
            page.clamp_scroll(Point::new(
                clamp_f32(view.scroll_x + dx),
                clamp_f32(view.scroll_y + dy),
            ))
        });
        (moved, root)
    })?;
    let host = host(realm)?;
    for id in moved {
        if let Some(container) = u32::try_from(id).ok().and_then(NodeId::from_u32) {
            note_element_scrolled(&host, container);
        }
    }
    if let Some(p) = root {
        set_root_position(&host, p);
    }
    Ok(())
}

/// The scroll deltas `(x, y)` that align `rect` in `port` (both
/// `[x, y, width, height]` in the same coordinates).
fn deltas(rect: [f64; 4], port: [f64; 4], block: Logical, inline: Logical) -> (f64, f64) {
    let dx = alignment(
        inline,
        rect[0],
        rect[0] + rect[2],
        port[0],
        port[0] + port[2],
    );
    let dy = alignment(
        block,
        rect[1],
        rect[1] + rect[3],
        port[1],
        port[1] + port[3],
    );
    (dx, dy)
}
