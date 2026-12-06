//! Glyph runs (Ahem boxes, sub-pixel positioning, caching, color glyphs,
//! transformed text), images (scaling, filtering, clipping, alpha),
//! `draw_layer`, and the `SoftwareRasterizer` fallback path.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use ferrite_compositor::software::{SoftwareCompositor, SoftwareRasterizer, diff_images, render};
use ferrite_compositor::{
    Capabilities, Compositor, Driver, FallbackRasterizer, FrameParams, RasterLayer,
};
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{
    Color, CornerRadii, GlyphBitmap, GlyphId, GlyphRasterRequest, GlyphRasterizer, Point, Rect,
    Transform2D,
};
use ferrite_paint::{
    BlendMode, Border, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList, Filter,
    Glyph, GlyphRun, ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
};

#[test]
fn ahem_glyph_box_sits_on_the_baseline() {
    let mut dl = list(60.0, 40.0);
    dl.push(ahem("X", 10.0, 30.0, 10.0, BLACK));
    let img = draw(&dl);
    // 0.8em ascent, 0.2em descent: rows 22..32, columns 10..20.
    assert_px(&img, 15, 22, BLACK, 0);
    assert_px(&img, 15, 31, BLACK, 0);
    assert_px(&img, 15, 21, WHITE, 0);
    assert_px(&img, 15, 32, WHITE, 0);
    assert_px(&img, 10, 25, BLACK, 0);
    assert_px(&img, 19, 25, BLACK, 0);
    assert_px(&img, 9, 25, WHITE, 0);
    assert_px(&img, 20, 25, WHITE, 0);
}

#[test]
fn ahem_special_glyphs() {
    let mut dl = list(60.0, 40.0);
    dl.push(ahem("p É", 10.0, 30.0, 10.0, BLACK));
    let img = draw(&dl);
    // 'p': descender only.
    assert_px(&img, 15, 29, WHITE, 0);
    assert_px(&img, 15, 30, BLACK, 0);
    assert_px(&img, 15, 31, BLACK, 0);
    // ' ': nothing.
    assert_px(&img, 25, 25, WHITE, 0);
    // 'É': ascender only.
    assert_px(&img, 35, 22, BLACK, 0);
    assert_px(&img, 35, 29, BLACK, 0);
    assert_px(&img, 35, 30, WHITE, 0);
}

#[test]
fn subpixel_positions_are_quantized_to_quarter_pixels() {
    let mut dl = list(40.0, 20.0);
    dl.push(ahem("X", 10.75, 15.0, 10.0, BLACK));
    let img = draw(&dl);
    // Variant 3 (0.75): the Ahem box starts at round(0.75) = +1.
    assert_px(&img, 10, 10, WHITE, 0);
    assert_px(&img, 11, 10, BLACK, 0);
    assert_px(&img, 20, 10, BLACK, 0);
    assert_px(&img, 21, 10, WHITE, 0);
}

#[test]
fn text_color_and_alpha() {
    let mut dl = list(20.0, 20.0);
    dl.push(ahem("X", 5.0, 13.0, 10.0, [0, 0, 255, 128]));
    let img = draw(&dl);
    assert_px(&img, 10, 10, [127, 127, 255, 255], 1);
}

#[test]
fn text_under_scale_and_device_scale() {
    let mut dl = list(60.0, 40.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 30.0, 20.0),
        Transform2D::scaling(2.0, 2.0),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(ahem("X", 5.0, 13.0, 10.0, BLACK));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    // Box (5..15, 5..15) × 2 = (10..30, 10..30).
    assert_px(&img, 10, 10, BLACK, 0);
    assert_px(&img, 29, 29, BLACK, 0);
    assert_px(&img, 30, 30, WHITE, 0);
    assert_px(&img, 9, 9, WHITE, 0);
}

