//! Analytic pixel tests: solid fills (square, rounded, elliptical), clips
//! (rect, rounded, nested, fractional, rotated), transforms and frame setup.

mod common;

use common::*;
use ferrite_compositor::FrameParams;
use ferrite_gfx::{Color, CornerRadii, Rect, Size, Transform2D};
use ferrite_paint::{BlendMode, DisplayItem};

#[test]
fn rect_inside_outside_and_exclusive_edges() {
    let mut dl = list(50.0, 50.0);
    dl.push(rect(Rect::new(10.0, 10.0, 20.0, 20.0), RED));
    let img = draw(&dl);
    assert_eq!((img.width, img.height), (50, 50));
    assert_px(&img, 15, 15, RED, 0);
    assert_px(&img, 10, 10, RED, 0);
    assert_px(&img, 29, 29, RED, 0);
    assert_px(&img, 30, 30, WHITE, 0);
    assert_px(&img, 9, 15, WHITE, 0);
    assert_px(&img, 5, 5, WHITE, 0);
}

#[test]
fn fractional_edges_snap_to_device_pixels() {
    // Axis-aligned edges land on whole device pixels (rounded to nearest,
    // halves toward zero), as GPUI snaps its quads: no half-covered columns
    // that the GPUI backend would not have.
    let mut dl = list(50.0, 20.0);
    dl.push(rect(Rect::new(10.5, 0.0, 10.0, 20.0), BLACK));
    dl.push(rect(Rect::new(30.6, 2.4, 5.2, 10.0), RED));
    let img = draw(&dl);
    assert_px(&img, 9, 10, WHITE, 0);
    assert_px(&img, 10, 10, BLACK, 0);
    assert_px(&img, 19, 10, BLACK, 0);
    assert_px(&img, 20, 10, WHITE, 0);
    // 30.6..35.8 → 31..36, 2.4..12.4 → 2..12.
    assert_px(&img, 30, 5, WHITE, 0);
    assert_px(&img, 31, 5, RED, 0);
    assert_px(&img, 35, 5, RED, 0);
    assert_px(&img, 36, 5, WHITE, 0);
    assert_px(&img, 33, 1, WHITE, 0);
    assert_px(&img, 33, 2, RED, 0);
    assert_px(&img, 33, 11, RED, 0);
    assert_px(&img, 33, 12, WHITE, 0);
}

#[test]
fn snapping_happens_in_device_pixels() {
    // At scale 2 a 0.25px offset is half a device pixel: 20.5 → 20.
    let mut dl = list(30.0, 30.0);
    dl.push(rect(Rect::new(10.25, 10.25, 5.0, 5.0), BLACK));
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 30.0, 30.0),
        scale: 2.0,
        clear_color: Color::WHITE,
    };
    let img = draw_with(&dl, &p);
    assert_px(&img, 19, 25, WHITE, 0);
    assert_px(&img, 20, 25, BLACK, 0);
    assert_px(&img, 29, 25, BLACK, 0);
    assert_px(&img, 30, 25, WHITE, 0);
}

#[test]
fn rotated_edges_are_still_antialiased() {
    // Snapping only applies to axis-aligned geometry.
    let t = Transform2D::translation(-25.0, -25.0)
        .then(&Transform2D::rotation(std::f32::consts::FRAC_PI_4))
        .then(&Transform2D::translation(25.0, 25.0));
    let mut dl = list(50.0, 50.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 50.0, 50.0),
        t,
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(15.0, 15.0, 20.0, 20.0), BLACK));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    let partial = (0..50)
        .flat_map(|y| (0..50).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = px(&img, x, y);
            p[0] > 16 && p[0] < 240
        })
        .count();
    assert!(partial > 20, "{partial} partially covered pixels");
}

#[test]
fn fractional_rect_clips_cover_whole_pixels() {
    // GPUI content masks round outward: the pixel a clip edge cuts through
    // is shown entirely, not blended.
    let mut dl = list(50.0, 20.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(10.3, 0.0, 9.4, 20.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(rect(Rect::new(0.0, 0.0, 50.0, 20.0), BLACK));
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 9, 10, WHITE, 0);
    assert_px(&img, 10, 10, BLACK, 0);
    assert_px(&img, 19, 10, BLACK, 0);
    assert_px(&img, 20, 10, WHITE, 0);
}

#[test]
fn semi_transparent_fill_blends_source_over() {
    let mut dl = list(10.0, 10.0);
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), [0, 0, 255, 128]));
    let img = draw(&dl);
    assert_px(&img, 5, 5, [127, 127, 255, 255], 1);
}

