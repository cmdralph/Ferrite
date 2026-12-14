//! `fetch()`, `Headers`, `Request`, `Response` and `XMLHttpRequest` against
//! a local HTTP server.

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

/// A scripted page loaded from `server`'s origin.
fn page_on(server: &Server) -> HeadlessPage {
    let mut page = HeadlessPage::new(
        Arc::new(AhemFont),
        Some(common::net()),
        Size::new(800.0, 600.0),
    );
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page.load_html("<!doctype html><p>x</p>", &server.url("/page.html"));
    page
}

/// Run `source`, then keep the page's loop going until it sets
/// `window.done`; returns `window.log` joined by "|". The script must not
/// throw, and the only errors on the console may be reports of requests
/// that failed or that the CORS check blocked: those come whenever the
/// network answers, also while the script's own turn is still being waited
/// for.
fn run(page: &mut HeadlessPage, source: &str) -> String {
    let before = js::errors(page).len();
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
    let unexpected: Vec<String> = js::errors(page)
        .into_iter()
        .skip(before)
        .filter(|m| {
            !m.contains(" failed loading: ") && !m.contains(" has been blocked by CORS policy: ")
        })
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}\n{source}");
    js::eval(page, "window.log.join('|')")
}

fn echo_server() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/text" => Resp::new(200, "text/plain; charset=utf-8", "hello"),
        "/json" => Resp::new(200, "application/json", r#"{"a":[1,2,3]}"#),
        "/bad-json" => Resp::new(200, "application/json", "{nope"),
        "/headers" => Resp::new(200, "text/plain", "h")
            .header("X-Custom", "one")
            .header("x-custom", "two")
            .header("Set-Cookie", "a=b"),
        "/404" => Resp::new(404, "text/plain", "missing"),
        "/redirect" => Resp::redirect(302, "/text"),
        _ => Resp::not_found(),
    })
}

#[test]
fn fetch_gets_text_and_status() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/text').then(r => { log.push(r.status, r.ok, r.statusText, r.type, r.url.endsWith('/text'), r.redirected, r.headers.get('content-type')); return r.text(); })
               .then(t => { log.push(t); done = true; });",
        );
        assert_eq!(
            log,
            "200|true|OK|basic|true|false|text/plain; charset=utf-8|hello"
        );
    });
}

#[test]
fn fetch_reads_json_arraybuffer_and_bytes() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/json').then(r => r.json()).then(j => { log.push(JSON.stringify(j));
               return fetch('/text'); })
             .then(r => r.arrayBuffer()).then(b => { log.push(b instanceof ArrayBuffer, b.byteLength);
               return fetch('/text'); })
             .then(r => r.bytes()).then(b => { log.push(b instanceof Uint8Array, b.length, b[0]); done = true; });",
        );
        assert_eq!(log, "{\"a\":[1,2,3]}|true|5|true|5|104");
    });
}

#[test]
fn json_errors_reject_with_a_syntax_error() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/bad-json').then(r => r.json()).catch(e => { log.push(e.name, e instanceof SyntaxError); done = true; });",
        );
        assert_eq!(log, "SyntaxError|true");
    });
}

#[test]
fn http_errors_resolve_with_ok_false() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/404').then(r => { log.push(r.status, r.ok, r.statusText); return r.text(); })
               .then(t => { log.push(t); done = true; });",
        );
        assert_eq!(log, "404|false|Not Found|missing");
    });
}

#[test]
fn the_body_can_be_read_once() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var res;
             fetch('/text').then(r => { res = r; log.push(r.bodyUsed); return r.text(); })
               .then(t => { log.push(res.bodyUsed); return res.text(); })
               .catch(e => { log.push(e instanceof TypeError); 
                 try { res.clone(); } catch (e2) { log.push('clone', e2 instanceof TypeError); }
                 done = true; });",
        );
        assert_eq!(log, "false|true|true|clone|true");
    });
}

#[test]
fn response_headers_are_filtered_combined_and_sorted() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/headers').then(r => {
               log.push(r.headers.get('X-CUSTOM'), r.headers.has('set-cookie'), String(r.headers.get('set-cookie')));
               log.push(JSON.stringify([...r.headers.keys()].filter(k => k !== 'connection')));
               log.push(r.headers.getSetCookie().length);
               try { r.headers.set('a', 'b'); } catch (e) { log.push('immutable', e instanceof TypeError); }
               done = true; });",
        );
        assert_eq!(
            log,
            "one, two|false|null|[\"content-length\",\"content-type\",\"x-custom\"]|0|immutable|true"
        );
    });
}

#[test]
fn fetch_sends_methods_bodies_and_headers() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/post', { method: 'post', body: 'a=b', headers: { 'X-A': '1', 'Content-Type': 'application/x-www-form-urlencoded' } })
               .then(r => r.text()).then(t => {
                 return fetch('/put', { method: 'PUT', body: new Uint8Array([1, 2, 3]) }); })
               .then(r => r.text())
               .then(t => fetch('/plain', { method: 'POST', body: 'caf\\u00e9' }))
               .then(r => { done = true; });",
        );
        assert_eq!(log, "");
        let requests = server.requests();
        let post = requests.iter().find(|r| r.path == "/post").unwrap();
        assert_eq!(post.method, "POST");
        assert_eq!(post.body, b"a=b");
        assert_eq!(post.header("x-a"), Some("1"));
        assert_eq!(
            post.header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        let put = requests.iter().find(|r| r.path == "/put").unwrap();
        assert_eq!(put.method, "PUT");
        assert_eq!(put.body, [1, 2, 3]);
        assert_eq!(put.header("content-type"), None);
        let plain = requests.iter().find(|r| r.path == "/plain").unwrap();
        assert_eq!(plain.body, "caf\u{e9}".as_bytes());
        assert_eq!(
            plain.header("content-type"),
            Some("text/plain;charset=UTF-8")
        );
    });
}

#[test]
fn forbidden_request_headers_are_not_sent() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        run(
            &mut page,
            "fetch('/h', { headers: { 'Cookie': 'a=b', 'Sec-Fetch-Mode': 'x', 'Proxy-Foo': 'x', 'X-Ok': 'y' } })
               .then(() => { done = true; });",
        );
        let request = server
            .requests()
            .into_iter()
            .find(|r| r.path == "/h")
            .unwrap();
        assert_eq!(request.header("x-ok"), Some("y"));
        assert_eq!(request.header("cookie"), None);
        assert_eq!(request.header("proxy-foo"), None);
        assert_ne!(request.header("sec-fetch-mode"), Some("x"));
    });
}

#[test]
fn redirects_are_followed_and_reported() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/redirect').then(r => { log.push(r.redirected, r.url.endsWith('/text'), r.status);
               return fetch('/redirect', { redirect: 'error' }); })
               .catch(e => { log.push(e instanceof TypeError, e.message);
                 return fetch('/redirect', { redirect: 'manual' }); })
               .then(r => { log.push(r.type, r.status, r.ok, r.statusText === '', r.url.endsWith('/redirect'), [...r.headers].length);
                 return r.text(); })
               .then(t => { log.push(JSON.stringify(t)); done = true; });",
        );
        assert_eq!(
            log,
            "true|true|200|true|Failed to fetch|opaqueredirect|0|false|true|true|0|\"\""
        );
    });
}

#[test]
fn network_errors_reject_with_a_type_error_and_log_to_the_console() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        // A closed port: bind and drop a listener.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let url = format!("http://{closed}/x");
        let log = run(
            &mut page,
            &format!(
                "fetch('{url}').catch(e => {{ log.push(e instanceof TypeError, e.message); done = true; }});"
            ),
        );
        // The message never carries the host or the reason.
        assert_eq!(log, "true|Failed to fetch");
        assert!(
            page.console()
                .iter()
                .any(|e| e.level == ferrite_engine::ConsoleLevel::Error && e.message.contains(&url)),
            "{:?}",
            page.console()
        );
    });
}

#[test]
fn fetch_without_arguments_or_with_bad_input_rejects() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var p = fetch(); log.push(p instanceof Promise);
             p.catch(e => { log.push(e instanceof TypeError);
               return fetch('http://user:pw@example.test/'); })
              .catch(e => { log.push(e instanceof TypeError);
               return fetch('/x', { mode: 'navigate' }); })
              .catch(e => { log.push(e instanceof TypeError);
               return fetch('/x', 5); })
              .catch(e => { log.push(e instanceof TypeError);
               return fetch('/x', { integrity: 'sha256-abc' }); })
              .catch(e => { log.push(e instanceof TypeError, /integrity/.test(e.message)); done = true; });",
        );
        assert_eq!(log, "true|true|true|true|true|true|true");
    });
}

