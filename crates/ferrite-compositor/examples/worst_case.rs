//! Worst-case frame times: lists `validate_untrusted` accepts, composited the
//! way the browser's UI thread does it (the GPUI backend's capabilities, the
//! software backend rasterizing what GPUI cannot draw), at a 1280x800 viewport
//! at scale 2.
//!
//! ```text
//! cargo run --release -p ferrite-compositor --no-default-features --example worst_case -- list
//! cargo run --release -p ferrite-compositor --no-default-features --example worst_case -- rounded_clips 2000
//! cargo run --release -p ferrite-compositor --no-default-features --example worst_case -- all
//! ```
//!
//! A scenario takes one size (nesting depth, or the number of siblings); the
//! default is the largest the untrusted-list checks allow. Every scenario is
//! composited `RUNS` times (default 3) from a cold cache (the layer cache is cleared
//! between runs, so each run is the cost of a frame whose content is new):
//! wall-clock time, the counters of the budget (`work`, `degraded`) and the
//! fallback layers' size.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use ferrite_compositor::software::SoftwareRasterizer;
use ferrite_compositor::{
    Capabilities, Compositor, Driver, FallbackRasterizer, FrameParams, RasterLayer,
};
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::display_list::{ClipPath, FillRule, MAX_ITEMS, PathVerb};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, StackingContext,
};

#[path = "../tests/common/honest.rs"]
mod honest;

const VIEW: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);

/// What the GPUI backend declares.
fn gpui_capabilities() -> Capabilities {
    #[cfg(feature = "gpui")]
    {
        ferrite_compositor::gpui_backend::GPUI_CAPABILITIES
    }
    #[cfg(not(feature = "gpui"))]
    {
        Capabilities {
            scale_transforms: true,
            per_side_solid_borders: true,
            pixelated_images: true,
            ..Capabilities::NONE
        }
    }
}

/// A backend that only counts what reaches it.
#[derive(Default)]
struct Counting {
    calls: u64,
    layer_pixels: u64,
}

impl Compositor for Counting {
    fn capabilities(&self) -> Capabilities {
        gpui_capabilities()
    }
    fn begin_frame(&mut self, _: &FrameParams) {}
    fn end_frame(&mut self) {}
    fn fill_rect(&mut self, _: Rect, _: &CornerRadii, _: Color) {
        self.calls += 1;
    }
    fn draw_border(&mut self, _: &Border) {
        self.calls += 1;
    }
    fn draw_linear_gradient(&mut self, _: &LinearGradient) {
        self.calls += 1;
    }
    fn draw_radial_gradient(&mut self, _: &RadialGradient) {
        self.calls += 1;
    }
    fn draw_conic_gradient(&mut self, _: &ConicGradient) {
        self.calls += 1;
    }
    fn draw_box_shadow(&mut self, _: &BoxShadow) {
        self.calls += 1;
    }
    fn draw_glyphs(&mut self, run: &GlyphRun) {
        self.calls += run.glyphs.len() as u64;
    }
    fn draw_image(
        &mut self,
        _: ImageKey,
        _: &Arc<ImageData>,
        _: Rect,
        _: Rect,
        _: &CornerRadii,
        _: ImageRendering,
    ) {
        self.calls += 1;
    }
    fn push_clip(&mut self, _: Rect, _: &CornerRadii) {}
    fn pop_clip(&mut self) {}
    fn push_transform(&mut self, _: &Transform2D) {}
    fn pop_transform(&mut self) {}
    fn push_group(&mut self, _: Rect, _: f32, _: BlendMode, _: &[Filter]) {}
    fn pop_group(&mut self) {}
    fn draw_layer(&mut self, _: u64, layer: &RasterLayer, _: Rect, _: f32) {
        self.calls += 1;
        self.layer_pixels += u64::from(layer.width) * u64::from(layer.height);
    }
}

/// Counts what the software rasterizer is asked for.
struct Measured {
    inner: SoftwareRasterizer,
    layers: u64,
    layer_pixels: u64,
}

