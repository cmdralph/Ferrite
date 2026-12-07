//! `HTMLElement` (HTML §3.2.8), the `HTMLOrSVGElement` mixin (HTML
//! §3.2.6: `dataset`, `nonce`, `autofocus`, `tabIndex`) on `HTMLElement`,
//! `SVGElement` and `MathMLElement`, and `ElementContentEditable` (HTML
//! §6.8.5).

use ferrite_dom::{Document, Namespace, NodeId};
use ferrite_script::{AttributeDef, CallArgs, InterfaceDef, Realm, Throw, Value};

use super::super::dom_exception::dom_exception;
use super::super::{collections, define_members, host, webidl, with_doc};
use super::reflect::{
    self, Enumerated, attr, has_attr, read_attr, remove_attr, set_attr, this_element,
};
use super::{forms, inner_text, interface};

const I: &str = "HTMLElement";

const DIR: Enumerated = Enumerated {
    keywords: &[("ltr", "ltr"), ("rtl", "rtl"), ("auto", "auto")],
    missing: None,
    invalid: None,
    empty: None,
};

const ENTER_KEY_HINT: Enumerated = Enumerated {
    keywords: &[
        ("enter", "enter"),
        ("done", "done"),
        ("go", "go"),
        ("next", "next"),
        ("previous", "previous"),
        ("search", "search"),
        ("send", "send"),
    ],
    missing: None,
    invalid: None,
    empty: None,
};

const INPUT_MODE: Enumerated = Enumerated {
    keywords: &[
        ("none", "none"),
        ("text", "text"),
        ("tel", "tel"),
        ("url", "url"),
        ("email", "email"),
        ("numeric", "numeric"),
        ("decimal", "decimal"),
        ("search", "search"),
    ],
    missing: None,
    invalid: None,
    empty: None,
};

/// HTML §6.12 "the popover attribute".
const POPOVER: Enumerated = Enumerated {
    keywords: &[("auto", "auto"), ("manual", "manual"), ("hint", "hint")],
    missing: None,
    invalid: Some("manual"),
    empty: Some("auto"),
};

/// The `HTMLOrSVGElement` members for interface `$iface`.
macro_rules! html_or_svg {
    ($iface:expr) => {
        [
            readonly!("dataset", dataset),
            accessor!("nonce", nonce_get, nonce_set),
            boolean!($iface, "autofocus", "autofocus"),
            accessor!("tabIndex", tab_index_get, tab_index_set),
        ]
    };
}

const HTML_OR_SVG_HTML: [AttributeDef; 4] = html_or_svg!(I);
const HTML_OR_SVG_SVG: [AttributeDef; 4] = html_or_svg!("SVGElement");
const HTML_OR_SVG_MATHML: [AttributeDef; 4] = html_or_svg!("MathMLElement");

/// HTML §3.2.8 `HTMLElement`.
pub(crate) const HTML_ELEMENT: InterfaceDef = interface(
    "HTMLElement",
    "Element",
    &[
        string!(I, "title", "title"),
        string!(I, "lang", "lang"),
        accessor!("translate", translate_get, translate_set),
        enumerated!(I, "dir", "dir", &DIR),
        accessor!("hidden", hidden_get, hidden_set),
        boolean!(I, "inert", "inert"),
        string!(I, "accessKey", "accesskey"),
        readonly!("accessKeyLabel", access_key_label),
        accessor!("draggable", draggable_get, draggable_set),
        accessor!("spellcheck", spellcheck_get, spellcheck_set),
        accessor!("autocapitalize", autocapitalize_get, autocapitalize_set),
        accessor!("autocorrect", autocorrect_get, autocorrect_set),
        accessor!(
            "innerText",
            inner_text::inner_text_get,
            inner_text::inner_text_set
        ),
        accessor!(
            "outerText",
            inner_text::inner_text_get,
            inner_text::outer_text_set
        ),
        nullable_enumerated!(I, "popover", "popover", &POPOVER),
        accessor!(
            "contentEditable",
            content_editable_get,
            content_editable_set
        ),
        enumerated!(I, "enterKeyHint", "enterkeyhint", &ENTER_KEY_HINT),
        readonly!("isContentEditable", is_content_editable),
        enumerated!(I, "inputMode", "inputmode", &INPUT_MODE),
    ],
    &[],
);

