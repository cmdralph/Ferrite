//! Backgrounds, the canvas, tables, list markers and replaced content.

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{ImageData, ImageKey, Rect};
use ferrite_layout::LoadedImage;
use ferrite_layout::fragment::{BoxFragmentKind, Fragment, ReplacedContent};
use ferrite_paint::{DisplayItem, DisplayList};

fn root(children: Vec<Fragment>) -> Fragment {
    block(1, r(0.0, 0.0, 400.0, 400.0), &St::block(), children)
}

fn image_inputs(url: &str, w: u32, h: u32) -> Inputs {
    let mut inputs = Inputs::default();
    let key = ImageKey(9);
    let data = ImageData::new(w, h, vec![255; (w * h * 4) as usize])
        .unwrap_or_else(|| panic!("bad image"));
    inputs.images.insert(key, Arc::new(data));
    inputs.resources.by_url.insert(
        Arc::from(url),
        LoadedImage {
            key,
            width: w,
            height: h,
        },
    );
    inputs
}

fn layer(url: &str, rx: BackgroundRepeatKeyword, ry: BackgroundRepeatKeyword) -> BackgroundLayer {
    BackgroundLayer {
        image: Some(ImageValue::Url(Arc::from(url))),
        repeat_x: rx,
        repeat_y: ry,
        ..BackgroundLayer::default()
    }
}

fn images(list: &DisplayList) -> Vec<Rect> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Image { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect()
}

#[test]
fn background_repeat_modes() {
    use BackgroundRepeatKeyword::*;
    let scene = |rx, ry| {
        tree(
            root(vec![block(
                10,
                r(0.0, 0.0, 100.0, 100.0),
                &St::block().layers(vec![layer("a.png", rx, ry)]),
                vec![],
            )]),
            400.0,
            400.0,
        )
    };
    let inputs = image_inputs("a.png", 30, 30);
    // repeat: 4 x 4 tiles from (0, 0) (background-position 0% 0%).
    let tiles = images(&build_with(&scene(Repeat, Repeat), &inputs));
    assert_eq!(tiles.len(), 16);
    assert_eq!(tiles[0], r(0.0, 0.0, 30.0, 30.0));
    // no-repeat: one tile.
    assert_eq!(
        images(&build_with(&scene(NoRepeat, NoRepeat), &inputs)),
        vec![r(0.0, 0.0, 30.0, 30.0)]
    );
    // space: 3 x 3 tiles, 5px gaps.
    let tiles = images(&build_with(&scene(Space, Space), &inputs));
    assert_eq!(tiles.len(), 9);
    assert_eq!(tiles[1], r(35.0, 0.0, 30.0, 30.0));
    // round: 3 tiles of 33.33px per axis.
    let tiles = images(&build_with(&scene(Round, Round), &inputs));
    assert_eq!(tiles.len(), 9);
    assert!((tiles[0].width() - 100.0 / 3.0).abs() < 1e-3);
    // The image table carries the image; every tile clips to the area.
    let list = build_with(&scene(Repeat, NoRepeat), &inputs);
    assert!(list.images.contains_key(&ImageKey(9)));
    assert!(list.items.iter().all(|i| match i {
        DisplayItem::Image { clip, .. } => *clip == r(0.0, 0.0, 100.0, 100.0),
        _ => true,
    }));
    // A missing image paints nothing.
    let list = build(&scene(Repeat, Repeat));
    assert!(images(&list).is_empty());
}

