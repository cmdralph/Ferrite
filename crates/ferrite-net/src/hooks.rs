//! Extension points: request interception (the content blocker), network
//! observers (the devtools network panel) and app-registered URL schemes.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use http::{HeaderMap, Method, StatusCode};
use url::{Origin, Url};

use crate::error::NetError;
use crate::request::{Destination, Request};
use crate::response::{HttpVersion, RequestId, Response, SecurityInfo, Timing};
use crate::site::Site;
use crate::util::{read, write};

/// What the interceptor sees about a request hop.
#[derive(Clone, Copy, Debug)]
pub struct RequestInfo<'a> {
    /// The fetch.
    pub id: RequestId,
    /// The URL about to be fetched (after HTTPS-Only upgrades).
    pub url: &'a Url,
    /// The method.
    pub method: &'a Method,
    /// The destination.
    pub destination: Destination,
    /// The initiating origin (`None` for browser-initiated requests).
    pub initiator: Option<&'a Origin>,
    /// The top-level site the request is made for.
    pub top_level_site: Option<&'a Site>,
    /// Whether the URL's site differs from the top-level site.
    pub is_third_party: bool,
    /// Whether this hop follows a redirect.
    pub is_redirect: bool,
}

/// The interceptor's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterceptDecision {
    /// Proceed.
    Allow,
    /// Fail the fetch with [`NetError::Blocked`].
    Block {
        /// Shown in devtools.
        reason: String,
    },
    /// Fetch this URL instead: an `http:`/`https:` URL or a `data:`
    /// surrogate (e.g. a no-op script). Any other scheme fails the fetch
    /// with [`NetError::InvalidRedirect`], so that a filter rule can never
    /// turn a web request into a `file:` or app-scheme load. Counts against
    /// the redirect limit.
    Redirect(Url),
}

/// A synchronous hook consulted before every HTTP(S) request hop,
/// including each redirect. Runs on a network thread and must be fast.
pub trait RequestInterceptor: Send + Sync {
    /// Decides what to do with the request.
    fn intercept(&self, info: &RequestInfo<'_>) -> InterceptDecision;
}

/// Sent when a fetch starts.
#[derive(Clone, Debug)]
pub struct RequestStartedEvent {
    /// The fetch.
    pub id: RequestId,
    /// The requested URL.
    pub url: Url,
    /// The method.
    pub method: Method,
    /// The destination.
    pub destination: Destination,
    /// The initiating origin.
    pub initiator: Option<Origin>,
    /// The top-level site.
    pub top_level_site: Option<Site>,
    /// The author-supplied headers.
    pub headers: HeaderMap,
    /// Wall-clock start.
    pub start_time: SystemTime,
}

/// Sent for every redirect followed.
#[derive(Clone, Debug)]
pub struct RequestRedirectedEvent {
    /// The fetch.
    pub id: RequestId,
    /// The URL that redirected.
    pub from: Url,
    /// The redirect target.
    pub to: Url,
    /// The redirect status (or 307 for an interceptor redirect).
    pub status: StatusCode,
    /// The redirect response's headers (empty for interceptor redirects).
    pub response_headers: HeaderMap,
}

/// Sent when a fetch finishes, successfully or not.
#[derive(Clone, Debug)]
pub struct RequestFinishedEvent {
    /// The fetch.
    pub id: RequestId,
    /// The final URL.
    pub url: Url,
    /// Every URL fetched.
    pub url_list: Vec<Url>,
    /// The final method.
    pub method: Method,
    /// The destination.
    pub destination: Destination,
    /// The final status, if a response arrived.
    pub status: Option<StatusCode>,
    /// The protocol of the final response.
    pub version: Option<HttpVersion>,
    /// Headers sent on the final hop (empty for non-HTTP fetches).
    pub request_headers: HeaderMap,
    /// Headers of the final response.
    pub response_headers: Option<HeaderMap>,
    /// Complete timing.
    pub timing: Timing,
    /// Whether the response came from the cache.
    pub from_cache: bool,
    /// Bytes received on the wire for the final body.
    pub encoded_body_size: u64,
    /// Decoded body bytes delivered.
    pub decoded_body_size: u64,
    /// TLS details of the final response.
    pub security: Option<SecurityInfo>,
    /// The peer address.
    pub remote_addr: Option<SocketAddr>,
    /// The error, if the fetch failed (including [`NetError::Blocked`]).
    pub error: Option<NetError>,
}

/// Receives every fetch's lifecycle. Callbacks run on network threads and
/// must not block.
pub trait NetObserver: Send + Sync {
    /// A fetch started.
    fn request_started(&self, event: &RequestStartedEvent) {
        let _ = event;
    }
    /// A redirect was followed.
    fn request_redirected(&self, event: &RequestRedirectedEvent) {
        let _ = event;
    }
    /// A fetch finished.
    fn request_finished(&self, event: &RequestFinishedEvent) {
        let _ = event;
    }
}

/// Serves an app-registered URL scheme such as `ferrite:`. Runs on a
/// blocking-capable thread; returning `None` reports
/// [`NetError::NotFound`].
pub trait SchemeHandler: Send + Sync {
    /// Produces the response for `request` (whose `url` is the current URL).
    fn handle(&self, request: &Request) -> Option<Response>;
}

impl<F> SchemeHandler for F
where
    F: Fn(&Request) -> Option<Response> + Send + Sync,
{
    fn handle(&self, request: &Request) -> Option<Response> {
        self(request)
    }
}

/// Schemes with built-in fetch implementations that cannot be overridden.
const RESERVED_SCHEMES: &[&str] = &[
    "http",
    "https",
    "data",
    "file",
    "about",
    "blob",
    "javascript",
];

/// The registered hooks of one service.
#[derive(Default)]
pub(crate) struct Hooks {
    interceptor: RwLock<Option<Arc<dyn RequestInterceptor>>>,
    observers: RwLock<Vec<Arc<dyn NetObserver>>>,
    schemes: RwLock<HashMap<String, Arc<dyn SchemeHandler>>>,
}

impl Hooks {
    pub(crate) fn set_interceptor(&self, interceptor: Option<Arc<dyn RequestInterceptor>>) {
        *write(&self.interceptor) = interceptor;
    }

