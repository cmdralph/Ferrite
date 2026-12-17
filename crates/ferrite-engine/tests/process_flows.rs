//! Every flow an honest page and user can take, run with the engine in a
//! thread of the browser and with the renderer behind the browser's policy
//! (real renderer code over in-memory pipes), and the two compared: the
//! address bar and the lock must be the same, event by event, and no flow
//! may end the renderer (a policy violation ends it, and the tab shows a
//! crash page).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{FakeSink, Resp, Server, config, net, summarize};
use ferrite_engine::messages::{InputEvent, Modifiers, MouseButton};
use ferrite_engine::testing::spawn_tab_over_pipes;
use ferrite_engine::{
    EngineCommand, EngineEvent, ProcessConfig, ProcessLimits, RendererCommand, TabId, WebStorage,
    spawn_tab,
};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{CompatLog, Point, Size};
use ferrite_script::BoaEngine;

/// What the user does next.
#[derive(Clone, Debug)]
enum Act {
    /// Typed in the address bar; `$` is the server's address.
    Type(&'static str),
    Back,
    Forward,
    Reload,
    Click(f32, f32),
}

/// One step: what is done, and whether a load ends because of it.
#[derive(Clone, Debug)]
struct Step {
    act: Act,
    loads: bool,
}

fn typed(input: &'static str) -> Step {
    Step {
        act: Act::Type(input),
        loads: true,
    }
}

fn click(x: f32, y: f32) -> Step {
    Step {
        act: Act::Click(x, y),
        loads: true,
    }
}

fn step(act: Act) -> Step {
    Step { act, loads: true }
}

/// A step that ends no load (a click that opens nothing, a `204`).
fn quiet(mut step: Step) -> Step {
    step.loads = false;
    step
}

/// A tab of either kind.
enum Tab {
    Thread(ferrite_engine::TabHandle),
    Process(ferrite_engine::ProcessTab),
}

impl Tab {
    fn send(&self, command: EngineCommand) -> bool {
        match self {
            Self::Thread(t) => t.send(command),
            Self::Process(t) => t.send(command),
        }
    }
}

fn start(process: bool, sink: &Arc<FakeSink>) -> Tab {
    if process {
        let config = ProcessConfig {
            command: RendererCommand::new("not used over pipes"),
            net: net(),
            text: Arc::new(AhemFont),
            search_url: "https://search.example/?q=%s".into(),
            compat: CompatLog::new(),
            storage: WebStorage::in_memory(),
            scripting: true,
            limits: ProcessLimits::default(),
        };
        Tab::Process(
            spawn_tab_over_pipes(
                TabId(1),
                &config,
                Size::new(800.0, 600.0),
                1.0,
                None,
                sink.clone(),
                Arc::new(AhemFont),
                64 << 10,
            )
            .unwrap(),
        )
    } else {
        let mut config = config(net());
        config.script = Some(Arc::new(BoaEngine));
        Tab::Thread(spawn_tab(TabId(1), config, None, sink.clone()).unwrap())
    }
}

fn click_at(tab: &Tab, x: f32, y: f32) {
    let position = Point::new(x, y);
    assert!(tab.send(EngineCommand::Input(InputEvent::MouseDown {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
    })));
    assert!(tab.send(EngineCommand::Input(InputEvent::MouseUp {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    })));
}

/// Wait until nothing was recorded for `quiet`.
fn settle(sink: &FakeSink, quiet: Duration) {
    let mut seen = sink.events().len();
    let mut since = Instant::now();
    while since.elapsed() < quiet {
        std::thread::sleep(Duration::from_millis(10));
        let now = sink.events().len();
        if now != seen {
            seen = now;
            since = Instant::now();
        }
    }
}

/// The events a user can see the effect of in the address bar, with the
/// server's address as `$`.
fn normalized(events: &[EngineEvent], base: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Committed { url, security } => {
                Some(format!("Committed {url} {security:?}"))
            }
            EngineEvent::DocumentUrlChanged { url, security } => {
                Some(format!("DocumentUrlChanged {url} {security:?}"))
            }
            EngineEvent::NavigationStarted {
                url,
                browser_initiated: true,
            } => Some(format!("UserNavigation {url}")),
            EngineEvent::LoadFailed { url, .. } => Some(format!("LoadFailed {url}")),
            EngineEvent::Crashed { reason } => Some(format!("Crashed {reason}")),
            _ => None,
        })
        .map(|line| line.replace(base, "$"))
        .collect()
}

