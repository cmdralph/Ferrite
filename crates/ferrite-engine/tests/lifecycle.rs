//! Document lifecycle events (HTML §13.2.7 "the end": `readystatechange`,
//! `DOMContentLoaded`, `load`, `pageshow`), script element `load`/`error`
//! events (HTML §4.12.1.1 "execute the script element"), synchronous
//! preparation of scripts inserted by script (HTML §4.12.1.1, from the
//! post-connection steps), and the unloading events (`beforeunload`,
//! `pagehide`, `unload`, and the navigations their listeners cannot
//! start, HTML §7.4.2.2), end to end through real JavaScript.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{FakeSink, Resp, Server, config, net};
use ferrite_engine::{DocumentReadyState, EngineCommand, TabId, spawn_tab};
use ferrite_script::BoaEngine;

/// Listeners that record the lifecycle into `log`, installed by the first
/// script of a document.
const RECORDER: &str = "<script>\
    var log = [];\
    document.addEventListener('readystatechange', function (e) {\
      log.push('rsc:' + document.readyState + ':' + e.bubbles + ':' + e.cancelable);\
    });\
    document.addEventListener('DOMContentLoaded', function (e) {\
      log.push('dcl:' + (e.target === document) + ':' + e.bubbles + ':' + e.cancelable + ':' + e.isTrusted);\
    });\
    window.addEventListener('DOMContentLoaded', function (e) {\
      log.push('dcl@window:' + (e.currentTarget === window));\
    });\
    window.addEventListener('load', function (e) {\
      log.push('load:' + (e.target === document) + ':' + (e.currentTarget === window) + ':' + document.readyState);\
    });\
    document.addEventListener('load', function () { log.push('load@document'); });\
    window.addEventListener('pageshow', function (e) {\
      log.push('pageshow:' + e.persisted + ':' + (e.target === document));\
    });\
    </script>";

#[test]
fn the_end_fires_lifecycle_events_in_order() {
    js::on_tab_thread(|| {
        let html = format!(
            "<!doctype html>{RECORDER}\
             <script defer src=\"data:text/javascript,log.push('defer:'+document.readyState)\"></script>\
             <script>log.push('inline:' + document.readyState)</script><p>x</p>"
        );
        let mut page = js::page(&html);
        assert_eq!(page.ready_state(), DocumentReadyState::Complete);
        assert_eq!(
            js::eval(&mut page, "log.join(' ')"),
            "inline:loading rsc:interactive:false:false defer:interactive \
             dcl:true:true:false:true dcl@window:true rsc:complete:false:false \
             load:true:true:complete pageshow:false:true"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn async_scripts_run_before_load_and_after_readiness_is_announced() {
    js::on_tab_thread(|| {
        let html = format!(
            "<!doctype html>{RECORDER}\
             <script async src=\"data:text/javascript,log.push('async')\"></script><p>x</p>"
        );
        let mut page = js::page(&html);
        let log = js::eval(&mut page, "log.join(' ')");
        let position = |what: &str| {
            log.find(what)
                .unwrap_or_else(|| panic!("{what} missing in {log}"))
        };
        assert!(position("async") < position("load:"), "{log}");
        assert!(position("rsc:interactive") < position("dcl:"), "{log}");
        assert!(position("rsc:complete") < position("load:"), "{log}");
        assert!(position("load:") < position("pageshow"), "{log}");
        // Each event fires once.
        assert_eq!(log.matches("load:").count(), 1, "{log}");
        assert_eq!(log.matches("rsc:complete").count(), 1, "{log}");
    });
}

#[test]
fn lifecycle_events_fire_once_and_not_again_after_more_scripts() {
    js::on_tab_thread(|| {
        let html = format!("<!doctype html>{RECORDER}<p>x</p>");
        let mut page = js::page(&html);
        let first = js::eval(&mut page, "log.join(' ')");
        js::run_clean(
            &mut page,
            "document.body.appendChild(document.createElement('p'));",
        );
        assert_eq!(js::eval(&mut page, "log.join(' ')"), first);
        assert_eq!(js::eval(&mut page, "document.readyState"), "complete");
    });
}

#[test]
fn external_scripts_fire_load_and_failed_fetches_fire_error() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        js::run_clean(
            &mut page,
            "window.events = [];\
             function external(src, name) {\
               var s = document.createElement('script');\
               s.src = src;\
               s.addEventListener('load', function (e) {\
                 events.push(name + ':load:' + (e.target === s) + ':' + e.bubbles + ':' + window.ran);\
               });\
               s.addEventListener('error', function (e) {\
                 events.push(name + ':error:' + e.bubbles + ':' + e.cancelable);\
               });\
               document.head.appendChild(s);\
             }\
             external('data:text/javascript,window.ran=1', 'ok');\
             external('https://offline.invalid/missing.js', 'failed');",
        );
        let events = js::eval(&mut page, "events.sort().join(' ')");
        assert_eq!(events, "failed:error:false:false ok:load:true:false:1");
        // Inline scripts fire neither.
        js::run_clean(
            &mut page,
            "var inline = document.createElement('script');\
             inline.addEventListener('load', function () { events.push('inline:load'); });\
             inline.textContent = 'window.inlineRan = true';\
             document.head.appendChild(inline);",
        );
        assert_eq!(js::eval(&mut page, "String(window.inlineRan)"), "true");
        assert!(!js::eval(&mut page, "events.join()").contains("inline"));
    });
}

#[test]
fn invalid_script_urls_queue_an_error_event() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        js::run_clean(
            &mut page,
            "window.events = [];\
             var s = document.createElement('script');\
             s.src = 'https://[invalid';\
             s.addEventListener('error', function () { events.push('error'); });\
             document.body.appendChild(s);\
             events.push('inserted');",
        );
        // The error event is a queued task: after the inserting script.
        assert_eq!(js::eval(&mut page, "events.join()"), "inserted,error");
    });
}

