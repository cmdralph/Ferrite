//! Hostile fragment trees: deep nesting, non-finite and huge values. The
//! builder must not panic or overflow the stack and must produce valid lists.

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, Fragment, FragmentTree, InlineEdges};
use ferrite_paint::DisplayItem;

/// Drop a (possibly very deep) fragment tree without recursion.
fn drop_deep(mut t: FragmentTree) {
    let mut stack: Vec<Fragment> = t.root.take().map(Fragment::Box).into_iter().collect();
    while let Some(f) = stack.pop() {
        match f {
            Fragment::Box(b) => {
                if let Ok(mut inner) = Arc::try_unwrap(b) {
                    stack.append(&mut inner.children);
                }
            }
            Fragment::Line(l) => {
                if let Ok(mut inner) = Arc::try_unwrap(l) {
                    stack.append(&mut inner.children);
                }
            }
            Fragment::Text(_) => {}
        }
    }
}

fn deep_tree(depth: u32, style_for: impl Fn(u32) -> St) -> FragmentTree {
    let mut f = line(
        r(0.0, 0.0, 10.0, 10.0),
        8.0,
        vec![text(1, 0.0, 0.0, "x", 10.0, &St::inline())],
    );
    for i in 0..depth {
        f = block(2 + i, r(0.5, 0.5, 100.0, 100.0), &style_for(i), vec![f]);
    }
    tree(f, 400.0, 400.0)
}

#[test]
fn deeply_nested_effects_do_not_overflow() {
    let n = 100_000;
    let t = deep_tree(n, |i| match i % 6 {
        0 => St::block().overflow(Overflow::Hidden).radius(2.0),
        1 => St::block().position(Position::Absolute).bg(RED),
        2 => St::block().opacity(0.9),
        3 => St::block().float_left().decoration(
            TextDecorationLine::UNDERLINE,
            TextDecorationStyle::Wavy,
            BLUE,
        ),
        4 => St::block().transform(vec![TransformFunction::Translate(
            LengthPercentage::Px(1.0),
            LengthPercentage::Percent(1.0),
        )]),
        _ => St::block().position(Position::Relative).z(-(i as i32)),
    });
    let list = build(&t);
    // What the painter emits is never more than a receiving process takes
    // (clip chains and painting nodes are capped long before the limit of
    // 2,048 levels; the emitter keeps to it as well, `emit::tests`).
    assert_eq!(list.validate_untrusted(), Ok(()));
    drop_deep(t);
}

#[test]
fn deeply_nested_inline_boxes() {
    let n = 50_000;
    let mut f = text(1, 0.0, 0.0, "x", 10.0, &St::inline());
    for i in 0..n {
        f = inline(
            2 + i,
            r(0.0, 0.0, 10.0, 10.0),
            &St::inline().bg(GREEN).decoration(
                TextDecorationLine::LINE_THROUGH,
                TextDecorationStyle::Double,
                RED,
            ),
            vec![f],
        );
    }
    let t = tree(
        block(
            1,
            r(0.0, 0.0, 100.0, 100.0),
            &St::block(),
            vec![line(r(0.0, 0.0, 100.0, 10.0), 8.0, vec![f])],
        ),
        400.0,
        400.0,
    );
    let list = build(&t);
    // Decoration chains are bounded: the one text run carries at most 16
    // decorating boxes (x 2 lines for `double`).
    let rects = list
        .items
        .iter()
        .filter(|i| matches!(i, DisplayItem::Rect { color, .. } if color.to_rgba8() == [255, 0, 0, 255]))
        .count();
    assert!(rects <= 32, "{rects}");
    drop_deep(t);
}

#[test]
fn non_finite_and_huge_values() {
    let nan = f32::NAN;
    let inf = f32::INFINITY;
    let mut weird = St::block()
        .bg(RED)
        .opacity(nan)
        .radius(1.0e30)
        .border(inf, LineStyle::Double, BLUE)
        .outline(nan, OutlineStyle::Auto, GREEN, inf)
        .box_shadow(vec![
            shadow(nan, 1.0, 1.0, 1.0, BLACK, false),
            shadow(1.0, 1.0, inf, 1.0e30, BLACK, true),
        ])
        .text_shadow(vec![shadow(1.0, 1.0, nan, 0.0, BLACK, false)])
        .transform(vec![
            TransformFunction::Matrix([nan, 0.0, 0.0, 1.0, 0.0, 0.0]),
            TransformFunction::Rotate(inf),
        ])
        .filter(vec![
            FilterFunction::Blur(nan),
            FilterFunction::Brightness(inf),
        ]);
    let gradient = Gradient::Radial {
        shape: RadialShape::Ellipse,
        size: RadialSize::Explicit(LengthPercentage::Px(nan), LengthPercentage::Px(inf)),
        position: PositionValue {
            x: LengthPercentage::Px(inf),
            y: LengthPercentage::Percent(nan),
        },
        items: vec![
            GradientItem::Stop {
                color: ColorValue::Rgba(rgb(RED)),
                position: Some(LengthPercentage::Px(nan)),
            },
            GradientItem::Hint(LengthPercentage::Px(inf)),
            GradientItem::Stop {
                color: ColorValue::Rgba(rgb(BLUE)),
                position: Some(LengthPercentage::Px(-inf)),
            },
        ],
        repeating: true,
    };
    weird = weird.layers(vec![BackgroundLayer {
        image: Some(ImageValue::Gradient(Arc::new(gradient))),
        size: BackgroundSize::Explicit(Some(LengthPercentage::Px(1.0e-30)), None),
        ..BackgroundLayer::default()
    }]);
    let plain = St::block().bg(GREEN);
    let kids = vec![
        block(10, r(nan, 0.0, 10.0, 10.0), &plain, vec![]),
        block(11, r(0.0, 0.0, inf, 10.0), &plain, vec![]),
        block(12, r(1.0e30, -1.0e30, 1.0e30, 1.0e30), &weird, vec![]),
        block(13, r(0.0, 0.0, 50.0, 50.0), &weird, vec![]),
        Fragment::Box(common::bx(
            BoxFragmentKind::Inline {
                edges: InlineEdges {
                    start: false,
                    end: false,
                },
            },
            14,
            r(0.0, 0.0, -5.0, -5.0),
            &weird,
            vec![text(15, nan, inf, "abc", 10.0, &St::inline())],
        )),
        line(
            r(0.0, nan, 10.0, 10.0),
            inf,
            vec![text(16, 0.0, 0.0, "abc", 1.0e30, &St::inline())],
        ),
    ];
    let t = tree(
        block(1, r(0.0, 0.0, 400.0, 400.0), &St::block(), kids),
        400.0,
        400.0,
    );
    let mut inputs = Inputs {
        visible: Some(r(nan, 0.0, inf, 1.0)),
        ..Inputs::default()
    };
    inputs
        .scroll_offsets
        .insert(1, ferrite_gfx::Point::new(nan, inf));
    // `build_with` validates (balance, finite geometry).
    let _ = build_with(&t, &inputs);
}

