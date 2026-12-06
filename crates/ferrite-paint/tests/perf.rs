//! Build-time benchmark on a synthetic page shaped like Wikipedia's longest
//! articles (about 60 000 boxes and 100 000 text fragments, ~1M glyphs).
//!
//! `cargo test --release -p ferrite-paint --test perf -- --ignored --nocapture`
//! (`FERRITE_BENCH_ROUNDS=n` sets the number of rounds, `FERRITE_BENCH_ASSERT=1`
//! enforces the 20 ms budget).
//!
//! The synthetic page is about twice the size of the largest real articles:
//! 2 500 paragraphs of 30 text runs (a third inside inline links), 417 tables
//! of 48 bordered cells, 313 lists of 10 items with bullet markers and 209
//! floated thumbnails.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::ImageKey;
use ferrite_layout::fragment::{BoxFragmentKind, Fragment, FragmentTree, ReplacedContent};

const WORD: &str = "wikipedia";

fn paragraph(node: &mut u32, y: f32, link: &St, plain: &St) -> Fragment {
    let mut lines = Vec::new();
    for l in 0..5 {
        let mut kids = Vec::new();
        let mut x = 0.0;
        for k in 0..6 {
            *node += 1;
            let t = text(
                *node,
                if k % 3 == 1 { 0.0 } else { x },
                0.0,
                WORD,
                14.0,
                plain,
            );
            if k % 3 == 1 {
                *node += 1;
                kids.push(inline(*node, r(x, 0.0, 126.0, 20.0), link, vec![t]));
            } else {
                kids.push(t);
            }
            x += 130.0;
        }
        lines.push(line(r(0.0, l as f32 * 20.0, 800.0, 20.0), 15.0, kids));
    }
    *node += 1;
    block(*node, r(0.0, y, 800.0, 100.0), &St::block(), lines)
}

fn table(node: &mut u32, y: f32, plain: &St) -> Fragment {
    let cell_style = St::block()
        .display(Display::Internal(DisplayInternal::TableCell))
        .bg(0xeaecf0)
        .border(1.0, LineStyle::Solid, 0xa2a9b1);
    let row_style = St::block().display(Display::Internal(DisplayInternal::TableRow));
    let mut rows = Vec::new();
    for rw in 0..12 {
        let mut cells = Vec::new();
        for c in 0..4 {
            *node += 1;
            let t = text(*node, 2.0, 2.0, WORD, 14.0, plain);
            *node += 1;
            cells.push(block(
                *node,
                r(c as f32 * 200.0, 0.0, 200.0, 24.0),
                &cell_style,
                vec![line(r(1.0, 1.0, 198.0, 22.0), 15.0, vec![t])],
            ));
        }
        *node += 1;
        rows.push(block(
            *node,
            r(0.0, rw as f32 * 24.0, 800.0, 24.0),
            &row_style,
            cells,
        ));
    }
    *node += 1;
    block(
        *node,
        r(0.0, y, 800.0, 288.0),
        &St::block()
            .display(Display::Normal {
                outside: DisplayOutside::Block,
                inside: DisplayInside::Table,
                list_item: false,
            })
            .border(1.0, LineStyle::Solid, 0xa2a9b1),
        rows,
    )
}

fn list(node: &mut u32, y: f32, plain: &St) -> Fragment {
    let mut items = Vec::new();
    for i in 0..10 {
        *node += 1;
        let marker = Fragment::Box(common::bx(
            BoxFragmentKind::Marker,
            *node,
            r(-16.0, 0.0, 16.0, 20.0),
            &St::inline().font_size(14.0),
            vec![],
        ));
        *node += 1;
        let t = text(*node, 0.0, 0.0, WORD, 14.0, plain);
        *node += 1;
        items.push(block(
            *node,
            r(24.0, i as f32 * 20.0, 776.0, 20.0),
            &St::block().display(Display::LIST_ITEM),
            vec![marker, line(r(0.0, 0.0, 776.0, 20.0), 15.0, vec![t])],
        ));
    }
    *node += 1;
    block(*node, r(0.0, y, 800.0, 200.0), &St::block(), items)
}

fn thumb(node: &mut u32, y: f32) -> Fragment {
    *node += 1;
    let img = Fragment::Box(common::bx(
        BoxFragmentKind::Replaced(ReplacedContent::Image {
            key: ImageKey(1),
            dest: r(0.0, 0.0, 220.0, 160.0),
        }),
        *node,
        r(4.0, 4.0, 220.0, 160.0),
        &St::inline(),
        vec![],
    ));
    *node += 1;
    block(
        *node,
        r(560.0, y, 230.0, 170.0),
        &St::block()
            .float_left()
            .bg(0xf8f9fa)
            .border(1.0, LineStyle::Solid, 0xc8ccd1),
        vec![line(r(0.0, 0.0, 228.0, 168.0), 160.0, vec![img])],
    )
}

