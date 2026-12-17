//! Harness for the display list and the software compositor.
//!
//! A byte-driven generator builds a [`DisplayList`] containing every
//! [`DisplayItem`] kind with arbitrary `f32`s (NaN, ±inf, huge, tiny and raw
//! bit patterns included), arbitrary push/pop nesting (balanced or not),
//! image-table entries (valid, missing and inconsistent), filters, clip
//! paths (arbitrary, rectangles and ellipses), text clips, sticky frames
//! (root and nested scrollers) and isolated stacking contexts. The
//! list is validated, diffed, rendered by the software backend at a small
//! viewport, and composited again through the shared [`Driver`] onto a
//! backend with fuzzer-chosen [`Capabilities`] so that fallback layers (the
//! GPUI path) and the layer cache run too.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ferrite_compositor::driver::is_leaf_native;
use ferrite_compositor::software::{
    MAX_SURFACE_EDGE, MAX_SURFACE_PIXELS, SoftwareCompositor, SoftwareRasterizer, render,
};
use ferrite_compositor::{Capabilities, Compositor, Driver, FrameParams, RasterLayer};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{
    Color, CornerRadii, FontId, GlyphId, GlyphRasterizer, Point, Rect, Size, Transform2D,
};
use ferrite_paint::display_list::{ClipPath, FillRule, PathVerb, StickyFrame};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, ScrollId, StackingContext,
};

use crate::reader::ByteReader;

/// Most items in one list (keeps each run fast; nesting still goes deep).
const MAX_ITEMS: usize = 96;
/// Device scales: realistic ones plus values the compositor must sanitize.
const SCALES: [f32; 10] = [
    1.0,
    2.0,
    0.5,
    1.5,
    3.0,
    f32::NAN,
    0.0,
    -1.0,
    f32::INFINITY,
    1e-9,
];

const BORDER_STYLES: [BorderStyle; 10] = [
    BorderStyle::None,
    BorderStyle::Hidden,
    BorderStyle::Solid,
    BorderStyle::Dotted,
    BorderStyle::Dashed,
    BorderStyle::Double,
    BorderStyle::Groove,
    BorderStyle::Ridge,
    BorderStyle::Inset,
    BorderStyle::Outset,
];

const BLEND_MODES: [BlendMode; 16] = [
    BlendMode::Normal,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::HardLight,
    BlendMode::SoftLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];

struct Gen<'r, 'a> {
    r: &'r mut ByteReader<'a>,
    keys: Vec<ImageKey>,
}

impl Gen<'_, '_> {
    fn point(&mut self) -> Point {
        Point::new(self.r.f32(), self.r.f32())
    }

    fn size(&mut self) -> Size {
        Size::new(self.r.small_f32() * 4.0, self.r.small_f32() * 4.0)
    }

    fn rect(&mut self) -> Rect {
        Rect::new(self.r.f32(), self.r.f32(), self.r.f32(), self.r.f32())
    }

    fn color(&mut self) -> Color {
        if self.r.u8() < 200 {
            Color::from_rgba8(self.r.u8(), self.r.u8(), self.r.u8(), self.r.u8())
        } else {
            Color::new(
                self.r.unit_f32(),
                self.r.unit_f32(),
                self.r.unit_f32(),
                self.r.unit_f32(),
            )
        }
    }

    fn radii(&mut self) -> CornerRadii {
        match self.r.u8() % 4 {
            0 | 1 => CornerRadii::ZERO,
            2 => CornerRadii::uniform(self.r.small_f32()),
            _ => CornerRadii {
                top_left: Size::new(self.r.small_f32(), self.r.small_f32()),
                top_right: Size::new(self.r.small_f32(), self.r.small_f32()),
                bottom_right: Size::new(self.r.small_f32(), self.r.small_f32()),
                bottom_left: Size::new(self.r.small_f32(), self.r.small_f32()),
            },
        }
    }

    fn side(&mut self) -> BorderSide {
        BorderSide {
            width: self.r.small_f32(),
            color: self.color(),
            style: self.r.pick(&BORDER_STYLES).copied().unwrap_or_default(),
        }
    }

    fn stops(&mut self) -> Vec<GradientStop> {
        let n = self.r.below(9);
        let mut offset = 0.0f32;
        (0..n)
            .map(|_| {
                // Mostly monotonic offsets (what paint produces), sometimes not.
                offset = if self.r.u8() < 220 {
                    (offset + self.r.unit_f32().abs() * 0.5).min(1.0)
                } else {
                    self.r.f32()
                };
                GradientStop {
                    offset,
                    color: self.color(),
                }
            })
            .collect()
    }

