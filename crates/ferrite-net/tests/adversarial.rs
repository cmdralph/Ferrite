//! Adversarial robustness tests: a malicious server (and a malicious page
//! issuing requests) against the network stack. Every test runs offline
//! against the scripted local server in `common`.

// Tests may unwrap (workspace rule: no unwrap/expect outside tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Reply, TestServer};
use ferrite_net::{
    CacheMode, Destination, FetchEvent, HeaderName, HeaderValue, InterceptDecision, Method,
    NetConfig, NetError, NetService, RedirectMode, Request, RequestInfo, RequestInterceptor,
    Response, SchemeHandler, StatusCode, TimeoutPhase, Url,
};

fn service() -> Arc<NetService> {
    NetService::new(NetConfig::default()).expect("service")
}

fn service_with(config: NetConfig) -> Arc<NetService> {
    NetService::new(config).expect("service")
}

fn get(net: &NetService, url: &str) -> Result<Response, NetError> {
    net.fetch(Request::parse(url).expect("url"))
        .wait_timeout(Duration::from_secs(60))
}

fn text(response: &Response) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn raw_deflate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn brotli(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 4096, 9, 22);
        w.write_all(data).unwrap();
    }
    out
}

/// Streams a fetch, returning the decoded bytes delivered and the result.
fn stream(net: &NetService, request: Request) -> (usize, Result<(), NetError>) {
    let handle = net.fetch(request);
    let mut delivered = 0usize;
    loop {
        match handle
            .receiver()
            .recv_timeout(Duration::from_secs(60))
            .expect("fetch finished in time")
        {
            FetchEvent::Head(_) => {}
            FetchEvent::Data(bytes) => delivered += bytes.len(),
            FetchEvent::Done(result) => return (delivered, result.map(|_| ())),
        }
    }
}

fn raw_server(cases: Vec<Vec<u8>>) -> TestServer {
    let cases = Arc::new(cases);
    TestServer::start(move |r| {
        let index: usize = r.path().trim_start_matches('/').parse().unwrap_or(0);
        match cases.get(index) {
            Some(bytes) => Reply::raw(bytes.clone()),
            None => Reply::status(404),
        }
    })
}

/// Waits until the client closed every connection to `server`: a fetch that
/// failed must not leave a hyper connection task reading forever.
fn assert_connections_close(server: &TestServer, context: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.open_connection_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        server.open_connection_count(),
        0,
        "{context}: connection left open"
    );
}

fn response_bytes(head: &str, body: &[u8]) -> Vec<u8> {
    let mut out = head.as_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

// --------------------------------------------------------------------------
// Decompression bombs and content codings
// --------------------------------------------------------------------------

/// A 64 MiB payload that compresses to well under the 64 KiB cap: each bomb
/// expands about 1000x beyond `max_body_size`.
const BOMB_SIZE: usize = 64 << 20;
const BOMB_CAP: u64 = 64 << 10;

#[test]
fn decompression_bombs_stop_at_the_cap() {
    let zeros = vec![0u8; BOMB_SIZE];
    let bombs: Vec<(&str, Vec<u8>)> = vec![
        ("gzip", gzip(&zeros)),
        ("x-gzip", gzip(&zeros)),
        ("deflate", zlib(&zeros)),
        ("deflate", raw_deflate(&zeros)),
        ("br", brotli(&zeros)),
        // Nested bombs: the inner stream is itself a bomb.
        ("gzip, gzip", gzip(&gzip(&zeros))),
        ("gzip, br", brotli(&gzip(&zeros))),
        ("br, deflate", zlib(&brotli(&zeros))),
    ];
    for (encoding, body) in &bombs {
        assert!(
            (body.len() as u64) < BOMB_CAP * 2,
            "{encoding} bomb is {} bytes",
            body.len()
        );
    }
    let bombs = Arc::new(bombs);
    let shared = bombs.clone();
    let server = TestServer::start(move |r| {
        let index: usize = r.path().trim_start_matches("/b").parse().unwrap_or(0);
        let (encoding, body) = &shared[index];
        if r.target.ends_with("?chunked") {
            let chunks = body.chunks(4096).map(<[u8]>::to_vec).collect();
            Reply::status(200)
                .header("content-encoding", encoding)
                .chunked(chunks, Duration::ZERO)
        } else {
            Reply::ok(body.clone()).header("content-encoding", encoding)
        }
    });
    let net = service_with(NetConfig {
        max_body_size: BOMB_CAP,
        ..NetConfig::default()
    });
    for index in 0..bombs.len() {
        for suffix in ["", "?chunked"] {
            let started = Instant::now();
            let url = server.url(&format!("/b{index}{suffix}"));
            let (delivered, result) = stream(&net, Request::parse(&url).unwrap());
            assert_eq!(
                result,
                Err(NetError::BodyTooLarge { limit: BOMB_CAP }),
                "{} {suffix}",
                bombs[index].0
            );
            assert!(delivered as u64 <= BOMB_CAP, "{delivered} bytes delivered");
            // Decoding stops at the cap instead of inflating 64 MiB.
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{} took {:?}",
                bombs[index].0,
                started.elapsed()
            );
        }
    }
}

