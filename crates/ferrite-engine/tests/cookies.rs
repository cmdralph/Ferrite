//! `document.cookie` against the network layer's cookie jar, with a local
//! HTTP server: a cookie a script sets goes out with the next request, one a
//! `Set-Cookie` header sets is read by the next script, and the rules of
//! RFC 6265bis and HTML §3.1.5 (`HttpOnly`, prefixes, limits, cookie-averse
//! documents) hold.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Resp, Server};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

/// A server that sets cookies on `/login` and `/page` and echoes the
/// `Cookie` header of every request on `/echo`.
fn server() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/page" => Resp::html("<!doctype html><p>x</p>")
            .header("Set-Cookie", "doc=1; Path=/")
            .header("Set-Cookie", "doc-hidden=1; Path=/; HttpOnly"),
        "/login" => Resp::new(200, "text/plain", "in")
            .header("Set-Cookie", "sid=server; Path=/; HttpOnly")
            .header("Set-Cookie", "theme=dark; Path=/")
            .header("Set-Cookie", "deep=1; Path=/a/b"),
        "/echo" | "/dir/echo" => {
            Resp::new(200, "text/plain", req.header("cookie").unwrap_or("none"))
        }
        _ => Resp::not_found(),
    })
}

/// A scripted page loaded from `server`'s origin, with its own cookie jar.
fn page_on(server: &Server) -> HeadlessPage {
    let mut page = HeadlessPage::new(
        Arc::new(AhemFont),
        Some(common::net()),
        Size::new(800.0, 600.0),
    );
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page.load_html("<!doctype html><p>x</p>", &server.url("/dir/page.html"));
    page
}

/// Run `source`, then keep the page's loop going until it sets
/// `window.done`; returns `window.log` joined by "|".
fn run(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(
        page,
        &format!("window.log = []; window.done = false; {source}"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while js::eval(page, "String(window.done === true)") != "true" {
        assert!(
            Instant::now() < deadline,
            "timed out; log so far: {}; console: {:?}",
            js::eval(page, "window.log.join('|')"),
            js::errors(page)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(js::errors(page).is_empty(), "{:?}", js::errors(page));
    js::eval(page, "window.log.join('|')")
}

#[test]
fn a_cookie_set_by_a_response_is_read_but_not_if_it_is_http_only() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        assert_eq!(js::eval(&mut page, "document.cookie"), "");
        let log = run(
            &mut page,
            "fetch('/login').then(r => r.text()).then(t => {
               log.push(t, document.cookie);
               return fetch('/echo');
             }).then(r => r.text()).then(t => { log.push(t); done = true; });",
        );
        // The getter hides `sid`; the request carries it. Cookies whose
        // path does not match (`deep`) are in neither.
        assert_eq!(log, "in|theme=dark|sid=server; theme=dark");
    });
}

#[test]
fn a_cookie_a_script_sets_goes_out_with_the_next_fetch() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        assert_eq!(
            js::eval(
                &mut page,
                "document.cookie = 'js=1; path=/'; document.cookie = 'two=2; path=/'; \
                 document.cookie = 'dir=3'; document.cookie"
            ),
            "dir=3; js=1; two=2"
        );
        let log = run(
            &mut page,
            "fetch('/echo').then(r => r.text()).then(t => {
               log.push(t);
               var x = new XMLHttpRequest(); x.open('GET', '/dir/echo');
               x.onload = () => { log.push(x.responseText); done = true; };
               x.send();
             });",
        );
        // `dir=3` has the default path of the document, `/dir`.
        assert_eq!(log, "js=1; two=2|dir=3; js=1; two=2");
        // Longer paths first, as in requests.
        assert_eq!(js::eval(&mut page, "document.cookie"), "dir=3; js=1; two=2");
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.path == "/echo")
                .map(|r| r.header("cookie").unwrap_or("none").to_owned())
                .collect::<Vec<_>>(),
            ["js=1; two=2"]
        );
    });
}

