//! Hostile documents through the whole pipeline (parse → style → layout →
//! paint → software compositor), Milestone 3 edition: grid track and span
//! counts in the millions, 100,000 flex and grid items, 200-level nested
//! flex/grid/subgrid containers, huge gaps and percentages, NaN-producing
//! `calc()`, huge `border-image` slices, million-point `clip-path`
//! polygons, deep isolation/blend/clip-path nesting, and deeply nested XML
//! entities and elements.
//!
//! Each document must render within a time budget without panicking (the
//! engine catches panics and shows a crash page, so a panic hook records
//! them per thread), and the display list must be balanced with finite
//! geometry and a bounded number of items. Memory is bounded indirectly:
//! the clamps these cases exercise (grid track and line limits, layout
//! length clamps, compositor surface caps) bound every allocation that
//! scales with a hostile number.
//!
//! The release budget is what the brief asks of the engine ("within
//! seconds"); unoptimized test builds get eight times as much. It is loose
//! on purpose: the test harness renders these documents in parallel,
//! often on a machine busy with other builds, and the largest ones (100,000
//! flex items with distinct inline styles) take 1.5–2 s on a quiet one;
//! the super-linear steps these cases guard against take minutes at these
//! sizes. Each check prints its per-stage times.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::Cell;
use std::fmt::Write as _;
use std::sync::{Arc, Once, mpsc};
use std::time::{Duration, Instant};

use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_paint::DisplayList;
use ferrite_tests::render::rasterize;

/// Release-build budget for one document (load, render and rasterize).
const BUDGET: Duration = Duration::from_secs(10);
/// Upper bound on display items for any of these documents.
const MAX_ITEMS: usize = 2_000_000;

thread_local! {
    static PANICKED: Cell<bool> = const { Cell::new(false) };
}

fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            PANICKED.with(|p| p.set(true));
            previous(info);
        }));
    });
}

fn budget() -> Duration {
    if cfg!(debug_assertions) {
        BUDGET * 8
    } else {
        BUDGET
    }
}

enum Doc {
    Html(String),
    Xhtml(String),
}

struct Outcome {
    elapsed: Duration,
    /// Parse, restyle, layout, paint and rasterization times.
    stages: [Duration; 5],
    panicked: bool,
    list: Arc<DisplayList>,
    content: Size,
}

/// Loads and renders `doc` on a thread with the engine's stack size, and
/// rasterizes the first viewport and the last one.
fn render(doc: Doc) -> Outcome {
    install_panic_hook();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("hostile".into())
        .stack_size(64 << 20)
        .spawn(move || {
            let start = Instant::now();
            let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
            match &doc {
                Doc::Html(html) => page.load_html(html, "https://hostile.test/"),
                Doc::Xhtml(xml) => page.load_bytes(
                    xml.as_bytes(),
                    "application/xhtml+xml",
                    "https://hostile.test/",
                ),
            }
            let list = page.render();
            let content = page.content_size();
            let raster = Instant::now();
            let _ = rasterize(&list);
            let t = page.timings();
            let stages = [
                t.parse,
                t.restyle_total,
                t.layout_total,
                t.paint_total,
                raster.elapsed(),
            ];
            let elapsed = start.elapsed();
            let panicked = PANICKED.with(Cell::get);
            let _ = tx.send(Outcome {
                elapsed,
                stages,
                panicked,
                list,
                content,
            });
        })
        .expect("spawn");
    // Twice the budget before giving up on a hung render (the thread is
    // leaked; the test fails either way).
    rx.recv_timeout(budget() * 2)
        .unwrap_or_else(|_| panic!("did not finish within {:?}", budget() * 2))
}

