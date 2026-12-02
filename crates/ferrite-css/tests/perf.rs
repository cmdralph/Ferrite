//! Restyle performance on a synthetic Wikipedia-shaped page: ~50k elements
//! and a ~3000-rule stylesheet shaped like MediaWiki's (Vector skin, site
//! CSS, gadgets): mostly class-keyed rules for features absent from the
//! page, descendant selectors under `.mw-parser-output`, `:hover`,
//! `:first-child`, sibling combinators, attribute selectors and
//! `@media` blocks.
//!
//! Timing probe with targets (release build, quiet machine):
//! `cargo test --release -p ferrite-css --test perf -- --ignored --nocapture`.
//! Full restyle < 100 ms; class change on one element + restyle < 2 ms.
//! The non-ignored test runs the same workload at a smaller size for
//! correctness.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, NodeId, atoms};
use ferrite_gfx::test_font::AhemFont;
use ferrite_html::{ParseOptions, parse_document};

/// A page with about `target` elements.
fn wiki_page(target: usize) -> String {
    let mut h = String::with_capacity(target * 60);
    h.push_str(
        "<!DOCTYPE html><html class=\"client-js vector-feature-language-in-header-enabled vector-feature-page-tools-pinned-disabled\" lang=en dir=ltr>\
         <head><meta charset=utf-8><title>Article</title><link rel=stylesheet href=/load.php></head>\
         <body class=\"skin-vector skin-vector-search-vue mediawiki ltr sitedir-ltr mw-hide-empty-elt ns-0 ns-subject page-Article rootpage-Article skin-vector-2022 action-view\">\
         <div class=mw-page-container><div class=mw-page-container-inner>\
         <div class=vector-main-menu-container><nav id=mw-panel class=vector-main-menu-landmark><div id=p-navigation class=\"vector-menu mw-portlet\"><div class=vector-menu-content><ul class=vector-menu-content-list>",
    );
    for i in 0..20 {
        let _ = write!(
            h,
            "<li id=n-item{i} class=mw-list-item><a href=/wiki/Special:{i} title=Item><span>Item {i}</span></a></li>"
        );
    }
    h.push_str(
        "</ul></div></div></nav></div><div class=mw-content-container><main id=content class=mw-body>\
         <header class=mw-body-header><h1 id=firstHeading class=\"firstHeading mw-first-heading\"><span class=mw-page-title-main>Article</span></h1></header>\
         <div id=bodyContent class=vector-body><div id=mw-content-text class=\"mw-body-content\" lang=en dir=ltr>\
         <div class=\"mw-content-ltr mw-parser-output\" lang=en dir=ltr>\
         <table class=\"infobox vcard\"><tbody><tr><th colspan=2 class=\"infobox-above fn\">Subject</th></tr>",
    );
    for i in 0..30 {
        let _ = write!(
            h,
            "<tr><th scope=row class=infobox-label>Label {i}</th><td class=infobox-data><a href=/wiki/L{i} title=L>Value</a> <span class=nowrap>({i})</span></td></tr>"
        );
    }
    h.push_str("</tbody></table>");
    let mut cite = 0;
    let mut section = 0;
    let tags = |s: &str| s.matches('<').count() - s.matches("</").count();
    // References and the navbox add about 8% of the sections' elements.
    let mut elements = tags(&h);
    let budget = target * 92 / 100;
    while elements < budget {
        let start = h.len();
        section += 1;
        let _ = write!(
            h,
            "<div class=\"mw-heading mw-heading2\"><h2 id=Section_{section}>Section {section}</h2>\
             <span class=mw-editsection><span class=mw-editsection-bracket>[</span><a href=/w/index.php?action=edit&amp;section={section} title=\"Edit section\"><span>edit</span></a><span class=mw-editsection-bracket>]</span></span></div>"
        );
        for p in 0..6 {
            h.push_str("<p>Lorem <a href=/wiki/Ipsum title=Ipsum>ipsum</a> dolor sit amet, <b>consectetur</b> adipiscing <i>elit</i>");
            for _ in 0..2 {
                cite += 1;
                let _ = write!(
                    h,
                    "<sup id=cite_ref-{cite} class=reference><a href=#cite_note-{cite}><span class=cite-bracket>[</span>{cite}<span class=cite-bracket>]</span></a></sup> sed do <a class=\"external text\" href=\"https://example.org/{cite}\" rel=nofollow>eiusmod</a>"
                );
            }
            if p % 3 == 0 {
                h.push_str(" <span class=\"mw-reflink-text\"><span lang=de>Wort</span></span> <code>x = 1</code>");
            }
            h.push_str(".</p>");
        }
        h.push_str("<ul>");
        for li in 0..8 {
            let _ = write!(
                h,
                "<li><a href=/wiki/Item_{li} title=Item>Item {li}</a> – detail <i>{li}</i></li>"
            );
        }
        h.push_str("</ul>");
        if section % 3 == 0 {
            h.push_str("<table class=\"wikitable sortable\"><tbody><tr><th>A</th><th>B</th><th>C</th><th>D</th></tr>");
            for r in 0..10 {
                let _ = write!(
                    h,
                    "<tr><td>{r}</td><td><a href=/wiki/R{r}>Row</a></td><td style=\"text-align:right\">{r}.0</td><td><span class=flagicon></span>x</td></tr>"
                );
            }
            h.push_str("</tbody></table>");
        }
        if section % 4 == 0 {
            h.push_str("<figure class=mw-default-size typeof=mw:File/Thumb><a href=/wiki/File:X.jpg class=mw-file-description><img src=//upload/x.jpg class=mw-file-element width=220 height=150></a><figcaption>Caption <a href=/wiki/C>c</a></figcaption></figure>");
        }
        elements += tags(h.get(start..).unwrap_or_default());
    }
    h.push_str(
        "<div class=\"reflist reflist-columns references-column-width\"><ol class=references>",
    );
    for c in 1..=cite.min(target / 80) {
        let _ = write!(
            h,
            "<li id=cite_note-{c}><span class=mw-cite-backlink><b><a href=#cite_ref-{c}>^</a></b></span> <span class=reference-text><cite class=\"citation web cs1\"><a rel=nofollow class=\"external text\" href=\"https://example.org/{c}\">Title {c}</a>. <i>Site</i>. Retrieved <span class=nowrap>1 January 2024</span>.</cite></span></li>"
        );
    }
    h.push_str("</ol></div><div role=navigation class=navbox><table class=\"nowraplinks navbox-inner\"><tbody>");
    for g in 0..20 {
        let _ = write!(
            h,
            "<tr><th scope=row class=navbox-group>Group {g}</th><td class=\"navbox-list-with-group navbox-list navbox-{} hlist\"><div><ul>",
            if g % 2 == 0 { "odd" } else { "even" }
        );
        for i in 0..10 {
            let _ = write!(h, "<li><a href=/wiki/N{g}_{i}>Nav {i}</a></li>");
        }
        h.push_str("</ul></div></td></tr>");
    }
    h.push_str("</tbody></table></div></div></div></div></main></div></div></div></body></html>");
    h
}

