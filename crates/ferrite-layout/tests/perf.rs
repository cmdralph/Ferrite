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
    // As after a restyle: the stylist clears the style bits.
    let root = doc.root();
    doc.clear_dirty(
        root,
        ferrite_dom::NodeFlags::STYLE_DIRTY | ferrite_dom::NodeFlags::DESCENDANT_STYLE_DIRTY,
    );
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
    // A paint-only change: the document generation moves, so generated
    // content (counters, markers) is re-resolved, but nothing is relaid out.
    let root = doc.document_element().unwrap();
    let paint_only = best_of(5, || {
        doc.mark_dirty(root, ferrite_dom::NodeFlags::PAINT_DIRTY);
        let t0 = Instant::now();
        tree.layout(&mut doc, &ctx(w));
        t0.elapsed()
    });
    println!(
        "elements={elements} html={}KB full={full:?} incremental={incr:?} resize={resize:?} noop={noop:?} paint_only={paint_only:?}\nfirst={first:?}\nincremental={incr_stats:?}",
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

/// Wikipedia-like table-heavy page: a 2000-row collapsed-border data table,
/// nested navbox tables, and references lists with markers.
fn table_page(rows: usize) -> String {
    let mut s = String::from("<body><div id=content><table class=wikitable><tbody>");
    s.push_str("<tr><th>Rank</th><th>Name</th><th>Country</th><th>Value</th><th>Notes</th></tr>");
    for i in 0..rows {
        s.push_str(&format!(
            "<tr><td>{i}</td><td><a href=#a{i}>Entry number {i}</a></td><td><span>Country {c}</span></td>\
             <td>{v}</td><td>Some notes about entry {i} that wrap</td></tr>",
            c = i % 50,
            v = i * 37 % 1000
        ));
    }
    s.push_str("</tbody></table>");
    for n in 0..20 {
        s.push_str("<table class=navbox><tr><th colspan=2>Navbox title</th></tr>");
        for g in 0..8 {
            s.push_str(&format!(
                "<tr><th class=group>Group {n}.{g}</th><td><table class=inner><tr><td>"
            ));
            for k in 0..12 {
                s.push_str(&format!("<a href=#n{k}>Link {k}</a> · "));
            }
            s.push_str("</td></tr></table></td></tr>");
        }
        s.push_str("</table>");
    }
    s.push_str("<ol class=references>");
    for i in 0..2000 {
        s.push_str(&format!(
            "<li id=cite{i}><span>^</span> Reference {i} text, a journal, page {i}.</li>"
        ));
    }
    s.push_str("</ol></div></body>");
    s
}

#[test]
fn table_heavy_page() {
    let html = table_page(2000);
    let rules = vec![
        rule("#content", |s| {
            sp(s).padding = [px(10.0), px(20.0), px(10.0), px(20.0)]
        }),
        rule(".wikitable", |s| {
            inh(s).border_collapse = BorderCollapse::Collapse;
            border(s, 1.0);
        }),
        rule("td", |s| {
            border(s, 1.0);
            padding(s, 2.0);
        }),
        rule("th", |s| {
            border(s, 1.0);
            padding(s, 2.0);
        }),
        rule(".navbox", |s| {
            width(s, 900.0);
            inh(s).border_spacing = (2.0, 2.0);
        }),
        rule("ol", |s| {
            inh(s).list_style_type = ListStyleType::Decimal;
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)];
        }),
    ];
    let mut doc = parse(&html);
    let styles = style(&doc, &rules);
    let root = doc.root();
    doc.clear_dirty(
        root,
        ferrite_dom::NodeFlags::STYLE_DIRTY | ferrite_dom::NodeFlags::DESCENDANT_STYLE_DIRTY,
    );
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
    let full = best_of(3, || {
        let mut d = doc.clone();
        let mut t = LayoutTree::new();
        let c = ctx(1200.0);
        let t0 = Instant::now();
        t.layout(&mut d, &c);
        t0.elapsed()
    });
    let mut tree = LayoutTree::new();
    tree.layout(&mut doc, &ctx(1200.0));
    // A text change inside one cell of the big table.
    let target = doc
        .descendants(doc.root())
        .filter(|&n| doc.text(n).is_some_and(|t| t.starts_with("Some notes")))
        .nth(1500)
        .unwrap();
    let mut n = 0;
    let incr = best_of(5, || {
        n += 1;
        doc.set_character_data(
            target,
            format!("Changed notes {n} that are longer than before"),
        );
        let t0 = Instant::now();
        tree.layout(&mut doc, &ctx(1200.0));
        t0.elapsed()
    });
    let mut w = 1200.0;
    let resize = best_of(3, || {
        w -= 37.0;
        let t0 = Instant::now();
        tree.layout(&mut doc, &ctx(w));
        t0.elapsed()
    });
    println!(
        "tables: elements={elements} html={}KB full={full:?} incremental={incr:?} resize={resize:?}",
        html.len() / 1024
    );
    if !cfg!(debug_assertions) {
        assert!(full < Duration::from_millis(1000), "full layout {full:?}");
        assert!(resize < Duration::from_millis(1000), "resize {resize:?}");
        if std::env::var_os("FERRITE_PERF_STRICT").is_some() {
            assert!(full < Duration::from_millis(60), "full layout {full:?}");
        }
    }
}