#[test]
fn rotated_text_is_drawn_through_the_transform() {
    // x' = −y + 50, y' = x. Glyph box local (0..10, 0..10) → device (40..50, 0..10).
    let mut dl = list(60.0, 30.0);
    dl.push(context(
        Rect::new(0.0, 0.0, 20.0, 10.0),
        Transform2D::new(0.0, 1.0, -1.0, 0.0, 50.0, 0.0),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(ahem("XX", 0.0, 8.0, 10.0, BLACK));
    dl.push(DisplayItem::PopStackingContext);
    let img = draw(&dl);
    assert_px(&img, 45, 5, BLACK, 0);
    // The second glyph continues seamlessly (no seam at y = 10).
    assert_px(&img, 45, 10, BLACK, 0);
    assert_px(&img, 45, 15, BLACK, 0);
    assert_px(&img, 35, 5, WHITE, 0);
    assert_px(&img, 45, 25, WHITE, 0);
}

struct CountingAhem(AtomicUsize);

impl GlyphRasterizer for CountingAhem {
    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap> {
        self.0.fetch_add(1, Ordering::Relaxed);
        AhemFont.rasterize(req)
    }
}

#[test]
fn glyph_bitmaps_are_cached() {
    let counter = Arc::new(CountingAhem(AtomicUsize::new(0)));
    let mut dl = list(200.0, 20.0);
    dl.push(ahem("XXXXXXXXXX", 0.0, 15.0, 10.0, BLACK));
    render(&dl, &params(200.0, 20.0), counter.clone());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    // A different sub-pixel variant is a different cache entry.
    let mut compositor = SoftwareCompositor::new(counter.clone());
    let mut dl2 = list(200.0, 20.0);
    dl2.push(ahem("XX", 0.25, 15.0, 10.0, BLACK));
    dl2.push(ahem("XX", 0.0, 15.0, 10.0, BLACK));
    let mut d = Driver::new();
    for _ in 0..3 {
        d.composite(
            &dl2,
            &params(200.0, 20.0),
            &HashMap::new(),
            &mut compositor,
            &mut SoftwareRasterizer::new(counter.clone()),
        );
    }
    assert_eq!(counter.0.load(Ordering::Relaxed), 3);
}

/// Returns a 4×4 premultiplied half-transparent red color glyph, or a
/// malformed bitmap for glyph 2.
struct EmojiFont;

impl GlyphRasterizer for EmojiFont {
    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap> {
        if req.glyph.0 == 2 {
            return Some(GlyphBitmap {
                left: 0,
                top: -4,
                width: 4,
                height: 4,
                data: vec![255; 3],
                is_color: true,
            });
        }
        Some(GlyphBitmap {
            left: 0,
            top: -4,
            width: 4,
            height: 4,
            data: [128u8, 0, 0, 128].repeat(16),
            is_color: true,
        })
    }
}

#[test]
fn color_glyphs_are_blitted_untinted_and_bad_bitmaps_skipped() {
    let mut dl = list(20.0, 10.0);
    dl.push(DisplayItem::Text(GlyphRun {
        font: AHEM_FONT_ID,
        size: 4.0,
        color: Color::new(0.0, 1.0, 0.0, 1.0),
        glyphs: vec![
            Glyph {
                id: GlyphId(1),
                origin: Point::new(2.0, 6.0),
            },
            Glyph {
                id: GlyphId(2),
                origin: Point::new(10.0, 6.0),
            },
        ],
        bounds: Rect::new(0.0, 0.0, 20.0, 10.0),
        is_color: true,
    }));
    let img = render(&dl, &params(20.0, 10.0), Arc::new(EmojiFont));
    assert_px(&img, 3, 3, [255, 127, 127, 255], 1);
    assert_px(&img, 11, 3, WHITE, 0);
}

fn quad_image() -> ImageData {
    let px: [[u8; 4]; 4] = [RED, GREEN, BLUE, WHITE];
    ImageData {
        width: 2,
        height: 2,
        rgba: px.concat(),
    }
}

fn image_item(r: Rect, clip: Rect, radii: CornerRadii, rendering: ImageRendering) -> DisplayItem {
    DisplayItem::Image {
        rect: r,
        clip,
        radii,
        image: ImageKey(7),
        rendering,
    }
}

fn image_list(item: DisplayItem, data: ImageData) -> DisplayList {
    let mut dl = list(40.0, 40.0);
    dl.push(rect(Rect::new(0.0, 0.0, 40.0, 40.0), BLACK));
    dl.images.insert(ImageKey(7), Arc::new(data));
    dl.push(item);
    dl
}

#[test]
fn pixelated_image_scaling_is_nearest_neighbor() {
    let r = Rect::new(0.0, 0.0, 20.0, 20.0);
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Pixelated),
        quad_image(),
    ));
    assert_px(&img, 5, 5, RED, 0);
    assert_px(&img, 9, 5, RED, 0);
    assert_px(&img, 10, 5, GREEN, 0);
    assert_px(&img, 15, 5, GREEN, 0);
    assert_px(&img, 5, 15, BLUE, 0);
    assert_px(&img, 15, 15, WHITE, 0);
    assert_px(&img, 25, 25, BLACK, 0);
}

