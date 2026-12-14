//! CSS 2.1 Appendix E painting order and stacking-context structure, on
//! hand-built fragment trees.

mod common;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{Point, Transform2D};
use ferrite_layout::fragment::{BoxFragmentKind, Fragment, InlineEdges};
use ferrite_paint::{DisplayItem, Filter, ScrollId};

fn root(children: Vec<Fragment>) -> Fragment {
    block(
        1,
        r(0.0, 0.0, 400.0, 400.0),
        &St::block().bg(WHITE),
        children,
    )
}

#[test]
fn appendix_e_layers() {
    let abs = |z: Option<i32>, c: u32| {
        let s = St::block().position(Position::Absolute).bg(c);
        match z {
            Some(z) => s.z(z),
            None => s,
        }
    };
    let t = tree(
        root(vec![
            // Tree order deliberately differs from painting order.
            block(10, r(0.0, 0.0, 50.0, 50.0), &abs(Some(2), 0x000022), vec![]),
            block(11, r(0.0, 0.0, 50.0, 50.0), &abs(Some(1), 0x000011), vec![]),
            block(12, r(0.0, 0.0, 50.0, 50.0), &abs(None, 0xaa0000), vec![]),
            block(
                13,
                r(0.0, 0.0, 50.0, 50.0),
                &St::block().position(Position::Relative).z(0).bg(0xaa00aa),
                vec![],
            ),
            block(
                14,
                r(0.0, 0.0, 50.0, 50.0),
                &abs(Some(-1), 0x0000ff),
                vec![],
            ),
            block(
                15,
                r(0.0, 100.0, 300.0, 40.0),
                &St::block().bg(0x00aaaa).outline(
                    2.0,
                    OutlineStyle::Line(LineStyle::Solid),
                    0x123456,
                    0.0,
                ),
                vec![line(
                    r(0.0, 0.0, 300.0, 20.0),
                    16.0,
                    vec![text(16, 0.0, 0.0, "abc", 20.0, &St::inline())],
                )],
            ),
            block(
                17,
                r(0.0, 0.0, 50.0, 50.0),
                &St::block().float_left().bg(0x00aa00),
                vec![],
            ),
        ]),
        400.0,
        400.0,
    );
    let list = build(&t);
    assert_eq!(
        rect_colors(&list),
        vec![
            WHITE,    // step 2: root background
            0x0000ff, // step 3: z-index -1
            0x00aaaa, // step 4: block background
            0x00aa00, // step 5: float
            0xaa0000, // step 8: positioned, z-index auto (tree order)
            0xaa00aa, // step 8: z-index 0
            0x000011, // step 9: z-index 1
            0x000022, // step 9: z-index 2
        ]
    );
    // Step 7 text after the float, before positioned content; step 10
    // outline last.
    let kinds: Vec<&str> = list
        .items
        .iter()
        .map(|i| match i {
            DisplayItem::Rect { .. } => "rect",
            DisplayItem::Text(_) => "text",
            DisplayItem::Border(_) => "border",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "rect", "rect", "rect", "rect", "text", "rect", "rect", "rect", "rect", "border"
        ]
    );
}

#[test]
fn negative_z_paints_below_non_stacking_parent_but_above_stacking_parent() {
    let neg = St::block().position(Position::Absolute).z(-1).bg(RED);
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 100.0, 100.0),
                &St::block().bg(BLUE),
                vec![block(11, r(10.0, 10.0, 20.0, 20.0), &neg, vec![])],
            ),
            block(
                20,
                r(0.0, 200.0, 100.0, 100.0),
                &St::block().position(Position::Relative).z(0).bg(GREEN),
                vec![block(21, r(10.0, 10.0, 20.0, 20.0), &neg, vec![])],
            ),
        ]),
        400.0,
        400.0,
    );
    // Root SC: [root bg] [neg child of 10] [10's bg] ... [SC 20: bg, its neg child].
    assert_eq!(rect_colors(&build(&t)), vec![WHITE, RED, BLUE, GREEN, RED]);
}