fn check(name: &str, doc: Doc) -> Outcome {
    let out = render(doc);
    let [parse, restyle, layout, paint, raster] = out.stages;
    eprintln!(
        "{name}: {:?} (parse {parse:?}, restyle {restyle:?}, layout {layout:?}, paint {paint:?}, \
         raster {raster:?}), {} items, canvas {}×{}",
        out.elapsed,
        out.list.items.len(),
        out.content.width,
        out.content.height
    );
    assert!(!out.panicked, "{name}: the engine panicked");
    assert!(
        out.elapsed < budget(),
        "{name}: took {:?} (budget {:?})",
        out.elapsed,
        budget()
    );
    assert!(
        out.content.width.is_finite() && out.content.height.is_finite(),
        "{name}: non-finite content size {:?}",
        out.content
    );
    out.list
        .validate()
        .unwrap_or_else(|e| panic!("{name}: invalid display list: {e}"));
    assert!(
        out.list.items.len() <= MAX_ITEMS,
        "{name}: {} display items",
        out.list.items.len()
    );
    out
}

fn html(body: &str) -> Doc {
    Doc::Html(format!(
        "<!DOCTYPE html><style>body{{font:10px/1 Ahem}}</style><body>{body}</body>"
    ))
}

// ---------------------------------------------------------------------------
// Grid
// ---------------------------------------------------------------------------

#[test]
fn grid_repeat_a_million_tracks() {
    check(
        "repeat(1000000, 1px)",
        html(
            "<div style='display:grid;grid-template-columns:repeat(1000000,1px);\
             grid-template-rows:repeat(1000000,1px) repeat(1000000,[a] 2px)'>\
             <div>a</div><div style='grid-column:-1'>b</div>\
             <div style='grid-column:999999 / span 5;grid-row:a 1000000'>c</div>\
             <div style='grid-area:auto / auto / span 1000000 / span 1000000'>d</div>\
             </div>\
             <div style='display:grid;grid-template-columns:repeat(1000000,minmax(0,1fr) [x] auto)'>\
             <div>e</div><div style='grid-column:x -1'>f</div></div>",
        ),
    );
}

#[test]
fn grid_huge_spans_and_line_numbers() {
    let mut items = String::new();
    for i in 0..200 {
        let _ = write!(
            items,
            "<div style='grid-row:span 100000;grid-column:span {}'>x</div>\
             <div style='grid-row:{} / -100000'>y</div>\
             <div style='grid-column:n {i} / span m 100000'>z</div>",
            100_000 - i,
            100_000 + i
        );
    }
    check(
        "grid-row: span 100000",
        html(&format!(
            "<div style='display:grid;grid-auto-flow:row dense;grid-auto-rows:1px;\
             grid-auto-columns:minmax(1px,auto);grid-template-columns:[n] 1px [m] 2px'>{items}</div>"
        )),
    );
}

#[test]
fn grid_auto_fill_with_tiny_tracks() {
    check(
        "repeat(auto-fill, 0.001px)",
        html(
            "<div style='display:grid;width:10000000px;\
             grid-template-columns:repeat(auto-fill,0.001px);\
             grid-template-rows:repeat(auto-fit,minmax(0,0.0001px));height:10000000px'>\
             <div>a</div><div style='grid-column:-2'>b</div></div>\
             <div style='display:grid;width:10000000px;grid-template-columns:\
             repeat(auto-fill,minmax(1px,1fr) 0px) repeat(1000000,1px)'><div>c</div></div>",
        ),
    );
}

#[test]
fn grid_with_100k_items() {
    let items = "<div>x</div>".repeat(100_000);
    check(
        "100,000 grid items",
        html(&format!(
            "<div style='display:grid;grid-template-columns:repeat(auto-fill,minmax(20px,1fr));\
             gap:1px'>{items}</div>"
        )),
    );
}

#[test]
fn grid_with_100k_items_spanning_and_dense() {
    let mut items = String::new();
    for i in 0..100_000u32 {
        let span = 1 + i % 7;
        let _ = write!(items, "<i style='grid-column:span {span}'></i>");
    }
    check(
        "100,000 dense grid items",
        html(&format!(
            "<div style='display:grid;grid-auto-flow:dense;\
             grid-template-columns:repeat(13,1fr)'>{items}</div>"
        )),
    );
}

