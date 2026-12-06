//! Probe: cost of fallback rasterization when the content is under a tiny
//! scale, coming either from `FrameParams::scale` or from a page transform
//! (`transform: scale(s)`), on a backend without rotation/filter support (as
//! GPUI lacks them).
//!
//! `cargo run --release --manifest-path fuzz/Cargo.toml --example tiny_scale`

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use ferrite_compositor::software::SoftwareRasterizer;
use ferrite_compositor::{Capabilities, Driver, FrameParams};
use ferrite_fuzz::compositor::Limited;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CornerRadii, GlyphRasterizer, Point, Rect, Size, Transform2D};
use ferrite_paint::{BlendMode, BoxShadow, DisplayItem, DisplayList, Filter, StackingContext};

fn list(outer_scale: f32) -> DisplayList {
    let mut dl = DisplayList::new(Size::new(64.0, 64.0), Color::WHITE);
    let sc = |transform: Transform2D, filters: Vec<Filter>, bounds: Rect| {
        DisplayItem::PushStackingContext(StackingContext {
            bounds,
            transform,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters,
            id: 1,
            fixed: false,
            isolate: false,
        })
    };
    let big = Rect::new(0.0, 0.0, 64.0 / outer_scale, 64.0 / outer_scale);
    dl.push(sc(
        Transform2D::scaling(outer_scale, outer_scale),
        Vec::new(),
        big,
    ));
    // Rotated + blurred group: a fallback layer on a GPUI-like backend.
    dl.push(sc(Transform2D::rotation(0.3), vec![Filter::Blur(4.0)], big));
    dl.push(DisplayItem::BoxShadow(BoxShadow {
        rect: Rect::new(10.0, 10.0, 40.0 / outer_scale, 40.0 / outer_scale),
        radii: CornerRadii::uniform(4.0),
        offset: Point::new(2.0, 2.0),
        blur_radius: 8.0,
        spread: 0.0,
        color: Color::BLACK,
        inset: false,
    }));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(DisplayItem::PopStackingContext);
    dl
}

fn main() {
    let caps = Capabilities {
        rounded_clips: false,
        non_axis_aligned_transforms: false,
        scale_transforms: true,
        group_opacity: true,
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
    for (frame_scale, outer) in [
        (1.0, 1.0),
        (1.0, 1e-2),
        (1.0, 1e-4),
        (1.0, 1e-6),
        (1e-2, 1.0),
        (1e-4, 1.0),
        (1e-6, 1.0),
        (1e-9, 1.0),
    ] {
        let params = FrameParams {
            viewport: Rect::new(0.0, 0.0, 64.0, 64.0),
            scale: frame_scale,
            clear_color: Color::WHITE,
        };
        let dl = list(outer);
        let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);
        let mut backend = Limited::new(glyphs.clone(), caps);
        let mut fallback = SoftwareRasterizer::new(glyphs);
        let t = Instant::now();
        let stats =
            Driver::new().composite(&dl, &params, &HashMap::new(), &mut backend, &mut fallback);
        println!(
            "frame scale {frame_scale:e}, transform scale {outer:e}: {:?} {stats:?} surface {:?}",
            t.elapsed(),
            backend.inner.device_size()
        );
    }
}
