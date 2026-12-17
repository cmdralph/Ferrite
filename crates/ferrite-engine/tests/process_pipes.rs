//! A tab in its own process, with the renderer in a thread of the test and
//! the pipes in memory: everything on the browser's side is as in
//! production (policy, frames, real network fetches, `localStorage`), and
//! the renderer is `run_renderer`'s own loop.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{FakeSink, Resp, Server, net, png, summarize};
use ferrite_engine::messages::{InputEvent, Modifiers, MouseButton};
use ferrite_engine::testing::spawn_tab_over_pipes;
use ferrite_engine::{
    EngineCommand, EngineEvent, ProcessConfig, ProcessLimits, ProcessTab, RendererCommand,
    SecurityState, TabId, WebStorage,
};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{CompatLog, Point, Size};
use ferrite_net::NetService;
use ferrite_paint::DisplayItem;
use std::sync::atomic::{AtomicUsize, Ordering};

fn process_config(net: Arc<NetService>) -> ProcessConfig {
    ProcessConfig {
        command: RendererCommand::new("not used over pipes"),
        net,
        text: Arc::new(AhemFont),
        search_url: "https://search.example/?q=%s".into(),
        compat: CompatLog::new(),
        storage: WebStorage::in_memory(),
        scripting: true,
        limits: ProcessLimits::default(),
    }
}

fn tab(config: &ProcessConfig, id: u64, sink: &Arc<FakeSink>) -> ProcessTab {
    spawn_tab_over_pipes(
        TabId(id),
        config,
        Size::new(800.0, 600.0),
        1.0,
        None,
        sink.clone(),
        Arc::new(AhemFont),
        64 << 10,
    )
    .unwrap()
}

fn navigate(tab: &ProcessTab, input: &str) {
    assert!(tab.send(EngineCommand::Navigate {
        input: input.to_string()
    }));
}

fn glyphs(events: &[EngineEvent]) -> usize {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            EngineEvent::Frame(f) => Some(
                f.display_list
                    .items
                    .iter()
                    .map(|i| match i {
                        DisplayItem::Text(run) => run.glyphs.len(),
                        _ => 0,
                    })
                    .sum(),
            ),
            _ => None,
        })
        .unwrap_or(0)
}

#[test]
fn a_page_loads_and_its_frame_arrives_with_its_text() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html("<!DOCTYPE html><title>Hello</title><p>twelve chars</p>"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    let events = sink.wait_finished();
    let url = server.url("/");
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::Committed { url: u, security: SecurityState::Insecure } if *u == url
    )));
    assert_eq!(sink.titles(), vec!["Hello".to_string()]);
    let events = sink.wait_for("a frame with the text", |e| glyphs(e) >= 12);
    assert!(glyphs(&events) >= 12, "{:?}", summarize(&events));
    drop(tab);
}

/// Nothing of the connections is left once the tabs are dropped.
fn assert_nothing_left() {
    let start = std::time::Instant::now();
    while ferrite_engine::testing::live_connection_threads() != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{} connection threads are left",
            ferrite_engine::testing::live_connection_threads()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn titled(sink: &FakeSink, title: &str) {
    sink.wait_for(title, |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == title))
    });
}

fn mouse(tab: &ProcessTab, down: bool, x: f32, y: f32) {
    let position = Point::new(x, y);
    let modifiers = Modifiers::default();
    let event = if down {
        InputEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers,
            click_count: 1,
        }
    } else {
        InputEvent::MouseUp {
            position,
            button: MouseButton::Left,
            modifiers,
        }
    };
    assert!(tab.send(EngineCommand::Input(event)));
}

#[test]
fn typed_input_and_clicks_reach_the_page_and_its_answers_come_back() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><title>start</title><style>#b{width:100px;height:100px}</style>\
             <div id=b></div><script>\
             document.getElementById('b').addEventListener('click',()=>{document.title='clicked'});\
             document.addEventListener('keydown',e=>{document.title='key '+e.key});\
             </script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    sink.wait_finished();
    mouse(&tab, true, 10.0, 10.0);
    mouse(&tab, false, 10.0, 10.0);
    titled(&sink, "clicked");
    assert!(tab.send(EngineCommand::Input(InputEvent::KeyDown {
        key: "q".into(),
        modifiers: Modifiers::default(),
        repeat: false,
    })));
    titled(&sink, "key q");
    drop(tab);
    assert_nothing_left();
}

#[test]
fn scroll_positions_cross_the_pipe_and_are_restored_with_a_frame_for_them() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><style>body{margin:0}div{height:3000px;font:20px Ahem}</style>\
             <div>tall</div>",
        ),
        "/next" => Resp::html("<!DOCTYPE html><title>next</title>"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    sink.wait_finished();
    // Scrolling is limited to the content, so the content comes first.
    sink.wait_for("the tall content", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::ContentSizeChanged(s) if s.height >= 3000.0))
    });
    assert!(tab.send(EngineCommand::ScrollTo(Point::new(0.0, 700.0))));
    navigate(&tab, &server.url("/next"));
    titled(&sink, "next");
    sink.clear();
    assert!(tab.send(EngineCommand::GoBack));
    sink.wait_for("the restored position", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::ScrolledTo(p) if *p == Point::new(0.0, 700.0)))
    });
    let events = sink.wait_for("a frame for it", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::Frame(f) if f.scroll == Point::new(0.0, 700.0)))
    });
    // Epochs only go up, as the UI relies on.
    let epochs: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Frame(f) => Some(f.epoch),
            _ => None,
        })
        .collect();
    assert!(epochs.windows(2).all(|w| w[0] < w[1]), "{epochs:?}");
    drop(tab);
    assert_nothing_left();
}