#[test]
fn positioned_descendants_of_floats_and_inline_blocks_are_hoisted() {
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 100.0, 100.0),
                &St::block().float_left().bg(GREEN),
                vec![block(
                    11,
                    r(0.0, 0.0, 10.0, 10.0),
                    &St::block().position(Position::Relative).bg(RED),
                    vec![],
                )],
            ),
            block(
                12,
                r(0.0, 120.0, 300.0, 40.0),
                &St::block(),
                vec![line(
                    r(0.0, 0.0, 300.0, 40.0),
                    30.0,
                    vec![
                        Fragment::Box(common::bx(
                            BoxFragmentKind::AtomicInline,
                            13,
                            r(0.0, 0.0, 40.0, 40.0),
                            &St::block().display(Display::INLINE_BLOCK).bg(YELLOW),
                            vec![block(
                                14,
                                r(0.0, 0.0, 5.0, 5.0),
                                &St::block().position(Position::Absolute).bg(BLUE),
                                vec![],
                            )],
                        )),
                        text(15, 40.0, 0.0, "x", 20.0, &St::inline().color(BLACK)),
                    ],
                )],
            ),
        ]),
        400.0,
        400.0,
    );
    let list = build(&t);
    // Float (green), inline-block (yellow), text, then the positioned
    // descendants in tree order: red (inside the float), blue.
    assert_eq!(rect_colors(&list), vec![WHITE, GREEN, YELLOW, RED, BLUE]);
    let text_at = list
        .items
        .iter()
        .position(|i| matches!(i, DisplayItem::Text(_)))
        .unwrap_or(usize::MAX);
    let red_at = list
        .items
        .iter()
        .position(|i| matches!(i, DisplayItem::Rect { color, .. } if color.to_rgba8() == [255, 0, 0, 255]))
        .unwrap_or(0);
    assert!(
        text_at < red_at,
        "inline content before hoisted positioned boxes"
    );
}

#[test]
fn stacking_contexts_are_atomic_and_bounded() {
    // A (z 1) holds a child with z 100; sibling B (z 2) must still be on top.
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 100.0, 100.0),
                &St::block()
                    .position(Position::Absolute)
                    .z(1)
                    .opacity(0.5)
                    .bg(RED),
                vec![block(
                    11,
                    r(150.0, 0.0, 50.0, 50.0),
                    &St::block().position(Position::Absolute).z(100).bg(GREEN),
                    vec![],
                )],
            ),
            block(
                12,
                r(50.0, 0.0, 100.0, 100.0),
                &St::block().position(Position::Absolute).z(2).bg(BLUE),
                vec![],
            ),
        ]),
        400.0,
        400.0,
    );
    let list = build(&t);
    assert_eq!(rect_colors(&list), vec![WHITE, RED, GREEN, BLUE]);
    let sc = list.items.iter().find_map(|i| match i {
        DisplayItem::PushStackingContext(sc) => Some(sc.clone()),
        _ => None,
    });
    let sc = sc.unwrap_or_else(|| panic!("no stacking context"));
    assert_eq!(sc.opacity, 0.5);
    // Bounds cover the child that overflows the box (150..200 > 100).
    assert_eq!(sc.bounds, r(0.0, 0.0, 200.0, 100.0));
    // Pass-through contexts (z-index only) emit no push.
    let pushes = list
        .items
        .iter()
        .filter(|i| matches!(i, DisplayItem::PushStackingContext(_)))
        .count();
    assert_eq!(pushes, 1);
}

#[test]
fn transform_includes_origin_and_invisible_contexts_are_skipped() {
    let t = tree(
        root(vec![
            block(
                10,
                r(100.0, 100.0, 50.0, 50.0),
                &St::block()
                    .transform(vec![TransformFunction::Scale(2.0, 2.0)])
                    .bg(RED),
                vec![],
            ),
            block(
                11,
                r(0.0, 0.0, 10.0, 10.0),
                &St::block().opacity(0.0).bg(GREEN),
                vec![],
            ),
            block(
                12,
                r(0.0, 0.0, 10.0, 10.0),
                &St::block()
                    .transform(vec![TransformFunction::Scale(0.0, 1.0)])
                    .bg(BLUE),
                vec![],
            ),
        ]),
        400.0,
        400.0,
    );
    let list = build(&t);
    assert_eq!(rect_colors(&list), vec![WHITE, RED]);
    let Some(DisplayItem::PushStackingContext(sc)) = list
        .items
        .iter()
        .find(|i| matches!(i, DisplayItem::PushStackingContext(_)))
    else {
        panic!("no stacking context");
    };
    // scale(2) about the center (125, 125): x' = 2x - 125.
    assert_eq!(
        sc.transform,
        Transform2D::new(2.0, 0.0, 0.0, 2.0, -125.0, -125.0)
    );
    assert_eq!(sc.bounds, r(100.0, 100.0, 50.0, 50.0));
}