pub fn synthetic_page() -> (FragmentTree, u32) {
    let link = St::inline().color(0x3366cc);
    let plain = St::inline().color(0x202122);
    let mut node = 1u32;
    let mut kids = Vec::new();
    let mut y = 0.0;
    for i in 0..2500 {
        kids.push(paragraph(&mut node, y, &link, &plain));
        y += 100.0;
        if i % 6 == 0 {
            kids.push(table(&mut node, y, &plain));
            y += 288.0;
        }
        if i % 8 == 0 {
            kids.push(list(&mut node, y, &plain));
            y += 200.0;
        }
        if i % 12 == 0 {
            kids.push(thumb(&mut node, y));
        }
    }
    let body = block(2, r(8.0, 8.0, 800.0, y), &St::block().bg(WHITE), kids);
    let t = tree(
        block(1, r(0.0, 0.0, 816.0, y + 16.0), &St::block(), vec![body]),
        1024.0,
        768.0,
    );
    (t, node)
}

#[test]
#[ignore = "benchmark; run in release with --ignored --nocapture"]
fn wikipedia_scale_build_time() {
    let (t, nodes) = synthetic_page();
    let mut inputs = Inputs::default();
    let data = ferrite_gfx::ImageData::new(2, 2, vec![128; 16]).unwrap_or_else(|| panic!());
    inputs.images.insert(ImageKey(1), Arc::new(data));
    inputs.visible = Some(r(0.0, 0.0, 1024.0, 768.0));
    let mut best = Duration::MAX;
    let mut items = 0;
    let mut glyphs = 0;
    let rounds: usize = std::env::var("FERRITE_BENCH_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    for _ in 0..rounds {
        let start = Instant::now();
        let list = ferrite_paint::build_from_fragments(&ferrite_paint::PaintInput {
            fragments: &t,
            canvas_size: t
                .root
                .as_ref()
                .map_or(size(0.0, 0.0), |r| r.border_box.size),
            images: &inputs.images,
            resources: &inputs.resources,
            scroll_offsets: &inputs.scroll_offsets,
            visible: r(0.0, 0.0, 1024.0, 768.0),
            doc: None,
            styles: None,
        });
        best = best.min(start.elapsed());
        items = list.items.len();
        glyphs = list
            .items
            .iter()
            .map(|i| match i {
                ferrite_paint::DisplayItem::Text(t) => t.glyphs.len(),
                _ => 0,
            })
            .sum();
        assert!(list.validate().is_ok());
    }
    println!(
        "synthetic page: ~{nodes} fragments, {items} display items, {glyphs} glyphs: best of {rounds} = {best:?}"
    );
    // Wall time depends on machine load; the 20 ms budget is asserted
    // only on request (on a quiet machine, release build).
    if !cfg!(debug_assertions) && std::env::var("FERRITE_BENCH_ASSERT").is_ok_and(|v| v == "1") {
        assert!(best < Duration::from_millis(20), "{best:?}");
    }
}

/// A real page through the CSS stylist, layout (Ahem text) and the
/// display-list builder, with its inline `<style>` sheets plus an optional
/// external stylesheet file:
///
/// ```text
/// FERRITE_LAYOUT_PAGE=page.html FERRITE_LAYOUT_CSS=all.css \
///   cargo test --release -p ferrite-paint --test perf -- --ignored real_page --nocapture
/// ```
#[test]
#[ignore = "benchmark; needs FERRITE_LAYOUT_PAGE"]
fn real_page_build_time() {
    use ferrite_css::properties::Origin;
    use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
    use ferrite_gfx::test_font::AhemFont;
    use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};
    let Ok(path) = std::env::var("FERRITE_LAYOUT_PAGE") else {
        eprintln!("FERRITE_LAYOUT_PAGE not set; skipping");
        return;
    };
    let html = String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
    let mut doc = ferrite_html::parse_document(&html, &Default::default());
    let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
    let mut sheets = Vec::new();
    if let Ok(css_path) = std::env::var("FERRITE_LAYOUT_CSS") {
        let css =
            String::from_utf8_lossy(&std::fs::read(css_path).unwrap_or_default()).into_owned();
        sheets.push(Arc::new(Stylesheet::parse(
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
        sheets.push(Arc::new(Stylesheet::parse(
            &css,
            None,
            Origin::Author,
            quirks,
        )));
    }
    let viewport = ferrite_gfx::Size::new(1280.0, 900.0);
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let resources = ImageResources::default();
    let mut layout = LayoutTree::new();
    layout.layout(
        &mut doc,
        &LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &resources,
            viewport,
        },
    );
    let images = std::collections::BTreeMap::new();
    let scroll_offsets = std::collections::HashMap::new();
    let mut best = Duration::MAX;
    let mut items = 0;
    for _ in 0..10 {
        let start = Instant::now();
        let list = ferrite_paint::build_display_list(&ferrite_paint::PaintContext {
            doc: &doc,
            styles: &styles,
            layout: &layout,
            images: &images,
            resources: &resources,
            scroll_offsets: &scroll_offsets,
            visible: r(0.0, 0.0, 1280.0, 900.0),
        });
        best = best.min(start.elapsed());
        items = list.items.len();
    }
    println!(
        "real page: {path}: {items} display items, canvas height {}: best of 10 = {best:?}",
        layout.content_size().height
    );
}
