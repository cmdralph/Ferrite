//! Live network tests. Ignored by default; run with
//! `cargo test -p ferrite-net --test network -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, OnceLock};

use ferrite_net::{
    Destination, HeaderName, HeaderValue, HttpVersion, NetConfig, NetService, Request, Response,
};

fn net() -> &'static Arc<NetService> {
    static NET: OnceLock<Arc<NetService>> = OnceLock::new();
    NET.get_or_init(|| NetService::new(NetConfig::default()).expect("service"))
}

fn fetch(url: &str) -> Response {
    let request = Request::parse(url)
        .expect("url")
        .with_destination(Destination::Document);
    let response = net().fetch_blocking(request).expect("fetch");
    report(url, &response);
    response
}

fn report(url: &str, response: &Response) {
    let head = &response.head;
    let security = head
        .security
        .as_ref()
        .map(|s| {
            format!(
                "{} {} alpn={} cert=[{}] issuer=[{}]",
                s.protocol,
                s.cipher_suite,
                s.alpn.as_deref().unwrap_or("-"),
                s.certificate.as_ref().map_or("", |c| c.subject.as_str()),
                s.certificate.as_ref().map_or("", |c| c.issuer.as_str()),
            )
        })
        .unwrap_or_else(|| "no TLS".to_string());
    println!(
        "{url}\n  -> {} {} via {} | final {} | redirected={} | body {} bytes | encoding {} | {security} | total {:?}",
        head.status.as_u16(),
        head.status_text,
        head.version,
        head.url,
        head.redirected,
        response.body.len(),
        head.header_str("content-encoding").unwrap_or("identity"),
        head.timing.end,
    );
}

fn assert_tls(response: &Response) {
    let security = response.head.security.as_ref().expect("TLS info");
    assert!(security.protocol.starts_with("TLSv1."), "{security:?}");
    assert!(!security.cipher_suite.is_empty());
    let certificate = security.certificate.as_ref().expect("certificate");
    assert!(!certificate.subject.is_empty() && !certificate.issuer.is_empty());
    let timing = &response.head.timing;
    assert!(timing.tls.is_some() || timing.reused_connection || response.head.from_cache);
}

#[test]
#[ignore = "network"]
fn example_com() {
    let response = fetch("https://example.com/");
    assert!(response.head.ok());
    assert!(response.text_lossy().contains("Example Domain"));
    assert_tls(&response);
}

#[test]
#[ignore = "network"]
fn wikipedia_uses_http2() {
    let response = fetch("https://www.wikipedia.org/");
    assert!(response.head.ok());
    assert_eq!(response.head.version, HttpVersion::H2);
    assert_eq!(
        response
            .head
            .security
            .as_ref()
            .and_then(|s| s.alpn.as_deref()),
        Some("h2")
    );
    assert!(response.body.len() > 10_000);
}

#[test]
#[ignore = "network"]
fn hacker_news() {
    let response = fetch("https://news.ycombinator.com/");
    assert!(response.head.ok());
    assert!(response.text_lossy().contains("Hacker News"));
}

#[test]
#[ignore = "network"]
fn docs_rs() {
    let response = fetch("https://docs.rs/");
    assert!(response.head.ok());
    assert!(!response.body.is_empty());
}

#[test]
#[ignore = "network"]
fn github() {
    let response = fetch("https://github.com/");
    assert!(response.head.ok());
    assert!(response.body.len() > 10_000);
}

#[test]
#[ignore = "network"]
fn lobsters() {
    let response = fetch("https://lobste.rs/");
    assert!(response.head.ok());
    assert!(!response.body.is_empty());
}

#[test]
#[ignore = "network"]
fn http_github_redirects_to_https() {
    let response = fetch("http://github.com/");
    assert!(response.head.ok());
    assert!(response.head.redirected);
    assert_eq!(response.head.url.scheme(), "https");
    assert_eq!(
        response.head.url_list.first().map(|u| u.scheme()),
        Some("http")
    );
}

#[test]
#[ignore = "network"]
fn http_wikipedia_redirects_to_https() {
    let response = fetch("http://wikipedia.org/");
    assert!(response.head.ok());
    assert!(response.head.redirected);
    assert_eq!(response.head.url.scheme(), "https");
    assert_eq!(
        response.head.url_list.first().map(|u| u.scheme()),
        Some("http")
    );
}

#[test]
#[ignore = "network"]
fn brotli_encoded_resource() {
    let request = Request::parse("https://www.google.com/")
        .expect("url")
        .with_destination(Destination::Document)
        .with_header(
            HeaderName::from_static("accept-encoding"),
            HeaderValue::from_static("br"),
        );
    let response = net().fetch_blocking(request).expect("fetch");
    report("https://www.google.com/ (Accept-Encoding: br)", &response);
    assert!(response.head.ok());
    assert_eq!(response.head.header_str("content-encoding"), Some("br"));
    let text = response.text_lossy().to_ascii_lowercase();
    assert!(
        text.contains("<html") || text.contains("<!doctype"),
        "decoded HTML"
    );
}

#[test]
#[ignore = "network"]
fn connection_reuse_over_tls() {
    let first = fetch("https://example.com/");
    let second = fetch("https://example.com/?again");
    assert!(first.head.ok() && second.head.ok());
    assert!(second.head.timing.reused_connection);
}
