//! The `Window` global (HTML §7.2), `navigator`, `screen`, `performance`,
//! base64 utilities, timers, microtasks, animation frames and idle
//! callbacks, and the event loop that runs them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use std::time::Duration;

use ferrite_engine::HeadlessPage;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A scripted page with virtual time.
fn timed_page(html: &str) -> HeadlessPage {
    let mut page = js::scripted_page();
    page.enable_virtual_time();
    page.load_html(html, js::URL);
    page
}

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

// ----------------------------------------------------------------------
// The global object
// ----------------------------------------------------------------------

#[test]
fn window_self_and_friends_are_the_global() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        assert_eq!(
            eval(
                &mut page,
                "[window === globalThis, self === window, frames === window, top === window, \
                 parent === window, window.window === window].join()"
            ),
            "true,true,true,true,true,true"
        );
        assert_eq!(
            eval(
                &mut page,
                "[closed, length, opener, frameElement, crossOriginIsolated].join('|')"
            ),
            "false|0|||false"
        );
        assert_eq!(eval(&mut page, "String(opener)"), "null");
        assert_eq!(eval(&mut page, "typeof document"), "object");
        assert_eq!(eval(&mut page, "document === window.document"), "true");
    });
}

#[test]
fn window_members_live_on_the_global_object() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "[typeof Object.getOwnPropertyDescriptor(window, 'setTimeout').value, \
                 'setTimeout' in Window.prototype, \
                 typeof Object.getOwnPropertyDescriptor(window, 'innerWidth').get].join()"
            ),
            "function,false,function"
        );
        // [LegacyUnforgeable] members are not configurable.
        assert_eq!(
            eval(
                &mut page,
                "['window','document','top'].map(n => \
                 Object.getOwnPropertyDescriptor(window, n).configurable).join()"
            ),
            "false,false,false"
        );
        assert_eq!(
            eval(
                &mut page,
                "(() => { 'use strict'; try { delete window.document; return 'kept'; } catch (e) { return e.name; } })()"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(&mut page, "setTimeout.name + setTimeout.length"),
            "setTimeout1"
        );
    });
}

#[test]
fn replaceable_attributes_are_replaced_by_assignment() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "self = 5; innerWidth = 'wide'; screen = null; \
                 [self, innerWidth, screen, typeof Object.getOwnPropertyDescriptor(window, 'self').value].join()"
            ),
            "5,wide,,number"
        );
        // A non-replaceable readonly attribute ignores sloppy assignment.
        assert_eq!(eval(&mut page, "closed = true; closed"), "false");
        assert_eq!(eval(&mut page, "opener = null; String(opener)"), "null");
        assert_eq!(eval(&mut page, "opener = 7; opener"), "7");
    });
}

#[test]
fn window_members_check_this() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "const g = Object.getOwnPropertyDescriptor(window, 'innerWidth').get; \
                 const r = []; \
                 try { g.call({}); } catch (e) { r.push(e.name + ': ' + e.message); } \
                 try { setTimeout.call(document, () => {}); } catch (e) { r.push(e.name); } \
                 r.push(typeof g.call(undefined)); \
                 r.push(typeof setTimeout.call(null, () => {}, 10)); \
                 r.join('|')"
            ),
            "TypeError: Illegal invocation|TypeError|number|number"
        );
    });
}

#[test]
fn name_is_a_settable_string() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(eval(&mut page, "name"), "");
        assert_eq!(eval(&mut page, "name = 42; typeof name + name"), "string42");
        assert_eq!(
            eval(&mut page, "name = { toString() { return 'x' } }; name"),
            "x"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { name = Symbol(); 'no' } catch (e) { e.name }"
            ),
            "TypeError"
        );
    });
}

