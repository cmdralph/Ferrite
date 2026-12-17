//! HTML §3.1.5 `document.cookie`: the cookie string of the page's document,
//! kept by the network layer's cookie jar ([`ferrite_net::Fetcher`]).
//!
//! The getter and setter ask the jar every time, so a cookie that a
//! `Set-Cookie` header set is seen by the next read, and one that script set
//! goes out with the next request. Only the page's own document has a
//! browsing context; the documents script creates are cookie-averse.

use ferrite_net::MAX_DOCUMENT_COOKIE_STRING_LEN;
use ferrite_script::{CallArgs, Realm, Throw, Value};
use url::Url;

use super::document::this_document;
use crate::script::bindings::dom_exception::dom_exception;
use crate::script::bindings::webidl::{dom_string, require_args};
use crate::script::bindings::with_page;

/// What a document's cookie access comes to (HTML §3.1.5 steps 1 and 2).
enum Access {
    /// "Cookie-averse": no browsing context, or a URL that is not
    /// `http(s):` (`about:`, `data:`, `file:`, `blob:`, `ferrite:`).
    Averse,
    /// An opaque origin: `SecurityError`.
    Opaque,
    /// The jar's document URL.
    Allowed(Url),
}

/// A cookie-averse document: one without a browsing context or whose URL's
/// scheme is not a network scheme (HTML §3.1.5; the engine loads no `ftp:`).
/// An `http(s):` URL's origin is always a tuple, and the engine has no
/// sandboxed documents, so [`Access::Opaque`] is not reachable today; it is
/// what the day sandboxing arrives needs.
fn access(realm: &mut dyn Realm, document: ferrite_dom::NodeId) -> Result<Access, Throw> {
    with_page(realm, |page| {
        if document != page.doc.root() || !matches!(page.url.scheme(), "http" | "https") {
            Access::Averse
        } else if page.url.origin().is_tuple() {
            Access::Allowed(page.url.clone())
        } else {
            Access::Opaque
        }
    })
}

fn security_error(realm: &mut dyn Realm, what: &str) -> Throw {
    let message = format!(
        "Failed to {what} the 'cookie' property from 'Document': Cookies are disabled inside 'data:' URLs and sandboxed documents."
    );
    dom_exception(realm, "SecurityError", &message)
}

/// `document.cookie` getter: the cookie string a script may see, or the
/// empty string for a cookie-averse document; `SecurityError` for an opaque
/// origin.
pub(super) fn cookie_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    match access(realm, document)? {
        Access::Averse => Ok(Value::from("")),
        Access::Opaque => Err(security_error(realm, "read")),
        Access::Allowed(url) => {
            let cookies = with_page(realm, |page| page.loader().document_cookies(&url))?;
            Ok(Value::String(cookies))
        }
    }
}

/// `document.cookie` setter: stores one cookie as a script may; does
/// nothing for a cookie-averse document; `SecurityError` for an opaque
/// origin. A string over [`MAX_DOCUMENT_COOKIE_STRING_LEN`] is dropped
/// here, so that it never travels further.
pub(super) fn cookie_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    require_args(realm, args, 1, "Document.cookie")?;
    let value = dom_string(realm, args.arg(0))?;
    match access(realm, document)? {
        Access::Averse => {}
        Access::Opaque => return Err(security_error(realm, "set")),
        Access::Allowed(url) => {
            if value.len() <= MAX_DOCUMENT_COOKIE_STRING_LEN {
                with_page(realm, |page| {
                    page.loader().set_document_cookie(&url, &value)
                })?;
            }
        }
    }
    Ok(Value::Undefined)
}
