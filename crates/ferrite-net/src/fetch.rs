//! The fetch algorithm: a browser-engine subset of WHATWG Fetch §4 —
//! main fetch and scheme dispatch (§4.1, §4.3), HTTP fetch with redirects
//! (§4.4, §4.5), HTTP-network-or-cache fetch (§4.6), HTTP-network fetch
//! (§4.7) and the CORS-preflight fetch (§4.8; the rules live in
//! [`crate::cors`]) — wired to the connection pool, cookie jar, HTTP cache,
//! interceptor and observers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::header::{self, HeaderName};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use tokio::io::AsyncReadExt;
use url::{Origin, Url};

use crate::cache::{CacheKey, Lookup, StoredResponse, is_storable, url_key};
use crate::cookies::CookieContext;
use crate::cors::{self, CorsRequest, PreflightScope, Tainting};
use crate::data_url::process_data_url;
use crate::decode::ContentDecoder;
use crate::error::{NetError, TimeoutPhase};
use crate::file::{LocalBody, LocalResponse, fetch_file};
use crate::handle::{Canceller, FetchEvent, FetchEventSink};
use crate::hooks::{
    InterceptDecision, RequestFinishedEvent, RequestInfo, RequestRedirectedEvent,
    RequestStartedEvent,
};
use crate::pool::{Body, ConnInfo, Lease, PoolKey, map_hyper_error};
use crate::referrer::{determine_referrer, origin_header_value};
use crate::request::{
    CacheMode, CredentialsMode, Destination, RedirectMode, Referrer, ReferrerPolicy, Request,
    RequestMode,
};
use crate::response::{
    FetchSummary, HttpVersion, RequestId, ResponseHead, ResponseType, SecurityInfo, Span, Timing,
};
use crate::service::{Inner, NetConfig};
use crate::site::{Site, is_loopback_url, is_potentially_trustworthy};
use crate::util::combined_header;

/// Read size for streaming local files.
const FILE_CHUNK: usize = 64 * 1024;
/// Redirect bodies up to this size are drained so the connection can be
/// reused; larger ones close it.
const REDIRECT_DRAIN_LIMIT: usize = 64 * 1024;
/// How long draining a redirect body may take.
const REDIRECT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Request-body-header names (Fetch §2.2.2), removed when a redirect
/// rewrites the method to `GET`.
const REQUEST_BODY_HEADERS: [HeaderName; 4] = [
    header::CONTENT_ENCODING,
    header::CONTENT_LANGUAGE,
    header::CONTENT_LOCATION,
    header::CONTENT_TYPE,
];

/// Author headers that the network layer owns (connection management and
/// framing); they are removed before sending.
const HOP_BY_HOP_HEADERS: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "host",
    "content-length",
];

/// The document `Accept` header value (Fetch §2.2.2).
const DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// The mutable per-fetch request state (the Fetch "request" fields that
/// change across redirects).
struct FetchState {
    id: RequestId,
    method: Method,
    initial_url: Url,
    url_list: Vec<Url>,
    headers: HeaderMap,
    body: Option<Bytes>,
    destination: Destination,
    mode: RequestMode,
    use_cors_preflight: bool,
    /// Fetch §2.2.5 "response tainting" of the current hop.
    tainting: Tainting,
    redirect_mode: RedirectMode,
    credentials: CredentialsMode,
    referrer: Referrer,
    referrer_policy: ReferrerPolicy,
    origin: Option<Origin>,
    top_level_site: Option<Site>,
    cache_mode: CacheMode,
    user_activated: bool,
    /// [`Request::local_access`].
    local_access: bool,
    redirect_count: u32,
    /// The original `http:` URL when HTTPS-Only mode upgraded the current
    /// URL.
    upgraded_from: Option<Url>,
    start: Instant,
    timing: Timing,
    /// Headers sent on the latest network hop (for observers).
    sent_headers: HeaderMap,
}

impl FetchState {
    fn new(id: RequestId, request: Request, config: &NetConfig) -> Self {
        let mode = request.effective_mode();
        let mut headers = request.headers;
        for name in HOP_BY_HOP_HEADERS {
            headers.remove(name);
        }
        Self {
            id,
            method: request.method,
            initial_url: request.url.clone(),
            url_list: vec![request.url],
            headers,
            body: request.body,
            destination: request.destination,
            mode,
            use_cors_preflight: request.use_cors_preflight,
            tainting: Tainting::Basic,
            redirect_mode: request.redirect,
            credentials: request.credentials,
            referrer: request.referrer,
            referrer_policy: request.referrer_policy,
            origin: request.origin,
            top_level_site: request.top_level_site,
            cache_mode: request.cache_mode,
            user_activated: request.user_activated,
            local_access: request.local_access,
            redirect_count: 0,
            upgraded_from: None,
            start: Instant::now(),
            timing: Timing::new(config.clock.now()),
            sent_headers: HeaderMap::new(),
        }
    }

    /// The current URL: the last of the URL list (which starts with the
    /// request URL and only grows).
    fn current_url(&self) -> Url {
        self.url_list.last().unwrap_or(&self.initial_url).clone()
    }

    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// The top-level site for decisions about `url`: for a top-level
    /// navigation, the URL's own site.
    fn effective_top_level_site(&self, url: &Url) -> Option<Site> {
        if self.destination == Destination::Document {
            Some(Site::from_url(url))
        } else {
            self.top_level_site.clone()
        }
    }

    /// A [`Request`] snapshot for the current URL (for scheme handlers).
    fn to_request(&self) -> Request {
        let mut request = Request::new(self.method.clone(), self.current_url());
        request.headers = self.headers.clone();
        request.body = self.body.clone();
        request.destination = self.destination;
        request.mode = Some(self.mode);
        request.use_cors_preflight = self.use_cors_preflight;
        request.redirect = self.redirect_mode;
        request.credentials = self.credentials;
        request.referrer = self.referrer.clone();
        request.referrer_policy = self.referrer_policy;
        request.origin = self.origin.clone();
        request.top_level_site = self.top_level_site.clone();
        request.cache_mode = self.cache_mode;
        request.user_activated = self.user_activated;
        request.local_access = self.local_access;
        request
    }
}

/// What observers learn about the final response.
#[derive(Default)]
struct Record {
    status: Option<StatusCode>,
    version: Option<HttpVersion>,
    response_headers: Option<HeaderMap>,
    from_cache: bool,
    security: Option<SecurityInfo>,
    remote_addr: Option<SocketAddr>,
    encoded: u64,
    decoded: u64,
}

/// Information needed to store a response once its body is complete.
struct StoreTicket {
    key: CacheKey,
    request_headers: HeaderMap,
    request_time: std::time::SystemTime,
    response_time: std::time::SystemTime,
}

enum HopBody {
    Network { incoming: Incoming, lease: Lease },
    Stored(Bytes),
}

/// The response of one HTTP hop.
struct Hop {
    status: StatusCode,
    status_text: String,
    version: HttpVersion,
    headers: HeaderMap,
    body: HopBody,
    from_cache: bool,
    revalidated: bool,
    security: Option<SecurityInfo>,
    remote_addr: Option<SocketAddr>,
    store: Option<StoreTicket>,
}

impl Hop {
    fn from_cache(
        stored: StoredResponse,
        revalidated: bool,
        remote_addr: Option<SocketAddr>,
    ) -> Self {
        Self {
            status: stored.status,
            status_text: stored.status_text,
            version: stored.version,
            headers: stored.headers,
            body: HopBody::Stored(stored.body),
            from_cache: true,
            revalidated,
            security: stored.security,
            remote_addr,
            store: None,
        }
    }
}

