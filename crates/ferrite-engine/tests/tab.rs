//! Integration tests for the tab engine thread: navigation, redirects,
//! content types, error pages, subresources, history, fragments, crash
//! recovery, frames and visibility, against a local HTTP server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{FakeSink, Resp, Server, address_bar, config, net, png, summarize};
use ferrite_engine::messages::{CursorKind, MouseButton};
use ferrite_engine::{EngineCommand, EngineEvent, SecurityState, TabHandle, TabId, spawn_tab};
use ferrite_gfx::Size;

fn tab(sink: &Arc<FakeSink>) -> TabHandle {
    spawn_tab(TabId(1), config(net()), None, sink.clone()).unwrap()
}

fn navigate(tab: &TabHandle, input: &str) {
    assert!(tab.send(EngineCommand::Navigate {
        input: input.to_string()
    }));
}

fn site() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/" => Resp::html("<!DOCTYPE html><title>  Hello \n  World </title><p>hi</p>"),
        "/a" => Resp::html("<title>A</title><p id=sec>a</p><a name=named>n</a>"),
        "/b" => Resp::html("<title>B</title>"),
        "/old" => Resp::redirect(302, "/new"),
        "/new" => Resp::html("<title>New</title>"),
        "/loop" => Resp::redirect(302, "/loop"),
        "/missing" => Resp::new(404, "text/html", "<title>Custom 404</title>nope"),
        "/empty404" => Resp::new(404, "text/html", ""),
        "/notes.txt" => Resp::new(200, "text/plain; charset=utf-8", "line 1\r\nline 2"),
        "/data.json" => Resp::new(200, "application/json", "{\"a\": 1}"),
        "/pic.png" => Resp::new(200, "image/png", png(4, 3)),
        "/archive.zip" => Resp::new(200, "application/zip", vec![0x50, 0x4b, 3, 4]),
        "/download" => Resp::new(200, "text/html", "<p>x")
            .header("Content-Disposition", "attachment; filename=x.html"),
        "/nocontent" => Resp::new(204, "text/html", ""),
        "/slow" => Resp::hang(),
        "/sniff" => Resp {
            headers: Vec::new(),
            ..Resp::html("<!DOCTYPE html><title>Sniffed</title>")
        },
        _ => Resp::not_found(),
    })
}

#[test]
fn navigation_commits_and_finishes() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/"));
    let events = sink.wait_finished();
    let url = server.url("/");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::NavigationStarted { url: u, .. } if *u == url))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::Committed { url: u, security: SecurityState::Insecure } if *u == url
    )));
    assert_eq!(sink.titles(), vec!["Hello World".to_string()]);
    assert_eq!(sink.last_history(), Some((false, false)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::LoadProgress(p) if *p == 1.0))
    );
    // The first frame of the new document follows.
    sink.wait_for("a frame", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::Frame(f) if f.damage.is_none()))
    });
}

#[test]
fn redirects_commit_the_final_url_and_keep_the_fragment() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/old#frag"));
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/new#frag")]);
    assert_eq!(sink.titles(), vec!["New".to_string()]);
    let paths: Vec<String> = server
        .paths()
        .into_iter()
        .filter(|p| p != "/favicon.ico")
        .collect();
    assert_eq!(paths, vec!["/old", "/new"]);
}

#[test]
fn redirect_loops_show_an_error_page() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/loop"));
    let events = sink.wait_loaded();
    assert!(
        events.iter().any(
            |e| matches!(e, EngineEvent::LoadFailed { error, .. } if error.contains("redirect"))
        )
    );
    sink.wait_finished();
    assert!(
        sink.titles()
            .contains(&"The page isn't redirecting properly".to_string())
    );
}

#[test]
fn address_bar_input_is_fixed_up() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    // "127.0.0.1:PORT/b" → http:// (IP addresses skip https).
    navigate(&t, &format!("127.0.0.1:{}/b", server.addr.port()));
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/b")]);
    // Whitespace-only input does nothing; search input goes to the template.
    sink.clear();
    navigate(&t, "   ");
    navigate(&t, "ferrite://about");
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec!["ferrite://about".to_string()]);
}

