//! Offline TLS tests against a local rustls server with fixture
//! certificates (`tests/data/tls`, see its README): ALPN and HTTP/2,
//! certificate verification, server names for IP hosts, and the absence of
//! any insecure fallback.

// Tests may unwrap (workspace rule: no unwrap/expect outside tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Reply, TestServer, TlsOptions, tls_fixture};
use ferrite_net::{HttpVersion, NetConfig, NetError, NetService, Request, Response};

/// A service that trusts the fixture CA in addition to webpki-roots.
fn trusting_service() -> Arc<NetService> {
    NetService::new(NetConfig {
        additional_root_certificates: vec![tls_fixture("ca.cert.der")],
        request_timeout: Duration::from_secs(10),
        ..NetConfig::default()
    })
    .expect("service")
}

fn get(net: &NetService, url: &str) -> Result<Response, NetError> {
    net.fetch(Request::parse(url).expect("url"))
        .wait_timeout(Duration::from_secs(30))
}

fn echo(r: &common::Recorded) -> Reply {
    Reply::ok(format!("{} {}", r.method, r.target)).header("content-type", "text/plain")
}

#[test]
fn alpn_negotiates_http2() {
    let server = TestServer::start_tls(TlsOptions::default(), echo);
    let net = trusting_service();
    for host in ["127.0.0.1", "localhost"] {
        let response = get(&net, &server.url_with_host(host, "/h2?x=1")).unwrap();
        assert_eq!(response.head.version, HttpVersion::H2, "{host}");
        assert_eq!(String::from_utf8_lossy(&response.body), "GET /h2?x=1");
        let security = response.head.security.as_ref().unwrap();
        assert_eq!(security.alpn.as_deref(), Some("h2"));
        assert_eq!(security.protocol, "TLSv1.3");
        let certificate = security.certificate.as_ref().unwrap();
        assert_eq!(certificate.subject, "CN=localhost");
        assert!(
            certificate
                .subject_alt_names
                .iter()
                .any(|n| n == "127.0.0.1")
        );
        assert_eq!(certificate.issuer, "CN=Ferrite Test CA");
    }
    // HTTP/2 carries the authority as a pseudo-header, not `Host`.
    let last = server.last();
    assert_eq!(
        last.header("host"),
        Some(format!("localhost:{}", server.addr.port()).as_str())
    );
}

