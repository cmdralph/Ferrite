//! Event handlers (HTML §8.1.8): the `on…` IDL attributes of elements,
//! the Document and the Window (and of other event targets such as
//! `AbortSignal`), event handler content attributes, and the event
//! handler processing algorithm's compile step.
//!
//! An event handler is a listener in the realm's registry (HTML §8.1.8.1
//! "activate an event handler") whose callback is the handler's value: a
//! JavaScript object set through the IDL attribute, or the realm's
//! placeholder object while the value is an internal raw uncompiled
//! handler (kept in [`super::EventsState::raw`]) or null after a failed
//! compile.
//!
//! Content attributes the parser sets are activated lazily: an element's
//! attributes are read the first time its listener list is touched
//! (adding a listener, reading or setting a handler, dispatching through
//! it). Script changes reach [`attribute_changed`] in order, and so do
//! the attributes the parser adds to an existing element (a second
//! `<body>` start tag), before any handler is used again. Either way the
//! handler's listener sits where the spec puts it: parser-set attributes
//! count as set before any script could touch the element.

use std::rc::Rc;

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId, atoms};
use ferrite_script::{CallArgs, ErrorKind, HostData, Object, Realm, ScriptOrigin, Throw, Value};

use super::super::wrap::{node_object, node_of};
use super::super::{host, with_doc, with_page};
use super::{forget_if_unused, in_active_document, remember_object};
use crate::script::ScriptHost;

/// HTML `GlobalEventHandlers`, with the partial interface mixins of CSS
/// Animations, CSS Transitions, Pointer Events and the Selection API.
pub(super) const GLOBAL: &[&str] = &[
    "onabort",
    "onauxclick",
    "onbeforeinput",
    "onbeforematch",
    "onbeforetoggle",
    "onblur",
    "oncancel",
    "oncanplay",
    "oncanplaythrough",
    "onchange",
    "onclick",
    "onclose",
    "oncommand",
    "oncontextlost",
    "oncontextmenu",
    "oncontextrestored",
    "oncuechange",
    "ondblclick",
    "ondrag",
    "ondragend",
    "ondragenter",
    "ondragleave",
    "ondragover",
    "ondragstart",
    "ondrop",
    "ondurationchange",
    "onemptied",
    "onended",
    "onerror",
    "onfocus",
    "onformdata",
    "oninput",
    "oninvalid",
    "onkeydown",
    "onkeypress",
    "onkeyup",
    "onload",
    "onloadeddata",
    "onloadedmetadata",
    "onloadstart",
    "onmousedown",
    "onmouseenter",
    "onmouseleave",
    "onmousemove",
    "onmouseout",
    "onmouseover",
    "onmouseup",
    "onpause",
    "onplay",
    "onplaying",
    "onprogress",
    "onratechange",
    "onreset",
    "onresize",
    "onscroll",
    "onscrollend",
    "onsecuritypolicyviolation",
    "onseeked",
    "onseeking",
    "onselect",
    "onslotchange",
    "onstalled",
    "onsubmit",
    "onsuspend",
    "ontimeupdate",
    "ontoggle",
    "onvolumechange",
    "onwaiting",
    "onwebkitanimationend",
    "onwebkitanimationiteration",
    "onwebkitanimationstart",
    "onwebkittransitionend",
    "onwheel",
    // CSS Animations.
    "onanimationstart",
    "onanimationiteration",
    "onanimationend",
    "onanimationcancel",
    // CSS Transitions.
    "ontransitionrun",
    "ontransitionstart",
    "ontransitionend",
    "ontransitioncancel",
    // Pointer Events.
    "ongotpointercapture",
    "onlostpointercapture",
    "onpointerdown",
    "onpointermove",
    "onpointerup",
    "onpointercancel",
    "onpointerover",
    "onpointerout",
    "onpointerenter",
    "onpointerleave",
    // Selection API.
    "onselectstart",
    "onselectionchange",
];

