//! Links: `HTMLAnchorElement` (HTML §4.5.1), `HTMLAreaElement` (§4.8.14),
//! their `HTMLHyperlinkElementUtils` mixin (§4.6.4 "API for a and area
//! elements"), `HTMLLinkElement` (§4.2.4) and `HTMLBaseElement` (§4.2.3).
//!
//! The mixin's URL is not stored: every member "reinitializes url" from
//! the `href` content attribute (resolved against the document base URL),
//! and every setter that changes it "updates href", so the content
//! attribute stays the single source of truth. The URL Standard's setters
//! are the `url` crate's `quirks` module.

use ferrite_script::{AttributeDef, CallArgs, InterfaceDef, Realm, Throw, Value};
use url::Url;

use super::super::{define_members, webidl, with_doc, with_page};
use super::reflect::{
    self, ANCHOR_REL_SUPPORTED, BLOCKING_SUPPORTED, CROSS_ORIGIN, Enumerated, FETCH_PRIORITY,
    LINK_REL_SUPPORTED, REFERRER_POLICY, read_attr, set_attr, this_element,
};
use super::{interface, text};

const A: &str = "HTMLAnchorElement";
const AREA_I: &str = "HTMLAreaElement";
const LINK_I: &str = "HTMLLinkElement";
const BASE_I: &str = "HTMLBaseElement";

/// HTML §4.5.1 `HTMLAnchorElement`.
pub(crate) const ANCHOR: InterfaceDef = interface(
    "HTMLAnchorElement",
    "HTMLElement",
    &[
        string!(A, "target", "target"),
        string!(A, "download", "download"),
        string!(A, "ping", "ping"),
        string!(A, "rel", "rel"),
        tokens!(A, "relList", "rel", Some(ANCHOR_REL_SUPPORTED)),
        string!(A, "hreflang", "hreflang"),
        string!(A, "type", "type"),
        accessor!("text", anchor_text_get, anchor_text_set),
        enumerated!(A, "referrerPolicy", "referrerpolicy", &REFERRER_POLICY),
        // HTML §16.3 obsolete members.
        string!(A, "coords", "coords"),
        string!(A, "charset", "charset"),
        string!(A, "name", "name"),
        string!(A, "rev", "rev"),
        string!(A, "shape", "shape"),
    ],
    &[],
);

/// HTML §4.8.14 `HTMLAreaElement`.
pub(crate) const AREA: InterfaceDef = interface(
    "HTMLAreaElement",
    "HTMLElement",
    &[
        string!(AREA_I, "alt", "alt"),
        string!(AREA_I, "coords", "coords"),
        string!(AREA_I, "shape", "shape"),
        string!(AREA_I, "target", "target"),
        string!(AREA_I, "download", "download"),
        string!(AREA_I, "ping", "ping"),
        string!(AREA_I, "rel", "rel"),
        tokens!(AREA_I, "relList", "rel", Some(ANCHOR_REL_SUPPORTED)),
        enumerated!(AREA_I, "referrerPolicy", "referrerpolicy", &REFERRER_POLICY),
        boolean!(AREA_I, "noHref", "nohref"),
    ],
    &[],
);

/// The `as` attribute's known values (Fetch "potential destination").
const AS: Enumerated = Enumerated {
    keywords: &[
        ("fetch", "fetch"),
        ("audio", "audio"),
        ("audioworklet", "audioworklet"),
        ("document", "document"),
        ("embed", "embed"),
        ("font", "font"),
        ("frame", "frame"),
        ("iframe", "iframe"),
        ("image", "image"),
        ("json", "json"),
        ("manifest", "manifest"),
        ("object", "object"),
        ("paintworklet", "paintworklet"),
        ("report", "report"),
        ("script", "script"),
        ("serviceworker", "serviceworker"),
        ("sharedworker", "sharedworker"),
        ("style", "style"),
        ("track", "track"),
        ("video", "video"),
        ("webidentity", "webidentity"),
        ("worker", "worker"),
        ("xslt", "xslt"),
    ],
    missing: None,
    invalid: None,
    empty: None,
};