    fn extend(&mut self) -> ExtendMode {
        if self.r.bool() {
            ExtendMode::Repeat
        } else {
            ExtendMode::Clamp
        }
    }

    fn transform(&mut self) -> Transform2D {
        match self.r.u8() % 8 {
            0 | 1 => Transform2D::IDENTITY,
            2 => Transform2D::translation(self.r.f32(), self.r.f32()),
            3 => Transform2D::scaling(self.r.unit_f32() * 4.0, self.r.unit_f32() * 4.0),
            4 => Transform2D::rotation(self.r.f32()),
            5 => Transform2D::skew(self.r.unit_f32(), self.r.unit_f32()),
            _ => Transform2D::new(
                self.r.f32(),
                self.r.f32(),
                self.r.f32(),
                self.r.f32(),
                self.r.f32(),
                self.r.f32(),
            ),
        }
    }

    fn filter(&mut self) -> Filter {
        let v = self.r.small_f32();
        match self.r.u8() % 10 {
            0 => Filter::Blur(v),
            1 => Filter::Brightness(v),
            2 => Filter::Contrast(v),
            3 => Filter::Grayscale(v),
            4 => Filter::HueRotate(self.r.f32()),
            5 => Filter::Invert(v),
            6 => Filter::Opacity(v),
            7 => Filter::Saturate(v),
            8 => Filter::Sepia(v),
            _ => Filter::DropShadow {
                offset: self.point(),
                blur: v,
                color: self.color(),
            },
        }
    }

    fn glyph_run(&mut self) -> GlyphRun {
        let n = self.r.below(24);
        let size = match self.r.u8() % 6 {
            0 => self.r.f32(),
            _ => f32::from(self.r.u8() % 48),
        };
        let origin = self.point();
        let glyphs = (0..n)
            .map(|i| {
                let id = match self.r.u8() % 4 {
                    0 => self.r.u32(),
                    _ => u32::from(b'A' + self.r.u8() % 58),
                };
                let x = if self.r.u8() < 240 {
                    origin.x + i as f32 * size
                } else {
                    self.r.f32()
                };
                Glyph {
                    id: GlyphId(id),
                    origin: Point::new(x, origin.y),
                }
            })
            .collect();
        GlyphRun {
            font: FontId(u32::from(self.r.u8() % 3)),
            size,
            color: self.color(),
            glyphs,
            bounds: self.rect(),
            is_color: self.r.u8() > 230,
        }
    }

    fn stacking_context(&mut self) -> StackingContext {
        let filters = (0..self.r.below(4)).map(|_| self.filter()).collect();
        let bounds = self.rect();
        let transform = self.transform();
        let opacity = if self.r.bool() {
            1.0
        } else {
            self.r.unit_f32()
        };
        let blend_mode = self.r.pick(&BLEND_MODES).copied().unwrap_or_default();
        let id = u64::from(self.r.u8());
        StackingContext {
            bounds,
            transform,
            opacity,
            blend_mode,
            filters,
            id,
            // Ids 0xf0.. are fixed contexts (honoured at the top level,
            // ignored when nested), ids x9 isolated ones. Derived from the id
            // byte so that existing corpora decode to the same lists.
            fixed: id >= 0xf0,
            isolate: id & 0x0f == 0x09,
        }
    }

    /// A small coordinate (what paint produces) or, rarely, a hostile one.
    fn coord(&mut self) -> f32 {
        if self.r.u8() < 240 {
            f32::from(self.r.u8() % 160) - 16.0
        } else {
            self.r.f32()
        }
    }

    fn small_point(&mut self) -> Point {
        Point::new(self.coord(), self.coord())
    }

    fn small_rect(&mut self) -> Rect {
        Rect::new(
            self.coord(),
            self.coord(),
            f32::from(self.r.u8() % 128),
            f32::from(self.r.u8() % 128),
        )
    }

