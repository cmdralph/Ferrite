//! Times parse, style, layout, paint and the software compositor on an
//! HTML file (inline styles and `<style>` text only; the Ahem font), the
//! way the `layout_flex_grid` harness drives them. Built with debug info,
//! so it is also the convenient target for `sample`/`perf` when a hostile
//! document is slow.
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example layout_html -- FILE [ROUNDS]
//! ```

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_compositor::FrameParams;
use ferrite_compositor::software;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, atoms};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, Rect, Size};
use ferrite_html::{ParseOptions, parse_document};
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};
use ferrite_paint::{PaintContext, build_display_list};

/// The text of every `<style>` element.
fn style_text(doc: &Document) -> String {
    let mut css = String::new();
    for n in doc.descendants(doc.root()) {
        if doc.is_html_element(n, &atoms::STYLE) {
            css.push_str(&doc.text_content(n));
        }
    }
    css
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: layout_html FILE [ROUNDS]");
        std::process::exit(2);
    };
    let rounds: usize = args.next().and_then(|r| r.parse().ok()).unwrap_or(1);
    let html = match std::fs::read_to_string(&path) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let viewport = Size::new(800.0, 600.0);
    for round in 0..rounds {
        let mut t = [Duration::ZERO; 5];
        let start = Instant::now();
        let mut doc = parse_document(&html, &ParseOptions { scripting: false });
        t[0] = start.elapsed();

        let start = Instant::now();
        let sheet = Arc::new(Stylesheet::parse(
            &style_text(&doc),
            None,
            Origin::Author,
            false,
        ));
        let mut stylist = Stylist::new(Device {
            viewport,
            ..Device::default()
        });
        stylist.set_author_sheets(vec![sheet]);
        let mut styles = StyleMap::new();
        stylist.restyle(&mut doc, &mut styles, &AhemFont);
        t[1] = start.elapsed();

        let start = Instant::now();
        let images = ImageResources::default();
        let mut tree = LayoutTree::new();
        tree.layout(
            &mut doc,
            &LayoutContext {
                styles: &styles,
                text: &AhemFont,
                images: &images,
                viewport,
            },
        );
        t[2] = start.elapsed();

        let start = Instant::now();
        let decoded = BTreeMap::new();
        let offsets = HashMap::new();
        let list = build_display_list(&PaintContext {
            doc: &doc,
            styles: &styles,
            layout: &tree,
            images: &decoded,
            resources: &images,
            scroll_offsets: &offsets,
            visible: Rect::new(0.0, 0.0, viewport.width, viewport.height),
        });
        t[3] = start.elapsed();

        let start = Instant::now();
        let params = FrameParams {
            viewport: Rect::new(0.0, 0.0, viewport.width, viewport.height),
            scale: 1.0,
            clear_color: Color::WHITE,
        };
        let _ = software::render(&list, &params, Arc::new(AhemFont));
        t[4] = start.elapsed();
        println!(
            "round {round}: parse {:.1?}, style {:.1?}, layout {:.1?}, paint {:.1?}, raster {:.1?}; \
             {} items, canvas {:?}",
            t[0],
            t[1],
            t[2],
            t[3],
            t[4],
            list.items.len(),
            tree.content_size()
        );
    }
}