#[test]
fn background_position_size_and_clip() {
    let mut l = layer(
        "a.png",
        BackgroundRepeatKeyword::NoRepeat,
        BackgroundRepeatKeyword::NoRepeat,
    );
    // right 10px bottom 10px, contain, content-box clip.
    l.position = PositionValue {
        x: LengthPercentage::Calc(Arc::new(CalcExpr::Sum(vec![
            CalcExpr::Percent(100.0),
            CalcExpr::Px(-10.0),
        ]))),
        y: LengthPercentage::Percent(100.0),
    };
    l.size = BackgroundSize::Contain;
    l.clip = BoxArea::ContentBox;
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 220.0, 120.0),
            &St::block()
                .border(10.0, LineStyle::Solid, BLACK)
                .layers(vec![l]),
            vec![],
        )]),
        400.0,
        400.0,
    );
    let list = build_with(&t, &image_inputs("a.png", 50, 25));
    let img = list.items.iter().find_map(|i| match i {
        DisplayItem::Image { rect, clip, .. } => Some((*rect, *clip)),
        _ => None,
    });
    // Positioning area: padding box (10,10,200,100); contain → 200x100;
    // x = 10 + (200 - 200) - 10 = 0, y = 10 + (100 - 100) = 10.
    assert_eq!(
        img,
        Some((r(0.0, 10.0, 200.0, 100.0), r(10.0, 10.0, 200.0, 100.0)))
    );
}

#[test]
fn tiles_are_capped_and_limited_to_the_visible_region() {
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 400.0, 100_000.0),
            &St::block().layers(vec![layer(
                "dot.png",
                BackgroundRepeatKeyword::Repeat,
                BackgroundRepeatKeyword::Repeat,
            )]),
            vec![],
        )]),
        400.0,
        400.0,
    );
    let mut inputs = image_inputs("dot.png", 1, 1);
    inputs.visible = Some(r(0.0, 50_000.0, 400.0, 400.0));
    let tiles = images(&build_with(&t, &inputs));
    assert!(tiles.len() as u64 <= 4096, "{}", tiles.len());
    assert!(!tiles.is_empty());
    // The visible region's first row is painted (by pre-repeated tiles
    // on the 1px grid).
    assert!(
        tiles
            .iter()
            .any(|t| t.y() <= 50_000.0 && t.max_y() > 50_000.0 && t.min_x() <= 0.0)
    );
    assert!(
        tiles
            .iter()
            .all(|t| (t.y() - 50_000.0).rem_euclid(1.0) == 0.0)
    );
    let mut inputs = image_inputs("dot.png", 20, 20);
    inputs.visible = Some(r(0.0, 50_000.0, 400.0, 400.0));
    let tiles = images(&build_with(&t, &inputs));
    // 20 columns; rows only around the visible region (± margin).
    assert!(tiles.len() < 20 * 400, "{}", tiles.len());
    assert!(tiles.iter().all(|t| (45_000.0..56_000.0).contains(&t.y())));
}

fn fixed_layer(x: f32, y: f32, rx: BackgroundRepeatKeyword) -> BackgroundLayer {
    BackgroundLayer {
        attachment: BackgroundAttachment::Fixed,
        position: PositionValue {
            x: LengthPercentage::Px(x),
            y: LengthPercentage::Px(y),
        },
        ..layer("f.png", rx, BackgroundRepeatKeyword::NoRepeat)
    }
}

fn image_items(list: &DisplayList) -> Vec<(Rect, Rect)> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Image { rect, clip, .. } => Some((*rect, *clip)),
            _ => None,
        })
        .collect()
}

