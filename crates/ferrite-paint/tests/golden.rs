//! PNG goldens for Appendix E cases, rendered with the software compositor
//! (Ahem text) and compared exactly. Regenerate with
//! `FERRITE_UPDATE_GOLDEN=1` and review the images.
//!
//! Every scene also checks a few pixels, so the goldens document intent.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use ferrite_compositor::FrameParams;
use ferrite_compositor::software::{Rgba8Image, diff_images, render};
use ferrite_css::values::*;
use ferrite_gfx::Rect;
use ferrite_gfx::test_font::AhemFont;
use ferrite_layout::fragment::FragmentTree;

fn draw(t: &FragmentTree) -> Rgba8Image {
    let list = build(t);
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, list.canvas_size.width, list.canvas_size.height),
        scale: 1.0,
        clear_color: list.canvas_color,
    };
    render(&list, &p, Arc::new(AhemFont))
}

fn check_golden(name: &str, img: &Rgba8Image) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let path = dir.join(format!("{name}.png"));
    let png = img
        .encode_png()
        .unwrap_or_else(|e| panic!("encode {name}: {e}"));
    if std::env::var("FERRITE_UPDATE_GOLDEN").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, &png))
            .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        return;
    }
    let bytes = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "missing golden {} ({e}); regenerate with FERRITE_UPDATE_GOLDEN=1",
            path.display()
        )
    });
    let golden =
        Rgba8Image::decode_png(&bytes).unwrap_or_else(|e| panic!("decode {}: {e}", path.display()));
    let d = diff_images(&golden, img, 0);
    if !d.is_match() {
        let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.actual.png"));
        let _ = std::fs::write(&actual, &png);
        panic!(
            "{name} differs from {}: {d:?}; actual written to {}",
            path.display(),
            actual.display()
        );
    }
}

#[track_caller]
fn assert_px(img: &Rgba8Image, x: u32, y: u32, expected: [u8; 4]) {
    let got = img
        .pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x},{y}) outside the image"));
    let ok = got
        .iter()
        .zip(expected.iter())
        .all(|(a, b)| a.abs_diff(*b) <= 2);
    assert!(ok, "pixel ({x},{y}) = {got:?}, expected {expected:?}");
}

const PX_WHITE: [u8; 4] = [255, 255, 255, 255];
const PX_RED: [u8; 4] = [255, 0, 0, 255];
const PX_GREEN: [u8; 4] = [0, 255, 0, 255];
const PX_BLUE: [u8; 4] = [0, 0, 255, 255];
const PX_BLACK: [u8; 4] = [0, 0, 0, 255];
const PX_YELLOW: [u8; 4] = [255, 255, 0, 255];

fn root(w: f32, h: f32, children: Vec<ferrite_layout::fragment::Fragment>) -> FragmentTree {
    tree(
        block(1, r(0.0, 0.0, w, h), &St::block().bg(WHITE), children),
        w,
        h,
    )
}

/// A negative z-index child paints below an ancestor block that is not a
/// stacking context, but above the background of one that is.
#[test]
fn golden_negative_z_index() {
    let neg = St::block().position(Position::Absolute).z(-1).bg(RED);
    let t = root(
        200.0,
        120.0,
        vec![
            block(
                10,
                r(10.0, 10.0, 80.0, 50.0),
                &St::block().bg(BLUE),
                vec![block(11, r(40.0, 20.0, 60.0, 20.0), &neg, vec![])],
            ),
            block(
                20,
                r(10.0, 65.0, 80.0, 50.0),
                &St::block().position(Position::Relative).z(0).bg(GREEN),
                vec![block(21, r(40.0, 20.0, 60.0, 20.0), &neg, vec![])],
            ),
        ],
    );
    let img = draw(&t);
    assert_px(&img, 70, 40, PX_BLUE); // under the blue block
    assert_px(&img, 95, 40, PX_RED); // outside it
    assert_px(&img, 70, 95, PX_RED); // above the stacking context's background
    check_golden("negative_z_index", &img);
}

/// Floats paint over in-flow block backgrounds, inline content over floats
/// (CSS 2.1 §E.2 steps 4, 5, 7).
#[test]
fn golden_floats_and_inline_content() {
    let t = root(
        200.0,
        100.0,
        vec![
            block(
                10,
                r(0.0, 0.0, 200.0, 30.0),
                &St::block().bg(YELLOW),
                vec![],
            ),
            block(
                11,
                r(0.0, 30.0, 200.0, 70.0),
                &St::block().bg(0x99ccff),
                vec![line(
                    r(0.0, 10.0, 200.0, 20.0),
                    16.0,
                    vec![text(
                        12,
                        10.0,
                        0.0,
                        "XXXX",
                        20.0,
                        &St::inline().color(BLACK),
                    )],
                )],
            ),
            block(
                13,
                r(20.0, 20.0, 60.0, 60.0),
                &St::block().float_left().bg(GREEN),
                vec![],
            ),
        ],
    );
    let img = draw(&t);
    assert_px(&img, 25, 25, PX_GREEN); // float over the first block
    assert_px(&img, 25, 70, PX_GREEN); // float over the second block
    assert_px(&img, 40, 50, PX_BLACK); // text over the float
    assert_px(&img, 150, 80, [0x99, 0xcc, 0xff, 255]);
    check_golden("floats_inline", &img);
}

