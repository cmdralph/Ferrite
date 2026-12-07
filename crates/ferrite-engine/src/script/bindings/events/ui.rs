//! `UIEvent` and its subclasses: `FocusEvent`, `MouseEvent` (with the
//! CSSOM View and Pointer Lock extensions), `WheelEvent`, `KeyboardEvent`,
//! `InputEvent`, `CompositionEvent` (UI Events), and `PointerEvent`
//! (Pointer Events).

use std::f64::consts::{FRAC_PI_2, PI};

use ferrite_dom::events::EventTarget;
use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw,
    Value,
};

use super::super::webidl::{
    boolean, dictionary_member, dom_string, double, long, nullable_dom_string, sequence,
    unsigned_long, unsigned_short,
};
use super::super::{host, with_page};
use super::event::{
    EventData, Fields, construct_event, event_init, initialize, target_node, this_event, type_arg,
    with_fields,
};
use super::target::nullable_target;
use super::{MouseInit, target_value};
use crate::page::Page;

/// The most coalesced or predicted events a `PointerEvent` keeps.
const MAX_POINTER_EVENT_LIST: usize = 1024;

/// `UIEvent` state (UI Events "Interface UIEvent").
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Ui {
    /// The view is the Window (`view` is otherwise null).
    pub view: bool,
    pub detail: i32,
    /// The legacy `which` the init dictionary gave (`UIEvent` only;
    /// subclasses compute it).
    pub which: u32,
}

/// `EventModifierInit` members in WebIDL dictionary order, with the key
/// name `getModifierState()` takes for each (UI Events "modifier keys").
const MODIFIERS: [(&str, &str); 14] = [
    ("altKey", "Alt"),
    ("ctrlKey", "Control"),
    ("metaKey", "Meta"),
    ("modifierAltGraph", "AltGraph"),
    ("modifierCapsLock", "CapsLock"),
    ("modifierFn", "Fn"),
    ("modifierFnLock", "FnLock"),
    ("modifierHyper", "Hyper"),
    ("modifierNumLock", "NumLock"),
    ("modifierScrollLock", "ScrollLock"),
    ("modifierSuper", "Super"),
    ("modifierSymbol", "Symbol"),
    ("modifierSymbolLock", "SymbolLock"),
    ("shiftKey", "Shift"),
];

const ALT: usize = 0;
const CONTROL: usize = 1;
const META: usize = 2;
const SHIFT: usize = 13;

/// The modifier key state of a `MouseEvent` or `KeyboardEvent`: one bit
/// per entry of [`MODIFIERS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Modifiers(u16);

impl Modifiers {
    fn set(&mut self, index: usize, on: bool) {
        if on {
            self.0 |= 1 << index;
        } else {
            self.0 &= !(1 << index);
        }
    }

    fn get(self, index: usize) -> bool {
        self.0 & (1 << index) != 0
    }

    pub(super) fn ctrl(self) -> bool {
        self.get(CONTROL)
    }

    pub(super) fn shift(self) -> bool {
        self.get(SHIFT)
    }

    pub(super) fn alt(self) -> bool {
        self.get(ALT)
    }

    pub(super) fn meta(self) -> bool {
        self.get(META)
    }

    /// The engine's modifier keys (the platform key is Meta).
    pub(super) fn from_keys(keys: &crate::messages::Modifiers) -> Self {
        let mut m = Self::default();
        m.set(ALT, keys.alt);
        m.set(CONTROL, keys.control);
        m.set(META, keys.platform);
        m.set(SHIFT, keys.shift);
        m
    }

    /// Back to the engine's modifier keys.
    pub(super) fn to_keys(self) -> crate::messages::Modifiers {
        crate::messages::Modifiers {
            shift: self.shift(),
            control: self.ctrl(),
            alt: self.alt(),
            platform: self.meta(),
        }
    }

    /// UI Events `getModifierState(keyArg)`: false for names that are not
    /// modifier keys.
    fn state(self, key: &str) -> bool {
        MODIFIERS
            .iter()
            .position(|(_, name)| *name == key)
            .is_some_and(|i| self.get(i))
    }
}

/// `MouseEvent` state (UI Events "Interface MouseEvent", CSSOM View
/// "Extensions to the MouseEvent Interface", Pointer Lock's
/// `movementX`/`movementY`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Mouse {
    pub screen_x: f64,
    pub screen_y: f64,
    pub client_x: f64,
    pub client_y: f64,
    pub button: i16,
    pub buttons: u16,
    pub related: Option<EventTarget>,
    pub movement_x: f64,
    pub movement_y: f64,
    pub modifiers: Modifiers,
    /// Where a trusted event occurred in page coordinates (CSSOM View:
    /// `pageX`/`pageY` while the event is dispatched).
    pub page: Option<(f64, f64)>,
}

impl Mouse {
    /// The state of a trusted event the engine fires; `scroll` is the root
    /// scroll position.
    pub(super) fn trusted(m: &MouseInit, scroll: (f64, f64)) -> Self {
        Self {
            screen_x: m.screen_x,
            screen_y: m.screen_y,
            client_x: m.client_x,
            client_y: m.client_y,
            button: m.button,
            buttons: m.buttons,
            related: m.related_target.map(EventTarget::Node),
            movement_x: 0.0,
            movement_y: 0.0,
            modifiers: Modifiers::from_keys(&m.modifiers),
            page: Some((m.client_x + scroll.0, m.client_y + scroll.1)),
        }
    }
}

/// `PointerEvent` state (Pointer Events "PointerEvent interface").
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pointer {
    pub pointer_id: i32,
    pub width: f64,
    pub height: f64,
    pub pressure: f64,
    pub tangential_pressure: f64,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub twist: i32,
    pub altitude_angle: f64,
    pub azimuth_angle: f64,
    pub pointer_type: String,
    pub is_primary: bool,
    pub persistent_device_id: i32,
    pub coalesced: Vec<Object>,
    pub predicted: Vec<Object>,
}

impl Pointer {
    /// A mouse pointer (the only pointer the engine has): id 1, primary,
    /// pressure 0.5 while a button is down and 0 otherwise (Pointer
    /// Events: hardware without pressure support), perpendicular to the
    /// screen.
    pub(super) fn mouse(buttons: u16) -> Self {
        Self {
            pointer_id: 1,
            width: 1.0,
            height: 1.0,
            pressure: if buttons != 0 { 0.5 } else { 0.0 },
            tangential_pressure: 0.0,
            tilt_x: 0,
            tilt_y: 0,
            twist: 0,
            altitude_angle: FRAC_PI_2,
            azimuth_angle: 0.0,
            pointer_type: "mouse".to_string(),
            is_primary: true,
            persistent_device_id: 0,
            coalesced: Vec::new(),
            predicted: Vec::new(),
        }
    }
}

