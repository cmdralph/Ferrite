//! `--screenshot`: renders a page with the software backend, without a
//! window. A URL is loaded, styled, laid out and painted by
//! [`ferrite_engine::HeadlessPage`] (synchronously, subresources included);
//! without a URL the built-in demo page is rendered. Text comes from GPUI's
//! platform text system created headless
//! (`gpui_platform::current_platform(true)`), wrapped in [`GpuiTextSystem`]
//! as both the layout's `TextMeasurer` and the compositor's
//! `GlyphRasterizer`, so the PNG shows the same fonts as the window.
//!
//! Scripts run (the Boa engine) unless `--no-javascript` says otherwise.
//! These pages live and end with the process, and nothing watches them: an
//! endless loop is ended by the engine's iteration limit
//! ([`ferrite_script::Limits::loop_iterations`]; about 4 s in a release
//! build, then the script gets an error), but a script that never yields
//! inside a native function (an endless regular expression such as
//! `/(a+)+$/.test("aaaa...b")`, measured on 2026-12-17) holds a
//! `--screenshot` or `--compare-backends` process until it is killed. Only a
//! tab in its own process has a watchdog.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use ferrite_compositor::FrameParams;
use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_compositor::software;
use ferrite_engine::HeadlessPage;
use ferrite_gfx::{GlyphRasterizer, Point, Rect, Size, TextMeasurer};
use ferrite_net::{NetConfig, NetService, Url};
use ferrite_paint::DisplayList;
use ferrite_paint::demo::demo_display_list;
use ferrite_script::BoaEngine;

use crate::cli::ScreenshotOptions;

/// The absolute URL `--screenshot` loads for command-line `input`: an
/// absolute URL as given; an existing local path as a `file:` URL; anything
/// else as an `https:` host (`wikipedia.org` → `https://wikipedia.org/`).
/// (The window's address bar leaves this fix-up to the engine.)
pub fn resolve_input(input: &str) -> String {
    let input = input.trim();
    // "host:port" and Windows drive letters ("C:\...") parse as URLs with
    // odd schemes; only accept hierarchical URLs and the opaque schemes a
    // user would type.
    if let Ok(url) = Url::parse(input)
        && (input.contains("://") || matches!(url.scheme(), "data" | "about" | "file" | "blob"))
    {
        return url.into();
    }
    let path = Path::new(input);
    if path.exists()
        && let Ok(absolute) = std::fs::canonicalize(path)
        && let Ok(url) = Url::from_file_path(absolute)
    {
        return url.into();
    }
    format!("https://{input}")
}

/// A page loaded and painted by [`load_page`].
pub struct LoadedPage {
    /// The absolute URL loaded.
    pub url: String,
    pub title: Option<String>,
    /// The whole canvas.
    pub list: Arc<DisplayList>,
    /// Where loading scrolled the page (to its URL's fragment, HTML
    /// §7.4.6.4), CSS px.
    pub scroll: Point,
    /// Time to load the document and its subresources.
    pub load_time: Duration,
    /// Time for style, layout and paint.
    pub render_time: Duration,
}

/// Load `input` (see [`resolve_input`]) with a [`HeadlessPage`] whose
/// viewport is `size` CSS px at `device_pixel_ratio` (used for `srcset`
/// and resolution media queries), and paint the whole canvas. `scripting`
/// runs the page's scripts.
///
/// Runs on a thread with the engine's tab stack size
/// ([`ferrite_engine::TAB_STACK_SIZE`]): layout recurses once per box-tree
/// level, and the main thread's stack is smaller on some platforms.
pub fn load_page(
    input: &str,
    text: Arc<dyn TextMeasurer>,
    size: (f32, f32),
    device_pixel_ratio: f32,
    scripting: bool,
) -> anyhow::Result<LoadedPage> {
    let input = input.to_owned();
    std::thread::Builder::new()
        .name("ferrite-headless".into())
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(move || load_page_on_this_thread(&input, text, size, device_pixel_ratio, scripting))
        .context("spawning the headless page thread")?
        .join()
        .map_err(|_| anyhow::anyhow!("the headless page thread panicked"))?
}

