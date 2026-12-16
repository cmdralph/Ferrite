//! Flex layout (CSS Flexbox 1) geometry with the Ahem font: documents
//! styled by the real CSS cascade (UA sheet plus the `<style>` elements).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::fragment::Fragment;
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};

/// Lay out `html` (its `<style>` sheets cascade) in an 800×600 viewport.
fn css(html: &str) -> Laid {
    css_images(html, ImageResources::default())
}

fn css_images(html: &str, images: ImageResources) -> Laid {
    let mut doc = parse(html);
    let viewport = GSize::new(800.0, 600.0);
    let sheets: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .map(|n| {
            Arc::new(Stylesheet::parse(
                &doc.text_content(n),
                None,
                Origin::Author,
                false,
            ))
        })
        .collect();
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let mut tree = LayoutTree::new();
    let stats = {
        let ctx = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport,
        };
        tree.layout(&mut doc, &ctx)
    };
    Laid {
        doc,
        styles,
        tree,
        images,
        viewport,
        stats,
    }
}

const BASE: &str = "<!DOCTYPE html><style>body { margin: 0; font: 10px/1 Ahem; } \
                    .f { display: flex; } .c { display: flex; flex-direction: column; }</style>";

fn doc(body: &str, style: &str) -> String {
    format!("{BASE}<style>{style}</style><body>{body}</body>")
}

/// Ids of the box children of `#id`'s fragment, in fragment order.
fn child_ids(l: &Laid, id: &str) -> Vec<String> {
    let (f, _) = l.frag(id);
    f.children
        .iter()
        .filter_map(|c| match c {
            Fragment::Box(b) => b.node.and_then(|n| {
                l.doc
                    .element(n)
                    .and_then(|e| e.get_attr(&ferrite_dom::atoms::ID).map(str::to_owned))
            }),
            _ => None,
        })
        .collect()
}

// ----------------------------------------------------------------------
// Basics: base sizes, growing, shrinking, wrapping
// ----------------------------------------------------------------------