#[test]
fn content_types() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);

    navigate(&t, &server.url("/notes.txt"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["notes.txt".to_string()]);

    sink.clear();
    navigate(&t, &server.url("/data.json"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["data.json".to_string()]);

    sink.clear();
    navigate(&t, &server.url("/pic.png"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["pic.png".to_string()]);
    // The image document reuses the navigation's bytes: no second fetch.
    assert_eq!(server.count("/pic.png"), 1);

    sink.clear();
    navigate(&t, &server.url("/sniff"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["Sniffed".to_string()]);
}

#[test]
fn downloads_are_refused_with_an_error_page() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    for path in ["/archive.zip", "/download"] {
        sink.clear();
        navigate(&t, &server.url(path));
        let events = sink.wait_for("LoadFailed", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::LoadFailed { error, .. } if error.contains("Milestone 6")))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::TitleChanged(t) if t == "This file cannot be displayed"
        )));
    }
}

#[test]
fn http_errors_render_the_server_body() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/missing"));
    let events = sink.wait_finished();
    assert_eq!(sink.titles(), vec!["Custom 404".to_string()]);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::LoadFailed { .. }))
    );

    sink.clear();
    navigate(&t, &server.url("/empty404"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["HTTP 404 Not Found".to_string()]);
}

#[test]
fn network_errors_render_an_error_page() {
    // A port nobody listens on.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let sink = FakeSink::new();
    let t = tab(&sink);
    let url = format!("http://127.0.0.1:{port}/");
    navigate(&t, &url);
    let events = sink.wait_finished();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::LoadFailed { url: u, .. } if *u == url))
    );
    // The error page is committed at the failed URL, so reload retries it.
    assert_eq!(sink.committed_urls(), vec![url]);
    assert_eq!(sink.titles(), vec!["Unable to connect".to_string()]);
}

#[test]
fn no_content_keeps_the_current_page() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    sink.clear();
    navigate(&t, &server.url("/nocontent"));
    sink.wait_finished();
    assert!(sink.committed_urls().is_empty());
}

#[test]
fn no_content_and_stop_show_the_document_in_the_address_bar_again() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    // 204: the typed URL showed while it loaded, then the document's own
    // URL is back.
    sink.clear();
    navigate(&t, &server.url("/nocontent"));
    let events = sink.wait_finished();
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::NavigationStarted { url, browser_initiated: true } if url.ends_with("/nocontent")
    )));
    assert_eq!(address_bar(&events), Some(server.url("/a")));
    // Stop.
    sink.clear();
    navigate(&t, &server.url("/slow"));
    sink.wait_for("request", |_| server.count("/slow") == 1);
    t.send(EngineCommand::Stop);
    let events = sink.wait_finished();
    assert_eq!(address_bar(&events), Some(server.url("/a")));
    assert!(sink.committed_urls().is_empty());
}

#[test]
fn stop_and_no_content_keep_the_typed_url_while_the_tab_has_no_document() {
    // A new tab shows its initial blank page, which is no document the bar
    // could name: the URL the user typed stays.
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/slow"));
    sink.wait_for("request", |_| server.count("/slow") == 1);
    t.send(EngineCommand::Stop);
    let events = sink.wait_finished();
    assert_eq!(address_bar(&events), Some(server.url("/slow")));
    // The same for a first load that ends with 204.
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/nocontent"));
    let events = sink.wait_finished();
    assert_eq!(address_bar(&events), Some(server.url("/nocontent")));
}

#[test]
fn stop_cancels_a_pending_navigation() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/slow"));
    sink.wait_for("request", |_| server.count("/slow") == 1);
    t.send(EngineCommand::Stop);
    let events = sink.wait_finished();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { .. }))
    );
}

