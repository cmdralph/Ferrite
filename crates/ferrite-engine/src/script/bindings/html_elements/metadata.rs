//! The document element and metadata (HTML §4.1–§4.2), `body` (§4.3.1),
//! and scripting (§4.12): `HTMLScriptElement`, `HTMLTemplateElement`,
//! `HTMLSlotElement`.

use ferrite_script::{CallArgs, InterfaceDef, Realm, Throw, Value};

use super::super::{host, webidl, with_doc, with_page, wrap};
use super::reflect::{
    self, BLOCKING_SUPPORTED, CROSS_ORIGIN, Enumerated, FETCH_PRIORITY, REFERRER_POLICY,
    remove_attr, set_attr, this_element,
};
use super::{interface, text};

/// HTML §4.1.1 `HTMLHtmlElement`.
pub(crate) const HTML: InterfaceDef = interface(
    "HTMLHtmlElement",
    "HTMLElement",
    &[string!("HTMLHtmlElement", "version", "version")],
    &[],
);

/// HTML §4.2.1 `HTMLHeadElement`.
pub(crate) const HEAD: InterfaceDef = interface("HTMLHeadElement", "HTMLElement", &[], &[]);

/// HTML §4.2.2 `HTMLTitleElement`.
pub(crate) const TITLE: InterfaceDef = interface(
    "HTMLTitleElement",
    "HTMLElement",
    &[accessor!("text", title_text_get, title_text_set)],
    &[],
);

const META_I: &str = "HTMLMetaElement";

/// HTML §4.2.5 `HTMLMetaElement`.
pub(crate) const META: InterfaceDef = interface(
    "HTMLMetaElement",
    "HTMLElement",
    &[
        string!(META_I, "name", "name"),
        string!(META_I, "httpEquiv", "http-equiv"),
        string!(META_I, "content", "content"),
        string!(META_I, "media", "media"),
        // HTML §16.3.
        string!(META_I, "scheme", "scheme"),
    ],
    &[],
);

const STYLE_I: &str = "HTMLStyleElement";

/// HTML §4.2.6 `HTMLStyleElement` (`sheet` arrives with the CSSOM;
/// `disabled` reads and sets the disabled flag of the element's sheet).
pub(crate) const STYLE: InterfaceDef = interface(
    "HTMLStyleElement",
    "HTMLElement",
    &[
        string!(STYLE_I, "media", "media"),
        tokens!(STYLE_I, "blocking", "blocking", Some(BLOCKING_SUPPORTED)),
        // HTML §16.3.
        string!(STYLE_I, "type", "type"),
        accessor!("disabled", style_disabled_get, style_disabled_set),
    ],
    &[],
);

fn style_disabled_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, STYLE_I)?;
    // Script's own earlier changes (text, insertion) may not have been
    // applied yet: the sheet must be the current one.
    Ok(with_page(realm, |page| {
        page.apply_mutations();
        page.sheet_disabled(element)
    })?
    .into())
}

fn style_disabled_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, STYLE_I)?;
    let disabled = webidl::boolean(args.arg(0));
    with_page(realm, |page| {
        page.apply_mutations();
        page.set_sheet_disabled(element, disabled);
    })?;
    Ok(Value::Undefined)
}

const BODY_I: &str = "HTMLBodyElement";

/// HTML §4.3.1 `HTMLBodyElement` with its HTML §16.3 presentational
/// attributes (the event handler attributes are the events area's).
pub(crate) const BODY: InterfaceDef = interface(
    "HTMLBodyElement",
    "HTMLElement",
    &[
        string_null_empty!(BODY_I, "text", "text"),
        string_null_empty!(BODY_I, "link", "link"),
        string_null_empty!(BODY_I, "vLink", "vlink"),
        string_null_empty!(BODY_I, "aLink", "alink"),
        string_null_empty!(BODY_I, "bgColor", "bgcolor"),
        string!(BODY_I, "background", "background"),
    ],
    &[],
);

const SCRIPT_I: &str = "HTMLScriptElement";

