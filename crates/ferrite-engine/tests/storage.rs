//! Web Storage (HTML §12.2): `localStorage`, `sessionStorage`, `Storage`,
//! `StorageEvent`, and `storage` events between tabs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;

use common::{FakeSink, Resp, Server, config, net};
use ferrite_engine::{
    EngineCommand, EngineEvent, HeadlessPage, TabHandle, TabId, WebStorage, spawn_tab,
};
use ferrite_script::BoaEngine;

fn page() -> HeadlessPage {
    js::page("<!doctype html><p id=p>x</p>")
}

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

/// Run `body` as a function body; `fails(f)` returns the `DOMException`
/// name and code of what `f` throws, `js:Name` for another error, or
/// `none`.
fn run(page: &mut HeadlessPage, body: &str) -> String {
    let source = format!(
        "(() => {{ \
         const fails = (f) => {{ try {{ f(); return 'none'; }} catch (e) {{ \
             return e instanceof DOMException ? e.name + ':' + e.code : 'js:' + e.name; }} }}; \
         {body} }})()"
    );
    eval(page, &source)
}

/// A scripted page whose `localStorage` is `storage`.
fn page_with(storage: &Arc<WebStorage>) -> HeadlessPage {
    let mut page = js::scripted_page();
    page.set_web_storage(storage.clone());
    page
}

// ----------------------------------------------------------------------
// The Storage interface
// ----------------------------------------------------------------------

#[test]
fn storage_methods_and_length() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 const r = [localStorage.length, localStorage.getItem('a'), localStorage.key(0)]; \
                 localStorage.setItem('a', '1'); localStorage.setItem('b', 2); \
                 localStorage.setItem(3, undefined); localStorage.setItem('b', 'two'); \
                 r.push(localStorage.length, localStorage.getItem('a'), localStorage.getItem('b'), \
                 localStorage.getItem(3), localStorage.getItem('missing'), \
                 localStorage.key(0), localStorage.key(1), localStorage.key(2), localStorage.key(3), \
                 localStorage.key(-1), localStorage.key('1'), localStorage.key(4294967297)); \
                 localStorage.removeItem('a'); localStorage.removeItem('absent'); \
                 r.push(localStorage.length, localStorage.key(0)); \
                 localStorage.clear(); r.push(localStorage.length, localStorage.key(0)); \
                 return r.join('|')"
            ),
            // key(4294967297) wraps to key(1).
            "0|||3|1|two|undefined||a|b|3|||b|b|2|b|0|"
        );
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); localStorage.setItem('x', 'a'); \
                 localStorage.setItem('y', 'b'); localStorage.setItem('x', 'c'); \
                 return [localStorage.key(0), localStorage.key(1), localStorage.getItem('x')].join()"
            ),
            // Replacing a value keeps the key's position.
            "x,y,c"
        );
        // Method arguments: required, converted in order, to strings.
        assert_eq!(
            run(
                &mut p,
                "const o = { toString() { return 'obj'; } }; localStorage.clear(); \
                 localStorage.setItem(o, o); \
                 return [localStorage.getItem('obj'), fails(() => localStorage.getItem()), \
                 fails(() => localStorage.setItem('only')), fails(() => localStorage.removeItem()), \
                 fails(() => localStorage.key()), \
                 fails(() => localStorage.setItem(Symbol('s'), 'v')), \
                 fails(() => localStorage.getItem({ toString() { throw new RangeError('x'); } })), \
                 localStorage.length].join()"
            ),
            "obj,js:TypeError,js:TypeError,js:TypeError,js:TypeError,js:TypeError,js:RangeError,1"
        );
    });
}

