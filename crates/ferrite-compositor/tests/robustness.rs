//! Hostile input: non-finite and huge geometry, absurd parameters,
//! enormous viewports, unbalanced and deeply nested structure. Nothing may
//! panic, allocate without bound or take unreasonably long. Also checks
//! determinism.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrite_compositor::software::{
    MAX_SURFACE_EDGE, MAX_SURFACE_PIXELS, SoftwareCompositor, render, render_pixmap,
};
use ferrite_compositor::{Compositor, FrameParams, RasterLayer};
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, StackingContext,
};

const BAD: [f32; 7] = [
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    1e30,
    -1e30,
    1e9,
    -0.0,
];

fn hostile_rects() -> Vec<Rect> {
    let mut v = vec![
        Rect::new(0.0, 0.0, 0.0, 0.0),
        Rect::new(10.0, 10.0, -5.0, 20.0),
        Rect::new(-1e9, -1e9, 2e9, 2e9),
        Rect::new(0.0, 0.0, 1e30, 1e30),
        Rect::new(0.25, 0.25, 0.01, 0.01),
    ];
    for b in BAD {
        v.push(Rect::new(b, 0.0, 10.0, 10.0));
        v.push(Rect::new(0.0, 0.0, b, 10.0));
        v.push(Rect::new(b, b, b, b));
    }
    v
}

fn hostile_radii() -> Vec<CornerRadii> {
    let mut v = vec![
        CornerRadii::ZERO,
        CornerRadii::uniform(1e9),
        CornerRadii::uniform(-5.0),
    ];
    for b in BAD {
        v.push(CornerRadii::uniform(b));
        v.push(CornerRadii {
            top_left: Size::new(b, 3.0),
            ..CornerRadii::uniform(4.0)
        });
    }
    v
}

fn hostile_colors() -> Vec<Color> {
    vec![
        Color::new(f32::NAN, 0.0, 0.0, 1.0),
        Color::new(2.0, -1.0, 0.5, f32::INFINITY),
        Color::new(0.5, 0.5, 0.5, f32::NAN),
        Color::BLACK,
    ]
}

