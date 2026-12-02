//! Display-list snapshots (serde_json) of representative scenes, committed
//! under `tests/snapshots/`. Regenerate with `FERRITE_UPDATE_SNAPSHOTS=1`
//! after an intended change and review the diff.
//!
//! Scenes avoid geometry computed with platform trig functions (angles are
//! given as side-or-corner directions; no rotations, no wavy lines) so the
//! JSON is identical on every platform.

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{ImageKey, Point};
use ferrite_layout::fragment::{BoxFragmentKind, Fragment, ReplacedContent};

fn stop(c: u32, pos: Option<f32>) -> GradientItem {
    GradientItem::Stop {
        color: ColorValue::Rgba(rgb(c)),
        position: pos.map(LengthPercentage::Percent),
    }
}

fn gradient_layer(g: Gradient, rx: BackgroundRepeatKeyword) -> BackgroundLayer {
    BackgroundLayer {
        image: Some(ImageValue::Gradient(Arc::new(g))),
        repeat_x: rx,
        repeat_y: rx,
        ..BackgroundLayer::default()
    }
}

#[test]
fn snapshot_appendix_e() {
    let abs = |z: i32, c: u32| St::block().position(Position::Absolute).z(z).bg(c);
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 300.0, 200.0),
            &St::block().bg(WHITE),
            vec![
                block(10, r(10.0, 10.0, 40.0, 40.0), &abs(2, 0x000022), vec![]),
                block(11, r(20.0, 20.0, 40.0, 40.0), &abs(-1, 0x0000ff), vec![]),
                block(
                    12,
                    r(0.0, 60.0, 300.0, 40.0),
                    &St::block().bg(0x00aaaa).outline(
                        2.0,
                        OutlineStyle::Line(LineStyle::Dotted),
                        0x123456,
                        1.0,
                    ),
                    vec![line(
                        r(0.0, 0.0, 300.0, 20.0),
                        16.0,
                        vec![text(13, 0.0, 0.0, "abc", 20.0, &St::inline())],
                    )],
                ),
                block(
                    14,
                    r(0.0, 50.0, 50.0, 50.0),
                    &St::block().float_left().bg(0x00aa00),
                    vec![block(
                        15,
                        r(5.0, 5.0, 10.0, 10.0),
                        &St::block().position(Position::Relative).bg(0xaa0000),
                        vec![],
                    )],
                ),
                block(
                    16,
                    r(100.0, 100.0, 80.0, 80.0),
                    &St::block()
                        .position(Position::Relative)
                        .z(1)
                        .opacity(0.5)
                        .bg(0xaa00aa),
                    vec![block(
                        17,
                        r(10.0, 10.0, 20.0, 20.0),
                        &abs(-5, 0x00ffff),
                        vec![],
                    )],
                ),
            ],
        ),
        300.0,
        200.0,
    );
    check_snapshot("appendix_e", &build(&t));
}

#[test]
fn snapshot_backgrounds() {
    use BackgroundRepeatKeyword::*;
    let linear = Gradient::Linear {
        direction: LinearDirection::Corner(1, 1),
        items: vec![
            stop(RED, None),
            GradientItem::Hint(LengthPercentage::Percent(30.0)),
            stop(BLUE, None),
        ],
        repeating: false,
    };
    let repeating = Gradient::Linear {
        direction: LinearDirection::Corner(1, 0),
        items: vec![stop(WHITE, Some(0.0)), stop(BLACK, Some(10.0))],
        repeating: true,
    };
    let radial = Gradient::Radial {
        shape: RadialShape::Circle,
        size: RadialSize::ClosestSide,
        position: PositionValue::center(),
        items: vec![
            stop(YELLOW, None),
            GradientItem::Stop {
                color: ColorValue::Rgba(ferrite_gfx::Color::TRANSPARENT),
                position: Some(LengthPercentage::Percent(100.0)),
            },
        ],
        repeating: false,
    };
    let conic = Gradient::Conic {
        from_angle: 0.0,
        position: PositionValue::center(),
        items: vec![stop(RED, None), stop(GREEN, None), stop(RED, None)],
        repeating: false,
    };
    let mut sized = gradient_layer(radial, NoRepeat);
    sized.size = BackgroundSize::Explicit(
        Some(LengthPercentage::Px(40.0)),
        Some(LengthPercentage::Px(40.0)),
    );
    sized.position = PositionValue::center();
    let mut image = BackgroundLayer {
        image: Some(ImageValue::Url(Arc::from("https://a.test/i.png"))),
        repeat_x: Repeat,
        repeat_y: NoRepeat,
        size: BackgroundSize::Contain,
        origin: BoxArea::ContentBox,
        clip: BoxArea::PaddingBox,
        ..BackgroundLayer::default()
    };
    image.position.y = LengthPercentage::Percent(50.0);
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 300.0),
            &St::block(),
            vec![
                block(
                    10,
                    r(10.0, 10.0, 120.0, 80.0),
                    &St::block()
                        .bg(0xeeeeee)
                        .radius(12.0)
                        .border(4.0, LineStyle::Double, BLACK)
                        .layers(vec![sized, gradient_layer(linear, NoRepeat)]),
                    vec![],
                ),
                block(
                    11,
                    r(150.0, 10.0, 100.0, 50.0),
                    &St::block().layers(vec![gradient_layer(repeating, NoRepeat)]),
                    vec![],
                ),
                block(
                    12,
                    r(270.0, 10.0, 60.0, 60.0),
                    &St::block()
                        .radius(30.0)
                        .layers(vec![gradient_layer(conic, NoRepeat)]),
                    vec![],
                ),
                block(
                    13,
                    r(10.0, 110.0, 200.0, 60.0),
                    &St::block()
                        .border(5.0, LineStyle::Solid, GREEN)
                        .layers(vec![image]),
                    vec![],
                ),
            ],
        ),
        400.0,
        300.0,
    );
    let mut inputs = Inputs::default();
    let data = ferrite_gfx::ImageData::new(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
        .unwrap_or_else(|| panic!());
    inputs.images.insert(ImageKey(3), Arc::new(data));
    inputs.resources.by_url.insert(
        Arc::from("https://a.test/i.png"),
        ferrite_layout::LoadedImage {
            key: ImageKey(3),
            width: 20,
            height: 10,
        },
    );
    check_snapshot("backgrounds", &build_with(&t, &inputs));
}

