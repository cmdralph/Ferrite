//! Ferrite browser entry point.
//!
//! The binary creates the GPUI platform itself so that it can take the
//! platform's text system *before* handing the platform to GPUI: the same
//! `Arc<dyn PlatformTextSystem>` backs both the window's text rendering and
//! the engine's [`GpuiTextSystem`], so the font ids layout produces are the
//! ones the window paints with (ARCHITECTURE.md §3, "Text across threads").
//!
//! The headless and comparison modes live in the `ferrite` library
//! (`ferrite::headless`, `ferrite::compare`).

use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use ferrite::cli::{self, Command, Options};
use ferrite::{EXIT_ERROR, EXIT_USAGE};
use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_paint::demo::demo_display_list;
use ferrite_ui::{BrowserWindowOptions, PageSource, SecurityState};
use gpui::{App, Application, px, size};
use tracing_subscriber::EnvFilter;

const DEMO_URL: &str = "ferrite://demo";

fn main() -> ExitCode {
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

fn run(options: Options) -> ExitCode {
    let platform = gpui_platform::current_platform(false);
    // Take the text system before GPUI owns the platform (see module docs).
    let text_system = Arc::new(GpuiTextSystem::new(platform.text_system()));

    Application::with_platform(platform)
        .with_assets(ferrite_ui::Assets)
        .run(move |cx: &mut App| {
            ferrite_ui::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let layout_text = text_system.clone();
            let page = PageSource {
                url: DEMO_URL.into(),
                title: "Ferrite demo".into(),
                security: SecurityState::for_url(DEMO_URL),
                layout: Rc::new(move |width| demo_display_list(&*layout_text, width)),
            };
            let window = ferrite_ui::open_browser_window(
                cx,
                BrowserWindowOptions {
                    text_system: text_system.clone(),
                    page,
                    load_progress: options.load_progress,
                    size: size(px(options.size.0), px(options.size.1)),
                    scroll_y: options.scroll_y,
                },
            );
            let window = match window {
                Ok(window) => window,
                Err(err) => {
                    tracing::error!("failed to open the browser window: {err:#}");
                    std::process::exit(1);
                }
            };

            #[cfg(feature = "gpui-capture")]
            if let Some(path) = options.capture.clone() {
                capture::schedule(window.into(), path, cx);
            }
            #[cfg(not(feature = "gpui-capture"))]
            let _ = window;
        });
    ExitCode::SUCCESS
}

/// `--capture`: render the window's scene offscreen with GPUI's
/// `Window::render_to_image` (test-support API) and write a PNG.
#[cfg(feature = "gpui-capture")]
mod capture {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{AnyWindowHandle, App, Window};

    /// Frames drawn before capturing: the first frame lays the page out for an
    /// estimated width, the deferred viewport callback re-lays it out for the
    /// real one, and icon rasterization settles a frame later.
    const WARMUP_FRAMES: u32 = 8;
    /// Give up (exit status 1) if no frames arrive, e.g. when the window
    /// cannot be shown.
    const TIMEOUT: Duration = Duration::from_secs(30);

    pub fn schedule(window: AnyWindowHandle, path: PathBuf, cx: &mut App) {
        let done = Rc::new(Cell::new(false));
        let watchdog_done = done.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(TIMEOUT).await;
            if !watchdog_done.get() {
                tracing::error!("capture timed out: no frames were rendered within {TIMEOUT:?}");
                std::process::exit(1);
            }
        })
        .detach();
        let scheduled = window.update(cx, |_, window, _| {
            after_frames(window, WARMUP_FRAMES, path, done);
        });
        if let Err(err) = scheduled {
            tracing::error!("capture: window is gone: {err:#}");
            std::process::exit(1);
        }
    }

    fn after_frames(window: &mut Window, remaining: u32, path: PathBuf, done: Rc<Cell<bool>>) {
        window.on_next_frame(move |window, cx| {
            if remaining > 0 {
                window.refresh();
                after_frames(window, remaining - 1, path, done);
                return;
            }
            done.set(true);
            match write_capture(window, &path) {
                Ok((w, h)) => {
                    tracing::info!(path = %path.display(), width = w, height = h, "wrote capture");
                    cx.quit();
                }
                Err(err) => {
                    tracing::error!("capture failed: {err:#}");
                    std::process::exit(1);
                }
            }
        });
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
