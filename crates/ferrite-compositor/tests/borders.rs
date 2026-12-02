//! Border rendering (CSS Backgrounds 3 §3–§4): per-side colors and widths,
//! corner joins, every line style, rounded corners.

mod common;

use common::*;
use ferrite_gfx::{CornerRadii, Rect};
use ferrite_paint::BorderStyle;

const BOX: Rect = Rect::new(10.0, 10.0, 80.0, 60.0);

fn four_colors(style: BorderStyle, w: f32) -> [ferrite_paint::BorderSide; 4] {
    [
        side(w, RED, style),
        side(w, GREEN, style),
        side(w, BLUE, style),
        side(w, YELLOW, style),
    ]
}

#[test]
fn per_side_colors_at_mid_edges() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        four_colors(BorderStyle::Solid, 10.0),
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 15, RED, 0);
    assert_px(&img, 85, 40, GREEN, 0);
    assert_px(&img, 50, 65, BLUE, 0);
    assert_px(&img, 15, 40, YELLOW, 0);
    // Padding box and outside stay untouched.
    assert_px(&img, 50, 40, WHITE, 0);
    assert_px(&img, 5, 5, WHITE, 0);
    assert_px(&img, 95, 75, WHITE, 0);
}

#[test]
fn fractional_borders_snap_to_device_pixels() {
    // The border box snaps to the nearest device pixels and each width to
    // whole device pixels (at least one), as GPUI snaps bordered quads:
    // 10.4..50.4 → 10..50 and 0.4px → 1px, so no blurred hairlines.
    let mut dl = list(60.0, 40.0);
    let s = side(0.4, BLACK, BorderStyle::Solid);
    dl.push(border(
        Rect::new(10.4, 10.6, 40.0, 20.0),
        CornerRadii::ZERO,
        [s, s, s, s],
    ));
    let img = draw(&dl);
    // Top edge 10.6 → 11 (one pixel row), bottom 30.6 → 31.
    assert_px(&img, 30, 10, WHITE, 0);
    assert_px(&img, 30, 11, BLACK, 0);
    assert_px(&img, 30, 12, WHITE, 0);
    assert_px(&img, 30, 30, BLACK, 0);
    assert_px(&img, 30, 31, WHITE, 0);
    // Left 10.4 → 10, right 50.4 → 50.
    assert_px(&img, 9, 20, WHITE, 0);
    assert_px(&img, 10, 20, BLACK, 0);
    assert_px(&img, 11, 20, WHITE, 0);
    assert_px(&img, 49, 20, BLACK, 0);
    assert_px(&img, 50, 20, WHITE, 0);
}

#[test]
fn square_corners_split_diagonally_without_seams() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        four_colors(BorderStyle::Solid, 10.0),
    ));
    let img = draw(&dl);
    // Top-left corner square [10,20)²: above the diagonal → top, below → left.
    assert_px(&img, 16, 12, RED, 0);
    assert_px(&img, 12, 16, YELLOW, 0);
    // On the diagonal: a mix of both colors that is fully opaque with no
    // white background bleeding through the seam (blue stays 0). The split
    // is not exactly 50/50 because of the rasterizer's 4×4 supersampling.
    let seam = px(&img, 14, 14);
    assert_eq!((seam[0], seam[2], seam[3]), (255, 0, 255), "{seam:?}");
    assert!((64..=192).contains(&seam[1]), "{seam:?}");
    // Bottom-right corner.
    assert_px(&img, 87, 62, GREEN, 0);
    assert_px(&img, 82, 67, BLUE, 0);
}

#[test]
fn unequal_widths_miter_from_outer_to_inner_corner() {
    // Top 4px, left 20px: the TL split runs from (10,10) to (30,14).
    let sides = [
        side(4.0, RED, BorderStyle::Solid),
        side(4.0, RED, BorderStyle::Solid),
        side(4.0, RED, BorderStyle::Solid),
        side(20.0, BLUE, BorderStyle::Solid),
    ];
    let mut dl = list(100.0, 80.0);
    dl.push(border(BOX, CornerRadii::ZERO, sides));
    let img = draw(&dl);
    // At x = 28 the split is at y ≈ 13.6: (28,11) is top, (20,13) is left.
    assert_px(&img, 28, 11, RED, 0);
    assert_px(&img, 20, 13, BLUE, 0);
}

#[test]
fn rounded_border_follows_the_curve() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::uniform(20.0),
        four_colors(BorderStyle::Solid, 6.0),
    ));
    let img = draw(&dl);
    assert_px(&img, 11, 11, WHITE, 0);
    assert_px(&img, 50, 12, RED, 0);
    assert_px(&img, 15, 40, YELLOW, 0);
    // On the center curve at 45° (radius 17 around (30,30)) the ring is
    // painted (either side color; no gap).
    let p = px(&img, 18, 18);
    assert!(p[3] == 255 && is_ink([p[0], p[1] / 2, p[2], 255]), "{p:?}");
    assert_ne!(p, WHITE);
}