#[test]
fn javascript_urls_are_ignored_and_reported() {
    let sink = FakeSink::new();
    let cfg = config(net());
    let compat = cfg.compat.clone();
    let t = spawn_tab(TabId(9), cfg, None, sink.clone()).unwrap();
    navigate(&t, "javascript:alert(1)");
    navigate(&t, "about:blank");
    sink.wait_finished();
    let events = sink.events();
    assert!(!events.iter().any(
        |e| matches!(e, EngineEvent::NavigationStarted { url, .. } if url.starts_with("javascript"))
    ));
    assert!(
        compat
            .entries()
            .iter()
            .any(|e| e.feature.contains("javascript: URL"))
    );
}

#[test]
fn history_back_and_forward() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    sink.clear();
    navigate(&t, &server.url("/b"));
    sink.wait_finished();
    assert_eq!(sink.last_history(), Some((true, false)));

    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/a")]);
    assert_eq!(sink.last_history(), Some((false, true)));

    sink.clear();
    t.send(EngineCommand::GoForward);
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/b")]);
    assert_eq!(sink.last_history(), Some((true, false)));

    // A new navigation from the middle drops the forward entries.
    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_finished();
    sink.clear();
    navigate(&t, &server.url("/"));
    sink.wait_finished();
    assert_eq!(sink.last_history(), Some((true, false)));
}

#[test]
fn fragment_navigation_stays_in_the_document() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    let fetched = server.count("/a");
    sink.clear();
    navigate(&t, &server.url("/a#sec"));
    sink.wait_for("commit", |e| {
        e.iter().any(|e| {
            matches!(
                e,
                EngineEvent::HistoryChanged {
                    can_go_back: true,
                    ..
                }
            )
        })
    });
    assert_eq!(sink.document_urls(), vec![server.url("/a#sec")]);
    let events = sink.events();
    // Same document: no new load, no NavigationStarted.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::NavigationStarted { .. }))
    );

    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_for("traversal", |e| {
        e.iter().any(|e| {
            matches!(
                e,
                EngineEvent::HistoryChanged {
                    can_go_forward: true,
                    ..
                }
            )
        })
    });
    assert_eq!(sink.document_urls(), vec![server.url("/a")]);
    assert!(
        sink.events()
            .iter()
            .any(|e| matches!(e, EngineEvent::ScrolledTo(_)))
    );
    assert_eq!(server.count("/a"), fetched, "no refetch for fragments");
}

#[test]
fn reload_revalidates() {
    let server = Server::start(|req| {
        if req.header("if-none-match") == Some("\"v1\"") {
            return Resp::new(304, "text/html", "").header("ETag", "\"v1\"");
        }
        Resp::html("<title>Cached</title>")
            .header("ETag", "\"v1\"")
            .header("Cache-Control", "max-age=3600")
    });
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/"));
    sink.wait_finished();
    sink.clear();
    t.send(EngineCommand::Reload {
        bypass_cache: false,
    });
    sink.wait_finished();
    let documents = || -> Vec<common::Req> {
        server
            .requests()
            .into_iter()
            .filter(|r| r.path == "/")
            .collect()
    };
    let reqs = documents();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert_eq!(reqs[1].header("if-none-match"), Some("\"v1\""));
    assert_eq!(sink.titles(), vec!["Cached".to_string()]);
    // Reload replaces the entry instead of adding one.
    assert_eq!(sink.last_history(), Some((false, false)));

    sink.clear();
    t.send(EngineCommand::Reload { bypass_cache: true });
    sink.wait_finished();
    let reqs = documents();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        reqs[2].header("if-none-match"),
        None,
        "hard reload bypasses the cache"
    );
}