/// About `n` rules, shaped like Wikipedia's combined CSS.
fn wiki_css(n: usize) -> String {
    let mut css = String::with_capacity(n * 90);
    // Rules that match the page.
    let matching = [
        "body { margin: 0; --r: 0 }",
        "html.client-js .mw-body { --js: 1 }",
        ".mw-parser-output a.external { background: url(ext.svg) right center no-repeat; padding-right: 13px }",
        ".mw-parser-output .infobox th { text-align: left; vertical-align: top }",
        ".mw-parser-output .infobox-label { padding-right: 0.6em }",
        ".mw-parser-output .infobox-data { line-height: 1.4 }",
        ".mw-parser-output .infobox .nowrap { white-space: nowrap }",
        "sup.reference a { white-space: nowrap }",
        ".mw-parser-output .cite-bracket { display: none }",
        ".mw-heading2 h2, .mw-parser-output h2 { font-family: serif; border-bottom: 1px solid #a2a9b1 }",
        ".mw-editsection { margin-left: 1em; font-size: small }",
        ".mw-editsection-bracket { color: #54595d }",
        ".mw-editsection a:not(.mw-editsection-visualeditor) { --e: 1 }",
        ".mw-parser-output p { margin: 0.5em 0 }",
        ".mw-parser-output p + ul { margin-top: 0 }",
        ".mw-parser-output ul > li:first-child { --f: 1 }",
        ".mw-parser-output li + li { --g: 1 }",
        "table.wikitable > tbody > tr > td, table.wikitable > tbody > tr > th { border: 1px solid #a2a9b1; padding: 0.2em 0.4em }",
        "table.wikitable > tbody > tr > th { background-color: #eaecf0 }",
        ".mw-parser-output .reflist { margin-bottom: 0.5em }",
        ".mw-parser-output ol.references li { --h: 1 }",
        ".mw-parser-output cite.citation { font-style: inherit }",
        ".mw-parser-output .citation .cs1-lock-free a { --k: 1 }",
        ".navbox { border: 1px solid #a2a9b1 }",
        ".navbox-list { border-left: 2px solid #fdfdfd }",
        ".navbox-odd { background-color: transparent }",
        ".hlist ul, .hlist li { display: inline; margin: 0 }",
        ".hlist li:not(:last-child)::after { content: \" · \"; font-weight: bold }",
        ".mw-parser-output .navbox-group { white-space: nowrap; text-align: right }",
        "a { color: #0645ad; text-decoration: none }",
        "a:hover { text-decoration: underline }",
        "a:visited { color: #0b0080 }",
        "a[href^=\"http\"] { --ext: 1 }",
        "a[rel~=nofollow] { --nf: 1 }",
        ":lang(de) { font-style: italic }",
        "code { font-family: monospace; background: #f8f9fa }",
        "figure[typeof~=\"mw:File/Thumb\"] > figcaption { padding: 6px }",
        ".mw-body h1, .mw-body .mw-heading1 { font-size: 1.8em }",
        ".vector-menu-content-list .mw-list-item a { --m: 1 }",
        ".vector-main-menu-container #p-navigation li:hover > a { --n: 1 }",
        ".mw-parser-output > p:empty { display: none }",
        ".mw-parser-output .flagicon { padding-right: 4px }",
        "td[style] { --st: 1 }",
        "@media screen { .mw-parser-output .infobox { float: right; clear: right; width: 22em } }",
        "@media screen and (min-width: 1000px) { .mw-body { margin-left: 11em } .vector-body { font-size: 0.875rem } }",
        "@media (max-width: 719px) { .mw-parser-output .infobox { width: 100% !important } }",
        "@media print { .mw-editsection, .navbox { display: none !important } }",
    ];
    for r in matching {
        // Until the property code lands only custom properties survive
        // parsing; give every matching rule one so its block is not empty.
        css.push_str(&r.replace("{ ", "{ --p: 1; "));
        css.push('\n');
    }
    let mut i = 0;
    while css.lines().count() < n {
        i += 1;
        let rule = match i % 12 {
            0 => format!(
                ".vector-menu-{i} .vector-menu-content-list li a {{ color: #202122; --r: {i} }}"
            ),
            1 => format!("#p-{i} .mw-list-item, #p-{i} .mw-list-item-js {{ margin: 0; --r: {i} }}"),
            2 => format!(".mw-ui-button-{i}:hover:not(:disabled) {{ background: #fff; --r: {i} }}"),
            3 => format!(".oo-ui-widget-{i} > .oo-ui-iconElement-icon {{ width: 20px; --r: {i} }}"),
            4 => format!("@media (max-width: 720px) {{ .x{i} {{ display: none; --r: {i} }} }}"),
            5 => format!(".ve-ce-branchNode-{i}::before {{ content: \"\"; --r: {i} }}"),
            6 => format!(".mw-parser-output .template-{i} td + td {{ padding: 0; --r: {i} }}"),
            7 => format!("body.skin-vector-2022 .vector-sticky-{i} .vector-icon {{ --r: {i} }}"),
            8 => format!(".cdx-button-{i}[aria-pressed=\"true\"] {{ --r: {i} }}"),
            9 => format!("html.client-nojs .feature-{i} {{ display: none; --r: {i} }}"),
            10 => format!(".mw-parser-output .sidebar-{i} .sidebar-list-title {{ --r: {i} }}"),
            _ => format!(
                ".mw-highlight-{i} .k, .mw-highlight-{i} .kd {{ font-weight: bold; --r: {i} }}"
            ),
        };
        css.push_str(&rule);
        css.push('\n');
    }
    css
}

