//! The global object: `Window` (HTML §7.2), `Navigator`, `Screen`,
//! `Performance`, timers (HTML §8.6), `queueMicrotask` (§8.7), simple
//! dialogs (§8.8.1), animation frames (§8.10), idle callbacks
//! (Cooperative Scheduling of Background Tasks) and `btoa`/`atob` (§8.3).
//!
//! `Window` is a `[Global]` interface, so its attributes and operations
//! live on the global object itself rather than on `Window.prototype`
//! (WebIDL `[Global]`: such an interface's regular members are defined
//! on the object implementing it), as in every browser:
//! `Object.getOwnPropertyDescriptor(window, "setTimeout")` exists and
//! `Window.prototype.setTimeout` does not. `[LegacyUnforgeable]` members
//! (`window`, `document`, `top`) are non-configurable; `[Replaceable]`
//! ones are replaced by a data property when assigned. Operations called
//! with an `undefined`/`null` `this` use the global (WebIDL: "if
//! thisValue is null or undefined, set O to the realm's global object").
//!
//! Approximations, documented where they apply: the screen is the layout
//! viewport (no monitor information reaches the engine), the outer window
//! size is the viewport size, and there is no dialog UI (HTML lets user
//! agents skip simple dialogs; `alert`/`confirm`/`prompt`/`print` record a
//! compatibility note and return what a dismissed dialog returns).

pub(crate) mod base64;
mod navigator;
mod timers;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{
    CallArgs, ErrorKind, InterfaceDef, NativeFn, Object, PropertyDef, Realm, Throw, Value,
};
use url::{Host, Url};

pub(crate) use timers::{IdleCallbacks, new_idle_deadline};

use super::webidl::{dom_string, require_args};
use super::{host, with_doc, with_page, wrap};
use crate::internal_pages::ellipsize;
use crate::script::scheduler::Clock;
use crate::script::{ConsoleLevel, ScriptHost};

/// HTML §7.2.2 `Window`. Its members are defined on the global object
/// (see the module docs), so the interface itself declares none.
pub(crate) const WINDOW: InterfaceDef = InterfaceDef {
    name: "Window",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// NavigatorID `platform`, as the major browsers report it.
pub(crate) const PLATFORM: &str = if cfg!(target_os = "macos") {
    "MacIntel"
} else if cfg!(target_os = "windows") {
    "Win32"
} else if cfg!(target_arch = "aarch64") {
    "Linux aarch64"
} else {
    "Linux x86_64"
};

/// Longest detail recorded with a compatibility note.
const MAX_NOTE_DETAIL: usize = 200;

/// What `navigator` reports, from the network configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigatorInfo {
    /// The `User-Agent` header the network layer sends.
    pub user_agent: String,
    /// The user's preferred languages, most preferred first (from the
    /// `Accept-Language` header). Never empty.
    pub languages: Vec<String>,
}

impl NavigatorInfo {
    /// The information for what the network layer reports about the client.
    pub(crate) fn from_client(client: &ferrite_net::ClientInfo) -> Self {
        Self {
            user_agent: client.user_agent.clone(),
            languages: languages_from_accept_language(&client.accept_language),
        }
    }

    /// NavigatorID `appVersion`: the user agent string after "Mozilla/";
    /// a user agent string without that prefix gives "5.0 (platform)".
    fn app_version(&self) -> String {
        match self.user_agent.strip_prefix("Mozilla/") {
            Some(rest) if rest.starts_with("5.0 (") => rest.to_string(),
            _ => format!("5.0 ({PLATFORM})"),
        }
    }
}

impl Default for NavigatorInfo {
    fn default() -> Self {
        Self::from_client(&ferrite_net::ClientInfo::from(
            &ferrite_net::NetConfig::default(),
        ))
    }
}

/// The language tags of an `Accept-Language` value, in order, without
/// quality values or duplicates (`"en-US"` when none are given).
fn languages_from_accept_language(value: &str) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    for item in value.split(',').take(64) {
        let tag = item.split(';').next().unwrap_or("").trim();
        if tag.is_empty() || tag == "*" || languages.iter().any(|l| l == tag) {
            continue;
        }
        languages.push(tag.to_string());
    }
    if languages.is_empty() {
        languages.push("en-US".to_string());
    }
    languages
}