    /// A clip path: an arbitrary one, or a rectangle or an ellipse (which
    /// the driver turns into ordinary clips). Its bounds are usually the
    /// true ones, sometimes arbitrary (nothing guarantees them to a
    /// compositor).
    fn clip_path(&mut self) -> ClipPath {
        let verbs = match self.r.u8() % 4 {
            0 => {
                let r = self.small_rect();
                vec![
                    PathVerb::MoveTo(Point::new(r.min_x(), r.min_y())),
                    PathVerb::LineTo(Point::new(r.max_x(), r.min_y())),
                    PathVerb::LineTo(Point::new(r.max_x(), r.max_y())),
                    PathVerb::LineTo(Point::new(r.min_x(), r.max_y())),
                    PathVerb::Close,
                ]
            }
            1 => {
                let c = self.small_point();
                let (rx, ry) = (
                    f32::from(self.r.u8() % 64) + 1.0,
                    f32::from(self.r.u8() % 64) + 1.0,
                );
                let (kx, ky) = (rx * 0.552_284_8, ry * 0.552_284_8);
                let p = |x: f32, y: f32| Point::new(c.x + x, c.y + y);
                vec![
                    PathVerb::MoveTo(p(rx, 0.0)),
                    PathVerb::CubicTo(p(rx, ky), p(kx, ry), p(0.0, ry)),
                    PathVerb::CubicTo(p(-kx, ry), p(-rx, ky), p(-rx, 0.0)),
                    PathVerb::CubicTo(p(-rx, -ky), p(-kx, -ry), p(0.0, -ry)),
                    PathVerb::CubicTo(p(kx, -ry), p(rx, -ky), p(rx, 0.0)),
                    PathVerb::Close,
                ]
            }
            _ => (0..self.r.below(12))
                .map(|_| match self.r.u8() % 6 {
                    0 => PathVerb::MoveTo(self.small_point()),
                    1 | 2 => PathVerb::LineTo(self.small_point()),
                    3 => PathVerb::QuadTo(self.small_point(), self.small_point()),
                    4 => PathVerb::CubicTo(
                        self.small_point(),
                        self.small_point(),
                        self.small_point(),
                    ),
                    _ => PathVerb::Close,
                })
                .collect(),
        };
        let bounds = if self.r.u8() < 220 {
            let mut min = Point::new(f32::INFINITY, f32::INFINITY);
            let mut max = Point::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
            let mut add = |q: &Point| {
                min = Point::new(min.x.min(q.x), min.y.min(q.y));
                max = Point::new(max.x.max(q.x), max.y.max(q.y));
            };
            for v in &verbs {
                match v {
                    PathVerb::MoveTo(a) | PathVerb::LineTo(a) => add(a),
                    PathVerb::QuadTo(a, b) => {
                        add(a);
                        add(b);
                    }
                    PathVerb::CubicTo(a, b, c) => {
                        add(a);
                        add(b);
                        add(c);
                    }
                    PathVerb::Close => {}
                }
            }
            Rect::from_points(min, max)
        } else {
            self.rect()
        };
        ClipPath {
            verbs,
            fill_rule: if self.r.bool() {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            },
            bounds,
        }
    }

    fn inset(&mut self) -> Option<f32> {
        match self.r.u8() % 4 {
            0 | 1 => None,
            2 => Some(f32::from(self.r.u8() % 32)),
            _ => Some(self.r.f32()),
        }
    }

    /// A sticky frame of the root viewport or of one of the scroll ids the
    /// generator uses.
    fn sticky_frame(&mut self) -> StickyFrame {
        let scroll = match self.r.u8() % 3 {
            0 => None,
            _ => Some(ScrollId(u64::from(self.r.u8() % 4))),
        };
        let scrollport = if self.r.u8() < 64 {
            Some(self.small_rect())
        } else {
            None
        };
        let sticky_rect = self.small_rect();
        let containing_rect = if self.r.u8() < 230 {
            sticky_rect.union(&self.small_rect())
        } else {
            self.rect()
        };
        StickyFrame {
            id: u64::from(self.r.u8()),
            scroll,
            scrollport,
            sticky_rect,
            containing_rect,
            insets: [self.inset(), self.inset(), self.inset(), self.inset()],
        }
    }

    /// The items added in Milestone 3, drawn for selector bytes that used to
    /// pick extra rects (see `item`).
    fn m3_item(&mut self, sub: u8) -> DisplayItem {
        match sub & 7 {
            0..=2 => DisplayItem::PushClipPath(self.clip_path()),
            3 | 4 => DisplayItem::PushStickyFrame(self.sticky_frame()),
            5 => DisplayItem::PopStickyFrame,
            6 => DisplayItem::PopClip,
            _ => DisplayItem::PushTextClip {
                runs: (0..self.r.below(3)).map(|_| self.glyph_run()).collect(),
                bounds: self.rect(),
            },
        }
    }

