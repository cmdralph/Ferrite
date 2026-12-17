//! What the engine needs of the network, so that the network can be this
//! process's [`NetService`] or a pipe to the browser's.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::handle::{Canceller, FetchEventSink};
use crate::request::Request;
use crate::service::{NetConfig, NetService};

/// What `navigator` reports about the browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// The `User-Agent` header the network layer sends.
    pub user_agent: String,
    /// The `Accept-Language` header value.
    pub accept_language: String,
}

impl From<&NetConfig> for ClientInfo {
    fn from(config: &NetConfig) -> Self {
        Self {
            user_agent: config.user_agent.clone(),
            accept_language: config.accept_language.clone(),
        }
    }
}

/// What the engine needs of the network: [`NetService`] itself, or a
/// renderer process's pipe to the browser's.
pub trait Fetcher: Send + Sync {
    /// Starts a fetch. Its events go to `sink`, on any thread; returning
    /// `false` from the sink cancels the fetch. The [`Canceller`] stops it
    /// early.
    fn fetch(&self, request: Request, sink: Box<dyn FetchEventSink>) -> Canceller;

    /// What `navigator` reports.
    fn client(&self) -> ClientInfo;

    /// What `document.cookie` reads in the document `url` of a tab whose
    /// top-level document is `url` too (RFC 6265bis §5.8.2): every cookie a
    /// same-site request from it would carry, in the order of requests,
    /// except `HttpOnly` ones. Empty for a URL that is not `http(s):`.
    /// Never waits for the network.
    fn document_cookies(&self, _url: &Url) -> String {
        String::new()
    }

    /// An assignment to `document.cookie` in the document `url` (RFC 6265bis
    /// §5.7 for a non-HTTP API). Scripts can neither create nor replace
    /// `HttpOnly` cookies; a string with control characters, or over the
    /// limits of a cookie, is ignored. Never waits for the network.
    fn set_document_cookie(&self, _url: &Url, _cookie: &str) {}
}

impl Fetcher for NetService {
    fn fetch(&self, request: Request, sink: Box<dyn FetchEventSink>) -> Canceller {
        self.fetch_with_sink(request, sink).1
    }

    fn client(&self) -> ClientInfo {
        ClientInfo::from(self.config())
    }

    fn document_cookies(&self, url: &Url) -> String {
        self.cookies().document_cookie(url, None)
    }

    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        self.cookies().set_document_cookie(url, None, cookie);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::handle::FetchEvent;

