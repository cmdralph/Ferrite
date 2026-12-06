//! Compositing: display list → pixels.
//!
//! - [`backend`]: the [`Compositor`] trait (primitive drawing + capabilities)
//!   and the [`FallbackRasterizer`] trait.
//! - [`driver`]: backend-independent walker: culling, scroll frames, fixed
//!   and sticky positioning, clip paths, isolation, the native-vs-fallback
//!   decision and the fallback-layer cache.
//! - [`pixelated`]: `image-rendering: pixelated` scaling shared by the
//!   backends.
//! - [`software`]: tiny-skia backend; full display-list rasterizer used for
//!   fallback layers, headless rendering and every reftest.
//! - `gpui_backend` (feature `gpui`): paints display lists inside a GPUI
//!   `Element` with GPUI primitives, plus the GPUI-backed text adapter.

pub mod backend;
pub mod driver;
#[cfg(feature = "gpui")]
pub mod gpui_backend;
pub mod pixelated;
pub mod software;

pub use backend::{Capabilities, Compositor, FallbackRasterizer, FrameParams, RasterLayer};
pub use driver::{CompositeStats, Driver, LayerCache, ListIndex};
