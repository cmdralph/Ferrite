//! Grid layout geometry (CSS Grid Layout 2) with real style sheets and the
//! Ahem test font: placement, track sizing, alignment, abspos, anonymous
//! items, intrinsic sizes, and painting order.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::fragment::Fragment;
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};

/// Lay out `html` styled by its `<style>` elements (plus `body { margin: 0 }`
/// and a 10px Ahem-sized font with `line-height: 1`).
fn grid(html: &str) -> Laid {
    let mut doc = parse(html);
    let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
    let mut sheets = vec![Arc::new(Stylesheet::parse(
        "body { margin: 0 } html { font: 10px/1 Ahem }",
        None,
        Origin::Author,
        quirks,
    ))];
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
    let viewport = GSize::new(800.0, 600.0);
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let images = ImageResources::default();
    let mut tree = LayoutTree::new();
    let stats = tree.layout(
        &mut doc,
        &LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport,
        },
    );
    Laid {
        doc,
        styles,
        tree,
        images,
        viewport,
        stats,
    }
}

fn approx(a: ferrite_gfx::Rect, b: ferrite_gfx::Rect) {
    let close = |x: f32, y: f32| (x - y).abs() < 0.01;
    assert!(
        close(a.x(), b.x())
            && close(a.y(), b.y())
            && close(a.width(), b.width())
            && close(a.height(), b.height()),
        "{a:?} != {b:?}"
    );
}

/// Element ids of the box children of `#id`, in fragment order.
fn child_ids(l: &Laid, id: &str) -> Vec<String> {
    let (f, _) = l.frag(id);
    f.children
        .iter()
        .filter_map(|c| match c {
            Fragment::Box(b) => b.node.and_then(|n| {
                l.doc
                    .element(n)
                    .and_then(|e| e.get_attr(&ferrite_dom::atoms::ID))
                    .map(str::to_owned)
            }),
            _ => None,
        })
        .collect()
}

#[test]
fn fixed_flexible_and_auto_columns_with_gaps() {
    let l = grid(
        "<style>#g { display: grid; width: 400px; grid-template-columns: 100px 1fr auto 2fr;
                     column-gap: 10px; row-gap: 5px }
                #g > div { height: 20px }
                #c { width: 50px }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div><div id=d></div>
           <div id=e></div></div>",
    );
    // 400 - 3 * 10 = 370; 100 fixed, 50 auto, 220 for 3fr.
    assert_eq!(l.rect("a"), r(0.0, 0.0, 100.0, 20.0));
    approx(l.rect("b"), r(110.0, 0.0, 220.0 / 3.0, 20.0));
    approx(l.rect("c"), r(120.0 + 220.0 / 3.0, 0.0, 50.0, 20.0));
    assert!((l.rect("d").width() - 440.0 / 3.0).abs() < 0.01);
    // The fifth item wraps to the second row (auto-placement), 5px below.
    assert_eq!(l.rect("e"), r(0.0, 25.0, 100.0, 20.0));
    assert_eq!(l.rect("g").height(), 45.0);
}

#[test]
fn template_areas_named_lines_and_negative_indices() {
    let l = grid(
        "<style>#g { display: grid; width: 300px;
                     grid-template-columns: [left] 100px [mid] 100px [right] 100px;
                     grid-template-rows: 10px 20px 30px;
                     grid-template-areas: 'h h h' 's m m' 's f f' }
                #h { grid-area: h } #s { grid-area: s } #f { grid-area: f }
                #n { grid-column: mid / right; grid-row: -2 / -1 }</style>
         <div id=g><div id=f></div><div id=s></div><div id=h></div><div id=n></div></div>",
    );
    assert_eq!(l.rect("h"), r(0.0, 0.0, 300.0, 10.0));
    assert_eq!(l.rect("s"), r(0.0, 10.0, 100.0, 50.0));
    assert_eq!(l.rect("f"), r(100.0, 30.0, 200.0, 30.0));
    assert_eq!(l.rect("n"), r(100.0, 30.0, 100.0, 30.0));
}

