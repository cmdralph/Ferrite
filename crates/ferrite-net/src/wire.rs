//! Serde for what crosses the pipe between the browser and a renderer
//! process.
//!
//! The types of this crate that appear in messages derive `Serialize` and
//! `Deserialize`; the fields whose types guarantee something (URLs, header
//! names and values, methods, status codes, origins, durations) go through
//! the `with` modules below. Decoding rebuilds each value with the type's
//! own constructor, so a message can never produce a value that the type
//! itself would not: a hostile renderer gets an error, never a `Url` that
//! does not parse or a `HeaderValue` with a line break in it.
//!
//! Byte strings use serde's byte-string type, not sequences. Nothing here
//! allocates from an announced length: capacities start small and grow as
//! elements arrive, so the message's own size bounds every allocation.

use std::fmt;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::ser::{SerializeSeq, Serializer};
use serde::{Deserialize, Serialize};
use url::Url;

/// Most header lines (names counted once per value) a decoded message may
/// carry. Above [`crate::Request::MAX_HEADER_NAMES`] distinct names the
/// header map itself refuses; this bounds repeated values too.
pub(crate) const MAX_WIRE_HEADERS: usize = 16_384;

/// The most elements a decoder reserves room for before it has seen them.
const PREALLOCATE: usize = 256;

/// A byte string of any owner: serialized with `serialize_bytes`.
pub(crate) mod bytes_string {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &Bytes, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(value)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        d.deserialize_bytes(BytesVisitor)
    }
}

/// `Option<Bytes>` as an optional byte string.
pub(crate) mod option_bytes {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &Option<Bytes>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => s.serialize_some(&Wrapped(bytes)),
            None => s.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Bytes>, D::Error> {
        Option::<Unwrapped>::deserialize(d).map(|o| o.map(|Unwrapped(b)| b))
    }

    struct Wrapped<'a>(&'a Bytes);

    impl Serialize for Wrapped<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            bytes_string::serialize(self.0, s)
        }
    }

    struct Unwrapped(Bytes);

    impl<'de> Deserialize<'de> for Unwrapped {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            bytes_string::deserialize(d).map(Self)
        }
    }
}

struct BytesVisitor;

impl Visitor<'_> for BytesVisitor {
    type Value = Bytes;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a byte string")
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Bytes, E> {
        Ok(Bytes::copy_from_slice(v))
    }

    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Bytes, E> {
        Ok(Bytes::from(v))
    }
}

/// A byte string that is not shared: `Vec<u8>` as a byte string.
struct ByteBuf(Vec<u8>);

impl<'de> Deserialize<'de> for ByteBuf {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = ByteBuf;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a byte string")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<ByteBuf, E> {
                Ok(ByteBuf(v.to_vec()))
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<ByteBuf, E> {
                Ok(ByteBuf(v))
            }
        }
        d.deserialize_bytes(V)
    }
}

/// A byte string on its way out, without a copy.
struct ByteRef<'a>(&'a [u8]);

impl Serialize for ByteRef<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(self.0)
    }
}

/// A `Url` as its serialization; decoding parses it again.
pub(crate) mod url_string {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &Url, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(value.as_str())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Url, D::Error> {
        d.deserialize_str(UrlVisitor)
    }
}

/// `Vec<Url>`: a sequence of URL strings.
pub(crate) mod url_list {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &[Url], s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(value.len()))?;
        for url in value {
            seq.serialize_element(url.as_str())?;
        }
        seq.end()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Url>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<Url>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of URLs")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Url>, A::Error> {
                let mut urls = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(PREALLOCATE));
                while let Some(WireUrl(url)) = seq.next_element()? {
                    urls.push(url);
                }
                Ok(urls)
            }
        }
        d.deserialize_seq(V)
    }
}

struct WireUrl(Url);

impl<'de> Deserialize<'de> for WireUrl {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        url_string::deserialize(d).map(Self)
    }
}

struct UrlVisitor;

impl Visitor<'_> for UrlVisitor {
    type Value = Url;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an absolute URL")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Url, E> {
        Url::parse(v).map_err(|e| E::custom(format_args!("invalid URL: {e}")))
    }
}

/// An HTTP method: its token. Decoding accepts a token of at most
/// [`MAX_METHOD_LEN`] bytes, nothing else.
pub(crate) mod method {
    use super::*;

    /// No real method is longer (`UNSUBSCRIBE`, `VERSION-CONTROL` are the
    /// long ones); a longer token is a message that is not from an engine.
    const MAX_METHOD_LEN: usize = 32;

