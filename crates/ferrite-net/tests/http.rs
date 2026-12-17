//! Offline integration tests against a local scripted HTTP/1.1 server.

// Tests may unwrap (workspace rule: no unwrap/expect outside tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Recorded, Reply, TestServer};
use ferrite_net::{
    CacheMode, CredentialsMode, Destination, FetchEvent, HeaderValue, HttpVersion,
    InterceptDecision, Method, NetConfig, NetError, NetObserver, NetService, RedirectMode, Request,
    RequestFinishedEvent, RequestInfo, RequestInterceptor, RequestRedirectedEvent,
    RequestStartedEvent, Response, SchemeHandler, Site, StatusCode, TimeoutPhase, Url,
};

fn service() -> Arc<NetService> {
    NetService::new(NetConfig::default()).expect("service")
}

fn service_with(config: NetConfig) -> Arc<NetService> {
    NetService::new(config).expect("service")
}

fn get(net: &NetService, url: &str) -> Result<Response, NetError> {
    net.fetch_blocking(Request::parse(url).expect("url"))
}

fn text(response: &Response) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn raw_deflate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn brotli(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
        w.write_all(data).unwrap();
    }
    out
}

#[test]
fn basic_get_with_default_headers_and_timing() {
    let server = TestServer::start(|_| Reply::ok("hello").header("content-type", "text/plain"));
    let net = service();
    let response = get(&net, &server.url("/index?q=1")).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(&response), "hello");
    assert_eq!(response.head.status_text, "OK");
    assert_eq!(response.head.version, HttpVersion::Http11);
    assert!(!response.head.redirected);
    assert_eq!(response.head.url_list.len(), 1);
    assert_eq!(response.head.mime_type().unwrap().essence(), "text/plain");
    assert_eq!(response.head.remote_addr, Some(server.addr));
    let timing = &response.head.timing;
    assert!(timing.dns.is_none(), "IP literal needs no DNS");
    assert!(timing.connect.is_some());
    assert!(timing.tls.is_none());
    assert!(timing.request_sent.is_some() && timing.first_byte.is_some());
    assert!(timing.end.is_some());
    assert!(timing.first_byte <= timing.end);

    let request = server.last();
    assert_eq!(request.method, "GET");
    assert_eq!(request.target, "/index?q=1");
    assert_eq!(
        request.header("host"),
        Some(server.addr.to_string().as_str())
    );
    assert!(request.header("user-agent").unwrap().contains("Ferrite/"));
    assert_eq!(request.header("accept"), Some("*/*"));
    assert_eq!(request.header("accept-encoding"), Some("gzip, deflate, br"));
    assert_eq!(request.header("accept-language"), Some("en-US,en;q=0.9"));
    assert!(request.header("cookie").is_none());
    assert!(request.header("referer").is_none());
}

#[test]
fn navigation_headers() {
    let server = TestServer::start(|_| Reply::ok("<p>doc"));
    let net = service();
    let request = Request::parse(&server.url("/"))
        .unwrap()
        .with_destination(Destination::Document)
        .with_user_activation(true);
    net.fetch_blocking(request).unwrap();
    let seen = server.last();
    assert_eq!(
        seen.header("accept"),
        Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    );
    assert_eq!(seen.header("upgrade-insecure-requests"), Some("1"));
    // 127.0.0.1 is potentially trustworthy, so Fetch Metadata is sent.
    assert_eq!(seen.header("sec-fetch-dest"), Some("document"));
    assert_eq!(seen.header("sec-fetch-mode"), Some("navigate"));
    assert_eq!(seen.header("sec-fetch-site"), Some("none"));
    assert_eq!(seen.header("sec-fetch-user"), Some("?1"));

    let image = Request::parse(&server.url("/i.png"))
        .unwrap()
        .with_destination(Destination::Image)
        .with_origin(Url::parse(&server.url("/")).unwrap().origin());
    net.fetch_blocking(image).unwrap();
    let seen = server.last();
    assert!(seen.header("accept").unwrap().starts_with("image/"));
    assert_eq!(seen.header("sec-fetch-dest"), Some("image"));
    assert_eq!(seen.header("sec-fetch-mode"), Some("no-cors"));
    assert_eq!(seen.header("sec-fetch-site"), Some("same-origin"));
    assert!(seen.header("upgrade-insecure-requests").is_none());
}

#[test]
fn post_sends_body_origin_and_content_length() {
    let server = TestServer::start(|r| Reply::ok(format!("{} {}", r.method, r.body.len())));
    let net = service();
    let origin = Url::parse("http://elsewhere.example/").unwrap().origin();
    let request = Request::new(Method::POST, Url::parse(&server.url("/submit")).unwrap())
        .with_body("a=1&b=2")
        .with_header(
            ferrite_net::HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        )
        .with_header(
            ferrite_net::HeaderName::from_static("connection"),
            HeaderValue::from_static("x-should-be-removed"),
        )
        .with_origin(origin);
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(text(&response), "POST 7");
    let seen = server.last();
    assert_eq!(seen.header("content-length"), Some("7"));
    assert_eq!(seen.header("origin"), Some("http://elsewhere.example"));
    assert_ne!(seen.header("connection"), Some("x-should-be-removed"));
    // POST without a body still sends Content-Length: 0.
    net.fetch_blocking(Request::new(
        Method::POST,
        Url::parse(&server.url("/e")).unwrap(),
    ))
    .unwrap();
    assert_eq!(server.last().header("content-length"), Some("0"));
}

#[test]
fn streaming_event_order() {
    let chunks: Vec<Vec<u8>> = (0..5).map(|i| vec![b'a' + i; 1000]).collect();
    let expected: Vec<u8> = chunks.concat();
    let server = TestServer::start(move |_| {
        Reply::status(200).chunked(chunks.clone(), Duration::from_millis(20))
    });
    let net = service();
    let handle = net.fetch(Request::parse(&server.url("/stream")).unwrap());
    let mut saw_head = false;
    let mut data_events = 0;
    let mut body = Vec::new();
    loop {
        match handle
            .receiver()
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
        {
            FetchEvent::Head(head) => {
                assert!(!saw_head && data_events == 0);
                saw_head = true;
                assert_eq!(head.status, StatusCode::OK);
            }
            FetchEvent::Data(bytes) => {
                assert!(saw_head);
                data_events += 1;
                body.extend_from_slice(&bytes);
            }
            FetchEvent::Done(result) => {
                let summary = result.unwrap();
                assert_eq!(summary.decoded_body_size, expected.len() as u64);
                assert_eq!(summary.request_id, handle.id());
                assert!(summary.timing.end.is_some());
                break;
            }
        }
    }
    assert_eq!(body, expected);
    assert!(
        data_events >= 2,
        "chunks arrive incrementally ({data_events})"
    );
}

