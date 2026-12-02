//! Compositor benchmark: a synthetic Wikipedia-size display list (about 60k
//! items: text runs, cell borders with per-side widths and colors, row
//! backgrounds, a few hundred images, clips, rounded clips) composited while
//! scrolling.
//!
//! ```text
//! cargo run --release -p ferrite-compositor --example composite_bench
//! cargo run --release -p ferrite-compositor --example composite_bench -- --headless
//! ```
//!
//! - Headless (always): `Driver::composite` (linear walk) and
//!   `Driver::composite_shared` (cached `ListIndex`, the path the GPUI
//!   element uses) onto a backend that only counts calls, so the numbers
//!   are the driver's own cost: culling, structure, native/fallback routing.
//! - GPUI (unless `--headless`; needs a window server): a window whose
//!   element composites the list each frame with `GpuiCompositor`, scrolling
//!   50 CSS px per frame. The measured time is `Driver::composite_shared`
//!   plus GPUI scene building (every `paint_quad` / `paint_glyph` /
//!   `paint_image` call the backend makes), with real glyphs from the
//!   platform text system. Frame-to-frame intervals are reported too.
//!
//! Measured on macOS arm64 (10 cores, shared with other builds), release,
//! 1280×800 window at scale factor 2, 2026-12-01: the page has 60,037 items
//! (40,964 text runs with 272k glyphs, 17,368 borders, 1,161 rects, 204
//! images, 170 clips) on a 90,644 px canvas; about 500-600 items and 6-8k
//! glyphs are visible per frame.
//!
//! | Measurement | mean | p99 | max |
//! |---|---|---|---|
//! | `ListIndex::new` (once per list) | 0.5-0.8 ms | | |
//! | driver only, linear walk | 0.12-0.25 ms | 0.14-0.62 ms | |
//! | driver only, indexed walk | 0.008-0.016 ms | 0.01-0.04 ms | 1 ms (first frame) |
//! | driver + GPUI scene building, scrolling 50 px/frame | 2.0 ms | 3.5-4.0 ms | 3.7-4.2 ms |
//! | first GPUI frame (glyph rasterization, uploads) | 11-17 ms | | |
//! | one software fallback layer, 360×240 device px image | 1.2-2.3 ms | | |
//!
//! No frame of the scroll exceeded 8 ms once rounded clips around single
//! images were folded into rounded images (before: 8-14 of 600 frames at
//! 9-11 ms, each rasterizing two such fallback layers).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_compositor::{
    Capabilities, CompositeStats, Compositor, Driver, FallbackRasterizer, FrameParams, RasterLayer,
};
use ferrite_gfx::{Color, CornerRadii, FontId, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    Filter, Glyph, GlyphRun, ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
};

/// Page width and the viewport used by both modes (CSS px).
const PAGE_WIDTH: f32 = 1280.0;
const VIEWPORT: Size = Size::new(1280.0, 800.0);
/// Scroll distance per frame (a brisk trackpad fling).
const SCROLL_STEP: f32 = 50.0;
const TARGET_ITEMS: usize = 60_000;

/// A tiny deterministic generator (xorshift), so every run builds the same page.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// Glyphs to build runs from: one shaped sample line (ids and pen
/// positions at `size`).
struct GlyphSource {
    font: FontId,
    size: f32,
    glyphs: Vec<(GlyphId, f32)>,
    width: f32,
}

impl GlyphSource {
    /// A run of about `n` glyphs starting at `(x, baseline)`.
    fn run(&self, rng: &mut Rng, x: f32, baseline: f32, n: usize, color: Color) -> GlyphRun {
        let len = self.glyphs.len().max(1);
        let start = rng.below(len as u64) as usize;
        let mut glyphs = Vec::with_capacity(n);
        let mut pen = x;
        for i in 0..n {
            let (id, gx) = self.glyphs[(start + i) % len];
            let (_, next_x) = self
                .glyphs
                .get((start + i) % len + 1)
                .copied()
                .unwrap_or((id, self.width));
            glyphs.push(Glyph {
                id,
                origin: Point::new(pen, baseline),
            });
            pen += (next_x - gx).max(0.0);
        }
        GlyphRun {
            font: self.font,
            size: self.size,
            color,
            glyphs,
            bounds: Rect::new(x, baseline - self.size, pen - x, self.size * 1.3),
            is_color: false,
        }
    }
}