#[test]
fn dense_packing_fills_holes() {
    let html = |dense: &str| {
        format!(
            "<style>#g {{ display: grid; width: 300px; grid-template-columns: repeat(3, 100px);
                          grid-auto-rows: 10px; grid-auto-flow: {dense} }}
                    .w {{ grid-column: span 2 }}</style>
             <div id=g><div id=a></div><div id=b class=w></div><div id=c></div></div>"
        )
    };
    let sparse = grid(&html("row"));
    assert_eq!(sparse.rect("b"), r(100.0, 0.0, 200.0, 10.0));
    assert_eq!(sparse.rect("c"), r(0.0, 10.0, 100.0, 10.0));
    let l = grid(&html("row dense"));
    assert_eq!(l.rect("b"), r(100.0, 0.0, 200.0, 10.0));
    assert_eq!(l.rect("c"), r(0.0, 10.0, 100.0, 10.0));
    // A hole before a wide item is filled by a later narrow one.
    let l = grid(
        "<style>#g { display: grid; width: 300px; grid-template-columns: repeat(3, 100px);
                     grid-auto-rows: 10px; grid-auto-flow: row dense }
                #b { grid-column: span 3 }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div></div>",
    );
    assert_eq!(l.rect("b"), r(0.0, 10.0, 300.0, 10.0));
    assert_eq!(l.rect("c"), r(100.0, 0.0, 100.0, 10.0));
}

#[test]
fn spanning_item_distributes_over_auto_tracks() {
    let l = grid(
        "<style>#g { display: inline-grid; grid-template-columns: auto auto; column-gap: 10px }
                #a { width: 30px } #b { width: 50px } #w { grid-column: 1 / 3; width: 150px }
                #g > div { height: 10px }</style>
         <div id=g><div id=a></div><div id=b></div><div id=w></div></div>",
    );
    // 150 - 10 gap - (30 + 50) = 60 extra, shared equally.
    // (The items keep their fixed widths; the tracks are 60 and 80.)
    assert_eq!(l.rect("g").width(), 150.0);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 30.0, 10.0));
    assert_eq!(l.rect("b"), r(70.0, 0.0, 50.0, 10.0));
}

#[test]
fn self_alignment_and_auto_margins() {
    let l = grid(
        "<style>#g { display: grid; grid-template: 100px / 100px 100px 100px 100px }
                #g > div { width: 20px; height: 20px }
                #a { justify-self: center; align-self: end }
                #b { margin: auto }
                #c { justify-self: end; align-self: center }
                #g > #d { width: auto; height: auto }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div><div id=d></div></div>",
    );
    assert_eq!(l.rect("a"), r(40.0, 80.0, 20.0, 20.0));
    assert_eq!(l.rect("b"), r(140.0, 40.0, 20.0, 20.0));
    assert_eq!(l.rect("c"), r(280.0, 40.0, 20.0, 20.0));
    // `normal` stretches non-replaced items with auto sizes.
    assert_eq!(l.rect("d"), r(300.0, 0.0, 100.0, 100.0));
}

#[test]
fn content_distribution() {
    let l = grid(
        "<style>#g { display: grid; width: 300px; height: 100px;
                     grid-template: 20px 20px / 50px 50px;
                     justify-content: space-between; align-content: center }
                #g > div { background: green }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div><div id=d></div></div>",
    );
    assert_eq!(l.rect("a"), r(0.0, 30.0, 50.0, 20.0));
    assert_eq!(l.rect("b"), r(250.0, 30.0, 50.0, 20.0));
    assert_eq!(l.rect("d"), r(250.0, 50.0, 50.0, 20.0));
}