/// Runs one fetch to completion, delivering events to `sink` and always
/// finishing with exactly one [`FetchEvent::Done`].
pub(crate) async fn run(
    inner: Arc<Inner>,
    request: Request,
    id: RequestId,
    sink: &mut dyn FetchEventSink,
    canceller: Canceller,
) {
    let total_timeout = request.timeout;
    if inner.hooks.has_observers() {
        inner.hooks.started(&RequestStartedEvent {
            id,
            url: request.url.clone(),
            method: request.method.clone(),
            destination: request.destination,
            initiator: request.origin.clone(),
            top_level_site: request.top_level_site.clone(),
            headers: request.headers.clone(),
            start_time: inner.config.clock.now(),
        });
    }
    let mut st = FetchState::new(id, request, &inner.config);
    let mut record = Record::default();
    let outcome = {
        let main = main_fetch(&inner, &mut st, &mut record, sink);
        let bounded = async {
            match total_timeout {
                Some(limit) => {
                    tokio::time::timeout(limit, main)
                        .await
                        .unwrap_or(Err(NetError::Timeout {
                            phase: TimeoutPhase::Total,
                        }))
                }
                None => main.await,
            }
        };
        tokio::select! {
            biased;
            () = canceller.cancelled() => Err(NetError::Cancelled),
            result = bounded => result,
        }
    };
    st.timing.end = Some(st.elapsed());
    let result = outcome.map(|()| {
        Box::new(FetchSummary {
            request_id: id,
            timing: st.timing.clone(),
            encoded_body_size: record.encoded,
            decoded_body_size: record.decoded,
        })
    });
    if inner.hooks.has_observers() {
        inner.hooks.finished(&RequestFinishedEvent {
            id,
            url: st.current_url(),
            url_list: st.url_list.clone(),
            method: st.method.clone(),
            destination: st.destination,
            status: record.status,
            version: record.version,
            request_headers: st.sent_headers.clone(),
            response_headers: record.response_headers.take(),
            timing: st.timing.clone(),
            from_cache: record.from_cache,
            encoded_body_size: record.encoded,
            decoded_body_size: record.decoded,
            security: record.security.take(),
            remote_addr: record.remote_addr,
            error: result.as_ref().err().cloned(),
        });
    }
    if let Err(error) = &result {
        tracing::debug!("fetch {id} failed: {error}");
    }
    sink.deliver(FetchEvent::Done(result));
}

/// HTTPS-Only mode (and its exemptions) for the current URL.
fn apply_https_only(config: &NetConfig, st: &mut FetchState) {
    st.upgraded_from = None;
    if !config.https_only {
        return;
    }
    let Some(url) = st.url_list.last_mut() else {
        return;
    };
    if url.scheme() != "http" || is_loopback_url(url) {
        return;
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if config
        .https_only_exempt_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(&host))
    {
        return;
    }
    let original = url.clone();
    if url.set_scheme("https").is_ok() {
        st.upgraded_from = Some(original);
    }
}

/// Converts a connection failure of an HTTPS-Only upgrade into
/// [`NetError::HttpsOnly`].
fn https_only_error(st: &FetchState, error: NetError) -> NetError {
    match &st.upgraded_from {
        Some(original) if error.is_connection_failure() => NetError::HttpsOnly {
            url: original.to_string(),
            message: error.to_string(),
        },
        _ => error,
    }
}

/// Fetch §4.1 "main fetch" / §4.3 "scheme fetch" / §4.4 "HTTP fetch",
/// looping over redirects.
async fn main_fetch(
    inner: &Inner,
    st: &mut FetchState,
    rec: &mut Record,
    sink: &mut dyn FetchEventSink,
) -> Result<(), NetError> {
    if st.headers.keys_len() > Request::MAX_HEADER_NAMES {
        return Err(NetError::HeadersTooLarge);
    }
    apply_https_only(&inner.config, st);
    loop {
        let url = st.current_url();
        let hop_start = st.elapsed();
        st.timing.reset_hop(hop_start);
        match url.scheme() {
            "http" | "https" => {
                // Fetch §4.1 "main fetch": mode and tainting of this hop,
                // before anything is sent (a redirect re-runs this).
                st.tainting = cors::response_tainting(
                    st.mode,
                    st.origin.as_ref(),
                    &url,
                    st.tainting,
                    st.redirect_mode,
                )?;
            }
            "about" => {
                // Fetch §4.3: only about:blank has a response.
                if url.path() != "blank" {
                    return Err(NetError::NotFound(url.to_string()));
                }
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html;charset=utf-8"),
                );
                let local = LocalResponse {
                    status: StatusCode::OK,
                    headers,
                    body: LocalBody::Bytes(Bytes::new()),
                };
                return deliver_local(inner, st, rec, sink, local).await;
            }
            "data" => {
                let data = process_data_url(&url)
                    .ok_or_else(|| NetError::InvalidUrl(format!("malformed data: URL {url}")))?;
                let mut headers = HeaderMap::new();
                if let Ok(value) = HeaderValue::from_str(&data.mime_type.to_string()) {
                    headers.insert(header::CONTENT_TYPE, value);
                }
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(data.body.len()));
                let local = LocalResponse {
                    status: StatusCode::OK,
                    headers,
                    body: LocalBody::Bytes(Bytes::from(data.body)),
                };
                return deliver_local(inner, st, rec, sink, local).await;
            }
            "file" => {
                check_local_access(st, &url)?;
                let local = fetch_file(&url, inner.config.max_body_size).await?;
                return deliver_local(inner, st, rec, sink, local).await;
            }
            scheme => {
                // Checked first so that web content cannot even probe which
                // app schemes exist.
                check_local_access(st, &url)?;
                let Some(handler) = inner.hooks.scheme_handler(scheme) else {
                    return Err(NetError::UnsupportedScheme(scheme.to_string()));
                };
                let request = st.to_request();
                let response = tokio::task::spawn_blocking(move || handler.handle(&request))
                    .await
                    .map_err(|_| NetError::Io(format!("the {scheme}: handler failed")))?
                    .ok_or_else(|| NetError::NotFound(url.to_string()))?;
                let local = LocalResponse {
                    status: response.head.status,
                    headers: response.head.headers,
                    body: LocalBody::Bytes(response.body),
                };
                return deliver_local(inner, st, rec, sink, local).await;
            }
        }

        // The content blocker sees every HTTP(S) hop.
        match intercept(inner, st, &url) {
            InterceptDecision::Allow => {}
            InterceptDecision::Block { reason } => return Err(NetError::Blocked { reason }),
            InterceptDecision::Redirect(target) => {
                // Surrogates are network or `data:` URLs; an interceptor
                // must not turn a web request into a local one.
                if !matches!(target.scheme(), "http" | "https" | "data") {
                    return Err(NetError::InvalidRedirect(format!(
                        "interceptor redirect to unsupported URL {target}"
                    )));
                }
                if st.redirect_count >= inner.config.max_redirects {
                    return Err(NetError::TooManyRedirects {
                        limit: inner.config.max_redirects,
                    });
                }
                st.redirect_count += 1;
                if inner.hooks.has_observers() {
                    inner.hooks.redirected(&RequestRedirectedEvent {
                        id: st.id,
                        from: url.clone(),
                        to: target.clone(),
                        status: StatusCode::TEMPORARY_REDIRECT,
                        response_headers: HeaderMap::new(),
                    });
                }
                mark_redirect(st);
                st.url_list.push(target);
                apply_https_only(&inner.config, st);
                continue;
            }
        }

        // Fetch §4.4 step 4: a CORS request that needs a preflight does not
        // reach the network before the preflight succeeded.
        if st.tainting == Tainting::Cors {
            cors_preflight(inner, st, &url).await?;
        }
        let hop = http_network_or_cache_fetch(inner, st, rec).await?;
        // Fetch §4.4 step 5: the CORS check, on every response of a CORS
        // request (redirects and cached responses included).
        if st.tainting == Tainting::Cors {
            cors::cors_check(
                &hop.headers,
                &serialized_request_origin(st),
                st.credentials == CredentialsMode::Include,
            )?;
        }
        // Fetch §4.4 step 8: redirect statuses, by redirect mode.
        if matches!(hop.status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            match st.redirect_mode {
                RedirectMode::Error => {
                    let location = hop
                        .headers
                        .get(header::LOCATION)
                        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                        .unwrap_or_default();
                    return Err(NetError::RedirectNotAllowed { location });
                }
                // §4.5 step 4: without a Location the response is final.
                RedirectMode::Follow if hop.headers.contains_key(header::LOCATION) => {
                    follow_redirect(inner, st, hop).await?;
                    continue;
                }
                // Manual mode follows nothing (Fetch §4.3 "HTTP fetch" step
                // 6): a non-navigation request gets an opaque-redirect
                // response whatever its Location holds; the URL is parsed
                // only when a redirect is followed (§4.4).
                RedirectMode::Follow | RedirectMode::Manual => {}
            }
        }
        return deliver_http(inner, st, rec, sink, hop).await;
    }
}

