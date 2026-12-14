//! `location`, `history` and script-driven navigation (HTML §7.2.4,
//! §7.2.5, §7.4): the synchronous parts (the URL, `history.length` and
//! `history.state` are right on the next line), `popstate` and
//! `hashchange`, cross-document navigations and traversals a script
//! requests, the checks that keep a script away from `file:` and
//! `ferrite:` pages, and what the UI is told, through real JavaScript.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{FakeSink, Resp, Server, address_bar, config, net};
use ferrite_engine::{ConsoleLevel, EngineCommand, EngineEvent, HeadlessPage, TabId, spawn_tab};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

/// A scripted page that can fetch from a local server.
fn net_page() -> HeadlessPage {
    let mut page = HeadlessPage::new(Arc::new(AhemFont), Some(net()), Size::new(800.0, 600.0));
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page
}

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

/// Run `source` and check nothing was reported as an error.
fn run(page: &mut HeadlessPage, source: &str) {
    js::run_clean(page, source);
}

/// The error a script's evaluation throws, as `name: message`.
fn throws(page: &mut HeadlessPage, source: &str) -> String {
    eval(
        page,
        &format!(
            "(() => {{ try {{ {source}; return 'no error'; }} \
             catch (e) {{ return e.name + ': ' + e.message; }} }})()"
        ),
    )
}

/// A site where every page of `/spa/…` is the same recording document,
/// `/a`, `/b` and `/c` are plain pages and `/redirecting` navigates from a
/// script while parsing.
fn site() -> Server {
    Server::start(|req| {
        let path = req.path.split('?').next().unwrap_or("");
        match path {
            "/a" | "/b" | "/c" => Resp::html(&format!(
                "<!doctype html><title>{path}</title><a id=l href=/b>link</a>{RECORD}"
            )),
            "/redirecting" => Resp::html("<!doctype html><script>location.href = '/b'</script>"),
            "/hash-on-load" => Resp::html(
                "<!doctype html><script>addEventListener('load', function () {\
                 location.hash = 'h'; });</script>",
            ),
            p if p.starts_with("/spa/") => {
                Resp::html(&format!("<!doctype html><title>spa</title>{RECORD}"))
            }
            _ => Resp::not_found(),
        }
    })
}

/// Records `popstate` and `hashchange` into `log`.
const RECORD: &str = "<script>var log = [];\
    addEventListener('popstate', function (e) {\
      log.push('pop:' + String(e.state) + ':' + location.pathname + location.hash);\
    });\
    addEventListener('hashchange', function (e) {\
      log.push('hash:' + e.oldURL.replace(/^.*?\\/\\/[^\\/]*/, '') + '>' + e.newURL.replace(/^.*?\\/\\/[^\\/]*/, ''));\
    });</script>";

fn load(page: &mut HeadlessPage, server: &Server, path: &str) {
    page.load_url(&server.url(path)).unwrap();
}

/// A scripted page with `html` loaded at an `https` URL (offline).
fn offline(html: &str) -> HeadlessPage {
    js::page(html)
}

// ----------------------------------------------------------------------
// Location: members
// ----------------------------------------------------------------------

#[test]
fn location_reports_the_documents_url() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.load_html(
            "<!doctype html>",
            "https://user:pw@example.test:8443/dir/page.html?a=1&b=2#frag",
        );
        assert_eq!(
            eval(
                &mut page,
                "[location.href, location.origin, location.protocol, location.host, \
                 location.hostname, location.port, location.pathname, location.search, \
                 location.hash].join(' | ')"
            ),
            "https://user:pw@example.test:8443/dir/page.html?a=1&b=2#frag | \
             https://example.test:8443 | https: | example.test:8443 | example.test | 8443 | \
             /dir/page.html | ?a=1&b=2 | #frag"
        );
        assert_eq!(
            eval(
                &mut page,
                "String(location) + ' ' + location.toString() + ' ' + `${location}`"
            ),
            "https://user:pw@example.test:8443/dir/page.html?a=1&b=2#frag \
             https://user:pw@example.test:8443/dir/page.html?a=1&b=2#frag \
             https://user:pw@example.test:8443/dir/page.html?a=1&b=2#frag"
        );
        assert_eq!(
            eval(
                &mut page,
                "[document.location === location, window.location === location, \
                 document.URL === location.href, document.documentURI === location.href, \
                 location instanceof Location, typeof Location, \
                 Object.prototype.toString.call(location)].join()"
            ),
            "true,true,true,true,true,function,[object Location]"
        );
        // Empty components.
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "[location.port, location.search, location.hash].join('|')"
            ),
            "||"
        );
    });
}

#[test]
fn location_members_are_unforgeable_own_properties() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "['href','origin','protocol','host','hostname','port','pathname','search','hash',\
                 'assign','replace','reload','toString'].map(n => {\
                   const d = Object.getOwnPropertyDescriptor(location, n);\
                   return n + ':' + (d ? d.configurable : 'missing');\
                 }).join(' ')"
            ),
            "href:false origin:false protocol:false host:false hostname:false port:false \
             pathname:false search:false hash:false assign:false replace:false reload:false \
             toString:false"
        );
        assert_eq!(
            eval(
                &mut page,
                "['href','assign','hash','toString'].map(n => Location.prototype.hasOwnProperty(n)).join()"
            ),
            "false,false,false,false"
        );
        // Strict code cannot delete or redefine them.
        let fail = throws(
            &mut page,
            "(function () { 'use strict'; delete location.href; })()",
        );
        assert!(fail.starts_with("TypeError:"), "{fail}");
        assert_eq!(
            eval(
                &mut page,
                "(() => { try { Object.defineProperty(location, 'assign', { value: 1 }); \
                 return 'redefined'; } catch (e) { return e.name; } })()"
            ),
            "TypeError"
        );
        // The Window and Document attributes are unforgeable too.
        assert_eq!(
            eval(
                &mut page,
                "[Object.getOwnPropertyDescriptor(window, 'location'), \
                  Object.getOwnPropertyDescriptor(document, 'location')]\
                 .map(d => d.configurable + ':' + typeof d.set).join()"
            ),
            "false:function,false:function"
        );
        // The accessors check `this`.
        assert_eq!(
            eval(
                &mut page,
                "const get = Object.getOwnPropertyDescriptor(location, 'href').get;\
                 const r = [];\
                 try { get.call({}); } catch (e) { r.push(e.name); }\
                 try { location.assign.call({}, '#x'); } catch (e) { r.push(e.name); }\
                 r.join()"
            ),
            "TypeError,TypeError"
        );
        // `ancestorOrigins` needs `DOMStringList`, which does not exist: it
        // is left undefined, which feature detection sees.
        assert_eq!(
            eval(&mut page, "String(location.ancestorOrigins)"),
            "undefined"
        );
    });
}

#[test]
fn documents_without_a_browsing_context_have_a_null_location() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "const d = document.implementation.createHTMLDocument('x');\
                 [String(d.location), String(new Document().location), \
                  Object.getOwnPropertyDescriptor(d, 'location') === undefined].join()"
            ),
            "null,null,true"
        );
        assert_eq!(
            throws(
                &mut page,
                "document.implementation.createHTMLDocument('').location = '#x'"
            ),
            "TypeError: The document has no location to forward to."
        );
        assert_eq!(eval(&mut page, "location.hash"), "");
    });
}

// ----------------------------------------------------------------------
// Location: setters and fragment navigations
// ----------------------------------------------------------------------

