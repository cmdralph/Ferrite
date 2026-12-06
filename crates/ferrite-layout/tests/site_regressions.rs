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

/// HTML §15.5.6/§15.5.16: text entry widgets and drop-down selects are
/// inline-blocks holding one line of text, centred in the content box (the
/// UA sheet's `align-content: center`), so their baseline is that line's,
/// not the bottom margin edge. Found on docs.rs, GitHub and Wikipedia: the
/// icon label next to a search box sat 11px low. With Ahem 20px/1 (ascent
/// 16, descent 4), a 40px content box, 2px borders and 3px/5px padding the
/// line's baseline is 2 + 3 + (40 − 20) / 2 + 16 = 31px below the top.
#[test]
fn text_inputs_and_selects_use_their_text_baseline() {
    let p = page(
        "<!doctype html><style>body{margin:0;font:20px/1 Ahem}
         div{height:100px}
         input,select,textarea{font:20px/1 Ahem;border:2px solid;padding:3px 0 5px;
           margin:0;height:40px;width:100px;box-sizing:content-box}</style>
         <div><span id=t1>X</span><input id=i1></div>
         <div><span id=t2>X</span><select id=s2><option>Ab</select></div>
         <div><span id=t3>X</span><input id=i3 type=search></div>
         <div><span id=t4>X</span><textarea id=a4></textarea></div>
         <div><span id=t5>X</span><select id=s5 multiple><option>Ab</select></div>
         <div style='display:flex;align-items:baseline'><span id=t6>X</span><input
         id=i6></div>
         <div style='display:grid;grid:auto/auto auto;align-items:baseline'><span
         id=t7>X</span><input id=i7></div>",
    );
    // Baseline 31px below the control's top; the span's top is 16px above.
    for (t, c, y) in [("t1", "i1", 0.0), ("t2", "s2", 100.0), ("t3", "i3", 200.0)] {
        assert_eq!(p.rect(c).y(), y, "#{c}");
        assert_eq!(p.rect(t).y(), y + 15.0, "#{t} next to #{c}");
    }
    // Textareas (scroll containers) and list boxes keep the bottom margin
    // edge (52px below the top), as in current browsers.
    for (t, c, y) in [("t4", "a4", 300.0), ("t5", "s5", 400.0)] {
        assert_eq!(p.rect(c).y(), y, "#{c}");
        assert_eq!(p.rect(t).y(), y + 36.0, "#{t} next to #{c}");
    }
    // Flex and grid baseline alignment use the same first baseline.
    for (t, c, y) in [("t6", "i6", 500.0), ("t7", "i7", 600.0)] {
        assert_eq!(p.rect(c).y(), y, "#{c}");
        assert_eq!(p.rect(t).y(), y + 15.0, "#{t} next to #{c}");
    }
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
