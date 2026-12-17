//! The Fetch Standard's cross-origin protocol: response tainting (§4.1
//! "main fetch", §4.2 "override"), the CORS check (§4.10), the
//! CORS-safelisted request-header rules (§2.2.2), the CORS-preflight
//! response check (§4.8) and the CORS-preflight cache (§4.9).
//!
//! Everything here is a pure function of requests and response headers (the
//! cache aside), so every rule has a unit test. `fetch.rs` drives the
//! network exchanges.
//!
//! Header lists come from servers and pages and are untrusted: every
//! function is linear in the size of its input, and the preflight cache is
//! bounded in entries and in items per entry.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use url::{Origin, Url};

use crate::error::NetError;
use crate::mime::MimeType;
use crate::request::{RedirectMode, RequestMode};
use crate::util::{combined_header, get_decode_split};

/// The default `Access-Control-Max-Age` (Fetch §4.8 step 14: five seconds).
const DEFAULT_MAX_AGE: u64 = 5;
/// The longest a preflight result is cached: the cap Chromium applies (two
/// hours); Fetch §4.8 step 15 lets user agents cap the value.
const MAX_MAX_AGE: u64 = 2 * 60 * 60;
/// Most preflight cache keys (origin, URL, credentials) kept at once.
const MAX_CACHE_ENTRIES: usize = 512;
/// Most methods and most header names remembered per cache key. A server
/// that lists more simply gets preflighted again for the rest.
const MAX_ITEMS_PER_KIND: usize = 128;
/// Header names longer than this are never cached (no real header is).
const MAX_CACHED_NAME_LEN: usize = 256;
/// The longest server-controlled string echoed into an error message.
const MAX_ECHOED_LEN: usize = 128;
/// Fetch §2.2.2 "CORS-safelisted request-header": the longest safelisted
/// value, in bytes.
const SAFELISTED_VALUE_LIMIT: usize = 128;
/// Fetch §2.2.2 "CORS-unsafe request-header names": the most value bytes
/// the safelisted headers may carry together.
const SAFELISTED_TOTAL_LIMIT: usize = 1024;

/// Fetch §2.2.5 "response tainting".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Tainting {
    /// Same-origin, or initiated by the browser itself.
    #[default]
    Basic,
    /// Cross-origin in `cors` mode: every response needs the CORS check.
    Cors,
    /// Cross-origin in `no-cors` mode.
    Opaque,
}

/// Fetch §4.1 "main fetch" step "Set request's response tainting" for the
/// hop to `url` (also re-run after a redirect, §4.4 step 15). `current` is
/// the tainting so far: a request that was tainted by an earlier hop stays
/// tainted when a redirect brings it back to its own origin.
///
/// A browser-initiated request (`origin` is `None`), a navigation and a
/// non-HTTP(S) URL are always basic: `data:` per the Standard, the local
/// schemes because [`crate::Request::local_access`] already governs them.
pub(crate) fn response_tainting(
    mode: RequestMode,
    origin: Option<&Origin>,
    url: &Url,
    current: Tainting,
    redirect: RedirectMode,
) -> Result<Tainting, NetError> {
    let Some(origin) = origin else {
        return Ok(Tainting::Basic);
    };
    if mode == RequestMode::Navigate || !matches!(url.scheme(), "http" | "https") {
        return Ok(Tainting::Basic);
    }
    if current == Tainting::Basic && url.origin() == *origin {
        return Ok(Tainting::Basic);
    }
    match mode {
        RequestMode::SameOrigin => Err(NetError::Cors {
            reason: format!(
                "the request mode is \"same-origin\" but {} is cross-origin",
                echo(url.as_str())
            ),
        }),
        RequestMode::NoCors => {
            if redirect == RedirectMode::Follow {
                Ok(Tainting::Opaque)
            } else {
                Err(NetError::Cors {
                    reason: "a cross-origin \"no-cors\" request must use redirect mode \"follow\""
                        .into(),
                })
            }
        }
        RequestMode::Cors => Ok(Tainting::Cors),
        // Handled above.
        RequestMode::Navigate => Ok(Tainting::Basic),
    }
}

/// Fetch §3.2.5 "byte-serializing a request origin": the origin as sent in
/// `Origin` and compared by the CORS check; `"null"` for an opaque origin
/// and for a redirect-tainted one (§2.2.5 "redirect-tainted origin").
pub(crate) fn serialize_request_origin(origin: &Origin, redirect_tainted: bool) -> String {
    if redirect_tainted {
        "null".to_string()
    } else {
        origin.ascii_serialization()
    }
}

/// Truncates a server-controlled string for an error message.
fn echo(value: &str) -> String {
    let mut end = value.len().min(MAX_ECHOED_LEN);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = value[..end].to_string();
    if end < value.len() {
        out.push('…');
    }
    out
}

fn cors_error(reason: impl Into<String>) -> NetError {
    NetError::Cors {
        reason: reason.into(),
    }
}

// ---------------------------------------------------------------------------
// §2.2.2 CORS-safelisted methods and request headers
// ---------------------------------------------------------------------------

/// Fetch §2.2.1 "CORS-safelisted method": `GET`, `HEAD` or `POST` (the
/// comparison is case-sensitive).
pub fn is_cors_safelisted_method(method: &Method) -> bool {
    matches!(method.as_str(), "GET" | "HEAD" | "POST")
}

/// Fetch §2.2.2 "CORS-unsafe request-header byte": a control byte other
/// than tab, DEL, or one of `" ( ) : < > ? @ [ \ ] { }`.
fn is_cors_unsafe_byte(byte: u8) -> bool {
    (byte < 0x20 && byte != 0x09)
        || matches!(
            byte,
            b'"' | b'('
                | b')'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'{'
                | b'}'
                | 0x7F
        )
}

