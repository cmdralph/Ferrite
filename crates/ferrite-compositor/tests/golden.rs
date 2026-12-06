//! Golden PNG snapshots of composite scenes, compared with
//! `diff_images(.., tolerance 0)`. Regenerate with `FERRITE_UPDATE_GOLDEN=1`.
//!
//! Scenes avoid inputs whose rasterization depends on the platform math
//! library (f32 trig in transforms; the software backend itself evaluates
//! trig in f64) so the snapshots are portable.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use ferrite_compositor::FrameParams;
use ferrite_compositor::software::{Rgba8Image, diff_images, render};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList, ExtendMode, Filter,
    ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
};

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

fn scene_params(w: f32, h: f32, scale: f32) -> FrameParams {
    FrameParams {
        viewport: Rect::new(0.0, 0.0, w, h),
        scale,
        clear_color: Color::from_rgba8(250, 250, 250, 255),
    }
}

fn borders_scene() -> DisplayList {
    let mut dl = list(400.0, 200.0);
    let styles = [
        BorderStyle::Solid,
        BorderStyle::Dashed,
        BorderStyle::Dotted,
        BorderStyle::Double,
        BorderStyle::Groove,
        BorderStyle::Ridge,
        BorderStyle::Inset,
        BorderStyle::Outset,
    ];
    for (i, st) in styles.iter().enumerate() {
        let x = 10.0 + (i % 4) as f32 * 97.0;
        let y = 10.0 + (i / 4) as f32 * 60.0;
        let radii = if i % 2 == 0 {
            CornerRadii::ZERO
        } else {
            CornerRadii::uniform(14.0)
        };
        dl.push(border(
            Rect::new(x, y, 87.0, 50.0),
            radii,
            [side(7.0, [120, 60, 200, 255], *st); 4],
        ));
    }
    let ell = CornerRadii {
        top_left: Size::new(30.0, 15.0),
        top_right: Size::new(10.0, 10.0),
        bottom_right: Size::new(40.0, 20.0),
        bottom_left: Size::ZERO,
    };
    dl.push(border(
        Rect::new(10.0, 135.0, 180.0, 55.0),
        ell,
        [
            side(8.0, RED, BorderStyle::Dashed),
            side(5.0, BLUE, BorderStyle::Dotted),
            side(9.0, GREEN, BorderStyle::Solid),
            side(12.0, [250, 140, 0, 255], BorderStyle::Double),
        ],
    ));
    dl.push(border(
        Rect::new(205.0, 135.0, 185.0, 55.0),
        CornerRadii::uniform(18.0),
        [
            side(4.0, RED, BorderStyle::Solid),
            side(10.0, GREEN, BorderStyle::Solid),
            side(16.0, BLUE, BorderStyle::Solid),
            side(0.0, YELLOW, BorderStyle::Solid),
        ],
    ));
    dl
}

#[test]
fn golden_borders() {
    let dl = borders_scene();
    check_golden(
        "borders",
        &render(&dl, &scene_params(400.0, 200.0, 1.0), Arc::new(AhemFont)),
    );
}

fn stops(list: &[(f32, [u8; 4])]) -> Vec<ferrite_paint::GradientStop> {
    list.iter().map(|&(o, c)| stop(o, c)).collect()
}

