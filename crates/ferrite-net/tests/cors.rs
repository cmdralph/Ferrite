//! The Fetch Standard's cross-origin protocol (request modes, response
//! tainting, the CORS check, CORS-preflight and its cache, redirects,
//! opaque responses) against the scripted local server. Rules of the
//! individual algorithms are unit-tested in `src/cors.rs`; these tests
//! check the wiring: what goes on the wire and what the caller gets.

// Tests may unwrap (workspace rule: no unwrap/expect outside tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::{Recorded, Reply, TestServer};
use ferrite_net::{
    CacheMode, CredentialsMode, Destination, HeaderName, HeaderValue, ManualClock, Method,
    NetConfig, NetError, NetService, Origin, RedirectMode, Request, RequestMode, Response,
    ResponseType, Url,
};

const APP: &str = "https://app.example";

fn page() -> Origin {
    Url::parse(APP).unwrap().origin()
}

fn origin_of(server: &TestServer) -> Origin {
    Url::parse(&server.origin()).unwrap().origin()
}

fn service() -> Arc<NetService> {
    NetService::new(NetConfig::default()).expect("service")
}

/// A service whose clock (HTTP cache freshness, preflight expiry) the test
/// moves.
fn service_with_clock() -> (Arc<NetService>, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(SystemTime::now()));
    let config = NetConfig {
        clock: clock.clone(),
        ..NetConfig::default()
    };
    (NetService::new(config).expect("service"), clock)
}

fn header(name: &'static str, value: &'static str) -> (HeaderName, HeaderValue) {
    (
        HeaderName::from_static(name),
        HeaderValue::from_static(value),
    )
}

/// A `cors`-mode request from the app origin, like `fetch()`'s default
/// (credentials mode `same-origin`).
fn cors_request(method: Method, url: &str) -> Request {
    let mut request = Request::new(method, Url::parse(url).unwrap())
        .with_origin(page())
        .with_mode(RequestMode::Cors)
        .with_credentials(CredentialsMode::SameOrigin);
    request.destination = Destination::Fetch;
    request
}

fn cors_get(url: &str) -> Request {
    cors_request(Method::GET, url)
}

fn with_headers(mut request: Request, headers: &[(&'static str, &'static str)]) -> Request {
    for (name, value) in headers {
        let (name, value) = header(name, value);
        request = request.with_header(name, value);
    }
    request
}

fn text(response: &Response) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

fn cors_reason(result: Result<Response, NetError>) -> String {
    match result {
        Err(NetError::Cors { reason }) => reason,
        Err(other) => panic!("expected a CORS error, got {other:?}"),
        Ok(response) => panic!("expected a CORS error, got {}", response.status()),
    }
}

fn is_cors_error(result: &Result<Response, NetError>) -> bool {
    matches!(result, Err(NetError::Cors { .. }))
}

fn options_only(server: &TestServer) -> Vec<Recorded> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.method == "OPTIONS")
        .collect()
}

fn non_options(server: &TestServer) -> Vec<Recorded> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.method != "OPTIONS")
        .collect()
}

fn allow_app(reply: Reply) -> Reply {
    reply.header("access-control-allow-origin", APP)
}

/// A server that approves every preflight for the app origin with the given
/// `Access-Control-Allow-*` values and answers other requests with "ok".
fn permissive_server(methods: &'static str, headers: &'static str) -> TestServer {
    TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
                .header("access-control-allow-methods", methods)
                .header("access-control-allow-headers", headers)
        } else {
            allow_app(Reply::ok("ok"))
        }
    })
}

// ---------------------------------------------------------------------------
// Simple requests and the CORS check
// ---------------------------------------------------------------------------

#[test]
fn simple_cors_request_passes_the_check() {
    let server = TestServer::start(|_| {
        allow_app(Reply::ok("data"))
            .header("content-type", "text/plain")
            .header("x-secret", "1")
    });
    let net = service();
    let response = net.fetch_blocking(cors_get(&server.url("/data"))).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(text(&response), "data");
    // No preflight for a simple request; the Origin header is sent.
    assert_eq!(server.request_count(), 1);
    assert_eq!(server.last().header("origin"), Some(APP));
    // Only safelisted headers are visible without Expose-Headers.
    let visible = response.head.visible_headers();
    assert!(visible.contains_key("content-type"));
    assert!(!visible.contains_key("x-secret"));
    assert!(!visible.contains_key("access-control-allow-origin"));
}

#[test]
fn cors_check_failures_are_network_errors() {
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[], "no 'Access-Control-Allow-Origin'"),
        (
            &[("access-control-allow-origin", "https://other.example")],
            "not equal",
        ),
        (
            &[("access-control-allow-origin", "https://APP.example")],
            "not equal",
        ),
        (
            &[("access-control-allow-origin", "https://app.example/")],
            "not equal",
        ),
        (&[("access-control-allow-origin", "null")], "not equal"),
        (
            &[("access-control-allow-origin", "https://app.example, *")],
            "not equal",
        ),
        (
            &[
                ("access-control-allow-origin", "https://app.example"),
                ("access-control-allow-origin", "https://app.example"),
            ],
            "multiple",
        ),
        (
            &[
                ("access-control-allow-origin", "*"),
                ("access-control-allow-origin", "*"),
            ],
            "multiple",
        ),
    ];
    for (headers, expected) in cases {
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        let server = TestServer::start(move |_| {
            let mut reply = Reply::ok("secret");
            for (name, value) in &headers {
                reply = reply.header(name, value);
            }
            reply
        });
        let net = service();
        let reason = cors_reason(net.fetch_blocking(cors_get(&server.url("/"))));
        assert!(reason.contains(expected), "{expected}: {reason}");
    }
}

#[test]
fn wildcard_origin_only_without_credentials() {
    let server = TestServer::start(|_| {
        Reply::ok("data")
            .header("access-control-allow-origin", "*")
            .header("access-control-allow-credentials", "true")
    });
    let net = service();
    for mode in [CredentialsMode::Omit, CredentialsMode::SameOrigin] {
        let response = net
            .fetch_blocking(cors_get(&server.url("/")).with_credentials(mode))
            .unwrap();
        assert_eq!(response.head.response_type, ResponseType::Cors);
    }
    let result =
        net.fetch_blocking(cors_get(&server.url("/")).with_credentials(CredentialsMode::Include));
    assert!(cors_reason(result).contains("'*'"));
}

#[test]
fn credentialed_requests_need_allow_credentials_true() {
    let ok_values = ["true"];
    let bad_values = ["True", "false", "1", "yes", ""];
    for value in ok_values.into_iter().chain(bad_values) {
        let server = TestServer::start(move |_| {
            allow_app(Reply::ok("data")).header("access-control-allow-credentials", value)
        });
        let net = service();
        let result = net
            .fetch_blocking(cors_get(&server.url("/")).with_credentials(CredentialsMode::Include));
        assert_eq!(result.is_ok(), value == "true", "{value:?}: {result:?}");
    }
    // Missing entirely.
    let server = TestServer::start(|_| allow_app(Reply::ok("data")));
    let net = service();
    let result =
        net.fetch_blocking(cors_get(&server.url("/")).with_credentials(CredentialsMode::Include));
    assert!(cors_reason(result).contains("Allow-Credentials"));
    // Not needed without the include mode.
    assert!(net.fetch_blocking(cors_get(&server.url("/"))).is_ok());
}