/// What each step made the tab report.
fn run(process: bool, server: &Server, steps: &[Step]) -> Vec<Vec<String>> {
    let sink = FakeSink::new();
    let tab = start(process, &sink);
    let base = format!("http://{}", server.addr);
    let mut report = Vec::new();
    for step in steps {
        sink.clear();
        let sent = match &step.act {
            Act::Type(input) => tab.send(EngineCommand::Navigate {
                input: input.replace('$', &server.addr.to_string()),
            }),
            Act::Back => tab.send(EngineCommand::GoBack),
            Act::Forward => tab.send(EngineCommand::GoForward),
            Act::Reload => tab.send(EngineCommand::Reload {
                bypass_cache: false,
            }),
            Act::Click(x, y) => {
                click_at(&tab, *x, *y);
                true
            }
        };
        assert!(sent, "{step:?}: the tab is gone");
        if step.loads {
            sink.wait_for(&format!("{step:?} to end (process: {process})"), |e| {
                e.iter().any(|e| {
                    matches!(
                        e,
                        EngineEvent::LoadFinished
                            | EngineEvent::LoadFailed { .. }
                            | EngineEvent::Crashed { .. }
                    )
                })
            });
        }
        settle(&sink, Duration::from_millis(250));
        eprintln!(
            "process={process} {:?}: {:?}",
            step.act,
            summarize(&sink.events())
                .iter()
                .filter(|l| !l.starts_with("Frame"))
                .collect::<Vec<_>>()
        );
        report.push(normalized(&sink.events(), &base));
    }
    // Still there: the renderer takes commands.
    assert!(tab.send(EngineCommand::SetVisible(true)));
    report
}

/// Both engines go through `steps` and agree; no step ends the renderer.
fn walk(name: &str, handler: fn(&common::Req) -> Resp, steps: &[Step]) -> Vec<Vec<String>> {
    let (thread_server, process_server) = (Server::start(handler), Server::start(handler));
    let thread = run(false, &thread_server, steps);
    let process = run(true, &process_server, steps);
    for (i, (a, b)) in thread.iter().zip(&process).enumerate() {
        assert_eq!(
            a, b,
            "{name}: step {i} ({:?}) differs; thread engine left, process right",
            steps[i].act
        );
        assert!(
            !b.iter().any(|l| l.starts_with("Crashed")),
            "{name}: step {i} ({:?}) ended the renderer: {b:#?}",
            steps[i].act
        );
    }
    process
}

fn link(top: u32, href: &str, text: &str) -> String {
    format!(
        "<a href=\"{href}\" style=\"position:absolute;left:0;top:{top}px;width:300px;height:40px\">{text}</a>"
    )
}

const STYLE: &str = "<style>body{margin:0;font:16px Ahem}</style>";

fn page(title: &str, body: &str) -> Resp {
    Resp::html(&format!(
        "<!DOCTYPE html><title>{title}</title>{STYLE}{body}"
    ))
}