#[test]
fn gzip_member_flood_is_bounded() {
    // ~2 MiB of empty gzip members: no output at all, so only a bound on
    // the work per member keeps this cheap.
    let member = gzip(b"");
    let body: Vec<u8> = member
        .iter()
        .copied()
        .cycle()
        .take(member.len() * 100_000)
        .collect();
    let server =
        TestServer::start(move |_| Reply::ok(body.clone()).header("content-encoding", "gzip"));
    let net = service();
    let started = Instant::now();
    let result = get(&net, &server.url("/members"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    match result {
        Ok(response) => assert!(response.body.is_empty()),
        Err(error) => assert!(matches!(error, NetError::Decoding(_)), "{error:?}"),
    }
}

#[test]
fn invalid_and_unusual_content_codings() {
    let plain = b"plain text, not compressed".to_vec();
    let server = TestServer::start(move |r| match r.path() {
        "/gzip-garbage" => Reply::ok(plain.clone()).header("content-encoding", "gzip"),
        "/br-garbage" => Reply::ok(vec![0xffu8; 64]).header("content-encoding", "br"),
        "/deflate-garbage" => Reply::ok(vec![0xffu8; 64]).header("content-encoding", "deflate"),
        "/unknown" => Reply::ok("raw").header("content-encoding", "zstd"),
        "/mixed-unknown" => Reply::ok(gzip(b"x")).header("content-encoding", "gzip, zstd"),
        "/identity" => Reply::ok("raw").header("content-encoding", "identity"),
        "/empty-gzip" => Reply::ok(Vec::new()).header("content-encoding", "gzip"),
        "/two-lines" => Reply::ok(gzip(&gzip(b"twice")))
            .header("content-encoding", "gzip")
            .header("content-encoding", "gzip"),
        "/too-many" => Reply::ok("x").header("content-encoding", &["gzip"; 9].join(", ")),
        "/identity-flood" => {
            Reply::ok("raw").header("content-encoding", &["identity"; 2000].join(","))
        }
        "/no-content" => Reply::status(204).header("content-encoding", "gzip"),
        "/truncated" => {
            let full = gzip(&b"truncated stream ".repeat(1000));
            Reply::ok(full[..full.len() / 2].to_vec()).header("content-encoding", "gzip")
        }
        _ => Reply::status(404),
    });
    let net = service();
    for path in [
        "/gzip-garbage",
        "/br-garbage",
        "/deflate-garbage",
        "/too-many",
    ] {
        assert!(
            matches!(get(&net, &server.url(path)), Err(NetError::Decoding(_))),
            "{path}"
        );
    }
    assert_eq!(text(&get(&net, &server.url("/unknown")).unwrap()), "raw");
    // An unknown coding anywhere in the list passes the body through.
    assert_eq!(
        get(&net, &server.url("/mixed-unknown")).unwrap().body,
        gzip(b"x")
    );
    assert_eq!(text(&get(&net, &server.url("/identity")).unwrap()), "raw");
    assert_eq!(
        text(&get(&net, &server.url("/identity-flood")).unwrap()),
        "raw"
    );
    assert!(
        get(&net, &server.url("/empty-gzip"))
            .unwrap()
            .body
            .is_empty()
    );
    // Two header lines form one list (RFC 9110 §5.3).
    assert_eq!(
        text(&get(&net, &server.url("/two-lines")).unwrap()),
        "twice"
    );
    let response = get(&net, &server.url("/no-content")).unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let truncated = get(&net, &server.url("/truncated")).unwrap();
    assert!(
        b"truncated stream "
            .repeat(1000)
            .starts_with(&truncated.body)
    );
}

// --------------------------------------------------------------------------
// Response heads: size, count, encoding, framing
// --------------------------------------------------------------------------

fn quick_net() -> Arc<NetService> {
    service_with(NetConfig {
        request_timeout: Duration::from_secs(5),
        body_idle_timeout: Duration::from_secs(2),
        ..NetConfig::default()
    })
}

#[test]
fn endless_and_huge_heads_are_rejected() {
    let server = TestServer::start(|r| match r.path() {
        // Header lines forever.
        "/endless-headers" => Reply::endless(
            b"HTTP/1.1 200 OK\r\n".to_vec(),
            b"X-Filler: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n".to_vec(),
        ),
        // One header value forever.
        "/endless-value" => {
            Reply::endless(b"HTTP/1.1 200 OK\r\nX-Long: ".to_vec(), vec![b'a'; 65536])
        }
        // A status line that never ends.
        "/endless-status" => Reply::endless(b"HTTP/1.1 200 ".to_vec(), vec![b'O'; 65536]),
        // A 2 MiB reason phrase.
        "/giant-status" => {
            let mut head = b"HTTP/1.1 200 ".to_vec();
            head.extend(std::iter::repeat_n(b'K', 2 << 20));
            head.extend_from_slice(b"\r\nContent-Length: 0\r\n\r\n");
            Reply::raw(head)
        }
        // 10,000 small headers.
        "/header-flood" => {
            let mut head = b"HTTP/1.1 200 OK\r\n".to_vec();
            for i in 0..10_000 {
                head.extend_from_slice(format!("X-{i}: v\r\n").as_bytes());
            }
            head.extend_from_slice(b"Content-Length: 2\r\n\r\nok");
            Reply::raw(head)
        }
        // Many Set-Cookie headers, as some real sites send.
        "/many-headers" => {
            let mut head = b"HTTP/1.1 200 OK\r\n".to_vec();
            for i in 0..200 {
                head.extend_from_slice(format!("X-Header-{i}: value-{i}\r\n").as_bytes());
            }
            head.extend_from_slice(b"Content-Length: 2\r\n\r\nok");
            Reply::raw(head)
        }
        _ => Reply::status(404),
    });
    let net = quick_net();
    for path in [
        "/endless-headers",
        "/endless-value",
        "/endless-status",
        "/giant-status",
        "/header-flood",
    ] {
        let started = Instant::now();
        let result = get(&net, &server.url(path));
        assert!(
            matches!(result, Err(NetError::Protocol(_))),
            "{path}: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{path}");
        assert_connections_close(&server, path);
    }
    // A generous but bounded header count is accepted.
    let response = get(&net, &server.url("/many-headers")).unwrap();
    assert_eq!(text(&response), "ok");
    assert_eq!(response.head.header_str("x-header-199"), Some("value-199"));
}

#[test]
fn hostile_header_bytes() {
    let cases = vec![
        // Opaque (non-UTF-8) header bytes are kept as bytes.
        b"HTTP/1.1 200 OK\r\nX-Bin: \xff\xfe\x80\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // NUL and other controls make a header invalid; it is dropped.
        b"HTTP/1.1 200 OK\r\nX-Nul: a\x00b\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // A bare CR inside a value must not start a new header line.
        b"HTTP/1.1 200 OK\r\nX-Cr: a\rContent-Length: 100\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // Bad header names are dropped.
        b"HTTP/1.1 200 OK\r\nBad\x01Name: x\r\n(paren): y\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // obs-fold continuation lines are unfolded (RFC 9112 §5.2).
        b"HTTP/1.1 200 OK\r\nX-Folded: a\r\n b\r\n\tc\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // Bare LF line endings.
        b"HTTP/1.1 200 OK\nX-Lf: yes\nContent-Length: 2\n\nok".to_vec(),
        // A NUL in the reason phrase.
        b"HTTP/1.1 200 O\x00K\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        // Status codes outside 100-999.
        b"HTTP/1.1 099 Low\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        b"HTTP/1.1 2000 Big\r\nContent-Length: 2\r\n\r\nok".to_vec(),
    ];
    let server = raw_server(cases.clone());
    let net = quick_net();
    let response = get(&net, &server.url("/0")).unwrap();
    assert_eq!(
        response.head.headers.get("x-bin").unwrap().as_bytes(),
        b"\xff\xfe\x80"
    );
    assert_eq!(response.head.header_str("x-bin"), None);
    // httparse treats a NUL as fatal even when skipping invalid lines.
    match get(&net, &server.url("/1")) {
        Ok(response) => {
            assert_eq!(text(&response), "ok");
            assert!(response.head.headers.get("x-nul").is_none());
        }
        Err(error) => assert!(matches!(error, NetError::Protocol(_)), "{error:?}"),
    }
    match get(&net, &server.url("/2")) {
        Ok(response) => assert_eq!(text(&response), "ok"),
        Err(error) => assert!(matches!(error, NetError::Protocol(_)), "{error:?}"),
    }
    assert_eq!(text(&get(&net, &server.url("/3")).unwrap()), "ok");
    let folded = get(&net, &server.url("/4")).unwrap();
    assert_eq!(text(&folded), "ok");
    let value = folded.head.header_str("x-folded").unwrap();
    assert!(!value.contains('\r') && !value.contains('\n'), "{value:?}");
    let lf = get(&net, &server.url("/5")).unwrap();
    assert_eq!(lf.head.header_str("x-lf"), Some("yes"));
    for index in 6..cases.len() {
        // Either rejected or parsed into something sane; never a panic.
        if let Ok(response) = get(&net, &server.url(&format!("/{index}"))) {
            assert!((100..1000).contains(&response.status().as_u16()));
        }
    }
}

#[test]
fn framing_ambiguities_are_rejected() {
    let case = |head: &str, body: &[u8]| response_bytes(head, body);
    let rejected = vec![
        // Conflicting Content-Length values (RFC 9112 §6.3 item 5).
        case(
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
            b"hello!",
        ),
        case("HTTP/1.1 200 OK\r\nContent-Length: 5, 6\r\n\r\n", b"hello!"),
        case("HTTP/1.1 200 OK\r\nContent-Length: +5\r\n\r\n", b"hello"),
        case("HTTP/1.1 200 OK\r\nContent-Length: 0x5\r\n\r\n", b"hello"),
        case("HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n", b"hello"),
        case(
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\n",
            b"hello",
        ),
        // Transfer-Encoding is not allowed in HTTP/1.0.
        case(
            "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"5\r\nhello\r\n0\r\n\r\n",
        ),
        // Chunk-size overflow and malformed sizes.
        case(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"ffffffffffffffffffff\r\nhello\r\n0\r\n\r\n",
        ),
        case(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"-5\r\nhello\r\n0\r\n\r\n",
        ),
        case(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"5 5\r\nhello\r\n0\r\n\r\n",
        ),
        // Truncated bodies.
        case("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n", b"short"),
        case(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"5\r\nhello\r\n",
        ),
    ];
    let accepted: Vec<(Vec<u8>, &[u8])> = vec![
        // Identical duplicates are one length (RFC 9112 §6.3 item 5).
        (
            case(
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n",
                b"hello",
            ),
            b"hello",
        ),
        (
            case("HTTP/1.1 200 OK\r\nContent-Length: 5, 5\r\n\r\n", b"hello"),
            b"hello",
        ),
        // Transfer-Encoding overrides Content-Length (item 3).
        (
            case(
                "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"5\r\nhello\r\n0\r\n\r\n",
            ),
            b"hello",
        ),
        // A final coding other than chunked: read until close (item 4).
        (
            case(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, identity\r\n\r\n",
                b"until close",
            ),
            b"until close",
        ),
        // Trailers are consumed and ignored.
        (
            case(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"5\r\nhello\r\n0\r\nX-Trailer: 1\r\nX-Other: 2\r\n\r\n",
            ),
            b"hello",
        ),
        // Chunk extensions are ignored.
        (
            case(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"5;name=value;other\r\nhello\r\n0\r\n\r\n",
            ),
            b"hello",
        ),
    ];
    let mut cases = rejected.clone();
    cases.extend(accepted.iter().map(|(bytes, _)| bytes.clone()));
    let server = raw_server(cases);
    let net = quick_net();
    for index in 0..rejected.len() {
        let result = get(&net, &server.url(&format!("/{index}")));
        assert!(result.is_err(), "case {index} accepted: {result:?}");
    }
    for (offset, (_, expected)) in accepted.iter().enumerate() {
        let index = rejected.len() + offset;
        let response = get(&net, &server.url(&format!("/{index}"))).unwrap();
        assert_eq!(&response.body[..], *expected, "case {index}");
    }
}

#[test]
fn endless_chunk_extensions_and_trailers_are_bounded() {
    let server = TestServer::start(|r| match r.path() {
        "/extension" => Reply::endless(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;".to_vec(),
            vec![b'x'; 65536],
        ),
        "/trailers" => Reply::endless(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n".to_vec(),
            b"X-Trailer: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n".to_vec(),
        ),
        "/chunks" => Reply::endless(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            b"1\r\nx\r\n".to_vec(),
        ),
        _ => Reply::status(404),
    });
    let net = service_with(NetConfig {
        request_timeout: Duration::from_secs(5),
        body_idle_timeout: Duration::from_secs(2),
        max_body_size: 1 << 20,
        ..NetConfig::default()
    });
    for path in ["/extension", "/trailers"] {
        let started = Instant::now();
        let result = get(&net, &server.url(path));
        assert!(
            matches!(result, Err(NetError::Protocol(_))),
            "{path}: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "{path}");
        assert_connections_close(&server, path);
    }
    // Endless one-byte chunks: stopped by the body-size limit.
    assert_eq!(
        get(&net, &server.url("/chunks")).unwrap_err(),
        NetError::BodyTooLarge { limit: 1 << 20 }
    );
}

#[test]
fn informational_responses_are_skipped() {
    let early_hints = response_bytes(
        "HTTP/1.1 100 Continue\r\n\r\n\
         HTTP/1.1 103 Early Hints\r\nLink: </style.css>; rel=preload\r\nSet-Cookie: hint=1\r\n\r\n\
         HTTP/1.1 102 Processing\r\n\r\n\
         HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Final: yes\r\n\r\n",
        b"final",
    );
    let server = TestServer::start(move |r| {
        match r.path() {
        "/hints" => Reply::raw(early_hints.clone()),
        "/continue-flood" => Reply::endless(Vec::new(), b"HTTP/1.1 100 Continue\r\n\r\n".to_vec()),
        "/switching" => Reply::raw(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\r\nxyz"
                .to_vec(),
        ),
        _ => Reply::status(404),
    }
    });
    let net = service_with(NetConfig {
        request_timeout: Duration::from_secs(2),
        ..NetConfig::default()
    });
    let response = get(&net, &server.url("/hints")).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(&response), "final");
    assert_eq!(response.head.header_str("x-final"), Some("yes"));
    assert!(response.head.headers.get("link").is_none());
    // Headers of 1xx responses are never processed: no cookie was set.
    assert!(net.cookies().is_empty());

    // An endless stream of 100 Continue responses is cut off by the
    // response-head deadline instead of looping forever.
    let started = Instant::now();
    let result = get(&net, &server.url("/continue-flood"));
    assert!(result.is_err(), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_connections_close(&server, "100 Continue flood");

    // A 101 to a request that did not ask to upgrade is a network error.
    assert!(matches!(
        get(&net, &server.url("/switching")),
        Err(NetError::Protocol(_))
    ));
}

// --------------------------------------------------------------------------
// Slow and never-ending servers
// --------------------------------------------------------------------------

#[test]
fn slowloris_heads_hit_the_response_timeout() {
    let head = b"HTTP/1.1 200 OK\r\nX-Slow: ".to_vec();
    let mut slow = head.clone();
    slow.extend(std::iter::repeat_n(b'a', 1000));
    let server =
        TestServer::start(move |_| Reply::trickle(slow.clone(), Duration::from_millis(50)));
    let net = service_with(NetConfig {
        request_timeout: Duration::from_millis(1500),
        ..NetConfig::default()
    });
    let started = Instant::now();
    let result = get(&net, &server.url("/"));
    assert_eq!(
        result.unwrap_err(),
        NetError::Timeout {
            phase: TimeoutPhase::ResponseHead
        }
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(1400) && elapsed < Duration::from_secs(4),
        "{elapsed:?}"
    );
    assert_connections_close(&server, "slowloris");
}

#[test]
fn slow_and_unterminated_bodies() {
    let server = TestServer::start(move |r| match r.path() {
        // One byte every 200 ms: never idle long enough for the idle timer.
        "/trickle" => {
            Reply::status(200).chunked(vec![b"b".to_vec(); 1000], Duration::from_millis(200))
        }
        // Close-delimited body from a server that never closes.
        "/never-closes" => {
            let mut reply = Reply::status(200);
            reply.body = common::BodyKind::RawKeepAlive(
                b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nall the data".to_vec(),
            );
            reply
        }
        _ => Reply::status(404),
    });
    let net = service_with(NetConfig {
        body_idle_timeout: Duration::from_secs(1),
        ..NetConfig::default()
    });
    // The per-request deadline bounds a server that drips data forever.
    let started = Instant::now();
    let request = Request::parse(&server.url("/trickle"))
        .unwrap()
        .with_timeout(Duration::from_secs(2));
    let (delivered, result) = stream(&net, request);
    assert_eq!(
        result,
        Err(NetError::Timeout {
            phase: TimeoutPhase::Total
        })
    );
    assert!(delivered > 0 && delivered < 1000);
    assert!(started.elapsed() < Duration::from_secs(4));

    // A close-delimited body that never ends hits the idle timeout, after
    // the data that did arrive was delivered.
    let (delivered, result) = stream(&net, Request::parse(&server.url("/never-closes")).unwrap());
    assert_eq!(delivered, b"all the data".len());
    assert_eq!(
        result,
        Err(NetError::Timeout {
            phase: TimeoutPhase::BodyIdle
        })
    );
}

// --------------------------------------------------------------------------
// Connection reuse: desynchronization, pipelining
// --------------------------------------------------------------------------

#[test]
fn extra_bytes_after_a_response_never_reach_the_next_request() {
    let poison = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nCache-Control: max-age=600\r\n\r\nPOISON";
    let server = TestServer::start(move |r| {
        let smuggled = match r.path() {
            "/length" => format!("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello{poison}"),
            "/chunked" => format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n{poison}"
            ),
            "/te-and-cl" => format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n5\r\nhello\r\n0\r\n\r\n{poison}",
                "5\r\nhello\r\n0\r\n\r\n".len() + poison.len()
            ),
            "/head" => format!("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello{poison}"),
            "/no-content" => format!("HTTP/1.1 204 No Content\r\n\r\nhello{poison}"),
            "/not-modified" => format!("HTTP/1.1 304 Not Modified\r\n\r\nhello{poison}"),
            "/later" => {
                return Reply::raw_keep_alive_then(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_vec(),
                    Duration::from_millis(20),
                    poison.as_bytes().to_vec(),
                );
            }
            _ => return Reply::ok(format!("real {}", r.path())),
        };
        Reply::raw_keep_alive(smuggled.into_bytes())
    });
    let net = service();
    for (path, method) in [
        ("/length", Method::GET),
        ("/chunked", Method::GET),
        ("/te-and-cl", Method::GET),
        ("/head", Method::HEAD),
        ("/no-content", Method::GET),
        ("/not-modified", Method::GET),
        ("/later", Method::GET),
    ] {
        let first = net
            .fetch(Request::new(
                method.clone(),
                Url::parse(&server.url(path)).unwrap(),
            ))
            .wait_timeout(Duration::from_secs(10))
            .unwrap();
        if method == Method::GET && first.status() == StatusCode::OK {
            assert_eq!(text(&first), "hello", "{path}");
        }
        // Give the poison time to arrive on the idle connection.
        std::thread::sleep(Duration::from_millis(50));
        for _ in 0..2 {
            let next = get(&net, &server.url("/next")).unwrap();
            assert_eq!(text(&next), "real /next", "after {path}");
        }
    }
}

#[test]
fn requests_are_never_pipelined() {
    let server = TestServer::start(|_| Reply::ok("slow").delay(Duration::from_millis(30)));
    let net = service_with(NetConfig {
        max_connections_per_host: 2,
        ..NetConfig::default()
    });
    let handles: Vec<_> = (0..20)
        .map(|i| net.fetch(Request::parse(&server.url(&format!("/{i}"))).unwrap()))
        .collect();
    for handle in handles {
        handle.wait_timeout(Duration::from_secs(30)).unwrap();
    }
    assert!(!server.pipelined.load(Ordering::SeqCst));
    assert!(server.max_open_connections.load(Ordering::SeqCst) <= 2);
}

// --------------------------------------------------------------------------
// Redirects
// --------------------------------------------------------------------------

#[test]
fn redirects_never_reach_local_or_script_schemes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let handler: Arc<dyn SchemeHandler> = Arc::new(move |request: &Request| {
        counted.fetch_add(1, Ordering::SeqCst);
        Some(Response::html(
            request.url.clone(),
            "<h1>secret settings</h1>",
        ))
    });
    let targets = [
        "file:///etc/passwd",
        "FILE:///etc/passwd",
        "file:/etc/passwd",
        " file:///etc/hosts",
        "\tfile:///etc/hosts",
        "file://localhost/etc/passwd",
        "ferrite://settings/",
        "FERRITE://settings",
        "ferrite:settings",
        "javascript:alert(document.cookie)",
        " javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "about:blank",
        "about:config",
        "blob:http://127.0.0.1/uuid",
        "view-source:http://127.0.0.1/",
        "ftp://example.com/",
        "ws://127.0.0.1/",
    ];
    let server = TestServer::start(move |r| {
        let index: usize = r.path().trim_start_matches('/').parse().unwrap_or(0);
        match targets.get(index) {
            Some(target) => Reply::redirect(302, target),
            None => Reply::status(404),
        }
    });
    let net = service();
    net.register_scheme_handler("ferrite", handler).unwrap();
    for destination in [
        Destination::Document,
        Destination::Script,
        Destination::Iframe,
    ] {
        for (index, target) in targets.iter().enumerate() {
            let request = Request::parse(&server.url(&format!("/{index}")))
                .unwrap()
                .with_destination(destination);
            let result = net.fetch(request).wait_timeout(Duration::from_secs(10));
            assert!(
                matches!(result, Err(NetError::InvalidRedirect(_))),
                "{target} -> {result:?}"
            );
        }
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the app scheme was reached"
    );
}