/// Objects created once per realm (`[SameObject]` attributes).
#[derive(Default)]
pub(crate) struct Cached {
    navigator: Option<Object>,
    screen: Option<Object>,
    performance: Option<Object>,
    /// `navigator.languages`.
    pub(crate) languages: Option<Object>,
}

/// The viewport the window's CSSOM View attributes report, kept current
/// by the engine ([`crate::script::ScriptRuntime::set_view`]): the page
/// does not know its scroll position, which the engine owns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    /// The layout viewport's size in CSS px.
    pub width: f64,
    pub height: f64,
    /// CSS px per device pixel (page zoom included).
    pub device_pixel_ratio: f64,
    /// The root scroll position in CSS px.
    pub scroll_x: f64,
    pub scroll_y: f64,
}

impl Default for View {
    fn default() -> Self {
        Self {
            width: 800.0,
            height: 600.0,
            device_pixel_ratio: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
        }
    }
}

/// This area's per-realm state ([`super::State`]).
pub(crate) struct WindowState {
    /// The document's clock ([`crate::script::scheduler`]).
    pub(crate) clock: RefCell<Clock>,
    /// HTML §8.6: the currently running task's timer nesting level (the
    /// level of the timer task running, 0 outside timer tasks).
    pub(crate) timer_nesting: Cell<u32>,
    /// The viewport as the engine last reported it.
    pub(crate) view: Cell<View>,
    /// `requestIdleCallback` callbacks.
    pub(crate) idle: RefCell<IdleCallbacks>,
    pub(crate) navigator_info: RefCell<NavigatorInfo>,
    /// `performance.timeOrigin`: the time origin in milliseconds since the
    /// Unix epoch.
    pub(crate) time_origin_unix_ms: Cell<f64>,
    /// The browsing context's name (`window.name`).
    name: RefCell<String>,
    pub(crate) cached: RefCell<Cached>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            clock: RefCell::new(Clock::default()),
            timer_nesting: Cell::new(0),
            view: Cell::new(View::default()),
            idle: RefCell::new(IdleCallbacks::default()),
            navigator_info: RefCell::new(NavigatorInfo::default()),
            time_origin_unix_ms: Cell::new(unix_ms(SystemTime::now())),
            name: RefCell::new(String::new()),
            cached: RefCell::new(Cached::default()),
        }
    }
}

/// Milliseconds since the Unix epoch, coarsened to 100 µs like every
/// `DOMHighResTimeStamp` (0 for times before the epoch).
fn unix_ms(t: SystemTime) -> f64 {
    let micros = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros());
    (micros / 100) as f64 / 10.0
}

/// Set up `state` for a newly committed document: its clock, the
/// navigator information, and the wall-clock time of `time_origin` (an
/// instant on `clock`).
pub(crate) fn attach(
    state: &WindowState,
    clock: Clock,
    navigator: NavigatorInfo,
    time_origin: Instant,
) {
    // The wall-clock time at the time origin: now, minus how long ago
    // the origin was on the document's clock.
    let ago = clock.now().saturating_duration_since(time_origin);
    let origin = SystemTime::now().checked_sub(ago).unwrap_or(UNIX_EPOCH);
    state.time_origin_unix_ms.set(unix_ms(origin));
    *state.clock.borrow_mut() = clock;
    *state.navigator_info.borrow_mut() = navigator;
}

/// The current time on the document's clock.
pub(crate) fn now(host: &ScriptHost) -> Instant {
    host.bindings.window.clock.borrow().now()
}