#[test]
fn smooth_image_scaling_is_bilinear() {
    let r = Rect::new(0.0, 0.0, 20.0, 20.0);
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Smooth),
        quad_image(),
    ));
    // Texel centers reproduce exactly. Pixel 11's center maps to source
    // x = 1.15, i.e. 0.65 of the way from the red to the green texel center.
    assert_px(&img, 2, 2, RED, 0);
    assert_px(&img, 11, 2, [89, 166, 0, 255], 2);
}

#[test]
fn image_destinations_snap_to_device_pixels() {
    // GPUI draws images as sprites snapped to device pixels: a destination
    // at 5.4..25.4 is drawn exactly over pixels 5..25, the source stretched
    // over them (no blended edge columns, no sub-pixel shift).
    let r = Rect::new(5.4, 5.6, 20.0, 20.0);
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Pixelated),
        quad_image(),
    ));
    assert_px(&img, 4, 10, BLACK, 0);
    assert_px(&img, 5, 10, RED, 0);
    assert_px(&img, 14, 10, RED, 0);
    assert_px(&img, 15, 10, GREEN, 0);
    assert_px(&img, 24, 10, GREEN, 0);
    assert_px(&img, 25, 10, BLACK, 0);
    // 5.6 → 6.
    assert_px(&img, 10, 5, BLACK, 0);
    assert_px(&img, 10, 6, RED, 0);
    assert_px(&img, 10, 16, BLUE, 0);
}

#[test]
fn image_is_clipped_to_its_clip_rect_and_radii() {
    let r = Rect::new(0.0, 0.0, 20.0, 20.0);
    let img = draw(&image_list(
        image_item(
            r,
            Rect::new(0.0, 0.0, 10.0, 20.0),
            CornerRadii::ZERO,
            ImageRendering::Pixelated,
        ),
        quad_image(),
    ));
    assert_px(&img, 5, 5, RED, 0);
    assert_px(&img, 15, 5, BLACK, 0);

    let img = draw(&image_list(
        image_item(r, r, CornerRadii::uniform(10.0), ImageRendering::Pixelated),
        quad_image(),
    ));
    assert_px(&img, 0, 0, BLACK, 0);
    assert_px(&img, 5, 5, RED, 0);
    assert_px(&img, 19, 19, BLACK, 0);
}

#[test]
fn straight_alpha_image_is_premultiplied() {
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    let mut dl = list(10.0, 10.0);
    dl.images.insert(
        ImageKey(7),
        Arc::new(ImageData {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 128],
        }),
    );
    dl.push(image_item(r, r, CornerRadii::ZERO, ImageRendering::Auto));
    assert_px(&draw(&dl), 5, 5, [255, 127, 127, 255], 1);
}

#[test]
fn downscaled_smooth_images_use_mipmaps() {
    // A 64×64 one-pixel checkerboard shown at 8×8: smooth averages to gray.
    let mut rgba = Vec::new();
    for y in 0..64 {
        for x in 0..64 {
            rgba.extend_from_slice(if (x + y) % 2 == 0 { &BLACK } else { &WHITE });
        }
    }
    let data = ImageData {
        width: 64,
        height: 64,
        rgba,
    };
    let r = Rect::new(0.0, 0.0, 8.0, 8.0);
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Smooth),
        data,
    ));
    let p = px(&img, 4, 4);
    assert!((100..=155).contains(&p[0]), "{p:?}");
}