fn paint_scene() -> DisplayList {
    let mut dl = list(400.0, 220.0);
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(10.0, 10.0, 120.0, 80.0),
        radii: CornerRadii::uniform(10.0),
        start: Point::new(10.0, 10.0),
        end: Point::new(130.0, 90.0),
        stops: stops(&[
            (0.0, RED),
            (0.4, YELLOW),
            (0.7, [0, 160, 80, 255]),
            (1.0, BLUE),
        ]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(140.0, 10.0, 120.0, 80.0),
        radii: CornerRadii::ZERO,
        start: Point::new(140.0, 10.0),
        end: Point::new(152.0, 22.0),
        stops: stops(&[
            (0.0, [30, 30, 30, 255]),
            (0.5, [30, 30, 30, 255]),
            (0.5, [0, 0, 0, 0]),
            (1.0, [0, 0, 0, 0]),
        ]),
        extend: ExtendMode::Repeat,
    }));
    dl.push(DisplayItem::RadialGradient(RadialGradient {
        rect: Rect::new(270.0, 10.0, 120.0, 80.0),
        radii: CornerRadii::uniform(40.0),
        center: Point::new(330.0, 50.0),
        radius_x: 60.0,
        radius_y: 40.0,
        stops: stops(&[
            (0.0, WHITE),
            (0.5, [255, 140, 0, 255]),
            (1.0, [100, 20, 150, 255]),
        ]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::ConicGradient(ConicGradient {
        rect: Rect::new(10.0, 110.0, 100.0, 100.0),
        radii: CornerRadii::uniform(50.0),
        center: Point::new(60.0, 160.0),
        angle: 0.0,
        stops: stops(&[(0.0, RED), (0.33, GREEN), (0.66, BLUE), (1.0, RED)]),
        extend: ExtendMode::Clamp,
    }));
    let shadow = |r: Rect, radii: CornerRadii, off: (f32, f32), blur: f32, spread: f32, inset| {
        DisplayItem::BoxShadow(BoxShadow {
            rect: r,
            radii,
            offset: Point::new(off.0, off.1),
            blur_radius: blur,
            spread,
            color: Color::new(0.0, 0.0, 0.2, 0.6),
            inset,
        })
    };
    let b1 = Rect::new(140.0, 120.0, 90.0, 70.0);
    dl.push(shadow(
        b1,
        CornerRadii::uniform(12.0),
        (6.0, 6.0),
        14.0,
        2.0,
        false,
    ));
    dl.push(rrect(b1, CornerRadii::uniform(12.0), [255, 250, 220, 255]));
    let b2 = Rect::new(270.0, 120.0, 110.0, 80.0);
    dl.push(rrect(b2, CornerRadii::uniform(20.0), WHITE));
    dl.push(shadow(
        b2,
        CornerRadii::uniform(20.0),
        (4.0, 4.0),
        10.0,
        3.0,
        true,
    ));
    dl
}

#[test]
fn golden_gradients_and_shadows() {
    let dl = paint_scene();
    check_golden(
        "gradients_shadows",
        &render(&dl, &scene_params(400.0, 220.0, 1.0), Arc::new(AhemFont)),
    );
}

fn composite_scene() -> DisplayList {
    let mut dl = list(300.0, 200.0);
    dl.push(ahem("Ferrite É p", 10.0, 26.0, 16.0, [20, 20, 20, 255]));
    dl.push(ahem("XX", 10.25, 50.0, 10.0, [200, 0, 80, 255]));
    let mut rgba = Vec::new();
    for y in 0..4u32 {
        for x in 0..4u32 {
            rgba.extend_from_slice(if (x + y) % 2 == 0 {
                &[30, 60, 200, 255]
            } else {
                &[250, 200, 40, 255]
            });
        }
    }
    dl.images.insert(
        ImageKey(1),
        Arc::new(ImageData {
            width: 4,
            height: 4,
            rgba,
        }),
    );
    for (i, rendering) in [ImageRendering::Pixelated, ImageRendering::Smooth]
        .into_iter()
        .enumerate()
    {
        let r = Rect::new(10.0 + i as f32 * 70.0, 70.0, 60.0, 60.0);
        dl.push(DisplayItem::Image {
            rect: r,
            clip: r,
            radii: CornerRadii::uniform(if i == 1 { 30.0 } else { 0.0 }),
            image: ImageKey(1),
            rendering,
        });
    }
    // Nested rounded clips.
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(150.0, 70.0, 60.0, 60.0),
        radii: CornerRadii::uniform(16.0),
    });
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(170.0, 50.0, 60.0, 60.0),
        radii: CornerRadii::uniform(30.0),
    });
    dl.push(rect(
        Rect::new(140.0, 40.0, 100.0, 100.0),
        [60, 70, 170, 255],
    ));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    // Group opacity, blend, filters.
    dl.push(group(
        Rect::new(10.0, 140.0, 60.0, 50.0),
        0.6,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(10.0, 140.0, 40.0, 40.0), RED));
    dl.push(rect(Rect::new(30.0, 150.0, 40.0, 40.0), BLUE));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(rect(Rect::new(80.0, 140.0, 60.0, 50.0), [0, 180, 200, 255]));
    dl.push(group(
        Rect::new(90.0, 145.0, 40.0, 40.0),
        1.0,
        BlendMode::Multiply,
        vec![],
    ));
    dl.push(rrect(
        Rect::new(90.0, 145.0, 40.0, 40.0),
        CornerRadii::uniform(20.0),
        [255, 110, 60, 255],
    ));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(group(
        Rect::new(160.0, 145.0, 40.0, 40.0),
        1.0,
        BlendMode::Normal,
        vec![
            Filter::DropShadow {
                offset: Point::new(4.0, 4.0),
                blur: 2.0,
                color: Color::new(0.0, 0.0, 0.0, 0.7),
            },
            Filter::Blur(1.5),
        ],
    ));
    dl.push(rect(
        Rect::new(160.0, 145.0, 40.0, 40.0),
        [90, 50, 180, 255],
    ));
    dl.push(DisplayItem::PopStackingContext);
    // Exact 90° rotation with a rounded clip and text inside.
    dl.push(context(
        Rect::new(0.0, 0.0, 60.0, 40.0),
        Transform2D::new(0.0, 1.0, -1.0, 0.0, 290.0, 130.0),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 60.0, 40.0),
        radii: CornerRadii::uniform(10.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 60.0, 40.0), [230, 200, 0, 255]));
    dl.push(ahem("Rot", 4.0, 30.0, 16.0, [0, 0, 0, 255]));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    dl
}