    pub(crate) fn serialize<S: Serializer>(value: &Method, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(value.as_str())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Method, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Method;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an HTTP method")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Method, E> {
                if v.len() > MAX_METHOD_LEN {
                    return Err(E::custom("invalid HTTP method"));
                }
                Method::from_bytes(v.as_bytes()).map_err(|_| E::custom("invalid HTTP method"))
            }
        }
        d.deserialize_str(V)
    }
}

/// A status code as its number (100 to 999).
pub(crate) mod status {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &StatusCode, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u16(value.as_u16())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<StatusCode, D::Error> {
        let code = u16::deserialize(d)?;
        StatusCode::from_u16(code).map_err(|_| de::Error::custom("invalid status code"))
    }
}

/// A header map as a list of (name, value) byte strings in iteration order:
/// repeated headers stay repeated and in order, values that are not UTF-8
/// stay as they are. Decoding re-validates every name and value and stops at
/// [`MAX_WIRE_HEADERS`] lines.
pub(crate) mod headers {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &HeaderMap, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(value.len()))?;
        for (name, value) in value {
            seq.serialize_element(&(ByteRef(name.as_str().as_bytes()), ByteRef(value.as_bytes())))?;
        }
        seq.end()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<HeaderMap, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HeaderMap;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of header lines")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<HeaderMap, A::Error> {
                if seq.size_hint().is_some_and(|n| n > MAX_WIRE_HEADERS) {
                    return Err(de::Error::custom("too many header lines"));
                }
                let mut map = HeaderMap::new();
                let mut lines = 0usize;
                while let Some((ByteBuf(name), ByteBuf(value))) = seq.next_element()? {
                    lines += 1;
                    if lines > MAX_WIRE_HEADERS {
                        return Err(de::Error::custom("too many header lines"));
                    }
                    let name = HeaderName::from_bytes(&name)
                        .map_err(|_| de::Error::custom("invalid header name"))?;
                    let value = HeaderValue::from_maybe_shared(Bytes::from(value))
                        .map_err(|_| de::Error::custom("invalid header value"))?;
                    map.try_append(name, value)
                        .map_err(|_| de::Error::custom("too many headers"))?;
                }
                Ok(map)
            }
        }
        d.deserialize_seq(V)
    }
}

/// `Vec<HeaderName>`: a list of names (`cors_exposed_headers`).
pub(crate) mod header_names {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(value: &[HeaderName], s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(value.len()))?;
        for name in value {
            seq.serialize_element(name.as_str())?;
        }
        seq.end()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<HeaderName>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<HeaderName>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of header names")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<HeaderName>, A::Error> {
                let mut names = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(PREALLOCATE));
                while let Some(Name(name)) = seq.next_element()? {
                    if names.len() >= MAX_WIRE_HEADERS {
                        return Err(de::Error::custom("too many header names"));
                    }
                    names.push(name);
                }
                Ok(names)
            }
        }
        d.deserialize_seq(V)
    }

    struct Name(HeaderName);

    impl<'de> Deserialize<'de> for Name {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl Visitor<'_> for V {
                type Value = Name;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a header name")
                }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Name, E> {
                    HeaderName::from_bytes(v.as_bytes())
                        .map(Name)
                        .map_err(|_| E::custom("invalid header name"))
                }
            }
            d.deserialize_str(V)
        }
    }
}

/// A time span as whole seconds and nanoseconds.
#[derive(Serialize, Deserialize)]
struct DurationWire {
    secs: u64,
    nanos: u32,
}

impl DurationWire {
    fn of(d: std::time::Duration) -> Self {
        Self {
            secs: d.as_secs(),
            nanos: d.subsec_nanos(),
        }
    }

    fn into_duration<E: de::Error>(self) -> Result<std::time::Duration, E> {
        if self.nanos >= 1_000_000_000 {
            return Err(E::custom("invalid duration"));
        }
        Ok(std::time::Duration::new(self.secs, self.nanos))
    }
}

/// A `Duration`; decoding rejects what `Duration::new` would carry over.
pub(crate) mod duration {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        value: &std::time::Duration,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        DurationWire::of(*value).serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<std::time::Duration, D::Error> {
        DurationWire::deserialize(d)?.into_duration()
    }
}

/// An optional `Duration`.
pub(crate) mod option_duration {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        value: &Option<std::time::Duration>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(DurationWire::of).serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<std::time::Duration>, D::Error> {
        Option::<DurationWire>::deserialize(d)?
            .map(DurationWire::into_duration)
            .transpose()
    }
}

/// A `SystemTime` as its offset from the Unix epoch, before or after it.
pub(crate) mod system_time {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct TimeWire {
        before_epoch: bool,
        offset: DurationWire,
    }

