//! Harnesses for `ferrite-net`'s parsers: `data:` URLs, MIME types,
//! forgiving-base64, request URLs / `Location` resolution, sites and the
//! Public Suffix List, `Referrer-Policy`, HTTP and cookie dates, and the
//! cookie jar (`Set-Cookie` parsing, storage model, retrieval, eviction).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrite_net::{
    Cookie, CookieJar, HeaderMap, HeaderName, HeaderValue, ManualClock, MimeType, PublicSuffixList,
    ReferrerPolicy, Request, Site, Url, forgiving_base64_decode, format_http_date,
    is_potentially_trustworthy, parse_cookie_date, parse_http_date, process_data_url,
};

use crate::reader::ByteReader;

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

/// MIME Sniffing §4: a parsed record is normalized, and serializing then
/// re-parsing it yields the same record (§4.5 serialization is the inverse
/// of §4.4 parsing on parser output).
fn check_mime(m: &MimeType) {
    for part in [m.type_(), m.subtype()] {
        assert!(!part.is_empty(), "empty MIME type part in {m:?}");
        assert!(
            part.chars().all(is_token_char),
            "non-token MIME type part in {m:?}"
        );
        assert!(
            !part.bytes().any(|b| b.is_ascii_uppercase()),
            "MIME part not lowercase: {m:?}"
        );
    }
    for (i, (name, _)) in m.parameters().iter().enumerate() {
        assert!(
            !name.is_empty() && name.chars().all(is_token_char),
            "bad parameter name in {m:?}"
        );
        assert!(
            !name.bytes().any(|b| b.is_ascii_uppercase()),
            "parameter name not lowercase: {m:?}"
        );
        assert!(
            !m.parameters().iter().skip(i + 1).any(|(n, _)| n == name),
            "duplicate parameter {name:?} in {m:?}"
        );
    }
    assert_eq!(m.essence(), format!("{}/{}", m.type_(), m.subtype()));
    let serialized = m.to_string();
    let reparsed = MimeType::parse(&serialized);
    assert_eq!(
        reparsed.as_ref(),
        Some(m),
        "MIME type does not survive serialize+parse: {serialized:?}"
    );
    assert_eq!(
        reparsed.map(|r| r.to_string()).as_deref(),
        Some(serialized.as_str()),
        "MIME serialization is not stable"
    );
}

/// Standard base64 with padding (RFC 4648 §4), used as the reference for
/// forgiving-base64 decoding.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let sym = |v: u32| char::from(ALPHABET[(v & 63) as usize]);
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let b0 = u32::from(group[0]);
        let b1 = group.get(1).copied().map_or(0, u32::from);
        let b2 = group.get(2).copied().map_or(0, u32::from);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(sym(n >> 18));
        out.push(sym(n >> 12));
        out.push(if group.len() > 1 { sym(n >> 6) } else { '=' });
        out.push(if group.len() > 2 { sym(n) } else { '=' });
    }
    out
}

