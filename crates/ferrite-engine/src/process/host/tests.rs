//! The browser's side against a renderer that is played by the test,
//! message by message: what an honest one does and every kind of thing a
//! hostile one might.
//!
//! The renderer's ends are in-memory pipes ([`crate::process::pipe`]), so the
//! reader, the writer, the policy and the outbox are the production ones.
//! Tests take [`serial`] because some of them count threads.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, MutexGuard};

use ferrite_gfx::Point;
use ferrite_gfx::compat::CompatArea;
use ferrite_gfx::test_font::AhemFont;
use ferrite_net::{FetchEvent, NetConfig, NetError, Request};
use ferrite_store::StorageChange;
use serde::Serialize;

use super::*;
use crate::messages::{Modifiers, MouseButton, SecurityState, TabId};
use crate::process::frames::{FrameMessage, Pixels};
use crate::process::link::{Ends, MemChild, link};
use crate::process::memory::MemorySampler;
use crate::process::pipe::{PipeReader, PipeWriter};
use crate::process::protocol::{CallOp, CallReply, FetchRequest, FromRenderer, WireEvent};
use crate::web_storage::{StorageNotice, StorageOp, StorageReply};

mod boundary;

/// Wait until no connection thread of any test is left.
fn no_threads() {
    let start = Instant::now();
    while live_threads() != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{} connection threads are left",
            live_threads()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Tests that count threads must not overlap with others that make some.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<EngineEvent>>,
    changed: Condvar,
}

impl EventSink for Recorder {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        self.events.lock().unwrap().push(event);
        self.changed.notify_all();
    }
}

impl Recorder {
    fn events(&self) -> Vec<EngineEvent> {
        self.events.lock().unwrap().clone()
    }

    fn wait_for(&self, what: &str, pred: impl Fn(&[EngineEvent]) -> bool) -> Vec<EngineEvent> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut events = self.events.lock().unwrap();
        loop {
            if pred(&events) {
                return events.clone();
            }
            let now = Instant::now();
            assert!(now < deadline, "timed out waiting for {what}: {events:?}");
            events = self
                .changed
                .wait_timeout(events, Duration::from_millis(20))
                .unwrap()
                .0;
        }
    }

    fn crashes(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::Crashed { reason } => Some(reason),
                _ => None,
            })
            .collect()
    }

    fn wait_crash(&self) -> String {
        let events = self.wait_for("a crash", |e| {
            e.iter().any(|e| matches!(e, EngineEvent::Crashed { .. }))
        });
        events
            .into_iter()
            .find_map(|e| match e {
                EngineEvent::Crashed { reason } => Some(reason),
                _ => None,
            })
            .unwrap()
    }
}

struct NoMemory;

impl MemorySampler for NoMemory {
    fn resident(&self, _pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
        Ok(HashMap::new())
    }
}

fn limits() -> ProcessLimits {
    ProcessLimits {
        ping_interval: Duration::from_secs(3600),
        shutdown_grace: Duration::from_millis(200),
        keepalive_grace: Duration::from_millis(300),
        ..ProcessLimits::default()
    }
}

fn config(limits: ProcessLimits, storage: Arc<WebStorage>) -> ProcessConfig {
    ProcessConfig {
        command: RendererCommand::new("not used"),
        net: NetService::new(NetConfig {
            worker_threads: 1,
            ..NetConfig::default()
        })
        .unwrap(),
        text: Arc::new(AhemFont),
        search_url: "https://search.example/?q=%s".into(),
        compat: CompatLog::new(),
        storage,
        scripting: true,
        limits,
    }
}

/// The browser's side of one tab, and the test as its renderer.
struct Rig {
    _serial: Option<MutexGuard<'static, ()>>,
    tab: Option<ProcessTab>,
    host: Arc<Host>,
    sink: Arc<Recorder>,
    config: ProcessConfig,
    /// What the renderer reads.
    input: PipeReader,
    /// What the renderer writes.
    output: PipeWriter,
    child: Arc<MemChild>,
    buffer: Vec<u8>,
}

impl Rig {
    fn new() -> Self {
        Self::with(limits(), 1 << 20)
    }

    fn with(limits: ProcessLimits, capacity: usize) -> Self {
        Self::with_storage(limits, capacity, WebStorage::in_memory(), TabId(1))
    }

    fn with_storage(
        limits: ProcessLimits,
        capacity: usize,
        storage: Arc<WebStorage>,
        id: TabId,
    ) -> Self {
        let serial = serial();
        let config = config(limits, storage);
        Self::build(Some(serial), config, capacity, id)
    }

    /// Another tab on the same network service (and so the same few
    /// worker threads) as `other`. The test holds `other`, which holds the
    /// lock of the serial tests.
    fn sharing(other: &Rig, limits: ProcessLimits, capacity: usize) -> Self {
        let mut config = config(limits, WebStorage::in_memory());
        config.net = other.config.net.clone();
        Self::build(None, config, capacity, TabId(2))
    }

    fn build(
        serial: Option<MutexGuard<'static, ()>>,
        config: ProcessConfig,
        capacity: usize,
        id: TabId,
    ) -> Self {
        let sink = Arc::new(Recorder::default());
        let host = Host::new(
            id,
            &config,
            Size::new(800.0, 600.0),
            1.0,
            None,
            sink.clone(),
            Watchdog::new(Arc::new(NoMemory)),
        );
        let Ends {
            input,
            mut output,
            child,
        } = link(&host, capacity).unwrap();
        ferrite_ipc::write_handshake(&mut output).unwrap();
        let mut rig = Self {
            _serial: serial,
            tab: Some(ProcessTab::from_host(host.clone())),
            host,
            sink,
            config,
            input,
            output,
            child,
            buffer: Vec::new(),
        };
        // The browser says hello first, and the first message is `Init`.
        ferrite_ipc::expect_handshake(&mut rig.input).unwrap();
        assert!(matches!(rig.heard(), ToRenderer::Init(_)));
        rig
    }

    fn tab(&self) -> &ProcessTab {
        self.tab.as_ref().unwrap()
    }

    /// The renderer says something.
    fn say(&mut self, message: &FromRenderer) {
        self.say_serialized(message);
    }

    fn say_serialized<T: Serialize>(&mut self, message: &T) {
        let bytes = ferrite_ipc::to_bytes(message).unwrap();
        // The pipe may be closed by then (the browser ended the renderer).
        let _ = ferrite_ipc::write_message(&mut self.output, &bytes);
    }

    /// The next message the browser sent.
    fn heard(&mut self) -> ToRenderer {
        if !ferrite_ipc::read_message(&mut self.input, &mut self.buffer).unwrap() {
            std::thread::sleep(Duration::from_millis(1500));
            panic!("the browser closed the pipe: {:?}", self.sink.crashes());
        }
        ferrite_ipc::from_bytes(&self.buffer).unwrap()
    }

    /// Messages until the end of the stream, or until `pred` finds one.
    fn heard_until(&mut self, pred: impl Fn(&ToRenderer) -> bool) -> Vec<ToRenderer> {
        let mut all = Vec::new();
        loop {
            let message = self.heard();
            let found = pred(&message);
            all.push(message);
            if found {
                return all;
            }
        }
    }

    /// The user asks for `url`, the renderer fetches it (the browser lets
    /// the request through and sees the response head) and commits it.
    fn open(&mut self, url: &str) {
        assert!(
            self.tab()
                .send(EngineCommand::Navigate { input: url.into() })
        );
        assert!(matches!(
            self.heard(),
            ToRenderer::Command(EngineCommand::Navigate { .. })
        ));
        let parsed = ferrite_net::Url::parse(url).unwrap();
        if matches!(parsed.scheme(), "http" | "https" | "file" | "data") {
            static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
            let id = IDS.fetch_add(1, Ordering::SeqCst);
            let mut request =
                Request::get(parsed.clone()).with_destination(ferrite_net::Destination::Document);
            let mut policy = lock(&self.host.policy);
            policy.authorize(id, &mut request).unwrap();
            let mut head = ferrite_net::Response::new(
                parsed,
                ferrite_net::StatusCode::OK,
                ferrite_net::HeaderMap::new(),
                Vec::new(),
            )
            .head;
            policy.response(id, &mut head);
            policy.finished(id);
        }
        self.say(&FromRenderer::Commit { url: url.into() });
        self.say(&FromRenderer::Event(WireEvent::Committed {
            url: url.into(),
            security: SecurityState::Insecure,
        }));
    }