struct Workload {
    doc: Document,
    stylist: Stylist,
    elements: usize,
}

fn workload(elements: usize, rules: usize) -> (Workload, f64) {
    let html = wiki_page(elements);
    let doc = parse_document(&html, &ParseOptions::default());
    let css = wiki_css(rules);
    let t = Instant::now();
    let sheet = Stylesheet::parse(
        &css,
        Some(Arc::from("https://en.wikipedia.org/w/load.php")),
        Origin::Author,
        false,
    );
    let parse_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut stylist = Stylist::new(Device::default());
    stylist.set_author_sheets(vec![Arc::new(sheet)]);
    let count = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    (
        Workload {
            doc,
            stylist,
            elements: count,
        },
        parse_ms,
    )
}

fn a_paragraph(doc: &Document, nth: usize) -> NodeId {
    doc.descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &atoms::P))
        .nth(nth)
        .unwrap()
}

/// Run the workload; returns (first full ms, best full ms, best incremental ms).
fn run(w: &mut Workload, rounds: usize) -> (f64, f64, f64) {
    let mut styles = StyleMap::new();
    let t = Instant::now();
    let stats = w.stylist.restyle(&mut w.doc, &mut styles, &AhemFont);
    let first = t.elapsed().as_secs_f64() * 1e3;
    assert_eq!(
        (stats.elements_styled + stats.elements_reused) as usize,
        w.elements
    );
    eprintln!("  first restyle stats: {stats:?}");
    let mut best_full = f64::MAX;
    for _ in 0..rounds {
        let mut fresh = StyleMap::new();
        let t = Instant::now();
        w.stylist.restyle(&mut w.doc, &mut fresh, &AhemFont);
        best_full = best_full.min(t.elapsed().as_secs_f64() * 1e3);
    }
    let mut best_incr = f64::MAX;
    let p = a_paragraph(&w.doc, w.elements / 40);
    for round in 0..rounds.max(3) * 4 {
        let new = if round % 2 == 0 {
            "mw-highlight-11"
        } else {
            ""
        };
        let t = Instant::now();
        let old = w
            .doc
            .element(p)
            .unwrap()
            .get_attr(&atoms::CLASS)
            .map(str::to_owned);
        w.doc.element_mut(p).unwrap().set_attr(atoms::CLASS, new);
        w.stylist.invalidate_attribute_change(
            &mut w.doc,
            p,
            &atoms::CLASS,
            old.as_deref(),
            Some(new),
        );
        let stats = w.stylist.restyle(&mut w.doc, &mut styles, &AhemFont);
        best_incr = best_incr.min(t.elapsed().as_secs_f64() * 1e3);
        // `.mw-highlight-N .k` makes the class an ancestor dependency: the
        // paragraph and its descendants restyle, nothing else.
        let p_subtree = w
            .doc
            .descendants(p)
            .filter(|&n| w.doc.is_element(n))
            .count();
        assert_eq!(
            (stats.elements_styled + stats.elements_reused) as usize,
            p_subtree,
            "{stats:?}"
        );
    }
    (first, best_full, best_incr)
}