impl FallbackRasterizer for Measured {
    fn rasterize(
        &mut self,
        items: &[DisplayItem],
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        transform: &Transform2D,
        bounds: Rect,
        scale: f32,
    ) -> Option<RasterLayer> {
        let started = Instant::now();
        let l = self
            .inner
            .rasterize(items, images, transform, bounds, scale)?;
        if std::env::var_os("TRACE").is_some() {
            eprintln!(
                "  layer {}x{} items={} work={:.1}ms-eq real={:.1}ms",
                l.width,
                l.height,
                items.len(),
                self.inner.work_done() as f64 / ferrite_compositor::software::UNITS_PER_MS as f64,
                started.elapsed().as_secs_f64() * 1e3
            );
        }
        self.layers += 1;
        self.layer_pixels += u64::from(l.width) * u64::from(l.height);
        Some(l)
    }
    fn set_work_cap(&mut self, cap: u64) {
        self.inner.set_work_cap(cap);
    }
    fn work_done(&self) -> u64 {
        self.inner.work_done()
    }
    fn work_refused(&self) -> bool {
        self.inner.work_refused()
    }
}

fn color(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgba8(r, g, b, 255)
}

fn fill(r: Rect, c: Color) -> DisplayItem {
    DisplayItem::Rect {
        rect: r,
        radii: CornerRadii::ZERO,
        color: c,
    }
}

fn context(
    bounds: Rect,
    transform: Transform2D,
    opacity: f32,
    blend: BlendMode,
    filters: Vec<Filter>,
) -> DisplayItem {
    DisplayItem::PushStackingContext(StackingContext {
        bounds,
        transform,
        opacity,
        blend_mode: blend,
        filters,
        id: 1,
        fixed: false,
        isolate: false,
    })
}

fn rotation_about_center(radians: f32) -> Transform2D {
    let (cx, cy) = (VIEW.width() / 2.0, VIEW.height() / 2.0);
    Transform2D::translation(-cx, -cy)
        .then(&Transform2D::rotation(radians))
        .then(&Transform2D::translation(cx, cy))
}

fn list() -> DisplayList {
    DisplayList::new(Size::new(VIEW.width(), VIEW.height()), Color::WHITE)
}

/// A hexagon-ish polygon inset by `d`, not a rectangle.
fn polygon(d: f32) -> ClipPath {
    let (x0, y0, x1, y1) = (d, d, VIEW.width() - d, VIEW.height() - d);
    let cut = 40.0;
    let pts = [
        Point::new(x0 + cut, y0),
        Point::new(x1 - cut, y0),
        Point::new(x1, y0 + cut),
        Point::new(x1, y1 - cut),
        Point::new(x1 - cut, y1),
        Point::new(x0 + cut, y1),
        Point::new(x0, y1 - cut),
        Point::new(x0, y0 + cut),
    ];
    let mut verbs = vec![PathVerb::MoveTo(pts[0])];
    verbs.extend(pts[1..].iter().map(|p| PathVerb::LineTo(*p)));
    verbs.push(PathVerb::Close);
    ClipPath {
        verbs,
        fill_rule: FillRule::NonZero,
        bounds: Rect::new(x0, y0, x1 - x0, y1 - y0),
    }
}

fn big_glyphs(n: usize, size: f32) -> GlyphRun {
    GlyphRun {
        font: AHEM_FONT_ID,
        size,
        color: Color::BLACK,
        glyphs: (0..n)
            .map(|i| Glyph {
                id: GlyphId(u32::from(b'X')),
                origin: Point::new((i % 4) as f32 * size, size + (i / 4 % 2) as f32 * size),
            })
            .collect(),
        bounds: VIEW,
        is_color: false,
    }
}

fn stops(n: usize) -> Vec<GradientStop> {
    (0..n)
        .map(|i| GradientStop {
            offset: i as f32 / (n.max(2) - 1) as f32,
            color: color((i % 251) as u8, (i * 7 % 241) as u8, (i * 13 % 239) as u8),
        })
        .collect()
}