#[test]
fn origin_and_secure_context() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(eval(&mut page, "origin"), "https://example.test");
        assert_eq!(eval(&mut page, "isSecureContext"), "true");
        let mut insecure = js::scripted_page();
        insecure.load_html("<!doctype html>", "http://example.test/");
        assert_eq!(
            eval(&mut insecure, "origin + ' ' + isSecureContext"),
            "http://example.test false"
        );
        let mut local = js::scripted_page();
        local.load_html("<!doctype html>", "http://localhost:8080/x");
        assert_eq!(eval(&mut local, "isSecureContext"), "true");
    });
}

#[test]
fn viewport_and_screen() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div style='height:5000px'></div>");
        assert_eq!(
            eval(
                &mut page,
                "[innerWidth, innerHeight, outerWidth, outerHeight, devicePixelRatio, \
                 scrollX, scrollY, pageXOffset, pageYOffset, screenX, screenY, screenLeft, screenTop].join()"
            ),
            "800,600,800,600,1,0,0,0,0,0,0,0,0"
        );
        assert_eq!(
            eval(
                &mut page,
                "[screen.width, screen.height, screen.availWidth, screen.availHeight, \
                 screen.colorDepth, screen.pixelDepth, screen === window.screen, \
                 screen instanceof Screen].join()"
            ),
            "800,600,800,600,24,24,true,true"
        );
        page.set_viewport(ferrite_gfx::Size::new(1024.0, 700.5));
        page.set_device_pixel_ratio(2.0);
        assert_eq!(
            eval(
                &mut page,
                "[innerWidth, innerHeight, devicePixelRatio, screen.width].join()"
            ),
            "1024,700,2,1024"
        );
        assert_eq!(
            eval(&mut page, "try { new Screen() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// Navigator
// ----------------------------------------------------------------------

#[test]
fn navigator_reports_the_network_user_agent() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        let expected = ferrite_net::NetConfig::default().user_agent;
        assert_eq!(eval(&mut page, "navigator.userAgent"), expected);
        assert_eq!(
            eval(&mut page, "navigator.appVersion"),
            expected.strip_prefix("Mozilla/").unwrap()
        );
        assert_eq!(
            eval(
                &mut page,
                "[navigator.appCodeName, navigator.appName, navigator.product, \
                 navigator.productSub, navigator.vendor === '', navigator.vendorSub === '', \
                 navigator.onLine, navigator.cookieEnabled, navigator.pdfViewerEnabled, \
                 navigator.webdriver, navigator.javaEnabled(), navigator.maxTouchPoints].join()"
            ),
            "Mozilla,Netscape,Gecko,20030107,true,true,true,true,false,false,false,0"
        );
        assert_eq!(
            eval(
                &mut page,
                "navigator.hardwareConcurrency >= 1 && Number.isInteger(navigator.hardwareConcurrency)"
            ),
            "true"
        );
        assert_eq!(eval(&mut page, "typeof navigator.platform"), "string");
        assert_eq!(
            eval(
                &mut page,
                "navigator === window.navigator && clientInformation === navigator"
            ),
            "true"
        );
    });
}

#[test]
fn navigator_languages_is_a_frozen_array() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(eval(&mut page, "navigator.language"), "en-US");
        assert_eq!(eval(&mut page, "navigator.languages.join()"), "en-US,en");
        assert_eq!(
            eval(
                &mut page,
                "const l = navigator.languages; \
                 [l === navigator.languages, Array.isArray(l), \
                  (() => { 'use strict'; try { l[0] = 'x'; return 'set'; } catch (e) { return e.name; } })(), \
                  (() => { 'use strict'; try { l.push('x'); return 'pushed'; } catch (e) { return e.name; } })(), \
                  l[0], l.length].join()"
            ),
            "true,true,TypeError,TypeError,en-US,2"
        );
    });
}

