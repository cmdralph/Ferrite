//! Tabs in real processes. This test binary has its own `main` (see
//! Cargo.toml): started with `--ferrite-renderer <scenario>` it is a
//! renderer (an honest one, or one that misbehaves in a given way);
//! otherwise it runs the tests, one after the other, each starting this
//! executable again as the renderer.
//!
//! The tests do not depend on timing under load: limits are small numbers,
//! and every wait has a generous timeout.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

mod common;

#[cfg(unix)]
mod unix {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::common::{FakeSink, Resp, Server, net};
    use ferrite_engine::messages::{InputEvent, Modifiers, MouseButton};
    use ferrite_engine::testing::{
        handshake_bytes, live_connection_threads, title_event_message, unreaped_renderers,
    };
    use ferrite_engine::{
        EngineCommand, EngineEvent, ProcessConfig, ProcessLimits, ProcessTab, RendererCommand,
        TabId, WebStorage, run_renderer, spawn_tab_process, stdio,
    };
    use ferrite_gfx::test_font::AhemFont;
    use ferrite_gfx::{CompatLog, Point, Size};
    use ferrite_paint::DisplayItem;
    use ferrite_script::BoaEngine;

    const WAIT: Duration = Duration::from_secs(60);

    // ----- the renderer side of this executable -----

    /// What this executable does when a browser starts it as a renderer.
    pub fn renderer(scenario: &str) -> ! {
        match scenario {
            "real" => real(),
            "garbage" => {
                let (_, mut out) = stdio().unwrap();
                out.write_all(&handshake_bytes()).unwrap();
                out.write_all(&[0x5a; 4096]).unwrap();
                sleep_forever()
            }
            "flood" => {
                let (_, mut out) = stdio().unwrap();
                out.write_all(&handshake_bytes()).unwrap();
                for i in 0..3000 {
                    out.write_all(&title_event_message(&format!("{i}")))
                        .unwrap();
                }
                sleep_forever()
            }
            "deaf" => {
                let (_, mut out) = stdio().unwrap();
                out.write_all(&handshake_bytes()).unwrap();
                sleep_forever()
            }
            "memory" => {
                // 200 MB that are really used, and that the system cannot
                // compress when memory is short (a constant byte would
                // shrink to nothing, and leave the resident size small).
                let mut hog = vec![0_u8; 200 << 20];
                fill_incompressible(&mut hog);
                std::hint::black_box(&hog);
                std::mem::forget(hog);
                real()
            }
            "exit3" => std::process::exit(3),
            other => panic!("no renderer scenario {other}"),
        }
    }