/// The brand check of `Window` members: `this` is the global object, or
/// `undefined`/`null` (which stand for it); "Illegal invocation"
/// otherwise.
pub(crate) fn this_window(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    match args.this {
        Value::Undefined | Value::Null => Ok(()),
        Value::Object(o) if *o == realm.global() => Ok(()),
        _ => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

/// Define `Window`, `Navigator`, `Screen`, `Performance` and
/// `IdleDeadline`, make the global object a `Window` (its prototype chain
/// is `Window.prototype` → `EventTarget.prototype`), and define the
/// `Window` members on it.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&WINDOW)?;
    realm.define_interface(&navigator::NAVIGATOR)?;
    realm.define_interface(&navigator::SCREEN)?;
    realm.define_interface(&navigator::PERFORMANCE)?;
    realm.define_interface(&timers::IDLE_DEADLINE)?;
    let global = realm.global();
    if let Some(proto) = realm.interface_prototype("Window") {
        realm.set_prototype(&global, Some(&proto))?;
    }
    define_window_members(realm, OPERATIONS, ATTRIBUTES)
}

/// Define `Window` members on the global object (see the module docs):
/// `operations` as (name, length, steps), then `attributes`. Areas outside
/// this module add their partial `Window` interfaces with it; the steps
/// start with [`this_window`].
pub(crate) fn define_window_members(
    realm: &mut dyn Realm,
    operations: &[(&str, u32, NativeFn)],
    attributes: &[GlobalAttribute],
) -> Result<(), Throw> {
    let global = realm.global();
    for &(name, length, f) in operations {
        let function = realm.new_function(name, length, f, None);
        realm.define_property(
            &global,
            name,
            PropertyDef::Data {
                value: Value::Object(function),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    for attribute in attributes {
        realm.define_property(
            &global,
            attribute.name,
            PropertyDef::Accessor {
                get: Some(attribute.get),
                set: attribute.set,
                enumerable: true,
                configurable: !attribute.unforgeable,
            },
        )?;
    }
    Ok(())
}

/// A `Window` attribute defined on the global object.
pub(crate) struct GlobalAttribute {
    name: &'static str,
    get: NativeFn,
    set: Option<NativeFn>,
    /// `[LegacyUnforgeable]`: non-configurable.
    unforgeable: bool,
}

pub(crate) const fn readonly(name: &'static str, get: NativeFn) -> GlobalAttribute {
    GlobalAttribute {
        name,
        get,
        set: None,
        unforgeable: false,
    }
}

pub(crate) const fn unforgeable(name: &'static str, get: NativeFn) -> GlobalAttribute {
    GlobalAttribute {
        name,
        get,
        set: None,
        unforgeable: true,
    }
}

/// `[LegacyUnforgeable, PutForwards=…]`: a non-configurable accessor
/// whose setter forwards the assignment.
pub(crate) const fn unforgeable_forwarding(
    name: &'static str,
    get: NativeFn,
    set: NativeFn,
) -> GlobalAttribute {
    GlobalAttribute {
        name,
        get,
        set: Some(set),
        unforgeable: true,
    }
}

pub(crate) const fn writable(name: &'static str, get: NativeFn, set: NativeFn) -> GlobalAttribute {
    GlobalAttribute {
        name,
        get,
        set: Some(set),
        unforgeable: false,
    }
}

/// `[Replaceable] readonly attribute`: assigning defines an own data
/// property with the assigned value (WebIDL `[Replaceable]`: the
/// attribute setter performs CreateDataPropertyOrThrow on `this`).
macro_rules! replaceable {
    ($($setter:ident = $name:literal),* $(,)?) => {
        $(
            fn $setter(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                replace(realm, args, $name)
            }
        )*
    };
}

replaceable!(
    set_self = "self",
    set_frames = "frames",
    set_length = "length",
    set_parent = "parent",
    set_origin = "origin",
    set_client_information = "clientInformation",
    set_screen = "screen",
    set_performance = "performance",
    set_inner_width = "innerWidth",
    set_inner_height = "innerHeight",
    set_outer_width = "outerWidth",
    set_outer_height = "outerHeight",
    set_device_pixel_ratio = "devicePixelRatio",
    set_scroll_x = "scrollX",
    set_scroll_y = "scrollY",
    set_page_x_offset = "pageXOffset",
    set_page_y_offset = "pageYOffset",
    set_screen_x = "screenX",
    set_screen_y = "screenY",
    set_screen_left = "screenLeft",
    set_screen_top = "screenTop",
);

/// The setter steps of `[Replaceable]` attribute `name`.
pub(crate) fn replace(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    name: &str,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let global = realm.global();
    realm.define_property(
        &global,
        name,
        PropertyDef::Data {
            value: args.arg(0).clone(),
            writable: true,
            enumerable: true,
            configurable: true,
        },
    )?;
    Ok(Value::Undefined)
}

pub(crate) const fn replaceable(
    name: &'static str,
    get: NativeFn,
    set: NativeFn,
) -> GlobalAttribute {
    writable(name, get, set)
}

/// The `Window` attributes (HTML §7.2.2, plus the partial interfaces of
/// CSSOM View, High Resolution Time and `WindowOrWorkerGlobalScope`).
const ATTRIBUTES: &[GlobalAttribute] = &[
    unforgeable("window", global_proxy),
    replaceable("self", global_proxy, set_self),
    unforgeable("document", document),
    writable("name", get_name, set_name),
    readonly("closed", closed),
    replaceable("frames", global_proxy, set_frames),
    replaceable("length", length, set_length),
    unforgeable("top", global_proxy),
    writable("opener", opener, set_opener),
    replaceable("parent", global_proxy, set_parent),
    readonly("frameElement", frame_element),
    readonly("navigator", navigator_object),
    replaceable(
        "clientInformation",
        navigator_object,
        set_client_information,
    ),
    replaceable("origin", origin, set_origin),
    readonly("isSecureContext", is_secure_context),
    readonly("crossOriginIsolated", cross_origin_isolated),
    replaceable("screen", screen_object, set_screen),
    replaceable("performance", performance_object, set_performance),
    replaceable("innerWidth", inner_width, set_inner_width),
    replaceable("innerHeight", inner_height, set_inner_height),
    replaceable("outerWidth", inner_width, set_outer_width),
    replaceable("outerHeight", inner_height, set_outer_height),
    replaceable(
        "devicePixelRatio",
        device_pixel_ratio,
        set_device_pixel_ratio,
    ),
    replaceable("scrollX", scroll_x, set_scroll_x),
    replaceable("pageXOffset", scroll_x, set_page_x_offset),
    replaceable("scrollY", scroll_y, set_scroll_y),
    replaceable("pageYOffset", scroll_y, set_page_y_offset),
    replaceable("screenX", zero, set_screen_x),
    replaceable("screenLeft", zero, set_screen_left),
    replaceable("screenY", zero, set_screen_y),
    replaceable("screenTop", zero, set_screen_top),
];

/// The `Window` operations: (name, length, steps).
const OPERATIONS: &[(&str, u32, NativeFn)] = &[
    ("close", 0, close),
    ("stop", 0, stop),
    ("focus", 0, focus),
    ("blur", 0, focus),
    ("alert", 0, alert),
    ("confirm", 0, confirm),
    ("prompt", 0, prompt),
    ("print", 0, print),
    ("reportError", 1, report_error),
    ("btoa", 1, base64::btoa),
    ("atob", 1, base64::atob),
    ("setTimeout", 1, timers::set_timeout),
    ("clearTimeout", 0, timers::clear_timer),
    ("setInterval", 1, timers::set_interval),
    ("clearInterval", 0, timers::clear_timer),
    ("queueMicrotask", 1, timers::queue_microtask),
    ("requestAnimationFrame", 1, timers::request_animation_frame),
    ("cancelAnimationFrame", 1, timers::cancel_animation_frame),
    ("requestIdleCallback", 1, timers::request_idle_callback),
    ("cancelIdleCallback", 1, timers::cancel_idle_callback),
];

// ----------------------------------------------------------------------
// Browsing context attributes
// ----------------------------------------------------------------------

/// `window`, `self`, `frames`, `top`, `parent`: the top-level window
/// proxy, i.e. the global object (there are no nested browsing contexts
/// yet, so `top` and `parent` are the window itself).
fn global_proxy(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Object(realm.global()))
}

/// `document`: the window's associated `Document`.
fn document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let root = with_doc(realm, |doc| doc.root())?;
    wrap::node_object(realm, root).map(Value::Object)
}

fn get_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let host = host(realm)?;
    let name = host.bindings.window.name.borrow().clone();
    Ok(Value::String(name))
}

/// `name` setter: the navigable's target name (any string, stored as
/// given).
fn set_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let name = dom_string(realm, args.arg(0))?;
    let host = host(realm)?;
    *host.bindings.window.name.borrow_mut() = name;
    Ok(Value::Undefined)
}

