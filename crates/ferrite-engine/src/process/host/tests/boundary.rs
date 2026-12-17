//! The browser's side of what only the browser can know: the commits it
//! tells the UI of, the notices it makes of what it executed, the address
//! its cookie calls are for, and how much a renderer may say.

use super::*;

/// A page of this site was fetched by the browser, had no response head
/// (a site that is down) and the renderer commits its error page.
fn open_error_page(rig: &mut Rig, url: &str) {
    {
        let mut policy = lock(&rig.host.policy);
        let mut request = Request::get(ferrite_net::Url::parse(url).unwrap())
            .with_destination(ferrite_net::Destination::Document);
        request.origin = Some(ferrite_net::Url::parse(SITE).unwrap().origin());
        policy.authorize(7_000_000, &mut request).unwrap();
        policy.finished(7_000_000);
    }
    rig.say(&FromRenderer::Commit { url: url.into() });
}

#[test]
fn an_error_page_has_no_storage_and_the_old_registration_is_gone() {
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 1 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.sync();
    // The page of the origin has an area, and a notice reaches the tab.
    storage.register(TabId(9), Box::new(|_| true));
    storage.set_origin(TabId(9), Some(ORIGIN.into()));
    storage.set(ORIGIN, "k", "v").unwrap();
    storage.broadcast(
        TabId(9),
        StorageNotice {
            origin: ORIGIN.into(),
            key: Some("k".into()),
            old_value: None,
            new_value: Some("v".into()),
            url: SITE.into(),
        },
    );
    assert!(matches!(rig.heard(), ToRenderer::StorageNotice(_)));
    // The renderer commits an error page for a link of the page.
    open_error_page(&mut rig, "https://a.test/down");
    rig.sync();
    // It is not at the origin's area any more: no notices reach it, and its
    // calls for the origin are not the document's.
    storage.broadcast(
        TabId(9),
        StorageNotice {
            origin: ORIGIN.into(),
            key: Some("k2".into()),
            old_value: None,
            new_value: Some("v2".into()),
            url: SITE.into(),
        },
    );
    rig.say(&FromRenderer::Call {
        call: 1,
        op: CallOp::Storage {
            origin: ORIGIN.into(),
            op: StorageOp::Get("k".into()),
        },
    });
    // The first thing heard is the answer to the call (no notice came
    // before it), and it is empty: the area is not this document's.
    let ToRenderer::Reply { call: 1, reply } = rig.heard() else {
        panic!("a notice reached a page that has no area");
    };
    assert!(
        matches!(reply, CallReply::Storage(StorageReply::Text(None))),
        "{reply:?}"
    );
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn the_ui_is_told_of_the_commits_the_browser_accepted_and_only_those() {
    let mut rig = Rig::new();
    rig.open(SITE);
    // A renderer that says it is at a bank: not a commit, not forwarded.
    rig.say(&FromRenderer::Event(WireEvent::Committed {
        url: "https://bank.test/".into(),
        security: SecurityState::Secure {
            protocol: "TLSv1.3".into(),
            cipher: "x".into(),
            certificate_subject: Some("bank.test".into()),
        },
    }));
    rig.sync();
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
    // The one it asks for, which the browser did not fetch, is shown without
    // a lock, and has nothing of the site: no storage, and no origin.
    rig.say(&FromRenderer::Commit {
        url: "https://bank.test/".into(),
    });
    rig.sync();
    assert!(matches!(
        rig.sink.events().last(),
        Some(EngineEvent::Committed { url, security: SecurityState::Internal })
            if url == "https://bank.test/"
    ));
    let policy = crate::process::host::lock(&rig.host.policy);
    assert!(!policy.storage("https://bank.test"));
}

#[test]
fn a_write_makes_the_notice_the_browser_sends_whatever_the_value_weighs() {
    // P2/P4: the notice is made from the write that was executed: a nearly
    // full area of three-byte characters is overwritten (the old value and
    // the new are in the notice), and the other tab hears of it with this
    // document's URL.
    let storage = WebStorage::in_memory();
    let mut rig = Rig::with_storage(limits(), 32 << 20, storage.clone(), TabId(1));
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.sync();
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
    let big = "\u{6f22}".repeat(3_000_000);
    let bigger = format!("{big}x");
    for (call, value) in [(1, &big), (2, &bigger)] {
        rig.say(&FromRenderer::Call {
            call,
            op: CallOp::Storage {
                origin: ORIGIN.into(),
                op: StorageOp::Set("k".into(), value.clone()),
            },
        });
        let ToRenderer::Reply {
            call: answered,
            reply,
        } = rig.heard()
        else {
            panic!("no reply");
        };
        assert_eq!(answered, call);
        assert!(
            matches!(
                reply,
                CallReply::Storage(StorageReply::Changed(Ok(Some(_))))
            ),
            "{call}: {reply:?}"
        );
    }
    rig.sync();
    assert!(rig.sink.crashes().is_empty(), "{:?}", rig.sink.crashes());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].old_value.as_deref(), Some(big.as_str()));
    assert_eq!(seen[1].new_value.as_deref(), Some(bigger.as_str()));
    assert_eq!(seen[1].url, SITE);
}

