//! GPUI backend (feature `gpui`): paints display lists inside a GPUI
//! element with GPUI primitives, and adapts GPUI's platform text system to
//! the engine's text interfaces.
//!
//! - [`text`]: [`GpuiTextSystem`], the engine's `TextMeasurer` and
//!   `GlyphRasterizer` on top of `gpui::PlatformTextSystem`. Font ids are
//!   GPUI's own (identity mapping), so glyph runs paint with
//!   `Window::paint_glyph` directly.
//! - [`compositor`]: [`GpuiCompositor`], the `Compositor` implementation, and
//!   [`GPUI_CAPABILITIES`], what it draws natively (ARCHITECTURE.md §5).
//! - [`element`]: [`DisplayListElement`], a GPUI element that fills its
//!   container and composites a display list each frame, and
//!   [`SurfaceState`], the per-surface state that persists across frames
//!   (driver layer cache, uploaded images, scroll position, fallback
//!   rasterizer).
//! - `convert` and `images`: color/geometry/pixel-format conversions and the
//!   GPU image caches ([`ImageResources`]; large new images are converted
//!   on GPUI's background executor so frames never wait for them).

pub mod compositor;
mod convert;
pub mod element;
mod images;
pub mod text;

pub use compositor::{GPUI_CAPABILITIES, GpuiCompositor};
pub use element::{DisplayListElement, NoopFallback, SurfaceState, WheelInput};
pub use images::{ImageResources, SYNC_TEXELS_PER_FRAME, UploadJob};
pub use text::GpuiTextSystem;