/// Compares two strings of ASCII digits as numbers of any length.
fn cmp_digits(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let a = a
        .iter()
        .position(|&d| d != b'0')
        .map_or(&[][..], |i| &a[i..]);
    let b = b
        .iter()
        .position(|&d| d != b'0')
        .map_or(&[][..], |i| &b[i..]);
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Fetch §2.2.2 "CORS-safelisted request-header" for `Range`: a single
/// `bytes=start-` or `bytes=start-end` range with an explicit start and no
/// end before it.
fn is_simple_range(value: &[u8]) -> bool {
    let Some(rest) = value.strip_prefix(b"bytes=") else {
        return false;
    };
    let start_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if start_len == 0 || rest.get(start_len) != Some(&b'-') {
        return false;
    }
    let start = &rest[..start_len];
    let end = &rest[start_len + 1..];
    if !end.iter().all(u8::is_ascii_digit) {
        return false;
    }
    end.is_empty() || cmp_digits(end, start).is_ge()
}

/// Fetch §2.2.2 "CORS-safelisted request-header": whether the header
/// `name` (lowercase) with the (combined) `value` may be sent without a
/// preflight.
pub(crate) fn is_cors_safelisted_request_header(name: &str, value: &[u8]) -> bool {
    if value.len() > SAFELISTED_VALUE_LIMIT {
        return false;
    }
    match name {
        "accept" => !value.iter().copied().any(is_cors_unsafe_byte),
        "accept-language" | "content-language" => value.iter().all(|&b| {
            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
        }),
        "content-type" => {
            if value.iter().copied().any(is_cors_unsafe_byte) {
                return false;
            }
            MimeType::parse_bytes(value).is_some_and(|mime| {
                matches!(
                    mime.essence().as_str(),
                    "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
                )
            })
        }
        "range" => is_simple_range(value),
        _ => false,
    }
}

/// Fetch §2.2.2 "no-CORS-safelisted request-header": the headers a
/// `no-cors` request may carry from the page, which are `accept`,
/// `accept-language`, `content-language` and `content-type`, with values
/// that are CORS-safelisted. `name` is lowercase.
pub fn is_no_cors_safelisted_request_header(name: &str, value: &[u8]) -> bool {
    matches!(
        name,
        "accept" | "accept-language" | "content-language" | "content-type"
    ) && is_cors_safelisted_request_header(name, value)
}

/// The combined value of a header, as bytes (Fetch "get": the values joined
/// with `, `).
fn combined_bytes(headers: &HeaderMap, name: &HeaderName) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, value) in headers.get_all(name).iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(b", ");
        }
        out.extend_from_slice(value.as_bytes());
    }
    out
}

/// Fetch §2.2.2 "CORS-unsafe request-header names": the lowercase names of
/// the author headers that are not CORS-safelisted, sorted and without
/// duplicates. When the safelisted headers together carry more than 1024
/// value bytes they all count as unsafe.
pub(crate) fn cors_unsafe_request_header_names(headers: &HeaderMap) -> Vec<String> {
    let list: Vec<(&str, Vec<u8>)> = headers
        .keys()
        .map(|name| (name.as_str(), combined_bytes(headers, name)))
        .collect();
    unsafe_names_of(&list)
}

/// [`cors_unsafe_request_header_names`] over a list of (lowercase name,
/// combined value) pairs.
fn unsafe_names_of(list: &[(&str, Vec<u8>)]) -> Vec<String> {
    let mut unsafe_names = Vec::new();
    let mut safelisted = Vec::new();
    let mut safelisted_size = 0usize;
    for (name, value) in list {
        if is_cors_safelisted_request_header(name, value) {
            safelisted_size += value.len();
            safelisted.push(*name);
        } else {
            unsafe_names.push((*name).to_string());
        }
    }
    if safelisted_size > SAFELISTED_TOTAL_LIMIT {
        unsafe_names.extend(safelisted.into_iter().map(str::to_string));
    }
    unsafe_names.sort_unstable();
    unsafe_names.dedup();
    unsafe_names
}

/// Fetch §2.2.2 "CORS non-wildcard request-header name": `Authorization`
/// is never covered by `Access-Control-Allow-Headers: *`.
fn is_non_wildcard_header(name: &str) -> bool {
    name == "authorization"
}

/// What the cross-origin protocol needs to know about a request.
pub(crate) struct CorsRequest<'a> {
    /// The serialized request origin ([`serialize_request_origin`]).
    pub origin: &'a str,
    /// Whether the request's credentials mode is `include`.
    pub include_credentials: bool,
    /// The request method.
    pub method: &'a Method,
    /// Fetch §2.2.5 "use-CORS-preflight flag".
    pub use_preflight_flag: bool,
    /// [`cors_unsafe_request_header_names`] of the request.
    pub unsafe_names: &'a [String],
}

impl CorsRequest<'_> {
    /// Fetch §4.1 "main fetch": whether a preflight can be needed at all.
    pub fn needs_preflight(&self) -> bool {
        self.use_preflight_flag
            || !is_cors_safelisted_method(self.method)
            || !self.unsafe_names.is_empty()
    }
}

// ---------------------------------------------------------------------------
// §4.10 CORS check
// ---------------------------------------------------------------------------

/// Fetch §4.10 "CORS check": whether the response headers let the request
/// origin `origin` (serialized) read the response.
pub(crate) fn cors_check(
    headers: &HeaderMap,
    origin: &str,
    include_credentials: bool,
) -> Result<(), NetError> {
    let mut allow_origin = headers.get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN).iter();
    let Some(value) = allow_origin.next() else {
        return Err(cors_error(
            "no 'Access-Control-Allow-Origin' header is present on the requested resource",
        ));
    };
    // Several values never equal one origin (the check compares the
    // combined, comma-separated value).
    if allow_origin.next().is_some() {
        return Err(cors_error(
            "the 'Access-Control-Allow-Origin' header contains multiple values",
        ));
    }
    if value.as_bytes() == b"*" {
        if include_credentials {
            return Err(cors_error(
                "the 'Access-Control-Allow-Origin' header is '*', which is not allowed when \
                 the request's credentials mode is 'include'",
            ));
        }
        return Ok(());
    }
    if value.as_bytes() != origin.as_bytes() {
        return Err(cors_error(format!(
            "the 'Access-Control-Allow-Origin' header has the value '{}' that is not equal to \
             the supplied origin '{}'",
            echo(&String::from_utf8_lossy(value.as_bytes())),
            echo(origin),
        )));
    }
    if !include_credentials {
        return Ok(());
    }
    let mut allow_credentials = headers
        .get_all(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
        .iter();
    match (allow_credentials.next(), allow_credentials.next()) {
        (Some(value), None) if value.as_bytes() == b"true" => Ok(()),
        _ => Err(cors_error(
            "the 'Access-Control-Allow-Credentials' header must be 'true' when the request's \
             credentials mode is 'include'",
        )),
    }
}

