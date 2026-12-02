//! The Ferrite application's modes, shared by the `ferrite` binary and its
//! integration tests.
//!
//! - [`cli`]: command-line parsing.
//! - [`headless`]: `--screenshot`, software rendering without a window.
//! - [`backend_diff`]: pixel comparison and difference attribution for
//!   `--compare-backends` (pure; unit-tested without GPUI).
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

/// Exit status: `--compare-backends` found differences beyond the threshold.
pub const EXIT_THRESHOLD: u8 = 1;
/// Exit status: invalid command line.
pub const EXIT_USAGE: u8 = 2;
/// Exit status: no window, GPU or offscreen capture is available (headless
/// machines; tests treat it as "skipped").
pub const EXIT_UNAVAILABLE: u8 = 3;
/// Exit status: any other runtime failure (I/O, encoding, ...).
pub const EXIT_ERROR: u8 = 4;
