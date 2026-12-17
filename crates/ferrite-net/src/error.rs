//! The error type for every fallible network operation.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Which deadline expired for a [`NetError::Timeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimeoutPhase {
    /// DNS resolution, TCP connect and TLS handshake together exceeded
    /// [`crate::NetConfig::connect_timeout`].
    Connect,
    /// The response head did not arrive within
    /// [`crate::NetConfig::request_timeout`] after the request was sent.
    ResponseHead,
    /// No body data arrived for [`crate::NetConfig::body_idle_timeout`].
    BodyIdle,
    /// The per-request deadline ([`crate::Request::timeout`]) expired.
    Total,
}

impl fmt::Display for TimeoutPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::ResponseHead => "response",
            Self::BodyIdle => "body idle",
            Self::Total => "request",
        })
    }
}

/// A network error. In Fetch terms every variant is a "network error"; the
/// variants exist so the UI and devtools can explain what went wrong.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[non_exhaustive]
pub enum NetError {
    /// The URL could not be parsed or is not usable for the request.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// The URL's scheme has no fetch implementation or registered handler.
    #[error("unsupported URL scheme \"{0}\"")]
    UnsupportedScheme(String),
    /// Name resolution failed.
    #[error("DNS lookup for {host} failed: {message}")]
    Dns {
        /// The host that failed to resolve.
        host: String,
        /// The resolver's message.
        message: String,
    },
    /// Every TCP connection attempt failed.
    #[error("could not connect to {host}: {message}")]
    Connect {
        /// The host that could not be reached.
        host: String,
        /// The last connection error.
        message: String,
    },
    /// The TLS handshake failed (including certificate verification).
    #[error("TLS handshake with {host} failed: {message}")]
    Tls {
        /// The peer host.
        host: String,
        /// The TLS library's message.
        message: String,
    },
    /// A deadline expired.
    #[error("{phase} timeout")]
    Timeout {
        /// Which deadline.
        phase: TimeoutPhase,
    },
    /// The redirect limit was exceeded (Fetch §4.5 step 7).
    #[error("too many redirects (limit is {limit})")]
    TooManyRedirects {
        /// The configured limit.
        limit: u32,
    },
    /// A redirect was received for a request whose redirect mode is
    /// [`crate::RedirectMode::Error`].
    #[error("redirect to {location} is not allowed by the request's redirect mode")]
    RedirectNotAllowed {
        /// The redirect target.
        location: String,
    },
    /// A redirect's `Location` was unparsable or pointed at a non-HTTP(S)
    /// URL (Fetch §4.5 steps 5–6).
    #[error("invalid redirect: {0}")]
    InvalidRedirect(String),
    /// The request carries more distinct header names than
    /// [`crate::Request::MAX_HEADER_NAMES`] allows. The HTTP header map
    /// holds at most 24,576 names and the network layer adds its own.
    #[error("the request has too many headers")]
    HeadersTooLarge,
    /// The request interceptor (content blocker) blocked the request.
    #[error("request blocked: {reason}")]
    Blocked {
        /// The interceptor's reason, for devtools.
        reason: String,
    },
    /// The CORS check, the CORS preflight or the request's mode forbids the
    /// requesting document this response (Fetch §4.1, §4.8, §4.9). Script
    /// sees a plain network error; the reason is for the console.
    #[error("blocked by CORS policy: {reason}")]
    Cors {
        /// What was missing or did not match.
        reason: String,
    },
    /// HTTPS-Only mode upgraded an `http:` URL and the HTTPS connection
    /// failed. The UI can offer to continue over HTTP.
    #[error("HTTPS-Only mode: {url} is not available over HTTPS ({message})")]
    HttpsOnly {
        /// The original insecure URL.
        url: String,
        /// Why the HTTPS attempt failed.
        message: String,
    },
    /// A local I/O error (file reads, sockets after connect).
    #[error("I/O error: {0}")]
    Io(String),
    /// A local resource (`file:` path, app scheme page) does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// The server violated HTTP framing or the connection broke mid-message.
    #[error("HTTP protocol error: {0}")]
    Protocol(String),
    /// The response body could not be decoded per its `Content-Encoding`.
    #[error("content decoding failed: {0}")]
    Decoding(String),
    /// The fetch was cancelled by its owner.
    #[error("request cancelled")]
    Cancelled,
    /// The decoded body exceeded [`crate::NetConfig::max_body_size`].
    #[error("response body exceeds the {limit}-byte limit")]
    BodyTooLarge {
        /// The configured limit.
        limit: u64,
    },
    /// Cache mode `only-if-cached` and nothing usable was stored.
    #[error("no cached response is available (only-if-cached)")]
    NotCached,
    /// The [`crate::NetService`] was dropped while the fetch was running.
    #[error("the network service has shut down")]
    ServiceUnavailable,
}

impl NetError {
    /// Whether this error is a timeout of any phase.
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout { .. })
    }

    /// Whether the fetch was cancelled.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Whether the error happened while establishing a connection (DNS,
    /// TCP, TLS or the connect deadline). Used by HTTPS-Only mode to decide
    /// whether to report [`NetError::HttpsOnly`].
    pub fn is_connection_failure(&self) -> bool {
        matches!(
            self,
            Self::Dns { .. }
                | Self::Connect { .. }
                | Self::Tls { .. }
                | Self::Timeout {
                    phase: TimeoutPhase::Connect
                }
        )
    }
}

impl From<std::io::Error> for NetError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