/// Prefix every declaration's property name with `--` (benchmark helper;
/// a statement is a declaration when `;` or `}` ends it before any `{`).
fn customize(css: &str) -> String {
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len() + css.len() / 8);
    let mut depth = 0usize;
    let mut i = 0;
    let mut at_statement_start = false;
    while let Some(&c) = b.get(i) {
        match c {
            b'{' => {
                depth += 1;
                at_statement_start = true;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                at_statement_start = depth > 0;
            }
            b';' => at_statement_start = depth > 0,
            b'"' | b'\'' => {
                // Copy strings verbatim.
                let end = b
                    .get(i + 1..)
                    .and_then(|r| r.iter().position(|&x| x == c))
                    .map_or(b.len(), |p| i + 1 + p + 1);
                out.push_str(css.get(i..end).unwrap_or_default());
                i = end;
                continue;
            }
            c if at_statement_start && (c.is_ascii_alphabetic() || c == b'-') => {
                at_statement_start = false;
                let rest = b.get(i..).unwrap_or_default();
                let stop = rest
                    .iter()
                    .position(|&x| matches!(x, b';' | b'{' | b'}'))
                    .unwrap_or(rest.len());
                let is_decl = rest.get(stop) != Some(&b'{') && !rest.starts_with(b"--");
                if is_decl {
                    out.push_str("--");
                }
            }
            c if !c.is_ascii_whitespace() => at_statement_start = false,
            _ => {}
        }
        out.push(char::from(c));
        i += 1;
    }
    // Non-ASCII was copied byte-wise above; rebuild from bytes.
    String::from_utf8_lossy(&out.chars().map(|c| c as u8).collect::<Vec<u8>>()).into_owned()
}

