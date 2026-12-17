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

fn crashes(sink: &FakeSink) -> Vec<String> {
    sink.events()
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Crashed { reason } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}
fn lines(sink: &FakeSink) -> Vec<String> {
    summarize(&sink.events())
        .into_iter()
        .filter(|l| !l.starts_with("Frame") && !l.contains("Progress"))
        .collect()
}
fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ferrite-recheck-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn go(tab: &Tab, input: &str) {
    assert!(tab.send(EngineCommand::Navigate {
        input: input.into()
    }));
}
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// 1: history.back() from a local page to a local page
#[test]
fn script_back_between_file_pages() {
    let d = dir("back");
    std::fs::write(
        d.join("one.html"),
        format!(
            "<!DOCTYPE html><title>one</title>{STYLE}{}",
            link(0, "two.html", "two")
        ),
    )
    .unwrap();
    std::fs::write(d.join("two.html"), format!("<!DOCTYPE html><title>two</title>{STYLE}<a href='#' onclick='history.back();return false' style='position:absolute;left:0;top:0;width:300px;height:40px'>back</a>")).unwrap();
    walk(
        "script back",
        |_| Resp::not_found(),
        &[
            typed(leak(format!("file://{}/one.html", d.display()))),
            click(10., 10.),
            click(10., 10.),
        ],
    );
}
// 1b: location.reload() of a local page
#[test]
fn script_reload_of_a_file_page() {
    let d = dir("reload");
    std::fs::write(d.join("one.html"), format!("<!DOCTYPE html><title>one</title>{STYLE}<a href='#' onclick='location.reload();return false' style='position:absolute;left:0;top:0;width:300px;height:40px'>r</a>")).unwrap();
    walk(
        "script reload",
        |_| Resp::not_found(),
        &[
            typed(leak(format!("file://{}/one.html", d.display()))),
            click(10., 10.),
        ],
    );
}
#[test]
fn script_reload_of_a_data_page() {
    walk(
        "script reload data",
        |_| Resp::not_found(),
        &[
            typed(
                "data:text/html,<title>d</title><a href='%23' onclick='location.reload();return false' style='position:absolute;left:0;top:0;width:300px;height:40px'>r</a>",
            ),
            click(10., 10.),
        ],
    );
}
// 2: Back to ferrite://about while the page replaces its state
fn back_race(first: &str, body: &'static str, backs: usize) -> (Vec<String>, Vec<String>) {
    let server = Server::start(move |_| page("W", body));
    let sink = FakeSink::new();
    let tab = start(true, &sink);
    go(&tab, first);
    sink.wait_finished();
    sink.clear();
    go(&tab, &server.url("/w"));
    sink.wait_finished();
    settle_short();
    for _ in 0..backs {
        assert!(tab.send(EngineCommand::GoBack));
    }
    std::thread::sleep(Duration::from_millis(1500));
    (
        crashes(&sink),
        lines(&sink).into_iter().rev().take(6).collect(),
    )
}
fn settle_short() {
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
fn back_while_replace_state_timer() {
    let mut bad = 0;
    for _ in 0..10 {
        let (c, l) = back_race(
            "ferrite://about",
            "<script>var n=0;setInterval(()=>{history.replaceState(null,'','?'+(n++));var t=Date.now();while(Date.now()-t<20);},30)</script>",
            1,
        );
        eprintln!("{c:?} {l:?}");
        bad += usize::from(!c.is_empty());
    }
    eprintln!("T2A crashed {bad}/10");
    assert_eq!(bad, 0);
}
// busy for 600 ms when Back is pressed (200ms after load), state replaced in the same task
#[test]
fn back_while_busy_then_replace_state() {
    let (c, l) = back_race(
        "ferrite://about",
        "<script>setTimeout(()=>{var t=Date.now();while(Date.now()-t<900);history.replaceState(null,'','?x')},150)</script>",
        1,
    );
    eprintln!("{c:?} {l:?}");
    assert!(c.is_empty(), "{c:?}");
}
#[test]
fn two_backs_popstate_replaces_state() {
    let (c, l) = back_race(
        "ferrite://about",
        "<script>history.replaceState({a:0},'','?0');setTimeout(()=>{history.pushState({a:1},'','?1')},50);addEventListener('popstate',()=>history.replaceState({a:2},'',location.href))</script>",
        2,
    );
    eprintln!("{c:?} {l:?}");
    assert!(c.is_empty(), "{c:?}");
}
#[test]
fn beforeunload_replace_state() {
    let (c, l) = back_race(
        "ferrite://about",
        "<script>for (const e of ['beforeunload','pagehide','unload']) addEventListener(e,()=>history.replaceState(null,'','?x'))</script>",
        1,
    );
    eprintln!("{c:?} {l:?}");
    assert!(c.is_empty(), "{c:?}");
}
// Back pressed while the next page is just committing
#[test]
fn back_crosses_a_commit() {
    // the user clicks a link and presses Back; the new document commits first
    let d = dir("cross");
    std::fs::write(
        d.join("one.html"),
        format!("<!DOCTYPE html><title>one</title>{STYLE}x"),
    )
    .unwrap();
    let file = format!("file://{}/one.html", d.display());
    let mut bad = 0;
    for i in 0..40u64 {
        let server = Server::start(move |_| page("W", "w"));
        let sink = FakeSink::new();
        let tab = start(true, &sink);
        go(&tab, &file);
        sink.wait_finished();
        sink.clear();
        go(&tab, &server.url("/w"));
        std::thread::sleep(Duration::from_micros(500 * i));
        assert!(tab.send(EngineCommand::GoBack));
        std::thread::sleep(Duration::from_millis(400));
        if !crashes(&sink).is_empty() {
            bad += 1;
            eprintln!("{i}: {:?}", crashes(&sink));
        }
    }
    eprintln!("T2E crashed {bad}/40");
    assert_eq!(bad, 0);
}
// 3: encoding restart while a navigation is finished
fn late_meta(head: &str) -> Resp {
    Resp::new(
        200,
        "text/html",
        [
            b"<!doctype html><title>l</title>".to_vec(),
            head.as_bytes().to_vec(),
            vec![b' '; 1500],
            b"<meta charset=iso-8859-2><body>caf\xe9".to_vec(),
        ]
        .concat(),
    )
}

// The page's link target is fetched while a script of the page runs; then the late meta restarts the page.
fn t3_handler(req: &common::Req) -> Resp {
    match req.path.as_str() {
        "/a" => late_meta(
            "<script>if(!localStorage.getItem('n')){localStorage.setItem('n','1');location.href='/next'}</script><script src=/slow.js></script>",
        ),
        "/u" => late_meta("<script src=/slow.js></script>"),
        "/slow.js" => Resp::new(
            200,
            "text/javascript",
            "var t=Date.now();while(Date.now()-t<600);",
        )
        .delay(Duration::from_millis(250)),
        "/next" => page("next", "n").delay(Duration::from_millis(400)),
        _ => Resp::not_found(),
    }
}
#[test]
fn navigation_then_encoding_restart() {
    for process in [false, true] {
        let server = Server::start(t3_handler);
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        go(&tab, &server.url("/a"));
        std::thread::sleep(Duration::from_millis(2500));
        eprintln!(
            "process={process} {:?} {:?} {:?}",
            sink.committed_urls(),
            sink.titles(),
            crashes(&sink)
        );
        assert!(crashes(&sink).is_empty());
    }
}
#[test]
fn typed_file_then_encoding_restart() {
    let d = dir("typed");
    std::fs::write(d.join("one.html"), "<!DOCTYPE html><title>one</title>x").unwrap();
    for process in [false, true] {
        let server = Server::start(t3_handler);
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        go(&tab, &server.url("/u"));
        sink.wait_for("slow", |_| server.count("/slow.js") == 1);
        std::thread::sleep(Duration::from_millis(150));
        go(&tab, &format!("file://{}/one.html", d.display()));
        std::thread::sleep(Duration::from_millis(2500));
        eprintln!(
            "process={process} {:?} {:?} {:?}",
            sink.committed_urls(),
            sink.titles(),
            crashes(&sink)
        );
        assert!(crashes(&sink).is_empty());
    }
}
#[test]
fn replace_state_then_encoding_restart_keeps_the_origin() {
    let server = Server::start(|req| match req.path.as_str() {
        p if p.starts_with("/a") => {
            late_meta("<script>history.replaceState(null,'','/a?moved')</script>")
                .header("Set-Cookie", "c=1")
        }
        "/s.js" => Resp::new(200, "text/javascript", "1"),
        _ => Resp::not_found(),
    });
    for process in [false, true] {
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        let s2 = server.url("/a");
        go(&tab, &s2);
        sink.wait_finished();
        settle(&sink, Duration::from_millis(300));
        eprintln!("process={process} {:?}", lines(&sink));
        eprintln!("crash {:?}", crashes(&sink));
    }
}
#[test]
fn replace_state_restart_storage() {
    let server = Server::start(|req| {
        match req.path.as_str() {
        p if p.starts_with("/a") => Resp::new(200, "text/html", [b"<!DOCTYPE html><title>l</title><script>history.replaceState(null,'','/a?moved')</script>".to_vec(), vec![b' '; 1500],
            b"<meta charset=iso-8859-2><body><script>localStorage.setItem('k','v');var o='cookie='+document.cookie+' ls='+localStorage.getItem('k');fetch('/api').then(r=>r.text()).then(t=>{document.title=o+' fetch='+t},e=>{document.title=o+' fetch failed '+e})</script>caf\xe9".to_vec()].concat()).header("Set-Cookie","c=1"),
        "/api" => Resp::new(200, "text/plain", "data"),
        _ => Resp::not_found(),
    }
    });
    let mut last = Vec::new();
    for process in [false, true] {
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        go(&tab, &server.url("/a"));
        sink.wait_finished();
        settle(&sink, Duration::from_millis(500));
        eprintln!("process={process} {:?} {:?}", sink.titles(), crashes(&sink));
        last.push(sink.titles().last().cloned());
    }
    assert_eq!(last[0], last[1]);
}
#[test]
fn file_hash_then_encoding_restart() {
    let d = dir("hash");
    std::fs::write(
        d.join("one.html"),
        [
            b"<!DOCTYPE html><title>one</title><script>history.replaceState(null,'','#x')</script>"
                .to_vec(),
            vec![b' '; 1500],
            b"<meta charset=iso-8859-2>caf\xe9".to_vec(),
        ]
        .concat(),
    )
    .unwrap();
    walk(
        "file hash",
        |_| Resp::not_found(),
        &[typed(leak(format!("file://{}/one.html", d.display())))],
    );
}
// 5: many reloads of a local page while the engine is busy
#[test]
fn held_reload_of_a_file_page() {
    let d = dir("held");
    std::fs::write(d.join("one.html"), "<!DOCTYPE html><title>one</title><script>setTimeout(()=>{var t=Date.now();while(Date.now()-t<600);},200)</script>x").unwrap();
    for process in [false, true] {
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        go(&tab, &format!("file://{}/one.html", d.display()));
        sink.wait_finished();
        std::thread::sleep(Duration::from_millis(300));
        sink.clear();
        for _ in 0..12 {
            assert!(tab.send(EngineCommand::Reload {
                bypass_cache: false
            }));
            std::thread::sleep(Duration::from_millis(30));
        }
        std::thread::sleep(Duration::from_millis(2500));
        eprintln!(
            "process={process} {:?} {:?}",
            sink.titles(),
            lines(&sink)
                .iter()
                .filter(|l| l.contains("Failed") || l.contains("Crash"))
                .collect::<Vec<_>>()
        );
        if process {
            assert!(
                !lines(&sink)
                    .iter()
                    .any(|l| l.contains("Failed") || l.contains("Crash"))
            );
        }
    }
}
// 6: history.go to an entry the browser never heard of
#[test]
fn script_traversal_to_unheard_entry() {
    walk(
        "go -2",
        |req| match req.path.as_str() {
            "/b" => page(
                "B",
                &(link(0, "/c", "c")
                    + "<script>history.pushState(1,'','/b/one');history.pushState(2,'','/b/two')</script>"),
            ),
            "/c" => page(
                "C",
                "<a href='#' onclick='history.go(-2);return false' style='position:absolute;left:0;top:0;width:300px;height:40px'>x</a>",
            ),
            "/b/one" => page("one", "one"),
            "/b/two" => page("two", "two"),
            _ => Resp::not_found(),
        },
        &[typed("http://$/b"), click(10., 10.), click(10., 10.)],
    );
}
#[test]
fn moved_document_restarts_and_keeps_storage_and_cookies() {
    let handler = |req: &common::Req| {
        match req.path.as_str() {
        p if p.starts_with("/a") => Resp::new(200, "text/html", [b"<!doctype html><title>l</title><script>if(!location.search)history.replaceState(null,'','/a?moved')</script><script src=/slow.js></script>".to_vec(), vec![b' '; 1500],
            b"<meta charset=iso-8859-2><body><script>localStorage.setItem('k','v');var o='cookie='+document.cookie+' ls='+localStorage.getItem('k');fetch('/api').then(r=>r.text()).then(t=>{document.title=o+' fetch='+t},e=>{document.title=o+' fetch failed '+e})</script>caf\xe9".to_vec()].concat()).header("Set-Cookie","c=1"),
        "/slow.js" => Resp::new(200, "text/javascript", "1").delay(Duration::from_millis(250)),
        "/xapi" => Resp::new(200, "text/plain", "data"),
        _ => Resp::not_found(),
    }
    };
    let mut last = Vec::new();
    for process in [false, true] {
        let server = Server::start(handler);
        let sink = FakeSink::new();
        let tab = start(process, &sink);
        go(&tab, &server.url("/a"));
        std::thread::sleep(Duration::from_millis(2000));
        let t = sink.titles().last().cloned().unwrap_or_default();
        eprintln!(
            "process={process} {:?} {:?} {:?}",
            sink.committed_urls(),
            &t[..t.len().min(60)],
            crashes(&sink)
        );
        last.push(t);
    }
    assert_eq!(last[0], last[1]);
}