#[test]
fn images_cross_the_pipe_and_are_in_the_frame() {
    let image = png(8, 8);
    let server = Server::start(move |req| match req.path.as_str() {
        "/" => Resp::html("<!DOCTYPE html><img src=/a.png width=8 height=8>"),
        "/a.png" => Resp::new(200, "image/png", image.clone()),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    let events = sink.wait_for("a frame with the image", |e| {
        e.iter().any(|e| {
            matches!(e, EngineEvent::Frame(f)
                if f.display_list.images.values().any(|i| i.width == 8 && i.height == 8))
        })
    });
    assert!(!events.is_empty());
    drop(tab);
    assert_nothing_left();
}

#[test]
fn history_goes_back_and_forward_through_the_pipe() {
    let server = Server::start(|req| match req.path.as_str() {
        "/a" => Resp::html("<!DOCTYPE html><title>A</title>a"),
        "/b" => Resp::html("<!DOCTYPE html><title>B</title>b"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/a"));
    titled(&sink, "A");
    navigate(&tab, &server.url("/b"));
    titled(&sink, "B");
    sink.clear();
    assert!(tab.send(EngineCommand::GoBack));
    sink.wait_for("back at A", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "A"))
    });
    assert_eq!(sink.last_history().map(|h| h.1), Some(true));
    sink.clear();
    assert!(tab.send(EngineCommand::GoForward));
    titled(&sink, "B");
    assert_eq!(sink.committed_urls().last(), Some(&server.url("/b")));
    drop(tab);
    assert_nothing_left();
}

#[test]
fn fetch_and_xhr_run_through_the_browsers_network_stack() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let server = Server::start(move |req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><title>wait</title><script>\
             fetch('/data').then(r=>r.text()).then(t=>{\
               var x=new XMLHttpRequest();x.open('GET','/xhr');\
               x.onload=()=>{document.title=t+'+'+x.responseText};x.send();});\
             </script>",
        ),
        "/data" => {
            seen.fetch_add(1, Ordering::SeqCst);
            Resp::new(200, "text/plain", "fetch")
        }
        "/xhr" => Resp::new(200, "text/plain", "xhr"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    titled(&sink, "fetch+xhr");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    drop(tab);
    assert_nothing_left();
}

#[test]
fn a_keepalive_fetch_is_sent_though_its_page_navigates_away() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><script>\
             fetch('/beacon',{method:'POST',body:'x',keepalive:true}).catch(()=>{});\
             fetch('/slow').catch(()=>{});\
             setTimeout(()=>{location.href='/next'},100);</script>",
        ),
        "/beacon" => Resp::new(200, "text/plain", "ok").delay(Duration::from_millis(300)),
        "/slow" => Resp::hang(),
        "/next" => Resp::html("<!DOCTYPE html><title>next</title>"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let config = process_config(net());
    let tab = tab(&config, 1, &sink);
    navigate(&tab, &server.url("/"));
    titled(&sink, "next");
    // The beacon was sent, and the page that sent it is gone.
    let start = std::time::Instant::now();
    while server.count("/beacon") == 0 {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(server.count("/beacon"), 1);
    drop(tab);
    assert_nothing_left();
}

#[test]
fn local_storage_and_storage_events_work_between_two_tabs() {
    let server = Server::start(|req| match req.path.as_str() {
        "/listen" => Resp::html(
            "<!DOCTYPE html><title>waiting</title><script>\
             addEventListener('storage',e=>{document.title='storage '+e.key+'='+e.newValue});\
             document.title='ready';</script>",
        ),
        "/write" => Resp::html(
            "<!DOCTYPE html><title>w</title><script>\
             localStorage.setItem('k','v');document.title='wrote';</script>",
        ),
        "/read" => Resp::html(
            "<!DOCTYPE html><script>document.title='read '+localStorage.getItem('k');</script>",
        ),
        _ => Resp::not_found(),
    });
    let config = process_config(net());
    let (a, b) = (FakeSink::new(), FakeSink::new());
    let tab_a = tab(&config, 1, &a);
    let tab_b = tab(&config, 2, &b);
    navigate(&tab_a, &server.url("/listen"));
    titled(&a, "ready");
    navigate(&tab_b, &server.url("/write"));
    titled(&b, "wrote");
    titled(&a, "storage k=v");
    // The value is in the browser's store, and a new document sees it.
    navigate(&tab_b, &server.url("/read"));
    titled(&b, "read v");
    drop((tab_a, tab_b));
    assert_nothing_left();
}

#[test]
fn the_compat_page_shows_what_another_tab_reported() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html("<!DOCTYPE html><iframe src=x></iframe>"),
        _ => Resp::not_found(),
    });
    let config = process_config(net());
    let (a, b) = (FakeSink::new(), FakeSink::new());
    let tab_a = tab(&config, 1, &a);
    let tab_b = tab(&config, 2, &b);
    navigate(&tab_b, "ferrite://compat");
    b.wait_finished();
    let empty = b.wait_for("a frame", |e| glyphs(e) > 0);
    let empty = glyphs(&empty);
    navigate(&tab_a, &server.url("/"));
    a.wait_finished();
    let start = std::time::Instant::now();
    while !config
        .compat
        .entries()
        .iter()
        .any(|e| e.feature.contains("embedded content"))
    {
        assert!(start.elapsed() < Duration::from_secs(30), "never merged");
        std::thread::sleep(Duration::from_millis(10));
    }
    b.clear();
    navigate(&tab_b, "ferrite://compat");
    b.wait_finished();
    let full = b.wait_for("a frame with more text", |e| glyphs(e) > empty);
    assert!(glyphs(&full) > empty);
    drop((tab_a, tab_b));
    assert_nothing_left();
}
