//! The Milestone 3 display-list items in the software backend and through
//! the driver's fallback path: clip paths (CSS Masking 1 §5), text clips
//! (`background-clip: text`, CSS Backgrounds 4 §2.1), sticky frames (CSS
//! Position 3 §3.4) and isolation (CSS Compositing 1 §3.4).

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::*;
use ferrite_compositor::software::{
    Rgba8Image, SoftwareCompositor, SoftwareRasterizer, diff_images,
};
use ferrite_compositor::{Capabilities, Compositor, Driver, FrameParams, RasterLayer};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::display_list::{ClipPath, FillRule, PathVerb, StickyFrame};
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, DisplayItem, DisplayList, Filter, GlyphRun,
    ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient, ScrollId, StackingContext,
};

/// The software compositor declaring only `caps`: what it lacks goes
/// through the driver's fallback layers (the GPUI path).
struct Limited(SoftwareCompositor, Capabilities);

impl Compositor for Limited {
    fn capabilities(&self) -> Capabilities {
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
        assert!(radii.is_zero() || self.1.rounded_clips);
        self.0.push_clip(r, radii)
    }
    fn push_clip_path(&mut self, path: &ClipPath) {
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
    fn push_viewport_transform(&mut self, scroll: Point) {
        self.0.push_viewport_transform(scroll)
    }
    fn push_group(&mut self, b: Rect, o: f32, bl: BlendMode, f: &[Filter]) {
        assert!(bl == BlendMode::Normal || self.1.blend_modes);
        self.0.push_group(b, o, bl, f)
    }
    fn pop_group(&mut self) {
        self.0.pop_group()
    }
    fn draw_layer(&mut self, id: u64, l: &RasterLayer, d: Rect, o: f32) {
        self.0.draw_layer(id, l, d, o)
    }
}

/// Roughly what the GPUI backend declares.
const GPUI_LIKE: Capabilities = Capabilities {
    scale_transforms: true,
    per_side_solid_borders: true,
    pixelated_images: true,
    ..Capabilities::NONE
};

/// Composite `dl` through the driver onto a backend with `caps`.
fn via_driver(
    dl: &DisplayList,
    p: &FrameParams,
    offsets: &HashMap<ScrollId, Point>,
    caps: Capabilities,
) -> Rgba8Image {
    let mut backend = Limited(SoftwareCompositor::new(Arc::new(AhemFont)), caps);
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    Driver::new().composite(dl, p, offsets, &mut backend, &mut raster);
    backend
        .0
        .pixmap()
        .map(Rgba8Image::from_pixmap)
        .unwrap_or_else(|| Rgba8Image::new(1, 1))
}

fn path(verbs: Vec<PathVerb>, rule: FillRule) -> DisplayItem {
    let mut min = Point::new(f32::INFINITY, f32::INFINITY);
    let mut max = Point::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
    for v in &verbs {
        let pts: Vec<Point> = match *v {
            PathVerb::MoveTo(a) | PathVerb::LineTo(a) => vec![a],
            PathVerb::QuadTo(a, b) => vec![a, b],
            PathVerb::CubicTo(a, b, c) => vec![a, b, c],
            PathVerb::Close => vec![],
        };
        for q in pts {
            min = Point::new(min.x.min(q.x), min.y.min(q.y));
            max = Point::new(max.x.max(q.x), max.y.max(q.y));
        }
    }
    DisplayItem::PushClipPath(ClipPath {
        verbs,
        fill_rule: rule,
        bounds: Rect::from_points(min, max),
    })
}

fn polygon(points: &[(f32, f32)], rule: FillRule) -> DisplayItem {
    let mut verbs: Vec<PathVerb> = points
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| {
            if i == 0 {
                PathVerb::MoveTo(Point::new(x, y))
            } else {
                PathVerb::LineTo(Point::new(x, y))
            }
        })
        .collect();
    verbs.push(PathVerb::Close);
    path(verbs, rule)
}

/// `polygon(40px 0, 80px 80px, 0 80px)`: a triangle.
fn triangle(rule: FillRule) -> DisplayItem {
    polygon(&[(40.0, 0.0), (80.0, 80.0), (0.0, 80.0)], rule)
}