/// CSS Backgrounds 3 §2.5: a `fixed` layer is fixed with regard to the
/// viewport and (§2.8) positioned against the initial containing block:
/// its tiles sit in a fixed stacking context (viewport coordinates)
/// inside the painting area's clip (page coordinates), limited to where
/// the painting area can be seen at some scroll position.
#[test]
fn fixed_backgrounds_are_pinned_to_the_viewport() {
    use BackgroundRepeatKeyword::*;
    // Viewport 200×100 over a 400×400 canvas: scroll offsets 0..=200 and
    // 0..=300.
    let scene = |layer: BackgroundLayer| {
        tree(
            root(vec![block(
                10,
                r(50.0, 250.0, 100.0, 100.0),
                &St::block().layers(vec![layer]),
                vec![],
            )]),
            200.0,
            100.0,
        )
    };
    let list = build_with(
        &scene(fixed_layer(5.0, 70.0, NoRepeat)),
        &image_inputs("f.png", 10, 10),
    );
    let o = outline(&list);
    let at = o
        .iter()
        .position(|l| l == "push-clip (50.0, 250.0, 100.0, 100.0)")
        .unwrap_or_else(|| panic!("{o:#?}"));
    assert_eq!(
        o[at + 1],
        "push-sc opacity=1 fixed=true filters=0",
        "{o:#?}"
    );
    assert_eq!(o[at + 3], "pop-sc", "{o:#?}");
    assert_eq!(o[at + 4], "pop-clip", "{o:#?}");
    // In viewport coordinates; the painting area can reach x 0..150 of
    // the viewport (from x 50 at scroll 0 to x -150 at scroll 200).
    assert_eq!(
        image_items(&list),
        vec![(r(5.0, 70.0, 10.0, 10.0), r(0.0, 0.0, 150.0, 100.0))]
    );
    // Repeated tiles cover only that part of the viewport.
    let list = build_with(
        &scene(fixed_layer(5.0, 70.0, Repeat)),
        &image_inputs("f.png", 10, 10),
    );
    let tiles = image_items(&list);
    assert_eq!(tiles.len(), 16, "{tiles:#?}");
    assert!(
        tiles
            .iter()
            .all(|(t, _)| t.y() == 70.0 && t.min_x() < 150.0 && t.max_x() > 0.0)
    );
    // Not loaded: nothing at all.
    let list = build(&scene(fixed_layer(5.0, 70.0, NoRepeat)));
    assert!(!outline(&list).iter().any(|l| l.contains("fixed=true")));
}

/// CSS Transforms 1 §2: under a transform, `fixed` is treated as
/// `scroll`; inside fixed content the viewport is the coordinate space;
/// inside a group the layer is positioned against the initial containing
/// block where it is (reported).
#[test]
fn fixed_backgrounds_in_transforms_groups_and_fixed_boxes() {
    use BackgroundRepeatKeyword::*;
    let inputs = image_inputs("f.png", 10, 10);
    let scene = |outer: St, layer: BackgroundLayer| {
        tree(
            root(vec![block(
                10,
                r(20.0, 30.0, 100.0, 60.0),
                &outer,
                vec![block(
                    11,
                    r(0.0, 0.0, 100.0, 60.0),
                    &St::block().layers(vec![layer]),
                    vec![],
                )],
            )]),
            200.0,
            100.0,
        )
    };
    let translate = St::block().transform(vec![TransformFunction::Translate(
        LengthPercentage::Px(7.0),
        LengthPercentage::Px(0.0),
    )]);
    let as_fixed = build_with(
        &scene(translate.clone(), fixed_layer(5.0, 6.0, NoRepeat)),
        &inputs,
    );
    let as_scroll = build_with(
        &scene(
            translate,
            BackgroundLayer {
                attachment: BackgroundAttachment::Scroll,
                ..fixed_layer(5.0, 6.0, NoRepeat)
            },
        ),
        &inputs,
    );
    assert_eq!(image_items(&as_fixed), image_items(&as_scroll));
    assert!(!outline(&as_fixed).iter().any(|l| l.contains("fixed=true")));

    // A fixed box: one fixed context (the box's), tiles against the
    // viewport.
    let fixed_box = St::block().position(Position::Fixed);
    let list = build_with(
        &scene(fixed_box, fixed_layer(25.0, 40.0, NoRepeat)),
        &inputs,
    );
    let o = outline(&list);
    assert_eq!(
        o.iter().filter(|l| l.contains("fixed=true")).count(),
        1,
        "{o:#?}"
    );
    assert_eq!(
        image_items(&list).first().map(|i| i.0),
        Some(r(25.0, 40.0, 10.0, 10.0))
    );

    // In a group: positioned against the initial containing block, not
    // pinned.
    let list = build_with(
        &scene(St::block().opacity(0.5), fixed_layer(25.0, 40.0, NoRepeat)),
        &inputs,
    );
    assert!(!outline(&list).iter().any(|l| l.contains("fixed=true")));
    assert_eq!(
        image_items(&list).first().map(|i| i.0),
        Some(r(25.0, 40.0, 10.0, 10.0))
    );
}

