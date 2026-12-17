//! The tiny-skia software backend: the reference renderer.
//!
//! It implements every [`Compositor`] capability and is used for headless
//! rendering (`--screenshot`), for every reftest (deterministic and
//! GPU-independent: the same input always produces bit-identical pixels) and
//! for the GPUI backend's fallback layers via [`SoftwareRasterizer`].
//!
//! - [`SoftwareCompositor`]: the [`Compositor`] implementation (transform,
//!   clip and compositing-group stacks; every display item per CSS).
//! - [`SoftwareRasterizer`]: the [`FallbackRasterizer`] the driver uses to
//!   turn a display-item range into a premultiplied [`RasterLayer`].
//! - [`render`], [`render_pixmap`], [`render_to_png`]: one-shot rendering of a
//!   [`DisplayList`]; [`diff_images`] compares two renders.
//!
//! Robustness: non-finite geometry is skipped, surfaces are capped at
//! [`MAX_SURFACE_EDGE`] per edge and [`MAX_SURFACE_PIXELS`] in total (larger
//! frames render at a reduced scale), blur radii, group nesting and clip-mask
//! memory are bounded, and unbalanced push/pop calls are tolerated.

mod blend;
mod blur;
mod border;
mod compositor;
mod filter;
mod geom;
mod gradient;
mod image_cache;
mod output;
mod resample;
mod shadow;
mod target;
mod text;
pub mod work;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, GlyphRasterizer, Rect, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, DisplayItem, DisplayList, Filter, GlyphRun,
    ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
};
use tiny_skia::{Pixmap, Transform};

use crate::backend::{Capabilities, Compositor, FallbackRasterizer, FrameParams, RasterLayer};
use crate::driver::Driver;

pub use compositor::{MAX_GROUP_DEPTH, SoftwareCompositor};
pub use output::{DiffStats, PngError, Rgba8Image, diff_images};
pub use work::{FRAME_CAP, LAYER_CAP, UNITS_PER_MS};

use compositor::{FrameSetup, fit_surface};
use geom::{is_usable, to_ts};

/// Largest output surface edge in device pixels.
pub const MAX_SURFACE_EDGE: u32 = 16384;
/// Largest output surface in device pixels (128 MiB of RGBA).
pub const MAX_SURFACE_PIXELS: u64 = 1 << 25;

/// A fallback rasterizer that never rasterizes: the software backend
/// supports everything natively, so the driver never asks.
struct NoFallback;

impl FallbackRasterizer for NoFallback {
    fn rasterize(
        &mut self,
        _items: &[DisplayItem],
        _images: &BTreeMap<ImageKey, Arc<ImageData>>,
        _transform: &Transform2D,
        _bounds: Rect,
        _scale: f32,
    ) -> Option<RasterLayer> {
        None
    }
}

/// Forwards to a [`SoftwareCompositor`] but substitutes fixed frame
/// geometry for `begin_frame` (layer-space output for fallback layers).
struct FixedFrame<'a> {
    inner: &'a mut SoftwareCompositor,
    setup: FrameSetup,
}

impl Compositor for FixedFrame<'_> {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn begin_frame(&mut self, _params: &FrameParams) {
        self.inner.begin_frame_with(self.setup);
    }
    fn end_frame(&mut self) {
        self.inner.end_frame();
    }
    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color) {
        self.inner.fill_rect(rect, radii, color);
    }
    fn draw_border(&mut self, border: &Border) {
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
        self.inner
            .draw_image(key, image, rect, clip, radii, rendering);
    }
    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii) {
        self.inner.push_clip(rect, radii);
    }
    fn push_clip_path(&mut self, path: &ferrite_paint::display_list::ClipPath) {
        self.inner.push_clip_path(path);
    }
    fn push_text_clip(&mut self, runs: &[GlyphRun], bounds: Rect) {
        self.inner.push_text_clip(runs, bounds);
    }
    fn pop_clip(&mut self) {
        self.inner.pop_clip();
    }
    fn push_transform(&mut self, t: &Transform2D) {
        self.inner.push_transform(t);
    }
    fn pop_transform(&mut self) {
        self.inner.pop_transform();
    }
    fn push_group(&mut self, bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]) {
        self.inner.push_group(bounds, opacity, blend, filters);
    }
    fn pop_group(&mut self) {
        self.inner.pop_group();
    }
    fn draw_layer(&mut self, id: u64, layer: &RasterLayer, dest: Rect, opacity: f32) {
        self.inner.draw_layer(id, layer, dest, opacity);
    }
}

/// Cheap 64-bit content hash of layer pixels (change detection only).
fn pixel_hash(data: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    // Four independent chains (a layer is megabytes: one multiply chain is
    // latency-bound), then combined.
    let mut lanes = [
        0xCBF2_9CE4_8422_2325 ^ data.len() as u64,
        0x8422_2325_CBF2_9CE4,
        0x9CE4_8422_2325_CBF2,
        0x2325_CBF2_9CE4_8422,
    ];
    let (blocks, rest) = data.as_chunks::<32>();
    for block in blocks {
        for (lane, w) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = (*lane ^ u64::from_le_bytes(*w))
                .wrapping_mul(K)
                .rotate_left(29);
        }
    }
    let mut h = lanes
        .iter()
        .fold(0u64, |h, l| (h ^ l).wrapping_mul(K).rotate_left(29));
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(K).rotate_left(29);
    }
    h
}

