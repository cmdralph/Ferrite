//! HTTP cookies per RFC 6265bis (draft-ietf-httpbis-rfc6265bis-22):
//! `Set-Cookie` parsing (§5.6), the storage model (§5.7), retrieval
//! (§5.8.3), eviction (§5.7, §6.1) and the non-HTTP (`document.cookie`)
//! API, plus third-party cookie blocking (§7.1).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use url::{Host, Url};

use crate::clock::Clock;
use crate::date::parse_cookie_date;
use crate::psl::PublicSuffixList;
use crate::site::{Site, is_loopback_url};
use crate::util::lock;

/// RFC 6265bis §5.5: the maximum cookie lifetime, 400 days.
const MAX_COOKIE_AGE: Duration = Duration::from_secs(34_560_000);
/// RFC 6265bis §5.6 step 5 / §5.7 step 4.
const MAX_NAME_VALUE_LEN: usize = 4096;
/// RFC 6265bis §5.6 attribute-value limit.
const MAX_ATTRIBUTE_VALUE_LEN: usize = 1024;
/// The longest string `document.cookie` accepts, in bytes. A cookie needs
/// at most 4096 bytes of name and value and a few attributes of 1024 bytes;
/// longer assignments are ignored before they are parsed, so a script cannot
/// make the network layer (or a pipe) carry megabytes for nothing.
pub const MAX_DOCUMENT_COOKIE_STRING_LEN: usize = 64 * 1024;
/// Per-site cookie limit (Chromium's value; §6.1 requires at least 50 per
/// domain). It applies to all cookies of one registrable domain together,
/// as in Chromium: counted per cookie domain, one site could spread cookies
/// over any number of subdomains, overflow the global limit and so evict
/// every other site's cookies.
const PER_DOMAIN_LIMIT: usize = 180;
/// Per-site count to evict down to when the limit is exceeded.
const PER_DOMAIN_PURGE_TARGET: usize = 150;
/// Total cookie limit (§6.1 requires at least 3000).
const TOTAL_LIMIT: usize = 3300;
/// Total count to evict down to when the total limit is exceeded.
const TOTAL_PURGE_TARGET: usize = 3000;

/// A cookie's `SameSite` enforcement mode (RFC 6265bis §5.6.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SameSite {
    /// `SameSite=Strict`.
    Strict,
    /// `SameSite=Lax`.
    Lax,
    /// `SameSite=None` (requires `Secure`).
    None,
    /// No (valid) attribute: enforced as `Lax` ("Lax-by-default").
    Default,
}

impl SameSite {
    /// The attribute spelling (`Default` has none; reported as `Lax`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax | Self::Default => "Lax",
            Self::None => "None",
        }
    }
}

/// A stored cookie (RFC 6265bis §5.7 storage model).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    /// The cookie name (may be empty).
    pub name: String,
    /// The cookie value.
    pub value: String,
    /// The domain (host for host-only cookies).
    pub domain: String,
    /// The path.
    pub path: String,
    /// Expiry for persistent cookies; `None` for session cookies.
    pub expiry: Option<SystemTime>,
    /// When the cookie was first created.
    pub creation_time: SystemTime,
    /// When the cookie was last sent or read.
    pub last_access_time: SystemTime,
    /// Whether the cookie survives the session.
    pub persistent: bool,
    /// Whether only the exact host receives it.
    pub host_only: bool,
    /// Whether it is only sent over secure connections.
    pub secure_only: bool,
    /// Whether it is hidden from `document.cookie`.
    pub http_only: bool,
    /// SameSite mode.
    pub same_site: SameSite,
    /// Tie-breaker preserving creation order for equal timestamps.
    creation_seq: u64,
}

impl Cookie {
    fn is_expired(&self, now: SystemTime) -> bool {
        self.expiry.is_some_and(|expiry| expiry <= now)
    }
}

/// One parsed attribute (RFC 6265bis §5.6.1–5.6.7).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Attribute {
    Expires(SystemTime),
    MaxAge(SystemTime),
    Domain(String),
    Path(String),
    Secure,
    HttpOnly,
    SameSite(SameSite),
}

/// The result of parsing a set-cookie-string.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedCookie {
    name: String,
    value: String,
    attributes: Vec<Attribute>,
}

/// WSP = SP / HTAB.
fn is_wsp(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// %x00-08 / %x0A-1F / %x7F: CTL characters excluding HTAB.
fn is_forbidden_ctl(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{A}'..='\u{1F}' | '\u{7F}')
}

/// RFC 6265bis §5.1.4 default-path of a request URI.
fn default_path(url: &Url) -> String {
    let path = url.path();
    if !path.starts_with('/') || path.matches('/').count() <= 1 {
        return "/".to_string();
    }
    match path.rfind('/') {
        Some(index) => path.get(..index).unwrap_or("/").to_string(),
        None => "/".to_string(),
    }
}

/// RFC 6265bis §5.1.4 path-match.
fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if let Some(rest) = request_path.strip_prefix(cookie_path) {
        return cookie_path.ends_with('/') || rest.starts_with('/');
    }
    false
}

