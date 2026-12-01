//! Box shadows (CSS Backgrounds 3 §6.1): knockout, offset, spread, the
//! spread-radius rule, blur falloff, inset shadows.

mod common;

use common::*;
use ferrite_gfx::{Color, CornerRadii, Point, Rect};
use ferrite_paint::{BoxShadow, DisplayItem};

fn shadow(
    r: Rect,
    radii: CornerRadii,
    offset: (f32, f32),
    blur: f32,
    spread: f32,
    inset: bool,
) -> DisplayItem {
    DisplayItem::BoxShadow(BoxShadow {
        rect: r,
        radii,
        offset: Point::new(offset.0, offset.1),
        blur_radius: blur,
        spread,
        color: Color::BLACK,
        inset,
    })
}

#[test]
fn outer_shadow_is_absent_inside_the_border_box_and_falls_off() {
    let mut dl = list(100.0, 100.0);
    dl.push(shadow(
        Rect::new(30.0, 30.0, 40.0, 40.0),
        CornerRadii::ZERO,
        (0.0, 0.0),
        10.0,
        0.0,
        false,
    ));
    let img = draw(&dl);
    // Knockout: the border box itself is untouched.
    for (x, y) in [(50, 50), (30, 30), (69, 69), (31, 50)] {
        assert_px(&img, x, y, WHITE, 0);
    }
    // Monotonic falloff moving away from the edge.
    let mut prev = 0u8;
    for x in (10..30).rev() {
        let v = px(&img, x, 50)[0];
        assert!(v >= prev, "x={x}: {v} < {prev}");
        prev = v;
    }
    // σ = blur/2 = 5: half a pixel outside a straight edge the shadow is
    // ≈ Φ(−0.1) ≈ 46 % → about 138 over white.
    let edge = px(&img, 29, 50)[0];
    assert!((120..=155).contains(&edge), "{edge}");
    // Beyond ~3σ the shadow has vanished.
    assert!(px(&img, 12, 50)[0] >= 250);
}

#[test]
fn offset_shadow_without_blur_is_sharp_and_knocked_out() {
    let mut dl = list(80.0, 50.0);
    dl.push(shadow(
        Rect::new(10.0, 10.0, 30.0, 30.0),
        CornerRadii::ZERO,
        (20.0, 0.0),
        0.0,
        0.0,
        false,
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 20, BLACK, 0);
    assert_px(&img, 59, 20, BLACK, 0);
    assert_px(&img, 60, 20, WHITE, 0);
    assert_px(&img, 35, 20, WHITE, 0);
}

#[test]
fn spread_grows_the_shadow() {
    let mut dl = list(60.0, 60.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 20.0, 20.0),
        CornerRadii::ZERO,
        (0.0, 0.0),
        0.0,
        5.0,
        false,
    ));
    let img = draw(&dl);
    assert_px(&img, 15, 30, BLACK, 0);
    assert_px(&img, 14, 30, WHITE, 0);
    assert_px(&img, 44, 30, BLACK, 0);
    assert_px(&img, 45, 30, WHITE, 0);
    assert_px(&img, 30, 30, WHITE, 0);
    // Square corners stay square.
    assert_px(&img, 15, 15, BLACK, 0);
}

#[test]
fn spread_radius_uses_the_cubic_rule() {
    // Border radius 10, spread 20 → shadow radius 27.5 (not 30):
    // CSS Backgrounds 3 §6.1.1 example.
    let mut dl = list(100.0, 100.0);
    dl.push(shadow(
        Rect::new(40.0, 40.0, 20.0, 20.0),
        CornerRadii::uniform(10.0),
        (0.0, 0.0),
        0.0,
        20.0,
        false,
    ));
    let img = draw(&dl);
    // Shadow box (20..80) with corner circles centered 27.5 in: (47.5, 47.5).
    // Pixel (27,27) is 28.3 from that center: outside 27.5, inside 30.
    assert!(px(&img, 27, 27)[0] > 200, "{:?}", px(&img, 27, 27));
    // Pixel (30,30) is 24.7 away: inside.
    assert_px(&img, 30, 30, BLACK, 0);
}