#[test]
fn opaque_origin_serializes_as_null() {
    let server = TestServer::start(|r| {
        let ok = r.header("origin") == Some("null");
        Reply::ok("data").header(
            "access-control-allow-origin",
            if ok { "null" } else { "no" },
        )
    });
    let net = service();
    let opaque = Url::parse("data:text/html,x").unwrap().origin();
    let mut request = cors_get(&server.url("/"));
    request.origin = Some(opaque);
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(server.last().header("origin"), Some("null"));
}

#[test]
fn same_origin_and_browser_requests_are_basic() {
    let server = TestServer::start(|_| Reply::ok("data"));
    let net = service();
    // Same origin in cors mode: no check, so no ACAO needed.
    let mut request = cors_get(&server.url("/"));
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
    // Browser-initiated (no origin) requests are never checked, whatever
    // the mode.
    for mode in [
        RequestMode::Cors,
        RequestMode::SameOrigin,
        RequestMode::NoCors,
    ] {
        let mut request = cors_get(&server.url("/")).with_mode(mode);
        request.origin = None;
        let response = net.fetch_blocking(request).unwrap();
        assert_eq!(response.head.response_type, ResponseType::Basic);
    }
    // Same-origin requests with an unsafe method are not preflighted.
    let mut request = with_headers(
        cors_request(Method::PUT, &server.url("/")),
        &[("x-custom", "1")],
    );
    request.origin = Some(origin_of(&server));
    net.fetch_blocking(request).unwrap();
    assert!(options_only(&server).is_empty());
}

#[test]
fn data_urls_are_basic() {
    let net = service();
    let response = net
        .fetch_blocking(cors_get("data:text/plain,hello"))
        .unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
    assert_eq!(text(&response), "hello");
}

#[test]
fn fonts_use_cors_mode() {
    let server = TestServer::start(|r| {
        if r.path() == "/open.woff" {
            allow_app(Reply::ok("font"))
        } else {
            Reply::ok("font")
        }
    });
    let net = service();
    let font = |path: &str| {
        let mut request = Request::parse(&server.url(path))
            .unwrap()
            .with_origin(page())
            .with_destination(Destination::Font);
        request.credentials = CredentialsMode::SameOrigin;
        request
    };
    let response = net.fetch_blocking(font("/open.woff")).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert!(is_cors_error(&net.fetch_blocking(font("/closed.woff"))));
}

// ---------------------------------------------------------------------------
// Modes: same-origin and no-cors
// ---------------------------------------------------------------------------

#[test]
fn same_origin_mode_rejects_cross_origin_before_sending() {
    let server = TestServer::start(|_| allow_app(Reply::ok("data")));
    let net = service();
    let request = cors_get(&server.url("/")).with_mode(RequestMode::SameOrigin);
    assert!(is_cors_error(&net.fetch_blocking(request)));
    assert_eq!(server.request_count(), 0);
    // Same-origin URLs are fine.
    let mut request = cors_get(&server.url("/")).with_mode(RequestMode::SameOrigin);
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
}

#[test]
fn same_origin_mode_rejects_cross_origin_redirects() {
    let target = TestServer::start(|_| Reply::ok("target"));
    let target_url = target.url("/final");
    let origin = TestServer::start(move |r| match r.path() {
        "/start" => Reply::redirect(302, &target_url),
        _ => Reply::ok("same"),
    });
    let net = service();
    let mut request = cors_get(&origin.url("/start")).with_mode(RequestMode::SameOrigin);
    request.origin = Some(origin_of(&origin));
    assert!(is_cors_error(&net.fetch_blocking(request)));
    assert_eq!(
        target.request_count(),
        0,
        "the cross-origin hop is never sent"
    );
}

#[test]
fn no_cors_cross_origin_response_is_opaque() {
    let server = TestServer::start(|_| {
        Reply::ok("pixels")
            .header("content-type", "image/png")
            .header("x-secret", "1")
    });
    let net = service();
    let request = cors_get(&server.url("/img")).with_mode(RequestMode::NoCors);
    let response = net.fetch_blocking(request).unwrap();
    // The bytes are delivered (the engine decodes images from them), the
    // type tells the engine to hide everything from script.
    assert_eq!(response.head.response_type, ResponseType::Opaque);
    assert_eq!(text(&response), "pixels");
    assert!(response.head.visible_headers().is_empty());
    assert!(
        server.last().header("origin").is_none(),
        "GET: no Origin header"
    );
}

#[test]
fn no_cors_cross_origin_requires_redirect_follow() {
    let server = TestServer::start(|_| Reply::ok("data"));
    let net = service();
    for mode in [RedirectMode::Error, RedirectMode::Manual] {
        let request = cors_get(&server.url("/"))
            .with_mode(RequestMode::NoCors)
            .with_redirect_mode(mode);
        assert!(is_cors_error(&net.fetch_blocking(request)), "{mode:?}");
    }
    assert_eq!(server.request_count(), 0);
}

