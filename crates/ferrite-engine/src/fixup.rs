//! Address-bar input fixup: turning what the user typed into a URL.
//!
//! The rules, in order (the first that applies wins):
//!
//! 1. Empty input (after trimming whitespace) is not navigable.
//! 2. A leading `?` forces a search for the rest (`? rust lang`).
//! 3. An absolute file path (`/home/me/a.html`, `C:\a.html`, `C:/a.html`)
//!    becomes a `file:` URL.
//! 4. Input with a scheme is parsed as a URL (URL Standard §4.4 "basic URL
//!    parser"): `scheme://...` for any syntactically valid scheme, and the
//!    opaque forms of the schemes we know (`about:blank`, `data:...`,
//!    `javascript:...`, `file:...`, `ferrite:...`, `mailto:...`).
//!    `localhost:8080` or `example.com:80/x` look like scheme-prefixed URLs
//!    to the URL parser, so a "scheme" we do not know is treated as a host
//!    with a port instead (rule 5).
//! 5. Host-like input (no whitespace, no `@` in the authority) is
//!    `host[:port][/path][?query][#fragment]` where the host is
//!    - `localhost` or `*.localhost`, an IPv4 address or a bracketed IPv6
//!      address: navigated as **`http://`** (local development servers rarely
//!      speak TLS);
//!    - a domain name whose top-level domain is on the Public Suffix List
//!      (`example.com`, `bbc.co.uk`), or is a reserved/local-use name
//!      (`.test`, `.example`, `.invalid`, `.local`, `.internal`, `.lan`,
//!      `.home.arpa`), or any well-formed name followed by an explicit port or
//!      a path (`intranet/`, `nas.box:5000`): navigated as **`https://`**,
//!      with `http://` as the fallback when the HTTPS connection fails
//!      (DNS/TCP/TLS failure or connect timeout, never after a response).
//! 6. Anything else is a search: `search_url` with every `%s` replaced by
//!    the query, `application/x-www-form-urlencoded`-encoded (URL Standard
//!    §5.2, so spaces become `+`). A template without `%s` gets the query
//!    appended.

use std::net::{Ipv4Addr, Ipv6Addr};

use ferrite_net::PublicSuffixList;
use url::Url;

/// What kind of input [`fixup_input`] recognized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// The input was a URL with a scheme.
    Url,
    /// An absolute file system path.
    FilePath,
    /// A host name or address without a scheme.
    Host,
    /// A search query.
    Search,
}

/// The URL to navigate to for some address-bar input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixedUpInput {
    pub url: Url,
    /// Retry with this URL when the connection to `url` fails (rule 5:
    /// typed hosts without a scheme try `https://` first).
    pub http_fallback: Option<Url>,
    pub kind: InputKind,
}

/// Opaque-path schemes that are recognized without `//` (rule 4).
const KNOWN_SCHEMES: &[&str] = &[
    "about",
    "blob",
    "data",
    "ferrite",
    "file",
    "http",
    "https",
    "javascript",
    "mailto",
    "tel",
    "view-source",
];

/// Reserved or local-use top-level names (RFC 2606, RFC 6761, RFC 6762,
/// RFC 8375 and ICANN's `.internal`) that are not on the Public Suffix List
/// but are clearly host names.
const LOCAL_TLDS: &[&str] = &[
    "test",
    "example",
    "invalid",
    "local",
    "internal",
    "lan",
    "localhost",
];

/// Longest input considered (longer input is truncated before searching;
/// URLs are not truncated).
const MAX_QUERY_LEN: usize = 4096;

/// Fix up address-bar input (see the module docs). Returns `None` for
/// empty input and when the search template does not produce a URL.
pub fn fixup_input(input: &str, search_url: &str) -> Option<FixedUpInput> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(query) = trimmed.strip_prefix('?') {
        return search(query.trim(), search_url);
    }
    if let Some(url) = file_path_url(trimmed) {
        return Some(FixedUpInput {
            url,
            http_fallback: None,
            kind: InputKind::FilePath,
        });
    }
    if let Some(url) = scheme_url(trimmed) {
        return Some(FixedUpInput {
            url,
            http_fallback: None,
            kind: InputKind::Url,
        });
    }
    if let Some(fixed) = host_url(trimmed) {
        return Some(fixed);
    }
    search(trimmed, search_url)
}

/// Build the search URL for `query` from the template (rule 6).
pub fn search_url_for(query: &str, template: &str) -> Option<Url> {
    let mut end = query.len().min(MAX_QUERY_LEN);
    while !query.is_char_boundary(end) {
        end -= 1;
    }
    let query = query.get(..end).unwrap_or("");
    let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    let text = if template.contains("%s") {
        template.replace("%s", &encoded)
    } else {
        format!("{template}{encoded}")
    };
    Url::parse(&text).ok()
}