/// HTML §4.2.4 `HTMLLinkElement` (`sheet` arrives with the CSSOM).
pub(crate) const LINK: InterfaceDef = interface(
    "HTMLLinkElement",
    "HTMLElement",
    &[
        url!(LINK_I, "href", "href"),
        nullable_enumerated!(LINK_I, "crossOrigin", "crossorigin", &CROSS_ORIGIN),
        string!(LINK_I, "rel", "rel"),
        enumerated!(LINK_I, "as", "as", &AS),
        tokens!(LINK_I, "relList", "rel", Some(LINK_REL_SUPPORTED)),
        string!(LINK_I, "media", "media"),
        string!(LINK_I, "integrity", "integrity"),
        string!(LINK_I, "hreflang", "hreflang"),
        string!(LINK_I, "type", "type"),
        tokens!(LINK_I, "sizes", "sizes", None),
        string!(LINK_I, "imageSrcset", "imagesrcset"),
        string!(LINK_I, "imageSizes", "imagesizes"),
        enumerated!(LINK_I, "referrerPolicy", "referrerpolicy", &REFERRER_POLICY),
        tokens!(LINK_I, "blocking", "blocking", Some(BLOCKING_SUPPORTED)),
        boolean!(LINK_I, "disabled", "disabled"),
        enumerated!(LINK_I, "fetchPriority", "fetchpriority", &FETCH_PRIORITY),
        // HTML §16.3 obsolete members.
        string!(LINK_I, "charset", "charset"),
        string!(LINK_I, "rev", "rev"),
        string!(LINK_I, "target", "target"),
    ],
    &[],
);

/// HTML §4.2.3 `HTMLBaseElement`.
pub(crate) const BASE: InterfaceDef = interface(
    "HTMLBaseElement",
    "HTMLElement",
    &[
        accessor!("href", base_href_get, base_href_set),
        string!(BASE_I, "target", "target"),
    ],
    &[],
);

/// The `HTMLHyperlinkElementUtils` members for interface `$iface`.
macro_rules! hyperlink_utils {
    ($iface:expr) => {{
        const I: &str = $iface;
        fn href_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            super::hyperlink::href_get(realm, args, I)
        }
        fn href_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            reflect::set_string(realm, args, I, "href")
        }
        fn origin(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Origin)
        }
        fn protocol(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Protocol)
        }
        fn set_protocol(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Protocol)
        }
        fn username(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Username)
        }
        fn set_username(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Username)
        }
        fn password(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Password)
        }
        fn set_password(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Password)
        }
        fn host(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Host)
        }
        fn set_host(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Host)
        }
        fn hostname(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Hostname)
        }
        fn set_hostname(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Hostname)
        }
        fn port(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Port)
        }
        fn set_port(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Port)
        }
        fn pathname(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Pathname)
        }
        fn set_pathname(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Pathname)
        }
        fn search(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Search)
        }
        fn set_search(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Search)
        }
        fn hash(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            component(realm, args, I, Component::Hash)
        }
        fn set_hash(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, I, Component::Hash)
        }
        [
            accessor!("href", href_get, href_set),
            readonly!("origin", origin),
            accessor!("protocol", protocol, set_protocol),
            accessor!("username", username, set_username),
            accessor!("password", password, set_password),
            accessor!("host", host, set_host),
            accessor!("hostname", hostname, set_hostname),
            accessor!("port", port, set_port),
            accessor!("pathname", pathname, set_pathname),
            accessor!("search", search, set_search),
            accessor!("hash", hash, set_hash),
        ]
    }};
}

const ANCHOR_UTILS: [AttributeDef; 11] = hyperlink_utils!("HTMLAnchorElement");
const AREA_UTILS: [AttributeDef; 11] = hyperlink_utils!("HTMLAreaElement");