    fn item(&mut self) -> DisplayItem {
        let selector = self.r.u8();
        match selector % 16 {
            0 => DisplayItem::Rect {
                rect: self.rect(),
                radii: self.radii(),
                color: self.color(),
            },
            1 => DisplayItem::Border(Border {
                rect: self.rect(),
                radii: self.radii(),
                top: self.side(),
                right: self.side(),
                bottom: self.side(),
                left: self.side(),
            }),
            2 => DisplayItem::LinearGradient(LinearGradient {
                rect: self.rect(),
                radii: self.radii(),
                start: self.point(),
                end: self.point(),
                stops: self.stops(),
                extend: self.extend(),
            }),
            3 => DisplayItem::RadialGradient(RadialGradient {
                rect: self.rect(),
                radii: self.radii(),
                center: self.point(),
                radius_x: self.r.f32(),
                radius_y: self.r.f32(),
                stops: self.stops(),
                extend: self.extend(),
            }),
            4 => DisplayItem::ConicGradient(ConicGradient {
                rect: self.rect(),
                radii: self.radii(),
                center: self.point(),
                angle: self.r.f32(),
                stops: self.stops(),
                extend: self.extend(),
            }),
            5 => DisplayItem::BoxShadow(BoxShadow {
                rect: self.rect(),
                radii: self.radii(),
                offset: self.point(),
                blur_radius: self.r.small_f32(),
                spread: self.r.f32(),
                color: self.color(),
                inset: self.r.bool(),
            }),
            6 => DisplayItem::Text(self.glyph_run()),
            7 => {
                let key = match self.keys.get(self.r.below(self.keys.len() + 1)) {
                    Some(&k) => k,
                    // A key missing from the image table.
                    None => ImageKey(u64::from(self.r.u8()) + 1000),
                };
                DisplayItem::Image {
                    rect: self.rect(),
                    clip: self.rect(),
                    radii: self.radii(),
                    image: key,
                    rendering: match self.r.u8() % 3 {
                        0 => ImageRendering::Auto,
                        1 => ImageRendering::Smooth,
                        _ => ImageRendering::Pixelated,
                    },
                }
            }
            8 => DisplayItem::PushClip {
                rect: self.rect(),
                radii: self.radii(),
            },
            9 => DisplayItem::PopClip,
            10 => DisplayItem::PushStackingContext(self.stacking_context()),
            11 => DisplayItem::PopStackingContext,
            12 => DisplayItem::PushScrollFrame {
                id: ScrollId(u64::from(self.r.u8() % 4)),
                clip: self.rect(),
                content_size: self.size(),
                offset: self.point(),
            },
            13 => DisplayItem::PopScrollFrame,
            // Clip paths, text clips and sticky frames take the upper half of the bytes
            // that pick extra rects (one item in sixteen), so most existing
            // corpus entries decode as before.
            _ if selector >= 0x80 => self.m3_item(selector >> 4),
            // Extra weight on plain rects so lists actually paint pixels.
            _ => DisplayItem::Rect {
                rect: Rect::new(
                    f32::from(self.r.u8() % 128),
                    f32::from(self.r.u8() % 128),
                    f32::from(self.r.u8() % 64),
                    f32::from(self.r.u8() % 64),
                ),
                radii: self.radii(),
                color: self.color(),
            },
        }
    }
}

/// Image-table entries: valid images, plus (rarely) records whose declared
/// size does not match their buffer, which `ImageData::new` would reject
/// but which can still be constructed (and will cross an IPC boundary).
fn images(r: &mut ByteReader<'_>) -> BTreeMap<ImageKey, Arc<ImageData>> {
    let mut table = BTreeMap::new();
    for k in 0..r.below(4) {
        let w = u32::from(r.u8() % 17);
        let h = u32::from(r.u8() % 17);
        let image = if r.u8() < 240 {
            let len = (w * h * 4) as usize;
            let rgba: Vec<u8> = (0..len).map(|i| r.u8().wrapping_add(i as u8)).collect();
            ImageData::new(w, h, rgba)
        } else {
            // Inconsistent record: claimed size up to 65535², tiny buffer.
            Some(ImageData {
                width: u32::from(r.u16()),
                height: u32::from(r.u16()),
                rgba: vec![0x7f; r.below(64)],
            })
        };
        if let Some(image) = image {
            table.insert(ImageKey(k as u64), Arc::new(image));
        }
    }
    table
}