#[test]
fn malformed_and_missing_images_are_skipped() {
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    let bad = ImageData {
        width: 4,
        height: 4,
        rgba: vec![0; 7],
    };
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Auto),
        bad,
    ));
    assert_px(&img, 5, 5, BLACK, 0);
    let mut dl = list(10.0, 10.0);
    dl.push(image_item(r, r, CornerRadii::ZERO, ImageRendering::Auto));
    assert_px(&draw(&dl), 5, 5, WHITE, 0);
}

fn layer_2x2() -> RasterLayer {
    // Premultiplied: red, half-transparent green (0,128,0,128), blue, transparent.
    RasterLayer {
        width: 2,
        height: 2,
        pixels: Arc::new(vec![
            255, 0, 0, 255, 0, 128, 0, 128, 0, 0, 255, 255, 0, 0, 0, 0,
        ]),
        scale: 1.0,
        content_hash: 0,
    }
}

#[test]
fn draw_layer_copies_and_stretches_with_opacity() {
    let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
    c.begin_frame(&params(40.0, 40.0));
    c.draw_layer(1, &layer_2x2(), Rect::new(4.0, 4.0, 2.0, 2.0), 1.0);
    c.draw_layer(2, &layer_2x2(), Rect::new(10.0, 10.0, 20.0, 20.0), 0.5);
    c.end_frame();
    let img =
        ferrite_compositor::software::Rgba8Image::from_pixmap(c.pixmap().expect("frame rendered"));
    // 1:1 copy is exact.
    assert_px(&img, 4, 4, RED, 0);
    assert_px(&img, 5, 4, [127, 255, 127, 255], 1);
    assert_px(&img, 4, 5, BLUE, 0);
    assert_px(&img, 5, 5, WHITE, 0);
    // Stretched ×10 at 50 % opacity: deep inside the top-left texel.
    assert_px(&img, 11, 11, [255, 127, 127, 255], 1);
    assert_px(&img, 28, 28, WHITE, 0);
}

#[test]
fn rasterizer_maps_bounds_origin_to_pixel_zero() {
    let mut r = SoftwareRasterizer::new(Arc::new(AhemFont));
    let items = vec![rect(Rect::new(10.0, 10.0, 10.0, 10.0), RED)];
    let layer = r
        .rasterize(
            &items,
            &BTreeMap::new(),
            &Transform2D::IDENTITY,
            Rect::new(10.0, 10.0, 20.0, 20.0),
            1.0,
        )
        .expect("layer");
    assert_eq!((layer.width, layer.height), (20, 20));
    assert_eq!(layer.pixels.len(), 20 * 20 * 4);
    assert_eq!(&layer.pixels[0..4], &RED);
    let at = |x: usize, y: usize| &layer.pixels[(y * 20 + x) * 4..(y * 20 + x) * 4 + 4];
    assert_eq!(at(9, 9), &RED);
    assert_eq!(at(10, 10), &[0, 0, 0, 0]);

    let layer2 = r
        .rasterize(
            &items,
            &BTreeMap::new(),
            &Transform2D::IDENTITY,
            Rect::new(10.0, 10.0, 20.0, 20.0),
            2.0,
        )
        .expect("layer");
    assert_eq!((layer2.width, layer2.height, layer2.scale), (40, 40, 2.0));
    let at2 = |x: usize, y: usize| &layer2.pixels[(y * 40 + x) * 4..(y * 40 + x) * 4 + 4];
    assert_eq!(at2(19, 19), &RED);
    assert_eq!(at2(20, 20), &[0, 0, 0, 0]);
    assert_ne!(layer.content_hash, layer2.content_hash);
}

#[test]
fn rasterizer_applies_the_item_transform() {
    let mut r = SoftwareRasterizer::new(Arc::new(AhemFont));
    let items = vec![rect(Rect::new(0.0, 0.0, 10.0, 10.0), RED)];
    let layer = r
        .rasterize(
            &items,
            &BTreeMap::new(),
            &Transform2D::translation(10.0, 10.0),
            Rect::new(10.0, 10.0, 20.0, 20.0),
            1.0,
        )
        .expect("layer");
    assert_eq!(&layer.pixels[0..4], &RED);
    assert!(
        r.rasterize(
            &items,
            &BTreeMap::new(),
            &Transform2D::scaling(0.0, 0.0),
            Rect::new(0.0, 0.0, 10.0, 10.0),
            1.0,
        )
        .is_none()
    );
}

