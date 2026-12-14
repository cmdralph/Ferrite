//! Referrer computation (W3C Referrer Policy §8.3 "Determine request's
//! Referrer", §8.4 "Strip url for use as a referrer") and the `Origin`
//! request header (Fetch §3.2 "append a request `Origin` header").

use url::{Origin, Url};

use crate::request::{Referrer, ReferrerPolicy};
use crate::site::is_potentially_trustworthy;

/// Referrer Policy §8.4: strips credentials and fragment, and with
/// `origin_only` also path and query. Only HTTP(S) URLs yield a referrer.
fn strip_for_referrer(url: &Url, origin_only: bool) -> Option<Url> {
    // Step 2 excludes the local schemes (about, blob, data). Like Chromium
    // (`GURL::SchemeIsValidForReferrer`) and Firefox, every other non-HTTP(S)
    // scheme is excluded too: a `file:` referrer would hand local paths
    // (user names, directory layout) to web servers, and app pages
    // (`ferrite:`) are private to the browser.
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut url = url.clone();
    // Steps 3-5. Clearing credentials can only fail for URLs that cannot
    // have them, which then have none to clear.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if origin_only {
        url.set_path("/");
        url.set_query(None);
    }
    Some(url)
}

/// Referrer Policy §8.3 "Determine request's Referrer" for a request to
/// `current` with `referrer` and `policy`. Returns the `Referer` value.
pub(crate) fn determine_referrer(
    referrer: &Referrer,
    policy: ReferrerPolicy,
    current: &Url,
) -> Option<Url> {
    let Referrer::Url(source) = referrer else {
        return None;
    };
    // Steps 4-5.
    let referrer_url = strip_for_referrer(source, false)?;
    let referrer_origin = strip_for_referrer(source, true)?;
    // Step 6: overlong referrers fall back to the origin.
    let referrer_url = if referrer_url.as_str().len() > 4096 {
        referrer_origin.clone()
    } else {
        referrer_url
    };
    let same_origin = referrer_url.origin() == current.origin();
    let downgrade =
        is_potentially_trustworthy(&referrer_url) && !is_potentially_trustworthy(current);
    // Step 8.
    match policy {
        ReferrerPolicy::NoReferrer => None,
        ReferrerPolicy::Origin => Some(referrer_origin),
        ReferrerPolicy::UnsafeUrl => Some(referrer_url),
        ReferrerPolicy::StrictOrigin => {
            if downgrade {
                None
            } else {
                Some(referrer_origin)
            }
        }
        ReferrerPolicy::StrictOriginWhenCrossOrigin => {
            if same_origin {
                Some(referrer_url)
            } else if downgrade {
                None
            } else {
                Some(referrer_origin)
            }
        }
        ReferrerPolicy::SameOrigin => same_origin.then_some(referrer_url),
        ReferrerPolicy::OriginWhenCrossOrigin => {
            if same_origin {
                Some(referrer_url)
            } else {
                Some(referrer_origin)
            }
        }
        ReferrerPolicy::NoReferrerWhenDowngrade => {
            if downgrade {
                None
            } else {
                Some(referrer_url)
            }
        }
    }
}

