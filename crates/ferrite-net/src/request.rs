//! The request model handed to [`crate::NetService::fetch`].

use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use url::{Origin, Url};

use crate::error::NetError;
use crate::site::Site;

/// What the response will be used for (Fetch §2.2.5 "destination"). It
/// selects the default `Accept` header, the `Sec-Fetch-Dest`/`-Mode`
/// headers and cookie/same-site behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Destination {
    /// A top-level navigation.
    Document,
    /// A nested navigation (`<iframe>`, `<frame>`).
    Iframe,
    /// A stylesheet.
    Style,
    /// A classic or module script.
    Script,
    /// An image.
    Image,
    /// A web font.
    Font,
    /// `fetch()`.
    Fetch,
    /// `XMLHttpRequest`.
    Xhr,
    /// Anything else (empty destination).
    #[default]
    Other,
}

impl Destination {
    /// The `Sec-Fetch-Dest` token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Iframe => "iframe",
            Self::Style => "style",
            Self::Script => "script",
            Self::Image => "image",
            Self::Font => "font",
            Self::Fetch | Self::Xhr | Self::Other => "empty",
        }
    }

    /// Whether the destination is a navigation (document or frame).
    pub fn is_navigation(self) -> bool {
        matches!(self, Self::Document | Self::Iframe)
    }

    /// The request mode browsers use for this destination: `navigate` for
    /// navigations, `cors` for `fetch()`/XHR and fonts, `no-cors` for other
    /// subresources.
    pub fn mode(self) -> RequestMode {
        match self {
            Self::Document | Self::Iframe => RequestMode::Navigate,
            Self::Fetch | Self::Xhr | Self::Font => RequestMode::Cors,
            Self::Style | Self::Script | Self::Image | Self::Other => RequestMode::NoCors,
        }
    }
}

/// How cross-origin responses may be used (Fetch §2.2.5 "mode").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RequestMode {
    /// Only same-origin URLs, redirects included.
    SameOrigin,
    /// Any URL with CORS-safelisted methods and headers; a cross-origin
    /// response is opaque ([`crate::ResponseType::Opaque`]).
    NoCors,
    /// A cross-origin response must pass the CORS check.
    Cors,
    /// A navigation.
    Navigate,
}

impl RequestMode {
    /// The `Sec-Fetch-Mode` token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameOrigin => "same-origin",
            Self::NoCors => "no-cors",
            Self::Cors => "cors",
            Self::Navigate => "navigate",
        }
    }
}

/// How redirects are handled (Fetch §2.2.5 "redirect mode").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RedirectMode {
    /// Follow redirects (up to [`crate::NetConfig::max_redirects`]).
    #[default]
    Follow,
    /// Fail with [`NetError::RedirectNotAllowed`] on a redirect.
    Error,
    /// Return the redirect response itself to the caller (used by the
    /// engine's navigation algorithm, which handles redirects itself).
    Manual,
}

/// Whether cookies are sent and stored (Fetch §2.2.5 "credentials mode").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CredentialsMode {
    /// Never send or store cookies.
    Omit,
    /// Only when the request's origin is same-origin with the URL.
    SameOrigin,
    /// Always (subject to third-party cookie blocking and SameSite).
    #[default]
    Include,
}

/// How the HTTP cache is consulted (Fetch §2.2.5 "cache mode", processed
/// in §4.6 "HTTP-network-or-cache fetch").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CacheMode {
    /// Use fresh responses, revalidate stale ones, store new ones.
    #[default]
    Default,
    /// Bypass the cache completely (no lookup, no store).
    NoStore,
    /// Skip lookup, always go to the network, store the result.
    Reload,
    /// Always revalidate stored responses with the server.
    NoCache,
    /// Use any stored response, fresh or stale, without validation.
    ForceCache,
    /// Use any stored response; fail with [`NetError::NotCached`] otherwise.
    OnlyIfCached,
}

/// A referrer policy (W3C Referrer Policy §3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReferrerPolicy {
    /// `no-referrer`.
    NoReferrer,
    /// `no-referrer-when-downgrade`.
    NoReferrerWhenDowngrade,
    /// `same-origin`.
    SameOrigin,
    /// `origin`.
    Origin,
    /// `strict-origin`.
    StrictOrigin,
    /// `origin-when-cross-origin`.
    OriginWhenCrossOrigin,
    /// `strict-origin-when-cross-origin` (the default policy, §3 "default
    /// referrer policy").
    #[default]
    StrictOriginWhenCrossOrigin,
    /// `unsafe-url`.
    UnsafeUrl,
}

