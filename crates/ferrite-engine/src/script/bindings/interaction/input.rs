//! The engine's input as DOM events (UI Events): what the engine's input
//! functions (`crate::engine`) fire when the document has a realm, and the
//! per-document pointer state that needs.
//!
//! - Pointer (Pointer Events §4, §11): the mouse is the only pointer
//!   (`pointerId` 1, `pointerType` "mouse", primary, 1×1, pressure 0.5
//!   while a button is down). When the element under it changes,
//!   `pointerout`/`pointerleave` then `pointerover`/`pointerenter` are
//!   fired before the mouse boundary events; `pointermove` before
//!   `mousemove`; `pointerdown` before `mousedown` when the first button
//!   goes down and `pointerup` before `mouseup` when the last one comes up
//!   (other button changes are a chorded `pointermove`). A canceled
//!   `pointerdown` suppresses `mousedown`, `mousemove` and `mouseup` until
//!   every button is released (the "PREVENT MOUSE EVENT flag"; boundary
//!   events and clicks still fire) and, as in other engines, the press's
//!   default actions (focus). Pointer capture and `pointercancel` (no
//!   mouse ever cancels) are not modeled.
//! - Mouse (UI Events §5.3): `mousemove`, with `mouseout`/`mouseleave`
//!   then `mouseover`/`mouseenter` when the element under the pointer
//!   changes (enter and leave go to the part of the ancestor chain that
//!   changed: leave innermost first, enter outermost first); `mousedown`,
//!   `mouseup`; then `click` (a `PointerEvent`) at the nearest common
//!   inclusive ancestor of the `mousedown` and `mouseup` targets for the
//!   primary button, followed by `dblclick` on the second click, or
//!   `auxclick` (a `PointerEvent`) for the other buttons; `contextmenu` (a
//!   `PointerEvent`) for the secondary button, after `mousedown` (after
//!   `mouseup` on Windows, as there).
//! - Wheel (UI Events §5.4): a cancelable `wheel` with pixel deltas.
//! - Keyboard (UI Events §5.6): `keydown`, `keypress` for keys that
//!   produce a character (and Enter) when `keydown` was not canceled,
//!   `keyup`, at the focused element (else the body).
//!
//! Coordinates: `clientX/Y` are viewport coordinates; there is no screen
//! information, so `screenX/Y` are the same. `buttons` is kept across
//! `mousedown`/`mouseup`. `KeyboardEvent.code` is derived from the key
//! assuming a US keyboard layout (the input events carry no physical key).

use std::collections::HashSet;

use ferrite_dom::NodeId;
use ferrite_dom::events::EventTarget;
use ferrite_gfx::Point;
use ferrite_script::Realm;

use super::super::events::{EventInit, Flags, KeyboardInit, MouseInit, WheelInit};
use super::{InteractionState, fire_event, focus};
use crate::messages::{Modifiers, MouseButton};
use crate::script::ScriptHost;

/// UI Events §5.3 flags of most mouse, pointer, wheel and keyboard events:
/// they bubble, are cancelable and composed.
const UI_FLAGS: Flags = Flags {
    bubbles: true,
    cancelable: true,
    composed: true,
};

/// `mouseenter`/`mouseleave`: no bubbling, not cancelable, not composed.
const BOUNDARY_FLAGS: Flags = Flags {
    bubbles: false,
    cancelable: false,
    composed: false,
};

/// UI Events `MouseEvent.button` and its `buttons` bit.
pub(crate) fn button_code(button: MouseButton) -> (i16, u16) {
    match button {
        MouseButton::Left => (0, 1),
        MouseButton::Middle => (1, 4),
        MouseButton::Right => (2, 2),
        MouseButton::Back => (3, 8),
        MouseButton::Forward => (4, 16),
    }
}

/// A mouse input event, as the engine saw it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pointer {
    /// The element hit at the pointer (text hits: their parent).
    pub hit: Option<NodeId>,
    /// The pointer position in viewport coordinates.
    pub client: Point,
    pub modifiers: Modifiers,
}