/// The software compositor pretending to be a limited backend: everything
/// it cannot do goes through the driver's fallback path.
struct Limited(SoftwareCompositor);

impl Compositor for Limited {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            scale_transforms: true,
            ..Capabilities::NONE
        }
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
        self.0.push_clip(r, radii)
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

#[test]
fn fallback_layers_match_native_rendering() {
    let mut dl = list(120.0, 120.0);
    dl.push(rect(
        Rect::new(0.0, 0.0, 120.0, 120.0),
        [240, 240, 200, 255],
    ));
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(10.0, 10.0, 50.0, 50.0),
        radii: CornerRadii::uniform(12.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 120.0, 120.0), RED));
    // Two items: not foldable into one rounded item, so a fallback layer.
    dl.push(rect(Rect::new(30.0, 30.0, 40.0, 40.0), YELLOW));
    dl.push(DisplayItem::PopClip);
    // One fill in a rounded clip: folded into a rounded rect (native).
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(70.0, 62.0, 40.0, 6.0),
        radii: CornerRadii::uniform(3.0),
    });
    dl.push(rect(Rect::new(0.0, 0.0, 120.0, 120.0), GREEN));
    dl.push(DisplayItem::PopClip);
    dl.push(group(
        Rect::new(60.0, 10.0, 50.0, 50.0),
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    dl.push(rect(Rect::new(60.0, 10.0, 40.0, 40.0), BLUE));
    dl.push(rect(Rect::new(70.0, 20.0, 40.0, 40.0), GREEN));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(border(
        Rect::new(10.0, 70.0, 100.0, 40.0),
        CornerRadii::ZERO,
        [side(6.0, BLACK, BorderStyle::Dashed); 4],
    ));
    dl.push(ahem("ab", 20.0, 100.0, 10.0, BLUE));

    let p = params(120.0, 120.0);
    let native = render(&dl, &p, Arc::new(AhemFont));
    let mut limited = Limited(SoftwareCompositor::new(Arc::new(AhemFont)));
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    let stats = Driver::new().composite(&dl, &p, &HashMap::new(), &mut limited, &mut raster);
    assert!(stats.layers_rasterized >= 3, "{stats:?}");
    let via_layers =
        ferrite_compositor::software::Rgba8Image::from_pixmap(limited.0.pixmap().expect("frame"));
    let d = diff_images(&native, &via_layers, 1);
    assert_eq!(d.differing_pixels, 0, "{d:?}");
}

#[test]
fn software_backend_types_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<SoftwareRasterizer>();
    assert_send::<SoftwareCompositor>();
}

/// Ahem boxes, reporting a dilation level for light colors and recording
/// the level of every request.
struct DilatingAhem(std::sync::Mutex<Vec<u8>>);

impl GlyphRasterizer for DilatingAhem {
    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap> {
        if let Ok(mut seen) = self.0.lock() {
            seen.push(req.dilation);
        }
        AhemFont.rasterize(req)
    }
    fn dilation_for_color(&self, color: Color) -> u8 {
        if color.r > 0.5 { 3 } else { 0 }
    }
}

#[test]
fn glyphs_are_rasterized_with_the_dilation_for_their_color() {
    let font = Arc::new(DilatingAhem(std::sync::Mutex::new(Vec::new())));
    let mut dl = list(100.0, 20.0);
    dl.push(ahem("X", 0.0, 15.0, 10.0, WHITE));
    dl.push(ahem("X", 20.0, 15.0, 10.0, BLACK));
    // Same glyph and color again: served from the cache.
    dl.push(ahem("X", 40.0, 15.0, 10.0, WHITE));
    render(&dl, &params(100.0, 20.0), font.clone());
    let mut seen = font.0.lock().unwrap().clone();
    seen.sort_unstable();
    assert_eq!(seen, vec![0, 3], "one raster per dilation level");
}