impl ReferrerPolicy {
    /// Parses a single policy token (ASCII case-insensitive). The empty
    /// string is not a policy here; it means "use the default".
    pub fn parse(token: &str) -> Option<Self> {
        let token = token.trim_matches(|c: char| c.is_ascii_whitespace());
        Some(match token.to_ascii_lowercase().as_str() {
            "no-referrer" => Self::NoReferrer,
            "no-referrer-when-downgrade" => Self::NoReferrerWhenDowngrade,
            "same-origin" => Self::SameOrigin,
            "origin" => Self::Origin,
            "strict-origin" => Self::StrictOrigin,
            "origin-when-cross-origin" => Self::OriginWhenCrossOrigin,
            "strict-origin-when-cross-origin" => Self::StrictOriginWhenCrossOrigin,
            "unsafe-url" => Self::UnsafeUrl,
            _ => return None,
        })
    }

    /// W3C Referrer Policy §8.1 "parse a referrer policy from a
    /// `Referrer-Policy` header": the last recognized token of the
    /// comma-separated value wins.
    pub fn from_header_value(value: &str) -> Option<Self> {
        value.split(',').filter_map(Self::parse).next_back()
    }

    /// The policy token.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoReferrer => "no-referrer",
            Self::NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
            Self::SameOrigin => "same-origin",
            Self::Origin => "origin",
            Self::StrictOrigin => "strict-origin",
            Self::OriginWhenCrossOrigin => "origin-when-cross-origin",
            Self::StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
            Self::UnsafeUrl => "unsafe-url",
        }
    }
}

/// The request's referrer (Fetch §2.2.5 "referrer"). The engine resolves
/// the spec's `"client"` value to the document URL before fetching.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Referrer {
    /// No referrer (`"no-referrer"`).
    #[default]
    NoReferrer,
    /// The URL of the referring document or resource.
    Url(#[serde(with = "crate::wire::url_string")] Url),
}

/// A fetch request. Construct with [`Request::get`], [`Request::new`] or
/// [`Request::parse`] and adjust with the `with_*` builders or the public
/// fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The URL to fetch. Fragments are never sent.
    #[serde(with = "crate::wire::url_string")]
    pub url: Url,
    /// The HTTP method.
    #[serde(with = "crate::wire::method")]
    pub method: Method,
    /// Author headers. Hop-by-hop headers (`Connection`, `Host`,
    /// `Transfer-Encoding`, ...) are removed before sending; defaults
    /// (`Accept`, `User-Agent`, ...) are only added when absent.
    #[serde(with = "crate::wire::headers")]
    pub headers: HeaderMap,
    /// The request body, if any.
    #[serde(with = "crate::wire::option_bytes")]
    pub body: Option<Bytes>,
    /// What the response is for.
    pub destination: Destination,
    /// How a cross-origin response may be used; `None` is the
    /// destination's usual mode ([`Destination::mode`]).
    pub mode: Option<RequestMode>,
    /// Fetch §2.2.5 "use-CORS-preflight flag": a cross-origin `cors`
    /// request is preflighted even if its method and headers are
    /// safelisted (XHR with upload listeners).
    pub use_cors_preflight: bool,
    /// Redirect handling.
    pub redirect: RedirectMode,
    /// Cookie handling. For a cross-origin `cors` request this also decides
    /// how strict the CORS check is: with [`CredentialsMode::Include`] a
    /// response must name the origin (not `*`) and send
    /// `Access-Control-Allow-Credentials: true`. The default is `Include`;
    /// `fetch()` and font loads use [`CredentialsMode::SameOrigin`], which
    /// callers must set explicitly.
    pub credentials: CredentialsMode,
    /// The referrer.
    pub referrer: Referrer,
    /// The referrer policy (default `strict-origin-when-cross-origin`).
    pub referrer_policy: ReferrerPolicy,
    /// The origin of the requesting document. `None` means the browser
    /// itself initiated the request (address bar, bookmarks).
    #[serde(with = "crate::wire::origin::option")]
    pub origin: Option<Origin>,
    /// The site of the top-level document the request is made for. Used
    /// for third-party cookie decisions, SameSite, the interceptor's
    /// `is_third_party`, and HTTP cache partitioning. Ignored for
    /// [`Destination::Document`], whose top-level site is its own URL's.
    pub top_level_site: Option<Site>,
    /// HTTP cache mode.
    pub cache_mode: CacheMode,
    /// Whether a navigation was triggered by user activation
    /// (`Sec-Fetch-User: ?1`).
    pub user_activated: bool,
    /// An overall deadline for the whole fetch, redirects included.
    #[serde(with = "crate::wire::option_duration")]
    pub timeout: Option<Duration>,
    /// Whether a document-initiated request (`origin` is `Some`) may load
    /// `file:` URLs and app-registered schemes such as `ferrite:`. Web
    /// content must never reach those, so this defaults to `false` and such
    /// requests fail with [`NetError::Blocked`]; the engine sets it only for
    /// requests made by `file:` or app-scheme documents. Browser-initiated
    /// requests (`origin` is `None`: address bar, bookmarks) always may.
    pub local_access: bool,
}

