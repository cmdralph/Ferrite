//! Inline layout throughput on about 1 MB of Wikipedia-like text
//! (paragraphs with links, bold, references, a few RTL names, soft hyphens,
//! justified text). Prints the numbers; asserts coarse bounds that catch
//! quadratic behaviour (strict targets with `FERRITE_PERF_STRICT=1`).
//!
//! `cargo test --release -p ferrite-layout --test text_perf -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::{LayoutContext, LayoutTree};

const WORDS: &[&str] = &[
    "the",
    "of",
    "and",
    "in",
    "was",
    "a",
    "to",
    "is",
    "for",
    "as",
    "on",
    "by",
    "with",
    "his",
    "that",
    "from",
    "at",
    "he",
    "it",
    "an",
    "were",
    "which",
    "are",
    "this",
    "also",
    "be",
    "first",
    "had",
    "one",
    "their",
    "its",
    "new",
    "after",
    "but",
    "who",
    "not",
    "they",
    "have",
    "her",
    "she",
    "two",
    "been",
    "other",
    "when",
    "there",
    "all",
    "during",
    "into",
    "school",
    "time",
    "may",
    "years",
    "more",
    "most",
    "only",
    "over",
    "city",
    "some",
    "world",
    "would",
    "where",
    "later",
    "up",
    "such",
    "used",
    "many",
    "can",
    "state",
    "about",
    "national",
    "out",
    "known",
    "university",
    "united",
    "then",
    "made",
    "population",
    "government",
    "international",
    "administration",
    "approximately",
    "characteristics",
    "consti\u{AD}tution",
];

fn article(target_bytes: usize, rtl_words: bool) -> String {
    let mut s = String::with_capacity(target_bytes + 4096);
    s.push_str("<body><div id=content>");
    let mut i = 0usize;
    let mut para = 0usize;
    while s.len() < target_bytes {
        para += 1;
        if para.is_multiple_of(12) {
            s.push_str(&format!("<h2>Section {para}</h2>"));
        }
        s.push_str(if para.is_multiple_of(5) {
            "<p class=j>"
        } else {
            "<p>"
        });
        for sent in 0..8 {
            for w in 0..14 {
                let word = WORDS[(i * 7 + w * 13 + sent) % WORDS.len()];
                i += 1;
                match i % 37 {
                    0 => s.push_str(&format!("<a href=#x{i}>{word}</a>")),
                    5 => s.push_str(&format!("<b>{word}</b>")),
                    9 if rtl_words => {
                        s.push_str("\u{05D9}\u{05E8}\u{05D5}\u{05E9}\u{05DC}\u{05D9}\u{05DD}")
                    }
                    _ => s.push_str(word),
                }
                s.push(' ');
            }
            s.push_str(&format!(
                "end.<sup class=ref><a href=#cite{i}>[{}]</a></sup> ",
                sent + 1
            ));
        }
        s.push_str("</p>\n");
    }
    s.push_str("</div></body>");
    s
}

/// Profiling helper: `cargo test --release -p ferrite-layout --test
/// text_perf -- --ignored text_loop_for_profiler`.
#[test]
#[ignore]
fn text_loop_for_profiler() {
    let html = article(1_800_000, true);
    let doc = parse(&html);
    let styles = style(
        &doc,
        &[rule(".j", |s| inh(s).text_align = TextAlign::Justify)],
    );
    let images = Default::default();
    let mut d = doc.clone();
    let mut t = LayoutTree::new();
    let t0 = Instant::now();
    let mut w = 1200.0;
    let cold = std::env::var_os("FERRITE_PROFILE_COLD").is_some();
    while t0.elapsed() < Duration::from_secs(15) {
        w = if w > 1000.0 { 900.0 } else { 1200.0 };
        if cold {
            t = LayoutTree::new();
            d = doc.clone();
        }
        let c = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport: GSize::new(w, 800.0),
        };
        t.layout(&mut d, &c);
    }
}

fn best_of(n: usize, mut f: impl FnMut() -> Duration) -> Duration {
    (0..n).map(|_| f()).min().unwrap_or_default()
}

#[test]
fn one_megabyte_of_text() {
    // Left-to-right only (the common case: bidi is skipped).
    measure("ltr", &article(1_800_000, false));
    // A Hebrew word every 37 words: bidi runs in nearly every paragraph.
    measure("bidi", &article(1_800_000, true));
}

fn measure(label: &str, html: &str) {
    let rules = vec![
        rule("#content", |s| {
            sp(s).padding = [px(10.0), px(20.0), px(10.0), px(20.0)]
        }),
        rule("p", |s| margin(s, 10.0, 0.0, 10.0, 0.0)),
        rule(".j", |s| inh(s).text_align = TextAlign::Justify),
        rule("h2", |s| font(s).size = 20.0),
        rule("sup", |s| {
            b(s).vertical_align = VerticalAlign::Super;
            font(s).size = 8.0;
        }),
    ];
    let mut doc = parse(html);
    let styles = style(&doc, &rules);
    let elements = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    let text_bytes: usize = doc
        .descendants(doc.root())
        .filter_map(|n| doc.text(n).map(str::len))
        .sum();
    let images = Default::default();
    let ctx = |w: f32| LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport: GSize::new(w, 800.0),
    };
    // Cold: fresh tree, empty shaping cache.
    let cold = best_of(3, || {
        let mut d = doc.clone();
        let mut t = LayoutTree::new();
        let c = ctx(1200.0);
        let t0 = Instant::now();
        t.layout(&mut d, &c);
        t0.elapsed()
    });
    let mut tree = LayoutTree::new();
    let first = tree.layout(&mut doc, &ctx(1200.0));
    // Width changes: prepared text reused, every line broken again.
    let mut w = 1200.0;
    let mut resize_stats = first;
    let resize = best_of(4, || {
        w -= 53.0;
        let t0 = Instant::now();
        resize_stats = tree.layout(&mut doc, &ctx(w));
        t0.elapsed()
    });
    let lines: usize = {
        let mut n = 0;
        let mut stack = vec![tree.fragments().root.clone().unwrap()];
        while let Some(b) = stack.pop() {
            for c in &b.children {
                match c {
                    ferrite_layout::fragment::Fragment::Line(_) => n += 1,
                    ferrite_layout::fragment::Fragment::Box(cb) => stack.push(cb.clone()),
                    _ => {}
                }
            }
        }
        n
    };
    println!(
        "[{label}] html={}KB text={}KB elements={elements} lines={lines}\n\
         [{label}] cold layout={cold:?} resize={resize:?}\n\
         [{label}] first={first:?}\n[{label}] resize={resize_stats:?}",
        html.len() / 1024,
        text_bytes / 1024,
    );
    assert!(text_bytes >= 1 << 20, "{text_bytes}");
    assert_eq!(
        resize_stats.text_runs_shaped, 0,
        "a resize must not reshape text"
    );
    if !cfg!(debug_assertions) {
        assert!(cold < Duration::from_millis(1500), "cold {cold:?}");
        assert!(resize < Duration::from_millis(1000), "resize {resize:?}");
        if std::env::var_os("FERRITE_PERF_STRICT").is_some() {
            assert!(cold < Duration::from_millis(150), "cold {cold:?}");
            assert!(resize < Duration::from_millis(60), "resize {resize:?}");
        }
    }
}
