//! Honest pages against the frame budget: what real sites paint (full-width
//! gradients, rounded containers with shadowed cards, nested overflow
//! clips, opacity groups, blurred boxes, filtered images) must be drawn in
//! full on a cold frame at 1280x800, scale 2, through the capabilities of
//! the GPUI backend (everything beyond them in a fallback layer). The
//! count is the budget's own (work units, never a clock), so these tests
//! cannot flake.

#[path = "common/honest.rs"]
mod honest;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ferrite_compositor::driver::{FRAME_BUDGET, FRAME_LAYER_PIXELS};
use ferrite_compositor::software::{SoftwareRasterizer, UNITS_PER_MS};
use ferrite_compositor::{
    Capabilities, CompositeStats, Compositor, Driver, FallbackRasterizer, FrameParams, RasterLayer,
};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CompatLog, CornerRadii, Rect, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, DisplayList, Filter, GlyphRun, ImageData,
    ImageKey, ImageRendering, LinearGradient, RadialGradient,
};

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

/// A backend that accepts everything and draws nothing.
struct Sink;

impl Compositor for Sink {
    fn capabilities(&self) -> Capabilities {
        gpui_capabilities()
    }
    fn begin_frame(&mut self, _: &FrameParams) {}
    fn end_frame(&mut self) {}
    fn fill_rect(&mut self, _: Rect, _: &CornerRadii, _: Color) {}
    fn draw_border(&mut self, _: &Border) {}
    fn draw_linear_gradient(&mut self, _: &LinearGradient) {}
    fn draw_radial_gradient(&mut self, _: &RadialGradient) {}
    fn draw_conic_gradient(&mut self, _: &ConicGradient) {}
    fn draw_box_shadow(&mut self, _: &BoxShadow) {}
    fn draw_glyphs(&mut self, _: &GlyphRun) {}
    fn draw_image(
        &mut self,
        _: ImageKey,
        _: &Arc<ImageData>,
        _: Rect,
        _: Rect,
        _: &CornerRadii,
        _: ImageRendering,
    ) {
    }
    fn push_clip(&mut self, _: Rect, _: &CornerRadii) {}
    fn pop_clip(&mut self) {}
    fn push_transform(&mut self, _: &Transform2D) {}
    fn pop_transform(&mut self) {}
    fn push_group(&mut self, _: Rect, _: f32, _: BlendMode, _: &[Filter]) {}
    fn pop_group(&mut self) {}
    fn draw_layer(&mut self, _: u64, _: &RasterLayer, _: Rect, _: f32) {}
}

/// The real software backend, run with the work cap the driver sets.
struct Software(SoftwareRasterizer);

impl FallbackRasterizer for Software {
    fn rasterize(
        &mut self,
        items: &[ferrite_paint::DisplayItem],
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        transform: &Transform2D,
        bounds: Rect,
        scale: f32,
    ) -> Option<RasterLayer> {
        self.0.rasterize(items, images, transform, bounds, scale)
    }
    fn set_work_cap(&mut self, cap: u64) {
        self.0.set_work_cap(cap);
    }
    fn work_done(&self) -> u64 {
        self.0.work_done()
    }
    fn work_refused(&self) -> bool {
        self.0.work_refused()
    }
}

/// One cold frame (a new driver, an empty layer cache): its statistics and
/// what it reported to the compat log.
fn cold_frame(dl: &DisplayList) -> (CompositeStats, usize) {
    let log = CompatLog::new();
    let stats = log.scope(None, || {
        let params = FrameParams {
            viewport: honest::VIEW,
            scale: 2.0,
            clear_color: Color::WHITE,
        };
        Driver::new().composite(
            dl,
            &params,
            &HashMap::new(),
            &mut Sink,
            &mut Software(SoftwareRasterizer::new(Arc::new(AhemFont))),
        )
    });
    (stats, log.entries().len())
}

#[test]
fn honest_pages_are_drawn_in_full_on_a_cold_frame() {
    let mut problems = Vec::new();
    for (name, dl) in honest::pages() {
        assert_eq!(dl.validate_untrusted(), Ok(()), "{name}");
        let (stats, reported) = cold_frame(&dl);
        let ms = stats.fallback_work as f64 / UNITS_PER_MS as f64;
        eprintln!(
            "{name:<20} work {ms:>6.1} ms-eq of {} ({} Mpx), layers {}, degraded {}, reported {reported}",
            FRAME_BUDGET / UNITS_PER_MS,
            stats.fallback_pixels / 1_000_000,
            stats.layers_rasterized,
            stats.degraded,
        );
        if stats.degraded != 0 || reported != 0 {
            problems.push(format!(
                "{name} was simplified: {stats:?}, {reported} reports"
            ));
        }
        if stats.fallback_work > FRAME_BUDGET || stats.fallback_pixels > FRAME_LAYER_PIXELS {
            problems.push(format!("{name} is over the budget: {stats:?}"));
        }
        if stats.layers_rasterized == 0 {
            problems.push(format!("{name} used no fallback layer"));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Why the frame budget is 120 ms and not 90: a busy honest page whose
/// layers are all cold costs more than 90 together, and is drawn in full
/// (its layers are reused for the frames after).
#[test]
fn a_busy_page_is_more_than_ninety_and_fits() {
    let (stats, reported) = cold_frame(&honest::kitchen_sink());
    let ms = stats.fallback_work / UNITS_PER_MS;
    eprintln!(
        "kitchen_sink: {ms} ms-eq in {} layers",
        stats.layers_rasterized
    );
    assert!(
        ms > 90,
        "{ms}: lower FRAME_BUDGET if honest pages no longer need it"
    );
    assert_eq!((stats.degraded, reported), (0, 0), "{stats:?}");
    assert!(stats.fallback_work <= FRAME_BUDGET, "{stats:?}");
}
