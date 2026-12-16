//! Inline formatting × floats and static positions in inline content
//! (CSS 2.1 §9.4.2, §9.5, §9.5.1, §10.3.7, §10.6.4), styled through the
//! real cascade and laid out with the Ahem test font, so geometry is exact.
//! Each test is a reduced WPT failure (named in its comment).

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
    let images = ImageResources::default();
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

const BASE: &str = "body{margin:0;font:20px/1 Ahem} div{width:200px}";

// ---------------------------------------------------------------------
// Floats in inline content (CSS 2.1 §9.5.1)
// ---------------------------------------------------------------------

#[test]
fn float_after_br_goes_on_the_next_line() {
    // WPT abspos/static-inside-float-inside-inline: the forced break ends
    // the line before the float, also at the end of the text.
    let p = page(&format!(
        "<style>{BASE} #f{{float:left;width:30px;height:30px}}</style>
         <div><span style='line-height:50px'>X<br><span id=f></span></span></div>"
    ));
    assert_eq!(p.rect("f"), r(0.0, 50.0, 30.0, 30.0));
}

#[test]
fn abspos_after_br_is_on_the_next_line() {
    // WPT abspos/hypothetical-inline-alone-on-second-line.
    let p = page(&format!(
        "<style>{BASE} #a{{position:absolute;width:5px;height:5px}}</style>
         <div>XX<br><span id=a></span></div>"
    ));
    assert_eq!(p.rect("a"), r(0.0, 20.0, 5.0, 5.0));
}

#[test]
fn a_float_deferred_below_the_line_defers_the_later_ones() {
    // WPT floats/floats-placement-vertical-003: the first float does not
    // fit beside the line and goes below it; the second would fit but may
    // not be placed above the first (rule 5).
    let p = page(&format!(
        "<style>{BASE} #a{{float:left;width:200px;height:20px}}
         #b{{float:left;width:20px;height:20px}}</style>
         <div>X <span id=a></span><span id=b></span></div>"
    ));
    assert_eq!(p.rect("a"), r(0.0, 20.0, 200.0, 20.0));
    assert_eq!(p.rect("b"), r(0.0, 40.0, 20.0, 20.0));
}

#[test]
fn trailing_spaces_do_not_count_when_fitting_a_float() {
    // WPT floats-clear/floats-006: "X " plus two floats fill the line
    // exactly once the space before them is trimmed (and the first float
    // placed is not counted twice).
    let p = page(&format!(
        "<style>{BASE} #x{{font-size:100px}} .f{{float:left;width:50px;height:50px}}</style>
         <div><span id=x>X</span> <span class=f id=a></span> <span class=f id=b></span></div>"
    ));
    assert_eq!(p.rect("a"), r(0.0, 0.0, 50.0, 50.0));
    assert_eq!(p.rect("b"), r(50.0, 0.0, 50.0, 50.0));
    assert_eq!(p.rect("x").x(), 100.0);
}

#[test]
fn a_float_after_text_is_placed_beside_the_line_and_shortens_it() {
    // The float fits after the first word: it goes beside the first line
    // and the rest of the text wraps in the narrower line box.
    let p = page(&format!(
        "<style>{BASE} #f{{float:right;width:60px;height:60px}}</style>
         <div><span id=t>XX <span id=f></span>XXX XXX XXX</span></div>"
    ));
    assert_eq!(p.rect("f"), r(140.0, 0.0, 60.0, 60.0));
    // "XX XXX" (120px) fits in 140px, "XXX" goes to the next line.
    let lines = p.tree.border_boxes(p.id("t"));
    assert_eq!(lines.first().map(|r| r.width()), Some(120.0));
}