#[test]
fn transparent_fill_draws_nothing() {
    let mut dl = list(10.0, 10.0);
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), [255, 0, 0, 0]));
    let img = draw(&dl);
    assert_px(&img, 5, 5, WHITE, 0);
}

#[test]
fn circular_radii() {
    let mut dl = list(40.0, 40.0);
    dl.push(rrect(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        RED,
    ));
    let img = draw(&dl);
    assert_px(&img, 20, 20, RED, 0);
    assert_px(&img, 5, 20, RED, 0);
    assert_px(&img, 3, 3, WHITE, 0);
    assert_px(&img, 36, 36, WHITE, 0);
    assert_px(&img, 20, 1, RED, 0);
}

#[test]
fn radii_are_normalized_when_they_overlap() {
    // 100px radii on a 40px box scale down to 20px: a circle.
    let mut a = list(40.0, 40.0);
    a.push(rrect(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        CornerRadii::uniform(100.0),
        RED,
    ));
    let mut b = list(40.0, 40.0);
    b.push(rrect(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        RED,
    ));
    let (ia, ib) = (draw(&a), draw(&b));
    assert_eq!(ia, ib);
}

#[test]
fn elliptical_radii() {
    let radii = CornerRadii {
        top_left: Size::new(40.0, 20.0),
        top_right: Size::new(40.0, 20.0),
        bottom_right: Size::ZERO,
        bottom_left: Size::ZERO,
    };
    let mut dl = list(80.0, 40.0);
    dl.push(rrect(Rect::new(0.0, 0.0, 80.0, 40.0), radii, RED));
    let img = draw(&dl);
    // ((x+.5−40)/40)² + ((y+.5−20)/20)²: (5,5) → 1.27 outside, (20,10) → 0.46 inside.
    assert_px(&img, 5, 5, WHITE, 0);
    assert_px(&img, 20, 10, RED, 0);
    // Square bottom corners.
    assert_px(&img, 0, 39, RED, 0);
    assert_px(&img, 79, 39, RED, 0);
}

#[test]
fn corner_with_one_zero_radius_is_square() {
    let radii = CornerRadii {
        top_left: Size::new(20.0, 0.0),
        ..CornerRadii::ZERO
    };
    let mut dl = list(40.0, 40.0);
    dl.push(rrect(Rect::new(0.0, 0.0, 40.0, 40.0), radii, RED));
    assert_px(&draw(&dl), 0, 0, RED, 0);
}

#[test]
fn rect_clip_and_pop() {
    let mut dl = list(50.0, 50.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(10.0, 10.0, 20.0, 20.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(rect(Rect::new(0.0, 0.0, 50.0, 50.0), RED));
    dl.push(DisplayItem::PopClip);
    dl.push(rect(Rect::new(40.0, 40.0, 10.0, 10.0), BLUE));
    let img = draw(&dl);
    assert_px(&img, 15, 15, RED, 0);
    assert_px(&img, 5, 5, WHITE, 0);
    assert_px(&img, 35, 35, WHITE, 0);
    assert_px(&img, 45, 45, BLUE, 0);
}

#[test]
fn rounded_clip() {
    let mut dl = list(40.0, 40.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 40.0, 40.0),
        radii: CornerRadii::uniform(20.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 40.0, 40.0), RED));
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 3, 3, WHITE, 0);
    assert_px(&img, 20, 20, RED, 0);
    // A rounded clip renders like the rounded fill.
    let mut fill = list(40.0, 40.0);
    fill.push(rrect(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        RED,
    ));
    let d = ferrite_compositor::software::diff_images(&img, &draw(&fill), 1);
    assert_eq!(d.differing_pixels, 0, "{d:?}");
}

#[test]
fn nested_clips_intersect() {
    let mut dl = list(60.0, 60.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 30.0, 30.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(20.0, 20.0, 30.0, 30.0),
        radii: CornerRadii::uniform(4.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 60.0, 60.0), RED));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 25, 25, RED, 0);
    assert_px(&img, 15, 15, WHITE, 0);
    assert_px(&img, 35, 35, WHITE, 0);
    // The inner clip's rounded corner at (20,20) still applies.
    assert_px(&img, 20, 20, WHITE, 40);
}