#[test]
fn uniform_rounded_solid_border_is_one_ring() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::uniform(20.0),
        [side(6.0, BLACK, BorderStyle::Solid); 4],
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 12, BLACK, 0);
    assert_px(&img, 50, 40, WHITE, 0);
    assert_px(&img, 11, 11, WHITE, 0);
}

#[test]
fn hidden_and_none_sides_are_not_painted() {
    let sides = [
        side(10.0, RED, BorderStyle::Hidden),
        side(10.0, GREEN, BorderStyle::Solid),
        side(10.0, BLUE, BorderStyle::None),
        side(10.0, YELLOW, BorderStyle::Solid),
    ];
    let mut dl = list(100.0, 80.0);
    dl.push(border(BOX, CornerRadii::ZERO, sides));
    let img = draw(&dl);
    assert_px(&img, 50, 15, WHITE, 0);
    assert_px(&img, 50, 65, WHITE, 0);
    assert_px(&img, 85, 40, GREEN, 0);
    assert_px(&img, 15, 40, YELLOW, 0);
}

#[test]
fn zero_width_neighbor_gives_the_whole_corner_to_the_other_side() {
    // Left width 0: the top side owns the full top-left corner square.
    let sides = [
        side(10.0, RED, BorderStyle::Solid),
        side(10.0, RED, BorderStyle::Solid),
        side(10.0, RED, BorderStyle::Solid),
        side(0.0, BLUE, BorderStyle::Solid),
    ];
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        [sides[0], sides[1], sides[2], sides[3]],
    ));
    let img = draw(&dl);
    assert_px(&img, 10, 18, RED, 0);
    assert_px(&img, 11, 11, RED, 0);
}

fn ink_runs(
    img: &ferrite_compositor::software::Rgba8Image,
    y: u32,
    x0: u32,
    x1: u32,
) -> Vec<(u32, u32)> {
    let mut runs = Vec::new();
    let mut start = None;
    for x in x0..x1 {
        let ink = is_ink(px(img, x, y));
        match (ink, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                runs.push((s, x));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        runs.push((s, x1));
    }
    runs
}

#[test]
fn dashed_border_has_gaps_and_full_dashes_at_corners() {
    let mut dl = list(220.0, 60.0);
    dl.push(border(
        Rect::new(10.0, 10.0, 200.0, 40.0),
        CornerRadii::ZERO,
        [side(4.0, BLACK, BorderStyle::Dashed); 4],
    ));
    let img = draw(&dl);
    let runs = ink_runs(&img, 12, 0, 220);
    // Dash 8px, nominal gap 4px; the top center line (196px) fits 17 dashes.
    assert_eq!(runs.len(), 17, "{runs:?}");
    // The first dash starts at the outer corner (the corner is covered).
    assert_eq!(runs[0].0, 10);
    assert_eq!(runs.last().map(|r| r.1), Some(210));
    for w in runs.windows(2) {
        let gap = w[1].0 - w[0].1;
        assert!((3..=5).contains(&gap), "gap {gap} in {runs:?}");
    }
    // Interior dashes are about 8px long.
    for r in &runs[1..runs.len() - 1] {
        assert!((7..=9).contains(&(r.1 - r.0)), "{runs:?}");
    }
    // Corner pixel is covered.
    assert!(is_ink(px(&img, 10, 10)));
}

#[test]
fn dotted_border_has_round_dots_at_regular_spacing() {
    let mut dl = list(120.0, 120.0);
    dl.push(border(
        Rect::new(10.0, 10.0, 100.0, 100.0),
        CornerRadii::ZERO,
        [side(10.0, BLACK, BorderStyle::Dotted); 4],
    ));
    let img = draw(&dl);
    // Top center line (15,15)→(105,15): 5 intervals of 18px → dots centered
    // at x = 15, 33, 51, 69, 87, 105.
    for cx in [15u32, 33, 51, 69, 87, 105] {
        assert!(is_ink(px(&img, cx, 15)), "dot at {cx}");
    }
    for gx in [24u32, 42, 60, 78, 96] {
        assert_px(&img, gx, 15, WHITE, 0);
    }
    // Round, not square: the corners of a dot's bounding box are empty.
    assert_px(&img, 28, 10, WHITE, 0);
    assert_px(&img, 37, 10, WHITE, 0);
    // A full dot in the corner.
    assert!(is_ink(px(&img, 15, 15)));
}

#[test]
fn double_border_has_two_lines() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        [side(9.0, BLACK, BorderStyle::Double); 4],
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 11, BLACK, 0);
    assert_px(&img, 50, 14, WHITE, 0);
    assert_px(&img, 50, 17, BLACK, 0);
    assert_px(&img, 50, 20, WHITE, 0);
    assert_px(&img, 11, 40, BLACK, 0);
    assert_px(&img, 14, 40, WHITE, 0);
}