/// One big collapsed-border table on its own: full layout and a one-cell
/// text change (`--ignored`, prints timings).
#[test]
#[ignore]
fn big_table_only() {
    for collapse in [false, true] {
        let mut html = String::from("<body><table><tbody>");
        for i in 0..2000 {
            html.push_str(&format!(
                "<tr><td>{i}</td><td>Entry number {i}</td><td>Country {c}</td><td>{v}</td><td>Some notes {i}</td></tr>",
                c = i % 50,
                v = i * 37 % 1000
            ));
        }
        html.push_str("</tbody></table></body>");
        let rules = vec![
            rule("table", move |s| {
                if collapse {
                    inh(s).border_collapse = BorderCollapse::Collapse;
                }
                border(s, 1.0);
            }),
            rule("td", |s| {
                border(s, 1.0);
                padding(s, 2.0);
            }),
        ];
        let mut doc = parse(&html);
        let styles = style(&doc, &rules);
        let root = doc.root();
        doc.clear_dirty(
            root,
            ferrite_dom::NodeFlags::STYLE_DIRTY | ferrite_dom::NodeFlags::DESCENDANT_STYLE_DIRTY,
        );
        let images = Default::default();
        let c = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport: GSize::new(1200.0, 800.0),
        };
        let full = best_of(5, || {
            let mut d = doc.clone();
            let mut t = LayoutTree::new();
            let t0 = Instant::now();
            t.layout(&mut d, &c);
            t0.elapsed()
        });
        let mut t = LayoutTree::new();
        t.layout(&mut doc, &c);
        let target = doc
            .descendants(doc.root())
            .filter(|&n| doc.text(n).is_some_and(|t| t.starts_with("Some notes")))
            .nth(1500)
            .unwrap();
        let mut n = 0;
        let incr = best_of(9, || {
            n += 1;
            doc.set_character_data(target, format!("Changed {n}"));
            let t0 = Instant::now();
            t.layout(&mut doc, &c);
            t0.elapsed()
        });
        println!("big table collapse={collapse}: full={full:?} incremental={incr:?}");
    }
}

/// Profiling helper: fresh full layouts of the article, in a loop.
#[test]
#[ignore]
fn loop_full_for_profiler() {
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
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(12) {
        let mut d = doc.clone();
        let mut t = LayoutTree::new();
        t.layout(&mut d, &c);
    }
}