fn side(width: f32, color: Color) -> BorderSide {
    BorderSide {
        width,
        color,
        style: if width > 0.0 {
            BorderStyle::Solid
        } else {
            BorderStyle::None
        },
    }
}

fn thumbnail(seed: u64) -> ImageData {
    let mut rng = Rng(seed | 1);
    let n = 48u32;
    let mut rgba = Vec::with_capacity((n * n * 4) as usize);
    let base = [
        rng.below(256) as u8,
        rng.below(256) as u8,
        rng.below(256) as u8,
    ];
    for y in 0..n {
        for x in 0..n {
            rgba.extend([
                base[0].wrapping_add((x * 3) as u8),
                base[1].wrapping_add((y * 3) as u8),
                base[2],
                255,
            ]);
        }
    }
    ImageData {
        width: n,
        height: n,
        rgba,
    }
}

/// The synthetic page: sections of paragraphs (up to six runs per line,
/// alternating with link color), wide tables (8 columns, per-cell
/// bottom/right borders in two colors, zebra rows, a link and a plain run
/// per cell, clipped to the table), and
/// image galleries (thumbnails, some in rounded clips, captions), until
/// [`TARGET_ITEMS`] items.
fn synthetic_page(text: &GlyphSource) -> DisplayList {
    let mut list = DisplayList::new(Size::new(PAGE_WIDTH, 0.0), Color::WHITE);
    let mut rng = Rng(0x5eed_f00d);
    for k in 0..30u64 {
        list.images.insert(ImageKey(k), Arc::new(thumbnail(k + 1)));
    }
    let ink = Color::from_rgba8(0x20, 0x21, 0x22, 255);
    let link = Color::from_rgba8(0x33, 0x66, 0xcc, 255);
    let gray = Color::from_rgba8(0xa2, 0xa9, 0xb1, 255);
    let light = Color::from_rgba8(0xc8, 0xcc, 0xd1, 255);
    let zebra = Color::from_rgba8(0xf8, 0xf9, 0xfa, 255);
    let (left, content) = (40.0, PAGE_WIDTH - 80.0);
    let line_h = 22.0;
    let mut y = 20.0;
    let mut images = 0usize;
    let mut section = 0u64;
    while list.items.len() < TARGET_ITEMS {
        section += 1;
        // Heading and paragraphs.
        list.push(DisplayItem::Text(text.run(
            &mut rng,
            left,
            y + 24.0,
            18,
            ink,
        )));
        list.push(DisplayItem::Rect {
            rect: Rect::new(left, y + 32.0, content, 1.0),
            radii: CornerRadii::ZERO,
            color: gray,
        });
        y += 44.0;
        for _ in 0..(6 + rng.below(8)) {
            let mut x = left;
            for run in 0..6 {
                let n = 6 + rng.below(24) as usize;
                let color = if run % 2 == 1 { link } else { ink };
                let r = text.run(&mut rng, x, y + 16.0, n, color);
                x = r.bounds.max_x() + 4.0;
                list.push(DisplayItem::Text(r));
                if x > left + content - 100.0 {
                    break;
                }
            }
            y += line_h;
        }
        y += 12.0;
        // A table.
        {
            let (cols, rows) = (8, 12 + rng.below(20) as usize);
            let (cw, ch) = (content / cols as f32, 26.0);
            let table = Rect::new(left, y, content, rows as f32 * ch);
            list.push(DisplayItem::PushClip {
                rect: table,
                radii: CornerRadii::ZERO,
            });
            for r in 0..rows {
                let ry = y + r as f32 * ch;
                if r % 2 == 1 {
                    list.push(DisplayItem::Rect {
                        rect: Rect::new(left, ry, content, ch),
                        radii: CornerRadii::ZERO,
                        color: zebra,
                    });
                }
                for c in 0..cols {
                    let cell = Rect::new(left + c as f32 * cw, ry, cw, ch);
                    list.push(DisplayItem::Border(Border {
                        rect: cell,
                        radii: CornerRadii::ZERO,
                        top: side(if r == 0 { 1.0 } else { 0.0 }, gray),
                        right: side(1.0, light),
                        bottom: side(1.0, gray),
                        left: side(if c == 0 { 1.0 } else { 0.0 }, light),
                    }));
                    // A link and a plain run per cell.
                    let n = 3 + rng.below(6) as usize;
                    let first = text.run(&mut rng, cell.x() + 6.0, ry + 18.0, n, link);
                    let x = first.bounds.max_x() + 4.0;
                    list.push(DisplayItem::Text(first));
                    let n = 2 + rng.below(5) as usize;
                    list.push(DisplayItem::Text(text.run(&mut rng, x, ry + 18.0, n, ink)));
                }
            }
            list.push(DisplayItem::PopClip);
            y += table.height() + 16.0;
        }
        // A gallery.
        if section.is_multiple_of(3) && images < 300 {
            for i in 0..6 {
                let r = Rect::new(left + i as f32 * 200.0, y, 180.0, 120.0);
                let key = ImageKey(rng.below(30));
                let rounded = i % 3 == 0;
                if rounded {
                    list.push(DisplayItem::PushClip {
                        rect: r,
                        radii: CornerRadii::uniform(10.0),
                    });
                }
                list.push(DisplayItem::Image {
                    rect: r,
                    clip: r,
                    radii: CornerRadii::ZERO,
                    image: key,
                    rendering: ImageRendering::Auto,
                });
                if rounded {
                    list.push(DisplayItem::PopClip);
                }
                list.push(DisplayItem::Text(text.run(
                    &mut rng,
                    r.x(),
                    r.max_y() + 18.0,
                    12,
                    ink,
                )));
                images += 1;
            }
            y += 150.0;
        }
    }
    list.canvas_size = Size::new(PAGE_WIDTH, y.ceil() + 20.0);
    list
}

