//! `--screenshot`: renders the demo page with the software backend, without
//! a window. Text comes from GPUI's platform text system created headless
//! (`gpui_platform::current_platform(true)`), wrapped in [`GpuiTextSystem`]
//! as both the layout's `TextMeasurer` and the compositor's
//! `GlyphRasterizer`, so the PNG shows the same fonts as the window.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use ferrite_compositor::FrameParams;
use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_compositor::software;
use ferrite_gfx::{GlyphRasterizer, Point, Rect, Size};
use ferrite_paint::DisplayList;
use ferrite_paint::demo::demo_display_list;

use crate::cli::ScreenshotOptions;

/// Frame parameters for rendering `viewport` (CSS px, page space) of `list`
/// at `scale` device px per CSS px. The display list's canvas color is
/// folded into the clear color, as every backend expects (CSS 2.1 §14.2: the
/// canvas background covers the whole viewport, not just the canvas).
pub fn frame_params(list: &DisplayList, viewport: Rect, scale: f32) -> FrameParams {
    FrameParams {
        viewport,
        scale,
        clear_color: list.canvas_color,
    }
}

/// A scroll offset clamped to `0..=max(content − viewport, 0)` (non-finite
/// input scrolls to the start), mirroring the GPUI surface's clamping.
pub fn clamp_scroll(offset: f32, content: f32, viewport: f32) -> f32 {
    let max = (content - viewport).max(0.0);
    if offset.is_finite() && max.is_finite() {
        offset.clamp(0.0, max)
    } else {
        0.0
    }
}

/// The viewport `--screenshot` renders for `list`, laid out for
/// `options.size.0` CSS px.
pub fn screenshot_viewport(list: &DisplayList, options: &ScreenshotOptions) -> Rect {
    let (width, height) = options.size;
    let canvas = list.canvas_size.height;
    let height = if options.full_page && canvas.is_finite() && canvas > 0.0 {
        canvas
    } else {
        height
    };
    let y = clamp_scroll(options.scroll_y, canvas, height);
    Rect {
        origin: Point::new(0.0, y),
        size: Size::new(width, height),
    }
}

/// Write `bytes` to `path`, creating missing parent directories.
pub fn write_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Run `--screenshot`: lay out the demo, render it, write the PNG. Returns
/// the image size in device pixels.
pub fn screenshot(options: &ScreenshotOptions) -> anyhow::Result<(u32, u32)> {
    let platform = gpui_platform::current_platform(true);
    let text = Arc::new(GpuiTextSystem::new(platform.text_system()));
    let list = demo_display_list(&*text, options.size.0);
    let params = frame_params(&list, screenshot_viewport(&list, options), options.scale);
    let glyphs: Arc<dyn GlyphRasterizer> = text;
    let image = software::render(&list, &params, glyphs);
    let png = image.encode_png().context("encoding the screenshot")?;
    write_file(&options.out, &png)?;
    Ok((image.width, image.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::Color;

    fn options(size: (f32, f32), scroll_y: f32, full_page: bool) -> ScreenshotOptions {
        ScreenshotOptions {
            out: "x.png".into(),
            size,
            scale: 1.0,
            scroll_y,
            full_page,
        }
    }

    #[test]
    fn viewport_clamps_scrolling_and_grows_for_full_pages() {
        let list = DisplayList::new(Size::new(800.0, 2000.0), Color::WHITE);
        let v = screenshot_viewport(&list, &options((800.0, 600.0), 5000.0, false));
        assert_eq!(v, Rect::new(0.0, 1400.0, 800.0, 600.0));
        let v = screenshot_viewport(&list, &options((800.0, 600.0), 100.0, true));
        assert_eq!(v, Rect::new(0.0, 0.0, 800.0, 2000.0));
        let short = DisplayList::new(Size::new(800.0, 300.0), Color::WHITE);
        let v = screenshot_viewport(&short, &options((800.0, 600.0), 100.0, false));
        assert_eq!(v, Rect::new(0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn scroll_clamping_tolerates_hostile_values() {
        assert_eq!(clamp_scroll(f32::NAN, 100.0, 10.0), 0.0);
        assert_eq!(clamp_scroll(-4.0, 100.0, 10.0), 0.0);
        assert_eq!(clamp_scroll(50.0, f32::INFINITY, 10.0), 0.0);
        assert_eq!(clamp_scroll(50.0, 100.0, 10.0), 50.0);
    }

    #[test]
    fn canvas_color_becomes_the_clear_color() {
        let list = DisplayList::new(Size::new(10.0, 10.0), Color::from_hex_rgb(0x123456));
        let p = frame_params(&list, Rect::new(0.0, 0.0, 10.0, 10.0), 2.0);
        assert_eq!(p.clear_color, list.canvas_color);
        assert_eq!(p.scale, 2.0);
    }
}
