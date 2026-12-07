//! Test support for the DOM and Web API bindings: pages running real
//! JavaScript (Boa) on a thread with the tab threads' stack size, and
//! helpers that evaluate script and check the console.
//!
//! Use from a test file with `mod js;`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_engine::{ConsoleLevel, HeadlessPage};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

/// The URL test documents are loaded at.
pub const URL: &str = "https://example.test/dir/page.html";

/// Run `body` on a thread with the tab threads' stack size, as the engine
/// does (Boa needs it).
pub fn on_tab_thread(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

/// A page with scripting on (an 800×600 viewport, the Ahem test font).
pub fn scripted_page() -> HeadlessPage {
    let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page
}

/// A scripted page with `html` loaded at [`URL`].
pub fn page(html: &str) -> HeadlessPage {
    let mut page = scripted_page();
    page.load_html(html, URL);
    page
}

/// Uncaught exceptions and `console.error` messages, in order.
pub fn errors(page: &HeadlessPage) -> Vec<String> {
    page.console()
        .into_iter()
        .filter(|e| e.level == ConsoleLevel::Error)
        .map(|e| e.message)
        .collect()
}

/// Evaluate `source` and return its completion value as a string; panics
/// (showing the console) if it threw.
pub fn eval(page: &mut HeadlessPage, source: &str) -> String {
    match page.evaluate_to_string(source) {
        Some(text) => text,
        None => panic!("script threw: {:?}\n--- script ---\n{source}", errors(page)),
    }
}

/// Run `source` and assert that nothing was reported as an error (use
/// `throw` in the script to fail).
pub fn run_clean(page: &mut HeadlessPage, source: &str) {
    let before = errors(page).len();
    page.evaluate_script(source);
    let errors = errors(page);
    assert!(
        errors.len() == before,
        "script reported errors: {:?}\n--- script ---\n{source}",
        &errors[before..]
    );
}