/// A backend that only counts calls: the driver's own cost.
#[derive(Default)]
struct Counting {
    calls: u64,
}

impl Compositor for Counting {
    fn capabilities(&self) -> Capabilities {
        // What the GPUI backend declares.
        #[cfg(feature = "gpui")]
        {
            ferrite_compositor::gpui_backend::GPUI_CAPABILITIES
        }
        #[cfg(not(feature = "gpui"))]
        {
            Capabilities {
                scale_transforms: true,
                per_side_solid_borders: true,
                pixelated_images: true,
                ..Capabilities::NONE
            }
        }
    }
    fn begin_frame(&mut self, _: &FrameParams) {}
    fn end_frame(&mut self) {}
    fn fill_rect(&mut self, _: Rect, _: &CornerRadii, _: Color) {
        self.calls += 1;
    }
    fn draw_border(&mut self, _: &Border) {
        self.calls += 1;
    }
    fn draw_linear_gradient(&mut self, _: &LinearGradient) {
        self.calls += 1;
    }
    fn draw_radial_gradient(&mut self, _: &RadialGradient) {
        self.calls += 1;
    }
    fn draw_conic_gradient(&mut self, _: &ConicGradient) {
        self.calls += 1;
    }
    fn draw_box_shadow(&mut self, _: &BoxShadow) {
        self.calls += 1;
    }
    fn draw_glyphs(&mut self, run: &GlyphRun) {
        self.calls += run.glyphs.len() as u64;
    }
    fn draw_image(
        &mut self,
        _: ImageKey,
        _: &Arc<ImageData>,
        _: Rect,
        _: Rect,
        _: &CornerRadii,
        _: ImageRendering,
    ) {
        self.calls += 1;
    }
    fn push_clip(&mut self, _: Rect, _: &CornerRadii) {}
    fn pop_clip(&mut self) {}
    fn push_transform(&mut self, _: &Transform2D) {}
    fn pop_transform(&mut self) {}
    fn push_group(&mut self, _: Rect, _: f32, _: BlendMode, _: &[Filter]) {}
    fn pop_group(&mut self) {}
    fn draw_layer(&mut self, _: u64, _: &RasterLayer, _: Rect, _: f32) {
        self.calls += 1;
    }
}

/// Fallback layers in the headless run: a cheap stand-in (a 1×1 layer), so
/// the driver's numbers exclude rasterization.
struct BlankLayers;

