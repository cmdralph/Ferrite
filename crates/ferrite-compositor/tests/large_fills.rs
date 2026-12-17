//! Large fills are written to the layer directly where they cover it fully
//! and through the rasterizer only along the edges of their clips (and large
//! gradients come from a table). The picture is the one the rasterizer
//! alone draws: a fill of 120,000 pixels against the same fill in two halves
//! of 60,000, which stay below the size where the direct write begins.

mod common;

use common::*;
use ferrite_gfx::{CornerRadii, Point, Rect};
use ferrite_paint::{DisplayItem, DisplayList, ExtendMode, GradientStop, RadialGradient};

const W: f32 = 400.0;
const H: f32 = 300.0;

fn view() -> Rect {
    Rect::new(0.0, 0.0, W, H)
}

/// The clips of each case, outermost first: rectangle and radii.
fn clip_stacks() -> Vec<Vec<(Rect, CornerRadii)>> {
    vec![
        vec![],
        vec![(view(), CornerRadii::uniform(40.0))],
        vec![
            (view(), CornerRadii::uniform(40.0)),
            (
                Rect::new(10.0, 10.0, 380.0, 280.0),
                CornerRadii::uniform(70.0),
            ),
        ],
        vec![
            (
                Rect::new(5.0, 5.0, 390.0, 290.0),
                CornerRadii::uniform(150.0),
            ),
            (
                Rect::new(30.5, 20.25, 300.0, 250.0),
                CornerRadii::uniform(33.0),
            ),
            (Rect::new(60.0, 40.0, 320.0, 240.0), CornerRadii::ZERO),
        ],
    ]
}

/// The list drawing `fills` inside the clips `stack` (the fills are
/// clipped to the view first, as the rest of a page would be).
fn list_of(stack: &[(Rect, CornerRadii)], fills: Vec<DisplayItem>) -> DisplayList {
    let mut dl = list(W, H);
    for (r, radii) in stack {
        dl.push(DisplayItem::PushClip {
            rect: *r,
            radii: *radii,
        });
    }
    for f in fills {
        dl.push(f);
    }
    for _ in stack {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn halves(item: impl Fn(Rect) -> DisplayItem) -> (Vec<DisplayItem>, Vec<DisplayItem>) {
    let top = Rect::new(0.0, 0.0, W, H / 2.0);
    let bottom = Rect::new(0.0, H / 2.0, W, H / 2.0);
    (vec![item(view())], vec![item(top), item(bottom)])
}

#[track_caller]
fn assert_same(
    a: &ferrite_compositor::software::Rgba8Image,
    b: &ferrite_compositor::software::Rgba8Image,
    tol: u8,
) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let worst = a
        .data
        .iter()
        .zip(&b.data)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0);
    assert!(worst <= tol, "pictures differ by {worst}");
}

#[test]
fn an_opaque_fill_through_rounded_clips_is_the_same_whole_or_in_halves() {
    for stack in clip_stacks() {
        let (whole, split) = halves(|r| rect(r, [200, 40, 90, 255]));
        let a = draw(&list_of(&stack, whole));
        let b = draw(&list_of(&stack, split));
        assert_same(&a, &b, 0);
        if stack.len() == 2 {
            // Inside both clips: the color; outside the outer corner: not.
            assert_px(&a, 200, 150, [200, 40, 90, 255], 0);
            assert_px(&a, 0, 0, WHITE, 0);
        }
    }
}

#[test]
fn a_translucent_fill_through_rounded_clips_is_the_same_whole_or_in_halves() {
    for stack in clip_stacks() {
        let (whole, split) = halves(|r| rect(r, [200, 40, 90, 140]));
        // Over something that is not white.
        let under = rect(view(), [10, 120, 200, 255]);
        let mut a = list_of(&stack, whole);
        a.items.insert(0, under.clone());
        let mut b = list_of(&stack, split);
        b.items.insert(0, under);
        assert_same(&draw(&a), &draw(&b), 1);
    }
}

#[test]
fn a_large_rounded_fill_keeps_its_own_corners() {
    // The fill itself is rounded (not only the clip): the direct write covers
    // the middle, the corners are drawn with coverage.
    let item = |r: Rect| rrect(r, CornerRadii::uniform(60.0), [30, 160, 90, 255]);
    let whole = draw(&list_of(&[], vec![item(view())]));
    assert_px(&whole, 200, 150, [30, 160, 90, 255], 0);
    assert_px(&whole, 0, 0, WHITE, 0);
    assert_px(&whole, 399, 299, WHITE, 0);
    // A pixel on the arc (the corner's center is (60, 60), so the arc crosses
    // the diagonal near (17.6, 17.6)) is between the two.
    let on_arc = (14..22).any(|i| {
        let p = px(&whole, i, i);
        p != WHITE && p != [30, 160, 90, 255]
    });
    assert!(on_arc, "no partly covered pixel on the corner");
}

#[test]
fn a_large_gradient_from_a_table_is_within_a_step_of_its_halves() {
    let stops: Vec<GradientStop> = [
        [255, 0, 0, 255],
        [255, 200, 0, 255],
        [50, 230, 30, 255],
        [0, 180, 230, 255],
        [30, 30, 200, 255],
        [180, 0, 200, 255],
        [255, 255, 255, 255],
        [0, 0, 0, 255],
    ]
    .iter()
    .enumerate()
    .map(|(i, c)| stop(i as f32 / 7.0, *c))
    .collect();
    let item = |r: Rect| {
        DisplayItem::RadialGradient(RadialGradient {
            rect: r,
            radii: CornerRadii::ZERO,
            center: Point::new(180.0, 120.0),
            radius_x: 260.0,
            radius_y: 190.0,
            stops: stops.clone(),
            extend: ExtendMode::Clamp,
        })
    };
    for stack in clip_stacks() {
        let (whole, split) = halves(item);
        let a = draw(&list_of(&stack, whole));
        let b = draw(&list_of(&stack, split));
        assert_same(&a, &b, 2);
    }
}
