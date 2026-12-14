//! `Location` (HTML §7.2.4): the one object per realm behind
//! `window.location` and `document.location`.
//!
//! Every member is `[LegacyUnforgeable]`, so each is an own,
//! non-configurable property of the object (WebIDL §3.7.8), and the
//! interface prototype has none. Setters other than `href` copy the
//! document's URL, change one component with the URL Standard's setter
//! (the same code `<a>` and `<area>` use) and navigate to the result; the
//! document's own origin is the only one scripts here can belong to, so
//! the cross-origin checks of the specification have nothing to check.

use std::rc::Rc;

use ferrite_script::{CallArgs, InterfaceDef, Object, PropertyDef, Realm, Throw, Value};
use url::Url;

use super::super::dom_exception::dom_exception;
use super::super::html_elements::hyperlink::{Component, apply_component, component_of};
use super::super::webidl::{dom_string, require_args, this_data};
use super::super::with_page;
use super::{navigate, request_reload};
use crate::script::bindings::host;

/// HTML §7.2.4 `Location`: no members of its own (they are all
/// unforgeable); the interface object exists for `instanceof` and
/// `Location.prototype`.
pub(super) const LOCATION: InterfaceDef = InterfaceDef {
    name: "Location",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// The host data of the `Location` object (brand check).
struct LocationData;

type Native = ferrite_script::NativeFn;

/// The `Location` object with its unforgeable members.
pub(super) fn new_object(realm: &mut dyn Realm) -> Result<Object, Throw> {
    let object = realm.new_platform_object("Location", Rc::new(LocationData))?;
    let accessors: &[(&str, Native, Option<Native>)] = &[
        ("href", get_href, Some(set_href)),
        ("origin", get_origin, None),
        ("protocol", get_protocol, Some(set_protocol)),
        ("host", get_host, Some(set_host)),
        ("hostname", get_hostname, Some(set_hostname)),
        ("port", get_port, Some(set_port)),
        ("pathname", get_pathname, Some(set_pathname)),
        ("search", get_search, Some(set_search)),
        ("hash", get_hash, Some(set_hash)),
    ];
    for &(name, get, set) in accessors {
        realm.define_property(
            &object,
            name,
            PropertyDef::Accessor {
                get: Some(get),
                set,
                enumerable: true,
                configurable: false,
            },
        )?;
    }
    let operations: &[(&str, u32, Native, bool)] = &[
        ("assign", 1, assign, true),
        ("replace", 1, replace, true),
        ("reload", 0, reload, true),
        ("toString", 0, to_string, false),
    ];
    for &(name, length, f, enumerable) in operations {
        let function = realm.new_function(name, length, f, None);
        realm.define_property(
            &object,
            name,
            PropertyDef::Data {
                value: Value::Object(function),
                writable: false,
                enumerable,
                configurable: false,
            },
        )?;
    }
    Ok(object)
}

fn brand(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    this_data::<LocationData>(realm, args).map(|_| ())
}

/// The document's URL (the Location's URL, HTML §7.2.4).
fn current_url(realm: &mut dyn Realm) -> Result<Url, Throw> {
    with_page(realm, |page| page.url.clone())
}

/// Parse `input` against the document base URL (HTML §7.2.4: the entry
/// settings object's API base URL); "SyntaxError" if it fails.
fn parse(realm: &mut dyn Realm, input: &str) -> Result<Url, Throw> {
    match with_page(realm, |page| page.resolve(input))? {
        Some(url) => Ok(url),
        None => {
            let message = format!("'{input}' is not a valid URL.");
            Err(dom_exception(realm, "SyntaxError", &message))
        }
    }
}

/// The `href` setter's steps for `value` (also `[PutForwards=href]` of
/// `window.location` and `document.location`).
pub(super) fn set_href_steps(realm: &mut dyn Realm, value: &Value) -> Result<(), Throw> {
    let input = dom_string(realm, value)?;
    let url = parse(realm, &input)?;
    navigate(realm, url, false)
}

fn get_href(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    Ok(Value::String(current_url(realm)?.to_string()))
}

fn set_href(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    set_href_steps(realm, args.arg(0))?;
    Ok(Value::Undefined)
}

/// `toString()`: the stringifier, `href`.
fn to_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    get_href(realm, args)
}