impl FallbackRasterizer for BlankLayers {
    fn rasterize(
        &mut self,
        _: &[DisplayItem],
        _: &BTreeMap<ImageKey, Arc<ImageData>>,
        _: &Transform2D,
        bounds: Rect,
        scale: f32,
    ) -> Option<RasterLayer> {
        let _ = (bounds, scale);
        Some(RasterLayer {
            width: 1,
            height: 1,
            pixels: Arc::new(vec![0; 4]),
            scale: 1.0,
            content_hash: 0,
        })
    }
}

/// Per-frame timings.
#[derive(Default)]
struct Timings(Vec<Duration>);

impl Timings {
    fn report(&self, label: &str) {
        let mut v: Vec<f64> = self.0.iter().map(|d| d.as_secs_f64() * 1e3).collect();
        if v.is_empty() {
            println!("{label}: no frames");
            return;
        }
        v.sort_by(f64::total_cmp);
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        let over = v.iter().filter(|&&ms| ms > 8.0).count();
        let budget = if label.contains("interval") {
            String::new()
        } else {
            format!(", {over} over 8 ms")
        };
        println!(
            "{label}: {} frames, mean {mean:.3} ms, p50 {:.3}, p95 {:.3}, p99 {:.3}, max {:.3}{budget}",
            v.len(),
            at(0.5),
            at(0.95),
            at(0.99),
            at(1.0)
        );
    }
}

fn scroll_positions(canvas: f32, frames: usize, jumpy: bool) -> Vec<f32> {
    let max = (canvas - VIEWPORT.height).max(0.0);
    let mut rng = Rng(42);
    (0..frames)
        .map(|i| {
            if jumpy {
                (rng.below(max as u64 + 1)) as f32
            } else {
                (i as f32 * SCROLL_STEP) % max.max(1.0)
            }
        })
        .collect()
}

fn params(scroll: f32) -> FrameParams {
    FrameParams {
        viewport: Rect {
            origin: Point::new(0.0, scroll),
            size: VIEWPORT,
        },
        scale: 2.0,
        clear_color: Color::WHITE,
    }
}

fn describe(list: &DisplayList) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut glyphs = 0usize;
    for item in &list.items {
        let kind = match item {
            DisplayItem::Text(run) => {
                glyphs += run.glyphs.len();
                "text runs"
            }
            DisplayItem::Rect { .. } => "rects",
            DisplayItem::Border(_) => "borders",
            DisplayItem::Image { .. } => "images",
            DisplayItem::PushClip { .. } => "clips",
            _ => "other",
        };
        *counts.entry(kind).or_default() += 1;
    }
    println!(
        "page: {} items ({}), {glyphs} glyphs, canvas {}x{} CSS px, viewport {}x{} at scale 2",
        list.items.len(),
        counts
            .iter()
            .map(|(k, v)| format!("{v} {k}"))
            .collect::<Vec<_>>()
            .join(", "),
        list.canvas_size.width,
        list.canvas_size.height,
        VIEWPORT.width,
        VIEWPORT.height
    );
}

fn headless(list: &Arc<DisplayList>) {
    let t = Instant::now();
    let index = ferrite_compositor::ListIndex::new(&list.items);
    println!(
        "ListIndex::new: {:.3} ms ({} spans)",
        t.elapsed().as_secs_f64() * 1e3,
        index.span_count()
    );
    // What one fallback layer costs: every rounded-clip range rasterized by
    // the software backend at scale 2.
    let mut raster = ferrite_compositor::software::SoftwareRasterizer::new(Arc::new(
        ferrite_gfx::test_font::AhemFont,
    ));
    let mut layers = Timings::default();
    for (i, item) in list.items.iter().enumerate() {
        if let DisplayItem::PushClip { rect, radii } = item
            && !radii.is_zero()
            && let Some(range) = list.items.get(i..i + 3)
        {
            let t = Instant::now();
            let _ = raster.rasterize(range, &list.images, &Transform2D::IDENTITY, *rect, 2.0);
            layers.0.push(t.elapsed());
        }
    }
    layers.report("software fallback layer (rounded-clip image, 360x240 device px)");
    for (jumpy, name) in [(false, "scrolling"), (true, "random jumps")] {
        let positions = scroll_positions(list.canvas_size.height, 600, jumpy);
        let mut stats = CompositeStats::default();
        for shared in [false, true] {
            let mut driver = Driver::new();
            let mut backend = Counting::default();
            let mut times = Timings::default();
            for &y in &positions {
                let t = Instant::now();
                stats = if shared {
                    driver.composite_shared(
                        list,
                        &params(y),
                        &HashMap::new(),
                        &mut backend,
                        &mut BlankLayers,
                    )
                } else {
                    driver.composite(
                        list,
                        &params(y),
                        &HashMap::new(),
                        &mut backend,
                        &mut BlankLayers,
                    )
                };
                times.0.push(t.elapsed());
            }
            times.report(&format!(
                "driver only, {name}, {}",
                if shared {
                    "composite_shared (indexed)"
                } else {
                    "composite (linear)"
                }
            ));
        }
        println!("  last frame: {stats:?}");
    }
}

