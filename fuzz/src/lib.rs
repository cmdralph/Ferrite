//! Fuzz harnesses for Ferrite.
//!
//! Each public function takes raw fuzzer bytes and drives one subsystem. The
//! cargo-fuzz binaries in `fuzz_targets/` are one-line wrappers around them,
//! and `tests/regressions.rs` replays the checked-in seed corpora and the
//! minimized reproducers in `regressions/` through the same functions on
//! stable Rust, so every past finding stays a regression test.
//!
//! Harnesses panic (via `assert!`) only to report a broken invariant; a panic
//! coming out of the code under test is a finding in its own right.

pub mod compositor;
pub mod css;
pub mod css_cascade;
pub mod css_properties;
pub mod dom_check;
pub mod html;
pub mod ipc;
pub mod known;
pub mod layout;
pub mod net;
pub mod reader;
pub mod xml;

/// A harness entry point.
pub type Harness = fn(&[u8]);

/// Every harness, by cargo-fuzz target name.
pub const TARGETS: &[(&str, Harness)] = &[
    ("html_tokenizer", html::tokenizer),
    ("html_tree_builder", html::tree_builder),
    ("html_encoding", html::encoding),
    ("net_data_url", net::data_url),
    ("net_url", net::url),
    ("net_cookies", net::cookies),
    ("compositor_display_list", compositor::display_list),
    ("css_parser", css::parser),
    ("css_properties", css_properties::properties),
    ("css_cascade", css_cascade::cascade),
    ("xml_parser", xml::parser),
    ("layout_flex_grid", layout::flex_grid),
    ("ipc_decode", ipc::decode),
    ("ipc_framing", ipc::framing),
    ("ipc_display_list", ipc::display_list),
];

/// The harness for a cargo-fuzz target name.
pub fn harness(target: &str) -> Option<Harness> {
    TARGETS
        .iter()
        .find(|(name, _)| *name == target)
        .map(|&(_, f)| f)
}
