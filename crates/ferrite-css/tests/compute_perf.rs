//! Performance: computing 50,000 element styles from realistic declaration
//! lists (a Wikipedia-like mix of UA and author rules, custom properties
//! and `var()`) must take under 50 ms in release builds. Run with
//! `cargo test --release -p ferrite-css --test compute_perf -- --nocapture`.

use std::sync::Arc;
use std::time::Instant;

use ferrite_css::computed::ComputedStyle;
use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, Origin, ParserContext, PropertyDeclaration,
    compute_style, parse_declaration,
};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;

struct Rule {
    origin: Origin,
    decls: Vec<(PropertyDeclaration, bool)>,
}

fn rule(origin: Origin, css: &str) -> Rule {
    let ctx = ParserContext {
        base_url: Some(Arc::from("https://en.wikipedia.org/w/load.php")),
        quirks: false,
        ..ParserContext::default()
    };
    let mut decls = Vec::new();
    for raw in parse_declaration_list(css) {
        for d in parse_declaration(&raw, &ctx).unwrap_or_default() {
            decls.push((d, raw.important));
        }
    }
    Rule { origin, decls }
}

/// Element "kinds", each matching a set of rules (indices into `rules`).
fn setup() -> (Vec<Rule>, Vec<Vec<usize>>) {
    let ua = Origin::UserAgent;
    let au = Origin::Author;
    let rules = vec![
        // 0..: UA sheet.
        rule(ua, "display: block"),
        rule(ua, "display: block; margin-block: 1em"),
        rule(ua, "display: list-item; text-align: match-parent"),
        rule(
            ua,
            "font-weight: bold; font-size: 1.5em; margin-block: 0.83em",
        ),
        rule(
            ua,
            "color: -webkit-link; text-decoration: underline; cursor: pointer",
        ),
        rule(
            ua,
            "display: table; border-collapse: separate; border-spacing: 2px; box-sizing: border-box; text-indent: initial",
        ),
        rule(
            ua,
            "display: table-cell; padding: 1px; vertical-align: inherit",
        ),
        rule(ua, "font-family: monospace; white-space: pre"),
        rule(ua, "display: inline-block"),
        // 9..: author sheet (Vector-like).
        rule(
            au,
            "--color-base: #202122; --color-progressive: #36c; --border-color-base: #a2a9b1; --font-size-medium: 1rem; \
             --background-color-base: #fff; --spacing-50: 8px; --line-height-medium: 1.6",
        ),
        rule(
            au,
            "font-family: sans-serif; color: var(--color-base); background-color: var(--background-color-base)",
        ),
        rule(
            au,
            "margin: 0.5em 0 1em 0; line-height: inherit; padding: 0",
        ),
        rule(
            au,
            "color: var(--color-progressive); background: none; text-decoration: none",
        ),
        rule(
            au,
            "font-size: 0.875rem; line-height: var(--line-height-medium)",
        ),
        rule(
            au,
            "border: 1px solid var(--border-color-base); background-color: #f8f9fa; padding: 0.2em 0.4em; border-collapse: collapse",
        ),
        rule(
            au,
            "float: right; clear: right; margin: 0.5em 0 1em 1em; width: 22em; font-size: 88%; line-height: 1.5em",
        ),
        rule(
            au,
            "display: flex; flex-wrap: wrap; align-items: center; gap: var(--spacing-50)",
        ),
        rule(
            au,
            "position: relative; z-index: 1; overflow: hidden; border-radius: 2px; box-shadow: 0 1px 1px rgba(0,0,0,0.15)",
        ),
        rule(
            au,
            "font-weight: normal; font-family: 'Linux Libertine', Georgia, Times, serif; border-bottom: 1px solid #a2a9b1",
        ),
        rule(
            au,
            "list-style-type: disc; margin: 0.3em 0 0 1.6em; list-style-image: none",
        ),
        rule(
            au,
            "vertical-align: super; line-height: 1; font-size: 75%; white-space: nowrap",
        ),
        rule(
            au,
            "max-width: calc(100% - 2em); min-height: 1.6em; transition: color 100ms ease",
        ),
        rule(
            au,
            "background-image: linear-gradient(transparent, transparent), url(/static/images/icon.svg); background-position: right center; background-repeat: no-repeat",
        ),
    ];
    let kinds = vec![
        vec![0, 9, 10],  // body/html-ish
        vec![1, 11, 13], // p
        vec![4, 12],     // a
        vec![4, 12, 20], // sup > a
        vec![2, 19],     // li
        vec![0, 16, 17], // div.flex
        vec![5, 14, 15], // table.infobox
        vec![6, 14],     // td
        vec![3, 18],     // h2
        vec![7, 13],     // pre
        vec![8, 21, 22], // span.icon
        vec![],          // span
    ];
    (rules, kinds)
}