impl Pointer {
    fn init(
        &self,
        state: &InteractionState,
        button: i16,
        detail: i32,
        related: Option<NodeId>,
    ) -> MouseInit {
        let x = f64::from(self.client.x);
        let y = f64::from(self.client.y);
        MouseInit {
            client_x: x,
            client_y: y,
            screen_x: x,
            screen_y: y,
            button,
            buttons: state.buttons.get(),
            modifiers: self.modifiers,
            related_target: related,
            detail,
        }
    }
}

/// What a `mouseup` led to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Release {
    /// `click` (primary button) or `auxclick` (others) was dispatched;
    /// whether it was not canceled. `None`: no click (no common target, or
    /// the event could not be fired).
    pub click: Option<bool>,
}

/// The element mouse events for `hit` go to: the hit element if it is
/// still in the document, else the document element (the pointer is over
/// the canvas but no box).
fn pointer_target(host: &ScriptHost, hit: Option<NodeId>) -> Option<NodeId> {
    let page = host.page().try_borrow()?;
    match hit {
        Some(n) if page.doc.is_connected(n) && page.doc.is_element(n) => Some(n),
        _ => page.doc.document_element(),
    }
}

fn fire_mouse(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    target: NodeId,
    type_: &str,
    flags: Flags,
    init: EventInit,
) -> Option<bool> {
    fire_event(realm, host, EventTarget::Node(target), type_, flags, init)
}

/// Pointer Events §4.1.1.1: the `button` of pointer events that report
/// no change in the buttons' state (boundary events, `pointermove`).
const NO_BUTTON_CHANGE: i16 = -1;

/// Move the pointer target to `new`, firing the boundary events (UI
/// Events §5.3.3 "mouse event order", Pointer Events §4.1.3): `pointerout`
/// at the old target and `pointerleave` at each element the pointer left
/// (innermost first), then `pointerover` at the new target and
/// `pointerenter` at each element it entered (outermost first); then the
/// same as `mouseout`, `mouseleave`, `mouseover` and `mouseenter`
/// (Pointer Events §11.2 step 2: the compatibility mouse transition events
/// follow the pointer's). Each carries the other target as
/// `relatedTarget`.
fn move_pointer_target(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    pointer: &Pointer,
    new: Option<NodeId>,
) {
    let state = &host.bindings.interaction;
    let old = state.pointer_target.get();
    if old == new {
        return;
    }
    let (new_chain, old_connected, left, entered) = {
        let Some(page) = host.page().try_borrow() else {
            return;
        };
        let new_chain = page.element_chain(new);
        let old_chain = state.pointer_chain.borrow();
        let new_set: HashSet<NodeId> = new_chain.iter().copied().collect();
        let old_set: HashSet<NodeId> = old_chain.iter().copied().collect();
        let left: Vec<NodeId> = old_chain
            .iter()
            .copied()
            .filter(|n| !new_set.contains(n) && page.doc.is_connected(*n))
            .collect();
        let entered: Vec<NodeId> = new_chain
            .iter()
            .rev()
            .copied()
            .filter(|n| !old_set.contains(n))
            .collect();
        let old_connected = old.filter(|&o| page.doc.is_connected(o));
        (new_chain, old_connected, left, entered)
    };
    state.pointer_target.set(new);
    *state.pointer_chain.borrow_mut() = new_chain;
    for kind in [Boundary::Pointer, Boundary::Mouse] {
        let init = |related| kind.init(pointer, state, related);
        if let Some(o) = old_connected {
            fire_mouse(realm, host, o, kind.types()[0], UI_FLAGS, init(new));
        }
        for &n in &left {
            fire_mouse(realm, host, n, kind.types()[1], BOUNDARY_FLAGS, init(new));
        }
        if let Some(n) = new {
            fire_mouse(realm, host, n, kind.types()[2], UI_FLAGS, init(old));
        }
        for &n in &entered {
            fire_mouse(realm, host, n, kind.types()[3], BOUNDARY_FLAGS, init(old));
        }
    }
}

/// Which boundary events [`move_pointer_target`] fires.
#[derive(Clone, Copy)]
enum Boundary {
    Pointer,
    Mouse,
}