fn redirect_server() -> TestServer {
    TestServer::start(|r| {
        let path = r.path().to_string();
        match path.as_str() {
            "/target" => Reply::ok(format!(
                "{} body={} type={}",
                r.method,
                String::from_utf8_lossy(&r.body),
                r.header("content-type").unwrap_or("-")
            )),
            p if p.starts_with("/r") => {
                let code: u16 = p[2..].parse().unwrap_or(302);
                Reply::redirect(code, "/target").body("redirect body")
            }
            _ => Reply::status(404),
        }
    })
}

#[test]
fn redirect_status_codes_and_method_rewriting() {
    let server = redirect_server();
    let net = service();
    let post = |code: u16, method: Method| {
        Request::new(
            method,
            Url::parse(&server.url(&format!("/r{code}"))).unwrap(),
        )
        .with_body("data")
        .with_header(
            ferrite_net::HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        )
    };
    for (code, expected) in [
        (301, "GET body= type=-"),
        (302, "GET body= type=-"),
        (303, "GET body= type=-"),
        (307, "POST body=data type=text/plain"),
        (308, "POST body=data type=text/plain"),
    ] {
        let response = net.fetch_blocking(post(code, Method::POST)).unwrap();
        assert_eq!(text(&response), expected, "status {code}");
        assert!(response.head.redirected);
        assert_eq!(response.head.url_list.len(), 2);
        assert_eq!(response.url().path(), "/target");
    }
    // Only POST is rewritten for 301/302; 303 rewrites everything but
    // GET/HEAD.
    let response = net.fetch_blocking(post(301, Method::PUT)).unwrap();
    assert_eq!(text(&response), "PUT body=data type=text/plain");
    let response = net.fetch_blocking(post(303, Method::PUT)).unwrap();
    assert_eq!(text(&response), "GET body= type=-");
    let head = Request::new(Method::HEAD, Url::parse(&server.url("/r303")).unwrap());
    let response = net.fetch_blocking(head).unwrap();
    assert_eq!(server.last().method, "HEAD");
    assert!(response.body.is_empty());
}

#[test]
fn redirect_location_resolution_and_fragments() {
    let server = TestServer::start(|r| match r.path() {
        "/a/b/start" => Reply::redirect(302, "../c?x=1"),
        "/a/c" => Reply::ok(format!("query={}", r.target)),
        "/frag" => Reply::redirect(302, "/a/c"),
        "/ownfrag" => Reply::redirect(302, "/a/c#theirs"),
        "/abs" => Reply::redirect(
            301,
            &format!("http://{}/a/c?abs", r.header("host").unwrap()),
        ),
        _ => Reply::status(404),
    });
    let net = service();
    let response = get(&net, &server.url("/a/b/start")).unwrap();
    assert_eq!(text(&response), "query=/a/c?x=1");
    let response = get(&net, &server.url("/frag#mine")).unwrap();
    assert_eq!(response.url().fragment(), Some("mine"));
    let response = get(&net, &server.url("/ownfrag#mine")).unwrap();
    assert_eq!(response.url().fragment(), Some("theirs"));
    let response = get(&net, &server.url("/abs")).unwrap();
    assert_eq!(text(&response), "query=/a/c?abs");
}

#[test]
fn redirect_loops_and_limits() {
    let server = TestServer::start(|r| match r.path() {
        "/loop" => Reply::redirect(302, "/loop"),
        p => {
            let n: u32 = p.trim_start_matches("/chain").parse().unwrap_or(0);
            if n == 0 {
                Reply::ok("end")
            } else {
                Reply::redirect(307, &format!("/chain{}", n - 1))
            }
        }
    });
    let net = service();
    let error = get(&net, &server.url("/loop")).unwrap_err();
    assert_eq!(error, NetError::TooManyRedirects { limit: 20 });
    assert_eq!(server.request_count(), 21);

    let net = service_with(NetConfig {
        max_redirects: 3,
        ..NetConfig::default()
    });
    assert_eq!(text(&get(&net, &server.url("/chain3")).unwrap()), "end");
    assert!(matches!(
        get(&net, &server.url("/chain4")),
        Err(NetError::TooManyRedirects { limit: 3 })
    ));
}

#[test]
fn redirect_modes() {
    let server = redirect_server();
    let net = service();
    let error = net
        .fetch_blocking(
            Request::parse(&server.url("/r302"))
                .unwrap()
                .with_redirect_mode(RedirectMode::Error),
        )
        .unwrap_err();
    assert!(
        matches!(error, NetError::RedirectNotAllowed { ref location } if location == "/target")
    );

    let response = net
        .fetch_blocking(
            Request::parse(&server.url("/r301"))
                .unwrap()
                .with_redirect_mode(RedirectMode::Manual),
        )
        .unwrap();
    assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(response.head.header_str("location"), Some("/target"));
    assert_eq!(text(&response), "redirect body");
    assert!(!response.head.redirected);
}

#[test]
fn invalid_redirect_targets() {
    let server = TestServer::start(|r| match r.path() {
        "/ftp" => Reply::redirect(302, "ftp://example.com/file"),
        "/data" => Reply::redirect(302, "data:text/html,<script>"),
        "/bad" => Reply::redirect(302, "http://[::bad/"),
        "/nolocation" => Reply::status(302).body("no location"),
        _ => Reply::status(404),
    });
    let net = service();
    assert!(matches!(
        get(&net, &server.url("/ftp")),
        Err(NetError::InvalidRedirect(_))
    ));
    assert!(matches!(
        get(&net, &server.url("/data")),
        Err(NetError::InvalidRedirect(_))
    ));
    assert!(matches!(
        get(&net, &server.url("/bad")),
        Err(NetError::InvalidRedirect(_))
    ));
    // A redirect status without Location is a normal response.
    let response = get(&net, &server.url("/nolocation")).unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(text(&response), "no location");
    // Redirect mode "error" rejects any redirect status (Fetch §4.4).
    let error_mode = Request::parse(&server.url("/nolocation"))
        .unwrap()
        .with_redirect_mode(RedirectMode::Error);
    assert!(matches!(
        net.fetch_blocking(error_mode),
        Err(NetError::RedirectNotAllowed { .. })
    ));
}