#[test]
fn setting_hash_navigates_synchronously_within_the_document() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html><p id=x>x</p>");
        run(
            &mut page,
            "var log = [];\
             addEventListener('popstate', e => log.push('pop:' + e.state + ':' + location.hash));\
             addEventListener('hashchange', e => log.push('hash:' + e.oldURL + '>' + e.newURL));",
        );
        assert_eq!(eval(&mut page, "history.length"), "1");
        // Everything below is right on the next line; `hashchange` is a task.
        assert_eq!(
            eval(
                &mut page,
                "location.hash = 'a'; \
                 [location.hash, location.href, document.URL, history.length, \
                  history.state, log.join('+')].join(' | ')"
            ),
            "#a | https://example.test/dir/page.html#a | https://example.test/dir/page.html#a | \
             2 |  | pop:null:#a"
        );
        // After the script: popstate (synchronous) came first, then hashchange.
        assert_eq!(
            eval(&mut page, "log.join(' ')"),
            "pop:null:#a hash:https://example.test/dir/page.html>https://example.test/dir/page.html#a"
        );
        assert_eq!(
            eval(
                &mut page,
                "location.hash = '#a'; [history.length, log.length].join()"
            ),
            "2,2",
            "an unchanged hash does nothing"
        );
        // A leading "#" is dropped once; the empty string adds a bare "#".
        assert_eq!(
            eval(&mut page, "location.hash = '##b'; location.hash"),
            "##b"
        );
        assert_eq!(
            eval(
                &mut page,
                "location.hash = ''; [location.href, location.hash, history.length].join(' ')"
            ),
            "https://example.test/dir/page.html#  4"
        );
        assert_eq!(
            eval(&mut page, "location.hash = 'a b'; location.hash"),
            "#a%20b"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn href_to_a_fragment_of_this_document_is_a_fragment_navigation() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        run(&mut page, "var marker = 1;");
        assert_eq!(
            eval(
                &mut page,
                "location.href = '#one'; location.assign('#two'); location.replace('#three');\
                 [location.hash, history.length].join()"
            ),
            "#three,3",
            "assign pushes, replace replaces"
        );
        assert_eq!(
            eval(&mut page, "location.href = location.href; history.length"),
            "3",
            "navigating to the document's own URL replaces"
        );
        assert_eq!(eval(&mut page, "typeof marker"), "number", "same document");
        assert_eq!(
            eval(
                &mut page,
                "location = '#four'; [location.hash, history.length].join()"
            ),
            "#four,4",
            "window.location forwards to href"
        );
        assert_eq!(
            eval(&mut page, "document.location = '#five'; location.hash"),
            "#five"
        );
        assert_eq!(eval(&mut page, "typeof marker"), "number");
    });
}

#[test]
fn fragment_navigations_scroll_and_traversals_restore_the_scroll() {
    js::on_tab_thread(|| {
        let html = "<style>body { margin: 0; font: 10px/10px Ahem } div { height: 1000px }</style>\
                    <div></div><p id=t style='margin: 0; height: 10px'>t</p><div></div>";
        let mut page = offline(html);
        page.render();
        assert_eq!(page.scroll_position().y, 0.0);
        run(&mut page, "location.hash = 't'");
        page.render();
        assert_eq!(page.scroll_position().y, 1000.0);
        run(&mut page, "history.back()");
        page.render();
        assert_eq!(
            page.scroll_position().y,
            0.0,
            "traversal restores the scroll"
        );
        assert_eq!(eval(&mut page, "location.hash"), "");
        run(&mut page, "history.forward()");
        page.render();
        assert_eq!(page.scroll_position().y, 1000.0);

        // "manual" (of the entry traversed to) leaves the scroll position
        // to the page.
        run(&mut page, "history.back()");
        run(
            &mut page,
            "history.scrollRestoration = 'manual'; history.forward()",
        );
        page.render();
        assert_eq!(page.scroll_position().y, 1000.0);
        run(&mut page, "history.back()");
        page.render();
        assert_eq!(eval(&mut page, "location.hash"), "");
        assert_eq!(page.scroll_position().y, 1000.0);
    });
}

#[test]
fn scripts_see_where_fragment_navigations_and_traversals_scroll() {
    js::on_tab_thread(|| {
        let html = "<style>body { margin: 0; font: 10px/10px Ahem } div { height: 1000px }</style>\
                    <div></div><p id=t style='margin: 0; height: 10px'>t</p><div></div>";
        let mut page = offline(html);
        page.render();
        // At once, and the last scroll wins.
        assert_eq!(
            eval(
                &mut page,
                "location.hash = 't'; [scrollY, document.getElementById('t').getBoundingClientRect().top].join()"
            ),
            "1000,0"
        );
        assert_eq!(page.scroll_position().y, 1000.0);
        assert_eq!(
            eval(
                &mut page,
                "location.hash = ''; scrollTo(0, 300); location.hash = 't'; scrollBy(0, 20); scrollY"
            ),
            "1020"
        );
        assert_eq!(page.scroll_position().y, 1020.0);
        // The entry left remembers the position its script had scrolled to.
        run(&mut page, "history.back()");
        assert_eq!(page.scroll_position().y, 300.0);
        run(
            &mut page,
            "scrollTo(0, 40); history.pushState(1, ''); scrollTo(0, 50); history.back()",
        );
        assert_eq!(page.scroll_position().y, 40.0);
        // Restoring the position comes after the `popstate` listeners,
        // unless the entry leaves it to them.
        run(
            &mut page,
            "onpopstate = () => scrollTo(0, 7); history.forward()",
        );
        assert_eq!(page.scroll_position().y, 50.0);
        assert_eq!(eval(&mut page, "scrollY"), "50");
        run(
            &mut page,
            "history.scrollRestoration = 'manual'; history.back()",
        );
        assert_eq!(page.scroll_position().y, 40.0);
        run(&mut page, "history.forward()");
        assert_eq!(page.scroll_position().y, 7.0);
        assert_eq!(eval(&mut page, "scrollY"), "7");
    });
}

#[test]
fn traversal_fires_popstate_then_hashchange_after_the_script() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        run(
            &mut page,
            "var log = [];\
             addEventListener('popstate', e => log.push('pop:' + e.state + ':' + location.hash));\
             addEventListener('hashchange', e => log.push('hash:' + e.oldURL.split('#')[1] + '>' + e.newURL.split('#')[1]));\
             location.hash = 'a'; location.hash = 'b';",
        );
        assert_eq!(
            eval(&mut page, "log.join(' ')"),
            "pop:null:#a pop:null:#b hash:undefined>a hash:a>b"
        );
        run(&mut page, "log.length = 0");
        // `back()` returns at once; the traversal happens afterwards.
        assert_eq!(
            eval(
                &mut page,
                "history.back(); [location.hash, history.length, log.length].join()"
            ),
            "#b,3,0"
        );
        assert_eq!(eval(&mut page, "log.join(' ')"), "pop:null:#a hash:b>a");
        assert_eq!(eval(&mut page, "location.hash"), "#a");
        run(&mut page, "log.length = 0; history.go(-1)");
        assert_eq!(
            eval(&mut page, "log.join(' ')"),
            "pop:null: hash:a>undefined"
        );
    });
}

// ----------------------------------------------------------------------
// History: pushState, replaceState, state
// ----------------------------------------------------------------------

#[test]
fn push_state_changes_the_url_and_history_at_once() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html><a id=a href=rel>l</a>");
        run(
            &mut page,
            "var log = [];\
             addEventListener('popstate', () => log.push('pop'));\
             addEventListener('hashchange', () => log.push('hash'));",
        );
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(5, 'ignored title', '/other/x?q=1#f');\
                 [location.href, document.URL, history.length, history.state, \
                  document.baseURI, document.getElementById('a').href].join(' | ')"
            ),
            "https://example.test/other/x?q=1#f | https://example.test/other/x?q=1#f | 2 | 5 | \
             https://example.test/other/x?q=1#f | https://example.test/other/rel"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.pushState('s', ''); [location.pathname, history.length, history.state].join()"
            ),
            "/other/x,3,s",
            "no URL keeps the document's URL"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(null, '', ''); [location.href, history.state === null].join()"
            ),
            "https://example.test/other/x?q=1,true",
            "an empty URL is the document's URL without its fragment"
        );
        // Neither pushState nor replaceState fires events.
        assert_eq!(
            eval(&mut page, "history.replaceState(1, ''); log.join()"),
            ""
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn replace_state_replaces_the_current_entry() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "history.pushState('one', '', '/one');\
                 history.replaceState('two', '', '/two');\
                 [location.pathname, history.length, history.state].join()"
            ),
            "/two,2,two"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.replaceState(undefined, ''); String(history.state) + ',' + location.pathname"
            ),
            "undefined,/two"
        );
        // Going back and forward finds the replaced state.
        run(&mut page, "history.back()");
        assert_eq!(
            eval(&mut page, "location.pathname + ',' + history.state"),
            "/dir/page.html,null"
        );
        run(&mut page, "history.forward()");
        assert_eq!(
            eval(&mut page, "location.pathname + ',' + history.state"),
            "/two,undefined"
        );
    });
}

#[test]
fn state_values_round_trip() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "const out = [];\
                 for (const v of [null, true, false, 0, -0, 1.5, NaN, 'text', '', 'multi\\u00e9\\ud83d\\ude00']) {\
                   history.replaceState(v, '');\
                   out.push(Object.is(history.state, v));\
                 }\
                 out.join()"
            ),
            "true,true,true,true,true,true,true,true,true,true"
        );
    });
}