#[test]
fn inline_scripts_inserted_by_script_run_before_insertion_returns() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        let order = js::eval(
            &mut page,
            "var order = [];\
             var s = document.createElement('script');\
             s.textContent = 'order.push(\"inserted\")';\
             order.push('before');\
             document.body.appendChild(s);\
             order.push('after');\
             order.join()",
        );
        assert_eq!(order, "before,inserted,after");
        // jQuery's globalEval: insert and remove at once; the script ran.
        let ran = js::eval(
            &mut page,
            "var s2 = document.createElement('script');\
             s2.text = 'window.globalEvalRan = (window.globalEvalRan || 0) + 1';\
             document.head.appendChild(s2).parentNode.removeChild(s2);\
             String(window.globalEvalRan)",
        );
        assert_eq!(ran, "1");
        // Moving or re-inserting a started script never runs it again.
        let again = js::eval(
            &mut page,
            "document.body.appendChild(s2); document.head.appendChild(s2);\
             document.body.appendChild(s);\
             String(window.globalEvalRan) + ',' + order.filter(function (x) { return x === 'inserted'; }).length",
        );
        assert_eq!(again, "1,1");
    });
}

#[test]
fn nested_and_fragment_insertions_run_in_tree_order() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        let order = js::eval(
            &mut page,
            "var order = [];\
             function script(code) { var s = document.createElement('script'); s.textContent = code; return s; }\
             var f = document.createDocumentFragment();\
             f.appendChild(script('order.push(1); document.body.appendChild(script(\"order.push(3)\"));'));\
             f.appendChild(script('order.push(2)'));\
             document.body.appendChild(f);\
             order.join()",
        );
        // Script 1 inserts script 3, which runs inside script 1, before
        // script 2's turn.
        assert_eq!(order, "1,3,2");
        // `currentScript` is the running script, and back afterwards.
        let current = js::eval(
            &mut page,
            "var seen = [];\
             var outer = script('seen.push(document.currentScript === outer);\
               var inner = script(\"seen.push(document.currentScript !== outer)\");\
               document.body.appendChild(inner);\
               seen.push(document.currentScript === outer);');\
             document.body.appendChild(outer);\
             seen.join() + ',' + (document.currentScript === null)",
        );
        assert_eq!(current, "true,true,true,true");
    });
}