#[test]
fn storage_is_the_same_object_and_has_no_constructor() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const d = Object.getOwnPropertyDescriptor(window, 'localStorage'); \
                 return [localStorage === localStorage, window.localStorage === localStorage, \
                 sessionStorage === sessionStorage, localStorage !== sessionStorage, \
                 localStorage instanceof Storage, sessionStorage instanceof Storage, \
                 Object.prototype.toString.call(localStorage), \
                 typeof d.get, d.set === undefined, d.enumerable, d.configurable, \
                 Object.getPrototypeOf(localStorage) === Storage.prototype, \
                 fails(() => new Storage()), fails(() => Storage()), \
                 Object.getOwnPropertyNames(Storage.prototype).sort().join(), \
                 Storage.prototype.constructor === Storage].join('|')"
            ),
            "true|true|true|true|true|true|[object Storage]|function|true|true|true|true|\
             js:TypeError|js:TypeError|clear,constructor,getItem,key,length,removeItem,setItem|true"
        );
        // Brand checks.
        assert_eq!(
            run(
                &mut p,
                "const s = Storage.prototype; \
                 return [fails(() => s.getItem.call({}, 'a')), fails(() => s.setItem.call(null, 'a', 'b')), \
                 fails(() => s.clear.call(document)), \
                 fails(() => Object.getOwnPropertyDescriptor(s, 'length').get.call({})), \
                 s.getItem.call(sessionStorage, 'nope'), s.getItem.length, s.setItem.length, \
                 s.key.length, s.clear.length].join()"
            ),
            "js:TypeError,js:TypeError,js:TypeError,js:TypeError,,1,2,1,0"
        );
        // The accessors are brand checked against the window.
        assert_eq!(
            run(
                &mut p,
                "const get = Object.getOwnPropertyDescriptor(window, 'localStorage').get; \
                 return [fails(() => get.call({})), get.call(window) === localStorage].join()"
            ),
            "js:TypeError,true"
        );
    });
}

#[test]
fn named_properties_read_write_and_delete_storage_entries() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 localStorage.foo = 1; localStorage['a b'] = 'two words'; localStorage[7] = { x: 1 }; \
                 const d = Object.getOwnPropertyDescriptor(localStorage, 'foo'); \
                 return [localStorage.getItem('foo'), localStorage.foo, localStorage['a b'], \
                 localStorage.getItem('7'), localStorage[7], localStorage.length, \
                 'foo' in localStorage, 'nope' in localStorage, localStorage.nope, \
                 localStorage.hasOwnProperty('foo'), \
                 JSON.stringify(d), Object.keys(localStorage).join(), \
                 JSON.stringify(localStorage), \
                 delete localStorage.foo, localStorage.getItem('foo'), localStorage.length, \
                 delete localStorage.nope, delete localStorage[7], localStorage.length].join('|')"
            ),
            "1|1|two words|[object Object]|[object Object]|3|true|false||true|\
             {\"value\":\"1\",\"writable\":true,\"enumerable\":true,\"configurable\":true}|\
             foo,a b,7|{\"foo\":\"1\",\"a b\":\"two words\",\"7\":\"[object Object]\"}|\
             true||2|true|true|1"
        );
        // Enumeration and Object.entries see the stored keys, in storage order.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); localStorage.b = '1'; localStorage.a = '2'; localStorage.c = '3'; \
                 const forIn = []; for (const k in localStorage) forIn.push(k); \
                 return [forIn.filter((k) => ['a','b','c'].includes(k)).join(), \
                 Object.entries(localStorage).join(';'), \
                 Reflect.ownKeys(localStorage).join(), \
                 Object.getOwnPropertyNames(localStorage).join()].join('|')"
            ),
            "b,a,c|b,1;a,2;c,3|b,a,c|b,a,c"
        );
        // Values are always strings, even when assigned as other types.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); localStorage.n = null; localStorage.u = undefined; \
                 localStorage.t = true; localStorage.num = 1.5; \
                 return [typeof localStorage.n, localStorage.n, localStorage.u, localStorage.t, localStorage.num].join()"
            ),
            "string,null,undefined,true,1.5"
        );
        // defineProperty creates entries too, as the named setter does.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 Object.defineProperty(localStorage, 'dp', { value: 'v', writable: true, enumerable: true, configurable: true }); \
                 return [localStorage.getItem('dp'), \
                 fails(() => Object.defineProperty(localStorage, 'acc', { get() { return 1; } })), \
                 Reflect.defineProperty(localStorage, 'acc', { get() { return 1; } }), \
                 localStorage.getItem('acc')].join()"
            ),
            "v,js:TypeError,false,"
        );
    });
}