/// HTML §4.5.1 `a.text`: the descendant text content; setting it replaces
/// the children with one Text node.
fn anchor_text_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::descendant_text(realm, args, A)
}

fn anchor_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::replace_all_text(realm, args, A)
}

/// `toString()` (the `stringifier` of `href`).
fn anchor_to_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    href_get(realm, args, A)
}

fn area_to_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    href_get(realm, args, AREA_I)
}

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(
        realm,
        "HTMLAnchorElement",
        &[method!("toString", 0, anchor_to_string)],
        &ANCHOR_UTILS,
    )?;
    define_members(
        realm,
        "HTMLAreaElement",
        &[method!("toString", 0, area_to_string)],
        &AREA_UTILS,
    )
}

/// HTML §4.6.4 "reinitialize url": the element's `href` resolved against
/// the document base URL (`None` if absent or unparsable), with the raw
/// attribute value.
fn element_url(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<(ferrite_dom::NodeId, Option<String>, Option<Url>), Throw> {
    let element = this_element(realm, args, iface)?;
    let href = read_attr(realm, element, "href")?;
    let url = match &href {
        Some(href) => reflect::resolve_url(realm, href)?,
        None => None,
    };
    Ok((element, href, url))
}

/// The `href` getter: the URL, else the raw attribute value, else "".
pub(crate) fn href_get(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<Value, Throw> {
    let (_, href, url) = element_url(realm, args, iface)?;
    Ok(match url {
        Some(url) => url.to_string(),
        None => href.unwrap_or_default(),
    }
    .into())
}

/// A URL component the mixin exposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Component {
    Origin,
    Protocol,
    Username,
    Password,
    Host,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
}

/// The value of `component` of `url` (the URL Standard's getters), or of
/// a null URL.
pub(crate) fn component_of(url: Option<&Url>, component: Component) -> String {
    let Some(url) = url else {
        // A null URL: `protocol` is ":", everything else is empty.
        return if component == Component::Protocol {
            ":".to_string()
        } else {
            String::new()
        };
    };
    match component {
        Component::Origin => url::quirks::origin(url),
        Component::Protocol => url::quirks::protocol(url).to_string(),
        Component::Username => url::quirks::username(url).to_string(),
        Component::Password => url::quirks::password(url).to_string(),
        Component::Host => url::quirks::host(url).to_string(),
        Component::Hostname => url::quirks::hostname(url).to_string(),
        Component::Port => url::quirks::port(url).to_string(),
        Component::Pathname => url::quirks::pathname(url).to_string(),
        Component::Search => url::quirks::search(url).to_string(),
        Component::Hash => url::quirks::hash(url).to_string(),
    }
}

fn component(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    component: Component,
) -> Result<Value, Throw> {
    let (_, _, url) = element_url(realm, args, iface)?;
    Ok(component_of(url.as_ref(), component).into())
}

/// Whether `url` "cannot have a username/password/port" (URL §4.1).
fn cannot_have_credentials(url: &Url) -> bool {
    url.host_str().is_none_or(str::is_empty) || url.scheme() == "file"
}

/// Apply the URL Standard setter for `component` to `url`. False when the
/// setter's early-return conditions hold (the `href` is left alone).
pub(crate) fn apply_component(url: &mut Url, component: Component, value: &str) -> bool {
    match component {
        Component::Origin => return false,
        Component::Protocol => {
            let _ = url::quirks::set_protocol(url, value);
        }
        Component::Username => {
            if cannot_have_credentials(url) {
                return false;
            }
            let _ = url::quirks::set_username(url, value);
        }
        Component::Password => {
            if cannot_have_credentials(url) {
                return false;
            }
            let _ = url::quirks::set_password(url, value);
        }
        Component::Host => {
            if url.cannot_be_a_base() {
                return false;
            }
            let _ = url::quirks::set_host(url, value);
        }
        Component::Hostname => {
            if url.cannot_be_a_base() {
                return false;
            }
            let _ = url::quirks::set_hostname(url, value);
        }
        Component::Port => {
            if cannot_have_credentials(url) {
                return false;
            }
            let _ = url::quirks::set_port(url, value);
        }
        Component::Pathname => {
            if url.cannot_be_a_base() {
                return false;
            }
            url::quirks::set_pathname(url, value);
        }
        Component::Search => url::quirks::set_search(url, value),
        Component::Hash => url::quirks::set_hash(url, value),
    }
    true
}

/// A component setter: reinitialize url; if it is null (or the setter's
/// own conditions fail) do nothing; else change it and "update href".
fn set_component(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    component: Component,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    let href = read_attr(realm, element, "href")?;
    let Some(href) = href else {
        return Ok(Value::Undefined);
    };
    let Some(mut url) = reflect::resolve_url(realm, &href)? else {
        return Ok(Value::Undefined);
    };
    if apply_component(&mut url, component, &value) {
        set_attr(realm, element, "href", url.to_string())?;
    }
    Ok(Value::Undefined)
}

/// HTML §4.2.3 `base.href` getter: the `href` attribute parsed against the
/// document's fallback base URL (the document URL, ignoring `<base>`),
/// else the raw value.
fn base_href_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, BASE_I)?;
    let value = read_attr(realm, element, "href")?.unwrap_or_default();
    let parsed = with_page(realm, |page| page.url.join(&value).ok())?;
    Ok(match parsed {
        Some(url) => url.to_string(),
        None => value,
    }
    .into())
}