#[test]
fn thin_double_border_falls_back_to_solid() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        [side(2.0, BLACK, BorderStyle::Double); 4],
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 10, BLACK, 0);
    assert_px(&img, 50, 11, BLACK, 0);
}

const PURPLE: [u8; 4] = [153, 78, 231, 255];
// rgb × 2/3 (Gecko/WebRender "dark" shade).
const PURPLE_DARK: [u8; 4] = [102, 52, 154, 255];

fn shaded(style: BorderStyle) -> ferrite_compositor::software::Rgba8Image {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        [side(10.0, PURPLE, style); 4],
    ));
    draw(&dl)
}

#[test]
fn groove_and_ridge_shade_halves() {
    let g = shaded(BorderStyle::Groove);
    // Top: outer half dark, inner half light; bottom: the reverse.
    assert_px(&g, 50, 12, PURPLE_DARK, 1);
    assert_px(&g, 50, 17, PURPLE, 1);
    assert_px(&g, 50, 67, PURPLE, 1);
    assert_px(&g, 50, 62, PURPLE_DARK, 1);
    assert_px(&g, 12, 40, PURPLE_DARK, 1);
    assert_px(&g, 87, 40, PURPLE, 1);
    let r = shaded(BorderStyle::Ridge);
    assert_px(&r, 50, 12, PURPLE, 1);
    assert_px(&r, 50, 17, PURPLE_DARK, 1);
    assert_px(&r, 50, 67, PURPLE_DARK, 1);
}

#[test]
fn inset_and_outset_shade_sides() {
    let i = shaded(BorderStyle::Inset);
    assert_px(&i, 50, 15, PURPLE_DARK, 1);
    assert_px(&i, 15, 40, PURPLE_DARK, 1);
    assert_px(&i, 50, 65, PURPLE, 1);
    assert_px(&i, 85, 40, PURPLE, 1);
    let o = shaded(BorderStyle::Outset);
    assert_px(&o, 50, 15, PURPLE, 1);
    assert_px(&o, 50, 65, PURPLE_DARK, 1);
}

#[test]
fn black_inset_uses_gray_shades() {
    let mut dl = list(100.0, 80.0);
    dl.push(border(
        BOX,
        CornerRadii::ZERO,
        [side(10.0, BLACK, BorderStyle::Inset); 4],
    ));
    let img = draw(&dl);
    assert_px(&img, 50, 15, [77, 77, 77, 255], 1);
    assert_px(&img, 50, 65, [179, 179, 179, 255], 1);
}

#[test]
fn rounded_dashed_and_dotted_borders_stay_inside_the_ring() {
    for style in [BorderStyle::Dashed, BorderStyle::Dotted] {
        let mut dl = list(100.0, 80.0);
        dl.push(border(
            BOX,
            CornerRadii::uniform(25.0),
            [side(6.0, BLACK, style); 4],
        ));
        let img = draw(&dl);
        // Outside the outer curve and inside the inner curve nothing is drawn.
        assert_px(&img, 12, 12, WHITE, 0);
        assert_px(&img, 24, 24, WHITE, 0);
        assert_px(&img, 50, 40, WHITE, 0);
        // Some ink along every side.
        assert!((10..90).any(|x| is_ink(px(&img, x, 12))), "{style:?} top");
        assert!((10..70).any(|y| is_ink(px(&img, 12, y))), "{style:?} left");
    }
}

#[test]
fn short_dashed_side_is_painted_solid() {
    let mut dl = list(40.0, 40.0);
    dl.push(border(
        Rect::new(10.0, 10.0, 20.0, 20.0),
        CornerRadii::ZERO,
        [side(4.0, BLACK, BorderStyle::Dashed); 4],
    ));
    let img = draw(&dl);
    let runs = ink_runs(&img, 12, 0, 40);
    assert_eq!(runs, vec![(10, 30)]);
}

#[test]
fn mixed_styles_with_elliptical_radii_do_not_panic_and_paint() {
    let radii = CornerRadii {
        top_left: ferrite_gfx::Size::new(30.0, 15.0),
        top_right: ferrite_gfx::Size::new(10.0, 10.0),
        bottom_right: ferrite_gfx::Size::new(40.0, 20.0),
        bottom_left: ferrite_gfx::Size::ZERO,
    };
    let sides = [
        side(10.0, RED, BorderStyle::Dashed),
        side(6.0, BLUE, BorderStyle::Dotted),
        side(10.0, GREEN, BorderStyle::Solid),
        side(14.0, YELLOW, BorderStyle::Double),
    ];
    let mut dl = list(100.0, 80.0);
    dl.push(border(BOX, radii, sides));
    let img = draw(&dl);
    assert_px(&img, 50, 65, GREEN, 0);
    assert_px(&img, 11, 40, YELLOW, 0);
}