#[test]
fn scripts_given_text_or_src_after_insertion_run_then() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        let order = js::eval(
            &mut page,
            "var order = [];\
             var s = document.createElement('script');\
             document.body.appendChild(s);\
             order.push('empty inserted');\
             s.appendChild(document.createTextNode('order.push(\"ran\")'));\
             order.push('text added');\
             s.appendChild(document.createTextNode('order.push(\"twice\")'));\
             order.join()",
        );
        assert_eq!(order, "empty inserted,ran,text added");
    });
}

#[test]
fn scripts_from_markup_templates_and_other_documents_never_run() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        js::run_clean(
            &mut page,
            "window.ran = [];\
             document.body.innerHTML = '<script>ran.push(\"innerHTML\")<\\/script>';\
             document.body.insertAdjacentHTML('beforeend', '<script>ran.push(\"adjacent\")<\\/script>');\
             var moved = document.body.querySelector('script');\
             document.head.appendChild(moved);\
             var t = document.createElement('template');\
             t.innerHTML = '<script>ran.push(\"template\")<\\/script>';\
             document.body.appendChild(t);\
             var tpl = document.createElement('template');\
             document.body.appendChild(tpl);\
             var inTemplate = document.createElement('script');\
             inTemplate.textContent = 'ran.push(\"template contents\")';\
             tpl.content.appendChild(inTemplate);\
             var other = document.implementation.createHTMLDocument('x');\
             var foreign = other.createElement('script');\
             foreign.textContent = 'ran.push(\"foreign\")';\
             other.body.appendChild(foreign);\
             document.body.appendChild(foreign);\
             var created = document.createElement('script');\
             created.textContent = 'ran.push(\"adopted later\")';\
             other.body.appendChild(created);\
             document.body.appendChild(document.adoptNode(created));",
        );
        assert_eq!(js::eval(&mut page, "ran.join()"), "");
        // A script created in the page's document and kept in a template's
        // contents runs once it is moved into the document.
        assert_eq!(
            js::eval(
                &mut page,
                "document.body.appendChild(inTemplate); ran.join()"
            ),
            "template contents"
        );
    });
}

#[test]
fn deeply_nested_insertions_are_bounded_and_all_run() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        js::run_clean(
            &mut page,
            "window.n = 0; window.maxDepth = 0; window.depth = 0;\
             function step() {\
               n++; depth++; if (depth > maxDepth) maxDepth = depth;\
               if (n < 300) {\
                 var s = document.createElement('script');\
                 s.textContent = 'step()';\
                 document.body.appendChild(s);\
               }\
               depth--;\
             }\
             step();",
        );
        assert_eq!(js::eval(&mut page, "String(n)"), "300");
        let depth: u32 = js::eval(&mut page, "String(maxDepth)").parse().unwrap();
        assert!((2..=40).contains(&depth), "nesting depth {depth}");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn external_scripts_inserted_by_script_are_async_by_default() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body>");
        let sync = js::eval(
            &mut page,
            "window.order = [];\
             var s = document.createElement('script');\
             s.src = 'data:text/javascript,order.push(\"external\")';\
             document.body.appendChild(s);\
             order.push('after');\
             String(s.async) + ':' + order.join()",
        );
        assert_eq!(sync, "true:after");
        assert_eq!(js::eval(&mut page, "order.join()"), "after,external");
    });
}

#[test]
fn listener_errors_are_reported_and_loading_continues() {
    js::on_tab_thread(|| {
        let html = "<!doctype html><script>\
            var log = [];\
            document.addEventListener('DOMContentLoaded', function () { throw new Error('in dcl'); });\
            window.addEventListener('load', function () { log.push('load'); });\
            </script>";
        let mut page = js::page(html);
        assert_eq!(js::eval(&mut page, "log.join()"), "load");
        let errors = js::errors(&page);
        assert!(errors.iter().any(|e| e.contains("in dcl")), "{errors:?}");
    });
}