/// HTML `WindowEventHandlers`.
pub(super) const WINDOW: &[&str] = &[
    "onafterprint",
    "onbeforeprint",
    "onbeforeunload",
    "onhashchange",
    "onlanguagechange",
    "onmessage",
    "onmessageerror",
    "onoffline",
    "ononline",
    "onpagehide",
    "onpagereveal",
    "onpageshow",
    "onpageswap",
    "onpopstate",
    "onrejectionhandled",
    "onstorage",
    "onunhandledrejection",
    "onunload",
];

/// HTML `DocumentAndElementEventHandlers`.
pub(super) const DOCUMENT_AND_ELEMENT: &[&str] = &["oncopy", "oncut", "onpaste"];

/// The `Document`'s own event handler IDL attributes (HTML "partial
/// interface Document").
const DOCUMENT_OWN: &[&str] = &["onreadystatechange", "onvisibilitychange"];

/// HTML "Window-reflecting body element event handler set": these
/// `GlobalEventHandlers` of `body` and `frameset` elements are the
/// Window's.
const WINDOW_REFLECTING_BODY: &[&str] = &[
    "onblur", "onerror", "onfocus", "onload", "onresize", "onscroll",
];

/// `[LegacyLenientThis]` attributes: a wrong `this` is ignored instead of
/// throwing.
const LENIENT_THIS: &[&str] = &["onmouseenter", "onmouseleave"];

/// HTML §8.1.8.2: the event type of event handler `name`.
pub(super) fn event_type(name: &str) -> &str {
    match name {
        "onwebkitanimationend" => "webkitAnimationEnd",
        "onwebkitanimationiteration" => "webkitAnimationIteration",
        "onwebkitanimationstart" => "webkitAnimationStart",
        "onwebkittransitionend" => "webkitTransitionEnd",
        _ => name.strip_prefix("on").unwrap_or(name),
    }
}

fn find(list: &'static [&'static str], name: &str) -> Option<&'static str> {
    list.iter().copied().find(|n| *n == name)
}

/// An internal raw uncompiled handler (HTML §8.1.8.1): a content
/// attribute's value.
#[derive(Clone, Debug)]
pub(super) struct RawHandler {
    /// The event handler's name (`onclick`).
    name: &'static str,
    body: String,
}

/// What kind of node an event handler is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// An HTML element other than `body` and `frameset`.
    Html,
    /// An HTML `body` or `frameset` element.
    BodyOrFrameSet,
    Svg,
    MathMl,
    Document,
    Other,
}

fn kind_of(doc: &Document, node: NodeId) -> Kind {
    match doc.get(node).map(|n| &n.data) {
        Some(NodeData::Document) => Kind::Document,
        Some(NodeData::Element(e)) => match e.name.ns {
            Namespace::Html if e.name.local == atoms::BODY || e.name.local == atoms::FRAMESET => {
                Kind::BodyOrFrameSet
            }
            Namespace::Html => Kind::Html,
            Namespace::Svg => Kind::Svg,
            Namespace::MathMl => Kind::MathMl,
            _ => Kind::Other,
        },
        _ => Kind::Other,
    }
}

/// HTML §8.1.8.1/§8.1.8.2: whether `local` is an event handler content
/// attribute of an element of `kind`, with the handler's name and whether
/// its target is the Window ("determining the target of an event
/// handler").
fn content_attribute(kind: Kind, local: &str) -> Option<(&'static str, bool)> {
    let element = matches!(
        kind,
        Kind::Html | Kind::BodyOrFrameSet | Kind::Svg | Kind::MathMl
    );
    if !element || !local.starts_with("on") {
        return None;
    }
    let body = kind == Kind::BodyOrFrameSet;
    if let Some(name) = find(GLOBAL, local).or_else(|| find(DOCUMENT_AND_ELEMENT, local)) {
        return Some((name, body && WINDOW_REFLECTING_BODY.contains(&name)));
    }
    if body && let Some(name) = find(WINDOW, local) {
        return Some((name, true));
    }
    None
}

/// HTML §8.1.8.1 "determining the target of an event handler" for a
/// handler of `element` whose name says it is the Window's (`window`, from
/// [`content_attribute`]): the element itself, the Window, or `None` (step
/// 3) when a body or frameset element's node document is not the active
/// document.
fn handler_target(doc: &Document, element: NodeId, window: bool) -> Option<EventTarget> {
    if !window {
        return Some(EventTarget::Node(element));
    }
    in_active_document(doc, element).then_some(EventTarget::Window)
}