#[test]
fn methods_shadow_stored_keys_but_assignment_stores_them() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 localStorage.setItem('getItem', 'stored'); localStorage.setItem('length', 'L'); \
                 localStorage.setItem('constructor', 'C'); localStorage.setItem('toString', 'T'); \
                 return [typeof localStorage.getItem, localStorage.getItem('getItem'), \
                 localStorage.length, typeof localStorage.constructor, typeof localStorage.toString, \
                 localStorage.getItem('length'), \
                 Object.keys(localStorage).join(), \
                 Object.getOwnPropertyDescriptor(localStorage, 'getItem'), \
                 'getItem' in localStorage, localStorage.hasOwnProperty('getItem')].join('|')"
            ),
            // The stored names are shadowed by the prototype chain, so they are
            // not visible as own properties (WebIDL §3.9 "named property visibility").
            "function|stored|4|function|function|L|||true|false"
        );
        // Assigning to a method's name stores a key and leaves the method alone.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 localStorage.setItem = 5; localStorage.key = 'k'; localStorage.length = 9; \
                 const out = [typeof localStorage.setItem, localStorage.getItem('setItem'), \
                 localStorage.getItem('key'), localStorage.getItem('length'), localStorage.length]; \
                 out.push(delete localStorage.setItem); \
                 out.push(typeof localStorage.setItem, localStorage.getItem('setItem'), localStorage.length); \
                 localStorage.removeItem('setItem'); \
                 out.push(localStorage.getItem('setItem'), localStorage.length); \
                 return out.join('|')"
            ),
            // `delete` leaves a shadowed entry alone; `removeItem` removes it.
            "function|5|k|9|3|true|function|5|3||2"
        );
        // Names that are not on the prototype chain read as the stored value.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); localStorage.setItem('then', 'x'); \
                 return [localStorage.then, 'then' in localStorage, localStorage.hasOwnProperty('then')].join()"
            ),
            "x,true,true"
        );
    });
}

#[test]
fn a_full_area_throws_quota_exceeded_and_changes_nothing() {
    js::on_tab_thread(|| {
        let mut p = page();
        // 5 Mi code units hold exactly one 1-unit key with a value of 5 Mi - 1 units.
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 const big = 'x'.repeat(5 * 1024 * 1024 - 1); \
                 localStorage.setItem('k', big); \
                 const r = [localStorage.getItem('k').length, \
                 fails(() => localStorage.setItem('j', '')), \
                 fails(() => { localStorage.j = 'y'; }), \
                 localStorage.getItem('j'), localStorage.length]; \
                 localStorage.setItem('k', 'small'); localStorage.setItem('j', 'y'); \
                 r.push(localStorage.getItem('k'), localStorage.getItem('j')); \
                 r.push(fails(() => localStorage.setItem('k', 'z'.repeat(5 * 1024 * 1024 + 1))), \
                 localStorage.getItem('k')); \
                 localStorage.clear(); \
                 localStorage.setItem('e', '\\u{1F600}'.repeat(5 * 1024 * 1024 / 2 - 1)); \
                 r.push(fails(() => localStorage.setItem('f', '\\u{1F600}')), localStorage.length); \
                 localStorage.clear(); \
                 return r.join('|')"
            ),
            "5242879|QuotaExceededError:22|QuotaExceededError:22||1|small|y|QuotaExceededError:22|small|QuotaExceededError:22|1"
        );
        // sessionStorage has the same quota, per origin.
        assert_eq!(
            run(
                &mut p,
                "sessionStorage.clear(); \
                 const r = [fails(() => sessionStorage.setItem('k', 'x'.repeat(5 * 1024 * 1024))), \
                 sessionStorage.length]; \
                 localStorage.clear(); return r.join()"
            ),
            "QuotaExceededError:22,0"
        );
    });
}

// ----------------------------------------------------------------------
// Opaque origins
// ----------------------------------------------------------------------

#[test]
fn opaque_origins_have_no_storage() {
    js::on_tab_thread(|| {
        for url in [
            "about:blank",
            "data:text/html,<p>x",
            "file:///tmp/storage-test.html",
        ] {
            let mut p = js::scripted_page();
            p.load_html("<!doctype html><p>x</p>", url);
            assert_eq!(
                run(
                    &mut p,
                    "return [fails(() => localStorage), fails(() => sessionStorage), \
                     fails(() => window.localStorage), fails(() => typeof localStorage), \
                     'localStorage' in window, typeof Storage, \
                     typeof Object.getOwnPropertyDescriptor(window, 'localStorage').get].join()"
                ),
                "SecurityError:18,SecurityError:18,SecurityError:18,SecurityError:18,true,function,function",
                "url {url}"
            );
        }
    });
}