#[test]
fn authorization_stripped_on_cross_origin_redirect() {
    let target = TestServer::start(|r| {
        Reply::ok(format!(
            "auth={}",
            r.header("authorization").unwrap_or("none")
        ))
    });
    let target_url = target.url("/t");
    let source = TestServer::start(move |r| match r.path() {
        "/cross" => Reply::redirect(302, &target_url),
        "/same" => Reply::redirect(302, "/t"),
        _ => Reply::ok(format!(
            "auth={}",
            r.header("authorization").unwrap_or("none")
        )),
    });
    let net = service();
    let with_auth = |url: String| {
        Request::parse(&url).unwrap().with_header(
            ferrite_net::HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer secret"),
        )
    };
    let response = net.fetch_blocking(with_auth(source.url("/cross"))).unwrap();
    assert_eq!(text(&response), "auth=none");
    let response = net.fetch_blocking(with_auth(source.url("/same"))).unwrap();
    assert_eq!(text(&response), "auth=Bearer secret");
}

#[test]
fn referer_recomputed_per_hop() {
    let target = TestServer::start(|_| Reply::ok("t"));
    let target_url = target.url("/landing");
    let source = TestServer::start(move |r| match r.path() {
        "/go" => Reply::redirect(302, &target_url),
        "/strict" => {
            Reply::redirect(302, &target_url).header("referrer-policy", "bogus, no-referrer")
        }
        _ => Reply::ok("x"),
    });
    let net = service();
    let referrer = Url::parse(&source.url("/page?secret=1#frag")).unwrap();
    let request = |path: &str| {
        Request::parse(&source.url(path))
            .unwrap()
            .with_referrer(referrer.clone())
    };
    net.fetch_blocking(request("/go")).unwrap();
    assert_eq!(
        source.last().header("referer"),
        Some(source.url("/page?secret=1").as_str())
    );
    assert_eq!(
        target.last().header("referer"),
        Some(format!("{}/", source.origin()).as_str())
    );
    net.fetch_blocking(request("/strict")).unwrap();
    assert!(target.last().header("referer").is_none());
}

#[test]
fn content_encodings_are_decoded() {
    let payload: Vec<u8> = b"The quick brown fox jumps over the lazy dog. ".repeat(2000);
    let encoded = Arc::new(vec![
        ("gzip", gzip(&payload)),
        ("x-gzip", gzip(&payload)),
        ("deflate", zlib(&payload)),
        ("deflate", raw_deflate(&payload)),
        ("br", brotli(&payload)),
        ("gzip, br", brotli(&gzip(&payload))),
        ("identity", payload.clone()),
    ]);
    let bodies = encoded.clone();
    let server = TestServer::start(move |r| {
        let index: usize = r.path().trim_start_matches('/').parse().unwrap();
        let (encoding, body) = &bodies[index];
        Reply::ok(body.clone()).header("content-encoding", encoding)
    });
    let net = service();
    for (index, (encoding, body)) in encoded.iter().enumerate() {
        let handle = net.fetch(Request::parse(&server.url(&format!("/{index}"))).unwrap());
        let mut collected = Vec::new();
        let summary = loop {
            match handle
                .receiver()
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
            {
                FetchEvent::Head(head) => {
                    assert_eq!(head.header_str("content-encoding"), Some(*encoding));
                }
                FetchEvent::Data(bytes) => collected.extend_from_slice(&bytes),
                FetchEvent::Done(result) => break result.unwrap(),
            }
        };
        assert_eq!(collected, payload, "encoding {encoding}");
        assert_eq!(summary.encoded_body_size, body.len() as u64);
        assert_eq!(summary.decoded_body_size, payload.len() as u64);
    }
}

#[test]
fn chunked_gzip_streaming() {
    let payload: Vec<u8> = (0..100_000u32)
        .flat_map(|i| (i % 97).to_le_bytes())
        .collect();
    let compressed = gzip(&payload);
    let chunks: Vec<Vec<u8>> = compressed.chunks(777).map(<[u8]>::to_vec).collect();
    let server = TestServer::start(move |_| {
        Reply::status(200)
            .header("content-encoding", "gzip")
            .chunked(chunks.clone(), Duration::ZERO)
    });
    let net = service();
    let response = get(&net, &server.url("/")).unwrap();
    assert_eq!(response.body.as_ref(), payload.as_slice());
}

#[test]
fn corrupt_encoding_is_an_error() {
    let server =
        TestServer::start(|_| Reply::ok("definitely not gzip").header("content-encoding", "gzip"));
    let net = service();
    assert!(matches!(
        get(&net, &server.url("/")),
        Err(NetError::Decoding(_))
    ));
    // Unknown codings pass through untouched.
    let server =
        TestServer::start(|_| Reply::ok("raw").header("content-encoding", "zstd-experimental"));
    assert_eq!(text(&get(&net, &server.url("/")).unwrap()), "raw");
}

#[test]
fn cookies_set_and_sent_across_requests() {
    let server = TestServer::start(|r| match r.path() {
        "/set" => Reply::ok("set")
            .header("set-cookie", "a=1; Path=/")
            .header("set-cookie", "b=2; HttpOnly")
            .header("set-cookie", "scoped=3; Path=/private"),
        "/redirect-set" => Reply::redirect(302, "/check").header("set-cookie", "fromredirect=1"),
        _ => Reply::ok(format!("cookie={}", r.header("cookie").unwrap_or(""))),
    });
    let net = service();
    get(&net, &server.url("/set")).unwrap();
    assert_eq!(
        text(&get(&net, &server.url("/check")).unwrap()),
        "cookie=a=1; b=2"
    );
    assert_eq!(
        text(&get(&net, &server.url("/private/x")).unwrap()),
        "cookie=scoped=3; a=1; b=2"
    );
    let document = Url::parse(&server.url("/check")).unwrap();
    assert_eq!(net.cookies().document_cookie(&document, None), "a=1");
    // Cookies set by redirect responses apply to the next hop.
    assert_eq!(
        text(&get(&net, &server.url("/redirect-set")).unwrap()),
        "cookie=a=1; b=2; fromredirect=1"
    );
    // credentials: omit neither sends nor stores.
    let omit = Request::parse(&server.url("/check"))
        .unwrap()
        .with_credentials(CredentialsMode::Omit);
    assert_eq!(text(&net.fetch_blocking(omit).unwrap()), "cookie=");
    assert_eq!(net.cookies().all_cookies().len(), 4);
    net.cookies().clear();
    assert_eq!(text(&get(&net, &server.url("/check")).unwrap()), "cookie=");
}