// ---------------------------------------------------------------------------
// Flex
// ---------------------------------------------------------------------------

#[test]
fn flex_with_100k_items() {
    let mut items = String::new();
    for i in 0..100_000u32 {
        let _ = write!(
            items,
            "<div style='order:{};flex:{} 1 {}px'>x</div>",
            (i * 7919) % 1000,
            i % 3,
            i % 50
        );
    }
    check(
        "100,000 flex items (wrap)",
        html(&format!(
            "<div style='display:flex;flex-wrap:wrap;align-content:space-around;gap:1px 2px'>{items}</div>"
        )),
    );
    let items = "<span>x</span>".repeat(100_000);
    check(
        "100,000 flex items (one line, column)",
        html(&format!(
            "<div style='display:flex;flex-direction:column;height:500px'>{items}</div>"
        )),
    );
}

// ---------------------------------------------------------------------------
// Deep nesting
// ---------------------------------------------------------------------------

fn nested(levels: usize, open: &str, close: &str, leaf: &str) -> String {
    let mut s = String::with_capacity(levels * (open.len() + close.len()) + leaf.len());
    for _ in 0..levels {
        s.push_str(open);
    }
    s.push_str(leaf);
    for _ in 0..levels {
        s.push_str(close);
    }
    s
}

#[test]
fn nested_flex_200_levels() {
    check(
        "200 nested flex",
        html(&nested(
            200,
            "<div style='display:flex;flex-direction:column;min-width:min-content'><p>x</p><div style='display:inline-flex;flex-wrap:wrap'>",
            "</div></div>",
            "deep",
        )),
    );
}

#[test]
fn nested_grid_200_levels() {
    check(
        "200 nested grid",
        html(&nested(
            200,
            "<div style='display:grid;grid-template-columns:auto minmax(min-content,1fr) fit-content(50%)'><p>x</p><div style='display:inline-grid;grid-auto-flow:column'>",
            "</div></div>",
            "deep",
        )),
    );
}

#[test]
fn nested_subgrid_200_levels() {
    check(
        "200 nested subgrid",
        html(&format!(
            "<div style='display:grid;grid-template-columns:repeat(4,auto);grid-template-rows:repeat(4,auto)'>{}</div>",
            nested(
                200,
                "<div style='display:grid;grid-column:1/-1;grid-row:1/-1;grid-template-columns:subgrid [a] [b];grid-template-rows:subgrid;gap:1px'><p>x</p>",
                "</div>",
                "deep",
            )
        )),
    );
}

#[test]
fn nested_mixed_flex_grid_table_200_levels() {
    check(
        "200 nested flex/grid/table",
        html(&nested(
            70,
            "<div style='display:flex'><div style='display:grid;grid-template-columns:1fr auto'><table><tr><td>x<td>",
            "</table></div></div>",
            "deep",
        )),
    );
}

// ---------------------------------------------------------------------------
// Huge values and NaN
// ---------------------------------------------------------------------------

#[test]
fn huge_gaps_and_percentages() {
    check(
        "huge gaps and percentages",
        html(
            "<div style='display:grid;gap:1e30px 1e9%;grid-template-columns:1e9% 1e30px 1e9fr;\
             grid-template-rows:1e9% minmax(1e30px,1e30fr);width:1e9%;padding:1e9%'>\
             <div style='margin:1e9%'>a</div><div>b</div><div style='width:1e30%'>c</div></div>\
             <div style='display:flex;flex-wrap:wrap;gap:1e38px;column-gap:1e9%'>\
             <div style='flex:1e30 1e30 1e30%'>a</div><div style='flex-basis:-1e30px;min-width:1e30px'>b</div>\
             <div style='flex-grow:3.4e38;max-width:1e9%'>c</div></div>\
             <div style='display:flex;flex-direction:column;height:1e30px;gap:1e30px'>\
             <div style='flex:1e30'>a</div><div style='flex:1e-30'>b</div></div>",
        ),
    );
}