#[test]
fn navigator_getters_check_this() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "const d = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent'); \
                 try { d.get.call(screen); 'no' } catch (e) { e.message }"
            ),
            "Illegal invocation"
        );
        assert_eq!(
            eval(&mut page, "try { new Navigator() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// Performance
// ----------------------------------------------------------------------

#[test]
fn performance_now_follows_the_page_clock() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        let before: f64 = eval(&mut page, "performance.now()").parse().unwrap();
        page.advance_time(ms(1500));
        let after: f64 = eval(&mut page, "performance.now()").parse().unwrap();
        assert!((after - before - 1500.0).abs() < 1e-6, "{before} → {after}");
        assert_eq!(
            eval(
                &mut page,
                "const o = performance.timeOrigin; \
                 [typeof o, o > 1.6e12, Math.abs(o + performance.now() - Date.now()) < 60000, \
                  JSON.stringify(performance) === JSON.stringify({timeOrigin: o}), \
                  performance instanceof EventTarget, performance === window.performance, \
                  typeof performance.mark, typeof performance.getEntries].join()"
            ),
            "number,true,true,true,true,true,undefined,undefined"
        );
    });
}

#[test]
fn performance_now_is_coarsened_and_monotonic() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "let last = 0, ok = true; \
                 for (let i = 0; i < 1000; i++) { const t = performance.now(); \
                   if (t < last || Math.abs(t * 10 - Math.round(t * 10)) > 1e-6) ok = false; last = t; } \
                 ok"
            ),
            "true"
        );
    });
}

// ----------------------------------------------------------------------
// btoa / atob
// ----------------------------------------------------------------------

#[test]
fn base64_round_trips_latin1() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(eval(&mut page, "btoa('Hello, world')"), "SGVsbG8sIHdvcmxk");
        assert_eq!(eval(&mut page, "atob('SGVsbG8sIHdvcmxk')"), "Hello, world");
        assert_eq!(eval(&mut page, "btoa('')+'|'+atob('')"), "|");
        assert_eq!(eval(&mut page, "btoa('\\xff\\xfe')"), "//4=");
        assert_eq!(
            eval(
                &mut page,
                "[...atob('//4=')].map(c => c.charCodeAt(0)).join()"
            ),
            "255,254"
        );
        // Forgiving decode: whitespace and missing padding are fine.
        assert_eq!(eval(&mut page, "atob(' Zm 9v\\nYg ')"), "foob");
        assert_eq!(eval(&mut page, "atob('Zm8')"), "fo");
        assert_eq!(
            eval(
                &mut page,
                "btoa(123) + atob(null === null ? 'bnVsbA==' : '')"
            ),
            "MTIznull"
        );
    });
}

#[test]
fn base64_errors_are_invalid_character_errors() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        for source in [
            "btoa('\\u0100')",
            "btoa('😀')",
            "atob('Zm9v=')",
            "atob('Z')",
            "atob('Zm9v*')",
            "atob('\\u00e9AAA')",
            "atob('Zm===')",
        ] {
            let script = format!(
                "try {{ {source}; 'no error' }} catch (e) {{ e.name + ' ' + e.code + ' ' + (e instanceof DOMException) }}"
            );
            assert_eq!(
                eval(&mut page, &script),
                "InvalidCharacterError 5 true",
                "{source}"
            );
        }
        assert_eq!(
            eval(&mut page, "try { btoa() } catch (e) { e.name }"),
            "TypeError"
        );
        assert_eq!(
            eval(&mut page, "try { atob() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

#[test]
fn base64_of_large_input() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "const s = 'a\\xff'.repeat(500000); atob(btoa(s)) === s && btoa(s).length"
            ),
            "1333336"
        );
    });
}

// ----------------------------------------------------------------------
// Timers
// ----------------------------------------------------------------------

#[test]
fn set_timeout_runs_when_due() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.log = []; \
             setTimeout(() => log.push('b'), 20); \
             setTimeout((x, y) => log.push('a' + x + y), 10, 1, 2); \
             setTimeout(function () { log.push(this === window); }, 10);",
        );
        assert_eq!(eval(&mut page, "log.join()"), "");
        assert_eq!(page.pending_timers(), 3);
        page.advance_time(ms(9));
        assert_eq!(eval(&mut page, "log.join()"), "");
        page.advance_time(ms(1));
        assert_eq!(eval(&mut page, "log.join()"), "a12,true");
        page.advance_time(ms(100));
        assert_eq!(eval(&mut page, "log.join()"), "a12,true,b");
        assert_eq!(page.pending_timers(), 0);
    });
}

