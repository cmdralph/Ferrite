//! Responses, timing and security information.

use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::mime::MimeType;

/// A process-unique identifier for one fetch (all its redirects included).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestId(pub u64);

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The protocol a response arrived over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HttpVersion {
    /// HTTP/0.9.
    Http09,
    /// HTTP/1.0.
    Http10,
    /// HTTP/1.1.
    Http11,
    /// HTTP/2.
    H2,
    /// HTTP/3.
    H3,
    /// Not HTTP (`data:`, `file:`, `about:`, app schemes).
    None,
}

impl HttpVersion {
    pub(crate) fn from_http(version: http::Version) -> Self {
        match version {
            http::Version::HTTP_09 => Self::Http09,
            http::Version::HTTP_10 => Self::Http10,
            http::Version::HTTP_2 => Self::H2,
            http::Version::HTTP_3 => Self::H3,
            _ => Self::Http11,
        }
    }

    /// Display form used by devtools (`HTTP/1.1`, `h2`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http09 => "HTTP/0.9",
            Self::Http10 => "HTTP/1.0",
            Self::Http11 => "HTTP/1.1",
            Self::H2 => "h2",
            Self::H3 => "h3",
            Self::None => "",
        }
    }
}

impl fmt::Display for HttpVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A time interval as offsets from [`Timing::start_time`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// When the phase started.
    #[serde(with = "crate::wire::duration")]
    pub start: Duration,
    /// When the phase ended.
    #[serde(with = "crate::wire::duration")]
    pub end: Duration,
}

impl Span {
    /// The phase's duration.
    pub fn duration(&self) -> Duration {
        self.end.saturating_sub(self.start)
    }
}

/// Timing of one fetch, modelled on Resource Timing. All offsets are from
/// the start of the fetch. Connection phases describe the final hop and are
/// `None` when that hop reused a pooled connection or no network was used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timing {
    /// Wall-clock time at which the fetch started.
    #[serde(with = "crate::wire::system_time")]
    pub start_time: SystemTime,
    /// From the start of the first redirected hop to the end of the last
    /// redirect, if any redirects happened.
    pub redirect: Option<Span>,
    /// Start of the final hop (after redirects).
    #[serde(with = "crate::wire::duration")]
    pub fetch_start: Duration,
    /// DNS resolution.
    pub dns: Option<Span>,
    /// TCP connection establishment.
    pub connect: Option<Span>,
    /// TLS handshake.
    pub tls: Option<Span>,
    /// When the request was handed to the connection.
    #[serde(with = "crate::wire::option_duration")]
    pub request_sent: Option<Duration>,
    /// When the response head arrived (time to first byte).
    #[serde(with = "crate::wire::option_duration")]
    pub first_byte: Option<Duration>,
    /// When the body finished (only in [`FetchSummary`]).
    #[serde(with = "crate::wire::option_duration")]
    pub end: Option<Duration>,
    /// Whether the final hop reused a pooled connection.
    pub reused_connection: bool,
    /// Identifier of the connection that carried the final hop.
    pub connection_id: Option<u64>,
}

impl Timing {
    pub(crate) fn new(start_time: SystemTime) -> Self {
        Self {
            start_time,
            redirect: None,
            fetch_start: Duration::ZERO,
            dns: None,
            connect: None,
            tls: None,
            request_sent: None,
            first_byte: None,
            end: None,
            reused_connection: false,
            connection_id: None,
        }
    }

    /// Clears the per-hop fields when a new hop starts.
    pub(crate) fn reset_hop(&mut self, fetch_start: Duration) {
        self.fetch_start = fetch_start;
        self.dns = None;
        self.connect = None;
        self.tls = None;
        self.request_sent = None;
        self.first_byte = None;
        self.reused_connection = false;
        self.connection_id = None;
    }
}