fn site(req: &common::Req) -> Resp {
    match req.path.as_str() {
        "/" | "/a" => page(
            "A",
            &(link(0, "/b", "b")
                + &link(50, "/redirect", "r")
                + &link(100, "mailto:someone@example.com", "mail")
                + &link(150, "ftp://example.com/file", "ftp")
                + &link(200, "ws://example.com/", "ws")
                + &link(250, "javascript:void(0)", "js")
                + &link(300, "blob:https://example.com/uuid", "blob")
                + &link(350, "/download", "download")
                + &link(400, "/nothing", "204")
                + &link(450, "/missing", "404")),
        ),
        "/b" => page(
            "B",
            &(link(0, "/a", "a")
                + "<script>history.pushState({n:1},'','/b/one');\
                   history.pushState({n:2},'','/b/two');history.replaceState({n:3},'','/b/three');</script>"),
        ),
        "/redirect" => Resp::redirect(302, "/redirected"),
        "/redirected" => Resp::redirect(301, "/b"),
        "/download" => Resp::new(200, "application/octet-stream", "bytes")
            .header("Content-Disposition", "attachment; filename=x.bin"),
        "/nothing" => Resp::new(204, "text/plain", ""),
        _ => Resp::not_found(),
    }
}

#[test]
fn typing_addresses_clicking_links_and_stepping_through_the_history() {
    walk(
        "links and history",
        site,
        &[
            typed("http://$/a"),
            click(10.0, 10.0),      // /b, which pushes and replaces state
            quiet(step(Act::Back)), // within /b's entries
            quiet(step(Act::Back)),
            step(Act::Back), // and to /a
            step(Act::Forward),
            quiet(step(Act::Forward)),
            step(Act::Reload),
            typed("http://$/a"),
            click(10.0, 60.0), // a redirect chain
            typed("$/a"),      // a typed address without a scheme
        ],
    );
}

#[test]
fn links_the_browser_cannot_open_show_their_error_page_and_the_tab_lives() {
    walk(
        "unsupported links",
        site,
        &[
            typed("http://$/a"),
            click(10.0, 110.0), // mailto:
            step(Act::Back),
            click(10.0, 160.0), // ftp:
            step(Act::Back),
            click(10.0, 210.0), // ws:
            step(Act::Back),
            quiet(click(10.0, 260.0)), // javascript:
            click(10.0, 310.0),        // blob: of another origin
            step(Act::Back),
            step(Act::Forward),
            step(Act::Reload),
        ],
    );
}

#[test]
fn downloads_204s_and_error_pages_leave_the_document_in_the_bar() {
    walk(
        "downloads and errors",
        site,
        &[
            typed("http://$/a"),
            click(10.0, 360.0), // a download: not supported yet, an error page
            step(Act::Reload),
            step(Act::Back),
            quiet(click(10.0, 410.0)), // 204: nothing happens
            click(10.0, 460.0),        // 404
            step(Act::Reload),         // "Try again"
            step(Act::Back),
            step(Act::Forward),
            typed("http://$/missing-too"),
            step(Act::Reload),
        ],
    );
}

fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
fn a_site_that_is_down_shows_its_error_page_and_try_again_works() {
    // The typed address is not the server's: nothing listens there.
    let steps = |input: &'static str| {
        [
            typed("http://$/a"),
            typed(input),
            step(Act::Reload),
            step(Act::Back),
            step(Act::Forward),
        ]
    };
    let port = closed_port();
    let input: &'static str = Box::leak(format!("http://127.0.0.1:{port}/x").into_boxed_str());
    walk("a site that is down", site, &steps(input));
}