/// Fetch §2.2.6 "CORS-exposed header-name list" of a response: the names
/// `Access-Control-Expose-Headers` lists; with a `*` every header name of
/// the response, unless the request's credentials mode is `include` (then
/// `*` is just a name that matches nothing).
pub(crate) fn exposed_header_names(
    headers: &HeaderMap,
    include_credentials: bool,
) -> Vec<HeaderName> {
    let Some(list) = get_decode_split(headers, "access-control-expose-headers") else {
        return Vec::new();
    };
    if !include_credentials && list.iter().any(|item| item == "*") {
        return headers.keys().cloned().collect();
    }
    let mut seen = HashSet::new();
    list.iter()
        .filter(|item| item.as_str() != "*")
        .filter_map(|item| HeaderName::from_bytes(item.as_bytes()).ok())
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// §4.8 CORS-preflight response check
// ---------------------------------------------------------------------------

/// What a successful preflight response allows, for the preflight cache.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreflightGrant {
    /// Seconds the result may be reused.
    pub max_age: u64,
    /// The allowed methods (case-sensitive; may contain `*`).
    pub methods: Vec<String>,
    /// The allowed header names (lowercase; may contain `*`).
    pub headers: Vec<String>,
}

/// Fetch §4.8 "CORS-preflight fetch" step 7: the checks on a preflight
/// response. Any failure is a network error.
pub(crate) fn check_preflight_response(
    status: StatusCode,
    headers: &HeaderMap,
    request: &CorsRequest<'_>,
) -> Result<PreflightGrant, NetError> {
    if status.is_redirection() {
        return Err(cors_error(
            "a redirect is not allowed for a preflight request",
        ));
    }
    cors_check(headers, request.origin, request.include_credentials)
        .map_err(|e| preflight_error(&e))?;
    if !status.is_success() {
        return Err(cors_error(format!(
            "the preflight response has HTTP status {} (it must be ok)",
            status.as_u16()
        )));
    }
    let allowed_headers: Vec<String> = get_decode_split(headers, "access-control-allow-headers")
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let allowed_methods = get_decode_split(headers, "access-control-allow-methods");
    // Step 11: an XHR-style preflight (use-CORS-preflight flag) without an
    // Allow-Methods header allows exactly the request's method.
    let methods = match allowed_methods {
        Some(methods) => methods,
        None if request.use_preflight_flag => vec![request.method.as_str().to_string()],
        None => Vec::new(),
    };
    let method_allowed = |wildcard_ok: bool| {
        methods.iter().any(|m| m == request.method.as_str())
            || (wildcard_ok && methods.iter().any(|m| m == "*"))
    };
    if !is_cors_safelisted_method(request.method) && !method_allowed(!request.include_credentials) {
        return Err(cors_error(format!(
            "method {} is not allowed by 'Access-Control-Allow-Methods' in the preflight \
             response",
            echo(request.method.as_str())
        )));
    }
    let header_set: HashSet<&str> = allowed_headers.iter().map(String::as_str).collect();
    let wildcard = !request.include_credentials && header_set.contains("*");
    for name in request.unsafe_names {
        if !header_set.contains(name.as_str()) && !(wildcard && !is_non_wildcard_header(name)) {
            return Err(cors_error(format!(
                "request header '{}' is not allowed by 'Access-Control-Allow-Headers' in the \
                 preflight response",
                echo(name)
            )));
        }
    }
    Ok(PreflightGrant {
        max_age: parse_max_age(headers),
        methods,
        headers: allowed_headers,
    })
}

/// Words a CORS-check failure of the preflight response.
fn preflight_error(error: &NetError) -> NetError {
    match error {
        NetError::Cors { reason } => cors_error(format!("preflight response: {reason}")),
        other => other.clone(),
    }
}

/// Fetch §4.8 steps 14-15: `Access-Control-Max-Age` as seconds (five when
/// absent or not a number), capped at [`MAX_MAX_AGE`].
fn parse_max_age(headers: &HeaderMap) -> u64 {
    let Some(value) = combined_header(headers, "access-control-max-age") else {
        return DEFAULT_MAX_AGE;
    };
    let value = value.trim_matches(|c| matches!(c, '\t' | ' '));
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return DEFAULT_MAX_AGE;
    }
    value
        .parse::<u64>()
        .map_or(MAX_MAX_AGE, |seconds| seconds.min(MAX_MAX_AGE))
}

// ---------------------------------------------------------------------------
// §4.9 CORS-preflight cache
// ---------------------------------------------------------------------------

/// Where a preflight result applies (Fetch §4.9): the network partition,
/// the serialized request origin and the request URL.
pub(crate) struct PreflightScope<'a> {
    /// The top-level site the request is made for.
    pub partition: &'a str,
    /// The serialized request origin.
    pub origin: &'a str,
    /// The request URL without its fragment.
    pub url: &'a str,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct EntryKey {
    partition: String,
    origin: String,
    url: String,
    /// Whether the storing request's credentials mode was `include`.
    credentials: bool,
}

/// The remembered methods and header names of one key, with expiry times.
#[derive(Default)]
struct Entry {
    methods: HashMap<String, SystemTime>,
    headers: HashMap<String, SystemTime>,
    /// Insertion order, for eviction.
    stamp: u64,
}