#[test]
fn state_objects_are_copies_kept_with_their_entry() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        assert_eq!(
            eval(
                &mut page,
                "var o = { a: [1, { b: new Date(5) }], m: new Map([['k', new Uint8Array([1, 2])]]) }; o.self = o;\
                 history.pushState(o, ''); var s = history.state; o.a[0] = 9;\
                 [s !== o, s === history.state, s.self === s, s.a[0], s.a[1].b.getTime(), s.m.get('k').join('+')].join()"
            ),
            "true,true,true,1,5,1+2"
        );
        // Changing the copy does not change the entry's state, which a
        // traversal reads again and `popstate` hands out.
        run(
            &mut page,
            "s.a.length = 0; var seen; addEventListener('popstate', e => { seen = e.state; });\
             history.pushState(null, ''); history.back()",
        );
        assert_eq!(
            eval(
                &mut page,
                "[seen.a.length, seen === history.state, seen !== s, seen.self === seen].join()"
            ),
            "2,true,true,true"
        );
        // Objects count towards the size limit.
        let fail = throws(
            &mut page,
            "history.pushState(new Uint8Array(17 * 1024 * 1024), '')",
        );
        assert!(fail.starts_with("QuotaExceededError:"), "{fail}");
        let fail = throws(&mut page, "history.pushState(Array(600000).fill(0), '')");
        assert!(fail.starts_with("QuotaExceededError:"), "{fail}");
    });
}

#[test]
fn state_cannot_be_cloned_when_it_holds_functions_or_symbols() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        let fail = throws(&mut page, "history.pushState(() => 1, '')");
        assert!(fail.starts_with("DataCloneError:"), "{fail}");
        assert_eq!(
            eval(&mut page, "history.length"),
            "1",
            "a failed pushState changes nothing"
        );
        let fail = throws(&mut page, "history.replaceState(Symbol('s'), '')");
        assert!(fail.starts_with("DataCloneError:"), "{fail}");
    });
}

#[test]
fn state_is_bounded_per_entry_and_in_total() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        let fail = throws(
            &mut page,
            "history.pushState('x'.repeat(17 * 1024 * 1024), '')",
        );
        assert!(fail.starts_with("QuotaExceededError:"), "{fail}");
        assert_eq!(eval(&mut page, "history.length"), "1");
        // Four entries of 15 MiB fit; the fifth does not (64 MiB in all).
        assert_eq!(
            eval(
                &mut page,
                "const big = 'y'.repeat(15 * 1024 * 1024);\
                 const r = [];\
                 for (let i = 0; i < 5; i++) {\
                   try { history.pushState(big, ''); r.push('ok'); } catch (e) { r.push(e.name); }\
                 }\
                 r.join()"
            ),
            "ok,ok,ok,ok,QuotaExceededError"
        );
        // Replacing frees the old state's share.
        assert_eq!(
            eval(&mut page, "history.replaceState(big, ''); 'fine'"),
            "fine"
        );
    });
}

#[test]
fn urls_that_cannot_be_rewritten_throw_security_errors() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        for url in [
            "https://other.test/dir/page.html",
            "http://example.test/dir/page.html",
            "https://example.test:444/dir/page.html",
            "https://user@example.test/dir/page.html",
            "data:text/html,hi",
            "file:///etc/hosts",
            "https://[bad",
        ] {
            for method in ["pushState", "replaceState"] {
                let fail = throws(&mut page, &format!("history.{method}(null, '', '{url}')"));
                assert!(fail.starts_with("SecurityError:"), "{method} {url}: {fail}");
            }
        }
        assert_eq!(
            eval(&mut page, "[history.length, location.href].join()"),
            "1,https://example.test/dir/page.html"
        );
        // Same origin, different path, query and fragment are fine.
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(null, '', '//example.test/x'); location.href"
            ),
            "https://example.test/x"
        );
    });
}

#[test]
fn file_documents_may_only_change_query_and_fragment() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.load_html("<!doctype html>", "file:///tmp/app/index.html");
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(1, '', '?a=1#b'); location.href"
            ),
            "file:///tmp/app/index.html?a=1#b"
        );
        let fail = throws(&mut page, "history.pushState(1, '', 'other.html')");
        assert!(fail.starts_with("SecurityError:"), "{fail}");
    });
}

#[test]
fn history_methods_check_their_arguments() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        for call in [
            "history.pushState()",
            "history.pushState(1)",
            "history.replaceState(1)",
        ] {
            let fail = throws(&mut page, call);
            assert!(fail.starts_with("TypeError:"), "{call}: {fail}");
            assert!(fail.contains("2 arguments required"), "{fail}");
        }
        // `unused` is converted to a string (and may throw); `url` may be
        // null or undefined.
        assert_eq!(
            throws(
                &mut page,
                "history.pushState(1, { toString() { throw new RangeError('no') } })"
            ),
            "RangeError: no"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(1, '', null); history.pushState(2, '', undefined); history.length"
            ),
            "3"
        );
        assert_eq!(
            eval(
                &mut page,
                "const m = Object.getOwnPropertyDescriptor(History.prototype, 'pushState').value;\
                 const r = [];\
                 try { m.call({}, 1, ''); } catch (e) { r.push(e.name); }\
                 try { Object.getOwnPropertyDescriptor(History.prototype, 'length').get.call({}); } catch (e) { r.push(e.name); }\
                 r.join() + ' ' + m.length + History.prototype.go.length"
            ),
            "TypeError,TypeError 20"
        );
        assert_eq!(
            eval(
                &mut page,
                "[history === window.history, history instanceof History, \
                  Object.prototype.toString.call(history), typeof History].join()"
            ),
            "true,true,[object History],function"
        );
    });
}

#[test]
fn scroll_restoration_is_a_per_entry_enumeration() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        assert_eq!(eval(&mut page, "history.scrollRestoration"), "auto");
        assert_eq!(
            eval(
                &mut page,
                "history.scrollRestoration = 'manual'; history.scrollRestoration"
            ),
            "manual"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.scrollRestoration = 'bogus'; history.scrollRestoration"
            ),
            "manual",
            "values outside the enumeration are ignored"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.pushState(null, ''); history.scrollRestoration"
            ),
            "manual",
            "a pushed entry inherits the mode"
        );
        assert_eq!(
            eval(
                &mut page,
                "history.scrollRestoration = 'auto'; history.back(); history.scrollRestoration"
            ),
            "auto",
            "the traversal has not happened yet"
        );
        assert_eq!(eval(&mut page, "history.scrollRestoration"), "manual");
    });
}

#[test]
fn flooding_push_and_replace_state_is_throttled() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        page.enable_virtual_time();
        run(
            &mut page,
            "for (let i = 0; i < 250; i++) history.replaceState(i, '');",
        );
        assert_eq!(
            eval(&mut page, "history.state"),
            "199",
            "200 calls per 10 seconds, the rest are ignored"
        );
        let warnings: Vec<_> = page
            .console()
            .into_iter()
            .filter(|e| e.level == ConsoleLevel::Warn)
            .collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].message.contains("Throttling navigation"));
        // The window slides: ten seconds later calls work again.
        page.advance_time(Duration::from_secs(11));
        run(&mut page, "history.replaceState('again', '')");
        assert_eq!(eval(&mut page, "history.state"), "again");
    });
}

#[test]
fn the_session_history_is_bounded() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        run(
            &mut page,
            "for (let i = 0; i < 150; i++) history.pushState(i, '', '/p' + i);",
        );
        assert_eq!(eval(&mut page, "history.length"), "100");
        assert_eq!(
            eval(&mut page, "history.state + location.pathname"),
            "149/p149"
        );
    });
}

#[test]
fn history_traversal_within_the_document_restores_state_and_fires_popstate() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        run(
            &mut page,
            "var log = [];\
             addEventListener('popstate', e => log.push('pop:' + e.state + ':' + history.state + ':' + location.pathname));\
             addEventListener('hashchange', e => log.push('hash'));\
             history.pushState('s1', '', '/one'); history.pushState('s2', '', '/two');",
        );
        assert_eq!(eval(&mut page, "log.length"), "0");
        run(&mut page, "history.back()");
        assert_eq!(eval(&mut page, "log.join(' ')"), "pop:s1:s1:/one");
        run(&mut page, "log.length = 0; history.go(-1)");
        assert_eq!(
            eval(&mut page, "log.join(' ')"),
            "pop:null:null:/dir/page.html"
        );
        run(&mut page, "log.length = 0; history.go(2)");
        assert_eq!(
            eval(&mut page, "log.join(' ') + ' ' + document.URL"),
            "pop:s2:s2:/two https://example.test/two"
        );
        // Out of range, and the present entry: nothing happens.
        run(
            &mut page,
            "log.length = 0; history.go(5); history.go(-9); history.forward()",
        );
        assert_eq!(eval(&mut page, "log.length + ',' + history.length"), "0,3");
    });
}