fn hostile_list() -> DisplayList {
    let mut dl = list(64.0, 64.0);
    let rects = hostile_rects();
    let radii = hostile_radii();
    let colors = hostile_colors();
    for (i, r) in rects.iter().enumerate() {
        let rad = radii[i % radii.len()];
        let col = colors[i % colors.len()];
        dl.push(DisplayItem::Rect {
            rect: *r,
            radii: rad,
            color: col,
        });
        let side = |w: f32, style| BorderSide {
            width: w,
            color: col,
            style,
        };
        let styles = [
            BorderStyle::Solid,
            BorderStyle::Dashed,
            BorderStyle::Dotted,
            BorderStyle::Double,
            BorderStyle::Groove,
            BorderStyle::Inset,
        ];
        let st = styles[i % styles.len()];
        let w = [1.0, f32::NAN, 1e9, -3.0, 0.1, 50.0][i % 6];
        dl.push(DisplayItem::Border(Border {
            rect: *r,
            radii: rad,
            top: side(w, st),
            right: side(2.0, st),
            bottom: side(w, BorderStyle::Dotted),
            left: side(3.0, BorderStyle::Dashed),
        }));
        let stops = vec![
            GradientStop {
                offset: f32::NAN,
                color: col,
            },
            GradientStop {
                offset: -1e30,
                color: Color::WHITE,
            },
            GradientStop {
                offset: 0.5,
                color: Color::BLACK,
            },
            GradientStop {
                offset: 0.2,
                color: col,
            },
        ];
        let ext = if i % 2 == 0 {
            ExtendMode::Clamp
        } else {
            ExtendMode::Repeat
        };
        dl.push(DisplayItem::LinearGradient(LinearGradient {
            rect: *r,
            radii: rad,
            start: Point::new(BAD[i % BAD.len()], 0.0),
            end: Point::new(10.0, BAD[(i + 1) % BAD.len()]),
            stops: stops.clone(),
            extend: ext,
        }));
        dl.push(DisplayItem::RadialGradient(RadialGradient {
            rect: *r,
            radii: rad,
            center: Point::new(5.0, BAD[i % BAD.len()]),
            radius_x: BAD[(i + 2) % BAD.len()],
            radius_y: 1e-30,
            stops: stops.clone(),
            extend: ext,
        }));
        dl.push(DisplayItem::ConicGradient(ConicGradient {
            rect: *r,
            radii: rad,
            center: Point::new(BAD[i % BAD.len()], 5.0),
            angle: BAD[(i + 3) % BAD.len()],
            stops,
            extend: ext,
        }));
        dl.push(DisplayItem::BoxShadow(BoxShadow {
            rect: *r,
            radii: rad,
            offset: Point::new(BAD[i % BAD.len()], 1e9),
            blur_radius: [1e9, f32::NAN, 1e30, 3.0, -4.0][i % 5],
            spread: [1e9, -1e9, f32::NAN, 2.0][i % 4],
            color: col,
            inset: i % 2 == 0,
        }));
        dl.push(DisplayItem::Text(GlyphRun {
            font: AHEM_FONT_ID,
            size: [f32::NAN, 1e9, 0.0, -3.0, 12.0, 1e-30][i % 6],
            color: col,
            glyphs: vec![
                Glyph {
                    id: GlyphId(u32::MAX),
                    origin: Point::new(BAD[i % BAD.len()], 10.0),
                },
                Glyph {
                    id: GlyphId('X' as u32),
                    origin: Point::new(5.0, 20.0),
                },
            ],
            bounds: *r,
            is_color: i % 3 == 0,
        }));
        dl.push(DisplayItem::Image {
            rect: *r,
            clip: rects[(i + 1) % rects.len()],
            radii: rad,
            image: ImageKey((i % 3) as u64),
            rendering: ImageRendering::Smooth,
        });
        dl.push(DisplayItem::PushClip {
            rect: *r,
            radii: rad,
        });
        dl.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: *r,
            transform: Transform2D::new(
                BAD[i % BAD.len()],
                0.0,
                0.0,
                1.0,
                0.0,
                BAD[(i + 4) % BAD.len()],
            ),
            opacity: [f32::NAN, 0.5, -1.0, 2.0][i % 4],
            blend_mode: BlendMode::Difference,
            filters: vec![
                Filter::Blur(BAD[i % BAD.len()]),
                Filter::DropShadow {
                    offset: Point::new(1e9, f32::NAN),
                    blur: 1e9,
                    color: col,
                },
                Filter::HueRotate(f32::INFINITY),
                Filter::Contrast(1e30),
            ],
            id: i as u64,
            fixed: false,
            isolate: false,
        }));
        dl.push(rect(Rect::new(0.0, 0.0, 30.0, 30.0), RED));
    }
    // Leave everything unbalanced, then add extra pops.
    for _ in 0..5 {
        dl.push(DisplayItem::PopClip);
        dl.push(DisplayItem::PopStackingContext);
        dl.push(DisplayItem::PopScrollFrame);
    }
    dl.images.insert(
        ImageKey(0),
        Arc::new(ImageData {
            width: 3,
            height: 3,
            rgba: vec![1, 2, 3],
        }),
    );
    dl.images.insert(
        ImageKey(1),
        Arc::new(ImageData {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 128],
        }),
    );
    dl
}

#[test]
fn hostile_display_list_renders_without_panicking() {
    let dl = hostile_list();
    let start = Instant::now();
    for scale in [1.0, 2.0, f32::NAN, 0.0, -1.0, 1e9] {
        let p = FrameParams {
            viewport: Rect::new(0.0, 0.0, 64.0, 64.0),
            scale,
            clear_color: Color::WHITE,
        };
        let img = render(&dl, &p, Arc::new(AhemFont));
        assert!(img.width >= 1 && img.height >= 1);
        assert!(u64::from(img.width) * u64::from(img.height) <= MAX_SURFACE_PIXELS);
    }
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn enormous_and_invalid_viewports_are_capped() {
    let mut dl = list(10.0, 10.0);
    dl.push(rect(Rect::new(0.0, 0.0, 1e9, 1e9), RED));
    for vp in [
        Rect::new(0.0, 0.0, 1e9, 1e9),
        Rect::new(0.0, 0.0, 100_000.0, 10.0),
        Rect::new(f32::NAN, 0.0, 10.0, 10.0),
        Rect::new(0.0, 0.0, -10.0, 10.0),
        Rect::new(1e30, 1e30, 10.0, 10.0),
    ] {
        let p = FrameParams {
            viewport: vp,
            scale: 1.0,
            clear_color: Color::WHITE,
        };
        let pm = render_pixmap(&dl, &p, Arc::new(AhemFont)).expect("pixmap");
        assert!(pm.width() <= MAX_SURFACE_EDGE && pm.height() <= MAX_SURFACE_EDGE);
        assert!(u64::from(pm.width()) * u64::from(pm.height()) <= MAX_SURFACE_PIXELS);
    }
    // A capped frame still renders its content (at a reduced scale).
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 100_000.0, 10.0),
        scale: 1.0,
        clear_color: Color::WHITE,
    };
    let img = render(&dl, &p, Arc::new(AhemFont));
    assert_eq!(img.pixel(0, 0), Some(RED));
}