#[test]
fn subresources_load_and_finish_the_load() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><html><head><title>Sub</title>\
             <link rel=stylesheet href=/a.css>\
             <link rel=stylesheet href=/print.css media=print>\
             <link rel='alternate stylesheet' title=alt href=/alt.css>\
             <link rel=stylesheet href=/disabled.css disabled>\
             <link rel=icon href=/fav.png sizes=32x32>\
             </head><body>\
             <img src=/one.png>\
             <img srcset='/small.png 1x, /big.png 2x' src=/fallback.png>\
             <picture><source srcset=/p.avif type=image/avif><source srcset=/p.png><img src=/p-fallback.png></picture>\
             <img src=/broken.png><img src=/one.png>\
             </body></html>",
        ),
        "/a.css" | "/print.css" => Resp::new(200, "text/css", "p { color: red }"),
        "/one.png" | "/big.png" | "/p.png" => {
            Resp::new(200, "image/png", png(8, 4)).delay(Duration::from_millis(100))
        }
        "/fav.png" => Resp::new(200, "image/png", png(32, 32)),
        "/broken.png" => Resp::new(200, "image/png", b"not a png".to_vec()),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let mut cfg = config(net());
    cfg.device_pixel_ratio = 2.0;
    let t = spawn_tab(TabId(2), cfg, None, sink.clone()).unwrap();
    navigate(&t, &server.url("/"));
    sink.wait_finished();
    let paths = server.paths();
    for expected in [
        "/a.css",
        "/print.css",
        "/one.png",
        "/big.png",
        "/p.png",
        "/broken.png",
        "/fav.png",
    ] {
        assert!(
            paths.iter().any(|p| p == expected),
            "{expected} in {paths:?}"
        );
    }
    for unexpected in [
        "/alt.css",
        "/disabled.css",
        "/small.png",
        "/fallback.png",
        "/p.avif",
        "/p-fallback.png",
    ] {
        assert!(
            !paths.iter().any(|p| p == unexpected),
            "{unexpected} in {paths:?}"
        );
    }
    assert_eq!(
        server.count("/one.png"),
        1,
        "images are fetched once per URL"
    );
    // LoadFinished waited for the (delayed) images.
    let reqs = server.requests();
    let css = reqs.iter().find(|r| r.path == "/a.css").unwrap();
    assert_eq!(css.header("referer"), Some(server.url("/").as_str()));
    assert!(css.header("accept").is_some_and(|a| a.contains("text/css")));
    sink.wait_for("favicon", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::Favicon(Some(img)) if img.width == 32))
    });
    let events = sink.events();
    let finished = events
        .iter()
        .position(|e| matches!(e, EngineEvent::LoadFinished))
        .unwrap();
    let progress: Vec<f32> = events[..finished]
        .iter()
        .filter_map(|e| match e {
            EngineEvent::LoadProgress(p) => Some(*p),
            _ => None,
        })
        .collect();
    assert!(
        progress.windows(2).filter(|w| w[1] < w[0]).count() <= 1,
        "progress mostly increases: {progress:?}"
    );
}

#[test]
fn crash_recovery() {
    ferrite_engine::testing::set_panic_trigger(Some("/crash-me"));
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    sink.clear();
    navigate(&t, &server.url("/crash-me"));
    sink.wait_for("Crashed", |e| {
        e.iter().any(
            |e| matches!(e, EngineEvent::Crashed { reason } if reason.contains("test-triggered")),
        )
    });
    // The crash page replaces the content and ends the load.
    sink.wait_finished();
    assert!(sink.titles().contains(&"This page crashed".to_string()));
    // The tab keeps working.
    sink.clear();
    navigate(&t, &server.url("/b"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["B".to_string()]);
    assert!(!t.is_finished());
    // History survived the crash.
    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_finished();
    assert_eq!(sink.committed_urls().last(), Some(&server.url("/a")));
}

#[test]
fn hidden_tabs_send_no_frames() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    t.send(EngineCommand::SetVisible(false));
    // The initial blank page may have been painted before the command.
    std::thread::sleep(Duration::from_millis(50));
    sink.clear();
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sink.frames(), 0, "{:?}", summarize(&sink.events()));
    t.send(EngineCommand::SetVisible(true));
    sink.wait_for("frame after show", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
}

#[test]
fn frames_are_coalesced() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    sink.wait_for("frame", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
    sink.clear();
    for i in 0..200 {
        t.send(EngineCommand::Resize {
            viewport: Size::new(400.0 + i as f32, 300.0),
            device_pixel_ratio: 1.0,
        });
    }
    std::thread::sleep(Duration::from_millis(300));
    let frames = sink.frames();
    assert!(frames >= 1, "the final size is rendered");
    assert!(
        frames <= 25,
        "200 resizes in a burst give few frames, got {frames}"
    );
    let epochs: Vec<u64> = sink
        .events()
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Frame(f) => Some(f.epoch),
            _ => None,
        })
        .collect();
    assert!(
        epochs.windows(2).all(|w| w[1] > w[0]),
        "epochs increase: {epochs:?}"
    );
}