#[test]
fn an_aborted_signal_rejects_with_its_reason() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var c = new AbortController(); c.abort();
             fetch('/text', { signal: c.signal }).catch(e => { log.push(e.name, e === c.signal.reason);
               var c2 = new AbortController(); c2.abort('why');
               return fetch('/text', { signal: c2.signal }); })
              .catch(e => { log.push(e); done = true; });",
        );
        assert_eq!(log, "AbortError|true|why");
        assert_eq!(server.count("/text"), 0);
    });
}

#[test]
fn aborting_a_pending_fetch_rejects_and_cancels() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var c = new AbortController();
             fetch('/hang', { signal: c.signal }).catch(e => { log.push(e.name, e.code); done = true; });
             setTimeout(() => c.abort(), 20);",
        );
        assert_eq!(log, "AbortError|20");
        assert_eq!(server.count("/hang"), 1);
    });
}

/// A server that answers `/slow` with a head promising 10 bytes, sends 5,
/// waits `pause`, then sends the rest (or not, if the client left).
fn slow_body_server(pause: Duration) -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicBool>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let left = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = left.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let flag = flag.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(b"01234");
                let _ = stream.flush();
                std::thread::sleep(pause);
                // The first write after the peer closed may still succeed:
                // keep writing until the reset shows.
                let mut result = stream.write_all(b"56789").and_then(|()| stream.flush());
                for _ in 0..20 {
                    if result.is_err() {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    result = stream.write_all(b" ").and_then(|()| stream.flush());
                }
            });
        }
    });
    (addr, left)
}

#[test]
fn clones_share_a_body_that_is_still_arriving() {
    js::on_tab_thread(|| {
        let (addr, _) = slow_body_server(Duration::from_millis(200));
        let server = Server::start(|_| Resp::not_found());
        let _ = &server;
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_html("<!doctype html>", &format!("http://{addr}/page.html"));
        let log = run(
            &mut page,
            "fetch('/slow').then(r => { var c = r.clone(); return Promise.all([r.text(), c.text()]); })
               .then(([a, b]) => { log.push(a, b); done = true; });",
        );
        assert_eq!(log, "0123456789|0123456789");
    });
}

#[test]
fn aborting_during_the_body_rejects_the_pending_read() {
    js::on_tab_thread(|| {
        let (addr, left) = slow_body_server(Duration::from_millis(500));
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_html("<!doctype html>", &format!("http://{addr}/page.html"));
        let log = run(
            &mut page,
            "var c = new AbortController();
             fetch('/slow', { signal: c.signal }).then(r => {
               log.push('head', r.status);
               var read = r.text();
               setTimeout(() => c.abort('stop'), 50);
               return read; })
              .catch(e => { log.push('read rejected', e); done = true; });",
        );
        assert_eq!(log, "head|200|read rejected|stop");
        // The connection is closed: the server's later write fails.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !left.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(left.load(std::sync::atomic::Ordering::SeqCst));
    });
}

// ----------------------------------------------------------------------
// Headers
// ----------------------------------------------------------------------

#[test]
fn headers_construct_and_iterate_sorted() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "var h = new Headers([['b', '2'], ['A', '1'], ['B', ' 3 ']]);
                 h.append('Set-Cookie', 'x=1'); h.append('set-cookie', 'y=2');
                 [JSON.stringify([...h]), h.get('b'), h.has('a'), String(h.get('nope')),
                  JSON.stringify(h.getSetCookie()),
                  String(h), Object.prototype.toString.call(h[Symbol.iterator]())].join('|')"
            ),
            "[[\"a\",\"1\"],[\"b\",\"2, 3\"],[\"set-cookie\",\"x=1\"],[\"set-cookie\",\"y=2\"]]|2, 3|true|null|[\"x=1\",\"y=2\"]|[object Headers]|[object Headers Iterator]"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "var h2 = new Headers({ 'X-A': '1', 'x-b': '2' }); h2.set('x-a', '9'); h2.delete('x-b');
                 var h3 = new Headers(h2); h3.append('x-a', '10');
                 [JSON.stringify([...h2]), JSON.stringify([...h3]), h2.get('X-A')].join('|')"
            ),
            "[[\"x-a\",\"9\"]]|[[\"x-a\",\"9, 10\"]]|9"
        );
    });
}

#[test]
fn headers_validate_names_and_values() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "var out = [];
                 function t(f) { try { f(); out.push('ok'); } catch (e) { out.push(e.constructor.name); } }
                 var h = new Headers();
                 t(() => h.append('bad name', 'x'));
                 t(() => h.append('x', 'a\\nb'));
                 t(() => h.append('x', 'caf\\u00e9'));
                 t(() => h.append('x', '\\u0100'));
                 t(() => h.get(''));
                 t(() => h.append('x'));
                 t(() => new Headers(null));
                 t(() => new Headers(5));
                 t(() => new Headers([['a']]));
                 t(() => new Headers([['a', 'b', 'c']]));
                 t(() => new Headers({ a: 'b' }));
                 t(() => Headers.prototype.get.call({}, 'a'));
                 t(() => Headers());
                 out.join(',')"
            ),
            "TypeError,TypeError,ok,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,ok,TypeError,TypeError"
        );
    });
}

#[test]
fn headers_record_init_follows_webidl_record_conversion() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        // A key a getter deleted or hid is skipped (the key must still be an
        // own enumerable property before each [[Get]]); getters run in order.
        assert_eq!(
            js::eval(
                &mut page,
                "var order = [];
                 var g = { a: '1', get b() { order.push('b'); delete this.c;
                   Object.defineProperty(this, 'd', { enumerable: false }); return '2'; },
                   c: '3', d: '4', e: '5' };
                 JSON.stringify([...new Headers(g)]) + '|' + order.join()"
            ),
            "[[\"a\",\"1\"],[\"b\",\"2\"],[\"e\",\"5\"]]|b"
        );
        // An enumerable symbol key cannot be converted to a ByteString; a
        // hidden one is ignored.
        assert_eq!(
            js::eval(
                &mut page,
                "function t(f) { try { f(); return 'ok'; } catch (e) { return e.constructor.name; } }
                 var r = { a: '1' }; r[Symbol('s')] = 'x';
                 var q = { a: '1' }; Object.defineProperty(q, Symbol('s'), { value: 'x' });
                 [t(() => new Headers(r)), t(() => new Headers(q))].join()"
            ),
            "TypeError,ok"
        );
        // The key is converted to a ByteString before its value is read.
        assert_eq!(
            js::eval(
                &mut page,
                "var log = [];
                 var r = { get ['\\u0100']() { log.push('get'); return 'x'; } };
                 try { new Headers(r); } catch (e) { log.push(e.constructor.name); }
                 log.join()"
            ),
            "TypeError"
        );
    });
}

#[test]
fn request_guards_and_response_guards() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "var r = new Request('/x', { headers: { 'Cookie': 'a', 'Host': 'h', 'X-A': '1', 'Proxy-A': '1', 'Sec-A': '1', 'X-HTTP-Method-Override': 'TRACE' } });
                 r.headers.append('Origin', 'x'); r.headers.set('Referer', 'x');
                 var nc = new Request('/x', { mode: 'no-cors', headers: { 'X-A': '1', 'Accept': 'text/html', 'Content-Type': 'application/json' } });
                 var res = new Response('x', { headers: { 'Set-Cookie': 'a=b', 'X-B': '2' } });
                 res.headers.append('set-cookie2', 'c');
                 [JSON.stringify([...r.headers]), JSON.stringify([...nc.headers]), JSON.stringify([...res.headers])].join('|')"
            ),
            "[[\"x-a\",\"1\"]]|[[\"accept\",\"text/html\"]]|[[\"content-type\",\"text/plain;charset=UTF-8\"],[\"x-b\",\"2\"]]"
        );
    });
}

// ----------------------------------------------------------------------
// Request
// ----------------------------------------------------------------------