/// `net_data_url`: byte 0 = options; the rest is the input.
///
/// Feeds the input to the `data:` URL processor (with and without a
/// `data:` prefix), the MIME type parser (string and header-bytes forms,
/// plus `Content-Type` header extraction) and forgiving-base64 (checking it
/// against a reference encoder).
pub fn data_url(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let options = r.u8();
    let raw = r.rest();
    let text = lossy(raw);

    // MIME types.
    if let Some(m) = MimeType::parse(&text) {
        check_mime(&m);
        let mut m2 = m.clone();
        let (name, value) =
            text.split_at(crate::reader::floor_char_boundary(&text, text.len() / 2));
        if m2.set_parameter(name, value) {
            check_mime(&m2);
            assert!(
                m2.parameter(name).is_some(),
                "set_parameter did not set {name:?}"
            );
        }
        let _ = (m.is_html(), m.is_javascript(), m.charset());
    }
    if let Some(m) = MimeType::parse_bytes(raw) {
        check_mime(&m);
    }

    // Fetch §3.5 "extract a MIME type" over several Content-Type values.
    let mut headers = HeaderMap::new();
    for value in raw.split(|&b| b == b'\n').take(8) {
        if let Ok(v) = HeaderValue::from_bytes(value) {
            headers.append(HeaderName::from_static("content-type"), v);
        }
    }
    if let Some(m) = MimeType::extract_from_headers(&headers) {
        check_mime(&m);
    }

    // data: URLs.
    let prefixed = if options & 1 == 0 {
        format!("data:{text}")
    } else {
        text.clone()
    };
    if let Ok(url) = Url::parse(&prefixed) {
        let result = process_data_url(&url);
        if url.scheme() != "data" {
            assert!(result.is_none(), "non-data URL processed as data: {url}");
        }
        if let Some(d) = result {
            check_mime(&d.mime_type);
            // Percent-decoding and base64 only ever shrink the body.
            assert!(
                d.body.len() <= url.as_str().len(),
                "data: body ({} bytes) longer than the URL",
                d.body.len()
            );
        }
        // The fragment never affects the result (Fetch §6 step 2 serializes
        // with "exclude fragment"). Compared against a *different* fragment:
        // removing it altogether is not neutral, because the URL Standard
        // strips trailing spaces from an opaque path when the fragment is
        // set to null.
        let mut other_fragment = url.clone();
        other_fragment.set_fragment(Some("other"));
        assert_eq!(
            process_data_url(&other_fragment),
            process_data_url(&url),
            "data: URL result depends on the fragment"
        );
    }

    // Forgiving-base64 (Infra §7).
    if let Some(decoded) = forgiving_base64_decode(raw) {
        assert!(
            decoded.len() <= raw.len(),
            "base64 output longer than its input"
        );
        let again = base64_encode(&decoded);
        assert_eq!(
            forgiving_base64_decode(again.as_bytes()).as_deref(),
            Some(decoded.as_slice())
        );
    }
    let encoded = base64_encode(raw);
    assert_eq!(
        forgiving_base64_decode(encoded.as_bytes()).as_deref(),
        Some(raw),
        "forgiving-base64 failed to decode canonical base64 {encoded:?}"
    );
    // ASCII whitespace anywhere is ignored, and padding is optional.
    let spaced: String = encoded
        .chars()
        .enumerate()
        .flat_map(|(i, c)| {
            let ws = match (i + usize::from(options)) % 7 {
                0 => Some(' '),
                3 => Some('\n'),
                5 => Some('\x0c'),
                _ => None,
            };
            ws.into_iter().chain(std::iter::once(c))
        })
        .collect();
    assert_eq!(
        forgiving_base64_decode(spaced.as_bytes()).as_deref(),
        Some(raw)
    );
    let unpadded = encoded.trim_end_matches('=');
    assert_eq!(
        forgiving_base64_decode(unpadded.as_bytes()).as_deref(),
        Some(raw)
    );
}

/// Base URLs for `Location` resolution.
const BASES: [&str; 10] = [
    "https://www.example.com/a/b?q=1#frag",
    "http://sub.example.co.uk:8080/dir/",
    "https://[::1]/x",
    "http://127.0.0.1/",
    "file:///tmp/page.html",
    "data:text/html,base",
    "about:blank",
    "https://xn--nxasmq6b.com/",
    "http://localhost:3000/",
    "https://a.b.github.io/x/y",
];

