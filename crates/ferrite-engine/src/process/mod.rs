//! Tabs in their own processes (ARCHITECTURE.md §3b).
//!
//! - `frames`: display lists, fonts and images across the process boundary
//! - `policy`: what a renderer may ask the browser for

#![allow(
    dead_code,
    reason = "used by the process host, which follows in this pass"
)]

mod frames;
mod policy;