#[test]
fn no_cors_redirect_back_stays_opaque() {
    let origin_server = TestServer::start(|r| match r.path() {
        "/final" => Reply::ok("final"),
        _ => Reply::ok("other"),
    });
    let final_url = origin_server.url("/final");
    let other = TestServer::start(move |_| Reply::redirect(302, &final_url));
    let net = service();
    // Origin is the first server; the fetch goes to `other`, which sends
    // it back to the first server.
    let mut request = cors_get(&other.url("/")).with_mode(RequestMode::NoCors);
    request.origin = Some(origin_of(&origin_server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(text(&response), "final");
    assert_eq!(response.head.response_type, ResponseType::Opaque);
}

// ---------------------------------------------------------------------------
// Preflight
// ---------------------------------------------------------------------------

#[test]
fn preflight_precedes_an_unsafe_request() {
    let net = service();
    // Seed a cookie for the host: the preflight must not carry it.
    let seed = TestServer::start(|_| Reply::ok("seed").header("set-cookie", "sid=1; Path=/"));
    net.fetch_blocking(Request::parse(&seed.url("/")).unwrap())
        .unwrap();
    let server = TestServer::start(|r| {
        let reply = if r.method == "OPTIONS" {
            Reply::status(204)
                .header("access-control-allow-methods", "PUT, DELETE")
                .header("access-control-allow-headers", "x-token, content-type")
        } else {
            Reply::ok("ok")
        };
        allow_app(reply).header("access-control-allow-credentials", "true")
    });
    let request = with_headers(
        cors_request(Method::PUT, &server.url("/item")).with_body("payload"),
        &[
            ("x-token", "secret"),
            ("content-type", "application/json"),
            ("accept", "*/*"),
        ],
    )
    .with_credentials(CredentialsMode::Include);
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let preflight = &requests[0];
    assert_eq!(preflight.method, "OPTIONS");
    assert_eq!(preflight.path(), "/item");
    assert_eq!(preflight.header("origin"), Some(APP));
    assert_eq!(
        preflight.header("access-control-request-method"),
        Some("PUT")
    );
    assert_eq!(
        preflight.header("access-control-request-headers"),
        Some("content-type,x-token")
    );
    assert_eq!(preflight.header("accept"), Some("*/*"));
    assert!(preflight.body.is_empty());
    for forbidden in ["cookie", "x-token", "content-type", "authorization"] {
        assert!(preflight.header(forbidden).is_none(), "{forbidden}");
    }
    let actual = &requests[1];
    assert_eq!(actual.method, "PUT");
    assert_eq!(actual.header("cookie"), Some("sid=1"));
    assert_eq!(actual.header("x-token"), Some("secret"));
    assert_eq!(actual.body, b"payload");
}

#[test]
fn preflight_failures_stop_the_request() {
    type Preflight = fn() -> Reply;
    let cases: Vec<(&str, Preflight, &str)> = vec![
        (
            "status 403",
            || {
                allow_app(Reply::status(403))
                    .header("access-control-allow-methods", "PUT")
                    .header("access-control-allow-headers", "x-token")
            },
            "status 403",
        ),
        (
            "status 500",
            || {
                allow_app(Reply::status(500))
                    .header("access-control-allow-methods", "PUT")
                    .header("access-control-allow-headers", "x-token")
            },
            "status 500",
        ),
        (
            "no ACAO",
            || {
                Reply::status(204)
                    .header("access-control-allow-methods", "PUT")
                    .header("access-control-allow-headers", "x-token")
            },
            "Access-Control-Allow-Origin",
        ),
        (
            "wrong ACAO",
            || {
                Reply::status(204)
                    .header("access-control-allow-origin", "https://evil.example")
                    .header("access-control-allow-methods", "PUT")
                    .header("access-control-allow-headers", "x-token")
            },
            "not equal",
        ),
        (
            "method missing",
            || {
                allow_app(Reply::status(204))
                    .header("access-control-allow-methods", "GET, POST")
                    .header("access-control-allow-headers", "x-token")
            },
            "method PUT",
        ),
        (
            "method case",
            || {
                allow_app(Reply::status(204))
                    .header("access-control-allow-methods", "put")
                    .header("access-control-allow-headers", "x-token")
            },
            "method PUT",
        ),
        (
            "no methods header",
            || allow_app(Reply::status(204)).header("access-control-allow-headers", "x-token"),
            "method PUT",
        ),
        (
            "header missing",
            || {
                allow_app(Reply::status(204))
                    .header("access-control-allow-methods", "PUT")
                    .header("access-control-allow-headers", "x-other")
            },
            "x-token",
        ),
        (
            "no headers header",
            || allow_app(Reply::status(204)).header("access-control-allow-methods", "PUT"),
            "x-token",
        ),
    ];
    for (name, preflight, expected) in cases {
        let server = TestServer::start(move |r| {
            if r.method == "OPTIONS" {
                preflight()
            } else {
                allow_app(Reply::ok("secret"))
            }
        });
        let net = service();
        let request = with_headers(
            cors_request(Method::PUT, &server.url("/")),
            &[("x-token", "1")],
        );
        let reason = cors_reason(net.fetch_blocking(request));
        assert!(reason.contains(expected), "{name}: {reason}");
        assert!(
            non_options(&server).is_empty(),
            "{name}: the request was sent"
        );
        assert_eq!(server.request_count(), 1, "{name}");
    }
}

#[test]
fn preflight_redirects_are_not_followed() {
    let target = TestServer::start(|_| allow_app(Reply::status(204)));
    let target_url = target.url("/preflight-target");
    let server = TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            Reply::redirect(307, &target_url)
        } else {
            allow_app(Reply::ok("data"))
        }
    });
    let net = service();
    let request = with_headers(
        cors_request(Method::PUT, &server.url("/")),
        &[("x-token", "1")],
    );
    let reason = cors_reason(net.fetch_blocking(request));
    assert!(reason.contains("redirect"), "{reason}");
    assert_eq!(target.request_count(), 0);
    assert!(non_options(&server).is_empty());
}

#[test]
fn preflight_wildcards() {
    let server = permissive_server("*", "*");
    let net = service();
    let put = |headers: &[(&'static str, &'static str)], credentials| {
        net.fetch_blocking(
            with_headers(cors_request(Method::PUT, &server.url("/")), headers)
                .with_credentials(credentials),
        )
    };
    // `*` covers any method and header without credentials ...
    put(&[("x-a", "1"), ("x-b", "2")], CredentialsMode::SameOrigin).unwrap();
    // ... but never Authorization ...
    let reason = cors_reason(put(
        &[("authorization", "Bearer x")],
        CredentialsMode::SameOrigin,
    ));
    assert!(reason.contains("authorization"), "{reason}");
    // ... and not at all with credentials.
    assert!(is_cors_error(&put(
        &[("x-a", "1")],
        CredentialsMode::Include
    )));
    // Naming Authorization explicitly works.
    let explicit = permissive_server("*", "*, authorization");
    net.fetch_blocking(with_headers(
        cors_request(Method::PUT, &explicit.url("/")),
        &[("authorization", "Bearer x")],
    ))
    .unwrap();
    assert_eq!(
        non_options(&explicit)[0].header("authorization"),
        Some("Bearer x")
    );
}

#[test]
fn credentialed_preflight_needs_explicit_lists() {
    let server = TestServer::start(|r| {
        let reply = if r.method == "OPTIONS" {
            Reply::status(204)
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
        } else {
            Reply::ok("ok")
        };
        allow_app(reply).header("access-control-allow-credentials", "true")
    });
    let net = service();
    let request = with_headers(cors_request(Method::PUT, &server.url("/")), &[("x-a", "1")])
        .with_credentials(CredentialsMode::Include);
    net.fetch_blocking(request).unwrap();
    // The credentialed preflight carries no cookies even when the jar has
    // some for the host.
    assert!(options_only(&server)[0].header("cookie").is_none());
}