pub fn capabilities(bits: u16) -> Capabilities {
    let bit = |i: u16| bits & (1 << i) != 0;
    Capabilities {
        rounded_clips: bit(0),
        non_axis_aligned_transforms: bit(1),
        scale_transforms: bit(2),
        group_opacity: bit(3),
        blend_modes: bit(4),
        filters: bit(5),
        multi_stop_linear_gradients: bit(6),
        radial_gradients: bit(7),
        conic_gradients: bit(8),
        complex_borders: bit(9),
        elliptical_radii: bit(10),
        per_side_solid_borders: bit(11),
        pixelated_images: bit(12),
        path_clips: bit(13),
        text_clips: bit(14),
    }
}

/// A software compositor that claims only some capabilities, standing in
/// for the GPUI backend: everything it lacks goes through fallback layers.
pub struct Limited {
    pub inner: SoftwareCompositor,
    pub caps: Capabilities,
    pub layers_drawn: usize,
    /// Transforms currently pushed (viewport transforms included).
    transforms: usize,
}

impl Limited {
    pub fn new(glyphs: Arc<dyn GlyphRasterizer>, caps: Capabilities) -> Self {
        Self {
            inner: SoftwareCompositor::new(glyphs),
            caps,
            layers_drawn: 0,
            transforms: 0,
        }
    }
}

impl Compositor for Limited {
    fn capabilities(&self) -> Capabilities {
        self.caps
    }
    fn begin_frame(&mut self, params: &FrameParams) {
        self.transforms = 0;
        self.inner.begin_frame(params);
    }
    fn end_frame(&mut self) {
        self.inner.end_frame();
    }
    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color) {
        self.inner.fill_rect(rect, radii, color);
    }
    fn draw_border(&mut self, border: &Border) {
        assert!(
            is_leaf_native(&DisplayItem::Border(*border), &self.caps),
            "driver drew {border:?} natively on a backend with {:?}",
            self.caps
        );
        self.inner.draw_border(border);
    }
    fn draw_linear_gradient(&mut self, g: &LinearGradient) {
        self.inner.draw_linear_gradient(g);
    }
    fn draw_radial_gradient(&mut self, g: &RadialGradient) {
        self.inner.draw_radial_gradient(g);
    }
    fn draw_conic_gradient(&mut self, g: &ConicGradient) {
        self.inner.draw_conic_gradient(g);
    }
    fn draw_box_shadow(&mut self, s: &BoxShadow) {
        self.inner.draw_box_shadow(s);
    }
    fn draw_glyphs(&mut self, run: &GlyphRun) {
        self.inner.draw_glyphs(run);
    }
    fn draw_image(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        rect: Rect,
        clip: Rect,
        radii: &CornerRadii,
        rendering: ImageRendering,
    ) {
        assert!(
            rendering != ImageRendering::Pixelated || self.caps.pixelated_images,
            "driver drew a pixelated image on a backend without pixelated_images"
        );
        self.inner
            .draw_image(key, image, rect, clip, radii, rendering);
    }
    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii) {
        assert!(
            radii.is_zero() || self.caps.rounded_clips,
            "driver pushed a rounded clip on a backend without rounded_clips"
        );
        self.inner.push_clip(rect, radii);
    }
    fn push_clip_path(&mut self, path: &ClipPath) {
        assert!(
            self.caps.path_clips,
            "driver pushed a clip path on a backend without path_clips"
        );
        self.inner.push_clip_path(path);
    }
    fn push_text_clip(&mut self, runs: &[GlyphRun], bounds: Rect) {
        assert!(
            self.caps.text_clips,
            "driver pushed a text clip on a backend without text_clips"
        );
        self.inner.push_text_clip(runs, bounds);
    }
    fn pop_clip(&mut self) {
        self.inner.pop_clip();
    }
    fn push_transform(&mut self, t: &Transform2D) {
        // Compositor::push_transform: "Only called with transforms the
        // backend's capabilities allow."
        assert!(
            self.caps.non_axis_aligned_transforms
                || t.is_translation()
                || (t.is_axis_aligned() && self.caps.scale_transforms),
            "driver pushed {t:?} on a backend with {:?}",
            self.caps
        );
        self.transforms += 1;
        self.inner.push_transform(t);
    }
    fn pop_transform(&mut self) {
        self.transforms = self.transforms.saturating_sub(1);
        self.inner.pop_transform();
    }
    fn push_viewport_transform(&mut self, scroll: Point) {
        // Compositor::push_viewport_transform: "Only called at the top level
        // of a frame (no transform pushed)".
        assert_eq!(
            self.transforms, 0,
            "driver entered viewport space with transforms pushed"
        );
        self.transforms += 1;
        self.inner.push_viewport_transform(scroll);
    }
    fn push_group(&mut self, bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]) {
        assert!(
            filters.is_empty() || self.caps.filters,
            "driver pushed filters on a backend without filters"
        );
        assert!(
            blend == BlendMode::Normal || self.caps.blend_modes,
            "driver pushed a blend mode on a backend without blend_modes"
        );
        self.inner.push_group(bounds, opacity, blend, filters);
    }
    fn pop_group(&mut self) {
        self.inner.pop_group();
    }
    fn draw_layer(&mut self, id: u64, layer: &RasterLayer, dest: Rect, opacity: f32) {
        assert_eq!(
            layer.pixels.len() as u64,
            u64::from(layer.width) * u64::from(layer.height) * 4,
            "fallback layer buffer does not match its size"
        );
        self.layers_drawn += 1;
        self.inner.draw_layer(id, layer, dest, opacity);
    }
}

