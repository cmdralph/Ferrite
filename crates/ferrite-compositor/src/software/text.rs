//! Glyph rasterization cache.
//!
//! Bitmaps come from the injected [`GlyphRasterizer`] (GPUI's platform text
//! system in the app, the Ahem box font in tests). Horizontal sub-pixel
//! positioning is quantized to four variants per pixel; bitmaps are cached by
//! `(font, glyph, size, scale, variant, color, dilation)` under a byte
//! budget. The dilation level comes from the rasterizer
//! ([`GlyphRasterizer::dilation_for_color`]), so light text is thickened
//! exactly as the platform thickens the glyphs GPUI paints.

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_gfx::{Color, FontId, GlyphBitmap, GlyphId, GlyphRasterRequest, GlyphRasterizer};

/// Sub-pixel x positions per device pixel.
pub(crate) const SUBPIXEL_VARIANTS: u8 = 4;

/// Largest glyph bitmap edge accepted from a rasterizer.
const MAX_GLYPH_EDGE: u32 = 4096;

/// Cache budget in bitmap bytes; the cache is flushed when exceeded.
const GLYPH_CACHE_BUDGET: usize = 32 * 1024 * 1024;
const GLYPH_CACHE_MAX_ENTRIES: usize = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: FontId,
    glyph: GlyphId,
    size_bits: u32,
    scale_bits: u32,
    variant: u8,
    is_color: bool,
    dilation: u8,
}

/// A validated glyph bitmap.
pub(crate) struct CachedGlyph {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// Coverage (`w·h`) or premultiplied RGBA (`w·h·4`) when `is_color`.
    pub data: Vec<u8>,
    pub is_color: bool,
}

impl CachedGlyph {
    fn from_bitmap(b: GlyphBitmap) -> Option<Self> {
        if b.width == 0 || b.height == 0 || b.width > MAX_GLYPH_EDGE || b.height > MAX_GLYPH_EDGE {
            return None;
        }
        let px = b.width as usize * b.height as usize;
        let expected = if b.is_color { px * 4 } else { px };
        if b.data.len() != expected {
            return None;
        }
        // Keep placement arithmetic far from overflow.
        let lim = 1 << 20;
        if b.left.abs() > lim || b.top.abs() > lim {
            return None;
        }
        let mut data = b.data;
        if b.is_color {
            // Repair invalid premultiplication (channel > alpha) defensively.
            for p in data.as_chunks_mut::<4>().0.iter_mut() {
                let a = p[3];
                p[0] = p[0].min(a);
                p[1] = p[1].min(a);
                p[2] = p[2].min(a);
            }
        }
        Some(Self {
            left: b.left,
            top: b.top,
            width: b.width,
            height: b.height,
            data,
            is_color: b.is_color,
        })
    }
}

pub(crate) struct GlyphCache {
    rasterizer: Arc<dyn GlyphRasterizer>,
    entries: HashMap<GlyphKey, Option<Arc<CachedGlyph>>>,
    bytes: usize,
}