#[test]
fn consecutive_traversals_add_up_and_the_last_navigation_wins() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        run(
            &mut page,
            "history.pushState(1, '', '/1'); history.pushState(2, '', '/2'); history.pushState(3, '', '/3');",
        );
        run(&mut page, "history.back(); history.back();");
        assert_eq!(eval(&mut page, "history.state"), "1");
        run(&mut page, "history.go(2); history.go(-1);");
        assert_eq!(eval(&mut page, "history.state"), "2");
    });
}

// ----------------------------------------------------------------------
// Cross-document navigations
// ----------------------------------------------------------------------

#[test]
fn location_assign_and_href_navigate_and_push() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(&mut page, "location.href = '/b'");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(eval(&mut page, "history.length"), "2");
        run(&mut page, "location.assign('/c')");
        assert_eq!(page.url(), server.url("/c"));
        assert_eq!(eval(&mut page, "history.length"), "3");
        // `history.back()` goes to the previous document, from the network.
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(
            eval(&mut page, "history.length + ',' + document.title"),
            "3,/b"
        );
        run(&mut page, "history.forward()");
        assert_eq!(page.url(), server.url("/c"));
    });
}

#[test]
fn script_navigations_carry_the_documents_referrer() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(&mut page, "location.href = '/b'");
        let requests = server.requests();
        let b = requests.iter().find(|r| r.path == "/b").unwrap();
        assert_eq!(b.header("referer"), Some(server.url("/a").as_str()));
    });
}

#[test]
fn location_replace_does_not_add_an_entry() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(&mut page, "location.replace('/b')");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(eval(&mut page, "history.length"), "1");
    });
}

#[test]
fn navigating_to_the_documents_own_url_replaces_it() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(
            &mut page,
            "var before = 1; location.href = location.pathname",
        );
        assert_eq!(server.count("/a"), 2);
        assert_eq!(
            eval(&mut page, "typeof before + history.length"),
            "undefined1"
        );
        // Setting a component to what it already is reloads too.
        run(
            &mut page,
            "location.search = ''; location.pathname = location.pathname",
        );
        assert_eq!(
            server.count("/a"),
            3,
            "the last request wins, the first is dropped"
        );
    });
}

#[test]
fn script_navigation_before_the_load_event_replaces_the_entry() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/redirecting");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(eval(&mut page, "history.length"), "1");
        assert_eq!(server.count("/redirecting"), 1);
    });
}

#[test]
fn navigation_from_a_load_listener_replaces_unless_the_user_acted() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        // Inside the `load` listener the document is not completely loaded.
        load(&mut page, &server, "/hash-on-load");
        assert_eq!(eval(&mut page, "history.length"), "1");
        assert_eq!(
            eval(&mut page, "location.pathname + location.hash"),
            "/hash-on-load#h"
        );
        // Afterwards navigations push, and so does a click's listener.
        run(&mut page, "location.hash = 'later'");
        assert_eq!(eval(&mut page, "history.length"), "2");
    });
}

#[test]
fn reload_loads_the_document_again_and_keeps_the_state() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/spa/one");
        run(
            &mut page,
            "history.replaceState('kept', '', '/spa/two'); history.scrollRestoration = 'manual';\
             window.gone = true;",
        );
        assert_eq!(server.count("/spa/two"), 0);
        run(&mut page, "location.reload()");
        assert_eq!(server.count("/spa/two"), 1, "the entry's URL is reloaded");
        assert_eq!(
            eval(
                &mut page,
                "[typeof gone, history.state, history.length, history.scrollRestoration, \
                  location.pathname].join()"
            ),
            "undefined,kept,1,manual,/spa/two"
        );
        run(&mut page, "history.go(0)");
        assert_eq!(server.count("/spa/two"), 2);
        assert_eq!(eval(&mut page, "history.state"), "kept");
    });
}

#[test]
fn state_survives_traversal_back_to_a_discarded_document() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/spa/one");
        run(
            &mut page,
            "history.pushState('two', '', '/spa/two'); history.pushState(3, '', '/spa/three');",
        );
        run(&mut page, "location.href = '/b'");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(eval(&mut page, "history.length"), "4");
        // Back to the entry of a document that is gone: loaded from the
        // network again, with its state.
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/spa/three"));
        assert_eq!(eval(&mut page, "history.state"), "3");
        // The entry before it belonged to the same discarded document.
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/spa/two"));
        assert_eq!(eval(&mut page, "history.state"), "two");
        assert_eq!(eval(&mut page, "history.length"), "4");
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/spa/one"));
        assert_eq!(eval(&mut page, "String(history.state)"), "null");
    });
}

#[test]
fn the_last_navigation_wins() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(&mut page, "location.href = '/b'; location.href = '/c';");
        assert_eq!(page.url(), server.url("/c"));
        assert_eq!(server.count("/b"), 0);

        // Over an earlier hyperlink activation …
        load(&mut page, &server, "/a");
        run(
            &mut page,
            "document.getElementById('l').click(); location.href = '/c';",
        );
        assert_eq!(page.url(), server.url("/c"));
        assert_eq!(server.count("/b"), 0);

        // … and a later hyperlink activation over a request.
        load(&mut page, &server, "/a");
        let c_before = server.count("/c");
        run(
            &mut page,
            "location.href = '/c'; document.getElementById('l').click();",
        );
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(server.count("/c"), c_before);

        // A navigation after a traversal request wins over it.
        load(&mut page, &server, "/a");
        run(&mut page, "history.back(); location.href = '/c';");
        assert_eq!(page.url(), server.url("/c"));
    });
}

#[test]
fn component_setters_navigate_to_the_changed_url() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(&mut page, "location.pathname = '/b'");
        assert_eq!(page.url(), server.url("/b"));
        run(&mut page, "location.search = 'x=1'");
        assert_eq!(page.url(), server.url("/b?x=1"));
        assert_eq!(eval(&mut page, "location.search"), "?x=1");
        run(&mut page, "location.search = ''");
        assert_eq!(page.url(), server.url("/b"));
        // The synchronous check: nothing changes before the script ends.
        assert_eq!(
            eval(&mut page, "location.pathname = '/c'; location.pathname"),
            "/b"
        );
        assert_eq!(page.url(), server.url("/c"));
        // Setting a component to its current value reloads the document.
        let port = server
            .url("/")
            .rsplit(':')
            .next()
            .unwrap()
            .trim_end_matches('/')
            .to_string();
        let before = server.count("/c");
        run(&mut page, &format!("location.port = '{port}'"));
        assert_eq!(server.count("/c"), before + 1);
        assert_eq!(page.url(), server.url("/c"));
    });
}

#[test]
fn protocol_setter_fails_on_a_value_that_is_not_a_scheme() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        let fail = throws(&mut page, "location.protocol = '1x'");
        assert!(fail.starts_with("SyntaxError:"), "{fail}");
        let fail = throws(&mut page, "location.protocol = 'a b'");
        assert!(fail.starts_with("SyntaxError:"), "{fail}");
        let fail = throws(&mut page, "location.assign('https://[bad')");
        assert!(fail.starts_with("SyntaxError:"), "{fail}");
        let fail = throws(&mut page, "location.href = 'http://'");
        assert!(fail.starts_with("SyntaxError:"), "{fail}");
        let fail = throws(&mut page, "location.assign()");
        assert!(fail.starts_with("TypeError:"), "{fail}");
        assert_eq!(
            eval(&mut page, "location.href"),
            "https://example.test/dir/page.html"
        );
    });
}

#[test]
fn scripts_cannot_reach_internal_local_or_data_pages() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        let start = server.url("/a");
        for target in [
            "ferrite://about",
            "ferrite:about",
            "file:///etc/hosts",
            "data:text/html,<p>hi",
            "javascript:alert(1)",
        ] {
            run(&mut page, &format!("location.href = '{target}'"));
            assert_eq!(page.url(), start, "{target}");
            run(&mut page, &format!("location.assign('{target}')"));
            assert_eq!(page.url(), start, "{target}");
            run(&mut page, &format!("location.replace('{target}')"));
            assert_eq!(page.url(), start, "{target}");
            assert_eq!(eval(&mut page, "history.length"), "1", "{target}");
        }
        assert!(
            page.compat()
                .entries()
                .iter()
                .any(|e| e.feature.contains("javascript: URL")),
            "javascript: URLs are reported"
        );
    });
}