impl Boundary {
    /// The out, leave, over and enter event types.
    fn types(self) -> [&'static str; 4] {
        match self {
            Boundary::Pointer => ["pointerout", "pointerleave", "pointerover", "pointerenter"],
            Boundary::Mouse => ["mouseout", "mouseleave", "mouseover", "mouseenter"],
        }
    }

    fn init(
        self,
        pointer: &Pointer,
        state: &InteractionState,
        related: Option<NodeId>,
    ) -> EventInit {
        match self {
            Boundary::Pointer => {
                EventInit::PointerEvent(pointer.init(state, NO_BUTTON_CHANGE, 0, related))
            }
            Boundary::Mouse => EventInit::MouseEvent(pointer.init(state, 0, 0, related)),
        }
    }
}

/// The pointer moved: boundary events if the element under it changed,
/// then `pointermove` and `mousemove`.
pub(crate) fn pointer_move(realm: &mut dyn Realm, host: &ScriptHost, pointer: &Pointer) {
    let state = &host.bindings.interaction;
    state.modifiers.set(pointer.modifiers);
    let target = pointer_target(host, pointer.hit);
    move_pointer_target(realm, host, pointer, target);
    if let Some(t) = target {
        let init = EventInit::PointerEvent(pointer.init(state, NO_BUTTON_CHANGE, 0, None));
        fire_mouse(realm, host, t, "pointermove", UI_FLAGS, init);
        if !state.prevent_mouse_events.get() {
            let init = EventInit::MouseEvent(pointer.init(state, 0, 0, None));
            fire_mouse(realm, host, t, "mousemove", UI_FLAGS, init);
        }
    }
}

/// The pointer left the page: `pointerout`, `pointerleave`, `mouseout`
/// and `mouseleave` with no related target.
pub(crate) fn pointer_leave(realm: &mut dyn Realm, host: &ScriptHost) {
    let state = &host.bindings.interaction;
    let pointer = Pointer {
        hit: None,
        client: Point::ZERO,
        modifiers: state.modifiers.get(),
    };
    move_pointer_target(realm, host, &pointer, None);
}

/// Whether the secondary button's `contextmenu` follows `mouseup` (Windows)
/// rather than `mousedown` (other platforms).
const CONTEXT_MENU_ON_RELEASE: bool = cfg!(target_os = "windows");

/// A button was pressed: `pointerdown` (the first button down) or a
/// chorded `pointermove` (another button), then `mousedown` unless a
/// canceled `pointerdown` suppresses it (and `contextmenu` for the
/// secondary button, except on Windows). Returns whether neither
/// `pointerdown` nor `mousedown` was canceled (`None`: nothing was
/// fired); the engine runs the default actions (focus) accordingly.
pub(crate) fn pointer_down(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    pointer: &Pointer,
    button: MouseButton,
    click_count: u32,
) -> Option<bool> {
    let state = &host.bindings.interaction;
    state.modifiers.set(pointer.modifiers);
    state.pointer_modality.set(true);
    let target = pointer_target(host, pointer.hit)?;
    move_pointer_target(realm, host, pointer, Some(target));
    let (code, bit) = button_code(button);
    let first = state.buttons.get() == 0;
    state.buttons.set(state.buttons.get() | bit);
    if let Some(slot) = state.down_targets.borrow_mut().get_mut(code as usize) {
        *slot = Some(target);
    }
    state.click_count.set(click_count);
    // Pointer Events §4.1.3 `pointerdown`, or a `pointermove` for a
    // chorded button press (§4.1.1.1).
    let init = EventInit::PointerEvent(pointer.init(state, code, 0, None));
    let mut result = None;
    if first {
        result = fire_mouse(realm, host, target, "pointerdown", UI_FLAGS, init);
        // §11.2 step 4.
        if result == Some(false) {
            state.prevent_mouse_events.set(true);
        }
    } else {
        fire_mouse(realm, host, target, "pointermove", UI_FLAGS, init);
    }
    if !state.prevent_mouse_events.get() {
        let detail = i32::try_from(click_count).unwrap_or(i32::MAX);
        let init = EventInit::MouseEvent(pointer.init(state, code, detail, None));
        let mouse = fire_mouse(realm, host, target, "mousedown", UI_FLAGS, init);
        if result != Some(false) {
            result = mouse.or(result);
        }
    }
    if button == MouseButton::Right && !CONTEXT_MENU_ON_RELEASE {
        let init = EventInit::PointerEvent(pointer.init(state, code, 0, None));
        fire_mouse(realm, host, target, "contextmenu", UI_FLAGS, init);
    }
    result
}