impl GlyphCache {
    pub fn new(rasterizer: Arc<dyn GlyphRasterizer>) -> Self {
        Self {
            rasterizer,
            entries: HashMap::new(),
            bytes: 0,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// The dilation level monochrome glyphs painted in `color` are
    /// rasterized with (0 for rasterizers that do not dilate).
    pub fn dilation_for_color(&self, color: Color) -> u8 {
        self.rasterizer.dilation_for_color(color)
    }

    /// The bitmap for a glyph at `size` CSS px rasterized at `scale` device px
    /// per CSS px with sub-pixel `variant` (0..4) and `dilation` level.
    #[allow(clippy::too_many_arguments)]
    pub fn get(
        &mut self,
        font: FontId,
        glyph: GlyphId,
        size: f32,
        scale: f32,
        variant: u8,
        is_color: bool,
        dilation: u8,
    ) -> Option<Arc<CachedGlyph>> {
        let key = GlyphKey {
            font,
            glyph,
            size_bits: size.to_bits(),
            scale_bits: scale.to_bits(),
            variant,
            is_color,
            dilation,
        };
        if let Some(hit) = self.entries.get(&key) {
            return hit.clone();
        }
        let req = GlyphRasterRequest {
            font,
            glyph,
            size,
            scale,
            subpixel_x: f32::from(variant) / f32::from(SUBPIXEL_VARIANTS),
            is_color,
            dilation,
        };
        let glyph = self
            .rasterizer
            .rasterize(&req)
            .and_then(CachedGlyph::from_bitmap)
            .map(Arc::new);
        let bytes = glyph.as_ref().map_or(0, |g| g.data.len());
        if self.bytes + bytes > GLYPH_CACHE_BUDGET || self.entries.len() >= GLYPH_CACHE_MAX_ENTRIES
        {
            self.clear();
        }
        self.bytes += bytes;
        self.entries.insert(key, glyph.clone());
        glyph
    }
}

/// Round to the nearest integer, halves toward zero. This is the rounding
/// GPUI's `Window::paint_glyph` applies to glyph origins, so glyphs drawn by
/// this backend (fallback layers, screenshots) land on the same device
/// pixels and sub-pixel variants as the glyphs GPUI draws natively. Ties are
/// common: CoreText advances are multiples of 1/64 px at typical sizes, so
/// quarter-pixel positions often fall exactly halfway between variants.
pub(crate) fn round_half_toward_zero(v: f32) -> f32 {
    (v.abs() - 0.5).ceil().copysign(v)
}

/// Quantize a device y coordinate to the glyph's baseline row.
pub(crate) fn quantize_y(y: f32) -> i32 {
    round_half_toward_zero(y) as i32
}

/// Quantize a glyph's device x coordinate: monochrome glyphs to a quarter
/// pixel ([`quantize_x`]); color (emoji) glyphs to a whole pixel with variant
/// 0, as GPUI's `Window::paint_emoji` does (color bitmaps are not rendered
/// per sub-pixel offset).
pub(crate) fn quantize_glyph_x(x: f32, is_color: bool) -> (i32, u8) {
    if is_color {
        (round_half_toward_zero(x) as i32, 0)
    } else {
        quantize_x(x)
    }
}

/// Quantize a device x coordinate into (integer pixel, sub-pixel variant):
/// the nearest quarter pixel (halves toward zero, see
/// [`round_half_toward_zero`]), split into its whole pixel and quarter.
pub(crate) fn quantize_x(x: f32) -> (i32, u8) {
    let steps = i32::from(SUBPIXEL_VARIANTS);
    let quarters = round_half_toward_zero(x * f32::from(SUBPIXEL_VARIANTS)) as i32;
    (quarters.div_euclid(steps), quarters.rem_euclid(steps) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantization() {
        assert_eq!(quantize_x(10.0), (10, 0));
        assert_eq!(quantize_x(10.24), (10, 1));
        assert_eq!(quantize_x(10.5), (10, 2));
        assert_eq!(quantize_x(10.9), (11, 0));
        assert_eq!(quantize_x(-0.25), (-1, 3));
        // Ties round toward zero, like GPUI's `paint_glyph`.
        assert_eq!(quantize_x(10.125), (10, 0));
        assert_eq!(quantize_x(10.375), (10, 1));
        assert_eq!(quantize_x(10.875), (10, 3));
        assert_eq!(quantize_x(-10.125), (-10, 0));
        assert_eq!(quantize_y(200.5), 200);
        assert_eq!(quantize_y(200.51), 201);
        assert_eq!(quantize_y(-3.5), -3);
        assert_eq!(quantize_glyph_x(10.75, true), (11, 0));
        assert_eq!(quantize_glyph_x(10.5, true), (10, 0));
        assert_eq!(quantize_glyph_x(10.75, false), (10, 3));
        // Saturating casts keep hostile coordinates in range.
        assert_eq!(quantize_y(f32::NAN), 0);
        let _ = quantize_x(f32::MAX);
    }
}