// ----- the handler map -----

fn placeholder(host: &ScriptHost) -> Option<Object> {
    host.bindings
        .events
        .originals
        .borrow()
        .as_ref()
        .map(|o| o.placeholder.clone())
}

/// Set `target`'s handler `name` to the raw uncompiled handler `body` (an
/// element's content attribute), activating it (HTML §8.1.8.1 attribute
/// change steps).
fn set_raw(
    host: &ScriptHost,
    doc: &Document,
    target: EventTarget,
    name: &'static str,
    body: String,
) {
    let Some(placeholder) = placeholder(host) else {
        return;
    };
    let type_ = event_type(name);
    host.bindings
        .events
        .raw
        .borrow_mut()
        .insert((target, type_.to_owned()), RawHandler { name, body });
    host.bindings.listeners.borrow_mut().set_event_handler(
        Some(doc),
        target,
        type_,
        Some(placeholder),
    );
}

/// Deactivate `target`'s handler `name` (HTML §8.1.8.1 "deactivate an
/// event handler").
fn deactivate(host: &ScriptHost, target: EventTarget, name: &str) {
    let type_ = event_type(name);
    host.bindings
        .events
        .raw
        .borrow_mut()
        .remove(&(target, type_.to_owned()));
    host.bindings
        .listeners
        .borrow_mut()
        .set_event_handler(None, target, type_, None);
    forget_if_unused(host, target);
}

/// Run the attribute change steps (HTML §8.1.8.1) for the event handler
/// content attributes the HTML parser added to existing elements since
/// the last call (a second `<body>` start tag; see
/// `Page::parser_handler_attributes`). Every use of an element's or the
/// Window's handlers comes through [`process_element`], which calls this
/// first, so the merged attributes are active before anything can observe
/// them.
fn apply_parser_attributes(realm: &mut dyn Realm, host: &ScriptHost) -> Result<(), Throw> {
    let merged = match host.page().try_borrow_mut() {
        Some(mut page) if !page.parser_handler_attributes.is_empty() => {
            std::mem::take(&mut page.parser_handler_attributes)
        }
        _ => return Ok(()),
    };
    for (element, local) in merged {
        attribute_changed(realm, element, &local)?;
    }
    Ok(())
}

/// Activate the event handler content attributes of `element` that the
/// parser set (or that were set before anything touched its handlers),
/// once.
fn process_element(realm: &mut dyn Realm, element: NodeId) -> Result<(), Throw> {
    let host = host(realm)?;
    apply_parser_attributes(realm, &host)?;
    if !host.bindings.events.processed.borrow_mut().insert(element) {
        return Ok(());
    }
    with_doc(realm, |doc| {
        let kind = kind_of(doc, element);
        let Some(data) = doc.element(element) else {
            return;
        };
        let found: Vec<_> = data
            .attrs
            .iter()
            .filter(|a| a.name.ns == Namespace::None)
            .filter_map(|a| {
                content_attribute(kind, a.name.local.as_str())
                    .map(|(name, window)| (name, window, a.value.clone()))
            })
            .collect();
        for (name, window, body) in found {
            if let Some(target) = handler_target(doc, element, window) {
                set_raw(&host, doc, target, name, body);
            }
        }
    })
}

/// Make sure the content attributes behind `target`'s handlers are
/// active before its listener list is used: an element's own, and for the
/// Window those of the body element.
pub(super) fn ensure_handlers(realm: &mut dyn Realm, target: EventTarget) -> Result<(), Throw> {
    let element = match target {
        EventTarget::Node(node) => node,
        EventTarget::Window => match with_doc(realm, |doc| doc.body())? {
            Some(body) => body,
            None => return Ok(()),
        },
        EventTarget::Object(_) => return Ok(()),
    };
    process_element(realm, element)
}