#[test]
fn nan_producing_calc() {
    let nan = "calc(infinity * 0px)";
    let inf = "calc(1px * infinity)";
    let ninf = "calc(-infinity * 1px)";
    let body = format!(
        "<div style='display:grid;grid-template-columns:{nan} {inf} minmax({ninf},{inf}) repeat(3,calc(NaN*1fr));\
         gap:{nan};width:{inf};height:{nan};padding:{nan}'>\
         <div style='margin:{nan};flex-basis:{nan}'>a</div><div style='width:calc(100% * NaN)'>b</div></div>\
         <div style='display:flex;gap:{inf} {nan};flex-wrap:wrap'>\
         <div style='flex:calc(NaN) calc(infinity) {nan};min-width:{inf};max-width:{nan}'>a</div>\
         <div style='order:calc(infinity);flex-grow:calc(1/0);flex-shrink:calc(-1/0)'>b</div></div>\
         <div style='position:relative;top:{nan};left:{inf};transform:translate({nan},{inf}) rotate(calc(NaN*1deg)) scale(calc(infinity));\
         opacity:calc(NaN);z-index:calc(infinity);border:{nan} solid;border-radius:{inf};outline:{nan} solid red;\
         box-shadow:{nan} {inf} {inf} {nan} red;filter:blur({inf}) drop-shadow({nan} {nan} {inf} red);\
         clip-path:inset({nan} {inf} round {inf});font-size:{inf};line-height:{nan};letter-spacing:{inf}'>c</div>\
         <div style='position:sticky;top:{nan};bottom:{inf};left:{ninf}'>d</div>"
    );
    check("NaN calc()", html(&body));
}

#[test]
fn huge_border_image_slices_and_tiny_tiles() {
    check(
        "border-image",
        html(
            "<div style='width:500px;height:500px;border:100px solid;\
             border-image:linear-gradient(red,blue) 1000000000 / 1e9px / 1e9px round'>a</div>\
             <div style='width:500px;height:500px;border:100px solid;\
             border-image:linear-gradient(red,blue) 1 fill / 0.0001px / 0 repeat'>b</div>\
             <div style='width:500px;height:500px;border:100px solid;\
             border-image:repeating-linear-gradient(red,blue 1px) 1% fill / 1e-30 / 1e9px space'>c</div>\
             <div style='width:10000000px;height:10000000px;border:10000000px solid;\
             border-image:linear-gradient(red,blue) 0.0001 fill / 0.0001px round'>d</div>",
        ),
    );
}

fn polygon(n: u32) -> String {
    let mut points = String::with_capacity(n as usize * 16);
    for i in 0..n {
        if i > 0 {
            points.push(',');
        }
        let _ = write!(points, "{}px {}px", i % 800, (i * 7) % 600);
    }
    format!("polygon(evenodd,{points})")
}

#[test]
fn clip_path_polygon_with_a_million_points() {
    // Beyond the parser's vertex limit (`MAX_POLYGON_POINTS`, 65,536): the
    // declaration is invalid (and reported to the compat log; see
    // `oversized_polygons_are_dropped_and_reported` in ferrite-css) and the
    // box paints unclipped.
    let out = check(
        "clip-path: polygon(1,000,000 points)",
        html(&format!(
            "<style>.c{{clip-path:{}}}</style>\
             <div class=c style='width:800px;height:600px;background:red'>a</div>",
            polygon(1_000_000)
        )),
    );
    assert!(
        !out.list
            .items
            .iter()
            .any(|i| matches!(i, ferrite_paint::DisplayItem::PushClipPath(_)))
    );
    // At the limit: a 60,000-vertex path through paint and the software
    // compositor (tiny-skia fills it with even-odd).
    let out = check(
        "clip-path: polygon(60,000 points)",
        html(&format!(
            "<style>.c{{clip-path:{}}}</style>\
             <div class=c style='width:800px;height:600px;background:red'>a</div>",
            polygon(60_000)
        )),
    );
    assert!(out.list.items.iter().any(
        |i| matches!(i, ferrite_paint::DisplayItem::PushClipPath(c) if c.verbs.len() > 60_000)
    ));
}

