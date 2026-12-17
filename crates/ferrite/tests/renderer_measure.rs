//! What a process per tab costs: time from spawn to the first frame, memory
//! of an idle tab (browser and renderer), the latency of a frame after input
//! on a long page against the same engine in a thread of the browser, and
//! the CPU an idle tab uses.
//!
//! Prints a report and asserts nothing. Run it in release, on a quiet
//! machine, with the flag (without it the test skips, so `cargo test` stays
//! fast and does not depend on the machine's load):
//!
//! `cargo test --release -p ferrite --test renderer_measure -- --measure`
//!
//! (`--measure startup`, `--measure memory` or `--measure latency` run one
//! part.)
//!
//! Own `main` (`harness = false`): the browser's side needs the platform's
//! text system, which macOS creates on the main thread only. Unix only
//! (`ps`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use ferrite_compositor::gpui_backend::GpuiTextSystem;
    use ferrite_engine::messages::{InputEvent, Modifiers};
    use ferrite_engine::{
        EngineCommand, EngineConfig, EngineEvent, EventSink, ProcessConfig, ProcessLimits,
        RendererCommand, TabId, WebStorage, spawn_tab, spawn_tab_process,
    };
    use ferrite_gfx::{CompatLog, Point, Size, TextMeasurer};
    use ferrite_net::{NetConfig, NetService, Url};
    use ferrite_script::BoaEngine;

    const WAIT: Duration = Duration::from_secs(60);
    const VIEWPORT: Size = Size {
        width: 1280.0,
        height: 800.0,
    };

    /// What one tab said, with the time of each frame.
    struct Sink {
        state: Mutex<State>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct State {
        frames: Vec<(Instant, f32, usize)>,
        loaded: Option<Instant>,
    }

    impl Sink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            })
        }

        fn frames(&self) -> usize {
            self.lock().frames.len()
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Wait for `f` to hold of the state.
        fn wait(&self, timeout: Duration, f: impl Fn(&State) -> bool) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.lock();
            while !f(&state) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                state = self
                    .changed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            true
        }
    }

    impl EventSink for Sink {
        fn send(&self, _tab: TabId, event: EngineEvent) {
            let now = Instant::now();
            let mut state = self.lock();
            match event {
                EngineEvent::Frame(f) => {
                    state
                        .frames
                        .push((now, f.scroll.y, f.display_list.items.len()))
                }
                EngineEvent::LoadFinished => state.loaded = Some(now),
                EngineEvent::Crashed { reason } => panic!("a tab crashed: {reason}"),
                _ => return,
            }
            drop(state);
            self.changed.notify_all();
        }
    }

    // ----- the two engines, behind one interface -----

    trait Engine {
        fn send(&self, command: EngineCommand);
        fn pid(&self) -> Option<u32>;
    }

    struct InProcess(ferrite_engine::TabHandle);
    struct OwnProcess(ferrite_engine::ProcessTab);

    impl Engine for InProcess {
        fn send(&self, command: EngineCommand) {
            assert!(self.0.send(command));
        }

        fn pid(&self) -> Option<u32> {
            None
        }
    }

    impl Engine for OwnProcess {
        fn send(&self, command: EngineCommand) {
            assert!(self.0.send(command));
        }

        fn pid(&self) -> Option<u32> {
            self.0.pid()
        }
    }

    struct Setup {
        text: Arc<GpuiTextSystem>,
        net: Arc<NetService>,
        exe: String,
    }

    impl Setup {
        fn thread(&self, id: u64, url: &str, sink: &Arc<Sink>) -> Box<dyn Engine> {
            let config = EngineConfig {
                net: self.net.clone(),
                text: self.text.clone(),
                search_url: "https://search.example/?q=%s".into(),
                viewport: VIEWPORT,
                device_pixel_ratio: 2.0,
                compat: CompatLog::new(),
                script: Some(Arc::new(BoaEngine)),
                storage: WebStorage::in_memory(),
            };
            Box::new(InProcess(
                spawn_tab(TabId(id), config, Some(url.into()), sink.clone()).unwrap(),
            ))
        }

        fn process(&self, id: u64, url: &str, sink: &Arc<Sink>) -> Box<dyn Engine> {
            let text: Arc<dyn TextMeasurer> = self.text.clone();
            let config = ProcessConfig {
                command: RendererCommand::new(&self.exe).arg("--renderer"),
                net: self.net.clone(),
                text,
                search_url: "https://search.example/?q=%s".into(),
                compat: CompatLog::new(),
                storage: WebStorage::in_memory(),
                scripting: true,
                limits: ProcessLimits::default(),
            };
            Box::new(OwnProcess(
                spawn_tab_process(
                    TabId(id),
                    &config,
                    VIEWPORT,
                    2.0,
                    Some(url.into()),
                    sink.clone(),
                )
                .unwrap(),
            ))
        }
    }

    // ----- the operating system's numbers -----

    fn ps(field: &str, pid: u32) -> String {
        let out = Command::new("ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn rss_mb(pid: u32) -> f64 {
        ps("rss", pid).parse::<f64>().unwrap_or(0.0) / 1024.0
    }

    /// What macOS charges the process for (`footprint`: dirty and swapped
    /// memory, without the shared libraries' clean pages that `rss` counts).
    fn footprint_mb(pid: u32) -> f64 {
        let out = Command::new("footprint")
            .args(["-p", &pid.to_string()])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(line) = text.lines().find(|l| l.contains("Footprint:")) else {
            return 0.0;
        };
        let mut words = line
            .split("Footprint:")
            .nth(1)
            .unwrap_or("")
            .split_whitespace();
        let number: f64 = words.next().and_then(|n| n.parse().ok()).unwrap_or(0.0);
        match words.next() {
            Some("KB") => number / 1024.0,
            Some("GB") => number * 1024.0,
            Some("B") => number / (1024.0 * 1024.0),
            _ => number,
        }
    }

    /// CPU seconds (user and system) the process has used.
    fn cpu_seconds(pid: u32) -> f64 {
        // "H:MM:SS.hh" or "M:SS.hh".
        ps("time", pid).split(':').fold(0.0, |total, part| {
            total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
        })
    }

    fn median(values: &mut [f64]) -> f64 {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    }

    fn percentile(values: &mut [f64], p: f64) -> f64 {
        values.sort_by(f64::total_cmp);
        values[((values.len() - 1) as f64 * p).round() as usize]
    }

    fn summary(values: &mut [f64]) -> String {
        format!(
            "median {:.1} ms, p95 {:.1} ms, max {:.1} ms (n = {})",
            median(values),
            percentile(values, 0.95),
            percentile(values, 1.0),
            values.len()
        )
    }

    // ----- the pages -----

    fn write_pages(dir: &Path) -> (String, String) {
        std::fs::create_dir_all(dir).unwrap();
        let small = dir.join("small.html");
        std::fs::write(
            &small,
            "<!doctype html><meta charset=utf-8><title>small</title>\
             <style>body{font:16px sans-serif;margin:24px}</style>\
             <h1>A small page</h1><p>Some text, a <a href=#>link</a> and a list.</p>\
             <ul><li>one<li>two<li>three</ul>",
        )
        .unwrap();
        // 600 sections of about 130 px: 80,000 px of cards with text, borders,
        // radii and a hover style.
        let mut long = String::from(
            "<!doctype html><meta charset=utf-8><title>long</title>\
             <style>body{font:15px/1.4 sans-serif;margin:0;background:#f6f7f9}\
             h2{margin:0;padding:10px 16px;background:#243b53;color:#fff;font-size:16px}\
             .row{display:flex;gap:12px;padding:12px 16px}\
             .card{flex:1;border:1px solid #cbd2d9;border-radius:8px;padding:10px;background:#fff;height:70px}\
             .card:hover{background:#ffe8a3;border-color:#c99a2e}</style>",
        );
        // A scroller of its own, over the left edge: the one scroll that
        // crosses the process boundary (the window scrolls the root itself).
        long.push_str("<div style='position:fixed;left:0;top:0;width:250px;height:400px;overflow:auto;background:#fff;z-index:5'>");
        for i in 0..400 {
            long.push_str(&format!(
                "<p>Line {i} of the nested scroller, with text</p>"
            ));
        }
        long.push_str("</div>");
        for i in 0..600 {
            long.push_str(&format!(
                "<section><h2>Section {i}</h2><div class=row>\
                 <div class=card>Card {i}a: some text that wraps over a few lines of the card</div>\
                 <div class=card>Card {i}b: more text, <b>bold</b> and <i>italic</i> words in it</div>\
                 <div class=card>Card {i}c: the third card of the row has text as well</div>\
                 </div></section>"
            ));
        }
        let long_path = dir.join("long.html");
        std::fs::write(&long_path, long).unwrap();
        let url = |p: &Path| String::from(Url::from_file_path(p).unwrap());
        (url(&small), url(&long_path))
    }

    // ----- the measurements -----

    /// Wait until the page is loaded and has painted, and quiet for `quiet`.
    fn settled(sink: &Sink, quiet: Duration) {
        assert!(sink.wait(WAIT, |s| s.loaded.is_some() && !s.frames.is_empty()));
        loop {
            let before = sink.frames();
            std::thread::sleep(quiet);
            if sink.frames() == before {
                return;
            }
        }
    }

    fn startup(setup: &Setup, small: &str) {
        println!("\n## Spawn to first frame (small page, 1280x800 at 2x, release)");
        for (name, own) in [("in-process thread", false), ("renderer process", true)] {
            let mut first = Vec::new();
            let mut loaded = Vec::new();
            for i in 0..8 {
                let sink = Sink::new();
                let started = Instant::now();
                let tab = if own {
                    setup.process(100 + i, small, &sink)
                } else {
                    setup.thread(100 + i, small, &sink)
                };
                assert!(sink.wait(WAIT, |s| !s.frames.is_empty() && s.loaded.is_some()));
                let state = sink.lock();
                first.push((state.frames[0].0 - started).as_secs_f64() * 1000.0);
                loaded.push((state.loaded.unwrap() - started).as_secs_f64() * 1000.0);
                drop(state);
                drop(tab);
                // A dropped tab goes in the background; let it.
                std::thread::sleep(Duration::from_millis(300));
            }
            let cold = first.remove(0);
            let cold_loaded = loaded.remove(0);
            println!(
                "{name}: first frame {}; load finished {}; the very first run: {cold:.1} ms / {cold_loaded:.1} ms",
                summary(&mut first),
                summary(&mut loaded)
            );
        }
    }

    fn memory_and_idle(setup: &Setup, small: &str) {
        println!("\n## Idle tabs: memory and CPU (8 tabs of the small page)");
        let me = std::process::id();
        for (name, own) in [("in-process threads", false), ("renderer processes", true)] {
            let before = rss_mb(me);
            let before_footprint = footprint_mb(me);
            let sinks: Vec<_> = (0..8).map(|_| Sink::new()).collect();
            let tabs: Vec<_> = sinks
                .iter()
                .enumerate()
                .map(|(i, sink)| {
                    if own {
                        setup.process(200 + i as u64, small, sink)
                    } else {
                        setup.thread(200 + i as u64, small, sink)
                    }
                })
                .collect();
            for sink in &sinks {
                settled(sink, Duration::from_millis(500));
            }
            std::thread::sleep(Duration::from_secs(3));
            let after = rss_mb(me);
            let after_footprint = footprint_mb(me);
            let pids: Vec<u32> = tabs.iter().filter_map(|t| t.pid()).collect();
            let renderers: Vec<f64> = pids.iter().map(|p| rss_mb(*p)).collect();
            println!(
                "{name}: browser process {before:.0} MB -> {after:.0} MB with 8 tabs (+{:.1} MB per tab)",
                (after - before) / 8.0
            );
            println!(
                "  browser process footprint {before_footprint:.0} MB -> {after_footprint:.0} MB (+{:.1} MB per tab)",
                (after_footprint - before_footprint) / 8.0
            );
            if own {
                let footprints: Vec<f64> = pids.iter().map(|p| footprint_mb(*p)).collect();
                println!(
                    "  renderer footprints (MB): {}; mean {:.1}",
                    footprints
                        .iter()
                        .map(|r| format!("{r:.1}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    footprints.iter().sum::<f64>() / footprints.len() as f64
                );
                println!(
                    "  renderer resident sizes (MB): {}; mean {:.1}",
                    renderers
                        .iter()
                        .map(|r| format!("{r:.1}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    renderers.iter().sum::<f64>() / renderers.len() as f64
                );
            }
            // CPU over 20 quiet seconds.
            let cpu_before: Vec<f64> = pids.iter().map(|p| cpu_seconds(*p)).collect();
            let me_before = cpu_seconds(me);
            std::thread::sleep(Duration::from_secs(20));
            let me_used = cpu_seconds(me) - me_before;
            let used: Vec<f64> = pids
                .iter()
                .zip(&cpu_before)
                .map(|(p, b)| cpu_seconds(*p) - b)
                .collect();
            println!(
                "  CPU over 20 s idle: browser process {:.3} s ({:.2} %); renderers {}",
                me_used,
                me_used / 20.0 * 100.0,
                if used.is_empty() {
                    "none".to_owned()
                } else {
                    format!(
                        "{:.2} s in all ({:.3} % of a core each on average)",
                        used.iter().sum::<f64>(),
                        used.iter().sum::<f64>() / used.len() as f64 / 20.0 * 100.0
                    )
                }
            );
            drop(tabs);
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn latency(setup: &Setup, long: &str) {
        println!("\n## Frame latency on a long page (600 sections, 80,000 px)");
        for (name, own) in [("in-process thread", false), ("renderer process", true)] {
            let sink = Sink::new();
            let started = Instant::now();
            let tab = if own {
                setup.process(300, long, &sink)
            } else {
                setup.thread(300, long, &sink)
            };
            settled(&sink, Duration::from_millis(800));
            println!(
                "{name}: load to the last frame {:.0} ms; the frame has {} display items",
                started.elapsed().as_secs_f64() * 1000.0 - 800.0,
                sink.lock().frames.last().map_or(0, |f| f.2)
            );
            // Hover over one card, then another: each change makes a frame.
            let mut hover = Vec::new();
            for i in 0..100 {
                let before = sink.frames();
                let x = if i % 2 == 0 { 300.0 } else { 700.0 };
                let sent = Instant::now();
                tab.send(EngineCommand::Input(InputEvent::MouseMove {
                    position: Point::new(x, 90.0),
                    modifiers: Modifiers::default(),
                }));
                if sink.wait(Duration::from_secs(2), |s| s.frames.len() > before) {
                    hover.push((sink.lock().frames[before].0 - sent).as_secs_f64() * 1000.0);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            println!("  hover to frame: {}", summary(&mut hover));
            // The wheel over a scroller of the page (a nested one is scrolled
            // by the engine, the root by the window).
            let mut wheel = Vec::new();
            for _ in 0..100 {
                let before = sink.frames();
                let sent = Instant::now();
                tab.send(EngineCommand::Input(InputEvent::Wheel {
                    position: Point::new(100.0, 100.0),
                    delta: Point::new(0.0, 40.0),
                    modifiers: Modifiers::default(),
                }));
                if sink.wait(Duration::from_millis(250), |s| s.frames.len() > before) {
                    wheel.push((sink.lock().frames[before].0 - sent).as_secs_f64() * 1000.0);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            if wheel.is_empty() {
                println!("  wheel over a nested scroller to frame: no frames");
            } else {
                println!(
                    "  wheel over a nested scroller to frame: {}",
                    summary(&mut wheel)
                );
            }
            // Scroll in steps of 40 px, as the UI does while the user flings.
            let mut scrolled = Vec::new();
            let mut frames_at_all = 0;
            for step in 1..=200 {
                let y = step as f32 * 40.0;
                let before = sink.frames();
                let sent = Instant::now();
                tab.send(EngineCommand::ScrollTo(Point::new(0.0, y)));
                if sink.wait(Duration::from_millis(100), |s| s.frames.len() > before) {
                    frames_at_all += 1;
                    scrolled.push((sink.lock().frames[before].0 - sent).as_secs_f64() * 1000.0);
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            if scrolled.is_empty() {
                println!("  scroll to frame: no scroll step produced a frame");
            } else {
                println!(
                    "  scroll to frame: {} ({frames_at_all} of 200 steps made a frame)",
                    summary(&mut scrolled)
                );
            }
            drop(tab);
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn main() -> std::process::ExitCode {
        if !std::env::args().any(|a| a == "--measure") {
            eprintln!(
                "renderer_measure: skipped (cargo test --release -p ferrite --test \
                 renderer_measure -- --measure)"
            );
            return std::process::ExitCode::SUCCESS;
        }
        let platform = gpui_platform::current_platform(true);
        let setup = Setup {
            text: Arc::new(GpuiTextSystem::new(platform.text_system())),
            net: NetService::new(NetConfig::default()).unwrap(),
            exe: env!("CARGO_BIN_EXE_ferrite").to_owned(),
        };
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("renderer-measure");
        let (small, long) = write_pages(&dir);
        println!(
            "# Process-per-tab measurements ({}, {} cores)",
            if cfg!(debug_assertions) {
                "DEBUG BUILD: not meaningful"
            } else {
                "release"
            },
            std::thread::available_parallelism().map_or(0, usize::from)
        );
        // `--measure startup`, `memory` or `latency` run one part.
        let part = std::env::args().skip_while(|a| a != "--measure").nth(1);
        let wanted = |name: &str| part.as_deref().is_none_or(|p| p == name);
        if wanted("startup") {
            startup(&setup, &small);
        }
        if wanted("memory") {
            memory_and_idle(&setup, &small);
        }
        if wanted("latency") {
            // Alternating, so that the machine's mood does not favour one.
            for _ in 0..2 {
                latency(&setup, &long);
            }
        }
        drop(platform);
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::main()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("renderer_measure: skipped (uses `ps`)");
}
