//! Shared helpers for the software-compositor integration tests.
#![allow(dead_code)]

use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_compositor::software::{Rgba8Image, render};
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, DisplayItem, DisplayList, Filter, Glyph, GlyphRun,
    GradientStop, StackingContext,
};

pub const WHITE: [u8; 4] = [255, 255, 255, 255];
pub const BLACK: [u8; 4] = [0, 0, 0, 255];
pub const RED: [u8; 4] = [255, 0, 0, 255];
pub const GREEN: [u8; 4] = [0, 255, 0, 255];
pub const BLUE: [u8; 4] = [0, 0, 255, 255];
pub const YELLOW: [u8; 4] = [255, 255, 0, 255];

pub fn c(rgba: [u8; 4]) -> Color {
    Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3])
}

pub fn list(w: f32, h: f32) -> DisplayList {
    DisplayList::new(Size::new(w, h), Color::WHITE)
}

pub fn params(w: f32, h: f32) -> FrameParams {
    FrameParams {
        viewport: Rect::new(0.0, 0.0, w, h),
        scale: 1.0,
        clear_color: Color::WHITE,
    }
}

/// Render with the Ahem font on a white background at scale 1.
pub fn draw(dl: &DisplayList) -> Rgba8Image {
    let p = params(dl.canvas_size.width, dl.canvas_size.height);
    render(dl, &p, Arc::new(AhemFont))
}

pub fn draw_with(dl: &DisplayList, p: &FrameParams) -> Rgba8Image {
    render(dl, p, Arc::new(AhemFont))
}

pub fn px(img: &Rgba8Image, x: u32, y: u32) -> [u8; 4] {
    img.pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x},{y}) outside {}x{}", img.width, img.height))
}

#[track_caller]
pub fn assert_px(img: &Rgba8Image, x: u32, y: u32, expected: [u8; 4], tol: u8) {
    let got = px(img, x, y);
    let ok = got
        .iter()
        .zip(expected.iter())
        .all(|(a, b)| a.abs_diff(*b) <= tol);
    assert!(
        ok,
        "pixel ({x},{y}) = {got:?}, expected {expected:?} ±{tol}"
    );
}

/// Pixel is "ink" (clearly darker than the white background).
pub fn is_ink(p: [u8; 4]) -> bool {
    u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]) < 3 * 128
}

pub fn rect(r: Rect, color: [u8; 4]) -> DisplayItem {
    DisplayItem::Rect {
        rect: r,
        radii: CornerRadii::ZERO,
        color: c(color),
    }
}

pub fn rrect(r: Rect, radii: CornerRadii, color: [u8; 4]) -> DisplayItem {
    DisplayItem::Rect {
        rect: r,
        radii,
        color: c(color),
    }
}

pub fn side(width: f32, color: [u8; 4], style: BorderStyle) -> BorderSide {
    BorderSide {
        width,
        color: c(color),
        style,
    }
}

pub fn border(r: Rect, radii: CornerRadii, sides: [BorderSide; 4]) -> DisplayItem {
    DisplayItem::Border(Border {
        rect: r,
        radii,
        top: sides[0],
        right: sides[1],
        bottom: sides[2],
        left: sides[3],
    })
}

pub fn stop(offset: f32, color: [u8; 4]) -> GradientStop {
    GradientStop {
        offset,
        color: c(color),
    }
}

pub fn context(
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

pub fn group(bounds: Rect, opacity: f32, blend: BlendMode, filters: Vec<Filter>) -> DisplayItem {
    context(bounds, Transform2D::IDENTITY, opacity, blend, filters)
}

/// An Ahem glyph run: one glyph per char, 1em advance.
pub fn ahem(text: &str, x: f32, baseline: f32, size: f32, color: [u8; 4]) -> DisplayItem {
    let glyphs: Vec<Glyph> = text
        .chars()
        .enumerate()
        .map(|(i, ch)| Glyph {
            id: GlyphId(ch as u32),
            origin: Point::new(x + i as f32 * size, baseline),
        })
        .collect();
    DisplayItem::Text(GlyphRun {
        font: AHEM_FONT_ID,
        size,
        color: c(color),
        glyphs,
        bounds: Rect::new(
            x,
            baseline - size,
            text.chars().count() as f32 * size,
            2.0 * size,
        ),
        is_color: false,
    })
}