    #[test]
    fn a_net_service_is_a_fetcher() {
        let net = NetService::new(NetConfig {
            user_agent: "Test/1".into(),
            accept_language: "de".into(),
            worker_threads: 1,
            ..NetConfig::default()
        })
        .expect("service starts");
        let fetcher: Arc<dyn Fetcher> = net;
        assert_eq!(
            fetcher.client(),
            ClientInfo {
                user_agent: "Test/1".into(),
                accept_language: "de".into(),
            }
        );
        let (tx, rx) = mpsc::channel::<FetchEvent>();
        let request = Request::parse("data:text/plain,hello").expect("parses");
        let _canceller = fetcher.fetch(request, Box::new(tx));
        let mut body = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("an event") {
                FetchEvent::Head(head) => assert_eq!(head.status.as_u16(), 200),
                FetchEvent::Data(bytes) => body.extend_from_slice(&bytes),
                FetchEvent::Done(result) => {
                    result.expect("the fetch succeeds");
                    break;
                }
            }
        }
        assert_eq!(body, b"hello");
    }

    fn service() -> (Arc<NetService>, Arc<crate::clock::ManualClock>) {
        let clock = Arc::new(crate::clock::ManualClock::new(
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        ));
        let net = NetService::new(NetConfig {
            worker_threads: 1,
            clock: clock.clone(),
            ..NetConfig::default()
        })
        .expect("service starts");
        (net, clock)
    }

    /// A `Set-Cookie` header received for `at`, as the network layer stores it.
    fn received(net: &NetService, at: &str, header: &str) {
        let at = Url::parse(at).expect("url");
        let ctx = crate::cookies::CookieContext {
            url: &at,
            http_api: true,
            same_site: true,
            top_level_navigation: true,
            safe_method: true,
        };
        net.cookies()
            .store_from_response(&ctx, std::iter::once(header.as_bytes()));
    }

    fn sent(net: &NetService, at: &str) -> String {
        let at = Url::parse(at).expect("url");
        let ctx = crate::cookies::CookieContext {
            url: &at,
            http_api: true,
            same_site: true,
            top_level_navigation: true,
            safe_method: true,
        };
        net.cookies().cookie_header(&ctx).unwrap_or_default()
    }

    #[test]
    fn scripts_read_what_responses_set_except_http_only() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/dir/page.html").expect("url");
        received(&net, page.as_str(), "a=1; Path=/");
        received(&net, page.as_str(), "secret=2; HttpOnly; Path=/");
        received(&net, page.as_str(), "deep=3; Path=/dir/");
        received(&net, page.as_str(), "other=4; Path=/elsewhere");
        // Requests order longer paths first; so does the getter.
        assert_eq!(fetcher.document_cookies(&page), "deep=3; a=1");
        assert_eq!(sent(&net, page.as_str()), "deep=3; secret=2; a=1");
    }

    #[test]
    fn scripts_set_cookies_that_requests_carry() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/").expect("url");
        fetcher.set_document_cookie(&page, "js=1; Path=/");
        fetcher.set_document_cookie(&page, "=nameless");
        assert_eq!(fetcher.document_cookies(&page), "js=1; nameless");
        assert_eq!(sent(&net, "https://example.test/x"), "js=1; nameless");
        // Not for another host.
        assert_eq!(sent(&net, "https://other.test/"), "");
        // Max-Age=0 deletes.
        fetcher.set_document_cookie(&page, "js=; Max-Age=0; Path=/");
        assert_eq!(fetcher.document_cookies(&page), "nameless");
    }

    #[test]
    fn scripts_cannot_create_or_replace_http_only_cookies() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/").expect("url");
        fetcher.set_document_cookie(&page, "mine=1; HttpOnly");
        assert_eq!(sent(&net, page.as_str()), "");
        received(&net, page.as_str(), "sid=server; HttpOnly; Path=/");
        fetcher.set_document_cookie(&page, "sid=script; Path=/");
        fetcher.set_document_cookie(&page, "sid=; Max-Age=0; Path=/");
        assert_eq!(sent(&net, page.as_str()), "sid=server");
        assert_eq!(fetcher.document_cookies(&page), "");
    }

    #[test]
    fn script_cookies_follow_secure_and_prefix_rules() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        let insecure = Url::parse("http://example.test/").expect("url");
        let secure = Url::parse("https://example.test/").expect("url");
        fetcher.set_document_cookie(&insecure, "s=1; Secure");
        fetcher.set_document_cookie(&insecure, "__Secure-a=1");
        fetcher.set_document_cookie(&insecure, "__Host-a=1; Path=/");
        assert_eq!(fetcher.document_cookies(&insecure), "");
        fetcher.set_document_cookie(&secure, "__Host-a=1; Secure; Path=/");
        fetcher.set_document_cookie(&secure, "__Host-b=1; Secure; Path=/; Domain=example.test");
        fetcher.set_document_cookie(&secure, "__Secure-c=1; Secure");
        fetcher.set_document_cookie(&secure, "__Secure-d=1");
        assert_eq!(
            fetcher.document_cookies(&secure),
            "__Host-a=1; __Secure-c=1"
        );
        // Secure cookies are not shown to an insecure document, and it
        // cannot overwrite them.
        assert_eq!(fetcher.document_cookies(&insecure), "");
        fetcher.set_document_cookie(&insecure, "__Secure-c=evil");
        assert_eq!(
            fetcher.document_cookies(&secure),
            "__Host-a=1; __Secure-c=1"
        );
    }

    #[test]
    fn documents_without_cookies_get_none() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        for url in [
            "about:blank",
            "data:text/html,x",
            "file:///tmp/x.html",
            "ferrite://compat/",
        ] {
            let url = Url::parse(url).expect("url");
            fetcher.set_document_cookie(&url, "a=1");
            assert_eq!(fetcher.document_cookies(&url), "", "{url}");
        }
        assert!(net.cookies().is_empty());
    }

    #[test]
    fn script_cookies_respect_the_limits_of_the_jar() {
        let (net, _) = service();
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/").expect("url");
        // Control characters ignore the whole string (but a tab is fine).
        for bad in ["a=1\n", "a=1\r", "a=\u{7}", "a=1; Path=/\u{0}", "a=1\u{7f}"] {
            fetcher.set_document_cookie(&page, bad);
        }
        assert_eq!(fetcher.document_cookies(&page), "");
        fetcher.set_document_cookie(&page, "t=a\tb");
        assert_eq!(fetcher.document_cookies(&page), "t=a\tb");
        // Name and value: at most 4096 bytes together.
        let name = "n".repeat(2048);
        fetcher.set_document_cookie(&page, &format!("{name}={}", "v".repeat(2049)));
        assert_eq!(net.cookies().len(), 1);
        fetcher.set_document_cookie(&page, &format!("{name}={}", "v".repeat(2048)));
        assert_eq!(net.cookies().len(), 2);
        // A string far over the limits is ignored without being parsed.
        let huge = format!("big=1; Path=/; {}", "x".repeat(10 << 20));
        fetcher.set_document_cookie(&page, &huge);
        assert_eq!(net.cookies().len(), 2);
        // One site cannot hold more than the jar's per-site limit.
        for i in 0..400 {
            fetcher.set_document_cookie(&page, &format!("c{i}=1"));
        }
        assert!(net.cookies().len() <= 180);
        // The newest survive.
        assert!(fetcher.document_cookies(&page).contains("c399=1"));
    }

    #[test]
    fn script_cookies_expire_with_the_clock() {
        let (net, clock) = service();
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/").expect("url");
        fetcher.set_document_cookie(&page, "short=1; Max-Age=60");
        fetcher.set_document_cookie(&page, "session=1");
        assert_eq!(fetcher.document_cookies(&page), "short=1; session=1");
        clock.advance(Duration::from_secs(61));
        assert_eq!(fetcher.document_cookies(&page), "session=1");
    }

    #[test]
    fn script_cookies_of_a_third_party_context_are_not_this_interface() {
        // The interface is for a tab's top-level document: its cookies are
        // first-party, so blocking third-party cookies does not hide them.
        let (net, _) = service();
        assert!(net.cookies().blocks_third_party_cookies());
        let fetcher: &dyn Fetcher = &*net;
        let page = Url::parse("https://example.test/").expect("url");
        fetcher.set_document_cookie(&page, "first=1");
        assert_eq!(fetcher.document_cookies(&page), "first=1");
    }
}