    /// Wait until the browser has done what the renderer said so far: a
    /// ping (answered by the renderer) comes back in order.
    fn sync(&mut self) {
        let n = self.host.pinged.load(Ordering::SeqCst) + 1;
        assert!(self.host.ping(n));
        self.heard_until(|m| matches!(m, ToRenderer::Ping(m) if *m == n));
        self.say(&FromRenderer::Pong(n));
        let start = Instant::now();
        while self.host.answered.load(Ordering::SeqCst) < n {
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The browser ended the renderer for a cause: its reason.
    fn assert_ended(&mut self, mention: &str) {
        let reason = self.sink.wait_crash();
        assert!(reason.contains(mention), "{reason}");
        assert!(self.child.was_killed(), "the process was not killed");
        let start = Instant::now();
        while !self.tab().is_finished() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(self.sink.crashes().len(), 1, "exactly one Crashed");
        assert!(!self.tab().send(EngineCommand::Stop));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // Let the tab go before the pipes.
        self.tab.take();
    }
}

fn request(url: &str, origin: &str) -> Request {
    let mut request = Request::parse(url).unwrap();
    request.destination = ferrite_net::Destination::Fetch;
    request.origin = Some(ferrite_net::Url::parse(origin).unwrap().origin());
    request
}

fn fetch_message(id: u64, request: Request, keepalive: bool) -> FromRenderer {
    FromRenderer::Fetch(Box::new(FetchRequest {
        id,
        request,
        max_bytes: 1 << 20,
        keepalive,
    }))
}

const SITE: &str = "https://a.test/";
const ORIGIN: &str = "https://a.test";

// ---------------------------------------------------------------------------
// An honest renderer
// ---------------------------------------------------------------------------

#[test]
fn an_honest_renderer_gets_its_fetches_and_the_ui_gets_its_events() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&fetch_message(
        1,
        request("data:text/plain,hello", ORIGIN),
        false,
    ));
    let heard = rig.heard_until(|m| {
        matches!(
            m,
            ToRenderer::Fetch {
                event: FetchEvent::Done(_),
                ..
            }
        )
    });
    let mut body = Vec::new();
    for message in heard {
        match message {
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Head(head),
            } => assert_eq!(head.status.as_u16(), 200),
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Data(bytes),
            } => body.extend_from_slice(&bytes),
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Done(result),
            } => {
                result.unwrap();
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(body, b"hello");
    rig.say(&FromRenderer::Event(WireEvent::TitleChanged("T".into())));
    rig.sink.wait_for("the title", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "T"))
    });
    let events = rig.sink.events();
    assert!(
        matches!(
            &events[0],
            EngineEvent::Committed { url, security: SecurityState::Secure { .. } } if url == SITE
        ),
        "{events:?}"
    );
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_request_that_policy_refuses_fails_and_the_renderer_lives() {
    let mut rig = Rig::new();
    rig.open(SITE);
    // Another origin's request.
    rig.say(&fetch_message(
        1,
        request("data:text/plain,x", "https://b.test"),
        false,
    ));
    let heard = rig.heard();
    assert!(
        matches!(
            &heard,
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Done(Err(NetError::Blocked { .. }))
            }
        ),
        "{heard:?}"
    );
    // A forbidden method.
    let mut trace = request("data:text/plain,x", ORIGIN);
    trace.method = ferrite_net::Method::TRACE;
    rig.say(&fetch_message(2, trace, false));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Fetch {
            id: 2,
            event: FetchEvent::Done(Err(NetError::Blocked { .. }))
        }
    ));
    // The id can be used again: nothing was left in flight.
    rig.say(&fetch_message(
        1,
        request("data:text/plain,y", ORIGIN),
        false,
    ));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Fetch {
            id: 1,
            event: FetchEvent::Head(_)
        }
    ));
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_fetch_that_outgrows_what_the_renderer_took_ends_with_a_size_error() {
    let mut rig = Rig::new();
    rig.open(SITE);
    let mut body = String::from("data:text/plain,");
    body.push_str(&"x".repeat(5000));
    rig.say(&FromRenderer::Fetch(Box::new(FetchRequest {
        id: 1,
        request: request(&body, ORIGIN),
        max_bytes: 1000,
        keepalive: false,
    })));
    let heard = rig.heard_until(|m| {
        matches!(
            m,
            ToRenderer::Fetch {
                event: FetchEvent::Done(_),
                ..
            }
        )
    });
    assert!(
        matches!(
            heard.last(),
            Some(ToRenderer::Fetch {
                event: FetchEvent::Done(Err(NetError::BodyTooLarge { limit: 1000 })),
                ..
            })
        ),
        "{heard:?}"
    );
    assert!(lock(&rig.host.fetches).map.is_empty());
}

#[test]
fn storage_calls_for_the_documents_origin_are_served_and_others_see_nothing() {
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 1 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: ORIGIN.into(),
            op: StorageOp::Set("k".into(), "v".into()),
        },
    });
    let ToRenderer::Reply { call: 1, reply } = rig.heard() else {
        panic!("no reply");
    };
    assert_eq!(
        reply,
        CallReply::Storage(StorageReply::Changed(Ok(Some(StorageChange {
            key: Some("k".into()),
            old: None,
            new: Some("v".into()),
        }))))
    );
    assert_eq!(storage.get(ORIGIN, "k").as_deref(), Some("v"));
    // Another origin's area is empty and not touched.
    storage.set("https://b.test", "secret", "s").unwrap();
    rig.say(&FromRenderer::Call {
        call: 2,
        op: CallOp::Storage {
            origin: "https://b.test".into(),
            op: StorageOp::Get("secret".into()),
        },
    });
    let ToRenderer::Reply { call: 2, reply } = rig.heard() else {
        panic!("no reply");
    };
    assert_eq!(reply, CallReply::Storage(StorageReply::Text(None)));
    rig.say(&FromRenderer::Call {
        call: 3,
        op: CallOp::Storage {
            origin: "https://b.test".into(),
            op: StorageOp::Set("x".into(), "y".into()),
        },
    });
    assert!(matches!(
        rig.heard(),
        ToRenderer::Reply {
            call: 3,
            reply: CallReply::Storage(StorageReply::Changed(Ok(None)))
        }
    ));
    assert_eq!(storage.get("https://b.test", "x"), None);
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_change_in_another_tab_reaches_the_renderer_as_a_notice() {
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 1 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.sync();
    // Another tab of the same origin changes `localStorage`.
    storage.register(TabId(9), Box::new(|_| true));
    storage.set_origin(TabId(9), Some(ORIGIN.into()));
    storage.broadcast(
        TabId(9),
        StorageNotice {
            origin: ORIGIN.into(),
            key: Some("k".into()),
            old_value: None,
            new_value: Some("v".into()),
            url: "https://a.test/other".into(),
        },
    );
    let ToRenderer::StorageNotice(notice) = rig.heard() else {
        panic!("no notice");
    };
    assert_eq!(notice.key.as_deref(), Some("k"));
    // And this tab's changes reach the others, with this document's URL.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    storage.register(
        TabId(9),
        Box::new(move |event| {
            if let NoticeEvent::Notice(d) = event {
                seen2.lock().unwrap().push(d.notice().clone());
            }
            true
        }),
    );
    storage.set_origin(TabId(9), Some(ORIGIN.into()));
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: ORIGIN.into(),
            op: StorageOp::Set("a".into(), "b".into()),
        },
    });
    assert!(matches!(rig.heard(), ToRenderer::Reply { call: 1, .. }));
    rig.sync();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    // The browser made the notice from the write it executed.
    assert_eq!(seen[0].url, SITE, "the browser says which document it was");
    assert_eq!(seen[0].origin, ORIGIN);
    assert_eq!(seen[0].key.as_deref(), Some("a"));
    assert_eq!(seen[0].old_value, None);
    assert_eq!(seen[0].new_value.as_deref(), Some("b"));
}