#[test]
fn anonymous_items_wrap_text_runs() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 50px 50px; width: 100px }</style>
         <div id=g>ab<span id=s>c</span>de</div>",
    );
    // `ab`, the blockified span and `de` are three grid items.
    let (g, _) = l.frag("g");
    assert_eq!(g.children.len(), 3);
    assert_eq!(l.rect("s"), r(50.0, 0.0, 50.0, 10.0));
    assert_eq!(g.children[2].rect(), r(0.0, 10.0, 50.0, 10.0));
    // Text alone in a grid container is one anonymous item.
    let l =
        grid("<style>#g { display: grid; grid-template-columns: 30px }</style><div id=g>x</div>");
    assert_eq!(l.frag("g").0.children.len(), 1);
}

#[test]
fn floats_are_items_and_abspos_children_use_grid_areas() {
    let l = grid(
        "<style>#g { display: grid; position: relative; grid-template: 50px 50px / 100px 100px;
                     padding: 5px }
                #f { float: right; width: 10px; height: 10px }
                #abs { position: absolute; grid-area: 2 / 2 / 3 / 3; left: 0; top: 0; right: 0; bottom: 0 }
                #auto { position: absolute; grid-column: 2; top: 0; bottom: 0; width: 5px }</style>
         <div id=g>text<div id=f></div><div id=abs></div><div id=auto></div></div>",
    );
    // The float is the second grid item; it is not floated.
    assert_eq!(l.rect("f"), r(105.0, 5.0, 10.0, 10.0));
    assert_eq!(l.rect("abs"), r(105.0, 55.0, 100.0, 50.0));
    // Auto row lines are the padding edges.
    assert_eq!(l.rect("auto"), r(105.0, 0.0, 5.0, 110.0));
}

#[test]
fn inline_grid_shrinks_to_its_max_content() {
    let l = grid(
        "<style>#g { display: inline-grid; grid-template-columns: auto 1fr minmax(20px, 40px) }
                </style>
         <div><span id=g><div>xxx</div><div>xxxxx</div><div>x</div></span></div>",
    );
    // max-content: 30 + 50 (the fr track's max-content share) + 40.
    assert_eq!(l.rect("g").width(), 120.0);
}

#[test]
fn order_modified_document_order() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: repeat(3, 10px) }
                #a { order: 2 } #c { order: -1 }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div></div>",
    );
    assert_eq!(child_ids(&l, "g"), vec!["c", "b", "a"]);
    assert_eq!(l.rect("c").x(), 0.0);
    assert_eq!(l.rect("a").x(), 20.0);
}

#[test]
fn baseline_alignment_in_a_row() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 50px 50px; align-items: baseline }
                #a { font-size: 20px } #b { padding-top: 15px }</style>
         <div id=g><div id=a>x</div><div id=b>x</div></div>",
    );
    // Baselines: a at 16 (20px Ahem ascent), b at 15 + 8 = 23: a moves down 7.
    assert_eq!(l.rect("a").y(), 7.0);
    assert_eq!(l.rect("b").y(), 0.0);
    assert_eq!(l.rect("g").height(), 27.0);
}

#[test]
fn auto_fit_collapses_empty_tracks() {
    let l = grid(
        "<style>#g { display: grid; width: 330px; column-gap: 10px;
                     grid-template-columns: repeat(auto-fit, 100px); justify-content: center }
                #g > div { height: 10px }</style>
         <div id=g><div id=a></div></div>",
    );
    // Three repetitions fit; two are empty and collapse with their gutters.
    assert_eq!(l.rect("a"), r(115.0, 0.0, 100.0, 10.0));
}

#[test]
fn percentage_rows_resolve_against_the_auto_height() {
    let l = grid(
        "<style>#g { display: grid; float: left; grid-template-rows: auto 20% auto;
                     grid-auto-flow: column }
                #b { grid-row: 3 } #c { grid-row: 2 }</style>
         <div id=g><div id=a>X</div><div id=b>X</div><div id=c>X<br>X<br>X</div></div>",
    );
    // Sized as auto rows: 10 + 30 + 10 = 50; then 20% = 10px and the auto
    // rows share the rest.
    assert_eq!(l.rect("g").height(), 50.0);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 10.0, 20.0));
    assert_eq!(l.rect("c").y(), 20.0);
    assert_eq!(l.rect("b"), r(0.0, 30.0, 10.0, 20.0));
}