/// Everything the generator derives from one input.
pub struct Scene {
    /// Header flags: bit 0 balance the list, bit 1 determinism check, bit 7
    /// degenerate viewport.
    pub header: u8,
    pub list: DisplayList,
    pub params: FrameParams,
    pub caps: Capabilities,
    pub scroll: HashMap<ScrollId, Point>,
}

/// Decodes fuzzer bytes into a [`Scene`] (see the module docs).
pub fn generate(data: &[u8]) -> Scene {
    let mut r = ByteReader::new(data);
    let header = r.u8();
    let scale = SCALES.get(r.below(SCALES.len())).copied().unwrap_or(1.0);
    let viewport = if header & 0x80 == 0 {
        Rect::new(
            f32::from(r.u8() % 64) - 16.0,
            f32::from(r.u8() % 64) - 16.0,
            f32::from(r.u8() % 129),
            f32::from(r.u8() % 129),
        )
    } else {
        // Degenerate viewports (never huge finite ones: rendering those is
        // bounded by MAX_SURFACE_PIXELS but slow, and covered by unit tests).
        match r.u8() % 4 {
            0 => Rect::new(f32::NAN, 0.0, 64.0, 64.0),
            1 => Rect::new(0.0, 0.0, f32::INFINITY, 32.0),
            2 => Rect::new(0.0, 0.0, -10.0, 32.0),
            _ => Rect::new(1e30, -1e30, 16.0, 16.0),
        }
    };
    let caps = capabilities(r.u16());
    let table = images(&mut r);
    let mut list = DisplayList::new(
        Size::new(r.f32(), r.f32()),
        Color::from_rgba8(r.u8(), r.u8(), r.u8(), 255),
    );
    let mut gen_ = Gen {
        r: &mut r,
        keys: table.keys().copied().collect(),
    };
    let n = gen_.r.below(MAX_ITEMS + 1);
    for _ in 0..n {
        let item = gen_.item();
        list.push(item);
    }
    if header & 1 != 0 {
        // Balance the list so whole structural ranges (and their fallback
        // layers) are exercised, not just the unbalanced-input paths.
        let mut open = Vec::new();
        for item in &list.items {
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. } => open.push(DisplayItem::PopClip),
                DisplayItem::PushStackingContext(_) => open.push(DisplayItem::PopStackingContext),
                DisplayItem::PushScrollFrame { .. } => open.push(DisplayItem::PopScrollFrame),
                DisplayItem::PushStickyFrame(_) => open.push(DisplayItem::PopStickyFrame),
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
                    open.pop();
                }
                _ => {}
            }
        }
        while let Some(pop) = open.pop() {
            list.push(pop);
        }
    }
    let scroll: HashMap<ScrollId, Point> = (0..gen_.r.below(3))
        .map(|i| (ScrollId(i as u64), gen_.point()))
        .collect();
    list.images = table;
    Scene {
        header,
        list,
        params: FrameParams {
            viewport,
            scale,
            clear_color: Color::WHITE,
        },
        caps,
        scroll,
    }
}