/// `SVGElement` (SVG 2 §4.6.1): only the `HTMLOrSVGElement` members so far.
pub(crate) const SVG_ELEMENT: InterfaceDef = interface("SVGElement", "Element", &[], &[]);

/// `MathMLElement` (MathML Core §2.1.2).
pub(crate) const MATHML_ELEMENT: InterfaceDef = interface("MathMLElement", "Element", &[], &[]);

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(realm, "HTMLElement", &[], &HTML_OR_SVG_HTML)?;
    define_members(realm, "SVGElement", &[], &HTML_OR_SVG_SVG)?;
    define_members(realm, "MathMLElement", &[], &HTML_OR_SVG_MATHML)
}

/// The interface `this` must implement for an `HTMLOrSVGElement` member.
fn or_svg_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    this_element(realm, args, reflect::HTML_OR_SVG)
}

fn dataset(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = or_svg_element(realm, args)?;
    collections::dataset(realm, element).map(Value::Object)
}

/// HTML "Nonce attributes", "cryptographic nonce": the `nonce` IDL attribute reads and
/// writes the element's [[CryptographicNonce]] slot, which the `nonce`
/// content attribute's change steps update (see [`nonce_changed`]).
fn nonce_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = or_svg_element(realm, args)?;
    let host = host(realm)?;
    if let Some(slot) = host.bindings.html.nonces.borrow().get(&element) {
        return Ok(slot.clone().into());
    }
    Ok(read_attr(realm, element, "nonce")?
        .unwrap_or_default()
        .into())
}

fn nonce_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = or_svg_element(realm, args)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    host(realm)?
        .bindings
        .html
        .nonces
        .borrow_mut()
        .insert(element, value);
    Ok(Value::Undefined)
}

/// The `nonce` content attribute's change steps: the slot follows it
/// (null becomes the empty string).
pub(crate) fn nonce_changed(realm: &mut dyn Realm, element: NodeId) -> Result<(), Throw> {
    let value = read_attr(realm, element, "nonce")?.unwrap_or_default();
    host(realm)?
        .bindings
        .html
        .nonces
        .borrow_mut()
        .insert(element, value);
    Ok(())
}

/// HTML §6.6.3 "the tabindex attribute": the parsed value, else the
/// default (0 for elements that are focusable areas by default, −1 for
/// the rest).
fn tab_index_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = or_svg_element(realm, args)?;
    let value = with_doc(realm, |doc| {
        let parsed = attr(doc, element, "tabindex")
            .and_then(reflect::parse_integer)
            .and_then(|v| i32::try_from(v).ok());
        parsed.unwrap_or_else(|| {
            if focusable_by_default(doc, element) {
                0
            } else {
                -1
            }
        })
    })?;
    Ok(value.into())
}

fn tab_index_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = or_svg_element(realm, args)?;
    let value = webidl::long(realm, args.arg(0))?;
    set_attr(realm, element, "tabindex", value.to_string())?;
    Ok(Value::Undefined)
}

/// HTML §6.6.2 "focusable area" defaults: links with `href`, form
/// controls (not hidden inputs), `iframe`, `summary` of a `details`,
/// media with controls, editing hosts, and SVG `a` with `href`.
pub(crate) fn focusable_by_default(doc: &Document, element: NodeId) -> bool {
    let Some(e) = doc.element(element) else {
        return false;
    };
    match e.name.ns {
        Namespace::Html => {}
        Namespace::Svg => {
            return e.name.local.as_str() == "a"
                && (has_attr(doc, element, "href")
                    || e.get_attr_ns(&Namespace::XLink, &ferrite_dom::atoms::HREF)
                        .is_some());
        }
        _ => return false,
    }
    match e.name.local.as_str() {
        "a" | "area" => has_attr(doc, element, "href"),
        "button" | "select" | "textarea" | "iframe" => true,
        "input" => !attr(doc, element, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "summary" => doc.parent(element).is_some_and(|p| {
            doc.is_html_element(p, &ferrite_dom::atoms::DETAILS)
                && doc
                    .element_children(p)
                    .find(|&c| doc.is_html_element(c, &ferrite_dom::atoms::SUMMARY))
                    == Some(element)
        }),
        "audio" | "video" => has_attr(doc, element, "controls"),
        _ => content_editable_state(doc, element) == Some(true),
    }
}

/// HTML "The translate attribute", `translate`: the translation mode, inherited.
fn translate_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let enabled = with_doc(realm, |doc| {
        for node in doc.ancestors(element).take(MAX_INHERIT_DEPTH) {
            match attr(doc, node, "translate") {
                Some(v) if v.is_empty() || v.eq_ignore_ascii_case("yes") => return true,
                Some(v) if v.eq_ignore_ascii_case("no") => return false,
                _ => {}
            }
        }
        true
    })?;
    Ok(enabled.into())
}