    pub(crate) fn add_observer(&self, observer: Arc<dyn NetObserver>) {
        write(&self.observers).push(observer);
    }

    pub(crate) fn remove_observer(&self, observer: &Arc<dyn NetObserver>) {
        write(&self.observers).retain(|o| !Arc::ptr_eq(o, observer));
    }

    pub(crate) fn register_scheme(
        &self,
        scheme: &str,
        handler: Arc<dyn SchemeHandler>,
    ) -> Result<(), NetError> {
        let scheme = scheme.trim_end_matches(':').to_ascii_lowercase();
        let valid = scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid || RESERVED_SCHEMES.contains(&scheme.as_str()) {
            return Err(NetError::UnsupportedScheme(scheme));
        }
        write(&self.schemes).insert(scheme, handler);
        Ok(())
    }

    pub(crate) fn scheme_handler(&self, scheme: &str) -> Option<Arc<dyn SchemeHandler>> {
        read(&self.schemes).get(scheme).cloned()
    }

    /// Runs the interceptor; a panicking interceptor allows the request.
    pub(crate) fn intercept(&self, info: &RequestInfo<'_>) -> InterceptDecision {
        let interceptor = read(&self.interceptor).clone();
        let Some(interceptor) = interceptor else {
            return InterceptDecision::Allow;
        };
        catch_unwind(AssertUnwindSafe(|| interceptor.intercept(info))).unwrap_or_else(|_| {
            tracing::error!("request interceptor panicked; allowing {}", info.url);
            InterceptDecision::Allow
        })
    }

    fn each_observer(&self, f: impl Fn(&dyn NetObserver)) {
        let observers = read(&self.observers).clone();
        for observer in observers {
            if catch_unwind(AssertUnwindSafe(|| f(observer.as_ref()))).is_err() {
                tracing::error!("network observer panicked");
            }
        }
    }

    pub(crate) fn started(&self, event: &RequestStartedEvent) {
        self.each_observer(|o| o.request_started(event));
    }

    pub(crate) fn redirected(&self, event: &RequestRedirectedEvent) {
        self.each_observer(|o| o.request_redirected(event));
    }

    pub(crate) fn finished(&self, event: &RequestFinishedEvent) {
        self.each_observer(|o| o.request_finished(event));
    }

    pub(crate) fn has_observers(&self) -> bool {
        !read(&self.observers).is_empty()
    }
}
