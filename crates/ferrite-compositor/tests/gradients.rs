//! Gradients (CSS Images 3/4): endpoints, midpoints, multi-stop, hard stops,
//! premultiplied interpolation, repeating, radial (circular and elliptical),
//! conic, rounded shapes and degenerate cases.

mod common;

use common::*;
use ferrite_gfx::{CornerRadii, Point, Rect};
use ferrite_paint::{
    ConicGradient, DisplayItem, ExtendMode, GradientStop, LinearGradient, RadialGradient,
};

fn linear(
    r: Rect,
    start: Point,
    end: Point,
    stops: Vec<GradientStop>,
    extend: ExtendMode,
) -> DisplayItem {
    DisplayItem::LinearGradient(LinearGradient {
        rect: r,
        radii: CornerRadii::ZERO,
        start,
        end,
        stops,
        extend,
    })
}

#[test]
fn linear_endpoints_and_midpoint() {
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        vec![stop(0.0, BLACK), stop(1.0, WHITE)],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    for x in [0u32, 25, 50, 75, 99] {
        let expected = ((x as f32 + 0.5) / 100.0 * 255.0).round() as u8;
        assert_px(&img, x, 5, [expected, expected, expected, 255], 1);
    }
}

#[test]
fn multi_stop_linear() {
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        vec![stop(0.0, RED), stop(0.5, GREEN), stop(1.0, BLUE)],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    assert_px(&img, 0, 5, RED, 3);
    assert_px(&img, 25, 5, [127, 128, 0, 255], 3);
    assert_px(&img, 50, 5, GREEN, 3);
    assert_px(&img, 75, 5, [0, 127, 128, 255], 3);
    assert_px(&img, 99, 5, BLUE, 3);
}

#[test]
fn hard_stops_switch_colors_sharply() {
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        vec![
            stop(0.0, RED),
            stop(0.5, RED),
            stop(0.5, BLUE),
            stop(1.0, BLUE),
        ],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    assert_px(&img, 49, 5, RED, 0);
    assert_px(&img, 50, 5, BLUE, 0);
}

#[test]
fn interpolation_is_premultiplied() {
    // Opaque red → fully transparent blue. Premultiplied, the midpoint is
    // 50 % red (over white: (255,128,128)); unpremultiplied it would be a
    // half-transparent purple.
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        vec![stop(0.0, RED), stop(1.0, [0, 0, 255, 0])],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 5, [255, 128, 128, 255], 3);
}

#[test]
fn clamp_beyond_the_gradient_line() {
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(25.0, 0.0),
        Point::new(50.0, 0.0),
        vec![stop(0.0, RED), stop(1.0, BLUE)],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    assert_px(&img, 5, 5, RED, 0);
    assert_px(&img, 90, 5, BLUE, 0);
}

#[test]
fn repeating_linear_gradient() {
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(20.0, 0.0),
        vec![stop(0.0, BLACK), stop(1.0, WHITE)],
        ExtendMode::Repeat,
    ));
    let img = draw(&dl);
    let a = px(&img, 5, 5);
    for x in [25u32, 45, 65, 85] {
        assert_px(&img, x, 5, a, 1);
    }
    // Sharp restart at each period boundary.
    assert!(px(&img, 19, 5)[0] > 240);
    assert!(px(&img, 20, 5)[0] < 15);
}

#[test]
fn repeating_with_partial_stop_range_uses_stop_period() {
    // Stops at 0.25 and 0.75 of a 40px line: the period is 20px.
    let mut dl = list(100.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 100.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        vec![stop(0.25, BLACK), stop(0.75, WHITE)],
        ExtendMode::Repeat,
    ));
    let img = draw(&dl);
    assert_px(&img, 12, 5, px(&img, 32, 5), 1);
    assert_px(&img, 12, 5, px(&img, 52, 5), 1);
}

#[test]
fn zero_period_repeating_gradient_is_the_average_color() {
    let mut dl = list(10.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 10.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        vec![stop(0.5, RED), stop(0.5, WHITE), stop(0.5, BLUE)],
        ExtendMode::Repeat,
    ));
    let img = draw(&dl);
    // CSS Images 3 §3.3 example: red/white/blue averages to rgb(75%,50%,75%).
    assert_px(&img, 5, 5, [191, 128, 191, 255], 1);
}