#[test]
fn request_attributes_and_validation() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "var r = new Request('rel?q#frag', { method: 'post', body: 'x', referrer: '', referrerPolicy: 'origin', cache: 'no-store', credentials: 'omit', redirect: 'manual', integrity: 'sha256-x', keepalive: true });
                 [r.url, r.method, r.mode, r.credentials, r.cache, r.redirect, r.referrer, r.referrerPolicy, r.integrity, r.keepalive, r.destination, r.duplex,
                  r.isReloadNavigation, r.isHistoryNavigation, r.bodyUsed, r.signal instanceof AbortSignal, r.signal === r.signal,
                  typeof r.body, typeof r.blob, typeof r.formData, r.headers.get('content-type')].join('|')"
            ),
            "https://example.test/dir/rel?q#frag|POST|cors|omit|no-store|manual||origin|sha256-x|true||half|false|false|false|true|true|undefined|function|function|text/plain;charset=UTF-8"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "var d = new Request('/x'); [d.method, d.mode, d.credentials, d.cache, d.redirect, d.referrer, d.referrerPolicy, d.integrity, d.keepalive].join('|')"
            ),
            "GET|cors|same-origin|default|follow|about:client|||false"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "var out = [];
                 function t(f) { try { f(); out.push('ok'); } catch (e) { out.push(e.constructor.name); } }
                 t(() => new Request());
                 t(() => new Request('http://u:p@h/'));
                 t(() => new Request('http://[bad'));
                 t(() => new Request('/x', { mode: 'navigate' }));
                 t(() => new Request('/x', { mode: 'bogus' }));
                 t(() => new Request('/x', { method: 'PUT', mode: 'no-cors' }));
                 t(() => new Request('/x', { method: 'POST', mode: 'no-cors' }));
                 t(() => new Request('/x', { method: 'GET', body: 'x' }));
                 t(() => new Request('/x', { method: 'HEAD', body: 'x' }));
                 t(() => new Request('/x', { method: 'TRACE' }));
                 t(() => new Request('/x', { method: 'connect' }));
                 t(() => new Request('/x', { method: 'bad method' }));
                 t(() => new Request('/x', { method: 'PATCH' }));
                 t(() => new Request('/x', { cache: 'only-if-cached' }));
                 t(() => new Request('/x', { cache: 'only-if-cached', mode: 'same-origin' }));
                 t(() => new Request('/x', { window: {} }));
                 t(() => new Request('/x', { signal: {} }));
                 t(() => new Request('/x', { signal: null }));
                 t(() => new Request('/x', { mode: 'no-cors', integrity: 'sha256-x' }));
                 t(() => new Request('/x', { duplex: 'full' }));
                 t(() => Request('/x'));
                 out.join(',')"
            ),
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,ok,TypeError,TypeError,TypeError,TypeError,TypeError,ok,TypeError,ok,TypeError,TypeError,ok,TypeError,TypeError,TypeError"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "[new Request('/x', { method: 'patch' }).method, new Request('/x', { method: 'delete' }).method,
                  new Request('/x', { method: 'Options' }).method, new Request('/x', { method: 'GET' }).method].join()"
            ),
            "patch,DELETE,OPTIONS,GET"
        );
    });
}

#[test]
fn request_from_request_clone_and_body_transfer() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        let result = js::eval(
            &mut page,
            "var out = [];
             var a = new Request('/x', { method: 'POST', body: 'payload', headers: { 'X-A': '1' } });
             var b = a.clone();
             out.push(a.bodyUsed, b.bodyUsed, b.headers.get('x-a'), b.method, b.signal !== a.signal);
             var c = new Request(a, { headers: { 'X-B': '2' } });
             out.push(a.bodyUsed, c.bodyUsed, String(c.headers.get('x-a')), c.headers.get('x-b'));
             try { new Request(a); } catch (e) { out.push('used', e instanceof TypeError); }
             try { a.clone(); } catch (e) { out.push('clone', e instanceof TypeError); }
             var ctl = new AbortController();
             var d = new Request('/x', { signal: ctl.signal });
             var e = d.clone();
             out.push(d.signal.aborted, e.signal.aborted);
             ctl.abort('r');
             out.push(d.signal.aborted, e.signal.aborted, d.signal.reason, d.signal !== ctl.signal);
             out.join('|')",
        );
        assert_eq!(
            result,
            "false|false|1|POST|true|true|false|null|2|used|true|clone|true|false|false|true|true|r|true"
        );
        // Reading bodies.
        let log = run(
            &mut page,
            "var r1 = new Request('/x', { method: 'POST', body: 'hello' });
             var r2 = r1.clone();
             Promise.all([r1.text(), r2.arrayBuffer().then(b => b.byteLength), r1.text().catch(e => e.constructor.name)])
               .then(v => { log.push(v.join(',')); done = true; });",
        );
        assert_eq!(log, "hello,5,TypeError");
    });
}

// ----------------------------------------------------------------------
// Response
// ----------------------------------------------------------------------

#[test]
fn response_constructor_and_statics() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "var r = new Response('body', { status: 201, statusText: 'Made', headers: { 'X-A': '1' } });
                 var e = Response.error();
                 var j = Response.json({ a: 1 }, { status: 202 });
                 var rd = Response.redirect('/there', 301);
                 [r.status, r.statusText, r.ok, r.type, r.url, r.redirected, r.headers.get('content-type'), r.bodyUsed, typeof r.body,
                  e.type, e.status, e.ok, e.statusText, String(e.headers.get('x')), [...e.headers].length,
                  j.status, j.headers.get('content-type'), rd.status, rd.headers.get('location'), rd.type].join('|')"
            ),
            "201|Made|true|default||false|text/plain;charset=UTF-8|false|undefined|error|0|false||null|0|202|application/json|301|https://example.test/there|default"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "var out = [];
                 function t(f) { try { f(); out.push('ok'); } catch (e) { out.push(e.constructor.name); } }
                 t(() => new Response(null, { status: 199 }));
                 t(() => new Response(null, { status: 600 }));
                 t(() => new Response(null, { status: 204 }));
                 t(() => new Response('x', { status: 204 }));
                 t(() => new Response('x', { status: 304 }));
                 t(() => new Response('x', { statusText: 'a\\nb' }));
                 t(() => new Response('x', { statusText: 'caf\\u00e9' }));
                 t(() => new Response('x', { statusText: '\\u0100' }));
                 t(() => new Response('x', { status: 70000 }));
                 t(() => Response.redirect('/x', 200));
                 t(() => Response.redirect('http://[bad'));
                 t(() => Response.json(undefined));
                 t(() => Response.json(() => 1));
                 t(() => Response.error().headers.set('a', 'b'));
                 t(() => Response());
                 t(() => new Response(undefined, { headers: 5 }));
                 out.join(',')"
            ),
            "RangeError,RangeError,ok,TypeError,TypeError,TypeError,ok,TypeError,TypeError,RangeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
        );
        let log = run(
            &mut page,
            "var r = new Response('{\"k\": [1]}', { headers: { 'content-type': 'application/json' } });
             var c = r.clone();
             Promise.all([r.json(), c.text(), new Response(new Uint8Array([104, 105])).text(), new Response().text(), new Response('x').bytes()])
               .then(v => { log.push(JSON.stringify(v[0]), v[1], v[2], JSON.stringify(v[3]), v[4].length);
                 return r.text(); })
               .catch(e => { log.push(e.constructor.name, r.bodyUsed, c.bodyUsed); done = true; });",
        );
        assert_eq!(
            log,
            "{\"k\":[1]}|{\"k\": [1]}|hi|\"\"|1|TypeError|true|true"
        );
    });
}

#[test]
fn subclasses_and_brand_checks() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        assert_eq!(
            js::eval(
                &mut page,
                "class H extends Headers {} class R extends Response {} class Q extends Request {}
                 var out = [new H() instanceof H, new R() instanceof R, new Q('/x') instanceof Q];
                 function t(f) { try { f(); out.push('ok'); } catch (e) { out.push(e.constructor.name); } }
                 t(() => Object.getOwnPropertyDescriptor(Response.prototype, 'status').get.call({}));
                 t(() => Request.prototype.clone.call({}));
                 out.push(Object.getPrototypeOf(Response.prototype.text.call({})) === Promise.prototype);
                 out.join(',')"
            ),
            "true,true,true,TypeError,TypeError,true"
        );
    });
}

// ----------------------------------------------------------------------
// XMLHttpRequest
// ----------------------------------------------------------------------

/// Script that records an XHR's events in `log` as "type:readyState" and
/// finishes at `loadend`.
const LOG_EVENTS: &str = "
var xhr = new XMLHttpRequest();
['readystatechange', 'loadstart', 'progress', 'load', 'error', 'abort', 'timeout', 'loadend'].forEach(function (t) {
  xhr.addEventListener(t, function (e) {
    log.push(t + ':' + xhr.readyState + (e.loaded !== undefined && t !== 'readystatechange' ? '(' + e.loaded + '/' + e.total + ',' + e.lengthComputable + ')' : ''));
    if (t === 'loadend') { done = true; }
  });
});
";

#[test]
fn xhr_event_order_for_a_get() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        page.enable_virtual_time();
        let log = run(
            &mut page,
            &format!("{LOG_EVENTS} xhr.open('GET', '/text'); xhr.send();"),
        );
        // The progress at the first chunk, a second one at the end, which is
        // what the spec's "handle response end-of-body" fires before DONE.
        assert_eq!(
            log,
            "readystatechange:1|loadstart:1(0/0,false)|readystatechange:2|readystatechange:3|progress:3(5/5,true)|progress:3(5/5,true)|readystatechange:4|load:4(5/5,true)|loadend:4(5/5,true)"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "[xhr.status, xhr.statusText, xhr.responseText, xhr.response, xhr.getResponseHeader('Content-Type'), xhr.responseURL.endsWith('/text'), xhr.responseXML, xhr.responseType === ''].join('|')"
            ),
            "200|OK|hello|hello|text/plain; charset=utf-8|true||true"
        );
    });
}