#[test]
fn a_float_inside_nowrap_text_goes_below_an_overflowing_line() {
    // WPT floats/float-nowrap-7: the float cannot be separated from the
    // unbreakable text after it, which does not fit.
    let p = page(&format!(
        "<style>{BASE} #f{{float:right;width:60px;height:60px}}</style>
         <div style='white-space:nowrap'>X<span id=f></span>XXXXXXXXXXXX</div>"
    ));
    assert_eq!(p.rect("f"), r(140.0, 20.0, 60.0, 60.0));
}

#[test]
fn a_tall_line_avoids_floats_over_its_whole_height() {
    // WPT floats/floats-wrap-top-below-inline-001l: the second line box
    // (50px tall) overlaps the second float, which starts below its top.
    let p = page(&format!(
        "<style>{BASE} div{{width:400px}} .f{{float:left;clear:left}}
         .i{{display:inline-block;vertical-align:top;width:200px;height:50px}}</style>
         <div><span class=f style='width:50px;height:75px'></span>\
         <span class=f style='width:100px;height:75px'></span>\
         <span class=i id=a></span> <span class=i id=b></span></div>"
    ));
    assert_eq!(p.rect("a"), r(50.0, 0.0, 200.0, 50.0));
    assert_eq!(p.rect("b"), r(100.0, 50.0, 200.0, 50.0));
}

// ---------------------------------------------------------------------
// Empty line boxes (CSS 2.1 §9.4.2)
// ---------------------------------------------------------------------

#[test]
fn edges_cancelling_out_still_make_the_line_non_empty() {
    // WPT margin-padding-clear/margin-right-114: a border and a negative
    // margin of the same width are "non-zero margins, padding or borders".
    let p = page(&format!(
        "<style>{BASE} #s{{font:50px/1 Ahem;border-right:50px solid;margin-right:-50px}}</style>
         <div id=d><span id=s> <div></div> </span></div>"
    ));
    assert_eq!(p.rect("d").height(), 50.0);
}

// ---------------------------------------------------------------------
// Static positions in inline content (CSS 2.1 §10.3.7, §10.6.4)
// ---------------------------------------------------------------------

#[test]
fn block_level_abspos_after_edges_of_an_inline_starts_below_the_line() {
    // WPT abspos/static-inside-inline-002: the inline's start edge (a
    // border cancelled by a negative margin) precedes the abspos box.
    let p = page(&format!(
        "<style>{BASE} #s{{line-height:50px;border-left:50px solid;margin-left:-50px}}
         #a{{position:absolute;width:10px;height:10px}}</style>
         <div><span id=s><div id=a></div>X</span></div>"
    ));
    assert_eq!(p.rect("a"), r(0.0, 50.0, 10.0, 10.0));
}

#[test]
fn block_level_abspos_in_rtl_inline_content_is_at_the_right_edge() {
    // CSS 2.1 §10.3.7: in a right-to-left containing block `right` is set
    // to the static position, the start (right) edge of the hypothetical
    // block box.
    let p = page(&format!(
        "<style>{BASE} #c{{direction:rtl;margin-left:100px}}
         #a{{position:absolute;width:10px;height:10px}}</style>
         <div id=c><span>XX<div id=a></div></span></div>"
    ));
    assert_eq!(p.rect("a"), r(290.0, 20.0, 10.0, 10.0));
}

#[test]
fn inline_abspos_on_an_empty_rtl_line_is_at_its_start_edge() {
    // An empty line beside a right float: the static position is the
    // line's right edge, left of the float.
    let p = page(&format!(
        "<style>{BASE} #c{{direction:rtl}} #f{{float:right;width:50px;height:50px}}
         #a{{position:absolute;width:10px;height:10px}}</style>
         <div id=c><span id=f></span><span id=a></span></div>"
    ));
    assert_eq!(p.rect("a"), r(140.0, 0.0, 10.0, 10.0));
}