#[test]
fn snapshot_text() {
    let deco = |l, s, c| St::inline().font_size(20.0).decoration(l, s, c);
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 200.0),
            &St::block().font_size(20.0).decoration(
                TextDecorationLine::UNDERLINE,
                TextDecorationStyle::Dashed,
                0x444444,
            ),
            vec![
                line(
                    r(0.0, 0.0, 400.0, 24.0),
                    18.0,
                    vec![
                        text(10, 0.0, 2.0, "ab", 20.0, &St::inline().color(0x112233)),
                        inline(
                            11,
                            r(40.0, 0.0, 60.0, 24.0),
                            &deco(
                                TextDecorationLine(
                                    TextDecorationLine::OVERLINE.0
                                        | TextDecorationLine::LINE_THROUGH.0,
                                ),
                                TextDecorationStyle::Double,
                                RED,
                            )
                            .bg(0xffeeee)
                            .border(1.0, LineStyle::Solid, RED),
                            vec![text(12, 0.0, 2.0, "cde", 20.0, &St::inline())],
                        ),
                    ],
                ),
                line(
                    r(0.0, 24.0, 400.0, 24.0),
                    18.0,
                    vec![text(
                        13,
                        0.0,
                        2.0,
                        "shadow",
                        20.0,
                        &St::inline().color(BLUE).text_shadow(vec![
                            shadow(1.0, 1.0, 0.0, 0.0, RED, false),
                            shadow(-2.0, 2.0, 3.0, 0.0, BLACK, false),
                        ]),
                    )],
                ),
                line(
                    r(0.0, 48.0, 400.0, 24.0),
                    18.0,
                    vec![inline(
                        14,
                        r(0.0, 0.0, 100.0, 24.0),
                        &deco(TextDecorationLine::NONE, TextDecorationStyle::Solid, BLACK)
                            .visibility(Visibility::Hidden),
                        vec![text(
                            15,
                            0.0,
                            2.0,
                            "hidden",
                            20.0,
                            &St::inline().visibility(Visibility::Hidden),
                        )],
                    )],
                ),
            ],
        ),
        400.0,
        200.0,
    );
    check_snapshot("text", &build(&t));
}

