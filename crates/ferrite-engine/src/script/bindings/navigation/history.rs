//! `History` (HTML §7.2.5): the one object per realm behind
//! `window.history`.

use std::rc::Rc;

use ferrite_script::{
    AttributeDef, CallArgs, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};
use url::Url;

use super::super::dom_exception::dom_exception;
use super::super::structured_clone;
use super::super::webidl::{dom_string, long, require_args, this_data};
use super::super::{host, with_page};
use super::{
    NavigationRequest, current_state, forget_state, history_handle, mark_committed, request,
    request_reload, save_scroll_position, state_call_allowed,
};
use crate::history::{
    HistoryEntry, MAX_STATE_BYTES, MAX_TOTAL_STATE_BYTES, ScrollRestoration, display_title,
};
use crate::script::bindings::events;

/// HTML §7.2.5 `History`.
pub(super) const HISTORY: InterfaceDef = InterfaceDef {
    name: "History",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "go",
            length: 0,
            f: go,
        },
        MethodDef {
            name: "back",
            length: 0,
            f: back,
        },
        MethodDef {
            name: "forward",
            length: 0,
            f: forward,
        },
        MethodDef {
            name: "pushState",
            length: 2,
            f: push_state,
        },
        MethodDef {
            name: "replaceState",
            length: 2,
            f: replace_state,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "length",
            get: get_length,
            set: None,
        },
        AttributeDef {
            name: "scrollRestoration",
            get: get_scroll_restoration,
            set: Some(set_scroll_restoration),
        },
        AttributeDef {
            name: "state",
            get: get_state,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// The host data of the `History` object (brand check).
struct HistoryData;

pub(super) fn new_object(realm: &mut dyn Realm) -> Result<Object, Throw> {
    realm.new_platform_object("History", Rc::new(HistoryData))
}

fn brand(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(), Throw> {
    this_data::<HistoryData>(realm, args).map(|_| ())
}

/// `length`: the number of entries in the session history.
fn get_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let history = history_handle(realm)?;
    let length = history.try_borrow().map_or(1, |h| h.len().max(1));
    Ok(Value::Number(length as f64))
}

/// `scrollRestoration`: "auto" or "manual" for the current entry.
fn get_scroll_restoration(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let history = history_handle(realm)?;
    let mode = history.current().map(|e| e.scroll_restoration);
    Ok(Value::from(match mode {
        Some(ScrollRestoration::Manual) => "manual",
        _ => "auto",
    }))
}

/// The setter: a value that is not one of the enumeration's keywords is
/// ignored (WebIDL §3.7.7: attribute setters of enumeration type do not
/// throw).
fn set_scroll_restoration(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let value = dom_string(realm, args.arg(0))?;
    let mode = match value.as_str() {
        "auto" => ScrollRestoration::Auto,
        "manual" => ScrollRestoration::Manual,
        _ => return Ok(Value::Undefined),
    };
    let history = history_handle(realm)?;
    if let Some(mut entry) = history.current_mut() {
        entry.scroll_restoration = mode;
    }
    Ok(Value::Undefined)
}

/// `state`: the current entry's state, deserialized once.
fn get_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let host = host(realm)?;
    current_state(realm, &host)
}

/// `go(delta)`: delta 0 reloads; anything else requests a traversal of the
/// history, which the engine performs after the script (HTML §7.2.5 "go").
fn go(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    let delta = match args.arg(0) {
        Value::Undefined => 0,
        value => long(realm, value)?,
    };
    traverse(realm, delta)
}

fn back(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    traverse(realm, -1)
}

fn forward(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    traverse(realm, 1)
}

fn traverse(realm: &mut dyn Realm, delta: i32) -> Result<Value, Throw> {
    let host = host(realm)?;
    if events::unloading(&host) {
        return Ok(Value::Undefined);
    }
    if !state_call_allowed(&host) {
        return Ok(Value::Undefined);
    }
    if delta == 0 {
        request_reload(realm, &host);
    } else {
        request(realm, &host, NavigationRequest::Traverse(delta as isize));
    }
    Ok(Value::Undefined)
}

fn push_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    require_args(realm, args, 2, "History.pushState")?;
    update(realm, args, false)
}

fn replace_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    brand(realm, args)?;
    require_args(realm, args, 2, "History.replaceState")?;
    update(realm, args, true)
}