#[test]
fn nested_grids_lay_out_linearly() {
    let depth = 14;
    let mut html =
        String::from("<style>.g { display: grid; grid-template-columns: auto 1fr }</style>");
    for _ in 0..depth {
        html.push_str("<div class=g><div>x</div>");
    }
    for _ in 0..depth {
        html.push_str("</div>");
    }
    let l = grid(&html);
    // Each level lays its items out a bounded number of times: no 2^depth.
    assert!(
        l.stats.boxes_laid_out < 40 * depth,
        "{} layouts for {depth} levels",
        l.stats.boxes_laid_out
    );
}

#[test]
fn subgrid_items_size_and_align_to_parent_tracks() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: auto auto 50px; column-gap: 10px }
                #s { display: grid; grid-column: 1 / 4; grid-template-columns: subgrid;
                     padding-left: 5px }
                #a { width: 40px } #b { width: 70px; grid-column: 2 / 4 }
                #c { grid-column: 2; grid-row: 2; width: 30px }
                #g div { height: 10px }</style>
         <div id=g><div id=s><div id=a></div><div id=b></div></div><div id=c></div></div>",
    );
    // Column 1 holds #a plus the subgrid's 5px padding: 45px. #b spans
    // columns 2-3 (70px over 10px gap + 50px): column 2 needs 10px, but #c
    // makes it 30px. The auto columns then share the free space.
    let a = l.rect("a");
    let c = l.rect("c");
    let b = l.rect("b");
    assert_eq!(a.y(), 0.0);
    assert_eq!(a.width(), 40.0);
    // #b starts at column 2, like #c in the parent.
    assert_eq!(b.x(), c.x());
    assert_eq!(a.x(), 5.0, "the subgrid's padding is an extra margin");
    assert_eq!(l.rect("s").width(), 800.0);
}

#[test]
fn aspect_ratio_transfers_definite_sizes() {
    // A 50% height of a fixed 100px row is definite while sizing columns:
    // the 2/1 ratio makes the item (and its column) 100px wide.
    let l = grid(
        "<style>#g { display: grid; width: max-content; grid-template-rows: 100px }
                #a { aspect-ratio: 2 / 1; height: 50% }</style>
         <div id=g><div id=a></div></div>",
    );
    assert_eq!(l.rect("g").width(), 100.0);
    assert_eq!(l.rect("a"), r(0.0, 0.0, 100.0, 50.0));
    // A stretched width transfers to the height (normal alignment is
    // `start` in the block axis for boxes with a ratio).
    let l = grid(
        "<style>#g { display: grid; grid-template: 200px / 80px }
                #a { aspect-ratio: 2 / 1; justify-self: stretch }</style>
         <div id=g><div id=a></div></div>",
    );
    assert_eq!(l.rect("a"), r(0.0, 0.0, 80.0, 40.0));
}

/// Grid 2 §6.2: `normal` sizes a non-replaced box with a preferred aspect
/// ratio as a block-level box: an `auto` height leaves the width stretched
/// over the area (the height follows from the ratio), a definite height
/// gives the width through the ratio.
#[test]
fn normal_alignment_of_aspect_ratio_items_is_block_level_sizing() {
    let html = |w: u32, item: &str| {
        format!(
            "<style>#g {{ display: grid; grid-template-columns: 1fr 1fr; width: {w}px }}
                    #a {{ aspect-ratio: 1.5; {item} }}</style>
             <div id=g><div id=a></div><div id=s></div></div>"
        )
    };
    for w in [200, 150] {
        let l = grid(&html(w, ""));
        let col = w as f32 / 2.0;
        approx(l.rect("a"), r(0.0, 0.0, col, col / 1.5));
        // The sibling fills its column and the row the item made.
        approx(l.rect("s"), r(col, 0.0, col, col / 1.5));
    }
    let l = grid(&html(200, "height: 20px"));
    approx(l.rect("a"), r(0.0, 0.0, 30.0, 20.0));
}

