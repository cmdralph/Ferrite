//! The script host boundary: host → JavaScript entries (event listeners,
//! timers, promise jobs, error reports) leave the calling script's value
//! stack intact however they fail, error reporting runs no page code, and
//! promise rejection events follow HTML's "notify about rejected promises"
//! and HostPromiseRejectionTracker.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use std::time::Duration;

/// A call needing nearly all of the default value stack (1 << 20 values):
/// it fails if earlier host entries left values behind on it.
const BIG_CALL: &str = "(function () { try { (function () {}).apply(null, new Array((1 << 20) - 2000)); \
                        return 'ok'; } catch (e) { return 'caught'; } })()";

fn page() -> ferrite_engine::HeadlessPage {
    js::page("<!doctype html><title>t</title>")
}

// ----------------------------------------------------------------------
// The value stack
// ----------------------------------------------------------------------

/// A listener that the recursion limit ends (a RangeError), dispatched in the
/// middle of another call's arguments: the outer call still sees its own
/// arguments.
#[test]
fn listener_hitting_the_recursion_limit_keeps_the_caller_intact() {
    js::on_tab_thread(|| {
        let mut page = page();
        let out = page.evaluate_to_string(
            "const t = new EventTarget();
             t.addEventListener('x', () => { function r() { r(); } r(); });
             function f(a, b) { return [].concat(a, t.dispatchEvent(new Event('x')), b).join('-'); }
             [f(1, 2), f(4, 5)].join(' ')",
        );
        assert_eq!(
            out.as_deref(),
            Some("1-true-2 4-true-5"),
            "{:?}",
            js::errors(&page)
        );
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors.iter().all(|e| e.starts_with("Uncaught RangeError")),
            "{errors:?}"
        );
    });
}

/// A recurring timer whose callback ends in the recursion limit leaves
/// nothing behind at the base of the value stack.
#[test]
fn timer_hitting_the_recursion_limit_leaves_the_stack_empty() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.enable_virtual_time();
        page.load_html(
            "<!doctype html><script>globalThis.runs = 0; globalThis.id = setInterval(function () { \
             runs++; (function r() { r(); })(); }, 0);</script>",
            js::URL,
        );
        for _ in 0..40 {
            page.advance_time(Duration::from_millis(100));
        }
        page.evaluate_script("clearInterval(id)");
        assert!(js::eval(&mut page, "runs").parse::<u32>().unwrap() > 500);
        assert_eq!(
            page.evaluate_to_string(BIG_CALL).as_deref(),
            Some("ok"),
            "{:?}",
            js::errors(&page).last()
        );
    });
}

/// Host entries whose callee fails before running (a class constructor
/// called as a function) and whose error the host reports and swallows.
#[test]
fn swallowed_host_errors_keep_the_caller_intact() {
    js::on_tab_thread(|| {
        let cases = [
            (
                "function g() {} Object.defineProperty(g, 'name', { get: class {} });
                 function f(a, b) { return [].concat(a, console.log(g), b).join('-'); } [f(1, 2), f(4, 5)].join(' ')",
                "1--2 4--5",
            ),
            (
                "const t = new EventTarget();
                 t.addEventListener('x', () => { const e = new Error('m'); Object.defineProperty(e, 'name', { get: class {} }); throw e; });
                 function f(a, b) { return [].concat(a, t.dispatchEvent(new Event('x')), b).join('-'); } [f(1, 2), f(4, 5)].join(' ')",
                "1-true-2 4-true-5",
            ),
            (
                "const t = new EventTarget(); t.addEventListener('x', () => { throw { toString: class {} }; });
                 function f(a, b) { return [].concat(a, t.dispatchEvent(new Event('x')), b).join('-'); } [f(1, 2), f(4, 5)].join(' ')",
                "1-true-2 4-true-5",
            ),
            (
                "const t = new EventTarget(); const l = {}; Object.defineProperty(l, 'handleEvent', { get: class {} }); t.addEventListener('x', l);
                 function f(a, b) { return [].concat(a, t.dispatchEvent(new Event('x')), b).join('-'); } [f(1, 2), f(4, 5)].join(' ')",
                "1-true-2 4-true-5",
            ),
            (
                "const t = new EventTarget(); t.addEventListener('x', class {});
                 function f(a, b) { return [].concat(a, t.dispatchEvent(new Event('x')), b).join('-'); } [f(1, 2), f(4, 5)].join(' ')",
                "1-true-2 4-true-5",
            ),
        ];
        for (source, expected) in cases {
            let mut page = page();
            let out = page.evaluate_to_string(source);
            assert_eq!(
                out.as_deref(),
                Some(expected),
                "{source}\n{:?}",
                js::errors(&page)
            );
            assert_eq!(page.evaluate_to_string(BIG_CALL).as_deref(), Some("ok"));
        }
    });
}

