//! `--compare-backends` (feature `gpui-capture`): renders a display list
//! with both compositor backends and diffs the results (ARCHITECTURE.md §5,
//! "Cross-backend check").
//!
//! 1. The GPUI platform is created and its text system wrapped in a
//!    [`GpuiTextSystem`] before GPUI owns the platform, exactly as the browser
//!    does. With a URL, the page is loaded, laid out and painted with it by
//!    `ferrite_engine::HeadlessPage` (as `--screenshot` does), and the first
//!    `--viewports` viewports are compared. Without one, the demo is laid
//!    out with it; the Milestone 3 showcase
//!    ([`backend_diff::SHOWCASE_HTML`]: a sticky header, flex and grid
//!    layouts, `clip-path` shapes, `border-image`, isolation with
//!    `mix-blend-mode`) is laid out by the engine with the same text system
//!    and appended below it ([`backend_diff::append_page`]); and a strip of
//!    compositor checks ([`backend_diff::append_compositor_checks`]:
//!    per-side borders, pixelated images, clip paths, isolation, a
//!    fixed-position badge, a sticky footer) comes last.
//! 2. A window holding only a [`DisplayListElement`] (no chrome) is opened at
//!    the requested size. The page is captured one viewport at a time with
//!    `Window::render_to_image` (GPUI test-support API; the scene is rendered
//!    offscreen at the window's scale factor), scrolling the surface between
//!    captures until the whole page is covered. Each capture waits until no
//!    image is still being converted off the UI thread.
//! 3. Each viewport is rendered again by the software backend at the same
//!    scale, with the same `GpuiTextSystem` as glyph source.
//! 4. The tiles are stitched into page images and compared
//!    ([`crate::backend_diff`]): `gpui.png`, `software.png`, `diff.png` and
//!    `stats.txt` are written, and the exit status reports the verdict
//!    against [`DEFAULT_THRESHOLDS`].

use std::cell::RefCell;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use ferrite_compositor::gpui_backend::{
    DisplayListElement, GPUI_CAPABILITIES, GpuiTextSystem, SurfaceState,
};
use ferrite_compositor::software::{self, Rgba8Image};
use ferrite_gfx::{GlyphRasterizer, Point, Rect, Size};
use ferrite_paint::demo::demo_display_list;
use ferrite_paint::{DisplayItem, DisplayList};
use gpui::{
    App, AppContext, Application, Bounds, Context, IntoElement, ParentElement, Render, Styled,
    Window, WindowBounds, WindowKind, WindowOptions, div, px, size,
};

use crate::backend_diff::{self, DEFAULT_THRESHOLDS};
use crate::cli::CompareOptions;
use crate::headless::{clamp_scroll, frame_params, load_page, write_file};
use crate::{EXIT_ERROR, EXIT_THRESHOLD, EXIT_UNAVAILABLE};

/// Frames drawn after each scroll before capturing (the first frame after a
/// change paints it; the rest let image and glyph uploads settle).
const WARMUP_FRAMES: u32 = 4;
/// Give up when the window system delivers no frames (no display, a locked
/// session, a window that is never shown).
const TIMEOUT: Duration = Duration::from_secs(60);
/// Largest difference (logical px) between the requested window size and
/// the one the window system gave, beyond which the comparison is refused.
const SIZE_TOLERANCE: f32 = 0.5;

/// The window's only view: the page, filling the window.
struct PageOnly {
    list: Arc<DisplayList>,
    surface: Rc<RefCell<SurfaceState>>,
}

impl Render for PageOnly {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(DisplayListElement::new(
            self.list.clone(),
            self.surface.clone(),
        ))
    }
}

/// One captured viewport.
struct Capture {
    /// Scroll position the surface actually painted (after clamping).
    scroll: Point,
    image: Rgba8Image,
}

/// The page being compared.
struct Source {
    list: Arc<DisplayList>,
    /// What the list shows, for `stats.txt`.
    description: String,
    /// The demo with [`backend_diff::append_compositor_checks`] (which has
    /// the fixed badge the captures are probed for).
    demo: bool,
}