/// The leaf certificate presented by the server, decoded for display.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CertificateInfo {
    /// Subject distinguished name, e.g. `CN=example.com, O=Example`.
    pub subject: String,
    /// Issuer distinguished name.
    pub issuer: String,
    /// `notBefore`, as `YYYY-MM-DD HH:MM:SS UTC`.
    pub not_before: Option<String>,
    /// `notAfter`, as `YYYY-MM-DD HH:MM:SS UTC`.
    pub not_after: Option<String>,
    /// DNS names and IP addresses from the subjectAltName extension.
    pub subject_alt_names: Vec<String>,
    /// Serial number in hex.
    pub serial_number: String,
}

/// TLS details of a connection.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SecurityInfo {
    /// Negotiated protocol version, e.g. `TLSv1.3`.
    pub protocol: String,
    /// Negotiated cipher suite, e.g. `TLS13_AES_128_GCM_SHA256`.
    pub cipher_suite: String,
    /// Key exchange group, e.g. `X25519`.
    pub key_exchange_group: Option<String>,
    /// Negotiated ALPN protocol (`h2`, `http/1.1`).
    pub alpn: Option<String>,
    /// Whether the session was resumed.
    pub resumed: bool,
    /// The server's leaf certificate, if it could be decoded.
    pub certificate: Option<CertificateInfo>,
    /// How many certificates the server sent.
    pub certificate_chain_length: usize,
}

/// Status and headers of a response, available before the body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseHead {
    /// The fetch this response belongs to.
    pub request_id: RequestId,
    /// The final URL (after redirects).
    #[serde(with = "crate::wire::url_string")]
    pub url: Url,
    /// Every URL fetched, in order (Fetch "URL list").
    #[serde(with = "crate::wire::url_list")]
    pub url_list: Vec<Url>,
    /// The status code.
    #[serde(with = "crate::wire::status")]
    pub status: StatusCode,
    /// The reason phrase (HTTP/1 only; empty for HTTP/2).
    pub status_text: String,
    /// The response headers as received. The body is always delivered
    /// decoded, even though `Content-Encoding` remains here.
    #[serde(with = "crate::wire::headers")]
    pub headers: HeaderMap,
    /// The protocol.
    pub version: HttpVersion,
    /// Timing up to the response head.
    pub timing: Timing,
    /// TLS information, for HTTPS responses from the network or cache.
    pub security: Option<SecurityInfo>,
    /// The peer address, for network responses.
    pub remote_addr: Option<SocketAddr>,
    /// Whether the response came from the HTTP cache.
    pub from_cache: bool,
    /// Whether a stored response was revalidated with a 304.
    pub revalidated: bool,
    /// Whether at least one redirect was followed.
    pub redirected: bool,
    /// What the requesting document may see of the response.
    pub response_type: ResponseType,
    /// Fetch §2.2.6 "CORS-exposed header-name list": the header names
    /// `Access-Control-Expose-Headers` lists (every response header for an
    /// effective `*`). Used for [`ResponseType::Cors`].
    #[serde(with = "crate::wire::header_names")]
    pub cors_exposed_headers: Vec<HeaderName>,
}

/// Fetch §2.2.6 "response type" of a fetched response: which filtered
/// response the requesting document gets. The network layer enforces the
/// checks; the engine applies the filter before script sees the response
/// ([`ResponseHead::visible_headers`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResponseType {
    /// Same-origin (and everything the browser itself requested).
    #[default]
    Basic,
    /// Cross-origin, and the CORS check passed.
    Cors,
    /// Cross-origin in `no-cors` mode: status, headers, body and URL must
    /// not reach script.
    Opaque,
    /// A redirect in redirect mode "manual".
    OpaqueRedirect,
}

impl ResponseHead {
    /// Whether the status is in 200–299.
    pub fn ok(&self) -> bool {
        self.status.is_success()
    }

    /// The `Content-Type` per Fetch §3.5 "extract a MIME type".
    pub fn mime_type(&self) -> Option<MimeType> {
        MimeType::extract_from_headers(&self.headers)
    }