#[test]
fn preflight_needed_for_flag_and_for_unsafe_headers_only() {
    let server = permissive_server("GET, POST", "content-type, x-a");
    let net = service();
    let cases: Vec<(Request, bool)> = vec![
        // Simple requests need none.
        (cors_get(&server.url("/1")), false),
        (
            with_headers(
                cors_request(Method::POST, &server.url("/2")).with_body("a=b"),
                &[
                    ("content-type", "application/x-www-form-urlencoded"),
                    ("accept", "text/html"),
                    ("accept-language", "en"),
                    ("content-language", "de"),
                ],
            ),
            false,
        ),
        (
            with_headers(
                cors_request(Method::POST, &server.url("/3")).with_body("{}"),
                &[("content-type", "text/plain;charset=UTF-8")],
            ),
            false,
        ),
        (
            with_headers(cors_get(&server.url("/4")), &[("range", "bytes=0-99")]),
            false,
        ),
        // Unsafe content types, ranges, other headers and the flag do.
        (
            with_headers(
                cors_request(Method::POST, &server.url("/5")).with_body("{}"),
                &[("content-type", "application/json")],
            ),
            true,
        ),
        (
            with_headers(cors_get(&server.url("/6")), &[("range", "bytes=-5")]),
            true,
        ),
        (
            with_headers(cors_get(&server.url("/7")), &[("x-a", "1")]),
            true,
        ),
        (
            with_headers(cors_get(&server.url("/8")), &[("accept", "a(b")]),
            true,
        ),
        (
            with_headers(cors_get(&server.url("/9")), &[("accept-language", "en_US")]),
            true,
        ),
        (
            {
                let mut request = cors_get(&server.url("/10"));
                request.use_cors_preflight = true;
                request
            },
            true,
        ),
    ];
    for (request, preflighted) in cases {
        let path = request.url.path().to_string();
        let before = options_only(&server).len();
        let is_error = net.fetch_blocking(request);
        let after = options_only(&server).len();
        assert_eq!(
            after - before,
            usize::from(preflighted),
            "{path}: {is_error:?}"
        );
    }
    // The flag with a safelisted method: Access-Control-Request-Method
    // GET and no Access-Control-Request-Headers.
    let preflight = options_only(&server).pop().unwrap();
    assert_eq!(preflight.path(), "/10");
    assert_eq!(
        preflight.header("access-control-request-method"),
        Some("GET")
    );
    assert!(preflight.header("access-control-request-headers").is_none());
}

#[test]
fn flagged_preflight_without_allow_methods_allows_the_method() {
    let server = TestServer::start(|r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
        } else {
            allow_app(Reply::ok("ok"))
        }
    });
    let net = service();
    let mut request = cors_get(&server.url("/"));
    request.use_cors_preflight = true;
    net.fetch_blocking(request).unwrap();
    // Without the flag the same server fails an unsafe method.
    let request = cors_request(Method::PUT, &server.url("/"));
    assert!(is_cors_error(&net.fetch_blocking(request)));
}

// ---------------------------------------------------------------------------
// Preflight cache
// ---------------------------------------------------------------------------

fn counting_server(max_age: Option<&'static str>) -> TestServer {
    TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            let mut reply = allow_app(Reply::status(204))
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
                // The preflight response is HTTP-cacheable; the HTTP cache
                // must not be used for it.
                .header("cache-control", "max-age=3600");
            if let Some(max_age) = max_age {
                reply = reply.header("access-control-max-age", max_age);
            }
            reply
        } else {
            allow_app(Reply::ok("ok"))
        }
    })
}

fn put_with_x_a(server: &TestServer, path: &str) -> Request {
    with_headers(
        cors_request(Method::PUT, &server.url(path)),
        &[("x-a", "1")],
    )
}

#[test]
fn preflight_results_are_cached_for_max_age() {
    let server = counting_server(Some("60"));
    let (net, clock) = service_with_clock();
    for _ in 0..3 {
        net.fetch_blocking(put_with_x_a(&server, "/r")).unwrap();
    }
    assert_eq!(options_only(&server).len(), 1);
    // Another URL needs its own preflight, as does another origin.
    net.fetch_blocking(put_with_x_a(&server, "/other")).unwrap();
    assert_eq!(options_only(&server).len(), 2);
    // A header or method the cache does not cover preflights again (and
    // fails here, the server does not allow it).
    let uncovered = with_headers(
        cors_request(Method::PUT, &server.url("/r")),
        &[("x-a", "1"), ("x-b", "1")],
    );
    assert!(is_cors_error(&net.fetch_blocking(uncovered)));
    assert_eq!(options_only(&server).len(), 3);
    // Expiry.
    clock.advance(Duration::from_secs(59));
    net.fetch_blocking(put_with_x_a(&server, "/r")).unwrap();
    assert_eq!(options_only(&server).len(), 3);
    clock.advance(Duration::from_secs(2));
    net.fetch_blocking(put_with_x_a(&server, "/r")).unwrap();
    assert_eq!(options_only(&server).len(), 4);
}

#[test]
fn preflight_default_max_age_is_five_seconds() {
    for max_age in [None, Some("bogus"), Some("-1")] {
        let server = counting_server(max_age);
        let (net, clock) = service_with_clock();
        net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
        clock.advance(Duration::from_secs(4));
        net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
        assert_eq!(options_only(&server).len(), 1, "{max_age:?}");
        clock.advance(Duration::from_secs(2));
        net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
        assert_eq!(options_only(&server).len(), 2, "{max_age:?}");
    }
}

#[test]
fn preflight_max_age_is_capped_and_zero_is_not_cached() {
    let server = counting_server(Some("999999"));
    let (net, clock) = service_with_clock();
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    clock.advance(Duration::from_secs(7199));
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    assert_eq!(options_only(&server).len(), 1);
    clock.advance(Duration::from_secs(2));
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    assert_eq!(options_only(&server).len(), 2);

    let server = counting_server(Some("0"));
    let net = service();
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    assert_eq!(options_only(&server).len(), 2);
}

#[test]
fn preflight_cache_is_per_origin_and_per_credentials() {
    let server = TestServer::start(|r| {
        let reply = if r.method == "OPTIONS" {
            let origin = r.header("origin").unwrap_or("").to_string();
            Reply::status(204)
                .header("access-control-allow-origin", &origin)
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
                .header("access-control-max-age", "600")
        } else {
            let origin = r.header("origin").unwrap_or("").to_string();
            Reply::ok("ok").header("access-control-allow-origin", &origin)
        };
        reply.header("access-control-allow-credentials", "true")
    });
    let net = service();
    let from = |origin: &str, credentials| {
        let mut request = put_with_x_a(&server, "/").with_credentials(credentials);
        request.origin = Some(Url::parse(origin).unwrap().origin());
        request
    };
    net.fetch_blocking(from(APP, CredentialsMode::SameOrigin))
        .unwrap();
    net.fetch_blocking(from(APP, CredentialsMode::SameOrigin))
        .unwrap();
    assert_eq!(options_only(&server).len(), 1);
    // Another origin: its own preflight.
    net.fetch_blocking(from("https://other.example", CredentialsMode::SameOrigin))
        .unwrap();
    assert_eq!(options_only(&server).len(), 2);
    // An entry stored without credentials does not serve a credentialed
    // request; one stored with credentials serves both.
    net.fetch_blocking(from(APP, CredentialsMode::Include))
        .unwrap();
    assert_eq!(options_only(&server).len(), 3);
    net.fetch_blocking(from(APP, CredentialsMode::Include))
        .unwrap();
    net.fetch_blocking(from(APP, CredentialsMode::SameOrigin))
        .unwrap();
    assert_eq!(options_only(&server).len(), 3);
}