#[test]
fn compute_50k_styles() {
    let (rules, kinds) = setup();
    let lists: Vec<Vec<ApplicableDeclaration<'_>>> = kinds
        .iter()
        .map(|k| {
            let mut v: Vec<ApplicableDeclaration<'_>> = Vec::new();
            for &r in k {
                let rule = &rules[r];
                for (d, imp) in &rule.decls {
                    v.push(ApplicableDeclaration {
                        decl: d,
                        origin: rule.origin,
                        layer: u32::MAX,
                        important: *imp,
                    });
                }
            }
            v.sort_by_key(|a| a.origin as u32);
            v
        })
        .collect();
    let decls_per_element: usize = lists.iter().map(Vec::len).sum::<usize>() / lists.len();
    let fonts = AhemFont;
    let make_ctx = |is_root| ComputeContext {
        viewport: Size::new(1280.0, 800.0),
        root_font_size: 16.0,
        fonts: &fonts,
        quirks: false,
        is_root,
        element: None,
        prefers_dark: false,
        device_pixel_ratio: 2.0,
    };
    let root = compute_style(&lists[0], None, false, &make_ctx(true));
    // A tree: a chain of ancestors 12 deep, cycling through kinds.
    const N: usize = 50_000;
    let run = || {
        let mut ancestors: Vec<ComputedStyle> = vec![root.clone()];
        let mut checksum = 0.0f32;
        let start = Instant::now();
        for i in 0..N {
            let kind = &lists[(i * 7 + i / 13) % lists.len()];
            let depth = 1 + (i % 12);
            ancestors.truncate(depth.min(ancestors.len()));
            let parent = ancestors.last().unwrap_or(&root);
            let style = compute_style(kind, Some(parent), false, &make_ctx(false));
            checksum += style.font.size;
            ancestors.push(style);
        }
        (start.elapsed(), checksum)
    };
    // Warm up caches, then measure the best of three runs.
    let _ = run();
    // FERRITE_PERF_LOOP=n repeats the workload for profiling.
    if let Some(n) = std::env::var("FERRITE_PERF_LOOP")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    {
        for _ in 0..n {
            let _ = run();
        }
    }
    let mut best = std::time::Duration::MAX;
    for _ in 0..3 {
        let (t, sum) = run();
        assert!(sum.is_finite());
        best = best.min(t);
    }
    println!(
        "compute_style: {N} elements, ~{decls_per_element} declarations each: {:.2} ms ({:.0} ns/element)",
        best.as_secs_f64() * 1000.0,
        best.as_nanos() as f64 / N as f64
    );
    if std::env::var_os("FERRITE_PERF_DETAIL").is_some() {
        // Per kind: 5,000 elements each, children of the root.
        for (k, list) in lists.iter().enumerate() {
            let start = Instant::now();
            for _ in 0..5_000 {
                let s = compute_style(list, Some(&root), false, &make_ctx(false));
                std::hint::black_box(&s);
            }
            println!(
                "  kind {k:2}: {:5.0} ns/element ({} declarations)",
                start.elapsed().as_nanos() as f64 / 5_000.0,
                list.len()
            );
        }
    }
    if !cfg!(debug_assertions) {
        assert!(best.as_millis() < 50, "50k styles took {best:?}");
    }
}

/// Parsing declarations (the property layer only: tokens and component
/// values come from the syntax layer) for a stylesheet-sized workload.
#[test]
fn parse_declarations_throughput() {
    let samples = [
        "color: #202122",
        "background-color: rgba(0, 0, 0, 0.05)",
        "margin: 0.5em 0 1em 0",
        "padding: 0 0 0 1.6em",
        "font-family: 'Linux Libertine', 'Georgia', 'Times', serif",
        "font: bold 0.875rem/1.6 sans-serif",
        "border: 1px solid #a2a9b1",
        "border-radius: 2px 2px 0 0",
        "background: url(/w/skins/Vector/images/bullet-icon.svg) no-repeat left 0.5em top 0.6em / 5px",
        "background-image: linear-gradient(to bottom, rgba(255,255,255,0) 0%, #fff 50%)",
        "display: flex",
        "flex: 1 1 auto",
        "grid-template-columns: repeat(auto-fill, minmax(12em, 1fr))",
        "width: calc(100% - 2em)",
        "max-width: 60em",
        "box-shadow: 0 1px 1px rgba(0, 0, 0, 0.15), inset 0 0 0 1px #c8ccd1",
        "transition: color 100ms ease, background-color 100ms ease",
        "text-decoration: underline dotted",
        "line-height: 1.6",
        "white-space: nowrap",
        "transform: translateY(-50%) rotate(45deg)",
        "color: var(--color-base, #202122)",
        "--background-color-interactive: #eaecf0",
        "font-size: clamp(1rem, 2vw + 0.5rem, 1.5rem)",
        "-webkit-user-select: none",
        "list-style: none",
        "overflow: hidden auto",
        "position: sticky",
        "z-index: 3",
        "content: \"\\2022\" counter(list-item) \". \"",
    ];
    let one: String = (0..1000)
        .map(|i| format!("{}; ", samples[i % samples.len()]))
        .collect();
    let css = one.repeat(30);
    let raw = parse_declaration_list(&css);
    let ctx = ParserContext {
        base_url: Some(Arc::from("https://en.wikipedia.org/w/load.php")),
        quirks: false,
        ..ParserContext::default()
    };
    let mut best = std::time::Duration::MAX;
    let mut count = 0;
    for _ in 0..3 {
        let start = Instant::now();
        count = 0;
        for d in &raw {
            if let Ok(v) = parse_declaration(d, &ctx) {
                count += v.len();
            }
        }
        best = best.min(start.elapsed());
    }
    println!(
        "parse_declaration: {} declarations -> {count} longhands in {:.2} ms ({:.0} ns/declaration)",
        raw.len(),
        best.as_secs_f64() * 1000.0,
        best.as_nanos() as f64 / raw.len() as f64
    );
    assert!(count > raw.len());
    if !cfg!(debug_assertions) {
        assert!(
            best.as_millis() < 100,
            "{} declarations took {best:?}",
            raw.len()
        );
    }
}