/// Lay out the demo, or load the URL, with `text`.
fn source(options: &CompareOptions, text: &Arc<GpuiTextSystem>) -> anyhow::Result<Source> {
    let width = options.size.0;
    let Some(input) = &options.url else {
        let mut list = demo_display_list(&**text, width);
        let showcase = showcase(text, options.size)?;
        backend_diff::append_page(&mut list, &showcase);
        backend_diff::append_compositor_checks(&mut list);
        let description = format!(
            "ferrite://demo laid out for {width} CSS px, the Milestone 3 showcase laid out by the \
             engine (sticky header, flex, grid, clip-path shapes, border-image, isolation with \
             multiply) and the compositor checks (per-side borders, pixelated images, clip paths, \
             isolation, a fixed badge, a sticky footer)"
        );
        return Ok(Source {
            list: Arc::new(list),
            description,
            demo: true,
        });
    };
    // Both backends draw the same display list, so the DPR only affects
    // `srcset` choice here; 1 keeps runs comparable across displays.
    let page = load_page(input, text.clone(), options.size, 1.0, options.scripting)?;
    let description = format!(
        "{} ({}) laid out for {width} CSS px by HeadlessPage, device pixel ratio 1; loaded in {:.0} ms, \
         styled, laid out and painted in {:.0} ms",
        page.url,
        page.title.as_deref().unwrap_or("untitled"),
        page.load_time.as_secs_f64() * 1000.0,
        page.render_time.as_secs_f64() * 1000.0,
    );
    Ok(Source {
        list: page.list,
        description,
        demo: false,
    })
}

/// Lay out [`backend_diff::SHOWCASE_HTML`] with the engine (offline, on a
/// thread with the engine's stack size) and the GPUI text system, for a
/// `size` window.
fn showcase(text: &Arc<GpuiTextSystem>, size: (f32, f32)) -> anyhow::Result<DisplayList> {
    let text: Arc<dyn ferrite_gfx::TextMeasurer> = text.clone();
    let list = std::thread::Builder::new()
        .name("ferrite-showcase".into())
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(move || {
            let mut page = ferrite_engine::HeadlessPage::new(text, None, Size::new(size.0, size.1));
            page.load_html(backend_diff::SHOWCASE_HTML, "about:blank");
            page.render()
        })
        .context("spawning the showcase thread")?
        .join()
        .map_err(|_| anyhow::anyhow!("the showcase thread panicked"))?;
    Ok((*list).clone())
}

/// State shared by the capture steps.
struct Job {
    options: CompareOptions,
    source_description: String,
    demo: bool,
    list: Arc<DisplayList>,
    text: Arc<GpuiTextSystem>,
    surface: Rc<RefCell<SurfaceState>>,
    /// Scroll offsets (CSS px) to capture, top to bottom.
    tiles: Vec<f32>,
    captures: Vec<Capture>,
    /// Window scale factor seen at the first capture.
    scale: Option<f32>,
    /// Tiles captured again because the page had scrolled away from the
    /// requested offset (wheel input over the window during the capture).
    retries: u32,
}

/// Recaptures allowed when the page scrolls under the capture.
const MAX_RETRIES: u32 = 8;

/// Vertical scroll offsets that cover a `canvas`-tall page with a
/// `viewport`-tall window: one per viewport, the last one aligned with the
/// page bottom (the clamped maximum, rounded down to a whole CSS px: a
/// fractional scroll offset would move every edge off the device pixel grid
/// it has at offset 0, and GPUI snaps such edges where the software backend
/// anti-aliases them, which is a difference the page itself does not have).
pub fn tile_offsets(canvas: f32, viewport: f32) -> Vec<f32> {
    let max = clamp_scroll(f32::MAX, canvas, viewport).floor();
    let mut offsets = vec![0.0];
    if !(viewport.is_finite() && viewport > 0.0) {
        return offsets;
    }
    let mut y = viewport;
    // Bounded, whatever the page height (the demo is a few viewports tall).
    while y < max && offsets.len() < 1024 {
        offsets.push(y);
        y += viewport;
    }
    if max > 0.0 && offsets.last().is_some_and(|&last| last < max) {
        offsets.push(max);
    }
    offsets
}

/// Exit the process (GPUI's run loop does not return on every platform).
fn exit(code: u8) -> ! {
    std::process::exit(i32::from(code))
}

fn unavailable(what: impl std::fmt::Display) -> ! {
    eprintln!("ferrite: --compare-backends: {what}");
    exit(EXIT_UNAVAILABLE)
}