/// Invariants of the Public Suffix List lookup on any input.
fn check_psl(list: &PublicSuffixList, domain: &str, global: bool) {
    let Some(m) = list.lookup(domain) else {
        assert!(list.public_suffix(domain).is_none());
        assert!(list.registrable_domain(domain).is_none());
        return;
    };
    let lower = domain.to_ascii_lowercase();
    assert!(
        !m.public_suffix.is_empty(),
        "empty public suffix for {domain:?}"
    );
    assert!(
        lower.ends_with(&m.public_suffix),
        "public suffix {:?} is not a suffix of {domain:?}",
        m.public_suffix
    );
    assert_eq!(list.public_suffix(domain).as_ref(), Some(&m.public_suffix));
    match &m.registrable_domain {
        Some(reg) => {
            assert!(
                lower.ends_with(reg.as_str()),
                "registrable domain {reg:?} not a suffix of {domain:?}"
            );
            let label = reg
                .strip_suffix(m.public_suffix.as_str())
                .and_then(|l| l.strip_suffix('.'));
            assert!(
                label.is_some_and(|l| !l.is_empty() && !l.contains('.')),
                "registrable domain {reg:?} is not one label plus the public suffix {:?}",
                m.public_suffix
            );
            assert!(!list.is_public_suffix(domain));
            // The registrable domain of a registrable domain is itself
            // (only guaranteed for well-formed lists like the vendored one).
            if global && !reg.starts_with('[') {
                assert_eq!(
                    list.registrable_domain(reg).as_ref(),
                    Some(reg),
                    "registrable domain of {reg:?} (from {domain:?}) is not itself"
                );
            }
        }
        None => {
            assert!(list.is_public_suffix(domain));
            let trimmed = lower.strip_suffix('.').unwrap_or(&lower);
            let ps = m
                .public_suffix
                .strip_suffix('.')
                .unwrap_or(&m.public_suffix);
            assert_eq!(
                trimmed, ps,
                "no registrable domain but the public suffix is not the whole name"
            );
        }
    }
}

fn check_url(url: &Url) {
    let _ = is_potentially_trustworthy(url);
    let site = Site::from_url(url);
    if matches!(site, Site::Tuple { .. }) {
        assert!(
            site.is_same_site(&site),
            "tuple site not same-site with itself"
        );
        assert!(site.is_same_site_url(url));
        let shown = site.to_string();
        assert_eq!(
            Site::parse(&shown),
            Some(site.clone()),
            "site {shown:?} does not round-trip"
        );
    } else {
        assert!(
            !site.is_same_site(&site),
            "opaque site is same-site with itself"
        );
    }
    if let Some(host) = url.host_str() {
        check_psl(PublicSuffixList::global(), host, true);
    }
    let request = Request::get(url.clone())
        .with_referrer(url.clone())
        .with_origin(url.origin())
        .with_top_level_site(site);
    let _ = request;
}

/// `net_url`: byte 0 = base URL selector, byte 1 = options; the rest is
/// the input (lossy UTF-8).
///
/// Exercises request URL parsing, `Location` resolution against a base the
/// way redirects do (Fetch §4.4 / §2.2.6), site computation and its
/// display/parse round trip, potentially-trustworthy checks, the PSL (the
/// vendored list and one parsed from the input), `Referrer-Policy` parsing,
/// and HTTP/cookie date parsing with a format/parse round trip.
pub fn url(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let base = BASES.get(r.below(BASES.len())).copied().unwrap_or(BASES[0]);
    let options = r.u8();
    let raw = r.rest();
    let text = lossy(raw);

    if let Ok(request) = Request::parse(&text) {
        check_url(&request.url);
    }
    if let Ok(base) = Url::parse(base) {
        // What a redirect does with a Location header value.
        if let Ok(location) = base.join(text.trim()) {
            check_url(&location);
        }
    }
    if let Some(site) = Site::parse(&text) {
        let _ = (site.scheme(), site.host(), site.to_string());
    }

    // Public Suffix List: the vendored list on the raw input and on each
    // suffix of it, and a list parsed from the input.
    let global = PublicSuffixList::global();
    check_psl(global, &text, true);
    for (i, _) in text.match_indices('.').take(8) {
        if let Some(suffix) = text.get(i + 1..) {
            check_psl(global, suffix, true);
        }
    }
    if options & 1 == 1 {
        let custom = PublicSuffixList::parse(&text);
        let _ = (custom.len(), custom.is_empty());
        for line in text.lines().take(16) {
            let probe = format!("x.{}", line.trim_start_matches(['!', '*', '.']));
            check_psl(&custom, &probe, false);
            check_psl(&custom, line, false);
        }
    }

    // Referrer-Policy (W3C Referrer Policy §8.1).
    if let Some(policy) = ReferrerPolicy::from_header_value(&text) {
        assert_eq!(ReferrerPolicy::parse(policy.as_str()), Some(policy));
    }

    // Dates: whatever parses must survive IMF-fixdate formatting.
    if let Some(time) = parse_cookie_date(&text) {
        assert_eq!(parse_http_date(&text), Some(time));
        let formatted = format_http_date(time);
        assert_eq!(
            formatted.len(),
            29,
            "IMF-fixdate {formatted:?} has the wrong length"
        );
        assert_eq!(
            parse_http_date(&formatted),
            Some(time),
            "date {formatted:?} (parsed from {text:?}) does not round-trip"
        );
    }
    // And formatting any time is total and parses back when in range.
    let mut r = ByteReader::new(raw);
    let seconds = r.u64() % 400_000_000_000;
    let time = if options & 2 == 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds))
    };
    if let Some(time) = time {
        let formatted = format_http_date(time);
        // 1601-01-01 .. 9999-12-31 23:59:59 are representable both ways.
        let earliest = UNIX_EPOCH.checked_sub(Duration::from_secs(11_644_473_600));
        let latest = UNIX_EPOCH.checked_add(Duration::from_secs(253_402_300_799));
        let in_range = earliest.is_some_and(|e| time >= e) && latest.is_some_and(|l| time <= l);
        if in_range {
            assert_eq!(
                parse_http_date(&formatted),
                Some(time),
                "{formatted:?} does not round-trip"
            );
        }
    }
}