#[test]
fn the_compat_log_of_the_browser_is_merged_and_served_to_the_compat_page_only() {
    let mut rig = Rig::new();
    rig.config
        .compat
        .record(CompatArea::Css, "from-browser", "d", None);
    rig.open(SITE);
    rig.say(&FromRenderer::Compat(vec![
        ferrite_gfx::compat::CompatChange {
            area: CompatArea::Css,
            feature: "from-renderer".into(),
            detail: "d".into(),
            document: Some(SITE.into()),
            count: 3,
        },
    ]));
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::CompatSnapshot,
    });
    let ToRenderer::Reply {
        reply: CallReply::Compat { entries, .. },
        ..
    } = rig.heard()
    else {
        panic!("no reply")
    };
    assert!(entries.is_empty(), "an ordinary page gets nothing");
    // The page of the log.
    rig.open("ferrite://compat");
    rig.say(&FromRenderer::Call {
        call: 2,
        op: CallOp::CompatSnapshot,
    });
    let ToRenderer::Reply {
        reply: CallReply::Compat { entries, .. },
        ..
    } = rig.heard()
    else {
        panic!("no reply")
    };
    let names: Vec<&str> = entries.iter().map(|e| &*e.feature).collect();
    assert!(names.contains(&"from-browser") && names.contains(&"from-renderer"));
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn document_cookie_calls_reach_the_network_layer_for_web_pages_only() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::SetCookie {
            url: SITE.into(),
            cookie: "a=b".into(),
        },
    });
    rig.say(&FromRenderer::Call {
        call: 2,
        op: CallOp::Cookies { url: SITE.into() },
    });
    // The network service of this build answers an empty jar until the
    // cookie API is implemented there; what matters is that the calls are
    // answered, in order.
    assert!(matches!(
        rig.heard(),
        ToRenderer::Reply {
            call: 1,
            reply: CallReply::Done
        }
    ));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Reply {
            call: 2,
            reply: CallReply::Cookies(_)
        }
    ));
    // A `data:` document has no cookies.
    rig.open("data:text/html,x");
    rig.say(&FromRenderer::Call {
        call: 3,
        op: CallOp::Cookies { url: SITE.into() },
    });
    assert!(matches!(
        rig.heard(),
        ToRenderer::Reply { call: 3, reply: CallReply::Cookies(c) } if c.is_empty()
    ));
    assert!(rig.sink.crashes().is_empty());
}

// ---------------------------------------------------------------------------
// A hostile renderer
// ---------------------------------------------------------------------------

#[test]
fn committing_a_page_nobody_asked_for_ends_the_renderer() {
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Commit {
        url: "https://evil.test/".into(),
    });
    rig.assert_ended("must not do");
}

#[test]
fn commits_that_are_not_urls_or_not_allowed_end_the_renderer() {
    for url in [
        "not a url",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ferrite://compat",
    ] {
        let mut rig = Rig::new();
        rig.say(&FromRenderer::Commit { url: url.into() });
        rig.assert_ended("must not do");
    }
    // A URL of 3 MB.
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Commit {
        url: format!("https://a.test/{}", "x".repeat(3 << 20)),
    });
    rig.assert_ended("must not do");
}

#[test]
fn events_that_lie_about_the_documents_end_the_renderer() {
    let lies = [
        WireEvent::NavigationStarted {
            url: "https://evil.test/".into(),
            browser_initiated: true,
        },
        WireEvent::DocumentUrlChanged {
            url: "https://b.test/".into(),
            security: SecurityState::Insecure,
        },
        // A load that failed at a URL that is not the document's.
        WireEvent::LoadFailed {
            url: "https://bank.test/login".into(),
            error: "down".into(),
        },
        WireEvent::LoadFailed {
            url: "no url".into(),
            error: "down".into(),
        },
    ];
    for lie in lies {
        let mut rig = Rig::new();
        rig.open(SITE);
        rig.say(&FromRenderer::Event(lie));
        rig.assert_ended("must not do");
    }
    // The renderer's own `Committed` is not a lie but not heard either: the
    // browser tells the UI of the commits it accepted.
    let mut rig = Rig::new();
    rig.open(SITE);
    for url in ["https://evil.test/", "no url"] {
        rig.say(&FromRenderer::Event(WireEvent::Committed {
            url: url.into(),
            security: SecurityState::Secure {
                protocol: "TLSv1.3".into(),
                cipher: "x".into(),
                certificate_subject: None,
            },
        }));
    }
    rig.sync();
    assert!(rig.sink.crashes().is_empty());
    let committed: Vec<String> = rig
        .sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            EngineEvent::Committed { url, .. } => Some(url),
            _ => None,
        })
        .collect();
    assert_eq!(committed, [SITE.to_string()]);
}

/// A renderer cannot make the address bar show a lock for a page the
/// browser did not fetch: its claim is replaced by what the browser saw, and
/// without a response head that is the neutral `Internal` (the state of the
/// error pages the engine makes up for a failed load), never `Secure`.
#[test]
fn the_renderers_own_security_claim_is_overwritten() {
    let mut rig = Rig::new();
    assert!(
        rig.tab()
            .send(EngineCommand::Navigate { input: SITE.into() })
    );
    rig.heard();
    rig.say(&FromRenderer::Commit { url: SITE.into() });
    rig.say(&FromRenderer::Event(WireEvent::Committed {
        url: SITE.into(),
        security: SecurityState::Secure {
            protocol: "TLSv1.3".into(),
            cipher: "TLS_AES_256_GCM_SHA384".into(),
            certificate_subject: Some("a.test".into()),
        },
    }));
    let events = rig.sink.wait_for("the commit", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Committed { .. }))
    });
    let seen: Vec<&SecurityState> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Committed { security, .. } => Some(security),
            _ => None,
        })
        .collect();
    assert_eq!(seen, [&SecurityState::Internal]);
    // The same for a page that is not http(s) at all: what the browser
    // knows of its scheme, whatever is claimed.
    rig.say(&FromRenderer::Commit {
        url: "about:blank".into(),
    });
    rig.say(&FromRenderer::Event(WireEvent::Committed {
        url: "about:blank".into(),
        security: SecurityState::Local,
    }));
    let events = rig.sink.wait_for("the second commit", |e| {
        e.iter()
            .filter(|e| matches!(e, EngineEvent::Committed { .. }))
            .count()
            == 2
    });
    assert!(matches!(
        events.last(),
        Some(EngineEvent::Committed {
            security: SecurityState::Internal,
            ..
        })
    ));
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_reply_nobody_asked_for_ends_the_renderer() {
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Pong(1));
    rig.assert_ended("nobody sent");

    // A ping answered twice.
    drop(rig);
    let mut rig = Rig::with(
        ProcessLimits {
            ping_interval: Duration::from_millis(10),
            ..limits()
        },
        1 << 20,
    );
    let ToRenderer::Ping(n) = rig.heard() else {
        panic!("no ping");
    };
    rig.say(&FromRenderer::Pong(n));
    rig.say(&FromRenderer::Pong(n));
    rig.assert_ended("nobody sent");

    // An answer to a ping from the future.
    drop(rig);
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Pong(u64::MAX));
    rig.assert_ended("nobody sent");
}