#[derive(Default)]
struct Store {
    entries: HashMap<EntryKey, Entry>,
    next_stamp: u64,
}

/// The CORS-preflight cache. Shared by every fetch of a
/// [`crate::NetService`]; bounded in keys and in items per key.
#[derive(Default)]
pub(crate) struct PreflightCache {
    store: Mutex<Store>,
}

fn live(map: &HashMap<String, SystemTime>, name: &str, now: SystemTime) -> bool {
    map.get(name).is_some_and(|expiry| *expiry > now)
}

impl PreflightCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Store> {
        crate::util::lock(&self.store)
    }

    /// Whether cached entries make a preflight for `request` unnecessary:
    /// its method is safelisted (and no flag forces a preflight) or cached,
    /// and every unsafe header name is cached. An entry stored by a
    /// credentialed request serves any request; one stored without
    /// credentials only serves requests without. `*` entries never cover
    /// credentialed requests, and never `Authorization`.
    pub fn is_covered(
        &self,
        scope: &PreflightScope<'_>,
        request: &CorsRequest<'_>,
        now: SystemTime,
    ) -> bool {
        let store = self.lock();
        let key = |credentials| EntryKey {
            partition: scope.partition.to_string(),
            origin: scope.origin.to_string(),
            url: scope.url.to_string(),
            credentials,
        };
        let credentialed = store.entries.get(&key(true));
        let plain = if request.include_credentials {
            None
        } else {
            store.entries.get(&key(false))
        };
        let entries = [credentialed, plain];
        let wildcard_ok = !request.include_credentials;
        let method = request.method.as_str();
        let method_ok = (is_cors_safelisted_method(request.method) && !request.use_preflight_flag)
            || entries.iter().flatten().any(|e| {
                live(&e.methods, method, now) || (wildcard_ok && live(&e.methods, "*", now))
            });
        method_ok
            && request.unsafe_names.iter().all(|name| {
                entries.iter().flatten().any(|e| {
                    live(&e.headers, name, now)
                        || (wildcard_ok
                            && !is_non_wildcard_header(name)
                            && live(&e.headers, "*", now))
                })
            })
    }

    /// Fetch §4.8 steps 16-24: remembers what a successful preflight
    /// allowed. A `max_age` of zero stores nothing.
    pub fn store(
        &self,
        scope: &PreflightScope<'_>,
        include_credentials: bool,
        grant: &PreflightGrant,
        now: SystemTime,
    ) {
        if grant.max_age == 0 {
            return;
        }
        let Some(expiry) = now.checked_add(Duration::from_secs(grant.max_age)) else {
            return;
        };
        let key = EntryKey {
            partition: scope.partition.to_string(),
            origin: scope.origin.to_string(),
            url: scope.url.to_string(),
            credentials: include_credentials,
        };
        let mut store = self.lock();
        if !store.entries.contains_key(&key) && store.entries.len() >= MAX_CACHE_ENTRIES {
            store.entries.retain(|_, entry| {
                entry
                    .methods
                    .values()
                    .chain(entry.headers.values())
                    .any(|e| *e > now)
            });
            if store.entries.len() >= MAX_CACHE_ENTRIES {
                let oldest = store
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.stamp)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    store.entries.remove(&oldest);
                }
            }
        }
        store.next_stamp += 1;
        let stamp = store.next_stamp;
        let entry = store.entries.entry(key).or_default();
        entry.stamp = stamp;
        entry.methods.retain(|_, e| *e > now);
        entry.headers.retain(|_, e| *e > now);
        for method in &grant.methods {
            if method.len() <= MAX_CACHED_NAME_LEN
                && (entry.methods.len() < MAX_ITEMS_PER_KIND || entry.methods.contains_key(method))
            {
                entry.methods.insert(method.clone(), expiry);
            }
        }
        for name in &grant.headers {
            if name.len() <= MAX_CACHED_NAME_LEN
                && (entry.headers.len() < MAX_ITEMS_PER_KIND || entry.headers.contains_key(name))
            {
                entry.headers.insert(name.clone(), expiry);
            }
        }
    }

    /// The number of keys held (for tests).
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }
}