#[cfg(feature = "gpui")]
mod window {
    //! The GPUI half: a window whose element composites the page with the
    //! GPUI backend every frame while scrolling.

    use std::cell::RefCell;
    use std::rc::Rc;

    use ferrite_compositor::gpui_backend::{GpuiCompositor, GpuiTextSystem, ImageResources};
    use ferrite_compositor::software::SoftwareRasterizer;
    use ferrite_gfx::{FamilyName, FontDescriptor, GenericFamily, TextMeasurer};
    use gpui::{
        App, AppContext, Application, Bounds, Context, Element, ElementId, GlobalElementId,
        InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Render, Style, Styled,
        Window, WindowBounds, WindowOptions, div, px, relative, size,
    };

    use super::*;

    const WARMUP: usize = 10;
    const FRAMES: usize = 600;

    pub fn glyphs(text: &GpuiTextSystem) -> GlyphSource {
        let font = text.resolve_font(&FontDescriptor {
            families: vec![FamilyName::Generic(GenericFamily::SansSerif)],
            ..FontDescriptor::default()
        });
        let sample = "The quick brown fox jumps over the lazy dog. Wikipedia is a free online \
                      encyclopedia, written and maintained by a community of volunteers through \
                      open collaboration; 1234567890 (citation needed).";
        let size = 15.0;
        let shaped = text.shape(sample, font, size);
        let glyphs: Vec<(GlyphId, f32)> = shaped
            .glyphs
            .iter()
            .filter(|g| g.font == font)
            .map(|g| (g.id, g.x))
            .collect();
        GlyphSource {
            font,
            size,
            glyphs,
            width: shaped.width,
        }
    }

    struct State {
        list: Arc<DisplayList>,
        text: Arc<GpuiTextSystem>,
        driver: Driver,
        resources: ImageResources,
        fallback: SoftwareRasterizer,
        frame: usize,
        positions: Vec<f32>,
        composite: Timings,
        /// (time, scroll, stats) of the slowest frames.
        slowest: Vec<(Duration, f32, CompositeStats)>,
        intervals: Timings,
        last_paint: Option<Instant>,
        first: Option<Duration>,
        stats: CompositeStats,
    }

    struct Page(Rc<RefCell<State>>);

    impl Element for Page {
        type RequestLayoutState = ();
        type PrepaintState = ();