/// Profiling helper for tables: text changes in a big table, in a loop.
#[test]
#[ignore]
fn loop_tables_for_profiler() {
    let html = table_page(2000);
    let rules = vec![
        rule(".wikitable", |s| {
            inh(s).border_collapse = BorderCollapse::Collapse;
            border(s, 1.0);
        }),
        rule("td", |s| {
            border(s, 1.0);
            padding(s, 2.0);
        }),
    ];
    let mut doc = parse(&html);
    let styles = style(&doc, &rules);
    let images = Default::default();
    let c = LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(1200.0, 800.0),
    };
    let mut t = LayoutTree::new();
    t.layout(&mut doc, &c);
    let target = doc
        .descendants(doc.root())
        .filter(|&n| doc.text(n).is_some_and(|t| t.starts_with("Some notes")))
        .nth(1500)
        .unwrap();
    let t0 = Instant::now();
    let mut n = 0;
    while t0.elapsed() < Duration::from_secs(12) {
        n += 1;
        doc.set_character_data(target, format!("Changed {n}"));
        t.layout(&mut doc, &c);
        if n % 8 == 0 {
            let mut d = doc.clone();
            let mut t2 = LayoutTree::new();
            t2.layout(&mut d, &c);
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

/// A real page through the CSS stylist and layout (Ahem text), with its
/// inline `<style>` sheets plus an optional external stylesheet file:
///
/// ```text
/// FERRITE_LAYOUT_PAGE=page.html FERRITE_LAYOUT_CSS=all.css \
///   cargo test --release -p ferrite-layout --test perf -- --ignored real_page --nocapture
/// ```
///
/// (e.g. the HTML of a long Wikipedia article and its `load.php` sheets.)
/// Prints the full layout (fresh tree, cold caches), a relayout after a
/// width change (box tree and prepared text reused) and a no-op layout.
#[test]
#[ignore = "benchmark; needs FERRITE_LAYOUT_PAGE"]
fn real_page() {
    use ferrite_css::properties::Origin;
    use ferrite_css::{Device, Stylesheet, Stylist};
    let Ok(path) = std::env::var("FERRITE_LAYOUT_PAGE") else {
        eprintln!("FERRITE_LAYOUT_PAGE not set; skipping");
        return;
    };
    let html = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
    let mut doc = parse(&html);
    let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
    let mut sheets = Vec::new();
    if let Ok(css_path) = std::env::var("FERRITE_LAYOUT_CSS") {
        let css = String::from_utf8_lossy(&std::fs::read(css_path).unwrap()).into_owned();
        sheets.push(std::sync::Arc::new(Stylesheet::parse(
            &css,
            None,
            Origin::Author,
            quirks,
        )));
    }
    let style_tags: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .collect();
    for n in style_tags {
        let css = doc.text_content(n);
        sheets.push(std::sync::Arc::new(Stylesheet::parse(
            &css,
            None,
            Origin::Author,
            quirks,
        )));
    }
    let viewport = GSize::new(1280.0, 900.0);
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = ferrite_css::StyleMap::new();
    let t0 = Instant::now();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let restyle = t0.elapsed();
    let elements = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    let images = Default::default();
    let ctx = |w: f32| LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(w, 900.0),
    };
    // Profiling: `FERRITE_LAYOUT_LOOP=<seconds>` repeats fresh full layouts.
    if let Some(secs) = std::env::var("FERRITE_LAYOUT_LOOP")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            let mut d = doc.clone();
            LayoutTree::new().layout(&mut d, &ctx(1280.0));
        }
    }
    let full = best_of(5, || {
        let mut d = doc.clone();
        let mut t = LayoutTree::new();
        let c = ctx(1280.0);
        let t0 = Instant::now();
        t.layout(&mut d, &c);
        t0.elapsed()
    });
    let mut tree = LayoutTree::new();
    let stats = tree.layout(&mut doc, &ctx(1280.0));
    let mut w = 1280.0;
    let resize = best_of(6, || {
        w = if w > 1279.5 { 1279.0 } else { 1280.0 };
        let c = ctx(w);
        let t0 = Instant::now();
        tree.layout(&mut doc, &c);
        t0.elapsed()
    });
    let noop = best_of(5, || {
        let c = ctx(w);
        let t0 = Instant::now();
        tree.layout(&mut doc, &c);
        t0.elapsed()
    });
    // A viewport change as the engine handles it: the stylist restyles
    // every element (new style `Arc`s, mostly with unchanged values), then
    // layout runs at the new width. (Paint clears the paint bits first.)
    let root = doc.root();
    let mut restyle_resize = Duration::MAX;
    let mut relayout = Duration::MAX;
    let mut restyle_stats = None;
    for i in 0..4 {
        let vw = if i % 2 == 0 { 1279.0 } else { 1280.0 };
        doc.clear_dirty(root, ferrite_dom::NodeFlags::PAINT_DIRTY);
        stylist.set_device(Device {
            viewport: GSize::new(vw, 900.0),
            ..Device::default()
        });
        let t0 = Instant::now();
        stylist.restyle(&mut doc, &mut styles, &AhemFont);
        restyle_resize = restyle_resize.min(t0.elapsed());
        let c = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport: GSize::new(vw, 900.0),
        };
        let t0 = Instant::now();
        restyle_stats = Some(tree.layout(&mut doc, &c));
        relayout = relayout.min(t0.elapsed());
    }
    println!(
        "real page: {path} ({:.2} MB, {elements} elements) restyle={restyle:?} full={full:?} \
         resize={resize:?} noop={noop:?} restyled_resize={restyle_resize:?}+{relayout:?} \
         height={}\n{stats:?}\nafter a restyling resize: {restyle_stats:?}",
        html.len() as f64 / 1e6,
        tree.content_size().height
    );
}
