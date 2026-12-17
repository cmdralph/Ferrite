//! Sites (WHATWG HTML §7.1.1 "obtain a site", "same site") and
//! potentially trustworthy URLs (W3C Secure Contexts §3.1–3.2).

use std::fmt;

use serde::{Deserialize, Serialize};

use url::{Host, Origin, Url};

use crate::psl::PublicSuffixList;

/// A site: an opaque origin, or a scheme plus a registrable domain (or the
/// host itself when it has none, e.g. an IP address or `localhost`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Site {
    /// The site of an opaque origin. Opaque sites are never same-site with
    /// anything (identity is not tracked across the API boundary).
    Opaque,
    /// A scheme and a host (registrable domain or host serialization).
    Tuple {
        /// The scheme, lowercase.
        scheme: String,
        /// The registrable domain, or the host serialization when it has no
        /// registrable domain (IPv6 hosts include brackets).
        host: String,
    },
}

/// The registrable domain of `host`, or its serialization if it has none.
pub(crate) fn site_host(host: &Host<String>) -> String {
    match host {
        Host::Domain(domain) => PublicSuffixList::global()
            .registrable_domain(domain)
            .unwrap_or_else(|| domain.to_ascii_lowercase()),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => format!("[{ip}]"),
    }
}

impl Site {
    /// HTML "obtain a site" for `origin`.
    pub fn from_origin(origin: &Origin) -> Self {
        match origin {
            Origin::Opaque(_) => Self::Opaque,
            Origin::Tuple(scheme, host, _) => Self::Tuple {
                scheme: scheme.to_ascii_lowercase(),
                host: site_host(host),
            },
        }
    }

    /// The site of `url`'s origin.
    pub fn from_url(url: &Url) -> Self {
        Self::from_origin(&url.origin())
    }

    /// Parses a serialized origin or URL (`https://example.com`) into its
    /// site. Returns `None` if it does not parse as a URL.
    pub fn parse(input: &str) -> Option<Self> {
        Url::parse(input).ok().map(|url| Self::from_url(&url))
    }

    /// The scheme, for tuple sites.
    pub fn scheme(&self) -> Option<&str> {
        match self {
            Self::Opaque => None,
            Self::Tuple { scheme, .. } => Some(scheme),
        }
    }

    /// The host part (registrable domain or host), for tuple sites.
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Opaque => None,
            Self::Tuple { host, .. } => Some(host),
        }
    }

    /// HTML "same site": both tuple sites with equal scheme and host.
    pub fn is_same_site(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Tuple {
                    scheme: a_scheme,
                    host: a_host,
                },
                Self::Tuple {
                    scheme: b_scheme,
                    host: b_host,
                },
            ) => a_scheme == b_scheme && a_host == b_host,
            _ => false,
        }
    }

    /// HTML "schemelessly same site": equal hosts regardless of scheme.
    /// Used for third-party cookie decisions, where `http` and `https`
    /// pages of one registrable domain are the same party.
    pub fn is_schemelessly_same_site(&self, other: &Self) -> bool {
        match (self.host(), other.host()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// Whether `url`'s site is same-site with this site.
    pub fn is_same_site_url(&self, url: &Url) -> bool {
        self.is_same_site(&Site::from_url(url))
    }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Opaque => f.write_str("null"),
            Self::Tuple { scheme, host } => write!(f, "{scheme}://{host}"),
        }
    }
}

/// Whether `host` is a loopback name or address: `localhost`,
/// `*.localhost`, 127.0.0.0/8 or `::1`.
pub(crate) fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            let domain = domain.trim_end_matches('.');
            domain.eq_ignore_ascii_case("localhost")
                || domain.to_ascii_lowercase().ends_with(".localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

/// Whether `url`'s host is a loopback host.
pub(crate) fn is_loopback_url(url: &Url) -> bool {
    url.host().is_some_and(|h| is_loopback_host(&h))
}

/// W3C Secure Contexts §3.2 "Is url potentially trustworthy?" (with §3.1
/// for the origin).
pub fn is_potentially_trustworthy(url: &Url) -> bool {
    if url.as_str() == "about:blank" || url.as_str() == "about:srcdoc" {
        return true;
    }
    match url.scheme() {
        "data" => true,
        "https" | "wss" | "file" => true,
        _ => {
            if !url.origin().is_tuple() {
                return false;
            }
            is_loopback_url(url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sites() {
        let a = Site::from_url(&url("https://www.example.com/a"));
        let b = Site::from_url(&url("https://api.example.com:8443/b"));
        let c = Site::from_url(&url("http://example.com/"));
        let d = Site::from_url(&url("https://example.org/"));
        assert!(a.is_same_site(&b));
        assert!(!a.is_same_site(&c));
        assert!(a.is_schemelessly_same_site(&c));
        assert!(!a.is_same_site(&d));
        assert_eq!(a.to_string(), "https://example.com");
        let ip = Site::from_url(&url("http://127.0.0.1:8080/"));
        assert_eq!(ip.to_string(), "http://127.0.0.1");
        let v6 = Site::from_url(&url("http://[::1]/"));
        assert_eq!(v6.to_string(), "http://[::1]");
        let opaque = Site::from_url(&url("data:,x"));
        assert!(!opaque.is_same_site(&opaque));
        assert_eq!(
            Site::parse("https://sub.github.io").unwrap().host(),
            Some("sub.github.io")
        );
    }

    #[test]
    fn trustworthy() {
        assert!(is_potentially_trustworthy(&url("https://a.example/")));
        assert!(is_potentially_trustworthy(&url("http://localhost:3000/")));
        assert!(is_potentially_trustworthy(&url("http://foo.localhost/")));
        assert!(is_potentially_trustworthy(&url("http://127.0.0.2/")));
        assert!(is_potentially_trustworthy(&url("http://[::1]/")));
        assert!(is_potentially_trustworthy(&url("about:blank")));
        assert!(is_potentially_trustworthy(&url("data:,x")));
        assert!(is_potentially_trustworthy(&url("file:///tmp/x")));
        assert!(!is_potentially_trustworthy(&url("http://example.com/")));
        assert!(!is_potentially_trustworthy(&url("about:config")));
    }
}