/// The root's fixed layers (propagated to the canvas) are pinned too,
/// over the whole canvas.
#[test]
fn fixed_canvas_backgrounds_are_pinned() {
    let body_style = St::block().layers(vec![fixed_layer(
        3.0,
        4.0,
        BackgroundRepeatKeyword::NoRepeat,
    )]);
    let mut t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 900.0),
            &St::block(),
            vec![block(2, r(8.0, 8.0, 384.0, 100.0), &body_style, vec![])],
        ),
        400.0,
        300.0,
    );
    t.canvas_background = Some((nid(2).unwrap_or_else(|| panic!()), body_style.arc()));
    let list = build_with(&t, &image_inputs("f.png", 10, 10));
    let o = outline(&list);
    assert_eq!(o[0], "push-clip (0.0, 0.0, 400.0, 900.0)", "{o:#?}");
    assert_eq!(o[1], "push-sc opacity=1 fixed=true filters=0", "{o:#?}");
    assert_eq!(
        image_items(&list),
        vec![(r(3.0, 4.0, 10.0, 10.0), r(0.0, 0.0, 400.0, 300.0))]
    );
}

#[test]
fn gradient_layers() {
    let g = Gradient::Linear {
        direction: LinearDirection::Corner(0, 1),
        items: vec![
            GradientItem::Stop {
                color: ColorValue::Rgba(rgb(RED)),
                position: None,
            },
            GradientItem::Stop {
                color: ColorValue::CurrentColor,
                position: None,
            },
        ],
        repeating: false,
    };
    let l = BackgroundLayer {
        image: Some(ImageValue::Gradient(Arc::new(g))),
        ..BackgroundLayer::default()
    };
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 100.0, 50.0),
            &St::block()
                .color(BLUE)
                .radius(10.0)
                .border(5.0, LineStyle::Solid, BLACK)
                .layers(vec![l]),
            vec![],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let g = list.items.iter().find_map(|i| match i {
        DisplayItem::LinearGradient(g) if g.rect == r(5.0, 5.0, 90.0, 40.0) => Some(g.clone()),
        _ => None,
    });
    let g = g.unwrap_or_else(|| panic!("no gradient"));
    // Positioning area: padding box (5,5,90,40); painting area: border box,
    // so the default `repeat` tiles cover it under a rounded clip.
    assert_eq!(g.start, ferrite_gfx::Point::new(50.0, 5.0));
    assert_eq!(g.end, ferrite_gfx::Point::new(50.0, 45.0));
    assert_eq!(g.stops[1].color, rgb(BLUE), "currentcolor resolves");
    // 3 x 3 tiles (positioned at (5, 5), repeated into the border area)
    // under the rounded border-box clip.
    let o = outline(&list);
    assert_eq!(o[0], "push-clip (0.0, 0.0, 100.0, 50.0)");
    assert_eq!(o.len(), 1 + 9 + 1 + 1, "{o:#?}");
}