/// RFC 6265bis §5.1.3 domain-match. `string_is_host_name` is false for IP
/// addresses.
fn domain_matches(string: &str, domain: &str, string_is_host_name: bool) -> bool {
    if string == domain {
        return true;
    }
    string_is_host_name
        && string
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// The canonicalized host of `url` (RFC 6265bis §5.1.2) and whether it is a
/// host name (not an IP address). `url::Url` has already applied UTS #46
/// domain-to-ASCII and lowercasing, so its serialization is canonical.
fn canonical_host(url: &Url) -> Option<(String, bool)> {
    match url.host()? {
        Host::Domain(domain) if !domain.is_empty() => Some((domain.to_ascii_lowercase(), true)),
        Host::Domain(_) => None,
        Host::Ipv4(ip) => Some((ip.to_string(), false)),
        Host::Ipv6(ip) => Some((format!("[{ip}]"), false)),
    }
}

/// Whether `url` denotes a "secure" connection for cookie purposes: HTTPS,
/// or a loopback host (which browsers treat as trustworthy).
fn is_secure_url(url: &Url) -> bool {
    url.scheme() == "https" || url.scheme() == "wss" || is_loopback_url(url)
}

/// Parses a set-cookie-string (RFC 6265bis §5.6). `now` is used for
/// `Max-Age` and the lifetime cap; `request_url` for the default path.
fn parse_set_cookie(input: &str, request_url: &Url, now: SystemTime) -> Option<ParsedCookie> {
    // Step 1.
    if input.chars().any(is_forbidden_ctl) {
        return None;
    }
    // Step 2.
    let (name_value, mut unparsed) = match input.find(';') {
        Some(index) => (input.get(..index)?, input.get(index..)?),
        None => (input, ""),
    };
    // Step 3.
    let (name, value) = match name_value.find('=') {
        Some(index) => (name_value.get(..index)?, name_value.get(index + 1..)?),
        None => ("", name_value),
    };
    // Step 4.
    let name = name.trim_matches(is_wsp);
    let value = value.trim_matches(is_wsp);
    // Step 5.
    if name.len() + value.len() > MAX_NAME_VALUE_LEN {
        return None;
    }
    let latest_expiry = now.checked_add(MAX_COOKIE_AGE).unwrap_or(now);
    let mut attributes = Vec::new();
    // Attribute loop.
    while !unparsed.is_empty() {
        // Step 2: discard the ';'.
        let rest = unparsed.get(1..).unwrap_or("");
        // Step 3.
        let (cookie_av, remaining) = match rest.find(';') {
            Some(index) => (
                rest.get(..index).unwrap_or(""),
                rest.get(index..).unwrap_or(""),
            ),
            None => (rest, ""),
        };
        unparsed = remaining;
        // Step 4.
        let (attr_name, attr_value) = match cookie_av.find('=') {
            Some(index) => (
                cookie_av.get(..index).unwrap_or(""),
                cookie_av.get(index + 1..).unwrap_or(""),
            ),
            None => (cookie_av, ""),
        };
        // Step 5.
        let attr_name = attr_name.trim_matches(is_wsp);
        let attr_value = attr_value.trim_matches(is_wsp);
        // Step 6.
        if attr_value.len() > MAX_ATTRIBUTE_VALUE_LEN {
            continue;
        }
        // Step 7.
        if attr_name.eq_ignore_ascii_case("expires") {
            // §5.6.1.
            if let Some(expiry) = parse_cookie_date(attr_value) {
                let expiry = expiry.min(latest_expiry).max(UNIX_EPOCH);
                attributes.push(Attribute::Expires(expiry));
            }
        } else if attr_name.eq_ignore_ascii_case("max-age") {
            // §5.6.2.
            if let Some(expiry) = parse_max_age(attr_value, now, latest_expiry) {
                attributes.push(Attribute::MaxAge(expiry));
            }
        } else if attr_name.eq_ignore_ascii_case("domain") {
            // §5.6.3.
            let domain = attr_value.strip_prefix('.').unwrap_or(attr_value);
            attributes.push(Attribute::Domain(domain.to_ascii_lowercase()));
        } else if attr_name.eq_ignore_ascii_case("path") {
            // §5.6.4.
            let path = if attr_value.starts_with('/') {
                attr_value.to_string()
            } else {
                default_path(request_url)
            };
            attributes.push(Attribute::Path(path));
        } else if attr_name.eq_ignore_ascii_case("secure") {
            attributes.push(Attribute::Secure);
        } else if attr_name.eq_ignore_ascii_case("httponly") {
            attributes.push(Attribute::HttpOnly);
        } else if attr_name.eq_ignore_ascii_case("samesite") {
            // §5.6.7.
            let enforcement = if attr_value.eq_ignore_ascii_case("none") {
                SameSite::None
            } else if attr_value.eq_ignore_ascii_case("strict") {
                SameSite::Strict
            } else if attr_value.eq_ignore_ascii_case("lax") {
                SameSite::Lax
            } else {
                SameSite::Default
            };
            attributes.push(Attribute::SameSite(enforcement));
        }
    }
    Some(ParsedCookie {
        name: name.to_string(),
        value: value.to_string(),
        attributes,
    })
}

/// RFC 6265bis §5.6.2 Max-Age processing; returns the expiry time.
fn parse_max_age(value: &str, now: SystemTime, latest: SystemTime) -> Option<SystemTime> {
    let bytes = value.as_bytes();
    let (negative, digits) = match bytes.first()? {
        b'-' => (true, bytes.get(1..)?),
        _ => (false, bytes),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if negative {
        return Some(UNIX_EPOCH);
    }
    // Saturating base-10 conversion; anything beyond the cap is capped.
    let mut seconds: u64 = 0;
    for &digit in digits {
        seconds = seconds
            .saturating_mul(10)
            .saturating_add(u64::from(digit - b'0'));
    }
    if seconds == 0 {
        return Some(UNIX_EPOCH);
    }
    let seconds = seconds.min(MAX_COOKIE_AGE.as_secs());
    Some(
        now.checked_add(Duration::from_secs(seconds))
            .unwrap_or(latest)
            .min(latest),
    )
}

/// The context in which a cookie is received or retrieved.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CookieContext<'a> {
    /// The request URI (or document URL for the non-HTTP API).
    pub url: &'a Url,
    /// Whether this is the HTTP API (vs. `document.cookie`).
    pub http_api: bool,
    /// Whether the request is "same-site" (RFC 6265bis §5.2).
    pub same_site: bool,
    /// Whether the request navigates a top-level traversable.
    pub top_level_navigation: bool,
    /// Whether the request method is "safe" (RFC 9110 §9.2.1).
    pub safe_method: bool,
}

/// The storage key of a cookie domain or request host: its registrable
/// domain ("eTLD+1"), or the domain itself when it has none (public
/// suffixes such as `github.io` or `localhost`, and IP addresses, which
/// never go through the Public Suffix List). Every cookie that can
/// domain-match a host is stored under that host's key.
fn site_key(domain: &str) -> String {
    let is_ip = domain.starts_with('[') || domain.parse::<std::net::Ipv4Addr>().is_ok();
    if is_ip {
        return domain.to_string();
    }
    PublicSuffixList::global()
        .registrable_domain(domain)
        .unwrap_or_else(|| domain.to_string())
}

#[derive(Debug, Default)]
struct CookieStore {
    /// Cookies grouped by [`site_key`] of their domain.
    by_site: HashMap<String, Vec<Cookie>>,
    count: usize,
    next_seq: u64,
}

impl CookieStore {
    fn purge_expired(&mut self, now: SystemTime) {
        let mut removed = 0;
        self.by_site.retain(|_, list| {
            let before = list.len();
            list.retain(|c| !c.is_expired(now));
            removed += before - list.len();
            !list.is_empty()
        });
        self.count = self.count.saturating_sub(removed);
    }

    /// RFC 6265bis §5.7 "remove excess cookies" for one site, in the
    /// mandated priority order (expired, then non-secure, then all, each
    /// least-recently-accessed first).
    fn enforce_site_limit(&mut self, key: &str, now: SystemTime) {
        let Some(list) = self.by_site.get_mut(key) else {
            return;
        };
        if list.len() <= PER_DOMAIN_LIMIT {
            return;
        }
        let before = list.len();
        list.retain(|c| !c.is_expired(now));
        if list.len() > PER_DOMAIN_LIMIT {
            let excess = list.len() - PER_DOMAIN_PURGE_TARGET;
            list.sort_by_key(|c| (c.secure_only, c.last_access_time, c.creation_seq));
            list.drain(..excess.min(list.len()));
        }
        let removed = before - list.len();
        self.count = self.count.saturating_sub(removed);
    }

    fn enforce_total_limit(&mut self, now: SystemTime) {
        if self.count <= TOTAL_LIMIT {
            return;
        }
        self.purge_expired(now);
        if self.count <= TOTAL_LIMIT {
            return;
        }
        let excess = self.count - TOTAL_PURGE_TARGET;
        let mut all: Vec<(SystemTime, u64, String)> = self
            .by_site
            .iter()
            .flat_map(|(key, list)| {
                list.iter()
                    .map(|c| (c.last_access_time, c.creation_seq, key.clone()))
            })
            .collect();
        all.sort();
        for (_, seq, key) in all.into_iter().take(excess) {
            if let Some(list) = self.by_site.get_mut(&key) {
                let before = list.len();
                list.retain(|c| c.creation_seq != seq);
                self.count = self.count.saturating_sub(before - list.len());
                if list.is_empty() {
                    self.by_site.remove(&key);
                }
            }
        }
    }

    /// The storage model (RFC 6265bis §5.7) for one received cookie.
    /// Returns whether the cookie was stored.
    fn receive(&mut self, parsed: ParsedCookie, ctx: &CookieContext<'_>, now: SystemTime) -> bool {
        let ParsedCookie {
            name,
            value,
            attributes,
        } = parsed;
        // Step 2.
        if name.is_empty() && value.is_empty() {
            return false;
        }
        // Step 3.
        if name.chars().any(is_forbidden_ctl) || value.chars().any(is_forbidden_ctl) {
            return false;
        }
        // Step 4.
        if name.len() + value.len() > MAX_NAME_VALUE_LEN {
            return false;
        }
        // Step 6: expiry from the last Max-Age, else the last Expires.
        let max_age = attributes.iter().rev().find_map(|a| match a {
            Attribute::MaxAge(t) => Some(*t),
            _ => None,
        });
        let expires = attributes.iter().rev().find_map(|a| match a {
            Attribute::Expires(t) => Some(*t),
            _ => None,
        });
        let expiry = max_age.or(expires);
        let persistent = expiry.is_some();
        // Step 7: the last Domain attribute of at most 1024 octets.
        let mut domain_attribute = attributes
            .iter()
            .rev()
            .find_map(|a| match a {
                Attribute::Domain(d) if d.len() <= MAX_ATTRIBUTE_VALUE_LEN => Some(d.clone()),
                _ => None,
            })
            .unwrap_or_default();
        // Step 8: CHAR is %x01-7F.
        if domain_attribute.chars().any(|c| c == '\0' || !c.is_ascii()) {
            return false;
        }
        let Some((request_host, host_is_name)) = canonical_host(ctx.url) else {
            return false;
        };
        // Step 9: reject public suffixes.
        if !domain_attribute.is_empty()
            && PublicSuffixList::global().is_public_suffix(&domain_attribute)
        {
            if domain_attribute == request_host {
                domain_attribute.clear();
            } else {
                return false;
            }
        }
        // Step 10.
        let (host_only, domain) = if domain_attribute.is_empty() {
            (true, request_host)
        } else {
            if !domain_matches(&request_host, &domain_attribute, host_is_name) {
                return false;
            }
            (false, domain_attribute)
        };
        // Step 11.
        let path_attribute = attributes.iter().rev().find_map(|a| match a {
            Attribute::Path(p) if p.len() <= MAX_ATTRIBUTE_VALUE_LEN => Some(p.clone()),
            _ => None,
        });
        let has_path_attribute = path_attribute.is_some();
        let path = path_attribute.unwrap_or_else(|| default_path(ctx.url));
        // Steps 12-13.
        let secure_only = attributes.contains(&Attribute::Secure);
        let secure_request = is_secure_url(ctx.url);
        if secure_only && !secure_request {
            return false;
        }
        // Steps 14-15.
        let http_only = attributes.contains(&Attribute::HttpOnly);
        if !ctx.http_api && http_only {
            return false;
        }
        // Step 16: a non-secure cookie may not shadow a secure one.
        if !secure_only && !secure_request {
            let shadows = self.by_site.values().flatten().any(|existing| {
                existing.name == name
                    && existing.secure_only
                    && (domain_matches(&existing.domain, &domain, true)
                        || domain_matches(&domain, &existing.domain, true))
                    && path_matches(&path, &existing.path)
            });
            if shadows {
                return false;
            }
        }
        // Step 17.
        let same_site = attributes
            .iter()
            .rev()
            .find_map(|a| match a {
                Attribute::SameSite(s) if *s != SameSite::Default => Some(*s),
                _ => None,
            })
            .unwrap_or(SameSite::Default);
        // Step 18.
        if same_site != SameSite::None
            && !ctx.same_site
            && !(ctx.http_api && ctx.top_level_navigation)
        {
            return false;
        }
        // Step 19.
        if same_site == SameSite::None && !secure_only {
            return false;
        }
        // Steps 20-21: prefixes (case-insensitive, §5.4).
        if starts_with_ignore_case(&name, "__Secure-") && !secure_only {
            return false;
        }
        if starts_with_ignore_case(&name, "__Host-")
            && !(secure_only && host_only && has_path_attribute && path == "/")
        {
            return false;
        }
        // Step 22.
        if name.is_empty()
            && (starts_with_ignore_case(&value, "__Secure-")
                || starts_with_ignore_case(&value, "__Host-"))
        {
            return false;
        }
        let mut cookie = Cookie {
            name,
            value,
            domain: domain.clone(),
            path,
            expiry: if persistent { expiry } else { None },
            creation_time: now,
            last_access_time: now,
            persistent,
            host_only,
            secure_only,
            http_only,
            same_site,
            creation_seq: self.next_seq,
        };
        self.next_seq += 1;
        // Step 23: replace an identical cookie (same name, domain,
        // host-only flag and path), keeping its creation time.
        let key = site_key(&domain);
        let list = self.by_site.entry(key.clone()).or_default();
        if let Some(index) = list.iter().position(|old| {
            old.name == cookie.name
                && old.domain == cookie.domain
                && old.host_only == cookie.host_only
                && old.path == cookie.path
        }) {
            let Some(old) = list.get(index) else {
                return false;
            };
            if !ctx.http_api && old.http_only {
                return false;
            }
            cookie.creation_time = old.creation_time;
            cookie.creation_seq = old.creation_seq;
            list.remove(index);
            self.count = self.count.saturating_sub(1);
        }
        // Step 24. An already-expired cookie is the deletion idiom: it is
        // evicted immediately rather than inserted.
        let stored = !cookie.is_expired(now);
        if stored {
            list.push(cookie);
            self.count += 1;
        }
        if list.is_empty() {
            self.by_site.remove(&key);
        }
        self.enforce_site_limit(&key, now);
        self.enforce_total_limit(now);
        stored
    }

    /// The retrieval algorithm (RFC 6265bis §5.8.3). Returns the matching
    /// cookies in the recommended order and updates their access time.
    fn retrieve(&mut self, ctx: &CookieContext<'_>, now: SystemTime) -> Vec<Cookie> {
        let Some((host, host_is_name)) = canonical_host(ctx.url) else {
            return Vec::new();
        };
        let secure = is_secure_url(ctx.url);
        let path = ctx.url.path();
        // Every cookie that can domain-match the host lives under the
        // host's site key. (A cookie whose domain sits above a private
        // public suffix, e.g. `amazonaws.com` for `x.s3.amazonaws.com`, is
        // not sent below that suffix, as in Chromium.)
        let mut matched: Vec<Cookie> = Vec::new();
        if let Some(list) = self.by_site.get_mut(&site_key(&host)) {
            for cookie in list.iter_mut() {
                if cookie.is_expired(now) {
                    continue;
                }
                let domain_ok = if cookie.host_only {
                    host == cookie.domain
                } else {
                    domain_matches(&host, &cookie.domain, host_is_name)
                };
                if !domain_ok || !path_matches(path, &cookie.path) {
                    continue;
                }
                if cookie.secure_only && !secure {
                    continue;
                }
                if cookie.http_only && !ctx.http_api {
                    continue;
                }
                if cookie.same_site != SameSite::None && !ctx.same_site {
                    let lax_allowed = ctx.http_api
                        && matches!(cookie.same_site, SameSite::Lax | SameSite::Default)
                        && ctx.safe_method
                        && ctx.top_level_navigation;
                    if !lax_allowed {
                        continue;
                    }
                }
                cookie.last_access_time = now;
                matched.push(cookie.clone());
            }
        }
        // Step 4: longer paths first, then earlier creation.
        matched.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then(a.creation_time.cmp(&b.creation_time))
                .then(a.creation_seq.cmp(&b.creation_seq))
        });
        matched
    }
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Serializes cookies into a cookie-string (RFC 6265bis §5.8.3 step 6).
fn serialize(cookies: &[Cookie]) -> String {
    let mut out = String::new();
    for (i, cookie) in cookies.iter().enumerate() {
        if i > 0 {
            out.push_str("; ");
        }
        if !cookie.name.is_empty() {
            out.push_str(&cookie.name);
            out.push('=');
        }
        out.push_str(&cookie.value);
    }
    out
}