/// `WheelEvent` state (UI Events "Interface WheelEvent").
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Wheel {
    pub delta_x: f64,
    pub delta_y: f64,
    pub delta_z: f64,
    pub delta_mode: u32,
}

/// `KeyboardEvent` state (UI Events "Interface KeyboardEvent" and the
/// legacy `charCode`/`keyCode`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Keyboard {
    pub key: String,
    pub code: String,
    pub location: u32,
    pub repeat: bool,
    pub is_composing: bool,
    pub modifiers: Modifiers,
    pub char_code: u32,
    pub key_code: u32,
}

// ----- legacy key codes -----

/// UI Events "Legacy key models": the `keyCode` of a trusted `keydown`/
/// `keyup` (the fixed virtual key codes, the US layout's codes for
/// printable keys) or `keypress` (the character code).
pub(super) fn legacy_key_code(type_: &str, key: &str, code: &str) -> u32 {
    if type_ == "keypress" {
        return legacy_char_code(type_, key);
    }
    let fixed = match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" | "AltGraph" => 18,
        "Pause" => 19,
        "CapsLock" => 20,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        "Meta" => 91,
        "ContextMenu" => 93,
        "NumLock" => 144,
        "ScrollLock" => 145,
        _ => 0,
    };
    if fixed != 0 {
        return fixed;
    }
    if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return 111 + n;
    }
    if let Some(c) = code.strip_prefix("Key").and_then(single_char)
        && c.is_ascii_uppercase()
    {
        return u32::from(c);
    }
    if let Some(c) = code.strip_prefix("Digit").and_then(single_char)
        && c.is_ascii_digit()
    {
        return u32::from(c);
    }
    if let Some(c) = code.strip_prefix("Numpad").and_then(single_char)
        && let Some(d) = c.to_digit(10)
    {
        return 96 + d;
    }
    let by_code = match code {
        "NumpadMultiply" => 106,
        "NumpadAdd" => 107,
        "NumpadSubtract" => 109,
        "NumpadDecimal" => 110,
        "NumpadDivide" => 111,
        "NumpadEnter" => 13,
        "Semicolon" => 186,
        "Equal" => 187,
        "Comma" => 188,
        "Minus" => 189,
        "Period" => 190,
        "Slash" => 191,
        "Backquote" => 192,
        "BracketLeft" => 219,
        "Backslash" => 220,
        "BracketRight" => 221,
        "Quote" => 222,
        _ => 0,
    };
    if by_code != 0 {
        return by_code;
    }
    // A printable key without a known code: its unshifted ASCII value.
    match single_char(key) {
        Some(c) if c.is_ascii_alphanumeric() => u32::from(c.to_ascii_uppercase()),
        _ => 0,
    }
}

/// UI Events "Legacy key models": the `charCode` of a trusted `keypress`
/// (the character's code point; 13 for Enter), 0 for other events.
pub(super) fn legacy_char_code(type_: &str, key: &str) -> u32 {
    if type_ != "keypress" {
        return 0;
    }
    if key == "Enter" {
        return 13;
    }
    single_char(key).map_or(0, u32::from)
}

fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

// ----- PointerEvent tilt and angles -----

/// Pointer Events "Converting between tiltX/tiltY and altitudeAngle/
/// azimuthAngle": degrees of tilt to (altitude, azimuth) in radians.
fn tilt_to_spherical(tilt_x: i32, tilt_y: i32) -> (f64, f64) {
    let (tx, ty) = (f64::from(tilt_x), f64::from(tilt_y));
    let (tx_rad, ty_rad) = (tx.to_radians(), ty.to_radians());
    let azimuth = if tilt_x == 0 {
        if tilt_y > 0 {
            FRAC_PI_2
        } else if tilt_y < 0 {
            3.0 * FRAC_PI_2
        } else {
            0.0
        }
    } else if tilt_y == 0 {
        if tilt_x < 0 { PI } else { 0.0 }
    } else if tilt_x.abs() == 90 || tilt_y.abs() == 90 {
        0.0
    } else {
        let a = ty_rad.tan().atan2(tx_rad.tan());
        if a < 0.0 { a + 2.0 * PI } else { a }
    };
    let altitude = if tilt_x.abs() == 90 || tilt_y.abs() == 90 {
        0.0
    } else if tilt_x == 0 {
        FRAC_PI_2 - ty_rad.abs()
    } else if tilt_y == 0 {
        FRAC_PI_2 - tx_rad.abs()
    } else {
        (1.0 / (tx_rad.tan().powi(2) + ty_rad.tan().powi(2)).sqrt()).atan()
    };
    (altitude, azimuth)
}

/// The same conversion the other way: (altitude, azimuth) in radians to
/// whole degrees of tilt.
fn spherical_to_tilt(altitude: f64, azimuth: f64) -> (i32, i32) {
    let (tx, ty) = if altitude == 0.0 {
        let half = FRAC_PI_2;
        if azimuth == 0.0 || azimuth == 2.0 * PI {
            (half, 0.0)
        } else if azimuth == half {
            (0.0, half)
        } else if azimuth == PI {
            (-half, 0.0)
        } else if azimuth == 3.0 * half {
            (0.0, -half)
        } else if azimuth > 0.0 && azimuth < half {
            (half, half)
        } else if azimuth > half && azimuth < PI {
            (-half, half)
        } else if azimuth > PI && azimuth < 3.0 * half {
            (-half, -half)
        } else if azimuth > 3.0 * half && azimuth < 2.0 * PI {
            (half, -half)
        } else {
            (0.0, 0.0)
        }
    } else {
        let tan_alt = altitude.tan();
        (
            (azimuth.cos() / tan_alt).atan(),
            (azimuth.sin() / tan_alt).atan(),
        )
    };
    let degrees = |r: f64| {
        let d = r.to_degrees().round();
        if d.is_finite() {
            d.clamp(-90.0, 90.0) as i32
        } else {
            0
        }
    };
    (degrees(tx), degrees(ty))
}

// ----- conversions -----

/// WebIDL `float`: a finite double rounded to single precision.
fn float(realm: &mut dyn Realm, v: &Value) -> Result<f64, Throw> {
    let x = double(realm, v)?;
    let rounded = x as f32;
    if rounded.is_finite() {
        Ok(f64::from(rounded))
    } else {
        Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided float value is non-finite.",
        ))
    }
}

/// WebIDL `short`.
fn short(realm: &mut dyn Realm, v: &Value) -> Result<i16, Throw> {
    Ok(long(realm, v)? as i16)
}

