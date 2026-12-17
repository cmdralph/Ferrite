//! `ferrite-net`: Ferrite's networking stack.
//!
//! The crate owns a shared multi-threaded tokio runtime and exposes a
//! channel-based interface so that the (non-async) engine threads can issue
//! fetches and receive streamed responses:
//!
//! ```no_run
//! use ferrite_net::{FetchEvent, NetConfig, NetService, Request};
//!
//! let net = NetService::new(NetConfig::default())?;
//! let request = Request::parse("https://example.com/")?;
//! let handle = net.fetch(request);
//! while let Ok(event) = handle.receiver().recv() {
//!     match event {
//!         FetchEvent::Head(head) => println!("{} {}", head.status, head.url),
//!         FetchEvent::Data(bytes) => println!("{} bytes", bytes.len()),
//!         FetchEvent::Done(result) => {
//!             println!("done: {:?}", result.map(|s| s.decoded_body_size));
//!             break;
//!         }
//!     }
//! }
//! # Ok::<(), ferrite_net::NetError>(())
//! ```
//!
//! What is implemented, with the governing specifications:
//!
//! - HTTP/1.1 and HTTP/2 (ALPN `h2`, `http/1.1`) over TCP and TLS
//!   (rustls + webpki roots), with a per-host connection pool, Happy Eyeballs
//!   (RFC 8305) connection racing and per-phase timing for devtools.
//! - The WHATWG Fetch request pipeline subset a browser engine needs:
//!   default headers (§4.1 "fetch", §4.6), redirects (§4.5 "HTTP-redirect
//!   fetch"), referrer computation (W3C Referrer Policy §8.3), `Origin`
//!   (§3.2) and Fetch Metadata (`Sec-Fetch-*`) headers, cache modes (§4.6).
//! - The cross-origin protocol: request modes and response tainting (§4.1,
//!   §4.2), the CORS check (§4.10), CORS-preflight fetches with their
//!   cache (§4.8, §4.9), the CORS-safelisted method and header rules
//!   (§2.2.1, §2.2.2), `Access-Control-Expose-Headers`, and opaque and
//!   opaque-redirect responses. [`ResponseHead::response_type`] and
//!   [`ResponseHead::cors_exposed_headers`] can be trusted: a response the
//!   request's origin may not read is a [`NetError::Cors`], not a head.
//! - Content codings: gzip (multi-member), deflate (zlib-wrapped with a raw
//!   deflate fallback), brotli, and stacked codings, decoded in a streaming
//!   fashion with an output cap.
//! - Cookies per RFC 6265bis (draft 22): parsing, storage model, retrieval,
//!   SameSite, prefixes, eviction, and third-party blocking.
//! - The Public Suffix List algorithm (<https://publicsuffix.org/list/>) and
//!   HTML "site" computation.
//! - An in-memory HTTP cache (RFC 9111 subset) partitioned by top-level site.
//! - `data:` (Fetch §6), `file:`, `about:blank` and app-registered schemes
//!   (`ferrite:`).
//! - A request interception hook (content blocker) and an observer hook
//!   (devtools network panel).
//!
//! Hostile-input guarantees (exercised by `tests/adversarial.rs` and
//! `tests/tls.rs`): decoded bodies stop at `max_body_size` however they are
//! encoded; response heads are bounded in size and field count; framing
//! conflicts are errors and leftover bytes never reach the next response
//! on a pooled connection; web content (a request with an initiator
//! origin) can neither load nor redirect into `file:` or app schemes unless
//! the engine grants [`Request::local_access`]; credentials do not follow
//! cross-origin redirects; only HTTP(S) URLs are sent as referrers; cached
//! responses never replay `Set-Cookie`; TLS is 1.2+ with webpki
//! verification and no insecure fallback.
//!
//! Not implemented (documented degradations): Cross-Origin-Resource-Policy,
//! Cross-Origin-Embedder-Policy, Cross-Origin-Opener-Policy, opaque
//! response blocking, Private Network Access, HTTP authentication prompts,
//! proxies, HSTS, HTTP/3, `stale-while-revalidate`, and partial content
//! caching. Requests for `file:`, `about:` and app-scheme URLs (only
//! reachable with [`Request::local_access`]) are not subject to CORS.

mod cache;
mod clock;
mod cookies;
mod cors;
mod data_url;
mod date;
mod decode;
mod error;
mod fetch;
mod fetcher;
mod file;
mod handle;
mod hooks;
mod mime;
mod pool;
mod psl;
mod referrer;
mod request;
mod response;
mod service;
mod site;
mod tls;
mod util;
mod wire;
mod x509;

pub use cache::{CacheStats, HttpCache};
pub use clock::{Clock, ManualClock, SystemClock};
pub use cookies::{Cookie, CookieJar, MAX_DOCUMENT_COOKIE_STRING_LEN, SameSite};
pub use cors::{is_cors_safelisted_method, is_no_cors_safelisted_request_header};
pub use data_url::{DataUrl, forgiving_base64_decode, process_data_url};
pub use date::{format_http_date, parse_cookie_date, parse_http_date};
pub use error::{NetError, TimeoutPhase};
pub use fetcher::{ClientInfo, Fetcher};
pub use handle::{
    Canceller, FetchEvent, FetchEventSink, FetchHandle, creating_socket, starting_process,
};
pub use hooks::{
    InterceptDecision, NetObserver, RequestFinishedEvent, RequestInfo, RequestInterceptor,
    RequestRedirectedEvent, RequestStartedEvent, SchemeHandler,
};
pub use mime::MimeType;
pub use psl::{PublicSuffixList, Section, SuffixMatch};
pub use request::{
    CacheMode, CredentialsMode, Destination, RedirectMode, Referrer, ReferrerPolicy, Request,
    RequestMode,
};
pub use response::{
    CertificateInfo, FetchSummary, HttpVersion, RequestId, Response, ResponseHead, ResponseType,
    SecurityInfo, Span, Timing,
};
pub use service::{NetConfig, NetService};
pub use site::{Site, is_potentially_trustworthy};

/// Re-exported dependency types that appear in the public API.
pub use bytes::Bytes;
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
pub use url::{Origin, Url};
