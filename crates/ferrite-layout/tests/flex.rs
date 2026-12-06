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
    // A replaced item without an aspect ratio... canvas has one: its height
    // follows the stretched width (§9.2 step 3 case B).
    assert_eq!(l.rect("k"), r(0.0, l.rect("k").y(), 300.0, 150.0));
}