#[test]
fn many_huge_blur_shadows() {
    // The layout_flex_grid fuzz finding: every shadow blurred a
    // full-resolution mask of the viewport plus 3σ (σ capped at 400 device
    // px) on every side, about 65 ms each.
    let items = "<i style='box-shadow:50vw 0 200em red, inset 0 0 1e9px blue'>x</i>".repeat(2000);
    check("2,000 huge-blur shadows", html(&items));
}

#[test]
fn deep_isolation_blend_and_clip_path_nesting() {
    check(
        "200 nested isolation + blend",
        html(&nested(
            200,
            "<div style='isolation:isolate;mix-blend-mode:multiply;background:rgba(0,0,255,.1);padding:1px'>",
            "</div>",
            "deep",
        )),
    );
    check(
        "200 nested clip-path + opacity",
        html(&nested(
            200,
            "<div style='clip-path:circle(50%);opacity:.99;padding:1px'>",
            "</div>",
            "deep",
        )),
    );
    check(
        "200 nested sticky in scrollers",
        html(&nested(
            200,
            "<div style='overflow:auto;height:300px'><div style='position:sticky;top:1px;height:2000px'>",
            "</div></div>",
            "deep",
        )),
    );
}

#[test]
fn positioned_boxes_out_of_tree_order() {
    // Absolutely positioned boxes are laid out under their containing
    // block, out of tree order; paint sorts them back (§E.2 step 8) by
    // ancestor paths, or one document walk when the paths get long.
    let flat = "<div style='position:relative'>r</div><b style='position:absolute;top:1px'>a</b>"
        .repeat(50_000);
    check("100,000 interleaved positioned boxes", html(&flat));
    check(
        "1,000 nested positioned boxes",
        html(&nested(
            1000,
            "<div><i style='position:absolute;left:2px'>a</i><u style='position:relative'>r</u>",
            "</div>",
            "deep",
        )),
    );
}

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

#[test]
fn xml_deeply_nested_elements() {
    let depth = 100_000;
    let mut doc =
        String::from("<?xml version='1.0'?><html xmlns='http://www.w3.org/1999/xhtml'><body>");
    doc.push_str(&"<div>".repeat(depth));
    doc.push('x');
    doc.push_str(&"</div>".repeat(depth));
    doc.push_str("</body></html>");
    check("100,000 nested XML elements", Doc::Xhtml(doc));
}

#[test]
fn xml_nested_entity_expansion() {
    // "Billion laughs": ten levels of ten references.
    let mut dtd = String::from("<!DOCTYPE html [<!ENTITY e0 'lol'>");
    for i in 1..=10 {
        let refs = format!("&e{};", i - 1).repeat(10);
        let _ = write!(dtd, "<!ENTITY e{i} '{refs}'>");
    }
    dtd.push(']');
    dtd.push('>');
    let doc = format!(
        "<?xml version='1.0'?>{dtd}<html xmlns='http://www.w3.org/1999/xhtml'><body>\
         <p>&e10;</p><div style='display:grid'>&e9;</div></body></html>"
    );
    check("nested XML entities", Doc::Xhtml(doc));
    // Quadratic blow-up: one big entity referenced many times.
    let big = "x".repeat(50_000);
    let refs = "&big;".repeat(50_000);
    let doc = format!(
        "<?xml version='1.0'?><!DOCTYPE html [<!ENTITY big '{big}'>]>\
         <html xmlns='http://www.w3.org/1999/xhtml'><body><p>{refs}</p></body></html>"
    );
    check("quadratic XML entity", Doc::Xhtml(doc));
}