#[test]
fn preflight_cache_is_partitioned_by_top_level_site() {
    let server = counting_server(Some("600"));
    let net = service();
    let with_top = |top: &str| {
        let mut request = put_with_x_a(&server, "/");
        request.top_level_site = Some(ferrite_net::Site::parse(top).unwrap());
        request
    };
    net.fetch_blocking(with_top("https://a.example")).unwrap();
    net.fetch_blocking(with_top("https://a.example")).unwrap();
    assert_eq!(options_only(&server).len(), 1);
    net.fetch_blocking(with_top("https://b.example")).unwrap();
    assert_eq!(options_only(&server).len(), 2);
}

#[test]
fn failed_preflights_are_not_cached() {
    let server = TestServer::start(|r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(404)).header("access-control-allow-methods", "PUT")
        } else {
            allow_app(Reply::ok("ok"))
        }
    });
    let net = service();
    for _ in 0..2 {
        assert!(is_cors_error(
            &net.fetch_blocking(put_with_x_a(&server, "/"))
        ));
    }
    assert_eq!(options_only(&server).len(), 2);
}

// ---------------------------------------------------------------------------
// Redirects
// ---------------------------------------------------------------------------

#[test]
fn same_origin_to_cross_origin_redirect_is_cors_checked() {
    let net = service();
    // The page is the first server. Its own redirect response needs no
    // CORS headers (same-origin hop); the cross-origin target's must.
    let target = TestServer::start(|_| Reply::ok("final"));
    let target_url = target.url("/final");
    let origin = TestServer::start(move |_| Reply::redirect(302, &target_url));
    let mut request = cors_get(&origin.url("/start"));
    request.origin = Some(origin_of(&origin));
    assert!(is_cors_error(&net.fetch_blocking(request)));
    // The Origin the target saw is the page's: not tainted by a redirect
    // from the page's own origin.
    assert_eq!(
        target.last().header("origin"),
        Some(origin.origin().as_str())
    );

    let allow_all =
        TestServer::start(|_| Reply::ok("final").header("access-control-allow-origin", "*"));
    let allow_all_url = allow_all.url("/final");
    let hop = TestServer::start(move |_| Reply::redirect(302, &allow_all_url));
    let mut request = cors_get(&hop.url("/start"));
    request.origin = Some(origin_of(&hop));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(text(&response), "final");
    assert!(response.head.redirected);

    // The exact origin works too.
    let exact_target = TestServer::start(|r| {
        Reply::ok("final").header(
            "access-control-allow-origin",
            r.header("origin").unwrap_or(""),
        )
    });
    let exact_url = exact_target.url("/final");
    let hop = TestServer::start(move |_| Reply::redirect(302, &exact_url));
    let mut request = cors_get(&hop.url("/start"));
    request.origin = Some(origin_of(&hop));
    net.fetch_blocking(request).unwrap();
}

#[test]
fn cross_origin_redirect_response_needs_cors_headers() {
    let target = TestServer::start(|_| allow_app(Reply::ok("final")));
    let target_url = target.url("/final");
    // No ACAO on the redirect response: the check fails, the redirect is
    // not followed.
    let first = TestServer::start(move |_| Reply::redirect(302, &target_url));
    let net = service();
    assert!(is_cors_error(
        &net.fetch_blocking(cors_get(&first.url("/")))
    ));
    assert_eq!(target.request_count(), 0);
}

#[test]
fn cross_origin_to_cross_origin_redirect_taints_the_origin() {
    // C accepts only the tainted origin "null" (and says so).
    let c = TestServer::start(|r| {
        if r.header("origin") == Some("null") {
            Reply::ok("final").header("access-control-allow-origin", "null")
        } else {
            Reply::ok("final")
        }
    });
    let c_url = c.url("/final");
    let b = TestServer::start(move |_| allow_app(Reply::redirect(307, &c_url)));
    let net = service();
    let response = net.fetch_blocking(cors_get(&b.url("/"))).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(text(&response), "final");
    assert_eq!(b.last().header("origin"), Some(APP));
    assert_eq!(c.last().header("origin"), Some("null"));

    // A server that answers with the real origin fails: the response is
    // for the opaque origin.
    let c = TestServer::start(|_| allow_app(Reply::ok("final")));
    let c_url = c.url("/final");
    let b = TestServer::start(move |_| allow_app(Reply::redirect(307, &c_url)));
    assert!(is_cors_error(&net.fetch_blocking(cors_get(&b.url("/")))));

    // `*` still works without credentials.
    let c = TestServer::start(|_| Reply::ok("final").header("access-control-allow-origin", "*"));
    let c_url = c.url("/final");
    let b = TestServer::start(move |_| allow_app(Reply::redirect(307, &c_url)));
    net.fetch_blocking(cors_get(&b.url("/"))).unwrap();
}

#[test]
fn redirect_back_to_the_original_origin_stays_tainted() {
    // The page is server A. The fetch goes to B (CORS: A is allowed), B
    // redirects back to A. The final response comes from the page's own
    // origin, but the request is tainted: Origin is "null" and the CORS
    // check still applies.
    let a = TestServer::start(|r| {
        if r.header("origin") == Some("null") {
            Reply::ok("home").header("access-control-allow-origin", "null")
        } else {
            Reply::ok("home")
        }
    });
    let a_url = a.url("/home");
    let a_origin_text = a.origin();
    let b = TestServer::start(move |_| {
        Reply::redirect(302, &a_url).header("access-control-allow-origin", &a_origin_text)
    });
    let net = service();
    let mut request = cors_get(&b.url("/"));
    request.origin = Some(origin_of(&a));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(a.last().header("origin"), Some("null"));
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(text(&response), "home");

    // Without ACAO for the tainted origin the page's own server fails the
    // check.
    let a = TestServer::start(|_| Reply::ok("home"));
    let a_url = a.url("/home");
    let a_origin_text = a.origin();
    let b = TestServer::start(move |_| {
        Reply::redirect(302, &a_url).header("access-control-allow-origin", &a_origin_text)
    });
    let mut request = cors_get(&b.url("/"));
    request.origin = Some(origin_of(&a));
    assert!(is_cors_error(&net.fetch_blocking(request)));
}

