//! `Navigator` (HTML §8.9.1 "the Navigator object"), `Screen` (CSSOM
//! View, "the Screen interface") and `Performance` (High Resolution
//! Time, "the Performance interface").

use ferrite_script::{
    AttributeDef, CallArgs, InterfaceDef, MethodDef, PropertyDef, Realm, Throw, Value,
};

use super::super::host;
use super::super::webidl::this_data;
use super::now;

/// The host data of the realm's `Navigator` object.
#[derive(Debug)]
pub(crate) struct NavigatorData;

/// The host data of the realm's `Screen` object.
#[derive(Debug)]
pub(crate) struct ScreenData;

/// The host data of the realm's `Performance` object.
#[derive(Debug)]
pub(crate) struct PerformanceData;

const fn attribute(name: &'static str, get: ferrite_script::NativeFn) -> AttributeDef {
    AttributeDef {
        name,
        get,
        set: None,
    }
}

/// HTML §8.9.1 `Navigator` with the `NavigatorID`, `NavigatorLanguage`,
/// `NavigatorOnLine`, `NavigatorCookies`, `NavigatorPlugins`,
/// `NavigatorConcurrentHardware` mixins, plus `maxTouchPoints` (Pointer
/// Events) and `webdriver` (WebDriver's `NavigatorAutomationInformation`).
pub(crate) const NAVIGATOR: InterfaceDef = InterfaceDef {
    name: "Navigator",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "javaEnabled",
        length: 0,
        f: java_enabled,
    }],
    attributes: &[
        attribute("appCodeName", app_code_name),
        attribute("appName", app_name),
        attribute("appVersion", app_version),
        attribute("platform", platform),
        attribute("product", product),
        attribute("productSub", product_sub),
        attribute("userAgent", user_agent),
        attribute("vendor", vendor),
        attribute("vendorSub", vendor_sub),
        attribute("language", language),
        attribute("languages", languages),
        attribute("onLine", on_line),
        attribute("cookieEnabled", cookie_enabled),
        attribute("pdfViewerEnabled", pdf_viewer_enabled),
        attribute("hardwareConcurrency", hardware_concurrency),
        attribute("maxTouchPoints", max_touch_points),
        attribute("webdriver", webdriver),
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// CSSOM View `Screen`.
pub(crate) const SCREEN: InterfaceDef = InterfaceDef {
    name: "Screen",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[
        attribute("availWidth", screen_width),
        attribute("availHeight", screen_height),
        attribute("width", screen_width),
        attribute("height", screen_height),
        attribute("colorDepth", color_depth),
        attribute("pixelDepth", color_depth),
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// High Resolution Time `Performance` (no performance timeline
/// entries in this milestone: `mark`, `measure` and `getEntries*` are
/// absent rather than returning nothing).
pub(crate) const PERFORMANCE: InterfaceDef = InterfaceDef {
    name: "Performance",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "now",
            length: 0,
            f: performance_now,
        },
        MethodDef {
            name: "toJSON",
            length: 0,
            f: performance_to_json,
        },
    ],
    attributes: &[attribute("timeOrigin", time_origin)],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- Navigator -----

fn navigator(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    this_data::<NavigatorData>(realm, args).map(drop)
}

/// Run `f` on the realm's navigator information.
fn with_info<R>(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    f: impl FnOnce(&super::NavigatorInfo) -> R,
) -> Result<R, Throw> {
    navigator(realm, args)?;
    let host = host(realm)?;
    let info = host.bindings.window.navigator_info.borrow();
    Ok(f(&info))
}

fn constant(realm: &mut dyn Realm, args: &CallArgs<'_>, v: Value) -> Result<Value, Throw> {
    navigator(realm, args)?;
    Ok(v)
}

/// NavigatorID `appCodeName`: always "Mozilla".
fn app_code_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "Mozilla".into())
}

/// NavigatorID `appName`: always "Netscape".
fn app_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "Netscape".into())
}

/// NavigatorID `appVersion`: the user agent string after "Mozilla/"
/// (which starts with "5.0 (", as HTML requires).
fn app_version(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_info(realm, args, |info| Value::String(info.app_version()))
}

/// NavigatorID `platform`.
fn platform(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, super::PLATFORM.into())
}

/// NavigatorID `product`: always "Gecko".
fn product(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "Gecko".into())
}

/// NavigatorID `productSub`: "20030107", the value HTML gives for
/// user agents presenting a WebKit-style user agent string (ours does).
fn product_sub(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "20030107".into())
}

/// NavigatorID `userAgent`: exactly the `User-Agent` header the network
/// layer sends.
fn user_agent(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_info(realm, args, |info| Value::String(info.user_agent.clone()))
}

/// NavigatorID `vendor`: the empty string (HTML allows "", "Apple
/// Computer, Inc." or "Google Inc."; Ferrite is neither).
fn vendor(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "".into())
}