/// Builds the preflight request's `Access-Control-Request-Headers` value:
/// the sorted lowercase names, comma-separated without spaces. `None` when
/// there are none.
pub(crate) fn request_headers_value(unsafe_names: &[String]) -> Option<HeaderValue> {
    if unsafe_names.is_empty() {
        return None;
    }
    HeaderValue::from_str(&unsafe_names.join(",")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    fn origin(url: &str) -> Origin {
        Url::parse(url).unwrap().origin()
    }

    #[test]
    fn tainting_rules() {
        let a = origin("https://a.example/");
        let same = Url::parse("https://a.example/x").unwrap();
        let cross = Url::parse("https://b.example/x").unwrap();
        let t = |mode, origin: Option<&Origin>, url: &Url, current, redirect| {
            response_tainting(mode, origin, url, current, redirect)
        };
        let follow = RedirectMode::Follow;
        // Same-origin and browser-initiated requests are basic.
        for mode in [
            RequestMode::Cors,
            RequestMode::NoCors,
            RequestMode::SameOrigin,
        ] {
            assert_eq!(
                t(mode, Some(&a), &same, Tainting::Basic, follow),
                Ok(Tainting::Basic)
            );
            assert_eq!(
                t(mode, None, &cross, Tainting::Basic, follow),
                Ok(Tainting::Basic)
            );
        }
        // Cross-origin by mode.
        assert_eq!(
            t(RequestMode::Cors, Some(&a), &cross, Tainting::Basic, follow),
            Ok(Tainting::Cors)
        );
        assert_eq!(
            t(
                RequestMode::NoCors,
                Some(&a),
                &cross,
                Tainting::Basic,
                follow
            ),
            Ok(Tainting::Opaque)
        );
        assert!(matches!(
            t(
                RequestMode::SameOrigin,
                Some(&a),
                &cross,
                Tainting::Basic,
                follow
            ),
            Err(NetError::Cors { .. })
        ));
        // no-cors cross-origin needs redirect mode "follow".
        for redirect in [RedirectMode::Error, RedirectMode::Manual] {
            assert!(matches!(
                t(
                    RequestMode::NoCors,
                    Some(&a),
                    &cross,
                    Tainting::Basic,
                    redirect
                ),
                Err(NetError::Cors { .. })
            ));
            // ... but same-origin no-cors requests are free to.
            assert_eq!(
                t(
                    RequestMode::NoCors,
                    Some(&a),
                    &same,
                    Tainting::Basic,
                    redirect
                ),
                Ok(Tainting::Basic)
            );
        }
        // Once tainted, coming back to the origin stays tainted.
        assert_eq!(
            t(RequestMode::Cors, Some(&a), &same, Tainting::Cors, follow),
            Ok(Tainting::Cors)
        );
        assert_eq!(
            t(
                RequestMode::NoCors,
                Some(&a),
                &same,
                Tainting::Opaque,
                follow
            ),
            Ok(Tainting::Opaque)
        );
        // Navigations, data: and the local schemes are basic.
        assert_eq!(
            t(
                RequestMode::Navigate,
                Some(&a),
                &cross,
                Tainting::Basic,
                follow
            ),
            Ok(Tainting::Basic)
        );
        let data = Url::parse("data:text/plain,hi").unwrap();
        assert_eq!(
            t(RequestMode::Cors, Some(&a), &data, Tainting::Basic, follow),
            Ok(Tainting::Basic)
        );
        let file = Url::parse("file:///tmp/x").unwrap();
        assert_eq!(
            t(
                RequestMode::SameOrigin,
                Some(&a),
                &file,
                Tainting::Basic,
                follow
            ),
            Ok(Tainting::Basic)
        );
        // An opaque origin is only same-origin with itself: cross-origin
        // for any URL.
        let opaque = Url::parse("data:text/html,x").unwrap().origin();
        assert_eq!(
            t(
                RequestMode::Cors,
                Some(&opaque),
                &cross,
                Tainting::Basic,
                follow
            ),
            Ok(Tainting::Cors)
        );
    }

    #[test]
    fn request_origin_serialization() {
        assert_eq!(
            serialize_request_origin(&origin("https://a.example:8443/p"), false),
            "https://a.example:8443"
        );
        assert_eq!(
            serialize_request_origin(&origin("https://a.example/"), true),
            "null"
        );
        assert_eq!(
            serialize_request_origin(&origin("data:text/plain,x"), false),
            "null"
        );
    }

    #[test]
    fn no_cors_safelisted_request_headers() {
        let ok =
            |name: &str, value: &str| is_no_cors_safelisted_request_header(name, value.as_bytes());
        assert!(ok("accept", "image/png"));
        assert!(ok("accept-language", "en"));
        assert!(ok("content-language", "de"));
        assert!(ok("content-type", "text/plain"));
        // Safelisted for CORS, but not for `no-cors` (media only).
        assert!(!ok("range", "bytes=0-"));
        // The value must be safelisted too.
        assert!(!ok("content-type", "application/json"));
        // Custom headers never are.
        assert!(!ok("x-csrf-token", "1"));
        assert!(!ok("authorization", "Bearer x"));
    }

    #[test]
    fn safelisted_methods() {
        for m in ["GET", "HEAD", "POST"] {
            assert!(is_cors_safelisted_method(
                &Method::from_bytes(m.as_bytes()).unwrap()
            ));
        }
        for m in ["PUT", "DELETE", "PATCH", "OPTIONS", "get", "post"] {
            assert!(
                !is_cors_safelisted_method(&Method::from_bytes(m.as_bytes()).unwrap()),
                "{m}"
            );
        }
    }

    #[test]
    fn safelisted_request_headers() {
        let ok =
            |name: &str, value: &str| is_cors_safelisted_request_header(name, value.as_bytes());
        // accept
        assert!(ok("accept", "text/html,*/*;q=0.8"));
        assert!(!ok("accept", "text/html\u{1}"));
        assert!(!ok("accept", "a(b)"));
        assert!(!ok("accept", "a{b}"));
        assert!(ok("accept", "a\tb"));
        // accept-language / content-language
        assert!(ok("accept-language", "en-US,en;q=0.9, *;q=0.1"));
        assert!(ok("content-language", "de"));
        assert!(!ok("accept-language", "en_US"));
        assert!(!ok("content-language", "en/us"));
        // content-type
        assert!(ok("content-type", "text/plain;charset=UTF-8"));
        assert!(ok("content-type", "Application/X-WWW-Form-Urlencoded"));
        assert!(ok("content-type", "multipart/form-data; boundary=xyz"));
        assert!(!ok("content-type", "application/json"));
        assert!(!ok("content-type", "text/plain; x=\"("));
        assert!(!ok("content-type", "garbage"));
        // range
        assert!(ok("range", "bytes=0-"));
        assert!(ok("range", "bytes=100-200"));
        assert!(ok("range", "bytes=5-5"));
        assert!(!ok("range", "bytes=-5"));
        assert!(!ok("range", "bytes=5-2"));
        assert!(!ok("range", "bytes=0-1,3-4"));
        assert!(!ok("range", "Bytes=0-"));
        assert!(!ok("range", "bytes=0"));
        assert!(!ok("range", "bytes=1-x"));
        assert!(ok("range", "bytes=0-99999999999999999999999999999999"));
        assert!(!ok(
            "range",
            "bytes=99999999999999999999999999999999-9999999999999999999999999999999"
        ));
        // Everything else needs a preflight, whatever the value.
        assert!(!ok("x-custom", "1"));
        assert!(!ok("authorization", "x"));
        assert!(!ok("dpr", "1"));
        // The value limit is 128 bytes.
        assert!(ok("accept", &"a".repeat(128)));
        assert!(!ok("accept", &"a".repeat(129)));
    }

    #[test]
    fn unsafe_header_names() {
        let names = |pairs: &[(&str, &str)]| cors_unsafe_request_header_names(&map(pairs));
        assert!(names(&[]).is_empty());
        assert!(names(&[("accept", "*/*"), ("content-type", "text/plain")]).is_empty());
        assert_eq!(
            names(&[
                ("x-b", "1"),
                ("accept", "*/*"),
                ("X-A", "1"),
                ("content-type", "application/json")
            ]),
            vec!["content-type", "x-a", "x-b"]
        );
        // A repeated name is listed once, and its values are combined for
        // the safelist.
        assert_eq!(names(&[("x-a", "1"), ("x-a", "2")]), vec!["x-a"]);
        assert!(names(&[("accept", "a"), ("accept", "b")]).is_empty());
        let long = "a".repeat(100);
        assert_eq!(
            names(&[("accept", &long), ("accept", &long)]),
            vec!["accept"]
        );
    }

    #[test]
    fn safelisted_total_limit() {
        let value = |n: usize| "a".repeat(n).into_bytes();
        // Exactly 1024 value bytes in total stay safelisted ...
        let at_limit: Vec<(&str, Vec<u8>)> = (0..8).map(|_| ("accept", value(128))).collect();
        assert!(unsafe_names_of(&at_limit).is_empty());
        // ... one more makes every safelisted header unsafe.
        let mut over = at_limit;
        over.push(("accept-language", value(1)));
        over.push(("content-type", b"text/plain".to_vec()));
        over.push(("x-a", value(1)));
        assert_eq!(
            unsafe_names_of(&over),
            vec!["accept", "accept-language", "content-type", "x-a"]
        );
    }

    fn request<'a>(
        method: &'a Method,
        credentials: bool,
        flag: bool,
        unsafe_names: &'a [String],
    ) -> CorsRequest<'a> {
        CorsRequest {
            origin: "https://a.example",
            include_credentials: credentials,
            method,
            use_preflight_flag: flag,
            unsafe_names,
        }
    }

    #[test]
    fn cors_check_rules() {
        let check = |pairs: &[(&str, &str)], credentials| {
            cors_check(&map(pairs), "https://a.example", credentials)
        };
        // Missing header.
        assert!(check(&[], false).is_err());
        // Exact match.
        assert!(
            check(
                &[("access-control-allow-origin", "https://a.example")],
                false
            )
            .is_ok()
        );
        assert!(
            check(
                &[("access-control-allow-origin", "https://a.example")],
                true
            )
            .is_err()
        );
        // Byte-exact: no case folding, no trailing slash, no extra space.
        for wrong in [
            "https://A.example",
            "https://a.example/",
            "https://a.example ",
            "null",
            "",
        ] {
            assert!(
                check(&[("access-control-allow-origin", wrong)], false).is_err(),
                "{wrong:?}"
            );
        }
        // Wildcard only without credentials.
        assert!(check(&[("access-control-allow-origin", "*")], false).is_ok());
        assert!(check(&[("access-control-allow-origin", "*")], true).is_err());
        assert!(
            check(
                &[
                    ("access-control-allow-origin", "*"),
                    ("access-control-allow-credentials", "true")
                ],
                true
            )
            .is_err()
        );
        // Credentials: exactly "true".
        let with = |value| {
            check(
                &[
                    ("access-control-allow-origin", "https://a.example"),
                    ("access-control-allow-credentials", value),
                ],
                true,
            )
        };
        assert!(with("true").is_ok());
        for wrong in ["True", "TRUE", "false", "1", "true ", "yes", ""] {
            assert!(with(wrong).is_err(), "{wrong:?}");
        }
        assert!(
            check(
                &[
                    ("access-control-allow-origin", "https://a.example"),
                    ("access-control-allow-credentials", "true"),
                    ("access-control-allow-credentials", "true"),
                ],
                true
            )
            .is_err()
        );
        // Multiple origin values fail, also when one matches.
        assert!(
            check(
                &[
                    ("access-control-allow-origin", "https://a.example"),
                    ("access-control-allow-origin", "https://a.example"),
                ],
                false
            )
            .is_err()
        );
        assert!(
            check(
                &[("access-control-allow-origin", "https://a.example, *")],
                false
            )
            .is_err()
        );
        // A serialized "null" origin matches the string "null".
        assert!(
            cors_check(
                &map(&[("access-control-allow-origin", "null")]),
                "null",
                false
            )
            .is_ok()
        );
        // Credentials mode "same-origin"/"omit" never needs the header.
        assert!(
            check(
                &[
                    ("access-control-allow-origin", "https://a.example"),
                    ("access-control-allow-credentials", "false")
                ],
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn exposed_headers() {
        let names = |pairs: &[(&str, &str)], credentials| {
            exposed_header_names(&map(pairs), credentials)
                .into_iter()
                .map(|n| n.as_str().to_string())
                .collect::<Vec<_>>()
        };
        assert!(names(&[("x-a", "1")], false).is_empty());
        assert_eq!(
            names(
                &[("access-control-expose-headers", "X-A, x-b ,X-A, bad name,")],
                false
            ),
            vec!["x-a", "x-b"]
        );
        // `*` exposes everything, but not for credentialed requests.
        let all = [
            ("access-control-expose-headers", "*"),
            ("x-a", "1"),
            ("x-b", "2"),
        ];
        let mut exposed = names(&all, false);
        exposed.sort();
        assert_eq!(exposed, vec!["access-control-expose-headers", "x-a", "x-b"]);
        assert!(names(&all, true).is_empty());
        assert_eq!(
            names(&[("access-control-expose-headers", "*, x-a")], true),
            vec!["x-a"]
        );
    }

    #[test]
    fn preflight_response_rules() {
        let get = Method::GET;
        let put = Method::PUT;
        let patch = Method::from_bytes(b"PATCH").unwrap();
        let x_a = vec!["x-a".to_string()];
        let auth = vec!["authorization".to_string(), "x-a".to_string()];
        let none: Vec<String> = Vec::new();
        let base = [("access-control-allow-origin", "https://a.example")];
        let with = |extra: &[(&str, &str)]| {
            let mut pairs = base.to_vec();
            pairs.extend_from_slice(extra);
            map(&pairs)
        };
        let check = |status: u16, headers: &HeaderMap, req: &CorsRequest<'_>| {
            check_preflight_response(StatusCode::from_u16(status).unwrap(), headers, req)
        };

        // Method rules.
        let r = request(&put, false, false, &none);
        assert!(check(200, &with(&[]), &r).is_err());
        assert!(check(200, &with(&[("access-control-allow-methods", "PUT")]), &r).is_ok());
        assert!(
            check(
                200,
                &with(&[("access-control-allow-methods", "GET, PUT")]),
                &r
            )
            .is_ok()
        );
        assert!(check(200, &with(&[("access-control-allow-methods", "put")]), &r).is_err());
        assert!(check(200, &with(&[("access-control-allow-methods", "*")]), &r).is_ok());
        let r = request(&put, true, false, &none);
        let credentialed = |extra: &[(&str, &str)]| {
            let mut pairs = vec![
                ("access-control-allow-origin", "https://a.example"),
                ("access-control-allow-credentials", "true"),
            ];
            pairs.extend_from_slice(extra);
            map(&pairs)
        };
        assert!(
            check(
                200,
                &credentialed(&[("access-control-allow-methods", "*")]),
                &r
            )
            .is_err()
        );
        assert!(
            check(
                200,
                &credentialed(&[("access-control-allow-methods", "PUT")]),
                &r
            )
            .is_ok()
        );
        // Case-sensitive for non-normalized methods.
        let r = request(&patch, false, false, &none);
        assert!(check(200, &with(&[("access-control-allow-methods", "PATCH")]), &r).is_ok());
        assert!(check(200, &with(&[("access-control-allow-methods", "patch")]), &r).is_err());
        // Safelisted method without Allow-Methods is fine.
        let r = request(&get, false, false, &x_a);
        assert!(check(204, &with(&[("access-control-allow-headers", "x-a")]), &r).is_ok());
        // With the use-CORS-preflight flag the method is implied.
        let r = request(&get, false, true, &none);
        let grant = check(200, &with(&[]), &r).unwrap();
        assert_eq!(grant.methods, vec!["GET"]);

        // Header rules.
        let r = request(&get, false, false, &x_a);
        assert!(check(200, &with(&[]), &r).is_err());
        assert!(check(200, &with(&[("access-control-allow-headers", "X-A")]), &r).is_ok());
        assert!(
            check(
                200,
                &with(&[("access-control-allow-headers", "x-b, x-a")]),
                &r
            )
            .is_ok()
        );
        assert!(check(200, &with(&[("access-control-allow-headers", "x-b")]), &r).is_err());
        assert!(check(200, &with(&[("access-control-allow-headers", "*")]), &r).is_ok());
        let r_cred = request(&get, true, false, &x_a);
        assert!(
            check(
                200,
                &credentialed(&[("access-control-allow-headers", "*")]),
                &r_cred
            )
            .is_err()
        );
        assert!(
            check(
                200,
                &credentialed(&[("access-control-allow-headers", "x-a")]),
                &r_cred
            )
            .is_ok()
        );
        // Authorization is not covered by `*`.
        let r = request(&get, false, false, &auth);
        assert!(check(200, &with(&[("access-control-allow-headers", "*")]), &r).is_err());
        assert!(
            check(
                200,
                &with(&[("access-control-allow-headers", "*, authorization")]),
                &r
            )
            .is_ok()
        );
        assert!(
            check(
                200,
                &with(&[("access-control-allow-headers", "authorization, x-a")]),
                &r
            )
            .is_ok()
        );

        // Status: must be ok, and a redirect is called out.
        let r = request(&get, false, true, &none);
        assert!(check(200, &with(&[]), &r).is_ok());
        assert!(check(299, &with(&[]), &r).is_ok());
        for status in [100, 304, 400, 403, 404, 500] {
            assert!(check(status, &with(&[]), &r).is_err(), "{status}");
        }
        let Err(NetError::Cors { reason }) = check(302, &with(&[]), &r) else {
            panic!("redirect must fail");
        };
        assert!(reason.contains("redirect"), "{reason}");
        // The CORS check applies to the preflight response too.
        assert!(check(200, &map(&[]), &r).is_err());
        assert!(
            check(
                200,
                &map(&[("access-control-allow-origin", "https://b.example")]),
                &r
            )
            .is_err()
        );
        assert!(check(200, &map(&[("access-control-allow-origin", "*")]), &r).is_ok());
    }

    #[test]
    fn max_age_parsing() {
        let age = |value: Option<&str>| {
            let headers =
                value.map_or_else(HeaderMap::new, |v| map(&[("access-control-max-age", v)]));
            parse_max_age(&headers)
        };
        assert_eq!(age(None), 5);
        assert_eq!(age(Some("600")), 600);
        assert_eq!(age(Some(" 60 ")), 60);
        assert_eq!(age(Some("0")), 0);
        assert_eq!(age(Some("-1")), 5);
        assert_eq!(age(Some("1.5")), 5);
        assert_eq!(age(Some("abc")), 5);
        assert_eq!(age(Some("")), 5);
        assert_eq!(age(Some("86400")), MAX_MAX_AGE);
        assert_eq!(age(Some("99999999999999999999999999999")), MAX_MAX_AGE);
    }

    fn grant(max_age: u64, methods: &[&str], headers: &[&str]) -> PreflightGrant {
        PreflightGrant {
            max_age,
            methods: methods.iter().map(|s| s.to_string()).collect(),
            headers: headers.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn scope<'a>() -> PreflightScope<'a> {
        PreflightScope {
            partition: "https://a.example",
            origin: "https://a.example",
            url: "https://b.example/x",
        }
    }

    #[test]
    fn preflight_cache_hits_and_expiry() {
        let cache = PreflightCache::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let put = Method::PUT;
        let names = vec!["x-a".to_string()];
        let req = request(&put, false, false, &names);
        assert!(!cache.is_covered(&scope(), &req, now));
        cache.store(&scope(), false, &grant(10, &["PUT"], &["x-a", "x-b"]), now);
        assert!(cache.is_covered(&scope(), &req, now + Duration::from_secs(9)));
        assert!(!cache.is_covered(&scope(), &req, now + Duration::from_secs(10)));
        // Missing method or header: not covered.
        let delete = Method::DELETE;
        assert!(!cache.is_covered(&scope(), &request(&delete, false, false, &names), now));
        let other = vec!["x-c".to_string()];
        assert!(!cache.is_covered(&scope(), &request(&put, false, false, &other), now));
        // Safelisted methods need no method entry, but a flag does.
        let get = Method::GET;
        let none: Vec<String> = Vec::new();
        assert!(cache.is_covered(&scope(), &request(&get, false, false, &names), now));
        assert!(!cache.is_covered(&scope(), &request(&get, false, true, &none), now));
        // Another URL, origin or partition does not share the entry.
        let mut s = scope();
        s.url = "https://b.example/y";
        assert!(!cache.is_covered(&s, &req, now));
        let mut s = scope();
        s.origin = "https://c.example";
        assert!(!cache.is_covered(&s, &req, now));
        let mut s = scope();
        s.partition = "https://c.example";
        assert!(!cache.is_covered(&s, &req, now));
        // A zero max-age stores nothing.
        let cache = PreflightCache::default();
        cache.store(&scope(), false, &grant(0, &["PUT"], &[]), now);
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn preflight_cache_credentials_and_wildcards() {
        let cache = PreflightCache::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let put = Method::PUT;
        let names = vec!["x-a".to_string()];
        // An entry stored without credentials does not serve a credentialed
        // request; one stored with credentials serves both.
        cache.store(&scope(), false, &grant(60, &["PUT"], &["x-a"]), now);
        assert!(cache.is_covered(&scope(), &request(&put, false, false, &names), now));
        assert!(!cache.is_covered(&scope(), &request(&put, true, false, &names), now));
        cache.store(&scope(), true, &grant(60, &["PUT"], &["x-a"]), now);
        assert!(cache.is_covered(&scope(), &request(&put, true, false, &names), now));
        assert!(cache.is_covered(&scope(), &request(&put, false, false, &names), now));
        // Wildcards cover uncredentialed requests only, and never
        // Authorization.
        let cache = PreflightCache::default();
        cache.store(&scope(), true, &grant(60, &["*"], &["*"]), now);
        assert!(cache.is_covered(&scope(), &request(&put, false, false, &names), now));
        assert!(!cache.is_covered(&scope(), &request(&put, true, false, &names), now));
        let auth = vec!["authorization".to_string()];
        assert!(!cache.is_covered(&scope(), &request(&put, false, false, &auth), now));
        cache.store(
            &scope(),
            true,
            &grant(60, &["*"], &["*", "authorization"]),
            now,
        );
        assert!(cache.is_covered(&scope(), &request(&put, false, false, &auth), now));
    }

    #[test]
    fn preflight_cache_is_bounded() {
        let cache = PreflightCache::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let urls: Vec<String> = (0..MAX_CACHE_ENTRIES + 50)
            .map(|i| format!("https://b.example/{i}"))
            .collect();
        for url in &urls {
            let s = PreflightScope { url, ..scope() };
            cache.store(&s, false, &grant(60, &["PUT"], &[]), now);
        }
        assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
        // The oldest entries were evicted, the newest are present.
        let put = Method::PUT;
        let none: Vec<String> = Vec::new();
        let first = PreflightScope {
            url: &urls[0],
            ..scope()
        };
        let last = PreflightScope {
            url: &urls[urls.len() - 1],
            ..scope()
        };
        assert!(!cache.is_covered(&first, &request(&put, false, false, &none), now));
        assert!(cache.is_covered(&last, &request(&put, false, false, &none), now));
        // Items per entry are bounded.
        let many: Vec<String> = (0..MAX_ITEMS_PER_KIND * 3)
            .map(|i| format!("m{i}"))
            .collect();
        let many_refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let cache = PreflightCache::default();
        cache.store(&scope(), false, &grant(60, &many_refs, &many_refs), now);
        let store = cache.lock();
        let entry = store.entries.values().next().unwrap();
        assert_eq!(entry.methods.len(), MAX_ITEMS_PER_KIND);
        assert_eq!(entry.headers.len(), MAX_ITEMS_PER_KIND);
        // Absurdly long names are not stored.
        drop(store);
        let long = "x".repeat(MAX_CACHED_NAME_LEN + 1);
        let cache = PreflightCache::default();
        cache.store(&scope(), false, &grant(60, &[&long], &[&long]), now);
        let store = cache.lock();
        let entry = store.entries.values().next().unwrap();
        assert!(entry.methods.is_empty() && entry.headers.is_empty());
    }

    #[test]
    fn request_headers_value_format() {
        assert!(request_headers_value(&[]).is_none());
        let names = vec!["content-type".to_string(), "x-a".to_string()];
        assert_eq!(request_headers_value(&names).unwrap(), "content-type,x-a");
    }

    #[test]
    fn preflight_needed() {
        let get = Method::GET;
        let put = Method::PUT;
        let none: Vec<String> = Vec::new();
        let some = vec!["x-a".to_string()];
        assert!(!request(&get, false, false, &none).needs_preflight());
        assert!(request(&get, false, true, &none).needs_preflight());
        assert!(request(&put, false, false, &none).needs_preflight());
        assert!(request(&get, false, false, &some).needs_preflight());
    }

    #[test]
    fn echo_truncates_on_char_boundaries() {
        assert_eq!(echo("short"), "short");
        let long = "é".repeat(200);
        let echoed = echo(&long);
        assert!(echoed.ends_with('…'));
        assert!(echoed.len() <= MAX_ECHOED_LEN + 3);
    }
}
