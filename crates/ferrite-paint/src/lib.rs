//! Paint: turns the laid-out fragment tree into a GPUI-independent
//! [`DisplayList`].
//!
//! - [`display_list`]: the display-list vocabulary shared with the
//!   compositor backends.
//! - [`builder`]: the display-list builder, walking the fragment tree in
//!   CSS 2.1 Appendix E painting order (see its module docs).
//! - [`demo`]: a showcase page built directly from display items.

mod background;
mod border;
mod border_image;
pub mod builder;
mod clip;
pub mod demo;
pub mod display_list;
mod effects;
mod emit;
mod gradient;
mod paint;
mod replaced;
mod stacking;
mod table;
mod text;
mod text_clip;
mod util;

pub use builder::{PaintContext, PaintInput, build_display_list, build_from_fragments};
pub use display_list::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, ScrollId, StackingContext, ValidationError,
};