/// HTML §7.2.5 "shared history push/replace state steps" and §7.4.2.3.2
/// "URL and history update steps": serialize `data`, check and parse the
/// URL, then (all at once) set the document's URL and push or replace the
/// entry. No `popstate`, no `hashchange`, no navigation.
///
/// The entry's state is bounded ([`MAX_STATE_BYTES`] each,
/// [`MAX_TOTAL_STATE_BYTES`] for the session history): "QuotaExceededError".
fn update(realm: &mut dyn Realm, args: &CallArgs<'_>, replace: bool) -> Result<Value, Throw> {
    // WebIDL: `any data`, `DOMString unused`, `optional USVString? url`.
    let data = args.arg(0).clone();
    dom_string(realm, args.arg(1))?;
    let url_input = match args.arg(2) {
        Value::Undefined | Value::Null => None,
        value => Some(dom_string(realm, value)?),
    };
    let host = host(realm)?;
    // Listeners of `beforeunload`/`pagehide`/`unload` may replace the
    // state of the entry being left, not push a new one under the
    // navigation that is unloading the document.
    if events::unloading(&host) && !replace {
        return Ok(Value::Undefined);
    }
    if !state_call_allowed(&host) {
        return Ok(Value::Undefined);
    }
    let serialized = structured_clone::serialize(realm, &data)?;
    let bytes = serialized.byte_size();
    let history = history_handle(realm)?;
    let (current_url, new_url) = {
        let input = url_input.as_deref();
        with_page(realm, |page| {
            let new = match input {
                None => Ok(page.url.clone()),
                Some(input) => match page.resolve(input) {
                    Some(url) if can_rewrite_url(&page.url, &url) => Ok(url),
                    _ => Err(()),
                },
            };
            (page.url.clone(), new)
        })?
    };
    let Ok(new_url) = new_url else {
        let message = format!(
            "A history state object with URL '{}' cannot be created in a document with origin \
             '{}' and URL '{current_url}'.",
            url_input.unwrap_or_default(),
            url::quirks::origin(&current_url),
        );
        return Err(dom_exception(realm, "SecurityError", &message));
    };
    let replaced_bytes = if replace {
        history.current().map_or(0, |e| e.state_bytes)
    } else {
        0
    };
    let total = history
        .try_borrow()
        .map_or(0, |h| h.total_state_bytes())
        .saturating_sub(replaced_bytes);
    if bytes > MAX_STATE_BYTES || total.saturating_add(bytes) > MAX_TOTAL_STATE_BYTES {
        return Err(dom_exception(
            realm,
            "QuotaExceededError",
            "The history state object is too large.",
        ));
    }
    let scroll = save_scroll_position(&host, &history);
    let title = with_page(realm, |page| {
        if new_url != page.url {
            page.set_url(new_url.clone());
        }
        display_title(page)
    })?;
    let existing = history.current().map(|e| e.clone());
    let entry = match (&existing, replace) {
        (Some(current), true) => HistoryEntry {
            url: new_url,
            title,
            state: Some(serialized),
            state_bytes: bytes,
            ..current.clone()
        },
        _ => {
            let doc_id = with_page(realm, |page| page.id)?;
            let mut entry = HistoryEntry::new(new_url, title, scroll, doc_id);
            entry.state = Some(serialized);
            entry.state_bytes = bytes;
            if let Some(current) = &existing {
                entry.scroll_restoration = current.scroll_restoration;
            }
            entry
        }
    };
    if replace {
        history.replace(entry);
    } else {
        history.push(entry);
    }
    forget_state(&host);
    mark_committed(&host);
    Ok(Value::Undefined)
}

/// HTML §7.2.5 "can have its URL rewritten": a document may change its URL
/// to `target` without a navigation only if nothing but the path, query
/// and fragment differ for `http(s):` (everything but the fragment cannot
/// differ in the rarely reached cases, `file:` allows the query to change
/// but not the path).
pub(super) fn can_rewrite_url(document: &Url, target: &Url) -> bool {
    if target.scheme() != document.scheme()
        || target.username() != document.username()
        || target.password() != document.password()
        || target.host_str() != document.host_str()
        || target.port() != document.port()
    {
        return false;
    }
    match target.scheme() {
        "http" | "https" => true,
        "file" => target.path() == document.path(),
        _ => target.path() == document.path() && target.query() == document.query(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn rewriting_urls() {
        let doc = url("https://a.test/dir/page?x=1#f");
        assert!(can_rewrite_url(&doc, &url("https://a.test/other?y#g")));
        assert!(!can_rewrite_url(&doc, &url("https://b.test/dir/page")));
        assert!(!can_rewrite_url(&doc, &url("http://a.test/dir/page")));
        assert!(!can_rewrite_url(&doc, &url("https://a.test:8443/dir/page")));
        assert!(!can_rewrite_url(&doc, &url("https://u@a.test/dir/page")));
        let file = url("file:///tmp/a.html");
        assert!(can_rewrite_url(&file, &url("file:///tmp/a.html?q#h")));
        assert!(!can_rewrite_url(&file, &url("file:///tmp/b.html")));
        let data = url("data:text/html,hi");
        assert!(can_rewrite_url(&data, &url("data:text/html,hi#x")));
        assert!(!can_rewrite_url(&data, &url("data:text/html,other")));
    }
}