fn search(query: &str, template: &str) -> Option<FixedUpInput> {
    if query.is_empty() {
        return None;
    }
    Some(FixedUpInput {
        url: search_url_for(query, template)?,
        http_fallback: None,
        kind: InputKind::Search,
    })
}

/// Rule 3: absolute paths.
fn file_path_url(input: &str) -> Option<Url> {
    let bytes = input.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'\\') | Some(b'/'));
    if windows_drive {
        return Url::parse(&format!("file:///{}", input.replace('\\', "/"))).ok();
    }
    if input.starts_with('/') && !input.starts_with("//") {
        if let Ok(url) = Url::from_file_path(input) {
            return Some(url);
        }
        return Url::parse(&format!("file://{input}")).ok();
    }
    None
}

/// Rule 4: input with a scheme.
fn scheme_url(input: &str) -> Option<Url> {
    let colon = input.find(':')?;
    let scheme = input.get(..colon)?;
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid_scheme {
        return None;
    }
    let rest = input.get(colon + 1..).unwrap_or("");
    let known = KNOWN_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str());
    if rest.starts_with("//") || known {
        return Url::parse(input).ok();
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostClass {
    /// localhost or an IP address: plain http.
    Local,
    /// A domain name: https with an http fallback.
    Domain,
}

/// Rule 5: host-like input.
fn host_url(input: &str) -> Option<FixedUpInput> {
    if input.chars().any(char::is_whitespace) {
        return None;
    }
    let authority_end = input.find(['/', '?', '#']).unwrap_or(input.len());
    let authority = input.get(..authority_end)?;
    let rest = input.get(authority_end..).unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = split_host_port(authority)?;
    let has_port = port.is_some();
    let class = classify_host(host, has_port || rest.starts_with('/'))?;
    let scheme = match class {
        HostClass::Local => "http",
        HostClass::Domain => "https",
    };
    let url = Url::parse(&format!("{scheme}://{input}")).ok()?;
    url.host_str()?;
    let http_fallback = match class {
        HostClass::Local => None,
        HostClass::Domain => Url::parse(&format!("http://{input}")).ok(),
    };
    Some(FixedUpInput {
        url,
        http_fallback,
        kind: InputKind::Host,
    })
}

/// Split `host[:port]` (IPv6 hosts in brackets). The port must be digits.
fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = authority.get(..=close)?;
        let after = authority.get(close + 1..)?;
        return match after.strip_prefix(':') {
            None if after.is_empty() => Some((host, None)),
            None => None,
            Some(port) => Some((host, Some(parse_port(port)?))),
        };
    }
    match authority.rsplit_once(':') {
        None => Some((authority, None)),
        Some((host, port)) => Some((host, Some(parse_port(port)?))),
    }
}

fn parse_port(port: &str) -> Option<u16> {
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse().ok()
}