fn translate_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = if webidl::boolean(args.arg(0)) {
        "yes"
    } else {
        "no"
    };
    set_attr(realm, element, "translate", value.to_string())?;
    Ok(Value::Undefined)
}

/// Inherited attribute lookups walk at most this many ancestors (deeper
/// trees fall back to the root default).
const MAX_INHERIT_DEPTH: usize = 4096;

/// HTML §6.1 "the hidden attribute": "until-found", else whether the
/// attribute is present.
fn hidden_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    Ok(match read_attr(realm, element, "hidden")? {
        Some(v) if v.eq_ignore_ascii_case("until-found") => "until-found".into(),
        Some(_) => true.into(),
        None => false.into(),
    })
}

/// The `hidden` setter: `(boolean or unrestricted double or DOMString)?`.
fn hidden_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let remove = match args.arg(0) {
        Value::Undefined | Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => *n == 0.0 || n.is_nan(),
        other => {
            let s = webidl::dom_string(realm, other)?;
            if s.eq_ignore_ascii_case("until-found") {
                set_attr(realm, element, "hidden", "until-found".to_string())?;
                return Ok(Value::Undefined);
            }
            s.is_empty()
        }
    };
    if remove {
        remove_attr(realm, element, "hidden")?;
    } else {
        set_attr(realm, element, "hidden", String::new())?;
    }
    Ok(Value::Undefined)
}

/// HTML "The accesskey attribute", `accessKeyLabel`: Ferrite assigns no access keys.
fn access_key_label(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, I)?;
    Ok(Value::from(""))
}

/// HTML §6.11.6 "the draggable attribute": true/false states, else the
/// auto default (images and links with `href` are draggable).
fn draggable_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = with_doc(realm, |doc| match attr(doc, element, "draggable") {
        Some(v) if v.eq_ignore_ascii_case("true") => true,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        _ => {
            doc.is_html_element(element, &ferrite_dom::atoms::IMG)
                || (doc.is_html_element(element, &ferrite_dom::atoms::A)
                    && has_attr(doc, element, "href"))
        }
    })?;
    Ok(value.into())
}

fn draggable_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_true_false(realm, args, "draggable")
}

/// Set `name` to "true" or "false" from a boolean argument.
fn set_true_false(realm: &mut dyn Realm, args: &CallArgs<'_>, name: &str) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = if webidl::boolean(args.arg(0)) {
        "true"
    } else {
        "false"
    };
    set_attr(realm, element, name, value.to_string())?;
    Ok(Value::Undefined)
}

/// HTML §6.8.4 "spelling and grammar checking": the true/false states,
/// else inherited from the parent element; the user agent default is on.
fn spellcheck_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = with_doc(realm, |doc| {
        for node in doc.ancestors(element).take(MAX_INHERIT_DEPTH) {
            match attr(doc, node, "spellcheck") {
                Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => return true,
                Some(v) if v.eq_ignore_ascii_case("false") => return false,
                _ => {}
            }
        }
        true
    })?;
    Ok(value.into())
}

fn spellcheck_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_true_false(realm, args, "spellcheck")
}

/// HTML §6.8.6 autocapitalization: the state of an `autocapitalize`
/// value (`None`: the default state).
fn autocapitalize_state(value: Option<&str>) -> Option<&'static str> {
    let value = value.filter(|v| !v.is_empty())?;
    Some(match value.to_ascii_lowercase().as_str() {
        "off" | "none" => "none",
        "on" | "sentences" => "sentences",
        "words" => "words",
        "characters" => "characters",
        _ => "sentences",
    })
}