#[test]
fn input_without_layout_is_harmless() {
    // Hostile and degenerate input values never panic.
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/a"));
    sink.wait_finished();
    use ferrite_engine::InputEvent;
    use ferrite_engine::messages::Modifiers;
    use ferrite_gfx::Point;
    let inputs = vec![
        InputEvent::MouseMove {
            position: Point::new(f32::NAN, f32::INFINITY),
            modifiers: Modifiers::default(),
        },
        InputEvent::MouseDown {
            position: Point::new(1e30, -1e30),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: u32::MAX,
        },
        InputEvent::MouseUp {
            position: Point::new(10.0, 10.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        InputEvent::Wheel {
            position: Point::new(10.0, 10.0),
            delta: Point::new(f32::NAN, 1e38),
            modifiers: Modifiers::default(),
        },
        InputEvent::KeyDown {
            key: "End".into(),
            modifiers: Modifiers::default(),
            repeat: false,
        },
        InputEvent::MouseLeave,
    ];
    for input in inputs {
        t.send(EngineCommand::Input(input));
    }
    t.send(EngineCommand::SetZoom(f32::NAN));
    t.send(EngineCommand::SetZoom(1e9));
    t.send(EngineCommand::Resize {
        viewport: Size::new(f32::NAN, -5.0),
        device_pixel_ratio: f32::INFINITY,
    });
    t.send(EngineCommand::ScrollTo(Point::new(f32::NAN, 1e30)));
    sink.clear();
    navigate(&t, &server.url("/b"));
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["B".to_string()]);
    assert!(
        !sink
            .events()
            .iter()
            .any(|e| matches!(e, EngineEvent::Crashed { .. }))
    );
    let _ = CursorKind::Default;
}

#[test]
fn shutdown_ends_the_thread() {
    let sink = FakeSink::new();
    let t = tab(&sink);
    t.send(EngineCommand::Shutdown);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !t.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "tab thread did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !t.send(EngineCommand::Stop),
        "a finished tab refuses commands"
    );
}

#[test]
fn internal_pages() {
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, "ferrite://about");
    let events = sink.wait_finished();
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::Committed { url, security: SecurityState::Internal } if url == "ferrite://about"
    )));
    assert_eq!(sink.titles(), vec!["About Ferrite".to_string()]);
    sink.clear();
    navigate(&t, "ferrite://compat");
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["Compatibility log".to_string()]);
    sink.clear();
    navigate(&t, "ferrite://nope");
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["Page not found".to_string()]);
    sink.clear();
    navigate(&t, "about:blank");
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec!["about:blank".to_string()]);
}

// ----------------------------------------------------------------------
// End to end with real layout and hit testing (Ahem: 20px lines)
// ----------------------------------------------------------------------

use ferrite_engine::InputEvent;
use ferrite_engine::messages::Modifiers;
use ferrite_gfx::{Color, Point, Rect};
use ferrite_paint::DisplayItem;

const LIME: Color = Color {
    r: 0.0,
    g: 1.0,
    b: 0.0,
    a: 1.0,
};

fn input(t: &TabHandle, event: InputEvent) {
    assert!(t.send(EngineCommand::Input(event)));
}

fn move_to(t: &TabHandle, x: f32, y: f32) {
    input(
        t,
        InputEvent::MouseMove {
            position: Point::new(x, y),
            modifiers: Modifiers::default(),
        },
    );
}

fn press(t: &TabHandle, x: f32, y: f32) {
    input(
        t,
        InputEvent::MouseDown {
            position: Point::new(x, y),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        },
    );
}