/// Request URLs the cookie harness picks from.
const COOKIE_URLS: [&str; 10] = [
    "https://www.example.com/a/b",
    "http://www.example.com/",
    "https://api.example.com/x/y/z",
    "https://example.com/",
    "http://127.0.0.1:8080/p",
    "https://[::1]/",
    "http://localhost/",
    "https://foo.github.io/",
    "https://example.co.uk/deep/path/",
    "http://other.test/",
];

/// Cookie strings that reach interesting storage-model branches; the
/// harness splices fuzzer text into them.
const COOKIE_TEMPLATES: [&str; 8] = [
    "{}",
    "a={}",
    "__Host-x={}; Secure; Path=/",
    "__Secure-x={}; Secure",
    "s={}; Domain=example.com; Path=/a",
    "m={}; Max-Age=100; SameSite=None; Secure",
    "e={}; Expires=Wed, 21 Oct 2035 07:28:00 GMT",
    "d={}; Domain=.github.io",
];

fn check_cookie(c: &Cookie, now: SystemTime) {
    assert!(
        c.name.len() + c.value.len() <= 4096,
        "oversized cookie stored"
    );
    assert!(!c.domain.is_empty(), "cookie with an empty domain");
    assert!(
        c.path.starts_with('/'),
        "cookie path {:?} does not start with '/'",
        c.path
    );
    assert!(
        !c.name
            .chars()
            .chain(c.value.chars())
            .any(|ch| matches!(ch, '\0'..='\u{8}' | '\n'..='\u{1f}' | '\u{7f}')),
        "cookie contains control characters"
    );
    assert!(
        !c.name.contains(';') && !c.value.contains(';'),
        "cookie contains ';'"
    );
    if let Some(expiry) = c.expiry {
        assert!(expiry > now, "expired cookie returned");
        assert!(c.persistent, "cookie with an expiry is not persistent");
        // RFC 6265bis §5.5: at most 400 days in the future.
        if let Some(latest) = now.checked_add(Duration::from_secs(34_560_001)) {
            assert!(expiry <= latest, "cookie expiry beyond 400 days");
        }
    }
}