#[test]
fn navigations_started_while_unloading_are_ignored() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        load(&mut page, &server, "/a");
        run(
            &mut page,
            "for (const type of ['beforeunload', 'pagehide', 'unload']) {\
               addEventListener(type, () => { location.href = '/c'; history.pushState(1, '', '/x'); });\
             }\
             addEventListener('pagehide', () => history.replaceState('left', ''));",
        );
        run(&mut page, "location.href = '/b'");
        assert_eq!(page.url(), server.url("/b"));
        assert_eq!(server.count("/c"), 0);
        // The pushState calls were ignored; the replaceState one kept its
        // effect on the entry that was left.
        assert_eq!(eval(&mut page, "history.length"), "2");
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/a"));
        assert_eq!(eval(&mut page, "history.state"), "left");
    });
}

#[test]
fn script_traversals_cannot_reach_internal_or_data_entries() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        for first in ["ferrite://about", "data:text/html,<p>earlier"] {
            page.load_url(first).unwrap();
            load(&mut page, &server, "/a");
            run(&mut page, "history.back()");
            assert_eq!(page.url(), server.url("/a"), "{first}");
        }
        // Entries of web documents are fine.
        load(&mut page, &server, "/b");
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/a"));
    });
}

#[test]
fn script_reloads_are_not_user_activated() {
    let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = loads.clone();
    let server = Server::start(move |req| match req.path.as_str() {
        "/r" => {
            let first = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let script = if first {
                "<script>addEventListener('load', function () { location.reload(); });</script>"
            } else {
                ""
            };
            Resp::html(&format!("<!doctype html><title>r</title>{script}"))
        }
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/r")
    }));
    sink.wait_for("the script's reload", |_| server.count("/r") >= 2);
    sink.wait_finished();
    // Then the user reloads.
    sink.clear();
    assert!(t.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    sink.wait_for("the user's reload", |_| server.count("/r") >= 3);
    let requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path == "/r")
        .collect();
    assert_eq!(requests[1].header("sec-fetch-user"), None);
    assert_eq!(requests[2].header("sec-fetch-user"), Some("?1"));
}

// ----------------------------------------------------------------------
// Hostile pages
// ----------------------------------------------------------------------

#[test]
fn listeners_that_keep_traversing_do_not_exhaust_the_stack() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html>");
        page.set_load_timeout(Duration::from_secs(5));
        run(
            &mut page,
            "history.pushState('a', ''); history.pushState('b', '');\
             addEventListener('popstate', () => history.go(history.state === 'a' ? 1 : -1));\
             history.back();",
        );
        // Throttled (200 per ten seconds) and one turn per traversal: the
        // page is still alive and answers.
        assert_eq!(eval(&mut page, "1 + 1"), "2");
        assert!(
            page.console()
                .iter()
                .any(|e| e.level == ConsoleLevel::Warn && e.message.contains("Throttling")),
            "the flood is reported"
        );
    });
}

#[test]
fn listeners_that_keep_activating_links_do_not_exhaust_the_stack() {
    js::on_tab_thread(|| {
        let mut page = offline("<!doctype html><a id=x href=#x></a><a id=y href=#y></a>");
        page.set_load_timeout(Duration::from_secs(10));
        run(
            &mut page,
            "var hops = 0;\
             addEventListener('popstate', () => {\
               if (hops++ < 20000) document.getElementById(location.hash == '#x' ? 'y' : 'x').click();\
             });\
             document.getElementById('x').click();",
        );
        assert_eq!(eval(&mut page, "hops > 100"), "true");
        assert_eq!(eval(&mut page, "1 + 1"), "2");
    });
}

// ----------------------------------------------------------------------
// What the UI is told
// ----------------------------------------------------------------------

fn script_tab(sink: &Arc<FakeSink>) -> ferrite_engine::TabHandle {
    let mut cfg = config(net());
    cfg.script = Some(Arc::new(BoaEngine));
    spawn_tab(TabId(3), cfg, None, sink.clone()).unwrap()
}

/// `Committed`, `DocumentUrlChanged` and `HistoryChanged`, as `url` and
/// `back/forward`.
fn ui_events(sink: &FakeSink) -> Vec<String> {
    sink.events()
        .into_iter()
        .filter_map(|e| match e {
            EngineEvent::Committed { url, .. } => Some(format!("committed {url}")),
            EngineEvent::DocumentUrlChanged { url, .. } => Some(format!("url {url}")),
            EngineEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => Some(format!("history {can_go_back}/{can_go_forward}")),
            _ => None,
        })
        .collect()
}

#[test]
fn many_push_states_in_one_turn_make_one_notification() {
    let server = Server::start(|req| match req.path.as_str() {
        "/app" => Resp::html(
            "<!doctype html><title>app</title><script>\
             for (var i = 1; i <= 5; i++) history.pushState(i, '', '/app/' + i);\
             history.replaceState('last', '', '/app/final');\
             </script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/app")
    }));
    sink.wait_finished();
    assert_eq!(
        ui_events(&sink),
        vec![
            format!("committed {}", server.url("/app")),
            "history false/false".to_string(),
            format!("url {}", server.url("/app/final")),
            "history true/false".to_string(),
        ]
    );
}

#[test]
fn script_navigations_and_the_back_button_reach_listeners_and_the_ui() {
    let server = Server::start(|req| match req.path.as_str() {
        "/app" => Resp::html(
            "<!doctype html><title>app</title><script>\
             addEventListener('popstate', function (e) { document.title = 'pop:' + e.state; });\
             addEventListener('load', function () { setTimeout(function () {\
               history.pushState('a', '', '/app/a'); location.hash = 'h';\
             }, 0); });\
             </script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/app")
    }));
    sink.wait_finished();
    let hashed = server.url("/app/a#h");
    sink.wait_for("the timer's navigations", |events| {
        events.iter().any(
            |e| matches!(e, EngineEvent::DocumentUrlChanged { url, .. } if url.as_str() == hashed.as_str()),
        )
    });
    assert_eq!(
        ui_events(&sink),
        vec![
            format!("committed {}", server.url("/app")),
            "history false/false".to_string(),
            format!("url {}", server.url("/app/a#h")),
            "history true/false".to_string(),
        ]
    );
    // The browser's own back button traverses the entries of the document
    // and reaches its `popstate` listener with the entry's state.
    sink.clear();
    assert!(t.send(EngineCommand::GoBack));
    sink.wait_for("popstate title", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "pop:a"))
    });
    assert_eq!(
        ui_events(&sink),
        vec![
            format!("url {}", server.url("/app/a")),
            "history true/true".to_string(),
        ]
    );
}

#[test]
fn same_document_changes_are_not_new_documents() {
    let server = Server::start(|req| match req.path.as_str() {
        "/app" => Resp::html(
            "<!doctype html><title>app</title><style>body { margin: 0 }</style>\
             <div style='height:3000px'></div><p id=t>t</p><script>\
             addEventListener('load', function () { setTimeout(function () {\
               history.replaceState(null, '', '#s2'); history.pushState('a', '', '/app/a');\
               location.hash = 't';\
             }, 0); });</script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/app")
    }));
    sink.wait_finished();
    let hashed = server.url("/app/a#t");
    let events = sink.wait_for("the timer's changes", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::DocumentUrlChanged { url, .. } if *url == hashed))
    });
    let committed = |events: &[EngineEvent]| {
        events
            .iter()
            .filter(|e| matches!(e, EngineEvent::Committed { .. }))
            .count()
    };
    assert_eq!(committed(&events), 1, "only the document itself commits");
    sink.clear();
    assert!(t.send(EngineCommand::GoBack));
    let events = sink.wait_for("the traversal", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::DocumentUrlChanged { .. }))
    });
    assert_eq!(committed(&events), 0);
}