/// Web content must never read local files or privileged app pages: a
/// document-initiated request may use `file:` and app schemes only when the
/// engine granted it [`Request::local_access`]. Browser-initiated requests
/// (no initiator origin) always may.
fn check_local_access(st: &FetchState, url: &Url) -> Result<(), NetError> {
    if st.origin.is_none() || st.local_access {
        return Ok(());
    }
    Err(NetError::Blocked {
        reason: format!("web content may not load {}: URLs ({url})", url.scheme()),
    })
}

fn intercept(inner: &Inner, st: &FetchState, url: &Url) -> InterceptDecision {
    let top = st.effective_top_level_site(url);
    let is_third_party = top
        .as_ref()
        .is_some_and(|t| !t.is_schemelessly_same_site(&Site::from_url(url)));
    inner.hooks.intercept(&RequestInfo {
        id: st.id,
        url,
        method: &st.method,
        destination: st.destination,
        initiator: st.origin.as_ref(),
        top_level_site: top.as_ref(),
        is_third_party,
        is_redirect: st.url_list.len() > 1,
    })
}

/// Records redirect timing (Resource Timing `redirectStart/End`).
fn mark_redirect(st: &mut FetchState) {
    let now = st.elapsed();
    let start = st.timing.redirect.map_or(Duration::ZERO, |r| r.start);
    st.timing.redirect = Some(Span { start, end: now });
}

/// Reads and discards a small redirect body so the connection can be
/// reused. Returns whether the body was fully consumed.
async fn drain(incoming: &mut Incoming) -> bool {
    let drained = async {
        let mut total = 0usize;
        while let Some(frame) = incoming.frame().await {
            match frame {
                Ok(frame) => {
                    if let Some(data) = frame.data_ref() {
                        total += data.len();
                        if total > REDIRECT_DRAIN_LIMIT {
                            return false;
                        }
                    }
                }
                Err(_) => return false,
            }
        }
        true
    };
    tokio::time::timeout(REDIRECT_DRAIN_TIMEOUT, drained)
        .await
        .unwrap_or(false)
}

/// Whether the connection may be reused after this response.
fn connection_reusable(headers: &HeaderMap) -> bool {
    !combined_header(headers, "connection")
        .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")))
}

/// The `Location` value of a redirect (Fetch §2.2.6 "location URL" step
/// 2: "extract header list values"). Several differing `Location` fields
/// do not form a valid URI-reference, so they are a failure, as in
/// Chromium (`ERR_RESPONSE_HEADERS_MULTIPLE_LOCATION`): an injected second
/// `Location` must not pick the target.
fn location_value(headers: &HeaderMap) -> Result<String, NetError> {
    let mut values = headers
        .get_all(header::LOCATION)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let first = values.next().unwrap_or_default();
    if values.any(|other| other.trim() != first.trim()) {
        return Err(NetError::InvalidRedirect(
            "multiple differing Location headers".into(),
        ));
    }
    Ok(first)
}

/// The location URL of a redirect response (Fetch §2.2.6), with the
/// request's fragment inherited when the location has none.
fn location_url(current: &Url, headers: &HeaderMap) -> Result<Url, NetError> {
    let location_raw = location_value(headers)?;
    let mut location = current
        .join(location_raw.trim())
        .map_err(|e| NetError::InvalidRedirect(format!("bad Location {location_raw:?}: {e}")))?;
    if location.fragment().is_none()
        && let Some(fragment) = current.fragment()
    {
        location.set_fragment(Some(fragment));
    }
    Ok(location)
}

/// Fetch §4.5 "HTTP-redirect fetch" for a redirect response.
async fn follow_redirect(inner: &Inner, st: &mut FetchState, hop: Hop) -> Result<(), NetError> {
    let current = st.current_url();
    let location = location_url(&current, &hop.headers)?;
    // Steps 6-8. This is also what keeps web content from redirecting
    // into `file:`, app schemes (`ferrite:`), `data:` or `javascript:`.
    if !matches!(location.scheme(), "http" | "https") {
        return Err(NetError::InvalidRedirect(format!(
            "redirect to non-HTTP(S) URL {location}"
        )));
    }
    // Step 9: a CORS request may not be redirected to another origin's URL
    // that carries credentials, nor may a CORS-tainted one to any.
    let has_credentials = !location.username().is_empty() || location.password().is_some();
    if has_credentials
        && ((st.mode == RequestMode::Cors
            && st.origin.as_ref().is_some_and(|o| *o != location.origin()))
            || st.tainting == Tainting::Cors)
    {
        return Err(NetError::InvalidRedirect(
            "cross-origin CORS redirect to a URL with credentials".into(),
        ));
    }
    if st.redirect_count >= inner.config.max_redirects {
        return Err(NetError::TooManyRedirects {
            limit: inner.config.max_redirects,
        });
    }
    st.redirect_count += 1;

    // Release the connection, then cache permanent redirects.
    let Hop {
        status,
        headers,
        body,
        store,
        ..
    } = hop;
    if let HopBody::Network {
        mut incoming,
        lease,
    } = body
        && drain(&mut incoming).await
        && connection_reusable(&headers)
    {
        lease.release();
    }
    if let Some(ticket) = store {
        inner.cache.store(
            ticket.key,
            &ticket.request_headers,
            StoredResponse {
                status,
                status_text: status.canonical_reason().unwrap_or("").to_string(),
                version: HttpVersion::Http11,
                headers: headers.clone(),
                body: Bytes::new(),
                security: None,
                request_time: ticket.request_time,
                response_time: ticket.response_time,
            },
        );
    }

    // Step 12: method rewriting.
    let code = status.as_u16();
    if ((code == 301 || code == 302) && st.method == Method::POST)
        || (code == 303 && st.method != Method::GET && st.method != Method::HEAD)
    {
        st.method = Method::GET;
        st.body = None;
        for name in &REQUEST_BODY_HEADERS {
            st.headers.remove(name);
        }
    }
    // Step 13: credentials do not cross origins. Fetch only lists
    // `Authorization` because `Cookie` and `Proxy-Authorization` are
    // forbidden author headers there; this layer accepts them from the
    // engine, so they must not leak to another origin either. (Cookies
    // from the jar are recomputed for every hop.)
    if current.origin() != location.origin() {
        st.headers.remove(header::AUTHORIZATION);
        st.headers.remove(header::PROXY_AUTHORIZATION);
        st.headers.remove(header::COOKIE);
    }
    // Step 17: set request's referrer policy on redirect (Referrer Policy
    // §8.2).
    if let Some(policy) = combined_header(&headers, "referrer-policy")
        .and_then(|value| ReferrerPolicy::from_header_value(&value))
    {
        st.referrer_policy = policy;
    }
    if inner.hooks.has_observers() {
        inner.hooks.redirected(&RequestRedirectedEvent {
            id: st.id,
            from: current,
            to: location.clone(),
            status,
            response_headers: headers,
        });
    }
    mark_redirect(st);
    st.url_list.push(location);
    apply_https_only(&inner.config, st);
    Ok(())
}

