//! Ferrite's browser chrome, built with GPUI.
//!
//! GPUI views (thin; the behaviour lives in the pure modules below):
//! - [`browser_window`]: the window: tab strip, toolbar (back, forward,
//!   reload/stop, address bar, zoom badge, load progress) and the content
//!   area hosting the compositor's `DisplayListElement`, wired to one engine
//!   per tab.
//! - [`address_bar`]: the single-line URL input (caret, selection, IME,
//!   clipboard, undo) and its security indicator.
//!
//! Pure models, unit-tested without a window:
//! - [`line_editor`]: the address bar's editing model.
//! - [`tab_model`]: the tab list, per-tab page state folded from engine
//!   events, zoom steps and keyboard scrolling.
//! - [`engine_bridge`]: the non-blocking engine → UI event channel (frames
//!   coalesced per tab) and the [`EngineFactory`] abstraction over
//!   `ferrite_engine::spawn_tab`.
//! - [`demo_engine`]: a stand-in engine that renders the demo page, for
//!   `ferrite --demo` and GUI tests.
//! - [`favicon`], [`frame_stats`]: favicon conversion, frame-time stats.
//!
//! And: [`actions`] (every user-facing operation is a GPUI action with
//! platform key bindings), [`assets`] (the embedded icons; [`Assets`] is the
//! app's `AssetSource`), [`theme`] (colors and metrics).

pub mod actions;
pub mod address_bar;
pub mod assets;
pub mod browser_window;
pub mod demo_engine;
pub mod engine_bridge;
pub mod favicon;
pub mod frame_stats;
pub mod line_editor;
pub mod tab_model;
pub mod theme;

pub use assets::Assets;
pub use browser_window::{BrowserWindow, BrowserWindowOptions, open_browser_window};
pub use demo_engine::DemoEngine;
pub use engine_bridge::{EngineFactory, ProcessEngine, RealEngine, SpawnRequest, TabEngine};

/// Install the chrome's key bindings and application-level action handlers.
/// Call once at startup, before opening windows.
pub fn init(cx: &mut gpui::App) {
    actions::init(cx);
}