/// HTML §8.1.8.1 attribute change steps for attribute `local` (no
/// namespace) of `element`, whose new value (or absence) is in the
/// document.
pub(super) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &Atom,
) -> Result<(), Throw> {
    if !local.as_str().starts_with("on") {
        return Ok(());
    }
    let host = host(realm)?;
    if !host.bindings.events.processed.borrow().contains(&element) {
        // Processing reads every current attribute, this one included.
        return process_element(realm, element);
    }
    with_doc(realm, |doc| {
        let Some((name, window)) = content_attribute(kind_of(doc, element), local.as_str()) else {
            return;
        };
        let Some(target) = handler_target(doc, element, window) else {
            return;
        };
        match doc.element(element).and_then(|e| e.get_attr(local)) {
            Some(value) => set_raw(&host, doc, target, name, value.to_owned()),
            None => deactivate(&host, target, name),
        }
    })
}

// ----- getting and setting values -----

/// The outcome of compiling a raw uncompiled handler.
enum Compiled {
    Function(Object),
    /// The body did not compile: the handler's value is now null, and the
    /// SyntaxError (if any) is to be reported once it is.
    Failed(Option<Throw>),
    /// Scripting is disabled: the value stays raw but reads as null.
    Disabled,
}

/// HTML §8.1.8.1 "getting the current value of the event handler" for
/// `target`'s handler of `type_`: compiles a raw uncompiled handler.
/// `None` is null.
pub(super) fn current_value(
    realm: &mut dyn Realm,
    target: EventTarget,
    type_: &str,
) -> Result<Option<Object>, Throw> {
    let host = host(realm)?;
    let callback = host
        .bindings
        .listeners
        .borrow()
        .event_handler(target, type_);
    let Some(callback) = callback else {
        return Ok(None);
    };
    if placeholder(&host).as_ref() != Some(&callback) {
        return Ok(Some(callback));
    }
    let key = (target, type_.to_owned());
    let raw = host.bindings.events.raw.borrow().get(&key).cloned();
    let Some(raw) = raw else {
        return Ok(None);
    };
    match compile(realm, &host, target, &raw)? {
        Compiled::Function(function) => {
            host.bindings.events.raw.borrow_mut().remove(&key);
            host.bindings.listeners.borrow_mut().set_event_handler(
                None,
                target,
                type_,
                Some(function.clone()),
            );
            Ok(Some(function))
        }
        Compiled::Failed(thrown) => {
            // Step 1.10: the value becomes null before the error is
            // reported, so a handler set while it is reported (by an
            // `error` listener) stays.
            host.bindings.events.raw.borrow_mut().remove(&key);
            if let Some(thrown) = thrown {
                host.report_exception(realm, &thrown, false);
            }
            Ok(None)
        }
        Compiled::Disabled => Ok(None),
    }
}