        fn id(&self) -> Option<ElementId> {
            None
        }
        fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
            None
        }
        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            let mut style = Style::default();
            style.size.width = relative(1.).into();
            style.size.height = relative(1.).into();
            (window.request_layout(style, [], cx), ())
        }
        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            _: &mut Window,
            _: &mut App,
        ) {
        }
        fn paint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _: &mut (),
            _: &mut (),
            window: &mut Window,
            _: &mut App,
        ) {
            let Ok(mut state) = self.0.try_borrow_mut() else {
                return;
            };
            let state = &mut *state;
            let now = Instant::now();
            if let Some(last) = state.last_paint.replace(now)
                && state.frame > WARMUP
            {
                state.intervals.0.push(now - last);
            }
            let y = state.positions.get(state.frame).copied().unwrap_or(0.0);
            let element = Rect::new(
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            );
            let params = FrameParams {
                viewport: Rect {
                    origin: Point::new(0.0, y),
                    size: Size::new(element.width(), element.height()),
                },
                scale: window.scale_factor(),
                clear_color: Color::WHITE,
            };
            let t = Instant::now();
            {
                let mut backend =
                    GpuiCompositor::new(window, &state.text, &mut state.resources, element, 1.0);
                state.stats = state.driver.composite_shared(
                    &state.list,
                    &params,
                    &HashMap::new(),
                    &mut backend,
                    &mut state.fallback,
                );
            }
            let dt = t.elapsed();
            if state.frame == 0 {
                state.first = Some(dt);
            } else if state.frame > WARMUP {
                state.composite.0.push(dt);
                state.slowest.push((dt, y, state.stats));
                state.slowest.sort_by_key(|a| std::cmp::Reverse(a.0));
                state.slowest.truncate(5);
            }
            state.frame += 1;
            if state.frame > state.positions.len() {
                println!(
                    "GPUI window {}x{} logical px at scale factor {}",
                    element.width(),
                    element.height(),
                    window.scale_factor()
                );
                if let Some(first) = state.first {
                    println!(
                        "first frame (glyph rasterization, image uploads): {:.3} ms",
                        first.as_secs_f64() * 1e3
                    );
                }
                state
                    .composite
                    .report("Driver::composite_shared + GPUI scene building, scrolling");
                state
                    .intervals
                    .report("frame-to-frame interval (display-bound)");
                for (dt, y, stats) in &state.slowest {
                    println!(
                        "  slow frame: {:.3} ms at scroll {y}: {stats:?}",
                        dt.as_secs_f64() * 1e3
                    );
                }
                println!("  last frame: {:?}", state.stats);
                std::process::exit(0);
            }
            window.request_animation_frame();
        }
    }

    struct Root(Rc<RefCell<State>>);

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(Page(self.0.clone()))
        }
    }

    pub fn run() {
        let platform = gpui_platform::current_platform(false);
        let text = Arc::new(GpuiTextSystem::new(platform.text_system()));
        let list = Arc::new(synthetic_page(&glyphs(&text)));
        describe(&list);
        headless(&list);
        let positions = scroll_positions(list.canvas_size.height, FRAMES + WARMUP, false);
        let glyph_source: Arc<dyn ferrite_gfx::GlyphRasterizer> = text.clone();
        let state = Rc::new(RefCell::new(State {
            list,
            text,
            driver: Driver::new(),
            resources: ImageResources::default(),
            fallback: SoftwareRasterizer::new(glyph_source),
            frame: 0,
            positions,
            composite: Timings::default(),
            slowest: Vec::new(),
            intervals: Timings::default(),
            last_paint: None,
            first: None,
            stats: CompositeStats::default(),
        }));
        Application::with_platform(platform).run(move |cx: &mut App| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(VIEWPORT.width), px(VIEWPORT.height)),
                    cx,
                ))),
                ..Default::default()
            };
            let state = state.clone();
            if let Err(err) = cx.open_window(options, move |_, cx| cx.new(|_| Root(state))) {
                eprintln!("cannot open a window: {err:#}");
                std::process::exit(3);
            }
            cx.activate(true);
        });
    }
}

/// Ahem glyphs for the headless-only run (no platform text system).
fn ahem_glyphs() -> GlyphSource {
    let size = 15.0;
    let sample = "The quick brown fox jumps over the lazy dog. Wikipedia is a free encyclopedia.";
    GlyphSource {
        font: ferrite_gfx::test_font::AHEM_FONT_ID,
        size,
        glyphs: sample
            .chars()
            .enumerate()
            .map(|(i, c)| (GlyphId(c as u32), i as f32 * size * 0.5))
            .collect(),
        width: sample.chars().count() as f32 * size * 0.5,
    }
}

fn main() {
    let headless_only = std::env::args().any(|a| a == "--headless");
    #[cfg(feature = "gpui")]
    if !headless_only {
        window::run();
        return;
    }
    let _ = headless_only;
    let list = Arc::new(synthetic_page(&ahem_glyphs()));
    describe(&list);
    headless(&list);
}