#[test]
fn pixelated_images_snap_to_integer_multiples_then_smooth() {
    // 2×2 texels into 9×9 px: 4.5× rounds to 5×, so every texel is a 5×5
    // block scaled smoothly by 0.9; block interiors keep their exact color.
    let r = Rect::new(0.0, 0.0, 9.0, 9.0);
    let img = draw(&image_list(
        image_item(r, r, CornerRadii::ZERO, ImageRendering::Pixelated),
        quad_image(),
    ));
    assert_px(&img, 1, 1, RED, 0);
    assert_px(&img, 7, 1, GREEN, 0);
    assert_px(&img, 1, 7, BLUE, 0);
    assert_px(&img, 7, 7, WHITE, 0);
    // The transition between blocks is at most one pixel wide.
    let mixed = (0..9).filter(|&x| {
        let p = px(&img, x, 1);
        p != RED && p != GREEN
    });
    assert!(mixed.count() <= 1);
    // Minified (or below 1.5×), `pixelated` is the smooth path.
    let small = Rect::new(0.0, 0.0, 3.0, 3.0);
    let pixelated = draw(&image_list(
        image_item(small, small, CornerRadii::ZERO, ImageRendering::Pixelated),
        quad_image(),
    ));
    let smooth = draw(&image_list(
        image_item(small, small, CornerRadii::ZERO, ImageRendering::Smooth),
        quad_image(),
    ));
    assert!(diff_images(&pixelated, &smooth, 0).is_match());
}