#[test]
fn golden_composite_scene_at_2x() {
    let dl = composite_scene();
    check_golden(
        "composite_2x",
        &render(&dl, &scene_params(300.0, 200.0, 2.0), Arc::new(AhemFont)),
    );
}

/// Clip paths (a triangle, an even-odd star, a circle around a gradient, a
/// rectangle), an isolated context with a `multiply` child, and a sticky
/// header, scrolled so the header sticks.
fn clip_path_scene() -> DisplayList {
    use ferrite_paint::display_list::{ClipPath, FillRule, PathVerb, StickyFrame};
    let mut dl = list(300.0, 400.0);
    let path = |verbs: Vec<PathVerb>, rule: FillRule, bounds: Rect| {
        DisplayItem::PushClipPath(ClipPath {
            verbs,
            fill_rule: rule,
            bounds,
        })
    };
    let p = Point::new;
    let polygon = |pts: &[(f32, f32)]| {
        let mut v: Vec<PathVerb> = pts
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| {
                if i == 0 {
                    PathVerb::MoveTo(p(x, y))
                } else {
                    PathVerb::LineTo(p(x, y))
                }
            })
            .collect();
        v.push(PathVerb::Close);
        v
    };
    // Scrolled by 100: the scene starts at y = 100.
    let top = 100.0;
    dl.push(rect(
        Rect::new(0.0, 0.0, 300.0, 400.0),
        [236, 240, 244, 255],
    ));
    // Triangle over two stripes.
    dl.push(path(
        polygon(&[
            (60.0, top + 30.0),
            (110.0, top + 120.0),
            (10.0, top + 120.0),
        ]),
        FillRule::NonZero,
        Rect::new(10.0, top + 30.0, 100.0, 90.0),
    ));
    dl.push(rect(Rect::new(0.0, top, 120.0, 80.0), [142, 78, 198, 255]));
    dl.push(rect(
        Rect::new(0.0, top + 80.0, 120.0, 60.0),
        [255, 197, 61, 255],
    ));
    dl.push(DisplayItem::PopClip);
    // A five-pointed star (pentagram order) with even-odd: a hollow center.
    let star = [
        (190.0, top + 30.0),
        (215.5, top + 115.0),
        (145.0, top + 62.0),
        (235.0, top + 62.0),
        (164.5, top + 115.0),
    ];
    for rule in [FillRule::EvenOdd, FillRule::NonZero] {
        // The non-zero copy below the even-odd one: filled center.
        let dy = if rule == FillRule::EvenOdd {
            0.0
        } else {
            100.0
        };
        let pts: Vec<(f32, f32)> = star.iter().map(|&(x, y)| (x, y + dy)).collect();
        dl.push(path(
            polygon(&pts),
            rule,
            Rect::new(145.0, top + 30.0 + dy, 90.0, 85.0),
        ));
        dl.push(rect(
            Rect::new(140.0, top + 25.0 + dy, 100.0, 95.0),
            [0, 144, 255, 255],
        ));
        dl.push(DisplayItem::PopClip);
    }
    // A circle around a linear gradient.
    let (cx, cy, r) = (60.0, top + 190.0, 40.0);
    let k = r * 0.552_284_8;
    dl.push(path(
        vec![
            PathVerb::MoveTo(p(cx + r, cy)),
            PathVerb::CubicTo(p(cx + r, cy + k), p(cx + k, cy + r), p(cx, cy + r)),
            PathVerb::CubicTo(p(cx - k, cy + r), p(cx - r, cy + k), p(cx - r, cy)),
            PathVerb::CubicTo(p(cx - r, cy - k), p(cx - k, cy - r), p(cx, cy - r)),
            PathVerb::CubicTo(p(cx + k, cy - r), p(cx + r, cy - k), p(cx + r, cy)),
            PathVerb::Close,
        ],
        FillRule::NonZero,
        Rect::new(cx - r, cy - r, 2.0 * r, 2.0 * r),
    ));
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(0.0, top + 140.0, 120.0, 100.0),
        radii: CornerRadii::ZERO,
        start: p(20.0, top + 150.0),
        end: p(100.0, top + 230.0),
        stops: stops(&[(0.0, [229, 72, 77, 255]), (1.0, [70, 167, 88, 255])]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::PopClip);
    // Isolation: the multiply child blends with the white square inside
    // the isolated context only; the blue backdrop shows through unmixed.
    dl.push(rect(
        Rect::new(150.0, top + 230.0, 140.0, 60.0),
        [0, 144, 255, 255],
    ));
    dl.push(DisplayItem::PushStackingContext(
        ferrite_paint::StackingContext {
            bounds: Rect::new(160.0, top + 240.0, 120.0, 40.0),
            transform: Transform2D::IDENTITY,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 31,
            fixed: false,
            isolate: true,
        },
    ));
    dl.push(rect(
        Rect::new(160.0, top + 240.0, 60.0, 40.0),
        [255, 255, 255, 255],
    ));
    dl.push(group(
        Rect::new(170.0, top + 245.0, 100.0, 30.0),
        1.0,
        BlendMode::Multiply,
        vec![],
    ));
    dl.push(rect(
        Rect::new(170.0, top + 245.0, 100.0, 30.0),
        [229, 72, 77, 255],
    ));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopStackingContext);
    // A sticky header laid out at y 40 (`top: 6px`), stuck at the top of
    // the viewport (y = 106) once scrolled by 100.
    let header = Rect::new(10.0, 40.0, 280.0, 24.0);
    dl.push(DisplayItem::PushStickyFrame(StickyFrame {
        id: 32,
        scroll: None,
        scrollport: None,
        sticky_rect: header,
        containing_rect: Rect::new(0.0, 0.0, 300.0, 400.0),
        insets: [Some(6.0), None, None, None],
    }));
    dl.push(rect(header, [29, 43, 68, 255]));
    dl.push(ahem("STICKY", 20.0, 58.0, 12.0, [255, 255, 255, 255]));
    dl.push(DisplayItem::PopStickyFrame);
    dl
}

