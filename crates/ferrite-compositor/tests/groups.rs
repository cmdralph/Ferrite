//! Compositing groups: group opacity, all 16 blend modes (Compositing and
//! Blending 1 §10), CSS filter functions (Filter Effects 1 §13.1).

mod common;

use common::*;
use ferrite_compositor::software::diff_images;
use ferrite_gfx::{Color, CornerRadii, Point, Rect};
use ferrite_paint::{BlendMode, DisplayItem, Filter};

#[test]
fn group_opacity_differs_from_per_item_opacity() {
    let red = Rect::new(0.0, 0.0, 30.0, 20.0);
    let blue = Rect::new(20.0, 0.0, 30.0, 20.0);
    let mut grouped = list(50.0, 20.0);
    grouped.push(group(
        Rect::new(0.0, 0.0, 50.0, 20.0),
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    grouped.push(rect(red, RED));
    grouped.push(rect(blue, BLUE));
    grouped.push(DisplayItem::PopStackingContext);
    let g = draw(&grouped);
    // The overlap shows only the (top) blue at 50 %: red does not show through.
    assert_px(&g, 25, 10, [127, 127, 255, 255], 2);
    assert_px(&g, 5, 10, [255, 127, 127, 255], 2);

    let mut separate = list(50.0, 20.0);
    separate.push(rect(red, [255, 0, 0, 128]));
    separate.push(rect(blue, [0, 0, 255, 128]));
    let s = draw(&separate);
    // Per-item opacity mixes red into the overlap: blue 50 % over
    // (red 50 % over white) = (127, 64, 191).
    assert_px(&s, 25, 10, [127, 64, 191, 255], 2);
    assert!(diff_images(&g, &s, 20).differing_pixels > 0);
}

#[test]
fn zero_opacity_group_hides_children_including_nested_groups() {
    let mut dl = list(20.0, 20.0);
    dl.push(group(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        0.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 20.0, 20.0), RED));
    dl.push(group(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        0.5,
        BlendMode::Multiply,
        vec![],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 20.0, 20.0), BLUE));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopStackingContext);
    dl.push(rect(Rect::new(15.0, 15.0, 5.0, 5.0), GREEN));
    let img = draw(&dl);
    assert_px(&img, 5, 5, WHITE, 0);
    assert_px(&img, 17, 17, GREEN, 0);
}

#[test]
fn group_is_clipped_by_enclosing_clip() {
    let mut dl = list(40.0, 40.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 20.0, 40.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(group(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 40.0, 40.0), BLACK));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 10, 10, [128, 128, 128, 255], 1);
    assert_px(&img, 30, 10, WHITE, 0);
}

/// Blend opaque red over a 25 % gray backdrop with `mode`.
fn blended(mode: BlendMode) -> [u8; 4] {
    let mut dl = list(10.0, 10.0);
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), [64, 64, 64, 255]));
    dl.push(group(Rect::new(0.0, 0.0, 10.0, 10.0), 1.0, mode, vec![]));
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    px(&draw(&dl), 5, 5)
}

#[test]
fn all_blend_modes_on_known_colors() {
    // Cs = (1, 0, 0), Cb = 64/255 ≈ 0.251 gray; formulas from Compositing
    // and Blending 1 §10.1 (separable) and §10.2 (non-separable).
    let cases: [(BlendMode, [u8; 4]); 16] = [
        (BlendMode::Normal, [255, 0, 0, 255]),
        (BlendMode::Multiply, [64, 0, 0, 255]),
        (BlendMode::Screen, [255, 64, 64, 255]),
        (BlendMode::Overlay, [128, 0, 0, 255]),
        (BlendMode::Darken, [64, 0, 0, 255]),
        (BlendMode::Lighten, [255, 64, 64, 255]),
        (BlendMode::ColorDodge, [255, 64, 64, 255]),
        (BlendMode::ColorBurn, [64, 0, 0, 255]),
        (BlendMode::HardLight, [255, 0, 0, 255]),
        (BlendMode::SoftLight, [128, 16, 16, 255]),
        (BlendMode::Difference, [191, 64, 64, 255]),
        (BlendMode::Exclusion, [191, 64, 64, 255]),
        (BlendMode::Hue, [64, 64, 64, 255]),
        (BlendMode::Saturation, [64, 64, 64, 255]),
        (BlendMode::Color, [213, 0, 0, 255]),
        (BlendMode::Luminosity, [77, 77, 77, 255]),
    ];
    for (mode, expected) in cases {
        let got = blended(mode);
        let ok = got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(ok, "{mode:?}: got {got:?}, expected {expected:?}");
    }
}