fn get_origin(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    get_component(realm, args, Component::Origin)
}

fn get_component(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    component: Component,
) -> Result<Value, Throw> {
    brand(realm, args)?;
    let url = current_url(realm)?;
    Ok(Value::String(component_of(Some(&url), component)))
}

/// A component setter (HTML §7.2.4): copy the URL, apply the URL
/// Standard's setter, and navigate to the copy.
fn set_component(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    component: Component,
) -> Result<Value, Throw> {
    brand(realm, args)?;
    let value = dom_string(realm, args.arg(0))?;
    let current = current_url(realm)?;
    let mut copy = current.clone();
    match component {
        Component::Hash => {
            // `hash` step 4–6: one leading "#" is dropped, the copy's
            // fragment is set to what remains (even the empty string:
            // `location.hash = ""` adds a bare "#"), and nothing happens
            // if that changes nothing.
            let input = value.strip_prefix('#').unwrap_or(&value);
            copy.set_fragment(Some(input));
            if copy.fragment() == current.fragment() {
                return Ok(Value::Undefined);
            }
        }
        Component::Protocol => {
            // The scheme state with a state override fails (rather than
            // being ignored) when the value is not a scheme: "SyntaxError".
            if !is_scheme(&value) {
                let message = format!("'{value}' is an invalid protocol.");
                return Err(dom_exception(realm, "SyntaxError", &message));
            }
            if !apply_component(&mut copy, component, &value) {
                return Ok(Value::Undefined);
            }
        }
        _ => {
            if !apply_component(&mut copy, component, &value) {
                return Ok(Value::Undefined);
            }
        }
    }
    navigate(realm, copy, false)?;
    Ok(Value::Undefined)
}

/// Whether `value` followed by ":" begins with a URL scheme (URL Standard
/// "scheme start state" and "scheme state"; tabs and newlines are removed
/// first, as the URL parser does).
fn is_scheme(value: &str) -> bool {
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let scheme = cleaned.split(':').next().unwrap_or("");
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

macro_rules! components {
    ($($get:ident / $set:ident = $component:ident),* $(,)?) => {
        $(
            fn $get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                get_component(realm, args, Component::$component)
            }

            fn $set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                set_component(realm, args, Component::$component)
            }
        )*
    };
}

components!(
    get_protocol / set_protocol = Protocol,
    get_host / set_host = Host,
    get_hostname / set_hostname = Hostname,
    get_port / set_port = Port,
    get_pathname / set_pathname = Pathname,
    get_search / set_search = Search,
    get_hash / set_hash = Hash,
);

/// `assign(url)`: navigate to `url`.
fn assign(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    require_args(realm, args, 1, "assign")?;
    let input = dom_string(realm, args.arg(0))?;
    let url = parse(realm, &input)?;
    navigate(realm, url, false)?;
    Ok(Value::Undefined)
}

/// `replace(url)`: navigate to `url`, replacing the current entry.
fn replace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    require_args(realm, args, 1, "replace")?;
    let input = dom_string(realm, args.arg(0))?;
    let url = parse(realm, &input)?;
    navigate(realm, url, true)?;
    Ok(Value::Undefined)
}

/// `reload()`: reload the document.
fn reload(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let host = host(realm)?;
    request_reload(realm, &host);
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    use super::is_scheme;

    #[test]
    fn scheme_syntax() {
        assert!(is_scheme("http"));
        assert!(is_scheme("https:"));
        assert!(is_scheme("web+app:ignored"));
        assert!(is_scheme("h\tttp"));
        assert!(!is_scheme(""));
        assert!(!is_scheme("1http"));
        assert!(!is_scheme("a b"));
        assert!(!is_scheme(":"));
    }
}