#[test]
fn third_party_cookies_blocked() {
    let server = TestServer::start(|r| match r.path() {
        "/set" => Reply::ok("")
            .header("set-cookie", "tp=1; SameSite=None; Secure")
            .header("set-cookie", "lax=1"),
        _ => Reply::ok(format!("cookie={}", r.header("cookie").unwrap_or(""))),
    });
    let top = Site::parse("https://news.example").unwrap();
    let third_party = |path: &str| {
        Request::parse(&server.url(path))
            .unwrap()
            .with_destination(Destination::Image)
            .with_top_level_site(top.clone())
    };
    let net = service();
    net.fetch_blocking(third_party("/set")).unwrap();
    assert!(net.cookies().is_empty(), "blocked third-party Set-Cookie");
    // First-party cookies exist but are not sent in a third-party context.
    get(&net, &server.url("/set")).unwrap();
    assert_eq!(net.cookies().len(), 2);
    assert_eq!(
        text(&net.fetch_blocking(third_party("/check")).unwrap()),
        "cookie="
    );

    // With blocking off, cross-site requests follow SameSite rules.
    let net = service_with(NetConfig {
        block_third_party_cookies: false,
        ..NetConfig::default()
    });
    net.fetch_blocking(third_party("/set")).unwrap();
    let names: Vec<String> = net
        .cookies()
        .all_cookies()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, vec!["tp".to_string()]);
    get(&net, &server.url("/set")).unwrap();
    assert_eq!(
        text(&net.fetch_blocking(third_party("/check")).unwrap()),
        "cookie=tp=1"
    );
}

#[test]
fn cache_serves_fresh_responses() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = TestServer::start(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        Reply::ok(format!("v{n}")).header("cache-control", "max-age=60")
    });
    let net = service();
    let first = get(&net, &server.url("/c")).unwrap();
    assert!(!first.head.from_cache);
    let second = get(&net, &server.url("/c")).unwrap();
    assert!(second.head.from_cache);
    assert_eq!(text(&second), "v1");
    assert_eq!(server.request_count(), 1);
    // Partitioned by top-level site.
    let other_partition = Request::parse(&server.url("/c"))
        .unwrap()
        .with_top_level_site(Site::parse("https://other.example").unwrap());
    assert_eq!(text(&net.fetch_blocking(other_partition).unwrap()), "v2");
    // Reload bypasses the lookup but stores the result.
    let reload = Request::parse(&server.url("/c"))
        .unwrap()
        .with_cache_mode(CacheMode::Reload);
    assert_eq!(text(&net.fetch_blocking(reload).unwrap()), "v3");
    assert_eq!(server.last().header("cache-control"), Some("no-cache"));
    assert_eq!(server.last().header("pragma"), Some("no-cache"));
    assert_eq!(text(&get(&net, &server.url("/c")).unwrap()), "v3");
    // no-store neither reads nor writes.
    let no_store = Request::parse(&server.url("/c"))
        .unwrap()
        .with_cache_mode(CacheMode::NoStore);
    assert_eq!(text(&net.fetch_blocking(no_store).unwrap()), "v4");
    assert_eq!(text(&get(&net, &server.url("/c")).unwrap()), "v3");
    assert!(net.cache().stats().entries >= 2);
    net.cache().clear();
    assert_eq!(text(&get(&net, &server.url("/c")).unwrap()), "v5");
}

#[test]
fn cache_revalidates_with_etag_and_last_modified() {
    let server = TestServer::start(|r| match r.path() {
        "/etag" => {
            if r.header("if-none-match") == Some("\"abc\"") {
                Reply::status(304)
                    .header("x-freshened", "yes")
                    .header("etag", "\"abc\"")
            } else {
                Reply::ok("payload")
                    .header("etag", "\"abc\"")
                    .header("cache-control", "no-cache")
                    .header("x-freshened", "no")
            }
        }
        "/lm" => {
            if r.header("if-modified-since") == Some("Wed, 21 Oct 2015 07:28:00 GMT") {
                Reply::status(304)
            } else {
                Reply::ok("dated")
                    .header("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT")
                    .header("cache-control", "max-age=0")
            }
        }
        _ => Reply::status(404),
    });
    let net = service();
    let first = get(&net, &server.url("/etag")).unwrap();
    assert_eq!(first.head.header_str("x-freshened"), Some("no"));
    let second = get(&net, &server.url("/etag")).unwrap();
    assert_eq!(server.last().header("if-none-match"), Some("\"abc\""));
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(text(&second), "payload");
    assert!(second.head.from_cache && second.head.revalidated);
    assert_eq!(second.head.header_str("x-freshened"), Some("yes"));
    assert_eq!(server.request_count(), 2);

    get(&net, &server.url("/lm")).unwrap();
    let again = get(&net, &server.url("/lm")).unwrap();
    assert_eq!(
        server.last().header("if-modified-since"),
        Some("Wed, 21 Oct 2015 07:28:00 GMT")
    );
    assert_eq!(text(&again), "dated");
    assert!(again.head.revalidated);

    // force-cache uses the stale entry without contacting the server.
    let before = server.request_count();
    let forced = net
        .fetch_blocking(
            Request::parse(&server.url("/lm"))
                .unwrap()
                .with_cache_mode(CacheMode::ForceCache),
        )
        .unwrap();
    assert!(forced.head.from_cache && !forced.head.revalidated);
    assert_eq!(server.request_count(), before);
    // only-if-cached with nothing stored fails.
    let error = net
        .fetch_blocking(
            Request::parse(&server.url("/never"))
                .unwrap()
                .with_cache_mode(CacheMode::OnlyIfCached),
        )
        .unwrap_err();
    assert_eq!(error, NetError::NotCached);
    // Author conditional headers bypass the cache (Fetch §4.6 step 8.13).
    let conditional = Request::parse(&server.url("/etag")).unwrap().with_header(
        ferrite_net::HeaderName::from_static("if-none-match"),
        HeaderValue::from_static("\"abc\""),
    );
    let response = net.fetch_blocking(conditional).unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
}

#[test]
fn cache_respects_vary_and_no_store() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = TestServer::start(move |r| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        match r.path() {
            "/vary" => Reply::ok(format!("{}-{n}", r.header("accept-language").unwrap_or("")))
                .header("cache-control", "max-age=60")
                .header("vary", "Accept-Language"),
            "/nostore" => Reply::ok(format!("{n}")).header("cache-control", "no-store, max-age=60"),
            _ => Reply::status(404),
        }
    });
    let net = service();
    let lang = |l: &'static str| {
        Request::parse(&server.url("/vary")).unwrap().with_header(
            ferrite_net::HeaderName::from_static("accept-language"),
            HeaderValue::from_static(l),
        )
    };
    let en = text(&net.fetch_blocking(lang("en")).unwrap());
    assert_eq!(text(&net.fetch_blocking(lang("en")).unwrap()), en);
    let fr = text(&net.fetch_blocking(lang("fr")).unwrap());
    assert!(fr.starts_with("fr-"));
    assert_eq!(text(&net.fetch_blocking(lang("fr")).unwrap()), fr);
    assert_eq!(server.request_count(), 2);

    let a = text(&get(&net, &server.url("/nostore")).unwrap());
    let b = text(&get(&net, &server.url("/nostore")).unwrap());
    assert_ne!(a, b);
}