#[test]
fn a_document_loaded_with_set_cookie_sees_its_cookies() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_url(&server.url("/page")).unwrap();
        assert_eq!(js::eval(&mut page, "document.cookie"), "doc=1");
        // A script's cookie overwrites a visible one, keeps the other.
        assert_eq!(
            js::eval(
                &mut page,
                "document.cookie = 'doc=2; path=/'; document.cookie"
            ),
            "doc=2"
        );
    });
}

#[test]
fn scripts_cannot_create_or_overwrite_http_only_cookies() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "document.cookie = 'mine=1; path=/; HttpOnly';
             fetch('/login').then(r => r.text()).then(() => {
               document.cookie = 'sid=script; path=/';
               document.cookie = 'sid=; path=/; Max-Age=0';
               document.cookie = 'sid=script; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT';
               return fetch('/echo');
             }).then(r => r.text()).then(t => { log.push(t, document.cookie); done = true; });",
        );
        assert_eq!(log, "sid=server; theme=dark|theme=dark");
    });
}

#[test]
fn deleting_and_expiring_cookies() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        assert_eq!(
            js::eval(
                &mut page,
                "document.cookie = 'a=1; path=/'; document.cookie = 'b=2; path=/'; \
                 document.cookie = 'a=; path=/; max-age=0'; document.cookie"
            ),
            "b=2"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "document.cookie = 'b=3; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT'; \
                 document.cookie = 'c=4; path=/; max-age=3600'; document.cookie"
            ),
            "c=4"
        );
    });
}

#[test]
fn secure_and_prefixed_cookies_follow_the_rules() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        // The loopback test server counts as secure; names are matched
        // without case.
        let read = |page: &mut HeadlessPage, assignment: &str| {
            js::eval(
                page,
                &format!("document.cookie = '{assignment}'; document.cookie"),
            )
        };
        assert_eq!(read(&mut page, "__Host-a=1; path=/"), "");
        assert_eq!(read(&mut page, "__Host-a=1; path=/; Secure"), "__Host-a=1");
        assert_eq!(
            read(&mut page, "__Host-b=1; path=/; Secure; Domain=127.0.0.1"),
            "__Host-a=1"
        );
        assert_eq!(read(&mut page, "__Host-c=1; Secure"), "__Host-a=1");
        assert_eq!(
            read(&mut page, "__host-d=1; Secure; Path=/"),
            "__Host-a=1; __host-d=1"
        );
        assert_eq!(read(&mut page, "__Secure-e=1"), "__Host-a=1; __host-d=1");
        assert_eq!(
            read(&mut page, "__Secure-e=1; Secure; path=/"),
            "__Host-a=1; __host-d=1; __Secure-e=1"
        );
        // SameSite=None needs Secure; the document is same-site anyway.
        assert_eq!(
            read(&mut page, "n=1; SameSite=None; path=/"),
            "__Host-a=1; __host-d=1; __Secure-e=1"
        );
        assert_eq!(
            read(&mut page, "l=1; SameSite=Lax; path=/"),
            "__Host-a=1; __host-d=1; __Secure-e=1; l=1"
        );
    });
}

#[test]
fn strings_over_the_limits_or_with_control_characters_are_ignored() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        let log = js::eval(
            &mut page,
            "var log = [];
             for (var bad of ['a=1\\n', 'a=1\\r\\nb=2', 'a=\\u0007', 'a=1; path=/\\u0000', 'a=1\\u007f', '\\u0001']) {
               document.cookie = bad;
             }
             log.push(document.cookie === '');
             document.cookie = 't=a\\tb; path=/';
             log.push(document.cookie);
             document.cookie = 'n'.repeat(2048) + '=' + 'v'.repeat(2049);
             log.push(document.cookie.length);
             document.cookie = 'n'.repeat(2048) + '=' + 'v'.repeat(2048);
             log.push(document.cookie.length);
             document.cookie = 'huge=1; path=/; ' + 'x'.repeat(20 * 1024 * 1024);
             log.push(document.cookie.indexOf('huge'));
             document.cookie = 'long=1; path=/' + 'a'.repeat(2000);
             log.push(document.cookie.indexOf('long=1') >= 0);
             log.join('|')",
        );
        // 5: the tab cookie. Not stored: one byte over (name and value),
        // and the string of 20 MiB. An attribute value over 1024 bytes is
        // ignored, not the cookie: `long` has the default path.
        assert_eq!(log, "true|t=a\tb|5|4104|-1|true");
    });
}