/// `Window?` (UIEventInit `view`): only the Window or null.
fn view(realm: &mut dyn Realm, v: &Value) -> Result<bool, Throw> {
    match v {
        Value::Undefined | Value::Null => Ok(false),
        Value::Object(o) if *o == realm.global() => Ok(true),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to read the 'view' property: The provided value is not of type 'Window'.",
        )),
    }
}

/// A dictionary member, or `None` when it is undefined (members without a
/// default).
fn member(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<Option<Value>, Throw> {
    match dictionary_member(realm, dict, key)? {
        Value::Undefined => Ok(None),
        v => Ok(Some(v)),
    }
}

fn opt_double(realm: &mut dyn Realm, dict: &Value, key: &str, default: f64) -> Result<f64, Throw> {
    match member(realm, dict, key)? {
        Some(v) => double(realm, &v),
        None => Ok(default),
    }
}

fn opt_long(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<i32, Throw> {
    match member(realm, dict, key)? {
        Some(v) => long(realm, &v),
        None => Ok(0),
    }
}

fn opt_unsigned_long(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<u32, Throw> {
    match member(realm, dict, key)? {
        Some(v) => unsigned_long(realm, &v),
        None => Ok(0),
    }
}

fn opt_bool(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<bool, Throw> {
    Ok(boolean(&dictionary_member(realm, dict, key)?))
}

fn opt_string(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<String, Throw> {
    match member(realm, dict, key)? {
        Some(v) => dom_string(realm, &v),
        None => Ok(String::new()),
    }
}

/// `UIEventInit` (after `EventInit`): `detail`, `view`, `which`.
fn ui_init(realm: &mut dyn Realm, dict: &Value) -> Result<Ui, Throw> {
    let detail = opt_long(realm, dict, "detail")?;
    let view_value = dictionary_member(realm, dict, "view")?;
    let view = view(realm, &view_value)?;
    let which = opt_unsigned_long(realm, dict, "which")?;
    Ok(Ui {
        view,
        detail,
        which,
    })
}

/// `EventModifierInit` (after `UIEventInit`).
fn modifier_init(realm: &mut dyn Realm, dict: &Value) -> Result<Modifiers, Throw> {
    let mut modifiers = Modifiers::default();
    for (i, (key, _)) in MODIFIERS.iter().enumerate() {
        modifiers.set(i, opt_bool(realm, dict, key)?);
    }
    Ok(modifiers)
}

/// `MouseEventInit` (after `EventModifierInit`), with the related target's
/// object when it is an object target.
fn mouse_init(
    realm: &mut dyn Realm,
    dict: &Value,
) -> Result<(Mouse, Option<(u64, Object)>), Throw> {
    let button = match member(realm, dict, "button")? {
        Some(v) => short(realm, &v)?,
        None => 0,
    };
    let buttons = match member(realm, dict, "buttons")? {
        Some(v) => unsigned_short(realm, &v)?,
        None => 0,
    };
    let client_x = opt_double(realm, dict, "clientX", 0.0)?;
    let client_y = opt_double(realm, dict, "clientY", 0.0)?;
    let movement_x = opt_double(realm, dict, "movementX", 0.0)?;
    let movement_y = opt_double(realm, dict, "movementY", 0.0)?;
    let related_value = dictionary_member(realm, dict, "relatedTarget")?;
    let related = nullable_target(realm, &related_value, "relatedTarget")?;
    let screen_x = opt_double(realm, dict, "screenX", 0.0)?;
    let screen_y = opt_double(realm, dict, "screenY", 0.0)?;
    let (related, object) = split_target(related);
    Ok((
        Mouse {
            screen_x,
            screen_y,
            client_x,
            client_y,
            button,
            buttons,
            related,
            movement_x,
            movement_y,
            modifiers: Modifiers::default(),
            page: None,
        },
        object,
    ))
}

type FoundTarget = Option<(EventTarget, Option<Object>)>;

fn split_target(found: FoundTarget) -> (Option<EventTarget>, Option<(u64, Object)>) {
    match found {
        Some((EventTarget::Object(id), Some(object))) => {
            (Some(EventTarget::Object(id)), Some((id, object)))
        }
        Some((target, _)) => (Some(target), None),
        None => (None, None),
    }
}

/// Construct an event and remember its related target's object.
fn construct_with_related(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
    type_: String,
    init: super::Flags,
    fields: Fields,
    related: Option<(u64, Object)>,
) -> Result<Value, Throw> {
    let value = construct_event(realm, args, interface, type_, init, fields)?;
    if let Some((id, object)) = related
        && let Some(data) = super::super::webidl::data_of::<EventData>(realm, &value)
    {
        data.remember(id, object);
    }
    Ok(value)
}

// ----- constructors -----

fn construct_ui_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "UIEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let ui = ui_init(realm, dict)?;
    construct_event(realm, args, "UIEvent", type_, init, Fields::Ui(ui))
}

fn construct_focus_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "FocusEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let ui = ui_init(realm, dict)?;
    let related_value = dictionary_member(realm, dict, "relatedTarget")?;
    let related = nullable_target(realm, &related_value, "relatedTarget")?;
    let (related, object) = split_target(related);
    construct_with_related(
        realm,
        args,
        "FocusEvent",
        type_,
        init,
        Fields::Focus(ui, related),
        object,
    )
}

/// A converted `MouseEventInit`: the event flags, the `UIEventInit` and
/// `MouseEvent` state, and the related target's object (object targets).
type MouseEventInit = (super::Flags, Ui, Mouse, Option<(u64, Object)>);

/// The members a `MouseEvent`-derived constructor reads, in WebIDL order.
fn mouse_event_init(realm: &mut dyn Realm, dict: &Value) -> Result<MouseEventInit, Throw> {
    let init = event_init(realm, dict)?;
    let ui = ui_init(realm, dict)?;
    let modifiers = modifier_init(realm, dict)?;
    let (mut mouse, related) = mouse_init(realm, dict)?;
    mouse.modifiers = modifiers;
    Ok((init, ui, mouse, related))
}

fn construct_mouse_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "MouseEvent")?;
    let (init, ui, mouse, related) = mouse_event_init(realm, args.arg(1))?;
    construct_with_related(
        realm,
        args,
        "MouseEvent",
        type_,
        init,
        Fields::Mouse(ui, mouse),
        related,
    )
}

/// A `sequence<PointerEvent>` dictionary member.
fn pointer_events(realm: &mut dyn Realm, v: Option<Value>) -> Result<Vec<Object>, Throw> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    let items = sequence(realm, &v, MAX_POINTER_EVENT_LIST)?;
    let mut events = Vec::with_capacity(items.len());
    for item in items {
        let is_pointer = super::super::webidl::data_of::<EventData>(realm, &item)
            .is_some_and(|d| matches!(&*d.fields.borrow(), Fields::Pointer(..)));
        match item {
            Value::Object(o) if is_pointer => events.push(o),
            _ => {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "The provided value is not of type 'PointerEvent'.",
                ));
            }
        }
    }
    Ok(events)
}

