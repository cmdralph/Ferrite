//! An in-memory, byte-capped HTTP cache implementing the private-cache
//! subset of RFC 9111: storage rules (§3), header freshening (§3.2),
//! secondary keys / `Vary` (§4.1), freshness and age (§4.2), validation
//! (§4.3) and invalidation (§4.4). Entries are partitioned by top-level site
//! (Fetch §2.8 "HTTP cache partitions").
//!
//! Degradations: `s-maxage` is ignored (private cache), partial content
//! (206) and `stale-while-revalidate` are not supported, and only `GET`
//! responses are stored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, StatusCode};

use crate::clock::Clock;
use crate::date::parse_http_date;
use crate::response::{HttpVersion, SecurityInfo};
use crate::util::{combined_header, lock};

/// The cap on heuristic freshness lifetimes (RFC 9111 §4.2.2 suggests
/// 10% of the Last-Modified age; browsers cap it, Firefox at one week).
const HEURISTIC_CAP: Duration = Duration::from_secs(7 * 24 * 3600);
/// Implicit freshness for permanent redirects without explicit freshness
/// (Chromium treats 301/308 as fresh indefinitely; bounded here).
const PERMANENT_REDIRECT_FRESHNESS: Duration = Duration::from_secs(365 * 24 * 3600);
/// Rough fixed per-entry overhead for byte accounting.
const ENTRY_OVERHEAD: usize = 256;

/// Parsed `Cache-Control` directives (RFC 9111 §5.2), for requests and
/// responses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheControl {
    pub no_store: bool,
    pub no_cache: bool,
    pub max_age: Option<u64>,
    pub must_revalidate: bool,
    pub public: bool,
    pub private: bool,
    pub immutable: bool,
    /// Request `max-stale`: `Some(None)` accepts any staleness.
    pub max_stale: Option<Option<u64>>,
    pub min_fresh: Option<u64>,
    pub only_if_cached: bool,
}

/// Parses a delta-seconds value (RFC 9111 §1.2.2), saturating on overflow.
fn parse_delta_seconds(value: &str) -> Option<u64> {
    let value = value.trim().trim_matches('"');
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out: u64 = 0;
    for digit in value.bytes() {
        out = out
            .saturating_mul(10)
            .saturating_add(u64::from(digit - b'0'));
    }
    Some(out)
}

impl CacheControl {
    /// Parses every `Cache-Control` header. Unknown directives are
    /// ignored; for duplicated directives the first occurrence wins.
    pub(crate) fn from_headers(headers: &HeaderMap) -> Self {
        let mut cc = Self::default();
        let Some(value) = combined_header(headers, "cache-control") else {
            return cc;
        };
        for directive in value.split(',') {
            let directive = directive.trim();
            let (name, argument) = match directive.split_once('=') {
                Some((n, a)) => (n.trim(), Some(a.trim())),
                None => (directive, None),
            };
            match name.to_ascii_lowercase().as_str() {
                "no-store" => cc.no_store = true,
                "no-cache" => cc.no_cache = true,
                "max-age" => {
                    if cc.max_age.is_none() {
                        // An invalid max-age makes the response stale
                        // (RFC 9111 §4.2.1: treat as 0).
                        cc.max_age = Some(argument.and_then(parse_delta_seconds).unwrap_or(0));
                    }
                }
                "must-revalidate" => cc.must_revalidate = true,
                "public" => cc.public = true,
                "private" => cc.private = true,
                "immutable" => cc.immutable = true,
                "max-stale" => {
                    if cc.max_stale.is_none() {
                        cc.max_stale = Some(argument.and_then(parse_delta_seconds));
                    }
                }
                "min-fresh" => {
                    if cc.min_fresh.is_none() {
                        cc.min_fresh = argument.and_then(parse_delta_seconds);
                    }
                }
                "only-if-cached" => cc.only_if_cached = true,
                _ => {}
            }
        }
        cc
    }

