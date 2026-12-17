//! The work budget of the software backend: what a frame may spend is a
//! count of units (never a clock), a frame over its cap draws simpler forms
//! and reports it once, and under the cap nothing changes.

mod common;

use std::sync::Arc;

use common::*;
use ferrite_compositor::software::work::{GROUP, MASK_SHAPE, MASKED_FILL};
use ferrite_compositor::software::{SoftwareCompositor, UNITS_PER_MS};
use ferrite_compositor::{Compositor, FrameParams};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CompatLog, CornerRadii, Rect};
use ferrite_paint::{BlendMode, ConicGradient, ExtendMode, Filter, GradientStop, LinearGradient};

const SIDE: f32 = 300.0;

fn frame(cap: u64) -> (SoftwareCompositor, FrameParams) {
    let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
    c.set_work_cap(cap);
    let p = params(SIDE, SIDE);
    c.begin_frame(&p);
    (c, p)
}

fn full() -> Rect {
    Rect::new(0.0, 0.0, SIDE, SIDE)
}

fn pixel_count() -> u64 {
    u64::from(SIDE as u32) * u64::from(SIDE as u32)
}

fn nested_clips(c: &mut SoftwareCompositor, n: usize) {
    for i in 0..n {
        c.push_clip(full(), &CornerRadii::uniform(40.0));
        c.fill_rect(full(), &CornerRadii::ZERO, c_color(i));
    }
    for _ in 0..n {
        c.pop_clip();
    }
}

fn c_color(i: usize) -> Color {
    Color::from_rgba8((i % 200) as u8, 90, 160, 255)
}

#[test]
fn the_count_is_the_same_every_time() {
    let spent = || {
        let (mut c, _) = frame(u64::MAX / 4);
        nested_clips(&mut c, 5);
        c.end_frame();
        c.work_spent()
    };
    assert!(spent() > 0);
    assert_eq!(spent(), spent());
}

#[test]
fn work_grows_with_nesting_and_with_area() {
    let one = {
        let (mut c, _) = frame(u64::MAX / 4);
        nested_clips(&mut c, 1);
        c.work_spent()
    };
    let four = {
        let (mut c, _) = frame(u64::MAX / 4);
        nested_clips(&mut c, 4);
        c.work_spent()
    };
    assert!(four > 3 * one, "{one} {four}");
    // One fill through a mask costs at least its pixels times the weight.
    assert!(one >= pixel_count() * (MASKED_FILL / 2), "{one}");
}

#[test]
fn under_the_cap_nothing_is_simplified() {
    let log = CompatLog::new();
    let (c, _) = log.scope(None, || {
        let (mut c, p) = frame(u64::MAX / 4);
        nested_clips(&mut c, 3);
        c.end_frame();
        (c, p)
    });
    assert!(!c.work_refused());
    assert!(log.entries().is_empty(), "{:?}", log.entries());
}

#[test]
fn over_the_cap_clips_square_off_and_it_is_reported_once() {
    let log = CompatLog::new();
    // Room for about two masks.
    let cap = 2 * pixel_count() * (MASK_SHAPE + MASKED_FILL);
    let (spent, refused) = log.scope(None, || {
        let (mut c, _) = frame(cap);
        nested_clips(&mut c, 50);
        c.end_frame();
        (c.work_spent(), c.work_refused())
    });
    assert!(refused);
    // Past the soft cap only plain fills go on, up to 1.25 times the cap.
    assert!(spent <= cap + cap / 4 + pixel_count() * 4, "{spent} {cap}");
    let entries = log.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(&*entries[0].feature, "paint budget exceeded (simplified)");
    assert_eq!(entries[0].count, 1, "once per frame, not once per clip");
}

#[test]
fn a_new_frame_starts_with_a_new_budget() {
    let log = CompatLog::new();
    let cap = pixel_count() * (MASK_SHAPE + MASKED_FILL);
    log.scope(None, || {
        let (mut c, p) = frame(cap);
        nested_clips(&mut c, 20);
        c.end_frame();
        assert!(c.work_refused());
        c.begin_frame(&p);
        assert_eq!(c.work_spent(), 0);
        assert!(!c.work_refused());
        c.fill_rect(full(), &CornerRadii::ZERO, Color::BLACK);
        c.end_frame();
        assert!(!c.work_refused());
    });
}

#[test]
fn groups_without_budget_draw_their_content_directly() {
    let log = CompatLog::new();
    let cap = pixel_count() * GROUP;
    let (c, img) = log.scope(None, || {
        let (mut c, _) = frame(cap);
        for _ in 0..30 {
            c.push_group(full(), 0.5, BlendMode::Normal, &[Filter::Blur(20.0)]);
            c.fill_rect(full(), &CornerRadii::ZERO, Color::BLACK);
            c.pop_group();
        }
        c.end_frame();
        let pm = c.take_pixmap();
        (c, pm)
    });
    assert!(c.work_refused());
    assert!(img.is_some(), "the frame still produces a picture");
    assert_eq!(log.entries().len(), 1);
}