#[test]
fn xhr_response_types_and_headers() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var j = new XMLHttpRequest(); j.responseType = 'json'; j.open('GET', '/json');
             j.onload = function () {
               log.push(JSON.stringify(j.response), j.response === j.response);
               var a = new XMLHttpRequest(); a.responseType = 'arraybuffer'; a.open('GET', '/text');
               a.onload = function () {
                 log.push(a.response instanceof ArrayBuffer, a.response.byteLength, a.response === a.response);
                 try { a.responseText; } catch (e) { log.push(e.name); }
                 var h = new XMLHttpRequest(); h.open('GET', '/headers');
                 h.onload = function () {
                   log.push(JSON.stringify(h.getAllResponseHeaders().split('\\r\\n').filter(l => !l.startsWith('connection')).join('\\r\\n')), h.getResponseHeader('X-CUSTOM'), String(h.getResponseHeader('set-cookie')), String(h.getResponseHeader('nope')));
                   var bad = new XMLHttpRequest(); bad.responseType = 'json'; bad.open('GET', '/bad-json');
                   bad.onload = function () { log.push(String(bad.response), bad.status); done = true; };
                   bad.send();
                 };
                 h.send();
               };
               a.send();
             };
             j.send();",
        );
        assert_eq!(
            log,
            "{\"a\":[1,2,3]}|true|true|5|true|InvalidStateError|\"content-length: 1\\r\\ncontent-type: text/plain\\r\\nx-custom: one, two\\r\\n\"|one, two|null|null|null|200"
        );
    });
}

#[test]
fn xhr_sends_headers_methods_and_bodies() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest(); x.open('post', '/p');
             x.setRequestHeader('X-A', '1'); x.setRequestHeader('x-a', '2'); x.setRequestHeader('Cookie', 'no');
             x.setRequestHeader('Content-Type', 'text/plain; charset=latin1');
             x.onload = function () { log.push(x.status);
               var g = new XMLHttpRequest(); g.open('GET', '/g'); g.onload = function () { done = true; }; g.send('ignored'); };
             x.send('caf\\u00e9');",
        );
        assert_eq!(log, "200");
        let requests = server.requests();
        let post = requests.iter().find(|r| r.path == "/p").unwrap();
        assert_eq!(post.method, "POST");
        assert_eq!(post.header("x-a"), Some("1, 2"));
        assert_eq!(post.header("cookie"), None);
        assert_eq!(post.body, "caf\u{e9}".as_bytes());
        assert_eq!(
            post.header("content-type"),
            Some("text/plain;charset=UTF-8"),
            "a text body is UTF-8"
        );
        let get = requests.iter().find(|r| r.path == "/g").unwrap();
        assert!(get.body.is_empty());
    });
}

#[test]
fn xhr_state_errors() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        assert_eq!(
            js::eval(
                &mut page,
                "var out = [];
                 function t(f) { try { f(); out.push('ok'); } catch (e) { out.push(e.name); } }
                 var x = new XMLHttpRequest();
                 t(() => x.setRequestHeader('a', 'b'));
                 t(() => x.send());
                 t(() => x.open('bad method', '/x'));
                 t(() => x.open('TRACE', '/x'));
                 t(() => x.open('GET', 'http://[bad'));
                 t(() => x.open('GET'));
                 t(() => x.open('GET', '/x'));
                 t(() => x.setRequestHeader('bad name', 'b'));
                 t(() => x.setRequestHeader('a', 'b\\nc'));
                 t(() => x.responseText);
                 out.push(x.readyState, x.status, x.statusText === '', x.responseText === '', x.response === '', String(x.getResponseHeader('a')), x.getAllResponseHeaders() === '');
                 t(() => { x.responseType = 'blob'; }); out.push(x.responseType);
                 t(() => { x.responseType = 'document'; }); out.push(x.responseType);
                 t(() => { x.responseType = 'json'; }); out.push(x.responseType);
                 t(() => { x.timeout = 50; }); out.push(x.timeout);
                 t(() => { x.withCredentials = true; }); out.push(x.withCredentials);
                 t(() => x.overrideMimeType('text/plain'));
                 out.push([XMLHttpRequest.UNSENT, XMLHttpRequest.OPENED, XMLHttpRequest.HEADERS_RECEIVED, XMLHttpRequest.LOADING, XMLHttpRequest.DONE, x.DONE].join(''));
                 out.push(x.upload instanceof XMLHttpRequestUpload, x.upload === x.upload, x instanceof XMLHttpRequestEventTarget, x instanceof EventTarget);
                 out.join(',')"
            ),
            "InvalidStateError,InvalidStateError,SyntaxError,SecurityError,SyntaxError,TypeError,ok,SyntaxError,SyntaxError,ok,1,0,true,true,true,null,true,ok,blob,ok,blob,ok,json,ok,50,ok,true,ok,012344,true,true,true,true"
        );
        // After send(): InvalidStateError for repeated send() and header changes.
        let log = run(
            &mut page,
            "var y = new XMLHttpRequest(); y.open('GET', '/text'); y.send();
             try { y.send(); } catch (e) { log.push(e.name); }
             try { y.setRequestHeader('a', 'b'); } catch (e) { log.push(e.name); }
             try { y.withCredentials = true; } catch (e) { log.push(e.name); }
             y.onload = function () {
               try { y.responseType = 'json'; } catch (e) { log.push(e.name); }
               try { y.overrideMimeType('x/y'); } catch (e) { log.push(e.name); }
               done = true; };",
        );
        assert_eq!(
            log,
            "InvalidStateError|InvalidStateError|InvalidStateError|InvalidStateError|InvalidStateError"
        );
    });
}

#[test]
fn xhr_open_username_and_password_and_event_handlers() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             log.push(String(x.onload), String(x.onreadystatechange), 'onerror' in x.upload, typeof x.upload.onprogress);
             x.onreadystatechange = function () { log.push('rsc' + x.readyState); };
             x.onload = function () { log.push('load'); done = true; };
             x.onloadend = 5; log.push(String(x.onloadend));
             x.open('GET', '/auth', true, 'user', 'pw'); x.send();",
        );
        assert_eq!(log, "null|null|true|object|null|rsc1|rsc2|rsc3|rsc4|load");
        // The credentials go with the URL; the loader answers challenges.
        assert_eq!(server.count("/auth"), 1);
    });
}

#[test]
fn xhr_error_event_order() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let log = run(
            &mut page,
            &format!("{LOG_EVENTS} xhr.open('GET', 'http://{closed}/x'); xhr.send();"),
        );
        assert_eq!(
            log,
            "readystatechange:1|loadstart:1(0/0,false)|readystatechange:4|error:4(0/0,false)|loadend:4(0/0,false)"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "[xhr.status, xhr.responseText === '', xhr.responseURL === ''].join()"
            ),
            "0,true,true"
        );
    });
}

#[test]
fn xhr_abort_before_and_during() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "{LOG_EVENTS}
                 xhr.upload.addEventListener('abort', function () {{ log.push('upload-abort'); }});
                 xhr.upload.addEventListener('loadend', function () {{ log.push('upload-loadend'); }});
                 xhr.open('POST', '/hang'); xhr.send('body');
                 setTimeout(function () {{ xhr.abort(); log.push('after abort:' + xhr.readyState); }}, 20);"
            ),
        );
        assert_eq!(
            log,
            "readystatechange:1|loadstart:1(0/0,false)|readystatechange:4|upload-abort|upload-loadend|abort:4(0/0,false)|loadend:4(0/0,false)|after abort:0"
        );
        // abort() on an unsent or opened request fires nothing; after DONE
        // it only resets the state.
        assert_eq!(
            js::eval(
                &mut page,
                "var e = []; var y = new XMLHttpRequest(); y.onabort = function () { e.push('abort'); };
                 y.abort(); y.open('GET', '/x'); y.abort(); e.push(y.readyState); e.join()"
            ),
            "1"
        );
    });
}

#[test]
fn xhr_timeout_fires_on_the_document_clock() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        page.enable_virtual_time();
        js::run_clean(
            &mut page,
            &format!(
                "window.log = []; {LOG_EVENTS}
                 xhr.timeout = 500; xhr.open('GET', '/hang'); xhr.send();"
            ),
        );
        page.advance_time(Duration::from_millis(499));
        assert_eq!(
            js::eval(&mut page, "log.join('|')"),
            "readystatechange:1|loadstart:1(0/0,false)"
        );
        page.advance_time(Duration::from_millis(2));
        assert_eq!(
            js::eval(&mut page, "log.join('|')"),
            "readystatechange:1|loadstart:1(0/0,false)|readystatechange:4|timeout:4(0/0,false)|loadend:4(0/0,false)"
        );
        assert_eq!(js::eval(&mut page, "xhr.status"), "0");
    });
}

