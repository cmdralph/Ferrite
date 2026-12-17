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
    _serial: MutexGuard<'static, ()>,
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
        assert!(
            ferrite_ipc::read_message(&mut self.input, &mut self.buffer).unwrap(),
            "the browser closed the pipe"
        );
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

    /// The user asks for `url`, and the renderer commits it.
    fn open(&mut self, url: &str) {
        assert!(
            self.tab()
                .send(EngineCommand::Navigate { input: url.into() })
        );
        assert!(matches!(
            self.heard(),
            ToRenderer::Command(EngineCommand::Navigate { .. })
        ));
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
            EngineEvent::Committed { url, security: SecurityState::Internal } if url == SITE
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
    rig.say(&FromRenderer::StorageBroadcast(StorageNotice {
        origin: ORIGIN.into(),
        key: Some("a".into()),
        old_value: None,
        new_value: Some("b".into()),
        url: "https://evil.test/claimed".into(),
    }));
    rig.sync();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].url, SITE, "the browser says which document it was");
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
        op: CallOp::SetCookie("a=b".into()),
    });
    rig.say(&FromRenderer::Call {
        call: 2,
        op: CallOp::Cookies,
    });
    // The network service of this build answers an empty jar until the
    // cookie API is implemented there; what matters is that the calls are
    // answered, in order, without a URL on the wire.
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
        op: CallOp::Cookies,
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
        WireEvent::Committed {
            url: "https://evil.test/".into(),
            security: SecurityState::Insecure,
        },
        WireEvent::NavigationStarted {
            url: "https://evil.test/".into(),
            browser_initiated: true,
        },
        WireEvent::DocumentUrlChanged {
            url: "https://b.test/".into(),
            security: SecurityState::Insecure,
        },
        WireEvent::Committed {
            url: "no url".into(),
            security: SecurityState::Insecure,
        },
    ];
    for lie in lies {
        let mut rig = Rig::new();
        rig.open(SITE);
        rig.say(&FromRenderer::Event(lie));
        rig.assert_ended("must not do");
    }
}

#[test]
fn the_renderers_own_security_claim_is_overwritten() {
    let mut rig = Rig::new();
    rig.say_serialized(&FromRenderer::Event(WireEvent::TitleChanged("x".into())));
    rig.open(SITE);
    // `open` claimed `Insecure` for a page the browser never fetched.
    let events = rig.sink.wait_for("the commit", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Committed { .. }))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::Committed {
            security: SecurityState::Internal,
            ..
        }
    )));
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
        op: CallOp::Cookies,
    });
    assert!(matches!(rig.heard(), ToRenderer::Reply { call: 5, .. }));
    rig.say(&FromRenderer::Call {
        call: 5,
        op: CallOp::Cookies,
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
    rig.say(&FromRenderer::StorageBroadcast(StorageNotice {
        origin: "https://b.test".into(),
        key: None,
        old_value: None,
        new_value: None,
        url: SITE.into(),
    }));
    rig.assert_ended("another origin");

    // A change that is far too large.
    drop(rig);
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::StorageBroadcast(StorageNotice {
        origin: ORIGIN.into(),
        key: None,
        old_value: None,
        new_value: Some("x".repeat(20 << 20)),
        url: SITE.into(),
    }));
    rig.assert_ended("too large");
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
fn dropping_a_tab_sends_shutdown_and_kills_after_the_grace_period() {
    let mut rig = Rig::new();
    rig.open(SITE);
    let tab = rig.tab.take().unwrap();
    let start = Instant::now();
    drop(tab);
    assert!(start.elapsed() < Duration::from_millis(100), "drop waits");
    // The renderer gets `Shutdown`, ignores it (it is hung) and is killed
    // when the grace period (200 ms here) is over.
    let heard = rig.heard_until(|m| matches!(m, ToRenderer::Command(EngineCommand::Shutdown)));
    assert!(!heard.is_empty());
    let start = Instant::now();
    while !rig.child.was_killed() {
        assert!(start.elapsed() < Duration::from_secs(30), "never killed");
        std::thread::sleep(Duration::from_millis(5));
    }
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
