//! The engine running real JavaScript through the Boa backend: script
//! execution order, exception reporting with positions, microtask
//! checkpoints and runaway-script limits, end to end through
//! [`HeadlessPage`]. (The DOM bindings arrive in the next pass; these
//! scripts only use the language and the console buffer's error path.)

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_engine::{ConsoleLevel, DocumentReadyState, HeadlessPage};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

fn page() -> HeadlessPage {
    let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page
}

/// Error messages in the console, in order.
fn errors(page: &HeadlessPage) -> Vec<(String, u32)> {
    page.console()
        .into_iter()
        .filter(|e| e.level == ConsoleLevel::Error)
        .map(|e| (e.message, e.line))
        .collect()
}

/// Runs `body` on a thread with the tab threads' stack size, as the engine
/// does.
fn on_tab_thread(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn scripts_share_one_realm_and_report_uncaught_errors() {
    on_tab_thread(|| {
        let mut page = page();
        page.load_html(
            "<!doctype html><script>var order = ['a'];</script>\
             <p>x</p>\
             <script>order.push('b'); if (order.join() !== 'a,b') throw new Error('bad order');\n\
             throw new TypeError('second ' + order.join());</script>",
            "https://example.test/",
        );
        assert_eq!(page.ready_state(), DocumentReadyState::Complete);
        let errors = errors(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].0.contains("TypeError: second a,b"), "{errors:?}");
    });
}

#[test]
fn microtasks_run_after_each_script_and_rejections_are_reported() {
    on_tab_thread(|| {
        let mut page = page();
        page.load_html(
            "<!doctype html><script>\
               var log = [];\
               Promise.resolve().then(() => log.push('micro'));\
               log.push('sync');\
             </script>\
             <script>\
               if (log.join() !== 'sync,micro') throw new Error('checkpoint missing: ' + log.join());\
               Promise.reject(new RangeError('nobody listens'));\
             </script>",
            "https://example.test/",
        );
        let errors = errors(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].0.contains("Uncaught (in promise)"), "{errors:?}");
        assert!(errors[0].0.contains("nobody listens"), "{errors:?}");
    });
}

#[test]
fn runaway_and_hostile_scripts_end_with_errors_and_later_scripts_run() {
    on_tab_thread(|| {
        let mut page = page();
        let deep = "(".repeat(100_000);
        page.load_html(
            &format!(
                "<!doctype html>\
                 <script>while (true) {{}}</script>\
                 <script>function f() {{ return f(); }} f();</script>\
                 <script>{deep}</script>\
                 <script>throw new Error('still running');</script>"
            ),
            "https://example.test/",
        );
        let errors = errors(&page);
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert!(errors[3].0.contains("still running"), "{errors:?}");
    });
}

#[test]
fn scripting_disabled_runs_nothing_and_renders_noscript() {
    on_tab_thread(|| {
        let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
        page.load_html(
            "<!doctype html><script>throw new Error('ran')</script><noscript><p id=n>n</p></noscript>",
            "https://example.test/",
        );
        assert!(errors(&page).is_empty());
        let doc = page.document();
        assert!(doc.get_element_by_id(doc.root(), "n").is_some());
    });
}