#[test]
fn about_blank_inside_a_page_keeps_working_after_a_secure_document() {
    js::on_tab_thread(|| {
        // One engine, several documents: storage follows each document's origin.
        let mut p = js::scripted_page();
        p.load_html("<p>1</p>", "https://one.test/");
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); localStorage.a = 'one'; return localStorage.a"
            ),
            "one"
        );
        p.load_html("<p>2</p>", "about:blank");
        assert_eq!(
            run(&mut p, "return fails(() => localStorage)"),
            "SecurityError:18"
        );
        p.load_html("<p>3</p>", "https://two.test/");
        assert_eq!(
            run(
                &mut p,
                "return [localStorage.getItem('a'), localStorage.length].join()"
            ),
            ",0"
        );
        p.load_html("<p>4</p>", "https://one.test/other/page.html");
        assert_eq!(run(&mut p, "return localStorage.getItem('a')"), "one");
        // Origins include scheme and port.
        p.load_html("<p>5</p>", "http://one.test/");
        assert_eq!(run(&mut p, "return [localStorage.getItem('a')].join()"), "");
        p.load_html("<p>6</p>", "https://one.test:8443/");
        assert_eq!(run(&mut p, "return [localStorage.getItem('a')].join()"), "");
        p.load_html("<p>7</p>", "https://one.test/");
        assert_eq!(
            run(
                &mut p,
                "const v = localStorage.a; localStorage.clear(); return v"
            ),
            "one"
        );
    });
}

// ----------------------------------------------------------------------
// sessionStorage and localStorage persistence
// ----------------------------------------------------------------------

#[test]
fn session_storage_belongs_to_the_tab_and_origin() {
    js::on_tab_thread(|| {
        let mut p = js::scripted_page();
        p.load_html("<p>1</p>", "https://one.test/a");
        assert_eq!(
            run(
                &mut p,
                "sessionStorage.setItem('k', 'v1'); localStorage.setItem('l', 'local'); \
                 return [sessionStorage.getItem('l'), localStorage.getItem('k'), sessionStorage.length].join()"
            ),
            ",,1"
        );
        // A navigation in the tab (same or other origin) keeps the areas.
        p.load_html("<p>2</p>", "https://one.test/b?x=1#frag");
        assert_eq!(run(&mut p, "return sessionStorage.getItem('k')"), "v1");
        p.load_html("<p>3</p>", "https://two.test/");
        assert_eq!(
            run(
                &mut p,
                "const r = sessionStorage.length; sessionStorage.setItem('k', 'v2'); return r"
            ),
            "0"
        );
        p.load_html("<p>4</p>", "https://one.test/");
        assert_eq!(
            run(
                &mut p,
                "const r = sessionStorage.getItem('k'); sessionStorage.clear(); localStorage.clear(); return r"
            ),
            "v1"
        );
        // The same session storage of one tab is not another tab's.
        let mut other = js::scripted_page();
        other.load_html("<p>5</p>", "https://two.test/");
        assert_eq!(run(&mut other, "return sessionStorage.length"), "0");
    });
}

#[test]
fn local_storage_is_shared_by_pages_with_one_store() {
    js::on_tab_thread(|| {
        let storage = WebStorage::in_memory();
        let mut first = page_with(&storage);
        first.load_html("<p>1</p>", js::URL);
        assert_eq!(
            run(
                &mut first,
                "localStorage.setItem('shared', 'yes'); return localStorage.length"
            ),
            "1"
        );
        let mut second = page_with(&storage);
        second.load_html("<p>2</p>", js::URL);
        assert_eq!(
            run(
                &mut second,
                "return [localStorage.getItem('shared'), sessionStorage.length].join()"
            ),
            "yes,0"
        );
        // Without a shared store, pages do not see each other's data.
        let mut lonely = page();
        assert_eq!(
            run(
                &mut lonely,
                "return [localStorage.getItem('shared')].join()"
            ),
            ""
        );
    });
}