#[test]
fn canvas_background_propagation() {
    let body_style = St::block().bg(0x336699).layers(vec![BackgroundLayer {
        image: Some(ImageValue::Url(Arc::from("bg.png"))),
        repeat_x: BackgroundRepeatKeyword::NoRepeat,
        repeat_y: BackgroundRepeatKeyword::NoRepeat,
        ..BackgroundLayer::default()
    }]);
    let mut t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 300.0),
            &St::block(),
            vec![block(2, r(8.0, 8.0, 384.0, 100.0), &body_style, vec![])],
        ),
        400.0,
        600.0,
    );
    t.canvas_background = Some((nid(2).unwrap_or_else(|| panic!()), body_style.arc()));
    let list = build_with(&t, &image_inputs("bg.png", 10, 10));
    assert_eq!(list.canvas_color, rgb(0x336699));
    // The body's own background is not painted again; the image is painted
    // once, positioned against the root's padding box, clipped to the canvas.
    assert!(rect_colors(&list).is_empty());
    let img = list.items.iter().find_map(|i| match i {
        DisplayItem::Image { rect, clip, .. } => Some((*rect, *clip)),
        _ => None,
    });
    assert_eq!(
        img,
        Some((r(0.0, 0.0, 10.0, 10.0), r(0.0, 0.0, 400.0, 600.0)))
    );
}

#[test]
fn table_backgrounds_before_borders() {
    let cell = |n, x, c| {
        block(
            n,
            r(x, 0.0, 50.0, 20.0),
            &St::block()
                .display(Display::Internal(DisplayInternal::TableCell))
                .bg(c)
                .border(1.0, LineStyle::Solid, BLACK),
            vec![block(
                n + 100,
                r(1.0, 1.0, 10.0, 10.0),
                &St::block().bg(YELLOW),
                vec![],
            )],
        )
    };
    let t = tree(
        root(vec![block(
            10,
            r(0.0, 0.0, 100.0, 20.0),
            &St::block()
                .display(Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::Table,
                    list_item: false,
                })
                .bg(WHITE)
                .border(2.0, LineStyle::Solid, BLACK),
            vec![block(
                11,
                r(0.0, 0.0, 100.0, 20.0),
                &St::block()
                    .display(Display::Internal(DisplayInternal::TableRow))
                    .bg(BLUE),
                vec![cell(12, 0.0, RED), cell(13, 50.0, GREEN)],
            )],
        )]),
        400.0,
        400.0,
    );
    let o = outline(&build(&t));
    let kinds: Vec<&str> = o
        .iter()
        .map(|l| {
            if l.starts_with("rect") {
                &l[l.len() - 9..]
            } else if l.starts_with("border") {
                "border"
            } else {
                "?"
            }
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "#ffffffff", // table
            // Each cell paints its row's background, then its own (CSS
            // Tables 3 §5.3.2; crate::table).
            "#0000ffff",
            "#ff0000ff",
            "#0000ffff",
            "#00ff00ff",
            "border", // table border
            "border", // cell borders
            "border",
            "#ffff00ff", // cell content backgrounds
            "#ffff00ff",
        ]
    );
}

#[test]
fn list_marker_bullets() {
    let marker = |t: ListStyleType, children| {
        Fragment::Box(common::bx(
            BoxFragmentKind::Marker,
            11,
            r(-20.0, 0.0, 20.0, 20.0),
            &St::inline().font_size(20.0).color(BLACK).list_style(t),
            children,
        ))
    };
    let scene = |m| {
        tree(
            root(vec![block(
                10,
                r(40.0, 0.0, 300.0, 20.0),
                &St::block().display(Display::LIST_ITEM),
                vec![m],
            )]),
            400.0,
            400.0,
        )
    };
    // Disc: a circle 0.35em wide centred on (start + 0.5em, baseline - 0.3em).
    let list = build(&scene(marker(ListStyleType::Disc, vec![])));
    let disc = list.items.iter().find_map(|i| match i {
        DisplayItem::Rect { rect, radii, .. } => Some((*rect, radii.top_left.width)),
        _ => None,
    });
    let (rect, radius) = disc.unwrap_or_else(|| panic!("no disc"));
    assert!((rect.width() - 7.0).abs() < 1e-4 && (radius - 3.5).abs() < 1e-4);
    assert!((rect.center().x - 30.0).abs() < 1e-4);
    assert!((rect.center().y - 10.0).abs() < 1e-4, "{rect:?}");
    // Circle: a ring.
    let list = build(&scene(marker(ListStyleType::Circle, vec![])));
    assert!(
        list.items
            .iter()
            .any(|i| matches!(i, DisplayItem::Border(_)))
    );
    // A marker with glyphs paints its text, no shape.
    let list = build(&scene(marker(
        ListStyleType::Decimal,
        vec![text(12, 0.0, 0.0, "1.", 20.0, &St::inline())],
    )));
    assert!(list.items.iter().any(|i| matches!(i, DisplayItem::Text(_))));
    assert!(rect_colors(&list).is_empty());
}