fn is_safe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// Fetch §2.2.5 "redirect-taint" is "cross-site".
fn redirect_taint_is_cross_site(st: &FetchState) -> bool {
    let origin_site = st.origin.as_ref().map(Site::from_origin);
    let mut last: Option<&Url> = None;
    for url in &st.url_list {
        if let Some(previous) = last {
            let previous_site = Site::from_url(previous);
            let url_same = Site::from_url(url).is_same_site(&previous_site);
            let origin_same = origin_site
                .as_ref()
                .is_some_and(|s| s.is_same_site(&previous_site));
            if !url_same && !origin_same {
                return true;
            }
        }
        last = Some(url);
    }
    false
}

/// The RFC 6265bis §5.2 same-site status and retrieval context for an
/// HTTP request to `url`.
fn cookie_context<'a>(st: &FetchState, url: &'a Url, top: Option<&Site>) -> CookieContext<'a> {
    let top_level_navigation = st.destination == Destination::Document;
    let target = Site::from_url(url);
    let initiator = st.origin.as_ref().map(Site::from_origin);
    let mut same_site = true;
    if top_level_navigation {
        // The new document's site for cookies is the target itself; the
        // request is same-site iff its initiator (if any) is.
        if let Some(initiator) = &initiator
            && !initiator.is_same_site(&target)
        {
            same_site = false;
        }
    } else {
        if let Some(top) = top
            && !top.is_same_site(&target)
        {
            same_site = false;
        }
        // A cross-site initiating document has an opaque site for cookies.
        if let (Some(initiator), Some(top)) = (&initiator, top)
            && !initiator.is_same_site(top)
        {
            same_site = false;
        }
    }
    if redirect_taint_is_cross_site(st) {
        same_site = false;
    }
    CookieContext {
        url,
        http_api: true,
        same_site,
        top_level_navigation,
        safe_method: is_safe_method(&st.method),
    }
}

/// Fetch §2.2.5 "redirect-tainted origin": some hop's URL is cross-origin
/// with the previous one while the request's origin is cross-origin with
/// that previous URL.
fn has_redirect_tainted_origin(st: &FetchState) -> bool {
    let Some(origin) = &st.origin else {
        return false;
    };
    st.url_list.windows(2).any(|pair| match pair {
        [last, url] => {
            let last_origin = last.origin();
            url.origin() != last_origin && *origin != last_origin
        }
        _ => false,
    })
}

/// `Sec-Fetch-Site` (Fetch Metadata §2.4).
fn sec_fetch_site(st: &FetchState) -> &'static str {
    let Some(origin) = &st.origin else {
        return "none";
    };
    let origin_site = Site::from_origin(origin);
    let mut value = "same-origin";
    for url in &st.url_list {
        if url.origin() == *origin {
            continue;
        }
        value = "same-site";
        if !origin_site.is_same_site(&Site::from_url(url)) {
            return "cross-site";
        }
    }
    value
}

fn accept_for(destination: Destination) -> &'static str {
    // Fetch §4.1 "fetch" step 12, with our supported image formats.
    match destination {
        Destination::Document | Destination::Iframe => DOCUMENT_ACCEPT,
        Destination::Image => "image/webp,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5",
        Destination::Style => "text/css,*/*;q=0.1",
        _ => "*/*",
    }
}

fn insert_str(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// Builds the header list for an HTTP hop (Fetch §4.1 step 12, §4.6 steps
/// 8.4–8.21, Fetch Metadata).
fn build_headers(inner: &Inner, st: &FetchState, url: &Url, cache_mode: CacheMode) -> HeaderMap {
    let config = &inner.config;
    let mut headers = st.headers.clone();
    if !headers.contains_key(header::ACCEPT) {
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static(accept_for(st.destination)),
        );
    }
    if !headers.contains_key(header::ACCEPT_LANGUAGE) && !config.accept_language.is_empty() {
        insert_str(
            &mut headers,
            header::ACCEPT_LANGUAGE,
            &config.accept_language,
        );
    }
    match &st.body {
        Some(body) => {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        }
        None if st.method == Method::POST || st.method == Method::PUT => {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        }
        None => {}
    }
    if let Some(referrer) = determine_referrer(&st.referrer, st.referrer_policy, url) {
        insert_str(&mut headers, header::REFERER, referrer.as_str());
    }
    // Fetch §3.2 "append a request Origin header": always for a request
    // whose response tainting is "cors"; otherwise only for methods other
    // than GET and HEAD, which in `cors` mode (a same-origin fetch())
    // skip the referrer-policy rules.
    let origin_always = st.tainting == Tainting::Cors
        || (st.mode == RequestMode::Cors && st.method != Method::GET && st.method != Method::HEAD);
    if let Some(origin) = origin_header_value(
        st.origin.as_ref(),
        has_redirect_tainted_origin(st),
        &st.method,
        origin_always,
        st.referrer_policy,
        url,
    ) {
        insert_str(&mut headers, header::ORIGIN, &origin);
    }
    if is_potentially_trustworthy(url) {
        headers.insert(
            HeaderName::from_static("sec-fetch-dest"),
            HeaderValue::from_static(st.destination.as_str()),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-mode"),
            HeaderValue::from_static(st.mode.as_str()),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static(sec_fetch_site(st)),
        );
        if st.destination.is_navigation() && st.user_activated {
            headers.insert(
                HeaderName::from_static("sec-fetch-user"),
                HeaderValue::from_static("?1"),
            );
        }
    }
    if !headers.contains_key(header::USER_AGENT) {
        insert_str(&mut headers, header::USER_AGENT, &config.user_agent);
    }
    if cache_mode == CacheMode::NoCache && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=0"));
    }
    if matches!(cache_mode, CacheMode::NoStore | CacheMode::Reload) {
        if !headers.contains_key(header::PRAGMA) {
            headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        }
        if !headers.contains_key(header::CACHE_CONTROL) {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        }
    }
    if headers.contains_key(header::RANGE) {
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    if !headers.contains_key(header::ACCEPT_ENCODING) {
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br"),
        );
    }
    if st.destination.is_navigation() && !headers.contains_key("upgrade-insecure-requests") {
        headers.insert(
            HeaderName::from_static("upgrade-insecure-requests"),
            HeaderValue::from_static("1"),
        );
    }
    headers
}

fn has_conditional_headers(headers: &HeaderMap) -> bool {
    [
        header::IF_MODIFIED_SINCE,
        header::IF_NONE_MATCH,
        header::IF_UNMODIFIED_SINCE,
        header::IF_MATCH,
        header::IF_RANGE,
    ]
    .iter()
    .any(|h| headers.contains_key(h))
}

/// Whether a byte may appear unescaped in a request target accepted by the
/// `http` crate (RFC 3986 unreserved, sub-delims, ":@/?" and "%").
fn is_target_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?%".contains(&byte)
}