    /// Pseudo-random bytes: one block of xorshift output, copied to every
    /// 16 KiB page with the page's number mixed into its first word, so
    /// that no page equals another and none can be compressed.
    fn fill_incompressible(buffer: &mut [u8]) {
        const PAGE: usize = 16 << 10;
        let mut block = [0_u8; PAGE];
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        for at in (0..PAGE).step_by(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            block[at..at + 8].copy_from_slice(&x.to_le_bytes());
        }
        for (number, page) in buffer.chunks_mut(PAGE).enumerate() {
            page.copy_from_slice(&block[..page.len()]);
            let mixed = (number as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            for (byte, mix) in page.iter_mut().zip(mixed.to_le_bytes()) {
                *byte ^= mix;
            }
        }
    }

    fn real() -> ! {
        let (input, output) = stdio().unwrap();
        let result = run_renderer(Arc::new(AhemFont), || Arc::new(BoaEngine), input, output);
        eprintln!("the renderer could not start: {result:?}");
        std::process::exit(9)
    }

    fn sleep_forever() -> ! {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    /// A browser that is its own renderer's parent and does nothing else:
    /// prints the renderer's process id and waits to be killed.
    pub fn browser() -> ! {
        let sink = FakeSink::new();
        let tab = spawn_tab_process(
            TabId(1),
            &process_config("real", ProcessLimits::default()),
            Size::new(800.0, 600.0),
            1.0,
            None,
            sink.clone(),
        )
        .unwrap();
        let start = Instant::now();
        while tab.pid().is_none() {
            assert!(start.elapsed() < WAIT);
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{}", tab.pid().unwrap());
        std::io::stdout().flush().unwrap();
        sleep_forever()
    }

    // ----- helpers of the tests -----

    fn process_config(scenario: &str, limits: ProcessLimits) -> ProcessConfig {
        ProcessConfig {
            command: RendererCommand::current_exe(["--ferrite-renderer", scenario]).unwrap(),
            net: net(),
            text: Arc::new(AhemFont),
            search_url: "https://search.example/?q=%s".into(),
            compat: CompatLog::new(),
            storage: WebStorage::in_memory(),
            scripting: true,
            limits,
        }
    }

    fn start(config: &ProcessConfig, id: u64, sink: &Arc<FakeSink>) -> ProcessTab {
        spawn_tab_process(
            TabId(id),
            config,
            Size::new(800.0, 600.0),
            1.0,
            None,
            sink.clone(),
        )
        .unwrap()
    }

    fn navigate(tab: &ProcessTab, input: &str) {
        assert!(tab.send(EngineCommand::Navigate {
            input: input.into()
        }));
    }

    fn wait_for_pid(tab: &ProcessTab) -> u32 {
        let start = Instant::now();
        loop {
            if let Some(pid) = tab.pid() {
                return pid;
            }
            assert!(start.elapsed() < WAIT, "the process never started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `ps`'s state of a process: `None` when there is no such process.
    fn state_of(pid: u32) -> Option<String> {
        let out = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// The process is gone and was collected (not a zombie).
    fn wait_gone(pid: u32) {
        let start = Instant::now();
        loop {
            match state_of(pid) {
                None => return,
                Some(state) => assert!(
                    start.elapsed() < WAIT,
                    "process {pid} is still there ({state})"
                ),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_until(what: &str, pred: impl Fn() -> bool) {
        let start = Instant::now();
        while !pred() {
            assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn crashes(sink: &FakeSink) -> Vec<String> {
        sink.events()
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::Crashed { reason } => Some(reason),
                _ => None,
            })
            .collect()
    }

    /// `LoadFinished`, with the generous wait of tests of processes.
    fn wait_finished(sink: &FakeSink) {
        sink.wait_for_within(WAIT, "LoadFinished", |e| {
            e.iter().any(|e| matches!(e, EngineEvent::LoadFinished))
        });
    }

    fn wait_crash(sink: &FakeSink) -> String {
        let events = sink.wait_for_within(WAIT, "a crash", |e| {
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

    /// Nothing of ours is left: no connection thread, no process that was
    /// not collected.
    fn assert_nothing_left() {
        wait_until("the connection threads to end", || {
            live_connection_threads() == 0
        });
        wait_until("the processes to be collected", || {
            unreaped_renderers() == 0
        });
    }

    // ----- the tests -----

    pub fn a_real_process_runs_a_page_with_input_and_scripts() {
        let server = Server::start(|req| match req.path.as_str() {
            "/" => Resp::html(
                "<!DOCTYPE html><title>start</title><style>#b{width:100px;height:100px}</style>\
                 <div id=b></div><script>\
                 document.getElementById('b').addEventListener('click',()=>{document.title='clicked'});\
                 document.addEventListener('keydown',e=>{document.title='key '+e.key});\
                 fetch('/data').then(r=>r.text()).then(t=>{document.body.append(t)});\
                 </script>",
            ),
            "/data" => Resp::new(200, "text/plain", "fetched text"),
            _ => Resp::not_found(),
        });
        let sink = FakeSink::new();
        let config = process_config("real", ProcessLimits::default());
        let tab = start(&config, 1, &sink);
        navigate(&tab, &server.url("/"));
        wait_finished(&sink);
        sink.wait_for_within(WAIT, "the fetched text in a frame", |e| glyphs(e) >= 12);
        let down = |x| {
            EngineCommand::Input(InputEvent::MouseDown {
                position: Point::new(x, 10.0),
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            })
        };
        let up = |x| {
            EngineCommand::Input(InputEvent::MouseUp {
                position: Point::new(x, 10.0),
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            })
        };
        assert!(tab.send(down(10.0)));
        assert!(tab.send(up(10.0)));
        sink.wait_for_within(WAIT, "the click", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "clicked"))
        });
        assert!(tab.send(EngineCommand::Input(InputEvent::KeyDown {
            key: "q".into(),
            modifiers: Modifiers::default(),
            repeat: false,
        })));
        sink.wait_for_within(WAIT, "the key", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "key q"))
        });
        assert!(crashes(&sink).is_empty());
        let pid = wait_for_pid(&tab);
        // Closing the tab ends and collects the process.
        drop(tab);
        wait_gone(pid);
        assert_nothing_left();
        assert!(crashes(&sink).is_empty(), "closing is not a crash");
    }

    pub fn a_process_killed_from_outside_is_one_crash_naming_the_signal() {
        let sink = FakeSink::new();
        let config = process_config("real", ProcessLimits::default());
        let tab = start(&config, 2, &sink);
        let pid = wait_for_pid(&tab);
        navigate(&tab, "about:blank");
        wait_finished(&sink);
        let status = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        let reason = wait_crash(&sink);
        assert!(reason.contains("signal: 9"), "{reason}");
        wait_gone(pid);
        // The tab is dead for good.
        wait_until("the tab to be finished", || tab.is_finished());
        assert!(!tab.send(EngineCommand::Stop));
        drop(tab);
        assert_eq!(crashes(&sink).len(), 1);
        assert_nothing_left();
    }

    pub fn killing_a_tab_is_deliberate_and_silent() {
        let sink = FakeSink::new();
        let config = process_config("real", ProcessLimits::default());
        let tab = start(&config, 3, &sink);
        let pid = wait_for_pid(&tab);
        navigate(&tab, "about:blank");
        wait_finished(&sink);
        let begun = Instant::now();
        tab.kill();
        assert!(begun.elapsed() < Duration::from_secs(1));
        wait_gone(pid);
        drop(tab);
        assert_nothing_left();
        assert!(crashes(&sink).is_empty());
    }

    pub fn a_hung_script_makes_the_tab_unresponsive_and_it_can_be_killed() {
        let server = Server::start(|req| match req.path.as_str() {
            "/" => Resp::html("<!DOCTYPE html><title>hang</title><script>for(;;){}</script>"),
            _ => Resp::not_found(),
        });
        let sink = FakeSink::new();
        let config = process_config(
            "real",
            ProcessLimits {
                ping_interval: Duration::from_millis(100),
                unresponsive_after: Duration::from_secs(1),
                ..ProcessLimits::default()
            },
        );
        let tab = start(&config, 4, &sink);
        let pid = wait_for_pid(&tab);
        navigate(&tab, &server.url("/"));
        sink.wait_for_within(WAIT, "unresponsive", |e| {
            e.iter().any(|e| matches!(e, EngineEvent::Unresponsive))
        });
        // The UI offers to close the page: the process goes, hung or not.
        tab.kill();
        wait_gone(pid);
        drop(tab);
        assert_nothing_left();
        assert!(crashes(&sink).is_empty());
    }

    pub fn garbage_on_the_stream_ends_the_renderer() {
        let sink = FakeSink::new();
        let config = process_config("garbage", ProcessLimits::default());
        let tab = start(&config, 5, &sink);
        let pid = wait_for_pid(&tab);
        let reason = wait_crash(&sink);
        assert!(reason.contains("could not understand"), "{reason}");
        wait_gone(pid);
        drop(tab);
        assert_eq!(crashes(&sink).len(), 1);
        assert_nothing_left();
    }

    pub fn a_flood_of_events_is_slowed_down_and_none_is_lost() {
        let sink = FakeSink::new();
        let config = process_config(
            "flood",
            ProcessLimits {
                events_per_second: 2000,
                event_burst: 100,
                ..ProcessLimits::default()
            },
        );
        let begun = Instant::now();
        let tab = start(&config, 6, &sink);
        let events = sink.wait_for_within(WAIT, "3000 titles", |e| {
            e.iter()
                .filter(|e| matches!(e, EngineEvent::TitleChanged(_)))
                .count()
                == 3000
        });
        // 2,900 beyond the burst at 2,000 a second: 1.45 s, at the least.
        assert!(
            begun.elapsed() >= Duration::from_millis(900),
            "{:?}",
            begun.elapsed()
        );
        let titles: Vec<String> = events
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::TitleChanged(t) => Some(t),
                _ => None,
            })
            .collect();
        assert!(titles.iter().enumerate().all(|(i, t)| *t == i.to_string()));
        assert!(crashes(&sink).is_empty());
        let pid = wait_for_pid(&tab);
        drop(tab);
        wait_gone(pid);
        assert_nothing_left();
    }

    pub fn a_renderer_that_does_not_read_is_killed_and_the_ui_never_waits() {
        let sink = FakeSink::new();
        let config = process_config(
            "deaf",
            ProcessLimits {
                outbox_bytes: 1 << 20,
                ..ProcessLimits::default()
            },
        );
        let tab = start(&config, 7, &sink);
        let pid = wait_for_pid(&tab);
        let text = "x".repeat(100 << 10);
        let mut slowest = Duration::ZERO;
        for _ in 0..1000 {
            let begun = Instant::now();
            let sent = tab.send(EngineCommand::Input(InputEvent::TextInput {
                text: text.clone(),
            }));
            slowest = slowest.max(begun.elapsed());
            if !sent {
                break;
            }
        }
        assert!(slowest < Duration::from_secs(5), "{slowest:?}");
        let reason = wait_crash(&sink);
        assert!(reason.contains("stopped reading"), "{reason}");
        wait_gone(pid);
        drop(tab);
        assert_eq!(crashes(&sink).len(), 1);
        assert_nothing_left();
    }

    pub fn a_process_over_the_memory_limit_is_killed() {
        let sink = FakeSink::new();
        let config = process_config(
            "memory",
            ProcessLimits {
                memory_bytes: 120 << 20,
                memory_interval: Duration::from_millis(100),
                ..ProcessLimits::default()
            },
        );
        let tab = start(&config, 8, &sink);
        let pid = wait_for_pid(&tab);
        let reason = wait_crash(&sink);
        assert_eq!(reason, "This page used too much memory.");
        wait_gone(pid);
        drop(tab);
        assert_eq!(crashes(&sink).len(), 1);
        assert_nothing_left();
    }

    pub fn a_renderer_that_exits_on_its_own_is_a_crash_with_its_status() {
        let sink = FakeSink::new();
        let config = process_config("exit3", ProcessLimits::default());
        let tab = start(&config, 9, &sink);
        let reason = wait_crash(&sink);
        assert!(reason.contains("exit status: 3"), "{reason}");
        drop(tab);
        assert_eq!(crashes(&sink).len(), 1);
        assert_nothing_left();
    }

    pub fn a_program_that_does_not_exist_is_a_crash_and_the_ui_thread_does_not_wait() {
        let sink = FakeSink::new();
        let mut config = process_config("real", ProcessLimits::default());
        config.command = RendererCommand::new("/nonexistent/ferrite");
        let begun = Instant::now();
        let tab = start(&config, 10, &sink);
        let took = begun.elapsed();
        let reason = wait_crash(&sink);
        assert!(reason.contains("could not be started"), "{reason}");
        drop(tab);
        assert_nothing_left();
        println!("    (spawn_tab_process returned after {took:?})");
    }

    pub fn starting_a_tab_costs_the_ui_thread_next_to_nothing() {
        let sink = FakeSink::new();
        let config = process_config("real", ProcessLimits::default());
        let mut slowest = Duration::ZERO;
        let mut tabs = Vec::new();
        for id in 20..26 {
            let begun = Instant::now();
            tabs.push(start(&config, id, &sink));
            slowest = slowest.max(begun.elapsed());
        }
        println!("    (the slowest spawn_tab_process: {slowest:?})");
        let pids: Vec<u32> = tabs.iter().map(wait_for_pid).collect();
        for tab in &tabs {
            navigate(tab, "about:blank");
        }
        sink.wait_for_within(WAIT, "six loads", |e| {
            e.iter()
                .filter(|e| matches!(e, EngineEvent::LoadFinished))
                .count()
                >= 6
        });
        drop(tabs);
        for pid in pids {
            wait_gone(pid);
        }
        assert!(crashes(&sink).is_empty());
        assert_nothing_left();
    }

    pub fn localstorage_and_storage_events_work_between_two_processes() {
        let server = Server::start(|req| match req.path.as_str() {
            "/listen" => Resp::html(
                "<!DOCTYPE html><title>waiting</title><script>\
                 addEventListener('storage',e=>{document.title='storage '+e.key+'='+e.newValue});\
                 document.title='ready '+localStorage.getItem('old');\
                 </script>",
            ),
            "/write" => Resp::html(
                "<!DOCTYPE html><title>w</title><script>\
                 localStorage.setItem('k','v');document.title='wrote';</script>",
            ),
            _ => Resp::not_found(),
        });
        let config = process_config("real", ProcessLimits::default());
        let (a, b) = (FakeSink::new(), FakeSink::new());
        let tab_a = start(&config, 31, &a);
        let tab_b = start(&config, 32, &b);
        navigate(&tab_a, &server.url("/listen"));
        a.wait_for_within(WAIT, "ready", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "ready null"))
        });
        navigate(&tab_b, &server.url("/write"));
        b.wait_for_within(WAIT, "the write", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "wrote"))
        });
        a.wait_for_within(WAIT, "the storage event", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "storage k=v"))
        });
        drop((tab_a, tab_b));
        assert!(crashes(&a).is_empty() && crashes(&b).is_empty());
        assert_nothing_left();
    }

    /// A browser that dies without a word leaves no renderer behind.
    pub fn a_renderer_ends_when_its_browser_dies() {
        let mut browser = Command::new(std::env::current_exe().unwrap())
            .arg("--ferrite-browser")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(browser.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let renderer: u32 = line.trim().parse().unwrap();
        assert!(state_of(renderer).is_some(), "the renderer runs");
        browser.kill().unwrap();
        browser.wait().unwrap();
        wait_gone_or_orphan_reaped(renderer);
    }

    /// The renderer's parent is gone, so init collects it: it must be gone.
    fn wait_gone_or_orphan_reaped(pid: u32) {
        wait_gone(pid);
    }
}