#[test]
fn replaced_images_clip_to_the_content_box() {
    let img = |content| {
        Fragment::Box(common::bx(
            BoxFragmentKind::Replaced(content),
            11,
            r(10.0, 10.0, 100.0, 60.0),
            &St::inline()
                .border(5.0, LineStyle::Solid, BLACK)
                .radius(20.0),
            vec![],
        ))
    };
    let scene = |c| tree(root(vec![img(c)]), 400.0, 400.0);
    let inputs = image_inputs("unused", 4, 4);
    let list = build_with(
        &scene(ReplacedContent::Image {
            key: ImageKey(9),
            dest: r(-20.0, 5.0, 140.0, 50.0),
        }),
        &inputs,
    );
    let item = list.items.iter().find_map(|i| match i {
        DisplayItem::Image {
            rect, clip, radii, ..
        } => Some((*rect, *clip, radii.top_left)),
        _ => None,
    });
    assert_eq!(
        item,
        Some((
            r(-10.0, 15.0, 140.0, 50.0),
            r(15.0, 15.0, 90.0, 50.0),
            size(15.0, 15.0)
        ))
    );
    assert_eq!(list.images.len(), 1);
    // Broken images and canvases without a backing store paint only their
    // border; iframes get a placeholder.
    for c in [
        ReplacedContent::BrokenImage,
        ReplacedContent::Canvas { key: None },
    ] {
        let list = build_with(&scene(c), &inputs);
        assert!(images(&list).is_empty());
        assert!(rect_colors(&list).is_empty());
    }
    let list = build(&scene(ReplacedContent::Iframe { frame_id: 1 }));
    assert_eq!(rect_colors(&list), vec![0xf2f2f2]);
    // Unstyled form controls get a native-like face and border.
    let list = build(&tree(
        root(vec![Fragment::Box(common::bx(
            BoxFragmentKind::Replaced(ReplacedContent::FormControl),
            11,
            r(0.0, 0.0, 100.0, 20.0),
            &St::inline(),
            vec![],
        ))]),
        400.0,
        400.0,
    ));
    assert_eq!(rect_colors(&list), vec![WHITE]);
    assert!(
        list.items
            .iter()
            .any(|i| matches!(i, DisplayItem::Border(_)))
    );
}

#[test]
fn outlines_follow_offset_and_radius() {
    let t = tree(
        root(vec![block(
            10,
            r(10.0, 10.0, 100.0, 50.0),
            &St::block()
                .radius(10.0)
                .outline(3.0, OutlineStyle::Line(LineStyle::Dashed), RED, 2.0),
            vec![],
        )]),
        400.0,
        400.0,
    );
    let list = build(&t);
    let Some(DisplayItem::Border(b)) = list.items.last() else {
        panic!("outline last");
    };
    assert_eq!(b.rect, r(5.0, 5.0, 110.0, 60.0));
    assert_eq!(b.radii.top_left, size(15.0, 15.0));
    assert_eq!(b.top.width, 3.0);
    assert_eq!(b.top.style, ferrite_paint::BorderStyle::Dashed);
}