#[test]
fn duplicate_and_unknown_ids_are_judged_by_who_could_have_made_them() {
    // The id of a fetch that is still out cannot be used again.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let held = accepted.clone();
    // Accepts and never answers.
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            held.lock().unwrap().push(stream);
        }
    });
    let mut rig = Rig::new();
    rig.open("http://127.0.0.1/");
    let slow = request(&format!("http://127.0.0.1:{port}/"), "http://127.0.0.1");
    rig.say(&fetch_message(7, slow.clone(), false));
    while accepted.lock().unwrap().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.say(&fetch_message(7, slow, false));
    rig.assert_ended("still out");

    // A cancel for an id that was never used, or is over, is harmless.
    drop(rig);
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::CancelFetch { id: 12345 });
    rig.say(&FromRenderer::CancelFetch { id: 0 });
    rig.sync();
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn calls_must_be_numbered_upwards() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::Call {
        call: 5,
        op: CallOp::Cookies { url: SITE.into() },
    });
    assert!(matches!(rig.heard(), ToRenderer::Reply { call: 5, .. }));
    rig.say(&FromRenderer::Call {
        call: 5,
        op: CallOp::Cookies { url: SITE.into() },
    });
    rig.assert_ended("number was used");
}

#[test]
fn storage_that_is_not_the_documents_ends_the_renderer() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some("https://b.test".into())));
    rig.assert_ended("not the document's");

    drop(rig);
    let mut rig = Rig::new();
    rig.open(SITE);
    // The notices for the other tabs are the browser's own: a renderer has
    // no message to send one with, and what it executes on another
    // origin's area finds it empty.
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: "https://b.test".into(),
            op: StorageOp::Set("k".into(), "v".into()),
        },
    });
    assert!(matches!(
        rig.heard(),
        ToRenderer::Reply {
            call: 1,
            reply: CallReply::Storage(StorageReply::Changed(Ok(None)))
        }
    ));
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn frames_that_break_the_rules_end_the_renderer() {
    // Pixels that are not as many as the size says.
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Frame(FrameMessage::Image {
        id: 1,
        width: 4,
        height: 4,
        rgba: Pixels::Owned(vec![0; 3]),
    }));
    rig.assert_ended("must not do");
    // An image released that was never sent.
    drop(rig);
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Frame(FrameMessage::ReleaseImage(77)));
    rig.assert_ended("must not do");
}

#[test]
fn bytes_that_are_not_messages_end_the_renderer() {
    // Garbage inside a frame of the right form.
    let mut rig = Rig::new();
    ferrite_ipc::write_message(&mut rig.output, &[0xff; 64]).unwrap();
    rig.assert_ended("could not understand");

    // A length that announces more than any message may be.
    drop(rig);
    let mut rig = Rig::new();
    rig.output.write_all(&u32::MAX.to_le_bytes()).unwrap();
    rig.assert_ended("could not understand");

    // No handshake.
    drop(rig);
    let serial = serial();
    let sink = Arc::new(Recorder::default());
    let config = config(limits(), WebStorage::in_memory());
    let host = Host::new(
        TabId(2),
        &config,
        Size::new(10.0, 10.0),
        1.0,
        None,
        sink.clone(),
        Watchdog::new(Arc::new(NoMemory)),
    );
    let mut ends = link(&host, 1 << 16).unwrap();
    ends.output.write_all(b"INFO: starting\n").unwrap();
    let reason = sink.wait_crash();
    assert!(reason.contains("did not start properly"), "{reason}");
    drop((host, serial));
}

#[test]
fn the_renderer_that_says_it_crashed_gives_the_only_crash() {
    let mut rig = Rig::new();
    rig.say(&FromRenderer::Event(WireEvent::Crashed {
        reason: "the engine panicked".into(),
    }));
    rig.say(&FromRenderer::Event(WireEvent::Crashed {
        reason: "again".into(),
    }));
    rig.sink.wait_for("it", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Crashed { .. }))
    });
    // And then the process goes away.
    rig.child.exited("exit status: 1");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.sink.crashes(), ["the engine panicked"]);
}

#[test]
fn a_renderer_that_dies_gives_one_crash_naming_how() {
    let mut rig = Rig::new();
    rig.child.exited("signal: 9 (SIGKILL)");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    let reason = rig.sink.wait_crash();
    assert!(reason.contains("signal: 9 (SIGKILL)"), "{reason}");
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.sink.crashes().len(), 1);
}

#[test]
fn events_are_throttled_not_dropped() {
    let mut rig = Rig::with(
        ProcessLimits {
            events_per_second: 1000,
            event_burst: 10,
            ..limits()
        },
        1 << 20,
    );
    let start = Instant::now();
    for i in 0..600 {
        rig.say(&FromRenderer::Event(WireEvent::TitleChanged(format!(
            "{i}"
        ))));
    }
    let events = rig.sink.wait_for("all of them", |e| {
        e.iter()
            .filter(|e| matches!(e, EngineEvent::TitleChanged(_)))
            .count()
            == 600
    });
    // At 1000 a second, 590 of them took more than half a second.
    assert!(
        start.elapsed() >= Duration::from_millis(300),
        "{:?}",
        start.elapsed()
    );
    let titles: Vec<String> = events
        .into_iter()
        .filter_map(|e| match e {
            EngineEvent::TitleChanged(t) => Some(t),
            _ => None,
        })
        .collect();
    assert!(titles.iter().enumerate().all(|(i, t)| *t == i.to_string()));
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_renderer_that_does_not_read_is_ended_and_the_ui_thread_never_waits() {
    // A pipe of 4 KiB that nobody empties, and 256 KiB allowed to wait.
    let mut rig = Rig::with(
        ProcessLimits {
            outbox_bytes: 256 << 10,
            ..limits()
        },
        4 << 10,
    );
    let text = "x".repeat(16 << 10);
    let mut slowest = Duration::ZERO;
    let mut refused = false;
    for _ in 0..200 {
        let start = Instant::now();
        let sent = rig.tab().send(EngineCommand::Input(InputEvent::TextInput {
            text: text.clone(),
        }));
        slowest = slowest.max(start.elapsed());
        if !sent {
            refused = true;
            break;
        }
    }
    assert!(slowest < Duration::from_secs(5), "{slowest:?}");
    rig.assert_ended("stopped reading");
    assert!(refused || !rig.tab().send(EngineCommand::Stop));
}

#[test]
fn input_to_a_tab_that_does_not_answer_is_replaced_not_piled_up() {
    let mut rig = Rig::with(
        ProcessLimits {
            outbox_bytes: 1 << 20,
            ..limits()
        },
        1024,
    );
    // The renderer reads nothing. A million mouse moves and resizes would be
    // hundreds of MB if they all waited.
    for i in 0..300_000 {
        let position = Point::new(i as f32, 1.0);
        assert!(rig.tab().send(EngineCommand::Input(InputEvent::MouseMove {
            position,
            modifiers: Modifiers::default(),
        })));
        assert!(rig.tab().send(EngineCommand::Resize {
            viewport: Size::new(100.0 + (i % 10) as f32, 100.0),
            device_pixel_ratio: 1.0,
        }));
    }
    assert!(
        rig.host.outbox.bytes() < 64 << 10,
        "{}",
        rig.host.outbox.bytes()
    );
    assert!(rig.sink.crashes().is_empty());
    // What waits is the newest.
    let mut last_move = None;
    let mut last_resize = None;
    // Read until the pipe is empty and the writer has nothing more.
    let mut input = std::mem::replace(&mut rig.input, crate::process::pipe::pipe(1).0);
    let mut buffer = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !ferrite_ipc::read_message(&mut input, &mut buffer).unwrap() {
            break;
        }
        match ferrite_ipc::from_bytes::<ToRenderer>(&buffer).unwrap() {
            ToRenderer::Command(EngineCommand::Input(InputEvent::MouseMove {
                position, ..
            })) => {
                last_move = Some(position.x);
            }
            ToRenderer::Command(EngineCommand::Resize { viewport, .. }) => {
                last_resize = Some(viewport.width);
            }
            _ => {}
        }
        if last_move == Some(299_999.0) && last_resize == Some(109.0) {
            break;
        }
    }
    assert_eq!(last_move, Some(299_999.0));
    assert_eq!(last_resize, Some(100.0 + 9.0));
}