#[test]
fn local_storage_persists_in_a_database_file() {
    js::on_tab_thread(|| {
        let dir = std::env::temp_dir().join(format!("ferrite-storage-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("local.sqlite");
        {
            let mut p = page_with(&WebStorage::open(&path));
            p.load_html("<p>1</p>", js::URL);
            assert_eq!(
                run(
                    &mut p,
                    "localStorage.a = '1'; localStorage.b = '2'; localStorage.removeItem('a'); return localStorage.length"
                ),
                "1"
            );
        }
        {
            let mut p = page_with(&WebStorage::open(&path));
            p.load_html("<p>2</p>", js::URL);
            assert_eq!(
                run(
                    &mut p,
                    "return [localStorage.length, localStorage.key(0), localStorage.b].join()"
                ),
                "1,b,2"
            );
        }
        // A file that is not a database leaves script with working in-memory storage.
        let broken = dir.join("broken.sqlite");
        std::fs::write(
            &broken,
            b"this is not a database at all, not even close, really not",
        )
        .unwrap();
        let mut p = page_with(&WebStorage::open(&broken));
        p.load_html("<p>3</p>", js::URL);
        assert_eq!(
            run(
                &mut p,
                "localStorage.k = 'v'; return localStorage.k + localStorage.length"
            ),
            "v1"
        );
        let _ = std::fs::remove_dir_all(&dir);
    });
}

// ----------------------------------------------------------------------
// StorageEvent
// ----------------------------------------------------------------------

#[test]
fn storage_event_interface() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const e = new StorageEvent('storage'); \
                 return [e instanceof Event, e instanceof StorageEvent, e.type, e.key, e.oldValue, \
                 e.newValue, JSON.stringify(e.url), e.storageArea, e.bubbles, e.cancelable, e.isTrusted, \
                 Object.prototype.toString.call(e), StorageEvent.length, \
                 Object.getOwnPropertyNames(StorageEvent.prototype).sort().join()].join('|')"
            ),
            "true|true|storage||||\"\"||false|false|false|[object StorageEvent]|1|\
             constructor,initStorageEvent,key,newValue,oldValue,storageArea,url"
        );
        assert_eq!(
            run(
                &mut p,
                "const e = new StorageEvent('storage', { key: 'k', oldValue: 'o', newValue: null, \
                 url: 'https://x.test/', storageArea: localStorage, bubbles: true, cancelable: true }); \
                 const f = new StorageEvent('storage', { key: 5, oldValue: undefined, url: 7, storageArea: sessionStorage }); \
                 return [e.key, e.oldValue, e.newValue, e.url, e.storageArea === localStorage, e.bubbles, \
                 e.cancelable, f.key, f.oldValue, f.url, f.storageArea === sessionStorage].join('|')"
            ),
            "k|o||https://x.test/|true|true|true|5||7|true"
        );
        assert_eq!(
            run(
                &mut p,
                "return [fails(() => new StorageEvent()), fails(() => StorageEvent('x')), \
                 fails(() => new StorageEvent('x', { storageArea: {} })), \
                 fails(() => new StorageEvent('x', { storageArea: 'localStorage' })), \
                 fails(() => new StorageEvent('x', 5)), \
                 fails(() => new StorageEvent('x', { key: { toString() { throw new RangeError('k'); } } }))].join()"
            ),
            "js:TypeError,js:TypeError,js:TypeError,js:TypeError,js:TypeError,js:RangeError"
        );
    });
}

#[test]
fn init_storage_event_and_create_event() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const e = document.createEvent('StorageEvent'); \
                 const before = [e instanceof StorageEvent, JSON.stringify(e.type), String(e.key), \
                 JSON.stringify(e.url), String(e.storageArea)].join(); \
                 e.initStorageEvent('storage', true, true, 'k', 'old', 'new', 'https://u.test/', localStorage); \
                 const after = [e.type, e.bubbles, e.cancelable, e.key, e.oldValue, e.newValue, e.url, \
                 e.storageArea === localStorage].join(); \
                 e.initStorageEvent('again'); \
                 const reset = [e.type, e.bubbles, String(e.key), String(e.oldValue), String(e.newValue), \
                 JSON.stringify(e.url), String(e.storageArea)].join(); \
                 return [before, after, reset, document.createEvent('storageevent') instanceof StorageEvent, \
                 StorageEvent.prototype.initStorageEvent.length, \
                 fails(() => e.initStorageEvent()), fails(() => e.initStorageEvent('x', false, false, null, null, null, '', {})), \
                 fails(() => StorageEvent.prototype.initStorageEvent.call(new Event('x'), 'y'))].join('|')"
            ),
            "true,\"\",null,\"\",null|storage,true,true,k,old,new,https://u.test/,true|\
             again,false,null,null,null,\"\",null|true|1|js:TypeError|js:TypeError|js:TypeError"
        );
        // A storage event can be dispatched like any other.
        assert_eq!(
            run(
                &mut p,
                "const log = []; addEventListener('storage', (e) => log.push(e.key + ':' + e.newValue + ':' + (e.storageArea === localStorage))); \
                 const e = new StorageEvent('storage', { key: 'k', newValue: 'v', storageArea: localStorage }); \
                 const r = dispatchEvent(e); return [r, log.join()].join('|')"
            ),
            "true|k:v:true"
        );
    });
}