#[test]
fn credentials_same_origin_are_dropped_after_a_cross_origin_hop() {
    // Seed a cookie for 127.0.0.1 (shared by every test server).
    let net = service();
    let seed = TestServer::start(|_| Reply::ok("seed").header("set-cookie", "sid=1; Path=/"));
    net.fetch_blocking(Request::parse(&seed.url("/")).unwrap())
        .unwrap();

    // Same-origin first hop gets the cookie; the hop to another origin and
    // the hop back do not.
    let a = TestServer::start(|r| {
        if r.path() == "/home" {
            Reply::ok("home").header("access-control-allow-origin", "*")
        } else {
            Reply::ok("home")
        }
    });
    let a_home = a.url("/home");
    let b = TestServer::start(move |_| {
        Reply::redirect(302, &a_home)
            .header("access-control-allow-origin", "*")
            .header("set-cookie", "fromb=1; Path=/")
    });
    let b_url = b.url("/b");
    let a_start = TestServer::start(move |_| Reply::redirect(302, &b_url));
    let mut request = cors_get(&a_start.url("/")).with_credentials(CredentialsMode::SameOrigin);
    request.origin = Some(origin_of(&a_start));
    net.fetch_blocking(request).unwrap();
    assert_eq!(a_start.last().header("cookie"), Some("sid=1"));
    assert!(b.last().header("cookie").is_none());
    assert!(
        a.last().header("cookie").is_none(),
        "tainted: no credentials back at A"
    );
    assert!(
        net.cookies()
            .all_cookies()
            .iter()
            .all(|c| c.name != "fromb"),
        "Set-Cookie on a cross-origin hop is ignored"
    );

    // Credentials mode include sends and stores cookies on every hop.
    let a = TestServer::start(|_| Reply::ok("home"));
    let b = TestServer::start(|_| Reply::ok("b").header("set-cookie", "fromb2=1; Path=/"));
    for server in [&a, &b] {
        let mut request = Request::parse(&server.url("/"))
            .unwrap()
            .with_origin(page())
            .with_mode(RequestMode::NoCors)
            .with_credentials(CredentialsMode::Include);
        request.destination = Destination::Image;
        net.fetch_blocking(request).unwrap();
    }
    assert!(a.last().header("cookie").unwrap().contains("sid=1"));
    assert!(
        net.cookies()
            .all_cookies()
            .iter()
            .any(|c| c.name == "fromb2")
    );
    // ... and omit never does.
    let omit = Request::parse(&a.url("/"))
        .unwrap()
        .with_origin(page())
        .with_mode(RequestMode::NoCors)
        .with_credentials(CredentialsMode::Omit);
    net.fetch_blocking(omit).unwrap();
    assert!(a.last().header("cookie").is_none());
}

#[test]
fn cross_origin_credentials_mode_same_origin_sends_no_cookies() {
    let net = service();
    let seed = TestServer::start(|_| Reply::ok("seed").header("set-cookie", "sid=1; Path=/"));
    net.fetch_blocking(Request::parse(&seed.url("/")).unwrap())
        .unwrap();
    let server = TestServer::start(|_| {
        Reply::ok("x")
            .header("access-control-allow-origin", "*")
            .header("set-cookie", "ignored=1; Path=/")
    });
    // The page is another origin.
    net.fetch_blocking(cors_get(&server.url("/"))).unwrap();
    assert!(server.last().header("cookie").is_none());
    assert!(
        net.cookies()
            .all_cookies()
            .iter()
            .all(|c| c.name != "ignored")
    );
    // The same request from the server's own origin carries the cookie.
    let mut request = cors_get(&server.url("/"));
    request.origin = Some(origin_of(&server));
    net.fetch_blocking(request).unwrap();
    assert_eq!(server.last().header("cookie"), Some("sid=1"));
}

#[test]
fn preflight_runs_again_after_a_redirect() {
    // B preflights fine and redirects the PUT (307) to C, which must be
    // preflighted for itself, with the tainted origin.
    let c = TestServer::start(|r| {
        let reply = if r.method == "OPTIONS" {
            Reply::status(204)
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
        } else {
            Reply::ok("final")
        };
        reply.header("access-control-allow-origin", "null")
    });
    let c_url = c.url("/final");
    let b = TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
        } else {
            allow_app(Reply::redirect(307, &c_url))
        }
    });
    let net = service();
    let response = net.fetch_blocking(put_with_x_a(&b, "/")).unwrap();
    assert_eq!(text(&response), "final");
    assert_eq!(options_only(&b).len(), 1);
    let preflight = options_only(&c);
    assert_eq!(preflight.len(), 1);
    assert_eq!(preflight[0].path(), "/final");
    assert_eq!(preflight[0].header("origin"), Some("null"));
    assert_eq!(c.last().method, "PUT");
    assert_eq!(c.last().header("x-a"), Some("1"));

    // A refusing second preflight stops the redirect before the PUT.
    let c = TestServer::start(|r| {
        if r.method == "OPTIONS" {
            Reply::status(204)
                .header("access-control-allow-origin", "null")
                .header("access-control-allow-methods", "GET")
        } else {
            Reply::ok("final")
        }
    });
    let c_url = c.url("/final");
    let b = TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "x-a")
        } else {
            allow_app(Reply::redirect(307, &c_url))
        }
    });
    assert!(is_cors_error(&net.fetch_blocking(put_with_x_a(&b, "/"))));
    assert!(non_options(&c).is_empty());
}

#[test]
fn authorization_is_removed_on_cross_origin_redirects() {
    let c = TestServer::start(|r| {
        let reply = if r.method == "OPTIONS" {
            Reply::status(204).header("access-control-allow-methods", "PUT")
        } else {
            Reply::ok("final")
        };
        reply.header("access-control-allow-origin", "null")
    });
    let c_url = c.url("/final");
    let b = TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
                .header("access-control-allow-methods", "PUT")
                .header("access-control-allow-headers", "authorization")
        } else {
            allow_app(Reply::redirect(307, &c_url))
        }
    });
    let net = service();
    let request = with_headers(
        cors_request(Method::PUT, &b.url("/")),
        &[("authorization", "Bearer secret")],
    );
    net.fetch_blocking(request).unwrap();
    assert_eq!(
        non_options(&b)[0].header("authorization"),
        Some("Bearer secret")
    );
    assert!(
        c.requests()
            .iter()
            .all(|r| r.header("authorization").is_none())
    );
}

#[test]
fn cors_redirect_to_a_url_with_credentials_fails() {
    let c = TestServer::start(|_| Reply::ok("x").header("access-control-allow-origin", "*"));
    let target = format!("http://user:pw@{}/", c.addr);
    let b = TestServer::start(move |_| allow_app(Reply::redirect(302, &target)));
    let net = service();
    let result = net.fetch_blocking(cors_get(&b.url("/")));
    assert!(
        matches!(result, Err(NetError::InvalidRedirect(_))),
        "{result:?}"
    );
    assert_eq!(c.request_count(), 0);
}

// ---------------------------------------------------------------------------
// Redirect modes and opaque-redirect responses
// ---------------------------------------------------------------------------

#[test]
fn manual_redirects_of_non_navigations_are_opaque_redirects() {
    let server = TestServer::start(|r| match r.path() {
        "/redirect" => Reply::redirect(302, "/final").header("x-secret", "1"),
        _ => Reply::ok("final"),
    });
    let net = service();
    let mut request = cors_get(&server.url("/redirect")).with_redirect_mode(RedirectMode::Manual);
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::OpaqueRedirect);
    assert!(response.head.visible_headers().is_empty());
    assert_eq!(response.status().as_u16(), 302);
    assert_eq!(server.request_count(), 1, "the redirect is not followed");

    // A non-redirect response is not an opaque redirect.
    let mut request = cors_get(&server.url("/final")).with_redirect_mode(RedirectMode::Manual);
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);

    // A redirect status without Location is an ordinary response.
    let no_location = TestServer::start(|_| Reply::status(302));
    let mut request = cors_get(&no_location.url("/")).with_redirect_mode(RedirectMode::Manual);
    request.origin = Some(origin_of(&no_location));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);

    // Navigations get the redirect itself.
    let mut request = Request::parse(&server.url("/redirect"))
        .unwrap()
        .with_destination(Destination::Document)
        .with_redirect_mode(RedirectMode::Manual);
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
    assert_eq!(response.head.header_str("x-secret"), Some("1"));
}