/// The browser's cookie store. Thread-safe; shared by the network stack
/// and the engine (`document.cookie`).
#[derive(Debug)]
pub struct CookieJar {
    store: Mutex<CookieStore>,
    clock: Arc<dyn Clock>,
    block_third_party: AtomicBool,
}

impl CookieJar {
    /// An empty jar using `clock` for expiry decisions.
    pub fn new(clock: Arc<dyn Clock>, block_third_party_cookies: bool) -> Self {
        Self {
            store: Mutex::new(CookieStore::default()),
            clock,
            block_third_party: AtomicBool::new(block_third_party_cookies),
        }
    }

    /// Whether third-party cookies are blocked.
    pub fn blocks_third_party_cookies(&self) -> bool {
        self.block_third_party.load(Ordering::Relaxed)
    }

    /// Enables or disables third-party cookie blocking at runtime.
    pub fn set_block_third_party_cookies(&self, block: bool) {
        self.block_third_party.store(block, Ordering::Relaxed);
    }

    /// Whether a request to `url` made for `top_level_site` is third-party
    /// and therefore cookie-less under the current policy.
    pub(crate) fn is_blocked_third_party(&self, url: &Url, top_level_site: Option<&Site>) -> bool {
        self.blocks_third_party_cookies()
            && top_level_site
                .is_some_and(|top| !top.is_schemelessly_same_site(&Site::from_url(url)))
    }