    /// Request directives, honoring `Pragma: no-cache` when no
    /// `Cache-Control` is present (RFC 9111 §5.4).
    pub(crate) fn from_request_headers(headers: &HeaderMap) -> Self {
        let mut cc = Self::from_headers(headers);
        if !headers.contains_key(http::header::CACHE_CONTROL)
            && combined_header(headers, "pragma").is_some_and(|p| {
                p.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("no-cache"))
            })
        {
            cc.no_cache = true;
        }
        cc
    }
}

/// RFC 9111 §4.2.2 "heuristically cacheable" status codes.
fn is_heuristically_cacheable(status: StatusCode) -> bool {
    matches!(
        status.as_u16(),
        200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    )
}

fn header_time(headers: &HeaderMap, name: &str) -> Option<SystemTime> {
    combined_header(headers, name).and_then(|v| parse_http_date(&v))
}

/// RFC 9111 §4.2.1 freshness lifetime (with §4.2.2 heuristics) of a
/// response received at `response_time`.
pub(crate) fn freshness_lifetime(
    status: StatusCode,
    headers: &HeaderMap,
    response_time: SystemTime,
) -> Duration {
    let cc = CacheControl::from_headers(headers);
    if let Some(max_age) = cc.max_age {
        return Duration::from_secs(max_age);
    }
    let date = header_time(headers, "date").unwrap_or(response_time);
    if headers.contains_key(http::header::EXPIRES) {
        // An invalid Expires (e.g. "0") means "already expired" (§5.3).
        return match header_time(headers, "expires") {
            Some(expires) => expires.duration_since(date).unwrap_or(Duration::ZERO),
            None => Duration::ZERO,
        };
    }
    if !is_heuristically_cacheable(status) && !cc.public {
        return Duration::ZERO;
    }
    if matches!(status.as_u16(), 301 | 308) {
        return PERMANENT_REDIRECT_FRESHNESS;
    }
    match header_time(headers, "last-modified") {
        Some(last_modified) => date
            .duration_since(last_modified)
            .map(|age| (age / 10).min(HEURISTIC_CAP))
            .unwrap_or(Duration::ZERO),
        None => Duration::ZERO,
    }
}

/// RFC 9111 §4.2.3 current age of a stored response.
pub(crate) fn current_age(
    headers: &HeaderMap,
    request_time: SystemTime,
    response_time: SystemTime,
    now: SystemTime,
) -> Duration {
    let date_value = header_time(headers, "date").unwrap_or(response_time);
    let age_value = combined_header(headers, "age")
        .and_then(|v| v.split(',').next().and_then(parse_delta_seconds))
        .map(Duration::from_secs)
        .unwrap_or(Duration::ZERO);
    let apparent_age = response_time
        .duration_since(date_value)
        .unwrap_or(Duration::ZERO);
    let response_delay = response_time
        .duration_since(request_time)
        .unwrap_or(Duration::ZERO);
    let corrected_age_value = age_value.saturating_add(response_delay);
    let corrected_initial_age = apparent_age.max(corrected_age_value);
    let resident_time = now.duration_since(response_time).unwrap_or(Duration::ZERO);
    corrected_initial_age.saturating_add(resident_time)
}

/// Whether a response may be stored (RFC 9111 §3, private cache, GET only).
pub(crate) fn is_storable(
    status: StatusCode,
    request_headers: &HeaderMap,
    response_headers: &HeaderMap,
) -> bool {
    // Final, non-partial, non-304 responses only.
    if status.is_informational()
        || status == StatusCode::PARTIAL_CONTENT
        || status == StatusCode::NOT_MODIFIED
    {
        return false;
    }
    if request_headers.contains_key(http::header::RANGE) {
        return false;
    }
    let request_cc = CacheControl::from_request_headers(request_headers);
    let response_cc = CacheControl::from_headers(response_headers);
    if request_cc.no_store || response_cc.no_store {
        return false;
    }
    if vary_names(response_headers).is_none() {
        // `Vary: *` never matches (§4.1).
        return false;
    }
    let explicit = response_cc.max_age.is_some()
        || response_headers.contains_key(http::header::EXPIRES)
        || response_cc.public;
    let has_validator = response_headers.contains_key(http::header::ETAG)
        || response_headers.contains_key(http::header::LAST_MODIFIED);
    if explicit {
        return true;
    }
    // Heuristically cacheable statuses are worth storing only if they can
    // be fresh or revalidated.
    is_heuristically_cacheable(status) && (has_validator || matches!(status.as_u16(), 301 | 308))
}