#[test]
fn overflow_clip_is_shared_and_scroll_frames_use_offsets() {
    let mut scroller = (*common::bx(
        BoxFragmentKind::Block,
        20,
        r(0.0, 100.0, 100.0, 50.0),
        &St::block().overflow(Overflow::Auto),
        vec![
            block(21, r(0.0, 0.0, 100.0, 40.0), &St::block().bg(RED), vec![]),
            block(
                22,
                r(0.0, 40.0, 100.0, 40.0),
                &St::block().bg(GREEN),
                vec![],
            ),
        ],
    ))
    .clone();
    scroller.scroll_id = Some(7);
    scroller.scrollable_overflow = r(0.0, 0.0, 100.0, 80.0);
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 100.0, 50.0),
                &St::block().overflow(Overflow::Hidden),
                vec![
                    block(11, r(0.0, 0.0, 50.0, 10.0), &St::block().bg(RED), vec![]),
                    block(12, r(0.0, 10.0, 50.0, 10.0), &St::block().bg(GREEN), vec![]),
                    block(13, r(0.0, 20.0, 50.0, 10.0), &St::block().bg(BLUE), vec![]),
                ],
            ),
            Fragment::Box(std::sync::Arc::new(scroller)),
        ]),
        400.0,
        400.0,
    );
    let mut inputs = Inputs::default();
    // Clamped to the scroll range (80 - 50 = 30).
    inputs.scroll_offsets.insert(7, Point::new(5.0, 100.0));
    let list = build_with(&t, &inputs);
    let o = outline(&list);
    assert_eq!(
        o,
        vec![
            "rect (0.0, 0.0, 400.0, 400.0) #ffffffff",
            "push-clip (0.0, 0.0, 100.0, 50.0)",
            "rect (0.0, 0.0, 50.0, 10.0) #ff0000ff",
            "rect (0.0, 10.0, 50.0, 10.0) #00ff00ff",
            "rect (0.0, 20.0, 50.0, 10.0) #0000ffff",
            "pop-clip",
            "push-scroll 7 (0.0, 30.0)",
            "rect (0.0, 100.0, 100.0, 40.0) #ff0000ff",
            "rect (0.0, 140.0, 100.0, 40.0) #00ff00ff",
            "pop-scroll",
        ]
    );
    let content = list.items.iter().find_map(|i| match i {
        DisplayItem::PushScrollFrame {
            id, content_size, ..
        } => Some((*id, *content_size)),
        _ => None,
    });
    assert_eq!(content, Some((ScrollId(7), size(100.0, 80.0))));
}

#[test]
fn fixed_boxes_get_top_level_fixed_contexts() {
    let fixed = St::block().position(Position::Fixed).bg(RED);
    let t = tree(
        root(vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])]),
        400.0,
        400.0,
    );
    let list = build(&t);
    assert_eq!(
        outline(&list),
        vec![
            "rect (0.0, 0.0, 400.0, 400.0) #ffffffff",
            "push-sc opacity=1 fixed=true filters=0",
            "rect (0.0, 0.0, 100.0, 20.0) #ff0000ff",
            "pop-sc",
        ]
    );
    // Inside a non-pass-through root context the box scrolls with the page.
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 400.0),
            &St::block().opacity(0.9),
            vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])],
        ),
        400.0,
        400.0,
    );
    let o = outline(&build(&t));
    assert!(o.iter().all(|l| !l.contains("fixed=true")), "{o:#?}");
    assert!(
        o.contains(&"rect (0.0, 0.0, 100.0, 20.0) #ff0000ff".to_string()),
        "{o:#?}"
    );
}

/// r2-dom-css-3: paint pins a fixed box under the same rule as hit testing
/// and the geometry index: a direct child of a root that opens no group.
/// An identity transform on a wrapper or on the root does not change that
/// (it is a containing block for fixed boxes, so they scroll with it).
#[test]
fn fixed_boxes_are_pinned_only_as_direct_children_of_a_pinning_root() {
    let fixed = St::block().position(Position::Fixed).bg(RED);
    let identity = || {
        St::block().transform(vec![TransformFunction::Translate(
            LengthPercentage::Px(0.0),
            LengthPercentage::Px(0.0),
        )])
    };
    let pinned = |o: &[String]| o.iter().any(|l| l.contains("fixed=true"));
    // Under a wrapper with an identity transform.
    let t = tree(
        root(vec![block(
            9,
            r(0.0, 0.0, 400.0, 3000.0),
            &identity(),
            vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])],
        )]),
        400.0,
        400.0,
    );
    let o = outline(&build(&t));
    assert!(!pinned(&o), "{o:#?}");
    assert!(
        o.contains(&"rect (0.0, 0.0, 100.0, 20.0) #ff0000ff".to_string()),
        "{o:#?}"
    );
    // Under a plain wrapper.
    let t = tree(
        root(vec![block(
            9,
            r(0.0, 0.0, 400.0, 3000.0),
            &St::block(),
            vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])],
        )]),
        400.0,
        400.0,
    );
    assert!(!pinned(&outline(&build(&t))));
    // A root with an identity transform.
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 400.0),
            &identity(),
            vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])],
        ),
        400.0,
        400.0,
    );
    let o = outline(&build(&t));
    assert!(!pinned(&o), "{o:#?}");
    // An untransformed page still pins its direct fixed children.
    let t = tree(
        root(vec![block(10, r(0.0, 0.0, 100.0, 20.0), &fixed, vec![])]),
        400.0,
        400.0,
    );
    assert!(pinned(&outline(&build(&t))));
}

