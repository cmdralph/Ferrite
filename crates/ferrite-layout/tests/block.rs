//! Block formatting context geometry (CSS 2.1 §8.3.1, §9.4.1, §9.5, §10.3, §10.6).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use ferrite_css::values::*;

#[test]
fn auto_margins_center_and_collapse_through_ancestors() {
    let l = layout(
        "<body><div id=a></div></body>",
        &[rule("#a", |s| {
            width(s, 200.0);
            height(s, 50.0);
            sp(s).margin = [
                mpx(10.0),
                LengthPercentageOrAuto::Auto,
                mpx(10.0),
                LengthPercentageOrAuto::Auto,
            ];
        })],
    );
    // The div's top margin collapses with body's (no border/padding), so
    // body starts 10px down; html is the root BFC and contains it all.
    assert_eq!(l.rect("a"), r(300.0, 10.0, 200.0, 50.0));
    let root = l.frags().root.clone().unwrap();
    assert_eq!(root.border_box, r(0.0, 0.0, 800.0, 70.0));
}

#[test]
fn sibling_margins_collapse() {
    let l = layout(
        "<body><div id=a></div><div id=b></div><div id=c></div></body>",
        &[
            rule("div", |s| height(s, 10.0)),
            rule("#a", |s| margin(s, 0.0, 0.0, 20.0, 0.0)),
            rule("#b", |s| margin(s, 30.0, 0.0, -10.0, 0.0)),
            rule("#c", |s| margin(s, 30.0, 0.0, 0.0, 0.0)),
        ],
    );
    assert_eq!(l.rect("a").y(), 0.0);
    assert_eq!(l.rect("b").y(), 40.0, "max(20, 30)");
    assert_eq!(l.rect("c").y(), 70.0, "30 + -10");
}

#[test]
fn parent_border_prevents_collapsing() {
    let l = layout(
        "<body><div id=p><div id=c></div></div></body>",
        &[
            rule("#p", |s| border(s, 1.0)),
            rule("#c", |s| {
                margin(s, 10.0, 0.0, 10.0, 0.0);
                height(s, 5.0);
            }),
        ],
    );
    assert_eq!(l.rect("p"), r(0.0, 0.0, 800.0, 27.0));
    assert_eq!(l.rect("c"), r(1.0, 11.0, 798.0, 5.0));
}

#[test]
fn parent_child_bottom_margins_collapse_when_height_auto() {
    let l = layout(
        "<body><div id=p><div id=c></div></div><div id=n></div></body>",
        &[
            rule("#c", |s| {
                margin(s, 0.0, 0.0, 25.0, 0.0);
                height(s, 5.0);
            }),
            rule("#p", |s| margin(s, 0.0, 0.0, 10.0, 0.0)),
            rule("#n", |s| height(s, 5.0)),
        ],
    );
    assert_eq!(l.rect("p").height(), 5.0);
    assert_eq!(l.rect("n").y(), 30.0);
}

#[test]
fn min_height_stops_bottom_collapse() {
    let l = layout(
        "<body><div id=p><div id=c></div></div><div id=n></div></body>",
        &[
            rule("#c", |s| {
                margin(s, 0.0, 0.0, 25.0, 0.0);
                height(s, 5.0);
            }),
            rule("#p", |s| b(s).min_height = spx(50.0)),
            rule("#n", |s| height(s, 5.0)),
        ],
    );
    assert_eq!(l.rect("p").height(), 50.0);
    assert_eq!(l.rect("n").y(), 50.0);
}

#[test]
fn empty_block_margins_collapse_through() {
    let l = layout(
        "<body><div id=a></div><div id=e></div><div id=b></div></body>",
        &[
            rule("#a", |s| {
                height(s, 10.0);
                margin(s, 0.0, 0.0, 10.0, 0.0);
            }),
            rule("#e", |s| margin(s, 20.0, 0.0, 5.0, 0.0)),
            rule("#b", |s| {
                height(s, 10.0);
                margin(s, 15.0, 0.0, 0.0, 0.0);
            }),
        ],
    );
    assert_eq!(l.rect("b").y(), 30.0, "max(10, 20, 5, 15) = 20 after a");
}

