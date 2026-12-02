//! Timing of the presentational hints over a whole page. Ignored by
//! default; run in release mode:
//!
//! ```text
//! cargo test --release -p ferrite-css --test html_rules_bench -- --ignored --nocapture
//! FERRITE_BENCH_PAGE=/path/to/page.html cargo test --release -p ferrite-css \
//!   --test html_rules_bench -- --ignored --nocapture
//! ```
//!
//! Without `FERRITE_BENCH_PAGE` it builds a synthetic article shaped like a
//! long Wikipedia page (about 60,000 elements: paragraphs full of links,
//! reference lists, infobox and wikitables, images with width/height).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ferrite_css::html_rules::{hint_declarations, presentational_hints};
use ferrite_dom::{Document, NodeId};
use ferrite_html::{ParseOptions, parse_document};

fn synthetic_article() -> String {
    let mut s = String::from(
        "<!DOCTYPE html><html><head><title>t</title></head><body class=skin><div id=content>",
    );
    s.push_str("<table class=infobox>");
    for i in 0..40 {
        let _ = write!(
            s,
            "<tr><th scope=row class=infobox-label>Label {i}</th>\
             <td class=infobox-data><a href=/wiki/X{i}>value</a></td></tr>"
        );
    }
    s.push_str("</table>");
    for section in 0..60 {
        let _ = write!(s, "<h2 id=s{section}>Section {section}</h2>");
        for p in 0..12 {
            s.push_str("<p>");
            for l in 0..12 {
                let _ = write!(
                    s,
                    "Text <a href=/wiki/Link_{section}_{p}_{l} title=t>link {l}</a> more \
                     <b>bold</b><sup class=reference><a href=#cite{l}>[{l}]</a></sup> "
                );
            }
            s.push_str("</p>");
        }
        let _ = write!(
            s,
            "<figure><a href=/wiki/File:{section}.jpg><img src=/{section}.jpg \
             width=220 height=165 class=thumb></a><figcaption>Caption</figcaption></figure>"
        );
        if section % 4 == 0 {
            s.push_str("<table class=wikitable><tr><th>A</th><th>B</th><th>C</th></tr>");
            for r in 0..20 {
                let _ = write!(
                    s,
                    "<tr><td>{r}</td><td align=right>{r}</td><td><a href=/x>x</a></td></tr>"
                );
            }
            s.push_str("</table>");
        }
    }
    s.push_str("<ol class=references>");
    for i in 0..2000 {
        let _ = write!(
            s,
            "<li id=cite{i}><span class=ref><a href=#r{i}>^</a> <cite>Ref {i}. \
             <a href=https://example.org/{i} class=external>Title</a></cite></span></li>"
        );
    }
    s.push_str("</ol></div></body></html>");
    s
}

/// A quirks-mode, table-layout page in the style of old forums and news
/// sites: body link colors, nested tables with cellpadding/border/bgcolor,
/// font tags, aligned cells, and paragraphs directly in cells (the margin
/// collapsing quirks). Almost every element has hints.
fn legacy_page() -> String {
    let mut s = String::from(
        "<html><body bgcolor=#f6f6ef text=black link=#0000cc vlink=#551a8b alink=red \
         marginheight=0 marginwidth=0><center><table border=0 cellpadding=0 cellspacing=0 \
         width=85% bgcolor=#f6f6ef>",
    );
    for i in 0..3000 {
        let _ = write!(
            s,
            "<tr><td align=right valign=top class=title><font size=2 color=#828282>{i}.</font></td>\
             <td valign=top><table border=1 cellpadding=3 rules=all><tr><td nowrap width=20>\
             <a href=/vote?id={i}><img src=/s.gif width=10 height=10 border=0></a></td>\
             <td><p>Item {i}</p><font face=Verdana size=-1><a href=/item?id={i}>title</a>\
             </font><br clear=all></td></tr></table></td></tr>"
        );
    }
    s.push_str("</table></center></body></html>");
    s
}

fn best_of(runs: usize, mut f: impl FnMut() -> usize) -> (Duration, usize) {
    let mut best = Duration::MAX;
    let mut out = 0;
    for _ in 0..runs {
        let start = Instant::now();
        out = f();
        best = best.min(start.elapsed());
    }
    (best, out)
}

#[test]
#[ignore = "benchmark; run with --release --ignored --nocapture"]
fn hints_over_a_page() {
    match std::env::var("FERRITE_BENCH_PAGE") {
        Ok(path) => {
            let html = std::fs::read_to_string(&path).expect("read FERRITE_BENCH_PAGE");
            measure(&path, &html);
        }
        Err(_) => {
            measure("synthetic article", &synthetic_article());
            measure("synthetic legacy page (quirks)", &legacy_page());
        }
    }
}

fn measure(name: &str, html: &str) {
    let doc: Document = parse_document(html, &ParseOptions { scripting: false });
    let elements: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .collect();
    let (pairs_time, pairs) = best_of(7, || {
        elements
            .iter()
            .map(|&e| hint_declarations(&doc, e).len())
            .sum()
    });
    let with_hints = elements
        .iter()
        .filter(|&&e| !hint_declarations(&doc, e).is_empty())
        .count();
    let (decls_time, decls) = best_of(7, || {
        elements
            .iter()
            .map(|&e| presentational_hints(&doc, e).len())
            .sum()
    });
    println!(
        "{name}: {} KB, {} elements ({with_hints} with hints, {pairs} hint pairs): \
         hint_declarations {:.2} ms, presentational_hints {:.2} ms ({decls} declarations)",
        html.len() / 1024,
        elements.len(),
        pairs_time.as_secs_f64() * 1000.0,
        decls_time.as_secs_f64() * 1000.0,
    );
}