fn release(t: &TabHandle, x: f32, y: f32) {
    input(
        t,
        InputEvent::MouseUp {
            position: Point::new(x, y),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    );
}

fn click(t: &TabHandle, x: f32, y: f32) {
    press(t, x, y);
    release(t, x, y);
}

/// Solid rects of `color` in the newest frame.
fn rects_of(events: &[EngineEvent], color: Color) -> Option<Vec<Rect>> {
    let frame = events.iter().rev().find_map(|e| match e {
        EngineEvent::Frame(f) => Some(f),
        _ => None,
    })?;
    Some(
        frame
            .display_list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color: c, .. } if *c == color => Some(*rect),
                _ => None,
            })
            .collect(),
    )
}

fn has(events: &[EngineEvent], pred: impl Fn(&EngineEvent) -> bool) -> bool {
    events.iter().any(pred)
}

fn newest_frame_has(events: &[EngineEvent], color: Color) -> bool {
    rects_of(events, color).is_some_and(|r| !r.is_empty())
}

fn scrolled_to(events: &[EngineEvent]) -> Option<Point> {
    events.iter().rev().find_map(|e| match e {
        EngineEvent::ScrolledTo(p) => Some(*p),
        _ => None,
    })
}

/// Whether a frame was sent after the last commit (the committed
/// document has been laid out and painted).
fn painted_after_commit(events: &[EngineEvent]) -> bool {
    let commit = events
        .iter()
        .rposition(|e| matches!(e, EngineEvent::Committed { .. }));
    let frame = events
        .iter()
        .rposition(|e| matches!(e, EngineEvent::Frame(_)));
    matches!((commit, frame), (Some(c), Some(f)) if f > c)
}

/// Load `url` and wait until it has finished and been painted.
fn load_and_paint(t: &TabHandle, sink: &FakeSink, url: &str) {
    sink.clear();
    navigate(t, url);
    sink.wait_finished();
    sink.wait_for("a frame of the new document", painted_after_commit);
}

const STYLE: &str = "<!DOCTYPE html><style>body { margin: 0; font: 20px/20px Ahem }\
                     p { margin: 0 } a:hover { background: lime } :target { background: lime }\
                     .tall { height: 2000px }</style>";

fn interactive_site() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(&format!(
            "{STYLE}<title>Start</title><p><a id=l href=/next>link</a> text</p>\
             <p><a href='#t'>jump</a></p><div class=tall></div>\
             <p id=t>target</p><div class=tall></div>"
        )),
        "/next" => Resp::html(&format!("{STYLE}<title>Next</title><p>next</p>")),
        _ => Resp::not_found(),
    })
}

#[test]
fn hovering_a_link_sets_hover_cursor_and_status() {
    let server = interactive_site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load_and_paint(&t, &sink, &server.url("/"));
    assert!(!newest_frame_has(&sink.events(), LIME));
    sink.clear();
    move_to(&t, 10.0, 10.0);
    let events = sink.wait_for(":hover painted", |e| newest_frame_has(e, LIME));
    assert!(has(&events, |e| matches!(
        e,
        EngineEvent::CursorChanged(CursorKind::Pointer)
    )));
    let next = server.url("/next");
    assert!(has(
        &events,
        |e| matches!(e, EngineEvent::HoveredLink(Some(u)) if *u == next)
    ));
    // The hovered link's background: "link" is 4 × 20px.
    let rects = rects_of(&events, LIME).unwrap();
    assert!(
        rects
            .iter()
            .any(|r| r.min_x() == 0.0 && r.min_y() == 0.0 && r.width() == 80.0),
        "{rects:?}"
    );
    // Over plain text: a text cursor, no link, no :hover background.
    sink.clear();
    move_to(&t, 110.0, 10.0);
    let events = sink.wait_for(":hover removed", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Frame(_))) && !newest_frame_has(e, LIME)
    });
    assert!(has(&events, |e| matches!(
        e,
        EngineEvent::CursorChanged(CursorKind::Text)
    )));
    assert!(has(&events, |e| matches!(
        e,
        EngineEvent::HoveredLink(None)
    )));
}