fn base_href_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, BASE_I, "href")
}

/// The URL `href` of `element` resolves to (for other areas).
pub(crate) fn resolved_href(
    realm: &mut dyn Realm,
    element: ferrite_dom::NodeId,
) -> Result<Option<Url>, Throw> {
    let href = with_doc(realm, |doc| {
        reflect::attr(doc, element, "href").map(str::to_string)
    })?;
    match href {
        Some(href) => reflect::resolve_url(realm, &href),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_follow_the_url_standard() {
        let url = Url::parse("https://u:p@example.test:8080/a/b?q=1#frag").ok();
        let get = |c| component_of(url.as_ref(), c);
        assert_eq!(get(Component::Origin), "https://example.test:8080");
        assert_eq!(get(Component::Protocol), "https:");
        assert_eq!(get(Component::Username), "u");
        assert_eq!(get(Component::Password), "p");
        assert_eq!(get(Component::Host), "example.test:8080");
        assert_eq!(get(Component::Hostname), "example.test");
        assert_eq!(get(Component::Port), "8080");
        assert_eq!(get(Component::Pathname), "/a/b");
        assert_eq!(get(Component::Search), "?q=1");
        assert_eq!(get(Component::Hash), "#frag");
        assert_eq!(component_of(None, Component::Protocol), ":");
        assert_eq!(component_of(None, Component::Host), "");
    }

    #[test]
    fn setters_respect_their_conditions() {
        let mut url = Url::parse("mailto:someone@example.test").unwrap();
        assert!(!apply_component(&mut url, Component::Host, "x"));
        assert!(!apply_component(&mut url, Component::Username, "x"));
        let mut url = Url::parse("https://example.test/").unwrap();
        assert!(apply_component(&mut url, Component::Protocol, "http:junk"));
        assert_eq!(url.as_str(), "http://example.test/");
        assert!(apply_component(&mut url, Component::Search, "?a=b"));
        assert!(apply_component(&mut url, Component::Hash, "x"));
        assert_eq!(url.as_str(), "http://example.test/?a=b#x");
        assert!(apply_component(&mut url, Component::Port, "99999"));
        assert_eq!(url.as_str(), "http://example.test/?a=b#x");
    }
}
