//! Font and text-shaping interfaces.
//!
//! The engine never sees GPUI types. Layout shapes text through [`TextMeasurer`]
//! and the software compositor rasterizes glyphs through [`GlyphRasterizer`].
//! In the app both are implemented on top of GPUI's platform text system (the
//! *same* instance the windows paint with, so [`FontId`]s and [`GlyphId`]s are
//! interchangeable with GPUI's); in tests both are implemented by the
//! deterministic [`AhemFont`](crate::test_font::AhemFont).

use serde::{Deserialize, Serialize};

use crate::Color;

/// Opaque handle to a concrete font face, allocated by the [`TextMeasurer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FontId(pub u32);

/// Glyph index within a font face.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GlyphId(pub u32);

/// CSS generic font families (CSS Fonts 4 §2.1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GenericFamily {
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
    Math,
    Emoji,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FamilyName {
    Named(String),
    Generic(GenericFamily),
}

/// `font-weight`, 1..=1000 (400 normal, 700 bold).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FontWeight(pub u16);

impl FontWeight {
    pub const NORMAL: FontWeight = FontWeight(400);
    pub const BOLD: FontWeight = FontWeight(700);
}

impl Default for FontWeight {
    fn default() -> Self {
        Self::NORMAL
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// `font-stretch` as a percentage (100 = normal). Stored ×10 to stay `Eq + Hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontStretch(pub u16);

impl FontStretch {
    pub const NORMAL: FontStretch = FontStretch(1000);
}

impl Default for FontStretch {
    fn default() -> Self {
        Self::NORMAL
    }
}

/// What layout asks for; the measurer picks the best matching face.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontDescriptor {
    /// Ordered `font-family` list; the measurer falls back through it.
    pub families: Vec<FamilyName>,
    pub weight: FontWeight,
    pub style: FontStyle,
    pub stretch: FontStretch,
}

impl Default for FontDescriptor {
    fn default() -> Self {
        Self {
            families: vec![FamilyName::Generic(GenericFamily::Serif)],
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
            stretch: FontStretch::NORMAL,
        }
    }
}

/// Font metrics scaled to a font size, in CSS px. `descent` is positive (below baseline).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub x_height: f32,
    pub cap_height: f32,
    /// Distance from the baseline down to the top of the underline.
    pub underline_offset: f32,
    pub underline_thickness: f32,
    /// Advance of "0" (the CSS `ch` unit).
    pub zero_advance: f32,
    pub units_per_em: u32,
}

/// One positioned glyph. Positions are relative to the start of the shaped run
/// (baseline origin), in visual left-to-right order.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShapedGlyph {
    pub id: GlyphId,
    /// Face the glyph comes from (may differ from the requested font after fallback).
    pub font: FontId,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    /// Byte offset into the shaped text of the cluster this glyph belongs to.
    pub cluster: u32,
    /// Color glyph (emoji); rasterizes to BGRA instead of an alpha mask.
    pub is_color: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShapedText {
    pub glyphs: Vec<ShapedGlyph>,
    /// Total advance width of the run.
    pub width: f32,
}

#[derive(Debug, thiserror::Error)]
pub enum FontError {
    #[error("font data could not be parsed: {0}")]
    InvalidData(String),
    #[error("font operation unsupported by this text backend")]
    Unsupported,
}

/// Text shaping and measurement service used by layout (runs on engine threads).
pub trait TextMeasurer: Send + Sync {
    /// Resolve a descriptor to the best available face (falls back to a default face).
    fn resolve_font(&self, desc: &FontDescriptor) -> FontId;

    /// Metrics of `font` at `size` CSS px.
    fn metrics(&self, font: FontId, size: f32) -> FontMetrics;

    /// Shape `text` (one direction, no line breaks) in `font` at `size` CSS px.
    /// Glyphs missing from `font` are taken from system fallback faces.
    fn shape(&self, text: &str, font: FontId, size: f32) -> ShapedText;

    /// Install font data (e.g. from `@font-face`). Returns the family names it provides.
    fn register_font_data(&self, _data: Vec<u8>) -> Result<Vec<String>, FontError> {
        Err(FontError::Unsupported)
    }
}

/// A glyph rasterization request in *device* pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlyphRasterRequest {
    pub font: FontId,
    pub glyph: GlyphId,
    /// Font size in CSS px.
    pub size: f32,
    /// Device pixels per CSS px.
    pub scale: f32,
    /// Sub-pixel x offset of the glyph origin in `[0, 1)` device px.
    pub subpixel_x: f32,
    pub is_color: bool,
    /// Stroke dilation level for the glyph's color, as chosen by
    /// [`GlyphRasterizer::dilation_for_color`] (0: none). Rasterizers that do
    /// not dilate ignore it. Requesting the level a window would paint the
    /// same color with makes software-rasterized text match it.
    #[serde(default)]
    pub dilation: u8,
}

/// Rasterized glyph. Pixel (0,0) sits at `(origin.x + left, origin.y + top)` in
/// device pixels, where `origin` is the glyph's baseline origin (y grows down,
/// so `top` is usually negative).
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphBitmap {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// `width*height` coverage bytes, or `width*height*4` premultiplied RGBA when `is_color`.
    pub data: Vec<u8>,
    pub is_color: bool,
}

/// Glyph rasterization service used by the software compositor.
pub trait GlyphRasterizer: Send + Sync {
    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap>;

    /// The dilation level to rasterize monochrome glyphs painted in `color`
    /// with ([`GlyphRasterRequest::dilation`]). Platform text renderers
    /// thicken light-colored glyphs (macOS font smoothing picks one of five
    /// levels from the color's luminance); a rasterizer backed by such a
    /// renderer reports its level here so that text rasterized for the
    /// software compositor looks like text the platform draws. The default is
    /// 0 (no dilation).
    fn dilation_for_color(&self, _color: Color) -> u8 {
        0
    }
}
