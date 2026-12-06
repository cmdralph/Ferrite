//! Flex layout performance: 5,000 flex items, and flex containers nested
//! ten levels deep (which would be exponential without the per-item layout
//! cache, `ferrite_layout::flex::FlexCache`).
//!
//! `cargo test --release -p ferrite-layout --test flex_perf -- --nocapture`
//! prints the timings; the assertions are coarse bounds that catch
//! super-linear behaviour on a loaded machine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::Document;
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::{ImageResources, LayoutContext, LayoutStats, LayoutTree};

fn styled(html: &str) -> (Document, StyleMap) {
    let mut doc = parse(html);
    let sheets: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .map(|n| {
            Arc::new(Stylesheet::parse(
                &doc.text_content(n),
                None,
                Origin::Author,
                false,
            ))
        })
        .collect();
    let mut stylist = Stylist::new(Device {
        viewport: GSize::new(1200.0, 800.0),
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    (doc, styles)
}

fn run(doc: &mut Document, styles: &StyleMap, tree: &mut LayoutTree, w: f32) -> LayoutStats {
    let images = ImageResources::default();
    let ctx = LayoutContext {
        styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(w, 800.0),
    };
    tree.layout(doc, &ctx)
}

fn best_of(n: usize, mut f: impl FnMut() -> Duration) -> Duration {
    (0..n).map(|_| f()).min().unwrap_or_default()
}

/// Full layout time (fresh tree) and its statistics.
fn full_layout(doc: &Document, styles: &StyleMap) -> (Duration, LayoutStats) {
    let mut stats = LayoutStats::default();
    let t = best_of(3, || {
        let mut d = doc.clone();
        let mut tree = LayoutTree::new();
        let t0 = Instant::now();
        stats = run(&mut d, styles, &mut tree, 1200.0);
        t0.elapsed()
    });
    (t, stats)
}

fn items_page(n: usize) -> String {
    let mut s = String::from(
        "<!DOCTYPE html><style>body{margin:0;font:10px/1 Ahem}\
         .row{display:flex;flex-wrap:wrap;gap:4px}\
         .col{display:flex;flex-direction:column}\
         .row > div{flex:1 1 80px;padding:2px;border:1px solid}\
         .col > div{flex:0 0 auto}</style><body><div class=row>",
    );
    for i in 0..n {
        s.push_str(&format!("<div>item {i} <b>x</b></div>"));
    }
    s.push_str("</div><div class=col>");
    for i in 0..n / 5 {
        s.push_str(&format!("<div>column item {i}</div>"));
    }
    s.push_str("</div></body>");
    s
}

#[test]
fn five_thousand_items() {
    let (mut doc, styles) = styled(&items_page(5000));
    let (full, stats) = full_layout(&doc, &styles);
    let mut tree = LayoutTree::new();
    run(&mut doc, &styles, &mut tree, 1200.0);
    let mut w = 1200.0;
    let resize = best_of(3, || {
        w -= 13.0;
        let t0 = Instant::now();
        run(&mut doc, &styles, &mut tree, w);
        t0.elapsed()
    });
    let (half_doc, half_styles) = styled(&items_page(2500));
    let (half, half_stats) = full_layout(&half_doc, &half_styles);
    println!(
        "5000 flex items: full={full:?} resize={resize:?} ({stats:?}); 2500 items: full={half:?} ({half_stats:?})"
    );
    // Linear: twice the items, about twice the boxes laid out.
    assert!(
        stats.boxes_laid_out <= half_stats.boxes_laid_out * 2 + 100,
        "{stats:?} vs {half_stats:?}"
    );
    if !cfg!(debug_assertions) {
        assert!(full < Duration::from_millis(2000), "full layout {full:?}");
        assert!(
            full < half * 4 + Duration::from_millis(50),
            "{full:?} vs {half:?}"
        );
    }
}

/// Flex containers nested `depth` levels deep, alternating row and column,
/// three items per level (one of them the next container), stretched and
/// flexing, with percentage heights and text.
fn nested_page(depth: usize) -> String {
    let mut s = String::from(
        "<!DOCTYPE html><style>body{margin:0;font:10px/1 Ahem}\
         .r{display:flex;flex:1 1 auto;min-height:10px}\
         .c{display:flex;flex-direction:column;flex:1 1 0}\
         .r > p,.c > p{margin:0;flex:1;height:50%}</style><body>",
    );
    for i in 0..depth {
        let class = if i % 2 == 0 { "r" } else { "c" };
        s.push_str(&format!("<div class={class}><p>level {i} a</p>"));
    }
    s.push_str("<p>innermost text that wraps a few times</p>");
    for i in 0..depth {
        s.push_str(&format!("<p>level {i} b</p></div>"));
    }
    s.push_str("</body>");
    s
}

#[test]
fn nested_flex_containers_are_not_exponential() {
    let mut counts = Vec::new();
    let mut times = Vec::new();
    for depth in [5, 10, 20] {
        let (doc, styles) = styled(&nested_page(depth));
        let (t, stats) = full_layout(&doc, &styles);
        println!("nested depth {depth}: full={t:?} {stats:?}");
        counts.push(stats.boxes_laid_out);
        times.push(t);
    }
    // Each extra level adds a bounded number of layouts: doubling the depth
    // must not multiply the work (2^depth growth would).
    assert!(counts[1] <= counts[0] * 4, "{counts:?}");
    assert!(counts[2] <= counts[1] * 4, "{counts:?}");
    if !cfg!(debug_assertions) {
        assert!(times[2] < Duration::from_millis(500), "{times:?}");
    }
}

#[test]
fn nested_flex_relayout_after_a_leaf_change_is_cheap() {
    let (mut doc, styles) = styled(&nested_page(10));
    let mut tree = LayoutTree::new();
    let first = run(&mut doc, &styles, &mut tree, 1200.0);
    let target = doc
        .descendants(doc.root())
        .find(|&n| doc.text(n).is_some_and(|t| t.starts_with("innermost")))
        .unwrap();
    doc.set_character_data(target, "changed innermost text".to_owned());
    let again = run(&mut doc, &styles, &mut tree, 1200.0);
    println!("nested relayout: first={first:?} after a leaf change={again:?}");
    assert!(again.boxes_laid_out <= first.boxes_laid_out, "{again:?}");
    // Unchanged: a no-op relayout reuses everything.
    let noop = run(&mut doc, &styles, &mut tree, 1200.0);
    assert_eq!(noop.boxes_laid_out, 0, "{noop:?}");
}