#[test]
fn an_empty_relative_inline_is_the_containing_block_of_its_abspos_child() {
    // WPT positioning/toogle-abspos-on-relpos-inline-child: the inline box
    // has no content, but still exists (CSS 2.1 §10.1: the containing block
    // is the bounding box around its padding boxes), and its line box has
    // no height (§9.4.2).
    let p = page(&format!(
        "<style>{BASE} #c{{height:50px;padding:50px 0 0 50px;margin-bottom:7px}}
         #r{{position:relative}}
         #a{{position:absolute;top:-50px;left:-50px;width:100px;height:100px}}</style>
         <div id=c> <span id=r> <span id=a></span> </span> </div><div id=n>X</div>"
    ));
    assert_eq!(p.rect("a"), r(0.0, 0.0, 100.0, 100.0));
    // The container keeps its height: the zero-height line adds nothing.
    assert_eq!(p.rect("c").height(), 100.0);
    assert_eq!(p.rect("n").y(), 107.0);
}

#[test]
fn a_list_item_holding_only_a_relative_inline_with_an_abspos_child_keeps_its_marker_line() {
    // CSS Lists 3 §3.1: the marker needs a line box. The zero-height line
    // that keeps the relative inline (§9.4.2, §10.1) is not that line.
    let p = page(&format!(
        "<style>{BASE} li{{width:200px}} #r{{position:relative}} #a{{position:absolute}}</style>
         <ul style='margin:0;padding:0 0 0 40px'><li id=l><a id=r><b id=a>x</b></a></li></ul><div id=n>X</div>"
    ));
    assert_eq!(p.rect("l").height(), 20.0);
    assert_eq!(p.rect("n").y(), 20.0);
}

#[test]
fn an_empty_block_holding_a_relative_inline_with_an_abspos_child_collapses_through() {
    // CSS 2.1 §9.4.2: the zero-height line box is treated as not existing
    // for anything but positioning its contents, so the margins of the
    // block still collapse through it (§8.3.1): A and B are 20px apart.
    let p = page(&format!(
        "<style>{BASE} p{{margin:0}} #m{{margin:20px 0}} #r{{position:relative}}
         #a{{position:absolute;top:0;left:0;width:10px;height:10px}}</style>
         <p id=pa>A</p><div id=m><span id=r><b id=a></b></span></div><p id=pb>B</p>"
    ));
    assert_eq!(p.rect("pb").y(), 40.0);
    // The abspos box is still inside the relative inline's containing block.
    assert_eq!(p.rect("a").width(), 10.0);
}

#[test]
fn an_empty_leading_block_with_a_relative_abspos_holder_lets_margins_collapse_with_its_parent() {
    // The holder block at the start of a parent does not stop the next
    // heading's top margin from collapsing with the parent's.
    let p = page(&format!(
        "<style>{BASE} #w{{margin-top:0}} #h{{margin:30px 0 0}} #r{{position:relative}}
         #a{{position:absolute}}</style>
         <div id=w><span id=r><b id=a></b></span><h3 id=h style='font-size:20px'>H</h3></div>"
    ));
    // The wrapper's top edge is at the collapsed margin, not 0.
    assert_eq!(p.rect("w").y(), 30.0);
    assert_eq!(p.rect("h").y(), 30.0);
}

#[test]
fn an_abspos_box_in_a_collapsed_through_holder_block_has_its_static_position_there() {
    // The block is empty and zero-height, at the end of the collapsed
    // margin (CSS 2.1 §8.3.1); the box's static position is its content top.
    let p = page(&format!(
        "<style>{BASE} p{{margin:0}} #m{{margin:20px 0}} #r{{position:relative}}
         #a{{position:absolute;width:10px;height:10px}}</style>
         <p>A</p><div id=m><span id=r><b id=a></b></span></div><p id=pb>B</p>"
    ));
    assert_eq!(p.rect("m"), r(0.0, 40.0, 200.0, 0.0));
    assert_eq!(p.rect("a"), r(0.0, 40.0, 10.0, 10.0));
    assert_eq!(p.rect("pb").y(), 40.0);
}