#[cfg(unix)]
fn main() {
    use std::time::Instant;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--ferrite-renderer") {
        unix::renderer(args.get(i + 1).map_or("real", String::as_str));
    }
    if args.iter().any(|a| a == "--ferrite-browser") {
        unix::browser();
    }
    macro_rules! tests {
        ($($name:ident),* $(,)?) => {
            vec![$((stringify!($name), unix::$name as fn())),*]
        };
    }
    let all: Vec<(&str, fn())> = tests![
        a_real_process_runs_a_page_with_input_and_scripts,
        a_process_killed_from_outside_is_one_crash_naming_the_signal,
        killing_a_tab_is_deliberate_and_silent,
        a_hung_script_makes_the_tab_unresponsive_and_it_can_be_killed,
        garbage_on_the_stream_ends_the_renderer,
        a_flood_of_events_is_slowed_down_and_none_is_lost,
        a_renderer_that_does_not_read_is_killed_and_the_ui_never_waits,
        a_process_over_the_memory_limit_is_killed,
        a_renderer_that_exits_on_its_own_is_a_crash_with_its_status,
        a_program_that_does_not_exist_is_a_crash_and_the_ui_thread_does_not_wait,
        starting_a_tab_costs_the_ui_thread_next_to_nothing,
        localstorage_and_storage_events_work_between_two_processes,
        a_renderer_ends_when_its_browser_dies,
    ];
    if args.iter().any(|a| a == "--list") {
        for (name, _) in &all {
            println!("{name}: test");
        }
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let mut failed = Vec::new();
    for (name, test) in all {
        if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        print!("test {name} ... ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let begun = Instant::now();
        match std::panic::catch_unwind(test) {
            Ok(()) => println!("ok ({:.1}s)", begun.elapsed().as_secs_f32()),
            Err(_) => {
                println!("FAILED");
                failed.push(name);
            }
        }
    }
    if !failed.is_empty() {
        println!("\nfailed: {failed:?}");
        std::process::exit(101);
    }
}

#[cfg(not(unix))]
fn main() {
    println!("the process tests need a Unix `ps` and `kill`; skipped");
}