// ----------------------------------------------------------------------
// storage events between tabs
// ----------------------------------------------------------------------

fn script_config(storage: &Arc<WebStorage>) -> ferrite_engine::EngineConfig {
    let mut config = config(net());
    config.script = Some(Arc::new(BoaEngine));
    config.storage = storage.clone();
    config
}

fn open_tab(id: u64, storage: &Arc<WebStorage>, sink: &Arc<FakeSink>, url: &str) -> TabHandle {
    spawn_tab(
        TabId(id),
        script_config(storage),
        Some(url.to_string()),
        sink.clone(),
    )
    .unwrap()
}

/// Wait until the tab's latest title is `expected`.
fn wait_title(sink: &Arc<FakeSink>, expected: &str) {
    sink.wait_for(&format!("title {expected:?}"), |events| {
        events
            .iter()
            .rev()
            .find_map(|e| match e {
                EngineEvent::TitleChanged(t) => Some(t.as_str() == expected),
                _ => None,
            })
            .unwrap_or(false)
    });
}

/// A site with a listener page and writer pages. The listener logs every
/// `storage` event in its title and answers by writing the `reply` key.
fn site() -> Server {
    const LISTENER: &str = "var log = []; \
        addEventListener('storage', function (e) { \
          log.push([e.key, e.oldValue, e.newValue, e.url, e.storageArea === localStorage, \
                    e.bubbles, e.cancelable, e.isTrusted, e.target === window].join(',')); \
          document.title = log.join(' | '); \
          if (e.key === 'n') localStorage.setItem('reply', 'got ' + e.newValue); \
        });";
    Server::start(|req| {
        let path = req.path.split('?').next().unwrap_or("");
        let page = match path {
            "/listener" => format!("<title>listening</title><script>{LISTENER}</script>"),
            // Logs the keys of the events it gets, so an own event would show.
            "/writer" => "<title>writer</title><script>\
                var keys = []; \
                addEventListener('storage', function (e) { keys.push(e.key); document.title = 'writer:' + keys.join(); }); \
                localStorage.setItem('n', String(Number(localStorage.getItem('n') || 0) + 1)); \
                sessionStorage.setItem('s', 'session changes are private'); \
                </script>"
                .to_string(),
            "/clearer" => "<title>clearer</title><script>localStorage.clear();</script>".to_string(),
            "/dup" => "<title>dup</title><script>\
                localStorage.setItem('same', '1'); localStorage.setItem('same', '1'); \
                localStorage.removeItem('absent'); \
                sessionStorage.setItem('q', '1'); sessionStorage.clear(); \
                localStorage.setItem('end', '1');</script>"
                .to_string(),
            "/remover" => "<title>remover</title><script>\
                localStorage.removeItem('same'); localStorage.setItem('end', '2');</script>"
                .to_string(),
            "/named" => "<title>named</title><script>\
                localStorage.viaProperty = 'p'; delete localStorage.viaProperty; \
                localStorage.setItem('end', '3');</script>"
                .to_string(),
            _ => return Resp::not_found(),
        };
        Resp::html(&page)
    })
}