#[test]
fn manual_cors_redirects_are_checked_first() {
    let server = TestServer::start(|_| Reply::redirect(302, "/final"));
    let net = service();
    let request = cors_get(&server.url("/")).with_redirect_mode(RedirectMode::Manual);
    assert!(is_cors_error(&net.fetch_blocking(request)));
    let server = TestServer::start(|_| allow_app(Reply::redirect(302, "/final")));
    let request = cors_get(&server.url("/")).with_redirect_mode(RedirectMode::Manual);
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::OpaqueRedirect);
}

#[test]
fn error_redirect_mode_is_still_an_error() {
    let server = TestServer::start(|_| allow_app(Reply::redirect(302, "/final")));
    let net = service();
    let request = cors_get(&server.url("/")).with_redirect_mode(RedirectMode::Error);
    assert!(matches!(
        net.fetch_blocking(request),
        Err(NetError::RedirectNotAllowed { .. })
    ));
}

// ---------------------------------------------------------------------------
// Exposed headers
// ---------------------------------------------------------------------------

#[test]
fn expose_headers_list() {
    let server = TestServer::start(|_| {
        allow_app(Reply::ok("x"))
            .header("access-control-expose-headers", "X-A, x-b ,bad name")
            .header("x-a", "1")
            .header("x-b", "2")
            .header("x-c", "3")
            .header("content-type", "text/plain")
            .header("set-cookie", "a=b")
    });
    let net = service();
    let response = net.fetch_blocking(cors_get(&server.url("/"))).unwrap();
    let names: Vec<&str> = response
        .head
        .cors_exposed_headers
        .iter()
        .map(HeaderName::as_str)
        .collect();
    assert_eq!(names, ["x-a", "x-b"]);
    let visible = response.head.visible_headers();
    assert!(visible.contains_key("x-a") && visible.contains_key("x-b"));
    assert!(visible.contains_key("content-type"));
    assert!(!visible.contains_key("x-c"));
    assert!(!visible.contains_key("set-cookie"));
}

#[test]
fn expose_headers_wildcard_needs_no_credentials() {
    let server = TestServer::start(|_| {
        allow_app(Reply::ok("x"))
            .header("access-control-allow-credentials", "true")
            .header("access-control-expose-headers", "*")
            .header("x-a", "1")
            .header("set-cookie", "a=b")
    });
    let net = service();
    let response = net.fetch_blocking(cors_get(&server.url("/"))).unwrap();
    let visible = response.head.visible_headers();
    assert!(visible.contains_key("x-a"));
    assert!(!visible.contains_key("set-cookie"), "never exposed");
    // With credentials mode include `*` is just a name.
    let response = net
        .fetch_blocking(cors_get(&server.url("/")).with_credentials(CredentialsMode::Include))
        .unwrap();
    assert!(response.head.cors_exposed_headers.is_empty());
    assert!(!response.head.visible_headers().contains_key("x-a"));
}

// ---------------------------------------------------------------------------
// HTTP cache interplay
// ---------------------------------------------------------------------------

#[test]
fn cached_responses_still_pass_the_cors_check() {
    let server = TestServer::start(|r| {
        // Stored by a no-cors fetch: no ACAO. Fresh for an hour.
        let reply = Reply::ok("data").header("cache-control", "max-age=3600");
        if r.path() == "/cors-ready" {
            allow_app(reply)
        } else {
            reply
        }
    });
    let net = service();
    // A no-cors fetch stores /plain; the CORS fetch is then served from the
    // cache and must fail the check on the stored headers.
    let mut no_cors = cors_get(&server.url("/plain")).with_mode(RequestMode::NoCors);
    no_cors.destination = Destination::Image;
    let response = net.fetch_blocking(no_cors).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Opaque);
    let result = net.fetch_blocking(cors_get(&server.url("/plain")));
    assert!(is_cors_error(&result), "{result:?}");
    assert_eq!(server.request_count(), 1, "served from the cache");

    // A same-origin fetch stores /cors-ready with an ACAO; a cross-origin
    // CORS fetch served from the cache passes, with the CORS filter.
    // (Without credentials: the cache keeps credentialed and uncredentialed
    // responses apart.)
    let mut same_origin =
        cors_get(&server.url("/cors-ready")).with_credentials(CredentialsMode::Omit);
    same_origin.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(same_origin).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
    let response = net
        .fetch_blocking(cors_get(&server.url("/cors-ready")))
        .unwrap();
    assert!(response.head.from_cache);
    assert_eq!(response.head.response_type, ResponseType::Cors);
    assert_eq!(server.request_count(), 2);
    // A cached ACAO for another origin does not let this one in.
    let mut other = cors_get(&server.url("/cors-ready"));
    other.origin = Some(Url::parse("https://other.example").unwrap().origin());
    assert!(is_cors_error(&net.fetch_blocking(other)));
}

#[test]
fn preflight_responses_bypass_the_http_cache() {
    let server = counting_server(Some("1"));
    let (net, clock) = service_with_clock();
    // The preflight is fresh for an hour as an HTTP response, but its
    // CORS cache entry lasts one second.
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    clock.advance(Duration::from_secs(2));
    net.fetch_blocking(put_with_x_a(&server, "/")).unwrap();
    assert_eq!(options_only(&server).len(), 2);
    // And an HTTP-cached GET of the URL is not an answer to a preflight.
    let server = TestServer::start(|r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204)).header("access-control-allow-methods", "PUT")
        } else {
            allow_app(Reply::ok("ok")).header("cache-control", "max-age=3600")
        }
    });
    net.fetch_blocking(cors_get(&server.url("/"))).unwrap();
    net.fetch_blocking(cors_request(Method::PUT, &server.url("/")))
        .unwrap();
    assert_eq!(options_only(&server).len(), 1);
}

#[test]
fn cache_mode_no_store_cors_requests_work() {
    let server = TestServer::start(|_| allow_app(Reply::ok("x")));
    let net = service();
    let request = cors_get(&server.url("/")).with_cache_mode(CacheMode::NoStore);
    assert_eq!(
        net.fetch_blocking(request).unwrap().head.response_type,
        ResponseType::Cors
    );
}

// ---------------------------------------------------------------------------
// Navigations and subresources without an origin are unchanged
// ---------------------------------------------------------------------------

#[test]
fn navigations_are_never_tainted() {
    let target = TestServer::start(|_| Reply::ok("page"));
    let target_url = target.url("/page");
    let first = TestServer::start(move |_| Reply::redirect(302, &target_url));
    let net = service();
    // A document navigation initiated by a page, redirected cross-origin.
    let mut request = Request::parse(&first.url("/"))
        .unwrap()
        .with_destination(Destination::Document);
    request.origin = Some(page());
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::Basic);
    assert_eq!(text(&response), "page");
    assert!(target.last().header("origin").is_none());
}