/// The header names listed in `Vary`, lowercase. `None` for `Vary: *`
/// and for a member that is not a field name: ignoring it would let the
/// stored response be selected for requests it was never meant for, so
/// such a response is treated as never matching (§4.1), like `*`. Empty
/// list members are allowed (RFC 9110 §5.6.1).
fn vary_names(headers: &HeaderMap) -> Option<Vec<HeaderName>> {
    let mut names = Vec::new();
    if let Some(value) = combined_header(headers, "vary") {
        for item in value.split(',') {
            let item = item.trim_matches(|c| c == ' ' || c == '\t');
            if item.is_empty() {
                continue;
            }
            if item == "*" {
                return None;
            }
            names.push(HeaderName::from_bytes(item.to_ascii_lowercase().as_bytes()).ok()?);
        }
    }
    Some(names)
}

/// A request header value normalized for `Vary` comparison (§4.1):
/// combined, with whitespace around list separators removed.
fn normalized_header(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    combined_header(headers, name.as_str())
        .map(|v| v.split(',').map(str::trim).collect::<Vec<_>>().join(","))
}

/// Hop-by-hop fields (RFC 9110 §7.6.1), never stored (RFC 9111 §3.1).
fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Fields a cookie-processing user agent must not replay from storage:
/// cookies were processed when the response arrived from the network.
/// Chromium likewise persists cached heads without them.
fn is_cookie_setting(name: &HeaderName) -> bool {
    matches!(name.as_str(), "set-cookie" | "set-cookie2")
}