/// Two overlapping squares in one path, both clockwise: the overlap has
/// winding number 2 (inside for nonzero, outside for evenodd).
fn two_squares(rule: FillRule) -> DisplayItem {
    let sq = |x: f32, y: f32| {
        vec![
            PathVerb::MoveTo(Point::new(x, y)),
            PathVerb::LineTo(Point::new(x + 40.0, y)),
            PathVerb::LineTo(Point::new(x + 40.0, y + 40.0)),
            PathVerb::LineTo(Point::new(x, y + 40.0)),
            PathVerb::Close,
        ]
    };
    let mut verbs = sq(0.0, 0.0);
    verbs.extend(sq(20.0, 20.0));
    path(verbs, rule)
}

/// A circle as four cubic arcs (`circle(r at cx cy)`).
fn circle(cx: f32, cy: f32, r: f32) -> DisplayItem {
    let k = r * 0.552_284_8;
    let p = Point::new;
    path(
        vec![
            PathVerb::MoveTo(p(cx + r, cy)),
            PathVerb::CubicTo(p(cx + r, cy + k), p(cx + k, cy + r), p(cx, cy + r)),
            PathVerb::CubicTo(p(cx - k, cy + r), p(cx - r, cy + k), p(cx - r, cy)),
            PathVerb::CubicTo(p(cx - r, cy - k), p(cx - k, cy - r), p(cx, cy - r)),
            PathVerb::CubicTo(p(cx + k, cy - r), p(cx + r, cy - k), p(cx + r, cy)),
            PathVerb::Close,
        ],
        FillRule::NonZero,
    )
}

fn clipped(clip: DisplayItem, w: f32, h: f32) -> DisplayList {
    let mut dl = list(w, h);
    dl.push(clip);
    dl.push(rect(Rect::new(0.0, 0.0, w, h), RED));
    dl.push(DisplayItem::PopClip);
    dl
}

#[test]
fn clip_paths_clip_to_the_path() {
    let img = draw(&clipped(triangle(FillRule::NonZero), 80.0, 80.0));
    assert_px(&img, 40, 40, RED, 0);
    assert_px(&img, 40, 78, RED, 0);
    // Outside the slanted edges.
    assert_px(&img, 5, 5, WHITE, 0);
    assert_px(&img, 75, 30, WHITE, 0);
    // Anti-aliased along the slanted edge (x = 19.5..20 in row 40).
    let edge = px(&img, 19, 40);
    assert!(edge != RED && edge != WHITE, "{edge:?}");
}

#[test]
fn clip_paths_honour_the_fill_rule() {
    let nonzero = draw(&clipped(two_squares(FillRule::NonZero), 60.0, 60.0));
    let evenodd = draw(&clipped(two_squares(FillRule::EvenOdd), 60.0, 60.0));
    for img in [&nonzero, &evenodd] {
        assert_px(img, 10, 10, RED, 0);
        assert_px(img, 50, 50, RED, 0);
        assert_px(img, 50, 5, WHITE, 0);
    }
    assert_px(&nonzero, 30, 30, RED, 0);
    assert_px(&evenodd, 30, 30, WHITE, 0);
}

#[test]
fn clip_paths_combine_with_clips_and_transforms() {
    // A rectangular clip around the triangle: their intersection.
    let mut dl = list(80.0, 80.0);
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 40.0, 80.0, 40.0),
        radii: CornerRadii::ZERO,
    });
    dl.push(triangle(FillRule::NonZero));
    dl.push(rect(Rect::new(0.0, 0.0, 80.0, 80.0), RED));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    assert_px(&img, 40, 30, WHITE, 0);
    assert_px(&img, 40, 60, RED, 0);
    // Scaled by 2 in a stacking context: the path scales with its content.
    let mut dl = list(160.0, 160.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 80.0, 80.0),
        Transform2D::scaling(2.0, 2.0),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(triangle(FillRule::NonZero));
    dl.push(rect(Rect::new(0.0, 0.0, 80.0, 80.0), RED));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 80, 150, RED, 0);
    assert_px(&img, 20, 40, WHITE, 0);
    assert_px(&img, 150, 60, WHITE, 0);
}