#[test]
fn local_pages_open_when_typed_and_link_to_one_another() {
    let dir: PathBuf = std::env::temp_dir().join(format!("ferrite-flows-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = common::png(4, 4);
    std::fs::write(dir.join("pic.png"), png).unwrap();
    std::fs::write(
        dir.join("one.html"),
        format!(
            "<!DOCTYPE html><title>one</title>{STYLE}<img src=pic.png>{}",
            link(50, "two.html", "two")
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("two.html"),
        format!(
            "<!DOCTYPE html><title>two</title>{STYLE}{}",
            link(0, "one.html", "one")
        ),
    )
    .unwrap();
    let one: &'static str =
        Box::leak(format!("file://{}/one.html", dir.display()).into_boxed_str());
    let data: &'static str = "data:text/html,<title>d</title><a href=\"data:text/html,two\" \
        style=\"position:absolute;top:0;width:300px;height:40px\">x</a>";
    walk(
        "local pages",
        site,
        &[
            typed(one),
            click(10.0, 60.0), // two.html
            click(10.0, 10.0), // one.html
            step(Act::Back),
            step(Act::Back),
            step(Act::Forward),
            step(Act::Reload),
            typed("http://$/a"),
            step(Act::Back), // from a web page back to a local one
            step(Act::Forward),
            step(Act::Back),
            typed(data),
            click(10.0, 10.0),
            step(Act::Back),
            typed("about:blank"),
            step(Act::Back),
            step(Act::Reload),
            typed("ferrite://compat"),
            step(Act::Reload),
            typed("http://$/a"),
            step(Act::Back), // to the internal page
            step(Act::Back),
        ],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pages_that_navigate_while_they_load_or_unload_and_encoding_restarts() {
    fn handler(req: &common::Req) -> Resp {
        match req.path.as_str() {
            "/a" => page("A", "a"),
            "/bounce" => page("bounce", "<script>location.replace('/a')</script>"),
            "/assign" => page(
                "assign",
                "<script>addEventListener('load',()=>{location.href='/a'})</script>",
            ),
            "/unload" => page(
                "unload",
                "<script>addEventListener('unload',()=>{location.href='/b'});\
                 addEventListener('pagehide',()=>{location.href='/b'})</script>",
            ),
            "/b" => page("B", "b"),
            // The declaration comes after the first 1,024 bytes: the page
            // is parsed again with the encoding it names (the same URL is
            // committed twice).
            "/latin" => Resp::new(
                200,
                "text/html",
                [
                    b"<!DOCTYPE html><title>l</title>".to_vec(),
                    vec![b' '; 1500],
                    b"<meta charset=windows-1252><body>caf\xe9".to_vec(),
                ]
                .concat(),
            ),
            "/sjis" => Resp::new(
                200,
                "text/html",
                [
                    b"<!DOCTYPE html><title>s</title>".to_vec(),
                    vec![b' '; 1500],
                    b"<meta charset=shift_jis><p>\x82\xa0".to_vec(),
                ]
                .concat(),
            ),
            _ => Resp::not_found(),
        }
    }
    let report = walk(
        "pages that navigate",
        handler,
        &[
            typed("http://$/bounce"),
            typed("http://$/assign"),
            typed("http://$/unload"),
            typed("http://$/a"), // the unload handler tries to leave
            step(Act::Back),
            typed("http://$/latin"),
            typed("http://$/sjis"),
            step(Act::Back),
            step(Act::Forward),
        ],
    );
    // The encoding restart is the engine's own: the page is parsed again
    // and commits once, so that the bar sees one document.
    for step in [5, 6] {
        let commits = report[step]
            .iter()
            .filter(|l| l.starts_with("Committed"))
            .count();
        assert_eq!(commits, 1, "{:#?}", report[step]);
    }
}

#[test]
fn back_works_through_hundreds_of_push_states() {
    fn handler(req: &common::Req) -> Resp {
        match req.path.as_str() {
            "/push" => page(
                "push",
                "<script>for(var i=0;i<300;i++)history.pushState(i,'','/push/'+i);\
                 for(var j=0;j<300;j++)history.replaceState(j,'','/replace/'+j);\
                 document.title='done'</script>",
            ),
            "/other" => page("other", "o"),
            p if p.starts_with("/push/") || p.starts_with("/replace/") => page(p, p),
            _ => Resp::not_found(),
        }
    }
    let mut steps = vec![typed("http://$/push"), typed("http://$/other")];
    // To the document, and then step by step through what the page pushed
    // (the throttle of the engine decides how many entries there are).
    steps.push(step(Act::Back));
    steps.extend((0..60).map(|_| step(Act::Back)));
    steps.push(step(Act::Forward));
    walk("many push states", handler, &steps);
}

#[test]
fn a_tab_that_showed_a_thousand_documents_goes_back_through_them() {
    // Over the pipes only: the policy's memory of what the tab showed is
    // bounded, and what a user can go back to must stay inside it.
    let sink = FakeSink::new();
    let tab = start(true, &sink);
    for i in 0..1_100u32 {
        let marker = format!("page{i}");
        assert!(tab.send(EngineCommand::Navigate {
            input: format!("data:text/html,<title>{marker}</title>{marker}"),
        }));
        sink.wait_for(&marker, |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if *t == marker))
        });
        if i % 100 == 0 {
            sink.clear();
        }
    }
    for back in 1..=20u32 {
        let marker = format!("page{}", 1_099 - back);
        sink.clear();
        assert!(tab.send(EngineCommand::GoBack));
        sink.wait_for(&marker, |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if *t == marker))
        });
        assert!(
            !sink
                .events()
                .iter()
                .any(|e| matches!(e, EngineEvent::Crashed { .. })),
            "{marker}"
        );
    }
}