#[test]
fn subresources_without_an_origin_are_basic() {
    let server = TestServer::start(|_| Reply::ok("x"));
    let net = service();
    for destination in [
        Destination::Style,
        Destination::Script,
        Destination::Image,
        Destination::Font,
        Destination::Fetch,
        Destination::Xhr,
        Destination::Other,
    ] {
        let request = Request::parse(&server.url("/"))
            .unwrap()
            .with_destination(destination);
        let response = net.fetch_blocking(request).unwrap();
        assert_eq!(
            response.head.response_type,
            ResponseType::Basic,
            "{destination:?}"
        );
        assert!(response.head.cors_exposed_headers.is_empty());
    }
    assert!(options_only(&server).is_empty());
}

// ---------------------------------------------------------------------------
// Hostile input
// ---------------------------------------------------------------------------

#[test]
fn huge_preflight_header_lists_are_handled() {
    // Thousands of allowed names and methods in one head: linear work, and
    // the cache keeps only a bounded number.
    let names: Vec<String> = (0..4000).map(|i| format!("x-header-{i}")).collect();
    let list = names.join(", ");
    let methods: Vec<String> = (0..2000).map(|i| format!("M{i}")).collect();
    let methods = format!("PUT, {}", methods.join(","));
    let server = TestServer::start(move |r| {
        if r.method == "OPTIONS" {
            allow_app(Reply::status(204))
                .header("access-control-allow-headers", &list)
                .header("access-control-allow-methods", &methods)
                .header("access-control-max-age", "600")
        } else {
            allow_app(Reply::ok("ok"))
        }
    });
    let net = service();
    let started = std::time::Instant::now();
    let request = with_headers(
        cors_request(Method::PUT, &server.url("/")),
        &[("x-header-3999", "1"), ("x-header-0", "1")],
    );
    net.fetch_blocking(request).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    // A header beyond the cache's per-entry bound is simply preflighted
    // again; correctness does not depend on the cache.
    let request = with_headers(
        cors_request(Method::PUT, &server.url("/")),
        &[("x-header-3999", "1")],
    );
    net.fetch_blocking(request).unwrap();
}

#[test]
fn many_request_headers_do_not_slow_preflight() {
    let server = permissive_server("PUT", "*");
    let net = service();
    let mut request = cors_request(Method::PUT, &server.url("/"));
    for i in 0..500 {
        request.headers.append(
            HeaderName::from_bytes(format!("x-h{i}").as_bytes()).unwrap(),
            HeaderValue::from_static("1"),
        );
    }
    let started = std::time::Instant::now();
    net.fetch_blocking(request).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    let preflight = options_only(&server).pop().unwrap();
    let listed = preflight.header("access-control-request-headers").unwrap();
    assert_eq!(listed.split(',').count(), 500);
    assert!(!listed.contains(' '));
    // Sorted bytewise.
    let mut sorted: Vec<&str> = listed.split(',').collect();
    let original = sorted.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, original);
}

#[test]
fn cors_errors_name_the_reason() {
    let server = TestServer::start(|_| Reply::ok("x"));
    let net = service();
    let error = net.fetch_blocking(cors_get(&server.url("/"))).unwrap_err();
    assert!(
        error.to_string().starts_with("blocked by CORS policy: "),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// Review fixes
// ---------------------------------------------------------------------------

/// network-1: an author header map the HTTP types cannot hold with the
/// headers added on top is an error, not a panic that leaves the fetch
/// unanswered.
#[test]
fn an_over_large_author_header_map_is_an_error_not_a_panic() {
    let server = TestServer::start(|_| Reply::ok("ok"));
    let net = service();
    let (tx, rx) = std::sync::mpsc::channel();
    let url = server.url("/");
    let origin = origin_of(&server);
    std::thread::spawn(move || {
        for count in [8_193_usize, 24_000, 24_576] {
            let mut request = cors_get(&url);
            request.origin = Some(origin.clone());
            for i in 0..count {
                let name = HeaderName::from_bytes(format!("x{i}").as_bytes()).unwrap();
                request
                    .headers
                    .try_append(name, HeaderValue::from_static("1"))
                    .unwrap();
            }
            let _ = tx.send(net.fetch_blocking(request));
        }
    });
    for _ in 0..3 {
        let result = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the fetch must settle");
        assert!(
            matches!(result, Err(NetError::HeadersTooLarge)),
            "got {result:?}"
        );
    }
    assert_eq!(server.request_count(), 0);
}

/// network-8: `Origin` on a same-origin `cors`-mode request is sent only for
/// methods other than GET and HEAD (Fetch "append a request Origin header").
#[test]
fn same_origin_gets_carry_no_origin_header() {
    let server = TestServer::start(|_| Reply::ok("ok"));
    let net = service();
    let same = |request: Request| {
        let mut request = request;
        request.origin = Some(origin_of(&server));
        request
    };
    net.fetch_blocking(same(cors_get(&server.url("/get"))))
        .unwrap();
    net.fetch_blocking(same(cors_request(Method::HEAD, &server.url("/head"))))
        .unwrap();
    let post = same(cors_request(Method::POST, &server.url("/post")))
        .with_referrer_policy(ferrite_net::ReferrerPolicy::NoReferrer)
        .with_body(&b"x"[..]);
    net.fetch_blocking(post).unwrap();
    let requests = server.requests();
    let by_path = |path: &str| requests.iter().find(|r| r.path() == path).unwrap();
    assert_eq!(by_path("/get").header("origin"), None);
    assert_eq!(by_path("/head").header("origin"), None);
    assert_eq!(
        by_path("/post").header("origin"),
        Some(server.origin().as_str()),
        "a cors-mode POST keeps its real origin whatever the referrer policy says"
    );

    // Cross-origin (response tainting "cors") always carries it.
    let other = TestServer::start(|_| allow_app(Reply::ok("ok")));
    net.fetch_blocking(cors_get(&other.url("/"))).unwrap();
    assert_eq!(other.last().header("origin"), Some(APP));
}

/// network-9: in `manual` redirect mode nothing follows the redirect, so an
/// unusable `Location` does not matter: the result is an opaque-redirect.
#[test]
fn manual_redirects_with_a_bad_location_are_still_opaque_redirects() {
    let server = TestServer::start(|_| Reply::redirect(302, "http://[::bad/"));
    let net = service();
    let mut request = cors_get(&server.url("/bad")).with_redirect_mode(RedirectMode::Manual);
    request.origin = Some(origin_of(&server));
    let response = net.fetch_blocking(request).unwrap();
    assert_eq!(response.head.response_type, ResponseType::OpaqueRedirect);
    assert_eq!(response.status().as_u16(), 302);

    // Followed, the same Location is still an error.
    let mut request = cors_get(&server.url("/bad")).with_redirect_mode(RedirectMode::Follow);
    request.origin = Some(origin_of(&server));
    assert!(matches!(
        net.fetch_blocking(request),
        Err(NetError::InvalidRedirect(_))
    ));
}