/// `net_cookies`: a sequence of cookie-jar operations driven by the input.
///
/// Sets cookies through the non-HTTP API (which runs the full RFC 6265bis
/// §5.6 parser and §5.7 storage model), reads them back, removes, evicts,
/// ends the session, advances the clock and restores into a fresh jar,
/// checking the jar's invariants after every step.
pub fn cookies(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let start = UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    let clock = Arc::new(ManualClock::new(start));
    let mut now = start;
    let jar = CookieJar::new(clock.clone(), r.bool());
    let urls: Vec<Url> = COOKIE_URLS
        .iter()
        .filter_map(|u| Url::parse(u).ok())
        .collect();
    let tops: Vec<Site> = urls.iter().map(Site::from_url).collect();
    let mut custom_url: Option<Url> = None;

    let mut ops = 0usize;
    while !r.is_empty() && ops < 256 {
        ops += 1;
        let op = r.u8();
        let url = match (op >> 4, &custom_url) {
            (15, Some(u)) => u.clone(),
            _ => match urls.get(r.below(urls.len())) {
                Some(u) => u.clone(),
                None => continue,
            },
        };
        let top = match r.u8() % 4 {
            0 => None,
            _ => tops.get(r.below(tops.len())),
        };
        match op % 12 {
            0..=2 => {
                let template = COOKIE_TEMPLATES
                    .get(r.below(COOKIE_TEMPLATES.len()))
                    .copied()
                    .unwrap_or("{}");
                let text = r.string(96);
                let cookie_string = template.replacen("{}", &text, 1);
                let before = jar.len();
                let stored = jar.set_document_cookie(&url, top, &cookie_string);
                if stored {
                    assert!(!jar.is_empty(), "stored a cookie but the jar is empty");
                } else {
                    assert!(jar.len() <= before, "jar grew although nothing was stored");
                }
            }
            3 => {
                let header = jar.document_cookie(&url, top);
                assert!(!header.contains('\0'), "document.cookie contains NUL");
            }
            4 => {
                for c in jar.cookies_for_url(&url) {
                    check_cookie(&c, now);
                }
            }
            5 => {
                let all = jar.all_cookies();
                assert_eq!(
                    jar.len(),
                    all.len(),
                    "len() disagrees with all_cookies() after purge"
                );
                assert!(
                    all.len() <= 3300,
                    "total cookie limit exceeded: {}",
                    all.len()
                );
                for c in &all {
                    check_cookie(c, now);
                    let per_domain = all.iter().filter(|o| o.domain == c.domain).count();
                    assert!(
                        per_domain <= 180,
                        "per-domain limit exceeded for {:?}",
                        c.domain
                    );
                }
            }
            6 => {
                let site = r.string(32);
                let before = jar.len();
                let removed = jar.clear_site(&site);
                assert_eq!(
                    jar.len(),
                    before.saturating_sub(removed),
                    "clear_site count mismatch"
                );
            }
            7 => {
                let all = jar.all_cookies();
                if let Some(c) = all.get(r.below(all.len())) {
                    let before = jar.len();
                    assert!(
                        jar.remove(&c.domain, &c.path, &c.name),
                        "remove() missed {c:?}"
                    );
                    assert_eq!(jar.len(), before - 1);
                }
            }
            8 => {
                jar.end_session();
                assert!(
                    jar.all_cookies().iter().all(|c| c.persistent),
                    "session cookie survived end_session"
                );
            }
            9 => {
                let by = match r.u8() % 4 {
                    0 => Duration::from_secs(u64::from(r.u8())),
                    1 => Duration::from_secs(u64::from(r.u32())),
                    2 => Duration::from_secs(34_560_000),
                    _ => Duration::from_secs(u64::MAX / 4),
                };
                clock.advance(by);
                if let Some(next) = now.checked_add(by) {
                    now = next;
                }
            }
            10 => {
                let all = jar.all_cookies();
                let fresh = CookieJar::new(clock.clone(), false);
                let restored = fresh.restore(all.clone());
                assert!(restored <= all.len());
                assert_eq!(fresh.len(), restored);
                let mut again = fresh.all_cookies();
                again.sort_by(|a, b| {
                    (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name))
                });
                for c in &again {
                    check_cookie(c, now);
                }
                // Restoring the same cookies twice adds nothing.
                assert_eq!(fresh.restore(all), 0, "restore() duplicated cookies");
            }
            _ => {
                let s = r.string(64);
                custom_url = Url::parse(&s).ok();
                jar.set_block_third_party_cookies(r.bool());
                if let Some(t) = parse_cookie_date(&s) {
                    let _ = format_http_date(t);
                }
            }
        }
    }
    let all = jar.all_cookies();
    assert_eq!(jar.len(), all.len());
}