#[test]
fn flexible_rows_of_an_auto_height_grid_rerun_against_its_height() {
    let l = grid(
        "<style>#g { display: grid; width: 100px; grid-template-rows: minmax(0, .5fr) }
                #a { height: 200px }</style>
         <div id=g><div id=a></div></div>",
    );
    // Sized as indefinite: .5 * 200 = 100; then against 100px: 50px.
    assert_eq!(l.rect("g").height(), 100.0);
    assert_eq!(l.rect("a").height(), 200.0);
    let (f, _) = l.frag("g");
    assert_eq!(f.children[0].rect().y(), 0.0);
}

#[test]
fn calc_gaps_keep_their_fixed_part_while_the_size_is_indefinite() {
    let l = grid(
        "<style>#g { display: inline-grid; grid-template: 90px 90px / 90px 90px;
                     gap: calc(20px + 5%) }</style>
         <div><span id=g><div id=a></div><div id=b></div><div></div><div id=d></div></span></div>",
    );
    // Intrinsic width: 90 + 20 + 90; then the gap is 20 + 5% of 200.
    assert_eq!(l.rect("g").width(), 200.0);
    assert_eq!(l.rect("b").x() - l.rect("a").x(), 120.0);
    // The auto height (200) resolves the row gap the same way.
    assert_eq!(l.rect("d").y() - l.rect("a").y(), 120.0);
}

#[test]
fn abspos_children_static_position_is_aligned() {
    let l = grid(
        "<style>#g { display: grid; width: 100px; height: 100px; padding: 5px }
                #a { position: absolute; width: 50px; height: 20px;
                     justify-self: end; align-self: center }</style>
         <div id=g><div id=a></div></div>",
    );
    // The static-position rectangle is the content box (§10.2).
    assert_eq!(l.rect("a"), r(55.0, 45.0, 50.0, 20.0));
}

#[test]
fn table_items_stretch_over_their_area() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 100px 100px }
                #t { display: table } #c { width: 10px; height: 10px }</style>
         <div id=g><div id=t><div id=c></div></div></div>",
    );
    assert_eq!(l.rect("t").width(), 100.0);
}

#[test]
fn first_line_of_a_grid_container_does_not_reach_its_items() {
    let l = grid(
        "<style>#g { display: grid; color: green } #g::first-line { color: red }</style>
         <div id=g><div id=i>text</div></div>",
    );
    let (f, _) = l.frag("i");
    let mut color = None;
    for c in &f.children {
        if let Fragment::Line(line) = c
            && let Some(Fragment::Text(t)) = line.children.first()
        {
            color = Some(t.style.color());
        }
    }
    assert_eq!(color.map(|c| c.to_rgba8()), Some([0, 128, 0, 255]));
}

#[test]
fn subgrid_items_join_the_parent_baseline_groups() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 50px 50px; align-items: baseline }
                #a { font-size: 30px }
                #s { display: grid; grid-template-rows: subgrid; align-items: inherit }
                #b { font-size: 10px }</style>
         <div id=g><div id=a>x</div><div id=s><div id=b>x</div></div></div>",
    );
    // Ahem ascents: 24px and 8px; #b moves down to share #a's baseline.
    assert_eq!(l.rect("a").y(), 0.0);
    assert_eq!(l.rect("b").y(), 16.0);
}