/// The nearest common inclusive ancestor of `a` and `b` (UI Events §5.3:
/// the `click` target when they differ).
fn common_ancestor(host: &ScriptHost, a: NodeId, b: NodeId) -> Option<NodeId> {
    let page = host.page().try_borrow()?;
    let doc = &page.doc;
    let a_chain: HashSet<NodeId> = doc.ancestors(a).collect();
    let common = doc.ancestors(b).find(|n| a_chain.contains(n))?;
    doc.is_element(common).then_some(common)
}

/// A button was released: `pointerup` (the last button up) or a chorded
/// `pointermove` (another button), then `mouseup` unless a canceled
/// `pointerdown` suppresses it, then `click` (+ `dblclick`) or `auxclick`
/// at the common target of the press and release, then `contextmenu` on
/// Windows.
pub(crate) fn pointer_up(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    pointer: &Pointer,
    button: MouseButton,
) -> Release {
    let state = &host.bindings.interaction;
    state.modifiers.set(pointer.modifiers);
    let (code, bit) = button_code(button);
    state.buttons.set(state.buttons.get() & !bit);
    let last = state.buttons.get() == 0;
    let pressed = state
        .down_targets
        .borrow_mut()
        .get_mut(code as usize)
        .and_then(Option::take);
    let Some(target) = pointer_target(host, pointer.hit) else {
        if last {
            state.prevent_mouse_events.set(false);
        }
        return Release::default();
    };
    move_pointer_target(realm, host, pointer, Some(target));
    let init = EventInit::PointerEvent(pointer.init(state, code, 0, None));
    let type_ = if last { "pointerup" } else { "pointermove" };
    fire_mouse(realm, host, target, type_, UI_FLAGS, init);
    let count = state.click_count.get();
    let detail = i32::try_from(count).unwrap_or(i32::MAX);
    if !state.prevent_mouse_events.get() {
        let init = EventInit::MouseEvent(pointer.init(state, code, detail, None));
        fire_mouse(realm, host, target, "mouseup", UI_FLAGS, init);
    }
    // Pointer Events §11.2 step 6.
    if last {
        state.prevent_mouse_events.set(false);
    }
    let mut release = Release::default();
    if let Some(click_target) = pressed.and_then(|p| common_ancestor(host, p, target)) {
        let init = EventInit::PointerEvent(pointer.init(state, code, detail, None));
        if button == MouseButton::Left {
            release.click = fire_mouse(realm, host, click_target, "click", UI_FLAGS, init);
            if count == 2 {
                let init = EventInit::MouseEvent(pointer.init(state, code, 2, None));
                fire_mouse(realm, host, click_target, "dblclick", UI_FLAGS, init);
            }
        } else {
            release.click = fire_mouse(realm, host, click_target, "auxclick", UI_FLAGS, init);
        }
    }
    if button == MouseButton::Right && CONTEXT_MENU_ON_RELEASE {
        let init = EventInit::PointerEvent(pointer.init(state, code, 0, None));
        fire_mouse(realm, host, target, "contextmenu", UI_FLAGS, init);
    }
    release
}

/// A wheel turned over `pointer`: a cancelable `wheel` event with the
/// deltas in CSS px. Returns whether it was not canceled (`None`: nothing
/// was fired); a canceled wheel event scrolls nothing.
pub(crate) fn wheel(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    pointer: &Pointer,
    delta: Point,
) -> Option<bool> {
    let state = &host.bindings.interaction;
    state.modifiers.set(pointer.modifiers);
    let target = pointer_target(host, pointer.hit)?;
    let init = EventInit::WheelEvent(
        pointer.init(state, 0, 0, None),
        WheelInit {
            delta_x: f64::from(delta.x),
            delta_y: f64::from(delta.y),
        },
    );
    fire_mouse(realm, host, target, "wheel", UI_FLAGS, init)
}