#[test]
fn a_tab_that_does_not_answer_pings_is_unresponsive_until_it_does() {
    let mut rig = Rig::with(
        ProcessLimits {
            ping_interval: Duration::from_millis(20),
            unresponsive_after: Duration::from_millis(150),
            ..limits()
        },
        1 << 20,
    );
    // The watchdog of the rig starts when the process is attached; the
    // first ping is on its way.
    let ToRenderer::Ping(n) = rig.heard() else {
        panic!("no ping");
    };
    rig.sink.wait_for("unresponsive", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Unresponsive))
    });
    rig.say(&FromRenderer::Pong(n));
    rig.sink.wait_for("responsive", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Responsive))
    });
    // The pings go on.
    let ToRenderer::Ping(next) = rig.heard() else {
        panic!("no ping");
    };
    assert!(next > n);
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn a_hidden_tab_is_pinged_only_when_a_command_waits_for_it() {
    let mut rig = Rig::with(
        ProcessLimits {
            ping_interval: Duration::from_millis(20),
            unresponsive_after: Duration::from_secs(3600),
            ..limits()
        },
        1 << 20,
    );
    assert!(rig.tab().send(EngineCommand::SetVisible(false)));
    // Pings that were on their way are answered, until there is none out.
    let mut seen = false;
    let mut ponged = 0;
    loop {
        match rig.heard() {
            ToRenderer::Ping(n) => {
                rig.say(&FromRenderer::Pong(n));
                ponged = n;
            }
            ToRenderer::Command(EngineCommand::SetVisible(false)) => seen = true,
            _ => {}
        }
        if seen && rig.host.pinged.load(Ordering::SeqCst) == ponged {
            break;
        }
    }
    // Nothing waits for a hidden tab: no ping goes.
    std::thread::sleep(Duration::from_millis(300));
    let pinged = rig.host.pinged.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.host.pinged.load(Ordering::SeqCst), pinged);
    // A command does.
    assert!(rig.tab().send(EngineCommand::Reload {
        bypass_cache: false
    }));
    rig.heard_until(|m| matches!(m, ToRenderer::Ping(_)));
    assert!(rig.host.pinged.load(Ordering::SeqCst) > pinged);
}

// ---------------------------------------------------------------------------
// Ending
// ---------------------------------------------------------------------------

#[test]
fn killing_a_tab_ends_it_at_once_and_the_ui_hears_nothing_more() {
    let mut rig = Rig::new();
    rig.open(SITE);
    let start = Instant::now();
    rig.tab().kill();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!rig.tab().send(EngineCommand::Stop));
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    // What the renderer says after that goes nowhere.
    rig.say(&FromRenderer::Event(WireEvent::TitleChanged("late".into())));
    assert!(rig.child.was_killed());
    assert!(!rig.sink.events().iter().any(|e| matches!(
        e,
        EngineEvent::Crashed { .. } | EngineEvent::TitleChanged(_)
    )));
}

#[test]
fn dropping_a_tab_never_waits_and_sends_shutdown() {
    // A long grace period: if the drop waited for it, the test would not
    // end in seconds, however loaded the machine is.
    let mut rig = Rig::with(
        ProcessLimits {
            shutdown_grace: Duration::from_secs(60),
            ..limits()
        },
        1 << 20,
    );
    rig.open(SITE);
    let tab = rig.tab.take().unwrap();
    let start = Instant::now();
    drop(tab);
    assert!(start.elapsed() < Duration::from_secs(5), "drop waits");
    let heard = rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    assert!(!heard.is_empty());
    // The renderer does as it is told.
    rig.child.exited("exit status: 0");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    no_threads();
    assert!(rig.sink.crashes().is_empty(), "on purpose: no crash");
}

#[test]
fn a_renderer_that_ignores_shutdown_is_killed_when_the_grace_is_over() {
    let mut rig = Rig::new();
    rig.open(SITE);
    drop(rig.tab.take());
    // `Shutdown` is ignored (the page is hung); 200 ms later it is killed.
    let heard = rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    assert!(!heard.is_empty());
    let start = Instant::now();
    while !rig.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
    no_threads();
    assert!(rig.sink.crashes().is_empty(), "on purpose: no crash");
}

#[test]
fn a_shutdown_command_is_a_deliberate_end() {
    let mut rig = Rig::new();
    assert!(rig.tab().send(EngineCommand::Shutdown));
    let heard = rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    assert!(!heard.is_empty());
    // The renderer exits by itself.
    rig.child.exited("exit status: 0");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn fetches_are_cancelled_when_their_renderer_ends_but_a_few_keepalive_ones_go_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let held = accepted.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            held.lock().unwrap().push(stream);
        }
    });
    let mut rig = Rig::new();
    rig.open("http://127.0.0.1/");
    let slow = |n: u64| {
        let mut r = request(&format!("http://127.0.0.1:{port}/{n}"), "http://127.0.0.1");
        r.timeout = Some(Duration::from_secs(3600));
        r
    };
    // 40 keepalive fetches, 5 ordinary ones.
    for n in 0..45u64 {
        rig.say(&fetch_message(n + 1, slow(n), n < 40));
    }
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).map.len(), 45);
    // The renderer dies.
    rig.child.exited("exit status: 1");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    rig.sink.wait_crash();
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    {
        let fetches = lock(&rig.host.fetches);
        assert_eq!(fetches.outliving, 32, "bounded in number");
        assert_eq!(fetches.map.len(), 32);
        assert!(fetches.map.values().all(|f| f.keepalive && f.orphan));
    }
    // And bounded in time (300 ms here): they are cancelled, and forgotten
    // as their fetches end.
    let start = Instant::now();
    while !lock(&rig.host.fetches).map.is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "keepalive fetches stay"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(lock(&rig.host.fetches).outliving, 0);
}

#[test]
fn a_renderer_that_cannot_be_started_is_a_crash_and_leaves_no_thread() {
    let _serial = serial();
    no_threads();
    let sink = Arc::new(Recorder::default());
    let mut config = config(limits(), WebStorage::in_memory());
    config.command = RendererCommand::new("/nonexistent/ferrite-renderer");
    let tab = spawn_tab_process(
        TabId(3),
        &config,
        Size::new(100.0, 100.0),
        1.0,
        None,
        sink.clone(),
    )
    .unwrap();
    // Commands before it runs are queued, never lost to a panic.
    assert!(tab.send(EngineCommand::Stop) || sink.events().iter().any(|_| true));
    let reason = sink.wait_crash();
    assert!(reason.contains("could not be started"), "{reason}");
    assert_eq!(sink.crashes().len(), 1);
    drop(tab);
    no_threads();
}

#[test]
fn connections_leave_no_thread_behind_however_they_end() {
    let _serial = serial();
    no_threads();
    for how in 0..4 {
        let sink = Arc::new(Recorder::default());
        let config = config(limits(), WebStorage::in_memory());
        let host = Host::new(
            TabId(4),
            &config,
            Size::new(10.0, 10.0),
            1.0,
            None,
            sink.clone(),
            Watchdog::new(Arc::new(NoMemory)),
        );
        let mut ends = link(&host, 1 << 16).unwrap();
        ferrite_ipc::write_handshake(&mut ends.output).unwrap();
        let tab = ProcessTab::from_host(host);
        match how {
            0 => tab.kill(),
            1 => drop(tab),
            2 => {
                // The renderer closes its pipe.
                ends.child.exited("exit status: 3");
                drop(ends.output);
                sink.wait_crash();
                drop(tab);
            }
            _ => {
                // Garbage.
                ends.output.write_all(&[0xff; 100]).unwrap();
                sink.wait_crash();
                drop(tab);
            }
        }
        drop(ends.input);
    }
    no_threads();
}