/// Without `path_clips` the range is a fallback layer rasterized with the
/// path clip; rectangle and circle paths become ordinary clips. Both match
/// the software backend's own rendering.
#[test]
fn clip_path_fallbacks_match_native_rendering() {
    let mut dl = list(200.0, 100.0);
    dl.push(rect(
        Rect::new(0.0, 0.0, 200.0, 100.0),
        [240, 240, 200, 255],
    ));
    dl.push(triangle(FillRule::EvenOdd));
    dl.push(rect(Rect::new(0.0, 0.0, 80.0, 80.0), BLUE));
    dl.push(ahem("ab", 20.0, 70.0, 10.0, YELLOW));
    dl.push(DisplayItem::PopClip);
    // A circle around one fill (folded into a rounded rect without rounded
    // clips) and around two (a fallback layer).
    dl.push(circle(120.0, 30.0, 20.0));
    dl.push(rect(Rect::new(90.0, 0.0, 60.0, 60.0), GREEN));
    dl.push(DisplayItem::PopClip);
    dl.push(circle(170.0, 70.0, 20.0));
    dl.push(rect(Rect::new(140.0, 40.0, 60.0, 60.0), GREEN));
    dl.push(rect(Rect::new(170.0, 40.0, 30.0, 60.0), BLUE));
    dl.push(DisplayItem::PopClip);
    // A rectangle path: an ordinary (pixel-snapped) clip everywhere.
    dl.push(polygon(
        &[(90.0, 70.0), (130.0, 70.0), (130.0, 95.0), (90.0, 95.0)],
        FillRule::NonZero,
    ));
    dl.push(rect(Rect::new(80.0, 60.0, 60.0, 60.0), RED));
    dl.push(DisplayItem::PopClip);
    let p = params(200.0, 100.0);
    let native = draw(&dl);
    for caps in [GPUI_LIKE, Capabilities::ALL] {
        let layered = via_driver(&dl, &p, &HashMap::new(), caps);
        // The folded circle is a rounded rect, whose curve differs from the
        // path's by a fraction of a pixel's coverage.
        let d = diff_images(&native, &layered, 24);
        assert_eq!(d.differing_pixels, 0, "{caps:?}: {d:?}");
    }
    assert_px(&native, 110, 80, RED, 0);
    assert_px(&native, 135, 80, [240, 240, 200, 255], 0);
}

/// A text clip around the glyphs of `texts` (`ahem` items).
fn text_clip(texts: Vec<DisplayItem>, bounds: Rect) -> DisplayItem {
    let runs = texts
        .into_iter()
        .filter_map(|t| match t {
            DisplayItem::Text(run) => Some(run),
            _ => None,
        })
        .collect();
    DisplayItem::PushTextClip { runs, bounds }
}

/// `background-clip: text` (CSS Backgrounds 4 §2.1): a fill inside a text
/// clip covers exactly the glyphs (Ahem glyphs are em squares, `p` only its
/// descender) within the clip's bounds; "the text color has no effect".
#[test]
fn text_clips_clip_to_glyph_coverage() {
    let mut dl = list(120.0, 60.0);
    dl.push(text_clip(
        vec![ahem("X pX", 10.0, 40.0, 20.0, [0, 0, 0, 0])],
        Rect::new(0.0, 0.0, 80.0, 60.0),
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 120.0, 60.0), GREEN));
    dl.push(DisplayItem::PopClip);
    // Nothing but the glyphs of an empty text clip.
    dl.push(text_clip(Vec::new(), Rect::new(0.0, 0.0, 120.0, 60.0)));
    dl.push(rect(Rect::new(0.0, 0.0, 120.0, 60.0), RED));
    dl.push(DisplayItem::PopClip);
    let img = draw(&dl);
    // `X` at 10..30 × 24..44 (ascent 0.8em, descent 0.2em).
    assert_px(&img, 20, 34, GREEN, 0);
    assert_px(&img, 10, 24, GREEN, 0);
    assert_px(&img, 29, 43, GREEN, 0);
    assert_px(&img, 20, 22, WHITE, 0);
    assert_px(&img, 20, 45, WHITE, 0);
    assert_px(&img, 8, 34, WHITE, 0);
    // The space (30..50) has no ink.
    assert_px(&img, 40, 34, WHITE, 0);
    // `p` (50..70): only the descender, 40..44.
    assert_px(&img, 60, 34, WHITE, 0);
    assert_px(&img, 60, 42, GREEN, 0);
    // The last `X` (70..90) is cut at the clip's bounds (80).
    assert_px(&img, 75, 34, GREEN, 0);
    assert_px(&img, 85, 34, WHITE, 0);
    assert_px(&img, 100, 10, WHITE, 0);
}