#[test]
fn zero_timeouts_run_once_the_script_returns() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "window.ran = false; setTimeout(() => ran = true); ran"
            ),
            "false"
        );
        // The page waited for the event loop after the script.
        assert_eq!(eval(&mut page, "ran"), "true");
    });
}

#[test]
fn timer_ids_and_clearing() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "window.log = []; \
                 const a = setTimeout(() => log.push('a'), 10); \
                 const b = setInterval(() => log.push('b'), 10); \
                 const c = setTimeout(() => log.push('c'), 10); \
                 clearTimeout(c); clearTimeout(0); clearTimeout(-1); clearTimeout(); clearInterval('x'); \
                 [a > 0, b === a + 1, c === b + 1].join()"
            ),
            "true,true,true"
        );
        page.advance_time(ms(10));
        assert_eq!(eval(&mut page, "log.join()"), "a,b");
        // clearTimeout clears intervals too (one shared list of timers).
        js::run_clean(&mut page, "clearTimeout(2)");
        page.advance_time(ms(100));
        assert_eq!(eval(&mut page, "log.join()"), "a,b");
        assert_eq!(page.pending_timers(), 0);
    });
}

#[test]
fn intervals_repeat_and_stop_when_cleared_from_their_callback() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.n = 0; const id = setInterval(() => { if (++n === 5) clearInterval(id); }, 100);",
        );
        page.advance_time(ms(250));
        assert_eq!(eval(&mut page, "n"), "2");
        page.advance_time(ms(10_000));
        assert_eq!(eval(&mut page, "n"), "5");
        assert_eq!(page.pending_timers(), 0);
    });
}

#[test]
fn intervals_survive_exceptions() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.n = 0; setInterval(() => { n++; throw new Error('tick ' + n); }, 10);",
        );
        page.advance_time(ms(30));
        assert_eq!(eval(&mut page, "n"), "3");
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(errors[0].contains("Error: tick 1"), "{errors:?}");
    });
}

#[test]
fn string_handlers_are_compiled_as_classic_scripts() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.x = 1; setTimeout('x += 10; var declared = true;', 5, 'ignored'); \
             setTimeout({ toString() { return 'x *= 2' } }, 6);",
        );
        page.advance_time(ms(10));
        assert_eq!(eval(&mut page, "[x, declared].join()"), "22,true");
        // A syntax error is reported when the timer fires, not when set.
        js::run_clean(&mut page, "setTimeout('(', 1)");
        let before = js::errors(&page).len();
        page.advance_time(ms(1));
        assert_eq!(js::errors(&page).len(), before + 1);
        assert!(
            js::errors(&page)[before].contains("SyntaxError"),
            "{:?}",
            js::errors(&page)
        );
    });
}

#[test]
fn timer_argument_conversion_errors() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(&mut page, "try { setTimeout() } catch (e) { e.name }"),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { setTimeout(Symbol()) } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { setTimeout(() => {}, { valueOf() { throw new RangeError('t') } }) } catch (e) { e.name }"
            ),
            "RangeError"
        );
        assert_eq!(page.pending_timers(), 0);
        // Timeouts convert as WebIDL longs: NaN is 0, 2^32 + 5 wraps to 5.
        js::run_clean(
            &mut page,
            "window.log = []; setTimeout(() => log.push('nan'), NaN); \
             setTimeout(() => log.push('wrap'), 4294967301); \
             setTimeout(() => log.push('neg'), -100);",
        );
        assert_eq!(eval(&mut page, "log.join()"), "nan,neg");
        page.advance_time(ms(5));
        assert_eq!(eval(&mut page, "log.join()"), "nan,neg,wrap");
    });
}