/// Run `--compare-backends`. Only returns if GPUI's run loop ends without a
/// result (which is an error).
pub fn run(options: CompareOptions) -> ExitCode {
    let platform = gpui_platform::current_platform(false);
    // Take the text system before GPUI owns the platform (main.rs docs).
    let text = Arc::new(GpuiTextSystem::new(platform.text_system()));
    let source = match source(&options, &text) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("ferrite: --compare-backends: {err:#}");
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let list = source.list.clone();

    Application::with_platform(platform).run(move |cx: &mut App| {
        let surface = SurfaceState::new(text.clone()).shared();
        let (w, h) = options.size;
        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(w), px(h)),
                cx,
            ))),
            titlebar: None,
            // Above every other window without activating the app: an
            // occluded window gets no frames (macOS stops its display link),
            // and the comparison should not steal focus.
            kind: WindowKind::PopUp,
            focus: false,
            show: true,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            app_id: Some("dev.ferrite.Ferrite.compare".to_owned()),
            ..Default::default()
        };
        let view_list = list.clone();
        let view_surface = surface.clone();
        let window = cx.open_window(window_options, move |_, cx| {
            cx.new(|_| PageOnly {
                list: view_list,
                surface: view_surface,
            })
        });
        let window = match window {
            Ok(window) => window,
            Err(err) => unavailable(format!("cannot open a window: {err:#}")),
        };
        cx.spawn(async move |cx| {
            cx.background_executor().timer(TIMEOUT).await;
            unavailable(format!(
                "timed out after {TIMEOUT:?} waiting for frames (no display, or the session is locked?)"
            ));
        })
        .detach();

        let mut tiles = tile_offsets(list.canvas_size.height, h);
        if let Some(n) = options.viewports {
            tiles.truncate(usize::try_from(n).unwrap_or(usize::MAX).max(1));
        }
        let job = Rc::new(RefCell::new(Job {
            tiles,
            options: options.clone(),
            source_description: source.description.clone(),
            demo: source.demo,
            list: list.clone(),
            text: text.clone(),
            surface,
            captures: Vec::new(),
            scale: None,
            retries: 0,
        }));
        let started = window.update(cx, move |_, window, _| begin_tile(window, job, 0));
        if let Err(err) = started {
            unavailable(format!("the window closed: {err:#}"));
        }
    });
    eprintln!("ferrite: --compare-backends: the application quit before the comparison finished");
    ExitCode::from(EXIT_ERROR)
}

/// Run `then` once `frames` more frames have been drawn.
fn after_frames(
    window: &mut Window,
    frames: u32,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    window.on_next_frame(move |window, cx| {
        if frames == 0 {
            then(window, cx);
        } else {
            window.refresh();
            after_frames(window, frames - 1, then);
        }
    });
}

fn begin_tile(window: &mut Window, job: Rc<RefCell<Job>>, index: usize) {
    {
        let job = job.borrow();
        let y = job.tiles.get(index).copied().unwrap_or(0.0);
        job.surface
            .borrow_mut()
            .set_scroll_position(Point::new(0.0, y));
    }
    window.refresh();
    after_frames(window, WARMUP_FRAMES, move |window, _cx| {
        capture_when_uploaded(window, job, index)
    });
}

/// Capture once no image is still being converted off the UI thread (the
/// surface would not show it yet); bounded by [`TIMEOUT`].
fn capture_when_uploaded(window: &mut Window, job: Rc<RefCell<Job>>, index: usize) {
    let pending = job.borrow().surface.borrow().pending_uploads();
    if pending == 0 {
        capture_tile(window, job, index);
    } else {
        window.refresh();
        after_frames(window, 1, move |window, _cx| {
            capture_when_uploaded(window, job, index)
        });
    }
}

fn capture_tile(window: &mut Window, job: Rc<RefCell<Job>>, index: usize) {
    let (want_w, want_h) = job.borrow().options.size;
    let viewport = window.viewport_size();
    let (got_w, got_h) = (f32::from(viewport.width), f32::from(viewport.height));
    if (got_w - want_w).abs() > SIZE_TOLERANCE || (got_h - want_h).abs() > SIZE_TOLERANCE {
        unavailable(format!(
            "the window system sized the window {got_w}x{got_h}, not {want_w}x{want_h} \
             (try --size {got_w}x{got_h}, or a smaller one if it does not fit on the screen)"
        ));
    }
    let scale = window.scale_factor();
    // The scene being captured was painted at the surface's current scroll
    // position. Wheel input over the window (it floats above the others)
    // can move it away from the tile's offset: capture that tile again.
    let (painted, wanted) = {
        let job = job.borrow();
        let painted = job.surface.borrow().scroll_position();
        let wanted = clamp_scroll(
            job.tiles.get(index).copied().unwrap_or(0.0),
            job.list.canvas_size.height,
            want_h,
        );
        (painted, wanted)
    };
    if (painted.y - wanted).abs() > 0.5 || painted.x != 0.0 {
        let retries = {
            let mut job = job.borrow_mut();
            job.retries += 1;
            job.retries
        };
        if retries > MAX_RETRIES {
            unavailable(format!(
                "the page kept scrolling during the capture (wheel input over the window?): \
                 painted at {painted:?}, wanted y = {wanted}"
            ));
        }
        begin_tile(window, job, index);
        return;
    }
    let image = match window.render_to_image() {
        Ok(image) => image,
        Err(err) => unavailable(format!("offscreen capture failed: {err:#}")),
    };
    let (width, height) = image.dimensions();
    let image = Rgba8Image {
        width,
        height,
        data: image.into_raw(),
    };
    let next = {
        let mut job = job.borrow_mut();
        if job.scale.is_some_and(|s| s != scale) {
            unavailable(format!(
                "the window's scale factor changed during the capture ({:?} → {scale})",
                job.scale
            ));
        }
        job.scale = Some(scale);
        job.captures.push(Capture {
            scroll: painted,
            image,
        });
        (index + 1 < job.tiles.len()).then_some(index + 1)
    };
    match next {
        Some(next) => begin_tile(window, job, next),
        None => {
            let code = match finish(&job.borrow()) {
                Ok(code) => code,
                Err(err) => {
                    eprintln!("ferrite: --compare-backends: {err:#}");
                    EXIT_ERROR
                }
            };
            exit(code);
        }
    }
}

