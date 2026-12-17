//! Shared graphics vocabulary for Ferrite: geometry, colors, the font /
//! text-shaping interfaces, and the `ferrite://compat` log ([`compat`]). Depends on nothing else in the workspace and never
//! on GPUI, so layout, paint and the compositors can share it.

pub mod color;
pub mod compat;
pub mod geometry;
pub mod image;
pub mod test_font;
pub mod text;

pub use color::Color;
pub use compat::{CompatArea, CompatChange, CompatEntry, CompatLog};
pub use geometry::{CornerRadii, Point, Rect, SideOffsets, Size, Transform2D};
pub use image::{ImageData, ImageKey};
pub use text::{
    FamilyName, FontAnnouncement, FontDescriptor, FontError, FontId, FontMetrics, FontRecipe,
    FontStretch, FontStyle, FontWeight, GenericFamily, GlyphBitmap, GlyphId, GlyphRasterRequest,
    GlyphRasterizer, ShapedGlyph, ShapedText, TextMeasurer, find_announced,
};