#[test]
fn degenerate_linear_uses_last_color() {
    let mut dl = list(10.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 10.0, 10.0),
        Point::new(5.0, 5.0),
        Point::new(5.0, 5.0),
        vec![stop(0.0, RED), stop(1.0, BLUE)],
        ExtendMode::Clamp,
    ));
    assert_px(&draw(&dl), 5, 5, BLUE, 0);
}

#[test]
fn single_stop_is_solid_and_empty_stops_draw_nothing() {
    let mut dl = list(10.0, 10.0);
    dl.push(linear(
        Rect::new(0.0, 0.0, 5.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        vec![stop(0.3, GREEN)],
        ExtendMode::Clamp,
    ));
    dl.push(linear(
        Rect::new(5.0, 0.0, 5.0, 10.0),
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        vec![],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    assert_px(&img, 2, 5, GREEN, 0);
    assert_px(&img, 7, 5, WHITE, 0);
}

#[test]
fn rounded_gradient_respects_radii() {
    let mut dl = list(40.0, 40.0);
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(0.0, 0.0, 40.0, 40.0),
        radii: CornerRadii::uniform(20.0),
        start: Point::new(0.0, 0.0),
        end: Point::new(0.0, 40.0),
        stops: vec![stop(0.0, RED), stop(1.0, RED)],
        extend: ExtendMode::Clamp,
    }));
    let img = draw(&dl);
    assert_px(&img, 2, 2, WHITE, 0);
    assert_px(&img, 20, 20, RED, 0);
}

#[test]
fn radial_gradient_center_and_radius() {
    let mut dl = list(100.0, 100.0);
    dl.push(DisplayItem::RadialGradient(RadialGradient {
        rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        radii: CornerRadii::ZERO,
        center: Point::new(50.0, 50.0),
        radius_x: 50.0,
        radius_y: 50.0,
        stops: vec![stop(0.0, WHITE), stop(1.0, BLACK)],
        extend: ExtendMode::Clamp,
    }));
    let img = draw(&dl);
    assert_px(&img, 50, 50, [253, 253, 253, 255], 3);
    // Distance 25.5 → t ≈ 0.51.
    assert_px(&img, 75, 50, [125, 125, 125, 255], 2);
    assert_px(&img, 50, 75, [125, 125, 125, 255], 2);
    assert_px(&img, 2, 2, BLACK, 0);
}

#[test]
fn elliptical_radial_gradient() {
    let mut dl = list(100.0, 100.0);
    dl.push(DisplayItem::RadialGradient(RadialGradient {
        rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        radii: CornerRadii::ZERO,
        center: Point::new(50.0, 50.0),
        radius_x: 50.0,
        radius_y: 25.0,
        stops: vec![stop(0.0, WHITE), stop(1.0, BLACK)],
        extend: ExtendMode::Clamp,
    }));
    let img = draw(&dl);
    // (75, 50) is half the horizontal radius away; (50, 62) half the vertical.
    let h = px(&img, 74, 50)[0];
    let v = px(&img, 50, 62)[0];
    assert!(h.abs_diff(v) <= 6, "{h} vs {v}");
    assert!((110..=150).contains(&h), "{h}");
    // Beyond the vertical radius it is already black.
    assert_px(&img, 50, 80, BLACK, 0);
}

#[test]
fn degenerate_radial_uses_last_color() {
    let mut dl = list(10.0, 10.0);
    dl.push(DisplayItem::RadialGradient(RadialGradient {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        radii: CornerRadii::ZERO,
        center: Point::new(5.0, 5.0),
        radius_x: 0.0,
        radius_y: 5.0,
        stops: vec![stop(0.0, RED), stop(1.0, BLUE)],
        extend: ExtendMode::Clamp,
    }));
    assert_px(&draw(&dl), 2, 2, BLUE, 0);
}

fn quadrant_stops() -> Vec<GradientStop> {
    vec![
        stop(0.0, RED),
        stop(0.25, RED),
        stop(0.25, BLUE),
        stop(0.5, BLUE),
        stop(0.5, GREEN),
        stop(0.75, GREEN),
        stop(0.75, YELLOW),
        stop(1.0, YELLOW),
    ]
}