/// Promise jobs, `queueMicrotask` callbacks and rejection reports that
/// fail before running leave nothing behind, however many there are.
#[test]
fn failing_microtasks_leave_the_stack_empty() {
    js::on_tab_thread(|| {
        for source in [
            "for (let i = 0; i < 5000; i++) Promise.resolve(i).then(class {});",
            "for (let i = 0; i < 5000; i++) queueMicrotask(class {});",
            "for (let i = 0; i < 20000; i++) Promise.reject({ toString: class {} });",
        ] {
            let mut page = page();
            page.evaluate_script(source);
            assert!(!js::errors(&page).is_empty(), "{source}");
            assert_eq!(
                page.evaluate_to_string(BIG_CALL).as_deref(),
                Some("ok"),
                "{source}\n{:?}",
                js::errors(&page).last()
            );
        }
    });
}

/// Dispatching at every depth around the recursion limit, with Boa's own
/// host calls (`Array.prototype.map`) on the way: the dispatch either runs
/// or is refused, and the calling expression is never misaligned.
#[test]
fn dispatch_around_the_recursion_limit_keeps_the_caller_intact() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.bad = []; globalThis.heard = 0; globalThis.t = new EventTarget(); \
             t.addEventListener('x', () => { heard++; }); globalThis.ev = new Event('x');
             globalThis.bottom = function (m) { if (m > 0) return bottom(m - 1); let s;
               try { s = [].concat(1, t.dispatchEvent(ev), 2).join('-'); } catch (e) { bad.push('threw:' + e); return; }
               if (s !== '1-true-2') bad.push('value:' + s); };
             globalThis.down = function (n, m) { if (n === 0) return bottom(m); [0].map(() => down(n - 1, m)); };",
        );
        for n in 640..700 {
            for m in 0..3 {
                page.evaluate_script(&format!("down({n}, {m});"));
            }
        }
        assert_eq!(js::eval(&mut page, "bad.join(' | ')"), "");
        assert_ne!(js::eval(&mut page, "heard"), "0");
        assert_eq!(page.evaluate_to_string(BIG_CALL).as_deref(), Some("ok"));
    });
}

// ----------------------------------------------------------------------
// Error reporting
// ----------------------------------------------------------------------

/// Reporting an exception runs none of its getters, so no listener can
/// run (or checkpoint microtasks) from inside the report.
#[test]
fn error_reports_run_no_page_code() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.log = []; globalThis.t = new EventTarget(); t.addEventListener('y', () => log.push('listener'));
             addEventListener('error', e => { log.push('error-event:' + e.message); e.preventDefault(); });",
        );
        page.evaluate_script(
            "const e = new Error('x'); Object.defineProperty(e, 'message', { get() {
               Promise.resolve().then(() => log.push('micro')); t.dispatchEvent(new Event('y'));
               log.push('getter-end'); return 'm'; } }); throw e;",
        );
        assert_eq!(
            js::eval(&mut page, "log.join()"),
            "error-event:Uncaught Error"
        );
        page.evaluate_script(
            "Promise.reject({ toString() { log.push('toString'); return 'r'; } }); \
             throw { toString() { log.push('toString'); return 't'; } };",
        );
        assert_eq!(
            js::eval(&mut page, "log.join()"),
            "error-event:Uncaught Error,error-event:Uncaught [object Object]"
        );
        assert_eq!(
            js::errors(&page),
            vec!["Uncaught (in promise) [object Object]".to_string()]
        );
    });
}