/// HTML §4.12.1 `HTMLScriptElement`.
pub(crate) const SCRIPT: InterfaceDef = InterfaceDef {
    static_methods: &[method!("supports", 1, script_supports)],
    ..interface(
        "HTMLScriptElement",
        "HTMLElement",
        &[
            url!(SCRIPT_I, "src", "src"),
            string!(SCRIPT_I, "type", "type"),
            boolean!(SCRIPT_I, "noModule", "nomodule"),
            accessor!("async", async_get, async_set),
            boolean!(SCRIPT_I, "defer", "defer"),
            nullable_enumerated!(SCRIPT_I, "crossOrigin", "crossorigin", &CROSS_ORIGIN),
            accessor!("text", script_text_get, script_text_set),
            string!(SCRIPT_I, "integrity", "integrity"),
            enumerated!(
                SCRIPT_I,
                "referrerPolicy",
                "referrerpolicy",
                &REFERRER_POLICY
            ),
            tokens!(SCRIPT_I, "blocking", "blocking", Some(BLOCKING_SUPPORTED)),
            enumerated!(SCRIPT_I, "fetchPriority", "fetchpriority", &FETCH_PRIORITY),
            // HTML §16.3.
            string!(SCRIPT_I, "charset", "charset"),
            string!(SCRIPT_I, "event", "event"),
            string!(SCRIPT_I, "htmlFor", "for"),
        ],
        &[],
    )
};

const TEMPLATE_I: &str = "HTMLTemplateElement";

/// HTML §4.12.3 declarative shadow root modes.
const SHADOW_ROOT_MODE: Enumerated = Enumerated {
    keywords: &[("open", "open"), ("closed", "closed")],
    missing: None,
    invalid: None,
    empty: None,
};

/// HTML §4.12.3 `HTMLTemplateElement`.
pub(crate) const TEMPLATE: InterfaceDef = interface(
    "HTMLTemplateElement",
    "HTMLElement",
    &[
        readonly!("content", template_content),
        enumerated!(
            TEMPLATE_I,
            "shadowRootMode",
            "shadowrootmode",
            &SHADOW_ROOT_MODE
        ),
        boolean!(
            TEMPLATE_I,
            "shadowRootDelegatesFocus",
            "shadowrootdelegatesfocus"
        ),
        boolean!(TEMPLATE_I, "shadowRootClonable", "shadowrootclonable"),
        boolean!(
            TEMPLATE_I,
            "shadowRootSerializable",
            "shadowrootserializable"
        ),
    ],
    &[],
);

/// HTML §4.12.4 `HTMLSlotElement` (slot assignment arrives with shadow
/// trees).
pub(crate) const SLOT: InterfaceDef = interface(
    "HTMLSlotElement",
    "HTMLElement",
    &[string!("HTMLSlotElement", "name", "name")],
    &[],
);

fn title_text_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::child_text(realm, args, "HTMLTitleElement")
}

fn title_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::replace_all_text(realm, args, "HTMLTitleElement")
}

fn script_text_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::child_text(realm, args, SCRIPT_I)
}

fn script_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::replace_all_text(realm, args, SCRIPT_I)
}

/// HTML §4.12.1 `async` getter: true if force async is set (the script
/// loader's per-element state) or the attribute is present.
fn async_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, SCRIPT_I)?;
    if host(realm)?.script_force_async(element) {
        return Ok(Value::Bool(true));
    }
    reflect::get_bool(realm, args, SCRIPT_I, "async")
}

/// HTML §4.12.1 `async` setter: clear force async, then reflect.
fn async_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, SCRIPT_I)?;
    let value = webidl::boolean(args.arg(0));
    host(realm)?.clear_force_async(element);
    if value {
        set_attr(realm, element, "async", String::new())?;
    } else {
        remove_attr(realm, element, "async")?;
    }
    Ok(Value::Undefined)
}

/// HTML §4.12.1 `HTMLScriptElement.supports(type)`: the script types the
/// user agent supports. Ferrite runs classic scripts only (module scripts,
/// import maps and speculation rules are not supported).
fn script_supports(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    webidl::require_args(realm, args, 1, "supports")?;
    let kind = webidl::dom_string(realm, args.arg(0))?;
    Ok((kind == "classic").into())
}

/// HTML §4.12.3 `template.content`: the template contents fragment.
fn template_content(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, TEMPLATE_I)?;
    let contents = with_doc(realm, |doc| doc.template_contents(element))?;
    wrap::node_value(realm, contents)
}