#[test]
fn negative_spread_shrinks_and_can_vanish() {
    let mut dl = list(60.0, 60.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 20.0, 20.0),
        CornerRadii::ZERO,
        (15.0, 0.0),
        0.0,
        -5.0,
        false,
    ));
    let img = draw(&dl);
    // Shape (40..50, 25..35) after offset and −5 spread.
    assert_px(&img, 45, 30, BLACK, 0);
    assert_px(&img, 45, 22, WHITE, 0);
    let mut gone = list(60.0, 60.0);
    gone.push(shadow(
        Rect::new(20.0, 20.0, 20.0, 20.0),
        CornerRadii::ZERO,
        (25.0, 0.0),
        0.0,
        -15.0,
        false,
    ));
    let img = draw(&gone);
    assert!((0..60).all(|x| px(&img, x, 30) == WHITE));
}

#[test]
fn rounded_outer_shadow_is_knocked_out_by_the_rounded_box() {
    let mut dl = list(80.0, 80.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        (0.0, 0.0),
        0.0,
        6.0,
        false,
    ));
    let img = draw(&dl);
    // Outside the rounded corner of the box but inside the spread shadow.
    assert_px(&img, 23, 23, BLACK, 30);
    // Inside the box: knocked out.
    assert_px(&img, 40, 40, WHITE, 0);
}

#[test]
fn inset_shadow_only_inside_the_padding_box() {
    let mut dl = list(80.0, 80.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 40.0, 40.0),
        CornerRadii::ZERO,
        (0.0, 0.0),
        0.0,
        5.0,
        true,
    ));
    let img = draw(&dl);
    assert_px(&img, 22, 40, BLACK, 0);
    assert_px(&img, 24, 40, BLACK, 0);
    assert_px(&img, 25, 40, WHITE, 0);
    assert_px(&img, 40, 40, WHITE, 0);
    // Outside the padding box: knocked out.
    assert_px(&img, 15, 40, WHITE, 0);
    assert_px(&img, 19, 40, WHITE, 0);
}

#[test]
fn inset_shadow_offset_and_blur() {
    let mut dl = list(80.0, 80.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 40.0, 40.0),
        CornerRadii::ZERO,
        (10.0, 0.0),
        0.0,
        0.0,
        true,
    ));
    let img = draw(&dl);
    assert_px(&img, 25, 40, BLACK, 0);
    assert_px(&img, 31, 40, WHITE, 0);
    assert_px(&img, 55, 40, WHITE, 0);

    let mut blurred = list(80.0, 80.0);
    blurred.push(shadow(
        Rect::new(20.0, 20.0, 40.0, 40.0),
        CornerRadii::ZERO,
        (0.0, 0.0),
        8.0,
        0.0,
        true,
    ));
    let img = draw(&blurred);
    // Darkest at the edge, fading towards the center.
    let mut prev = 0u8;
    for x in 20..40 {
        let v = px(&img, x, 40)[0];
        assert!(v >= prev, "x={x}: {v} < {prev}");
        prev = v;
    }
    assert!(px(&img, 20, 40)[0] < 160);
    assert!(px(&img, 40, 40)[0] > 245);
    assert_px(&img, 15, 40, WHITE, 0);
}

#[test]
fn rounded_inset_shadow_follows_the_padding_curve() {
    let mut dl = list(80.0, 80.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        (0.0, 0.0),
        0.0,
        4.0,
        true,
    ));
    let img = draw(&dl);
    // Outside the rounded padding box corner: knocked out.
    assert_px(&img, 21, 21, WHITE, 0);
    // Inside near the curve: shadowed.
    assert_px(&img, 40, 21, BLACK, 0);
    assert_px(&img, 40, 40, WHITE, 0);
}

#[test]
fn shadow_color_alpha() {
    let mut dl = list(40.0, 40.0);
    dl.push(DisplayItem::BoxShadow(BoxShadow {
        rect: Rect::new(10.0, 10.0, 10.0, 10.0),
        radii: CornerRadii::ZERO,
        offset: Point::ZERO,
        blur_radius: 0.0,
        spread: 5.0,
        color: Color::new(0.0, 0.0, 0.0, 0.5),
        inset: false,
    }));
    let img = draw(&dl);
    assert_px(&img, 7, 15, [127, 127, 127, 255], 1);
}

#[test]
fn shadows_under_device_scale() {
    let mut dl = list(60.0, 60.0);
    dl.push(shadow(
        Rect::new(20.0, 20.0, 20.0, 20.0),
        CornerRadii::ZERO,
        (0.0, 0.0),
        0.0,
        5.0,
        false,
    ));
    let mut p = params(60.0, 60.0);
    p.scale = 2.0;
    let img = draw_with(&dl, &p);
    assert_px(&img, 30, 60, BLACK, 0);
    assert_px(&img, 29, 60, WHITE, 0);
}