#[test]
fn nested_zero_timeouts_are_clamped_to_four_ms() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.times = []; \
             (function f() { times.push(performance.now()); if (times.length < 10) setTimeout(f, 0); })();",
        );
        page.advance_time(ms(100));
        // The direct call, then timers set at nesting levels 0–5 run
        // without delay; the one set by the 6th callback (level 6 > 5) is
        // clamped, and so is every later one.
        assert_eq!(
            eval(&mut page, "times.map(t => t - times[0]).join()"),
            "0,0,0,0,0,0,0,4,8,12"
        );
    });
}

#[test]
fn zero_ms_intervals_are_clamped_and_do_not_hang() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(&mut page, "window.n = 0; setInterval(() => n++, 0);");
        page.advance_time(ms(1000));
        // Rearmed at nesting levels 1–5 without delay (6 runs at time 0),
        // then once the level exceeds 5 every 4 ms: 250 more runs.
        assert_eq!(eval(&mut page, "n"), "256");
    });
}

#[test]
fn timers_run_in_due_order_then_insertion_order() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.log = []; \
             for (const [name, t] of [['c', 30], ['a', 10], ['b', 10], ['d', 20], ['e', 10]]) \
               setTimeout(() => log.push(name), t);",
        );
        page.advance_time(ms(50));
        assert_eq!(eval(&mut page, "log.join('')"), "abedc");
    });
}

#[test]
fn microtasks_run_after_each_timer_callback() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.log = []; \
             setTimeout(() => { log.push('t1'); Promise.resolve().then(() => log.push('m1')); }, 5); \
             setTimeout(() => { log.push('t2'); queueMicrotask(() => log.push('m2')); }, 5);",
        );
        page.advance_time(ms(5));
        assert_eq!(eval(&mut page, "log.join()"), "t1,m1,t2,m2");
    });
}

#[test]
fn hostile_timer_counts_are_bounded() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "let zero = 0; for (let i = 0; i < 100005; i++) { if (setTimeout(() => {}, 1e6) === 0) zero++; } zero"
            ),
            "5"
        );
        assert_eq!(page.pending_timers(), 100_000);
        // Clearing in a loop leaves nothing behind.
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 300000; i++) clearTimeout(i);",
        );
        assert_eq!(page.pending_timers(), 0);
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 50000; i++) clearTimeout(setTimeout(() => {}, 5));",
        );
        assert_eq!(page.pending_timers(), 0);
    });
}

#[test]
fn timers_reset_with_the_document() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "setInterval(() => {}, 10); requestAnimationFrame(() => {});",
        );
        assert_eq!(page.pending_timers(), 1);
        page.load_html("<!doctype html><p>next</p>", js::URL);
        assert_eq!(page.pending_timers(), 0);
        assert_eq!(page.pending_animation_frame_callbacks(), 0);
        // Virtual time stays on for the new document.
        let t: f64 = eval(&mut page, "performance.now()").parse().unwrap();
        page.advance_time(ms(250));
        let later: f64 = eval(&mut page, "performance.now()").parse().unwrap();
        assert!((later - t - 250.0).abs() < 1e-6);
    });
}

#[test]
fn timers_set_during_parsing_run_after_load() {
    js::on_tab_thread(|| {
        let mut page = timed_page(
            "<!doctype html><script>window.log = []; setTimeout(() => log.push(typeof later), 0);\
             setTimeout(() => log.push('late'), 1000);</script><p>x</p><script>var later = 1;</script>",
        );
        assert_eq!(eval(&mut page, "log.join()"), "number");
        page.advance_time(ms(1000));
        assert_eq!(eval(&mut page, "log.join()"), "number,late");
    });
}

// ----------------------------------------------------------------------
// queueMicrotask
// ----------------------------------------------------------------------

#[test]
fn queue_microtask_runs_before_the_next_task() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "window.log = []; queueMicrotask(() => log.push('micro')); \
                 setTimeout(() => log.push('task')); log.push('sync'); log.join()"
            ),
            "sync"
        );
        assert_eq!(eval(&mut page, "log.join()"), "sync,micro,task");
        assert_eq!(
            eval(
                &mut page,
                "try { queueMicrotask('x') } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(&mut page, "try { queueMicrotask() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

#[test]
fn queue_microtask_exceptions_are_reported() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        page.evaluate_script(
            "window.after = false; queueMicrotask(() => { throw new TypeError('boom') }); \
             queueMicrotask(() => { after = true });",
        );
        assert_eq!(eval(&mut page, "after"), "true");
        let errors = js::errors(&page);
        assert!(
            errors.iter().any(|e| e.contains("TypeError: boom")),
            "{errors:?}"
        );
    });
}