fn fixed_scene(opacity: f32) -> DisplayList {
    let mut dl = list(100.0, 1000.0);
    dl.push(rect(
        Rect::new(0.0, 0.0, 100.0, 1000.0),
        [240, 240, 240, 255],
    ));
    dl.push(rect(Rect::new(0.0, 0.0, 100.0, 40.0), RED));
    dl.push(DisplayItem::PushStackingContext(
        ferrite_paint::StackingContext {
            bounds: Rect::new(10.0, 10.0, 20.0, 20.0),
            transform: Transform2D::IDENTITY,
            opacity,
            blend_mode: BlendMode::Normal,
            filters: vec![],
            id: 5,
            fixed: true,
            isolate: false,
        },
    ));
    dl.push(rect(Rect::new(10.0, 10.0, 20.0, 20.0), BLUE));
    dl.push(ahem("X", 12.0, 28.0, 10.0, WHITE));
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// CSS Position 3 §2.3: fixed content is placed against the viewport, so
/// it shows at the same viewport position whatever the root scroll offset.
#[test]
fn fixed_contexts_stay_in_the_viewport() {
    let dl = fixed_scene(1.0);
    for scale in [1.0, 2.0] {
        let at = |y: f32| {
            draw_with(
                &dl,
                &FrameParams {
                    viewport: Rect::new(0.0, y, 100.0, 100.0),
                    scale,
                    clear_color: Color::WHITE,
                },
            )
        };
        let top = at(0.0);
        let scrolled = at(537.25);
        let s = scale as u32;
        assert_px(&top, 5 * s, 5 * s, RED, 0);
        assert_px(&top, 11 * s, 11 * s, BLUE, 0);
        assert_px(&scrolled, 5 * s, 5 * s, [240, 240, 240, 255], 0);
        // The fixed box (and its text) is pixel-identical at both scrolls.
        for y in 10 * s..30 * s {
            for x in 10 * s..30 * s {
                assert_eq!(px(&top, x, y), px(&scrolled, x, y), "({x},{y})");
            }
        }
    }
}

/// A fixed context drawn through a fallback layer (here: group opacity on
/// a backend without it) lands where the native path draws it.
#[test]
fn fixed_fallback_layers_match_native_rendering() {
    let dl = fixed_scene(0.5);
    let p = FrameParams {
        viewport: Rect::new(0.0, 300.0, 100.0, 100.0),
        scale: 2.0,
        clear_color: Color::WHITE,
    };
    let native = render(&dl, &p, Arc::new(AhemFont));
    let mut limited = Limited(SoftwareCompositor::new(Arc::new(AhemFont)));
    let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
    let stats = Driver::new().composite(&dl, &p, &HashMap::new(), &mut limited, &mut raster);
    assert_eq!(stats.layers_rasterized, 1, "{stats:?}");
    let via_layer =
        ferrite_compositor::software::Rgba8Image::from_pixmap(limited.0.pixmap().expect("frame"));
    let d = diff_images(&native, &via_layer, 1);
    assert_eq!(d.differing_pixels, 0, "{d:?}");
    // Half-transparent blue over the page background, at viewport (10, 10).
    let p = px(&native, 30, 30);
    assert!(p[2] > 150 && p[0] < 150, "{p:?}");
}

/// The indexed walk renders exactly what the plain walk renders.
#[test]
fn indexed_composites_match_plain_ones() {
    let mut dl = list(100.0, 4000.0);
    for i in 0..400 {
        let y = i as f32 * 10.0;
        dl.push(rect(
            Rect::new(0.0, y, 100.0, 5.0),
            [(i % 256) as u8, 0, 0, 255],
        ));
        dl.push(ahem("ab", 5.0, y + 9.0, 4.0, BLUE));
    }
    let dl = Arc::new(dl);
    let mut indexed = Driver::new();
    for y in [0.0, 1234.5, 3950.0] {
        let p = FrameParams {
            viewport: Rect::new(0.0, y, 100.0, 100.0),
            scale: 1.5,
            clear_color: Color::WHITE,
        };
        let mut a = SoftwareCompositor::new(Arc::new(AhemFont));
        let mut b = SoftwareCompositor::new(Arc::new(AhemFont));
        let mut fa = SoftwareRasterizer::new(Arc::new(AhemFont));
        let mut fb = SoftwareRasterizer::new(Arc::new(AhemFont));
        let sa = Driver::new().composite(&dl, &p, &HashMap::new(), &mut a, &mut fa);
        let sb = indexed.composite_shared(&dl, &p, &HashMap::new(), &mut b, &mut fb);
        assert_eq!(sa, sb);
        assert!(sa.items_drawn > 0 && sa.items_drawn < 40, "{sa:?}");
        assert_eq!(a.pixmap().map(|p| p.data()), b.pixmap().map(|p| p.data()));
    }
}

/// Timing of large image draws (run with `--ignored --nocapture` in a
/// release build; prints milliseconds, asserts nothing about time).
#[test]
#[ignore = "timing; run manually"]
fn large_image_draw_timing() {
    let (sw, sh) = (1200u32, 800u32);
    let rgba: Vec<u8> = (0..sw * sh)
        .flat_map(|i| {
            let v = (i % 251) as u8;
            [v, 255 - v, v / 2, 255]
        })
        .collect();
    let data = Arc::new(ImageData {
        width: sw,
        height: sh,
        rgba,
    });
    let p = FrameParams {
        viewport: Rect::new(0.0, 0.0, 1280.0, 900.0),
        scale: 2.0,
        clear_color: Color::WHITE,
    };
    let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);
    let mut compositor = SoftwareCompositor::new(glyphs.clone());
    let mut fallback = SoftwareRasterizer::new(glyphs);
    let mut driver = Driver::new();
    let mut time = |dl: &DisplayList| {
        let mut frame = || {
            driver.composite(dl, &p, &HashMap::new(), &mut compositor, &mut fallback);
        };
        frame();
        let runs = 10;
        let started = std::time::Instant::now();
        for _ in 0..runs {
            frame();
        }
        started.elapsed().as_secs_f64() * 1000.0 / f64::from(runs)
    };
    let empty = time(&list(1280.0, 900.0));
    for (label, r) in [
        (
            "magnified 1280x853 CSS px at 2x",
            Rect::new(0.0, 0.0, 1280.0, 853.0),
        ),
        (
            "1:1 600x400 CSS px at 2x",
            Rect::new(10.0, 10.0, 600.0, 400.0),
        ),
        (
            "minified 300x200 CSS px at 2x",
            Rect::new(10.0, 10.0, 300.0, 200.0),
        ),
    ] {
        let mut dl = list(1280.0, 900.0);
        dl.images.insert(ImageKey(7), data.clone());
        dl.push(image_item(r, r, CornerRadii::ZERO, ImageRendering::Auto));
        let ms = time(&dl);
        println!(
            "{label}: {:.2} ms for the image ({:.2} ms per frame)",
            ms - empty,
            ms
        );
    }
}