#[test]
fn http11_without_h2_alpn() {
    for alpn in [vec![b"http/1.1".to_vec()], Vec::new()] {
        let server = TestServer::start_tls(
            TlsOptions {
                alpn: alpn.clone(),
                ..TlsOptions::default()
            },
            echo,
        );
        let net = trusting_service();
        let first = get(&net, &server.url("/one")).unwrap();
        let second = get(&net, &server.url("/two")).unwrap();
        assert_eq!(first.head.version, HttpVersion::Http11, "{alpn:?}");
        assert_eq!(String::from_utf8_lossy(&second.body), "GET /two");
        // The TLS connection is pooled and reused.
        assert!(second.head.timing.reused_connection);
        assert_eq!(
            server.handshakes.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }
}

#[test]
fn tls12_servers_work() {
    let server = TestServer::start_tls(
        TlsOptions {
            tls12_only: true,
            ..TlsOptions::default()
        },
        echo,
    );
    let response = get(&trusting_service(), &server.url("/")).unwrap();
    assert_eq!(response.head.security.unwrap().protocol, "TLSv1.2");
}

#[test]
fn ip_hosts_are_verified_against_ip_sans_without_sni() {
    let server = TestServer::start_tls(TlsOptions::default(), echo);
    let net = trusting_service();
    get(&net, &server.url_with_host("127.0.0.1", "/")).unwrap();
    // Different origin, so a second handshake.
    get(&net, &server.url_with_host("localhost", "/")).unwrap();
    let names = server.server_names.lock().unwrap().clone();
    // RFC 6066 §3: literal IP addresses are not sent as SNI.
    assert_eq!(names, vec![None, Some("localhost".to_string())]);

    if let Some(v6) = TestServer::try_start_tls(
        TlsOptions {
            bind: "[::1]:0",
            ..TlsOptions::default()
        },
        echo,
    ) {
        let url = format!("https://[::1]:{}/v6", v6.addr.port());
        let response = get(&net, &url).unwrap();
        assert_eq!(String::from_utf8_lossy(&response.body), "GET /v6");
    }
}

#[test]
fn certificate_problems_are_fatal_without_fallback() {
    // A certificate for another name.
    let wrong = TestServer::start_tls(
        TlsOptions {
            cert: "wrong",
            ..TlsOptions::default()
        },
        echo,
    );
    let net = trusting_service();
    for host in ["127.0.0.1", "localhost"] {
        let result = get(&net, &wrong.url_with_host(host, "/"));
        assert!(matches!(result, Err(NetError::Tls { .. })), "{result:?}");
    }
    // A certificate from a CA that is not trusted (webpki-roots only).
    let untrusted = TestServer::start_tls(TlsOptions::default(), echo);
    let default_net = NetService::new(NetConfig::default()).unwrap();
    let result = get(&default_net, &untrusted.url("/"));
    match result {
        Err(NetError::Tls { message, .. }) => {
            assert!(
                message.to_ascii_lowercase().contains("certificate"),
                "{message}"
            );
        }
        other => panic!("expected a TLS error, got {other:?}"),
    }
    // HTTPS-Only mode does not turn a certificate error into an offer to
    // continue insecurely, and nothing was ever sent in the clear.
    let https_only = NetService::new(NetConfig {
        https_only: true,
        ..NetConfig::default()
    })
    .unwrap();
    assert!(matches!(
        get(&https_only, &untrusted.url("/")),
        Err(NetError::Tls { .. })
    ));
    assert_eq!(wrong.request_count(), 0);
    assert_eq!(untrusted.request_count(), 0);
    assert_eq!(
        untrusted
            .handshakes
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[test]
fn plaintext_or_silent_servers_on_https_are_errors() {
    use std::io::Write;
    // A server that answers the ClientHello with plain HTTP.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(1) {
            let Ok(mut stream) = stream else { return };
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let result = get(&trusting_service(), &format!("https://127.0.0.1:{port}/"));
    assert!(matches!(result, Err(NetError::Tls { .. })), "{result:?}");

    // A server that never answers the handshake is bounded by the connect
    // timeout.
    let silent = TestServer::start(|_| Reply::ok("never"));
    let net = NetService::new(NetConfig {
        connect_timeout: Duration::from_secs(1),
        ..NetConfig::default()
    })
    .unwrap();
    let started = std::time::Instant::now();
    let result = get(&net, &format!("https://127.0.0.1:{}/", silent.addr.port()));
    assert_eq!(
        result.unwrap_err(),
        NetError::Timeout {
            phase: ferrite_net::TimeoutPhase::Connect
        }
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn many_concurrent_requests_share_one_h2_connection() {
    let server = TestServer::start_tls(TlsOptions::default(), |r| {
        Reply::ok(r.target.clone()).delay(Duration::from_millis(5))
    });
    let net = trusting_service();
    let handles: Vec<_> = (0..300)
        .map(|i| {
            (
                i,
                net.fetch(Request::parse(&server.url(&format!("/{i}"))).unwrap()),
            )
        })
        .collect();
    for (i, handle) in handles {
        let response = handle.wait_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(response.head.version, HttpVersion::H2);
        assert_eq!(String::from_utf8_lossy(&response.body), format!("/{i}"));
    }
    assert_eq!(server.connection_count(), 1);
}

#[test]
fn h2_framing_violations_are_errors() {
    let server = TestServer::start_tls(TlsOptions::default(), |r| match r.path() {
        // DATA shorter than the declared content-length (RFC 9113 §8.1.1).
        "/short" => Reply::ok("hello").header("content-length", "100"),
        "/long" => Reply::ok("hello world").header("content-length", "2"),
        _ => Reply::ok("fine"),
    });
    let net = trusting_service();
    for path in ["/short", "/long"] {
        let result = get(&net, &server.url(path));
        assert!(
            matches!(result, Err(NetError::Protocol(_))),
            "{path}: {result:?}"
        );
    }
    // The connection (or a new one) still serves other streams.
    assert_eq!(
        String::from_utf8_lossy(&get(&net, &server.url("/ok")).unwrap().body),
        "fine"
    );
}

#[test]
fn tls_sessions_and_connections_are_partitioned_by_top_level_site() {
    // Every response closes its connection, so each request handshakes.
    let server = TestServer::start_tls(
        TlsOptions {
            alpn: vec![b"http/1.1".to_vec()],
            ..TlsOptions::default()
        },
        |_| Reply::ok("x").close(),
    );
    let net = trusting_service();
    let fetch_for = |site: &str| {
        let request = Request::parse(&server.url("/"))
            .unwrap()
            .with_top_level_site(ferrite_net::Site::parse(site).unwrap());
        let response = net
            .fetch(request)
            .wait_timeout(Duration::from_secs(30))
            .unwrap();
        response.head.security.unwrap().resumed
    };
    assert!(!fetch_for("https://a.example"));
    // The same partition resumes its session.
    assert!(fetch_for("https://a.example"));
    // Another top-level site cannot resume (and so cannot be linked to) it.
    assert!(!fetch_for("https://b.example"));
    assert!(fetch_for("https://b.example"));
}