#[test]
fn unbalanced_calls_on_the_compositor_are_tolerated() {
    let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
    // Before any frame: drawing is a harmless no-op.
    c.fill_rect(
        Rect::new(0.0, 0.0, 5.0, 5.0),
        &CornerRadii::ZERO,
        Color::BLACK,
    );
    c.pop_clip();
    c.pop_group();
    c.pop_transform();
    c.begin_frame(&params(20.0, 20.0));
    c.pop_clip();
    c.pop_group();
    c.pop_transform();
    c.pop_transform();
    c.push_group(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        0.5,
        BlendMode::Multiply,
        &[],
    );
    c.push_clip(Rect::new(0.0, 0.0, 10.0, 10.0), &CornerRadii::uniform(3.0));
    c.push_transform(&Transform2D::scaling(2.0, 2.0));
    c.fill_rect(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        &CornerRadii::ZERO,
        Color::BLACK,
    );
    // Pops in the wrong order.
    c.pop_group();
    c.pop_clip();
    c.pop_clip();
    c.draw_layer(
        1,
        &RasterLayer {
            width: 5,
            height: 5,
            pixels: Arc::new(vec![0; 7]),
            scale: 1.0,
            content_hash: 0,
        },
        Rect::new(0.0, 0.0, 5.0, 5.0),
        1.0,
    );
    c.end_frame();
    assert!(c.pixmap().is_some());
    // The next frame starts clean.
    c.begin_frame(&params(20.0, 20.0));
    c.fill_rect(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        &CornerRadii::ZERO,
        Color::BLACK,
    );
    c.end_frame();
    let img = ferrite_compositor::software::Rgba8Image::from_pixmap(c.pixmap().expect("pixmap"));
    assert_eq!(img.pixel(19, 19), Some(BLACK));
}

#[test]
fn deep_nesting_is_bounded() {
    let mut dl = list(64.0, 64.0);
    for i in 0..3000 {
        if i % 3 == 0 {
            dl.push(group(
                Rect::new(0.0, 0.0, 64.0, 64.0),
                0.99,
                BlendMode::Normal,
                vec![],
            ));
        } else {
            dl.push(DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 64.0 - (i % 7) as f32, 64.0),
                radii: CornerRadii::uniform(8.0),
            });
        }
        dl.push(rect(Rect::new(0.0, 0.0, 64.0, 64.0), [10, 20, 30, 255]));
    }
    let start = Instant::now();
    let img = draw(&dl);
    assert!(start.elapsed() < Duration::from_secs(60));
    assert!(img.pixel(32, 32).is_some());
}