#[test]
fn hostile_location_headers() {
    let long = format!("/{}", "a".repeat(60_000));
    let too_long = format!("/{}", "a".repeat(100_000));
    let server = TestServer::start(move |r| match r.path() {
        "/nul" => Reply::raw(
            b"HTTP/1.1 302 Found\r\nLocation: /a\x00b\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ),
        "/empty" => Reply::redirect(302, ""),
        "/scheme-only" => Reply::redirect(302, "http://"),
        "/space-host" => Reply::redirect(302, "http://exa mple.com/"),
        "/bad-port" => Reply::redirect(302, "http://127.0.0.1:99999/"),
        "/bad-ipv6" => Reply::redirect(302, "http://[::1/"),
        "/long" => Reply::redirect(302, &long),
        "/too-long" => Reply::redirect(302, &too_long),
        "/two-different" => Reply::status(302)
            .header("location", "/landing")
            .header("location", "http://evil.example/"),
        "/two-same" => Reply::status(302)
            .header("location", "/landing")
            .header("location", "/landing"),
        "/whitespace" => Reply::redirect(302, "   /landing   "),
        "/relative" => Reply::redirect(302, "../../landing?x=1"),
        "/query-only" if r.target.contains('?') => Reply::ok(format!("landed {}", r.target)),
        "/query-only" => Reply::redirect(302, "?only=query"),
        "/protocol-relative" => Reply::redirect(
            302,
            &format!("//{}/landing", r.header("host").unwrap_or("")),
        ),
        "/backslashes" => Reply::redirect(
            302,
            &format!("\\\\{}\\landing", r.header("host").unwrap_or("")),
        ),
        "/landing" => Reply::ok(format!("landed {}", r.target)),
        p if p.starts_with("/a") => Reply::ok(format!("landed {}", r.target)),
        _ => Reply::status(404),
    });
    let net = quick_net();
    for path in [
        "/scheme-only",
        "/space-host",
        "/bad-port",
        "/bad-ipv6",
        "/two-different",
    ] {
        assert!(
            matches!(
                get(&net, &server.url(path)),
                Err(NetError::InvalidRedirect(_))
            ),
            "{path}"
        );
    }
    // Either rejected or sanitized; a NUL never reaches the wire raw.
    if let Ok(response) = get(&net, &server.url("/nul")) {
        assert!(!text(&response).contains('\0'));
    }
    // An empty Location resolves to the current URL: a loop.
    assert!(matches!(
        get(&net, &server.url("/empty")),
        Err(NetError::TooManyRedirects { .. }) | Err(NetError::InvalidRedirect(_))
    ));
    assert!(text(&get(&net, &server.url("/long")).unwrap()).starts_with("landed /aaaa"));
    // Request targets beyond the `http` crate's 64 KiB URI limit fail
    // cleanly.
    assert!(matches!(
        get(&net, &server.url("/too-long")),
        Err(NetError::InvalidUrl(_))
    ));
    assert_eq!(
        text(&get(&net, &server.url("/two-same")).unwrap()),
        "landed /landing"
    );
    assert_eq!(
        text(&get(&net, &server.url("/whitespace")).unwrap()),
        "landed /landing"
    );
    assert_eq!(
        text(&get(&net, &server.url("/relative")).unwrap()),
        "landed /landing?x=1"
    );
    assert_eq!(
        text(&get(&net, &server.url("/query-only")).unwrap()),
        "landed /query-only?only=query"
    );
    assert_eq!(
        text(&get(&net, &server.url("/protocol-relative")).unwrap()),
        "landed /landing"
    );
    assert_eq!(
        text(&get(&net, &server.url("/backslashes")).unwrap()),
        "landed /landing"
    );
}

#[test]
fn cross_origin_redirects_strip_credentials() {
    // Two origins on one machine: 127.0.0.1 and localhost.
    let target = TestServer::start(|r| {
        Reply::ok(format!(
            "auth={} cookie={} proxy={}",
            r.header("authorization").unwrap_or("none"),
            r.header("cookie").unwrap_or("none"),
            r.header("proxy-authorization").unwrap_or("none"),
        ))
    });
    let target_url = target.url_with_host("localhost", "/t");
    let source = TestServer::start(move |r| match r.path() {
        "/cross" => Reply::redirect(307, &target_url),
        "/set" => Reply::ok("set").header("set-cookie", "session=s3cret"),
        _ => Reply::ok(format!(
            "auth={} cookie={}",
            r.header("authorization").unwrap_or("none"),
            r.header("cookie").unwrap_or("none")
        )),
    });
    let net = service();
    get(&net, &source.url("/set")).unwrap();
    let request = Request::parse(&source.url("/cross"))
        .unwrap()
        .with_header(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer secret"),
        )
        .with_header(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("author=cookie"),
        )
        .with_header(
            HeaderName::from_static("proxy-authorization"),
            HeaderValue::from_static("Basic cHJveHk="),
        );
    let response = net
        .fetch(request)
        .wait_timeout(Duration::from_secs(10))
        .unwrap();
    assert_eq!(text(&response), "auth=none cookie=none proxy=none");
    // The first hop carried both the jar cookie and the author cookie.
    let first = source
        .requests()
        .into_iter()
        .find(|r| r.path() == "/cross")
        .unwrap();
    assert!(first.header("cookie").unwrap().contains("session=s3cret"));
}

#[test]
fn one_non_ascii_cookie_does_not_drop_the_others() {
    let server = TestServer::start(|r| match r.path() {
        "/set" => Reply::ok("set")
            .header("set-cookie", "plain=1")
            .header("set-cookie", "fancy=h\u{e9}llo"),
        _ => Reply::ok(r.header("cookie").unwrap_or("none").to_string()),
    });
    let net = service();
    get(&net, &server.url("/set")).unwrap();
    assert_eq!(net.cookies().len(), 2);
    let echoed = text(&get(&net, &server.url("/echo")).unwrap());
    assert!(echoed.contains("plain=1"), "{echoed}");
    assert!(echoed.contains("fancy=h\u{e9}llo"), "{echoed}");
}

struct Recorder {
    urls: Mutex<Vec<Url>>,
    redirect_to: Option<Url>,
}

impl RequestInterceptor for Recorder {
    fn intercept(&self, info: &RequestInfo<'_>) -> InterceptDecision {
        self.urls.lock().unwrap().push(info.url.clone());
        if info.url.host_str() == Some("downgrade.example") {
            return InterceptDecision::Block {
                reason: "test".into(),
            };
        }
        match &self.redirect_to {
            Some(target) if !info.is_redirect => InterceptDecision::Redirect(target.clone()),
            _ => InterceptDecision::Allow,
        }
    }
}

#[test]
fn https_only_upgrades_redirect_downgrades() {
    let server = TestServer::start(|_| Reply::redirect(302, "http://downgrade.example/page"));
    let net = service_with(NetConfig {
        https_only: true,
        ..NetConfig::default()
    });
    let recorder = Arc::new(Recorder {
        urls: Mutex::new(Vec::new()),
        redirect_to: None,
    });
    net.set_interceptor(Some(recorder.clone()));
    let result = get(&net, &server.url("/"));
    assert!(
        matches!(result, Err(NetError::Blocked { .. })),
        "{result:?}"
    );
    let urls = recorder.urls.lock().unwrap().clone();
    assert_eq!(
        urls.last().unwrap().as_str(),
        "https://downgrade.example/page"
    );
}

#[test]
fn interceptor_redirects_cannot_reach_local_schemes() {
    let server = TestServer::start(|_| Reply::ok("network"));
    let dir = scratch_dir("intercept");
    std::fs::write(dir.join("secret.txt"), "local secret").unwrap();
    let file_url = Url::from_file_path(dir.join("secret.txt")).unwrap();
    let net = service();
    let handler: Arc<dyn SchemeHandler> =
        Arc::new(|request: &Request| Some(Response::html(request.url.clone(), "app page")));
    net.register_scheme_handler("ferrite", handler).unwrap();
    for target in [
        file_url.as_str(),
        "ferrite://settings/",
        "javascript:void(0)",
    ] {
        net.set_interceptor(Some(Arc::new(Recorder {
            urls: Mutex::new(Vec::new()),
            redirect_to: Some(Url::parse(target).unwrap()),
        })));
        let result = get(&net, &server.url("/script.js"));
        assert!(result.is_err(), "{target}: {result:?}");
    }
    // Surrogate data: URLs and other HTTP(S) URLs stay allowed.
    net.set_interceptor(Some(Arc::new(Recorder {
        urls: Mutex::new(Vec::new()),
        redirect_to: Some(Url::parse("data:text/javascript,void%200").unwrap()),
    })));
    assert_eq!(
        text(&get(&net, &server.url("/script.js")).unwrap()),
        "void 0"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------
// Local schemes requested by web content
// --------------------------------------------------------------------------

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ferrite-net-adversarial-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn web_content_cannot_load_file_or_app_schemes() {
    let dir = scratch_dir("web");
    std::fs::write(dir.join("secret.txt"), "local secret").unwrap();
    let file_url = Url::from_file_path(dir.join("secret.txt")).unwrap();
    let net = service();
    let handler: Arc<dyn SchemeHandler> =
        Arc::new(|request: &Request| Some(Response::html(request.url.clone(), "app page")));
    net.register_scheme_handler("ferrite", handler).unwrap();
    let web = Url::parse("https://evil.example/page").unwrap().origin();
    let opaque = Url::parse("data:text/html,x").unwrap().origin();
    for url in [file_url.as_str(), "ferrite://settings/"] {
        for origin in [web.clone(), opaque.clone()] {
            for destination in [Destination::Image, Destination::Iframe, Destination::Fetch] {
                let request = Request::parse(url)
                    .unwrap()
                    .with_origin(origin.clone())
                    .with_destination(destination);
                let result = net.fetch(request).wait_timeout(Duration::from_secs(10));
                assert!(
                    matches!(result, Err(NetError::Blocked { .. })),
                    "{url} from {origin:?}: {result:?}"
                );
            }
        }
        // Browser-initiated loads (address bar) and documents granted local
        // access (file: and app pages) may.
        assert!(get(&net, url).is_ok(), "{url}");
        let privileged = Request::parse(url)
            .unwrap()
            .with_origin(opaque.clone())
            .with_local_access(true);
        assert!(
            net.fetch(privileged)
                .wait_timeout(Duration::from_secs(10))
                .is_ok()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_urls_are_never_sent_as_referrers() {
    let server =
        TestServer::start(|r| Reply::ok(r.header("referer").unwrap_or("none").to_string()));
    let net = service();
    for referrer in [
        "file:///Users/someone/private/page.html",
        "ferrite://history/",
        "about:blank",
        "data:text/html,x",
    ] {
        for policy in [
            ferrite_net::ReferrerPolicy::UnsafeUrl,
            ferrite_net::ReferrerPolicy::Origin,
        ] {
            let request = Request::parse(&server.url("/"))
                .unwrap()
                .with_referrer(Url::parse(referrer).unwrap())
                .with_referrer_policy(policy);
            let response = net
                .fetch(request)
                .wait_timeout(Duration::from_secs(10))
                .unwrap();
            assert_eq!(text(&response), "none", "{referrer}");
        }
    }
}

#[test]
fn special_files_are_refused() {
    let net = service_with(NetConfig {
        max_body_size: 1 << 20,
        ..NetConfig::default()
    });
    #[cfg(unix)]
    {
        for device in ["file:///dev/zero", "file:///dev/urandom", "file:///dev/tty"] {
            let started = Instant::now();
            let result = get(&net, device);
            assert!(result.is_err(), "{device}");
            assert!(started.elapsed() < Duration::from_secs(5), "{device}");
        }
        let dir = scratch_dir("special");
        let fifo = dir.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success());
        if made {
            let started = Instant::now();
            let url = Url::from_file_path(&fifo).unwrap();
            assert!(get(&net, url.as_str()).is_err());
            assert!(started.elapsed() < Duration::from_secs(5), "a FIFO hung");
        }
        // Symlinks to regular files work; to devices they are refused; a
        // symlink loop is an error, not a hang.
        std::fs::write(dir.join("real.txt"), "real").unwrap();
        std::os::unix::fs::symlink(dir.join("real.txt"), dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", dir.join("zero.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("loop-a"), dir.join("loop-b")).unwrap();
        std::os::unix::fs::symlink(dir.join("loop-b"), dir.join("loop-a")).unwrap();
        let link = Url::from_file_path(dir.join("link.txt")).unwrap();
        assert_eq!(text(&get(&net, link.as_str()).unwrap()), "real");
        let zero = Url::from_file_path(dir.join("zero.txt")).unwrap();
        assert!(get(&net, zero.as_str()).is_err());
        let looped = Url::from_file_path(dir.join("loop-a")).unwrap();
        assert!(get(&net, looped.as_str()).is_err());
        // The directory listing survives all of it.
        let listing = get(&net, Url::from_directory_path(&dir).unwrap().as_str()).unwrap();
        assert!(text(&listing).contains("link.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }
    // Percent-encoded traversal resolves like the OS path it spells; it is
    // never an error that leaks or a panic.
    for odd in [
        "file:///%2e%2e/%2e%2e/etc/hosts",
        "file:///tmp/%2F..%2F..%2Fetc%2Fhosts",
        "file:///tmp/%00",
        "file:////etc/hosts",
        "file:///C:/Windows/win.ini",
    ] {
        let _ = get(&net, odd);
    }
}

// --------------------------------------------------------------------------
// data: URLs
// --------------------------------------------------------------------------

#[test]
fn huge_data_urls_respect_the_body_limit() {
    let net = service_with(NetConfig {
        max_body_size: 1 << 20,
        ..NetConfig::default()
    });
    let payload = "QUFB".repeat(4 << 20); // 16 MiB of base64 -> 12 MiB.
    let started = Instant::now();
    let result = get(
        &net,
        &format!("data:application/octet-stream;base64,{payload}"),
    );
    assert_eq!(
        result.unwrap_err(),
        NetError::BodyTooLarge { limit: 1 << 20 }
    );
    let percent = "%41".repeat(2 << 20);
    assert_eq!(
        get(&net, &format!("data:,{percent}")).unwrap_err(),
        NetError::BodyTooLarge { limit: 1 << 20 }
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    // Hostile MIME types never panic and fall back to text/plain.
    for url in [
        "data:text/html;charset=\"unterminated,x",
        "data:\u{0}/\u{0},x",
        "data:;;;;;;;;;;;;;;;;;;;;;;;;;;;;;,x",
        "data:text/html;base64;base64,eA==",
        "data:a/b;c=\"\\,x",
        "data:text/plain;charset=\u{ff},x",
        "data:%3b%2c,x",
    ] {
        if let Ok(response) = get(&net, url) {
            assert!(response.head.mime_type().is_some() || response.body.len() < 4);
        }
    }
}

#[test]
fn mime_parsing_never_panics() {
    // A deterministic xorshift generator over a hostile alphabet.
    let alphabet: Vec<char> = "/;=\"\\ \t\r\n,abcXYZ09-+*\u{0}\u{7f}\u{80}\u{ff}é€😀"
        .chars()
        .collect();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..20_000 {
        let len = (next() % 40) as usize;
        let input: String = (0..len)
            .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
            .collect();
        if let Some(mime) = ferrite_net::MimeType::parse(&input) {
            // Serialization round-trips.
            let again = ferrite_net::MimeType::parse(&mime.to_string());
            assert_eq!(again.as_ref(), Some(&mime), "{input:?}");
        }
        if let Ok(url) = Url::parse(&format!("data:{input},x")) {
            let _ = ferrite_net::process_data_url(&url);
        }
        let _ = ferrite_net::forgiving_base64_decode(input.as_bytes());
    }
}

// --------------------------------------------------------------------------
// Cache poisoning
// --------------------------------------------------------------------------

#[test]
fn cached_responses_do_not_replay_set_cookie() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = TestServer::start(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Reply::ok("cached")
            .header("cache-control", "max-age=600")
            .header("set-cookie", "tracker=1")
    });
    let net = service();
    get(&net, &server.url("/c")).unwrap();
    assert_eq!(net.cookies().len(), 1);
    net.cookies().clear();
    let second = get(&net, &server.url("/c")).unwrap();
    assert!(second.head.from_cache);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // The stored copy carries no Set-Cookie (RFC 9111 §3.1 lets a cache
    // omit it; Chromium does), and nothing was re-stored.
    assert!(second.head.headers.get("set-cookie").is_none());
    assert!(net.cookies().is_empty());
}

#[test]
fn credentialed_and_anonymous_responses_are_cached_apart() {
    let server = TestServer::start(|r| {
        let who = match r.header("cookie") {
            Some(cookie) => format!("personal data for {cookie}"),
            None => "public data".to_string(),
        };
        let reply = Reply::ok(who)
            .header("cache-control", "max-age=600")
            .header("access-control-allow-origin", "*");
        if r.path() == "/login" {
            reply.header("set-cookie", "user=alice")
        } else {
            reply
        }
    });
    let net = service();
    get(&net, &server.url("/login")).unwrap();
    let personal = get(&net, &server.url("/profile")).unwrap();
    assert_eq!(text(&personal), "personal data for user=alice");
    // A credential-less request (e.g. `fetch(url, {credentials: "omit"})`)
    // must not be answered with the personalized copy.
    let anonymous = net
        .fetch(
            Request::parse(&server.url("/profile"))
                .unwrap()
                .with_credentials(ferrite_net::CredentialsMode::Omit),
        )
        .wait_timeout(Duration::from_secs(10))
        .unwrap();
    assert_eq!(text(&anonymous), "public data");
    assert!(!anonymous.head.from_cache);
    // Each variant is still cached on its own.
    assert!(get(&net, &server.url("/profile")).unwrap().head.from_cache);
}

#[test]
fn not_modified_merging_is_restricted() {
    let server = TestServer::start(|r| {
        if r.header("if-none-match") == Some("\"v1\"") {
            Reply::status(304)
                .header("etag", "\"v1\"")
                .header("cache-control", "max-age=0")
                .header("content-length", "999")
                .header("content-encoding", "gzip")
                .header("x-new", "added")
                .header("set-cookie", "from304=1")
                .header("connection", "x-hop")
                .header("x-hop", "should-not-stick")
        } else {
            Reply::ok("body")
                .header("etag", "\"v1\"")
                .header("cache-control", "max-age=0")
                .header("content-type", "text/plain")
        }
    });
    let net = service();
    let first = get(&net, &server.url("/r")).unwrap();
    assert_eq!(text(&first), "body");
    let second = get(&net, &server.url("/r")).unwrap();
    assert!(second.head.revalidated);
    assert_eq!(text(&second), "body");
    let headers = &second.head.headers;
    assert_eq!(headers.get("content-length").unwrap(), "4");
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers.get("x-new").unwrap(), "added");
    assert!(
        headers.get("x-hop").is_none(),
        "Connection-listed field stored"
    );
    assert!(headers.get("set-cookie").is_none());
    // The 304 itself is a network response: its cookie is processed once.
    assert_eq!(net.cookies().len(), 1);
}

#[test]
fn cache_storage_rules_hold_against_hostile_headers() {
    let counter = Arc::new(AtomicUsize::new(0));
    let hits = counter.clone();
    let server = TestServer::start(move |r| {
        let n = hits.fetch_add(1, Ordering::SeqCst);
        let reply = Reply::ok(format!("{} {n}", r.path())).header("cache-control", "max-age=600");
        match r.path() {
            "/no-store" => reply.header("cache-control", "no-store"),
            "/vary-star" => reply.header("vary", "*"),
            "/vary-invalid" => reply.header("vary", "accept-language, bad header"),
            "/vary-cookie" => reply.header("vary", "cookie"),
            "/private" => reply.header("cache-control", "private"),
            "/set-cookie-login" => reply.header("set-cookie", "sid=1"),
            _ => reply,
        }
    });
    let net = service();
    let twice = |path: &str| {
        let a = get(&net, &server.url(path)).unwrap();
        let b = get(&net, &server.url(path)).unwrap();
        (text(&a), text(&b), b.head.from_cache)
    };
    let (a, b, cached) = twice("/no-store");
    assert!(a != b && !cached, "no-store was cached");
    let (a, b, cached) = twice("/vary-star");
    assert!(a != b && !cached, "Vary: * was cached");
    let (a, b, cached) = twice("/vary-invalid");
    assert!(a != b && !cached, "an unparsable Vary was cached");
    // A private cache may store private responses.
    let (_, _, cached) = twice("/private");
    assert!(cached);
    // Vary: Cookie re-fetches once the cookie changes.
    let (_, _, cached) = twice("/vary-cookie");
    assert!(cached);
    get(&net, &server.url("/set-cookie-login")).unwrap();
    let after_login = get(&net, &server.url("/vary-cookie")).unwrap();
    assert!(!after_login.head.from_cache);
    // A request that says no-store is neither served from nor stored in
    // the cache.
    let request = Request::parse(&server.url("/author-no-store"))
        .unwrap()
        .with_header(
            HeaderName::from_static("cache-control"),
            HeaderValue::from_static("no-store"),
        );
    net.fetch(request)
        .wait_timeout(Duration::from_secs(10))
        .unwrap();
    let after = get(&net, &server.url("/author-no-store")).unwrap();
    assert!(!after.head.from_cache);
    let reload = Request::parse(&server.url("/author-no-store"))
        .unwrap()
        .with_cache_mode(CacheMode::NoStore);
    assert!(
        !net.fetch(reload)
            .wait_timeout(Duration::from_secs(10))
            .unwrap()
            .head
            .from_cache
    );
}

// --------------------------------------------------------------------------
// Concurrency, cancellation and pool limits
// --------------------------------------------------------------------------

#[test]
fn a_thousand_concurrent_fetches_to_one_host() {
    let server = TestServer::start(|r| {
        Reply::ok(format!("done {}", r.path())).delay(Duration::from_millis(15))
    });
    // The queue (1000 requests / 6 connections * 15 ms) takes longer than
    // the response deadline; queued requests must not time out.
    let net = service_with(NetConfig {
        request_timeout: Duration::from_secs(1),
        ..NetConfig::default()
    });
    let started = Instant::now();
    let handles: Vec<_> = (0..1000)
        .map(|i| {
            let request = Request::parse(&server.url(&format!("/{i}")))
                .unwrap()
                .with_cache_mode(CacheMode::NoStore);
            (i, net.fetch(request))
        })
        .collect();
    for (i, handle) in handles {
        let response = handle.wait_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(text(&response), format!("done /{i}"));
    }
    assert!(started.elapsed() < Duration::from_secs(60));
    let max_open = server.max_open_connections.load(Ordering::SeqCst);
    assert!(max_open <= 6, "{max_open} connections");
    assert_eq!(server.request_count(), 1000);
    assert!(!server.pipelined.load(Ordering::SeqCst));
}

#[test]
fn connections_are_not_shared_across_top_level_sites() {
    let server = TestServer::start(|_| Reply::ok("tracked?"));
    let net = service();
    let fetch_for = |site: &str| {
        let request = Request::parse(&server.url("/pixel"))
            .unwrap()
            .with_destination(Destination::Image)
            .with_top_level_site(ferrite_net::Site::parse(site).unwrap());
        let response = net
            .fetch(request)
            .wait_timeout(Duration::from_secs(10))
            .unwrap();
        response.head.timing.connection_id.unwrap()
    };
    let a1 = fetch_for("https://news.example");
    let a2 = fetch_for("https://news.example");
    let b1 = fetch_for("https://shop.example");
    let b2 = fetch_for("https://shop.example");
    assert_eq!(a1, a2, "same partition reuses");
    assert_eq!(b1, b2, "same partition reuses");
    assert_ne!(a1, b1, "a connection was shared across top-level sites");
    assert_eq!(server.connection_count(), 2);
}

#[test]
fn cancellation_mid_body_frees_the_connection_slot() {
    let server = TestServer::start(|r| match r.path() {
        "/stall" => Reply::stall(1 << 20, vec![b'x'; 1000]),
        _ => Reply::ok("fresh"),
    });
    let net = service_with(NetConfig {
        max_connections_per_host: 1,
        ..NetConfig::default()
    });
    for round in 0..5 {
        let handle = net.fetch(Request::parse(&server.url("/stall")).unwrap());
        // Wait for the head and some body, then cancel mid-body.
        let mut stalled_connection = None;
        let mut got_data = false;
        while !got_data {
            match handle
                .receiver()
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
            {
                FetchEvent::Data(_) => got_data = true,
                FetchEvent::Head(head) => stalled_connection = head.timing.connection_id,
                FetchEvent::Done(result) => panic!("finished early: {result:?}"),
            }
        }
        if round % 2 == 0 {
            handle.cancel();
            loop {
                if let FetchEvent::Done(result) = handle
                    .receiver()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap()
                {
                    assert_eq!(result.unwrap_err(), NetError::Cancelled);
                    break;
                }
            }
        } else {
            drop(handle);
        }
        // The single slot is free again, and the half-read connection was
        // not reused.
        let response = get(&net, &server.url("/next")).unwrap();
        assert_eq!(text(&response), "fresh");
        assert!(stalled_connection.is_some());
        assert_ne!(response.head.timing.connection_id, stalled_connection);
    }
    // The cancelled connections were closed, not leaked.
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.open_connection_count() > 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(server.open_connection_count() <= 1);
}

#[test]
fn cancellation_while_queued() {
    let server = TestServer::start(|r| match r.path() {
        "/hang" => Reply::hang(),
        _ => Reply::ok("ok"),
    });
    let net = service_with(NetConfig {
        max_connections_per_host: 1,
        ..NetConfig::default()
    });
    let hanging = net.fetch(Request::parse(&server.url("/hang")).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    let queued: Vec<_> = (0..20)
        .map(|_| net.fetch(Request::parse(&server.url("/q")).unwrap()))
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    drop(queued);
    hanging.cancel();
    drop(hanging);
    let response = get(&net, &server.url("/after")).unwrap();
    assert_eq!(text(&response), "ok");
}

#[test]
fn redirect_bodies_cannot_stall_or_bloat() {
    let server = TestServer::start(|r| match r.path() {
        "/stalled-redirect" => {
            let mut reply = Reply::status(302);
            reply.body = common::BodyKind::RawKeepAlive(
                b"HTTP/1.1 302 Found\r\nLocation: /done\r\nContent-Length: 100000\r\n\r\npartial"
                    .to_vec(),
            );
            reply
        }
        "/huge-redirect" => Reply::redirect(302, "/done").body(vec![b'r'; 8 << 20]),
        _ => Reply::ok("done"),
    });
    let net = service();
    for path in ["/stalled-redirect", "/huge-redirect"] {
        let started = Instant::now();
        assert_eq!(
            text(&get(&net, &server.url(path)).unwrap()),
            "done",
            "{path}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{path}");
    }
}

#[test]
fn manual_redirects_are_returned_not_followed() {
    let server = TestServer::start(|_| Reply::redirect(302, "file:///etc/passwd"));
    let net = service();
    let request = Request::parse(&server.url("/"))
        .unwrap()
        .with_redirect_mode(RedirectMode::Manual);
    let response = net
        .fetch(request)
        .wait_timeout(Duration::from_secs(10))
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
}
