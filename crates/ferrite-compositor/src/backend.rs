//! The [`Compositor`] trait: the primitive drawing interface every backend
//! implements. The shared [`driver`](crate::driver) walks a display list and
//! issues these calls; anything a backend reports as unsupported in its
//! [`Capabilities`] is rasterized by the software backend into a
//! [`RasterLayer`] and handed back through [`Compositor::draw_layer`].
//!
//! A future dedicated GPU backend implements this trait (with every
//! capability `true`) without any change to paint or layout.

use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::display_list::ClipPath;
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
    /// Solid borders whose painted sides differ in width or color (CSS
    /// Backgrounds 3 §4.4 "Color and Style Transitions"): with square
    /// corners, or with rounded corners when every painted side has the same
    /// color. Uniform solid borders are always native; other styles need
    /// [`complex_borders`](Self::complex_borders).
    pub per_side_solid_borders: bool,
    /// `image-rendering: pixelated` (CSS Images 3 §5.2): magnify to the
    /// nearest integer multiple of the natural size with nearest-neighbour
    /// sampling, then scale smoothly to the target size.
    pub pixelated_images: bool,
    /// Clips to arbitrary paths ([`Compositor::push_clip_path`]: `clip-path`
    /// basic shapes and `path()`, CSS Masking 1 §5), anti-aliased, with
    /// either fill rule. Without it the driver maps rectangle and
    /// rounded-rectangle paths to [`Compositor::push_clip`] and rasterizes
    /// every other clipped range into a fallback layer.
    pub path_clips: bool,
    /// Clips to glyph coverage ([`Compositor::push_text_clip`]:
    /// `background-clip: text`, CSS Backgrounds 4 §2.1). Without it the
    /// driver rasterizes every text-clipped range into a fallback layer.
    pub text_clips: bool,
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
        per_side_solid_borders: true,
        pixelated_images: true,
        path_clips: true,
        text_clips: true,
    };

    /// Nothing beyond the always-native primitives (solid rects with
    /// circular radii, uniform solid borders, 2-stop linear gradients,
    /// shadows, glyphs, smooth images, rectangular clips, translations).
    /// Useful as a base: `Capabilities { radial_gradients: true, ..Capabilities::NONE }`.
    pub const NONE: Capabilities = Capabilities {
        rounded_clips: false,
        non_axis_aligned_transforms: false,
        scale_transforms: false,
        group_opacity: false,
        blend_modes: false,
        filters: false,
        multi_stop_linear_gradients: false,
        radial_gradients: false,
        conic_gradients: false,
        complex_borders: false,
        elliptical_radii: false,
        per_side_solid_borders: false,
        pixelated_images: false,
        path_clips: false,
        text_clips: false,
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
    /// Intersect the clip with the region `path` encloses under its fill
    /// rule (CSS Masking 1 §5), anti-aliased; closed by
    /// [`pop_clip`](Self::pop_clip). Only called when `path_clips` is
    /// supported. The default (a backend outside its capabilities) clips to
    /// the path's bounds.
    fn push_clip_path(&mut self, path: &ClipPath) {
        self.push_clip(path.bounds, &CornerRadii::ZERO);
    }
    /// Intersect the clip with the glyph coverage of `runs` (anti-aliased
    /// glyph shapes as [`draw_glyphs`](Self::draw_glyphs) would draw them,
    /// colors ignored: `background-clip: text`, CSS Backgrounds 4 §2.1);
    /// `bounds` bounds them. Closed by [`pop_clip`](Self::pop_clip). Only
    /// called when `text_clips` is supported. The default (a backend outside
    /// its capabilities) clips to `bounds`.
    fn push_text_clip(&mut self, runs: &[GlyphRun], bounds: Rect) {
        let _ = runs;
        self.push_clip(bounds, &CornerRadii::ZERO);
    }
    fn pop_clip(&mut self);

    /// Concatenate a transform (local → parent). Only called with transforms
    /// the backend's capabilities allow.
    fn push_transform(&mut self, transform: &Transform2D);
    fn pop_transform(&mut self);

    /// Enter the viewport space of fixed-position content (CSS Position 3
    /// §2.3, `StackingContext::fixed`): undo the root scroll offset `scroll`
    /// (= `FrameParams::viewport.origin`), so that point (0,0) is the top-left
    /// of the viewport. Only called at the top level of a frame (no
    /// transform pushed) and closed with [`pop_transform`](Self::pop_transform).
    ///
    /// The default pushes `translation(scroll)`; backends override it to set
    /// the viewport transform exactly (no rounding from cancelling the scroll
    /// offset), so fixed content does not jitter by sub-pixel amounts while
    /// the page scrolls.
    fn push_viewport_transform(&mut self, scroll: Point) {
        self.push_transform(&Transform2D::translation(scroll.x, scroll.y));
    }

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

    /// What each following [`rasterize`](Self::rasterize) call may spend, in
    /// [`software::work`](crate::software::work) units: past it effects are
    /// drawn in a simpler way, and past one and a quarter times that not at
    /// all. Rasterizers
    /// that do not count ignore it.
    fn set_work_cap(&mut self, cap: u64) {
        let _ = cap;
    }

    /// What the last [`rasterize`](Self::rasterize) call spent, in the same
    /// units: a pure function of its arguments and the cap. Rasterizers that
    /// do not count return 0.
    fn work_done(&self) -> u64 {
        0
    }

    /// Whether the last [`rasterize`](Self::rasterize) call left something
    /// out or drew it more simply because it ran into its cap: when it did
    /// not, the layer is what any larger cap would give too.
    fn work_refused(&self) -> bool {
        false
    }

    /// Whether the last [`rasterize`](Self::rasterize) call *lost content*
    /// (a drawing call ran into the hard stop of its cap, past one and a
    /// quarter times it): the layer is then incomplete and the driver does
    /// not show it. Simplified effects are not lost content
    /// ([`work_refused`](Self::work_refused)).
    fn work_dropped(&self) -> bool {
        false
    }
}