#[test]
fn unsafe_methods_invalidate_the_cache() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = TestServer::start(move |r| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        if r.method == "POST" {
            Reply::ok("posted")
        } else {
            Reply::ok(format!("{n}")).header("cache-control", "max-age=60")
        }
    });
    let net = service();
    let first = text(&get(&net, &server.url("/res")).unwrap());
    assert_eq!(text(&get(&net, &server.url("/res")).unwrap()), first);
    net.fetch_blocking(Request::new(
        Method::POST,
        Url::parse(&server.url("/res")).unwrap(),
    ))
    .unwrap();
    assert_ne!(text(&get(&net, &server.url("/res")).unwrap()), first);
}

struct Blocker {
    seen: Mutex<Vec<(String, bool, bool)>>,
    target: String,
}

impl RequestInterceptor for Blocker {
    fn intercept(&self, info: &RequestInfo<'_>) -> InterceptDecision {
        self.seen.lock().unwrap().push((
            info.url.path().to_string(),
            info.is_third_party,
            info.is_redirect,
        ));
        match info.url.path() {
            p if p.starts_with("/ads/") => InterceptDecision::Block {
                reason: "EasyList: /ads/".into(),
            },
            "/old" => InterceptDecision::Redirect(Url::parse(&self.target).unwrap()),
            "/tracker.js" => InterceptDecision::Redirect(
                Url::parse("data:text/javascript,(function(){})()").unwrap(),
            ),
            _ => InterceptDecision::Allow,
        }
    }
}

#[test]
fn interception_blocks_and_redirects() {
    let server = TestServer::start(|r| Reply::ok(format!("served {}", r.path())));
    let net = service();
    let blocker = Arc::new(Blocker {
        seen: Mutex::new(Vec::new()),
        target: server.url("/new"),
    });
    net.set_interceptor(Some(blocker.clone()));
    let error = get(&net, &server.url("/ads/banner.png")).unwrap_err();
    assert_eq!(
        error,
        NetError::Blocked {
            reason: "EasyList: /ads/".into()
        }
    );
    assert_eq!(server.request_count(), 0);
    let response = get(&net, &server.url("/old")).unwrap();
    assert_eq!(text(&response), "served /new");
    assert!(response.head.redirected);
    let surrogate = get(&net, &server.url("/tracker.js")).unwrap();
    assert_eq!(text(&surrogate), "(function(){})()");
    assert_eq!(
        surrogate.head.mime_type().unwrap().essence(),
        "text/javascript"
    );

    let third_party = Request::parse(&server.url("/x"))
        .unwrap()
        .with_top_level_site(Site::parse("https://news.example").unwrap());
    net.fetch_blocking(third_party).unwrap();
    let seen = blocker.seen.lock().unwrap().clone();
    assert!(seen.contains(&("/new".to_string(), false, true)));
    assert!(seen.contains(&("/x".to_string(), true, false)));
    net.set_interceptor(None);
    assert_eq!(
        text(&get(&net, &server.url("/ads/x")).unwrap()),
        "served /ads/x"
    );
}

#[derive(Default)]
struct Recorder {
    started: Mutex<Vec<RequestStartedEvent>>,
    redirected: Mutex<Vec<RequestRedirectedEvent>>,
    finished: Mutex<Vec<RequestFinishedEvent>>,
}

impl NetObserver for Recorder {
    fn request_started(&self, event: &RequestStartedEvent) {
        self.started.lock().unwrap().push(event.clone());
    }
    fn request_redirected(&self, event: &RequestRedirectedEvent) {
        self.redirected.lock().unwrap().push(event.clone());
    }
    fn request_finished(&self, event: &RequestFinishedEvent) {
        self.finished.lock().unwrap().push(event.clone());
    }
}

#[test]
fn observers_see_every_request() {
    let server = redirect_server();
    let net = service();
    let recorder = Arc::new(Recorder::default());
    net.add_observer(recorder.clone());
    let response = get(&net, &server.url("/r302")).unwrap();
    let _ = get(&net, "data:,hi").unwrap();
    net.set_interceptor(Some(Arc::new(Blocker {
        seen: Mutex::new(Vec::new()),
        target: String::new(),
    })));
    let _ = get(&net, &server.url("/ads/x"));

    let started = recorder.started.lock().unwrap();
    let finished = recorder.finished.lock().unwrap();
    let redirected = recorder.redirected.lock().unwrap();
    assert_eq!(started.len(), 3);
    assert_eq!(finished.len(), 3);
    assert_eq!(redirected.len(), 1);
    assert_eq!(redirected[0].status, StatusCode::FOUND);
    let first = &finished[0];
    assert_eq!(first.id, response.head.request_id);
    assert_eq!(first.status, Some(StatusCode::OK));
    assert_eq!(first.url_list.len(), 2);
    assert!(first.timing.end.is_some() && first.timing.redirect.is_some());
    assert!(first.request_headers.contains_key("user-agent"));
    assert_eq!(first.decoded_body_size, response.body.len() as u64);
    assert!(first.error.is_none());
    assert_eq!(finished[1].version, Some(HttpVersion::None));
    assert!(matches!(finished[2].error, Some(NetError::Blocked { .. })));
}

#[test]
fn response_and_body_timeouts() {
    let server = TestServer::start(|r| match r.path() {
        "/hang" => Reply::hang(),
        "/stall" => Reply::stall(1000, "partial"),
        "/slow" => Reply::ok("late").delay(Duration::from_secs(5)),
        _ => Reply::ok("ok"),
    });
    let net = service_with(NetConfig {
        request_timeout: Duration::from_millis(300),
        body_idle_timeout: Duration::from_millis(300),
        ..NetConfig::default()
    });
    let started = Instant::now();
    assert_eq!(
        get(&net, &server.url("/hang")).unwrap_err(),
        NetError::Timeout {
            phase: TimeoutPhase::ResponseHead
        }
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        get(&net, &server.url("/stall")).unwrap_err(),
        NetError::Timeout {
            phase: TimeoutPhase::BodyIdle
        }
    );
    let net = service();
    let error = net
        .fetch_blocking(
            Request::parse(&server.url("/slow"))
                .unwrap()
                .with_timeout(Duration::from_millis(200)),
        )
        .unwrap_err();
    assert_eq!(
        error,
        NetError::Timeout {
            phase: TimeoutPhase::Total
        }
    );
}