#[test]
fn subgrid_rows_share_parent_rows() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 100px 100px; width: 200px }
                #s { display: grid; grid-row: 1 / 3; grid-template-rows: subgrid }
                #x { height: 30px } #y { height: 7px }
                #p { height: 12px } #q { grid-row: 2; height: 25px }</style>
         <div id=g><div id=s><div id=x></div><div id=y></div></div>
           <div id=p></div><div id=q></div></div>",
    );
    // Rows: max(30, 12) = 30 and max(7, 25) = 25.
    assert_eq!(l.rect("x"), r(0.0, 0.0, 100.0, 30.0));
    assert_eq!(l.rect("y").y(), 30.0);
    assert_eq!(l.rect("q").y(), 30.0);
    assert_eq!(l.rect("s").height(), 55.0);
}

#[test]
fn subgrid_line_name_lists_name_the_subgrid_lines() {
    // Grid 2 §9.5: `subgrid [a] [b] [c]` names the subgrid's own lines
    // (merged with the parent's); the list also gives an auto-placed
    // subgrid its span (§9: two tracks here).
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: repeat(4, 50px); width: 200px }
                #s { display: grid; grid-template-columns: subgrid [a] [b] [c] }
                #x { grid-column: b / c; height: 10px }</style>
         <div id=g><div id=s><div id=x></div></div></div>",
    );
    assert_eq!(l.rect("s").width(), 100.0, "the name list spans two tracks");
    assert_eq!(l.rect("x"), r(50.0, 0.0, 50.0, 10.0));
}

#[test]
fn subgrid_auto_fill_line_names_repeat_to_fill_the_span() {
    // Grid 2 §7.2: `repeat(auto-fill, [x])` repeats to name every line of
    // the three-track span left after `[a]`.
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: repeat(4, 50px); width: 200px }
                #s { display: grid; grid-column: 1 / 4;
                     grid-template-columns: subgrid [a] repeat(auto-fill, [x]) }
                #p { grid-column: x 2 / span 1; height: 10px }
                #q { grid-column: a; grid-row: 2; height: 10px }</style>
         <div id=g><div id=s><div id=p></div><div id=q></div></div></div>",
    );
    // Lines: 1 = a, 2 = x, 3 = x, 4 = x; `x 2` is line 3.
    assert_eq!(l.rect("p"), r(100.0, 0.0, 50.0, 10.0));
    assert_eq!(l.rect("q").x(), 0.0);
}

#[test]
fn safe_alignment_keeps_overflowing_grid_items_at_the_start() {
    // Box Alignment 3 §4.4: `safe center` aligns an item overflowing its
    // grid area as `start`; plain `center` overflows both sides. The
    // place-self shorthand keeps `safe`.
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 50px; grid-template-rows: 20px 20px }
                #a { width: 80px; height: 10px; justify-self: safe center }
                #b { width: 80px; height: 10px; place-self: safe center }
                #c { width: 80px; height: 10px; justify-self: center }</style>
         <div id=g><div id=a></div><div id=b></div><div id=c></div></div>",
    );
    assert_eq!(l.rect("a").x(), 0.0);
    assert_eq!(l.rect("b").x(), 0.0);
    assert_eq!(l.rect("c").x(), -15.0);
}

#[test]
fn safe_justify_items_applies_to_auto_justify_self() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: 50px; justify-items: safe end }
                #a { width: 80px; height: 10px }
                #b { width: 20px; height: 10px }</style>
         <div id=g><div id=a></div><div id=b></div></div>",
    );
    assert_eq!(l.rect("a").x(), 0.0, "overflowing: start");
    assert_eq!(l.rect("b").x(), 30.0, "fitting: end");
}

#[test]
fn safe_content_distribution_keeps_overflowing_tracks_at_the_start() {
    let l = grid(
        "<style>#g { display: grid; width: 50px; grid-template-columns: 80px;
                     justify-content: safe center }
                #a { height: 10px }</style>
         <div id=g><div id=a></div></div>",
    );
    assert_eq!(l.rect("a").x(), 0.0);
}