#[test]
fn visibility_hidden_hides_only_the_box_itself() {
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 100.0, 100.0),
            &St::block().bg(RED).visibility(Visibility::Hidden),
            vec![block(
                11,
                r(0.0, 0.0, 10.0, 10.0),
                &St::block().bg(GREEN),
                vec![],
            )],
        )]),
        400.0,
        400.0,
    );
    assert_eq!(rect_colors(&build(&t)), vec![WHITE, GREEN]);
}

#[test]
fn text_decorations_propagate_and_order() {
    let deco = |l, c| {
        St::inline()
            .font_size(20.0)
            .decoration(l, TextDecorationStyle::Solid, c)
    };
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 400.0, 40.0),
            &St::block().font_size(20.0).decoration(
                TextDecorationLine::UNDERLINE,
                TextDecorationStyle::Solid,
                RED,
            ),
            vec![line(
                r(0.0, 0.0, 400.0, 20.0),
                16.0,
                vec![
                    inline(
                        11,
                        r(0.0, 0.0, 60.0, 20.0),
                        &deco(TextDecorationLine::LINE_THROUGH, BLUE),
                        vec![text(12, 0.0, 0.0, "abc", 20.0, &St::inline())],
                    ),
                    Fragment::Box(common::bx(
                        BoxFragmentKind::AtomicInline,
                        13,
                        r(60.0, 0.0, 40.0, 20.0),
                        &St::block().display(Display::INLINE_BLOCK),
                        vec![line(
                            r(0.0, 0.0, 40.0, 20.0),
                            16.0,
                            vec![text(14, 0.0, 0.0, "de", 20.0, &St::inline())],
                        )],
                    )),
                ],
            )],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let o = outline(&list);
    // abc: red underline (block's, line baseline 16 + Ahem offset 2),
    // text, blue line-through; "de" inside the inline-block: no
    // decorations.
    assert_eq!(
        &o[1..],
        &[
            "rect (0.0, 18.0, 60.0, 1.25) #ff0000ff",
            "text 3 glyphs",
            "rect (0.0, 7.375, 60.0, 1.25) #0000ffff",
            "text 2 glyphs",
        ]
    );
}

#[test]
fn text_shadow_blur_uses_a_filter_group() {
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 400.0, 40.0),
            &St::block(),
            vec![line(
                r(0.0, 0.0, 400.0, 20.0),
                16.0,
                vec![text(
                    11,
                    0.0,
                    0.0,
                    "ab",
                    20.0,
                    &St::inline().text_shadow(vec![shadow(2.0, 3.0, 4.0, 0.0, RED, false)]),
                )],
            )],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let blur = list.items.iter().find_map(|i| match i {
        DisplayItem::PushStackingContext(sc) => sc.filters.first().copied(),
        _ => None,
    });
    assert_eq!(blur, Some(Filter::Blur(2.0)));
    let runs: Vec<_> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Text(t) => Some((t.color.to_rgba8(), t.glyphs[0].origin)),
            _ => None,
        })
        .collect();
    assert_eq!(
        runs,
        vec![
            ([255, 0, 0, 255], Point::new(2.0, 19.0)),
            ([0, 0, 0, 255], Point::new(0.0, 16.0)),
        ]
    );
}