/// The field names listed in `Connection` (RFC 9110 §7.6.1), lowercase.
fn connection_listed(headers: &HeaderMap) -> Vec<String> {
    combined_header(headers, "connection")
        .map(|value| {
            value
                .split(',')
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a field of a response is excluded from storage (RFC 9111 §3.1:
/// hop-by-hop and `Connection`-listed fields; plus `Set-Cookie`).
fn is_storage_excluded(name: &HeaderName, connection: &[String]) -> bool {
    is_hop_by_hop(name)
        || is_cookie_setting(name)
        || connection.iter().any(|listed| listed == name.as_str())
}

/// The response's fields as they are stored (RFC 9111 §3.1).
pub(crate) fn storable_headers(headers: &HeaderMap) -> HeaderMap {
    let connection = connection_listed(headers);
    let mut out = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        if !is_storage_excluded(name, &connection) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

/// Updates stored headers from a 304 response (RFC 9111 §3.2): every field
/// replaces the stored one except those excluded from storage (§3.1), the
/// fields the stored body depends on (`Content-Encoding`, `Content-Range`)
/// and `Content-Length`.
pub(crate) fn freshen_headers(stored: &mut HeaderMap, update: &HeaderMap) {
    let connection = connection_listed(update);
    for name in update.keys() {
        if is_storage_excluded(name, &connection)
            || matches!(
                name.as_str(),
                "content-length" | "content-encoding" | "content-range"
            )
        {
            continue;
        }
        stored.remove(name);
        for value in update.get_all(name) {
            stored.append(name.clone(), value.clone());
        }
    }
}

/// The cache key: partition (top-level site) and URL without fragment.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub partition: String,
    pub url: String,
    /// Whether the request's credentials mode let it carry cookies. Like
    /// Firefox's "anonymous" cache flag: a response personalized by the
    /// user's cookies must never answer a credential-less request (whose
    /// response a server may share with any origin via
    /// `Access-Control-Allow-Origin: *`), nor the other way round.
    pub credentialed: bool,
}

/// A stored response.
#[derive(Clone, Debug)]
pub(crate) struct StoredResponse {
    pub status: StatusCode,
    pub status_text: String,
    pub version: HttpVersion,
    pub headers: HeaderMap,
    /// The decoded body.
    pub body: Bytes,
    pub security: Option<SecurityInfo>,
    pub request_time: SystemTime,
    pub response_time: SystemTime,
}

#[derive(Debug)]
struct Entry {
    response: StoredResponse,
    /// The selecting request header values (`Vary`) at store time.
    vary: Vec<(HeaderName, Option<String>)>,
    size: usize,
    last_used: u64,
}

impl Entry {
    fn matches(&self, request_headers: &HeaderMap) -> bool {
        self.vary
            .iter()
            .all(|(name, value)| normalized_header(request_headers, name) == *value)
    }
}

/// The outcome of a cache lookup.
#[derive(Debug)]
pub(crate) enum Lookup {
    /// Nothing usable is stored.
    Miss,
    /// A fresh response that may be used without validation.
    Fresh(StoredResponse),
    /// A stale response (or one that must be revalidated).
    Stale(StoredResponse),
}

#[derive(Debug, Default)]
struct CacheInner {
    entries: HashMap<CacheKey, Vec<Entry>>,
    total_bytes: usize,
    use_counter: u64,
}

impl CacheInner {
    fn evict_to(&mut self, max_bytes: usize) {
        if self.total_bytes <= max_bytes {
            return;
        }
        let mut order: Vec<(u64, CacheKey)> = self
            .entries
            .iter()
            .flat_map(|(key, list)| list.iter().map(|e| (e.last_used, key.clone())))
            .collect();
        order.sort_by_key(|(used, _)| *used);
        for (used, key) in order {
            if self.total_bytes <= max_bytes {
                break;
            }
            if let Some(list) = self.entries.get_mut(&key) {
                if let Some(index) = list.iter().position(|e| e.last_used == used) {
                    let entry = list.remove(index);
                    self.total_bytes = self.total_bytes.saturating_sub(entry.size);
                }
                if list.is_empty() {
                    self.entries.remove(&key);
                }
            }
        }
    }
}

/// Statistics for a settings or devtools UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Stored responses.
    pub entries: usize,
    /// Approximate bytes used.
    pub bytes: usize,
    /// The byte cap.
    pub capacity: usize,
}

/// The in-memory HTTP cache shared by all fetches of a
/// [`crate::NetService`].
#[derive(Debug)]
pub struct HttpCache {
    inner: Mutex<CacheInner>,
    clock: Arc<dyn Clock>,
    max_bytes: usize,
    max_entry_bytes: usize,
}

impl HttpCache {
    /// A cache holding at most `max_bytes`, with no single entry larger
    /// than `max_entry_bytes`. A zero cap disables caching.
    pub fn new(clock: Arc<dyn Clock>, max_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner::default()),
            clock,
            max_bytes,
            max_entry_bytes: max_entry_bytes.min(max_bytes),
        }
    }

    /// Whether the cache stores anything at all.
    pub fn is_enabled(&self) -> bool {
        self.max_bytes > 0
    }

    /// The largest body that can be stored.
    pub(crate) fn max_entry_bytes(&self) -> usize {
        self.max_entry_bytes
    }

    /// Current usage.
    pub fn stats(&self) -> CacheStats {
        let inner = lock(&self.inner);
        CacheStats {
            entries: inner.entries.values().map(Vec::len).sum(),
            bytes: inner.total_bytes,
            capacity: self.max_bytes,
        }
    }

    /// Removes everything.
    pub fn clear(&self) {
        let mut inner = lock(&self.inner);
        inner.entries.clear();
        inner.total_bytes = 0;
    }

    /// Removes every stored response for `url` in every partition.
    pub fn remove_url(&self, url: &url::Url) {
        let target = url_key(url);
        let mut inner = lock(&self.inner);
        let mut freed = 0;
        inner.entries.retain(|key, list| {
            if key.url == target {
                freed += list.iter().map(|e| e.size).sum::<usize>();
                false
            } else {
                true
            }
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(freed);
    }

    /// Selects a stored response for a request (RFC 9111 §4) and
    /// classifies it as fresh or stale given the request's directives.
    pub(crate) fn lookup(&self, key: &CacheKey, request_headers: &HeaderMap) -> Lookup {
        if !self.is_enabled() {
            return Lookup::Miss;
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        inner.use_counter += 1;
        let counter = inner.use_counter;
        let Some(list) = inner.entries.get_mut(key) else {
            return Lookup::Miss;
        };
        // The most recently stored matching variant.
        let Some(entry) = list.iter_mut().rev().find(|e| e.matches(request_headers)) else {
            return Lookup::Miss;
        };
        entry.last_used = counter;
        let response = entry.response.clone();
        drop(inner);
        if self.is_fresh(&response, request_headers, now) {
            Lookup::Fresh(response)
        } else {
            Lookup::Stale(response)
        }
    }

    /// Freshness of `response` for a request with `request_headers` at
    /// `now` (RFC 9111 §4.2 with the request directives of §5.2.1).
    pub(crate) fn is_fresh(
        &self,
        response: &StoredResponse,
        request_headers: &HeaderMap,
        now: SystemTime,
    ) -> bool {
        let response_cc = CacheControl::from_headers(&response.headers);
        let request_cc = CacheControl::from_request_headers(request_headers);
        if response_cc.no_cache || request_cc.no_cache {
            return false;
        }
        let lifetime =
            freshness_lifetime(response.status, &response.headers, response.response_time);
        let age = current_age(
            &response.headers,
            response.request_time,
            response.response_time,
            now,
        );
        if let Some(max_age) = request_cc.max_age
            && age > Duration::from_secs(max_age)
        {
            return false;
        }
        let min_fresh = Duration::from_secs(request_cc.min_fresh.unwrap_or(0));
        if lifetime > age.saturating_add(min_fresh) {
            return true;
        }
        // Request max-stale may accept a stale response, unless the
        // response forbids serving it stale.
        if let Some(max_stale) = request_cc.max_stale
            && !response_cc.must_revalidate
        {
            let staleness = age.saturating_sub(lifetime);
            return max_stale.is_none_or(|limit| staleness <= Duration::from_secs(limit));
        }
        false
    }

    /// Stores a response (the caller has checked [`is_storable`]). Returns
    /// whether it was stored.
    pub(crate) fn store(
        &self,
        key: CacheKey,
        request_headers: &HeaderMap,
        mut response: StoredResponse,
    ) -> bool {
        if !self.is_enabled() || response.body.len() > self.max_entry_bytes {
            return false;
        }
        response.headers = storable_headers(&response.headers);
        let Some(names) = vary_names(&response.headers) else {
            return false;
        };
        let vary: Vec<(HeaderName, Option<String>)> = names
            .into_iter()
            .map(|name| {
                let value = normalized_header(request_headers, &name);
                (name, value)
            })
            .collect();
        let headers_size: usize = response
            .headers
            .iter()
            .map(|(n, v)| n.as_str().len() + v.len())
            .sum();
        let size = response.body.len() + headers_size + key.url.len() + ENTRY_OVERHEAD;
        if size > self.max_bytes {
            return false;
        }
        let mut inner = lock(&self.inner);
        inner.use_counter += 1;
        let counter = inner.use_counter;
        let list = inner.entries.entry(key).or_default();
        // A new response replaces the variants this request would select.
        let mut freed = 0;
        list.retain(|e| {
            if e.matches(request_headers) {
                freed += e.size;
                false
            } else {
                true
            }
        });
        list.push(Entry {
            response,
            vary,
            size,
            last_used: counter,
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(freed) + size;
        if inner.total_bytes > self.max_bytes {
            // Evict to 7/8 of the cap so that a stream of small stores does
            // not sort every entry on each insertion.
            inner.evict_to(self.max_bytes - self.max_bytes / 8);
        }
        true
    }

    /// Freshens the variant selected by `request_headers` with a 304
    /// response's headers and times (RFC 9111 §3.2, §4.3.4) and returns the
    /// updated stored response.
    pub(crate) fn freshen(
        &self,
        key: &CacheKey,
        request_headers: &HeaderMap,
        not_modified_headers: &HeaderMap,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> Option<StoredResponse> {
        let mut inner = lock(&self.inner);
        inner.use_counter += 1;
        let counter = inner.use_counter;
        let list = inner.entries.get_mut(key)?;
        let entry = list.iter_mut().rev().find(|e| e.matches(request_headers))?;
        freshen_headers(&mut entry.response.headers, not_modified_headers);
        entry.response.request_time = request_time;
        entry.response.response_time = response_time;
        entry.last_used = counter;
        Some(entry.response.clone())
    }

    /// Invalidates every stored response for `key`'s partition and URL,
    /// credentialed or not (RFC 9111 §4.4).
    pub(crate) fn invalidate(&self, key: &CacheKey) {
        let mut inner = lock(&self.inner);
        for credentialed in [false, true] {
            let variant = CacheKey {
                credentialed,
                ..key.clone()
            };
            if let Some(list) = inner.entries.remove(&variant) {
                let freed: usize = list.iter().map(|e| e.size).sum();
                inner.total_bytes = inner.total_bytes.saturating_sub(freed);
            }
        }
    }

    /// The clock used for freshness.
    pub(crate) fn now(&self) -> SystemTime {
        self.clock.now()
    }
}

/// The URL as used in cache keys: without fragment.
pub(crate) fn url_key(url: &url::Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::date::format_http_date;
    use http::HeaderValue;
    use std::time::UNIX_EPOCH;

    fn t0() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (n, v) in pairs {
            map.append(
                HeaderName::from_bytes(n.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        map
    }

    fn stored(h: HeaderMap, at: SystemTime) -> StoredResponse {
        StoredResponse {
            status: StatusCode::OK,
            status_text: "OK".into(),
            version: HttpVersion::Http11,
            headers: h,
            body: Bytes::from_static(b"body"),
            security: None,
            request_time: at,
            response_time: at,
        }
    }

    fn key(url: &str) -> CacheKey {
        CacheKey {
            partition: String::new(),
            url: url.into(),
            credentialed: true,
        }
    }

    #[test]
    fn freshness_lifetimes() {
        let ok = StatusCode::OK;
        let date = format_http_date(t0());
        assert_eq!(
            freshness_lifetime(ok, &headers(&[("cache-control", "max-age=60")]), t0()),
            Duration::from_secs(60)
        );
        // max-age beats Expires.
        let expires = format_http_date(t0() + Duration::from_secs(3600));
        assert_eq!(
            freshness_lifetime(
                ok,
                &headers(&[
                    ("cache-control", "max-age=5"),
                    ("expires", &expires),
                    ("date", &date)
                ]),
                t0()
            ),
            Duration::from_secs(5)
        );
        assert_eq!(
            freshness_lifetime(
                ok,
                &headers(&[("expires", &expires), ("date", &date)]),
                t0()
            ),
            Duration::from_secs(3600)
        );
        // Invalid Expires is in the past.
        assert_eq!(
            freshness_lifetime(ok, &headers(&[("expires", "0")]), t0()),
            Duration::ZERO
        );
        // s-maxage is ignored by a private cache.
        assert_eq!(
            freshness_lifetime(ok, &headers(&[("cache-control", "s-maxage=60")]), t0()),
            Duration::ZERO
        );
        // Heuristic: 10% of (Date - Last-Modified), capped.
        let lm = format_http_date(t0() - Duration::from_secs(1000));
        assert_eq!(
            freshness_lifetime(
                ok,
                &headers(&[("last-modified", &lm), ("date", &date)]),
                t0()
            ),
            Duration::from_secs(100)
        );
        let old = format_http_date(t0() - Duration::from_secs(365 * 24 * 3600));
        assert_eq!(
            freshness_lifetime(
                ok,
                &headers(&[("last-modified", &old), ("date", &date)]),
                t0()
            ),
            HEURISTIC_CAP
        );
        // Not heuristically cacheable.
        assert_eq!(
            freshness_lifetime(
                StatusCode::CREATED,
                &headers(&[("last-modified", &lm)]),
                t0()
            ),
            Duration::ZERO
        );
        assert_eq!(
            freshness_lifetime(StatusCode::MOVED_PERMANENTLY, &HeaderMap::new(), t0()),
            PERMANENT_REDIRECT_FRESHNESS
        );
        // Invalid max-age is treated as 0.
        assert_eq!(
            freshness_lifetime(ok, &headers(&[("cache-control", "max-age=abc")]), t0()),
            Duration::ZERO
        );
    }

    #[test]
    fn age_calculation() {
        let date = format_http_date(t0() - Duration::from_secs(10));
        let h = headers(&[("date", &date), ("age", "30")]);
        // response_delay 2s: corrected_age_value = 32; apparent_age = 10.
        let age = current_age(
            &h,
            t0() - Duration::from_secs(2),
            t0(),
            t0() + Duration::from_secs(5),
        );
        assert_eq!(age, Duration::from_secs(37));
        // Bogus Age header ignored.
        let h = headers(&[("age", "-5")]);
        assert_eq!(
            current_age(&h, t0(), t0(), t0() + Duration::from_secs(1)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn storability() {
        let req = HeaderMap::new();
        let ok = StatusCode::OK;
        assert!(is_storable(
            ok,
            &req,
            &headers(&[("cache-control", "max-age=10")])
        ));
        assert!(is_storable(ok, &req, &headers(&[("etag", "\"x\"")])));
        assert!(!is_storable(ok, &req, &HeaderMap::new()));
        assert!(!is_storable(
            ok,
            &req,
            &headers(&[("cache-control", "no-store, max-age=10")])
        ));
        assert!(is_storable(
            ok,
            &req,
            &headers(&[("cache-control", "private, max-age=10")])
        ));
        assert!(!is_storable(
            ok,
            &req,
            &headers(&[("cache-control", "max-age=10"), ("vary", "*")])
        ));
        assert!(!is_storable(
            StatusCode::PARTIAL_CONTENT,
            &req,
            &headers(&[("cache-control", "max-age=10")])
        ));
        let no_store_req = headers(&[("cache-control", "no-store")]);
        assert!(!is_storable(
            ok,
            &no_store_req,
            &headers(&[("cache-control", "max-age=10")])
        ));
        assert!(is_storable(
            StatusCode::MOVED_PERMANENTLY,
            &req,
            &HeaderMap::new()
        ));
    }

    #[test]
    fn lookup_freshness_and_staleness() {
        let clock = Arc::new(ManualClock::new(t0()));
        let cache = HttpCache::new(clock.clone(), 1 << 20, 1 << 20);
        let k = key("https://e.com/a");
        let req = HeaderMap::new();
        assert!(cache.store(
            k.clone(),
            &req,
            stored(headers(&[("cache-control", "max-age=60")]), t0())
        ));
        assert!(matches!(cache.lookup(&k, &req), Lookup::Fresh(_)));
        clock.advance(Duration::from_secs(61));
        assert!(matches!(cache.lookup(&k, &req), Lookup::Stale(_)));
        // Request max-stale accepts it.
        let stale_ok = headers(&[("cache-control", "max-stale=10")]);
        assert!(matches!(cache.lookup(&k, &stale_ok), Lookup::Fresh(_)));
        let stale_too_old = headers(&[("cache-control", "max-stale=0")]);
        assert!(matches!(cache.lookup(&k, &stale_too_old), Lookup::Stale(_)));
        // Request max-age=0 accepts only an age of zero (RFC 9111 §5.2.1.1).
        clock.set(t0());
        assert!(matches!(
            cache.lookup(&k, &headers(&[("cache-control", "max-age=0")])),
            Lookup::Fresh(_)
        ));
        clock.advance(Duration::from_secs(1));
        assert!(matches!(
            cache.lookup(&k, &headers(&[("cache-control", "max-age=0")])),
            Lookup::Stale(_)
        ));
        assert!(matches!(
            cache.lookup(&k, &headers(&[("pragma", "no-cache")])),
            Lookup::Stale(_)
        ));
        assert!(matches!(
            cache.lookup(&k, &headers(&[("cache-control", "min-fresh=100")])),
            Lookup::Stale(_)
        ));
        // Response no-cache is always stale.
        let k2 = key("https://e.com/b");
        cache.store(
            k2.clone(),
            &req,
            stored(headers(&[("cache-control", "no-cache, max-age=600")]), t0()),
        );
        assert!(matches!(cache.lookup(&k2, &req), Lookup::Stale(_)));
        assert!(matches!(
            cache.lookup(&key("https://e.com/none"), &req),
            Lookup::Miss
        ));
    }

    #[test]
    fn vary_selection() {
        let clock = Arc::new(ManualClock::new(t0()));
        let cache = HttpCache::new(clock, 1 << 20, 1 << 20);
        let k = key("https://e.com/v");
        let en = headers(&[("accept-language", "en")]);
        let fr = headers(&[("accept-language", "fr")]);
        let mut en_resp = stored(
            headers(&[("cache-control", "max-age=60"), ("vary", "Accept-Language")]),
            t0(),
        );
        en_resp.body = Bytes::from_static(b"en");
        let mut fr_resp = en_resp.clone();
        fr_resp.body = Bytes::from_static(b"fr");
        cache.store(k.clone(), &en, en_resp);
        assert!(matches!(cache.lookup(&k, &fr), Lookup::Miss));
        cache.store(k.clone(), &fr, fr_resp);
        match cache.lookup(&k, &en) {
            Lookup::Fresh(r) => assert_eq!(&r.body[..], b"en"),
            other => panic!("{other:?}"),
        }
        match cache.lookup(&k, &headers(&[("accept-language", " fr ")])) {
            Lookup::Fresh(r) => assert_eq!(&r.body[..], b"fr"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(cache.lookup(&k, &HeaderMap::new()), Lookup::Miss));
        assert_eq!(cache.stats().entries, 2);
    }

    #[test]
    fn freshening_on_304() {
        let clock = Arc::new(ManualClock::new(t0()));
        let cache = HttpCache::new(clock.clone(), 1 << 20, 1 << 20);
        let k = key("https://e.com/etag");
        let req = HeaderMap::new();
        cache.store(
            k.clone(),
            &req,
            stored(
                headers(&[
                    ("cache-control", "max-age=10"),
                    ("etag", "\"v1\""),
                    ("content-length", "4"),
                    ("x-old", "1"),
                ]),
                t0(),
            ),
        );
        clock.advance(Duration::from_secs(20));
        assert!(matches!(cache.lookup(&k, &req), Lookup::Stale(_)));
        let now = clock.now();
        let updated = cache
            .freshen(
                &k,
                &req,
                &headers(&[
                    ("cache-control", "max-age=100"),
                    ("content-length", "0"),
                    ("x-new", "2"),
                ]),
                now,
                now,
            )
            .unwrap();
        assert_eq!(updated.headers.get("content-length").unwrap(), "4");
        assert_eq!(updated.headers.get("x-new").unwrap(), "2");
        assert_eq!(updated.headers.get("x-old").unwrap(), "1");
        assert!(matches!(cache.lookup(&k, &req), Lookup::Fresh(_)));
        cache.invalidate(&k);
        assert!(matches!(cache.lookup(&k, &req), Lookup::Miss));
    }

    #[test]
    fn byte_cap_eviction() {
        let clock = Arc::new(ManualClock::new(t0()));
        let cache = HttpCache::new(clock, 4096, 2048);
        let req = HeaderMap::new();
        for i in 0..10 {
            let mut r = stored(headers(&[("cache-control", "max-age=60")]), t0());
            r.body = Bytes::from(vec![b'x'; 1000]);
            cache.store(key(&format!("https://e.com/{i}")), &req, r);
        }
        let stats = cache.stats();
        assert!(stats.bytes <= 4096, "{stats:?}");
        // The most recent entry survives; the oldest was evicted.
        assert!(matches!(
            cache.lookup(&key("https://e.com/9"), &req),
            Lookup::Fresh(_)
        ));
        assert!(matches!(
            cache.lookup(&key("https://e.com/0"), &req),
            Lookup::Miss
        ));
        // Oversized entries are refused.
        let mut big = stored(headers(&[("cache-control", "max-age=60")]), t0());
        big.body = Bytes::from(vec![0u8; 3000]);
        assert!(!cache.store(key("https://e.com/big"), &req, big));
        cache.clear();
        assert_eq!(cache.stats().entries, 0);
    }
}