#[test]
fn xhr_upload_events_fire_when_the_response_arrives() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             ['loadstart', 'progress', 'load', 'loadend'].forEach(function (t) {
               x.upload.addEventListener(t, function (e) { log.push('up-' + t + '(' + e.loaded + '/' + e.total + ')'); }); });
             x.addEventListener('loadstart', function () { log.push('loadstart'); });
             x.addEventListener('readystatechange', function () { log.push('rsc' + x.readyState); });
             x.addEventListener('loadend', function () { done = true; });
             x.open('POST', '/up'); x.send('12345');",
        );
        assert_eq!(
            log,
            "rsc1|loadstart|up-loadstart(0/5)|up-progress(5/5)|up-load(5/5)|up-loadend(5/5)|rsc2|rsc3|rsc4"
        );
    });
}

#[test]
fn xhr_decodes_the_response_with_its_charset() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            "/latin1" => Resp::new(
                200,
                "text/plain; charset=iso-8859-1",
                vec![b'c', b'a', b'f', 0xE9],
            ),
            "/utf8bom" => Resp::new(200, "text/plain", vec![0xEF, 0xBB, 0xBF, b'h', b'i']),
            "/none" => Resp::new(200, "text/plain", "caf\u{e9}".as_bytes()),
            _ => Resp::not_found(),
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "function get(path, mime, cb) { var x = new XMLHttpRequest(); x.open('GET', path);
               if (mime) { x.overrideMimeType(mime); }
               x.onload = function () { cb(x.responseText); }; x.send(); }
             get('/latin1', null, function (a) { log.push(a);
               get('/utf8bom', null, function (b) { log.push(b);
                 get('/none', 'text/plain; charset=windows-1252', function (c) { log.push(c);
                   get('/none', null, function (d) { log.push(d); done = true; }); }); }); });",
        );
        assert_eq!(log, "caf\u{e9}|hi|caf\u{c3}\u{a9}|caf\u{e9}");
    });
}

#[test]
fn xhr_progress_events_arrive_while_the_body_does() {
    js::on_tab_thread(|| {
        let (addr, _) = slow_body_server(Duration::from_millis(300));
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_html("<!doctype html>", &format!("http://{addr}/page.html"));
        let log = run(
            &mut page,
            &format!(
                "{LOG_EVENTS}
                 xhr.addEventListener('readystatechange', function () {{ if (xhr.readyState === 3) {{ log.push('partial=' + xhr.responseText); }} }});
                 xhr.open('GET', '/slow'); xhr.send();"
            ),
        );
        let events: Vec<&str> = log.split('|').collect();
        assert!(events.contains(&"partial=01234"), "{log}");
        assert_eq!(*events.last().unwrap(), "loadend:4(10/10,true)");
        assert!(events.contains(&"progress:3(5/10,true)"), "{log}");
        assert_eq!(js::eval(&mut page, "xhr.responseText"), "0123456789");
    });
}

#[test]
fn synchronous_xhr_throws_a_network_error() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        assert_eq!(
            js::eval(
                &mut page,
                "var x = new XMLHttpRequest(); x.open('GET', '/text', false);
                 var out = [];
                 try { x.timeout = 5; } catch (e) { out.push(e.name); }
                 try { x.responseType = 'json'; } catch (e) { out.push(e.name); }
                 try { x.send(); } catch (e) { out.push(e.name, e.code); }
                 out.push(x.readyState, x.status);
                 var y = new XMLHttpRequest(); y.timeout = 5;
                 try { y.open('GET', '/x', false); } catch (e) { out.push(e.name); }
                 out.join()"
            ),
            "InvalidAccessError,InvalidAccessError,NetworkError,19,4,0,InvalidAccessError"
        );
        assert_eq!(server.count("/text"), 0);
        assert!(
            page.compat()
                .entries()
                .iter()
                .any(|e| e.feature.contains("synchronous XMLHttpRequest"))
        );
    });
}

#[test]
fn reopening_cancels_the_request_in_flight() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| {
            if req.path == "/hang" {
                Resp::hang()
            } else {
                Resp::new(200, "text/plain", "second")
            }
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "{LOG_EVENTS}
                 xhr.open('GET', '/hang'); xhr.send();
                 xhr.open('GET', '/two'); xhr.send();"
            ),
        );
        assert_eq!(
            log,
            "readystatechange:1|loadstart:1(0/0,false)|loadstart:1(0/0,false)|readystatechange:2|readystatechange:3|progress:3(6/6,true)|progress:3(6/6,true)|readystatechange:4|load:4(6/6,true)|loadend:4(6/6,true)"
        );
        assert_eq!(js::eval(&mut page, "xhr.responseText"), "second");
    });
}

// ----------------------------------------------------------------------
// Pages going away
// ----------------------------------------------------------------------

#[test]
fn navigating_away_cancels_pending_fetches() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        js::run_clean(
            &mut page,
            "window.log = []; fetch('/hang').then(() => log.push('resolved'), () => log.push('rejected'));
             var x = new XMLHttpRequest(); x.open('GET', '/hang2'); x.onerror = () => log.push('xhr error'); x.send();",
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.count("/hang") == 0 || server.count("/hang2") == 0 {
            assert!(Instant::now() < deadline, "requests never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
        page.load_html("<!doctype html><p>next</p>", &server.url("/next.html"));
        assert_eq!(js::eval(&mut page, "document.body.textContent"), "next");
        // The new document has no fetches of the old one.
        assert_eq!(js::eval(&mut page, "typeof window.log"), "undefined");
        std::thread::sleep(Duration::from_millis(100));
        js::run_clean(&mut page, "window.ok = 1");
    });
}

#[test]
fn window_stop_fails_pending_fetches() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/hang').catch(e => { log.push(e instanceof TypeError); done = true; });
             setTimeout(() => window.stop(), 30);",
        );
        assert_eq!(log, "true");
    });
}

#[test]
fn too_many_fetches_in_flight_are_refused() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        assert_eq!(
            js::eval(
                &mut page,
                "window.n = 0; window.refused = 0;
                 for (var i = 0; i < 10005; i++) {
                   fetch('/hang?' + i).catch(function (e) { if (/too many/.test(e.message)) { refused++; } });
                 }
                 'started'"
            ),
            "started"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while js::eval(&mut page, "String(refused)") != "5" {
            assert!(
                Instant::now() < deadline,
                "refused = {}",
                js::eval(&mut page, "String(refused)")
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        js::run_clean(&mut page, "window.stop()");
    });
}

// ----------------------------------------------------------------------
// Cross-origin responses
// ----------------------------------------------------------------------

/// A second server: another origin than the page's.
fn other_origin() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/secret" => Resp::new(200, "text/plain", "secret").header("X-Secret", "1"),
        "/redirect" => Resp::redirect(302, "/secret"),
        _ => Resp::not_found(),
    })
}

#[test]
fn cross_origin_fetch_without_cors_headers_is_a_network_error() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = other_origin();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "fetch('{}').then(r => {{ log.push('resolved', r.type); done = true; }},
                   e => {{ log.push(e instanceof TypeError, e.message); done = true; }});",
                other.url("/secret")
            ),
        );
        assert_eq!(log, "true|Failed to fetch");
        // The console says why, with the URL and the origin.
        let console = page.console();
        assert!(
            console
                .iter()
                .any(|e| e.level == ferrite_engine::ConsoleLevel::Error
                    && e.message.contains(&other.url("/secret"))
                    && e.message
                        .contains(&server.url("/")[..server.url("/").len() - 1])),
            "{console:?}"
        );
    });
}

#[test]
fn cross_origin_no_cors_fetch_is_opaque() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = other_origin();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "fetch('{}', {{ mode: 'no-cors' }}).then(r => {{
                   log.push(r.type, r.status, r.statusText === '', r.ok, r.url === '', [...r.headers].length, r.headers.get('x-secret'), r.bodyUsed);
                   return r.text(); }})
                 .then(t => {{ log.push(JSON.stringify(t)); done = true; }});",
                other.url("/secret")
            ),
        );
        assert_eq!(log, "opaque|0|true|false|true|0||false|\"\"");
    });
}