/// A `DOMException`'s name and message (accessor attributes) are reported
/// from its host data.
#[test]
fn dom_exceptions_are_reported_by_name_and_message() {
    js::on_tab_thread(|| {
        let mut page = page();
        page.evaluate_script("throw new DOMException('gone', 'NotFoundError');");
        page.evaluate_script("Promise.reject(new DOMException('', 'AbortError'));");
        assert_eq!(
            js::errors(&page),
            vec![
                "Uncaught NotFoundError: gone".to_string(),
                "Uncaught (in promise) AbortError".to_string()
            ]
        );
    });
}

// ----------------------------------------------------------------------
// Promise rejection events
// ----------------------------------------------------------------------

/// HTML "notify about rejected promises" step 5.1.1: a promise handled
/// before its turn (here by the listener of an earlier one) gets no
/// `unhandledrejection` and is not logged.
#[test]
fn a_promise_handled_before_its_notification_is_skipped() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.seen = [];
             addEventListener('unhandledrejection', e => { seen.push('unhandled:' + e.reason);
               if (e.reason === 'r1') { e.preventDefault(); p2.catch(() => {}); } });
             addEventListener('rejectionhandled', e => { seen.push('handled:' + e.reason); });",
        );
        page.evaluate_script(
            "globalThis.p1 = Promise.reject('r1'); globalThis.p2 = Promise.reject('r2');",
        );
        assert_eq!(js::eval(&mut page, "seen.join()"), "unhandled:r1");
        assert_eq!(js::errors(&page), Vec::<String>::new());
    });
}

/// Step 5.1.4: a promise its own listener handles does not join the
/// outstanding rejected promises (no `rejectionhandled` later), but is
/// still logged unless the event was canceled.
#[test]
fn a_promise_handled_by_its_own_listener_is_not_outstanding() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.seen = [];
             addEventListener('unhandledrejection', e => { seen.push('unhandled:' + e.reason); e.promise.catch(() => {});
               if (e.reason === 'quiet') e.preventDefault(); });
             addEventListener('rejectionhandled', e => { seen.push('handled:' + e.reason); });",
        );
        page.evaluate_script(
            "globalThis.p = Promise.reject('r'); globalThis.q = Promise.reject('quiet');",
        );
        page.evaluate_script("p.catch(() => {}); q.catch(() => {});");
        assert_eq!(
            js::eval(&mut page, "seen.join()"),
            "unhandled:r,unhandled:quiet"
        );
        assert_eq!(
            js::errors(&page),
            vec!["Uncaught (in promise) r".to_string()]
        );
    });
}

/// A `rejectionhandled` task is queued when the handler is attached, so it
/// fires before the `unhandledrejection` of a promise rejected later in the
/// same script.
#[test]
fn rejectionhandled_precedes_a_later_unhandledrejection() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.seen = [];
             addEventListener('unhandledrejection', e => { seen.push('unhandled:' + e.reason); e.preventDefault(); });
             addEventListener('rejectionhandled', e => { seen.push('handled:' + e.reason); });
             globalThis.late = Promise.reject('r1');",
        );
        js::run_clean(
            &mut page,
            "late.catch(() => {}); Promise.reject('r2').then(null, null);",
        );
        assert_eq!(
            js::eval(&mut page, "seen.join()"),
            "unhandled:r1,handled:r1,unhandled:r2"
        );
    });
}

/// Waiting for the page runs every queued task, also when they take many
/// event loop turns (each is bounded in runs and time).
#[test]
fn waiting_for_the_page_runs_all_queued_tasks() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.read = 0; const blob = new Blob(['x']); \
             for (let i = 0; i < 4000; i++) { \
               const r = new FileReader(); r.onload = () => { read++; }; r.readAsText(blob); }",
        );
        assert_eq!(page.pending_tasks(), 0);
        assert_eq!(js::eval(&mut page, "String(read)"), "4000");
    });
}
