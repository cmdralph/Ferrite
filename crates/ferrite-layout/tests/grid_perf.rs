//! Grid layout scaling: large auto-placed grids and deeply nested grids
//! must lay out in (near) linear work. The timing probes are `#[ignore]`d
//! (run them in release: `cargo test --release -p ferrite-layout --test
//! grid_perf -- --ignored --nocapture`); the work counters are checked
//! always.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::{ImageResources, LayoutContext, LayoutStats, LayoutTree};

struct Prepared {
    doc: ferrite_dom::Document,
    styles: StyleMap,
}

fn prepare(html: &str) -> Prepared {
    let mut doc = parse(html);
    let css: Vec<String> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .map(|n| doc.text_content(n))
        .collect();
    let sheets = css
        .iter()
        .map(|c| Arc::new(Stylesheet::parse(c, None, Origin::Author, false)))
        .collect();
    let mut stylist = Stylist::new(Device {
        viewport: GSize::new(1000.0, 800.0),
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    Prepared { doc, styles }
}

/// One fresh layout: (time, stats).
fn run(p: &Prepared) -> (Duration, LayoutStats) {
    let images = ImageResources::default();
    let mut doc = p.doc.clone();
    let mut tree = LayoutTree::new();
    let ctx = LayoutContext {
        styles: &p.styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(1000.0, 800.0),
    };
    let t0 = Instant::now();
    let stats = tree.layout(&mut doc, &ctx);
    (t0.elapsed(), stats)
}

fn best(p: &Prepared, n: usize) -> (Duration, LayoutStats) {
    (0..n)
        .map(|_| run(p))
        .min_by_key(|(t, _)| *t)
        .expect("at least one run")
}

fn auto_placed(items: usize) -> String {
    let mut html = String::from(
        "<style>#g { display: grid; grid-template-columns: repeat(auto-fill, minmax(90px, 1fr));
                     gap: 4px }
                .w { grid-column: span 2 } .t { grid-row: span 2 }</style><div id=g>",
    );
    for i in 0..items {
        let class = match i % 7 {
            0 => " class=w",
            3 => " class=t",
            _ => "",
        };
        html.push_str(&format!("<div{class}>item {i}</div>"));
    }
    html.push_str("</div>");
    html
}

fn nested(depth: usize) -> String {
    let mut html = String::from(
        "<style>.g { display: grid; grid-template-columns: auto minmax(0, 1fr);
                     grid-template-rows: auto 1fr; padding: 1px }</style>",
    );
    for _ in 0..depth {
        html.push_str("<div class=g><div>side</div><div>");
    }
    html.push_str("leaf");
    for _ in 0..depth {
        html.push_str("</div></div>");
    }
    html
}

#[test]
fn auto_placement_work_is_linear() {
    let (_, s1) = run(&prepare(&auto_placed(250)));
    let (_, s4) = run(&prepare(&auto_placed(1000)));
    // Each item is laid out a bounded number of times (measure + final).
    assert!(
        s4.boxes_laid_out <= 5 * s1.boxes_laid_out,
        "{} vs {}",
        s1.boxes_laid_out,
        s4.boxes_laid_out
    );
}

#[test]
fn nested_grid_work_is_linear() {
    let (_, s1) = run(&prepare(&nested(10)));
    let (_, s2) = run(&prepare(&nested(40)));
    assert!(
        s2.boxes_laid_out <= 6 * s1.boxes_laid_out,
        "{} vs {}",
        s1.boxes_laid_out,
        s2.boxes_laid_out
    );
}

#[test]
#[ignore]
fn timing_probe() {
    for n in [1000, 4000] {
        let p = prepare(&auto_placed(n));
        let (t, s) = best(&p, 5);
        eprintln!(
            "{n}-item auto-placed grid: {t:?} ({} boxes laid out, {} reused)",
            s.boxes_laid_out, s.boxes_reused
        );
    }
    for d in [20, 80] {
        let p = prepare(&nested(d));
        let (t, s) = best(&p, 5);
        eprintln!(
            "{d} nested grids: {t:?} ({} boxes laid out, {} reused)",
            s.boxes_laid_out, s.boxes_reused
        );
    }
}
