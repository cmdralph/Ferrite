//! Ferrite's browser chrome, built with GPUI.
//!
//! - [`browser_window`]: the window: tab strip, toolbar (back, forward,
//!   reload, address bar with security indicator, load progress bar) and the
//!   content area, which hosts the compositor's `DisplayListElement`.
//! - [`actions`]: every user-facing operation is a GPUI action, bound in the
//!   `Browser` key context.
//! - [`assets`]: the embedded icon set ([`Assets`] is the app's
//!   `AssetSource`).
//! - [`theme`]: the dark theme's colors and metrics.

pub mod actions;
pub mod assets;
pub mod browser_window;
pub mod theme;

pub use assets::Assets;
pub use browser_window::{
    BrowserWindow, BrowserWindowOptions, PageLayout, PageSource, SecurityState, open_browser_window,
};

/// Install the chrome's key bindings and application-level action handlers.
/// Call once at startup, before opening windows.
pub fn init(cx: &mut gpui::App) {
    actions::init(cx);
}