    pub(crate) fn serialize<S: Serializer>(value: &SystemTime, s: S) -> Result<S::Ok, S::Error> {
        let (before_epoch, offset) = match value.duration_since(UNIX_EPOCH) {
            Ok(after) => (false, after),
            Err(before) => (true, before.duration()),
        };
        TimeWire {
            before_epoch,
            offset: DurationWire::of(offset),
        }
        .serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SystemTime, D::Error> {
        let wire = TimeWire::deserialize(d)?;
        let offset: Duration = wire.offset.into_duration()?;
        let time = if wire.before_epoch {
            UNIX_EPOCH.checked_sub(offset)
        } else {
            UNIX_EPOCH.checked_add(offset)
        };
        time.ok_or_else(|| de::Error::custom("time out of range"))
    }
}

/// `url::Origin`: a tuple origin as scheme, host and port; an opaque one as
/// a marker that decodes to a new opaque origin (identity does not cross the
/// pipe; the receiver gives it its own meaning).
pub(crate) mod origin {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use url::{Host, Origin};

    use super::*;

    #[derive(Serialize, Deserialize)]
    enum HostWire {
        Domain(String),
        Ipv4(Ipv4Addr),
        Ipv6(Ipv6Addr),
    }

    #[derive(Serialize, Deserialize)]
    enum OriginWire {
        Opaque,
        Tuple {
            scheme: String,
            host: HostWire,
            port: u16,
        },
    }

    /// The schemes whose URLs have tuple origins.
    const TUPLE_SCHEMES: [&str; 5] = ["http", "https", "ws", "wss", "ftp"];

    fn to_wire(origin: &Origin) -> OriginWire {
        match origin {
            Origin::Opaque(_) => OriginWire::Opaque,
            Origin::Tuple(scheme, host, port) => OriginWire::Tuple {
                scheme: scheme.clone(),
                host: match host {
                    Host::Domain(domain) => HostWire::Domain(domain.clone()),
                    Host::Ipv4(ip) => HostWire::Ipv4(*ip),
                    Host::Ipv6(ip) => HostWire::Ipv6(*ip),
                },
                port: *port,
            },
        }
    }

    fn from_wire<E: de::Error>(wire: OriginWire) -> Result<Origin, E> {
        let OriginWire::Tuple { scheme, host, port } = wire else {
            return Ok(Origin::new_opaque());
        };
        if !TUPLE_SCHEMES.contains(&scheme.as_str()) {
            return Err(E::custom("invalid origin scheme"));
        }
        let host = match host {
            HostWire::Ipv4(ip) => Host::Ipv4(ip),
            HostWire::Ipv6(ip) => Host::Ipv6(ip),
            // Only a host that is already what the URL parser would make of
            // it: lowercase, IDNA-processed and not an address.
            HostWire::Domain(domain) => match Host::parse(&domain) {
                Ok(Host::Domain(parsed)) if parsed == domain && !domain.is_empty() => {
                    Host::Domain(domain)
                }
                _ => return Err(E::custom("invalid origin host")),
            },
        };
        Ok(Origin::Tuple(scheme, host, port))
    }

    /// `Option<Origin>`.
    pub(crate) mod option {
        use super::*;