/// `closed`: false (the window cannot be closed while its document runs).
fn closed(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Bool(false))
}

/// `length`: the number of child navigables (no iframes yet: 0).
fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(0.0))
}

/// `opener`: null (no window has an opener: `window.open` does not exist
/// yet).
fn opener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Null)
}

/// `opener` setter: null keeps (sets) the opener null; any other value
/// replaces the attribute with an own data property, as HTML specifies.
fn set_opener(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    if matches!(args.arg(0), Value::Null) {
        this_window(realm, args)?;
        return Ok(Value::Undefined);
    }
    replace(realm, args, "opener")
}

/// `frameElement`: null for a top-level window.
fn frame_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Null)
}

/// A `[SameObject]` platform object of interface `interface`, created on
/// first use.
fn cached_object(
    realm: &mut dyn Realm,
    interface: &str,
    slot: fn(&mut Cached) -> &mut Option<Object>,
    data: impl FnOnce() -> Rc<dyn std::any::Any>,
) -> Result<Value, Throw> {
    let host = host(realm)?;
    if let Some(object) = slot(&mut host.bindings.window.cached.borrow_mut()).clone() {
        return Ok(Value::Object(object));
    }
    let object = realm.new_platform_object(interface, data())?;
    *slot(&mut host.bindings.window.cached.borrow_mut()) = Some(object.clone());
    Ok(Value::Object(object))
}