impl Request {
    /// Most distinct header names a request may carry. The HTTP header map
    /// holds 24,576 names and this layer adds about twenty of its own; a
    /// request above this limit fails with [`NetError::HeadersTooLarge`].
    pub const MAX_HEADER_NAMES: usize = 8192;

    /// A request with every option at its default.
    pub fn new(method: Method, url: Url) -> Self {
        Self {
            url,
            method,
            headers: HeaderMap::new(),
            body: None,
            destination: Destination::Other,
            mode: None,
            use_cors_preflight: false,
            redirect: RedirectMode::Follow,
            credentials: CredentialsMode::Include,
            referrer: Referrer::NoReferrer,
            referrer_policy: ReferrerPolicy::default(),
            origin: None,
            top_level_site: None,
            cache_mode: CacheMode::Default,
            user_activated: false,
            timeout: None,
            local_access: false,
        }
    }

    /// A `GET` request.
    pub fn get(url: Url) -> Self {
        Self::new(Method::GET, url)
    }

    /// A `GET` request for a URL string.
    pub fn parse(url: &str) -> Result<Self, NetError> {
        let url = Url::parse(url).map_err(|e| NetError::InvalidUrl(format!("{url}: {e}")))?;
        Ok(Self::get(url))
    }

    /// The request's mode (Fetch §2.2.5 "mode").
    pub fn effective_mode(&self) -> RequestMode {
        self.mode.unwrap_or_else(|| self.destination.mode())
    }

    /// The same request with another mode.
    pub fn with_mode(mut self, mode: RequestMode) -> Self {
        self.mode = Some(mode);
        self
    }

    /// Sets the destination.
    pub fn with_destination(mut self, destination: Destination) -> Self {
        self.destination = destination;
        self
    }

    /// Appends a header. A header that does not fit in the header map
    /// (which is far beyond [`Request::MAX_HEADER_NAMES`]) is dropped.
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        let _ = self.headers.try_append(name, value);
        self
    }

    /// Sets the body.
    pub fn with_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Sets the redirect mode.
    pub fn with_redirect_mode(mut self, mode: RedirectMode) -> Self {
        self.redirect = mode;
        self
    }

    /// Sets the credentials mode.
    pub fn with_credentials(mut self, mode: CredentialsMode) -> Self {
        self.credentials = mode;
        self
    }

    /// Sets the referrer URL.
    pub fn with_referrer(mut self, referrer: Url) -> Self {
        self.referrer = Referrer::Url(referrer);
        self
    }

    /// Sets the referrer policy.
    pub fn with_referrer_policy(mut self, policy: ReferrerPolicy) -> Self {
        self.referrer_policy = policy;
        self
    }

    /// Sets the initiating origin.
    pub fn with_origin(mut self, origin: Origin) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Sets the top-level site.
    pub fn with_top_level_site(mut self, site: Site) -> Self {
        self.top_level_site = Some(site);
        self
    }

    /// Sets the cache mode.
    pub fn with_cache_mode(mut self, mode: CacheMode) -> Self {
        self.cache_mode = mode;
        self
    }

    /// Sets the overall deadline.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Grants a document-initiated request access to `file:` and app
    /// schemes (see [`Request::local_access`]).
    pub fn with_local_access(mut self, allowed: bool) -> Self {
        self.local_access = allowed;
        self
    }

    /// Marks a navigation as user-activated.
    pub fn with_user_activation(mut self, activated: bool) -> Self {
        self.user_activated = activated;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrer_policy_header() {
        assert_eq!(
            ReferrerPolicy::from_header_value("no-referrer, bogus, Origin"),
            Some(ReferrerPolicy::Origin)
        );
        assert_eq!(
            ReferrerPolicy::from_header_value("unsafe-url, nonsense"),
            Some(ReferrerPolicy::UnsafeUrl)
        );
        assert_eq!(ReferrerPolicy::from_header_value(""), None);
        for p in [
            ReferrerPolicy::NoReferrer,
            ReferrerPolicy::UnsafeUrl,
            ReferrerPolicy::StrictOriginWhenCrossOrigin,
        ] {
            assert_eq!(ReferrerPolicy::parse(p.as_str()), Some(p));
        }
    }
}