/// The panic trigger is process-wide: the tests that set it take turns.
static PANIC: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn titled(sink: &FakeSink, title: &str) -> Vec<EngineEvent> {
    sink.wait_for(title, |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == title))
    })
}

#[test]
fn a_page_that_panics_shows_the_crash_page_and_the_tab_goes_on() {
    // Process-wide, but only for URLs with this in them.
    let _lock = PANIC.lock().unwrap_or_else(|e| e.into_inner());
    ferrite_engine::testing::set_panic_trigger(Some("panic-me"));
    let server = Server::start(|req| match req.path.as_str() {
        "/a" => page("A", "a"),
        "/panic-me" => page("panics", "x"),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let tab = start(true, &sink);
    let go = |input: String| {
        assert!(tab.send(EngineCommand::Navigate { input }));
    };
    go(server.url("/a"));
    titled(&sink, "A");
    sink.clear();
    go(server.url("/panic-me"));
    sink.wait_for("the crash", |e| {
        e.iter().any(|e| matches!(e, EngineEvent::Crashed { .. }))
    });
    settle(&sink, Duration::from_millis(300));
    // The renderer recovered with its crash page: the panic is the
    // engine's own, and the policy did not end the renderer.
    let lines = normalized(&sink.events(), &format!("http://{}", server.addr));
    assert!(
        lines.iter().all(|l| !l.contains("must not do")),
        "{lines:#?}"
    );
    // Try again, then another page: the tab lives.
    sink.clear();
    assert!(tab.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    settle(&sink, Duration::from_millis(500));
    assert!(
        !sink.events().iter().any(
            |e| matches!(e, EngineEvent::Crashed { reason } if reason.contains("must not do"))
        ),
        "{:?}",
        summarize(&sink.events())
    );
    sink.clear();
    go(server.url("/a"));
    titled(&sink, "A");
    ferrite_engine::testing::set_panic_trigger(None);
}

#[test]
fn cookies_of_a_page_follow_it_to_the_url_push_state_gave_it() {
    // C5 (review): `document.cookie` of a page that moved with `pushState`
    // is that of the URL it shows.
    let server = Server::start(|req| match req.path.as_str() {
        "/app/" => page(
            "start",
            "<script>document.cookie='app=1; path=/app';document.cookie='top=1; path=/';\
             history.pushState(null,'','/app/settings');\
             document.title='in:'+document.cookie;\
             document.cookie='set=2; path=/app';\
             history.pushState(null,'','/elsewhere');\
             document.title+=' out:'+document.cookie;</script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let tab = start(true, &sink);
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/app/")
    }));
    sink.wait_finished();
    let titles = sink.titles();
    let last = titles.last().cloned().unwrap_or_default();
    // Inside /app both cookies, and the one set from there; outside only
    // the one for /.
    assert!(
        last.contains("in:app=1; top=1") || last.contains("in:top=1; app=1"),
        "{last}"
    );
    assert!(last.contains("out:top=1"), "{last}");
    assert!(
        !last.contains("out:top=1; app") && !last.contains("out:app"),
        "{last}"
    );
    assert!(
        !sink
            .events()
            .iter()
            .any(|e| matches!(e, EngineEvent::Crashed { .. }))
    );
}

#[test]
fn a_nearly_full_area_of_cjk_text_is_overwritten_and_thousands_of_writes_are_not_throttled() {
    let server = Server::start(|req| match req.path.as_str() {
        "/cjk" => page(
            "start",
            "<script>try{var big='\\u6f22'.repeat(3000000);localStorage.setItem('k',big);\
             localStorage.setItem('k',big+'x');document.title='cjk '+localStorage.getItem('k').length;\
             }catch(e){document.title='cjk failed '+e}</script>",
        ),
        "/many" => page(
            "start",
            "<script>var t=Date.now();for(var i=0;i<25000;i++)localStorage.setItem('k'+(i%50),'v'+i);\
             document.title='many '+localStorage.length+' '+localStorage.getItem('k49')</script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let tab = start(true, &sink);
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/cjk")
    }));
    sink.wait_for_within(Duration::from_secs(60), "the CJK write", |e| {
        e.iter().any(|e| {
            matches!(e, EngineEvent::TitleChanged(t) if t.starts_with("cjk") || t.starts_with("Error"))
        })
    });
    assert_eq!(
        sink.titles().last().map(String::as_str),
        Some("cjk 3000001")
    );
    assert!(
        !sink
            .events()
            .iter()
            .any(|e| matches!(e, EngineEvent::Crashed { .. })),
        "{:?}",
        sink.events()
            .iter()
            .filter(|e| matches!(e, EngineEvent::Crashed { .. }))
            .collect::<Vec<_>>()
    );
    sink.clear();
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/many")
    }));
    let start_time = Instant::now();
    sink.wait_for_within(Duration::from_secs(60), "25,000 writes", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t.starts_with("many")))
    });
    // At the old cost of a write (one event and one notice, 1.1 tokens at
    // 2,000 a second after a burst of 4,000) 25,000 writes took 10 s and
    // more; now a call is a tenth of an event and the engine's own pace.
    assert!(
        start_time.elapsed() < Duration::from_secs(5),
        "25,000 writes took {:?}",
        start_time.elapsed()
    );
    assert_eq!(
        sink.titles().last().map(String::as_str),
        Some("many 51 v24999")
    );
}