#[test]
fn clicks_and_other_commands_are_sent_in_order_and_reach_the_policy() {
    let mut rig = Rig::new();
    let click = |x: f32| {
        EngineCommand::Input(InputEvent::MouseDown {
            position: Point::new(x, 1.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        })
    };
    assert!(rig.tab().send(EngineCommand::Navigate {
        input: "example.com".into()
    }));
    assert!(rig.tab().send(click(1.0)));
    assert!(rig.tab().send(click(2.0)));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Command(EngineCommand::Navigate { .. })
    ));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Command(EngineCommand::Input(InputEvent::MouseDown { position, .. })) if position.x == 1.0
    ));
    assert!(matches!(
        rig.heard(),
        ToRenderer::Command(EngineCommand::Input(InputEvent::MouseDown { position, .. })) if position.x == 2.0
    ));
    // What the user typed may be committed.
    rig.say(&FromRenderer::Commit {
        url: "https://example.com/".into(),
    });
    rig.sync();
    assert!(rig.sink.crashes().is_empty());
}

// ---------------------------------------------------------------------------
// Downloads, and a renderer that stops listening
// ---------------------------------------------------------------------------

/// A server on a thread: `/big` is `BIG` bytes long, anything else is "ok".
/// Connections are served on threads of their own.
const BIG: usize = 6 << 20;

fn serve_big() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let big = head.starts_with(b"GET /big");
                let length = if big { BIG } else { 2 };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                if big {
                    let chunk = vec![b'x'; 64 << 10];
                    for _ in 0..BIG / chunk.len() {
                        if stream.write_all(&chunk).is_err() {
                            return;
                        }
                    }
                } else {
                    let _ = stream.write_all(b"ok");
                }
            });
        }
    });
    port
}

fn big_fetch(id: u64, port: u16, path: &str) -> FromRenderer {
    FromRenderer::Fetch(Box::new(FetchRequest {
        id,
        request: request(
            &format!("http://127.0.0.1:{port}{path}"),
            &format!("http://127.0.0.1:{port}"),
        ),
        max_bytes: 64 << 20,
        keepalive: false,
    }))
}

/// A body 24 times what the outbox may hold arrives whole, read slowly, and
/// does not end the renderer: the download waits for the pipe instead. While
/// it waits, another renderer on the same one-worker network service gets
/// its answer.
#[test]
fn an_honest_download_over_the_outbox_limit_arrives_whole_and_blocks_no_one_else() {
    let port = serve_big();
    let limits = ProcessLimits {
        outbox_bytes: 256 << 10,
        ..limits()
    };
    let mut slow = Rig::with(limits.clone(), 4 << 10);
    let mut other = Rig::sharing(&slow, limits, 1 << 20);
    slow.open(&format!("http://127.0.0.1:{port}/"));
    other.open(&format!("http://127.0.0.1:{port}/"));
    slow.say(&big_fetch(1, port, "/big"));
    // The renderer does not read: the download waits for room.
    let start = Instant::now();
    while !slow.host.outbox.body_congested() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no congestion: {} in flight, {} bytes waiting, {:?}",
            lock(&slow.host.fetches).map.len(),
            slow.host.outbox.bytes(),
            slow.sink.events()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // The network service has one worker and it is not held by the wait.
    other.say(&big_fetch(1, port, "/small"));
    let start = Instant::now();
    while lock(&other.host.fetches).map.contains_key(&1) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "another tab's fetch is held up by a download that waits"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(slow.host.outbox.body_congested(), "still waiting");
    // Now the slow renderer reads, a little at a time.
    let mut total = 0usize;
    let mut finished = false;
    let mut messages = 0usize;
    while !finished {
        match slow.heard() {
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Data(bytes),
            } => total += bytes.len(),
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Done(result),
            } => {
                result.unwrap();
                finished = true;
            }
            _ => {}
        }
        messages += 1;
        if messages.is_multiple_of(8) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(total, BIG);
    assert!(slow.sink.crashes().is_empty(), "{:?}", slow.sink.crashes());
    assert!(other.sink.crashes().is_empty());
}

/// A renderer that closes its output and stays alive is not waited for.
#[test]
fn a_renderer_that_closes_its_output_but_does_not_exit_is_ended_and_killed() {
    // After a message.
    let mut rig = Rig::new();
    rig.open(SITE);
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    let reason = rig.sink.wait_crash();
    assert!(reason.contains("process"), "{reason}");
    let start = Instant::now();
    while !rig.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
    no_threads();
    assert_eq!(rig.sink.crashes().len(), 1);

    // In the middle of a message.
    drop(rig);
    let mut rig = Rig::new();
    rig.output.write_all(&100u32.to_le_bytes()).unwrap();
    rig.output.write_all(&[1, 2, 3]).unwrap();
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    rig.sink.wait_crash();
    let start = Instant::now();
    while !rig.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
    no_threads();
    assert_eq!(rig.sink.crashes().len(), 1);

    // Before the handshake.
    drop(rig);
    let _serial = serial();
    let sink = Arc::new(Recorder::default());
    let config = config(limits(), WebStorage::in_memory());
    let host = Host::new(
        TabId(5),
        &config,
        Size::new(10.0, 10.0),
        1.0,
        None,
        sink.clone(),
        Watchdog::new(Arc::new(NoMemory)),
    );
    let ends = link(&host, 1 << 16).unwrap();
    drop(ends.output);
    sink.wait_crash();
    let start = Instant::now();
    while !ends.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop((host, ends.input));
    no_threads();
    assert_eq!(sink.crashes().len(), 1);
}

#[test]
fn what_a_renderer_registered_with_the_storage_goes_with_it() {
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 1 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    // A probe takes the tab's place in the registry, as the host's own
    // registration would be.
    let hits = Arc::new(Mutex::new(0usize));
    let seen = hits.clone();
    storage.register(
        TabId(1),
        Box::new(move |_| {
            *seen.lock().unwrap() += 1;
            true
        }),
    );
    storage.set_origin(TabId(1), Some(ORIGIN.into()));
    let notice = || StorageNotice {
        origin: ORIGIN.into(),
        key: Some("k".into()),
        old_value: None,
        new_value: Some("v".into()),
        url: SITE.into(),
    };
    storage.broadcast(TabId(9), notice());
    assert_eq!(*hits.lock().unwrap(), 1, "the registry works");
    // The renderer ends: the tab is taken out of the registry.
    rig.tab().kill();
    no_threads();
    storage.broadcast(TabId(9), notice());
    assert_eq!(*hits.lock().unwrap(), 1, "nothing is sent to an ended tab");
}

// ---------------------------------------------------------------------------
// Closing a tab is a grace period (P3)
// ---------------------------------------------------------------------------

/// A server that records the first line of every request it gets and
/// answers "ok" after `delay`.
fn serve_recording(delay: Duration) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let record = record.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let line = String::from_utf8_lossy(&head);
                record
                    .lock()
                    .unwrap()
                    .push(line.lines().next().unwrap_or("").to_string());
                std::thread::sleep(delay);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    (port, seen)
}