#[test]
fn a_script_navigation_that_ends_without_content_leaves_the_address_bar_alone() {
    let server = Server::start(|req| match req.path.as_str() {
        "/evil" => Resp::html(
            "<!doctype html><title>evil</title><script>\
             setTimeout(function () { location.href = '/nocontent'; }, 0);</script>",
        ),
        "/nocontent" => Resp::new(204, "text/html", ""),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/evil")
    }));
    sink.wait_for("the script's navigation to end", |events| {
        server.count("/nocontent") == 1
            && events
                .iter()
                .rposition(|e| matches!(e, EngineEvent::LoadFinished))
                .zip(events.iter().rposition(|e| {
                    matches!(e, EngineEvent::NavigationStarted { url, .. } if url.ends_with("/nocontent"))
                }))
                .is_some_and(|(done, started)| done > started)
    });
    let events = sink.events();
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::NavigationStarted { url, browser_initiated: false } if url.ends_with("/nocontent")
    )));
    assert_eq!(address_bar(&events), Some(server.url("/evil")));
    // A page that never answers: the bar names the page, and Stop changes
    // nothing.
    let hang = Server::start(|req| match req.path.as_str() {
        "/evil" => Resp::html(
            "<!doctype html><script>\
             setTimeout(function () { location.href = '/hang'; }, 0);</script>",
        ),
        _ => Resp::hang(),
    });
    sink.clear();
    assert!(t.send(EngineCommand::Navigate {
        input: hang.url("/evil")
    }));
    sink.wait_for("the hanging request", |_| hang.count("/hang") == 1);
    assert_eq!(address_bar(&sink.events()), Some(hang.url("/evil")));
    assert!(t.send(EngineCommand::Stop));
    sink.wait_finished();
    assert_eq!(address_bar(&sink.events()), Some(hang.url("/evil")));
}

/// `/trap` runs a listener that starts a script navigation from a timer
/// every time the page is left; `/dest` answers after 100 ms.
fn trap_site(start: &'static str) -> Server {
    Server::start(move |req| match req.path.split('?').next().unwrap_or("") {
        "/trap" => Resp::html(&format!(
            "<!doctype html><a id=l href=/other>x</a><script>\
             onbeforeunload = function () {{ setTimeout(function () {{ {start} }}, 0); }};\
             </script>"
        )),
        "/dest" => {
            Resp::html("<!doctype html><title>dest</title>").delay(Duration::from_millis(100))
        }
        _ => Resp::new(200, "text/html", "<!doctype html><title>other</title>"),
    })
}

#[test]
fn a_page_cannot_cancel_the_navigation_the_user_started() {
    for start in [
        "location.href = '/trap?' + Math.random();",
        "document.getElementById('l').click();",
        "history.go(0);",
        "location.reload();",
        "history.pushState(0, ''); history.back();",
    ] {
        let server = trap_site(start);
        let sink = FakeSink::new();
        let t = script_tab(&sink);
        assert!(t.send(EngineCommand::Navigate {
            input: server.url("/trap")
        }));
        sink.wait_finished();
        sink.clear();
        assert!(t.send(EngineCommand::Navigate {
            input: server.url("/dest")
        }));
        sink.wait_for(&format!("the user's navigation ({start})"), |events| {
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/dest")))
        });
    }
}

#[test]
fn a_link_the_user_clicks_is_not_ignored_while_the_user_navigates() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <a href=/next>link</a>",
        ),
        "/next" => Resp::html("<!doctype html><title>next</title>"),
        "/slow" => Resp::hang(),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/")
    }));
    sink.wait_finished();
    sink.wait_for("a frame", |events| {
        events.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
    sink.clear();
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/slow")
    }));
    sink.wait_for("the slow request", |_| server.count("/slow") == 1);
    let position = ferrite_gfx::Point::new(10.0, 10.0);
    for event in [
        ferrite_engine::messages::InputEvent::MouseDown {
            position,
            button: ferrite_engine::messages::MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
        },
        ferrite_engine::messages::InputEvent::MouseUp {
            position,
            button: ferrite_engine::messages::MouseButton::Left,
            modifiers: Default::default(),
        },
    ] {
        assert!(t.send(EngineCommand::Input(event)));
    }
    sink.wait_for("the clicked link's document", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/next")))
    });
}

/// The user clicks at (10, 10) of the page.
fn click(t: &ferrite_engine::TabHandle) {
    let position = ferrite_gfx::Point::new(10.0, 10.0);
    for event in [
        ferrite_engine::messages::InputEvent::MouseDown {
            position,
            button: ferrite_engine::messages::MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
        },
        ferrite_engine::messages::InputEvent::MouseUp {
            position,
            button: ferrite_engine::messages::MouseButton::Left,
            modifiers: Default::default(),
        },
    ] {
        assert!(t.send(EngineCommand::Input(event)));
    }
}

/// Load `path` of `server` in a scripted tab and wait for its first frame.
fn open(server: &Server, sink: &Arc<FakeSink>, path: &str) -> ferrite_engine::TabHandle {
    let t = script_tab(sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url(path)
    }));
    sink.wait_finished();
    sink.wait_for("a frame", |events| {
        events.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
    sink.clear();
    t
}

#[test]
fn a_page_navigation_that_replaces_the_users_names_the_document_in_the_address_bar() {
    // A click on the page while the user's navigation (typed URL) is in
    // flight starts the page's own navigation, which then hangs: the bar
    // must not keep naming the user's cancelled target.
    let server = Server::start(|req| match req.path.as_str() {
        "/link" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <a href=/next>link</a>",
        ),
        "/script" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <div onclick=\"location.href = '/next'\">div</div>",
        ),
        _ => Resp::hang(),
    });
    for (n, page) in ["/link", "/script"].into_iter().enumerate() {
        let sink = FakeSink::new();
        let t = open(&server, &sink, page);
        assert!(t.send(EngineCommand::Navigate {
            input: server.url("/slow")
        }));
        sink.wait_for("the user's request", |_| server.count("/slow") == n + 1);
        assert_eq!(address_bar(&sink.events()), Some(server.url("/slow")));
        click(&t);
        sink.wait_for("the page's request", |_| server.count("/next") == n + 1);
        assert_eq!(
            address_bar(&sink.events()),
            Some(server.url(page)),
            "{page}"
        );
    }
}

#[test]
fn a_click_handler_that_activates_a_link_navigates_even_while_the_user_navigates() {
    // The handler's `click()` is synthetic, and the second handler
    // navigates after an `await`: both are still the user's click's doing
    // (transient user activation).
    let server = Server::start(|req| match req.path.as_str() {
        "/synthetic" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <div onclick=\"document.getElementById('l').click()\">press</div>\
             <a id=l href=/next>l</a>",
        ),
        "/awaited" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <div id=d>press</div><script>d.onclick = async () => {\
               await fetch('/ok'); location.href = '/next'; };</script>",
        ),
        "/ok" => Resp::new(200, "text/plain", "ok"),
        "/next" => Resp::html("<!doctype html><title>next</title>"),
        _ => Resp::hang(),
    });
    for (n, page) in ["/synthetic", "/awaited"].into_iter().enumerate() {
        let sink = FakeSink::new();
        let t = open(&server, &sink, page);
        assert!(t.send(EngineCommand::Navigate {
            input: server.url("/slow")
        }));
        sink.wait_for("the user's request", |_| server.count("/slow") == n + 1);
        click(&t);
        sink.wait_for(&format!("the page's navigation ({page})"), |events| {
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/next")))
        });
    }
}

#[test]
fn a_click_made_before_the_user_typed_a_url_cannot_cancel_that_navigation() {
    let server = Server::start(|req| match req.path.as_str() {
        "/trap" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <div id=d>press</div><script>d.onclick = function () {\
               fetch('/clicked');\
               setTimeout(function () { location.href = '/hijack'; }, 300); };</script>",
        ),
        "/dest" => {
            Resp::html("<!doctype html><title>dest</title>").delay(Duration::from_millis(800))
        }
        _ => Resp::html("<!doctype html><title>hijack</title>"),
    });
    let sink = FakeSink::new();
    let t = open(&server, &sink, "/trap");
    click(&t);
    sink.wait_for("the click's effect", |_| server.count("/clicked") == 1);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/dest")
    }));
    sink.wait_for("the user's navigation", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/dest")))
    });
    assert_eq!(server.count("/hijack"), 0);
}