// ----------------------------------------------------------------------
// Animation frames
// ----------------------------------------------------------------------

#[test]
fn animation_frames_run_when_rendering() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html><div id=box></div>");
        js::run_clean(
            &mut page,
            "window.log = []; \
             const a = requestAnimationFrame(t => log.push('a' + t)); \
             const b = requestAnimationFrame(function (t) { log.push(typeof t + (this === undefined || this === window)); }); \
             const c = requestAnimationFrame(() => log.push('c')); \
             cancelAnimationFrame(c); \
             window.ids = [a, b, c];",
        );
        assert_eq!(page.pending_animation_frame_callbacks(), 2);
        page.advance_time(ms(16));
        assert_eq!(eval(&mut page, "log.join()"), "");
        page.render();
        assert_eq!(eval(&mut page, "log.join()"), "a16,numbertrue");
        assert_eq!(eval(&mut page, "ids.join()"), "1,2,3");
        assert_eq!(page.pending_animation_frame_callbacks(), 0);
    });
}

#[test]
fn animation_frame_callbacks_registered_during_a_frame_wait_for_the_next() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html><div id=box></div>");
        js::run_clean(
            &mut page,
            "window.frames_seen = []; \
             (function step(t) { frames_seen.push(t); \
               if (frames_seen.length < 3) requestAnimationFrame(step); })(0);",
        );
        page.advance_time(ms(10));
        page.render();
        assert_eq!(eval(&mut page, "frames_seen.join()"), "0,10");
        page.advance_time(ms(16));
        page.render();
        assert_eq!(eval(&mut page, "frames_seen.join()"), "0,10,26");
        page.render();
        assert_eq!(eval(&mut page, "frames_seen.join()"), "0,10,26");
    });
}

#[test]
fn animation_frame_cancelled_by_an_earlier_callback_does_not_run() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.log = []; \
             requestAnimationFrame(() => { log.push(1); cancelAnimationFrame(window.second); }); \
             window.second = requestAnimationFrame(() => log.push(2)); \
             requestAnimationFrame(() => { log.push(3); throw new Error('frame'); }); \
             requestAnimationFrame(() => log.push(4));",
        );
        page.render();
        assert_eq!(eval(&mut page, "log.join()"), "1,3,4");
        assert!(js::errors(&page).iter().any(|e| e.contains("Error: frame")));
    });
}

#[test]
fn animation_frame_argument_errors() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "try { requestAnimationFrame('x') } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { requestAnimationFrame() } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { cancelAnimationFrame() } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(eval(&mut page, "cancelAnimationFrame(12345); 'ok'"), "ok");
    });
}

// ----------------------------------------------------------------------
// Idle callbacks
// ----------------------------------------------------------------------

#[test]
fn idle_callbacks_run_when_the_loop_is_idle() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "window.log = []; \
                 const a = requestIdleCallback(d => log.push('a:' + d.didTimeout + ':' + (d.timeRemaining() > 0) + ':' + (d instanceof IdleDeadline))); \
                 const b = requestIdleCallback(() => log.push('b')); \
                 const c = requestIdleCallback(() => log.push('c')); \
                 cancelIdleCallback(b); \
                 [a, b, c].join()"
            ),
            "1,2,3"
        );
        assert_eq!(eval(&mut page, "log.join()"), "a:false:true:true,c");
    });
}