#[test]
fn connection_refused() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let net = service();
    let error = get(&net, &format!("http://{addr}/")).unwrap_err();
    assert!(matches!(error, NetError::Connect { .. }), "{error:?}");
}

#[test]
fn cancellation() {
    let server = TestServer::start(|_| Reply::ok("late").delay(Duration::from_secs(10)));
    let net = service();
    let handle = net.fetch(Request::parse(&server.url("/slow")).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    handle.cancel();
    match handle
        .receiver()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
    {
        FetchEvent::Done(Err(NetError::Cancelled)) => {}
        other => panic!("unexpected {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(2));

    // Cancel mid-body.
    let chunks: Vec<Vec<u8>> = (0..100).map(|_| vec![b'x'; 1000]).collect();
    let server = TestServer::start(move |_| {
        Reply::status(200).chunked(chunks.clone(), Duration::from_millis(50))
    });
    let handle = net.fetch(Request::parse(&server.url("/")).unwrap());
    let canceller = handle.canceller();
    let mut got_data = false;
    loop {
        match handle
            .receiver()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
        {
            FetchEvent::Head(_) => {}
            FetchEvent::Data(_) => {
                if !got_data {
                    got_data = true;
                    canceller.cancel();
                }
            }
            FetchEvent::Done(result) => {
                assert_eq!(result.unwrap_err(), NetError::Cancelled);
                break;
            }
        }
    }
    // Dropping a handle cancels its fetch without disturbing the service.
    drop(net.fetch(Request::parse(&server.url("/")).unwrap()));
    assert!(get(&net, "data:,still-working").is_ok());
}

#[test]
fn large_bodies_and_size_limits() {
    const SIZE: usize = 24 << 20;
    let body = Arc::new(vec![7u8; SIZE]);
    let shared = body.clone();
    let server = TestServer::start(move |r| match r.path() {
        "/big" => Reply::ok((*shared).clone()),
        "/big-chunked" => Reply::status(200).chunked(vec![vec![1u8; 1 << 20]; 4], Duration::ZERO),
        "/bomb" => Reply::ok(gzip(&vec![0u8; 16 << 20])).header("content-encoding", "gzip"),
        _ => Reply::status(404),
    });
    let net = service();
    let handle = net.fetch(Request::parse(&server.url("/big")).unwrap());
    let mut total = 0usize;
    let mut chunks = 0;
    loop {
        match handle
            .receiver()
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
        {
            FetchEvent::Head(_) => {}
            FetchEvent::Data(bytes) => {
                total += bytes.len();
                chunks += 1;
            }
            FetchEvent::Done(result) => {
                result.unwrap();
                break;
            }
        }
    }
    assert_eq!(total, SIZE);
    assert!(chunks > 10);

    let limited = service_with(NetConfig {
        max_body_size: 1 << 20,
        ..NetConfig::default()
    });
    let limit = NetError::BodyTooLarge { limit: 1 << 20 };
    assert_eq!(get(&limited, &server.url("/big")).unwrap_err(), limit);
    assert_eq!(
        get(&limited, &server.url("/big-chunked")).unwrap_err(),
        limit
    );
    assert_eq!(get(&limited, &server.url("/bomb")).unwrap_err(), limit);
}

#[test]
fn malformed_responses_never_panic() {
    let cases: Vec<Vec<u8>> = vec![
        b"garbage\r\n\r\n".to_vec(),
        b"HTTP/1.1 abc OK\r\n\r\n".to_vec(),
        b"HTTP/1.1 999999 Huge\r\ncontent-length: 0\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort".to_vec(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nhello\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nX-Bad: \x01\x02\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        b"HTTP/1.1 200 OK\r\nBad Header Name: x\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        b"HTTP/1.1 200 OK\r\nX-Folded: a\r\n b\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Encoding: br\r\nContent-Length: 4\r\n\r\n\xff\xff\xff\xff".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip, gzip, gzip, gzip, gzip, gzip, gzip, gzip, gzip\r\nContent-Length: 1\r\n\r\nx".to_vec(),
        b"HTTP/1.1 302 Found\r\nLocation: \xff\xfe\r\nContent-Length: 0\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nSet-Cookie: \xff\xfe=\x80; Domain=\xc3\r\nContent-Length: 0\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=\"\r\nContent-Length: 0\r\n\r\n".to_vec(),
        b"hello world".to_vec(),
        b"\x00\x01\x02\x03".to_vec(),
        b"HTTP/1.1 200 OK\r\n".to_vec(),
        {
            let mut huge = b"HTTP/1.1 200 OK\r\nX-Huge: ".to_vec();
            huge.extend(std::iter::repeat_n(b'a', 2 << 20));
            huge.extend_from_slice(b"\r\n\r\n");
            huge
        },
        Vec::new(),
    ];
    let cases = Arc::new(cases);
    let shared = cases.clone();
    let server = TestServer::start(move |r| {
        let index: usize = r.path().trim_start_matches('/').parse().unwrap_or(0);
        if shared[index].is_empty() {
            Reply::close_without_response()
        } else {
            Reply::raw(shared[index].clone())
        }
    });
    let net = service_with(NetConfig {
        request_timeout: Duration::from_secs(5),
        body_idle_timeout: Duration::from_secs(2),
        ..NetConfig::default()
    });
    let mut errors = 0;
    for index in 0..cases.len() {
        match get(&net, &server.url(&format!("/{index}"))) {
            Ok(response) => {
                let _ = response.head.mime_type();
            }
            Err(_) => errors += 1,
        }
    }
    assert!(errors >= 8, "most malformed responses fail ({errors})");
    // The service still works afterwards.
    let ok = TestServer::start(|_| Reply::ok("fine"));
    assert_eq!(text(&get(&net, &ok.url("/")).unwrap()), "fine");
}

#[test]
fn connections_are_reused() {
    let server = TestServer::start(|r| match r.path() {
        "/close" => Reply::ok("closing").close(),
        _ => Reply::ok("keep"),
    });
    let net = service();
    let first = get(&net, &server.url("/a")).unwrap();
    let second = get(&net, &server.url("/b")).unwrap();
    assert_eq!(server.connection_count(), 1);
    assert!(!first.head.timing.reused_connection);
    assert!(second.head.timing.reused_connection);
    assert!(second.head.timing.connect.is_none());
    assert_eq!(
        first.head.timing.connection_id,
        second.head.timing.connection_id
    );
    get(&net, &server.url("/close")).unwrap();
    get(&net, &server.url("/c")).unwrap();
    assert_eq!(server.connection_count(), 2);
    let requests = server.requests();
    assert_eq!(requests[0].connection, requests[1].connection);
}

#[test]
fn per_host_connection_limit() {
    let server = TestServer::start(|_| Reply::ok("slow").delay(Duration::from_millis(200)));
    let net = service();
    let handles: Vec<_> = (0..12)
        .map(|i| net.fetch(Request::parse(&server.url(&format!("/{i}"))).unwrap()))
        .collect();
    for handle in handles {
        handle.wait().unwrap();
    }
    let max_open = server.max_open_connections.load(Ordering::SeqCst);
    assert!(max_open <= 6, "at most 6 connections per host ({max_open})");
    assert_eq!(server.request_count(), 12);
}

#[test]
fn local_schemes() {
    let net = service();
    let response = get(&net, "data:text/html;charset=utf-8,%3Cb%3Ehi%3C%2Fb%3E").unwrap();
    assert_eq!(text(&response), "<b>hi</b>");
    assert_eq!(
        response.head.header_str("content-type"),
        Some("text/html;charset=utf-8")
    );
    assert_eq!(response.head.version, HttpVersion::None);
    assert!(matches!(
        get(&net, "data:nocomma"),
        Err(NetError::InvalidUrl(_))
    ));

    let blank = get(&net, "about:blank").unwrap();
    assert_eq!(blank.status(), StatusCode::OK);
    assert!(blank.body.is_empty());
    assert_eq!(blank.head.mime_type().unwrap().essence(), "text/html");
    assert!(matches!(
        get(&net, "about:config"),
        Err(NetError::NotFound(_))
    ));
    assert_eq!(
        get(&net, "gopher://example.com/").unwrap_err(),
        NetError::UnsupportedScheme("gopher".into())
    );
    assert!(matches!(
        get(&net, "ferrite://settings"),
        Err(NetError::UnsupportedScheme(_))
    ));
}

#[test]
fn file_scheme() {
    let dir = std::env::temp_dir().join(format!("ferrite-net-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub dir")).unwrap();
    std::fs::write(dir.join("page.html"), "<h1>local</h1>").unwrap();
    // `<` and `>` are not allowed in Windows file names.
    let odd_name = if cfg!(windows) {
        "data &'.json"
    } else {
        "data <&>.json"
    };
    std::fs::write(dir.join("sub dir").join(odd_name), "{}").unwrap();
    let net = service();

    let page = Url::from_file_path(dir.join("page.html")).unwrap();
    let response = get(&net, page.as_str()).unwrap();
    assert_eq!(text(&response), "<h1>local</h1>");
    assert_eq!(response.head.header_str("content-type"), Some("text/html"));
    assert!(response.head.headers.contains_key("last-modified"));

    let listing = get(&net, Url::from_directory_path(&dir).unwrap().as_str()).unwrap();
    let html = text(&listing);
    assert!(
        html.contains("page.html") && html.contains("sub dir/"),
        "{html}"
    );
    let nested = get(
        &net,
        Url::from_directory_path(dir.join("sub dir"))
            .unwrap()
            .as_str(),
    )
    .unwrap();
    let escaped = if cfg!(windows) {
        "data &amp;&#39;.json"
    } else {
        "data &lt;&amp;&gt;.json"
    };
    assert!(text(&nested).contains(escaped), "{}", text(&nested));
    let encoded = Url::from_file_path(dir.join("sub dir").join(odd_name)).unwrap();
    assert!(encoded.as_str().contains("%20"));
    assert_eq!(text(&get(&net, encoded.as_str()).unwrap()), "{}");

    let missing = Url::from_file_path(dir.join("missing.txt")).unwrap();
    assert!(matches!(
        get(&net, missing.as_str()),
        Err(NetError::NotFound(_))
    ));
    for odd in [
        "file:///%00/../x",
        "file:///dev/null/../../..",
        "file://remote.example/share/x",
        "file:///%FF%FE",
        "file:",
    ] {
        let _ = get(&net, odd);
    }
    let limited = service_with(NetConfig {
        max_body_size: 4,
        ..NetConfig::default()
    });
    assert!(matches!(
        get(&limited, page.as_str()),
        Err(NetError::BodyTooLarge { .. })
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ferrite_scheme_handler() {
    let net = service();
    let handler: Arc<dyn SchemeHandler> =
        Arc::new(|request: &Request| match request.url.host_str() {
            Some("settings") => Some(Response::html(request.url.clone(), "<h1>Settings</h1>")),
            _ => None,
        });
    net.register_scheme_handler("ferrite", handler.clone())
        .unwrap();
    let response = get(&net, "ferrite://settings/").unwrap();
    assert_eq!(text(&response), "<h1>Settings</h1>");
    assert_eq!(response.head.mime_type().unwrap().essence(), "text/html");
    assert!(matches!(
        get(&net, "ferrite://nope/"),
        Err(NetError::NotFound(_))
    ));
    assert!(
        net.register_scheme_handler("http", handler.clone())
            .is_err()
    );
    assert!(
        net.register_scheme_handler("data", handler.clone())
            .is_err()
    );
    assert!(net.register_scheme_handler("bad scheme", handler).is_err());
}

#[test]
fn fetch_async_works_from_any_executor() {
    let server = TestServer::start(|_| Reply::ok("async"));
    let net = service();
    let response =
        futures::executor::block_on(net.fetch_async(Request::parse(&server.url("/")).unwrap()))
            .unwrap();
    assert_eq!(text(&response), "async");
}

#[test]
fn callback_sink() {
    let server = TestServer::start(|_| Reply::ok("callback"));
    let net = service();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut body = Vec::new();
    net.fetch_with_callback(Request::parse(&server.url("/")).unwrap(), move |event| {
        match event {
            FetchEvent::Data(bytes) => body.extend_from_slice(&bytes),
            FetchEvent::Done(result) => {
                let _ = sender.send((result.is_ok(), body.clone()));
            }
            FetchEvent::Head(_) => {}
        }
        true
    });
    let (ok, body) = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(ok);
    assert_eq!(body, b"callback");
}

#[test]
fn https_only_mode() {
    let server = TestServer::start(|r| match r.path() {
        "/away" => Reply::redirect(302, "http://ferrite-https-only-test.invalid/"),
        _ => Reply::ok("loopback is exempt"),
    });
    let net = service_with(NetConfig {
        https_only: true,
        connect_timeout: Duration::from_secs(5),
        ..NetConfig::default()
    });
    // Loopback hosts are not upgraded.
    assert_eq!(
        text(&get(&net, &server.url("/")).unwrap()),
        "loopback is exempt"
    );
    // Redirect targets are upgraded; failure to connect over HTTPS reports
    // HttpsOnly with the original URL.
    match get(&net, &server.url("/away")) {
        Err(NetError::HttpsOnly { url, .. }) => {
            assert_eq!(url, "http://ferrite-https-only-test.invalid/");
        }
        other => panic!("expected HttpsOnly, got {other:?}"),
    }
}

#[test]
fn head_and_no_content_responses() {
    let server = TestServer::start(|r| match r.path() {
        "/204" => Reply::status(204),
        _ => Reply::ok("body for get").header("content-encoding", "identity"),
    });
    let net = service();
    let head = net
        .fetch_blocking(Request::new(
            Method::HEAD,
            Url::parse(&server.url("/x")).unwrap(),
        ))
        .unwrap();
    assert!(head.body.is_empty());
    assert_eq!(head.head.header_str("content-length"), Some("12"));
    assert!(get(&net, &server.url("/204")).unwrap().body.is_empty());
    // The connection survives HEAD and 204 responses.
    assert_eq!(text(&get(&net, &server.url("/x")).unwrap()), "body for get");
    assert_eq!(server.connection_count(), 1);
}

#[test]
fn recorded_requests_helper_sanity() {
    // Guards the harness itself: query strings are kept in the target.
    let server = TestServer::start(|r: &Recorded| Reply::ok(r.target.clone()));
    let net = service();
    assert_eq!(
        text(&get(&net, &server.url("/p?a=1&b=%20")).unwrap()),
        "/p?a=1&b=%20"
    );
}

// ---------------------------------------------------------------------------
// A sink with no room holds no thread (SEC-7)
// ---------------------------------------------------------------------------

/// Room that a test opens and closes: a sink that has none makes the fetch's
/// task wait, not a thread.
#[derive(Default)]
struct Gate {
    open: std::sync::atomic::AtomicBool,
    wakers: Mutex<Vec<std::task::Waker>>,
}

impl Gate {
    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
        for waker in std::mem::take(&mut *self.wakers.lock().unwrap()) {
            waker.wake();
        }
    }
}

struct GatedSink {
    gate: Arc<Gate>,
    delivered: Arc<AtomicUsize>,
    done: std::sync::mpsc::Sender<Result<(), NetError>>,
    waits: Arc<AtomicUsize>,
}

impl ferrite_net::FetchEventSink for GatedSink {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        match event {
            FetchEvent::Data(bytes) => {
                self.delivered.fetch_add(bytes.len(), Ordering::SeqCst);
            }
            FetchEvent::Done(result) => {
                let _ = self.done.send(result.map(|_| ()));
            }
            FetchEvent::Head(_) => {}
        }
        true
    }

    fn poll_room(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.gate.open.load(Ordering::SeqCst) {
            return std::task::Poll::Ready(());
        }
        self.waits.fetch_add(1, Ordering::SeqCst);
        self.gate.wakers.lock().unwrap().push(cx.waker().clone());
        std::task::Poll::Pending
    }
}

/// Many fetches of big bodies that a sink cannot take yet wait without a
/// thread, on a service with one worker: another fetch is answered at once,
/// what was delivered is a piece or so each, and when there is room every
/// body arrives whole.
#[test]
fn fetches_waiting_for_room_in_their_sink_hold_no_worker_and_complete_when_there_is_room() {
    let net = service_with(NetConfig {
        worker_threads: 1,
        ..NetConfig::default()
    });
    let decoded = 3 * (1 << 19);
    let url = format!(
        "data:application/octet-stream;base64,{}",
        "QUFB".repeat(decoded / 3)
    );
    let gate = Arc::new(Gate::default());
    let waits = Arc::new(AtomicUsize::new(0));
    let mut receivers = Vec::new();
    let mut delivered = Vec::new();
    for _ in 0..24 {
        let count = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = net.fetch_with_sink(
            Request::parse(&url).unwrap(),
            GatedSink {
                gate: gate.clone(),
                delivered: count.clone(),
                done: tx,
                waits: waits.clone(),
            },
        );
        delivered.push(count);
        receivers.push(rx);
    }
    // They all reach the point where they wait.
    let start = Instant::now();
    while waits.load(Ordering::SeqCst) < 24 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "they do not wait"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // The single worker is free.
    let begun = Instant::now();
    assert_eq!(text(&get(&net, "data:text/plain,small").unwrap()), "small");
    assert!(begun.elapsed() < Duration::from_secs(10));
    // Nothing but the first piece went to a sink that had no room.
    for count in &delivered {
        assert!(count.load(Ordering::SeqCst) <= 64 << 10);
    }
    gate.open();
    for (rx, count) in receivers.iter().zip(&delivered) {
        rx.recv_timeout(Duration::from_secs(60)).unwrap().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), decoded);
    }
}

/// What a content decoder makes of the body is not all held at once for a
/// sink that has no room: the decoder is fed in small slices, and the room is
/// awaited between them. A gzip body that decodes to 64 MiB, with a sink that
/// takes nothing, delivers a piece at most, is waiting (no error: nothing
/// that an honest body does is too much to hold), and arrives whole when the
/// sink has room.
#[test]
fn a_decoded_body_waits_for_a_sink_slice_by_slice() {
    let total = 64 << 20;
    let body = gzip(&vec![0u8; total]);
    let server =
        TestServer::start(move |_| Reply::ok(body.clone()).header("content-encoding", "gzip"));
    let net = service_with(NetConfig {
        worker_threads: 1,
        ..NetConfig::default()
    });
    let gate = Arc::new(Gate::default());
    let waits = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = net.fetch_with_sink(
        Request::parse(&server.url("/")).unwrap(),
        GatedSink {
            gate: gate.clone(),
            delivered: delivered.clone(),
            done: tx,
            waits: waits.clone(),
        },
    );
    let start = Instant::now();
    while waits.load(Ordering::SeqCst) == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "it does not wait"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // It waits, and is not failed for what one slice of the body decodes to.
    std::thread::sleep(Duration::from_millis(300));
    assert!(rx.try_recv().is_err(), "ended while it waited");
    assert!(delivered.load(Ordering::SeqCst) <= 64 << 10);
    gate.open();
    rx.recv_timeout(Duration::from_secs(120)).unwrap().unwrap();
    assert_eq!(delivered.load(Ordering::SeqCst), total);
}