/// Debugging aid: `GRID_DUMP=path.html cargo test --test grid dump -- --ignored --nocapture`
/// prints the fragment tree of a file.
#[test]
#[ignore]
fn dump() {
    let Ok(path) = std::env::var("GRID_DUMP") else {
        return;
    };
    let html = std::fs::read_to_string(path).unwrap();
    let l = grid(&html);
    fn walk(f: &Fragment, depth: usize, o: (f32, f32), l: &Laid) {
        let pad = "  ".repeat(depth);
        match f {
            Fragment::Box(b) => {
                let x = o.0 + b.border_box.x();
                let y = o.1 + b.border_box.y();
                let name = b
                    .node
                    .and_then(|n| l.doc.element(n))
                    .map(|e| {
                        let id = e.get_attr(&ferrite_dom::atoms::ID).unwrap_or("");
                        let class = e.get_attr(&ferrite_dom::atoms::CLASS).unwrap_or("");
                        format!("{}#{id}.{class}", e.local_name().as_str())
                    })
                    .unwrap_or_else(|| "anon".into());
                println!(
                    "{pad}{name} @({x}, {y}) {}x{} bl={:?}",
                    b.border_box.width(),
                    b.border_box.height(),
                    b.baseline
                );
                for c in &b.children {
                    walk(c, depth + 1, (x, y), l);
                }
            }
            Fragment::Line(li) => {
                println!(
                    "{pad}line @({}, {}) {:?}",
                    o.0 + li.rect.x(),
                    o.1 + li.rect.y(),
                    li.rect.size
                );
                for c in &li.children {
                    walk(c, depth + 1, (o.0 + li.rect.x(), o.1 + li.rect.y()), l);
                }
            }
            Fragment::Text(t) => println!("{pad}text {:?} {:?}", t.text, t.rect),
        }
    }
    if let Some(root) = &l.frags().root {
        walk(&Fragment::Box(root.clone()), 0, (0.0, 0.0), &l);
    }
}

/// The used track lists (Grid 2 §7.2.6) of the latest layout, found by the
/// content box of the container's fragment.
#[test]
fn used_track_lists_are_recorded_per_layout() {
    let l = grid(
        "<style>#g { display: grid; width: 100px; grid-template-columns: repeat(auto-fit, 30px);
                     grid-template-rows: 10px; grid-auto-rows: 20px }
                #a { grid-row: -3 } #b { grid-column: 2 }</style>
         <div id=g><div id=a></div><div id=b></div></div>",
    );
    let g = l.rect("g");
    let t = l
        .tree
        .grid_tracks(l.id("g"), g.size)
        .expect("a grid container records its tracks");
    // Three repetitions fit; the empty ones collapse (`auto-fit`).
    assert_eq!(t.columns.sizes, [30.0, 30.0, 0.0]);
    assert_eq!(t.columns.auto_repeats, Some(3));
    assert_eq!(t.columns.leading_implicit, 0);
    // `grid-row: -3` made an implicit row before the explicit one.
    assert_eq!(t.rows.sizes, [20.0, 10.0]);
    assert_eq!(t.rows.leading_implicit, 1);
    assert_eq!(t.rows.auto_repeats, None);
    assert!(t.rows.subgrid_lines.is_none());
    // A content box no layout had gives no record, and neither does a
    // box that is no grid container.
    assert!(
        l.tree
            .grid_tracks(l.id("g"), ferrite_gfx::Size::new(1.0, 1.0))
            .is_none()
    );
    assert!(l.tree.grid_tracks(l.id("a"), l.rect("a").size).is_none());
}

#[test]
fn subgrid_axes_record_the_names_of_their_lines() {
    let l = grid(
        "<style>#g { display: grid; grid-template-columns: [p] 10px 10px 10px }
                #s { display: grid; grid-column: 2 / span 2;
                     grid-template-columns: subgrid [x] [] [y] }</style>
         <div id=g><div id=s></div></div>",
    );
    let s = l.rect("s");
    let t = l.tree.grid_tracks(l.id("s"), s.size).unwrap();
    let lines = t.columns.subgrid_lines.as_ref().unwrap();
    let names: Vec<Vec<&str>> = lines
        .iter()
        .map(|n| n.iter().map(|n| &**n).collect())
        .collect();
    // Two tracks, three lines; the parent's names are not the subgrid's.
    assert_eq!(names, [vec!["x"], vec![], vec!["y"]]);
    assert_eq!(t.columns.sizes.len(), 2);
    assert!(t.rows.subgrid_lines.is_none());
}