#[test]
fn a_site_holds_a_bounded_number_of_cookies() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        let log = js::eval(
            &mut page,
            "for (var i = 0; i < 1000; i++) document.cookie = 'k' + i + '=1; path=/';
             var n = document.cookie.split('; ').length;
             [n <= 180, n > 100, document.cookie.indexOf('k999=1') >= 0].join()",
        );
        assert_eq!(log, "true,true,true");
    });
}

#[test]
fn the_setter_converts_its_argument_and_needs_one() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        let log = js::eval(
            &mut page,
            "var log = [];
             document.cookie = { toString() { return 'obj=1; path=/'; } };
             document.cookie = null;
             log.push(document.cookie);
             var d = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie');
             log.push(typeof d.get, typeof d.set, d.enumerable, d.configurable);
             try { d.set.call(document); } catch (e) { log.push(e.name); }
             try { d.get.call({}); } catch (e) { log.push(e.name); }
             log.join('|')",
        );
        assert_eq!(
            log,
            "null; obj=1|function|function|true|true|TypeError|TypeError"
        );
    });
}

#[test]
fn documents_without_cookies_read_the_empty_string_and_ignore_assignments() {
    js::on_tab_thread(|| {
        let server = server();
        let mut page = page_on(&server);
        // Documents script creates have no browsing context.
        let log = js::eval(
            &mut page,
            "var log = [];
             var docs = [new Document(), document.implementation.createHTMLDocument('t'),
                         document.implementation.createDocument(null, 'x')];
             for (var d of docs) { d.cookie = 'a=1; path=/'; log.push(JSON.stringify(d.cookie)); }
             log.push(document.cookie);
             log.join('|')",
        );
        assert_eq!(log, "\"\"|\"\"|\"\"|");
        // `about:blank`, `data:`, `file:`, and `blob:` documents
        // are cookie-averse: no exception, no effect.
        for url in [
            "about:blank",
            "data:text/html,hi",
            "file:///tmp/x.html",
            "blob:http://127.0.0.1/0000",
        ] {
            let mut page = js::scripted_page();
            page.load_html("<!doctype html>", url);
            let read = page.evaluate_to_string(
                "document.cookie = 'a=1'; document.cookie = 'b=2; path=/'; JSON.stringify(document.cookie)",
            );
            assert_eq!(
                read.as_deref(),
                Some("\"\""),
                "{url}: {:?}",
                js::errors(&page)
            );
            assert!(
                js::errors(&page).is_empty(),
                "{url}: {:?}",
                js::errors(&page)
            );
        }
    });
}

#[test]
fn a_page_without_a_network_keeps_no_cookies() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(&mut page, "document.cookie = 'a=1'; document.cookie"),
            ""
        );
    });
}

#[test]
fn cookies_are_shared_by_the_pages_of_one_network_service() {
    js::on_tab_thread(|| {
        let server = server();
        let net = common::net();
        let load = |net: &Arc<ferrite_net::NetService>| {
            let mut page = HeadlessPage::new(
                Arc::new(AhemFont),
                Some(net.clone() as Arc<dyn ferrite_net::Fetcher>),
                Size::new(800.0, 600.0),
            );
            page.set_script_engine(Some(Arc::new(BoaEngine)));
            page.load_html("<!doctype html>", &server.url("/x.html"));
            page
        };
        let mut first = load(&net);
        js::eval(
            &mut first,
            "document.cookie = 'shared=1; path=/; max-age=60'",
        );
        let mut second = load(&net);
        assert_eq!(js::eval(&mut second, "document.cookie"), "shared=1");
        // Another service has its own jar.
        let mut third = load(&common::net());
        assert_eq!(js::eval(&mut third, "document.cookie"), "");
    });
}