#[test]
fn rounded_clip_inside_rect_clip_with_many_draws() {
    // Exercise mask reuse across several draws under the same clip stack.
    let mut dl = list(40.0, 40.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 40.0, 40.0),
        radii: CornerRadii::uniform(20.0),
    });
    for i in 0..4 {
        dl.push(rect(Rect::new(i as f32 * 10.0, 0.0, 10.0, 40.0), RED));
    }
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 2, 2, WHITE, 0);
    assert_px(&img, 37, 37, WHITE, 0);
    assert_px(&img, 15, 20, RED, 0);
}

#[test]
fn clip_under_rotation_is_a_diamond() {
    let t = Transform2D::translation(-25.0, -25.0)
        .then(&Transform2D::rotation(std::f32::consts::FRAC_PI_4))
        .then(&Transform2D::translation(25.0, 25.0));
    let mut dl = list(50.0, 50.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 50.0, 50.0),
        t,
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(15.0, 15.0, 20.0, 20.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(rect(Rect::new(0.0, 0.0, 50.0, 50.0), RED));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 25, 25, RED, 0);
    assert_px(&img, 25, 13, RED, 0);
    assert_px(&img, 17, 17, WHITE, 0);
    assert_px(&img, 33, 33, WHITE, 0);
}

#[test]
fn empty_clip_hides_everything() {
    let mut dl = list(20.0, 20.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(5.0, 5.0, 0.0, 0.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(rect(Rect::new(0.0, 0.0, 20.0, 20.0), RED));
    dl.push(DisplayItem::PopClip);
    assert_px(&draw(&dl), 5, 5, WHITE, 0);
}

#[test]
fn rotation_by_90_degrees_maps_known_pixels() {
    // x' = −y + 50, y' = x: the local rect (0..20, 0..10) lands on (40..50, 0..20).
    let t = Transform2D::new(0.0, 1.0, -1.0, 0.0, 50.0, 0.0);
    let mut dl = list(60.0, 30.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 20.0, 10.0),
        t,
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 20.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 45, 15, RED, 0);
    assert_px(&img, 40, 0, RED, 0);
    assert_px(&img, 49, 19, RED, 0);
    assert_px(&img, 45, 25, WHITE, 0);
    assert_px(&img, 35, 5, WHITE, 0);
}

#[test]
fn scale_transform() {
    let mut dl = list(50.0, 50.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 25.0, 25.0),
        Transform2D::scaling(2.0, 2.0),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(5.0, 5.0, 10.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 10, 10, RED, 0);
    assert_px(&img, 29, 29, RED, 0);
    assert_px(&img, 30, 30, WHITE, 0);
    assert_px(&img, 9, 9, WHITE, 0);
}

#[test]
fn device_scale_and_viewport_origin() {
    let mut dl = list(200.0, 200.0);
    dl.push(rect(Rect::new(110.0, 110.0, 10.0, 10.0), RED));
    let p = FrameParams {
        viewport: Rect::new(100.0, 100.0, 50.0, 50.0),
        scale: 2.0,
        clear_color: Color::WHITE,
    };
    let img = draw_with(&dl, &p);
    assert_eq!((img.width, img.height), (100, 100));
    assert_px(&img, 20, 20, RED, 0);
    assert_px(&img, 39, 39, RED, 0);
    assert_px(&img, 40, 40, WHITE, 0);
    assert_px(&img, 19, 19, WHITE, 0);
}

#[test]
fn fractional_scale_device_size() {
    let dl = list(100.0, 100.0);
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 100.0, 80.0),
        scale: 1.1,
        clear_color: Color::WHITE,
    };
    let img = draw_with(&dl, &p);
    assert_eq!((img.width, img.height), (110, 88));
}

#[test]
fn clear_color_is_painted() {
    let dl = list(4.0, 4.0);
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 4.0, 4.0),
        scale: 1.0,
        clear_color: Color::new(0.0, 0.0, 1.0, 1.0),
    };
    assert_px(&draw_with(&dl, &p), 1, 1, BLUE, 0);
}
