//! Live-site loading report (network needed; ignored by default):
//!
//! ```text
//! FERRITE_LIVE_URLS="https://en.wikipedia.org/wiki/Rust_(programming_language) https://lobste.rs/" \
//!   cargo test --release -p ferrite-engine --test live -- --ignored --nocapture
//! ```
//!
//! For each URL it prints the load timings, every failed subresource with
//! its reason, the `<img>` elements that ended up without an image (and
//! why: no source selected, still unloaded, failed), and the most
//! frequent compat reports. Text is measured with the Ahem test font, so
//! layout numbers differ from the real browser; loading does not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_dom::atoms;
use ferrite_engine::{HeadlessPage, TAB_STACK_SIZE};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_net::{NetConfig, NetService};

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1e3)
}

fn report(url: &str, net: Arc<NetService>) {
    let mut page = HeadlessPage::new(Arc::new(AhemFont), Some(net), Size::new(1280.0, 900.0));
    let start = Instant::now();
    let loaded = page.load_url(url);
    let load = start.elapsed();
    let render_start = Instant::now();
    let list = page.render();
    let render = render_start.elapsed();
    let t = page.timings();
    println!("== {url}");
    println!("   result: {loaded:?}, title {:?}", page.title());
    println!(
        "   load {} (network {}, parse {}, discover {}, css parse {}, subresources {}), render {} (restyle {} total, layout {}, paint {})",
        ms(load),
        ms(t.network),
        ms(t.parse),
        ms(t.discover),
        ms(t.stylesheet_parse),
        ms(t.subresources),
        ms(render),
        ms(t.restyle_total),
        ms(t.layout_total),
        ms(t.paint_total),
    );
    println!(
        "   {} subresources requested, {} failed; {} elements styled, {} boxes, {} display items, canvas {}x{}",
        t.subresources_requested,
        t.subresources_failed,
        t.elements_styled,
        t.boxes_laid_out,
        list.items.len(),
        list.canvas_size.width,
        list.canvas_size.height
    );
    println!("   style sheets: {}", page.stylesheets().len());
    for f in page.failed_subresources() {
        println!("   FAILED {} — {}", f.url, f.reason);
    }
    let doc_ref = page.document();
    let doc = &*doc_ref;
    let resources = page.image_resources();
    let mut missing = 0;
    let mut total = 0;
    for n in doc.descendants(doc.root()) {
        if !doc.is_html_element(n, &atoms::IMG) {
            continue;
        }
        total += 1;
        if resources.by_node.contains_key(&n) {
            continue;
        }
        missing += 1;
        if missing <= 15 {
            let el = doc.element(n).unwrap();
            let attrs: Vec<String> = el
                .attrs
                .iter()
                .filter(|a| {
                    let name = a.name.local.as_str();
                    name.contains("src") || name == "loading" || name == "sizes"
                })
                .map(|a| {
                    let v: String = a.value.chars().take(120).collect();
                    format!("{}={v:?}", a.name.local.as_str())
                })
                .collect();
            println!("   img without image: {}", attrs.join(" "));
        }
    }
    println!("   <img>: {total}, without an image: {missing}");
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for e in page.compat().entries() {
        *counts
            .entry(format!("{}: {}", e.area.as_str(), e.feature))
            .or_default() += e.count;
    }
    let mut counts: Vec<(String, u64)> = counts.into_iter().collect();
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    for (feature, n) in counts.iter().take(12) {
        println!("   compat {n:>5} × {feature}");
    }
}

#[test]
#[ignore = "needs the network and FERRITE_LIVE_URLS"]
fn live_sites() {
    let Ok(urls) = std::env::var("FERRITE_LIVE_URLS") else {
        eprintln!("FERRITE_LIVE_URLS not set; skipping");
        return;
    };
    let net = NetService::new(NetConfig::default()).unwrap();
    let urls: Vec<String> = urls.split_whitespace().map(str::to_string).collect();
    std::thread::Builder::new()
        .stack_size(TAB_STACK_SIZE)
        .spawn(move || {
            for url in urls {
                report(&url, net.clone());
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