fn load_page_on_this_thread(
    input: &str,
    text: Arc<dyn TextMeasurer>,
    size: (f32, f32),
    device_pixel_ratio: f32,
    scripting: bool,
) -> anyhow::Result<LoadedPage> {
    let url = resolve_input(input);
    let net = NetService::new(NetConfig::default())
        .map_err(|err| anyhow::anyhow!("cannot start the network service: {err}"))?;
    let (width, height) = size;
    let mut page = HeadlessPage::new(text, Some(net), Size::new(width, height));
    if device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 {
        page.set_device_pixel_ratio(device_pixel_ratio);
    }
    if scripting {
        page.set_script_engine(Some(Arc::new(BoaEngine)));
    }
    let started = Instant::now();
    page.load_url(&url)
        .map_err(|err| anyhow::anyhow!("loading {url}: {err}"))?;
    let load_time = started.elapsed();
    let list = page.render();
    let render_time = started.elapsed().saturating_sub(load_time);
    tracing::info!(
        %url,
        title = ?page.title(),
        load_ms = load_time.as_secs_f64() * 1000.0,
        render_ms = render_time.as_secs_f64() * 1000.0,
        items = list.items.len(),
        canvas_height = list.canvas_size.height,
        "page rendered"
    );
    Ok(LoadedPage {
        url,
        title: page.title(),
        list,
        scroll: page.scroll_position(),
        load_time,
        render_time,
    })
}

/// Frame parameters for rendering `viewport` (CSS px, page space) of `list`
/// at `scale` device px per CSS px. The display list's canvas color is
/// folded into the clear color, as every backend expects (CSS 2.1 §14.2: the
/// canvas background covers the whole viewport, not just the canvas).
pub fn frame_params(list: &DisplayList, viewport: Rect, scale: f32) -> FrameParams {
    FrameParams {
        viewport,
        scale,
        clear_color: list.canvas_color,
    }
}

/// A scroll offset clamped to `0..=max(content − viewport, 0)` (non-finite
/// input scrolls to the start), mirroring the GPUI surface's clamping.
pub fn clamp_scroll(offset: f32, content: f32, viewport: f32) -> f32 {
    let max = (content - viewport).max(0.0);
    if offset.is_finite() && max.is_finite() {
        offset.clamp(0.0, max)
    } else {
        0.0
    }
}

/// The viewport `--screenshot` renders for `list`, laid out for
/// `options.size.0` CSS px: at `options.scroll_y`, or else where loading
/// scrolled the page (`page_scroll`).
pub fn screenshot_viewport(
    list: &DisplayList,
    options: &ScreenshotOptions,
    page_scroll: Point,
) -> Rect {
    let (width, height) = options.size;
    let canvas = list.canvas_size.height;
    let height = if options.full_page && canvas.is_finite() && canvas > 0.0 {
        canvas
    } else {
        height
    };
    let y = clamp_scroll(options.scroll_y.unwrap_or(page_scroll.y), canvas, height);
    let x = match options.scroll_y {
        Some(_) => 0.0,
        None => clamp_scroll(page_scroll.x, list.canvas_size.width, width),
    };
    Rect {
        origin: Point::new(x, y),
        size: Size::new(width, height),
    }
}

