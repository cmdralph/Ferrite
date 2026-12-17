//! The Ferrite application's modes, shared by the `ferrite` binary and its
//! integration tests.
//!
//! - [`cli`]: command-line parsing.
//! - [`headless`]: `--screenshot`, software rendering without a window
//!   (a URL through `ferrite_engine::HeadlessPage`, or the demo page).
//! - [`backend_diff`]: pixel comparison and difference attribution for
//!   `--compare-backends` (pure; unit-tested without GPUI).
//! - [`renderer`]: `--renderer`, the program of a tab's process (the
//!   browser starts this executable again, once per tab).
//! - `compare` (feature `gpui-capture`): `--compare-backends` itself, which
//!   captures a GPUI window offscreen and compares it with the software
//!   backend.
//!
//! The browser window itself is opened from `main.rs`.

pub mod backend_diff;
pub mod cli;
#[cfg(feature = "gpui-capture")]
pub mod compare;
pub mod headless;
pub mod renderer;

/// Page a window opens when no URL is given.
pub const DEFAULT_URL: &str = "ferrite://about";
/// Search engine for address-bar input that is not a URL; `%s` is the
/// percent-encoded query. (Configurable from Milestone 7.)
pub const SEARCH_URL: &str = "https://duckduckgo.com/?q=%s";

/// Exit status: `--compare-backends` found differences beyond the threshold.
pub const EXIT_THRESHOLD: u8 = 1;
/// Exit status: invalid command line.
pub const EXIT_USAGE: u8 = 2;
/// Exit status: no window, GPU or offscreen capture is available (headless
/// machines; tests treat it as "skipped").
pub const EXIT_UNAVAILABLE: u8 = 3;
/// Exit status: any other runtime failure (I/O, encoding, ...).
pub const EXIT_ERROR: u8 = 4;