#[test]
fn many_z_indexed_siblings() {
    let kids: Vec<Fragment> = (0..20_000u32)
        .map(|i| {
            let z = ((i.wrapping_mul(2_654_435_761)) % 2001) as i32 - 1000;
            block(
                10 + i,
                r((i % 100) as f32, (i / 100) as f32, 5.0, 5.0),
                &St::block().position(Position::Absolute).z(z).bg(RED),
                vec![],
            )
        })
        .collect();
    let t = tree(
        block(1, r(0.0, 0.0, 400.0, 400.0), &St::block(), kids),
        400.0,
        400.0,
    );
    let list = build(&t);
    assert_eq!(rect_colors(&list).len(), 20_000);
}

#[test]
fn empty_and_rootless_trees() {
    let list = ferrite_paint::build_from_fragments(&ferrite_paint::PaintInput {
        fragments: &FragmentTree::default(),
        canvas_size: size(f32::NAN, -1.0),
        images: &Default::default(),
        resources: &Default::default(),
        scroll_offsets: &Default::default(),
        visible: r(0.0, 0.0, 0.0, 0.0),
        doc: None,
        styles: None,
    });
    assert!(list.items.is_empty());
    assert_eq!(list.canvas_size, size(0.0, 0.0));
    let _: Option<&BoxFragment> = None;
}

/// Milestone 3 effects with hostile values and deep nesting: `clip`,
/// `clip-path`, sticky frames, border images. Lists stay valid and
/// finite; nesting is bounded.
#[test]
fn hostile_clips_sticky_and_border_images() {
    let nan = f32::NAN;
    let inf = f32::INFINITY;
    let st = |i: u32| {
        let mut s = St::block().bg(GREEN).border(3.0, LineStyle::Solid, RED);
        {
            let b = Arc::make_mut(&mut s.0.box_);
            match i % 4 {
                0 => {
                    b.position = Position::Absolute;
                    b.clip = Some(ClipRect {
                        top: Some(nan),
                        right: Some(inf),
                        bottom: Some(-inf),
                        left: Some(1.0e30),
                    });
                }
                1 => {
                    b.clip_path = ClipPathValue::Shape {
                        shape: Some(Arc::new(BasicShape::Polygon {
                            fill_rule: FillRule::EvenOdd,
                            points: Arc::from(vec![
                                (LengthPercentage::Px(nan), LengthPercentage::Px(inf)),
                                (LengthPercentage::Percent(1.0e30), LengthPercentage::ZERO),
                            ]),
                        })),
                        reference: GeometryBox::MarginBox,
                    };
                }
                2 => {
                    b.position = Position::Sticky;
                    b.inset = [
                        LengthPercentageOrAuto::Length(LengthPercentage::Px(nan)),
                        LengthPercentageOrAuto::Length(LengthPercentage::Px(-inf)),
                        LengthPercentageOrAuto::Auto,
                        LengthPercentageOrAuto::Length(LengthPercentage::Percent(1.0e38)),
                    ];
                }
                _ => {
                    b.clip_path = ClipPathValue::Shape {
                        shape: Some(Arc::new(BasicShape::Circle {
                            radius: ShapeRadius::Length(LengthPercentage::Px(inf)),
                            position: PositionValue {
                                x: LengthPercentage::Px(nan),
                                y: LengthPercentage::Percent(-1.0e30),
                            },
                        })),
                        reference: GeometryBox::ContentBox,
                    };
                }
            }
        }
        let bi = &mut Arc::make_mut(&mut s.0.border).border_image;
        bi.source = Some(ImageValue::Gradient(Arc::new(Gradient::Linear {
            direction: LinearDirection::Angle(nan),
            items: vec![],
            repeating: true,
        })));
        bi.slice = [NumberOrPercentage::Number(inf); 4];
        bi.width = [
            BorderImageWidth::Number(nan),
            BorderImageWidth::Length(LengthPercentage::Px(1.0e30)),
            BorderImageWidth::Auto,
            BorderImageWidth::Number(1.0e-30),
        ];
        bi.outset = [BorderImageOutset::Px(inf); 4];
        bi.repeat = (BorderImageRepeat::Round, BorderImageRepeat::Space);
        bi.fill = true;
        s
    };
    let t = deep_tree(20_000, st);
    let list = build(&t);
    assert!(list.validate().is_ok());
    assert!(
        list.items
            .iter()
            .filter_map(DisplayItem::paint_bounds)
            .all(|b| b.is_finite())
    );
    drop_deep(t);
}