/// NavigatorID `vendorSub`: always the empty string.
fn vendor_sub(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, "".into())
}

/// NavigatorLanguage `language`: the user's most preferred language (the
/// first of the `Accept-Language` list).
fn language(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_info(realm, args, |info| {
        Value::String(info.languages.first().cloned().unwrap_or_default())
    })
}

/// NavigatorLanguage `languages`: a frozen array of the preferred
/// languages, the same object every time (`[SameObject]` in practice: the
/// list does not change while the document lives).
fn languages(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    navigator(realm, args)?;
    let host = host(realm)?;
    if let Some(array) = host.bindings.window.cached.borrow().languages.clone() {
        return Ok(Value::Object(array));
    }
    let items: Vec<Value> = host
        .bindings
        .window
        .navigator_info
        .borrow()
        .languages
        .iter()
        .map(|l| Value::String(l.clone()))
        .collect();
    let len = items.len();
    let array = realm.new_array(items);
    // WebIDL "create a frozen array": every element read-only and
    // non-configurable, `length` read-only. (The array stays extensible:
    // the contract has no [[PreventExtensions]]; indices beyond `length`
    // cannot be added because `length` is read-only.)
    for i in 0..len {
        let key = i.to_string();
        let value = realm.get(&array, &key)?;
        realm.define_property(
            &array,
            &key,
            PropertyDef::Data {
                value,
                writable: false,
                enumerable: true,
                configurable: false,
            },
        )?;
    }
    realm.define_property(
        &array,
        "length",
        PropertyDef::Data {
            value: Value::Number(len as f64),
            writable: false,
            enumerable: false,
            configurable: false,
        },
    )?;
    host.bindings.window.cached.borrow_mut().languages = Some(array.clone());
    Ok(Value::Object(array))
}

/// NavigatorOnLine `onLine`: true (the network layer does not report
/// connectivity changes, so the browser is always presumed online).
fn on_line(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Bool(true))
}

/// NavigatorCookies `cookieEnabled`: true (the network layer stores and
/// sends cookies).
fn cookie_enabled(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Bool(true))
}

/// NavigatorPlugins `pdfViewerEnabled`: false (there is no PDF viewer).
fn pdf_viewer_enabled(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Bool(false))
}

/// NavigatorPlugins `javaEnabled()`: always false.
fn java_enabled(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Bool(false))
}

/// NavigatorConcurrentHardware `hardwareConcurrency`: the number of
/// logical processors available.
fn hardware_concurrency(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let n = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    constant(realm, args, Value::Number(n as f64))
}

/// Pointer Events `maxTouchPoints`: 0 (no touch input reaches pages).
fn max_touch_points(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Number(0.0))
}

/// WebDriver `navigator.webdriver`: false (the browser is never under
/// automation).
fn webdriver(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    constant(realm, args, Value::Bool(false))
}

// ----- Screen -----

/// The screen's size in CSS px. No monitor information reaches the
/// engine, so the screen is approximated by the layout viewport (which,
/// like a real screen's CSS size, shrinks as the page zoom grows); the
/// available area is the whole screen.
fn screen_size(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(f64, f64), Throw> {
    this_data::<ScreenData>(realm, args)?;
    let view = super::view(realm)?;
    Ok((view.width.trunc(), view.height.trunc()))
}

fn screen_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    screen_size(realm, args).map(|(w, _)| Value::Number(w))
}

fn screen_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    screen_size(realm, args).map(|(_, h)| Value::Number(h))
}

/// `colorDepth` and `pixelDepth`: 24 (CSSOM View: return 24 when the
/// depth is unknown or not exposed).
fn color_depth(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<ScreenData>(realm, args)?;
    Ok(Value::Number(24.0))
}

// ----- Performance -----

/// `performance.now()`: the current high resolution time relative to the
/// time origin, coarsened to 100 µs.
fn performance_now(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<PerformanceData>(realm, args)?;
    let host = host(realm)?;
    let now = now(&host);
    let ms = host.bindings.event_loop.borrow().now_ms(now);
    Ok(Value::Number(ms))
}

/// `performance.timeOrigin`: the time origin as milliseconds since the
/// Unix epoch.
fn time_origin(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<PerformanceData>(realm, args)?;
    let host = host(realm)?;
    Ok(Value::Number(
        host.bindings.window.time_origin_unix_ms.get(),
    ))
}

/// `[Default] object toJSON()` (WebIDL "default toJSON steps"): an
/// object with the interface's attributes, here `timeOrigin`.
fn performance_to_json(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<PerformanceData>(realm, args)?;
    let host = host(realm)?;
    let origin = host.bindings.window.time_origin_unix_ms.get();
    let object = realm.new_object();
    realm.define_property(
        &object,
        "timeOrigin",
        PropertyDef::Data {
            value: Value::Number(origin),
            writable: true,
            enumerable: true,
            configurable: true,
        },
    )?;
    Ok(Value::Object(object))
}
