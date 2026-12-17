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
    /// top-level document is `url` too: every cookie a request from it would
    /// carry, except `HttpOnly` ones.
    fn document_cookies(&self, _url: &Url) -> String {
        String::new()
    }

    /// An assignment to `document.cookie` in the document `url`. Scripts can
    /// neither create nor replace `HttpOnly` cookies.
    fn set_document_cookie(&self, _url: &Url, _cookie: &str) {}
}

impl Fetcher for NetService {
    fn fetch(&self, request: Request, sink: Box<dyn FetchEventSink>) -> Canceller {
        self.fetch_with_sink(request, sink).1
    }

    fn client(&self) -> ClientInfo {
        ClientInfo::from(self.config())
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
}