#[test]
fn idle_callbacks_registered_from_idle_callbacks_wait_for_the_next_period() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        js::run_clean(
            &mut page,
            "window.times = []; \
             (function again() { times.push(performance.now()); if (times.length < 4) requestIdleCallback(again); })();",
        );
        // One run per idle period of up to 50 ms.
        page.advance_time(ms(200));
        assert_eq!(
            eval(&mut page, "times.map(t => t - times[0]).join()"),
            "0,0,50,100"
        );
    });
}

#[test]
fn idle_callbacks_time_out() {
    js::on_tab_thread(|| {
        let mut page = timed_page("<!doctype html>");
        // The first callback runs in the first idle period (up to 50 ms
        // long); the callbacks it registers wait for the next period,
        // 50 ms later — unless their timeout elapses first.
        js::run_clean(
            &mut page,
            "window.log = []; \
             requestIdleCallback(d => { \
               const left = d.timeRemaining(); \
               log.push('first:' + d.didTimeout + ':' + (left > 40 && left <= 50)); \
               requestIdleCallback(d => log.push('hurried:' + d.didTimeout + ':' + d.timeRemaining()), { timeout: 10 }); \
               requestIdleCallback(d => log.push('patient:' + d.didTimeout), { timeout: 1000 }); \
             }, { timeout: 30 });",
        );
        assert_eq!(eval(&mut page, "log.join()"), "first:false:true");
        page.advance_time(ms(9));
        assert_eq!(eval(&mut page, "log.join()"), "first:false:true");
        page.advance_time(ms(1));
        assert_eq!(
            eval(&mut page, "log.join()"),
            "first:false:true,hurried:true:0"
        );
        page.advance_time(ms(40));
        assert_eq!(
            eval(&mut page, "log.join()"),
            "first:false:true,hurried:true:0,patient:false"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { requestIdleCallback(() => {}, 5) } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut page,
                "try { requestIdleCallback(5) } catch (e) { e.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(&mut page, "try { new IdleDeadline() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// Dialogs and other operations
// ----------------------------------------------------------------------

#[test]
fn dialogs_are_skipped_and_noted() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "[alert('hi'), alert(), confirm('sure?'), prompt('name?', 'x'), print(), \
                  focus(), blur(), close()].map(String).join()"
            ),
            "undefined,undefined,false,null,undefined,undefined,undefined,undefined"
        );
        let notes: Vec<String> = page
            .compat()
            .entries()
            .into_iter()
            .map(|e| e.feature.to_string())
            .collect();
        assert!(
            notes.iter().any(|f| f.contains("window.alert")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|f| f.contains("window.confirm")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|f| f.contains("window.prompt")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|f| f.contains("window.print")),
            "{notes:?}"
        );
        assert!(
            page.console()
                .iter()
                .any(|e| e.message.contains("Scripts may close only the windows")),
        );
        assert_eq!(
            eval(
                &mut page,
                "try { alert({ toString() { throw new SyntaxError() } }) } catch (e) { e.name }"
            ),
            "SyntaxError"
        );
    });
}

#[test]
fn report_error_reports_without_throwing() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "reportError(new RangeError('reported')); reportError('plain'); 'after'"
            ),
            "after"
        );
        let errors = js::errors(&page);
        assert!(
            errors.iter().any(|e| e == "Uncaught RangeError: reported"),
            "{errors:?}"
        );
        assert!(errors.iter().any(|e| e == "Uncaught plain"), "{errors:?}");
        assert_eq!(
            eval(&mut page, "try { reportError() } catch (e) { e.name }"),
            "TypeError"
        );
    });
}

#[test]
fn stop_aborts_loading() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><script>window.stop();</script><p>not parsed</p>\
             <script>window.ran = true;</script>",
        );
        assert_eq!(eval(&mut page, "typeof ran"), "undefined");
        assert_eq!(
            page.ready_state(),
            ferrite_engine::DocumentReadyState::Complete
        );
    });
}

#[test]
fn absent_members_stay_absent() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "['structuredClone', 'matchMedia', 'getComputedStyle', 'scrollTo', 'location', \
                  'history', 'localStorage', 'open', 'postMessage'].filter(n => n in window).join()"
            ),
            ""
        );
    });
}
