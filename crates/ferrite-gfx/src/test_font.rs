//! A deterministic, platform-independent font modelled on the WPT "Ahem" font,
//! used by unit tests, reftests and headless rendering when reproducibility
//! matters more than fidelity.
//!
//! Every character is one glyph (glyph id = Unicode scalar value) with an
//! advance of exactly 1em. Ascent is 0.8em, descent 0.2em. Glyph shapes:
//! - U+0020 SPACE, U+00A0 NO-BREAK SPACE and other whitespace: blank
//! - `p` (U+0070): only the descender box (baseline to +0.2em)
//! - `É` (U+00C9): only the ascender box (−0.8em to baseline)
//! - everything else: the full 1em box (−0.8em to +0.2em)
//!
//! Zero-width characters (combining marks in U+0300..U+036F, ZWJ/ZWNJ, U+200B)
//! get a zero advance and no ink.

use crate::text::{
    FontDescriptor, FontId, FontMetrics, GlyphBitmap, GlyphId, GlyphRasterRequest, GlyphRasterizer,
    ShapedGlyph, ShapedText, TextMeasurer,
};

/// See the module docs.
#[derive(Clone, Copy, Debug, Default)]
pub struct AhemFont;

pub const AHEM_FONT_ID: FontId = FontId(0);
pub const ASCENT: f32 = 0.8;
pub const DESCENT: f32 = 0.2;

fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{200B}'..='\u{200D}' | '\u{FEFF}' | '\u{00AD}')
}

fn is_blank(c: char) -> bool {
    c.is_whitespace() || c == '\u{00A0}' || c.is_control()
}

impl TextMeasurer for AhemFont {
    fn resolve_font(&self, _desc: &FontDescriptor) -> FontId {
        AHEM_FONT_ID
    }

    fn metrics(&self, _font: FontId, size: f32) -> FontMetrics {
        FontMetrics {
            ascent: ASCENT * size,
            descent: DESCENT * size,
            line_gap: 0.0,
            x_height: ASCENT * size,
            cap_height: ASCENT * size,
            underline_offset: 0.1 * size,
            underline_thickness: (size / 16.0).max(1.0),
            zero_advance: size,
            units_per_em: 1000,
        }
    }

    fn shape(&self, text: &str, font: FontId, size: f32) -> ShapedText {
        let mut glyphs = Vec::with_capacity(text.len());
        let mut x = 0.0;
        for (i, c) in text.char_indices() {
            let advance = if is_zero_width(c) { 0.0 } else { size };
            glyphs.push(ShapedGlyph {
                id: GlyphId(c as u32),
                font,
                x,
                y: 0.0,
                advance,
                cluster: i as u32,
                is_color: false,
            });
            x += advance;
        }
        ShapedText { glyphs, width: x }
    }
}

impl GlyphRasterizer for AhemFont {
    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap> {
        let c = char::from_u32(req.glyph.0)?;
        if is_blank(c) || is_zero_width(c) {
            return None;
        }
        let em = req.size * req.scale;
        if !(em.is_finite() && em > 0.0) || em > 4096.0 {
            return None;
        }
        // Box edges relative to the baseline origin, snapped so adjacent glyphs tile exactly.
        let (y0, y1) = match c {
            'p' => (0.0, DESCENT * em),
            'É' => (-ASCENT * em, 0.0),
            _ => (-ASCENT * em, DESCENT * em),
        };
        let x0 = req.subpixel_x.round() as i32;
        let x1 = (req.subpixel_x + em).round() as i32;
        let top = y0.round() as i32;
        let bottom = y1.round() as i32;
        let width = (x1 - x0).max(0) as u32;
        let height = (bottom - top).max(0) as u32;
        if width == 0 || height == 0 {
            return None;
        }
        Some(GlyphBitmap {
            left: x0,
            top,
            width,
            height,
            data: vec![255; (width * height) as usize],
            is_color: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaping_is_one_em_per_char() {
        let s = AhemFont.shape("ab c", AHEM_FONT_ID, 10.0);
        assert_eq!(s.glyphs.len(), 4);
        assert_eq!(s.width, 40.0);
        assert_eq!(s.glyphs[3].x, 30.0);
        assert_eq!(s.glyphs[3].cluster, 3);
    }

    #[test]
    fn raster_boxes() {
        let req = |c: char| GlyphRasterRequest {
            font: AHEM_FONT_ID,
            glyph: GlyphId(c as u32),
            size: 10.0,
            scale: 1.0,
            subpixel_x: 0.0,
            is_color: false,
            dilation: 0,
        };
        let full = AhemFont
            .rasterize(&req('X'))
            .unwrap_or_else(|| panic!("no bitmap"));
        assert_eq!((full.top, full.width, full.height), (-8, 10, 10));
        let p = AhemFont
            .rasterize(&req('p'))
            .unwrap_or_else(|| panic!("no bitmap"));
        assert_eq!((p.top, p.height), (0, 2));
        assert!(AhemFont.rasterize(&req(' ')).is_none());
    }
}