#[test]
fn cross_origin_xhr_without_cors_headers_errors() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = other_origin();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "{LOG_EVENTS} xhr.open('GET', '{}'); xhr.send();",
                other.url("/secret")
            ),
        );
        assert_eq!(
            log,
            "readystatechange:1|loadstart:1(0/0,false)|readystatechange:4|error:4(0/0,false)|loadend:4(0/0,false)"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "[xhr.status, xhr.responseText === '', xhr.getAllResponseHeaders() === ''].join()"
            ),
            "0,true,true"
        );
    });
}

/// A server of another origin that allows the origin asking (Fetch §3.3
/// "CORS protocol").
fn cors_server() -> Server {
    Server::start(|req| {
        let origin = req.header("origin").unwrap_or("none").to_owned();
        let preflight = req.method == "OPTIONS";
        let allowed = |resp: Resp| resp.header("Access-Control-Allow-Origin", &origin);
        match req.path.as_str() {
            "/exposed" => allowed(Resp::new(200, "text/plain", "shared"))
                .header("Access-Control-Expose-Headers", "X-Shown")
                .header("X-Shown", "yes")
                .header("X-Hidden", "no"),
            "/star" => Resp::new(200, "text/plain", "star")
                .header("Access-Control-Allow-Origin", "*")
                .header("Access-Control-Allow-Credentials", "true"),
            "/login" => allowed(Resp::new(200, "text/plain", "in"))
                .header("Access-Control-Allow-Credentials", "true")
                .header("Set-Cookie", "session=1; Path=/"),
            "/cookie" => allowed(Resp::new(
                200,
                "text/plain",
                req.header("cookie").unwrap_or("none"),
            ))
            .header("Access-Control-Allow-Credentials", "true"),
            "/api" if preflight => allowed(Resp::new(204, "text/plain", ""))
                .header("Access-Control-Allow-Methods", "PUT")
                .header("Access-Control-Allow-Headers", "content-type, x-token"),
            "/api" => allowed(Resp::new(200, "text/plain", req.body.clone())),
            "/strict" if preflight => allowed(Resp::new(204, "text/plain", "")),
            "/strict" => allowed(Resp::new(200, "text/plain", "unreachable")),
            _ => Resp::not_found(),
        }
    })
}

/// The methods of the requests `server` got for `path`.
fn methods(server: &Server, path: &str) -> Vec<String> {
    let requests = server.requests().into_iter();
    requests
        .filter(|r| r.path == path)
        .map(|r| r.method)
        .collect()
}

#[test]
fn cross_origin_responses_that_allow_the_origin_are_shared() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = cors_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "fetch('{0}').then(async r => {{
                   log.push(r.type, r.status, r.url === '{0}', r.headers.get('x-shown'), String(r.headers.get('x-hidden')), r.headers.get('content-type'), await r.text());
                   var x = new XMLHttpRequest(); x.open('GET', '{0}');
                   x.onload = function () {{
                     log.push(x.responseText, x.getResponseHeader('x-shown'), String(x.getResponseHeader('x-hidden')), x.getAllResponseHeaders().includes('x-hidden'));
                     done = true;
                   }};
                   x.send();
                 }});",
                other.url("/exposed")
            ),
        );
        assert_eq!(
            log,
            "cors|200|true|yes|null|text/plain|shared|shared|yes|null|false"
        );
        // Simple requests need no preflight.
        assert_eq!(methods(&other, "/exposed"), ["GET", "GET"]);
        // A request whose mode is "same-origin" is not sent at all.
        let log = run(
            &mut page,
            &format!(
                "fetch('{}', {{ mode: 'same-origin' }}).catch(e => {{ log.push(e.name); done = true; }});",
                other.url("/star")
            ),
        );
        assert_eq!(log, "TypeError");
        assert_eq!(other.count("/star"), 0);
    });
}

#[test]
fn cross_origin_credentials_need_an_explicit_origin() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = cors_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "(async function () {{
                   var get = (path, credentials) => fetch('{0}' + path, {{ credentials }}).then(r => r.text(), e => e.name);
                   log.push(await get('/star', 'same-origin'), await get('/star', 'include'));
                   log.push(await get('/login', 'omit'), await get('/cookie', 'include'));
                   log.push(await get('/login', 'include'), await get('/cookie', 'include'), await get('/cookie', 'same-origin'));
                   for (let credentials of [true, false]) {{
                     await new Promise(resolve => {{
                       var x = new XMLHttpRequest(); x.open('GET', '{0}/cookie'); x.withCredentials = credentials;
                       x.onloadend = () => {{ log.push(x.responseText); resolve(); }};
                       x.send();
                     }});
                   }}
                   done = true;
                 }})();",
                other.url("")
            ),
        );
        assert_eq!(
            log,
            "star|TypeError|in|none|in|session=1|none|session=1|none"
        );
    });
}

#[test]
fn cross_origin_requests_that_are_not_simple_are_preflighted() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let other = cors_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            &format!(
                "fetch('{}', {{ method: 'PUT', headers: {{ 'X-Token': 't', 'Content-Type': 'application/json' }}, body: '{{}}' }})
                   .then(r => r.text()).then(t => {{ log.push(t); done = true; }});",
                other.url("/api")
            ),
        );
        assert_eq!(log, "{}");
        assert_eq!(methods(&other, "/api"), ["OPTIONS", "PUT"]);
        let preflight = &other.requests()[0];
        assert_eq!(
            preflight.header("access-control-request-method"),
            Some("PUT")
        );
        assert_eq!(
            preflight.header("access-control-request-headers"),
            Some("content-type,x-token")
        );
        assert_eq!(preflight.header("x-token"), None);

        // A preflight that does not allow the method or a header: the
        // request is not sent, and the console says why.
        for init in [
            "{ method: 'PUT' }",
            "{ headers: { 'X-Token': 't' } }",
            "{ method: 'POST', body: '{}', headers: { 'Content-Type': 'application/json' } }",
        ] {
            let log = run(
                &mut page,
                &format!(
                    "fetch('{}', {init}).catch(e => {{ log.push(e.name, e.message); done = true; }});",
                    other.url("/strict")
                ),
            );
            assert_eq!(log, "TypeError|Failed to fetch", "{init}");
        }
        assert_eq!(
            methods(&other, "/strict"),
            ["OPTIONS", "OPTIONS", "OPTIONS"]
        );
        assert!(
            page.console()
                .iter()
                .any(|e| e.message.contains(&other.url("/strict")))
        );

        // A listener on an XHR's upload object forces a preflight.
        let log = run(
            &mut page,
            &format!(
                "var x = new XMLHttpRequest(); x.open('POST', '{}');
                 x.upload.onprogress = () => {{}};
                 x.onloadend = () => {{ log.push(x.status, x.responseText); done = true; }};
                 x.send('body');",
                other.url("/api")
            ),
        );
        assert_eq!(log, "200|body");
        assert_eq!(
            methods(&other, "/api"),
            ["OPTIONS", "PUT", "OPTIONS", "POST"]
        );
    });
}

#[test]
fn redirects_to_another_origin_go_through_the_cors_check() {
    js::on_tab_thread(|| {
        let other = cors_server();
        let (shared, secret) = (other.url("/star"), other.url("/nothing"));
        let server = Server::start(move |req| match req.path.as_str() {
            "/to-shared" => Resp::redirect(302, &shared),
            "/to-secret" => Resp::redirect(302, &secret),
            _ => Resp::not_found(),
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "(async function () {
               var r = await fetch('/to-shared');
               log.push(r.type, r.redirected, await r.text());
               await fetch('/to-secret').then(() => log.push('leak'), e => log.push(e.name));
               r = await fetch('/to-secret', { redirect: 'manual' });
               log.push(r.type, r.status);
               done = true;
             })();",
        );
        assert_eq!(log, "cors|true|star|TypeError|opaqueredirect|0");
    });
}

// ----------------------------------------------------------------------
// Blobs and form data
// ----------------------------------------------------------------------

#[test]
fn bodies_become_blobs_and_form_data() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            // Sends the body back with the content type it came with.
            "/echo" => Resp::new(
                200,
                req.header("content-type").unwrap_or("text/plain"),
                req.body.clone(),
            ),
            _ => Resp::not_found(),
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "(async function () {
               var post = body => fetch('/echo', { method: 'POST', body });
               var b = await (await post(new Blob(['ab', 'c'], { type: 'text/x-y' }))).blob();
               log.push(b instanceof Blob, b.type, b.size, await b.text());
               var fd = new FormData(); fd.append('a', '1'); fd.append('f', new Blob(['data'], { type: 'image/png' }), 'n.png');
               var got = await (await post(fd)).formData();
               log.push(got.get('a'), got.get('f').name, got.get('f').type, await got.get('f').text());
               got = await (await post(new URLSearchParams('x=1&x=2'))).formData();
               log.push(got.getAll('x').join());
               await (await post('plain')).formData().catch(e => log.push(e.name));
               got = await new Request('/', { method: 'POST', body: fd }).formData();
               log.push([...got.keys()].join());
               b = await new Response(null).blob();
               log.push(b.size, b.type === '');
               await new Promise(resolve => {
                 var x = new XMLHttpRequest(); x.open('POST', '/echo'); x.responseType = 'blob';
                 x.onload = async () => {
                   log.push(x.response.type, x.response.size, x.response === x.response);
                   resolve();
                 };
                 x.send(new Blob(['xyz'], { type: 'a/b' }));
               });
               done = true;
             })();",
        );
        assert_eq!(
            log,
            "true|text/x-y|3|abc|1|n.png|image/png|data|1,2|TypeError|a,f|0|true|a/b|3|true"
        );
    });
}