#[test]
fn conic_gradients_past_the_cap_become_their_average_color() {
    let stops = vec![
        GradientStop {
            offset: 0.0,
            color: Color::from_rgba8(255, 0, 0, 255),
        },
        GradientStop {
            offset: 1.0,
            color: Color::from_rgba8(0, 0, 255, 255),
        },
    ];
    let g = ConicGradient {
        rect: full(),
        radii: CornerRadii::ZERO,
        center: ferrite_gfx::Point::new(150.0, 150.0),
        angle: 0.0,
        stops,
        extend: ExtendMode::Clamp,
    };
    let log = CompatLog::new();
    let (spent, refused, px) = log.scope(None, || {
        let (mut c, _) = frame(pixel_count() / 2);
        c.draw_conic_gradient(&g);
        c.end_frame();
        (c.work_spent(), c.work_refused(), c.take_pixmap())
    });
    assert!(refused);
    assert!(
        spent <= pixel_count() * 4,
        "only a flat fill was paid: {spent}"
    );
    // One flat color everywhere.
    let pm = px.expect("pixmap");
    let first = pm.pixels()[0];
    assert!(pm.pixels().iter().all(|p| *p == first));
    assert_eq!(log.entries().len(), 1);
}

/// Between the cost of a conic gradient at full resolution and at a quarter
/// of it (the only gradient the weights make cheaper at a lower
/// resolution: the others cost more to scale up than to make), it is
/// drawn smoothly at the lower resolution and reported once, not as one
/// color.
#[test]
fn a_conic_gradient_that_does_not_fit_is_drawn_at_a_lower_resolution_first() {
    let g = ConicGradient {
        rect: full(),
        radii: CornerRadii::ZERO,
        center: ferrite_gfx::Point::new(150.0, 150.0),
        angle: 0.0,
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: Color::from_rgba8(255, 0, 0, 255),
            },
            GradientStop {
                offset: 0.5,
                color: Color::from_rgba8(0, 255, 0, 255),
            },
            GradientStop {
                offset: 1.0,
                color: Color::from_rgba8(0, 0, 255, 255),
            },
        ],
        extend: ExtendMode::Clamp,
    };
    let run = |cap: u64| {
        let log = CompatLog::new();
        log.scope(None, || {
            let (mut c, _) = frame(cap);
            c.draw_conic_gradient(&g);
            c.end_frame();
            (
                c.work_spent(),
                c.take_pixmap().expect("pixmap"),
                log.entries().len(),
            )
        })
    };
    let (full_cost, whole, whole_entries) = run(1_000 * UNITS_PER_MS);
    assert_eq!(whole_entries, 0);
    let (spent, pm, entries) = run(full_cost * 85 / 100);
    assert!(spent < full_cost, "{spent} against {full_cost}");
    assert_eq!(entries, 1);
    let first = pm.pixels()[0];
    assert!(pm.pixels().iter().any(|p| *p != first), "not one color");
    // Smoothly: the same picture within a few steps, except around the
    // center and along the seam where the angle wraps.
    let (a, b) = (whole.pixels(), pm.pixels());
    let near = a
        .iter()
        .zip(b)
        .filter(|(p, q)| {
            let d = |x: u8, y: u8| x.abs_diff(y);
            d(p.red(), q.red())
                .max(d(p.green(), q.green()))
                .max(d(p.blue(), q.blue()))
                <= 24
        })
        .count();
    assert!(near * 100 >= a.len() * 97, "{near} of {}", a.len());
}

#[test]
fn a_linear_gradient_along_an_axis_is_cheap() {
    let g = LinearGradient {
        rect: full(),
        radii: CornerRadii::ZERO,
        start: ferrite_gfx::Point::new(0.0, 0.0),
        end: ferrite_gfx::Point::new(SIDE, 0.0),
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: Color::BLACK,
            },
            GradientStop {
                offset: 1.0,
                color: Color::WHITE,
            },
        ],
        extend: ExtendMode::Clamp,
    };
    let (mut c, _) = frame(u64::MAX / 4);
    c.draw_linear_gradient(&g);
    c.end_frame();
    assert!(!c.work_refused());
    assert!(c.work_spent() <= pixel_count() * 8, "{}", c.work_spent());
}

#[test]
fn the_default_cap_is_generous_for_honest_frames() {
    // A full 1280x800 frame at scale 2 with a rounded card, a group and a
    // gradient is far below the default cap of a direct software render.
    let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
    c.begin_frame(&params(1280.0, 800.0));
    c.push_clip(
        Rect::new(100.0, 100.0, 600.0, 400.0),
        &CornerRadii::uniform(16.0),
    );
    c.fill_rect(
        Rect::new(0.0, 0.0, 1280.0, 800.0),
        &CornerRadii::ZERO,
        Color::BLACK,
    );
    c.pop_clip();
    c.push_group(
        Rect::new(0.0, 0.0, 1280.0, 800.0),
        0.5,
        BlendMode::Normal,
        &[],
    );
    c.fill_rect(
        Rect::new(0.0, 0.0, 1280.0, 800.0),
        &CornerRadii::ZERO,
        Color::WHITE,
    );
    c.pop_group();
    c.end_frame();
    assert!(!c.work_refused());
    assert!(c.work_spent() < 200 * UNITS_PER_MS, "{}", c.work_spent());
}