/// Where key events go: the focused element, else the body element, else
/// the document element, else the document.
fn keyboard_target(host: &ScriptHost) -> Option<EventTarget> {
    let focused = focus::focused(host);
    let page = host.page().try_borrow()?;
    let node = focused
        .or_else(|| page.doc.body())
        .or_else(|| page.doc.document_element())
        .unwrap_or_else(|| page.doc.root());
    Some(EventTarget::Node(node))
}

/// The DOM `key` value for the engine's key name (older platform names
/// mapped to UI Events KeyboardEvent key values).
fn dom_key(key: &str) -> &str {
    match key {
        "Up" => "ArrowUp",
        "Down" => "ArrowDown",
        "Left" => "ArrowLeft",
        "Right" => "ArrowRight",
        "Spacebar" => " ",
        "Esc" => "Escape",
        "Del" => "Delete",
        "Apps" => "ContextMenu",
        "Win" | "OS" => "Meta",
        other => other,
    }
}

/// UI Events KeyboardEvent `code` for `key` on a US keyboard layout (UI
/// Events KeyboardEvent code values, "writing system keys" and
/// "functional keys"); empty when it cannot be derived.
fn key_code(key: &str) -> String {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return format!("Key{}", c.to_ascii_uppercase());
        }
        if c.is_ascii_digit() {
            return format!("Digit{c}");
        }
        let code = match c {
            ' ' => "Space",
            '!' => "Digit1",
            '@' => "Digit2",
            '#' => "Digit3",
            '$' => "Digit4",
            '%' => "Digit5",
            '^' => "Digit6",
            '&' => "Digit7",
            '*' => "Digit8",
            '(' => "Digit9",
            ')' => "Digit0",
            '-' | '_' => "Minus",
            '=' | '+' => "Equal",
            '[' | '{' => "BracketLeft",
            ']' | '}' => "BracketRight",
            '\\' | '|' => "Backslash",
            ';' | ':' => "Semicolon",
            '\'' | '"' => "Quote",
            ',' | '<' => "Comma",
            '.' | '>' => "Period",
            '/' | '?' => "Slash",
            '`' | '~' => "Backquote",
            _ => "",
        };
        return code.to_string();
    }
    let code = match key {
        "Enter" | "Tab" | "Backspace" | "Escape" | "Delete" | "Insert" | "Home" | "End"
        | "PageUp" | "PageDown" | "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight"
        | "CapsLock" | "ContextMenu" | "NumLock" | "ScrollLock" | "Pause" | "PrintScreen" => key,
        "Shift" => "ShiftLeft",
        "Control" => "ControlLeft",
        "Alt" => "AltLeft",
        "Meta" => "MetaLeft",
        _ => {
            let function = key
                .strip_prefix('F')
                .and_then(|n| n.parse::<u8>().ok())
                .is_some_and(|n| (1..=24).contains(&n));
            if function { key } else { "" }
        }
    };
    code.to_string()
}

/// UI Events KeyboardEvent `location`: modifier keys are reported as the
/// left ones (`DOM_KEY_LOCATION_LEFT`), everything else as standard.
fn key_location(key: &str) -> u32 {
    match key {
        "Shift" | "Control" | "Alt" | "Meta" => 1,
        _ => 0,
    }
}

fn keyboard_init(key: &str, modifiers: Modifiers, repeat: bool) -> KeyboardInit {
    let key = dom_key(key);
    KeyboardInit {
        key: key.to_string(),
        code: key_code(key),
        location: key_location(key),
        repeat,
        modifiers,
    }
}

/// Whether a `keydown` of `key` is followed by `keypress` (UI Events §5.6
/// legacy `keypress`: keys that produce a character value, and Enter;
/// not while Control or Meta is held, as browsers do).
fn produces_keypress(key: &str, modifiers: Modifiers) -> bool {
    if modifiers.control || modifiers.platform {
        return false;
    }
    if key == "Enter" {
        return true;
    }
    let mut chars = key.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_control())
}

