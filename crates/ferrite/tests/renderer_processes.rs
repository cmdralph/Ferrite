//! Tabs in processes of the real executable (`CARGO_BIN_EXE_ferrite
//! --renderer`), without a window: what one tab can do to the browser and to
//! the other tabs, and what a tab's text looks like after the trip.
//!
//! This test has its own `main` (`harness = false`): the browser's side needs
//! the platform's text system, and macOS creates its platform on the main
//! thread only. Started with `--browser`, the executable is a browser that
//! does nothing but own one tab (to be killed by the test that checks that a
//! dead browser leaves no renderer behind). The cases run one after the
//! other, each with tabs of its own; the machine can be busy, so limits are
//! small numbers and every wait has a generous timeout.
//!
//! macOS and Linux only (the cases use `kill`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
mod unix {
    use std::fmt::Write as _;
    use std::io::{BufRead, BufReader, Write};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use ferrite::headless::{frame_params, load_page};
    use ferrite_compositor::gpui_backend::GpuiTextSystem;
    use ferrite_compositor::software;
    use ferrite_engine::testing::{handshake_bytes, live_connection_threads, unreaped_renderers};
    use ferrite_engine::{
        EngineCommand, EngineEvent, EventSink, Frame, ProcessConfig, ProcessLimits, ProcessTab,
        RendererCommand, TabId, WebStorage, spawn_tab_process,
    };
    use ferrite_gfx::{CompatLog, GlyphRasterizer, Rect, Size, TextMeasurer};
    use ferrite_net::{NetConfig, NetService, Url};

    type Case = fn(&Env) -> Result<(), String>;

    const WAIT: Duration = Duration::from_secs(90);
    const RENDERER: &str = env!("CARGO_BIN_EXE_ferrite");

    // ----- what the cases share -----

    struct Env {
        text: Arc<GpuiTextSystem>,
        net: Arc<NetService>,
        dir: PathBuf,
    }

    impl Env {
        fn config(&self, limits: ProcessLimits, scripting: bool) -> ProcessConfig {
            ProcessConfig {
                command: RendererCommand::new(RENDERER).arg("--renderer"),
                net: self.net.clone(),
                text: self.text.clone(),
                search_url: "https://search.example/?q=%s".into(),
                compat: CompatLog::new(),
                storage: WebStorage::in_memory(),
                scripting,
                limits,
            }
        }

        /// Write a page and return its `file:` URL.
        fn page(&self, name: &str, html: &str) -> String {
            let path = self.dir.join(name);
            std::fs::write(&path, html).unwrap();
            Url::from_file_path(&path).unwrap().into()
        }
    }

    /// Small limits: a tab that stops answering is noticed in a second and a
    /// half, and its memory is looked at five times a second.
    fn quick() -> ProcessLimits {
        ProcessLimits {
            ping_interval: Duration::from_millis(200),
            unresponsive_after: Duration::from_millis(1500),
            shutdown_grace: Duration::from_secs(1),
            memory_interval: Duration::from_millis(200),
            ..ProcessLimits::default()
        }
    }

    /// Everything one tab said.
    struct Sink {
        events: Mutex<Vec<EngineEvent>>,
        changed: Condvar,
    }