/// `navigator` (and the legacy alias `clientInformation`).
fn navigator_object(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    cached_object(
        realm,
        "Navigator",
        |c| &mut c.navigator,
        || Rc::new(navigator::NavigatorData),
    )
}

fn screen_object(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    cached_object(
        realm,
        "Screen",
        |c| &mut c.screen,
        || Rc::new(navigator::ScreenData),
    )
}

fn performance_object(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    cached_object(
        realm,
        "Performance",
        |c| &mut c.performance,
        || Rc::new(navigator::PerformanceData),
    )
}

// ----------------------------------------------------------------------
// WindowOrWorkerGlobalScope
// ----------------------------------------------------------------------

/// `origin`: the serialization of the document's origin (`"null"` for
/// opaque origins).
fn origin(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let origin = with_page(realm, |page| page.url.origin().ascii_serialization())?;
    Ok(Value::String(origin))
}

/// `isSecureContext`: whether the document's URL is potentially
/// trustworthy (Secure Contexts, "is url potentially trustworthy?"; a
/// top-level document's environment is secure exactly then).
fn is_secure_context(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let secure = with_page(realm, |page| url_potentially_trustworthy(&page.url))?;
    Ok(Value::Bool(secure))
}

/// Secure Contexts, "is url potentially trustworthy?".
pub(crate) fn url_potentially_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "about" => matches!(url.path(), "blank" | "srcdoc"),
        "data" => false,
        // A blob: URL's origin is the origin of the URL in its path.
        "blob" => Url::parse(url.path()).is_ok_and(|inner| origin_potentially_trustworthy(&inner)),
        _ => origin_potentially_trustworthy(url),
    }
}

/// Secure Contexts, "is origin potentially trustworthy?" for `url`'s
/// origin.
fn origin_potentially_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "https" | "wss" | "file" => return true,
        "http" | "ws" => {}
        _ => return false,
    }
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain == "localhost" || domain.ends_with(".localhost")
        }
        None => false,
    }
}

/// `crossOriginIsolated`: false (COOP/COEP isolation is not
/// implemented).
fn cross_origin_isolated(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Bool(false))
}

/// `reportError(e)` (HTML §8.1.4.7 "report an exception" for `e`).
fn report_error(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "reportError")?;
    let host = host(realm)?;
    host.report_exception(realm, &Throw(args.arg(0).clone()), false);
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// CSSOM View: viewport and scrolling
// ----------------------------------------------------------------------

/// The window's current [`View`].
pub(crate) fn view(realm: &mut dyn Realm) -> Result<View, Throw> {
    Ok(host(realm)?.bindings.window.view.get())
}

/// `innerWidth` (and `outerWidth`, approximated by it: the engine does
/// not know the size of the browser window around the viewport). A
/// WebIDL `long`: whole CSS px.
fn inner_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(view(realm)?.width.trunc()))
}

/// `innerHeight` (and `outerHeight`, see [`inner_width`]).
fn inner_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(view(realm)?.height.trunc()))
}

fn device_pixel_ratio(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(view(realm)?.device_pixel_ratio))
}

/// `scrollX`/`pageXOffset`: the viewport's horizontal scroll position.
fn scroll_x(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(view(realm)?.scroll_x))
}

/// `scrollY`/`pageYOffset`: the viewport's vertical scroll position.
fn scroll_y(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(view(realm)?.scroll_y))
}

/// `screenX`/`screenY`/`screenLeft`/`screenTop`: 0 (the window's
/// position on the screen is not known to the engine).
fn zero(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Number(0.0))
}