#[test]
fn thousands_of_writes_are_not_throttled() {
    // P4: a write is one call at a tenth of an event, and nothing more.
    let mut rig = Rig::with(limits(), 4 << 20);
    rig.open(SITE);
    rig.say(&FromRenderer::StorageOrigin(Some(ORIGIN.into())));
    rig.sync();
    let start = Instant::now();
    for call in 1..=3000u64 {
        rig.say(&FromRenderer::Call {
            call,
            op: CallOp::Storage {
                origin: ORIGIN.into(),
                op: StorageOp::Set(format!("k{}", call % 40), call.to_string()),
            },
        });
        assert!(matches!(rig.heard(), ToRenderer::Reply { .. }));
    }
    // 3,000 calls at the default 2,000 tokens a second would take 0.15 s
    // sustained; the burst alone covers them, and nothing sleeps.
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "{:?}",
        start.elapsed()
    );
    assert!(rig.sink.crashes().is_empty());
}

#[test]
fn cookie_calls_are_for_the_url_the_document_is_at() {
    // C5, as the browser sees it: the URL on the wire is used only if it is
    // this document's (a step within it), else the document's own.
    let mut rig = Rig::new();
    rig.open(SITE);
    rig.say(&FromRenderer::Event(WireEvent::DocumentUrlChanged {
        url: "https://a.test/app/settings".into(),
        security: SecurityState::Insecure,
    }));
    rig.sync();
    let policy = lock(&rig.host.policy);
    assert_eq!(
        policy.cookie_url("").map(|u| u.to_string()).as_deref(),
        Some("https://a.test/app/settings")
    );
    assert_eq!(
        policy
            .cookie_url("https://bank.test/")
            .map(|u| u.to_string())
            .as_deref(),
        Some("https://a.test/app/settings")
    );
}

#[test]
fn titles_by_the_megabyte_cost_by_the_byte_and_arrive_clipped() {
    // A renderer that sends 256 KiB titles in a flood is slowed by what it
    // weighs, though each is only one event; the UI gets each cut short.
    let mut rig = Rig::with(
        ProcessLimits {
            bytes_per_second: 2 << 20,
            byte_burst: 256 << 10,
            ..limits()
        },
        4 << 20,
    );
    rig.open(SITE);
    let title = "\u{e9}".repeat(128 << 10);
    let start = Instant::now();
    for _ in 0..8 {
        rig.say(&FromRenderer::Event(WireEvent::TitleChanged(title.clone())));
    }
    let events = rig.sink.wait_for("all the titles", |e| {
        e.iter()
            .filter(|e| matches!(e, EngineEvent::TitleChanged(_)))
            .count()
            == 8
    });
    // 8 x 256 KiB at 2 MiB a second, less the burst: at least 0.8 s.
    assert!(
        start.elapsed() >= Duration::from_millis(600),
        "{:?}",
        start.elapsed()
    );
    for event in events {
        if let EngineEvent::TitleChanged(t) = event {
            assert!(
                t.len() <= crate::process::policy::MAX_TITLE_LEN,
                "{}",
                t.len()
            );
        }
    }
    assert!(rig.sink.crashes().is_empty());
}