fn classify_host(host: &str, explicit_port_or_path: bool) -> Option<HostClass> {
    if host.is_empty() {
        return None;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().ok().map(|_| HostClass::Local);
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Some(HostClass::Local);
    }
    let lower = host.to_lowercase();
    let name = lower.strip_suffix('.').unwrap_or(&lower);
    if name == "localhost" || name.ends_with(".localhost") {
        return Some(HostClass::Local);
    }
    let labels: Vec<&str> = name.split('.').collect();
    let well_formed = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
    });
    if !well_formed {
        return None;
    }
    let tld = labels.last().copied().unwrap_or("");
    // An all-numeric last label is never a TLD ("3.14", "1.2.3").
    if tld.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if explicit_port_or_path {
        return Some(HostClass::Domain);
    }
    if labels.len() < 2 {
        return None;
    }
    if LOCAL_TLDS.contains(&tld) || name.ends_with(".home.arpa") {
        return Some(HostClass::Domain);
    }
    let known_suffix = PublicSuffixList::global()
        .lookup(name)
        .is_some_and(|m| m.section.is_some() && m.registrable_domain.is_some());
    known_suffix.then_some(HostClass::Domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = "https://search.example/?q=%s";

    fn fix(input: &str) -> Option<(String, Option<String>, InputKind)> {
        fixup_input(input, SEARCH).map(|f| {
            (
                f.url.to_string(),
                f.http_fallback.map(|u| u.to_string()),
                f.kind,
            )
        })
    }

    #[test]
    fn fixup_table() {
        use InputKind::*;
        let table: &[(&str, &str, Option<&str>, InputKind)] = &[
            ("https://example.com", "https://example.com/", None, Url),
            ("  http://a.b/c  ", "http://a.b/c", None, Url),
            ("HTTP://EXAMPLE.COM/", "http://example.com/", None, Url),
            ("about:blank", "about:blank", None, Url),
            ("ferrite://compat", "ferrite://compat", None, Url),
            ("data:text/plain,hi", "data:text/plain,hi", None, Url),
            ("javascript:alert(1)", "javascript:alert(1)", None, Url),
            ("file:///tmp/a.html", "file:///tmp/a.html", None, Url),
            ("foo://bar", "foo://bar", None, Url),
            (
                "example.com",
                "https://example.com/",
                Some("http://example.com/"),
                Host,
            ),
            (
                "en.wikipedia.org/wiki/Rust",
                "https://en.wikipedia.org/wiki/Rust",
                Some("http://en.wikipedia.org/wiki/Rust"),
                Host,
            ),
            (
                "bbc.co.uk",
                "https://bbc.co.uk/",
                Some("http://bbc.co.uk/"),
                Host,
            ),
            (
                "example.com:8443/x?y#z",
                "https://example.com:8443/x?y#z",
                Some("http://example.com:8443/x?y#z"),
                Host,
            ),
            ("localhost", "http://localhost/", None, Host),
            ("localhost:8080", "http://localhost:8080/", None, Host),
            ("localhost:8080/a", "http://localhost:8080/a", None, Host),
            (
                "app.localhost:3000",
                "http://app.localhost:3000/",
                None,
                Host,
            ),
            ("127.0.0.1", "http://127.0.0.1/", None, Host),
            (
                "192.168.1.10:8000/x",
                "http://192.168.1.10:8000/x",
                None,
                Host,
            ),
            ("[::1]:8080", "http://[::1]:8080/", None, Host),
            (
                "printer.local",
                "https://printer.local/",
                Some("http://printer.local/"),
                Host,
            ),
            (
                "intranet/",
                "https://intranet/",
                Some("http://intranet/"),
                Host,
            ),
            (
                "nas:5000",
                "https://nas:5000/",
                Some("http://nas:5000/"),
                Host,
            ),
            ("/tmp/page.html", "file:///tmp/page.html", None, FilePath),
            (
                "C:\\Users\\a\\b.html",
                "file:///C:/Users/a/b.html",
                None,
                FilePath,
            ),
            (
                "rust lang",
                "https://search.example/?q=rust+lang",
                None,
                Search,
            ),
            ("rust", "https://search.example/?q=rust", None, Search),
            (
                "file.txt",
                "https://search.example/?q=file.txt",
                None,
                Search,
            ),
            ("3.14", "https://search.example/?q=3.14", None, Search),
            (
                "what is 2+2?",
                "https://search.example/?q=what+is+2%2B2%3F",
                None,
                Search,
            ),
            (
                "user@example.com",
                "https://search.example/?q=user%40example.com",
                None,
                Search,
            ),
            (
                "? example.com",
                "https://search.example/?q=example.com",
                None,
                Search,
            ),
            (
                "foo:bar",
                "https://search.example/?q=foo%3Abar",
                None,
                Search,
            ),
            (
                "ünïcödé",
                "https://search.example/?q=%C3%BCn%C3%AFc%C3%B6d%C3%A9",
                None,
                Search,
            ),
        ];
        for (input, url, fallback, kind) in table {
            let got = fix(input).unwrap_or_else(|| panic!("no fixup for {input:?}"));
            assert_eq!(
                got,
                (url.to_string(), fallback.map(str::to_string), *kind),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn empty_and_bad_template() {
        assert_eq!(fix(""), None);
        assert_eq!(fix("   "), None);
        assert_eq!(fix("?"), None);
        assert_eq!(fixup_input("two words", "not a url %s"), None);
        let appended = fixup_input("q", "https://s.example/search?q=").map(|f| f.url.to_string());
        assert_eq!(appended.as_deref(), Some("https://s.example/search?q=q"));
    }

    #[test]
    fn hostile_input() {
        let long = "a".repeat(100_000);
        assert!(fix(&long).is_some());
        let long_query = "word ".repeat(10_000);
        let f = fixup_input(&long_query, SEARCH).map(|f| f.url.to_string().len());
        assert!(f.is_some_and(|len| len < 20_000));
        assert!(fix("[:::]").is_some());
        assert!(fix(":").is_some());
        // Not a valid URL: searched for.
        assert_eq!(fix("http://").map(|f| f.2), Some(InputKind::Search));
    }
}