        pub(crate) fn serialize<S: Serializer>(
            value: &Option<Origin>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            value.as_ref().map(to_wire).serialize(s)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> Result<Option<Origin>, D::Error> {
            Option::<OriginWire>::deserialize(d)?
                .map(from_wire)
                .transpose()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use ferrite_ipc::{from_bytes, to_bytes};
    use url::Origin;

    use super::*;
    use crate::error::{NetError, TimeoutPhase};
    use crate::handle::FetchEvent;
    use crate::request::{
        CacheMode, CredentialsMode, Destination, RedirectMode, Referrer, ReferrerPolicy, Request,
        RequestMode,
    };
    use crate::response::{
        CertificateInfo, FetchSummary, HttpVersion, RequestId, ResponseHead, ResponseType,
        SecurityInfo, Span, Timing,
    };
    use crate::site::Site;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
    {
        let bytes = to_bytes(value).expect("encodes");
        let back: T = from_bytes(&bytes).expect("decodes");
        assert_eq!(&back, value);
        back
    }

    fn rich_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.append("x-repeat", HeaderValue::from_static("one"));
        headers.append("content-type", HeaderValue::from_static("text/plain"));
        headers.append("x-repeat", HeaderValue::from_static("two"));
        headers.append("x-repeat", HeaderValue::from_static(""));
        headers.append(
            "x-binary",
            HeaderValue::from_bytes(&[0xff, 0xfe, b'a', 0x80, b'\t', b' ']).unwrap(),
        );
        headers
    }

    fn full_request(origin: Option<Origin>) -> Request {
        Request {
            url: url("https://user:pw@example.com:8443/a/b?q=1#frag"),
            method: Method::from_bytes(b"PATCH").unwrap(),
            headers: rich_headers(),
            body: Some(Bytes::from_static(&[0, 1, 2, 255, 254, 0])),
            destination: Destination::Xhr,
            mode: Some(RequestMode::SameOrigin),
            use_cors_preflight: true,
            redirect: RedirectMode::Manual,
            credentials: CredentialsMode::Omit,
            referrer: Referrer::Url(url("https://example.com/from?x=\u{e9}")),
            referrer_policy: ReferrerPolicy::OriginWhenCrossOrigin,
            origin,
            top_level_site: Some(Site::Tuple {
                scheme: "https".into(),
                host: "example.com".into(),
            }),
            cache_mode: CacheMode::OnlyIfCached,
            user_activated: true,
            timeout: Some(Duration::new(12, 345_678_901)),
            local_access: true,
        }
    }

    #[test]
    fn request_round_trips_with_every_field() {
        for origin in [
            Some(url("https://example.com:8443/").origin()),
            Some(url("http://example.com/").origin()),
            Some(url("http://[::1]:3000/").origin()),
            Some(url("http://127.0.0.1/").origin()),
            Some(url("ws://b\u{fc}cher.example/").origin()),
            Some(url("ftp://files.example/").origin()),
            None,
        ] {
            round_trip(&full_request(origin));
        }
        // Defaults too, and an empty body is not no body.
        round_trip(&Request::get(url("about:blank")));
        let mut empty = Request::get(url("https://example.com/"));
        empty.body = Some(Bytes::new());
        assert_eq!(round_trip(&empty).body, Some(Bytes::new()));
    }

    #[test]
    fn opaque_origins_decode_to_a_new_opaque_origin() {
        let request = full_request(Some(url("data:text/plain,hi").origin()));
        let bytes = to_bytes(&request).unwrap();
        let back: Request = from_bytes(&bytes).unwrap();
        let Some(Origin::Opaque(_)) = &back.origin else {
            panic!("an opaque origin stays opaque: {:?}", back.origin);
        };
        assert_ne!(back.origin, request.origin);
        let again: Request = from_bytes(&bytes).unwrap();
        assert_ne!(again.origin, back.origin, "each decoding is a new origin");
        let mut same = back.clone();
        same.origin = request.origin.clone();
        assert_eq!(same, request);
    }

    #[test]
    fn every_enum_of_a_request_round_trips() {
        for destination in [
            Destination::Document,
            Destination::Iframe,
            Destination::Style,
            Destination::Script,
            Destination::Image,
            Destination::Font,
            Destination::Fetch,
            Destination::Xhr,
            Destination::Other,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.destination = destination;
            round_trip(&r);
        }
        for mode in [
            RequestMode::SameOrigin,
            RequestMode::NoCors,
            RequestMode::Cors,
            RequestMode::Navigate,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.mode = Some(mode);
            round_trip(&r);
        }
        for redirect in [
            RedirectMode::Follow,
            RedirectMode::Error,
            RedirectMode::Manual,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.redirect = redirect;
            round_trip(&r);
        }
        for credentials in [
            CredentialsMode::Omit,
            CredentialsMode::SameOrigin,
            CredentialsMode::Include,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.credentials = credentials;
            round_trip(&r);
        }
        for cache in [
            CacheMode::Default,
            CacheMode::NoStore,
            CacheMode::Reload,
            CacheMode::NoCache,
            CacheMode::ForceCache,
            CacheMode::OnlyIfCached,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.cache_mode = cache;
            round_trip(&r);
        }
        for policy in [
            ReferrerPolicy::NoReferrer,
            ReferrerPolicy::NoReferrerWhenDowngrade,
            ReferrerPolicy::SameOrigin,
            ReferrerPolicy::Origin,
            ReferrerPolicy::StrictOrigin,
            ReferrerPolicy::OriginWhenCrossOrigin,
            ReferrerPolicy::StrictOriginWhenCrossOrigin,
            ReferrerPolicy::UnsafeUrl,
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.referrer_policy = policy;
            round_trip(&r);
        }
        for site in [
            Site::Opaque,
            Site::Tuple {
                scheme: "http".into(),
                host: "[::1]".into(),
            },
        ] {
            let mut r = Request::get(url("https://a.example/"));
            r.top_level_site = Some(site);
            round_trip(&r);
        }
    }

    fn timing() -> Timing {
        Timing {
            start_time: UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
            redirect: Some(Span {
                start: Duration::from_millis(1),
                end: Duration::from_millis(40),
            }),
            fetch_start: Duration::from_millis(41),
            dns: Some(Span {
                start: Duration::from_millis(41),
                end: Duration::from_micros(45_500),
            }),
            connect: Some(Span {
                start: Duration::from_millis(46),
                end: Duration::from_millis(60),
            }),
            tls: Some(Span {
                start: Duration::from_millis(60),
                end: Duration::from_millis(90),
            }),
            request_sent: Some(Duration::from_millis(91)),
            first_byte: Some(Duration::from_millis(120)),
            end: Some(Duration::from_millis(200)),
            reused_connection: true,
            connection_id: Some(u64::MAX),
        }
    }

    fn head() -> ResponseHead {
        let mut headers = rich_headers();
        headers.append("set-cookie", HeaderValue::from_static("a=b; HttpOnly"));
        ResponseHead {
            request_id: RequestId(u64::MAX - 1),
            url: url("https://example.com/final?x#y"),
            url_list: vec![
                url("http://example.com/start"),
                url("https://example.com/mid"),
                url("https://example.com/final?x#y"),
            ],
            status: StatusCode::from_u16(307).unwrap(),
            status_text: "Temporary Redirect".into(),
            headers,
            version: HttpVersion::H2,
            timing: timing(),
            security: Some(SecurityInfo {
                protocol: "TLSv1.3".into(),
                cipher_suite: "TLS13_AES_128_GCM_SHA256".into(),
                key_exchange_group: Some("X25519".into()),
                alpn: Some("h2".into()),
                resumed: true,
                certificate: Some(CertificateInfo {
                    subject: "CN=example.com".into(),
                    issuer: "CN=Example CA".into(),
                    not_before: Some("2026-01-01 00:00:00 UTC".into()),
                    not_after: None,
                    subject_alt_names: vec!["example.com".into(), "*.example.com".into()],
                    serial_number: "0a1b".into(),
                }),
                certificate_chain_length: 3,
            }),
            remote_addr: Some(SocketAddr::from(([203, 0, 113, 9], 443))),
            from_cache: true,
            revalidated: true,
            redirected: true,
            response_type: ResponseType::Cors,
            cors_exposed_headers: vec![
                HeaderName::from_static("x-repeat"),
                HeaderName::from_static("x-binary"),
            ],
        }
    }

    #[test]
    fn response_head_round_trips_with_every_field() {
        round_trip(&head());
        let mut v6 = head();
        v6.remote_addr = Some("[2001:db8::1]:8443".parse().unwrap());
        v6.security = None;
        v6.timing.start_time = UNIX_EPOCH - Duration::from_secs(5);
        v6.timing.redirect = None;
        for version in [
            HttpVersion::Http09,
            HttpVersion::Http10,
            HttpVersion::Http11,
            HttpVersion::H3,
            HttpVersion::None,
        ] {
            v6.version = version;
            round_trip(&v6);
        }
        for response_type in [
            ResponseType::Basic,
            ResponseType::Cors,
            ResponseType::Opaque,
            ResponseType::OpaqueRedirect,
        ] {
            v6.response_type = response_type;
            round_trip(&v6);
        }
        // The cors filter gives the same view on both sides.
        let back: ResponseHead = from_bytes(&to_bytes(&head()).unwrap()).unwrap();
        assert_eq!(back.visible_headers(), head().visible_headers());
    }

    #[test]
    fn summaries_and_events_round_trip() {
        let summary = FetchSummary {
            request_id: RequestId(7),
            timing: timing(),
            encoded_body_size: 1 << 40,
            decoded_body_size: u64::MAX,
        };
        round_trip(&summary);
        let events = [
            FetchEvent::Head(Box::new(head())),
            FetchEvent::Data(Bytes::from_static(&[0, 255, 128, 10, 0xc3])),
            FetchEvent::Data(Bytes::new()),
            FetchEvent::Done(Ok(Box::new(summary.clone()))),
            FetchEvent::Done(Err(NetError::Cancelled)),
        ];
        for event in &events {
            round_trip(event);
        }
        // A body chunk is one byte string: its encoding is the chunk plus
        // a few bytes of framing, not a byte per element.
        let chunk = vec![0xabu8; 100_000];
        let bytes = to_bytes(&FetchEvent::Data(Bytes::from(chunk))).unwrap();
        assert!(bytes.len() < 100_010, "{}", bytes.len());
    }

    fn every_error() -> Vec<NetError> {
        let errors = vec![
            NetError::InvalidUrl("x: relative URL without a base".into()),
            NetError::UnsupportedScheme("gopher".into()),
            NetError::Dns {
                host: "nx.example".into(),
                message: "no such host \u{2603}".into(),
            },
            NetError::Connect {
                host: "h".into(),
                message: "refused".into(),
            },
            NetError::Tls {
                host: "h".into(),
                message: "bad certificate".into(),
            },
            NetError::Timeout {
                phase: TimeoutPhase::Connect,
            },
            NetError::Timeout {
                phase: TimeoutPhase::ResponseHead,
            },
            NetError::Timeout {
                phase: TimeoutPhase::BodyIdle,
            },
            NetError::Timeout {
                phase: TimeoutPhase::Total,
            },
            NetError::TooManyRedirects { limit: 20 },
            NetError::RedirectNotAllowed {
                location: "https://e.example/".into(),
            },
            NetError::InvalidRedirect("no Location".into()),
            NetError::HeadersTooLarge,
            NetError::Blocked {
                reason: "tracker".into(),
            },
            NetError::Cors {
                reason: "missing header".into(),
            },
            NetError::HttpsOnly {
                url: "http://h/".into(),
                message: "refused".into(),
            },
            NetError::Io("broken pipe".into()),
            NetError::NotFound("/nope".into()),
            NetError::Protocol("bad chunk".into()),
            NetError::Decoding("bad gzip".into()),
            NetError::Cancelled,
            NetError::BodyTooLarge { limit: u64::MAX },
            NetError::NotCached,
            NetError::ServiceUnavailable,
        ];
        // Adding a variant fails to compile here until it is listed above.
        for error in &errors {
            match error {
                NetError::InvalidUrl(_)
                | NetError::UnsupportedScheme(_)
                | NetError::Dns { .. }
                | NetError::Connect { .. }
                | NetError::Tls { .. }
                | NetError::Timeout { .. }
                | NetError::TooManyRedirects { .. }
                | NetError::RedirectNotAllowed { .. }
                | NetError::InvalidRedirect(_)
                | NetError::HeadersTooLarge
                | NetError::Blocked { .. }
                | NetError::Cors { .. }
                | NetError::HttpsOnly { .. }
                | NetError::Io(_)
                | NetError::NotFound(_)
                | NetError::Protocol(_)
                | NetError::Decoding(_)
                | NetError::Cancelled
                | NetError::BodyTooLarge { .. }
                | NetError::NotCached
                | NetError::ServiceUnavailable => {}
            }
        }
        errors
    }

    #[test]
    fn every_net_error_round_trips() {
        for error in every_error() {
            round_trip(&error);
            round_trip(&FetchEvent::Done(Err(error)));
        }
    }

    // ---- what a hostile sender can do ----

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct U(#[serde(with = "url_string")] Url);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct M(#[serde(with = "method")] Method);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct S(#[serde(with = "status")] StatusCode);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct H(#[serde(with = "headers")] HeaderMap);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct D(#[serde(with = "duration")] Duration);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct T(#[serde(with = "system_time")] SystemTime);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct O(#[serde(with = "origin::option")] Option<Origin>);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct N(#[serde(with = "header_names")] Vec<HeaderName>);

    fn raw_headers(lines: &[(&[u8], &[u8])]) -> Vec<u8> {
        let lines: Vec<(ByteRef, ByteRef)> = lines
            .iter()
            .map(|(n, v)| (ByteRef(n), ByteRef(v)))
            .collect();
        to_bytes(&lines).unwrap()
    }

    #[test]
    fn urls_are_parsed_again() {
        assert!(from_bytes::<U>(&to_bytes("https://example.com/").unwrap()).is_ok());
        for bad in [
            "",
            "example.com",
            "http://",
            "https://exa mple.com/",
            "http://[::1",
            "\u{0}",
        ] {
            assert!(from_bytes::<U>(&to_bytes(bad).unwrap()).is_err(), "{bad:?}");
        }
        // A sloppy but parseable string comes out normalised, as a URL does.
        let U(parsed) = from_bytes(&to_bytes("HTTPS://EXAMPLE.com/a/../b").unwrap()).unwrap();
        assert_eq!(parsed.as_str(), "https://example.com/b");
    }

    #[test]
    fn methods_are_tokens() {
        for good in ["GET", "POST", "PATCH", "x-custom", "get"] {
            assert!(from_bytes::<M>(&to_bytes(good).unwrap()).is_ok(), "{good}");
        }
        for bad in [
            "",
            "GE T",
            "GET\r\n",
            "ge\u{e9}",
            "a/b",
            "(",
            &"M".repeat(10_000),
        ] {
            assert!(from_bytes::<M>(&to_bytes(bad).unwrap()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn status_codes_are_in_range() {
        for good in [100u16, 200, 204, 599, 999] {
            assert_eq!(
                from_bytes::<S>(&to_bytes(&good).unwrap())
                    .unwrap()
                    .0
                    .as_u16(),
                good
            );
        }
        for bad in [0u16, 1, 99, 1000, u16::MAX] {
            assert!(from_bytes::<S>(&to_bytes(&bad).unwrap()).is_err(), "{bad}");
        }
    }

    #[test]
    fn header_lines_are_checked() {
        let good = raw_headers(&[(b"x-a", b"1"), (b"x-a", b"\xff\x80"), (b"X-B", b"")]);
        let H(map) = from_bytes(&good).unwrap();
        assert_eq!(map.len(), 3);
        assert!(map.contains_key("x-b"), "names are lowercased");
        let bad: [(&[u8], &[u8]); 9] = [
            (b"", b"v"),
            (b"x a", b"v"),
            (b"x:a", b"v"),
            (b"x\n", b"v"),
            (b"\xff", b"v"),
            (b"x-a", b"line\nbreak"),
            (b"x-a", b"cr\rhere"),
            (b"x-a", b"nul\0"),
            (b"x-a", b"del\x7f"),
        ];
        for (name, value) in bad {
            let bytes = raw_headers(&[(name, value)]);
            assert!(from_bytes::<H>(&bytes).is_err(), "{name:?}: {value:?}");
        }
    }

    #[test]
    fn header_lines_are_bounded() {
        let lines: Vec<(&[u8], &[u8])> = (0..=MAX_WIRE_HEADERS)
            .map(|_| (&b"x-a"[..], &b"v"[..]))
            .collect();
        assert!(from_bytes::<H>(&raw_headers(&lines)).is_err());
        let lines = &lines[..MAX_WIRE_HEADERS];
        let H(map) = from_bytes(&raw_headers(lines)).unwrap();
        assert_eq!(map.len(), MAX_WIRE_HEADERS);
        // Too many distinct names for the map itself.
        let names: Vec<String> = (0..MAX_WIRE_HEADERS).map(|i| format!("x-{i}")).collect();
        let distinct: Vec<(&[u8], &[u8])> =
            names.iter().map(|n| (n.as_bytes(), &b"v"[..])).collect();
        assert!(from_bytes::<H>(&raw_headers(&distinct)).is_ok());
    }

    #[test]
    fn announced_lengths_do_not_allocate() {
        // A list that claims 2^60 elements, with nothing after it.
        let mut bytes = Vec::new();
        let mut n = 1u64 << 60;
        while n >= 0x80 {
            bytes.push((n & 0x7f) as u8 | 0x80);
            n >>= 7;
        }
        bytes.push(n as u8);
        assert!(from_bytes::<H>(&bytes).is_err());
        assert!(from_bytes::<N>(&bytes).is_err());
        assert!(from_bytes::<Request>(&bytes).is_err());
        assert!(from_bytes::<ResponseHead>(&bytes).is_err());
        assert!(from_bytes::<FetchEvent>(&bytes).is_err());
    }

    #[test]
    fn durations_and_times_cannot_overflow() {
        #[derive(Serialize)]
        struct Raw(u64, u32);
        #[derive(Serialize)]
        struct RawTime(bool, Raw);
        for (secs, nanos) in [(0, 1_000_000_000), (u64::MAX, u32::MAX), (1, u32::MAX)] {
            assert!(from_bytes::<D>(&to_bytes(&Raw(secs, nanos)).unwrap()).is_err());
        }
        assert_eq!(
            from_bytes::<D>(&to_bytes(&Raw(u64::MAX, 999_999_999)).unwrap()).unwrap(),
            D(Duration::new(u64::MAX, 999_999_999))
        );
        for before in [false, true] {
            let bytes = to_bytes(&RawTime(before, Raw(u64::MAX, 0))).unwrap();
            assert!(from_bytes::<T>(&bytes).is_err(), "before_epoch: {before}");
        }
        let bytes = to_bytes(&RawTime(true, Raw(1, 0))).unwrap();
        assert_eq!(
            from_bytes::<T>(&bytes).unwrap().0,
            UNIX_EPOCH - Duration::from_secs(1)
        );
    }

    #[derive(Debug, Serialize)]
    enum RawHost {
        Domain(String),
        Ipv4([u8; 4]),
        Ipv6([u8; 16]),
    }

    #[derive(Serialize)]
    enum RawOrigin {
        Opaque,
        Tuple {
            scheme: String,
            host: RawHost,
            port: u16,
        },
    }

    fn tuple(scheme: &str, host: RawHost, port: u16) -> Vec<u8> {
        // `Option<Origin>`: Some, then the origin.
        let mut bytes = vec![1];
        bytes.extend(
            to_bytes(&RawOrigin::Tuple {
                scheme: scheme.into(),
                host,
                port,
            })
            .unwrap(),
        );
        bytes
    }

    #[test]
    fn tuple_origins_are_re_validated() {
        let domain = |d: &str| RawHost::Domain(d.into());
        let accepted = [
            tuple("https", domain("example.com"), 443),
            tuple("http", domain("localhost"), 8080),
            tuple("ws", domain("xn--bcher-kva.example"), 80),
            tuple("http", RawHost::Ipv4([10, 0, 0, 1]), 80),
            tuple(
                "http",
                RawHost::Ipv6([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
                80,
            ),
        ];
        for bytes in &accepted {
            assert!(from_bytes::<O>(bytes).unwrap().0.is_some());
        }
        let refused = [
            ("file", domain("example.com")),
            ("ferrite", domain("compat")),
            ("data", domain("example.com")),
            ("", domain("example.com")),
            ("HTTPS", domain("example.com")),
            ("https", domain("")),
            ("https", domain("EXAMPLE.com")),
            ("https", domain("exa mple.com")),
            ("https", domain("a/b")),
            ("https", domain("127.0.0.1")),
            ("https", domain("0x7f.1")),
            ("https", domain("[::1]")),
            ("https", domain("example.com:80")),
            ("https", domain("user@example.com")),
            ("https", domain("b\u{fc}cher.example")),
        ];
        for (scheme, host) in refused {
            let label = format!("{scheme} {host:?}");
            assert!(
                from_bytes::<O>(&tuple(scheme, host, 80)).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn an_opaque_marker_decodes_to_an_opaque_origin() {
        let mut bytes = vec![1];
        bytes.extend(to_bytes(&RawOrigin::Opaque).unwrap());
        let O(origin) = from_bytes(&bytes).unwrap();
        assert!(matches!(origin, Some(Origin::Opaque(_))));
        assert_eq!(from_bytes::<O>(&[0]).unwrap(), O(None));
    }

    #[test]
    fn origins_in_real_urls_survive() {
        for u in [
            "https://example.com/",
            "http://localhost:3000/",
            "https://b\u{fc}cher.example/",
            "https://xn--bcher-kva.example/",
            "http://192.168.1.1:8080/",
            "http://[2001:db8::7]/",
            "https://a.b.c.d.example.co.uk:444/",
            "ws://sub.example/",
            "wss://sub.example:8443/",
            "ftp://f.example/",
            "blob:https://example.com/uuid",
            "https://EXAMPLE.com./",
            "https://\u{4f8b}\u{3048}.jp/",
        ] {
            let origin = url(u).origin();
            let O(back) = from_bytes(&to_bytes(&O(Some(origin.clone()))).unwrap()).unwrap();
            assert_eq!(back, Some(origin), "{u}");
        }
    }

    #[test]
    fn corrupted_messages_never_panic() {
        let encodings = [
            to_bytes(&full_request(Some(url("https://example.com/").origin()))).unwrap(),
            to_bytes(&FetchEvent::Head(Box::new(head()))).unwrap(),
            to_bytes(&FetchEvent::Done(Err(NetError::Dns {
                host: "h".into(),
                message: "m".into(),
            })))
            .unwrap(),
        ];
        for bytes in &encodings {
            for cut in 0..bytes.len() {
                let _ = from_bytes::<Request>(&bytes[..cut]);
                let _ = from_bytes::<FetchEvent>(&bytes[..cut]);
            }
            for i in 0..bytes.len() {
                for flip in [0x01u8, 0x80, 0xff] {
                    let mut copy = bytes.clone();
                    copy[i] ^= flip;
                    let _ = from_bytes::<Request>(&copy);
                    let _ = from_bytes::<FetchEvent>(&copy);
                }
            }
        }
    }

    #[test]
    fn a_canceller_runs_its_hook_once() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let canceller = crate::handle::Canceller::with_hook(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let clone = canceller.clone();
        assert!(!canceller.is_cancelled());
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        canceller.cancel();
        clone.cancel();
        canceller.cancel();
        assert!(clone.is_cancelled());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        // Without a hook it is what it was.
        let plain = crate::handle::Canceller::default();
        plain.cancel();
        assert!(plain.is_cancelled());
    }
}