fn wait_requests(seen: &Mutex<Vec<String>>, n: usize) -> Vec<String> {
    let start = Instant::now();
    loop {
        let now = seen.lock().unwrap().clone();
        if now.len() >= n {
            return now;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the server saw only {now:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The renderer of a tab that was closed is not cut off: its pipes stay
/// open for the grace period, its storage calls are served and written, its
/// keepalive fetch is made, and what it must not do while closing (an
/// ordinary fetch, a frame) is dropped. Until the grace is over, nothing
/// kills it.
#[test]
fn a_closing_tab_is_served_storage_and_keepalive_fetches_for_the_grace_period() {
    let (port, seen) = serve_recording(Duration::ZERO);
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(
        ProcessLimits {
            shutdown_grace: Duration::from_secs(60),
            ..limits()
        },
        1 << 20,
        storage.clone(),
        TabId(1),
    );
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    drop(rig.tab.take());
    let heard = rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    assert!(!heard.is_empty());

    // The page's handler goes on after the tab was closed.
    let url = format!("http://127.0.0.1:{port}");
    let mut ordinary = request(&format!("{url}/ordinary"), ORIGIN);
    ordinary.timeout = Some(Duration::from_secs(5));
    rig.say(&fetch_message(1, ordinary, false));
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: ORIGIN.into(),
            op: StorageOp::Set("draft".into(), "saved".into()),
        },
    });
    let mut beacon = request(&format!("{url}/beacon"), ORIGIN);
    beacon.method = ferrite_net::Method::POST;
    beacon.body = Some(ferrite_net::Bytes::from_static(b"bye"));
    rig.say(&fetch_message(2, beacon, true));

    // The reply to the call comes: the page is not left waiting for it.
    let ToRenderer::Reply { call: 1, .. } = rig.heard() else {
        panic!("no reply to the storage call of a closing tab");
    };
    assert_eq!(storage.get(ORIGIN, "draft").as_deref(), Some("saved"));
    let requests = wait_requests(&seen, 1);
    assert!(requests[0].starts_with("POST /beacon"), "{requests:?}");
    // The ordinary fetch was dropped, not made.
    rig.sync_closing();
    assert_eq!(seen.lock().unwrap().len(), 1, "{:?}", seen.lock().unwrap());
    assert!(!rig.child.was_killed(), "nothing ended it within the grace");

    // The renderer says goodbye by itself.
    rig.child.exited("exit status: 0");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    no_threads();
    assert!(rig.sink.crashes().is_empty(), "on purpose: no crash");
}

impl Rig {
    /// `sync` for a tab that is closing (its handle is gone): the browser
    /// has dealt with everything said so far when this returns, as the
    /// reply of a storage call that follows shows.
    fn sync_closing(&mut self) {
        let call = 1_000_000;
        self.say(&FromRenderer::Call {
            call,
            op: CallOp::Storage {
                origin: ORIGIN.into(),
                op: StorageOp::Len,
            },
        });
        loop {
            if let ToRenderer::Reply { call: c, .. } = self.heard()
                && c == call
            {
                return;
            }
        }
    }
}

/// A renderer that is closing is held to the same rules as one that is not,
/// and one that breaks them is killed (it has used up its grace).
#[test]
fn a_closing_renderer_that_breaks_the_rules_is_killed_without_a_crash() {
    let mut rig = Rig::with(
        ProcessLimits {
            shutdown_grace: Duration::from_secs(60),
            ..limits()
        },
        1 << 20,
    );
    rig.open(SITE);
    drop(rig.tab.take());
    rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    rig.say(&FromRenderer::Pong(77));
    let start = Instant::now();
    while !rig.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
    no_threads();
    assert!(rig.sink.crashes().is_empty(), "on purpose: no crash");
}

/// A kill is not a grace period: the pipes close at once and what the
/// renderer says after it is discarded (storage included).
#[test]
fn a_kill_discards_what_the_renderer_still_says() {
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 1 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.sync();
    rig.tab().kill();
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: ORIGIN.into(),
            op: StorageOp::Set("late".into(), "x".into()),
        },
    });
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(storage.get(ORIGIN, "late"), None);
}

// ---------------------------------------------------------------------------
// The reason shown is the real one (P5)
// ---------------------------------------------------------------------------

/// Between the moment the browser ends a renderer for a cause and the moment
/// the UI is told, a command is not refused: the UI would show a text of its
/// own and drop the tab, and the real reason would never arrive.
#[test]
fn a_command_while_the_renderer_is_being_ended_is_not_refused_before_its_crash() {
    let mut rig = Rig::new();
    rig.open(SITE);
    // `finish` waits here, after the end was decided and before `Crashed`.
    let held = lock(&rig.host.fetches);
    rig.host.fail("This page used too much memory.");
    // The reader sees the closed pipe and goes into `finish`; give it time
    // to be stuck on the lock (the answer must not depend on that).
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        rig.tab().send(EngineCommand::Stop),
        "refused while the reason is on its way"
    );
    drop(held);
    assert_eq!(rig.sink.wait_crash(), "This page used too much memory.");
    // Once the UI has been told, the tab is gone.
    assert!(!rig.tab().send(EngineCommand::Stop));
}

/// The same when it is the writer that found the pipe closed first.
#[test]
fn a_command_that_finds_the_outbox_closed_is_not_refused_before_the_crash() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.host.outbox.close();
    assert!(rig.tab().send(EngineCommand::Stop));
    // The renderer is really gone: its crash arrives and then it is refused.
    rig.child.exited("exit status: 1");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    rig.sink.wait_crash();
    assert!(!rig.tab().send(EngineCommand::Stop));
}

/// A tab ended on purpose is refused at once: the UI knows.
#[test]
fn a_command_to_a_tab_that_was_closed_on_purpose_is_refused() {
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.tab().kill();
    assert!(!rig.tab().send(EngineCommand::Stop));
}

// ---------------------------------------------------------------------------
// keepalive (P6)
// ---------------------------------------------------------------------------

/// A keepalive fetch of a page that stays open is not cut short at the grace
/// period (30 s by default, 300 ms here): only an orphan is.
#[test]
fn a_keepalive_fetch_of_an_open_page_is_not_cut_short() {
    let (port, _) = serve_recording(Duration::from_millis(900));
    let mut rig = Rig::new();
    rig.open("http://127.0.0.1/");
    let mut slow = request(&format!("http://127.0.0.1:{port}/slow"), "http://127.0.0.1");
    slow.timeout = None;
    slow.mode = Some(ferrite_net::RequestMode::NoCors);
    rig.say(&fetch_message(1, slow, true));
    let heard = rig.heard_until(|m| {
        matches!(
            m,
            ToRenderer::Fetch {
                id: 1,
                event: FetchEvent::Done(_)
            }
        )
    });
    let Some(ToRenderer::Fetch {
        event: FetchEvent::Done(result),
        ..
    }) = heard.last()
    else {
        panic!("no end");
    };
    assert!(result.is_ok(), "{result:?}");
}

// ---------------------------------------------------------------------------
// Request bodies in flight (SEC-1)
// ---------------------------------------------------------------------------

fn post_with_body(port: u16, path: &str, bytes: usize) -> Request {
    let mut post = request(
        &format!("http://127.0.0.1:{port}{path}"),
        "http://127.0.0.1",
    );
    post.method = ferrite_net::Method::POST;
    post.mode = Some(ferrite_net::RequestMode::NoCors);
    post.body = Some(ferrite_net::Bytes::from(vec![b'x'; bytes]));
    post.timeout = Some(Duration::from_secs(3600));
    post
}

