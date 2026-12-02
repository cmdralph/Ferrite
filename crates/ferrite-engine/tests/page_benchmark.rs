//! Engine pipeline benchmark on a real page. Ignored by default; run with
//!
//! ```text
//! FERRITE_BENCH_PAGE=/path/to/page.html \
//!   cargo test --release -p ferrite-engine --test page_benchmark -- --ignored --nocapture
//! ```
//!
//! (e.g. `curl -o page.html https://en.wikipedia.org/wiki/United_States`).
//! The page loads offline through `HeadlessPage` (subresource fetches fail
//! at once), so this measures the engine's own stages: parse, discovery
//! (base URL, title, sheets, images, srcset), restyle, layout and paint.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

#[test]
#[ignore = "benchmark; needs FERRITE_BENCH_PAGE"]
fn load_real_page() {
    let Ok(path) = std::env::var("FERRITE_BENCH_PAGE") else {
        eprintln!("FERRITE_BENCH_PAGE not set; skipping");
        return;
    };
    let bytes = std::fs::read(&path).expect("read page");
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let mut best_load = Duration::MAX;
    let mut best_render = Duration::MAX;
    let mut last = None;
    for _ in 0..5 {
        let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(1280.0, 800.0));
        let start = Instant::now();
        page.load_html(&html, "https://en.wikipedia.org/wiki/Benchmark");
        best_load = best_load.min(start.elapsed());
        let start = Instant::now();
        let list = page.render();
        best_render = best_render.min(start.elapsed());
        last = Some((page, list));
    }
    let (page, list) = last.unwrap();
    let t = page.timings();
    let elements = page
        .document()
        .descendants(page.document().root())
        .filter(|&n| page.document().is_element(n))
        .count();
    println!(
        "page: {path} ({:.2} MB, {elements} elements, {} display items)",
        bytes.len() as f64 / 1e6,
        list.items.len()
    );
    println!(
        "load_html (parse + discovery + subresource bookkeeping): {:.2} ms (parse {:.2} ms, discovery {:.2} ms)",
        ms(best_load),
        ms(t.parse),
        ms(t.discover)
    );
    println!(
        "render: {:.2} ms (restyle {:.2} ms / {} elements, layout {:.2} ms, paint {:.2} ms)",
        ms(best_render),
        ms(t.restyle),
        t.elements_styled,
        ms(t.layout),
        ms(t.paint)
    );
    println!("title: {:?}", page.title());
    println!("compat entries: {}", page.compat().entries().len());
}