/// A real page: `FERRITE_STYLE_BENCH_HTML=<page.html>` plus
/// `FERRITE_STYLE_BENCH_CSS=<a.css>:<b.css>` (its `<link>` sheets, saved
/// locally; inline `<style>` elements are taken from the page). Prints
/// timings and the CSS compat entries (unsupported selectors, at-rules).
#[test]
#[ignore = "timing probe on a saved page; run in release with --nocapture"]
fn real_page() {
    use ferrite_gfx::compat::{CompatArea, CompatLog};
    let Some(html_path) = std::env::var_os("FERRITE_STYLE_BENCH_HTML") else {
        eprintln!("FERRITE_STYLE_BENCH_HTML not set; skipping");
        return;
    };
    let html = std::fs::read_to_string(html_path).unwrap();
    let mut sources: Vec<String> = html
        .split("<style")
        .skip(1)
        .filter_map(|s| s.split_once('>').map(|(_, rest)| rest))
        .filter_map(|s| s.split("</style>").next())
        .map(str::to_owned)
        .collect();
    if let Some(css) = std::env::var_os("FERRITE_STYLE_BENCH_CSS") {
        for p in std::env::split_paths(&css) {
            sources.push(std::fs::read_to_string(p).unwrap());
        }
    }
    if std::env::var_os("FERRITE_STYLE_BENCH_CUSTOMIZE").is_some() {
        // Until the property code lands every real declaration is dropped
        // and rules with no declarations never enter the cascade; rename
        // properties to custom properties so matching cost is realistic.
        sources = sources.iter().map(|s| customize(s)).collect();
    }
    let t = Instant::now();
    let mut doc = parse_document(&html, &ParseOptions::default());
    let html_ms = t.elapsed().as_secs_f64() * 1e3;
    let log = CompatLog::new();
    let (sheets, css_ms) = log.scope(None, || {
        let t = Instant::now();
        let sheets: Vec<Arc<Stylesheet>> = sources
            .iter()
            .map(|s| Arc::new(Stylesheet::parse(s, None, Origin::Author, false)))
            .collect();
        (sheets, t.elapsed().as_secs_f64() * 1e3)
    });
    let elements = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    let mut stylist = Stylist::new(Device::default());
    stylist.set_author_sheets(sheets);
    let mut first = 0.0;
    let mut best = f64::MAX;
    for i in 0..6 {
        let mut styles = StyleMap::new();
        let t = Instant::now();
        let stats = stylist.restyle(&mut doc, &mut styles, &AhemFont);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        if i == 0 {
            first = ms;
            eprintln!("stats: {stats:?}");
        } else {
            best = best.min(ms);
        }
    }
    eprintln!(
        "{elements} elements, {} KB CSS in {} sheets\nHTML parse {html_ms:.1} ms, CSS parse {css_ms:.1} ms, \
         first restyle {first:.1} ms, full restyle {best:.1} ms",
        sources.iter().map(String::len).sum::<usize>() / 1024,
        sources.len()
    );
    for e in log.entries() {
        if e.area == CompatArea::Css && !e.feature.starts_with("property ") {
            eprintln!("  compat: {} ×{} ({})", e.feature, e.count, e.detail);
        }
    }
    if std::env::var_os("FERRITE_STYLE_BENCH_VERIFY").is_some() {
        let mut styles = StyleMap::new();
        stylist.restyle(&mut doc, &mut styles, &AhemFont);
        let checked = verify_sharing(&mut stylist, &doc, &styles);
        eprintln!("sharing verified: {checked} elements share a style with an identical cascade");
    }
}