/// Pressing the mouse's Back button starts the traversal (the window sends
/// `GoBack` after the press); its release is not a gesture the page can use
/// against it.
#[test]
fn releasing_the_mouses_back_button_gives_the_page_no_gesture() {
    use ferrite_engine::messages::{InputEvent, MouseButton};
    let hits = AtomicUsize::new(0);
    let server = Server::start(move |req| match req.path.as_str() {
        "/prev" => {
            let again = hits.fetch_add(1, Ordering::SeqCst) > 0;
            Resp::html("<!doctype html><title>prev</title>")
                .header("Cache-Control", "no-store")
                .delay(Duration::from_millis(if again { 1000 } else { 0 }))
        }
        "/trap" => Resp::html(
            "<!doctype html><p>trap</p><script>addEventListener('pointerdown', function () {\
               setTimeout(function () { fetch('/armed'); location.href = '/hijack'; }, 300); });\
             </script>",
        ),
        _ => Resp::html("<!doctype html><title>hijack</title>"),
    });
    let sink = FakeSink::new();
    let t = open(&server, &sink, "/prev");
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/trap")
    }));
    sink.wait_finished();
    sink.wait_for("a frame", |events| {
        events.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
    sink.clear();
    let position = ferrite_gfx::Point::new(10.0, 10.0);
    for command in [
        EngineCommand::Input(InputEvent::MouseDown {
            position,
            button: MouseButton::Back,
            modifiers: Default::default(),
            click_count: 1,
        }),
        EngineCommand::GoBack,
        EngineCommand::Input(InputEvent::MouseUp {
            position,
            button: MouseButton::Back,
            modifiers: Default::default(),
        }),
    ] {
        assert!(t.send(command));
    }
    sink.wait_for("the previous page", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/prev")))
    });
    assert_eq!(server.count("/armed"), 1);
    assert_eq!(server.count("/hijack"), 0);
}

// ----------------------------------------------------------------------
// Inheriting history state
// ----------------------------------------------------------------------

/// `/p` answers once with a page, then with `second`; `/other` is a page.
fn flaky_origin(second: impl Fn() -> Resp + Send + Sync + 'static) -> Server {
    let hits = AtomicUsize::new(0);
    Server::start(move |req| match req.path.as_str() {
        "/p" if hits.fetch_add(1, Ordering::SeqCst) == 0 => {
            Resp::html("<!doctype html><title>p</title>").header("Cache-Control", "no-store")
        }
        "/p" => second(),
        "/other" => Resp::html("<!doctype html><title>other</title>"),
        _ => Resp::not_found(),
    })
}

#[test]
fn a_reload_that_is_redirected_inherits_no_state() {
    js::on_tab_thread(|| {
        let victim = Server::start(|req| match req.path.as_str() {
            "/app" => Resp::html("<!doctype html><title>app</title>"),
            _ => Resp::not_found(),
        });
        let target = victim.url("/app");
        // Another origin.
        let evil = flaky_origin(move || Resp::redirect(302, &target));
        let mut page = net_page();
        load(&mut page, &evil, "/p");
        run(&mut page, "history.replaceState('attacker data', '')");
        run(&mut page, "location.reload()");
        assert_eq!(page.url(), victim.url("/app"));
        assert_eq!(eval(&mut page, "String(history.state)"), "null");
        // The same origin: HTML resets the state on every redirect.
        let same = flaky_origin(|| Resp::redirect(302, "/other"));
        load(&mut page, &same, "/p");
        run(
            &mut page,
            "history.replaceState('mine', ''); history.scrollRestoration = 'manual'",
        );
        run(&mut page, "location.reload()");
        assert_eq!(page.url(), same.url("/other"));
        assert_eq!(
            eval(
                &mut page,
                "String(history.state) + history.scrollRestoration"
            ),
            "nullauto"
        );
    });
}

#[test]
fn a_traversal_that_is_redirected_inherits_no_state() {
    js::on_tab_thread(|| {
        let victim = Server::start(|req| match req.path.as_str() {
            "/app" => Resp::html("<!doctype html><title>app</title>"),
            _ => Resp::not_found(),
        });
        let target = victim.url("/app");
        let evil = flaky_origin(move || Resp::redirect(302, &target));
        let mut page = net_page();
        load(&mut page, &evil, "/p");
        run(&mut page, "history.replaceState('attacker data', '')");
        run(&mut page, "location.href = '/other'");
        assert_eq!(page.url(), evil.url("/other"));
        run(&mut page, "history.back()");
        assert_eq!(page.url(), victim.url("/app"));
        assert_eq!(eval(&mut page, "String(history.state)"), "null");
    });
}

#[test]
fn an_error_page_for_the_requested_url_keeps_the_state_for_a_retry() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = Server::start(move |req| match req.path.as_str() {
        "/p" => match counter.fetch_add(1, Ordering::SeqCst) {
            1 => Resp::new(500, "text/html", ""),
            _ => Resp::html(
                "<!doctype html><title>p</title><script>\
                 if (!history.state) history.replaceState('kept', '');\
                 document.title = 'state:' + history.state;</script>",
            ),
        },
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/p")
    }));
    let kept = |events: &[EngineEvent]| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "state:kept"))
    };
    sink.wait_for("the state", kept);
    sink.clear();
    assert!(t.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    sink.wait_for("the error page", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::LoadFailed { .. }))
    });
    sink.clear();
    assert!(t.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    sink.wait_for("the retry finds the state", kept);
}

#[test]
fn a_traversal_remembers_its_entry_not_an_index() {
    js::on_tab_thread(|| {
        let a = Server::start(|req| match req.path.split('?').next().unwrap_or("") {
            "/b" => Resp::html("<!doctype html><title>b</title>"),
            _ => Resp::not_found(),
        });
        let c = Server::start(|req| match req.path.as_str() {
            "/c" => Resp::html("<!doctype html><title>c</title>").delay(Duration::from_millis(200)),
            _ => Resp::not_found(),
        });
        let mut page = net_page();
        load(&mut page, &a, "/b");
        load(&mut page, &c, "/c");
        run(&mut page, "history.back()");
        assert_eq!(page.url(), a.url("/b"));
        run(
            &mut page,
            "history.forward(); setTimeout(function () {\
               history.pushState('attacker', '', location.pathname + '?x'); }, 0);",
        );
        assert_eq!(page.url(), c.url("/c"));
        assert_eq!(
            eval(&mut page, "String(history.state) + history.length"),
            "null3",
            "C inherits nothing, and the entry pushed meanwhile stays"
        );
        run(&mut page, "history.back()");
        assert_eq!(page.url(), a.url("/b?x"));
        assert_eq!(eval(&mut page, "history.state"), "attacker");
    });
}

// ----------------------------------------------------------------------
// Links and recorded navigations, scroll restoration
// ----------------------------------------------------------------------

#[test]
fn a_links_activation_keeps_the_navigation_a_listener_recorded_unless_it_navigates() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        // `javascript:void(0)` and `#` links are the usual carriers of a
        // click handler that navigates.
        for href in ["javascript:void(0)", "#"] {
            load(&mut page, &server, "/a");
            run(
                &mut page,
                &format!(
                    "document.body.innerHTML = `<a id=j href=\"{href}\" \
                     onclick=\"location.href='/b'\">n</a>`; \
                     document.getElementById('j').click();"
                ),
            );
            assert_eq!(page.url(), server.url("/b"), "{href}");
        }
        // A fragment link also navigates, then the recorded request: the
        // fragment's entry stays behind it.
        assert_eq!(eval(&mut page, "history.length"), "5");
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/a#"));
        // `history.back()` from a `javascript:` link.
        load(&mut page, &server, "/a");
        load(&mut page, &server, "/b");
        run(
            &mut page,
            "document.body.innerHTML = '<a id=j href=\"javascript:void(0)\" \
             onclick=\"history.back()\">n</a>'; document.getElementById('j').click();",
        );
        assert_eq!(page.url(), server.url("/a"));
        // A link to another document still replaces the request.
        load(&mut page, &server, "/a");
        run(
            &mut page,
            "document.getElementById('l').addEventListener('click', function () {\
               location.href = '/c'; });\
             document.getElementById('l').click();",
        );
        assert_eq!(page.url(), server.url("/b"));
    });
}

#[test]
fn a_link_that_navigates_from_inside_the_handler_of_one_that_does_not_still_navigates() {
    js::on_tab_thread(|| {
        let server = site();
        let mut page = net_page();
        for href in ["javascript:void(0)", "#"] {
            // The nested click activates a link to another document; the
            // outer link, a no-op, must not take its place.
            load(&mut page, &server, "/a");
            run(
                &mut page,
                &format!(
                    "document.body.innerHTML = `<a id=r href=\"/b\">r</a>\
                     <a id=j href=\"{href}\" \
                     onclick=\"document.getElementById('r').click()\">n</a>`; \
                     document.getElementById('j').click();"
                ),
            );
            assert_eq!(page.url(), server.url("/b"), "{href}");
            // The same with a link that is never inserted.
            load(&mut page, &server, "/a");
            run(
                &mut page,
                &format!(
                    "document.body.innerHTML = `<a id=j href=\"{href}\">n</a>`; \
                     document.getElementById('j').onclick = function () {{ var a = document.createElement('a'); \
                       a.href = '/b'; a.click(); }}; \
                     document.getElementById('j').click();"
                ),
            );
            assert_eq!(page.url(), server.url("/b"), "{href} (detached)");
        }
        // A fragment link followed first still happens: both are followed.
        load(&mut page, &server, "/a");
        run(
            &mut page,
            "document.body.innerHTML = `<a id=r href=\"/b\">r</a>\
             <a id=j href=\"#top\" onclick=\"document.getElementById('r').click()\">n</a>`; \
             document.getElementById('j').click();",
        );
        assert_eq!(page.url(), server.url("/b"));
        run(&mut page, "history.back()");
        assert_eq!(page.url(), server.url("/a#top"));
    });
}