#[test]
fn tabs_of_one_origin_exchange_storage_events() {
    let server = site();
    let storage = WebStorage::in_memory();
    let listener_sink = FakeSink::new();
    let _listener = open_tab(1, &storage, &listener_sink, &server.url("/listener"));
    listener_sink.wait_finished();

    // A second tab writes: the listener hears about it, with the writer's URL
    // and its own `localStorage` as the area; the writer never hears about
    // its own change, only about the listener's reply.
    let writer_sink = FakeSink::new();
    let writer = open_tab(2, &storage, &writer_sink, &server.url("/writer"));
    let writer_url = server.url("/writer");
    wait_title(
        &listener_sink,
        &format!("n,,1,{writer_url},true,false,false,true,true"),
    );
    wait_title(&writer_sink, "writer:reply");

    // Another write from the same tab (a reload) is a new event with the old value.
    assert!(writer.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    wait_title(
        &listener_sink,
        &format!(
            "n,,1,{writer_url},true,false,false,true,true | \
             n,1,2,{writer_url},true,false,false,true,true"
        ),
    );
    wait_title(&writer_sink, "writer:reply");
}

#[test]
fn only_real_changes_to_local_storage_are_announced() {
    let server = site();
    let storage = WebStorage::in_memory();
    let listener_sink = FakeSink::new();
    let _listener = open_tab(1, &storage, &listener_sink, &server.url("/listener"));
    listener_sink.wait_finished();
    let writer_sink = FakeSink::new();
    let writer = open_tab(2, &storage, &writer_sink, &server.url("/dup"));
    let url = |path: &str| server.url(path);
    let event = |key: &str, old: &str, new: &str, path: &str| {
        format!("{key},{old},{new},{},true,false,false,true,true", url(path))
    };
    // Setting the same value again, removing a missing key and changing
    // sessionStorage announce nothing.
    let mut expected = vec![
        event("same", "", "1", "/dup"),
        event("end", "", "1", "/dup"),
    ];
    wait_title(&listener_sink, &expected.join(" | "));

    // Removing a key, and the named property setter and deleter.
    assert!(writer.send(EngineCommand::Navigate {
        input: url("/remover")
    }));
    expected.push(event("same", "1", "", "/remover"));
    expected.push(event("end", "1", "2", "/remover"));
    wait_title(&listener_sink, &expected.join(" | "));
    assert!(writer.send(EngineCommand::Navigate {
        input: url("/named")
    }));
    expected.push(event("viaProperty", "", "p", "/named"));
    expected.push(event("viaProperty", "p", "", "/named"));
    expected.push(event("end", "2", "3", "/named"));
    wait_title(&listener_sink, &expected.join(" | "));

    // clear(): key, old and new value are all null.
    assert!(writer.send(EngineCommand::Navigate {
        input: url("/clearer")
    }));
    expected.push(format!(",,,{},true,false,false,true,true", url("/clearer")));
    wait_title(&listener_sink, &expected.join(" | "));
}

#[test]
fn storage_events_stay_within_an_origin() {
    // Two servers are two origins (different ports).
    let one = site();
    let two = site();
    let storage = WebStorage::in_memory();
    let (a_sink, c_sink) = (FakeSink::new(), FakeSink::new());
    let _a = open_tab(1, &storage, &a_sink, &one.url("/listener"));
    let _c = open_tab(2, &storage, &c_sink, &two.url("/listener"));
    a_sink.wait_finished();
    c_sink.wait_finished();

    // A write on origin one reaches the other tab of origin one only.
    let w1 = FakeSink::new();
    let _w1 = open_tab(3, &storage, &w1, &one.url("/writer"));
    let one_url = one.url("/writer");
    wait_title(
        &a_sink,
        &format!("n,,1,{one_url},true,false,false,true,true"),
    );

    // The tab of origin two hears about the next write on origin two and
    // about nothing from origin one before it.
    let w2 = FakeSink::new();
    let _w2 = open_tab(4, &storage, &w2, &two.url("/writer"));
    let two_url = two.url("/writer");
    wait_title(
        &c_sink,
        &format!("n,,1,{two_url},true,false,false,true,true"),
    );
    // The origins' data stay apart.
    assert!(c_sink.titles().iter().all(|t| !t.contains(&one_url)));
    // Each writer hears its origin's reply only: the listener of the other
    // origin answered too, and that answer was announced before this one.
    wait_title(&w1, "writer:reply");
    wait_title(&w2, "writer:reply");
    // A write on origin one after all that: the listener of origin one has
    // logged exactly its two origin-one events, nothing from origin two.
    assert!(_w1.send(EngineCommand::Reload {
        bypass_cache: false
    }));
    wait_title(
        &a_sink,
        &format!(
            "n,,1,{one_url},true,false,false,true,true | n,1,2,{one_url},true,false,false,true,true"
        ),
    );
}

#[test]
fn a_closed_tab_does_not_stop_the_others() {
    let server = site();
    let storage = WebStorage::in_memory();
    let dying = FakeSink::new();
    let handle = open_tab(1, &storage, &dying, &server.url("/listener"));
    dying.wait_finished();
    let listener = FakeSink::new();
    let _listener = open_tab(2, &storage, &listener, &server.url("/listener"));
    listener.wait_finished();
    // The first tab goes away (its thread may or may not have exited when
    // the write below is announced): delivering to it must neither fail nor
    // keep the live tab waiting.
    drop(handle);
    let writer = FakeSink::new();
    let _writer = open_tab(3, &storage, &writer, &server.url("/writer"));
    let url = server.url("/writer");
    wait_title(&listener, &format!("n,,1,{url},true,false,false,true,true"));
}

// ----------------------------------------------------------------------
// Crash recovery
// ----------------------------------------------------------------------

#[test]
fn session_storage_survives_navigation_and_crash_recovery_in_a_tab() {
    ferrite_engine::testing::set_panic_trigger(Some("storage-crash-trigger"));
    let server = Server::start(|req| {
        let path = req.path.split('?').next().unwrap_or("");
        let html = match path {
            "/set" => {
                "<title>set</title><script>sessionStorage.setItem('k', 'kept'); \
                       localStorage.setItem('l', 'also kept');</script>"
            }
            "/read" => {
                "<script>document.title = 'k=' + sessionStorage.getItem('k') + \
                        ' l=' + localStorage.getItem('l') + ' n=' + sessionStorage.length;</script>"
            }
            "/listen" => {
                "<title>listen</title><script>addEventListener('storage', function (e) { \
                          document.title = 'heard ' + e.key + '=' + e.newValue; });</script>"
            }
            "/put" => "<script>localStorage.setItem('after', 'crash');</script>",
            "/storage-crash-trigger" => "<title>doomed</title>",
            _ => return Resp::not_found(),
        };
        Resp::html(html)
    });
    let storage = WebStorage::in_memory();
    let sink = FakeSink::new();
    let tab = open_tab(1, &storage, &sink, &server.url("/set"));
    wait_title(&sink, "set");
    sink.wait_finished();
    // A navigation in the same tab keeps the area.
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/read")
    }));
    wait_title(&sink, "k=kept l=also kept n=1");
    // A crash while loading a page replaces the document with the crash page ...
    sink.clear();
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/storage-crash-trigger")
    }));
    sink.wait_for("the crash", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Crashed { .. }))
    });
    // ... and the tab's sessionStorage is still there afterwards.
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/read?again")
    }));
    wait_title(&sink, "k=kept l=also kept n=1");
    // The recovered tab still takes part in storage events.
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/listen")
    }));
    wait_title(&sink, "listen");
    let other = FakeSink::new();
    let _other = open_tab(2, &storage, &other, &server.url("/put"));
    wait_title(&sink, "heard after=crash");
    ferrite_engine::testing::set_panic_trigger(None);
}