#[test]
fn widths_percentages_box_sizing_min_max() {
    let l = layout(
        "<body><div id=a></div><div id=b></div><div id=c></div><div id=d></div></body>",
        &[
            rule("#a", |s| {
                b(s).width = Size::Length(pct(50.0));
                padding(s, 10.0);
                border(s, 5.0);
                b(s).box_sizing = BoxSizing::BorderBox;
            }),
            rule("#b", |s| {
                width(s, 500.0);
                b(s).max_width = MaxSize::Length(px(300.0));
            }),
            rule("#c", |s| {
                width(s, 100.0);
                b(s).min_width = spx(600.0);
                b(s).max_width = MaxSize::Length(px(300.0));
            }),
            rule("#d", |s| {
                padding(s, 10.0);
                margin(s, 0.0, 30.0, 0.0, 20.0);
            }),
        ],
    );
    assert_eq!(l.rect("a").width(), 400.0);
    assert_eq!(l.rect("a").height(), 30.0);
    assert_eq!(l.rect("b").width(), 300.0);
    assert_eq!(l.rect("c").width(), 600.0, "min-width wins over max-width");
    assert_eq!(l.rect("d"), r(20.0, 30.0, 750.0, 20.0));
}

#[test]
fn over_constrained_margins_ignore_margin_right() {
    let l = layout(
        "<body><div id=a></div></body>",
        &[rule("#a", |s| {
            width(s, 900.0);
            height(s, 1.0);
            margin(s, 0.0, 50.0, 0.0, 50.0);
        })],
    );
    let (f, o) = l.frag("a");
    assert_eq!(o.x, 50.0);
    assert_eq!(f.margin.right, -150.0);
}

#[test]
fn clearance_places_block_below_float() {
    let l = layout(
        "<body><div id=f></div><div id=c></div></body>",
        &[
            rule("#f", |s| {
                b(s).float = Float::Left;
                width(s, 100.0);
                height(s, 50.0);
            }),
            rule("#c", |s| {
                b(s).clear = Clear::Both;
                height(s, 10.0);
                margin(s, 10.0, 0.0, 0.0, 0.0);
            }),
        ],
    );
    assert_eq!(l.rect("f"), r(0.0, 0.0, 100.0, 50.0));
    assert_eq!(l.rect("c"), r(0.0, 50.0, 800.0, 10.0));
}

#[test]
fn floats_left_right_and_stacking() {
    let l = layout(
        "<body><div id=w><div id=a></div><div id=b></div><div id=c></div><div id=d></div></div></body>",
        &[
            rule("#w", |s| width(s, 100.0)),
            rule("#a", |s| {
                b(s).float = Float::Left;
                width(s, 40.0);
                height(s, 20.0);
            }),
            rule("#b", |s| {
                b(s).float = Float::Right;
                width(s, 40.0);
                height(s, 10.0);
            }),
            rule("#c", |s| {
                b(s).float = Float::Left;
                width(s, 30.0);
                height(s, 10.0);
            }),
            rule("#d", |s| {
                b(s).float = Float::Left;
                width(s, 50.0);
                height(s, 10.0);
            }),
        ],
    );
    assert_eq!(l.rect("a"), r(0.0, 0.0, 40.0, 20.0));
    assert_eq!(l.rect("b"), r(60.0, 0.0, 40.0, 10.0));
    // 30 wide does not fit between 40 and 60: below the right float.
    assert_eq!(l.rect("c"), r(40.0, 10.0, 30.0, 10.0));
    // 50 wide: beside a at y=10 only 30 remain -> below a.
    assert_eq!(l.rect("d"), r(0.0, 20.0, 50.0, 10.0));
    // The container does not grow for floats (not a BFC root).
    assert_eq!(l.rect("w").height(), 0.0);
}