#[test]
fn a_fragment_that_names_nothing_stays_pending_only_while_the_document_parses() {
    js::on_tab_thread(|| {
        let mut page = offline(TALL);
        page.render();
        // The document has loaded: the fragment is looked for once.
        run(&mut page, "location.hash = 'x'");
        run(
            &mut page,
            "document.body.insertAdjacentHTML('beforeend', \
             '<p id=x>x</p><div style=height:3000px></div>')",
        );
        page.render();
        assert_eq!(page.scroll_position().y, 0.0);
        assert_eq!(
            eval(&mut page, "String(document.querySelector(':target'))"),
            "null"
        );
        // The same from a listener, which runs before the next layout.
        run(
            &mut page,
            "onhashchange = function () { document.body.insertAdjacentHTML('beforeend', \
             '<p id=y>y</p><div style=height:3000px></div>'); }; location.hash = 'y'",
        );
        page.render();
        assert_eq!(page.scroll_position().y, 0.0);
        assert_eq!(
            eval(&mut page, "String(document.querySelector(':target'))"),
            "null"
        );
    });
}

const TALL: &str = "<!doctype html><style>body { margin: 0 }</style>\
                    <div id=v style='height:5000px'></div>";

#[test]
fn traversal_restores_the_scroll_against_the_layout_the_listener_made() {
    js::on_tab_thread(|| {
        let mut page = offline(TALL);
        page.render();
        run(
            &mut page,
            "scrollTo(0, 3000); history.pushState('b', ''); v.style.height = '10px';\
             onpopstate = function () { v.style.height = '5000px'; };",
        );
        page.render();
        run(&mut page, "history.back()");
        page.render();
        assert_eq!(page.scroll_position().y, 3000.0);
        assert_eq!(eval(&mut page, "String(scrollY)"), "3000");
    });
}

#[test]
fn a_popstate_listener_that_replaces_the_state_does_not_lose_the_scroll_position() {
    js::on_tab_thread(|| {
        let mut page = offline(TALL);
        page.render();
        run(
            &mut page,
            "scrollTo(0, 1200); history.pushState('b', '', '#b'); scrollTo(0, 300);\
             onpopstate = function (e) { history.replaceState(e.state, '', location.href); };\
             history.back();",
        );
        page.render();
        assert_eq!(page.scroll_position().y, 1200.0);
        // And again.
        run(&mut page, "history.forward()");
        page.render();
        run(&mut page, "history.back()");
        page.render();
        assert_eq!(page.scroll_position().y, 1200.0);
        // A listener that switches to manual restoration is obeyed.
        run(
            &mut page,
            "history.forward(); onpopstate = function () {\
               history.scrollRestoration = 'manual'; scrollTo(0, 50); };",
        );
        run(&mut page, "history.back()");
        page.render();
        assert_eq!(page.scroll_position().y, 50.0);
    });
}

#[test]
fn a_fragment_navigation_while_parsing_scrolls_once_its_element_exists() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            "/late" => Resp::html(
                "<!doctype html><head><style>body { margin: 0 } #late:target { color: red }</style>\
                 <script>location.hash = 'late'</script></head><body>\
                 <div style='height:3000px'></div><p id=late style='margin:0'>x</p>\
                 <div style='height:3000px'></div>",
            ),
            _ => Resp::not_found(),
        });
        let mut page = net_page();
        load(&mut page, &server, "/late");
        page.render();
        assert_eq!(page.scroll_position().y, 3000.0);
        assert_eq!(
            eval(&mut page, "String(document.querySelector(':target')?.id)"),
            "late"
        );
    });
}

#[test]
fn an_encoding_restart_keeps_what_the_request_inherits() {
    js::on_tab_thread(|| {
        // No charset in the header, and the declaration after the
        // prescanned bytes and a script: the document is committed again.
        let body = format!(
            "<!doctype html><script>1</script><!--{}--><meta charset=iso-8859-2>\
             <div style='height:3000px'></div>",
            "x".repeat(1100)
        );
        let server = Server::start(move |req| match req.path.as_str() {
            "/p" => Resp::new(200, "text/html", body.clone()),
            _ => Resp::not_found(),
        });
        let mut page = net_page();
        load(&mut page, &server, "/p");
        run(
            &mut page,
            "history.replaceState('s', ''); history.scrollRestoration = 'manual'",
        );
        run(&mut page, "location.reload()");
        assert_eq!(
            eval(&mut page, "history.state + ',' + history.scrollRestoration"),
            "s,manual"
        );
        // The restored position survives it too.
        load(&mut page, &server, "/p");
        page.render();
        run(&mut page, "scrollTo(0, 500)");
        page.render();
        run(&mut page, "location.reload()");
        page.render();
        assert_eq!(page.scroll_position().y, 500.0);
    });
}

#[test]
fn an_encoding_restart_does_not_cancel_the_navigation_the_user_started() {
    // `/p` has no charset, and its declaration comes after a script that
    // is still loading when the user navigates away: the document is
    // committed again (new bytes), and the user's navigation goes on.
    let body = format!(
        "<!doctype html><title>p</title><script src=/slow.js></script><!--{}-->\
         <meta charset=iso-8859-2>",
        "x".repeat(1100)
    );
    let server = Server::start(move |req| match req.path.as_str() {
        "/p" => Resp::new(200, "text/html", body.clone()),
        "/slow.js" => Resp::new(200, "text/javascript", "1").delay(Duration::from_millis(300)),
        "/dest" => {
            Resp::html("<!doctype html><title>dest</title>").delay(Duration::from_millis(1200))
        }
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/p")
    }));
    sink.wait_for("the script's request", |_| server.count("/slow.js") == 1);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/dest")
    }));
    let events = sink.wait_for("the user's document", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/dest")))
    });
    let committed: Vec<_> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            EngineEvent::Committed { url, .. } => Some((i, url.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        committed
            .iter()
            .map(|(_, u)| u.as_str())
            .collect::<Vec<_>>(),
        [server.url("/p"), server.url("/p"), server.url("/dest")],
        "the restart commits the document again"
    );
    // After the restart's commit the UI hears about the pending navigation
    // again, so the bar and the progress indicator are right.
    let restart = committed[1].0;
    assert!(
        events[restart..].iter().any(|e| matches!(
            e,
            EngineEvent::NavigationStarted { url, browser_initiated: true } if url.ends_with("/dest")
        )),
        "{:?}",
        common::summarize(&events)
    );
    assert_eq!(address_bar(&events), Some(server.url("/dest")));
}

#[test]
fn a_same_document_step_updates_the_title_of_a_document_without_one() {
    let server = Server::start(|req| match req.path.as_str() {
        "/a" => Resp::html(
            "<!doctype html><style>body { margin: 0; font: 20px/20px Ahem }</style>\
             <a href=#x>x</a><script>setTimeout(function () {\
               history.pushState(null, '', '/b'); }, 0);</script>",
        ),
        _ => Resp::not_found(),
    });
    let sink = FakeSink::new();
    let t = script_tab(&sink);
    assert!(t.send(EngineCommand::Navigate {
        input: server.url("/a")
    }));
    sink.wait_for("the pushed state's title", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if *t == server.url("/b")))
    });
    sink.wait_for("a frame", |events| {
        events.iter().any(|e| matches!(e, EngineEvent::Frame(_)))
    });
    // Back: the title is the URL again.
    sink.clear();
    assert!(t.send(EngineCommand::GoBack));
    sink.wait_for("the traversal", |events| {
        events.iter().any(|e| {
            matches!(e, EngineEvent::DocumentUrlChanged { url, .. } if *url == server.url("/a"))
        })
    });
    assert_eq!(sink.titles().last(), Some(&server.url("/a")));
    // A clicked fragment link too.
    sink.clear();
    click(&t);
    sink.wait_for("the fragment navigation", |events| {
        events.iter().any(|e| {
            matches!(e, EngineEvent::DocumentUrlChanged { url, .. } if *url == server.url("/a#x"))
        })
    });
    assert_eq!(sink.titles().last(), Some(&server.url("/a#x")));
}