#[test]
fn a_crash_page_in_the_process_differs_from_the_threads_by_one_committed() {
    // The engine commits its crash page without telling the UI (the thread
    // engine's bar keeps the last document); the browser tells the UI of
    // every commit it accepts, so over the pipe the UI is told of the crash
    // page's document as well (`Internal`, so no lock). Both show `Crashed`.
    let _lock = PANIC.lock().unwrap_or_else(|e| e.into_inner());
    ferrite_engine::testing::set_panic_trigger(Some("panic-me-too"));
    let steps = [typed("http://$/a"), typed("http://$/panic-me-too")];
    let handler = |req: &common::Req| match req.path.as_str() {
        "/a" => page("A", "a"),
        "/panic-me-too" => page("panics", "x"),
        _ => Resp::not_found(),
    };
    let (ts, ps) = (Server::start(handler), Server::start(handler));
    let thread = run(false, &ts, &steps);
    let process = run(true, &ps, &steps);
    ferrite_engine::testing::set_panic_trigger(None);
    assert_eq!(thread[0], process[0]);
    assert!(thread[1].iter().any(|l| l.starts_with("Crashed")));
    assert!(process[1].iter().any(|l| l.starts_with("Crashed")));
    // The one difference: after `Crashed` the process UI is told that the
    // tab is at the document it recovered with (the one before, with the
    // lock the browser saw for it). The crash overlay stays.
    assert_eq!(process[1].len(), thread[1].len() + 1, "{process:#?}");
    assert_eq!(
        process[1].last().map(String::as_str),
        Some("Committed $/a Insecure")
    );
}