/// The software [`FallbackRasterizer`]: renders display-item ranges into
/// premultiplied [`RasterLayer`]s with its own [`Driver`] and caches.
pub struct SoftwareRasterizer {
    compositor: SoftwareCompositor,
    driver: Driver,
    cap: u64,
}

impl SoftwareRasterizer {
    pub fn new(glyphs: Arc<dyn GlyphRasterizer>) -> Self {
        Self {
            compositor: SoftwareCompositor::new(glyphs),
            driver: Driver::for_layers(),
            cap: LAYER_CAP,
        }
    }

    /// Drop cached glyph bitmaps and uploaded images.
    pub fn clear_caches(&mut self) {
        self.compositor.clear_caches();
    }
}

impl FallbackRasterizer for SoftwareRasterizer {
    fn set_work_cap(&mut self, cap: u64) {
        self.cap = cap;
    }

    fn work_done(&self) -> u64 {
        self.compositor.work_spent()
    }

    fn work_refused(&self) -> bool {
        self.compositor.work_refused()
    }

    fn work_dropped(&self) -> bool {
        self.compositor.work_dropped()
    }

    /// Pixel (0,0) of the result is `bounds.origin`; the layer spans exactly
    /// `bounds` (its pixel size is `bounds.size × scale` rounded up, reduced
    /// uniformly if it would exceed the surface limits — `RasterLayer::scale`
    /// reports the scale used).
    fn rasterize(
        &mut self,
        items: &[DisplayItem],
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        transform: &Transform2D,
        bounds: Rect,
        scale: f32,
    ) -> Option<RasterLayer> {
        if !bounds.is_finite() || bounds.is_empty() {
            return None;
        }
        let t = to_ts(transform);
        if !is_usable(&t) {
            return None;
        }
        // Honour small scales: the driver shrinks huge layers on purpose.
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.min(64.0)
        } else {
            1.0
        };
        let (s, w, h) = fit_surface(bounds.width(), bounds.height(), scale);
        let sx = w as f32 / bounds.width();
        let sy = h as f32 / bounds.height();
        let base =
            Transform::from_row(sx, 0.0, 0.0, sy, -bounds.x() * sx, -bounds.y() * sy).pre_concat(t);
        // The driver culls in the items' own space.
        let viewport = transform.inverse()?.outer_rect(&bounds);
        let setup = FrameSetup {
            width: w,
            height: h,
            scale: s,
            base,
            clear: Color::TRANSPARENT,
        };
        let params = FrameParams {
            viewport,
            scale: s,
            clear_color: Color::TRANSPARENT,
        };
        self.compositor.set_work_cap(self.cap);
        let mut frame = FixedFrame {
            inner: &mut self.compositor,
            setup,
        };
        self.driver.composite_items(
            items,
            images,
            &params,
            &HashMap::new(),
            &mut frame,
            &mut NoFallback,
        );
        let pm = self.compositor.take_pixmap()?;
        let (width, height) = (pm.width(), pm.height());
        let pixels = pm.take();
        let content_hash = pixel_hash(&pixels);
        Some(RasterLayer {
            width,
            height,
            pixels: Arc::new(pixels),
            scale: s,
            content_hash,
        })
    }
}

/// Render `list` into a premultiplied pixmap of `viewport × scale` device
/// pixels (see [`SoftwareCompositor::device_scale`] for the size caps).
/// `params.clear_color` is painted first; the display list's
/// `canvas_color` is *not* painted (callers fold it into `clear_color`, as
/// for every backend).
pub fn render_pixmap(
    list: &DisplayList,
    params: &FrameParams,
    glyphs: Arc<dyn GlyphRasterizer>,
) -> Option<Pixmap> {
    let mut c = SoftwareCompositor::new(glyphs);
    Driver::new().composite(list, params, &HashMap::new(), &mut c, &mut NoFallback);
    c.take_pixmap()
}

/// Render `list` to a straight-alpha RGBA8 image (the form used for diffing).
pub fn render(
    list: &DisplayList,
    params: &FrameParams,
    glyphs: Arc<dyn GlyphRasterizer>,
) -> Rgba8Image {
    match render_pixmap(list, params, glyphs) {
        Some(pm) => Rgba8Image::from_pixmap(&pm),
        None => {
            let s = FrameSetup::for_params(params);
            Rgba8Image::new(s.width, s.height)
        }
    }
}

/// Render `list` and encode it as a PNG.
pub fn render_to_png(
    list: &DisplayList,
    params: &FrameParams,
    glyphs: Arc<dyn GlyphRasterizer>,
) -> Result<Vec<u8>, PngError> {
    render(list, params, glyphs).encode_png()
}