/// HTML §8.1.8.1 "getting the current value of the event handler" step
/// 1: turn `raw` into a function whose scope is the document, the form
/// owner and the element (for element handlers), named after the handler,
/// with the parameters `(event)` (or `(event, source, lineno, colno,
/// error)` for the Window's `onerror`). A body that does not parse alone
/// as a FunctionBody compiles to null with a SyntaxError for the caller
/// to report.
fn compile(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    target: EventTarget,
    raw: &RawHandler,
) -> Result<Compiled, Throw> {
    let element = match target {
        EventTarget::Node(node) => Some(node),
        _ => None,
    };
    let (enabled, url, document, form) = with_page(realm, |page| {
        let form = element
            .and_then(|e| page.doc.element(e))
            .and_then(|e| e.form_owner)
            .filter(|&f| page.doc.element(f).is_some());
        // Step 1: the element's node document must be fully active; a
        // document script created (or a template's contents) has no
        // browsing context, so its elements' handlers stay null (what
        // keeps `<img onerror>` in markup parsed into such a document
        // inert).
        let root = page.doc.root();
        let active = element.is_none_or(|e| in_active_document(&page.doc, e));
        (
            page.scripts.enabled() && active,
            page.url.to_string(),
            root,
            form,
        )
    })?;
    if !enabled {
        return Ok(Compiled::Disabled);
    }
    let function = host
        .bindings
        .events
        .originals
        .borrow()
        .as_ref()
        .map(|o| o.function.clone());
    let Some(function) = function else {
        return Ok(Compiled::Failed(None));
    };
    let params = if raw.name == "onerror" && target == EventTarget::Window {
        "event, source, lineno, colno, error"
    } else {
        "event"
    };
    // Check the body alone (with its parameters) with the realm's original
    // `Function`, so a body like `}); evil(); (function(){` cannot escape
    // the wrapper below.
    let checked = realm.call(
        &Value::Object(function),
        &Value::Undefined,
        &[Value::from(params), Value::from(raw.body.as_str())],
    );
    if let Err(thrown) = checked {
        return Ok(Compiled::Failed(Some(thrown)));
    }
    // The scopes are `this[i]` (never a binding the body could see) of a
    // sloppy wrapper; the handler is a property of an object literal so
    // that it is named without a binding of its own name.
    let mut scopes = Vec::new();
    if let Some(element) = element {
        scopes.push(Value::Object(node_object(realm, document)?));
        if let Some(form) = form {
            scopes.push(Value::Object(node_object(realm, form)?));
        }
        scopes.push(Value::Object(node_object(realm, element)?));
    }
    let mut source = String::with_capacity(raw.body.len() + 160);
    source.push_str("(function () { ");
    for i in 0..scopes.len() {
        source.push_str(&format!("with (this[{i}]) "));
    }
    source.push_str(&format!(
        "return ({{ {name}: function ({params}) {{",
        name = raw.name
    ));
    source.push_str(&raw.body);
    source.push_str(&format!("\n}} }}).{name}; }})", name = raw.name));
    let origin = ScriptOrigin {
        name: url,
        start_line: 1,
        muted_errors: false,
    };
    let holder = realm.new_array(scopes);
    let compiled = realm
        .eval_script(&source, &origin)
        .and_then(|wrapper| realm.call(&wrapper, &Value::Object(holder), &[]));
    match compiled {
        Ok(Value::Object(f)) => Ok(Compiled::Function(f)),
        Ok(_) => Ok(Compiled::Failed(None)),
        Err(thrown) => Ok(Compiled::Failed(Some(thrown))),
    }
}

/// An event handler IDL attribute's getter (HTML §8.1.8.1): the value of
/// `target`'s handler `name` (`onclick`), compiling a content attribute's
/// body if needed; null when there is none.
pub(crate) fn event_handler_value(
    realm: &mut dyn Realm,
    target: EventTarget,
    name: &str,
) -> Result<Value, Throw> {
    ensure_handlers(realm, target)?;
    Ok(current_value(realm, target, event_type(name))?.map_or(Value::Null, Value::Object))
}

/// An event handler IDL attribute's setter (HTML §8.1.8.1): an object
/// (`[LegacyTreatNonObjectAsNull]`: callable or not) becomes the handler,
/// keeping the listener's place if the handler was already active; any
/// other value deactivates it. `object` is the target's JavaScript object
/// for targets that are neither nodes nor the Window.
pub(crate) fn set_event_handler_value(
    realm: &mut dyn Realm,
    target: EventTarget,
    object: Option<&Object>,
    name: &str,
    value: &Value,
) -> Result<(), Throw> {
    ensure_handlers(realm, target)?;
    let host = host(realm)?;
    let Value::Object(callback) = value else {
        deactivate(&host, target, name);
        return Ok(());
    };
    let type_ = event_type(name);
    host.bindings
        .events
        .raw
        .borrow_mut()
        .remove(&(target, type_.to_owned()));
    with_doc(realm, |doc| {
        host.bindings.listeners.borrow_mut().set_event_handler(
            Some(doc),
            target,
            type_,
            Some(callback.clone()),
        );
    })?;
    remember_object(&host, target, object);
    Ok(())
}

// ----- IDL attributes -----

/// Which interface an event handler IDL attribute is defined on (its
/// accessors' brand check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    HtmlElement,
    SvgElement,
    MathMlElement,
    Document,
    Window,
    /// `HTMLBodyElement` and `HTMLFrameSetElement` (`WindowEventHandlers`).
    BodyOrFrameSet,
}

/// The host data of an event handler IDL attribute's accessors.
struct HandlerAttribute {
    name: &'static str,
    owner: Owner,
}