#[test]
fn microtasks_run_between_the_listeners_of_events_the_browser_fires() {
    // HTML §8.1.4.4: with no script on the stack, every listener of a
    // trusted event is followed by a microtask checkpoint; inside a
    // script's dispatchEvent the microtasks wait until the script ends.
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><script>\
             var log = [];\
             window.addEventListener('load', function () {\
               Promise.resolve().then(function () { log.push('micro1'); });\
               log.push('first');\
             });\
             window.addEventListener('load', function () { log.push('second'); });\
             </script>",
        );
        assert_eq!(js::eval(&mut page, "log.join()"), "first,micro1,second");
        assert_eq!(
            js::eval(
                &mut page,
                "log = [];\
                 const t = new EventTarget();\
                 t.addEventListener('x', () => { Promise.resolve().then(() => log.push('micro')); log.push('a'); });\
                 t.addEventListener('x', () => log.push('b'));\
                 t.dispatchEvent(new Event('x'));\
                 log.join()"
            ),
            "a,b"
        );
        assert_eq!(js::eval(&mut page, "log.join()"), "a,b,micro");
    });
}

#[test]
fn navigating_away_fires_beforeunload_pagehide_and_unload() {
    js::on_tab_thread(|| {
        // The old document's realm is gone afterwards, so its listeners
        // report through `alert()`, which the compat log records.
        let mut page = js::page(
            "<!doctype html><script>\
             var log = [];\
             window.addEventListener('beforeunload', function (e) {\
               log.push('beforeunload:' + e.cancelable + ':' + document.readyState);\
             });\
             window.addEventListener('pagehide', function (e) {\
               log.push('pagehide:' + e.persisted + ':' + (e.target === document));\
             });\
             window.addEventListener('unload', function (e) {\
               log.push('unload:' + e.cancelable + ':' + (e.target === document));\
               alert(log.join(' '));\
             });\
             </script>",
        );
        page.load_url("about:blank").unwrap();
        let alerts: Vec<String> = page
            .compat()
            .entries()
            .into_iter()
            .filter(|e| e.feature.starts_with("window.alert()"))
            .map(|e| e.detail.to_string())
            .collect();
        assert_eq!(
            alerts,
            vec!["beforeunload:true:complete pagehide:false:true unload:false:true".to_string()]
        );
    });
}

#[test]
fn links_activated_while_unloading_are_not_followed() {
    // HTML §7.4.2.2 "navigate" ignores navigations while the document's
    // unload counter is raised, as "checking if unloading is canceled"
    // (§7.4.2.3) does around beforeunload: a listener clicking a link (or
    // a fragment link) cannot replace the navigation away, and cannot keep
    // restarting it.
    let server = Server::start(|req| match req.path.as_str() {
        "/trap" => Resp::html(
            "<!doctype html><a id=b href=/b>b</a><a id=f href=#frag>f</a><script>\
             window.addEventListener('beforeunload', function () {\
               document.getElementById('b').click();\
               document.getElementById('f').click(); });\
             window.addEventListener('pagehide', function () {\
               document.getElementById('b').click(); });</script>",
        ),
        "/b" => Resp::html("<title>B</title>b").delay(Duration::from_millis(50)),
        "/c" => Resp::html("<title>C</title>c").delay(Duration::from_millis(50)),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let mut cfg = config(net());
    cfg.script = Some(Arc::new(BoaEngine));
    let t = spawn_tab(TabId(7), cfg, None, sink.clone()).unwrap();
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/trap")
    }));
    sink.wait_finished();
    sink.clear();
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/c")
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && sink.committed_urls().is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
    sink.wait_finished();
    assert_eq!(sink.committed_urls(), vec![server.url("/c")]);
    assert_eq!(server.count("/b"), 0);
    assert_eq!(server.count("/c"), 1);
}