// ----- review fixes -----

/// network-1: a huge header list is a `TypeError`, never a panic, and it
/// does not hang a fetch.
#[test]
fn huge_header_lists_are_a_type_error_not_a_panic() {
    js::on_tab_thread(|| {
        let server = echo_server();
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var o = {}; for (var i = 0; i < 25000; i++) o['x' + i] = '1';
             var p = [];
             try { new Response('x', { headers: o }); log.push('response-ok'); }
             catch (e) { log.push('response', e instanceof TypeError); }
             try { new Headers(o); log.push('headers-ok'); }
             catch (e) { log.push('headers', e instanceof TypeError); }
             var x = new XMLHttpRequest(); x.open('GET', '/text');
             try { for (var i = 0; i < 25000; i++) x.setRequestHeader('x' + i, '1'); log.push('xhr-ok'); }
             catch (e) { log.push('xhr', e instanceof TypeError); }
             fetch('/text', { method: 'POST', body: 'b', headers: o })
               .then(() => log.push('fetch-ok'), e => log.push('fetch', e instanceof TypeError))
               .then(() => { done = true; });",
        );
        assert_eq!(log, "response|true|headers|true|xhr|true|fetch|true");
    });
}

/// network-1: a list just under the cap still goes out, and the network
/// layer adds its own headers to it without trouble.
#[test]
fn a_large_but_allowed_header_list_is_sent() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var o = {}; for (var i = 0; i < 2000; i++) o['x' + i] = '1';
             fetch('/many', { headers: o })
               .then(r => r.text()).then(t => { log.push(t); done = true; },
                                         e => { log.push('error', String(e)); done = true; });",
        );
        assert_eq!(log, "ok");
        let requests = server.requests();
        let req = requests.iter().find(|r| r.path == "/many").unwrap();
        assert_eq!(req.header("x1999"), Some("1"));
    });
}

/// network-8: same-origin GETs from fetch() and XHR carry no `Origin`; a
/// same-origin POST does, even under `no-referrer`.
#[test]
fn same_origin_gets_have_no_origin_header() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/api').then(r => r.text()).then(() => {
               var x = new XMLHttpRequest();
               x.onloadend = () => {
                 fetch('/p', { method: 'POST', body: 'x', referrerPolicy: 'no-referrer' })
                   .then(r => r.text()).then(() => { done = true; });
               };
               x.open('GET', '/api2'); x.send(); });",
        );
        assert_eq!(log, "");
        let requests = server.requests();
        let find = |p: &str| requests.iter().find(|r| r.path == p).unwrap();
        assert_eq!(find("/api").header("origin"), None);
        assert_eq!(find("/api2").header("origin"), None);
        assert_eq!(
            find("/p").header("origin"),
            Some(server.url("").trim_end_matches('/'))
        );
    });
}

/// network-9: a redirect response whose Location cannot be parsed is an
/// opaque redirect in manual mode.
#[test]
fn manual_redirect_with_an_unparsable_location_resolves() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            "/bad" => Resp::redirect(302, "http://[::bad/"),
            _ => Resp::not_found(),
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/bad', { redirect: 'manual' }).then(r => { log.push(r.type + r.status); done = true; },
               e => { log.push('error'); done = true; });",
        );
        assert_eq!(log, "opaqueredirect0");
    });
}

fn xhr_page_on_slow_server(pause: Duration) -> HeadlessPage {
    let (addr, _) = slow_body_server(pause);
    let mut page = HeadlessPage::new(
        Arc::new(AhemFont),
        Some(common::net()),
        Size::new(800.0, 600.0),
    );
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page.load_html("<!doctype html>", &format!("http://{addr}/page.html"));
    page
}

/// network-3: `readystatechange` fires again in the LOADING state with
/// every (throttled) chunk, so streaming transports see them all.
#[test]
fn xhr_readystatechange_fires_with_every_chunk() {
    js::on_tab_thread(|| {
        let mut page = xhr_page_on_slow_server(Duration::from_millis(300));
        let log = run(
            &mut page,
            &format!(
                "{LOG_EVENTS}
                 xhr.addEventListener('readystatechange', function () {{ if (xhr.readyState === 3) {{ log.push('partial=' + xhr.responseText); }} }});
                 xhr.open('GET', '/slow'); xhr.send();"
            ),
        );
        let events: Vec<&str> = log.split('|').collect();
        let first = events.iter().position(|e| *e == "partial=01234").unwrap();
        let second = events
            .iter()
            .position(|e| *e == "partial=0123456789")
            .unwrap_or_else(|| panic!("{log}"));
        let done = events
            .iter()
            .position(|e| *e == "readystatechange:4")
            .unwrap();
        assert!(first < second && second < done, "{log}");
    });
}

/// network-2: a request started by the final `progress` handler is not
/// orphaned by the old request finishing.
#[test]
fn a_request_started_in_the_final_progress_event_completes() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            "/empty" => Resp::new(200, "text/plain", ""),
            "/text" => Resp::new(200, "text/plain", "hello"),
            _ => Resp::not_found(),
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             x.onprogress = () => { x.onprogress = null; x.open('GET', '/text'); x.send(); };
             x.onloadend = () => { log.push(x.status + ':' + x.responseText); if (x.responseText === 'hello') done = true; };
             x.open('GET', '/empty'); x.send();",
        );
        assert!(log.ends_with("200:hello"), "{log}");
        // The second request's in-flight entry was released.
        assert_eq!(js::eval(&mut page, "typeof x.responseText"), "string");
    });
}

/// network-2: `abort()` in the final `progress` handler ends the request
/// without `load`.
#[test]
fn aborting_in_the_final_progress_event_stops_the_request() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", ""));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             ['progress', 'load', 'abort', 'loadend'].forEach(t => x.addEventListener(t, () => {
               log.push(t + ':' + x.readyState);
               if (t === 'progress') x.abort();
               if (t === 'loadend') setTimeout(() => { log.push('end:' + x.readyState); done = true; }, 50);
             }));
             x.open('GET', '/'); x.send();",
        );
        assert_eq!(
            log, "progress:2|abort:4|loadend:4|end:0",
            "no `load` after abort, and the state ends at UNSENT"
        );
    });
}

/// network-5: `abort()` in the `loadstart` handler stops the request before
/// it is sent.
#[test]
fn abort_in_loadstart_keeps_the_request_from_the_server() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        run(
            &mut page,
            "var x = new XMLHttpRequest();
             x.onloadstart = () => { var t = performance.now(); while (performance.now() - t < 300); x.abort(); };
             x.open('POST', '/buy'); x.send('1');
             setTimeout(() => { done = true; }, 500);",
        );
        assert_eq!(server.count("/buy"), 0);
    });
}

/// network-6: a `send()` argument whose conversion re-enters the XHR.
#[test]
fn send_converts_its_argument_before_it_looks_at_the_state() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::new(200, "text/plain", "ok"));
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             x.open('POST', '/a');
             try { x.send({ toString() { x.send('inner'); return 'outer'; } }); log.push('no-throw'); }
             catch (e) { log.push(e.name); }
             var y = new XMLHttpRequest();
             y.open('POST', '/a');
             y.send({ toString() { y.open('GET', '/b'); return 'body'; } });
             y.onloadend = () => { done = true; };",
        );
        assert_eq!(log, "InvalidStateError");
        let requests = server.requests();
        let a: Vec<_> = requests.iter().filter(|r| r.path == "/a").collect();
        assert_eq!(a.len(), 1, "{requests:?}");
        assert_eq!(a[0].body, b"inner");
        let b = requests.iter().find(|r| r.path == "/b").unwrap();
        assert_eq!(b.method, "GET");
        assert!(b.body.is_empty());
    });
}