#[test]
fn row_items_sit_side_by_side_and_stretch() {
    let l = css(&doc(
        "<div class=f id=f><div id=a style='width:50px'></div>\
         <div id=b style='width:30px;height:40px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("f"), r(0.0, 0.0, 800.0, 40.0));
    // `a` stretches to the line's cross size.
    assert_eq!(l.rect("a"), r(0.0, 0.0, 50.0, 40.0));
    assert_eq!(l.rect("b"), r(50.0, 0.0, 30.0, 40.0));
}

#[test]
fn flex_grow_distributes_free_space() {
    let l = css(&doc(
        "<div class=f style='width:300px'><div id=a style='flex:1'></div>\
         <div id=b style='flex:2'></div><div id=c style='width:60px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("a").width(), 80.0);
    assert_eq!(l.rect("b").width(), 160.0);
    assert_eq!(l.rect("c").x(), 240.0);
}

#[test]
fn flex_shrink_is_weighted_by_base_size_and_respects_min_content() {
    let l = css(&doc(
        "<div class=f style='width:200px'><div id=a style='width:200px'></div>\
         <div id=b style='width:100px'></div><div id=c style='width:100px'>XXXXXXXXX</div></div>",
        "",
    ));
    // c cannot shrink below its min-content width (90px, §4.5): 110px of
    // overflow goes to a and b in proportion 2:1 first, then refreezes.
    assert_eq!(l.rect("c").width(), 90.0);
    let a = l.rect("a").width();
    let b = l.rect("b").width();
    assert!((a + b - 110.0).abs() < 0.01, "{a} {b}");
    assert!((a - 2.0 * b).abs() < 0.01, "{a} {b}");
}

#[test]
fn wrap_creates_lines_and_wrap_reverse_flips_them() {
    let body = "<div class=f id=f style='width:100px;flex-wrap:WRAP'>\
                <div id=a style='width:60px;height:10px'></div>\
                <div id=b style='width:60px;height:20px'></div></div>";
    let l = css(&doc(&body.replace("WRAP", "wrap"), ""));
    assert_eq!(l.rect("f").height(), 30.0);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 60.0, 10.0));
    assert_eq!(l.rect("b"), r(0.0, 10.0, 60.0, 20.0));
    let l = css(&doc(&body.replace("WRAP", "wrap-reverse"), ""));
    assert_eq!(l.rect("a"), r(0.0, 20.0, 60.0, 10.0));
    assert_eq!(l.rect("b"), r(0.0, 0.0, 60.0, 20.0));
}

#[test]
fn column_container_sums_hypothetical_heights() {
    let l = css(&doc(
        "<div class=c id=f style='width:100px'><div id=a>X</div>\
         <div id=b style='height:30px;margin-top:5px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("f").height(), 45.0);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 100.0, 10.0));
    assert_eq!(l.rect("b"), r(0.0, 15.0, 100.0, 30.0));
}

#[test]
fn order_reorders_fragments_and_positions() {
    let l = css(&doc(
        "<div class=f id=f><div id=a style='order:2;width:10px'></div>\
         <div id=b style='order:-1;width:20px'></div><div id=c style='width:30px'></div></div>",
        "",
    ));
    assert_eq!(child_ids(&l, "f"), ["b", "c", "a"]);
    assert_eq!(l.rect("b").x(), 0.0);
    assert_eq!(l.rect("c").x(), 20.0);
    assert_eq!(l.rect("a").x(), 50.0);
}

// ----------------------------------------------------------------------
// Form controls and replaced items
// ----------------------------------------------------------------------

#[test]
fn replaced_and_atomic_items_stretch_in_column_containers() {
    let l = css(&doc(
        "<div class=c style='width:300px'><input id=i type=button value=X></div>\
         <div class=c style='width:300px'><canvas id=k width=20 height=10></canvas></div>",
        "",
    ));
    assert_eq!(l.rect("i").width(), 300.0);
    // A canvas has an aspect ratio: its height follows the stretched width
    // (§9.2 step 3 case B).
    assert_eq!(l.rect("k"), r(0.0, l.rect("k").y(), 300.0, 150.0));
}

#[test]
fn replaced_item_content_size_ignores_its_own_min_main_size() {
    // WPT flex-aspect-ratio-img-row-007: the flex base size of an image is
    // its natural width (1px), not its min-width (100px), so growing
    // shares the free space from 1px and the min-width then freezes it.
    let l = css(&doc(
        "<div class=f style='width:200px'><canvas id=i width=1 height=1 \
         style='min-width:100px;flex:1 0 auto'></canvas>\
         <div id=d style='flex:1 0 1px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("i"), r(0.0, 0.0, 100.0, 100.0));
    assert_eq!(l.rect("d"), r(100.0, 0.0, 100.0, 100.0));
}

#[test]
fn replaced_item_min_size_is_transferred_from_a_definite_cross_size() {
    // WPT flex-minimum-width-flex-items-007: min-width: auto of an image
    // with a definite height is its height through the aspect ratio.
    let l = css(&doc(
        "<div class=f style='width:10px'><canvas id=i width=60 height=60 \
         style='height:100px'></canvas></div>",
        "",
    ));
    assert_eq!(l.rect("i").width(), 100.0);
}

#[test]
fn space_around_overflowing_falls_back_to_start() {
    // Box Alignment 3: the fallback of space-around is `safe center`.
    let l = css(&doc(
        "<div class=f style='width:100px;justify-content:space-around'>\
         <div id=a style='flex:none;width:60px'></div>\
         <div id=b style='flex:none;width:60px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("a").x(), 0.0);
    assert_eq!(l.rect("b").x(), 60.0);
}

#[test]
fn over_constrained_margins_follow_the_containing_block_direction() {
    // CSS 2.1 §10.3.3: an rtl box in an ltr containing block keeps its
    // left margin; the right one gives way (and the other way round).
    let l = css(&doc(
        "<div id=a style='direction:rtl;width:100px;height:10px'></div>\
         <div style='direction:rtl'><div id=b style='direction:ltr;width:100px;height:10px'>\
         </div></div>",
        "",
    ));
    assert_eq!(l.rect("a").x(), 0.0);
    assert_eq!(l.rect("b").x(), 700.0);
}

#[test]
fn column_wrap_fit_content_item_is_resized_against_its_line() {
    // WPT align-self-016: after the line grows to 200px, the
    // `align-self: start` item is shrink-to-fit against the line.
    let l = css(&doc(
        "<div class=c style='flex-wrap:wrap;width:100px'>\
         <div id=i style='align-self:start'>\
         <div style='float:left;width:100px;height:100px'></div>\
         <div style='float:left;width:100px;height:100px'></div></div>\
         <div style='width:200px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("i"), r(0.0, 0.0, 200.0, 200.0));
}

#[test]
fn nested_flex_container_content_height_ignores_its_definite_height() {
    // WPT flex-minimum-height-flex-items-029: the automatic minimum height
    // of a column flex container with height 500px is its content height
    // (100px), not 500px.
    let l = css(&doc(
        "<div class=c><div class=c id=inner \
         style='flex-wrap:wrap;flex:1 0 0px;height:500px'>\
         <div style='flex:1 0 0px;width:100px'><div style='height:50px'></div></div>\
         <div style='flex:1 0 0px;width:100px'><div style='height:50px'></div></div>\
         </div></div>",
        "",
    ));
    assert_eq!(l.rect("inner").height(), 100.0);
}

#[test]
fn safe_alignment_puts_overflowing_items_at_the_start() {
    // Box Alignment 3 §4.4: `safe` aligns an overflowing subject to the
    // start (the writing-mode start, even for row-reverse).
    let l = css(&doc(
        "<div class=f style='width:90px;height:90px;flex-direction:row-reverse;\
         justify-content:safe flex-start;align-items:safe center'>\
         <div id=a style='flex:0 0 100px;height:100px'></div></div>\
         <div class=f style='width:90px;height:90px;align-items:center'>\
         <div id=b style='flex:0 0 50px;height:100px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 0.0, 100.0, 100.0));
    // Unsafe (the default) centers and overflows on both sides.
    assert_eq!(l.rect("b").y(), 90.0 - 5.0);
}

#[test]
fn baseline_alignment_with_a_baseline_outside_the_item() {
    // WPT baseline-outside-flex-item: the descent below the shared
    // baseline may be negative; the line is as tall as the item.
    let l = css(&doc(
        "<div class=f id=f style='width:100px;align-items:baseline'>\
         <div style='height:100px;min-width:100px'><div style='margin-top:200px'>X</div>\
         </div></div>",
        "",
    ));
    assert_eq!(l.rect("f").height(), 100.0);
}

#[test]
fn baseline_alignment_in_a_column_container_aligns_line_left_edges() {
    // WPT align-baseline: with wrap-reverse the widest item is flush with
    // cross-start (the right), the others share its left edge.
    let l = css(&doc(
        "<div class=c style='align-items:baseline;flex-wrap:wrap-reverse'>\
         <div id=a style='width:100px;height:10px'></div>\
         <div id=b style='width:300px;height:10px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("b").x(), 500.0);
    assert_eq!(l.rect("a").x(), 500.0);
}

#[test]
fn out_of_flow_children_split_anonymous_items() {
    // WPT anonymous-flex-item-004: "Two" and "lines" are separate items.
    let l = css(&doc(
        "<div class=c id=f style='width:100px'>Two <span style='position:absolute'></span>lines</div>",
        "",
    ));
    let (f, _) = l.frag("f");
    let boxes = f
        .children
        .iter()
        .filter(|c| matches!(c, Fragment::Box(b) if b.node.is_none()))
        .count();
    assert_eq!(boxes, 2);
    assert_eq!(l.rect("f").height(), 20.0);
}

#[test]
fn relatively_positioned_items_contain_their_abspos_descendants() {
    // WPT flex-item-position-relative-001.
    let l = css(&doc(
        "<div class=f style='width:100px;height:100px'>\
         <div id=i style='width:50px;height:50px;position:relative;top:50px;left:50px'>\
         <div id=a style='position:absolute;width:50px;height:50px;left:100%;top:100%'>\
         </div></div></div>",
        "",
    ));
    assert_eq!(l.rect("i"), r(50.0, 50.0, 50.0, 50.0));
    assert_eq!(l.rect("a"), r(100.0, 100.0, 50.0, 50.0));
}

#[test]
fn intrinsic_width_with_negative_margins_and_stretched_ratio_items() {
    // WPT negative-margins-001: contributions may be negative.
    let l = css(&doc(
        "<div style='width:40px'><div class=f id=a style='display:inline-flex'>\
         <div style='width:40px;height:10px'></div>\
         <div style='width:20px;height:10px;margin-left:-40px'></div></div></div>",
        "",
    ));
    assert_eq!(l.rect("a").width(), 20.0);
    // WPT aspect-ratio-intrinsic-size-003: an item with an aspect ratio
    // stretched to a fixed-height container contributes its transferred
    // width.
    let l = css(&doc(
        "<div class=f id=b style='display:inline-flex;height:100px'>\
         <div style='aspect-ratio:1/1'></div></div>",
        "",
    ));
    assert_eq!(l.rect("b").width(), 100.0);
}

#[test]
fn container_aspect_ratio_gives_a_definite_height() {
    // WPT flex-aspect-ratio-cross-size-001.
    let l = css(&doc(
        "<div class=f id=f style='width:400px;aspect-ratio:2/1'>\
         <canvas id=i width=1 height=1></canvas></div>",
        "",
    ));
    assert_eq!(l.rect("f").height(), 200.0);
    assert_eq!(l.rect("i"), r(0.0, 0.0, 200.0, 200.0));
}

#[test]
fn table_items_never_shrink_below_their_min_content() {
    // WPT table-as-item-fixed-min-width-3.
    let l = css(&doc(
        "<div class=f style='width:100px'>\
         <div id=t style='display:table;min-width:50px'><div style='display:table-cell'>\
         <div style='width:100px;height:100px'></div></div></div>\
         <div id=s style='height:100px;flex-basis:100px;min-width:0'></div></div>",
        "",
    ));
    assert_eq!(l.rect("t").width(), 100.0);
    assert_eq!(l.rect("s").width(), 0.0);
}

#[test]
fn white_space_only_runs_are_not_items_even_when_preserved() {
    // WPT whitespace-in-flexitem-001 (§4).
    let l = css(&doc(
        "<div class=f id=f style='white-space:pre;justify-content:space-around;width:100px'>\
         <div id=a style='flex:none;width:30px;height:10px'></div> &#9;\n</div>",
        "",
    ));
    assert_eq!(l.rect("a").x(), 35.0);
}

#[test]
fn wrap_reverse_container_baseline_comes_from_the_top_line() {
    // WPT flexbox-baseline-multi-line-horiz-002: the first baseline set is
    // the block-start-most line's.
    let l = css(&doc(
        "<div>a<div class=f id=f style='display:inline-flex;flex-wrap:wrap-reverse;width:40px'>\
         <div style='width:40px;font-size:20px;line-height:20px'>x</div>\
         <div id=t style='width:40px'>y</div></div></div>",
        "",
    ));
    // The top line holds `t`, whose baseline is 8px below its top.
    assert_eq!(l.rect("t").y(), l.rect("f").y());
    assert_eq!(l.frag("f").0.baseline, Some(8.0));
}

#[test]
fn incremental_relayout_updates_flexed_siblings() {
    let mut l = css(&doc(
        "<div class=f style='width:200px'><div id=a style='flex:none'>XX</div>\
         <div id=b style='flex:1'></div></div>",
        "",
    ));
    assert_eq!(l.rect("b"), r(20.0, 0.0, 180.0, 10.0));
    let text = l.doc.first_child(l.id("a")).unwrap();
    l.doc.set_character_data(text, "XXXXX".to_owned());
    l.relayout();
    assert_eq!(l.rect("a").width(), 50.0);
    assert_eq!(l.rect("b"), r(50.0, 0.0, 150.0, 10.0));
}

#[test]
fn min_width_max_content_counts_in_min_content_contributions() {
    // WPT flex-item-content-is-min-width-max-content (CSS Sizing 3 §3.1).
    let l = css(&doc(
        "<div class=f style='width:0'><div id=i>\
         <div style='min-width:max-content'>X X X</div></div></div>",
        "",
    ));
    assert_eq!(l.rect("i").width(), 50.0);
}

#[test]
fn indefinite_column_item_keeps_percentages_indefinite() {
    // WPT percentage-heights-008 (§9.8): the inner column container's
    // height is not definite, so its 50% item has an auto height.
    let l = css(&doc(
        "<div class=c><div class=c><div style='height:100px;width:100px'></div>\
         <div id=p style='height:50%'></div></div></div>",
        "",
    ));
    assert_eq!(l.rect("p").height(), 0.0);
}

#[test]
fn flexed_main_size_with_indefinite_basis_is_not_definite() {
    // WPT percentage-heights-016/018 (§9.8): with a content basis in an
    // indefinite column container, the item's flexed size is not definite
    // (its own `height` notwithstanding): its 100% child has an auto
    // height.
    for basis in ["content", "0%"] {
        let l = css(&doc(
            &format!(
                "<div class=c><div id=i style='flex:1 1 {basis};height:100px;min-height:0'>\
                 <div style='height:100px;width:100px'></div>\
                 <div id=p style='height:100%;width:100px'></div></div></div>"
            ),
            "",
        ));
        assert_eq!(l.rect("p").height(), 0.0, "{basis}");
    }
    // With a definite basis the flexed size is definite.
    let l = css(&doc(
        "<div class=c><div id=i style='flex:0 0 50px'>\
         <div id=p style='height:100%'></div></div></div>",
        "",
    ));
    assert_eq!(l.rect("p").height(), 50.0);
}

#[test]
fn stretched_item_height_is_definite_for_intrinsic_sizes() {
    // WPT aspect-ratio-intrinsic-size-001 (§9.8): the stretched item's
    // height is definite, so its `height: 100%` canvas is 100px tall and,
    // through its 1:1 ratio, 100px wide, which sizes the item.
    let l = css(&doc(
        "<div style='display:inline-flex;height:100px'><div id=i>\
         <canvas id=k width=10 height=10 style='height:100%;display:block'></canvas>\
         </div></div>",
        "",
    ));
    assert_eq!(l.rect("k"), r(0.0, 0.0, 100.0, 100.0));
    assert_eq!(l.rect("i"), r(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn stretched_text_inputs_fit_a_column_container() {
    // WPT stretch-input-in-column: text inputs and textareas have an
    // intrinsic width (HTML §15.5.6), not a specified one, so they stretch
    // to the container rather than overflowing it.
    let l = css(&doc(
        "<div class=c style='width:100px'><input id=i></div>\
         <div class=c style='width:100px'><textarea id=t></textarea></div>\
         <div class=f><input id=n></div>",
        "input, textarea { border: 0; padding: 0; font: 10px/1 Ahem }",
    ));
    assert_eq!(l.rect("i").width(), 100.0);
    assert_eq!(l.rect("t").width(), 100.0);
    // Unstretched: 20 characters of the font's average width (`0`).
    assert_eq!(l.rect("n").width(), 200.0);
}

#[test]
fn table_items_flex_and_stretch_with_their_captions() {
    // WPT table-as-item-flex-cross-size / -stretch-cross-size: the flexed
    // or stretched size is the wrapper's, captions included; the table
    // grid gets what they leave.
    let body = "<table id=t style='border-spacing:0;flex-grow:1'>\
                <caption style='height:10px'></caption>\
                <caption style='height:20px;caption-side:bottom'></caption>\
                <tr><td id=d></td></tr></table>";
    for class in ["f", "c"] {
        let l = css(&doc(
            &format!("<div class={class} style='width:100px;height:100px'>{body}</div>"),
            "",
        ));
        assert_eq!(l.rect("t").height(), 100.0, "{class}");
        assert_eq!(l.rect("d"), r(0.0, 10.0, 100.0, 70.0), "{class}");
    }
}

#[test]
fn table_item_heights_and_bases_size_the_grid_box() {
    // WPT table-as-item-stretch-cross-size-3: `height` sizes the table grid
    // box; the caption comes on top of it.
    let l = css(&doc(
        "<div class=c style='width:100px'><table id=t style='border-spacing:0;height:90px'>\
         <caption style='height:10px'></caption><tr><td id=d></td></tr></table></div>",
        "",
    ));
    assert_eq!(l.rect("t").height(), 100.0);
    assert_eq!(l.rect("d"), r(0.0, 10.0, 100.0, 90.0));
    // WPT table-as-item-inflexible-in-column-2: so does a definite flex
    // basis (content-box: 50px plus the 20px of borders), with the 30px
    // caption outside.
    let l = css(&doc(
        "<div class=c><div id=t style='display:table;box-sizing:content-box;\
         border:10px solid;width:80px;flex:0 0 50px'>\
         <div style='display:table-caption;height:10px;border:10px solid'></div></div></div>",
        "",
    ));
    assert_eq!(l.rect("t"), r(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn table_item_flex_basis_overrides_its_specified_width() {
    // WPT table-as-item-specified-width: a table's `width` is not another
    // minimum width in flex layout.
    let l = css(&doc(
        "<div class=f><div id=t style='display:table;width:500px;height:10px;\
         flex:0 0 100px'></div></div>",
        "",
    ));
    assert_eq!(l.rect("t").width(), 100.0);
}

#[test]
fn fixed_percentage_width_tables_fill_their_flex_items() {
    // WPT fixed-table-layout-with-percentage-width-in-flex-item: such a
    // table has an "infinite" max-content width, so equal items share the
    // container equally.
    let l = css(&doc(
        "<div class=f style='width:300px'><div id=a><div class=t></div></div>\
         <div id=b><div class=t></div></div><div id=c><div class=t></div></div></div>",
        ".t { display: table; table-layout: fixed; width: 100%; height: 10px }",
    ));
    assert_eq!(l.rect("a").width(), 100.0);
    assert_eq!(l.rect("b"), r(100.0, 0.0, 100.0, 10.0));
    assert_eq!(l.rect("c").x(), 200.0);
}

#[test]
fn table_items_with_percentage_cells_take_their_max_content_width() {
    // WPT table-as-item-percent-width-cell-001: 100% cells do not make a
    // table item's max-content width fill the container.
    let l = css(&doc(
        "<div class=f style='width:200px'><table id=t style='border-spacing:0'>\
         <tr><td style='width:100%;padding:0'>X</td><td style='width:100%;padding:0'>Y</td>\
         </tr></table></div>",
        "",
    ));
    assert_eq!(l.rect("t").width(), 20.0);
    // The reference: `width: min-content` sizes a table in a block to its
    // min-content width (CSS Sizing 3 §3.2), not the available width.
    let l = css(&doc(
        "<div style='width:200px'><table id=t style='border-spacing:0;width:min-content'>\
         <tr><td style='width:100%;padding:0'>X</td><td style='width:100%;padding:0'>Y</td>\
         </tr></table></div>",
        "",
    ));
    assert_eq!(l.rect("t").width(), 20.0);
}

/// An `auto` margin of a grid item is free space: it does not add to the
/// automatic minimum size of a grid container in a column flexbox.
#[test]
fn auto_margins_of_grid_items_do_not_stop_the_grid_from_shrinking() {
    let page = |header: u32, item: &str| {
        css(&doc(
            &format!(
                "<div class=f style='flex-direction:column;height:600px'>\
                 <div style='height:{header}px;flex-shrink:0'></div>\
                 <div id=m style='display:grid;height:600px'>\
                 <div id=c style='{item};width:200px;height:100px'></div></div></div>"
            ),
            "",
        ))
    };
    let l = page(60, "margin:auto");
    assert_eq!(l.rect("m"), r(0.0, 60.0, 800.0, 540.0));
    assert_eq!(l.rect("c"), r(300.0, 280.0, 200.0, 100.0));
    assert_eq!(page(450, "margin-bottom:auto").rect("m").height(), 150.0);
}

/// Lay out `page(h0)`, change the height of `#t` to `h1` and relayout
/// incrementally. The result must match a fresh layout of `page(h1)`: the
/// intrinsic sizes of boxes below `#t` that follow its height (percentage
/// and stretched heights, CSS Sizing 3 §5.1) must not be reused from
/// before (WPT css-flexbox/aspect-ratio-intrinsic-size-*, col-wrap-009).
fn height_change(page: impl Fn(u32) -> String, h0: u32, h1: u32, ids: &[&str]) -> Laid {
    let mut l = css(&doc(&page(h0), ""));
    let n = l.id("t");
    let mut s = (**l.styles.get(n).unwrap()).clone();
    height(&mut s, h1 as f32);
    l.styles.set(n, Arc::new(s));
    l.doc.mark_dirty(n, ferrite_dom::NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    let fresh = css(&doc(&page(h1), ""));
    for id in ids {
        assert_eq!(l.rect(id), fresh.rect(id), "#{id}");
    }
    l
}

#[test]
fn percentage_height_flex_container_transfers_its_stretched_ratio_item() {
    // WPT aspect-ratio-intrinsic-size-005/-011/-012/-013/-014 (CSS Sizing 4
    // §5.1, Flexbox §9.8): `height: 100%` resolves against the definite
    // height of the containing block in the container's intrinsic sizes,
    // so a stretched item with an aspect ratio gives it its width, and the
    // widths follow the height when it changes.
    let page = |ratio: &'static str, wrapper: &'static str, extra: &'static str| {
        move |h: u32| {
            format!(
                "<div id=t style='height:{h}px;{wrapper};background:green'>\
                 <div id=f style='display:flex;height:100%'>{extra}\
                 <div id=i style='aspect-ratio:{ratio}'></div></div></div>"
            )
        }
    };
    // min-content, 1:1 (005).
    let l = height_change(
        page("1/1", "width:min-content", ""),
        50,
        100,
        &["t", "f", "i"],
    );
    assert_eq!(l.rect("t"), r(0.0, 0.0, 100.0, 100.0));
    assert_eq!(l.rect("i"), r(0.0, 0.0, 100.0, 100.0));
    // fit-content (011).
    let l = height_change(page("1/1", "width:fit-content", ""), 50, 100, &["t", "i"]);
    assert_eq!(l.rect("t").width(), 100.0);
    // A 2:1 ratio (012).
    let l = height_change(page("2/1", "width:min-content", ""), 50, 100, &["t", "i"]);
    assert_eq!(l.rect("t"), r(0.0, 0.0, 200.0, 100.0));
    // Another item with a width of its own (013).
    let l = height_change(
        page("1/1", "width:min-content", "<div style='width:30px'></div>"),
        50,
        100,
        &["t", "i"],
    );
    assert_eq!(l.rect("t"), r(0.0, 0.0, 130.0, 100.0));
    // A float shrinks to fit it (014).
    let l = height_change(page("1/1", "float:left", ""), 50, 100, &["t", "i"]);
    assert_eq!(l.rect("t"), r(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn percentage_height_replaced_descendants_follow_the_stretched_height() {
    // WPT aspect-ratio-intrinsic-size-002: the canvas's `height: 100%`
    // resolves against its stretched flex item, whose height follows the
    // container's.
    let l = height_change(
        |h| {
            format!(
                "<div id=t style='display:inline-flex;height:{h}px'><div id=i>\
                 <canvas id=k width=10 height=10 style='height:100%;display:block'></canvas>\
                 </div></div>"
            )
        },
        50,
        100,
        &["t", "i", "k"],
    );
    assert_eq!(l.rect("t"), r(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn percentage_height_chain_sizes_the_flex_basis_of_an_item() {
    // WPT percentage-heights-014: the item's `height: 50%` resolves against
    // the container's definite height, so its canvas (`height: 100%`) is
    // 100px tall and its 1:1 ratio makes the item's automatic minimum size
    // 100px wide (the other item gets none).
    let l = height_change(
        |h| {
            format!(
                "<div id=t class=f style='width:100px;height:{h}px'>\
                 <div id=a style='height:50%;flex:1;background:green'>\
                 <canvas id=k width=10 height=10 style='height:100%;display:block'></canvas></div>\
                 <div id=b style='flex:1'></div></div>"
            )
        },
        100,
        200,
        &["a", "b", "k"],
    );
    assert_eq!(l.rect("a"), r(0.0, 0.0, 100.0, 100.0));
    assert_eq!(l.rect("b").width(), 0.0);
}

#[test]
fn column_wrap_container_breaks_at_its_stretched_or_percentage_height() {
    // WPT intrinsic-size/col-wrap-009: a max-content wide column wrapping
    // container is as wide as its columns, which break at the height it
    // is stretched to; and col-wrap-dynamic: at its `max-height` as a
    // percentage of a definite height.
    let l = height_change(
        |h| {
            format!(
                "<div id=t class=f style='height:{h}px'>\
                 <div id=w style='display:flex;flex-flow:column wrap;width:max-content'>\
                 <span id=a style='width:50px;height:100px'></span>\
                 <span id=b style='width:50px;height:100px'></span></div></div>"
            )
        },
        200,
        100,
        &["w", "a", "b"],
    );
    assert_eq!(l.rect("w"), r(0.0, 0.0, 100.0, 100.0));
    assert_eq!(l.rect("b").x(), 50.0);
    let l = height_change(
        |h| {
            format!(
                "<div id=t style='width:max-content;height:{h}px'>\
                 <div id=w style='display:flex;flex-flow:column wrap;max-height:100%'>\
                 <div style='min-width:50px;min-height:100px'></div>\
                 <div style='min-width:50px;min-height:100px'></div></div></div>"
            )
        },
        200,
        100,
        &["t", "w"],
    );
    assert_eq!(l.rect("t"), r(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn an_abspos_column_wrap_container_resolves_its_percentage_height_against_its_containing_block() {
    // CSS 2.1 §10.1: the containing block of an absolutely positioned box
    // is its nearest positioned ancestor (500px), not its parent (50px), so
    // all ten items fit one column and the shrink-to-fit width is one
    // item's, not ten columns'.
    let items: String = (0..10)
        .map(|_| "<div style='width:40px;height:50px'></div>")
        .collect();
    let l = css(&doc(
        &format!(
            "<div style='position:relative;height:500px'><div style='height:50px'>\
             <div id=a style='position:absolute;display:flex;flex-flow:column wrap;height:100%'>{items}</div>\
             </div></div>"
        ),
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 0.0, 40.0, 500.0));
}

/// Ten 40x50px items for a column wrap container.
fn ten_items() -> String {
    (0..10)
        .map(|_| "<div style='width:40px;height:50px'></div>")
        .collect()
}

#[test]
fn an_abspos_column_wrap_container_resolves_against_its_parent_when_that_is_the_containing_block() {
    // CSS 2.1 §10.1: here the box-tree parent is the positioned ancestor, so
    // its 100px height is the limit: two items per column, five columns.
    let l = css(&doc(
        &format!(
            "<div style='position:relative;height:100px'>\
             <div id=a style='position:absolute;display:flex;flex-flow:column wrap;height:100%'>{}</div>\
             </div>",
            ten_items()
        ),
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 0.0, 200.0, 100.0));
}

#[test]
fn an_abspos_box_resolves_against_the_padding_box_of_its_containing_block() {
    // The padding box is 150px high (100px + 50px padding): three items per
    // column, four columns.
    let l = css(&doc(
        &format!(
            "<div style='position:relative;height:100px;padding-top:50px'>\
             <div id=a style='position:absolute;display:flex;flex-flow:column wrap;height:100%'>{}</div>\
             </div>",
            ten_items()
        ),
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 50.0, 160.0, 150.0));
}

#[test]
fn an_abspos_box_with_no_positioned_ancestor_resolves_against_the_initial_containing_block() {
    // The initial containing block is the 600px viewport, not the 50px
    // parent: ten 100px items make two columns of six and four.
    let items: String = (0..10)
        .map(|_| "<div style='width:40px;height:100px'></div>")
        .collect();
    let l = css(&doc(
        &format!(
            "<div style='height:50px'>\
             <div id=a style='position:absolute;display:flex;flex-flow:column wrap;height:100%'>{items}</div>\
             </div>"
        ),
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 0.0, 80.0, 600.0));
}

#[test]
fn a_fixed_box_resolves_against_the_viewport_not_a_positioned_ancestor() {
    let items: String = (0..10)
        .map(|_| "<div style='width:40px;height:100px'></div>")
        .collect();
    let l = css(&doc(
        &format!(
            "<div style='position:relative;height:100px'>\
             <div id=a style='position:fixed;display:flex;flex-flow:column wrap;height:100%'>{items}</div>\
             </div>"
        ),
        "",
    ));
    assert_eq!(l.rect("a").size, ferrite_gfx::Size::new(80.0, 600.0));
}

#[test]
fn an_abspos_box_resolves_against_a_containing_block_whose_height_its_insets_make_definite() {
    // The positioned ancestor has `top: 0; bottom: 0` and `height: auto`
    // (CSS 2.1 §10.6.4), so it is 100px high, and its abspos child resolves 100%
    // against that.
    let l = css(&doc(
        &format!(
            "<div style='position:relative;height:100px'>\
             <div style='position:absolute;inset:0'>\
             <div id=a style='position:absolute;display:flex;flex-flow:column wrap;height:100%'>{}</div>\
             </div></div>",
            ten_items()
        ),
        "",
    ));
    assert_eq!(l.rect("a"), r(0.0, 0.0, 200.0, 100.0));
}

#[test]
fn a_percentage_height_chain_through_an_abspos_box_follows_its_containing_block() {
    // The image's 100% height resolves against the abspos box's own
    // percentage of its containing block (300px), so its intrinsic width,
    // and the shrink-to-fit width of the abspos box, are 300px.
    let html = doc(
        "<div style='position:relative;width:600px;height:300px'>\
         <div id=a style='position:absolute;height:100%'><img id=i style='height:100%'></div></div>",
        "",
    );
    let mut images = ImageResources::default();
    let n = parse(&html)
        .get_element_by_id(parse(&html).root(), "i")
        .unwrap();
    images.by_node.insert(
        n,
        ferrite_layout::LoadedImage {
            key: ferrite_gfx::ImageKey(1),
            width: 100,
            height: 100,
        },
    );
    let l = css_images(&html, images);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 300.0, 300.0));
}

/// `page` with a `natural` px square image at `#i`.
fn with_square_image(page: &str, natural: u32) -> Laid {
    let html = doc(page, "");
    let parsed = parse(&html);
    let mut images = ImageResources::default();
    images.by_node.insert(
        parsed.get_element_by_id(parsed.root(), "i").unwrap(),
        ferrite_layout::LoadedImage {
            key: ferrite_gfx::ImageKey(1),
            width: natural,
            height: natural,
        },
    );
    css_images(&html, images)
}

#[test]
fn an_inset_sized_abspos_height_respects_its_limits_in_intrinsic_sizes() {
    // CSS 2.1 §10.7: 600px between the insets, limited to 200px, so the
    // image is 200px wide and the shrink-to-fit box with it; a minimum
    // works the same way.
    for (cb, limit, side) in [
        (600, "max-height:200px", 200.0),
        (100, "min-height:300px", 300.0),
    ] {
        let l = with_square_image(
            &format!(
                "<div style='position:relative;width:800px;height:{cb}px'>\
                 <div id=a style='position:absolute;top:0;bottom:0;{limit}'>\
                 <img id=i style='height:100%'></div></div>"
            ),
            200,
        );
        assert_eq!(l.rect("a"), r(0.0, 0.0, side, side), "{limit}");
    }
}

#[test]
fn an_abspos_box_in_a_grid_area_does_not_resolve_against_the_whole_grid() {
    // CSS Grid 2 §10.1: the containing block is the 50px first row, not the
    // 300px padding box of the grid.
    let l = with_square_image(
        "<div style='position:relative;display:grid;width:600px;height:300px;\
         grid-template-rows:50px 250px'>\
         <div id=a style='position:absolute;grid-row:1/2;height:100%'>\
         <img id=i style='height:100%'></div></div>",
        50,
    );
    assert_eq!(l.rect("a"), r(0.0, 0.0, 50.0, 50.0));
}
