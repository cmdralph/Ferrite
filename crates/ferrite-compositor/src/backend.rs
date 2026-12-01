//! The [`Compositor`] trait: the primitive drawing interface every backend
//! implements. The shared [`driver`](crate::driver) walks a display list and
//! issues these calls; anything a backend reports as unsupported in its
//! [`Capabilities`] is rasterized by the software backend into a
//! [`RasterLayer`] and handed back through [`Compositor::draw_layer`].
//!
//! A future dedicated GPU backend implements this trait (with every
//! capability `true`) without any change to paint or layout.

use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, Rect, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, Filter, GlyphRun, ImageData, ImageKey,
    ImageRendering, LinearGradient, RadialGradient,
};

/// Features a backend can draw natively. `false` means "route through a
/// software-rasterized fallback layer".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Clips with non-zero corner radii.
    pub rounded_clips: bool,
    /// Rotation / skew (anything that is not scale + translate).
    pub non_axis_aligned_transforms: bool,
    /// Axis-aligned scale (translation is always supported).
    pub scale_transforms: bool,
    /// True group opacity (children composited together, then faded).
    pub group_opacity: bool,
    pub blend_modes: bool,
    pub filters: bool,
    /// Linear gradients with more than two stops or a non-trivial extend mode.
    pub multi_stop_linear_gradients: bool,
    pub radial_gradients: bool,
    pub conic_gradients: bool,
    /// Borders that are not "solid with one color for all sides"
    /// (per-side colors/widths, dotted, dashed, double, groove, ridge, inset, outset).
    pub complex_borders: bool,
    /// Elliptical (non-circular) corner radii on fills, borders and shadows.
    pub elliptical_radii: bool,
}

impl Capabilities {
    pub const ALL: Capabilities = Capabilities {
        rounded_clips: true,
        non_axis_aligned_transforms: true,
        scale_transforms: true,
        group_opacity: true,
        blend_modes: true,
        filters: true,
        multi_stop_linear_gradients: true,
        radial_gradients: true,
        conic_gradients: true,
        complex_borders: true,
        elliptical_radii: true,
    };
}

/// A software-rasterized layer: premultiplied RGBA8 in *device* pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterLayer {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8, row-major, `width * height * 4` bytes.
    pub pixels: Arc<Vec<u8>>,
    /// Device pixels per CSS px the layer was rasterized at.
    pub scale: f32,
    /// Content hash used by layer caches to skip re-uploading unchanged layers.
    pub content_hash: u64,
}

/// Per-frame parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameParams {
    /// Visible region of the page canvas in CSS px (scroll position + viewport size).
    pub viewport: Rect,
    /// Device pixels per CSS px (DPI scale × page zoom).
    pub scale: f32,
    /// Canvas background color painted under everything.
    pub clear_color: Color,
}

/// Primitive drawing interface. All geometry is CSS px in the *current*
/// coordinate space (the driver maintains the transform stack via
/// `push_transform` / `pop_transform`; backends map to device pixels).
pub trait Compositor {
    fn capabilities(&self) -> Capabilities;

    fn begin_frame(&mut self, params: &FrameParams);
    fn end_frame(&mut self);

    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color);
    fn draw_border(&mut self, border: &Border);
    fn draw_linear_gradient(&mut self, gradient: &LinearGradient);
    fn draw_radial_gradient(&mut self, gradient: &RadialGradient);
    fn draw_conic_gradient(&mut self, gradient: &ConicGradient);
    fn draw_box_shadow(&mut self, shadow: &BoxShadow);
    fn draw_glyphs(&mut self, run: &GlyphRun);
    #[allow(clippy::too_many_arguments)]
    fn draw_image(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        rect: Rect,
        clip: Rect,
        radii: &CornerRadii,
        rendering: ImageRendering,
    );

    /// Intersect the clip. Radii are only non-zero if `rounded_clips` is supported.
    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii);
    fn pop_clip(&mut self);

    /// Concatenate a transform (local → parent). Only called with transforms
    /// the backend's capabilities allow.
    fn push_transform(&mut self, transform: &Transform2D);
    fn pop_transform(&mut self);

    /// Begin a compositing group. Only called when the backend supports every
    /// requested effect (`group_opacity` / `blend_modes` / `filters`).
    fn push_group(&mut self, bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]);
    fn pop_group(&mut self);

    /// Draw a pre-rasterized fallback layer so that its pixel (0,0) lands at
    /// `dest.origin` in the current space, stretched to `dest.size` (CSS px).
    /// `layer_id` is stable across frames for caching uploads.
    fn draw_layer(&mut self, layer_id: u64, layer: &RasterLayer, dest: Rect, opacity: f32);
}

/// Rasterizes a balanced sub-range of display items into a [`RasterLayer`].
/// Implemented by the software backend; used by the driver for fallbacks.
pub trait FallbackRasterizer {
    /// Render `items` (in the current coordinate space, mapped through
    /// `transform` into layer space) clipped to `bounds` (layer space, CSS px)
    /// at `scale`. Pixel (0,0) of the result corresponds to `bounds.origin`.
    fn rasterize(
        &mut self,
        items: &[ferrite_paint::DisplayItem],
        images: &std::collections::BTreeMap<ImageKey, Arc<ImageData>>,
        transform: &Transform2D,
        bounds: Rect,
        scale: f32,
    ) -> Option<RasterLayer>;
}