/// Request bodies wait in the browser's memory while a server does not read:
/// what one renderer has in flight is bounded, the fetch over the budget
/// fails, and the budget comes back as fetches end.
#[test]
fn request_bodies_in_flight_are_bounded_per_renderer_and_come_back() {
    // A server that accepts and never reads.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let held = accepted.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            held.lock().unwrap().push(stream);
        }
    });
    let budget = 1 << 20;
    let mut rig = Rig::with(
        ProcessLimits {
            request_body_bytes: budget,
            ..limits()
        },
        1 << 20,
    );
    rig.open("http://127.0.0.1/");
    let piece = 400 << 10;
    for id in 1..=2 {
        rig.say(&fetch_message(id, post_with_body(port, "/a", piece), false));
    }
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).body_bytes, 2 * piece);
    // The third would take it over the budget.
    rig.say(&fetch_message(3, post_with_body(port, "/a", piece), false));
    let heard = rig.heard_until(|m| {
        matches!(
            m,
            ToRenderer::Fetch {
                id: 3,
                event: FetchEvent::Done(_)
            }
        )
    });
    assert!(matches!(
        heard.last(),
        Some(ToRenderer::Fetch {
            event: FetchEvent::Done(Err(NetError::Blocked { .. })),
            ..
        })
    ));
    assert_eq!(lock(&rig.host.fetches).body_bytes, 2 * piece, "not counted");
    assert!(
        rig.sink.crashes().is_empty(),
        "an honest limit, not a crash"
    );
    // Cancelling one gives its bytes back, and then it fits.
    rig.say(&FromRenderer::CancelFetch { id: 1 });
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).body_bytes, piece);
    rig.say(&fetch_message(4, post_with_body(port, "/a", piece), false));
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).body_bytes, 2 * piece);
    // One request is always admitted, however large (the policy's own limit
    // is what bounds it), when nothing else is out.
    rig.say(&FromRenderer::CancelFetch { id: 2 });
    rig.say(&FromRenderer::CancelFetch { id: 4 });
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).body_bytes, 0);
    rig.say(&fetch_message(
        5,
        post_with_body(port, "/a", 2 * budget),
        false,
    ));
    rig.sync();
    assert_eq!(lock(&rig.host.fetches).body_bytes, 2 * budget);
    // A renderer that ends gives all of it back.
    rig.child.exited("exit status: 1");
    drop(std::mem::replace(
        &mut rig.output,
        crate::process::pipe::pipe(1).1,
    ));
    rig.sink.wait_crash();
    let start = Instant::now();
    while !rig.tab().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(lock(&rig.host.fetches).body_bytes, 0);
}

// ---------------------------------------------------------------------------
// Back pressure holds no thread (SEC-7)
// ---------------------------------------------------------------------------

/// A renderer that does not read, with big responses waiting for it: the
/// network service's single worker is not held, however a chunk falls on
/// the high-water mark (a `data:` body is one chunk of many pieces), and
/// another renderer's fetch is answered at once.
#[test]
fn downloads_waiting_for_a_renderer_that_does_not_read_hold_no_worker() {
    let limits = ProcessLimits {
        outbox_bytes: 256 << 10,
        write_stall: Duration::from_secs(3600),
        ..limits()
    };
    let mut slow = Rig::with(limits.clone(), 4 << 10);
    let mut other = Rig::sharing(&slow, limits, 1 << 20);
    slow.open("http://127.0.0.1/");
    other.open("http://127.0.0.1/");
    let mut big = String::from("data:application/octet-stream;base64,");
    big.push_str(&"QUFB".repeat(500_000));
    let data = |id: u64, url: &str| {
        let mut r = request(url, "http://127.0.0.1");
        r.timeout = Some(Duration::from_secs(3600));
        FromRenderer::Fetch(Box::new(FetchRequest {
            id,
            request: r,
            max_bytes: 64 << 20,
            keepalive: false,
        }))
    };
    for id in 1..=6 {
        slow.say(&data(id, &big));
    }
    // The renderer reads nothing. They wait without a thread.
    let start = Instant::now();
    while !slow.host.outbox.body_congested() {
        assert!(start.elapsed() < Duration::from_secs(30), "no congestion");
        std::thread::sleep(Duration::from_millis(5));
    }
    other.say(&data(1, "data:text/plain,small"));
    let start = Instant::now();
    while lock(&other.host.fetches).contains(1) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "another tab's fetch is held up by downloads that wait"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // What waits is bounded by the high-water mark and a piece or two, not
    // by what the renderer asked for (6 x 1.5 MB).
    assert!(
        slow.host.outbox.bytes() < 2 * (256 << 10),
        "{} bytes waiting",
        slow.host.outbox.bytes()
    );
    assert!(slow.sink.crashes().is_empty());
    // Reading lets all of it through.
    let mut done = 0;
    while done < 6 {
        if let ToRenderer::Fetch {
            event: FetchEvent::Done(result),
            ..
        } = slow.heard()
        {
            result.unwrap();
            done += 1;
        }
    }
}

/// Hundreds of downloads wait for a renderer that reads nothing, on a network
/// service with one worker and with two: nobody blocks a thread for them,
/// another renderer's fetch is answered at once, the UI's input to the tab
/// that does not read goes on being queued without waiting, and everything
/// arrives when the renderer reads.
#[test]
fn hundreds_of_congested_downloads_hold_no_thread_and_block_nobody() {
    for workers in [1, 2] {
        let limits = ProcessLimits {
            // Room for the heads of all the fetches (2 KiB each) and for a
            // few pieces of body; the bodies are 36 MB.
            outbox_bytes: 8 << 20,
            write_stall: Duration::from_secs(3600),
            ..limits()
        };
        let mut slow_config = config(limits.clone(), WebStorage::in_memory());
        slow_config.net = NetService::new(NetConfig {
            worker_threads: workers,
            ..NetConfig::default()
        })
        .unwrap();
        let mut slow = Rig::build(Some(serial()), slow_config, 4 << 10, TabId(1));
        let mut other = Rig::sharing(&slow, limits, 1 << 20);
        slow.open("http://127.0.0.1/");
        other.open("http://127.0.0.1/");
        let mut body = String::from("data:application/octet-stream;base64,");
        body.push_str(&"QUFB".repeat(20_000));
        let count = 600u64;
        let data = |id: u64, url: &str| {
            let mut r = request(url, "http://127.0.0.1");
            r.timeout = Some(Duration::from_secs(3600));
            FromRenderer::Fetch(Box::new(FetchRequest {
                id,
                request: r,
                max_bytes: 64 << 20,
                keepalive: false,
            }))
        };
        for id in 1..=count {
            slow.say(&data(id, &body));
        }
        // The first few (the room is 4 MiB) are delivered whole; the rest
        // wait. When the reader has dealt with all that was said, the number
        // that wait stops changing.
        let start = Instant::now();
        let mut waiting = 0;
        let mut since = Instant::now();
        loop {
            let now = lock(&slow.host.fetches).map.len();
            if now != waiting {
                waiting = now;
                since = Instant::now();
            }
            if slow.host.outbox.body_congested() && since.elapsed() > Duration::from_millis(500) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{workers} workers: {waiting} wait, {} bytes queued, {:?}",
                slow.host.outbox.bytes(),
                slow.sink.crashes()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(waiting > 400, "{waiting} of {count} wait");
        // Another tab is served at once.
        other.say(&data(1, "data:text/plain,small"));
        let begun = Instant::now();
        while lock(&other.host.fetches).contains(1) {
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "{workers} workers: another tab's fetch is held up"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // The UI's input to the tab that does not read never waits.
        let begun = Instant::now();
        for i in 0..2000 {
            slow.tab().send(EngineCommand::Input(InputEvent::MouseMove {
                position: Point::new(i as f32 % 100.0, 5.0),
                modifiers: Modifiers::default(),
            }));
        }
        assert!(
            begun.elapsed() < Duration::from_secs(5),
            "{:?}",
            begun.elapsed()
        );
        assert!(slow.sink.crashes().is_empty());
        // Reading lets all of it through.
        let mut done = 0;
        let mut total = 0usize;
        while done < count {
            match slow.heard() {
                ToRenderer::Fetch {
                    event: FetchEvent::Done(result),
                    ..
                } => {
                    result.unwrap();
                    done += 1;
                }
                ToRenderer::Fetch {
                    event: FetchEvent::Data(bytes),
                    ..
                } => total += bytes.len(),
                _ => {}
            }
        }
        assert_eq!(total, count as usize * 60_000);
    }
}