#[test]
fn used_tracks_stay_recorded_as_long_as_the_flex_item_layouts_they_belong_to() {
    // A grid that is a flex item has its layouts cached by the flex
    // container; a cache hit runs no grid layout. Each container width
    // makes a measuring and a stretched layout, so the records of the
    // first width must outlive the layouts of two more widths.
    let mut l = grid(
        "<style>#c { display: flex } #g { display: grid; flex: 1; grid-template-columns: 1fr 1fr }
                #h { height: 30px }</style>
         <div id=c><div id=g>x</div><div id=h></div></div>",
    );
    let c = l.id("c");
    let set_width = |l: &mut Laid, w: f32| {
        let mut s = (**l.styles.get(c).unwrap()).clone();
        width(&mut s, w);
        l.styles.set(c, Arc::new(s));
        l.doc.mark_dirty(c, ferrite_dom::NodeFlags::LAYOUT_DIRTY);
        l.relayout();
    };
    for w in [300.0, 400.0, 500.0, 300.0] {
        set_width(&mut l, w);
        let g = l.rect("g");
        let t = l
            .tree
            .grid_tracks(l.id("g"), g.size)
            .unwrap_or_else(|| panic!("no tracks for the grid at container width {w}"));
        assert_eq!(t.columns.sizes.len(), 2);
        assert!((t.columns.sizes[0] - t.columns.sizes[1]).abs() < 0.01);
    }
}

/// Grid 2 §7.2.6, §8.5: the tracks of a grid are its explicit tracks and
/// the implicit ones its items make, so a container without items has no
/// track in an axis without an explicit one (its resolved value is `none`),
/// whatever the other axis has.
#[test]
fn a_grid_without_items_has_no_used_track_in_an_axis_without_explicit_tracks() {
    let sizes = |css: &str| {
        let l = grid(&format!(
            "<style>#g {{ display: grid; width: 100px; {css} }}</style><div id=g></div>"
        ));
        let t = l
            .tree
            .grid_tracks(l.id("g"), l.rect("g").size)
            .expect("a grid container records its tracks");
        (t.columns.sizes.clone(), t.rows.sizes.clone())
    };
    let none: Vec<f32> = Vec::new();
    assert_eq!(sizes(""), (none.clone(), none.clone()));
    assert_eq!(
        sizes("grid-template-columns: none; grid-template-rows: none"),
        (none.clone(), none.clone())
    );
    // Only one axis has tracks: the other stays empty.
    assert_eq!(
        sizes("grid-template-columns: 10px"),
        (vec![10.0], none.clone())
    );
    assert_eq!(
        sizes("grid-template-rows: 10px"),
        (none.clone(), vec![10.0])
    );
    assert_eq!(
        sizes("grid-template-columns: 10px; grid-template-rows: 20px"),
        (vec![10.0], vec![20.0])
    );
    // `auto-fill` makes at least one track from an explicit template.
    assert_eq!(
        sizes("grid-template-columns: repeat(auto-fill, 30px)"),
        (vec![30.0, 30.0, 30.0], none)
    );
}

#[test]
fn a_grid_with_an_item_records_a_track_in_both_axes() {
    let l = grid(
        "<style>#g { display: grid; width: 100px }</style>
         <div id=g><div id=a style='height: 20px'></div></div>",
    );
    let t = l.tree.grid_tracks(l.id("g"), l.rect("g").size).unwrap();
    assert_eq!(t.columns.sizes, [100.0]);
    assert_eq!(t.rows.sizes, [20.0]);
}