/// A key was pressed: `keydown`, then `keypress` when it produces a
/// character and `keydown` was not canceled. Returns whether `keydown`
/// was not canceled (`None`: nothing was fired); the engine's default
/// actions (keyboard scrolling) run only if so.
pub(crate) fn key_down(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    key: &str,
    modifiers: Modifiers,
    repeat: bool,
) -> Option<bool> {
    let state = &host.bindings.interaction;
    state.modifiers.set(modifiers);
    state.pointer_modality.set(false);
    let target = keyboard_target(host)?;
    let init = keyboard_init(key, modifiers, repeat);
    let produces = produces_keypress(&init.key, modifiers);
    let result = fire_event(
        realm,
        host,
        target,
        "keydown",
        UI_FLAGS,
        EventInit::KeyboardEvent(init.clone()),
    );
    if result != Some(false) && produces {
        let target = keyboard_target(host)?;
        fire_event(
            realm,
            host,
            target,
            "keypress",
            UI_FLAGS,
            EventInit::KeyboardEvent(init),
        );
    }
    result
}

/// A key was released: `keyup`.
pub(crate) fn key_up(realm: &mut dyn Realm, host: &ScriptHost, key: &str, modifiers: Modifiers) {
    let state = &host.bindings.interaction;
    state.modifiers.set(modifiers);
    let Some(target) = keyboard_target(host) else {
        return;
    };
    let init = keyboard_init(key, modifiers, false);
    fire_event(
        realm,
        host,
        target,
        "keyup",
        UI_FLAGS,
        EventInit::KeyboardEvent(init),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_values_and_codes() {
        let init = keyboard_init("a", Modifiers::default(), false);
        assert_eq!((init.key.as_str(), init.code.as_str()), ("a", "KeyA"));
        assert_eq!(key_code("Q"), "KeyQ");
        assert_eq!(key_code("7"), "Digit7");
        assert_eq!(key_code("&"), "Digit7");
        assert_eq!(key_code(" "), "Space");
        assert_eq!(key_code("?"), "Slash");
        assert_eq!(key_code("é"), "");
        assert_eq!(key_code("F12"), "F12");
        assert_eq!(key_code("F25"), "");
        assert_eq!(key_code("Fx"), "");
        assert_eq!(key_code("Shift"), "ShiftLeft");
        assert_eq!(key_code("Unidentified"), "");
        let legacy = keyboard_init("Down", Modifiers::default(), true);
        assert_eq!(legacy.key, "ArrowDown");
        assert_eq!(legacy.code, "ArrowDown");
        assert!(legacy.repeat);
        assert_eq!(
            keyboard_init("Spacebar", Modifiers::default(), false).key,
            " "
        );
        assert_eq!(key_location("Meta"), 1);
        assert_eq!(key_location("a"), 0);
    }

    #[test]
    fn keypress_follows_character_keys() {
        let none = Modifiers::default();
        assert!(produces_keypress("a", none));
        assert!(produces_keypress("é", none));
        assert!(produces_keypress(" ", none));
        assert!(produces_keypress("Enter", none));
        assert!(!produces_keypress("ArrowDown", none));
        assert!(!produces_keypress("Shift", none));
        assert!(!produces_keypress("\u{8}", none));
        let ctrl = Modifiers {
            control: true,
            ..none
        };
        assert!(!produces_keypress("a", ctrl));
        let alt = Modifiers { alt: true, ..none };
        assert!(produces_keypress("å", alt));
    }

    #[test]
    fn buttons_map_to_ui_events_codes() {
        assert_eq!(button_code(MouseButton::Left), (0, 1));
        assert_eq!(button_code(MouseButton::Middle), (1, 4));
        assert_eq!(button_code(MouseButton::Right), (2, 2));
        assert_eq!(button_code(MouseButton::Back), (3, 8));
        assert_eq!(button_code(MouseButton::Forward), (4, 16));
    }
}