#[test]
fn huge_blur_radius_is_bounded() {
    let mut dl = list(64.0, 64.0);
    dl.push(DisplayItem::BoxShadow(BoxShadow {
        rect: Rect::new(10.0, 10.0, 20.0, 20.0),
        radii: CornerRadii::ZERO,
        offset: Point::ZERO,
        blur_radius: 1e12,
        spread: 0.0,
        color: Color::BLACK,
        inset: false,
    }));
    dl.push(group(
        Rect::new(0.0, 0.0, 64.0, 64.0),
        1.0,
        BlendMode::Normal,
        vec![Filter::Blur(1e12)],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 10.0, 10.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    let start = Instant::now();
    draw(&dl);
    assert!(start.elapsed() < Duration::from_secs(60));
}

#[test]
fn long_dashed_border_and_long_glyph_runs_are_bounded() {
    let mut dl = list(64.0, 64.0);
    dl.push(border(
        Rect::new(0.0, 0.0, 1e7, 1e7),
        CornerRadii::uniform(1e5),
        [side(0.5, BLACK, BorderStyle::Dotted); 4],
    ));
    dl.push(border(
        Rect::new(0.0, 0.0, 1e7, 40.0),
        CornerRadii::ZERO,
        [side(1.0, BLACK, BorderStyle::Dashed); 4],
    ));
    let glyphs: Vec<Glyph> = (0..200_000)
        .map(|i| Glyph {
            id: GlyphId('X' as u32),
            origin: Point::new(i as f32 * 10.0, 50.0),
        })
        .collect();
    dl.push(DisplayItem::Text(GlyphRun {
        font: AHEM_FONT_ID,
        size: 10.0,
        color: Color::BLACK,
        glyphs,
        bounds: Rect::new(0.0, 40.0, 2e6, 20.0),
        is_color: false,
    }));
    let start = Instant::now();
    let img = draw(&dl);
    assert!(start.elapsed() < Duration::from_secs(60));
    assert!(is_ink(px(&img, 5, 48)));
}

#[test]
fn rendering_is_deterministic() {
    let dl = hostile_list();
    let p = params(64.0, 64.0);
    let a = render(&dl, &p, Arc::new(AhemFont));
    let b = render(&dl, &p, Arc::new(AhemFont));
    assert_eq!(a, b);
}

/// The software compositor declaring only `caps` (the driver's fallback
/// path), checking it is never asked for what it lacks.
struct Caps(SoftwareCompositor, ferrite_compositor::Capabilities);

impl Compositor for Caps {
    fn capabilities(&self) -> ferrite_compositor::Capabilities {
        self.1
    }
    fn begin_frame(&mut self, p: &FrameParams) {
        self.0.begin_frame(p)
    }
    fn end_frame(&mut self) {
        self.0.end_frame()
    }
    fn fill_rect(&mut self, r: Rect, radii: &CornerRadii, c: Color) {
        self.0.fill_rect(r, radii, c)
    }
    fn draw_border(&mut self, b: &Border) {
        self.0.draw_border(b)
    }
    fn draw_linear_gradient(&mut self, g: &LinearGradient) {
        self.0.draw_linear_gradient(g)
    }
    fn draw_radial_gradient(&mut self, g: &RadialGradient) {
        self.0.draw_radial_gradient(g)
    }
    fn draw_conic_gradient(&mut self, g: &ConicGradient) {
        self.0.draw_conic_gradient(g)
    }
    fn draw_box_shadow(&mut self, s: &BoxShadow) {
        self.0.draw_box_shadow(s)
    }
    fn draw_glyphs(&mut self, r: &GlyphRun) {
        self.0.draw_glyphs(r)
    }
    fn draw_image(
        &mut self,
        k: ImageKey,
        i: &Arc<ImageData>,
        r: Rect,
        c: Rect,
        radii: &CornerRadii,
        re: ImageRendering,
    ) {
        self.0.draw_image(k, i, r, c, radii, re)
    }
    fn push_clip(&mut self, r: Rect, radii: &CornerRadii) {
        assert!(
            radii.is_zero() || self.1.rounded_clips,
            "rounded clip on a backend without them"
        );
        self.0.push_clip(r, radii)
    }
    fn push_clip_path(&mut self, path: &ferrite_paint::display_list::ClipPath) {
        assert!(self.1.path_clips, "clip path on a backend without them");
        self.0.push_clip_path(path)
    }
    fn push_text_clip(&mut self, runs: &[GlyphRun], bounds: Rect) {
        assert!(self.1.text_clips, "text clip on a backend without them");
        self.0.push_text_clip(runs, bounds)
    }
    fn pop_clip(&mut self) {
        self.0.pop_clip()
    }
    fn push_transform(&mut self, t: &Transform2D) {
        self.0.push_transform(t)
    }
    fn pop_transform(&mut self) {
        self.0.pop_transform()
    }
    fn push_group(&mut self, b: Rect, o: f32, bl: BlendMode, f: &[Filter]) {
        self.0.push_group(b, o, bl, f)
    }
    fn pop_group(&mut self) {
        self.0.pop_group()
    }
    fn draw_layer(&mut self, id: u64, l: &RasterLayer, d: Rect, o: f32) {
        self.0.draw_layer(id, l, d, o)
    }
}

/// Clip paths and sticky frames with hostile geometry, absurd sizes and
/// unbalanced or deep nesting: rendered natively and through the driver's
/// fallback path (a backend without path clips, rounded clips or groups).
#[test]
fn hostile_clip_paths_and_sticky_frames() {
    use ferrite_compositor::software::SoftwareRasterizer;
    use ferrite_compositor::{Capabilities, Driver};
    use ferrite_paint::ScrollId;
    use ferrite_paint::display_list::{ClipPath, FillRule, PathVerb, StickyFrame};
    use std::collections::HashMap;

    let mut dl = list(64.0, 64.0);
    let p = Point::new;
    let mut paths: Vec<Vec<PathVerb>> = vec![
        vec![],
        vec![PathVerb::Close, PathVerb::Close],
        vec![PathVerb::MoveTo(p(1.0, 1.0))],
        vec![
            PathVerb::LineTo(p(30.0, 0.0)),
            PathVerb::LineTo(p(0.0, 30.0)),
        ],
        // Spikes far outside the surface (beyond the rasterizer's
        // fixed-point range).
        vec![
            PathVerb::MoveTo(p(-1e30, -1e30)),
            PathVerb::CubicTo(p(1e30, 0.0), p(0.0, 1e30), p(32.0, 32.0)),
            PathVerb::QuadTo(p(1e9, -1e9), p(0.0, 64.0)),
        ],
    ];
    for &bad in &BAD {
        paths.push(vec![
            PathVerb::MoveTo(p(0.0, 0.0)),
            PathVerb::LineTo(p(bad, 10.0)),
            PathVerb::LineTo(p(10.0, bad)),
        ]);
    }
    for (n, verbs) in paths.into_iter().enumerate() {
        for &bounds in &hostile_rects() {
            dl.push(DisplayItem::PushClipPath(ClipPath {
                verbs: verbs.clone(),
                fill_rule: if n % 2 == 0 {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                },
                bounds,
            }));
            dl.push(rect(Rect::new(0.0, 0.0, 64.0, 64.0), RED));
            dl.push(DisplayItem::PopClip);
        }
    }
    // Far more segments than any shape has (clipped to its bounds instead).
    dl.push(DisplayItem::PushClipPath(ClipPath {
        verbs: (0..200_000)
            .map(|i| PathVerb::LineTo(p((i % 64) as f32, (i % 61) as f32)))
            .collect(),
        fill_rule: FillRule::EvenOdd,
        bounds: Rect::new(0.0, 0.0, 64.0, 64.0),
    }));
    dl.push(rect(Rect::new(0.0, 0.0, 64.0, 64.0), RED));
    dl.push(DisplayItem::PopClip);
    for &r in &hostile_rects() {
        for &bad in &BAD {
            dl.push(DisplayItem::PushStickyFrame(StickyFrame {
                id: 1,
                scroll: if bad.is_nan() {
                    Some(ScrollId(9))
                } else {
                    None
                },
                scrollport: Some(r),
                sticky_rect: r,
                containing_rect: Rect::new(bad, 0.0, 64.0, bad),
                insets: [Some(bad), Some(0.0), Some(bad), None],
            }));
            dl.push(rect(Rect::new(0.0, 0.0, 8.0, 8.0), BLUE));
        }
    }
    // Deeply nested sticky frames and clip paths, never closed.
    for i in 0..5000u64 {
        if i % 2 == 0 {
            dl.push(DisplayItem::PushStickyFrame(StickyFrame {
                id: i,
                scroll: None,
                scrollport: None,
                sticky_rect: Rect::new(0.0, 10.0, 10.0, 10.0),
                containing_rect: Rect::new(0.0, 0.0, 64.0, 1e6),
                insets: [Some(1.0), None, None, None],
            }));
        } else {
            dl.push(DisplayItem::PushClipPath(ClipPath {
                verbs: vec![
                    PathVerb::MoveTo(p(0.0, 0.0)),
                    PathVerb::LineTo(p(64.0, 0.0)),
                    PathVerb::LineTo(p(0.0, 64.0)),
                ],
                fill_rule: FillRule::NonZero,
                bounds: Rect::new(0.0, 0.0, 64.0, 64.0),
            }));
        }
        dl.push(rect(Rect::new(0.0, 0.0, 4.0, 4.0), GREEN));
    }
    dl.push(DisplayItem::PopStickyFrame);
    dl.push(DisplayItem::PopClip);
    let start = Instant::now();
    let img = draw(&dl);
    assert!(img.pixel(32, 32).is_some());
    let caps = Capabilities {
        scale_transforms: true,
        ..Capabilities::NONE
    };
    let mut backend = Caps(SoftwareCompositor::new(Arc::new(AhemFont)), caps);
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    let mut offsets = HashMap::new();
    offsets.insert(ScrollId(9), Point::new(f32::NAN, 1e30));
    for y in [0.0, 500.0, 1e9] {
        let p = FrameParams {
            viewport: Rect::new(0.0, y, 64.0, 64.0),
            ..params(64.0, 64.0)
        };
        Driver::new().composite(&dl, &p, &offsets, &mut backend, &mut raster);
    }
    assert!(start.elapsed() < Duration::from_secs(60));
}

/// Text clips (`background-clip: text`) with hostile glyph runs and bounds,
/// huge runs and unbalanced, deep nesting: rendered natively and through
/// the driver's fallback path (a backend without text clips).
#[test]
fn hostile_text_clips() {
    use ferrite_compositor::software::SoftwareRasterizer;
    use ferrite_compositor::{Capabilities, Driver};
    use std::collections::HashMap;

    let run = |origin: Point, size: f32, n: usize| GlyphRun {
        font: AHEM_FONT_ID,
        size,
        color: Color::BLACK,
        glyphs: (0..n)
            .map(|i| Glyph {
                id: GlyphId(u32::from(b'X') + (i % 3) as u32),
                origin: Point::new(origin.x + i as f32 * size, origin.y),
            })
            .collect(),
        bounds: Rect::new(origin.x, origin.y - size, n as f32 * size, 2.0 * size),
        is_color: n.is_multiple_of(2),
    };
    let mut dl = list(64.0, 64.0);
    for &bounds in &hostile_rects() {
        for &bad in &BAD {
            dl.push(DisplayItem::PushTextClip {
                runs: vec![
                    run(Point::new(bad, 20.0), 10.0, 3),
                    run(Point::new(0.0, 40.0), bad, 2),
                    run(Point::new(4.0, bad), 16.0, 1),
                ],
                bounds,
            });
            dl.push(rect(Rect::new(0.0, 0.0, 64.0, 64.0), RED));
            dl.push(DisplayItem::PopClip);
        }
    }
    // Far more glyphs than fit, and a glyph run far larger than the surface.
    dl.push(DisplayItem::PushTextClip {
        runs: vec![
            run(Point::new(0.0, 8.0), 1.0, 200_000),
            run(Point::ZERO, 1e6, 2),
        ],
        bounds: Rect::new(0.0, 0.0, 64.0, 64.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 64.0, 64.0), BLUE));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    // Deeply nested text clips, never closed.
    for i in 0..2000 {
        dl.push(DisplayItem::PushTextClip {
            runs: vec![run(Point::new(0.0, 48.0), 40.0 + (i % 7) as f32, 2)],
            bounds: Rect::new(0.0, 0.0, 64.0, 64.0),
        });
        dl.push(rect(Rect::new(0.0, 0.0, 4.0, 4.0), GREEN));
    }
    let start = Instant::now();
    let img = draw(&dl);
    assert!(img.pixel(32, 32).is_some());
    let caps = Capabilities {
        scale_transforms: true,
        ..Capabilities::NONE
    };
    for caps in [caps, Capabilities::ALL] {
        let mut backend = Caps(SoftwareCompositor::new(Arc::new(AhemFont)), caps);
        let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
        for y in [0.0, 500.0, 1e9] {
            let p = FrameParams {
                viewport: Rect::new(0.0, y, 64.0, 64.0),
                ..params(64.0, 64.0)
            };
            Driver::new().composite(&dl, &p, &HashMap::new(), &mut backend, &mut raster);
        }
    }
    assert!(start.elapsed() < Duration::from_secs(60));
}