fn construct_pointer_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "PointerEvent")?;
    let dict = args.arg(1).clone();
    let (init, ui, mouse, related) = mouse_event_init(realm, &dict)?;
    // PointerEventInit members in WebIDL order.
    let altitude = match member(realm, &dict, "altitudeAngle")? {
        Some(v) => Some(double(realm, &v)?),
        None => None,
    };
    let azimuth = match member(realm, &dict, "azimuthAngle")? {
        Some(v) => Some(double(realm, &v)?),
        None => None,
    };
    let coalesced_value = member(realm, &dict, "coalescedEvents")?;
    let coalesced = pointer_events(realm, coalesced_value)?;
    let height = opt_double(realm, &dict, "height", 1.0)?;
    let is_primary = opt_bool(realm, &dict, "isPrimary")?;
    let persistent_device_id = opt_long(realm, &dict, "persistentDeviceId")?;
    let pointer_id = opt_long(realm, &dict, "pointerId")?;
    let pointer_type = opt_string(realm, &dict, "pointerType")?;
    let predicted_value = member(realm, &dict, "predictedEvents")?;
    let predicted = pointer_events(realm, predicted_value)?;
    let pressure = match member(realm, &dict, "pressure")? {
        Some(v) => float(realm, &v)?,
        None => 0.0,
    };
    let tangential_pressure = match member(realm, &dict, "tangentialPressure")? {
        Some(v) => float(realm, &v)?,
        None => 0.0,
    };
    let tilt_x = match member(realm, &dict, "tiltX")? {
        Some(v) => Some(long(realm, &v)?),
        None => None,
    };
    let tilt_y = match member(realm, &dict, "tiltY")? {
        Some(v) => Some(long(realm, &v)?),
        None => None,
    };
    let twist = opt_long(realm, &dict, "twist")?;
    let width = opt_double(realm, &dict, "width", 1.0)?;
    // Pointer Events: tilt and angles that were not given are derived from
    // the ones that were; with neither, the pointer is perpendicular.
    let tilt_given = tilt_x.is_some() || tilt_y.is_some();
    let angles_given = altitude.is_some() || azimuth.is_some();
    let (tilt_x, tilt_y, altitude, azimuth) = match (tilt_given, angles_given) {
        (true, false) => {
            let (tx, ty) = (tilt_x.unwrap_or(0), tilt_y.unwrap_or(0));
            let (alt, az) = tilt_to_spherical(tx, ty);
            (tx, ty, alt, az)
        }
        (false, true) => {
            let (alt, az) = (altitude.unwrap_or(FRAC_PI_2), azimuth.unwrap_or(0.0));
            let (tx, ty) = spherical_to_tilt(alt, az);
            (tx, ty, alt, az)
        }
        _ => (
            tilt_x.unwrap_or(0),
            tilt_y.unwrap_or(0),
            altitude.unwrap_or(FRAC_PI_2),
            azimuth.unwrap_or(0.0),
        ),
    };
    let pointer = Pointer {
        pointer_id,
        width,
        height,
        pressure,
        tangential_pressure,
        tilt_x,
        tilt_y,
        twist,
        altitude_angle: altitude,
        azimuth_angle: azimuth,
        pointer_type,
        is_primary,
        persistent_device_id,
        coalesced,
        predicted,
    };
    construct_with_related(
        realm,
        args,
        "PointerEvent",
        type_,
        init,
        Fields::Pointer(ui, mouse, pointer),
        related,
    )
}

fn construct_wheel_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "WheelEvent")?;
    let dict = args.arg(1).clone();
    let (init, ui, mouse, related) = mouse_event_init(realm, &dict)?;
    let delta_mode = opt_unsigned_long(realm, &dict, "deltaMode")?;
    let delta_x = opt_double(realm, &dict, "deltaX", 0.0)?;
    let delta_y = opt_double(realm, &dict, "deltaY", 0.0)?;
    let delta_z = opt_double(realm, &dict, "deltaZ", 0.0)?;
    let wheel = Wheel {
        delta_x,
        delta_y,
        delta_z,
        delta_mode,
    };
    construct_with_related(
        realm,
        args,
        "WheelEvent",
        type_,
        init,
        Fields::Wheel(ui, mouse, wheel),
        related,
    )
}

fn construct_keyboard_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "KeyboardEvent")?;
    let dict = args.arg(1).clone();
    let init = event_init(realm, &dict)?;
    let ui = ui_init(realm, &dict)?;
    let modifiers = modifier_init(realm, &dict)?;
    // KeyboardEventInit with its legacy partial dictionary, in WebIDL
    // order.
    let char_code = opt_unsigned_long(realm, &dict, "charCode")?;
    let code = opt_string(realm, &dict, "code")?;
    let is_composing = opt_bool(realm, &dict, "isComposing")?;
    let key = opt_string(realm, &dict, "key")?;
    let key_code = opt_unsigned_long(realm, &dict, "keyCode")?;
    let location = opt_unsigned_long(realm, &dict, "location")?;
    let repeat = opt_bool(realm, &dict, "repeat")?;
    let keyboard = Keyboard {
        key,
        code,
        location,
        repeat,
        is_composing,
        modifiers,
        char_code,
        key_code,
    };
    construct_event(
        realm,
        args,
        "KeyboardEvent",
        type_,
        init,
        Fields::Keyboard(ui, keyboard),
    )
}

fn construct_input_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "InputEvent")?;
    let dict = args.arg(1).clone();
    let init = event_init(realm, &dict)?;
    let ui = ui_init(realm, &dict)?;
    let data_value = dictionary_member(realm, &dict, "data")?;
    let data = nullable_dom_string(realm, &data_value)?;
    let input_type = opt_string(realm, &dict, "inputType")?;
    let is_composing = opt_bool(realm, &dict, "isComposing")?;
    construct_event(
        realm,
        args,
        "InputEvent",
        type_,
        init,
        Fields::Input {
            ui,
            data,
            input_type,
            is_composing,
        },
    )
}

fn construct_composition_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "CompositionEvent")?;
    let dict = args.arg(1).clone();
    let init = event_init(realm, &dict)?;
    let ui = ui_init(realm, &dict)?;
    let data = opt_string(realm, &dict, "data")?;
    construct_event(
        realm,
        args,
        "CompositionEvent",
        type_,
        init,
        Fields::Composition(ui, data),
    )
}

// ----- UIEvent -----

macro_rules! getter {
    ($name:ident, |$f:ident| $body:expr) => {
        fn $name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            with_fields(realm, args, |$f: &Fields| $body)
        }
    };
}