/// Write `bytes` to `path`, creating missing parent directories.
pub fn write_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Run `--screenshot`: load the URL (or lay out the demo), render it, write
/// the PNG. Returns the image size in device pixels.
pub fn screenshot(options: &ScreenshotOptions) -> anyhow::Result<(u32, u32)> {
    let platform = gpui_platform::current_platform(true);
    let text = Arc::new(GpuiTextSystem::new(platform.text_system()));
    let (list, scroll) = match &options.url {
        Some(input) => {
            let page = load_page(
                input,
                text.clone(),
                options.size,
                options.scale,
                options.scripting,
            )?;
            (page.list, page.scroll)
        }
        None => (
            Arc::new(demo_display_list(&*text, options.size.0)),
            Point::ZERO,
        ),
    };
    let viewport = screenshot_viewport(&list, options, scroll);
    let params = frame_params(&list, viewport, options.scale);
    let glyphs: Arc<dyn GlyphRasterizer> = text;
    let started = Instant::now();
    let image = software::render(&list, &params, glyphs);
    tracing::info!(
        composite_ms = started.elapsed().as_secs_f64() * 1000.0,
        width = image.width,
        height = image.height,
        "software render"
    );
    let png = image.encode_png().context("encoding the screenshot")?;
    write_file(&options.out, &png)?;
    Ok((image.width, image.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::Color;

    fn options(size: (f32, f32), scroll_y: Option<f32>, full_page: bool) -> ScreenshotOptions {
        ScreenshotOptions {
            out: "x.png".into(),
            url: None,
            size,
            scale: 1.0,
            scroll_y,
            full_page,
            scripting: true,
        }
    }

    #[test]
    fn viewport_clamps_scrolling_and_grows_for_full_pages() {
        let list = DisplayList::new(Size::new(800.0, 2000.0), Color::WHITE);
        let none = Point::ZERO;
        let v = screenshot_viewport(&list, &options((800.0, 600.0), Some(5000.0), false), none);
        assert_eq!(v, Rect::new(0.0, 1400.0, 800.0, 600.0));
        let v = screenshot_viewport(&list, &options((800.0, 600.0), Some(100.0), true), none);
        assert_eq!(v, Rect::new(0.0, 0.0, 800.0, 2000.0));
        let short = DisplayList::new(Size::new(800.0, 300.0), Color::WHITE);
        let v = screenshot_viewport(&short, &options((800.0, 600.0), Some(100.0), false), none);
        assert_eq!(v, Rect::new(0.0, 0.0, 800.0, 600.0));
        // Without --scroll-y: where the page scrolled itself (a URL's
        // fragment), clamped; --scroll-y wins.
        let page = Point::new(30.0, 700.0);
        let v = screenshot_viewport(&list, &options((800.0, 600.0), None, false), page);
        assert_eq!(v, Rect::new(0.0, 700.0, 800.0, 600.0));
        let wide = DisplayList::new(Size::new(1000.0, 2000.0), Color::WHITE);
        let v = screenshot_viewport(&wide, &options((800.0, 600.0), None, false), page);
        assert_eq!(v, Rect::new(30.0, 700.0, 800.0, 600.0));
        let v = screenshot_viewport(&list, &options((800.0, 600.0), Some(0.0), false), page);
        assert_eq!(v, Rect::new(0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn scroll_clamping_tolerates_hostile_values() {
        assert_eq!(clamp_scroll(f32::NAN, 100.0, 10.0), 0.0);
        assert_eq!(clamp_scroll(-4.0, 100.0, 10.0), 0.0);
        assert_eq!(clamp_scroll(50.0, f32::INFINITY, 10.0), 0.0);
        assert_eq!(clamp_scroll(50.0, 100.0, 10.0), 50.0);
    }

    #[test]
    fn command_line_input_resolution() {
        assert_eq!(
            resolve_input("https://en.wikipedia.org/wiki/Rust"),
            "https://en.wikipedia.org/wiki/Rust"
        );
        assert_eq!(resolve_input(" ferrite://about "), "ferrite://about");
        assert_eq!(resolve_input("wikipedia.org"), "https://wikipedia.org");
        assert_eq!(resolve_input("localhost:8080"), "https://localhost:8080");
        assert_eq!(resolve_input("about:blank"), "about:blank");
        assert_eq!(
            resolve_input("data:text/html,<p>hi"),
            "data:text/html,<p>hi"
        );
        let here = env!("CARGO_MANIFEST_DIR");
        let file = resolve_input(&format!("{here}/Cargo.toml"));
        assert!(file.starts_with("file:///"), "{file}");
        assert!(file.ends_with("/Cargo.toml"), "{file}");
    }

    #[test]
    fn canvas_color_becomes_the_clear_color() {
        let list = DisplayList::new(Size::new(10.0, 10.0), Color::from_hex_rgb(0x123456));
        let p = frame_params(&list, Rect::new(0.0, 0.0, 10.0, 10.0), 2.0);
        assert_eq!(p.clear_color, list.canvas_color);
        assert_eq!(p.scale, 2.0);
    }
}