/// network-7: `timeout` set after `send()` applies, measured from the
/// start of the request, and clearing it disarms the timer.
#[test]
fn xhr_timeout_set_after_send_applies() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        page.enable_virtual_time();
        js::run_clean(
            &mut page,
            &format!(
                "window.log = []; {LOG_EVENTS}
                 xhr.open('GET', '/hang'); xhr.send(); xhr.timeout = 500;"
            ),
        );
        page.advance_time(Duration::from_millis(499));
        assert!(!js::eval(&mut page, "log.join('|')").contains("timeout"));
        page.advance_time(Duration::from_millis(2));
        assert!(
            js::eval(&mut page, "log.join('|')")
                .ends_with("timeout:4(0/0,false)|loadend:4(0/0,false)")
        );

        // Cleared after send(): no timeout.
        js::run_clean(
            &mut page,
            &format!(
                "window.log = []; {LOG_EVENTS}
                 xhr.timeout = 500; xhr.open('GET', '/hang'); xhr.send(); xhr.timeout = 0;"
            ),
        );
        page.advance_time(Duration::from_millis(1000));
        assert!(!js::eval(&mut page, "log.join('|')").contains("timeout"));

        // Measured from the start of the request, not from the assignment.
        js::run_clean(
            &mut page,
            &format!(
                "window.log = []; {LOG_EVENTS}
                 xhr.open('GET', '/hang'); xhr.send();
                 setTimeout(function () {{ xhr.timeout = 200; }}, 300);"
            ),
        );
        page.advance_time(Duration::from_millis(290));
        assert!(!js::eval(&mut page, "log.join('|')").contains("timeout"));
        page.advance_time(Duration::from_millis(30));
        assert!(js::eval(&mut page, "log.join('|')").contains("timeout:4"));
    });
}

/// A server that notes when a request has fully arrived, waits, then
/// reports whether the client had closed the connection by then.
fn watching_server(
    wait: Duration,
) -> (
    std::net::SocketAddr,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicI32>,
) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let got = Arc::new(AtomicBool::new(false));
    // 0: not checked yet, 1: the client was still connected, 2: gone.
    let state = Arc::new(AtomicI32::new(0));
    let (got2, state2) = (got.clone(), state.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (got, state) = (got2.clone(), state2.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Page loads ask for a favicon: answer those at once. The
                // request that counts is complete once its 3-byte body
                // arrived.
                while !buf.ends_with(b"bye") {
                    if buf.starts_with(b"GET") && buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                got.store(true, Ordering::SeqCst);
                std::thread::sleep(wait);
                stream.set_nonblocking(true).unwrap();
                let verdict = match stream.read(&mut chunk) {
                    Ok(0) => 2,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 1,
                    _ => 2,
                };
                state.store(verdict, Ordering::SeqCst);
                stream.set_nonblocking(false).unwrap();
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    (addr, got, state)
}

fn leave_page_with_fetch(options: &'static str) -> i32 {
    use std::sync::atomic::Ordering;
    let (addr, got, state) = watching_server(Duration::from_millis(500));
    let seen = state.clone();
    js::on_tab_thread(move || {
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_html(
            "<!doctype html><p>x</p>",
            &format!("http://{addr}/page.html"),
        );
        js::run_clean(
            &mut page,
            &format!(
                "fetch('/log', {{ method: 'POST', body: 'bye', {options} }}).catch(() => {{}});"
            ),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !got.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the request never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        page.load_html(
            "<!doctype html><p>next</p>",
            &format!("http://{addr}/next.html"),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the server never looked");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The new document still works.
        js::run_clean(&mut page, "window.ok = 1");
    });
    seen.load(Ordering::SeqCst)
}

/// network-4: a fetch that is not `keepalive` is cancelled when the
/// document goes away (the control for the next test).
#[test]
fn a_plain_fetch_is_cancelled_by_navigation() {
    assert_eq!(leave_page_with_fetch(""), 2);
}

/// network-4: a `keepalive` fetch is not.
#[test]
fn a_keepalive_fetch_outlives_its_document() {
    assert_eq!(leave_page_with_fetch("keepalive: true"), 1);
}

/// network-4: `window.stop()` does not cancel a keepalive fetch either, and
/// its response still arrives while the document lives.
#[test]
fn stop_leaves_keepalive_fetches_alone() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| {
            Resp::new(200, "text/plain", "late").delay(Duration::from_millis(150))
        });
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "fetch('/k', { keepalive: true }).then(r => r.text()).then(t => { log.push(t); done = true; });
             setTimeout(() => window.stop(), 30);",
        );
        assert_eq!(log, "late");
    });
}

/// network-4: the keepalive request bodies of a document in flight are
/// limited to 64 KiB (Fetch §4.6 step 8.10).
#[test]
fn keepalive_request_bodies_are_limited_to_64_kib() {
    js::on_tab_thread(|| {
        let server = Server::start(|_| Resp::hang());
        let mut page = page_on(&server);
        let log = run(
            &mut page,
            "var big = 'a'.repeat(40000);
             var c = new AbortController();
             var fail = (n) => (e) => log.push(n + ':' + (e instanceof TypeError));
             fetch('/1', { method: 'POST', body: big, keepalive: true, signal: c.signal }).catch(() => {});
             fetch('/2', { method: 'POST', body: big, keepalive: true }).catch(fail('second'));
             fetch('/3', { method: 'POST', body: 'a'.repeat(70000), keepalive: true }).catch(fail('huge'));
             fetch('/4', { method: 'POST', body: 'a'.repeat(20000), keepalive: true }).catch(fail('small'));
             setTimeout(() => {
               c.abort();
               fetch('/5', { method: 'POST', body: big, keepalive: true }).catch(fail('after-abort'));
               fetch('/6', { method: 'POST', body: big }).catch(fail('not-keepalive'));
               setTimeout(() => { log.push('end'); done = true; }, 100);
             }, 100);",
        );
        assert_eq!(log, "second:true|huge:true|end");
    });
}

/// network-2 (the same pattern elsewhere in xhr.rs): a handler that ends
/// or replaces the request stops the events that were still to come for
/// the old one.
#[test]
fn handlers_that_replace_the_request_stop_the_old_requests_events() {
    js::on_tab_thread(|| {
        let server = Server::start(|req| match req.path.as_str() {
            "/text" => Resp::new(200, "text/plain", "hello"),
            _ => Resp::new(200, "text/plain", "post"),
        });
        let mut page = page_on(&server);

        // An upload handler that aborts: no more upload events, and the
        // old request's own `load` never fires.
        let log = run(
            &mut page,
            "var x = new XMLHttpRequest();
             ['abort', 'load', 'loadend'].forEach(t => x.addEventListener(t, () => log.push(t + ':' + x.readyState)));
             x.upload.onprogress = () => { log.push('upload-progress'); x.abort(); };
             x.upload.onload = () => log.push('upload-load');
             x.upload.onloadend = () => log.push('upload-loadend');
             x.open('POST', '/p'); x.send('body');
             setTimeout(() => { done = true; }, 200);",
        );
        assert_eq!(log, "upload-progress|abort:4|loadend:4");

        // `readystatechange` at DONE reopens and resends: only the new
        // request's `load` and `loadend` follow.
        let log = run(
            &mut page,
            "var y = new XMLHttpRequest(); var again = true;
             ['load', 'loadend'].forEach(t => y.addEventListener(t, () => log.push(t + ':' + y.responseText)));
             y.onreadystatechange = () => {
               if (y.readyState === 4 && again) { again = false; y.open('GET', '/text'); y.send(); }
             };
             y.open('GET', '/p'); y.send();
             setTimeout(() => { done = true; }, 400);",
        );
        assert_eq!(log, "load:hello|loadend:hello");

        // An upload `error` handler that resends: the old request's `error`
        // and `loadend` do not reach the new one.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let log = run(
            &mut page,
            &format!(
                "var z = new XMLHttpRequest();
                 ['error', 'load', 'loadend'].forEach(t => z.addEventListener(t, () => log.push(t + ':' + z.readyState)));
                 z.upload.onerror = () => {{ z.upload.onerror = null; z.open('GET', '/text'); z.send(); }};
                 z.open('POST', 'http://{closed}/x'); z.send('body');
                 setTimeout(() => {{ done = true; }}, 400);"
            ),
        );
        assert_eq!(log, "load:4|loadend:4");
    });
}

/// network-4: the finding's own scenario, a keepalive fetch started in
/// `pagehide`.
#[test]
fn a_keepalive_fetch_started_in_pagehide_reaches_the_server() {
    use std::sync::atomic::Ordering;
    let (addr, got, _) = watching_server(Duration::from_millis(100));
    js::on_tab_thread(move || {
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_html(
            "<!doctype html><p>x</p>",
            &format!("http://{addr}/page.html"),
        );
        js::run_clean(
            &mut page,
            "addEventListener('pagehide', () => { fetch('/log', { method: 'POST', body: 'bye', keepalive: true }).catch(() => {}); });",
        );
        page.load_html(
            "<!doctype html><p>next</p>",
            &format!("http://{addr}/next.html"),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !got.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the beacon never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}