fn escape_target(target: &str) -> String {
    let mut out = String::with_capacity(target.len());
    for byte in target.bytes() {
        if is_target_byte(byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The `Host` header / `:authority` value: host plus non-default port.
fn authority(url: &Url) -> Result<String, NetError> {
    let host = url
        .host_str()
        .ok_or_else(|| NetError::InvalidUrl(format!("{url} has no host")))?;
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// Builds the `http::Request` for a connection: origin-form target and a
/// `Host` header for HTTP/1.1, absolute form (pseudo-headers) for HTTP/2.
fn build_request(
    url: &Url,
    method: &Method,
    headers: &HeaderMap,
    body: &Bytes,
    h2: bool,
) -> Result<http::Request<Body>, NetError> {
    let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let target = if target.is_empty() { "/" } else { target };
    let authority = authority(url)?;
    let uri_text = if h2 {
        format!("{}://{authority}{target}", url.scheme())
    } else {
        target.to_string()
    };
    let uri = match http::Uri::try_from(uri_text.as_str()) {
        Ok(uri) => uri,
        Err(_) => {
            let escaped = if h2 {
                format!("{}://{authority}{}", url.scheme(), escape_target(target))
            } else {
                escape_target(target)
            };
            http::Uri::try_from(escaped.as_str())
                .map_err(|e| NetError::InvalidUrl(format!("{url}: {e}")))?
        }
    };
    let mut request = http::Request::builder()
        .method(method.clone())
        .uri(uri)
        .version(if h2 {
            http::Version::HTTP_2
        } else {
            http::Version::HTTP_11
        })
        .body(Full::new(body.clone()))
        .map_err(|e| NetError::InvalidUrl(format!("{url}: {e}")))?;
    *request.headers_mut() = headers.clone();
    if !h2 {
        let host = HeaderValue::from_str(&authority)
            .map_err(|e| NetError::InvalidUrl(format!("{url}: {e}")))?;
        request.headers_mut().insert(header::HOST, host);
    }
    Ok(request)
}

fn span_since(start: Instant, (a, b): (Instant, Instant)) -> Span {
    Span {
        start: a.saturating_duration_since(start),
        end: b.saturating_duration_since(start),
    }
}

/// The request origin as the `Origin` header and the CORS check see it
/// (Fetch §3.2.5). A request without an origin is never CORS-tainted.
fn serialized_request_origin(st: &FetchState) -> String {
    st.origin.as_ref().map_or_else(
        || "null".to_string(),
        |origin| cors::serialize_request_origin(origin, has_redirect_tainted_origin(st)),
    )
}

/// Fetch §4.8 "CORS-preflight fetch", with the preflight cache of §4.9:
/// when the request needs a preflight that the cache does not cover, sends
/// `OPTIONS` to the request URL and checks the response. The preflight has
/// no credentials, no body, bypasses the HTTP cache, is not intercepted a
/// second time and never follows a redirect (a redirect status fails the
/// check).
async fn cors_preflight(inner: &Inner, st: &FetchState, url: &Url) -> Result<(), NetError> {
    let unsafe_names = cors::cors_unsafe_request_header_names(&st.headers);
    let origin = serialized_request_origin(st);
    let include_credentials = st.credentials == CredentialsMode::Include;
    let request = CorsRequest {
        origin: &origin,
        include_credentials,
        method: &st.method,
        use_preflight_flag: st.use_cors_preflight,
        unsafe_names: &unsafe_names,
    };
    if !request.needs_preflight() {
        return Ok(());
    }
    let partition = st
        .effective_top_level_site(url)
        .map(|site| site.to_string())
        .unwrap_or_default();
    let url_text = url_key(url);
    let scope = PreflightScope {
        partition: &partition,
        origin: &origin,
        url: &url_text,
    };
    if inner
        .preflight
        .is_covered(&scope, &request, inner.cache.now())
    {
        return Ok(());
    }

    // Steps 1-6: the preflight request. Only headers this layer owns; none
    // of the author's, and no `Cookie`.
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    insert_str(
        &mut headers,
        header::ACCESS_CONTROL_REQUEST_METHOD,
        st.method.as_str(),
    );
    if let Some(value) = cors::request_headers_value(&unsafe_names) {
        headers.insert(header::ACCESS_CONTROL_REQUEST_HEADERS, value);
    }
    insert_str(&mut headers, header::ORIGIN, &origin);
    if let Some(referrer) = determine_referrer(&st.referrer, st.referrer_policy, url) {
        insert_str(&mut headers, header::REFERER, referrer.as_str());
    }
    if !inner.config.accept_language.is_empty() {
        insert_str(
            &mut headers,
            header::ACCEPT_LANGUAGE,
            &inner.config.accept_language,
        );
    }
    insert_str(&mut headers, header::USER_AGENT, &inner.config.user_agent);
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, deflate, br"),
    );
    if is_potentially_trustworthy(url) {
        headers.insert(
            HeaderName::from_static("sec-fetch-dest"),
            HeaderValue::from_static(st.destination.as_str()),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-mode"),
            HeaderValue::from_static(RequestMode::Cors.as_str()),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static(sec_fetch_site(st)),
        );
    }

    let key = PoolKey::from_url(url)?.with_partition(partition.clone());
    let body = Bytes::new();
    let build = |h2: bool| build_request(url, &Method::OPTIONS, &headers, &body, h2);
    let mut on_connected = |_: &ConnInfo, _: bool| {};
    let sent = inner
        .pool
        .send(
            &key,
            &build,
            &mut on_connected,
            inner.config.request_timeout,
        )
        .await
        .map_err(|error| https_only_error(st, error))?;
    let (parts, mut incoming) = sent.response.into_parts();
    if parts.status == StatusCode::SWITCHING_PROTOCOLS {
        return Err(NetError::Protocol(
            "unexpected 101 Switching Protocols response".into(),
        ));
    }
    // Unlike the main exchange, the preflight's body is never read: it is
    // drained (bounded) so the connection can be reused, or dropped.
    if drain(&mut incoming).await && connection_reusable(&parts.headers) {
        sent.lease.release();
    }

    // Steps 7-24.
    let grant = cors::check_preflight_response(parts.status, &parts.headers, &request)?;
    inner
        .preflight
        .store(&scope, include_credentials, &grant, inner.cache.now());
    Ok(())
}

/// Fetch §4.6 "HTTP-network-or-cache fetch" and §4.7 "HTTP-network fetch"
/// for the current URL.
async fn http_network_or_cache_fetch(
    inner: &Inner,
    st: &mut FetchState,
    rec: &mut Record,
) -> Result<Hop, NetError> {
    let url = st.current_url();
    let top_level_site = st.effective_top_level_site(&url);

    // §4.6 step 8.13: conditional author requests bypass the cache.
    let mut cache_mode = st.cache_mode;
    if cache_mode == CacheMode::Default && has_conditional_headers(&st.headers) {
        cache_mode = CacheMode::NoStore;
    }
    let mut headers = build_headers(inner, st, &url, cache_mode);

    // Cookies (Fetch §3.1.1) unless omitted or third-party-blocked.
    let include_credentials = match st.credentials {
        CredentialsMode::Include => true,
        // A hop is credentialed only while the request is untainted
        // (Fetch §4.6 step 8.9: a redirect back to the origin does not
        // undo cross-origin tainting).
        CredentialsMode::SameOrigin => {
            st.tainting == Tainting::Basic && st.origin.as_ref().is_none_or(|o| *o == url.origin())
        }
        CredentialsMode::Omit => false,
    };
    let cookie_ctx = cookie_context(st, &url, top_level_site.as_ref());
    let cookies_allowed = include_credentials
        && !inner
            .cookies
            .is_blocked_third_party(&url, top_level_site.as_ref());
    if cookies_allowed && let Some(cookies) = inner.cookies.cookie_header(&cookie_ctx) {
        let mut merged = Vec::new();
        if let Some(existing) = headers.get(header::COOKIE)
            && !existing.is_empty()
        {
            merged.extend_from_slice(existing.as_bytes());
            merged.extend_from_slice(b"; ");
        }
        merged.extend_from_slice(cookies.as_bytes());
        // Cookie values may be UTF-8 (RFC 6265bis §5.6 treats them as
        // octets); `from_str` would reject the whole header, so that one
        // non-ASCII cookie (which any subdomain can set) would silently drop
        // every cookie of the site.
        if let Ok(value) = HeaderValue::from_bytes(&merged) {
            headers.insert(header::COOKIE, value);
        }
    }

    // The HTTP cache (§4.6 steps 8.22-8.25).
    let cache_key = CacheKey {
        partition: top_level_site
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        url: url_key(&url),
        credentialed: include_credentials,
    };
    let cacheable_method = st.method == Method::GET;
    let may_store =
        inner.cache.is_enabled() && cacheable_method && cache_mode != CacheMode::NoStore;
    let may_lookup = may_store && cache_mode != CacheMode::Reload;
    let mut revalidating = false;
    if may_lookup {
        match inner.cache.lookup(&cache_key, &headers) {
            Lookup::Fresh(stored) if cache_mode != CacheMode::NoCache => {
                st.sent_headers = headers;
                st.timing.first_byte = Some(st.elapsed());
                return Ok(Hop::from_cache(stored, false, None));
            }
            Lookup::Fresh(stored) | Lookup::Stale(stored) => {
                if matches!(cache_mode, CacheMode::ForceCache | CacheMode::OnlyIfCached) {
                    st.sent_headers = headers;
                    st.timing.first_byte = Some(st.elapsed());
                    return Ok(Hop::from_cache(stored, false, None));
                }
                if let Some(etag) = stored.headers.get(header::ETAG) {
                    headers.insert(header::IF_NONE_MATCH, etag.clone());
                }
                if let Some(last_modified) = stored.headers.get(header::LAST_MODIFIED) {
                    headers.insert(header::IF_MODIFIED_SINCE, last_modified.clone());
                }
                revalidating = true;
            }
            Lookup::Miss => {}
        }
    }
    if cache_mode == CacheMode::OnlyIfCached {
        return Err(NetError::NotCached);
    }

    // HTTP-network fetch, on a connection of the request's partition.
    let key = PoolKey::from_url(&url)?.with_partition(cache_key.partition.clone());
    let request_time = inner.cache.now();
    let method = st.method.clone();
    let body = st.body.clone().unwrap_or_default();
    let build = |h2: bool| build_request(&url, &method, &headers, &body, h2);
    let start = st.start;
    let timing = &mut st.timing;
    let mut on_connected = |info: &ConnInfo, reused: bool| {
        timing.reused_connection = reused;
        timing.connection_id = Some(info.id);
        if reused {
            timing.dns = None;
            timing.connect = None;
            timing.tls = None;
        } else {
            timing.dns = info.timing.dns.map(|p| span_since(start, p));
            timing.connect = Some(span_since(start, info.timing.connect));
            timing.tls = info.timing.tls.map(|p| span_since(start, p));
        }
    };
    // Waiting for a per-host slot is not bounded here (browsers queue
    // without a deadline; `Request::timeout` and cancellation bound it);
    // connection setup has the connect timeout and the exchange itself the
    // request timeout.
    let sent = match inner
        .pool
        .send(
            &key,
            &build,
            &mut on_connected,
            inner.config.request_timeout,
        )
        .await
    {
        Ok(sent) => sent,
        Err(error) => return Err(https_only_error(st, error)),
    };
    st.timing.request_sent = Some(sent.sent_at.saturating_duration_since(st.start));
    st.timing.first_byte = Some(st.elapsed());
    let response_time = inner.cache.now();
    let (parts, incoming) = sent.response.into_parts();
    let status = parts.status;
    let version = HttpVersion::from_http(parts.version);
    let status_text = match parts.extensions.get::<hyper::ext::ReasonPhrase>() {
        Some(reason) => String::from_utf8_lossy(reason.as_bytes()).into_owned(),
        None if version == HttpVersion::H2 => String::new(),
        None => status.canonical_reason().unwrap_or("").to_string(),
    };
    let response_headers = parts.headers;
    st.sent_headers = headers.clone();
    rec.remote_addr = Some(sent.info.remote_addr);
    // hyper hands back a 101 as the response and switches the connection
    // to the upgraded protocol. No request here asked for an upgrade, so it
    // is a network error (dropping the lease closes the connection).
    if status == StatusCode::SWITCHING_PROTOCOLS {
        return Err(NetError::Protocol(
            "unexpected 101 Switching Protocols response".into(),
        ));
    }

    // Fetch §3.1.2: store cookies from every non-1xx response.
    if cookies_allowed && !status.is_informational() {
        let values = response_headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(HeaderValue::as_bytes);
        inner.cookies.store_from_response(&cookie_ctx, values);
    }

    // RFC 9111 §4.4: unsafe methods invalidate stored responses.
    if !is_safe_method(&st.method) && (status.is_success() || status.is_redirection()) {
        inner.cache.invalidate(&cache_key);
        for name in [header::LOCATION, header::CONTENT_LOCATION] {
            if let Some(target) = response_headers
                .get(&name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| url.join(v).ok())
                && target.origin() == url.origin()
            {
                inner.cache.invalidate(&CacheKey {
                    partition: cache_key.partition.clone(),
                    url: url_key(&target),
                    credentialed: cache_key.credentialed,
                });
            }
        }
    }

    // §4.6 step 10.4: a 304 freshens the stored response.
    if revalidating && status == StatusCode::NOT_MODIFIED {
        let freshened = inner.cache.freshen(
            &cache_key,
            &headers,
            &response_headers,
            request_time,
            response_time,
        );
        let mut incoming = incoming;
        if drain(&mut incoming).await && connection_reusable(&response_headers) {
            sent.lease.release();
        }
        if let Some(stored) = freshened {
            let mut hop = Hop::from_cache(stored, true, Some(sent.info.remote_addr));
            if hop.security.is_none() {
                hop.security = sent.info.security.clone();
            }
            return Ok(hop);
        }
        // The entry was evicted meanwhile: deliver the 304 itself.
        return Ok(Hop {
            status,
            status_text,
            version,
            headers: response_headers,
            body: HopBody::Stored(Bytes::new()),
            from_cache: false,
            revalidated: false,
            security: sent.info.security.clone(),
            remote_addr: Some(sent.info.remote_addr),
            store: None,
        });
    }

    let store =
        (may_store && is_storable(status, &headers, &response_headers)).then(|| StoreTicket {
            key: cache_key,
            request_headers: headers,
            request_time,
            response_time,
        });
    Ok(Hop {
        status,
        status_text,
        version,
        headers: response_headers,
        body: HopBody::Network {
            incoming,
            lease: sent.lease,
        },
        from_cache: false,
        revalidated: false,
        security: sent.info.security.clone(),
        remote_addr: Some(sent.info.remote_addr),
        store,
    })
}

fn response_head(
    st: &FetchState,
    hop_status: StatusCode,
    status_text: String,
    headers: HeaderMap,
) -> ResponseHead {
    ResponseHead {
        request_id: st.id,
        url: st.current_url(),
        url_list: st.url_list.clone(),
        status: hop_status,
        status_text,
        headers,
        version: HttpVersion::None,
        timing: st.timing.clone(),
        security: None,
        remote_addr: None,
        from_cache: false,
        revalidated: false,
        redirected: st.url_list.len() > 1,
        response_type: ResponseType::Basic,
        cors_exposed_headers: Vec::new(),
    }
}

/// The most body bytes in one `Data` event: a larger chunk is cut, so that a
/// sink with little room is not handed (and does not queue) more than a
/// piece at once.
const BODY_PIECE: usize = 64 * 1024;

/// How much encoded input is fed to a content decoder at a time. The decoder
/// hands its output to a callback that cannot wait, so the output of one
/// slice is held until the sink has room: the less input, the less held.
const DECODE_SLICE: usize = 1024;

/// The most decoded bytes held at once for a sink that has no room, from one
/// slice of input (a slice of an honest body decodes to a few KiB; the
/// formats' own best ratios are about a thousand to one).
const MAX_HELD_DECODED: usize = 16 << 20;

/// Delivers decoded body chunks, enforcing the size limit and teeing into
/// the cache buffer.
///
/// A sink that has no room ([`FetchEventSink::poll_room`]) does not make the
/// fetch wait on a thread: [`write`](Self::write) only queues, and the
/// fetch's task awaits room in [`flush`](Self::flush), which the caller runs
/// after each `write` (the decoders call `write` from a callback that cannot
/// await, which is why the two are apart).
struct BodyWriter<'a> {
    sink: &'a mut dyn FetchEventSink,
    decoded: u64,
    max: u64,
    tee: Option<BytesMut>,
    tee_limit: usize,
    /// What has not been delivered yet, in order.
    pending: std::collections::VecDeque<Bytes>,
    /// Bytes in `pending` that were copied out of a decoder.
    held: usize,
}

impl<'a> BodyWriter<'a> {
    fn new(
        sink: &'a mut dyn FetchEventSink,
        max: u64,
        tee: Option<BytesMut>,
        tee_limit: usize,
    ) -> Self {
        Self {
            sink,
            decoded: 0,
            max,
            tee,
            tee_limit,
            pending: std::collections::VecDeque::new(),
            held: 0,
        }
    }

    /// Queue what a decoder produced (a copy: it is held until the next
    /// `flush`, so what one slice of input may produce is limited).
    fn write_decoded(&mut self, chunk: &[u8]) -> Result<(), NetError> {
        self.held += chunk.len();
        if self.held > MAX_HELD_DECODED {
            return Err(NetError::Decoding(
                "a few bytes of the body decode to far too much".into(),
            ));
        }
        self.write(Bytes::copy_from_slice(chunk))
    }

    fn write(&mut self, mut chunk: Bytes) -> Result<(), NetError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let length = chunk.len() as u64;
        if self.decoded.saturating_add(length) > self.max {
            return Err(NetError::BodyTooLarge { limit: self.max });
        }
        self.decoded += length;
        if let Some(tee) = &mut self.tee {
            if tee.len() + chunk.len() > self.tee_limit {
                self.tee = None;
            } else {
                tee.extend_from_slice(&chunk);
            }
        }
        while !chunk.is_empty() {
            self.pending
                .push_back(chunk.split_to(BODY_PIECE.min(chunk.len())));
        }
        Ok(())
    }

    /// Deliver what is queued, waiting (as a task) for room before each
    /// piece.
    async fn flush(&mut self) -> Result<(), NetError> {
        while let Some(piece) = self.pending.front() {
            let length = piece.len();
            std::future::poll_fn(|cx| self.sink.poll_room(cx)).await;
            let Some(piece) = self.pending.pop_front() else {
                break;
            };
            if !self.sink.deliver(FetchEvent::Data(piece)) {
                return Err(NetError::Cancelled);
            }
            self.held = self.held.saturating_sub(length);
        }
        self.held = 0;
        Ok(())
    }
}

/// Delivers the final HTTP response: head, streamed decoded body, then
/// caching and connection release.
async fn deliver_http(
    inner: &Inner,
    st: &mut FetchState,
    rec: &mut Record,
    sink: &mut dyn FetchEventSink,
    hop: Hop,
) -> Result<(), NetError> {
    let Hop {
        status,
        status_text,
        version,
        headers,
        body,
        from_cache,
        revalidated,
        security,
        remote_addr,
        store,
    } = hop;
    let mut head = response_head(st, status, status_text.clone(), headers.clone());
    head.version = version;
    head.security = security.clone();
    head.remote_addr = remote_addr;
    head.from_cache = from_cache;
    head.revalidated = revalidated;
    // Fetch §2.2.6 filtered responses. The opaque-redirect response (§4.4
    // step 8, "manual") replaces the tainted one; navigations get the
    // redirect itself.
    let redirect = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
        && headers.contains_key(header::LOCATION);
    head.response_type =
        if redirect && st.redirect_mode == RedirectMode::Manual && st.mode != RequestMode::Navigate
        {
            ResponseType::OpaqueRedirect
        } else {
            match st.tainting {
                Tainting::Basic => ResponseType::Basic,
                Tainting::Cors => ResponseType::Cors,
                Tainting::Opaque => ResponseType::Opaque,
            }
        };
    if head.response_type == ResponseType::Cors {
        head.cors_exposed_headers =
            cors::exposed_header_names(&headers, st.credentials == CredentialsMode::Include);
    }
    rec.status = Some(status);
    rec.version = Some(version);
    rec.response_headers = Some(headers.clone());
    rec.from_cache = from_cache;
    rec.security = security.clone();
    rec.remote_addr = remote_addr;
    if !sink.deliver(FetchEvent::Head(Box::new(head))) {
        return Err(NetError::Cancelled);
    }
    let no_body = st.method == Method::HEAD
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED;
    let max = inner.config.max_body_size;
    match body {
        HopBody::Stored(bytes) => {
            let mut writer = BodyWriter::new(sink, max, None, 0);
            if !no_body {
                writer.write(bytes)?;
                writer.flush().await?;
            }
            rec.decoded = writer.decoded;
            Ok(())
        }
        HopBody::Network {
            mut incoming,
            lease,
        } => {
            let mut decoder = if no_body {
                None
            } else {
                ContentDecoder::from_headers(&headers)?
            };
            if !no_body
                && decoder.is_none()
                && combined_header(&headers, "content-length")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .is_some_and(|length| length > max)
            {
                return Err(NetError::BodyTooLarge { limit: max });
            }
            let mut writer = BodyWriter::new(
                sink,
                max,
                store.as_ref().map(|_| BytesMut::new()),
                inner.cache.max_entry_bytes(),
            );
            let idle_timeout = inner.config.body_idle_timeout;
            loop {
                let frame = match tokio::time::timeout(idle_timeout, incoming.frame()).await {
                    Err(_) => {
                        return Err(NetError::Timeout {
                            phase: TimeoutPhase::BodyIdle,
                        });
                    }
                    Ok(None) => break,
                    Ok(Some(Err(error))) => return Err(map_hyper_error(&error)),
                    Ok(Some(Ok(frame))) => frame,
                };
                let Ok(data) = frame.into_data() else {
                    // Trailers are ignored.
                    continue;
                };
                rec.encoded += data.len() as u64;
                match &mut decoder {
                    None => {
                        writer.write(data)?;
                        writer.flush().await?;
                    }
                    Some(decoder) => {
                        // In slices, with the sink's room awaited between
                        // them: what a decoder makes of one slice is held
                        // until then.
                        for slice in data.chunks(DECODE_SLICE) {
                            decoder.feed(slice, &mut |chunk: &[u8]| writer.write_decoded(chunk))?;
                            writer.flush().await?;
                        }
                    }
                }
                rec.decoded = writer.decoded;
            }
            if let Some(decoder) = &mut decoder {
                decoder.finish(&mut |chunk: &[u8]| writer.write_decoded(chunk))?;
                writer.flush().await?;
            }
            rec.decoded = writer.decoded;
            if connection_reusable(&headers) {
                lease.release();
            }
            let complete = decoder.as_ref().is_none_or(ContentDecoder::is_complete);
            if !complete {
                tracing::debug!(
                    "not caching a truncated encoded body for {}",
                    st.current_url()
                );
            }
            if let (Some(ticket), Some(body), true) = (store, writer.tee.take(), complete) {
                inner.cache.store(
                    ticket.key,
                    &ticket.request_headers,
                    StoredResponse {
                        status,
                        status_text,
                        version,
                        headers,
                        body: body.freeze(),
                        security,
                        request_time: ticket.request_time,
                        response_time: ticket.response_time,
                    },
                );
            }
            Ok(())
        }
    }
}

/// Delivers a response produced without the network.
async fn deliver_local(
    inner: &Inner,
    st: &mut FetchState,
    rec: &mut Record,
    sink: &mut dyn FetchEventSink,
    local: LocalResponse,
) -> Result<(), NetError> {
    st.timing.first_byte = Some(st.elapsed());
    let status_text = local.status.canonical_reason().unwrap_or("").to_string();
    let head = response_head(st, local.status, status_text, local.headers.clone());
    rec.status = Some(local.status);
    rec.version = Some(HttpVersion::None);
    rec.response_headers = Some(local.headers);
    if !sink.deliver(FetchEvent::Head(Box::new(head))) {
        return Err(NetError::Cancelled);
    }
    let mut writer = BodyWriter::new(sink, inner.config.max_body_size, None, 0);
    let head_only = st.method == Method::HEAD;
    match local.body {
        LocalBody::Bytes(bytes) => {
            if !head_only {
                writer.write(bytes)?;
                writer.flush().await?;
            }
        }
        LocalBody::File(mut file) => {
            if !head_only {
                loop {
                    let mut buf = BytesMut::with_capacity(FILE_CHUNK);
                    let read = file.read_buf(&mut buf).await?;
                    if read == 0 {
                        break;
                    }
                    writer.write(buf.freeze())?;
                    writer.flush().await?;
                }
            }
        }
    }
    rec.decoded = writer.decoded;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(url: &str, origin: Option<&str>) -> FetchState {
        let mut request = Request::parse(url).unwrap();
        request.origin = origin.map(|o| Url::parse(o).unwrap().origin());
        FetchState::new(RequestId(1), request, &NetConfig::default())
    }

    #[test]
    fn https_only_upgrades() {
        let config = NetConfig {
            https_only: true,
            https_only_exempt_hosts: vec!["intranet.example".into()],
            ..NetConfig::default()
        };
        let mut st = state("http://example.com/a?b", None);
        apply_https_only(&config, &mut st);
        assert_eq!(st.current_url().as_str(), "https://example.com/a?b");
        assert_eq!(
            st.upgraded_from.as_ref().map(Url::as_str),
            Some("http://example.com/a?b")
        );
        let mut st = state("http://example.com:8080/", None);
        apply_https_only(&config, &mut st);
        assert_eq!(st.current_url().as_str(), "https://example.com:8080/");
        for exempt in [
            "http://localhost:3000/",
            "http://127.0.0.1/",
            "http://intranet.example/",
        ] {
            let mut st = state(exempt, None);
            apply_https_only(&config, &mut st);
            assert_eq!(st.current_url().as_str(), exempt);
            assert!(st.upgraded_from.is_none());
        }
        let error = https_only_error(
            &{
                let mut st = state("http://example.com/", None);
                apply_https_only(&config, &mut st);
                st
            },
            NetError::Connect {
                host: "example.com".into(),
                message: "refused".into(),
            },
        );
        assert!(matches!(error, NetError::HttpsOnly { .. }));
    }

    #[test]
    fn redirect_tainted_origins() {
        // a -> a: not tainted.
        let mut st = state("https://a.example/1", Some("https://a.example/"));
        st.url_list.push(Url::parse("https://a.example/2").unwrap());
        assert!(!has_redirect_tainted_origin(&st));
        // a -> b: b is cross-origin with a, but the origin is a: not tainted.
        st.url_list.push(Url::parse("https://b.example/").unwrap());
        assert!(!has_redirect_tainted_origin(&st));
        // a -> b -> c: the hop from b (not the origin) taints it.
        st.url_list.push(Url::parse("https://c.example/").unwrap());
        assert!(has_redirect_tainted_origin(&st));
        // Browser-initiated requests have no origin to taint.
        let mut st = state("https://b.example/", None);
        st.url_list.push(Url::parse("https://c.example/").unwrap());
        assert!(!has_redirect_tainted_origin(&st));
    }

    #[test]
    fn fetch_metadata_site() {
        let st = state("https://a.example.com/", None);
        assert_eq!(sec_fetch_site(&st), "none");
        let st = state("https://a.example.com/", Some("https://a.example.com/page"));
        assert_eq!(sec_fetch_site(&st), "same-origin");
        let st = state("https://b.example.com/", Some("https://a.example.com/page"));
        assert_eq!(sec_fetch_site(&st), "same-site");
        let mut st = state("https://a.example.com/", Some("https://a.example.com/page"));
        st.url_list.push(Url::parse("https://other.org/").unwrap());
        assert_eq!(sec_fetch_site(&st), "cross-site");
    }

    #[test]
    fn same_site_contexts() {
        let url = Url::parse("https://shop.example/").unwrap();
        // Cross-site subresource.
        let mut st = state("https://shop.example/", Some("https://news.example/"));
        st.destination = Destination::Image;
        let top = Site::parse("https://news.example").unwrap();
        let ctx = cookie_context(&st, &url, Some(&top));
        assert!(!ctx.same_site && !ctx.top_level_navigation);
        // Same-site subresource.
        let top = Site::parse("https://www.shop.example").unwrap();
        let mut st = state("https://shop.example/", Some("https://www.shop.example/"));
        st.destination = Destination::Script;
        assert!(cookie_context(&st, &url, Some(&top)).same_site);
        // Cross-site top-level navigation.
        let mut st = state("https://shop.example/", Some("https://news.example/"));
        st.destination = Destination::Document;
        let ctx = cookie_context(&st, &url, None);
        assert!(!ctx.same_site && ctx.top_level_navigation && ctx.safe_method);
        // Browser-initiated navigation.
        let mut st = state("https://shop.example/", None);
        st.destination = Destination::Document;
        assert!(cookie_context(&st, &url, None).same_site);
        // Redirect taint.
        let mut st = state("https://a.example/", Some("https://a.example/"));
        st.url_list
            .push(Url::parse("https://evil.example/").unwrap());
        st.url_list.push(Url::parse("https://a.example/x").unwrap());
        assert!(redirect_taint_is_cross_site(&st));
    }

    #[test]
    fn request_targets() {
        let url = Url::parse("https://example.com:8443/a%20b/c?q=1|2#frag").unwrap();
        let body = Bytes::new();
        let h1 = build_request(&url, &Method::GET, &HeaderMap::new(), &body, false).unwrap();
        assert_eq!(h1.uri().path(), "/a%20b/c");
        assert_eq!(h1.headers().get(header::HOST).unwrap(), "example.com:8443");
        let h2 = build_request(&url, &Method::GET, &HeaderMap::new(), &body, true).unwrap();
        assert_eq!(
            h2.uri().authority().map(|a| a.as_str()),
            Some("example.com:8443")
        );
        assert!(h2.headers().get(header::HOST).is_none());
        let url = Url::parse("http://[::1]/{x}^").unwrap();
        let req = build_request(&url, &Method::GET, &HeaderMap::new(), &body, false).unwrap();
        assert_eq!(req.headers().get(header::HOST).unwrap(), "[::1]");
    }
}
