//! Shared graphics vocabulary for Ferrite: geometry, colors and the font /
//! text-shaping interfaces. Depends on nothing else in the workspace and never
//! on GPUI, so layout, paint and the compositors can share it.

pub mod color;
pub mod geometry;
pub mod image;
pub mod test_font;
pub mod text;

pub use color::Color;
pub use geometry::{CornerRadii, Point, Rect, SideOffsets, Size, Transform2D};
pub use image::{ImageData, ImageKey};
pub use text::{
    FamilyName, FontDescriptor, FontError, FontId, FontMetrics, FontStretch, FontStyle, FontWeight,
    GenericFamily, GlyphBitmap, GlyphId, GlyphRasterRequest, GlyphRasterizer, ShapedGlyph,
    ShapedText, TextMeasurer,
};