// ----------------------------------------------------------------------
// Operations
// ----------------------------------------------------------------------

/// Record that a page used a feature this browser skips.
fn note(feature: &str, detail: &str) {
    report(
        CompatArea::Script,
        feature,
        &ellipsize(detail, MAX_NOTE_DETAIL),
    );
}

/// `close()` (HTML §7.2.2.1): only script-closable windows close, and
/// no window is (none is opened by script); browsers log a warning.
fn close(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let host = host(realm)?;
    host.console_message(
        ConsoleLevel::Warn,
        "Scripts may close only the windows that were opened by them.",
    );
    note("window.close() (not script-closable: ignored)", "");
    Ok(Value::Undefined)
}

/// `stop()`: HTML §7.4 "stop document loading" (cancel fetches, abort
/// the parser).
fn stop(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    with_page(realm, |page| page.cancel_all())?;
    Ok(Value::Undefined)
}

/// `focus()`/`blur()`: nothing to do for the top-level window (the
/// browser decides which window has focus).
fn focus(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    Ok(Value::Undefined)
}

/// `alert(optional message)` (HTML §8.8.1 "simple dialogs"): there is no
/// dialog UI yet, and HTML lets the user agent decline to show simple
/// dialogs ("if we cannot show simple dialogs for this, then return").
fn alert(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let message = match args.args.first() {
        Some(v) => dom_string(realm, v)?,
        None => String::new(),
    };
    note("window.alert() (no dialogs yet: skipped)", &message);
    Ok(Value::Undefined)
}

/// `confirm(optional message = "")`: a declined dialog answers false.
fn confirm(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let message = match args.arg(0) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    note(
        "window.confirm() (no dialogs yet: answered false)",
        &message,
    );
    Ok(Value::Bool(false))
}

/// `prompt(optional message = "", optional default = "")`: a declined
/// dialog answers null.
fn prompt(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let message = match args.arg(0) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    if !args.arg(1).is_undefined() {
        dom_string(realm, args.arg(1))?;
    }
    note("window.prompt() (no dialogs yet: answered null)", &message);
    Ok(Value::Null)
}

/// `print()` (HTML §8.8.2 "printing"): there is no printing yet; the
/// printing steps may be skipped.
fn print(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    note("window.print() (no printing yet: skipped)", "");
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn potentially_trustworthy_urls() {
        for secure in [
            "https://example.test/",
            "wss://example.test/",
            "file:///tmp/x.html",
            "about:blank",
            "about:srcdoc",
            "http://localhost:8000/",
            "http://app.localhost/",
            "http://127.0.0.1/",
            "http://127.4.5.6/",
            "http://[::1]/",
            "blob:https://example.test/1234",
        ] {
            assert!(url_potentially_trustworthy(&url(secure)), "{secure}");
        }
        for insecure in [
            "http://example.test/",
            "http://localhost.example.test/",
            "http://10.0.0.1/",
            "data:text/html,x",
            "about:config",
            "blob:http://example.test/1234",
            "ftp://example.test/",
        ] {
            assert!(!url_potentially_trustworthy(&url(insecure)), "{insecure}");
        }
    }

    #[test]
    fn languages_come_from_accept_language() {
        assert_eq!(
            languages_from_accept_language("en-US,en;q=0.9, fr ;q=0.5,en"),
            ["en-US", "en", "fr"]
        );
        assert_eq!(languages_from_accept_language(""), ["en-US"]);
        assert_eq!(languages_from_accept_language("*;q=0.1"), ["en-US"]);
    }

    #[test]
    fn app_version_follows_the_user_agent() {
        let info = NavigatorInfo {
            user_agent: "Mozilla/5.0 (X11; Linux x86_64) Ferrite/1".into(),
            languages: vec!["en".into()],
        };
        assert_eq!(info.app_version(), "5.0 (X11; Linux x86_64) Ferrite/1");
        let custom = NavigatorInfo {
            user_agent: "curl/8".into(),
            ..info
        };
        assert!(custom.app_version().starts_with("5.0 ("));
    }

    #[test]
    fn unix_times_are_coarsened() {
        let t = UNIX_EPOCH + std::time::Duration::from_micros(1_234_567);
        assert!((unix_ms(t) - 1234.5).abs() < 1e-9);
        assert_eq!(unix_ms(UNIX_EPOCH), 0.0);
    }
}