// ----------------------------------------------------------------------
// Re-entrancy
// ----------------------------------------------------------------------

#[test]
fn conversions_may_re_enter_storage() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "localStorage.clear(); \
                 const evil = (extra) => ({ toString() { localStorage.clear(); localStorage.setItem('b', 'x'); \
                   sessionStorage.setItem('s', 'y'); if (extra) extra(); return 'y'; } }); \
                 const r = []; \
                 localStorage.setItem('a', evil()); r.push(Object.keys(localStorage).join('+')); \
                 localStorage.z = evil(); r.push(Object.keys(localStorage).join('+')); \
                 localStorage.setItem(evil(), 'v'); r.push(Object.keys(localStorage).join('+')); \
                 localStorage.removeItem(evil(() => localStorage.removeItem('b'))); \
                 r.push(Object.keys(localStorage).join('+')); \
                 localStorage.getItem(evil()); localStorage.key(evil()); \
                 localStorage.setItem('k', evil(() => localStorage.setItem('k', 'inner'))); \
                 r.push(localStorage.getItem('k'), localStorage.length, sessionStorage.length); \
                 const e = new StorageEvent('storage', { key: evil(), storageArea: localStorage }); \
                 r.push(e.key); \
                 localStorage.clear(); sessionStorage.clear(); \
                 return r.join('|')"
            ),
            // Each argument is converted before the area is touched, so what
            // the conversion did is what the operation then acts on.
            "b+a|b+z|b+y||y|2|1|y"
        );
    });
}