/// Without `text_clips` a text clip is a fallback layer rasterized by the
/// software backend; inside rounded clips, transformed contexts and groups
/// it matches the software backend's own rendering, and text and images
/// inside it are clipped too.
#[test]
fn text_clip_fallbacks_match_native_rendering() {
    let mut dl = list(200.0, 100.0);
    dl.push(rect(
        Rect::new(0.0, 0.0, 200.0, 100.0),
        [240, 240, 200, 255],
    ));
    dl.push(context(
        Rect::new(0.0, 0.0, 100.0, 50.0),
        Transform2D::translation(4.0, 3.0),
        1.0,
        BlendMode::Normal,
        Vec::new(),
    ));
    dl.push(text_clip(
        vec![ahem("X X", 0.0, 16.0, 20.0, BLACK)],
        Rect::new(0.0, 0.0, 100.0, 50.0),
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 100.0, 10.0), RED));
    dl.push(rect(Rect::new(0.0, 10.0, 100.0, 40.0), BLUE));
    dl.push(ahem("XXXXXX", 0.0, 24.0, 10.0, YELLOW));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    // In a rounded clip, around a semi-transparent group.
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(100.0, 40.0, 100.0, 60.0),
        radii: CornerRadii::uniform(12.0),
    });
    dl.push(text_clip(
        vec![
            ahem("XpX", 100.0, 72.0, 30.0, GREEN),
            ahem("É", 110.0, 100.0, 10.0, GREEN),
        ],
        Rect::new(100.0, 40.0, 100.0, 60.0),
    ));
    dl.push(group(
        Rect::new(100.0, 40.0, 100.0, 60.0),
        0.5,
        BlendMode::Normal,
        Vec::new(),
    ));
    dl.push(rect(Rect::new(100.0, 40.0, 100.0, 60.0), GREEN));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    let p = params(200.0, 100.0);
    let native = draw(&dl);
    for caps in [GPUI_LIKE, Capabilities::NONE, Capabilities::ALL] {
        let layered = via_driver(&dl, &p, &HashMap::new(), caps);
        let d = diff_images(&native, &layered, 2);
        assert_eq!(d.differing_pixels, 0, "{caps:?}: {d:?}");
    }
    // The first `X` (translated to 4..24 × 3..23): red above y 13, blue
    // below, with the yellow text (y 19..21 in the box) on top.
    assert_px(&native, 14, 8, RED, 0);
    assert_px(&native, 14, 16, BLUE, 0);
    assert_px(&native, 14, 22, YELLOW, 0);
    // The space and outside the glyphs: the backdrop.
    assert_px(&native, 34, 16, [240, 240, 200, 255], 0);
    assert_px(&native, 14, 26, [240, 240, 200, 255], 0);
    // Half-transparent green over the backdrop inside the second clip's
    // first `X` (100..130 × 48..78), the backdrop in `p`'s ascender area.
    assert_px(&native, 115, 60, [120, 248, 100, 255], 2);
    assert_px(&native, 145, 60, [240, 240, 200, 255], 0);
    assert_px(&native, 145, 75, [120, 248, 100, 255], 2);
}

fn sticky_header(scroll: Option<ScrollId>, at: Rect, containing: Rect) -> DisplayItem {
    DisplayItem::PushStickyFrame(StickyFrame {
        id: 11,
        scroll,
        scrollport: None,
        sticky_rect: at,
        containing_rect: containing,
        insets: [Some(0.0), None, None, None],
    })
}

/// A page with a `top: 0` header laid out at y 100 in a 600px containing
/// block, over rows of alternating color, scrolled through several
/// positions: the header covers the viewport's top rows while stuck and
/// leaves with its containing block.
#[test]
fn sticky_headers_stick_while_scrolling() {
    let mut dl = list(100.0, 2000.0);
    for k in 0..40 {
        let color = if k % 2 == 0 { GREEN } else { BLUE };
        dl.push(rect(Rect::new(0.0, k as f32 * 50.0, 100.0, 50.0), color));
    }
    let header = Rect::new(0.0, 100.0, 100.0, 20.0);
    dl.push(sticky_header(
        None,
        header,
        Rect::new(0.0, 0.0, 100.0, 600.0),
    ));
    dl.push(rect(header, RED));
    dl.push(DisplayItem::PopStickyFrame);
    let shared = Arc::new(dl);
    let mut driver = Driver::new();
    let mut indexed = Limited(SoftwareCompositor::new(Arc::new(AhemFont)), GPUI_LIKE);
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    // (scroll, header top in the viewport or None when gone).
    for (y, top) in [
        (0.0, Some(100)),
        (60.0, Some(40)),
        (100.0, Some(0)),
        (333.0, Some(0)),
        (580.0, Some(0)),
        (590.0, None),
        (700.0, None),
    ] {
        let p = FrameParams {
            viewport: Rect::new(0.0, y, 100.0, 150.0),
            ..params(100.0, 150.0)
        };
        let plain = via_driver(&shared, &p, &HashMap::new(), Capabilities::ALL);
        driver.composite_shared(&shared, &p, &HashMap::new(), &mut indexed, &mut raster);
        let fast = indexed
            .0
            .pixmap()
            .map(Rgba8Image::from_pixmap)
            .unwrap_or_else(|| Rgba8Image::new(1, 1));
        assert_eq!(
            diff_images(&plain, &fast, 0).differing_pixels,
            0,
            "scroll {y}"
        );
        match top {
            Some(t) => {
                assert_px(&plain, 50, t + 1, RED, 0);
                assert_px(&plain, 50, t + 19, RED, 0);
                assert!(px(&plain, 50, t + 21) != RED, "scroll {y}");
            }
            None => {
                // At 590 the header's bottom (600) is 10px into the view.
                let red = (0..150).filter(|&r| px(&plain, 50, r) == RED).count();
                assert!(red <= 10, "scroll {y}: {red} red rows");
            }
        }
    }
}