    /// The header list of the filtered response (Fetch §2.2.6): what
    /// `Response.headers` and XHR show. Never includes `Set-Cookie`.
    pub fn visible_headers(&self) -> HeaderMap {
        // A set, so that the filter stays linear in the header count however
        // many names the server exposes.
        let exposed: HashSet<&HeaderName> = match self.response_type {
            ResponseType::Cors => self.cors_exposed_headers.iter().collect(),
            _ => HashSet::new(),
        };
        let visible = |name: &HeaderName| match self.response_type {
            ResponseType::Basic => true,
            ResponseType::Cors => {
                is_cors_safelisted_response_header(name) || exposed.contains(name)
            }
            ResponseType::Opaque | ResponseType::OpaqueRedirect => false,
        };
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            // Forbidden response-header names.
            if !matches!(name.as_str(), "set-cookie" | "set-cookie2") && visible(name) {
                headers.append(name.clone(), value.clone());
            }
        }
        headers
    }

    /// A single header's value as a string, if present and valid UTF-8.
    pub fn header_str(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// Whether `name` is a CORS-safelisted response-header name (Fetch
/// §2.2.2), leaving out the forbidden ones.
fn is_cors_safelisted_response_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "cache-control"
            | "content-language"
            | "content-length"
            | "content-type"
            | "expires"
            | "last-modified"
            | "pragma"
    )
}

/// A complete response: head plus fully-collected, decoded body.
#[derive(Clone, Debug)]
pub struct Response {
    /// Status, headers, timing, security.
    pub head: ResponseHead,
    /// The decoded body.
    pub body: Bytes,
}

impl Response {
    /// A synthetic `200 OK` response (for scheme handlers).
    pub fn new(url: Url, status: StatusCode, headers: HeaderMap, body: impl Into<Bytes>) -> Self {
        let status_text = status.canonical_reason().unwrap_or("").to_string();
        Self {
            head: ResponseHead {
                request_id: RequestId(0),
                url_list: vec![url.clone()],
                url,
                status,
                status_text,
                headers,
                version: HttpVersion::None,
                timing: Timing::new(SystemTime::now()),
                security: None,
                remote_addr: None,
                from_cache: false,
                revalidated: false,
                redirected: false,
                response_type: ResponseType::Basic,
                cors_exposed_headers: Vec::new(),
            },
            body: body.into(),
        }
    }

    /// A synthetic response with the given status, `Content-Type` and body.
    pub fn with_content_type(
        url: Url,
        status: StatusCode,
        content_type: &str,
        body: impl Into<Bytes>,
    ) -> Self {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(content_type) {
            headers.insert(http::header::CONTENT_TYPE, value);
        }
        Self::new(url, status, headers, body)
    }

    /// A synthetic `200 OK` HTML response.
    pub fn html(url: Url, html: impl Into<String>) -> Self {
        Self::with_content_type(url, StatusCode::OK, "text/html;charset=utf-8", html.into())
    }

    /// The status code.
    pub fn status(&self) -> StatusCode {
        self.head.status
    }

    /// The final URL.
    pub fn url(&self) -> &Url {
        &self.head.url
    }

    /// The response headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.head.headers
    }

    /// The body decoded as UTF-8 with replacement characters (a
    /// convenience for tools; the engine performs real encoding sniffing).
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Appends a header to a synthetic response.
    pub fn append_header(&mut self, name: HeaderName, value: HeaderValue) {
        self.head.headers.append(name, value);
    }
}

/// Final statistics of a completed fetch, sent in
/// [`crate::FetchEvent::Done`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchSummary {
    /// The fetch.
    pub request_id: RequestId,
    /// Complete timing including [`Timing::end`].
    pub timing: Timing,
    /// Bytes received on the wire for the final body (before decoding);
    /// zero for cached and non-network responses.
    pub encoded_body_size: u64,
    /// Bytes of decoded body delivered.
    pub decoded_body_size: u64,
}
