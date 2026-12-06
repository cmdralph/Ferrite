//! Regressions found by checking real sites against current browsers
//! (Milestone 3 integration), each reduced to a minimal hand-written
//! document. Styled through the real cascade (UA sheet plus the document's
//! `<style>` elements) and laid out with the Ahem test font in an 800×600
//! viewport, so geometry is exact.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Rect, Size};
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};

struct Page {
    doc: Document,
    tree: LayoutTree,
}

/// Parse `html`, style it with its `<style>` elements over the UA sheet
/// and lay it out in an 800×600 viewport.
fn page(html: &str) -> Page {
    let mut doc = ferrite_html::parse_document(html, &Default::default());
    let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
    let sheets: Vec<Arc<Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .map(|n| {
            Arc::new(Stylesheet::parse(
                &doc.text_content(n),
                None,
                Origin::Author,
                quirks,
            ))
        })
        .collect();
    let viewport = Size::new(800.0, 600.0);
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let mut tree = LayoutTree::new();
    let images = ImageResources::default();
    let ctx = LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport,
    };
    tree.layout(&mut doc, &ctx);
    Page { doc, tree }
}

impl Page {
    fn id(&self, id: &str) -> NodeId {
        self.doc
            .get_element_by_id(self.doc.root(), id)
            .unwrap_or_else(|| panic!("no element #{id}"))
    }

    /// Page-coordinate border box of the first box of `#id`.
    fn rect(&self, id: &str) -> Rect {
        *self
            .tree
            .border_boxes(self.id(id))
            .first()
            .unwrap_or_else(|| panic!("no box for #{id}"))
    }
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

// ---------------------------------------------------------------------
// Baselines
// ---------------------------------------------------------------------

/// CSS Align 3 §9.1: only a block-axis *scroll container* takes the legacy
/// block-end margin edge baseline; `overflow: clip` is not one (CSS
/// Overflow 3 §3.1), so it keeps its line box baseline. Found on
/// docs.rs/GitHub: `<input type=submit>` (clipped by the UA sheet) sat
/// higher than a `<button>` next to it.
#[test]
fn overflow_clip_inline_block_keeps_its_text_baseline() {
    let p = page(
        "<!doctype html><style>body{margin:0;font:20px/1 Ahem}
         span{display:inline-block;width:20px;height:60px}</style>
         <div><span id=v>a</span><span id=c style='overflow:clip'>b</span><span
         id=h style='overflow:hidden'>c</span></div>",
    );
    // The scroll container sits on the baseline (60px above it); the other
    // two put their text baseline (16px below their top) there.
    assert_eq!(p.rect("h"), r(40.0, 0.0, 20.0, 60.0));
    assert_eq!(p.rect("v"), r(0.0, 44.0, 20.0, 60.0));
    assert_eq!(p.rect("c"), r(20.0, 44.0, 20.0, 60.0));
}

#[test]
fn submit_input_and_button_share_a_baseline() {
    let p = page(
        "<!doctype html><style>body{margin:0}</style>
         <div><input id=s type=submit value=Go> <button id=b>Go</button></div>",
    );
    let (s, b) = (p.rect("s"), p.rect("b"));
    assert_eq!(s.y(), b.y());
    assert_eq!(s.height(), b.height());
}