struct Scenario {
    name: &'static str,
    /// Default size (the most a list can hold of it).
    size: usize,
    build: fn(usize) -> DisplayList,
}

fn inset(i: usize) -> Rect {
    let d = (i as f32 * 0.25).min(380.0);
    Rect::new(d, d, VIEW.width() - 2.0 * d, VIEW.height() - 2.0 * d)
}

fn rounded_clips(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(DisplayItem::PushClip {
            rect: inset(i),
            radii: CornerRadii::uniform(24.0),
        });
        dl.push(fill(inset(i), color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn rounded_clips_same(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(DisplayItem::PushClip {
            rect: VIEW,
            radii: CornerRadii::uniform(24.0),
        });
        dl.push(fill(VIEW, color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn clip_paths(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(DisplayItem::PushClipPath(polygon(
            (i as f32 * 0.25).min(380.0),
        )));
        dl.push(fill(inset(i), color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn text_clips(n: usize) -> DisplayList {
    let mut dl = list();
    let run = big_glyphs(8, 300.0);
    for i in 0..n {
        dl.push(DisplayItem::PushTextClip {
            runs: vec![run.clone()],
            bounds: VIEW,
        });
        dl.push(fill(VIEW, color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn opacity_groups(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(context(
            VIEW,
            Transform2D::IDENTITY,
            0.9,
            BlendMode::Normal,
            vec![],
        ));
        dl.push(fill(inset(i), color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

fn blend_groups(n: usize) -> DisplayList {
    let mut dl = list();
    dl.push(fill(VIEW, color(200, 120, 40)));
    for i in 0..n {
        dl.push(context(
            VIEW,
            Transform2D::IDENTITY,
            1.0,
            BlendMode::Multiply,
            vec![],
        ));
        dl.push(fill(inset(i), color((i % 200) as u8, 190, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

/// Thousands of levels of one kind of nesting around as many small fills as
/// the list may hold: what each level costs when the frame cannot afford a
/// layer for it (the content of every level is looked at, hashed and
/// predicted, however deep the level is).
fn deep_with_many_fills(
    fills: usize,
    open: impl Fn(usize) -> DisplayItem,
    close: DisplayItem,
) -> DisplayList {
    const LEVELS: usize = 2000;
    let mut dl = list();
    for i in 0..LEVELS {
        dl.push(open(i));
    }
    for i in 0..fills {
        let x = (i % 1200) as f32;
        dl.push(fill(
            Rect::new(x, ((i / 1200) % 780) as f32, 4.0, 4.0),
            color((i % 200) as u8, 90, 160),
        ));
    }
    for _ in 0..LEVELS {
        dl.push(close.clone());
    }
    dl
}

fn deep_clips_max_items(fills: usize) -> DisplayList {
    deep_with_many_fills(
        fills,
        |i| DisplayItem::PushClip {
            rect: inset(i),
            radii: CornerRadii::uniform(24.0),
        },
        DisplayItem::PopClip,
    )
}

/// Nested rounded clips around text: few items, millions of glyphs, which
/// every level would hash.
fn deep_clips_glyphs(glyphs: usize) -> DisplayList {
    let mut dl = DisplayList::new(VIEW.size, Color::WHITE);
    for i in 0..2_000 {
        dl.push(DisplayItem::PushClip {
            rect: inset(i),
            radii: CornerRadii::uniform(24.0),
        });
    }
    for run in 0..100usize {
        dl.push(DisplayItem::Text(GlyphRun {
            font: AHEM_FONT_ID,
            size: 16.0,
            color: Color::BLACK,
            is_color: false,
            glyphs: (0..glyphs / 100)
                .map(|g| Glyph {
                    id: GlyphId(36),
                    origin: Point::new((g % 1_200) as f32, 20.0 + (run * 7) as f32),
                })
                .collect(),
            bounds: VIEW,
        }));
    }
    for _ in 0..2_000 {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn deep_blend_max_items(fills: usize) -> DisplayList {
    deep_with_many_fills(
        fills,
        |_| {
            context(
                VIEW,
                Transform2D::IDENTITY,
                1.0,
                BlendMode::Multiply,
                vec![],
            )
        },
        DisplayItem::PopStackingContext,
    )
}

fn deep_opacity_max_items(fills: usize) -> DisplayList {
    deep_with_many_fills(
        fills,
        |_| context(VIEW, Transform2D::IDENTITY, 0.99, BlendMode::Normal, vec![]),
        DisplayItem::PopStackingContext,
    )
}

fn blur_nest(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(context(
            VIEW,
            Transform2D::IDENTITY,
            1.0,
            BlendMode::Normal,
            vec![Filter::Blur(6.0)],
        ));
        dl.push(fill(inset(i), color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

fn filters_64(n: usize) -> DisplayList {
    let mut dl = list();
    for _ in 0..n {
        let filters = (0..64)
            .map(|i| match i % 4 {
                0 => Filter::Blur(60.0),
                1 => Filter::DropShadow {
                    offset: Point::new(30.0, 30.0),
                    blur: 40.0,
                    color: Color::BLACK,
                },
                2 => Filter::Contrast(1.1),
                _ => Filter::HueRotate(0.3),
            })
            .collect();
        dl.push(context(
            VIEW,
            Transform2D::IDENTITY,
            1.0,
            BlendMode::Normal,
            filters,
        ));
        dl.push(fill(inset(100), color(200, 90, 160)));
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

fn rotated_siblings(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(context(
            VIEW,
            rotation_about_center(0.01 + i as f32 * 1e-4),
            1.0,
            BlendMode::Normal,
            vec![],
        ));
        dl.push(fill(VIEW, color((i % 200) as u8, 90, 160)));
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

fn rotated_nest(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(context(
            VIEW,
            rotation_about_center(0.001),
            1.0,
            BlendMode::Normal,
            vec![],
        ));
        dl.push(fill(inset(i), color((i % 200) as u8, 90, 160)));
    }
    for _ in 0..n {
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

/// One rotated context holding `n` full-size fills: what a layer's own
/// drawing costs.
fn fills_in_layer(n: usize) -> DisplayList {
    let mut dl = list();
    dl.push(context(
        VIEW,
        rotation_about_center(0.01),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    for i in 0..n {
        dl.push(fill(VIEW, color((i % 200) as u8, 90, 160)));
    }
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// As many small fills as a list may hold ([`MAX_ITEMS`]) in one fallback layer:
/// what hashing, resolving and walking the list costs every frame.
fn max_items_in_layer(n: usize) -> DisplayList {
    let mut dl = list();
    dl.push(context(
        VIEW,
        rotation_about_center(0.01),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    for i in 0..n {
        let x = (i % 1200) as f32;
        let y = (i / 1200 % 780) as f32;
        dl.push(fill(
            Rect::new(x, y, 4.0, 4.0),
            color((i % 200) as u8, 90, 160),
        ));
    }
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// The same under a group that does not rotate (axis-aligned fills).
fn max_items_aligned(n: usize) -> DisplayList {
    let mut dl = list();
    dl.push(context(
        VIEW,
        Transform2D::IDENTITY,
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    for i in 0..n {
        let x = (i % 1200) as f32 + 0.5;
        let y = (i / 1200 % 780) as f32 + 0.5;
        dl.push(fill(
            Rect::new(x, y, 4.0, 4.0),
            color((i % 200) as u8, 90, 160),
        ));
    }
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// As many small fills as a list may hold, drawn natively (no layer at all).
fn max_items_native(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        let x = (i % 1200) as f32;
        let y = (i / 1200 % 780) as f32;
        dl.push(fill(
            Rect::new(x, y, 4.0, 4.0),
            color((i % 200) as u8, 90, 160),
        ));
    }
    dl
}

/// Rotated siblings that each hold thousands of plain fills: every layer is
/// cheap by its structure and costly by its content, so each one has to be
/// given only what the frame has left.
fn fills_two_layers(n: usize) -> DisplayList {
    let mut dl = list();
    for k in 0..n.min(16) {
        dl.push(context(
            VIEW,
            rotation_about_center(0.01 + k as f32 * 0.01),
            1.0,
            BlendMode::Normal,
            vec![],
        ));
        for i in 0..n {
            dl.push(fill(VIEW, color((i % 200) as u8, 90, 160)));
        }
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

fn shadows_in_layer(n: usize) -> DisplayList {
    let mut dl = list();
    dl.push(context(
        VIEW,
        rotation_about_center(0.01),
        1.0,
        BlendMode::Normal,
        vec![],
    ));
    for i in 0..n {
        dl.push(DisplayItem::BoxShadow(BoxShadow {
            rect: inset(100 + i % 50),
            radii: CornerRadii::uniform(30.0),
            offset: Point::new(0.0, 10.0),
            blur_radius: 300.0,
            spread: 20.0,
            color: Color::from_rgba8(0, 0, 0, 120),
            inset: i % 2 == 0,
        }));
    }
    dl.push(DisplayItem::PopStackingContext);
    dl
}

fn radial_siblings(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(DisplayItem::RadialGradient(RadialGradient {
            rect: VIEW,
            radii: CornerRadii::ZERO,
            center: Point::new(640.0, 400.0 + (i % 10) as f32),
            radius_x: 700.0,
            radius_y: 500.0,
            stops: stops(3),
            extend: ExtendMode::Clamp,
        }));
    }
    dl
}

fn conic_siblings(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        dl.push(DisplayItem::ConicGradient(ConicGradient {
            rect: VIEW,
            radii: CornerRadii::ZERO,
            center: Point::new(640.0, 400.0 + (i % 10) as f32),
            angle: 0.1,
            stops: stops(5),
            extend: ExtendMode::Clamp,
        }));
    }
    dl
}

fn linear_stops(n: usize) -> DisplayList {
    let mut dl = list();
    for _ in 0..n {
        dl.push(DisplayItem::LinearGradient(LinearGradient {
            rect: VIEW,
            radii: CornerRadii::ZERO,
            start: Point::new(0.0, 0.0),
            end: Point::new(1280.0, 800.0),
            stops: stops(1 << 16),
            extend: ExtendMode::Repeat,
        }));
    }
    dl
}

fn radial_65k_stops(n: usize) -> DisplayList {
    let mut dl = list();
    for _ in 0..n {
        dl.push(DisplayItem::RadialGradient(RadialGradient {
            rect: VIEW,
            radii: CornerRadii::ZERO,
            center: Point::new(640.0, 400.0),
            radius_x: 700.0,
            radius_y: 500.0,
            stops: stops(1 << 16),
            extend: ExtendMode::Repeat,
        }));
    }
    dl
}

fn dashed_borders(n: usize) -> DisplayList {
    let mut dl = list();
    for i in 0..n {
        let s = |style, c| BorderSide {
            width: 3.0 + (i % 5) as f32,
            color: c,
            style,
        };
        dl.push(DisplayItem::Border(Border {
            rect: VIEW,
            radii: CornerRadii::uniform(40.0),
            top: s(BorderStyle::Dashed, color(200, 0, 0)),
            right: s(BorderStyle::Dotted, color(0, 200, 0)),
            bottom: s(BorderStyle::Double, color(0, 0, 200)),
            left: s(BorderStyle::Groove, color(90, 90, 90)),
        }));
    }
    dl
}

fn clip_path_verbs(n: usize) -> DisplayList {
    let mut dl = list();
    for _ in 0..n {
        let mut verbs = vec![PathVerb::MoveTo(Point::new(10.0, 10.0))];
        for i in 0..(1usize << 17) - 2 {
            let t = i as f32 * 0.37;
            verbs.push(PathVerb::LineTo(Point::new(
                640.0 + 600.0 * t.cos() * ((i % 7) as f32 / 7.0 + 0.3),
                400.0 + 380.0 * t.sin() * ((i % 5) as f32 / 5.0 + 0.3),
            )));
        }
        verbs.push(PathVerb::Close);
        dl.push(DisplayItem::PushClipPath(ClipPath {
            verbs,
            fill_rule: FillRule::EvenOdd,
            bounds: VIEW,
        }));
        dl.push(fill(VIEW, color(200, 90, 160)));
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn text_clip_glyphs(n: usize) -> DisplayList {
    let mut dl = list();
    for _ in 0..n {
        let mut run = big_glyphs(1 << 17, 30.0);
        for (i, g) in run.glyphs.iter_mut().enumerate() {
            g.origin = Point::new(
                (i % 43) as f32 * 30.0 % 1250.0,
                30.0 + (i / 43 % 26) as f32 * 30.0,
            );
        }
        dl.push(DisplayItem::PushTextClip {
            runs: vec![run],
            bounds: VIEW,
        });
        dl.push(fill(VIEW, color(200, 90, 160)));
        dl.push(DisplayItem::PopClip);
    }
    dl
}

fn images_rotated(n: usize) -> DisplayList {
    let mut dl = list();
    let side = 4096u32;
    let rgba: Vec<u8> = (0..side as usize * side as usize * 4)
        .map(|i| (i % 253) as u8)
        .collect();
    if let Some(img) = ImageData::new(side, side, rgba) {
        dl.images.insert(ImageKey(1), Arc::new(img));
    }
    for i in 0..n {
        dl.push(context(
            VIEW,
            rotation_about_center(0.01 + i as f32 * 1e-4),
            1.0,
            BlendMode::Normal,
            vec![],
        ));
        dl.push(DisplayItem::Image {
            rect: VIEW,
            clip: VIEW,
            radii: CornerRadii::ZERO,
            image: ImageKey(1),
            rendering: ImageRendering::Auto,
        });
        dl.push(DisplayItem::PopStackingContext);
    }
    dl
}

/// Every kind of nesting in turn, `n` levels in all.
fn mixed(n: usize) -> DisplayList {
    let mut dl = list();
    let mut pops = Vec::new();
    for i in 0..n {
        let r = inset(i);
        match i % 6 {
            0 => {
                dl.push(DisplayItem::PushClip {
                    rect: r,
                    radii: CornerRadii::uniform(20.0),
                });
                pops.push(DisplayItem::PopClip);
            }
            1 => {
                dl.push(DisplayItem::PushClipPath(polygon(i as f32 * 0.25 % 380.0)));
                pops.push(DisplayItem::PopClip);
            }
            2 => {
                dl.push(context(
                    VIEW,
                    Transform2D::IDENTITY,
                    0.95,
                    BlendMode::Normal,
                    vec![],
                ));
                pops.push(DisplayItem::PopStackingContext);
            }
            3 => {
                dl.push(context(
                    VIEW,
                    rotation_about_center(0.0005),
                    1.0,
                    BlendMode::Normal,
                    vec![Filter::Blur(2.0)],
                ));
                pops.push(DisplayItem::PopStackingContext);
            }
            4 => {
                dl.push(context(
                    VIEW,
                    Transform2D::IDENTITY,
                    1.0,
                    BlendMode::Screen,
                    vec![],
                ));
                pops.push(DisplayItem::PopStackingContext);
            }
            _ => {
                dl.push(DisplayItem::PushTextClip {
                    runs: vec![big_glyphs(8, 300.0)],
                    bounds: VIEW,
                });
                pops.push(DisplayItem::PopClip);
            }
        }
        dl.push(fill(r, color((i % 200) as u8, 90, 160)));
    }
    while let Some(p) = pops.pop() {
        dl.push(p);
    }
    dl
}

/// The honest pages of `tests/honest_pages.rs` (size is ignored): what they
/// really cost, to calibrate the weights against.
macro_rules! honest_scenarios {
    ($($fname:ident => $page:expr),* $(,)?) => {
        $(fn $fname(_: usize) -> DisplayList { $page })*
    };
}

honest_scenarios! {
    honest_radial_8 => honest::single(honest::radial()),
    honest_conic_8 => honest::single(honest::conic()),
    honest_linear_8 => honest::single(honest::linear()),
    honest_radial_over_conic => honest::stacked(honest::conic(), honest::radial()),
    honest_conic_over_linear => honest::stacked(honest::linear(), honest::conic()),
    honest_cards => honest::cards(),
    honest_nested_clips_4 => honest::nested_clips(),
    honest_opacity_group => honest::opacity_group(),
    honest_blurred_backdrop => honest::blurred_backdrop(),
    honest_filtered_image => honest::filtered_image(),
    honest_kitchen_sink => honest::kitchen_sink(),
}

fn scenarios() -> Vec<Scenario> {
    let s = |name, size, build| Scenario { name, size, build };
    vec![
        s("honest_radial_8", 1, honest_radial_8),
        s("honest_conic_8", 1, honest_conic_8),
        s("honest_linear_8", 1, honest_linear_8),
        s("honest_radial_over_conic", 1, honest_radial_over_conic),
        s("honest_conic_over_linear", 1, honest_conic_over_linear),
        s("honest_cards", 1, honest_cards),
        s("honest_nested_clips_4", 1, honest_nested_clips_4),
        s("honest_opacity_group", 1, honest_opacity_group),
        s("honest_blurred_backdrop", 1, honest_blurred_backdrop),
        s("honest_filtered_image", 1, honest_filtered_image),
        s("honest_kitchen_sink", 1, honest_kitchen_sink),
        s("rounded_clips", 2000, rounded_clips),
        s("rounded_clips_same", 2000, rounded_clips_same),
        s("clip_paths", 2000, clip_paths),
        s("text_clips", 2000, text_clips),
        s("opacity_groups", 2000, opacity_groups),
        s("blend_groups", 2000, blend_groups),
        s("blur_nest", 2000, blur_nest),
        s(
            "deep_clips_max_items",
            MAX_ITEMS - 4002,
            deep_clips_max_items,
        ),
        s("deep_clips_glyphs", 6_000_000, deep_clips_glyphs),
        s(
            "deep_blend_max_items",
            MAX_ITEMS - 4002,
            deep_blend_max_items,
        ),
        s(
            "deep_opacity_max_items",
            MAX_ITEMS - 4002,
            deep_opacity_max_items,
        ),
        s("filters_64", 64, filters_64),
        s("rotated_siblings", 4000, rotated_siblings),
        s("fills_two_layers", 6000, fills_two_layers),
        s("rotated_nest", 2000, rotated_nest),
        s("fills_in_layer", 20000, fills_in_layer),
        s("shadows_in_layer", 2000, shadows_in_layer),
        s("max_items_in_layer", MAX_ITEMS - 2, max_items_in_layer),
        s("max_items_aligned", MAX_ITEMS - 2, max_items_aligned),
        s("max_items_native", MAX_ITEMS - 2, max_items_native),
        s("radial_siblings", 4000, radial_siblings),
        s("conic_siblings", 4000, conic_siblings),
        s("linear_65k_stops", 64, linear_stops),
        s("radial_65k_stops", 64, radial_65k_stops),
        s("dashed_borders", 4000, dashed_borders),
        s("clip_path_verbs", 16, clip_path_verbs),
        s("text_clip_glyphs", 16, text_clip_glyphs),
        s("images_rotated", 64, images_rotated),
        s("mixed", 2000, mixed),
    ]
}

fn run(sc: &Scenario, size: usize) {
    let dl = Arc::new((sc.build)(size));
    if let Err(e) = dl.validate_untrusted() {
        println!(
            "{:<20} n={size:<6} REJECTED by validate_untrusted: {e}",
            sc.name
        );
        return;
    }
    let params = FrameParams {
        viewport: VIEW,
        scale: 2.0,
        clear_color: Color::WHITE,
    };
    let mut times = Vec::new();
    let mut last = String::new();
    let t = Instant::now();
    let _index = ferrite_compositor::ListIndex::new(&dl.items);
    let index_ms = t.elapsed().as_secs_f64() * 1e3;
    let runs: usize = std::env::var("RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    for _ in 0..runs {
        let mut driver = Driver::new();
        let mut backend = Counting::default();
        let mut fallback = Measured {
            inner: SoftwareRasterizer::new(Arc::new(AhemFont)),
            layers: 0,
            layer_pixels: 0,
        };
        let started = Instant::now();
        let stats =
            driver.composite_shared(&dl, &params, &HashMap::new(), &mut backend, &mut fallback);
        times.push(started.elapsed().as_secs_f64() * 1e3);
        last = format!(
            "work={:.0}ms-eq degraded={} layers={} Mpx={:.1} cache_MB={:.0} drawn={} calls={}",
            stats.fallback_work as f64 / ferrite_compositor::software::UNITS_PER_MS as f64,
            stats.degraded,
            fallback.layers,
            fallback.layer_pixels as f64 / 1e6,
            driver.cache.bytes() as f64 / 1e6,
            stats.items_drawn,
            backend.calls,
        );
    }
    let min = times.iter().cloned().fold(f64::MAX, f64::min);
    let max = times.iter().cloned().fold(0.0, f64::max);
    println!(
        "{:<20} n={size:<6} min {min:>9.1} ms  max {max:>9.1} ms  (index {index_ms:.1} ms)  {last}",
        sc.name
    );
}

/// The whole list rasterized as one layer by the software backend with no
/// cap: what the work really costs in time (min of `RUNS`, default 5) and
/// what the counter says it costs, in ms-eq, for calibrating the weights.
fn raw(sc: &Scenario, size: usize) {
    let dl = (sc.build)(size);
    let runs: usize = std::env::var("RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let mut best = f64::MAX;
    let mut work = 0;
    let mut pixels = 0u64;
    for _ in 0..runs {
        let mut raster = SoftwareRasterizer::new(Arc::new(AhemFont));
        // `CAP` (ms-eq) forces the cheaper forms: 20 for half resolution...
        let cap = std::env::var("CAP")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX / 8, |ms| {
                ms * ferrite_compositor::software::UNITS_PER_MS
            });
        raster.set_work_cap(cap);
        let started = Instant::now();
        let layer = raster.rasterize(&dl.items, &dl.images, &Transform2D::IDENTITY, VIEW, 2.0);
        best = best.min(started.elapsed().as_secs_f64() * 1e3);
        work = raster.work_done();
        pixels = layer
            .map(|l| u64::from(l.width) * u64::from(l.height))
            .unwrap_or(0);
    }
    let ms_eq = work as f64 / ferrite_compositor::software::UNITS_PER_MS as f64;
    println!(
        "{:<26} real min {best:>7.1} ms  counted {ms_eq:>7.1} ms-eq  ({:.1} ns/px real, {:.1} counted)",
        sc.name,
        best * 1e6 / pixels.max(1) as f64,
        ms_eq * 1e6 / pixels.max(1) as f64,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = scenarios();
    if args.first().map(String::as_str) == Some("raw") {
        let size = args.get(2).and_then(|a| a.parse().ok());
        for s in all.iter().filter(|s| {
            args.get(1)
                .is_none_or(|n| n == "all" && s.name.starts_with("honest") || *n == s.name)
        }) {
            raw(s, size.unwrap_or(s.size));
        }
        return;
    }
    match args.first().map(String::as_str) {
        None | Some("list") => {
            for s in &all {
                println!("{} (default size {})", s.name, s.size);
            }
        }
        Some("all") => {
            for s in &all {
                run(s, s.size);
            }
        }
        Some(name) => {
            let Some(sc) = all.iter().find(|s| s.name == name) else {
                eprintln!("unknown scenario {name}");
                return;
            };
            let size = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(sc.size);
            run(sc, size);
        }
    }
}