/// The event target behind `this` for an event handler IDL attribute.
enum AttributeTarget {
    Target(EventTarget),
    /// HTML §8.1.8.1 "determining the target of an event handler" returned
    /// null (a body or frameset element of a document that is not active):
    /// the getter returns null and the setter does nothing.
    Null,
    /// `this` is not of the attribute's interface and the attribute is
    /// `[LegacyLenientThis]`: ignored.
    Lenient,
}

/// The event target behind `this` for attribute `attr`.
fn attribute_target(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    attr: &HandlerAttribute,
) -> Result<AttributeTarget, Throw> {
    let target = if attr.owner == Owner::Window {
        let is_global = match args.this {
            Value::Undefined | Value::Null => true,
            Value::Object(o) => *o == realm.global(),
            _ => false,
        };
        is_global.then_some(AttributeTarget::Target(EventTarget::Window))
    } else if let Some(node) = node_of(realm, args.this) {
        with_doc(realm, |doc| {
            let kind = kind_of(doc, node);
            let fits = match attr.owner {
                Owner::HtmlElement => matches!(kind, Kind::Html | Kind::BodyOrFrameSet),
                Owner::SvgElement => kind == Kind::Svg,
                Owner::MathMlElement => kind == Kind::MathMl,
                Owner::Document => kind == Kind::Document,
                Owner::BodyOrFrameSet => kind == Kind::BodyOrFrameSet,
                Owner::Window => false,
            };
            // "Determining the target of an event handler".
            let window = kind == Kind::BodyOrFrameSet
                && (WINDOW_REFLECTING_BODY.contains(&attr.name) || WINDOW.contains(&attr.name));
            fits.then(|| {
                handler_target(doc, node, window)
                    .map_or(AttributeTarget::Null, AttributeTarget::Target)
            })
        })?
    } else {
        None
    };
    match target {
        Some(target) => Ok(target),
        None if LENIENT_THIS.contains(&attr.name) => Ok(AttributeTarget::Lenient),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

fn attribute_data(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Rc<HandlerAttribute>, Throw> {
    args.data
        .and_then(|d| Rc::clone(d).downcast::<HandlerAttribute>().ok())
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// A body or frameset element's handlers may be the Window's: make sure
/// its own content attributes are active too.
fn ensure_this(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    match node_of(realm, args.this) {
        Some(node) => process_element(realm, node),
        None => Ok(()),
    }
}

fn handler_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let attr = attribute_data(realm, args)?;
    ensure_this(realm, args)?;
    match attribute_target(realm, args, &attr)? {
        AttributeTarget::Target(target) => event_handler_value(realm, target, attr.name),
        AttributeTarget::Null => Ok(Value::Null),
        AttributeTarget::Lenient => Ok(Value::Undefined),
    }
}

fn handler_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let attr = attribute_data(realm, args)?;
    ensure_this(realm, args)?;
    if let AttributeTarget::Target(target) = attribute_target(realm, args, &attr)? {
        set_event_handler_value(realm, target, None, attr.name, args.arg(0))?;
    }
    Ok(Value::Undefined)
}

/// Define the event handler IDL attributes `names` on `on` (an interface
/// prototype, or the global object for the `[Global]` Window), with
/// accessors named `get onclick`/`set onclick` as WebIDL names them.
fn define_attributes(
    realm: &mut dyn Realm,
    define_property: &Object,
    on: &Object,
    names: &[&'static str],
    owner: Owner,
) -> Result<(), Throw> {
    for &name in names {
        let data: HostData = Rc::new(HandlerAttribute { name, owner });
        let get = realm.new_function(&format!("get {name}"), 0, handler_get, Some(data.clone()));
        let set = realm.new_function(&format!("set {name}"), 1, handler_set, Some(data));
        let descriptor = realm.new_object();
        realm.set(&descriptor, "get", Value::Object(get))?;
        realm.set(&descriptor, "set", Value::Object(set))?;
        realm.set(&descriptor, "enumerable", Value::Bool(true))?;
        realm.set(&descriptor, "configurable", Value::Bool(true))?;
        realm.call(
            &Value::Object(define_property.clone()),
            &Value::Undefined,
            &[
                Value::Object(on.clone()),
                Value::from(name),
                Value::Object(descriptor),
            ],
        )?;
    }
    Ok(())
}

/// Define the event handler IDL attributes of `HTMLElement`, `SVGElement`,
/// `MathMLElement`, `Document`, the Window, and (where those interfaces
/// exist) `HTMLBodyElement` and `HTMLFrameSetElement`.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    let host = host(realm)?;
    let define_property = host
        .bindings
        .events
        .originals
        .borrow()
        .as_ref()
        .map(|o| o.define_property.clone());
    let Some(define_property) = define_property else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "The event bindings are not installed.",
        ));
    };
    for (interface, owner) in [
        ("HTMLElement", Owner::HtmlElement),
        ("SVGElement", Owner::SvgElement),
        ("MathMLElement", Owner::MathMlElement),
    ] {
        if let Some(proto) = realm.interface_prototype(interface) {
            define_attributes(realm, &define_property, &proto, GLOBAL, owner)?;
            define_attributes(realm, &define_property, &proto, DOCUMENT_AND_ELEMENT, owner)?;
        }
    }
    if let Some(proto) = realm.interface_prototype("Document") {
        define_attributes(realm, &define_property, &proto, GLOBAL, Owner::Document)?;
        define_attributes(
            realm,
            &define_property,
            &proto,
            DOCUMENT_AND_ELEMENT,
            Owner::Document,
        )?;
        define_attributes(
            realm,
            &define_property,
            &proto,
            DOCUMENT_OWN,
            Owner::Document,
        )?;
    }
    // Window is `[Global]`: its attributes are the global object's own.
    let global = realm.global();
    define_attributes(realm, &define_property, &global, GLOBAL, Owner::Window)?;
    define_attributes(realm, &define_property, &global, WINDOW, Owner::Window)?;
    for interface in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some(proto) = realm.interface_prototype(interface) {
            define_attributes(
                realm,
                &define_property,
                &proto,
                WINDOW,
                Owner::BodyOrFrameSet,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn handler_lists_are_unique_and_well_formed() {
        let mut seen = HashSet::new();
        for name in GLOBAL
            .iter()
            .chain(WINDOW)
            .chain(DOCUMENT_AND_ELEMENT)
            .chain(DOCUMENT_OWN)
        {
            assert!(name.starts_with("on"), "{name}");
            assert!(name.chars().all(|c| c.is_ascii_lowercase()), "{name}");
            assert!(seen.insert(*name), "duplicate {name}");
        }
        for name in WINDOW_REFLECTING_BODY.iter().chain(LENIENT_THIS) {
            assert!(GLOBAL.contains(name), "{name}");
        }
    }

    #[test]
    fn event_types() {
        assert_eq!(event_type("onclick"), "click");
        assert_eq!(event_type("onDOMContentLoaded"), "DOMContentLoaded");
        assert_eq!(event_type("onwebkitanimationend"), "webkitAnimationEnd");
        assert_eq!(event_type("onwebkittransitionend"), "webkitTransitionEnd");
    }

    #[test]
    fn content_attributes_by_element_kind() {
        assert_eq!(
            content_attribute(Kind::Html, "onclick"),
            Some(("onclick", false))
        );
        assert_eq!(
            content_attribute(Kind::Svg, "onpaste"),
            Some(("onpaste", false))
        );
        assert_eq!(
            content_attribute(Kind::MathMl, "onload"),
            Some(("onload", false))
        );
        assert_eq!(
            content_attribute(Kind::BodyOrFrameSet, "onload"),
            Some(("onload", true))
        );
        assert_eq!(
            content_attribute(Kind::BodyOrFrameSet, "onclick"),
            Some(("onclick", false))
        );
        assert_eq!(
            content_attribute(Kind::BodyOrFrameSet, "onhashchange"),
            Some(("onhashchange", true))
        );
        assert_eq!(content_attribute(Kind::Html, "onhashchange"), None);
        assert_eq!(content_attribute(Kind::Html, "onfoo"), None);
        assert_eq!(content_attribute(Kind::Html, "ONCLICK"), None);
        assert_eq!(content_attribute(Kind::Document, "onclick"), None);
        assert_eq!(content_attribute(Kind::Other, "onclick"), None);
    }
}