#[test]
fn golden_clip_paths_sticky_and_isolation() {
    let dl = clip_path_scene();
    let params = FrameParams {
        viewport: Rect::new(0.0, 100.0, 300.0, 300.0),
        ..scene_params(300.0, 300.0, 1.0)
    };
    let img = render(&dl, &params, Arc::new(AhemFont));
    // The header stuck 6px below the viewport's top; the isolated
    // multiply did not darken the blue backdrop.
    let at = |x: u32, y: u32| img.pixel(x, y);
    assert_eq!(at(150, 10), Some([29, 43, 68, 255]));
    assert_eq!(at(250, 260), Some([229, 72, 77, 255]));
    check_golden("clip_paths_sticky_isolation", &img);
}

/// `background-clip: text` (CSS Backgrounds 4 §2.1): a gradient clipped to
/// a line of text (and a run at a fractional position), a scaled context
/// (glyph coverage at the device scale) and a text clip nested in a
/// rounded clip around an image, at 2x.
fn text_clip_scene() -> DisplayList {
    let mut dl = list(300.0, 160.0);
    let runs = |items: Vec<DisplayItem>| -> Vec<ferrite_paint::GlyphRun> {
        items
            .into_iter()
            .filter_map(|i| match i {
                DisplayItem::Text(r) => Some(r),
                _ => None,
            })
            .collect()
    };
    dl.push(DisplayItem::PushTextClip {
        runs: runs(vec![
            ahem("Ferrite É p", 10.0, 36.0, 24.0, [0, 0, 0, 0]),
            ahem("XX", 10.5, 60.25, 10.0, [0, 0, 0, 255]),
        ]),
        bounds: Rect::new(10.0, 10.0, 270.0, 52.0),
    });
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(10.0, 10.0, 270.0, 52.0),
        radii: CornerRadii::ZERO,
        start: Point::new(10.0, 10.0),
        end: Point::new(280.0, 62.0),
        stops: stops(&[
            (0.0, [229, 72, 77, 255]),
            (0.5, [255, 197, 61, 255]),
            (1.0, [0, 144, 255, 255]),
        ]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::PopClip);
    dl.push(context(
        Rect::new(0.0, 0.0, 100.0, 40.0),
        Transform2D::scaling(1.5, 1.5).then(&Transform2D::translation(10.0, 80.0)),
        1.0,
        BlendMode::Normal,
        Vec::new(),
    ));
    dl.push(DisplayItem::PushTextClip {
        runs: runs(vec![ahem("XpX", 0.0, 16.0, 20.0, [0, 0, 0, 255])]),
        bounds: Rect::new(0.0, 0.0, 60.0, 30.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 60.0, 30.0), [70, 167, 88, 255]));
    dl.push(rect(Rect::new(0.0, 8.0, 60.0, 4.0), [255, 255, 255, 255]));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    let mut rgba = Vec::new();
    for y in 0..4u32 {
        for x in 0..4u32 {
            rgba.extend_from_slice(if (x + y) % 2 == 0 {
                &[30, 60, 200, 255]
            } else {
                &[250, 200, 40, 255]
            });
        }
    }
    dl.images.insert(
        ImageKey(1),
        Arc::new(ImageData {
            width: 4,
            height: 4,
            rgba,
        }),
    );
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(150.0, 80.0, 120.0, 70.0),
        radii: CornerRadii::uniform(16.0),
    });
    dl.push(DisplayItem::PushTextClip {
        runs: runs(vec![
            ahem("XXXX", 150.0, 112.0, 30.0, [0, 0, 0, 255]),
            ahem("ÉÉÉ", 155.0, 150.0, 30.0, [0, 0, 0, 255]),
        ]),
        bounds: Rect::new(150.0, 80.0, 120.0, 70.0),
    });
    dl.push(DisplayItem::Image {
        rect: Rect::new(150.0, 80.0, 120.0, 70.0),
        clip: Rect::new(150.0, 80.0, 120.0, 70.0),
        radii: CornerRadii::ZERO,
        image: ImageKey(1),
        rendering: ImageRendering::Pixelated,
    });
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    dl
}

#[test]
fn golden_text_clips_at_2x() {
    let dl = text_clip_scene();
    let img = render(&dl, &scene_params(300.0, 160.0, 2.0), Arc::new(AhemFont));
    // Inside the first glyph (`F`, 10..34 × 16.8..40.8 CSS px): the
    // gradient; in the space after "Ferrite" (178..202): the clear color.
    assert_ne!(img.pixel(40, 60), Some([250, 250, 250, 255]));
    assert_eq!(img.pixel(380, 50), Some([250, 250, 250, 255]));
    check_golden("text_clips", &img);
}
