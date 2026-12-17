//! How many display items honest long pages have, and what a frame of them
//! costs on the UI thread: the numbers `MAX_ITEMS` is set from.
//!
//! ```text
//! cargo run --release -p ferrite-compositor --no-default-features --example long_pages -- spec 15
//! cargo run --release -p ferrite-compositor --no-default-features --example long_pages -- table 100000
//! cargo run --release -p ferrite-compositor --no-default-features --example long_pages -- log 500000
//! ```
//!
//! Prints the items the engine paints for the page (and its size in bytes),
//! whether `validate_untrusted` accepts the list, the time to lay out and
//! paint it, and the time of a composited frame at the top, in the middle
//! and at the end of the page (plain: `Driver::composite` walks the whole list; indexed:
//! `composite_shared` builds the index on first use and keeps it while the
//! same `Arc` comes back), with the capabilities of the GPUI
//! backend at a 1280x800 viewport at scale 2.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use ferrite_compositor::software::SoftwareRasterizer;
use ferrite_compositor::{Capabilities, Compositor, Driver, FrameParams, RasterLayer};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CornerRadii, Rect, Size, Transform2D};
use ferrite_paint::display_list::MAX_ITEMS;
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, DisplayItem, Filter, GlyphRun, ImageData,
    ImageKey, ImageRendering, LinearGradient, RadialGradient,
};

#[derive(Default)]
struct Counting {
    calls: u64,
}

impl Compositor for Counting {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            scale_transforms: true,
            per_side_solid_borders: true,
            pixelated_images: true,
            ..Capabilities::NONE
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

const STYLE: &str = "<style>body{margin:8px;font:16px/1.4 Ahem}h2{margin:24px 0 8px;border-bottom:1px solid #999}\
p{margin:8px 0}code{background:#eee;padding:0 2px}a{color:#06c;text-decoration:underline}\
pre{background:#f6f6f6;border:1px solid #ddd;padding:6px;margin:8px 0}table{border-collapse:collapse}\
td,th{border:1px solid #ccc;padding:2px 6px}tr:nth-child(even){background:#f4f4f4}\
.line{white-space:pre}</style>";

/// A document like a specification: sections of a heading, paragraphs with
/// inline code and links, a list, a code block and a small table, up to
/// `megabytes` of HTML.
fn spec(megabytes: usize) -> String {
    let mut out = format!("<!doctype html><html><body>{STYLE}");
    let target = megabytes * 1_000_000;
    let mut n = 0u32;
    while out.len() < target {
        n += 1;
        let _ = write!(
            out,
            "<h2 id=s{n}>{n}. The <code>section-{n}</code> algorithm</h2>\
             <p>When the user agent runs the <a href='#s{n}'>steps</a> of this algorithm for an element <code>el</code>, it must \
             first let <var>result</var> be the empty list and then, for each <em>child</em> in the children of <code>el</code>, \
             append the value of the property to <var>result</var> as described in section {n}.</p>\
             <p>If the <code>flag</code> is set, return <var>result</var>; otherwise <strong>abort</strong> these steps and report an error.</p>\
             <ol><li>Let <var>a</var> be the first item.</li><li>Let <var>b</var> be the second item, if any.</li>\
             <li>Return the concatenation of <var>a</var> and <var>b</var>.</li></ol>\
             <pre>let a = first(list);\nlet b = second(list);\nreturn a + b;</pre>\
             <table><tr><th>name</th><th>value</th></tr><tr><td>x{n}</td><td>1</td></tr><tr><td>y{n}</td><td>2</td></tr></table>"
        );
    }
    out.push_str("</body></html>");
    out
}

/// A table of `rows` rows of four cells, with borders and zebra rows.
fn table(rows: usize) -> String {
    let mut out = format!("<!doctype html><html><body>{STYLE}<table>");
    for i in 0..rows {
        let _ = write!(
            out,
            "<tr><td>{i}</td><td>item {i}</td><td>{}</td><td>status</td></tr>",
            i % 97
        );
    }
    out.push_str("</table></body></html>");
    out
}

/// A log of `lines` lines in one block, one `div` a line (what a log viewer
/// or a plain-text-as-HTML dump makes).
fn log(lines: usize) -> String {
    let mut out = format!("<!doctype html><html><body>{STYLE}");
    for i in 0..lines {
        let _ = write!(
            out,
            "<div class=line>2026-12-17T10:{:02}:{:02}Z INFO request {i} served in {} ms</div>",
            (i / 60) % 60,
            i % 60,
            i % 113
        );
    }
    out.push_str("</body></html>");
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let kind = args.first().map_or("spec", String::as_str);
    let n: usize = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(1);
    let html = match kind {
        "spec" => spec(n),
        "table" => table(n),
        "log" => log(n),
        other => {
            eprintln!("unknown page {other}: spec, table or log");
            return;
        }
    };
    let (w, h) = (1280.0, 800.0);
    let started = Instant::now();
    let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(w, h));
    page.set_device_pixel_ratio(2.0);
    page.load_html(&html, "https://example.test/");
    let list = page.render();
    let built = started.elapsed();
    let mut kinds: HashMap<&'static str, usize> = HashMap::new();
    for item in &list.items {
        let name = match item {
            DisplayItem::Rect { .. } => "rect",
            DisplayItem::Text(_) => "text",
            DisplayItem::Border(_) => "border",
            DisplayItem::Image { .. } => "image",
            DisplayItem::PushClip { .. } | DisplayItem::PopClip => "clip",
            DisplayItem::PushStackingContext(_) | DisplayItem::PopStackingContext => "context",
            _ => "other",
        };
        *kinds.entry(name).or_default() += 1;
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort();
    println!(
        "{kind} {n}: {} bytes of HTML, {} items (limit {MAX_ITEMS}, {:.2} of it), canvas {}x{}, laid out and painted in {:.2?}; {kinds:?}",
        html.len(),
        list.items.len(),
        list.items.len() as f64 / MAX_ITEMS as f64,
        list.canvas_size.width,
        list.canvas_size.height,
        built
    );
    let t = Instant::now();
    let valid = list.validate_untrusted();
    println!("validate_untrusted: {valid:?} in {:.2?}", t.elapsed());

    let mut driver = Driver::new();
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    let max_y = (list.canvas_size.height - h).max(0.0);
    for (label, y) in [("top", 0.0), ("middle", max_y / 2.0), ("end", max_y)] {
        let p = FrameParams {
            viewport: Rect::new(0.0, y, w, h),
            scale: 2.0,
            clear_color: Color::WHITE,
        };
        for pass in ["plain", "indexed (first)", "indexed (kept)"] {
            let mut backend = Counting::default();
            let t = Instant::now();
            let stats = if pass == "plain" {
                driver.composite(&list, &p, &HashMap::new(), &mut backend, &mut raster)
            } else {
                driver.composite_shared(&list, &p, &HashMap::new(), &mut backend, &mut raster)
            };
            println!(
                "frame at {label} ({pass}): {:.2?}, drawn {}, culled {}, layers {} made {}, degraded {}",
                t.elapsed(),
                stats.items_drawn,
                stats.items_culled,
                stats.layers_reused + stats.layers_rasterized,
                stats.layers_rasterized,
                stats.degraded
            );
        }
    }
}