/// Fetch §3.2 "append a request `Origin` header": the serialized origin to
/// send, or `None` when no header is appended. `cors_mode` is true when
/// the header is not subject to the referrer-policy rules: the response
/// tainting is "cors", or the mode is `cors` and the method is not GET or
/// HEAD (the caller decides; see `build_headers`).
pub(crate) fn origin_header_value(
    origin: Option<&Origin>,
    redirect_tainted: bool,
    method: &http::Method,
    cors_mode: bool,
    policy: ReferrerPolicy,
    current: &Url,
) -> Option<String> {
    let origin = origin?;
    // Fetch §3.2.5 "serialize a request origin": a redirect-tainted origin
    // serializes as "null", so the final server cannot mistake a request
    // routed through another origin for one made directly by `origin`.
    let serialized = if redirect_tainted {
        "null".to_string()
    } else {
        origin.ascii_serialization()
    };
    if cors_mode {
        return Some(serialized);
    }
    if method == http::Method::GET || method == http::Method::HEAD {
        return None;
    }
    let null = || "null".to_string();
    let value = match policy {
        ReferrerPolicy::NoReferrer => null(),
        ReferrerPolicy::NoReferrerWhenDowngrade
        | ReferrerPolicy::StrictOrigin
        | ReferrerPolicy::StrictOriginWhenCrossOrigin => {
            let https_origin = matches!(origin, Origin::Tuple(scheme, _, _) if scheme == "https");
            if https_origin && current.scheme() != "https" {
                null()
            } else {
                serialized
            }
        }
        ReferrerPolicy::SameOrigin => {
            if *origin == current.origin() {
                serialized
            } else {
                null()
            }
        }
        ReferrerPolicy::Origin
        | ReferrerPolicy::OriginWhenCrossOrigin
        | ReferrerPolicy::UnsafeUrl => serialized,
    };
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn referrer(from: &str, policy: ReferrerPolicy, to: &str) -> Option<String> {
        determine_referrer(&Referrer::Url(url(from)), policy, &url(to)).map(String::from)
    }

    #[test]
    fn default_policy() {
        let p = ReferrerPolicy::StrictOriginWhenCrossOrigin;
        assert_eq!(
            referrer("https://a.com/p?q#f", p, "https://a.com/x").as_deref(),
            Some("https://a.com/p?q")
        );
        assert_eq!(
            referrer("https://a.com/p?q", p, "https://b.com/").as_deref(),
            Some("https://a.com/")
        );
        assert_eq!(referrer("https://a.com/p", p, "http://b.com/"), None);
        assert_eq!(
            referrer("http://a.com/p", p, "http://b.com/").as_deref(),
            Some("http://a.com/")
        );
    }

    #[test]
    fn other_policies() {
        assert_eq!(
            referrer(
                "https://u:p@a.com/p",
                ReferrerPolicy::UnsafeUrl,
                "http://b.com/"
            )
            .as_deref(),
            Some("https://a.com/p")
        );
        assert_eq!(
            referrer(
                "https://a.com/p",
                ReferrerPolicy::NoReferrer,
                "https://a.com/"
            ),
            None
        );
        assert_eq!(
            referrer(
                "https://a.com/p",
                ReferrerPolicy::SameOrigin,
                "https://b.com/"
            ),
            None
        );
        assert_eq!(
            referrer("https://a.com/p", ReferrerPolicy::Origin, "https://a.com/").as_deref(),
            Some("https://a.com/")
        );
        assert_eq!(
            referrer(
                "https://a.com/p",
                ReferrerPolicy::NoReferrerWhenDowngrade,
                "http://a.com/"
            ),
            None
        );
        assert_eq!(
            referrer(
                "https://a.com/p",
                ReferrerPolicy::StrictOrigin,
                "https://b.com/"
            )
            .as_deref(),
            Some("https://a.com/")
        );
        for local in [
            "data:,x",
            "about:blank",
            "blob:https://a.com/uuid",
            "file:///home/user/private/page.html",
            "ferrite://history/",
            "javascript:void(0)",
        ] {
            for policy in [ReferrerPolicy::UnsafeUrl, ReferrerPolicy::Origin] {
                assert_eq!(referrer(local, policy, "https://b.com/"), None, "{local}");
            }
        }
        assert_eq!(
            determine_referrer(
                &Referrer::NoReferrer,
                ReferrerPolicy::UnsafeUrl,
                &url("https://b.com/")
            ),
            None
        );
        let long = format!("https://a.com/{}", "x".repeat(5000));
        assert_eq!(
            referrer(&long, ReferrerPolicy::UnsafeUrl, "https://a.com/").as_deref(),
            Some("https://a.com/")
        );
    }

    #[test]
    fn origin_header() {
        let origin = url("https://a.com/page").origin();
        let post = http::Method::POST;
        let p = ReferrerPolicy::StrictOriginWhenCrossOrigin;
        assert_eq!(
            origin_header_value(
                Some(&origin),
                false,
                &http::Method::GET,
                false,
                p,
                &url("https://b.com/")
            ),
            None
        );
        assert_eq!(
            origin_header_value(
                Some(&origin),
                false,
                &http::Method::GET,
                true,
                p,
                &url("https://b.com/")
            )
            .as_deref(),
            Some("https://a.com")
        );
        assert_eq!(
            origin_header_value(
                Some(&origin),
                false,
                &post,
                false,
                p,
                &url("https://b.com/")
            )
            .as_deref(),
            Some("https://a.com")
        );
        assert_eq!(
            origin_header_value(Some(&origin), false, &post, false, p, &url("http://b.com/"))
                .as_deref(),
            Some("null")
        );
        assert_eq!(
            origin_header_value(
                Some(&origin),
                false,
                &post,
                false,
                ReferrerPolicy::NoReferrer,
                &url("https://b.com/")
            )
            .as_deref(),
            Some("null")
        );
        assert_eq!(
            origin_header_value(None, false, &post, false, p, &url("https://b.com/")),
            None
        );
        // A redirect-tainted origin is "null" even in CORS mode.
        assert_eq!(
            origin_header_value(
                Some(&origin),
                true,
                &http::Method::GET,
                true,
                p,
                &url("https://b.com/")
            )
            .as_deref(),
            Some("null")
        );
    }
}
