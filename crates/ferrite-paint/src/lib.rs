//! Paint: turns the laid-out box tree into a GPUI-independent [`DisplayList`].
//!
//! Milestone 1 provides the display-list vocabulary; the builder that walks
//! the layout tree (CSS 2.1 Appendix E painting order) lands in Milestone 2.

pub mod demo;
pub mod builder;
pub mod display_list;

pub use builder::{PaintContext, build_display_list};
pub use display_list::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, ScrollId, StackingContext, ValidationError,
};