/// Render the software tiles, stitch, compare, write the outputs. Returns the
/// exit status.
fn finish(job: &Job) -> anyhow::Result<u8> {
    let scale = job.scale.unwrap_or(1.0);
    let (w, h) = job.options.size;
    let glyphs: Arc<dyn GlyphRasterizer> = job.text.clone();
    let mut gpui_tiles = Vec::new();
    let mut software_tiles = Vec::new();
    for capture in &job.captures {
        let viewport = Rect {
            origin: capture.scroll,
            size: Size::new(w, h),
        };
        let params = frame_params(&job.list, viewport, scale);
        let rendered = software::render(&job.list, &params, glyphs.clone());
        if (rendered.width, rendered.height) != (capture.image.width, capture.image.height) {
            anyhow::bail!(
                "the GPUI capture is {}x{} device px but the software render is {}x{} \
                 (scale factor {scale})",
                capture.image.width,
                capture.image.height,
                rendered.width,
                rendered.height
            );
        }
        let row = (capture.scroll.y * scale).round().max(0.0) as u32;
        gpui_tiles.push((row, &capture.image));
        software_tiles.push((row, rendered));
    }
    let width = gpui_tiles.first().map_or(0, |(_, t)| t.width);
    let gpui = backend_diff::stitch(width, &gpui_tiles).context("stitching the GPUI tiles")?;
    let software_refs: Vec<(u32, &Rgba8Image)> =
        software_tiles.iter().map(|(row, t)| (*row, t)).collect();
    let software =
        backend_diff::stitch(width, &software_refs).context("stitching the software tiles")?;

    // Fixed and sticky content appears in every capture, placed for each
    // capture's scroll position.
    let viewports: Vec<Rect> = job
        .captures
        .iter()
        .map(|c| Rect {
            origin: c.scroll,
            size: Size::new(w, h),
        })
        .collect();
    let mut regions = backend_diff::regions_at(&job.list, &GPUI_CAPABILITIES, &viewports);
    annotate_dilation(&mut regions, &job.list, &job.text);
    let report = backend_diff::compare(&gpui, &software, &regions, scale)
        .context("the stitched images differ in size")?;
    let diff = backend_diff::diff_image(&gpui, &software).context("building the diff image")?;
    let header = vec![
        format!(
            "Display list: {}; canvas {}x{} CSS px; {} items, {} images.",
            job.source_description,
            job.list.canvas_size.width,
            job.list.canvas_size.height,
            job.list.items.len(),
            job.list.images.len()
        ),
        format!(
            "Window: {w}x{h} logical px at scale factor {scale}; {} viewport capture(s) at scroll y = {}.",
            job.captures.len(),
            job.captures
                .iter()
                .map(|c| c.scroll.y.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "Software render: the same viewports at the same scale, glyphs from the same GPUI text system."
            .to_owned(),
        format!(
            "diff.png: faint gray where the images agree, red where they differ (channel delta x {}, \
             saturating at 32).",
            backend_diff::DIFF_AMPLIFICATION
        ),
        String::new(),
        "Light text: on macOS GPUI thickens glyphs by a dilation level derived from the text color \
         (\"GPUI dilation N\" in the region list); the software backend requests the same level \
         (GlyphRasterizer::dilation_for_color), so both rasterize identical glyphs."
            .to_owned(),
        String::new(),
        "Known differences (not bugs in either backend; see ferrite::backend_diff):".to_owned(),
        "  - Corners: where two border colors meet, GPUI's path rasterizer and tiny-skia anti-alias the \
         diagonal slightly differently; rounded corners differ in coverage by a few units."
            .to_owned(),
        "  - Fractional edges: both backends snap axis-aligned fills, borders, images and rectangular clips \
         to whole device pixels (GPUI's rules); shadows and rounded-corner coverage are not snapped and can \
         differ by a fraction of a pixel."
            .to_owned(),
        "  - Filtering: magnified images and 2-stop gradients interpolate in slightly different \
         precision (deltas of a few units)."
            .to_owned(),
    ];
    let text = report.to_text(&regions, &DEFAULT_THRESHOLDS, &header);
    let mut failures = report.failures(&regions, &DEFAULT_THRESHOLDS);
    // Fixed content must sit at the same viewport position in every GPUI
    // capture (CSS Position 3 §2.3), whatever the scroll offset, and so
    // must the sticky footer, pulled up to the viewport's bottom (§3.4).
    let probes = [
        ("the fixed badge's dot", backend_diff::fixed_badge_probe(w)),
        ("the sticky footer", backend_diff::sticky_footer_probe(h)),
    ];
    let probed = if job.demo { &job.captures[..] } else { &[] };
    for (what, (probe, expected)) in probes {
        let expected = expected.to_rgba8();
        for capture in probed {
            let at = (
                (probe.x * scale).round().max(0.0) as u32,
                (probe.y * scale).round().max(0.0) as u32,
            );
            let got = capture.image.pixel(at.0, at.1);
            let close = got.is_some_and(|p| (0..3).all(|c| p[c].abs_diff(expected[c]) <= 8));
            if !close {
                failures.push(format!(
                    "the GPUI capture at scroll y = {} shows {got:?} at {what} (viewport \
                     {probe:?}), not {expected:?}",
                    capture.scroll.y
                ));
            }
        }
    }

    let dir = &job.options.out_dir;
    write_png(&dir.join("gpui.png"), &gpui)?;
    write_png(&dir.join("software.png"), &software)?;
    write_png(&dir.join("diff.png"), &diff)?;
    write_file(&dir.join("stats.txt"), text.as_bytes())?;

    println!(
        "compare-backends: {}x{} px, max delta {}, differing > 2: {:.3}%, > 8: {:.3}%, > 32: {:.3}% -> {} \
         (wrote {})",
        report.width,
        report.height,
        report.total.max_delta,
        report.total.share(0) * 100.0,
        report.total.share(1) * 100.0,
        report.total.share(2) * 100.0,
        if failures.is_empty() { "PASS" } else { "FAIL" },
        dir.display()
    );
    for failure in &failures {
        println!("  - {failure}");
    }
    Ok(if failures.is_empty() {
        0
    } else {
        EXIT_THRESHOLD
    })
}

/// Append the glyph dilation GPUI's text system applies to each text
/// region's color, so the report shows which text GPUI thickens.
fn annotate_dilation(
    regions: &mut [backend_diff::Region],
    list: &DisplayList,
    text: &GpuiTextSystem,
) {
    for region in regions {
        if let Some(DisplayItem::Text(run)) = list.items.get(region.item) {
            let c = run.color.sanitized();
            let color: gpui::Hsla = gpui::Rgba {
                r: c.r,
                g: c.g,
                b: c.b,
                a: c.a,
            }
            .into();
            let level = text.platform().glyph_dilation_for_color(color);
            region.detail.push_str(&format!(", GPUI dilation {level}"));
        }
    }
}

fn write_png(path: &Path, image: &Rgba8Image) -> anyhow::Result<()> {
    let png = image
        .encode_png()
        .with_context(|| format!("encoding {}", path.display()))?;
    write_file(path, &png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_page() {
        assert_eq!(tile_offsets(500.0, 768.0), vec![0.0]);
        assert_eq!(tile_offsets(768.0, 768.0), vec![0.0]);
        assert_eq!(tile_offsets(1000.0, 400.0), vec![0.0, 400.0, 600.0]);
        assert_eq!(tile_offsets(1200.0, 400.0), vec![0.0, 400.0, 800.0]);
        assert_eq!(tile_offsets(1239.45, 768.0), vec![0.0, 471.0]);
        assert_eq!(tile_offsets(768.5, 768.0), vec![0.0]);
        assert_eq!(tile_offsets(f32::NAN, 400.0), vec![0.0]);
        assert_eq!(tile_offsets(1000.0, 0.0), vec![0.0]);
        assert!(tile_offsets(1.0e9, 200.0).len() <= 1025);
    }
}