#[test]
fn bfc_root_contains_floats_and_avoids_them() {
    let l = layout(
        "<body><div id=f></div><div id=o>x</div><div id=r><div id=g></div></div></body>",
        &[
            rule("#f", |s| {
                b(s).float = Float::Left;
                width(s, 100.0);
                height(s, 30.0);
            }),
            rule("#o", |s| b(s).overflow_x = Overflow::Hidden),
            rule("#o", |s| b(s).overflow_y = Overflow::Hidden),
            rule("#r", |s| {
                b(s).display = Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::FlowRoot,
                    list_item: false,
                };
                b(s).clear = Clear::Both;
            }),
            rule("#g", |s| {
                b(s).float = Float::Left;
                width(s, 10.0);
                height(s, 40.0);
            }),
        ],
    );
    // overflow:hidden block sits beside the float, narrowed.
    assert_eq!(l.rect("o"), r(100.0, 0.0, 700.0, 10.0));
    let (of, _) = l.frag("o");
    assert!(
        of.scroll_id.is_some(),
        "overflow: hidden is a scroll container"
    );
    // flow-root grows to contain its float.
    assert_eq!(l.rect("r"), r(0.0, 30.0, 800.0, 40.0));
}

#[test]
fn relative_offsets_apply_after_layout() {
    let l = layout(
        "<body><div id=a></div><div id=b></div></body>",
        &[
            rule("div", |s| height(s, 10.0)),
            rule("#a", |s| {
                b(s).position = Position::Relative;
                b(s).inset = [
                    mpx(5.0),
                    LengthPercentageOrAuto::Auto,
                    LengthPercentageOrAuto::Auto,
                    mpx(7.0),
                ];
            }),
        ],
    );
    assert_eq!(l.rect("a"), r(7.0, 5.0, 800.0, 10.0));
    assert_eq!(
        l.rect("b").y(),
        10.0,
        "relative offset does not move siblings"
    );
}

#[test]
fn percentage_height_needs_definite_containing_block() {
    let l = layout(
        // Standards mode: quirks mode resolves #d against the viewport
        // (the percentage height calculation quirk).
        "<!DOCTYPE html><body><div id=p><div id=c></div></div><div id=q><div id=d></div></div></body>",
        &[
            rule("#p", |s| height(s, 200.0)),
            rule("#c", |s| b(s).height = Size::Length(pct(50.0))),
            rule("#d", |s| b(s).height = Size::Length(pct(50.0))),
        ],
    );
    assert_eq!(l.rect("c").height(), 100.0);
    assert_eq!(
        l.rect("d").height(),
        0.0,
        "auto parent height: percentage is auto"
    );
}

#[test]
fn whitespace_between_blocks_generates_no_boxes() {
    let l = layout(
        "<body>\n  <div id=a></div>\n  <div id=b></div>\n</body>",
        &[rule("div", |s| height(s, 10.0))],
    );
    assert_eq!(l.rect("b").y(), 10.0);
    let (body, _) = l.frag("a");
    assert_eq!(body.children.len(), 0);
}

#[test]
fn block_in_inline_splits_the_inline() {
    let l = layout("<body><span id=s>aa<div id=d>bb</div>cc</span></body>", &[]);
    // Three blocks: anon(aa), div, anon(cc); the span has two pieces.
    assert_eq!(l.rect("d"), r(0.0, 10.0, 800.0, 10.0));
    let pieces = l.rects("s");
    assert_eq!(pieces.len(), 2);
    assert_eq!(pieces[0].y(), 0.0);
    assert_eq!(pieces[1].y(), 20.0);
}