/// A sticky frame in a nested scroller sticks to that scroller's
/// scrollport, following the UI's scroll override.
#[test]
fn nested_sticky_frames_stick_to_their_scroller() {
    let mut dl = list(100.0, 100.0);
    dl.push(DisplayItem::PushScrollFrame {
        id: ScrollId(3),
        clip: Rect::new(10.0, 10.0, 80.0, 80.0),
        content_size: ferrite_gfx::Size::new(80.0, 400.0),
        offset: Point::ZERO,
    });
    for k in 0..8 {
        let color = if k % 2 == 0 { GREEN } else { BLUE };
        dl.push(rect(
            Rect::new(10.0, 10.0 + k as f32 * 50.0, 80.0, 50.0),
            color,
        ));
    }
    let item = Rect::new(10.0, 50.0, 80.0, 10.0);
    dl.push(sticky_header(
        Some(ScrollId(3)),
        item,
        Rect::new(10.0, 10.0, 80.0, 400.0),
    ));
    dl.push(rect(item, RED));
    dl.push(DisplayItem::PopStickyFrame);
    dl.push(DisplayItem::PopScrollFrame);
    let p = params(100.0, 100.0);
    for (offset, row) in [(0.0, 50), (20.0, 30), (40.0, 10), (200.0, 10)] {
        let mut offsets = HashMap::new();
        offsets.insert(ScrollId(3), Point::new(0.0, offset));
        let img = via_driver(&dl, &p, &offsets, GPUI_LIKE);
        assert_px(&img, 50, row + 1, RED, 0);
        assert_px(&img, 50, row + 8, RED, 0);
        assert!(px(&img, 50, row + 11) != RED, "offset {offset}");
        // Clipped by the scroller: nothing red above it.
        assert_px(&img, 50, 5, WHITE, 0);
    }
}

fn isolated_scene(isolate: bool) -> DisplayList {
    let mut dl = list(60.0, 60.0);
    dl.push(rect(Rect::new(0.0, 0.0, 60.0, 60.0), BLUE));
    dl.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: Rect::new(10.0, 10.0, 40.0, 40.0),
        transform: Transform2D::IDENTITY,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: Vec::new(),
        id: 21,
        fixed: false,
        isolate,
    }));
    dl.push(rect(Rect::new(10.0, 10.0, 20.0, 40.0), WHITE));
    dl.push(group(
        Rect::new(10.0, 10.0, 40.0, 40.0),
        1.0,
        BlendMode::Multiply,
        vec![],
    ));
    dl.push(rect(Rect::new(10.0, 10.0, 40.0, 40.0), RED));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// `isolation: isolate`: the multiply child blends with the isolated
/// group's own content (white → red; nothing → red), not with the blue
/// behind it (red × blue = black).
#[test]
fn isolation_keeps_blend_modes_inside() {
    let open = draw(&isolated_scene(false));
    assert_px(&open, 20, 20, RED, 0);
    assert_px(&open, 40, 20, BLACK, 0);
    let isolated = draw(&isolated_scene(true));
    assert_px(&isolated, 20, 20, RED, 0);
    assert_px(&isolated, 40, 20, RED, 0);
    assert_px(&isolated, 5, 5, BLUE, 0);
    // Without blend modes the isolated context is one fallback layer,
    // rendered the same.
    let p = params(60.0, 60.0);
    let layered = via_driver(&isolated_scene(true), &p, &HashMap::new(), GPUI_LIKE);
    assert_eq!(diff_images(&isolated, &layered, 1).differing_pixels, 0);
}