fn conic(angle: f32, stops: Vec<GradientStop>, extend: ExtendMode) -> DisplayItem {
    DisplayItem::ConicGradient(ConicGradient {
        rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        radii: CornerRadii::ZERO,
        center: Point::new(50.0, 50.0),
        angle,
        stops,
        extend,
    })
}

#[test]
fn conic_gradient_runs_clockwise_from_up() {
    let mut dl = list(100.0, 100.0);
    dl.push(conic(0.0, quadrant_stops(), ExtendMode::Clamp));
    let img = draw(&dl);
    assert_px(&img, 70, 30, RED, 0);
    assert_px(&img, 70, 70, BLUE, 0);
    assert_px(&img, 30, 70, GREEN, 0);
    assert_px(&img, 30, 30, YELLOW, 0);
}

#[test]
fn conic_start_angle_rotates_the_gradient() {
    let mut dl = list(100.0, 100.0);
    dl.push(conic(
        std::f32::consts::FRAC_PI_2,
        quadrant_stops(),
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    // Starting at 3 o'clock: the first quadrant is now bottom-right.
    assert_px(&img, 70, 70, RED, 0);
    assert_px(&img, 30, 70, BLUE, 0);
    assert_px(&img, 30, 30, GREEN, 0);
    assert_px(&img, 70, 30, YELLOW, 0);
}

#[test]
fn conic_smooth_midpoint_and_repeat() {
    let mut dl = list(100.0, 100.0);
    dl.push(conic(
        0.0,
        vec![stop(0.0, BLACK), stop(1.0, WHITE)],
        ExtendMode::Clamp,
    ));
    let img = draw(&dl);
    // Straight down is half way round.
    assert_px(&img, 50, 90, [128, 128, 128, 255], 3);
    let mut rep = list(100.0, 100.0);
    rep.push(conic(
        0.0,
        vec![stop(0.0, BLACK), stop(0.25, WHITE)],
        ExtendMode::Repeat,
    ));
    let img = draw(&rep);
    // Four repetitions: a pixel center and its 90°/180°/270° rotations
    // about (50,50) match. (70.5,30.5) → (69.5,70.5) → (29.5,69.5) → (30.5,29.5).
    let a = px(&img, 70, 30);
    assert_px(&img, 69, 70, a, 1);
    assert_px(&img, 29, 69, a, 1);
    assert_px(&img, 30, 29, a, 1);
}

#[test]
fn gradients_overflowing_a_rect_clip_are_clipped_on_every_side() {
    // A gradient larger than its clip (a child with negative margins in an
    // `overflow: hidden` box, css-flexbox/align-content-007) is clipped on
    // all four sides; the padded pattern edges must not leak outside.
    let mut dl = list(100.0, 100.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(30.0, 30.0, 40.0, 40.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(linear(
        Rect::new(10.0, 10.0, 80.0, 80.0),
        Point::new(0.0, 49.995),
        Point::new(0.0, 50.005),
        vec![stop(0.0, RED), stop(1.0, GREEN)],
        ExtendMode::Clamp,
    ));
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 50, 40, RED, 0);
    assert_px(&img, 50, 60, GREEN, 0);
    for (x, y) in [(50, 20), (50, 80), (20, 50), (80, 50), (15, 15), (85, 85)] {
        assert_px(&img, x, y, WHITE, 0);
    }
    // The same inside a scroll frame (its clip is the scrollport).
    let mut dl = list(100.0, 100.0);
    dl.push(DisplayItem::PushScrollFrame {
        id: ferrite_paint::ScrollId(1),
        clip: Rect::new(30.0, 30.0, 40.0, 40.0),
        content_size: ferrite_gfx::Size::new(40.0, 40.0),
        offset: Point::ZERO,
    });
    dl.push(linear(
        Rect::new(10.0, 10.0, 80.0, 80.0),
        Point::new(0.0, 49.995),
        Point::new(0.0, 50.005),
        vec![stop(0.0, RED), stop(1.0, GREEN)],
        ExtendMode::Clamp,
    ));
    dl.push(DisplayItem::PopScrollFrame);
    let img = draw(&dl);
    assert_px(&img, 50, 25, WHITE, 0);
    assert_px(&img, 25, 50, WHITE, 0);
    assert_px(&img, 75, 50, WHITE, 0);
    assert_px(&img, 50, 75, WHITE, 0);
    assert_px(&img, 50, 60, GREEN, 0);
}
