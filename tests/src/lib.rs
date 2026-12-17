//! Reftest and testharness.js harness and WPT runner.
//!
//! A reftest renders a test document and one or more reference documents
//! and compares the pixels (WPT "Reftests",
//! <https://web-platform-tests.org/writing-tests/reftests.html>). Here
//! every document goes through the whole engine (`ferrite_engine::HeadlessPage`)
//! and the software compositor, with the deterministic Ahem test font
//! standing in for every font, at 800×600.
//!
//! Modules, in pipeline order:
//! - [`paths`]: test ids, files, `file:` URLs and the explicit
//!   root-relative URL mapping onto the vendored WPT root.
//! - [`manifest`]: discovery of reftests, references (including chains),
//!   fuzzy annotations, and the reasons a test cannot run (NOTRUN).
//! - [`source`]: root-relative URL rewriting (HTML and XML) of documents
//!   the harness preprocesses.
//! - [`render`]: documents → images ([`render::EngineRenderer`]) and the
//!   blank-engine canary.
//! - [`compare`], [`fuzzy`]: pixel differences and the fuzzy rule.
//! - [`server`]: the loopback HTTP server testharness.js tests are loaded
//!   from.
//! - [`runner`]: one test → PASS / FAIL / CRASH (+ failure images).
//! - [`testharness`]: testharness.js tests (report script, `.any.js`
//!   wrappers, driving the page on its virtual clock, subtests).
//! - [`pool`]: many tests in worker processes (TIMEOUT, CRASH isolation)
//!   or in-process threads (`cargo test`).
//! - [`report`]: per-directory counts, the PASS baseline
//!   (`tests/baselines/wpt-reftests.txt`), the results file and the
//!   generated section of `TESTING.md`; [`harness_report`] the same for
//!   testharness.js tests (subtest baseline `wpt-testharness.txt`).
//!
//! The `wpt` binary (`src/bin/wpt.rs`) is the command-line front end; see
//! `tests/README.md`.

pub mod compare;
pub mod fuzzy;
pub mod harness_report;
pub mod manifest;
pub mod paths;
pub mod pool;
pub mod render;
pub mod report;
pub mod runner;
pub mod server;
pub mod source;
pub mod testharness;