/// Style sharing oracle: elements whose styles are the same `Arc` must
/// have identical cascades (same declarations, origins, layers, sources).
/// Returns the number of elements checked against another.
fn verify_sharing(stylist: &mut Stylist, doc: &Document, styles: &StyleMap) -> usize {
    use std::collections::HashMap;
    let mut groups: HashMap<usize, Vec<NodeId>> = HashMap::new();
    for n in doc.descendants(doc.root()) {
        if let Some(s) = styles.get(n) {
            groups.entry(Arc::as_ptr(s) as usize).or_default().push(n);
        }
    }
    let mut checked = 0;
    for members in groups.values().filter(|m| m.len() > 1) {
        let first = stylist.applicable_declarations(doc, members[0], None);
        for &m in &members[1..] {
            let other = stylist.applicable_declarations(doc, m, None);
            assert_eq!(
                first,
                other,
                "{:?} and {:?} share a style but cascade differently",
                doc.element(members[0]).map(|e| e.name.local.clone()),
                doc.element(m).map(|e| e.name.local.clone())
            );
            checked += 1;
        }
    }
    checked
}

#[test]
fn wiki_workload_small() {
    let (mut w, _) = workload(5_000, 600);
    let _ = run(&mut w, 1);
    // Every shared style is justified by an identical cascade.
    let mut styles = StyleMap::new();
    w.stylist.restyle(&mut w.doc, &mut styles, &AhemFont);
    let checked = verify_sharing(&mut w.stylist, &w.doc, &styles);
    assert!(checked > 1000, "{checked}");
}

#[test]
#[ignore = "timing probe; run in release with --nocapture"]
fn wiki_workload_timing() {
    let (mut w, parse_ms) = workload(50_000, 3_000);
    eprintln!(
        "elements: {}, stylesheet parse: {parse_ms:.2} ms",
        w.elements
    );
    let (first, full, incr) = run(&mut w, 5);
    eprintln!(
        "first restyle (incl. cascade build): {first:.2} ms\nfull restyle (best of 5): {full:.2} ms\nclass change + restyle (best): {incr:.3} ms"
    );
    assert!(w.elements >= 45_000, "{}", w.elements);
    assert!(full < 100.0, "full restyle {full:.2} ms");
    assert!(incr < 2.0, "incremental restyle {incr:.3} ms");
}

#[test]
#[ignore = "timing probe: restyle cost by stylesheet size"]
fn rule_count_scaling() {
    for rules in [0usize, 100, 3000] {
        let (mut w, _) = workload(50_000, rules);
        let mut best = f64::MAX;
        let mut build = 0.0;
        for i in 0..4 {
            if i == 0 {
                let t = Instant::now();
                w.stylist.invalidate_sheets();
                let mut s = StyleMap::new();
                w.stylist.restyle(&mut w.doc, &mut s, &AhemFont);
                build = t.elapsed().as_secs_f64() * 1e3;
                continue;
            }
            let mut s = StyleMap::new();
            let t = Instant::now();
            w.stylist.restyle(&mut w.doc, &mut s, &AhemFont);
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        eprintln!("rules {rules}: first {build:.1} ms, full {best:.1} ms");
    }
}
