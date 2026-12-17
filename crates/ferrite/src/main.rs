//! Ferrite browser entry point.
//!
//! The binary creates the GPUI platform itself so that it can take the
//! platform's text system *before* handing the platform to GPUI: the same
//! `Arc<dyn PlatformTextSystem>` backs both the window's text rendering and
//! the engine's [`GpuiTextSystem`], so the font ids layout produces are the
//! ones the window paints with (ARCHITECTURE.md §3, "Text across threads").
//!
//! It then builds the [`ProcessConfig`] every tab shares (network service,
//! text system, search URL, compat log, scripting) and opens the browser
//! window. Each tab's engine is started by the window through
//! [`ProcessEngine`]: a renderer process of its own (this executable again,
//! `--renderer`; see `ferrite::renderer`), or [`DemoEngine`] with `--demo`.
//! A tab whose process cannot start shows the crash page; there is no
//! fallback to a thread.
//!
//! `--renderer` is dispatched first, before anything else could write to
//! standard output, which belongs to the pipe to the browser.
//!
//! The headless and comparison modes live in the `ferrite` library
//! (`ferrite::headless`, `ferrite::compare`).

use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use ferrite::cli::{self, Command, Options};
use ferrite::{EXIT_ERROR, EXIT_USAGE, SEARCH_URL};
use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_engine::{ProcessConfig, ProcessLimits, RendererCommand, WebStorage, end_renderers};
use ferrite_gfx::{CompatLog, TextMeasurer};
use ferrite_net::{NetConfig, NetService};
use ferrite_ui::{BrowserWindowOptions, DemoEngine, EngineFactory, ProcessEngine};
use gpui::{App, Application, px, size};
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    if ferrite::renderer::requested(std::env::args_os().nth(1).as_deref()) {
        return ferrite::renderer::run();
    }
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Run(options)) => options,
        Ok(Command::Screenshot(options)) => {
            return match ferrite::headless::screenshot(&options) {
                Ok((w, h)) => {
                    tracing::info!(
                        path = %options.out.display(),
                        width = w,
                        height = h,
                        "wrote screenshot"
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("ferrite: --screenshot failed: {err:#}");
                    ExitCode::from(EXIT_ERROR)
                }
            };
        }
        Ok(Command::CompareBackends(options)) => return compare_backends(options),
        Err(err) => {
            eprintln!("ferrite: {err}\n\n{}", cli::USAGE);
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if options.capture.is_some() && !cfg!(feature = "gpui-capture") {
        eprintln!(
            "ferrite: --capture needs a build with the `gpui-capture` feature \
             (cargo run -p ferrite --features gpui-capture -- --capture out.png)"
        );
        return ExitCode::from(EXIT_USAGE);
    }
    run(options)
}

#[cfg(feature = "gpui-capture")]
fn compare_backends(options: cli::CompareOptions) -> ExitCode {
    ferrite::compare::run(options)
}

#[cfg(not(feature = "gpui-capture"))]
fn compare_backends(_options: cli::CompareOptions) -> ExitCode {
    eprintln!(
        "ferrite: --compare-backends needs a build with the `gpui-capture` feature \
         (cargo run -p ferrite --features gpui-capture -- --compare-backends out/)"
    );
    ExitCode::from(EXIT_USAGE)
}

/// What every tab's process shares: the program to start (this executable
/// as a renderer), the network service, the text system, the search URL, the
/// compat log and whether scripts run. Each tab is started with the real
/// content size and the window's scale factor, and is told about every
/// change.
fn process_config(
    net: Arc<NetService>,
    text: Arc<dyn TextMeasurer>,
    compat: CompatLog,
    scripting: bool,
) -> std::io::Result<ProcessConfig> {
    Ok(ProcessConfig {
        command: RendererCommand::current_exe([ferrite::renderer::ARGUMENT])?,
        net,
        text,
        search_url: SEARCH_URL.to_owned(),
        compat,
        // Profiles (and with them an on-disk `localStorage`) arrive in
        // Milestone 6: until then `WebStorage::open(path)` is the only change.
        storage: WebStorage::in_memory(),
        scripting,
        limits: ProcessLimits::default(),
    })
}

fn run(options: Options) -> ExitCode {
    let platform = gpui_platform::current_platform(false);
    // Take the text system before GPUI owns the platform (see module docs).
    let text_system = Arc::new(GpuiTextSystem::new(platform.text_system()));
    let compat = CompatLog::new();
    let engine: Rc<dyn EngineFactory> = if options.demo {
        Rc::new(DemoEngine::new(text_system.clone()))
    } else {
        let net = match NetService::new(NetConfig::default()) {
            Ok(net) => net,
            Err(err) => {
                eprintln!("ferrite: cannot start the network service: {err}");
                return ExitCode::from(EXIT_ERROR);
            }
        };
        match process_config(net, text_system.clone(), compat.clone(), options.scripting) {
            Ok(config) => Rc::new(ProcessEngine::new(config)),
            Err(err) => {
                eprintln!("ferrite: cannot find this program to start the tabs: {err}");
                return ExitCode::from(EXIT_ERROR);
            }
        }
    };

    Application::with_platform(platform)
        .with_assets(ferrite_ui::Assets)
        .run(move |cx: &mut App| {
            ferrite_ui::init(cx);
            // Quitting gives every tab's process the grace period of a closed
            // tab (its storage writes and keepalive requests still count),
            // and none outlives the browser. The windows are gone by then
            // (GPUI drops them before it runs this); this waits for the
            // processes for QUIT_GRACE at most, less when they all end.
            cx.on_app_quit(|_| async { end_renderers(QUIT_GRACE) })
                .detach();
            // Closing the last window quits (on every platform: there is no
            // way to open a new window from the dock or a menu yet).
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let window = ferrite_ui::open_browser_window(
                cx,
                BrowserWindowOptions {
                    text_system: text_system.clone(),
                    engine,
                    urls: options.urls.clone(),
                    size: size(px(options.size.0), px(options.size.1)),
                    compat: Some(compat),
                },
            );
            let window = match window {
                Ok(window) => window,
                Err(err) => {
                    tracing::error!("failed to open the browser window: {err:#}");
                    std::process::exit(i32::from(EXIT_ERROR));
                }
            };

            #[cfg(feature = "gpui-capture")]
            if let Some(path) = options.capture.clone() {
                capture::schedule(window, path, options.frames, options.scroll_by, cx);
            }
            #[cfg(not(feature = "gpui-capture"))]
            let _ = window;
        });
    // Not reached when the platform ends the process itself on quitting (the
    // quit handler above has run by then); a no-op when it has run.
    end_renderers(QUIT_GRACE);
    ExitCode::SUCCESS
}

/// How long quitting waits for the tabs' processes to finish what they were
/// doing, at most: the grace period of a closed tab.
const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// `--capture`: wait until every tab has loaded and painted, render
/// `frames` more frames (re-rendering the whole window each time, to measure
/// frame build times), then render the window's scene offscreen with GPUI's
/// `Window::render_to_image` (test-support API) and write a PNG.
#[cfg(feature = "gpui-capture")]
mod capture {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use ferrite::{EXIT_ERROR, EXIT_UNAVAILABLE};
    use ferrite_compositor::CompositeStats;
    use ferrite_ui::BrowserWindow;
    use gpui::{App, Window, WindowHandle};

    /// Give up (exit status 3, "unavailable") if no frames arrive, e.g. when
    /// the window cannot be shown.
    const TIMEOUT: Duration = Duration::from_secs(60);
    /// Capture anyway (with a warning) if the tabs have not settled by then.
    const SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
    /// Settled tabs must also have been quiet (no engine events) this long,
    /// so late frames (decoded images, the frame after `LoadFinished`) land.
    const QUIET: Duration = Duration::from_millis(250);
    /// A tab that painted nothing after its load ended (nothing changed)
    /// counts as settled after this much quiet.
    const QUIET_WITHOUT_FRAME: Duration = Duration::from_secs(2);
    /// Frames drawn after settling, at least: the first frame after the last
    /// event paints it, the rest let image and glyph uploads settle.
    const MIN_FRAMES: u32 = 4;
    /// Slowest frames listed after the statistics.
    const SLOWEST_REPORTED: usize = 3;

    struct Job {
        path: PathBuf,
        frames: u32,
        /// CSS px to scroll the active tab by before each measured frame.
        scroll_by: Option<f32>,
        /// Compositing work summed over the measured frames.
        composite: CompositeStats,
        /// The slowest measured frames: (build time, scroll offset in
        /// frames, compositing work of that frame).
        slowest: Vec<(Duration, u32, CompositeStats)>,
        started: Instant,
        /// Frames left to draw after settling (`None` while settling).
        remaining: Option<u32>,
        got_frame: Rc<Cell<bool>>,
    }

    pub fn schedule(
        window: WindowHandle<BrowserWindow>,
        path: PathBuf,
        frames: u32,
        scroll_by: Option<f32>,
        cx: &mut App,
    ) {
        let got_frame = Rc::new(Cell::new(false));
        let watchdog = got_frame.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(TIMEOUT).await;
            if !watchdog.get() {
                eprintln!("ferrite: --capture: no frames were rendered within {TIMEOUT:?}");
                std::process::exit(i32::from(EXIT_UNAVAILABLE));
            }
        })
        .detach();
        let job = Job {
            path,
            frames: frames.max(MIN_FRAMES),
            scroll_by,
            composite: CompositeStats::default(),
            slowest: Vec::new(),
            started: Instant::now(),
            remaining: None,
            got_frame,
        };
        let scheduled = window.update(cx, |_, window, _| next_frame(window, job));
        if let Err(err) = scheduled {
            eprintln!("ferrite: --capture: the window is gone: {err:#}");
            std::process::exit(i32::from(EXIT_UNAVAILABLE));
        }
    }

    fn next_frame(window: &mut Window, mut job: Job) {
        window.on_next_frame(move |window, cx| {
            job.got_frame.set(true);
            let Some(view) = window.root::<BrowserWindow>().flatten() else {
                eprintln!("ferrite: --capture: the window has no browser view");
                std::process::exit(i32::from(EXIT_ERROR));
            };
            match job.remaining {
                None => {
                    let settled = {
                        let view = view.read(cx);
                        let idle = view.engine_idle_for();
                        view.is_settled()
                            && ((view.is_painted_after_load() && idle >= QUIET)
                                || idle >= QUIET_WITHOUT_FRAME)
                    };
                    let late = job.started.elapsed() > SETTLE_TIMEOUT;
                    if settled || late {
                        if late && !settled {
                            tracing::warn!("capturing before every tab settled");
                        }
                        view.update(cx, |view, _| view.reset_frame_stats());
                        job.remaining = Some(job.frames);
                    }
                }
                Some(0) => {
                    finish(window, cx, &view, &job);
                    return;
                }
                Some(n) => {
                    job.remaining = Some(n - 1);
                    // The frame just drawn was a measured one.
                    if n < job.frames
                        && let Some(stats) = view.read(cx).active_composite_stats()
                    {
                        job.composite.items_drawn += stats.items_drawn;
                        job.composite.items_culled += stats.items_culled;
                        job.composite.layers_rasterized += stats.layers_rasterized;
                        job.composite.layers_reused += stats.layers_reused;
                        if let Some(time) = view.read(cx).last_frame_time() {
                            job.slowest.push((time, job.frames - n, stats));
                            job.slowest.sort_by_key(|s| std::cmp::Reverse(s.0));
                            job.slowest.truncate(SLOWEST_REPORTED);
                        }
                    }
                    if let Some(dy) = job.scroll_by {
                        view.update(cx, |view, cx| view.scroll_active_by(dy, cx));
                    }
                }
            }
            window.refresh();
            next_frame(window, job);
        });
    }

    fn finish(window: &mut Window, cx: &mut App, view: &gpui::Entity<BrowserWindow>, job: &Job) {
        let (summary, tabs) = {
            let view = view.read(cx);
            (view.frame_summary(), view.tab_count())
        };
        eprintln!("ferrite: --capture: {tabs} tab(s); {summary}");
        let c = job.composite;
        eprintln!(
            "ferrite: --capture: compositing over the measured frames: {} items drawn, {} culled, \
             {} fallback layers rasterized, {} reused",
            c.items_drawn, c.items_culled, c.layers_rasterized, c.layers_reused
        );
        for (time, frame, s) in &job.slowest {
            eprintln!(
                "ferrite: --capture: slow frame {frame}: {:.2} ms ({} items drawn, {} fallback layers \
                 rasterized, {} reused)",
                time.as_secs_f64() * 1000.0,
                s.items_drawn,
                s.layers_rasterized,
                s.layers_reused
            );
        }
        match write_capture(window, &job.path) {
            Ok((w, h)) => {
                tracing::info!(path = %job.path.display(), width = w, height = h, "wrote capture");
                cx.quit();
            }
            Err(err) => {
                eprintln!("ferrite: --capture failed: {err:#}");
                std::process::exit(i32::from(EXIT_UNAVAILABLE));
            }
        }
    }

    fn write_capture(window: &mut Window, path: &PathBuf) -> anyhow::Result<(u32, u32)> {
        let image = window.render_to_image()?;
        let dims = image.dimensions();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        image.save_with_format(path, image::ImageFormat::Png)?;
        Ok(dims)
    }
}