/// "Autocapitalize-and-autocorrect inheriting elements" (HTML §6.8.6).
fn inherits_from_form(doc: &Document, element: NodeId) -> bool {
    doc.element(element).is_some_and(|e| {
        e.name.ns == Namespace::Html
            && matches!(
                e.name.local.as_str(),
                "button" | "fieldset" | "input" | "output" | "select" | "textarea"
            )
    })
}

/// HTML §6.8.6 "own autocapitalization hint".
fn own_autocapitalization_hint(doc: &Document, element: NodeId) -> Option<&'static str> {
    if let Some(state) = autocapitalize_state(attr(doc, element, "autocapitalize")) {
        return Some(state);
    }
    if inherits_from_form(doc, element)
        && let Some(form) = forms::form_owner(doc, element)
    {
        return autocapitalize_state(attr(doc, form, "autocapitalize"));
    }
    None
}

fn autocapitalize_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let state = with_doc(realm, |doc| own_autocapitalization_hint(doc, element))?;
    Ok(state.unwrap_or("").into())
}

fn autocapitalize_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, I, "autocapitalize")
}

/// HTML §6.8.7 autocorrection: an `autocorrect` value's state (`None`:
/// default).
fn autocorrect_state(value: Option<&str>) -> Option<bool> {
    let value = value?;
    Some(!value.eq_ignore_ascii_case("off"))
}

/// HTML §6.8.7 "used autocorrection state".
fn used_autocorrection(doc: &Document, element: NodeId) -> bool {
    if doc.is_html_element(element, &ferrite_dom::atoms::INPUT) {
        let kind = attr(doc, element, "type")
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(kind.as_str(), "url" | "email" | "password") {
            return false;
        }
    }
    if let Some(state) = autocorrect_state(attr(doc, element, "autocorrect")) {
        return state;
    }
    if inherits_from_form(doc, element)
        && let Some(form) = forms::form_owner(doc, element)
        && let Some(state) = autocorrect_state(attr(doc, form, "autocorrect"))
    {
        return state;
    }
    true
}

fn autocorrect_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    Ok(with_doc(realm, |doc| used_autocorrection(doc, element))?.into())
}

fn autocorrect_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = if webidl::boolean(args.arg(0)) {
        "on"
    } else {
        "off"
    };
    set_attr(realm, element, "autocorrect", value.to_string())?;
    Ok(Value::Undefined)
}

/// The `contenteditable` state of `element`'s own attribute: `Some(true)`
/// for true/plaintext-only, `Some(false)` for false, `None` to inherit.
fn content_editable_state(doc: &Document, element: NodeId) -> Option<bool> {
    let value = attr(doc, element, "contenteditable")?;
    if value.is_empty()
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("plaintext-only")
    {
        Some(true)
    } else if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// HTML §6.8.5 `contentEditable` getter.
fn content_editable_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = read_attr(realm, element, "contenteditable")?;
    Ok(match value {
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => "true",
        Some(v) if v.eq_ignore_ascii_case("plaintext-only") => "plaintext-only",
        Some(v) if v.eq_ignore_ascii_case("false") => "false",
        _ => "inherit",
    }
    .into())
}

/// HTML §6.8.5 `contentEditable` setter: SyntaxError for other values.
fn content_editable_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "inherit" => remove_attr(realm, element, "contenteditable")?,
        "true" | "false" | "plaintext-only" => {
            set_attr(realm, element, "contenteditable", lower)?;
        }
        _ => {
            return Err(dom_exception(
                realm,
                "SyntaxError",
                "The value provided is not 'true', 'false', 'plaintext-only', or 'inherit'.",
            ));
        }
    }
    Ok(Value::Undefined)
}

/// HTML §6.8.5 `isContentEditable`: the element is an editing host or
/// editable (the nearest `contenteditable` state among its inclusive
/// ancestors is true).
fn is_content_editable(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = with_doc(realm, |doc| {
        doc.ancestors(element)
            .take(MAX_INHERIT_DEPTH)
            .filter(|&n| doc.element(n).is_some_and(|e| e.name.ns == Namespace::Html))
            .find_map(|n| content_editable_state(doc, n))
            .unwrap_or(false)
    })?;
    Ok(value.into())
}