fn get_view(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let is_window = with_fields(realm, args, |f| f.ui().map(|ui| ui.view))?;
    Ok(if is_window {
        Value::Object(realm.global())
    } else {
        Value::Null
    })
}

getter!(get_detail, |f| f.ui().map(|ui| Value::from(ui.detail)));

// UI Events legacy `which`: `button + 1` for mouse events, the key code
// (else the character code) for keyboard events, the init dictionary's
// value otherwise.
getter!(get_which, |f| {
    let which = match f {
        Fields::Mouse(_, m) | Fields::Pointer(_, m, _) | Fields::Wheel(_, m, _) => {
            u32::try_from(i32::from(m.button) + 1).unwrap_or(0)
        }
        Fields::Keyboard(_, k) if k.key_code != 0 => k.key_code,
        Fields::Keyboard(_, k) => k.char_code,
        _ => f.ui()?.which,
    };
    Some(Value::from(which))
});

/// `initUIEvent(type, bubbles, cancelable, view, detail)` (UI Events
/// legacy).
fn init_ui_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if data.fields.borrow().ui().is_none() {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    super::super::webidl::require_args(realm, args, 1, "initUIEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let view = view(realm, args.arg(3))?;
    let detail = long(realm, args.arg(4))?;
    if initialize(&data, type_, bubbles, cancelable)
        && let Some(ui) = data.fields.borrow_mut().ui_mut()
    {
        ui.view = view;
        ui.detail = detail;
    }
    Ok(Value::Undefined)
}

const UI_EVENT: InterfaceDef = InterfaceDef {
    name: "UIEvent",
    parent: Some("Event"),
    constructor: Some(construct_ui_event),
    constructor_length: 1,
    methods: &[MethodDef {
        name: "initUIEvent",
        length: 1,
        f: init_ui_event,
    }],
    attributes: &[
        AttributeDef {
            name: "view",
            get: get_view,
            set: None,
        },
        AttributeDef {
            name: "detail",
            get: get_detail,
            set: None,
        },
        AttributeDef {
            name: "which",
            get: get_which,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- FocusEvent -----

/// `relatedTarget` of a `FocusEvent` (`focus`) or a `MouseEvent`: each
/// interface's accessor accepts only events implementing it.
fn related_target(realm: &mut dyn Realm, args: &CallArgs<'_>, focus: bool) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    let related = {
        let fields = data.fields.borrow();
        let fits = if focus {
            matches!(&*fields, Fields::Focus(..))
        } else {
            fields.is_mouse()
        };
        if !fits {
            return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
        }
        fields.related()
    };
    match related {
        Some(target) => target_value(realm, Some(&data), target),
        None => Ok(Value::Null),
    }
}

fn get_related_target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related_target(realm, args, true)
}

fn get_mouse_related_target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    related_target(realm, args, false)
}

const FOCUS_EVENT: InterfaceDef = InterfaceDef {
    name: "FocusEvent",
    parent: Some("UIEvent"),
    constructor: Some(construct_focus_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[AttributeDef {
        name: "relatedTarget",
        get: get_related_target,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- MouseEvent -----

getter!(get_screen_x, |f| f
    .mouse()
    .map(|m| Value::Number(m.screen_x)));
getter!(get_screen_y, |f| f
    .mouse()
    .map(|m| Value::Number(m.screen_y)));
getter!(get_client_x, |f| f
    .mouse()
    .map(|m| Value::Number(m.client_x)));
getter!(get_client_y, |f| f
    .mouse()
    .map(|m| Value::Number(m.client_y)));
getter!(get_button, |f| f
    .mouse()
    .map(|m| Value::from(i32::from(m.button))));
getter!(get_buttons, |f| f
    .mouse()
    .map(|m| Value::from(u32::from(m.buttons))));
getter!(get_movement_x, |f| f
    .mouse()
    .map(|m| Value::Number(m.movement_x)));
getter!(get_movement_y, |f| f
    .mouse()
    .map(|m| Value::Number(m.movement_y)));
// The modifier attributes and `getModifierState` exist on both
// `MouseEvent` and `KeyboardEvent`; each interface's functions accept
// only events implementing it.
fn mouse_modifiers(f: &Fields) -> Option<Modifiers> {
    f.mouse().map(|m| m.modifiers)
}

fn key_modifiers(f: &Fields) -> Option<Modifiers> {
    match f {
        Fields::Keyboard(_, k) => Some(k.modifiers),
        _ => None,
    }
}

getter!(get_ctrl_key, |f| mouse_modifiers(f)
    .map(|m| Value::Bool(m.ctrl())));
getter!(get_shift_key, |f| mouse_modifiers(f)
    .map(|m| Value::Bool(m.shift())));
getter!(get_alt_key, |f| mouse_modifiers(f)
    .map(|m| Value::Bool(m.alt())));
getter!(get_meta_key, |f| mouse_modifiers(f)
    .map(|m| Value::Bool(m.meta())));
getter!(get_key_ctrl_key, |f| key_modifiers(f)
    .map(|m| Value::Bool(m.ctrl())));
getter!(get_key_shift_key, |f| key_modifiers(f)
    .map(|m| Value::Bool(m.shift())));
getter!(get_key_alt_key, |f| key_modifiers(f)
    .map(|m| Value::Bool(m.alt())));
getter!(get_key_meta_key, |f| key_modifiers(f)
    .map(|m| Value::Bool(m.meta())));

/// `getModifierState(keyArg)` (UI Events), with the brand check `of`
/// gives.
fn modifier_state(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    of: fn(&Fields) -> Option<Modifiers>,
) -> Result<Value, Throw> {
    let modifiers = with_fields(realm, args, of)?;
    super::super::webidl::require_args(realm, args, 1, "getModifierState")?;
    let key = dom_string(realm, args.arg(0))?;
    Ok(Value::Bool(modifiers.state(&key)))
}

fn get_modifier_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    modifier_state(realm, args, mouse_modifiers)
}

fn get_key_modifier_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    modifier_state(realm, args, key_modifiers)
}

/// CSSOM View `pageX`/`pageY`: where a trusted event occurred while it is
/// dispatched, else `clientX/Y` plus the root scroll position.
fn page_coordinates(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(f64, f64), Throw> {
    let data = this_event(realm, args)?;
    let (client, page) = {
        let fields = data.fields.borrow();
        match fields.mouse() {
            Some(m) => ((m.client_x, m.client_y), m.page),
            None => return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
        }
    };
    if data.core.borrow().is_dispatching()
        && let Some(page) = page
    {
        return Ok(page);
    }
    let (sx, sy) = host(realm)?.bindings.events.root_scroll.get();
    Ok((client.0 + sx, client.1 + sy))
}

fn get_page_x(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(page_coordinates(realm, args)?.0))
}

fn get_page_y(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(page_coordinates(realm, args)?.1))
}

/// The page coordinates of `node`'s padding edge origin: its first box in
/// the last layout, inside its used border widths.
fn padding_origin(page: &Page, node: ferrite_dom::NodeId) -> Option<(f64, f64)> {
    let rect = page
        .layout_tree()
        .border_boxes(node)
        .into_iter()
        .find(|r| r.is_finite())?;
    let (top, left) = page.styles().get(node).map_or((0.0, 0.0), |style| {
        let width = |i: usize| {
            style.border.sides.get(i).map_or(0.0, |side| {
                if matches!(
                    side.style,
                    ferrite_css::values::LineStyle::None | ferrite_css::values::LineStyle::Hidden
                ) || !side.width.is_finite()
                {
                    0.0
                } else {
                    side.width.max(0.0)
                }
            })
        };
        (width(0), width(3))
    });
    Some((
        f64::from(rect.min_x() + left),
        f64::from(rect.min_y() + top),
    ))
}

/// CSSOM View `offsetX`/`offsetY`: relative to the target's padding edge
/// while the event is dispatched, else `pageX`/`pageY`.
fn offset_coordinates(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(f64, f64), Throw> {
    let (px, py) = page_coordinates(realm, args)?;
    let data = this_event(realm, args)?;
    let (dispatching, target) = {
        let core = data.core.borrow();
        (core.is_dispatching(), core.target())
    };
    let node = match target_node(target) {
        Some(node) if dispatching => node,
        _ => return Ok((px, py)),
    };
    Ok(match with_page(realm, |page| padding_origin(page, node))? {
        Some((ox, oy)) => (px - ox, py - oy),
        None => (px, py),
    })
}

fn get_offset_x(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(offset_coordinates(realm, args)?.0))
}

fn get_offset_y(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(offset_coordinates(realm, args)?.1))
}

/// `initMouseEvent(...)` (UI Events legacy), arguments in declaration
/// order.
fn init_mouse_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if data.fields.borrow().mouse().is_none() {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    super::super::webidl::require_args(realm, args, 1, "initMouseEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let view = view(realm, args.arg(3))?;
    let detail = long(realm, args.arg(4))?;
    let screen_x = long(realm, args.arg(5))?;
    let screen_y = long(realm, args.arg(6))?;
    let client_x = long(realm, args.arg(7))?;
    let client_y = long(realm, args.arg(8))?;
    let ctrl = boolean(args.arg(9));
    let alt = boolean(args.arg(10));
    let shift = boolean(args.arg(11));
    let meta = boolean(args.arg(12));
    let button = short(realm, args.arg(13))?;
    let related = nullable_target(realm, args.arg(14), "relatedTarget")?;
    let (related, object) = split_target(related);
    if !initialize(&data, type_, bubbles, cancelable) {
        return Ok(Value::Undefined);
    }
    {
        let mut fields = data.fields.borrow_mut();
        if let Some(ui) = fields.ui_mut() {
            ui.view = view;
            ui.detail = detail;
        }
        if let Some(m) = fields.mouse_mut() {
            m.screen_x = f64::from(screen_x);
            m.screen_y = f64::from(screen_y);
            m.client_x = f64::from(client_x);
            m.client_y = f64::from(client_y);
            m.modifiers.set(CONTROL, ctrl);
            m.modifiers.set(ALT, alt);
            m.modifiers.set(SHIFT, shift);
            m.modifiers.set(META, meta);
            m.button = button;
            m.related = related;
            m.page = None;
        }
    }
    data.core.borrow_mut().set_related_target(related);
    if let Some((id, object)) = object {
        data.remember(id, object);
    }
    Ok(Value::Undefined)
}

const MOUSE_EVENT: InterfaceDef = InterfaceDef {
    name: "MouseEvent",
    parent: Some("UIEvent"),
    constructor: Some(construct_mouse_event),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "getModifierState",
            length: 1,
            f: get_modifier_state,
        },
        MethodDef {
            name: "initMouseEvent",
            length: 1,
            f: init_mouse_event,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "screenX",
            get: get_screen_x,
            set: None,
        },
        AttributeDef {
            name: "screenY",
            get: get_screen_y,
            set: None,
        },
        AttributeDef {
            name: "clientX",
            get: get_client_x,
            set: None,
        },
        AttributeDef {
            name: "clientY",
            get: get_client_y,
            set: None,
        },
        AttributeDef {
            name: "ctrlKey",
            get: get_ctrl_key,
            set: None,
        },
        AttributeDef {
            name: "shiftKey",
            get: get_shift_key,
            set: None,
        },
        AttributeDef {
            name: "altKey",
            get: get_alt_key,
            set: None,
        },
        AttributeDef {
            name: "metaKey",
            get: get_meta_key,
            set: None,
        },
        AttributeDef {
            name: "button",
            get: get_button,
            set: None,
        },
        AttributeDef {
            name: "buttons",
            get: get_buttons,
            set: None,
        },
        AttributeDef {
            name: "relatedTarget",
            get: get_mouse_related_target,
            set: None,
        },
        AttributeDef {
            name: "pageX",
            get: get_page_x,
            set: None,
        },
        AttributeDef {
            name: "pageY",
            get: get_page_y,
            set: None,
        },
        AttributeDef {
            name: "x",
            get: get_client_x,
            set: None,
        },
        AttributeDef {
            name: "y",
            get: get_client_y,
            set: None,
        },
        AttributeDef {
            name: "offsetX",
            get: get_offset_x,
            set: None,
        },
        AttributeDef {
            name: "offsetY",
            get: get_offset_y,
            set: None,
        },
        AttributeDef {
            name: "movementX",
            get: get_movement_x,
            set: None,
        },
        AttributeDef {
            name: "movementY",
            get: get_movement_y,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- PointerEvent -----

fn pointer(f: &Fields) -> Option<&Pointer> {
    match f {
        Fields::Pointer(_, _, p) => Some(p),
        _ => None,
    }
}

getter!(get_pointer_id, |f| pointer(f)
    .map(|p| Value::from(p.pointer_id)));
getter!(get_width, |f| pointer(f).map(|p| Value::Number(p.width)));
getter!(get_height, |f| pointer(f).map(|p| Value::Number(p.height)));
getter!(get_pressure, |f| pointer(f)
    .map(|p| Value::Number(p.pressure)));
getter!(get_tangential_pressure, |f| pointer(f)
    .map(|p| Value::Number(p.tangential_pressure)));
getter!(get_tilt_x, |f| pointer(f).map(|p| Value::from(p.tilt_x)));
getter!(get_tilt_y, |f| pointer(f).map(|p| Value::from(p.tilt_y)));
getter!(get_twist, |f| pointer(f).map(|p| Value::from(p.twist)));
getter!(get_altitude_angle, |f| pointer(f)
    .map(|p| Value::Number(p.altitude_angle)));
getter!(get_azimuth_angle, |f| pointer(f)
    .map(|p| Value::Number(p.azimuth_angle)));
getter!(get_pointer_type, |f| pointer(f)
    .map(|p| Value::from(p.pointer_type.as_str())));
getter!(get_is_primary, |f| pointer(f)
    .map(|p| Value::Bool(p.is_primary)));
getter!(get_persistent_device_id, |f| pointer(f)
    .map(|p| Value::from(p.persistent_device_id)));

/// `getCoalescedEvents()`: the coalesced events the event was created
/// with (none for the engine's events, which are never coalesced).
fn get_coalesced_events(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let events = with_fields(realm, args, |f| pointer(f).map(|p| p.coalesced.clone()))?;
    let items = events.into_iter().map(Value::Object).collect();
    Ok(Value::Object(realm.new_array(items)))
}

/// `getPredictedEvents()`: the predicted events the event was created
/// with (none for the engine's events).
fn get_predicted_events(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let events = with_fields(realm, args, |f| pointer(f).map(|p| p.predicted.clone()))?;
    let items = events.into_iter().map(Value::Object).collect();
    Ok(Value::Object(realm.new_array(items)))
}

const POINTER_EVENT: InterfaceDef = InterfaceDef {
    name: "PointerEvent",
    parent: Some("MouseEvent"),
    constructor: Some(construct_pointer_event),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "getCoalescedEvents",
            length: 0,
            f: get_coalesced_events,
        },
        MethodDef {
            name: "getPredictedEvents",
            length: 0,
            f: get_predicted_events,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "pointerId",
            get: get_pointer_id,
            set: None,
        },
        AttributeDef {
            name: "width",
            get: get_width,
            set: None,
        },
        AttributeDef {
            name: "height",
            get: get_height,
            set: None,
        },
        AttributeDef {
            name: "pressure",
            get: get_pressure,
            set: None,
        },
        AttributeDef {
            name: "tangentialPressure",
            get: get_tangential_pressure,
            set: None,
        },
        AttributeDef {
            name: "tiltX",
            get: get_tilt_x,
            set: None,
        },
        AttributeDef {
            name: "tiltY",
            get: get_tilt_y,
            set: None,
        },
        AttributeDef {
            name: "twist",
            get: get_twist,
            set: None,
        },
        AttributeDef {
            name: "altitudeAngle",
            get: get_altitude_angle,
            set: None,
        },
        AttributeDef {
            name: "azimuthAngle",
            get: get_azimuth_angle,
            set: None,
        },
        AttributeDef {
            name: "pointerType",
            get: get_pointer_type,
            set: None,
        },
        AttributeDef {
            name: "isPrimary",
            get: get_is_primary,
            set: None,
        },
        AttributeDef {
            name: "persistentDeviceId",
            get: get_persistent_device_id,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- WheelEvent -----

fn wheel(f: &Fields) -> Option<&Wheel> {
    match f {
        Fields::Wheel(_, _, w) => Some(w),
        _ => None,
    }
}

getter!(get_delta_x, |f| wheel(f).map(|w| Value::Number(w.delta_x)));
getter!(get_delta_y, |f| wheel(f).map(|w| Value::Number(w.delta_y)));
getter!(get_delta_z, |f| wheel(f).map(|w| Value::Number(w.delta_z)));
getter!(get_delta_mode, |f| wheel(f)
    .map(|w| Value::from(w.delta_mode)));

const WHEEL_EVENT: InterfaceDef = InterfaceDef {
    name: "WheelEvent",
    parent: Some("MouseEvent"),
    constructor: Some(construct_wheel_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "deltaX",
            get: get_delta_x,
            set: None,
        },
        AttributeDef {
            name: "deltaY",
            get: get_delta_y,
            set: None,
        },
        AttributeDef {
            name: "deltaZ",
            get: get_delta_z,
            set: None,
        },
        AttributeDef {
            name: "deltaMode",
            get: get_delta_mode,
            set: None,
        },
    ],
    constants: &[
        ConstantDef {
            name: "DOM_DELTA_PIXEL",
            value: 0.0,
        },
        ConstantDef {
            name: "DOM_DELTA_LINE",
            value: 1.0,
        },
        ConstantDef {
            name: "DOM_DELTA_PAGE",
            value: 2.0,
        },
    ],
    static_methods: &[],
    global: true,
};

// ----- KeyboardEvent -----

fn keyboard(f: &Fields) -> Option<&Keyboard> {
    match f {
        Fields::Keyboard(_, k) => Some(k),
        _ => None,
    }
}

getter!(get_key, |f| keyboard(f)
    .map(|k| Value::from(k.key.as_str())));
getter!(get_code, |f| keyboard(f)
    .map(|k| Value::from(k.code.as_str())));
getter!(get_location, |f| keyboard(f)
    .map(|k| Value::from(k.location)));
getter!(get_repeat, |f| keyboard(f).map(|k| Value::Bool(k.repeat)));
getter!(get_keyboard_is_composing, |f| keyboard(f)
    .map(|k| Value::Bool(k.is_composing)));
getter!(get_char_code, |f| keyboard(f)
    .map(|k| Value::from(k.char_code)));
getter!(get_key_code, |f| keyboard(f)
    .map(|k| Value::from(k.key_code)));

/// `initKeyboardEvent(...)` (UI Events legacy), arguments in declaration
/// order.
fn init_keyboard_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if keyboard(&data.fields.borrow()).is_none() {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    super::super::webidl::require_args(realm, args, 1, "initKeyboardEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let view = view(realm, args.arg(3))?;
    let key = match args.arg(4) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let location = unsigned_long(realm, args.arg(5))?;
    let ctrl = boolean(args.arg(6));
    let alt = boolean(args.arg(7));
    let shift = boolean(args.arg(8));
    let meta = boolean(args.arg(9));
    if !initialize(&data, type_, bubbles, cancelable) {
        return Ok(Value::Undefined);
    }
    if let Fields::Keyboard(ui, k) = &mut *data.fields.borrow_mut() {
        ui.view = view;
        k.key = key;
        k.location = location;
        k.modifiers.set(CONTROL, ctrl);
        k.modifiers.set(ALT, alt);
        k.modifiers.set(SHIFT, shift);
        k.modifiers.set(META, meta);
    }
    Ok(Value::Undefined)
}

const KEYBOARD_EVENT: InterfaceDef = InterfaceDef {
    name: "KeyboardEvent",
    parent: Some("UIEvent"),
    constructor: Some(construct_keyboard_event),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "getModifierState",
            length: 1,
            f: get_key_modifier_state,
        },
        MethodDef {
            name: "initKeyboardEvent",
            length: 1,
            f: init_keyboard_event,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "key",
            get: get_key,
            set: None,
        },
        AttributeDef {
            name: "code",
            get: get_code,
            set: None,
        },
        AttributeDef {
            name: "location",
            get: get_location,
            set: None,
        },
        AttributeDef {
            name: "ctrlKey",
            get: get_key_ctrl_key,
            set: None,
        },
        AttributeDef {
            name: "shiftKey",
            get: get_key_shift_key,
            set: None,
        },
        AttributeDef {
            name: "altKey",
            get: get_key_alt_key,
            set: None,
        },
        AttributeDef {
            name: "metaKey",
            get: get_key_meta_key,
            set: None,
        },
        AttributeDef {
            name: "repeat",
            get: get_repeat,
            set: None,
        },
        AttributeDef {
            name: "isComposing",
            get: get_keyboard_is_composing,
            set: None,
        },
        AttributeDef {
            name: "charCode",
            get: get_char_code,
            set: None,
        },
        AttributeDef {
            name: "keyCode",
            get: get_key_code,
            set: None,
        },
    ],
    constants: &[
        ConstantDef {
            name: "DOM_KEY_LOCATION_STANDARD",
            value: 0.0,
        },
        ConstantDef {
            name: "DOM_KEY_LOCATION_LEFT",
            value: 1.0,
        },
        ConstantDef {
            name: "DOM_KEY_LOCATION_RIGHT",
            value: 2.0,
        },
        ConstantDef {
            name: "DOM_KEY_LOCATION_NUMPAD",
            value: 3.0,
        },
    ],
    static_methods: &[],
    global: true,
};

// ----- InputEvent and CompositionEvent -----

getter!(get_input_data, |f| match f {
    Fields::Input { data, .. } => Some(data.clone().map_or(Value::Null, Value::String)),
    _ => None,
});
getter!(get_input_is_composing, |f| match f {
    Fields::Input { is_composing, .. } => Some(Value::Bool(*is_composing)),
    _ => None,
});
getter!(get_input_type, |f| match f {
    Fields::Input { input_type, .. } => Some(Value::from(input_type.as_str())),
    _ => None,
});

const INPUT_EVENT: InterfaceDef = InterfaceDef {
    name: "InputEvent",
    parent: Some("UIEvent"),
    constructor: Some(construct_input_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "data",
            get: get_input_data,
            set: None,
        },
        AttributeDef {
            name: "isComposing",
            get: get_input_is_composing,
            set: None,
        },
        AttributeDef {
            name: "inputType",
            get: get_input_type,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

getter!(get_composition_data, |f| match f {
    Fields::Composition(_, data) => Some(Value::from(data.as_str())),
    _ => None,
});

/// `initCompositionEvent(type, bubbles, cancelable, view, data)` (UI
/// Events legacy).
fn init_composition_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if !matches!(&*data.fields.borrow(), Fields::Composition(..)) {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    super::super::webidl::require_args(realm, args, 1, "initCompositionEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let view = view(realm, args.arg(3))?;
    let text = match args.arg(4) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    if initialize(&data, type_, bubbles, cancelable)
        && let Fields::Composition(ui, d) = &mut *data.fields.borrow_mut()
    {
        ui.view = view;
        *d = text;
    }
    Ok(Value::Undefined)
}

const COMPOSITION_EVENT: InterfaceDef = InterfaceDef {
    name: "CompositionEvent",
    parent: Some("UIEvent"),
    constructor: Some(construct_composition_event),
    constructor_length: 1,
    methods: &[MethodDef {
        name: "initCompositionEvent",
        length: 1,
        f: init_composition_event,
    }],
    attributes: &[AttributeDef {
        name: "data",
        get: get_composition_data,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in [
        &UI_EVENT,
        &FOCUS_EVENT,
        &MOUSE_EVENT,
        &POINTER_EVENT,
        &WHEEL_EVENT,
        &KEYBOARD_EVENT,
        &INPUT_EVENT,
        &COMPOSITION_EVENT,
    ] {
        realm.define_interface(def)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_key_codes() {
        assert_eq!(legacy_key_code("keydown", "a", "KeyA"), 65);
        assert_eq!(legacy_key_code("keyup", "A", "KeyA"), 65);
        assert_eq!(legacy_key_code("keydown", "1", "Digit1"), 49);
        assert_eq!(legacy_key_code("keydown", "!", "Digit1"), 49);
        assert_eq!(legacy_key_code("keydown", "Enter", "Enter"), 13);
        assert_eq!(legacy_key_code("keydown", "ArrowDown", "ArrowDown"), 40);
        assert_eq!(legacy_key_code("keydown", "F5", "F5"), 116);
        assert_eq!(legacy_key_code("keydown", "7", "Numpad7"), 103);
        assert_eq!(legacy_key_code("keydown", ";", "Semicolon"), 186);
        assert_eq!(legacy_key_code("keydown", "é", ""), 0);
        assert_eq!(legacy_key_code("keypress", "a", "KeyA"), 97);
        assert_eq!(legacy_char_code("keypress", "Enter"), 13);
        assert_eq!(legacy_char_code("keydown", "a"), 0);
        assert_eq!(legacy_char_code("keypress", "€"), 0x20ac);
    }

    #[test]
    fn tilt_and_angles_round_trip() {
        let (alt, az) = tilt_to_spherical(0, 0);
        assert!((alt - FRAC_PI_2).abs() < 1e-9 && az == 0.0);
        let (alt, az) = tilt_to_spherical(45, 0);
        assert!((alt - PI / 4.0).abs() < 1e-9 && az == 0.0);
        assert_eq!(spherical_to_tilt(PI / 4.0, 0.0), (45, 0));
        assert_eq!(spherical_to_tilt(0.0, PI), (-90, 0));
        assert_eq!(spherical_to_tilt(FRAC_PI_2, 0.0), (0, 0));
        let (alt, az) = tilt_to_spherical(30, 30);
        assert_eq!(spherical_to_tilt(alt, az), (30, 30));
        assert_eq!(tilt_to_spherical(90, 10).0, 0.0);
    }

    #[test]
    fn modifier_state_names() {
        let mut m = Modifiers::default();
        m.set(CONTROL, true);
        m.set(4, true);
        assert!(m.state("Control") && m.state("CapsLock"));
        assert!(!m.state("Shift") && !m.state("control") && !m.state("Accel"));
        assert!(m.ctrl() && !m.alt() && !m.meta() && !m.shift());
        let keys = m.to_keys();
        assert!(keys.control && !keys.platform);
    }
}