    /// Processes the `Set-Cookie` header values of a response.
    pub(crate) fn store_from_response<'a>(
        &self,
        ctx: &CookieContext<'_>,
        set_cookie_values: impl Iterator<Item = &'a [u8]>,
    ) -> usize {
        let now = self.clock.now();
        let mut store = lock(&self.store);
        let mut stored = 0;
        for raw in set_cookie_values {
            // Cookies are octet strings; values that are not UTF-8 are
            // ignored rather than altered.
            let Ok(text) = std::str::from_utf8(raw) else {
                tracing::debug!("ignoring non-UTF-8 Set-Cookie value");
                continue;
            };
            if let Some(parsed) = parse_set_cookie(text, ctx.url, now)
                && store.receive(parsed, ctx, now)
            {
                stored += 1;
            }
        }
        stored
    }

    /// The `Cookie` header value for an HTTP request, if any cookies match.
    pub(crate) fn cookie_header(&self, ctx: &CookieContext<'_>) -> Option<String> {
        let now = self.clock.now();
        let cookies = lock(&self.store).retrieve(ctx, now);
        if cookies.is_empty() {
            None
        } else {
            Some(serialize(&cookies))
        }
    }

    /// `document.cookie` getter (RFC 6265bis §5.8.2): non-HttpOnly cookies
    /// for `document_url`. `top_level_site` is the site of the top-level
    /// document (`None` when the document is top-level itself).
    pub fn document_cookie(&self, document_url: &Url, top_level_site: Option<&Site>) -> String {
        if !matches!(document_url.scheme(), "http" | "https") {
            return String::new();
        }
        if self.is_blocked_third_party(document_url, top_level_site) {
            return String::new();
        }
        let same_site = top_level_site.is_none_or(|top| top.is_same_site_url(document_url));
        let ctx = CookieContext {
            url: document_url,
            http_api: false,
            same_site,
            top_level_navigation: false,
            safe_method: true,
        };
        let now = self.clock.now();
        serialize(&lock(&self.store).retrieve(&ctx, now))
    }

    /// `document.cookie` setter: stores `cookie_string` as received from a
    /// non-HTTP API. Returns whether a cookie was stored.
    pub fn set_document_cookie(
        &self,
        document_url: &Url,
        top_level_site: Option<&Site>,
        cookie_string: &str,
    ) -> bool {
        if !matches!(document_url.scheme(), "http" | "https")
            || cookie_string.len() > MAX_DOCUMENT_COOKIE_STRING_LEN
        {
            return false;
        }
        if self.is_blocked_third_party(document_url, top_level_site) {
            return false;
        }
        let same_site = top_level_site.is_none_or(|top| top.is_same_site_url(document_url));
        let ctx = CookieContext {
            url: document_url,
            http_api: false,
            same_site,
            top_level_navigation: false,
            safe_method: true,
        };
        let now = self.clock.now();
        let Some(parsed) = parse_set_cookie(cookie_string, document_url, now) else {
            return false;
        };
        lock(&self.store).receive(parsed, &ctx, now)
    }

    /// Every stored, unexpired cookie (for a settings UI or persistence),
    /// sorted by domain, path and name.
    pub fn all_cookies(&self) -> Vec<Cookie> {
        let now = self.clock.now();
        let mut store = lock(&self.store);
        store.purge_expired(now);
        let mut all: Vec<Cookie> = store.by_site.values().flatten().cloned().collect();
        all.sort_by(|a, b| {
            (a.domain.as_str(), a.path.as_str(), a.name.as_str()).cmp(&(
                b.domain.as_str(),
                b.path.as_str(),
                b.name.as_str(),
            ))
        });
        all
    }

    /// The cookies an HTTP request to `url` could carry, ignoring SameSite
    /// (for devtools and page-info UI). Does not update access times.
    pub fn cookies_for_url(&self, url: &Url) -> Vec<Cookie> {
        let now = self.clock.now();
        let ctx = CookieContext {
            url,
            http_api: true,
            same_site: true,
            top_level_navigation: true,
            safe_method: true,
        };
        let mut store = lock(&self.store);
        // Retrieval updates access times; restore them afterwards (only the
        // host's site can be touched).
        let key = canonical_host(url).map(|(host, _)| site_key(&host));
        let snapshot: Vec<(u64, SystemTime)> = key
            .as_ref()
            .and_then(|k| store.by_site.get(k))
            .map(|list| {
                list.iter()
                    .map(|c| (c.creation_seq, c.last_access_time))
                    .collect()
            })
            .unwrap_or_default();
        let cookies = store.retrieve(&ctx, now);
        if let Some(list) = key.as_ref().and_then(|k| store.by_site.get_mut(k)) {
            for (seq, time) in snapshot {
                if let Some(cookie) = list.iter_mut().find(|c| c.creation_seq == seq) {
                    cookie.last_access_time = time;
                }
            }
        }
        cookies
    }

    /// Number of stored cookies (including any not yet purged as expired).
    pub fn len(&self) -> usize {
        lock(&self.store).count
    }

    /// Whether the jar is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Removes every cookie.
    pub fn clear(&self) {
        let mut store = lock(&self.store);
        store.by_site.clear();
        store.count = 0;
    }

    /// Removes every cookie belonging to `site`: a registrable domain or
    /// host such as `example.com` (a `Site` display string or URL is also
    /// accepted). Returns how many were removed.
    pub fn clear_site(&self, site: &str) -> usize {
        let host = Site::parse(site)
            .and_then(|s| s.host().map(str::to_string))
            .unwrap_or_else(|| site.trim_start_matches('.').to_ascii_lowercase());
        let bare_host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let mut store = lock(&self.store);
        let mut removed = 0;
        store.by_site.retain(|key, list| {
            let key_belongs = *key == host;
            let before = list.len();
            list.retain(|cookie| {
                let domain = cookie.domain.as_str();
                let belongs = key_belongs
                    || domain_matches(domain, &host, true)
                    || domain.trim_start_matches('[').trim_end_matches(']') == bare_host;
                !belongs
            });
            removed += before - list.len();
            !list.is_empty()
        });
        store.count = store.count.saturating_sub(removed);
        removed
    }

    /// Removes one cookie identified by domain, path and name.
    pub fn remove(&self, domain: &str, path: &str, name: &str) -> bool {
        let key = site_key(domain);
        let mut store = lock(&self.store);
        let mut removed = 0;
        if let Some(list) = store.by_site.get_mut(&key) {
            let before = list.len();
            list.retain(|c| !(c.domain == domain && c.path == path && c.name == name));
            removed = before - list.len();
            if list.is_empty() {
                store.by_site.remove(&key);
            }
        }
        // Both a host-only and a domain cookie may match.
        store.count = store.count.saturating_sub(removed);
        removed > 0
    }

    /// Ends the session: removes all non-persistent cookies (§5.7).
    pub fn end_session(&self) {
        let mut store = lock(&self.store);
        let mut removed = 0;
        store.by_site.retain(|_, list| {
            let before = list.len();
            list.retain(|c| c.persistent);
            removed += before - list.len();
            !list.is_empty()
        });
        store.count = store.count.saturating_sub(removed);
    }

    /// Restores cookies loaded from persistent storage. Expired cookies
    /// and cookies whose `(domain, host-only, path, name)` already exists
    /// are skipped. Returns how many were restored.
    pub fn restore(&self, cookies: impl IntoIterator<Item = Cookie>) -> usize {
        let now = self.clock.now();
        let mut store = lock(&self.store);
        let mut restored = 0;
        let mut cookies: Vec<Cookie> = cookies.into_iter().collect();
        cookies.sort_by_key(|c| c.creation_time);
        let psl = PublicSuffixList::global();
        for mut cookie in cookies {
            if cookie.is_expired(now) || cookie.domain.is_empty() {
                continue;
            }
            // Persisted data is not trusted to have passed §5.7 step 9.
            if !cookie.host_only && psl.is_public_suffix(&cookie.domain) {
                continue;
            }
            cookie.creation_seq = store.next_seq;
            store.next_seq += 1;
            let key = site_key(&cookie.domain);
            let list = store.by_site.entry(key.clone()).or_default();
            if list.iter().any(|c| {
                c.name == cookie.name
                    && c.domain == cookie.domain
                    && c.host_only == cookie.host_only
                    && c.path == cookie.path
            }) {
                continue;
            }
            list.push(cookie);
            store.count += 1;
            restored += 1;
            store.enforce_site_limit(&key, now);
        }
        store.enforce_total_limit(now);
        restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn start() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn new_jar() -> (CookieJar, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::new(start()));
        (CookieJar::new(clock.clone(), true), clock)
    }

    fn http_ctx(url: &Url) -> CookieContext<'_> {
        CookieContext {
            url,
            http_api: true,
            same_site: true,
            top_level_navigation: true,
            safe_method: true,
        }
    }

    fn set(jar: &CookieJar, at: &str, header: &str) -> usize {
        let u = url(at);
        jar.store_from_response(&http_ctx(&u), std::iter::once(header.as_bytes()))
    }

    fn get(jar: &CookieJar, at: &str) -> Option<String> {
        let u = url(at);
        jar.cookie_header(&http_ctx(&u))
    }

    #[test]
    fn parse_name_value_and_attributes() {
        let u = url("https://example.com/a/b/c");
        let now = start();
        let p = parse_set_cookie(
            " sid = abc def ; Path=/x; Secure; HttpOnly; SameSite=Strict",
            &u,
            now,
        )
        .unwrap();
        assert_eq!(p.name, "sid");
        assert_eq!(p.value, "abc def");
        assert!(p.attributes.contains(&Attribute::Path("/x".into())));
        assert!(p.attributes.contains(&Attribute::Secure));
        assert!(p.attributes.contains(&Attribute::HttpOnly));
        assert!(
            p.attributes
                .contains(&Attribute::SameSite(SameSite::Strict))
        );
        // No '=' means an empty name.
        let p = parse_set_cookie("justvalue", &u, now).unwrap();
        assert_eq!((p.name.as_str(), p.value.as_str()), ("", "justvalue"));
        // CTLs abort.
        assert!(parse_set_cookie("a=b\u{1}", &u, now).is_none());
        // Oversized.
        assert!(parse_set_cookie(&format!("a={}", "x".repeat(4096)), &u, now).is_none());
        // Invalid path falls back to the default path.
        let p = parse_set_cookie("a=b; Path=relative", &u, now).unwrap();
        assert!(p.attributes.contains(&Attribute::Path("/a/b".into())));
    }

    #[test]
    fn default_paths() {
        assert_eq!(default_path(&url("https://e.com/")), "/");
        assert_eq!(default_path(&url("https://e.com/a")), "/");
        assert_eq!(default_path(&url("https://e.com/a/")), "/a");
        assert_eq!(default_path(&url("https://e.com/a/b/c?q")), "/a/b");
    }

    #[test]
    fn path_and_domain_matching() {
        assert!(path_matches("/a/b", "/a"));
        assert!(path_matches("/a/b", "/a/"));
        assert!(path_matches("/a", "/a"));
        assert!(!path_matches("/ab", "/a"));
        assert!(!path_matches("/", "/a"));
        assert!(domain_matches("www.example.com", "example.com", true));
        assert!(!domain_matches("wwwexample.com", "example.com", true));
        assert!(!domain_matches("1.2.3.4", "2.3.4", false));
    }

    #[test]
    fn max_age_and_expires() {
        let (jar, clock) = new_jar();
        assert_eq!(set(&jar, "https://example.com/", "a=1; Max-Age=60"), 1);
        assert_eq!(
            set(
                &jar,
                "https://example.com/",
                "b=2; Expires=Wed, 01 Jan 2200 00:00:00 GMT"
            ),
            1
        );
        assert_eq!(set(&jar, "https://example.com/", "c=3"), 1);
        let all = jar.all_cookies();
        let b = all.iter().find(|c| c.name == "b").unwrap();
        // Capped at 400 days.
        assert_eq!(b.expiry, Some(start() + MAX_COOKIE_AGE));
        assert!(all.iter().find(|c| c.name == "c").unwrap().expiry.is_none());
        assert_eq!(
            get(&jar, "https://example.com/").as_deref(),
            Some("a=1; b=2; c=3")
        );
        clock.advance(Duration::from_secs(61));
        assert_eq!(
            get(&jar, "https://example.com/").as_deref(),
            Some("b=2; c=3")
        );
        // Max-Age wins over Expires regardless of order.
        set(
            &jar,
            "https://example.com/",
            "d=4; Max-Age=0; Expires=Wed, 01 Jan 2200 00:00:00 GMT",
        );
        assert_eq!(
            get(&jar, "https://example.com/").as_deref(),
            Some("b=2; c=3")
        );
        // Deleting via an expired date.
        set(
            &jar,
            "https://example.com/",
            "b=; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        );
        assert_eq!(get(&jar, "https://example.com/").as_deref(), Some("c=3"));
        // Invalid Max-Age is ignored.
        set(&jar, "https://example.com/", "e=5; Max-Age=12x");
        assert!(
            jar.all_cookies()
                .iter()
                .any(|c| c.name == "e" && !c.persistent)
        );
    }

    #[test]
    fn domain_attribute_rules() {
        let (jar, _) = new_jar();
        assert_eq!(
            set(&jar, "https://www.example.com/", "a=1; Domain=.Example.COM"),
            1
        );
        assert_eq!(
            get(&jar, "https://api.example.com/").as_deref(),
            Some("a=1")
        );
        assert_eq!(get(&jar, "https://example.com/").as_deref(), Some("a=1"));
        // Not a domain-match.
        assert_eq!(
            set(&jar, "https://www.example.com/", "b=1; Domain=other.com"),
            0
        );
        // Public suffix rejected.
        assert_eq!(
            set(&jar, "https://www.example.co.uk/", "c=1; Domain=co.uk"),
            0
        );
        // Public suffix equal to the host becomes host-only.
        assert_eq!(set(&jar, "https://github.io/", "d=1; Domain=github.io"), 1);
        assert_eq!(get(&jar, "https://user.github.io/"), None);
        // Non-ASCII domain attribute aborts.
        assert_eq!(
            set(&jar, "https://www.example.com/", "e=1; Domain=exämple.com"),
            0
        );
        // Host-only cookies stay on their host.
        set(&jar, "https://www.example.com/", "h=1");
        assert_eq!(
            get(&jar, "https://api.example.com/").as_deref(),
            Some("a=1")
        );
    }

    #[test]
    fn secure_and_http_only() {
        let (jar, _) = new_jar();
        assert_eq!(set(&jar, "http://example.com/", "s=1; Secure"), 0);
        assert_eq!(set(&jar, "https://example.com/", "s=1; Secure"), 1);
        assert_eq!(get(&jar, "http://example.com/"), None);
        assert_eq!(get(&jar, "https://example.com/").as_deref(), Some("s=1"));
        // Loopback counts as secure.
        assert_eq!(set(&jar, "http://localhost:8080/", "l=1; Secure"), 1);
        // A non-secure cookie cannot shadow a secure one from http.
        assert_eq!(set(&jar, "http://example.com/", "s=2"), 0);
        // HttpOnly hidden from document.cookie and not settable from it.
        set(&jar, "https://example.com/", "h=1; HttpOnly");
        let doc = url("https://example.com/");
        assert_eq!(jar.document_cookie(&doc, None), "s=1");
        assert!(!jar.set_document_cookie(&doc, None, "x=1; HttpOnly"));
        assert!(!jar.set_document_cookie(&doc, None, "h=2"));
        assert!(jar.set_document_cookie(&doc, None, "js=1"));
        assert_eq!(jar.document_cookie(&doc, None), "s=1; js=1");
    }

    #[test]
    fn prefixes() {
        let (jar, _) = new_jar();
        assert_eq!(set(&jar, "https://example.com/", "__Secure-a=1"), 0);
        assert_eq!(set(&jar, "https://example.com/", "__SECURE-a=1; Secure"), 1);
        assert_eq!(set(&jar, "https://example.com/", "__Host-b=1; Secure"), 0);
        assert_eq!(
            set(
                &jar,
                "https://example.com/",
                "__Host-b=1; Secure; Path=/; Domain=example.com"
            ),
            0
        );
        assert_eq!(
            set(&jar, "https://example.com/", "__host-b=1; Secure; Path=/"),
            1
        );
        assert_eq!(
            set(&jar, "https://example.com/", "__Host-c=1; Secure; Path=/x"),
            0
        );
        assert_eq!(set(&jar, "https://example.com/", "=__Secure-x"), 0);
    }

    #[test]
    fn same_site_enforcement() {
        let (jar, _) = new_jar();
        set(&jar, "https://example.com/", "strict=1; SameSite=Strict");
        set(&jar, "https://example.com/", "lax=1; SameSite=Lax");
        set(&jar, "https://example.com/", "default=1");
        set(
            &jar,
            "https://example.com/",
            "none=1; SameSite=None; Secure",
        );
        assert_eq!(
            set(
                &jar,
                "https://example.com/",
                "insecure_none=1; SameSite=None"
            ),
            0
        );
        let u = url("https://example.com/");
        let cross_sub = CookieContext {
            url: &u,
            http_api: true,
            same_site: false,
            top_level_navigation: false,
            safe_method: true,
        };
        assert_eq!(jar.cookie_header(&cross_sub).as_deref(), Some("none=1"));
        let cross_nav = CookieContext {
            top_level_navigation: true,
            ..cross_sub
        };
        assert_eq!(
            jar.cookie_header(&cross_nav).as_deref(),
            Some("lax=1; default=1; none=1")
        );
        let cross_post_nav = CookieContext {
            safe_method: false,
            ..cross_nav
        };
        assert_eq!(
            jar.cookie_header(&cross_post_nav).as_deref(),
            Some("none=1")
        );
        // Cross-site subresource responses may only set SameSite=None.
        let stored = jar.store_from_response(
            &cross_sub,
            [b"x=1".as_slice(), b"y=1; SameSite=None; Secure".as_slice()].into_iter(),
        );
        assert_eq!(stored, 1);
        // Cross-site top-level navigations may set any cookie.
        assert_eq!(
            jar.store_from_response(
                &cross_nav,
                std::iter::once(b"z=1; SameSite=Strict".as_slice())
            ),
            1
        );
    }

    #[test]
    fn ordering_and_replacement() {
        let (jar, clock) = new_jar();
        set(&jar, "https://example.com/a/b", "short=1; Path=/");
        clock.advance(Duration::from_secs(1));
        set(&jar, "https://example.com/a/b", "long=1; Path=/a/b");
        set(&jar, "https://example.com/a/b", "mid=1; Path=/a");
        set(&jar, "https://example.com/a/b", "early=1; Path=/a");
        assert_eq!(
            get(&jar, "https://example.com/a/b/c").as_deref(),
            Some("long=1; mid=1; early=1; short=1")
        );
        // Replacement keeps the creation time (and thus the order).
        clock.advance(Duration::from_secs(5));
        set(&jar, "https://example.com/", "mid=2; Path=/a");
        assert_eq!(
            get(&jar, "https://example.com/a/b/c").as_deref(),
            Some("long=1; mid=2; early=1; short=1")
        );
        assert_eq!(jar.len(), 4);
    }

    #[test]
    fn eviction_limits() {
        let (jar, clock) = new_jar();
        for i in 0..(PER_DOMAIN_LIMIT + 1) {
            clock.advance(Duration::from_secs(1));
            set(&jar, "https://example.com/", &format!("c{i}=1"));
        }
        // Evicted down to the purge target, oldest first.
        assert_eq!(jar.len(), PER_DOMAIN_PURGE_TARGET);
        let names: Vec<String> = jar.all_cookies().into_iter().map(|c| c.name).collect();
        assert!(!names.contains(&"c0".to_string()));
        assert!(names.contains(&format!("c{PER_DOMAIN_LIMIT}")));

        // Non-secure cookies are evicted before secure ones.
        let (jar, clock) = new_jar();
        set(&jar, "https://secure.example/", "keep=1; Secure");
        for i in 0..PER_DOMAIN_LIMIT {
            clock.advance(Duration::from_secs(1));
            set(&jar, "https://secure.example/", &format!("n{i}=1"));
        }
        assert!(jar.all_cookies().iter().any(|c| c.name == "keep"));

        // Total limit across domains.
        let (jar, _) = new_jar();
        for d in 0..(TOTAL_LIMIT / 100 + 1) {
            for i in 0..100 {
                set(&jar, &format!("https://d{d}.example/"), &format!("c{i}=1"));
            }
        }
        assert!(jar.len() <= TOTAL_LIMIT);
    }

    #[test]
    fn third_party_and_clear() {
        let (jar, _) = new_jar();
        let u = url("https://tracker.example/");
        let top = Site::parse("https://news.example").unwrap();
        assert!(jar.is_blocked_third_party(&u, Some(&top)));
        assert!(!jar.is_blocked_third_party(&u, None));
        let same = Site::parse("http://www.tracker.example").unwrap();
        assert!(!jar.is_blocked_third_party(&u, Some(&same)));
        jar.set_block_third_party_cookies(false);
        assert!(!jar.is_blocked_third_party(&u, Some(&top)));

        set(&jar, "https://a.example.com/", "x=1; Domain=example.com");
        set(&jar, "https://b.example.com/", "y=1");
        set(&jar, "https://other.org/", "z=1");
        assert_eq!(jar.clear_site("example.com"), 2);
        assert_eq!(jar.len(), 1);
        assert!(jar.remove("other.org", "/", "z"));
        assert!(jar.is_empty());
        set(&jar, "https://other.org/", "s=1");
        set(&jar, "https://other.org/", "p=1; Max-Age=100");
        jar.end_session();
        assert_eq!(jar.all_cookies().len(), 1);
        let saved = jar.all_cookies();
        jar.clear();
        assert_eq!(jar.restore(saved), 1);
        assert_eq!(get(&jar, "https://other.org/").as_deref(), Some("p=1"));
    }

    #[test]
    fn ip_hosts() {
        let (jar, _) = new_jar();
        assert_eq!(set(&jar, "http://127.0.0.1:8000/", "a=1"), 1);
        assert_eq!(set(&jar, "http://127.0.0.1:8000/", "b=1; Domain=0.0.1"), 0);
        assert_eq!(get(&jar, "http://127.0.0.1:9000/").as_deref(), Some("a=1"));
        assert_eq!(set(&jar, "http://[::1]/", "v6=1"), 1);
        assert_eq!(get(&jar, "http://[::1]/x").as_deref(), Some("v6=1"));
    }

    #[test]
    fn public_suffix_and_unrelated_domains_are_refused() {
        let (jar, _) = new_jar();
        for (at, header) in [
            ("https://www.example.com/", "a=1; Domain=com"),
            ("https://www.example.com/", "a=1; Domain=.com"),
            ("https://www.example.co.uk/", "a=1; Domain=co.uk"),
            ("https://evil.github.io/", "a=1; Domain=github.io"),
            (
                "https://bucket.s3.amazonaws.com/",
                "a=1; Domain=s3.amazonaws.com",
            ),
            ("https://www.example.com/", "a=1; Domain=ample.com"),
            (
                "https://www.example.com/",
                "a=1; Domain=www.example.com.evil.com",
            ),
            ("https://example.com.evil.com/", "a=1; Domain=example.com"),
            ("https://www.example.com/", "a=1; Domain=example.com."),
            (
                "https://www.example.com/",
                "a=1; Domain=sub.www.example.com",
            ),
            ("https://127.0.0.1/", "a=1; Domain=0.0.1"),
            ("https://127.0.0.1/", "a=1; Domain=1"),
            ("https://localhost/", "a=1; Domain=localhost.evil"),
            ("https://foo.localhost/", "a=1; Domain=localhost"),
        ] {
            assert_eq!(set(&jar, at, header), 0, "{at} {header}");
        }
        assert!(jar.is_empty());
        // The last Domain attribute wins, so a harmless one cannot smuggle
        // a public suffix past the check.
        assert_eq!(
            set(
                &jar,
                "https://www.example.com/",
                "b=1; Domain=example.com; Domain=com"
            ),
            0
        );
        assert_eq!(
            set(
                &jar,
                "https://www.example.com/",
                "b=1; Domain=com; Domain=example.com"
            ),
            1
        );
    }

    #[test]
    fn prefix_bypass_attempts() {
        let (jar, _) = new_jar();
        for header in [
            "__Host-a=1; Secure; Path=/; Domain=example.com",
            "__Host-a=1; Secure; Path=/; Domain=.example.com",
            "__Host-a=1; Secure",
            "__Host-a=1; Path=/",
            "__Host-a=1; Secure; Path=/x",
            "__Host-a=1; Secure; Path=/; Path=/x",
            "__HOST-a=1; Path=/",
            " __Host-a = 1 ; Path=/",
            "__Secure-a=1",
            "__secure-a=1; SameSite=None",
            // Name-less cookies whose value looks prefixed (§5.7 step 22).
            "=__Host-a=1; Secure; Path=/",
            "__Host-a; Secure; Path=/",
            "__Secure-a",
        ] {
            assert_eq!(set(&jar, "https://example.com/", header), 0, "{header}");
        }
        // From a non-secure origin even a correctly-formed one fails.
        assert_eq!(set(&jar, "http://example.com/", "__Secure-a=1; Secure"), 0);
        assert_eq!(
            set(&jar, "http://example.com/", "__Host-a=1; Secure; Path=/"),
            0
        );
        assert!(jar.is_empty());
        assert_eq!(
            set(
                &jar,
                "https://example.com/",
                "__Host-a=1; Secure; Path=/x; Path=/"
            ),
            1
        );
        // document.cookie obeys the same rules.
        let doc = url("https://example.com/");
        assert!(!jar.set_document_cookie(&doc, None, "__Host-b=1; Path=/"));
        assert!(jar.set_document_cookie(&doc, None, "__Host-b=1; Secure; Path=/"));
    }

    #[test]
    fn non_secure_origins_leave_secure_cookies_alone() {
        let (jar, _) = new_jar();
        assert_eq!(
            set(
                &jar,
                "https://example.com/",
                "sid=good; Secure; Domain=example.com"
            ),
            1
        );
        for (at, header) in [
            ("http://example.com/", "sid=evil"),
            ("http://example.com/", "sid=evil; Path=/sub"),
            ("http://www.example.com/", "sid=evil"),
            ("http://www.example.com/", "sid=evil; Domain=example.com"),
            // Deletion attempts are also refused.
            ("http://example.com/", "sid=; Max-Age=0"),
            (
                "http://example.com/",
                "sid=; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            ),
        ] {
            assert_eq!(set(&jar, at, header), 0, "{at} {header}");
        }
        let doc = url("http://example.com/");
        assert!(!jar.set_document_cookie(&doc, None, "sid=evil"));
        assert_eq!(
            get(&jar, "https://example.com/").as_deref(),
            Some("sid=good")
        );
        // Other names, and secure origins, are unaffected.
        assert_eq!(set(&jar, "http://example.com/", "other=1"), 1);
        assert_eq!(
            set(&jar, "https://example.com/", "sid=new; Domain=example.com"),
            1
        );
        assert_eq!(
            get(&jar, "http://example.com/").as_deref(),
            Some("sid=new; other=1")
        );
    }

    #[test]
    fn huge_cookies_and_attributes() {
        let (jar, _) = new_jar();
        let name = "n".repeat(10);
        let fits = format!("{name}={}", "v".repeat(MAX_NAME_VALUE_LEN - name.len()));
        let too_big = format!("{name}={}", "v".repeat(MAX_NAME_VALUE_LEN - name.len() + 1));
        assert_eq!(set(&jar, "https://example.com/", &fits), 1);
        assert_eq!(set(&jar, "https://example.com/", &too_big), 0);
        // An oversized attribute value is ignored, not applied.
        let long_path = format!("p=1; Path=/{}", "a".repeat(MAX_ATTRIBUTE_VALUE_LEN));
        assert_eq!(set(&jar, "https://example.com/dir/page", &long_path), 1);
        let stored = jar.all_cookies();
        let p = stored.iter().find(|c| c.name == "p").unwrap();
        assert_eq!(p.path, "/dir");
        let long_domain = format!("d=1; Domain={}.example.com", "a".repeat(1100));
        assert_eq!(set(&jar, "https://example.com/", &long_domain), 1);
        assert!(
            jar.all_cookies()
                .iter()
                .any(|c| c.name == "d" && c.host_only)
        );
        // A megabyte of attributes is parsed without blowing up.
        let flood = format!("f=1{}", "; x=y".repeat(200_000));
        assert_eq!(set(&jar, "https://example.com/", &flood), 1);
    }

    #[test]
    fn one_site_cannot_flood_the_jar() {
        let (jar, clock) = new_jar();
        set(&jar, "https://victim.example/", "session=keep");
        // The attacker spreads cookies over many subdomains and the
        // registrable domain.
        for sub in 0..200 {
            clock.advance(Duration::from_secs(1));
            for i in 0..20 {
                set(
                    &jar,
                    &format!("https://a{sub}.attacker.example/"),
                    &format!("h{i}=1"),
                );
                set(
                    &jar,
                    &format!("https://a{sub}.attacker.example/"),
                    &format!("d{sub}x{i}=1; Domain=attacker.example"),
                );
            }
        }
        let attacker = jar
            .all_cookies()
            .iter()
            .filter(|c| c.domain.ends_with("attacker.example"))
            .count();
        assert!(attacker <= PER_DOMAIN_LIMIT, "{attacker} attacker cookies");
        assert!(jar.len() <= TOTAL_LIMIT);
        assert_eq!(
            get(&jar, "https://victim.example/").as_deref(),
            Some("session=keep")
        );
    }

    #[test]
    fn utf8_cookie_values_round_trip() {
        let (jar, _) = new_jar();
        assert_eq!(set(&jar, "https://example.com/", "name=héllo wörld"), 1);
        assert_eq!(set(&jar, "https://example.com/", "ascii=1"), 1);
        assert_eq!(
            get(&jar, "https://example.com/").as_deref(),
            Some("name=héllo wörld; ascii=1")
        );
    }

    #[test]
    fn same_site_edge_cases() {
        let (jar, _) = new_jar();
        let u = url("https://example.com/");
        let cross = CookieContext {
            url: &u,
            http_api: true,
            same_site: false,
            top_level_navigation: false,
            safe_method: true,
        };
        // Unknown or empty values fall back to Lax-by-default, which a
        // cross-site subresource response may not set.
        for header in ["a=1; SameSite=bogus", "a=1; SameSite=", "a=1; SameSite"] {
            assert_eq!(
                jar.store_from_response(&cross, std::iter::once(header.as_bytes())),
                0,
                "{header}"
            );
        }
        // `None` needs `Secure`, and `Secure` needs a secure origin.
        let insecure = url("http://example.com/");
        let insecure_ctx = CookieContext {
            url: &insecure,
            ..cross
        };
        assert_eq!(
            jar.store_from_response(
                &insecure_ctx,
                std::iter::once(b"n=1; SameSite=None; Secure".as_slice())
            ),
            0
        );
        // A cross-site script cannot read Lax/Strict cookies through
        // document.cookie in a third-party frame.
        set(&jar, "https://example.com/", "strict=1; SameSite=Strict");
        let top = Site::parse("https://other.example").unwrap();
        jar.set_block_third_party_cookies(false);
        assert_eq!(jar.document_cookie(&u, Some(&top)), "");
        assert!(!jar.set_document_cookie(&u, Some(&top), "x=1"));
        assert!(jar.set_document_cookie(&u, Some(&top), "x=1; SameSite=None; Secure"));
    }

    #[test]
    fn hostile_inputs() {
        let (jar, _) = new_jar();
        for header in [
            "",
            ";",
            "=",
            ";;;",
            "a",
            "=;",
            "a=b;;;;=;",
            "a=b; Expires=",
            "a=b; Max-Age=-",
            "a=b; Max-Age=99999999999999999999999999",
            "a=b; Domain=",
            "a=b; Domain=.",
            "a=b; Path=",
            "\u{7f}",
            "a=b; SameSite=",
            "a=b; Domain=..com",
        ] {
            set(&jar, "https://example.com/", header);
        }
        set(&jar, "file:///tmp/x", "a=b");
        assert!(jar.all_cookies().len() <= 6);
    }
}