#[test]
fn box_shadows_and_borders_follow_background_order() {
    let t = tree(
        root(vec![block(
            10,
            r(10.0, 10.0, 100.0, 100.0),
            &St::block()
                .bg(GREEN)
                .border(4.0, LineStyle::Solid, BLUE)
                .radius(8.0)
                .box_shadow(vec![
                    shadow(1.0, 1.0, 0.0, 0.0, RED, false),
                    shadow(0.0, 0.0, 2.0, 1.0, YELLOW, true),
                ]),
            vec![],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let kinds: Vec<String> = list.items[1..]
        .iter()
        .map(|i| match i {
            DisplayItem::BoxShadow(s) => format!("shadow inset={} {:?}", s.inset, s.rect),
            DisplayItem::Rect { .. } => "bg".into(),
            DisplayItem::Border(b) => format!("border {:?}", b.radii.top_left),
            _ => "other".into(),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "shadow inset=false Rect { origin: Point { x: 10.0, y: 10.0 }, size: Size { width: 100.0, height: 100.0 } }".to_string(),
            "bg".into(),
            "shadow inset=true Rect { origin: Point { x: 14.0, y: 14.0 }, size: Size { width: 92.0, height: 92.0 } }".into(),
            "border Size { width: 8.0, height: 8.0 }".into(),
        ]
    );
}

#[test]
fn split_inline_pieces_drop_sliced_radii() {
    let style = St::inline().bg(RED).radius(5.0);
    let piece = |edges, x| {
        Fragment::Box(common::bx(
            BoxFragmentKind::Inline { edges },
            11,
            r(x, 0.0, 50.0, 20.0),
            &style,
            vec![],
        ))
    };
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 400.0, 40.0),
            &St::block(),
            vec![
                line(
                    r(0.0, 0.0, 400.0, 20.0),
                    16.0,
                    vec![piece(
                        InlineEdges {
                            start: true,
                            end: false,
                        },
                        350.0,
                    )],
                ),
                line(
                    r(0.0, 20.0, 400.0, 20.0),
                    16.0,
                    vec![piece(
                        InlineEdges {
                            start: false,
                            end: true,
                        },
                        0.0,
                    )],
                ),
            ],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let radii: Vec<_> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { radii, color, .. } if color.to_rgba8()[1] == 0 => Some(*radii),
            _ => None,
        })
        .collect();
    assert_eq!(radii.len(), 2);
    assert!(radii[0].top_left.width == 5.0 && radii[0].top_right.width == 0.0);
    assert!(radii[1].top_left.width == 0.0 && radii[1].bottom_right.width == 5.0);
}

/// Flex items paint like inline blocks in order-modified document order,
/// and a `z-index` on a static flex item creates a stacking context
/// (CSS Flexbox 1 §5.4).
#[test]
fn flex_items_paint_atomically_and_honour_z_index() {
    let flex = St::block().display(Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Flex,
        list_item: false,
    });
    let item = |n, x, c| {
        block(
            n,
            r(x, 0.0, 50.0, 50.0),
            &St::block().bg(c),
            vec![block(
                n + 100,
                r(0.0, 0.0, 10.0, 10.0),
                &St::block().bg(YELLOW),
                vec![],
            )],
        )
    };
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 200.0, 50.0),
                &flex,
                vec![
                    block(
                        11,
                        r(0.0, 0.0, 50.0, 50.0),
                        &St::block().z(-1).bg(BLUE),
                        vec![],
                    ),
                    item(12, 50.0, RED),
                    item(13, 100.0, GREEN),
                ],
            ),
            // A later in-flow block background paints *below* flex items.
            block(20, r(0.0, 0.0, 10.0, 10.0), &St::block().bg(BLACK), vec![]),
        ]),
        400.0,
        400.0,
    );
    assert_eq!(
        rect_colors(&build(&t)),
        vec![WHITE, BLUE, BLACK, RED, YELLOW, GREEN, YELLOW]
    );
}

/// A positioned table row is a pseudo stacking context painted at step 8
/// together with its cells; the table's own layers do not include them.
#[test]
fn positioned_table_rows_paint_their_cells() {
    let table = St::block().display(Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Table,
        list_item: false,
    });
    let row = |n, y, s: St| {
        block(
            n,
            r(0.0, y, 100.0, 20.0),
            &s.display(Display::Internal(DisplayInternal::TableRow)),
            vec![block(
                n + 1,
                r(0.0, 0.0, 100.0, 20.0),
                &St::block()
                    .display(Display::Internal(DisplayInternal::TableCell))
                    .bg(if n == 11 { RED } else { GREEN }),
                vec![],
            )],
        )
    };
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 100.0, 40.0),
            &table,
            vec![
                row(11, 0.0, St::block().position(Position::Relative).bg(BLUE)),
                row(13, 20.0, St::block()),
            ],
        )]),
        400.0,
        400.0,
    );
    assert_eq!(rect_colors(&build(&t)), vec![WHITE, GREEN, BLUE, RED]);
}