#[test]
fn unsupported_features_are_reported() {
    let t = tree(
        root(vec![
            block(
                10,
                r(0.0, 0.0, 100.0, 20.0),
                &St::block()
                    .position(Position::Sticky)
                    .filter(vec![FilterFunction::Url(Arc::from("#f"))])
                    .decoration(
                        TextDecorationLine::UNDERLINE,
                        TextDecorationStyle::Wavy,
                        RED,
                    ),
                vec![line(
                    r(0.0, 0.0, 100.0, 20.0),
                    16.0,
                    vec![text(11, 0.0, 0.0, "abc", 20.0, &St::inline())],
                )],
            ),
            Fragment::Box(common::bx(
                BoxFragmentKind::Replaced(ReplacedContent::Iframe { frame_id: 1 }),
                12,
                r(0.0, 30.0, 100.0, 50.0),
                &St::block().transform(vec![TransformFunction::Perspective(100.0)]),
                vec![],
            )),
        ]),
        400.0,
        400.0,
    );
    let log = ferrite_gfx::CompatLog::new();
    log.scope(None, || {
        let _ = build(&t);
    });
    let features: Vec<String> = log
        .entries()
        .iter()
        .map(|e| e.feature.to_string())
        .collect();
    for f in [
        "filter: url()",
        "iframe",
        "transform: perspective()",
        "text-decoration-style: wavy",
    ] {
        assert!(
            features.iter().any(|x| x == f),
            "{f} missing from {features:?}"
        );
    }
    assert!(
        log.entries()
            .iter()
            .all(|e| e.area == ferrite_gfx::CompatArea::Paint)
    );
}

/// CSS Masking 1 §7.1: mask layers whose images are not available are
/// transparent black, so an icon drawn as `background-color` through an
/// (unloaded, typically SVG) mask image paints nothing instead of a solid
/// square; its descendants are masked too. Gradient masks and loaded mask
/// images are not applied (reported): the element paints unmasked.
#[test]
fn unavailable_mask_images_mask_the_element_out() {
    let masked = |layers: Vec<ImageValue>| {
        let mut st = St::block().bg(RED);
        Arc::make_mut(&mut st.0.box_).mask_image = Arc::from(layers);
        st
    };
    let scene = |layers: Vec<ImageValue>| {
        tree(
            root(vec![
                block(
                    10,
                    r(0.0, 0.0, 20.0, 20.0),
                    &masked(layers),
                    vec![block(
                        11,
                        r(0.0, 0.0, 10.0, 10.0),
                        &St::block().bg(BLUE),
                        vec![],
                    )],
                ),
                block(12, r(0.0, 30.0, 20.0, 20.0), &St::block().bg(GREEN), vec![]),
            ]),
            400.0,
            400.0,
        )
    };
    let svg = || ImageValue::Url(Arc::from("https://example.test/icon.svg"));
    let log = ferrite_gfx::CompatLog::new();
    log.scope(None, || {
        let list = build(&scene(vec![svg()]));
        assert_eq!(rect_colors(&list), vec![GREEN]);
    });
    assert!(
        log.entries()
            .iter()
            .any(|e| &*e.feature == "mask-image with images that are not loaded")
    );
    // A loaded mask image, or a gradient layer, leaves something visible:
    // the mask is not applied. (The mask makes a stacking context, painted
    // after the in-flow green block, CSS 2.1 Appendix E.)
    let inputs = image_inputs("https://example.test/mask.png", 4, 4);
    let png = ImageValue::Url(Arc::from("https://example.test/mask.png"));
    let list = build_with(&scene(vec![png]), &inputs);
    assert_eq!(rect_colors(&list), vec![GREEN, RED, BLUE]);
    let gradient = ImageValue::Gradient(Arc::new(Gradient::Linear {
        direction: LinearDirection::Angle(std::f32::consts::PI),
        items: vec![],
        repeating: false,
    }));
    let list = build(&scene(vec![svg(), gradient]));
    assert_eq!(rect_colors(&list), vec![GREEN, RED, BLUE]);
}