/// Stacking contexts are atomic: a z-index 100 child of a z-index 1
/// context stays below a z-index 2 sibling context.
#[test]
fn golden_nested_stacking_contexts() {
    let t = root(
        200.0,
        100.0,
        vec![
            block(
                10,
                r(10.0, 10.0, 80.0, 80.0),
                &St::block().position(Position::Absolute).z(1).bg(RED),
                vec![block(
                    11,
                    r(60.0, 20.0, 80.0, 40.0),
                    &St::block().position(Position::Absolute).z(100).bg(GREEN),
                    vec![],
                )],
            ),
            block(
                12,
                r(110.0, 10.0, 80.0, 80.0),
                &St::block().position(Position::Absolute).z(2).bg(BLUE),
                vec![],
            ),
            // Positioned with z-index auto: painted at step 8, before the
            // z-index 1 context (step 9) covers it.
            block(
                13,
                r(0.0, 40.0, 40.0, 20.0),
                &St::block().position(Position::Relative).bg(YELLOW),
                vec![],
            ),
        ],
    );
    let img = draw(&t);
    assert_px(&img, 100, 50, PX_GREEN); // child of z 1 over its parent
    assert_px(&img, 130, 50, PX_BLUE); // z 2 over the z 100 grandchild
    assert_px(&img, 5, 50, PX_YELLOW); // auto: below z 1 ...
    assert_px(&img, 20, 50, PX_RED); // ... which covers it
    check_golden("nested_stacking_contexts", &img);
}

/// Group opacity: overlapping children of an `opacity: 0.5` element are
/// composited together first (no double blending in the overlap).
#[test]
fn golden_opacity_group() {
    let t = root(
        200.0,
        100.0,
        vec![block(
            10,
            r(10.0, 10.0, 180.0, 80.0),
            &St::block().opacity(0.5),
            vec![
                block(11, r(0.0, 0.0, 100.0, 80.0), &St::block().bg(RED), vec![]),
                block(12, r(60.0, 0.0, 120.0, 80.0), &St::block().bg(BLUE), vec![]),
            ],
        )],
    );
    let img = draw(&t);
    assert_px(&img, 30, 50, [255, 128, 128, 255]);
    assert_px(&img, 90, 50, [128, 128, 255, 255]); // overlap: blue only, half
    assert_px(&img, 5, 5, PX_WHITE);
    check_golden("opacity_group", &img);
}

/// Overflow clipping with rounded corners, a scrolled scroll container and
/// outlines painted last.
#[test]
fn golden_clips_and_outlines() {
    let mut scroller = (*common::bx(
        ferrite_layout::fragment::BoxFragmentKind::Block,
        20,
        r(110.0, 10.0, 80.0, 60.0),
        &St::block().overflow(Overflow::Auto),
        vec![
            block(21, r(0.0, 0.0, 80.0, 40.0), &St::block().bg(RED), vec![]),
            block(22, r(0.0, 40.0, 80.0, 40.0), &St::block().bg(GREEN), vec![]),
        ],
    ))
    .clone();
    scroller.scroll_id = Some(1);
    scroller.scrollable_overflow = r(0.0, 0.0, 80.0, 80.0);
    let t = root(
        200.0,
        100.0,
        vec![
            block(
                10,
                r(10.0, 10.0, 80.0, 80.0),
                &St::block().overflow(Overflow::Hidden).radius(40.0).outline(
                    3.0,
                    OutlineStyle::Line(LineStyle::Solid),
                    BLACK,
                    2.0,
                ),
                vec![block(
                    11,
                    r(0.0, 0.0, 80.0, 80.0),
                    &St::block().bg(BLUE),
                    vec![],
                )],
            ),
            ferrite_layout::fragment::Fragment::Box(Arc::new(scroller)),
        ],
    );
    let mut inputs = Inputs::default();
    inputs
        .scroll_offsets
        .insert(1, ferrite_gfx::Point::new(0.0, 30.0));
    let list = build_with(&t, &inputs);
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 200.0, 100.0),
        scale: 1.0,
        clear_color: list.canvas_color,
    };
    let img = render(&list, &p, Arc::new(AhemFont));
    assert_px(&img, 50, 50, PX_BLUE);
    assert_px(&img, 14, 14, PX_WHITE); // clipped by the rounded corner
    assert_px(&img, 50, 6, PX_BLACK); // outline outside the border edge
    assert_px(&img, 150, 15, PX_RED); // scrolled by 30: red rows 30..40
    assert_px(&img, 150, 40, PX_GREEN);
    check_golden("clips_outlines", &img);
}
