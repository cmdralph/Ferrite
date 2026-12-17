//! A deterministic, platform-independent font modelled on the WPT "Ahem" font,
//! used by unit tests, reftests and headless rendering when reproducibility
//! matters more than fidelity.
//!
//! Every character is one glyph (glyph id = Unicode scalar value) with an
//! advance of exactly 1em, except the space characters below. Ascent is
//! 0.8em, descent 0.2em. Glyph shapes:
//! - U+0020 SPACE, U+00A0 NO-BREAK SPACE and other whitespace: blank
//! - `p` (U+0070): only the descender box (baseline to +0.2em)
//! - `É` (U+00C9): only the ascender box (−0.8em to baseline)
//! - everything else: the full 1em box (−0.8em to +0.2em)
//!
//! Zero-width characters (combining marks in U+0300..U+036F, ZWJ/ZWNJ, U+200B)
//! get a zero advance and no ink.
//!
//! The typographic spaces follow the real Ahem font (WPT `fonts/Ahem.ttf`,
//! 1000 units per em): U+2002 EN SPACE 500, U+2003 EM SPACE 1000, U+2004
//! THREE-PER-EM 333, U+2005 FOUR-PER-EM 250, U+2006 SIX-PER-EM 167, U+2009
//! THIN SPACE 200, U+200A HAIR SPACE 100 units. Ahem has no U+2000 EN QUAD or
//! U+2001 EM QUAD; browsers render them with their canonical equivalents
//! U+2002 / U+2003 (Unicode decompositions; CSS Fonts 4 §5.4 cluster
//! matching), so they take those advances (WPT
//! css/CSS2/text/white-space-processing-054).

use crate::text::{
    FontAnnouncement, FontDescriptor, FontId, FontMetrics, FontRecipe, GlyphBitmap, GlyphId,
    GlyphRasterRequest, GlyphRasterizer, METRICS_SIZE, ShapedGlyph, ShapedText, TextMeasurer,
    sample_glyphs,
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

/// Advance in em (see the module docs).
fn advance_em(c: char) -> f32 {
    match c {
        _ if is_zero_width(c) => 0.0,
        '\u{2000}' | '\u{2002}' => 0.5,
        '\u{2004}' => 0.333,
        '\u{2005}' => 0.25,
        '\u{2006}' => 0.167,
        '\u{2009}' => 0.2,
        '\u{200A}' => 0.1,
        _ => 1.0,
    }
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
            let advance = advance_em(c) * size;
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

    /// Ahem is the one face there is, found by any descriptor.
    fn announce(&self, font: FontId) -> Option<FontAnnouncement> {
        if font != AHEM_FONT_ID {
            return None;
        }
        let recipe = FontRecipe::Descriptor(FontDescriptor::default());
        Some(FontAnnouncement {
            font,
            metrics: self.metrics(font, METRICS_SIZE),
            sample: sample_glyphs(self, &recipe, font),
            recipe,
        })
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
    fn ahem_announces_itself_and_nothing_else() {
        use crate::text::find_announced;
        let a = AhemFont
            .announce(AHEM_FONT_ID)
            .unwrap_or_else(|| panic!("no announcement"));
        assert_eq!(a.font, AHEM_FONT_ID);
        assert!(!a.sample.is_empty());
        assert_eq!(find_announced(&AhemFont, &a), Some(AHEM_FONT_ID));
        assert!(AhemFont.announce(FontId(1)).is_none());
        // Other metrics or another sample are not Ahem.
        let mut wrong = a.clone();
        wrong.metrics.ascent += 1.0;
        assert_eq!(find_announced(&AhemFont, &wrong), None);
        let mut wrong = a.clone();
        wrong.sample.push(GlyphId(1));
        assert_eq!(find_announced(&AhemFont, &wrong), None);
        // A fallback recipe cannot name Ahem: it has no other faces.
        let fallback = FontAnnouncement {
            recipe: FontRecipe::Fallback {
                base: AHEM_FONT_ID,
                text: "x".into(),
            },
            ..a
        };
        assert_eq!(find_announced(&AhemFont, &fallback), None);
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

    #[test]
    fn typographic_spaces_follow_the_real_ahem_font() {
        let w = |s: &str| AhemFont.shape(s, AHEM_FONT_ID, 100.0).width;
        // U+2000 EN QUAD is missing from Ahem: its canonical equivalent
        // U+2002 EN SPACE (half an em) is used.
        assert_eq!(w("\u{2000}"), 50.0);
        assert_eq!(w("\u{2001}"), 100.0);
        assert_eq!(w("\u{2002}\u{2003}"), 150.0);
        assert!((w("\u{2004}\u{2005}\u{2006}\u{2009}\u{200A}") - 105.0).abs() < 1e-3);
        assert_eq!(w(" \u{a0}\u{3000}"), 300.0);
    }
}