fn filtered(color: [u8; 4], filters: Vec<Filter>) -> [u8; 4] {
    let mut dl = list(30.0, 30.0);
    dl.push(group(
        Rect::new(10.0, 10.0, 10.0, 10.0),
        1.0,
        BlendMode::Normal,
        filters,
    ));
    dl.push(rect(Rect::new(10.0, 10.0, 10.0, 10.0), color));
    dl.push(DisplayItem::PopStackingContext);
    px(&draw(&dl), 15, 15)
}

#[test]
fn color_filter_functions() {
    let cases: Vec<(Filter, [u8; 4], [u8; 4])> = vec![
        (Filter::Invert(1.0), WHITE, BLACK),
        (Filter::Invert(0.5), RED, [128, 128, 128, 255]),
        (Filter::Grayscale(1.0), RED, [54, 54, 54, 255]),
        (Filter::Sepia(1.0), WHITE, [255, 255, 239, 255]),
        (Filter::Saturate(0.0), RED, [54, 54, 54, 255]),
        (
            Filter::HueRotate(std::f32::consts::PI),
            RED,
            [0, 109, 109, 255],
        ),
        (Filter::Brightness(0.5), WHITE, [128, 128, 128, 255]),
        (Filter::Contrast(0.0), RED, [128, 128, 128, 255]),
        (Filter::Opacity(0.5), RED, [255, 127, 127, 255]),
    ];
    for (f, input, expected) in cases {
        let got = filtered(input, vec![f]);
        let ok = got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2);
        assert!(ok, "{f:?}: got {got:?}, expected {expected:?}");
    }
}

#[test]
fn filters_apply_in_order() {
    // invert then grayscale vs grayscale then invert give the same here,
    // but brightness(0) then invert is white while invert then brightness(0)
    // is black.
    assert_px_eq(
        filtered(RED, vec![Filter::Brightness(0.0), Filter::Invert(1.0)]),
        WHITE,
    );
    assert_px_eq(
        filtered(RED, vec![Filter::Invert(1.0), Filter::Brightness(0.0)]),
        BLACK,
    );
}

#[track_caller]
fn assert_px_eq(got: [u8; 4], expected: [u8; 4]) {
    assert!(
        got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
        "got {got:?}, expected {expected:?}"
    );
}

#[test]
fn blur_filter_spreads_beyond_the_group_bounds() {
    let mut dl = list(60.0, 60.0);
    dl.push(group(
        Rect::new(20.0, 20.0, 20.0, 20.0),
        1.0,
        BlendMode::Normal,
        vec![Filter::Blur(4.0)],
    ));
    dl.push(rect(Rect::new(20.0, 20.0, 20.0, 20.0), BLACK));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    // Center still (nearly) black, the edge about half, outside softened.
    assert!(px(&img, 30, 30)[0] < 10);
    let edge = px(&img, 19, 30)[0];
    assert!((110..=160).contains(&edge), "{edge}");
    assert!(px(&img, 15, 30)[0] < 250);
    assert!(px(&img, 5, 30)[0] >= 253);
}

#[test]
fn drop_shadow_filter() {
    let mut dl = list(60.0, 40.0);
    dl.push(group(
        Rect::new(10.0, 10.0, 10.0, 10.0),
        1.0,
        BlendMode::Normal,
        vec![Filter::DropShadow {
            offset: Point::new(10.0, 0.0),
            blur: 0.0,
            color: Color::BLACK,
        }],
    ));
    dl.push(rect(Rect::new(10.0, 10.0, 10.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 15, 15, RED, 0);
    assert_px(&img, 25, 15, BLACK, 0);
    assert_px(&img, 35, 15, WHITE, 0);
}

#[test]
fn opacity_group_inside_blend_group() {
    let mut dl = list(10.0, 10.0);
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), [64, 64, 64, 255]));
    dl.push(group(
        Rect::new(0.0, 0.0, 10.0, 10.0),
        1.0,
        BlendMode::Screen,
        vec![],
    ));
    dl.push(group(
        Rect::new(0.0, 0.0, 10.0, 10.0),
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    // Screen of a 50 % red over 25 % gray: a mix of the screened color and the backdrop.
    let p = px(&img, 5, 5);
    assert!(p[0] > 140 && p[0] < 180 && p[1] == p[2], "{p:?}");
}