#[test]
fn snapshot_clips_and_effects() {
    let mut scroller = (*common::bx(
        BoxFragmentKind::Block,
        20,
        r(200.0, 0.0, 100.0, 60.0),
        &St::block().overflow(Overflow::Scroll).radius(6.0),
        vec![
            block(21, r(0.0, 0.0, 100.0, 50.0), &St::block().bg(RED), vec![]),
            block(
                22,
                r(0.0, 50.0, 100.0, 50.0),
                &St::block().position(Position::Relative).bg(GREEN),
                vec![],
            ),
        ],
    ))
    .clone();
    scroller.scroll_id = Some(42);
    scroller.scrollable_overflow = r(0.0, 0.0, 100.0, 100.0);
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 300.0),
            &St::block(),
            vec![
                block(
                    10,
                    r(0.0, 0.0, 150.0, 100.0),
                    &St::block().overflow(Overflow::Hidden).radius(10.0).border(
                        2.0,
                        LineStyle::Solid,
                        BLACK,
                    ),
                    vec![block(
                        11,
                        r(-20.0, -20.0, 100.0, 100.0),
                        &St::block()
                            .opacity(0.5)
                            .transform(vec![
                                TransformFunction::Translate(
                                    LengthPercentage::Px(10.0),
                                    LengthPercentage::Percent(50.0),
                                ),
                                TransformFunction::Scale(2.0, 0.5),
                            ])
                            .bg(BLUE),
                        vec![block(
                            12,
                            r(10.0, 10.0, 20.0, 20.0),
                            &St::block()
                                .filter(vec![
                                    FilterFunction::Blur(2.0),
                                    FilterFunction::DropShadow(shadow(
                                        2.0, 2.0, 1.0, 0.0, BLACK, false,
                                    )),
                                    FilterFunction::Grayscale(0.5),
                                ])
                                .blend(BlendModeValue::Multiply)
                                .bg(YELLOW),
                            vec![],
                        )],
                    )],
                ),
                Fragment::Box(Arc::new(scroller)),
                block(
                    30,
                    r(0.0, 250.0, 400.0, 50.0),
                    &St::block().position(Position::Fixed).z(10).bg(0x333333),
                    vec![],
                ),
            ],
        ),
        400.0,
        300.0,
    );
    let mut inputs = Inputs::default();
    inputs.scroll_offsets.insert(42, Point::new(0.0, 25.0));
    check_snapshot("clips_effects", &build_with(&t, &inputs));
}

#[test]
fn snapshot_tables_lists_replaced() {
    let cell = |n, x, c| {
        block(
            n,
            r(x, 0.0, 60.0, 24.0),
            &St::block()
                .display(Display::Internal(DisplayInternal::TableCell))
                .bg(c)
                .border(1.0, LineStyle::Inset, 0x999999),
            vec![line(
                r(1.0, 1.0, 58.0, 22.0),
                16.0,
                vec![text(n + 1000, 0.0, 2.0, "t", 16.0, &St::inline())],
            )],
        )
    };
    let marker = |n, y, t| {
        block(
            n,
            r(30.0, y, 200.0, 20.0),
            &St::block().display(Display::LIST_ITEM),
            vec![Fragment::Box(common::bx(
                BoxFragmentKind::Marker,
                n + 1000,
                r(-20.0, 0.0, 20.0, 20.0),
                &St::inline().font_size(16.0).list_style(t),
                vec![],
            ))],
        )
    };
    let replaced = |n, x, c| {
        Fragment::Box(common::bx(
            BoxFragmentKind::Replaced(c),
            n,
            r(x, 0.0, 60.0, 40.0),
            &St::inline(),
            vec![],
        ))
    };
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 400.0, 300.0),
            &St::block(),
            vec![
                block(
                    10,
                    r(0.0, 0.0, 122.0, 28.0),
                    &St::block()
                        .display(Display::Normal {
                            outside: DisplayOutside::Block,
                            inside: DisplayInside::Table,
                            list_item: false,
                        })
                        .border(1.0, LineStyle::Outset, 0x999999),
                    vec![block(
                        11,
                        r(1.0, 1.0, 120.0, 24.0),
                        &St::block()
                            .display(Display::Internal(DisplayInternal::TableRow))
                            .bg(0xdddddd),
                        vec![cell(12, 0.0, 0xeeeeee), cell(14, 60.0, 0xffffff)],
                    )],
                ),
                marker(20, 40.0, ListStyleType::Disc),
                marker(22, 60.0, ListStyleType::Circle),
                marker(24, 80.0, ListStyleType::Square),
                block(
                    30,
                    r(0.0, 120.0, 400.0, 40.0),
                    &St::block(),
                    vec![line(
                        r(0.0, 0.0, 400.0, 40.0),
                        32.0,
                        vec![
                            replaced(
                                31,
                                0.0,
                                ReplacedContent::Image {
                                    key: ImageKey(5),
                                    dest: r(0.0, 0.0, 60.0, 40.0),
                                },
                            ),
                            replaced(32, 70.0, ReplacedContent::FormControl),
                            replaced(33, 140.0, ReplacedContent::Iframe { frame_id: 3 }),
                            replaced(34, 210.0, ReplacedContent::BrokenImage),
                        ],
                    )],
                ),
            ],
        ),
        400.0,
        300.0,
    );
    let mut inputs = Inputs::default();
    let data = ferrite_gfx::ImageData::new(1, 1, vec![0, 128, 0, 255]).unwrap_or_else(|| panic!());
    inputs.images.insert(ImageKey(5), Arc::new(data));
    check_snapshot("tables_lists_replaced", &build_with(&t, &inputs));
}