/// `compositor_display_list`: the whole input drives the generator.
pub fn display_list(data: &[u8]) {
    let Scene {
        header,
        list,
        params,
        caps,
        scroll,
    } = generate(data);

    // Vocabulary-level checks never panic.
    let _ = list.validate();
    for item in &list.items {
        let _ = item.paint_bounds();
    }
    let mut other = list.clone();
    if let Some(first) = other.items.first_mut() {
        *first = DisplayItem::PopClip;
    }
    let _ = list.diff_bounds(&other);
    let _ = other.diff_bounds(&list);

    composite_checks(header, list, &params, caps, &scroll);
}

/// The software and driver checks of [`display_list`] on one list (`header`
/// bit 1: determinism check): surface limits, fallback layers and the layer
/// cache through `caps`, and the indexed walk against the plain one.
pub fn composite_checks(
    header: u8,
    list: DisplayList,
    params: &FrameParams,
    caps: Capabilities,
    scroll: &HashMap<ScrollId, Point>,
) {
    let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);

    // A non-finite viewport renders an empty surface (FrameSetup::for_params
    // maps it to Rect::ZERO); the driver must not draw or rasterize anything
    // for it either (checked below).
    let degenerate = !params.viewport.is_finite();

    // The software backend renders everything natively.
    let image = render(&list, params, glyphs.clone());
    assert!(
        image.width <= MAX_SURFACE_EDGE
            && image.height <= MAX_SURFACE_EDGE
            && u64::from(image.width) * u64::from(image.height) <= MAX_SURFACE_PIXELS,
        "surface {}x{} exceeds the limits",
        image.width,
        image.height
    );
    assert_eq!(
        image.data.len() as u64,
        u64::from(image.width) * u64::from(image.height) * 4
    );
    if header & 2 != 0 {
        // Determinism: the same input renders bit-identically.
        let again = render(&list, params, glyphs.clone());
        assert!(image == again, "software rendering is not deterministic");
    }

    // The driver with a capability-limited backend: fallback layers, the
    // layer cache (second frame) and scroll offsets.
    let mut backend = Limited::new(glyphs.clone(), caps);
    let mut fallback = SoftwareRasterizer::new(glyphs.clone());
    let mut driver = Driver::new();
    let first = driver.composite(&list, params, scroll, &mut backend, &mut fallback);
    let _ = backend.inner.take_pixmap();
    let second = driver.composite(&list, params, scroll, &mut backend, &mut fallback);
    assert!(
        driver.cache.bytes() <= 256 * 1024 * 1024 + 64 * 1024 * 1024,
        "layer cache holds {} bytes",
        driver.cache.bytes()
    );
    assert_eq!(
        first.layers_rasterized + first.layers_reused,
        second.layers_rasterized + second.layers_reused,
        "the same list produced a different number of fallback layers"
    );
    if degenerate {
        assert!(
            first.items_drawn == 0 && first.layers_rasterized == 0 && backend.layers_drawn == 0,
            "non-finite viewport {:?}: driver drew {} items and rasterized {} fallback layers ({} bytes cached)",
            params.viewport,
            first.items_drawn,
            first.layers_rasterized,
            driver.cache.bytes()
        );
    }
    if let Some(pm) = backend.inner.take_pixmap() {
        assert!(u64::from(pm.width()) * u64::from(pm.height()) <= MAX_SURFACE_PIXELS);
    }

    // The indexed walk (`Driver::composite_shared`, which skips whole runs
    // of off-screen items through a `ListIndex`) must draw exactly what the
    // plain walk draws.
    let shared = Arc::new(list);
    let walk = |indexed: bool| {
        let mut backend = Limited::new(glyphs.clone(), caps);
        let mut fallback = SoftwareRasterizer::new(glyphs.clone());
        let mut driver = Driver::new();
        let stats = if indexed {
            driver.composite_shared(&shared, params, scroll, &mut backend, &mut fallback)
        } else {
            driver.composite(&shared, params, scroll, &mut backend, &mut fallback)
        };
        (stats, backend.inner.take_pixmap())
    };
    let (plain_stats, plain) = walk(false);
    let (indexed_stats, indexed) = walk(true);
    assert_eq!(
        plain_stats, indexed_stats,
        "the indexed walk composited differently"
    );
    assert!(
        plain.as_ref().map(|p| p.data()) == indexed.as_ref().map(|p| p.data()),
        "the indexed walk rendered different pixels"
    );
}