#[test]
fn clicking_a_link_navigates() {
    let server = interactive_site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load_and_paint(&t, &sink, &server.url("/"));
    sink.clear();
    click(&t, 10.0, 10.0);
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/next")]);
    assert_eq!(sink.titles(), vec!["Next".to_string()]);
    assert_eq!(sink.last_history(), Some((true, false)));
    // A content-initiated navigation sends the referrer.
    let next = server
        .requests()
        .into_iter()
        .find(|r| r.path == "/next")
        .unwrap();
    assert_eq!(next.header("referer"), Some(server.url("/").as_str()));
    // A press on the link released elsewhere does nothing.
    load_and_paint(&t, &sink, &server.url("/"));
    sink.clear();
    press(&t, 10.0, 10.0);
    release(&t, 110.0, 10.0);
    move_to(&t, 1.0, 1.0);
    sink.wait_for("hover", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::CursorChanged(CursorKind::Pointer)))
    });
    assert!(sink.committed_urls().is_empty());
}

#[test]
fn fragment_links_scroll_and_set_target() {
    let server = interactive_site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load_and_paint(&t, &sink, &server.url("/"));
    sink.clear();
    // "jump" is on the second line; #t is at 40 + 2000.
    click(&t, 10.0, 30.0);
    let events = sink.wait_for(":target painted", |e| {
        scrolled_to(e).is_some() && newest_frame_has(e, LIME)
    });
    assert_eq!(scrolled_to(&events), Some(Point::new(0.0, 2040.0)));
    assert_eq!(sink.document_urls(), vec![server.url("/#t")]);
    let rects = rects_of(&events, LIME).unwrap();
    assert!(
        rects
            .iter()
            .any(|r| r.min_y() == 2040.0 && r.width() == 800.0),
        "{rects:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::NavigationStarted { .. }))
    );
    // Back: the top again, and :target cleared.
    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_for("back", |e| {
        scrolled_to(e) == Some(Point::ZERO)
            && e.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
            && !newest_frame_has(e, LIME)
    });
    assert_eq!(sink.document_urls(), vec![server.url("/")]);
    assert_eq!(sink.last_history(), Some((false, true)));
    // Forward: the target again.
    sink.clear();
    t.send(EngineCommand::GoForward);
    sink.wait_for("forward", |e| {
        scrolled_to(e) == Some(Point::new(0.0, 2040.0)) && newest_frame_has(e, LIME)
    });
}

#[test]
fn back_and_forward_restore_scroll_positions() {
    let server = interactive_site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load_and_paint(&t, &sink, &server.url("/"));
    // The user scrolls (UI-side root scrolling).
    t.send(EngineCommand::ScrollTo(Point::new(0.0, 700.0)));
    load_and_paint(&t, &sink, &server.url("/next"));
    sink.clear();
    t.send(EngineCommand::GoBack);
    sink.wait_finished();
    sink.wait_for("restored scroll", |e| {
        scrolled_to(e) == Some(Point::new(0.0, 700.0))
    });
    assert_eq!(sink.committed_urls(), vec![server.url("/")]);
    // A frame is painted for the restored position.
    sink.wait_for("frame at the restored position", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::Frame(f) if f.scroll == Point::new(0.0, 700.0)))
    });
    // Forward: /next is too short to scroll.
    sink.clear();
    t.send(EngineCommand::GoForward);
    sink.wait_finished();
    sink.wait_for("forward scroll", |e| scrolled_to(e) == Some(Point::ZERO));
    assert_eq!(sink.committed_urls(), vec![server.url("/next")]);
}

#[test]
fn error_pages_offer_a_working_try_again_link() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = Server::start(move |req| match req.path.as_str() {
        "/flaky" => {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                Resp::new(503, "text/html", "")
            } else {
                Resp::html("<title>Recovered</title><p>ok</p>")
            }
        }
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &server.url("/flaky"));
    let events = sink.wait_for("failed load and a frame", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::LoadFailed { .. }))
            && painted_after_commit(e)
    });
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::LoadFailed { url, error }
            if *url == server.url("/flaky") && error == "HTTP 503 Service Unavailable"
    )));
    assert_eq!(
        sink.titles(),
        vec!["HTTP 503 Service Unavailable".to_string()]
    );
    // The "Try again" button (by its background colour).
    let button = rects_of(&events, Color::from_hex_rgb(0x0a64d6))
        .and_then(|r| r.first().copied())
        .expect("a Try again button");
    sink.clear();
    click(
        &t,
        button.min_x() + button.width() / 2.0,
        button.min_y() + button.height() / 2.0,
    );
    sink.wait_finished();
    assert_eq!(sink.titles(), vec!["Recovered".to_string()]);
    assert_eq!(sink.committed_urls(), vec![server.url("/flaky")]);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    // The retry replaced the error page's history entry.
    assert_eq!(sink.last_history(), Some((false, false)));
}

