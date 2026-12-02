//! Performance: a 50k-element synthetic article (Wikipedia-like structure)
//! must lay out in < 50 ms and relayout after a one-leaf change in < 5 ms
//! (release builds with `FERRITE_PERF_STRICT=1` on a quiet machine; otherwise
//! coarse bounds that catch quadratic behaviour, and the numbers are printed).
//!
//! `cargo test --release -p ferrite-layout --test perf -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::{LayoutContext, LayoutTree};

/// About 50k elements: sections of paragraphs with links, bold text and
/// references, lists, a float and small tables.
fn article(sections: usize) -> String {
    let mut s = String::from("<body><div id=content>");
    for i in 0..sections {
        s.push_str(&format!(
            "<h2 id=h{i}>Section {i}</h2><div class=thumb>img</div>"
        ));
        for j in 0..6 {
            s.push_str("<p>");
            for k in 0..4 {
                s.push_str(&format!(
                    "Lorem ipsum dolor sit amet <a href=#x{k}>link {i} {j}</a>, consectetur \
                     <b>adipiscing</b> elit<sup><a>[{k}]</a></sup> sed do eiusmod tempor. "
                ));
            }
            s.push_str("</p>");
        }
        s.push_str("<ul>");
        for j in 0..5 {
            s.push_str(&format!("<li>item <a>{j}</a> <i>text</i></li>"));
        }
        s.push_str(
            "</ul><table><tr><th>a</th><td>b c d</td></tr><tr><th>e</th><td>f</td></tr></table>",
        );
    }
    s.push_str("</div></body>");
    s
}

fn rules() -> Vec<Rule> {
    vec![
        rule("#content", |s| {
            sp(s).padding = [px(10.0), px(20.0), px(10.0), px(20.0)]
        }),
        rule("p", |s| margin(s, 10.0, 0.0, 10.0, 0.0)),
        rule("h2", |s| {
            font(s).size = 20.0;
            margin(s, 15.0, 0.0, 5.0, 0.0);
        }),
        rule(".thumb", |s| {
            b(s).float = Float::Right;
            width(s, 200.0);
            height(s, 150.0);
            b(s).display = Display::BLOCK;
        }),
        rule("ul", |s| {
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(30.0)]
        }),
    ]
}

fn best_of(n: usize, mut f: impl FnMut() -> Duration) -> Duration {
    (0..n).map(|_| f()).min().unwrap_or_default()
}

#[test]
fn fifty_thousand_elements() {
    let html = article(400);
    let rules = rules();
    let mut doc = parse(&html);
    let styles = style(&doc, &rules);
    let elements = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    let images = Default::default();
    let ctx = |w: f32| LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(w, 800.0),
    };
    // Full layout (fresh tree each time; the shaping cache is cold too).
    let full = best_of(3, || {
        let mut d = doc.clone();
        let mut t = LayoutTree::new();
        let c = ctx(1200.0);
        let t0 = Instant::now();
        t.layout(&mut d, &c);
        t0.elapsed()
    });
    let mut tree = LayoutTree::new();
    let first = tree.layout(&mut doc, &ctx(1200.0));
    // One leaf text change.
    let target = doc
        .descendants(doc.root())
        .filter(|&n| doc.text(n).is_some_and(|t| t.starts_with("Lorem")))
        .nth(1000)
        .unwrap();
    let mut n = 0;
    let incr = best_of(5, || {
        n += 1;
        doc.set_character_data(
            target,
            format!("Changed text number {n} with more words in it"),
        );
        let t0 = Instant::now();
        let st = tree.layout(&mut doc, &ctx(1200.0));
        let e = t0.elapsed();
        assert!(st.boxes_built < 50, "{st:?}");
        e
    });
    let incr_stats = {
        doc.set_character_data(target, "final".to_owned());
        tree.layout(&mut doc, &ctx(1200.0))
    };
    // Viewport width change (box tree reused, everything relaid out).
    let mut w = 1200.0;
    let resize = best_of(3, || {
        w -= 37.0;
        let t0 = Instant::now();
        tree.layout(&mut doc, &ctx(w));
        t0.elapsed()
    });
    // No change at all.
    let noop = best_of(5, || {
        let t0 = Instant::now();
        tree.layout(&mut doc, &ctx(w));
        t0.elapsed()
    });
    println!(
        "elements={elements} html={}KB full={full:?} incremental={incr:?} resize={resize:?} noop={noop:?}\nfirst={first:?}\nincremental={incr_stats:?}",
        html.len() / 1024
    );
    assert!(elements >= 50_000, "{elements}");
    // Coarse bounds always (they catch quadratic regressions even on a
    // loaded machine); the targets (50 ms / 5 ms) with FERRITE_PERF_STRICT=1
    // on a quiet machine.
    if !cfg!(debug_assertions) {
        assert!(full < Duration::from_millis(1000), "full layout {full:?}");
        assert!(incr < Duration::from_millis(50), "incremental {incr:?}");
        if std::env::var_os("FERRITE_PERF_STRICT").is_some() {
            assert!(full < Duration::from_millis(50), "full layout {full:?}");
            assert!(incr < Duration::from_millis(5), "incremental {incr:?}");
        }
    }
}

/// Profiling helper: `cargo test --release --test perf -- --ignored loop_for_profiler`.
#[test]
#[ignore]
fn loop_for_profiler() {
    let html = article(400);
    let rules = rules();
    let doc = parse(&html);
    let styles = style(&doc, &rules);
    let images = Default::default();
    let c = LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(1200.0, 800.0),
    };
    let mut d = doc.clone();
    let mut t = LayoutTree::new();
    t.layout(&mut d, &c);
    let t0 = Instant::now();
    let mut w = 1200.0;
    while t0.elapsed() < Duration::from_secs(12) {
        // Width changes: box tree and prepared text reused, layout redone.
        w = if w > 1000.0 { 900.0 } else { 1200.0 };
        let c = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport: GSize::new(w, 800.0),
        };
        t.layout(&mut d, &c);
    }
}