#[test]
fn display_contents_and_none() {
    let l = layout(
        "<body><div id=c><div id=a>aa</div></div><div id=n>zz</div></body>",
        &[
            rule("#c", |s| b(s).display = Display::Contents),
            rule("#n", |s| b(s).display = Display::None),
        ],
    );
    assert!(l.tree.border_boxes(l.id("c")).is_empty());
    assert!(l.tree.border_boxes(l.id("n")).is_empty());
    assert_eq!(l.rect("a"), r(0.0, 0.0, 800.0, 10.0));
}

#[test]
fn canvas_background_propagates_from_body() {
    let l = layout(
        "<body id=b></body>",
        &[rule("body", |s| {
            std::sync::Arc::make_mut(&mut s.background).color =
                ColorValue::Rgba(ferrite_gfx::Color::WHITE);
        })],
    );
    let (n, _) = l.frags().canvas_background.clone().unwrap();
    assert_eq!(n, l.id("b"));
}

#[test]
fn overflow_propagates_to_viewport_and_canvas_size() {
    let l = layout(
        "<body><div id=t></div></body>",
        &[
            rule("body", |s| {
                b(s).overflow_x = Overflow::Hidden;
                b(s).overflow_y = Overflow::Hidden;
            }),
            rule("#t", |s| {
                width(s, 2000.0);
                height(s, 3000.0);
            }),
        ],
    );
    assert_eq!(
        l.tree.viewport_overflow(),
        (Overflow::Hidden, Overflow::Hidden)
    );
    let (body, _) = l.frag("t");
    let _ = body;
    // Body's used overflow is visible, so the canvas grows.
    assert_eq!(
        l.tree.content_size(),
        ferrite_gfx::Size::new(2000.0, 3000.0)
    );
}

/// CSS Overflow 3 §3.3: the viewport takes the overflow of the root's
/// `body` child; a `frameset` before it is not a `body` (the DOM's
/// `document.body` would be the frameset).
#[test]
fn overflow_propagates_from_a_body_after_a_frameset() {
    let mut doc = parse("<body id=b></body>");
    let html = doc.document_element().unwrap();
    let body = doc.body().unwrap();
    let frameset = doc.create_html_element("frameset", &[]);
    doc.insert_before(html, frameset, Some(body)).unwrap();
    let styles = style(
        &doc,
        &[rule("body", |s| {
            b(s).overflow_x = Overflow::Hidden;
            b(s).overflow_y = Overflow::Hidden;
        })],
    );
    let images = ferrite_layout::ImageResources::default();
    let mut tree = ferrite_layout::LayoutTree::new();
    let ctx = ferrite_layout::LayoutContext {
        styles: &styles,
        text: &ferrite_gfx::test_font::AhemFont,
        images: &images,
        viewport: ferrite_gfx::Size::new(800.0, 600.0),
    };
    tree.layout(&mut doc, &ctx);
    assert_eq!(
        tree.viewport_overflow(),
        (Overflow::Hidden, Overflow::Hidden)
    );
}

/// HTML §15.3.3: block-level children with non-auto margins are aligned by
/// `text-align: -webkit-center` on their containing block, whether they are
/// ordinary blocks or establish an independent formatting context.
#[test]
fn legacy_center_aligns_bfc_roots_and_replaced_blocks() {
    let l = layout(
        "<body><div id=c><div id=a></div><div id=bfc></div><img id=img></div></body>",
        &[
            rule("#c", |s| inh(s).text_align = TextAlign::WebkitCenter),
            rule("#a", |s| {
                width(s, 200.0);
                height(s, 10.0);
            }),
            rule("#bfc", |s| {
                width(s, 100.0);
                height(s, 10.0);
                b(s).overflow_x = Overflow::Hidden;
                b(s).overflow_y = Overflow::Hidden;
            }),
            rule("#img", |s| {
                b(s).display = Display::BLOCK;
                width(s, 40.0);
                height(s, 40.0);
            }),
        ],
    );
    assert_eq!(l.rect("a").x(), 300.0);
    assert_eq!(l.rect("bfc").x(), 350.0);
    assert_eq!(l.rect("img").x(), 380.0);
}