    impl Sink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
                changed: Condvar::new(),
            })
        }

        fn mark(&self) -> usize {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
        }

        /// The first event from `from` on that `f` takes, and the index after
        /// it.
        fn wait<T>(
            &self,
            from: usize,
            what: &str,
            f: impl FnMut(&EngineEvent) -> Option<T>,
        ) -> Result<(T, usize), String> {
            self.wait_for(from, WAIT, what, f)
        }

        fn wait_for<T>(
            &self,
            from: usize,
            timeout: Duration,
            what: &str,
            mut f: impl FnMut(&EngineEvent) -> Option<T>,
        ) -> Result<(T, usize), String> {
            let deadline = Instant::now() + timeout;
            let mut index = from;
            let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                while index < events.len() {
                    index += 1;
                    if let Some(found) = f(&events[index - 1]) {
                        return Ok((found, index));
                    }
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    let seen: Vec<String> =
                        events[from.min(events.len())..].iter().map(kind).collect();
                    return Err(format!(
                        "timed out after {timeout:?} waiting for {what}; saw {seen:?}"
                    ));
                }
                events = self
                    .changed
                    .wait_timeout(events, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }

        /// Whether an event `f` takes arrives in the next `within`.
        fn happens(
            &self,
            from: usize,
            within: Duration,
            f: impl FnMut(&EngineEvent) -> bool,
        ) -> bool {
            let mut f = f;
            self.wait_for(from, within, "", |e| f(e).then_some(()))
                .is_ok()
        }

        fn frames(&self) -> Vec<Frame> {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter_map(|e| match e {
                    EngineEvent::Frame(f) => Some(f.clone()),
                    _ => None,
                })
                .collect()
        }
    }

    fn kind(event: &EngineEvent) -> String {
        match event {
            EngineEvent::Frame(f) => format!("Frame#{}", f.epoch),
            other => {
                let mut text = format!("{other:?}");
                text.truncate(100);
                text
            }
        }
    }

    impl EventSink for Sink {
        fn send(&self, _tab: TabId, event: EngineEvent) {
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event);
            self.changed.notify_all();
        }
    }

    static NEXT_TAB: AtomicU64 = AtomicU64::new(1);

    struct Tab {
        tab: ProcessTab,
        sink: Arc<Sink>,
    }

    fn start(config: &ProcessConfig, initial: Option<&str>) -> Tab {
        let sink = Sink::new();
        let tab = spawn_tab_process(
            TabId(NEXT_TAB.fetch_add(1, Ordering::Relaxed)),
            config,
            Size::new(800.0, 600.0),
            1.0,
            initial.map(str::to_owned),
            sink.clone(),
        )
        .unwrap();
        Tab { tab, sink }
    }

    impl Tab {
        fn title(&self, from: usize, title: &str) -> Result<usize, String> {
            self.sink
                .wait(from, &format!("the title {title:?}"), |e| match e {
                    EngineEvent::TitleChanged(t) if t == title => Some(()),
                    _ => None,
                })
                .map(|(_, i)| i)
        }

        fn pid(&self) -> u32 {
            let started = Instant::now();
            loop {
                if let Some(pid) = self.tab.pid() {
                    return pid;
                }
                assert!(started.elapsed() < WAIT, "the renderer never started");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// The tab loads a new page and says so: its event loop turns.
        fn answers(&self) -> Result<(), String> {
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let title = format!("answer-{}", COUNT.fetch_add(1, Ordering::Relaxed));
            let mark = self.sink.mark();
            if !self.tab.send(EngineCommand::Navigate {
                input: format!("data:text/html,<title>{title}</title><p>hello"),
            }) {
                return Err("the tab does not take commands".into());
            }
            self.title(mark, &title).map(|_| ())
        }

        fn crashed(&self, from: usize) -> Result<String, String> {
            self.sink
                .wait(from, "Crashed", |e| match e {
                    EngineEvent::Crashed { reason } => Some(reason.clone()),
                    _ => None,
                })
                .map(|(reason, _)| reason)
        }
    }

    /// Wait until `f` holds.
    fn until(what: &str, mut f: impl FnMut() -> bool) -> Result<(), String> {
        let started = Instant::now();
        while !f() {
            if started.elapsed() > WAIT {
                return Err(format!("timed out waiting for {what}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn kill_9(pid: u32) {
        let status = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "kill -9 {pid}");
    }

    fn ensure(cond: bool, msg: impl FnOnce() -> String) -> Result<(), String> {
        if cond { Ok(()) } else { Err(msg()) }
    }

    /// A page with a title and nothing else.
    fn plain(env: &Env, name: &str) -> String {
        env.page(
            &format!("{name}.html"),
            &format!("<!doctype html><title>{name}</title><p>{name}"),
        )
    }

    /// Renderers collected: the one process that is left is `left`.
    fn all_reaped(left: usize) -> Result<(), String> {
        until("the renderers to be collected", || {
            unreaped_renderers() <= left
        })
    }

    // ----- the cases -----

    fn kill_9_ends_one_tab_and_the_other_answers(env: &Env) -> Result<(), String> {
        let config = env.config(quick(), true);
        let a = start(&config, Some(&plain(env, "doomed")));
        let b = start(&config, Some(&plain(env, "survivor")));
        a.title(0, "doomed")?;
        b.title(0, "survivor")?;
        let (pid_a, pid_b) = (a.pid(), b.pid());
        ensure(pid_a != pid_b && pid_a != std::process::id(), || {
            format!("one process per tab: {pid_a} {pid_b}")
        })?;
        kill_9(pid_a);
        let reason = a.crashed(0)?;
        ensure(
            reason.contains('9') || reason.to_lowercase().contains("kill"),
            || format!("the reason does not name the signal: {reason:?}"),
        )?;
        b.answers()?;
        ensure(alive(pid_b) && !b.tab.is_finished(), || {
            "the other renderer ended".into()
        })?;
        until("the killed renderer to be collected", || {
            a.tab.is_finished()
        })?;
        drop(a);
        all_reaped(1)?;
        b.answers()
    }

    /// Closing a tab is a grace period for its page, not a kill: a click
    /// handler that is still at work when the tab is closed saves its draft
    /// and sends its beacon. (Before, the renderer was cut off 3 ms after the
    /// close: the draft was lost and the beacon never sent.)
    fn a_closed_tab_still_saves_its_draft_and_sends_its_beacon(env: &Env) -> Result<(), String> {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let beacons = Arc::new(AtomicU64::new(0));
        let counted = beacons.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let counted = counted.clone();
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
                    let head = String::from_utf8_lossy(&head).to_string();
                    let (status, body): (&str, &str) = if head.starts_with("POST /beacon") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        ("204 No Content", "")
                    } else if head.starts_with("GET /write") {
                        (
                            "200 OK",
                            "<!doctype html><title>write</title><p>x<script>\
                             setTimeout(function () {\
                               var end = Date.now() + 300; while (Date.now() < end) {}\
                               localStorage.setItem('draft', 'saved');\
                               fetch('/beacon', {method: 'POST', body: 'bye', keepalive: true});\
                             }, 0)</script>",
                        )
                    } else if head.starts_with("GET /read") {
                        (
                            "200 OK",
                            "<!doctype html><title>read</title><p>x<script>\
                             document.title = 'draft=' + localStorage.getItem('draft')</script>",
                        )
                    } else {
                        ("404 Not Found", "")
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        let config = env.config(quick(), true);
        let writer = start(&config, Some(&format!("http://127.0.0.1:{port}/write")));
        writer.sink.wait(0, "LoadFinished", |e| {
            matches!(e, EngineEvent::LoadFinished).then_some(())
        })?;
        // The handler has begun its 300 ms of work: close the tab.
        std::thread::sleep(Duration::from_millis(50));
        let pid = writer.pid();
        drop(writer);
        until("the beacon", || beacons.load(Ordering::SeqCst) == 1)?;
        until("the renderer to end", || !alive(pid))?;
        // The draft is in the browser's storage.
        let reader = start(&config, Some(&format!("http://127.0.0.1:{port}/read")));
        reader.title(0, "draft=saved")?;
        Ok(())
    }

    fn a_script_that_never_ends_is_unresponsive_then_killed(env: &Env) -> Result<(), String> {
        let config = env.config(quick(), true);
        let hung = env.page(
            "hung.html",
            "<!doctype html><title>hung</title><p>about to hang\
             <script>setTimeout(function () { while (true) {} }, 300)</script>",
        );
        let a = start(&config, Some(&hung));
        let b = start(&config, Some(&plain(env, "fine")));
        a.title(0, "hung")?;
        b.title(0, "fine")?;
        let pid_a = a.pid();
        a.sink.wait(0, "Unresponsive", |e| {
            matches!(e, EngineEvent::Unresponsive).then_some(())
        })?;
        // The other tab, meanwhile, answers.
        b.answers()?;
        ensure(alive(pid_a), || "the hung renderer ended by itself".into())?;
        let mark = a.sink.mark();
        a.tab.kill();
        until("the process to be gone", || !alive(pid_a))?;
        until("the connection to end", || a.tab.is_finished())?;
        // Ended on purpose: the UI hears nothing more of it.
        ensure(
            !a.sink.happens(mark, Duration::from_millis(800), |e| {
                matches!(e, EngineEvent::Crashed { .. })
            }),
            || "a tab that was ended on purpose reported a crash".into(),
        )?;
        ensure(!a.tab.send(EngineCommand::Stop), || {
            "a killed tab takes commands".into()
        })?;
        drop(a);
        all_reaped(1)?;
        b.answers()
    }

    fn a_page_that_fills_memory_is_ended(env: &Env) -> Result<(), String> {
        let limits = ProcessLimits {
            memory_bytes: 160 << 20,
            ..quick()
        };
        let config = env.config(limits, true);
        // 8 M characters a step (a string: arrays are filled element by
        // element and would take minutes), 50 steps at most, some 400 MB in
        // all: a limit that does not work shows as a test that fails and not
        // as a machine that swaps. A renderer with a page loaded is about
        // 65 MB. The text is made of pseudo-random characters, a chunk of
        // 20011 that repeats (no page of memory equals another or can be
        // compressed): when the machine is short of memory, a string of
        // one letter shrinks to nothing in the compressed memory and does
        // not show in the resident size.
        let filler = env.page(
            "filler.html",
            "<!doctype html><title>filler</title><p>filling\
             <script>var keep = [], n = 0, seed = 12345, chunk = '';\
             for (var i = 0; i < 20011; i++) {\
               seed = (seed * 48271) % 2147483647;\
               chunk += String.fromCharCode((seed >> 8) & 255);\
             }\
             var big = chunk.repeat(400);\
             function step() { keep.push(big.slice(n) + n); n++;\
               if (n < 50) setTimeout(step, 5); }\
             setTimeout(step, 300);</script>",
        );
        let a = start(&config, Some(&filler));
        let b = start(&config, Some(&plain(env, "fine")));
        b.title(0, "fine")?;
        let reason = a.crashed(0)?;
        ensure(reason.to_lowercase().contains("memory"), || {
            format!("the reason does not name the memory: {reason:?}")
        })?;
        b.answers()?;
        until("the renderer to be collected", || a.tab.is_finished())?;
        drop(a);
        all_reaped(1)?;
        b.answers()
    }

    fn deep_recursion_is_an_error_the_page_can_catch(env: &Env) -> Result<(), String> {
        let config = env.config(quick(), true);
        let page = env.page(
            "recursion.html",
            "<!doctype html><title>start</title><p>x\
             <script>\
             function f(n) { return f(n + 1) + 1; }\
             var name = 'no error';\
             try { f(0); } catch (e) { name = e.name; }\
             document.title = 'caught ' + name;\
             var d = document.body, levels = 0;\
             try {\
               for (var i = 0; i < 20000; i++) {\
                 var e = document.createElement('div'); d.appendChild(e); d = e; levels++;\
               }\
             } catch (err) { name += ' then ' + err.name; }\
             document.title = 'built ' + name + ' ' + (levels > 100);\
             </script>",
        );
        let a = start(&config, Some(&page));
        let b = start(&config, Some(&plain(env, "fine")));
        b.title(0, "fine")?;
        // A tree as deep as a hostile page can make it either builds or is
        // refused with an error the script catches; the tab goes on.
        let (title, _) = a
            .sink
            .wait(0, "the title after the deep tree", |e| match e {
                EngineEvent::TitleChanged(t) if t.starts_with("built ") => Some(t.clone()),
                _ => None,
            })?;
        eprintln!("      {title}");
        ensure(title.starts_with("built RangeError"), || {
            format!("the recursion was not a RangeError: {title:?}")
        })?;
        a.answers()?;
        // After the recursion and the deep tree, the tab still turns.
        a.answers()?;
        b.answers()
    }

    fn an_endless_regular_expression_is_unresponsive_then_killed(env: &Env) -> Result<(), String> {
        let config = env.config(quick(), true);
        let page = env.page(
            "regex.html",
            "<!doctype html><title>regex</title><p>x\
             <script>setTimeout(function () {\
               /(a+)+$/.test(new Array(60).join('a') + 'b');\
               document.title = 'regex done';\
             }, 300)</script>",
        );
        let a = start(&config, Some(&page));
        let b = start(&config, Some(&plain(env, "fine")));
        a.title(0, "regex")?;
        b.title(0, "fine")?;
        let pid_a = a.pid();
        // Either the engine gives up on the match, or the browser says that
        // the page does not answer; it must not be neither.
        let outcome = a
            .sink
            .wait(0, "the end of the match or Unresponsive", |e| match e {
                EngineEvent::Unresponsive => Some("unresponsive"),
                EngineEvent::TitleChanged(t) if t == "regex done" => Some("done"),
                _ => None,
            })?;
        eprintln!("      the endless regular expression: {}", outcome.0);
        b.answers()?;
        if outcome.0 == "unresponsive" {
            a.tab.kill();
            until("the process to be gone", || !alive(pid_a))?;
        }
        drop(a);
        all_reaped(1)?;
        b.answers()
    }

    /// The browser of `--browser` mode, which starts one tab and prints its
    /// process id.
    fn browser(env: &Env) -> ! {
        let config = env.config(ProcessLimits::default(), true);
        let tab = start(&config, None);
        println!("{}", tab.pid());
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    /// A child that is killed and collected whatever happens to the case.
    struct Reaped(std::process::Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn a_renderer_ends_when_its_browser_dies(_env: &Env) -> Result<(), String> {
        let exe = std::env::current_exe().unwrap();
        let mut browser = Reaped(
            Command::new(exe)
                .arg("--browser")
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(browser.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid: u32 = line
            .trim()
            .parse()
            .map_err(|_| format!("the browser printed {line:?}"))?;
        ensure(alive(pid), || "the renderer is not running".into())?;
        // The browser dies without a chance to say goodbye.
        browser.0.kill().unwrap();
        let _ = browser.0.wait();
        until("the renderer to follow its browser", || !alive(pid))
    }

    fn the_renderer_mode_is_not_for_people(env: &Env) -> Result<(), String> {
        // On a terminal or any other input but a pipe: a plain message.
        let page = plain(env, "stdin");
        let file = std::fs::File::open(Url::parse(&page).unwrap().to_file_path().unwrap()).unwrap();
        for (name, stdin) in [
            ("a null device", Stdio::null()),
            ("a file", Stdio::from(file)),
        ] {
            let out = Command::new(RENDERER)
                .arg("--renderer")
                .stdin(stdin)
                .output()
                .unwrap();
            ensure(out.status.code() == Some(2), || {
                format!("with {name} as input: {:?}", out.status)
            })?;
            ensure(out.stdout.is_empty(), || {
                format!("with {name} as input: wrote to standard output")
            })?;
            let message = String::from_utf8_lossy(&out.stderr);
            ensure(message.contains("not a pipe"), || {
                format!("with {name} as input, the message was {message:?}")
            })?;
        }
        // Not in the help text.
        let help = Command::new(RENDERER).arg("--help").output().unwrap();
        ensure(
            !String::from_utf8_lossy(&help.stdout).contains("--renderer"),
            || "--renderer is in the help text".into(),
        )?;
        // A pipe that closes at once ends it at once, with the handshake
        // and nothing else on standard output.
        let mut child = Command::new(RENDERER)
            .arg("--renderer")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        ensure(out.stdout == handshake_bytes(), || {
            format!("standard output: {:?}", out.stdout)
        })
    }

    // ----- the same page, through a renderer and headless -----

    fn png(width: u32, height: u32, shade: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(shade(x, y)));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    const TEXT_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Rendering</title>\
        <style>\
        body { margin: 8px; font: 16px/1.4 serif; background: #fffdf5; color: #222 }\
        .sans { font-family: sans-serif } .mono { font-family: monospace }\
        .sys { font-family: system-ui } .big { font-size: 28px }\
        .tile { display: inline-block; width: 96px; height: 64px; background: url(tile.png) }\
        </style>\
        <h1>Process rendering</h1>\
        <p>The quick brown fox jumps over the lazy dog. <b>Bold</b> <i>italic</i> \
           <b><i>both</i></b> <code>code</code> <small>small</small></p>\
        <p class=sans>Sans: Hamburgefonstiv 0123456789 \u{2014} ffi fi \u{201c}quotes\u{201d}</p>\
        <p class=mono>Mono: fn main() { println!(\"hi\"); }</p>\
        <p class=sys>System UI: Settings, Preferences</p>\
        <p class=big>Large text: Wxyz</p>\
        <p lang=ja>\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}\u{ff1a}\u{6f22}\u{5b57}\u{3068}\u{3072}\u{3089}\u{304c}\u{306a}</p>\
        <p lang=zh>\u{4e2d}\u{6587}\u{6587}\u{672c}\u{ff1a}\u{7b80}\u{4f53}\u{6c49}\u{5b57}</p>\
        <p lang=ko>\u{d55c}\u{ad6d}\u{c5b4} \u{d14d}\u{c2a4}\u{d2b8}</p>\
        <p dir=rtl lang=ar>\u{627}\u{644}\u{646}\u{635} \u{627}\u{644}\u{639}\u{631}\u{628}\u{64a}: \u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645}</p>\
        <p dir=rtl lang=he>\u{5e2}\u{5d1}\u{5e8}\u{5d9}\u{5ea}: \u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}</p>\
        <p lang=hi>\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940} \u{92a}\u{93e}\u{920}: \u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947} \u{926}\u{941}\u{928}\u{93f}\u{92f}\u{93e}</p>\
        <p lang=th>\u{e20}\u{e32}\u{e29}\u{e32}\u{e44}\u{e17}\u{e22}: \u{e2a}\u{e27}\u{e31}\u{e2a}\u{e14}\u{e35}\u{e0a}\u{e32}\u{e27}\u{e42}\u{e25}\u{e01}</p>\
        <p>Emoji: \u{1f600} \u{1f680} \u{1f980} \u{2764}\u{fe0f} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}</p>\
        <p style=\"font-family: 'Definitely Missing Font', Zapfino, serif\">Named fallbacks, Zapfino or serif</p>\
        <p>Symbols: \u{2211} \u{222b} \u{2260} \u{2248} \u{2713} \u{2717} \u{2602} \u{265e} \u{20ac} \u{00e9}\u{00e8}\u{00ea}</p>\
        <p id=scripted>not scripted</p>\
        <p><img src=photo.png width=120 height=80> <img src=alpha.png width=60 height=60> \
           <span class=tile></span></p>\
        <div style=\"border: 3px dashed #36c; border-radius: 8px; padding: 6px; \
           background: linear-gradient(90deg, #fdd, #ddf)\">A box with a gradient</div>\
        <script>document.getElementById('scripted').textContent = 'scripted: ' + (6 * 7);</script>";

    fn text_through_a_renderer_equals_the_headless_rendering(env: &Env) -> Result<(), String> {
        std::fs::write(
            env.dir.join("photo.png"),
            png(120, 80, |x, y| {
                [(x * 2) as u8, (y * 3) as u8, ((x ^ y) * 3) as u8, 255]
            }),
        )
        .unwrap();
        std::fs::write(
            env.dir.join("alpha.png"),
            png(60, 60, |x, y| {
                [200, 30, 30, if (x / 6 + y / 6) % 2 == 0 { 255 } else { 90 }]
            }),
        )
        .unwrap();
        std::fs::write(
            env.dir.join("tile.png"),
            png(16, 16, |x, y| {
                if (x / 4 + y / 4) % 2 == 0 {
                    [20, 120, 60, 255]
                } else {
                    [240, 240, 120, 255]
                }
            }),
        )
        .unwrap();
        let url = env.page("text.html", TEXT_PAGE);
        let width = 800.0;
        let config = env.config(quick(), true);
        let tab = start(&config, Some(&url));
        tab.title(0, "Rendering")?;
        let (_, loaded) = tab.sink.wait(0, "LoadFinished", |e| {
            matches!(e, EngineEvent::LoadFinished).then_some(())
        })?;
        // Images arrive and decode after the load: quiet for a while.
        let mut seen = loaded;
        while tab
            .sink
            .happens(seen, Duration::from_millis(1500), |_| true)
        {
            seen = tab.sink.mark();
        }
        let frame = tab
            .sink
            .frames()
            .pop()
            .ok_or("the renderer sent no frame")?;
        let text: Arc<dyn TextMeasurer> = env.text.clone();
        let headless = load_page(&url, text, (width, 600.0), 1.0, true)
            .map_err(|e| format!("the headless page: {e:#}"))?;

        ensure(
            frame.display_list.canvas_size == headless.list.canvas_size,
            || {
                format!(
                    "canvas {:?} through the renderer, {:?} headless",
                    frame.display_list.canvas_size, headless.list.canvas_size
                )
            },
        )?;
        let height = headless.list.canvas_size.height.ceil().min(4000.0);
        let viewport = Rect::new(0.0, 0.0, width, height);
        let glyphs: Arc<dyn GlyphRasterizer> = env.text.clone();
        let through = software::render(
            &frame.display_list,
            &frame_params(&frame.display_list, viewport, 1.0),
            glyphs.clone(),
        );
        let direct = software::render(
            &headless.list,
            &frame_params(&headless.list, viewport, 1.0),
            glyphs,
        );
        ensure(
            (through.width, through.height) == (direct.width, direct.height),
            || "the images differ in size".into(),
        )?;
        let different = through
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(direct.data.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        // The page has to be there at all: text, images and the script.
        let pixels = direct.data.as_chunks::<4>().0;
        let inked = pixels.iter().filter(|p| **p != pixels[0]).count();
        ensure(inked > 5000, || format!("only {inked} pixels have ink"))?;
        if different != 0 {
            let _ = std::fs::write(
                env.dir.join("through-renderer.png"),
                through.encode_png().unwrap_or_default(),
            );
            let _ = std::fs::write(
                env.dir.join("headless.png"),
                direct.encode_png().unwrap_or_default(),
            );
            return Err(format!(
                "{different} of {} pixels differ (images in {})",
                through.data.len() / 4,
                env.dir.display()
            ));
        }
        eprintln!(
            "      {}x{} pixels identical, {} items through the renderer, {} headless",
            through.width,
            through.height,
            frame.display_list.items.len(),
            headless.list.items.len()
        );
        Ok(())
    }

    // ----- scripts in the headless modes -----

    fn screenshot_runs_scripts_unless_told_not_to(env: &Env) -> Result<(), String> {
        let url = env.page(
            "script-colour.html",
            "<!doctype html><title>s</title><body style='margin:0;background:#00ff00'>\
             <script>document.body.style.background = '#ff0000'</script>",
        );
        let shoot = |extra: &[&str], name: &str| -> Result<[u8; 4], String> {
            let out = env.dir.join(name);
            let status = Command::new(RENDERER)
                .args(["--screenshot"])
                .arg(&out)
                .args(["--size", "300x200"])
                .args(extra)
                .arg(&url)
                .output()
                .map_err(|e| e.to_string())?;
            ensure(status.status.success(), || {
                format!(
                    "--screenshot {extra:?}: {:?} {}",
                    status.status,
                    String::from_utf8_lossy(&status.stderr)
                )
            })?;
            let image = image::open(&out).map_err(|e| e.to_string())?.to_rgba8();
            Ok(image.get_pixel(150, 100).0)
        };
        let with = shoot(&[], "scripts-on.png")?;
        let without = shoot(&["--no-javascript"], "scripts-off.png")?;
        ensure(with == [255, 0, 0, 255], || {
            format!("with scripts the pixel is {with:?}")
        })?;
        ensure(without == [0, 255, 0, 255], || {
            format!("with --no-javascript the pixel is {without:?}")
        })
    }

    pub fn main() -> std::process::ExitCode {
        let platform = gpui_platform::current_platform(true);
        let browser_mode = std::env::args().nth(1).as_deref() == Some("--browser");
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("renderer-processes");
        if !browser_mode {
            // What the last run left.
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir_all(&dir).unwrap();
        let env = Env {
            text: Arc::new(GpuiTextSystem::new(platform.text_system())),
            net: NetService::new(NetConfig::default()).unwrap(),
            dir,
        };
        if browser_mode {
            browser(&env);
        }
        let cases: &[(&str, Case)] = &[
            (
                "kill_9_ends_one_tab_and_the_other_answers",
                kill_9_ends_one_tab_and_the_other_answers,
            ),
            (
                "a_closed_tab_still_saves_its_draft_and_sends_its_beacon",
                a_closed_tab_still_saves_its_draft_and_sends_its_beacon,
            ),
            (
                "a_script_that_never_ends_is_unresponsive_then_killed",
                a_script_that_never_ends_is_unresponsive_then_killed,
            ),
            (
                "a_page_that_fills_memory_is_ended",
                a_page_that_fills_memory_is_ended,
            ),
            (
                "deep_recursion_is_an_error_the_page_can_catch",
                deep_recursion_is_an_error_the_page_can_catch,
            ),
            (
                "an_endless_regular_expression_is_unresponsive_then_killed",
                an_endless_regular_expression_is_unresponsive_then_killed,
            ),
            (
                "a_renderer_ends_when_its_browser_dies",
                a_renderer_ends_when_its_browser_dies,
            ),
            (
                "the_renderer_mode_is_not_for_people",
                the_renderer_mode_is_not_for_people,
            ),
            (
                "text_through_a_renderer_equals_the_headless_rendering",
                text_through_a_renderer_equals_the_headless_rendering,
            ),
            (
                "screenshot_runs_scripts_unless_told_not_to",
                screenshot_runs_scripts_unless_told_not_to,
            ),
        ];
        let filter = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
        let mut failed = Vec::new();
        for (name, case) in cases {
            if filter.as_ref().is_some_and(|f| !name.contains(f.as_str())) {
                continue;
            }
            let started = Instant::now();
            eprintln!("test {name} ...");
            let result = catch_unwind(AssertUnwindSafe(|| case(&env)))
                .unwrap_or_else(|_| Err("panicked".into()));
            match &result {
                Ok(()) => eprintln!("   ok ({:.1} s)", started.elapsed().as_secs_f64()),
                Err(e) => {
                    eprintln!("   FAILED: {e}");
                    failed.push(*name);
                }
            }
            // Nothing a case started may be left.
            let mut left = String::new();
            if let Err(e) = until("the connections to end", || live_connection_threads() == 0) {
                let _ = write!(left, "{e} ({} threads)", live_connection_threads());
            }
            if !left.is_empty() {
                eprintln!("   FAILED: {left}");
                failed.push(*name);
            }
            if let Err(e) = all_reaped(0) {
                eprintln!("   FAILED: {e}");
                failed.push(*name);
            }
        }
        drop(platform);
        if failed.is_empty() {
            eprintln!("all cases passed");
            std::process::ExitCode::SUCCESS
        } else {
            eprintln!("failed: {failed:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::main()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("renderer_processes: skipped (the cases use `kill`)");
}