#[test]
fn tls_failures_render_an_error_page() {
    // Plain HTTP where TLS is expected.
    let server = Server::start(|_| Resp::html("<p>not TLS"));
    let url = format!("https://127.0.0.1:{}/", server.addr.port());
    let sink = FakeSink::new();
    let t = tab(&sink);
    navigate(&t, &url);
    let events = sink.wait_finished();
    let error = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::LoadFailed { url: u, error } if *u == url => Some(error.clone()),
            _ => None,
        })
        .expect("LoadFailed");
    assert!(error.contains("TLS"), "{error}");
    assert_eq!(sink.titles(), vec!["Secure connection failed".to_string()]);
    assert_eq!(sink.committed_urls(), vec![url]);
}

/// Deep documents render in a tab thread ([`ferrite_engine::TAB_STACK_SIZE`]
/// stack): layout recursion follows the box tree, up to its 1000-level cap.
#[test]
fn deep_documents_render_in_a_tab() {
    let openers = [
        "<div>",
        "<span><div>",
        "<table><tr><td>",
        "<div style='float:left'>",
        "<span style='display:inline-block'>",
        "<div style='overflow:auto;max-height:400px'>",
    ];
    let server = Server::start(move |req| {
        let i: usize = req.path.trim_start_matches('/').parse().unwrap_or(0);
        let open = openers.get(i).copied().unwrap_or("<div>");
        Resp::html(&format!(
            "<!DOCTYPE html><title>deep {i}</title><body>{}deep",
            open.repeat(1000)
        ))
    });
    let sink = FakeSink::new();
    let t = tab(&sink);
    for i in 0..openers.len() {
        load_and_paint(&t, &sink, &server.url(&format!("/{i}")));
        move_to(&t, 5.0, 5.0);
        input(
            &t,
            InputEvent::Wheel {
                position: Point::new(5.0, 5.0),
                delta: Point::new(0.0, 50.0),
                modifiers: Modifiers::default(),
            },
        );
        t.send(EngineCommand::ScrollTo(Point::new(0.0, 100.0)));
        load_and_paint(&t, &sink, &server.url("/b"));
        assert!(
            !sink
                .events()
                .iter()
                .any(|e| matches!(e, EngineEvent::Crashed { .. })),
            "document {i} crashed the tab"
        );
    }
    assert!(!t.is_finished());
}

/// Regression: CSS images (found only by a restyle) are part of the load,
/// so `LoadFinished` waits for them instead of firing as soon as the
/// style sheets arrived.
#[test]
fn load_finishes_after_css_images() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><link rel=stylesheet href=/s.css>\
             <div style='width:10px;height:10px;background-image:url(/inline-bg.png)'></div>\
             <ul><li>item</li></ul>",
        ),
        "/s.css" => Resp::new(200, "text/css", "ul { list-style-image: url(/marker.png) }"),
        "/inline-bg.png" | "/marker.png" => {
            Resp::new(200, "image/png", png(2, 2)).delay(Duration::from_millis(300))
        }
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = tab(&sink);
    let start = std::time::Instant::now();
    navigate(&t, &server.url("/"));
    sink.wait_finished();
    assert_eq!(server.count("/inline-bg.png"), 1, "{:?}", server.paths());
    assert_eq!(server.count("/marker.png"), 1, "{:?}", server.paths());
    assert!(
        start.elapsed() >= Duration::from_millis(300),
        "LoadFinished before the CSS images arrived"
    );
}
