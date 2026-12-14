//! Event dispatch through nodes, event handler content attributes, the
//! engine's trusted events and error reporting, on a page built directly
//! (the DOM interfaces that would let a test script reach nodes belong to
//! other areas, so the tests expose node wrappers as globals).

use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ferrite_css::Device;
use ferrite_dom::events::EventTarget;
use ferrite_dom::{Atom, NodeId, QualName};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_net::CacheMode;
use ferrite_script::{BoaEngine, Realm, Throw, Value};
use url::Url;

use super::super::wrap::node_object;
use super::{
    EventInit, Flags, KeyboardInit, MouseInit, attribute_changed, clear_transient_activation, fire,
    has_transient_activation, set_root_scroll, take_link_activation,
};
use crate::loader::{Loader, Msg};
use crate::messages::{Modifiers, SecurityState};
use crate::page::{DocKind, Page, PageEnv, PageInit, PageRef};
use crate::script::scheduler::Clock;
use crate::script::{ConsoleLevel, ScriptHost, ScriptRuntime};

const URL: &str = "https://example.test/dir/page.html";

/// Run `body` on a thread with the tab threads' stack (Boa needs it).
fn on_tab_thread(body: impl FnOnce() + Send + 'static) {
    let handle = std::thread::Builder::new()
        .stack_size(crate::TAB_STACK_SIZE)
        .spawn(body);
    match handle.map(|h| h.join()) {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(e) => panic!("cannot spawn the test thread: {e}"),
    }
}

/// A parsed page with its own realm.
struct Harness {
    page: PageRef,
    runtime: ScriptRuntime,
    _loader: Receiver<Msg>,
}

impl Harness {
    fn new(html: &str) -> Self {
        let (tx, rx) = channel();
        let env = PageEnv {
            text: Arc::new(AhemFont),
            loader: Loader::new(None, tx),
        };
        let doc =
            ferrite_html::parse_document(html, &ferrite_html::ParseOptions { scripting: true });
        let init = PageInit {
            doc,
            url: Url::parse(URL).expect("test URL"),
            kind: DocKind::Html,
            security: SecurityState::Insecure,
            title_override: None,
            referrer_policy: None,
            prefetched: None,
            cache_mode: CacheMode::Default,
            device: Device {
                viewport: Size::new(800.0, 600.0),
                ..Device::default()
            },
            encoding: encoding_rs::UTF_8,
            scripting: true,
            parser: None,
        };
        let page = PageRef::new(Page::new(init, env));
        let runtime = ScriptRuntime::new(&BoaEngine, page.clone());
        Self {
            page,
            runtime,
            _loader: rx,
        }
    }

    fn realm(&mut self) -> &mut dyn Realm {
        &mut *self.runtime.realm
    }

    fn host(&self) -> Rc<ScriptHost> {
        Rc::clone(&self.runtime.host)
    }

    fn node(&self, id: &str) -> NodeId {
        let page = self.page.borrow();
        page.doc
            .get_element_by_id(page.doc.root(), id)
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    fn root(&self) -> NodeId {
        self.page.borrow().doc.root()
    }

    /// Make `node`'s wrapper the global `name`.
    fn expose(&mut self, name: &str, node: NodeId) {
        let realm = self.realm();
        let object = node_object(realm, node).expect("wrapper");
        let global = realm.global();
        realm
            .set(&global, name, Value::Object(object))
            .expect("set global");
    }

    /// Run `source` as a classic script and return its completion value as
    /// a string; panics (showing the console) if it threw.
    fn eval(&mut self, source: &str) -> String {
        let value = self.runtime.evaluate(source);
        match value.map(|v| self.realm().to_string(&v)) {
            Some(Ok(text)) => text,
            _ => panic!(
                "script threw: {:?}\n--- script ---\n{source}",
                self.errors()
            ),
        }
    }

    fn errors(&self) -> Vec<String> {
        self.page
            .borrow()
            .console
            .entries()
            .into_iter()
            .filter(|e| e.level == ConsoleLevel::Error)
            .map(|e| e.message)
            .collect()
    }

    fn fire(&mut self, target: EventTarget, type_: &str, flags: Flags, init: EventInit) -> bool {
        let result = fire(self.realm(), target, type_, flags, init);
        match result {
            Ok(not_canceled) => not_canceled,
            Err(_) => panic!("fire failed: {:?}", self.errors()),
        }
    }

    /// Change attribute `name` of `node` (`None` removes it) as a binding
    /// would, then tell the event handler code.
    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) {
        {
            let mut page = self.page.borrow_mut();
            match value {
                Some(v) => {
                    page.doc
                        .set_attribute(node, QualName::attr(Atom::from(name)), v.to_string());
                }
                None => {
                    page.doc.remove_attribute(
                        node,
                        &ferrite_dom::Namespace::None,
                        &Atom::from(name),
                    );
                }
            }
        }
        attribute_changed(self.realm(), node, &Atom::from(name)).expect("attribute_changed");
    }
}

fn bubbling() -> Flags {
    Flags {
        bubbles: true,
        cancelable: true,
        composed: false,
    }
}

#[test]
fn dispatch_follows_the_tree_and_window() {
    on_tab_thread(|| {
        let mut h = Harness::new("<div id=outer><span id=inner>x</span></div>");
        let (outer, inner, root) = (h.node("outer"), h.node("inner"), h.root());
        h.expose("outer", outer);
        h.expose("inner", inner);
        h.expose("doc", root);
        let log = h.eval(
            "var log = [];
             function rec(name) {
               return e => log.push(name + ':' + e.eventPhase + ':' +
                 (e.currentTarget === globalThis ? 'w' : e.currentTarget === doc ? 'd' :
                  e.currentTarget === outer ? 'o' : 'i') + ':' + (e.target === inner));
             }
             for (const [t, n] of [[globalThis, 'w'], [doc, 'd'], [outer, 'o'], [inner, 'i']]) {
               t.addEventListener('x', rec(n + 'c'), true);
               t.addEventListener('x', rec(n + 'b'));
             }
             var e = new Event('x', {bubbles: true});
             inner.addEventListener('x', ev => log.push('path:' + ev.composedPath().length));
             inner.dispatchEvent(e);
             log.push('after:' + e.eventPhase + ':' + (e.currentTarget === null) + ':' +
                      e.composedPath().length + ':' + (e.target === inner));
             log.join(' ')",
        );
        assert_eq!(
            log,
            "wc:1:w:true dc:1:d:true oc:1:o:true ic:2:i:true ib:2:i:true path:6 \
             ob:3:o:true db:3:d:true wb:3:w:true after:0:true:0:true"
        );
        assert!(h.errors().is_empty(), "{:?}", h.errors());
    });
}

#[test]
fn content_attribute_handlers_compile_with_their_scope() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<form id=f><input id=i onclick=\"log.push([typeof event, foo, bar, baz, \
             this === i].join())\"></form>\
             <div id=d onclick=\"log.push('attr')\"></div>",
        );
        let (form, input, div, root) = (h.node("f"), h.node("i"), h.node("d"), h.root());
        h.expose("f", form);
        h.expose("i", input);
        h.expose("d", div);
        h.expose("doc", root);
        let log = h.eval(
            "var log = [];
             doc.bar = 'doc'; f.baz = 'form'; i.foo = 'el';
             i.dispatchEvent(new Event('click'));
             // A listener added later runs after the parser-set attribute.
             d.addEventListener('click', () => log.push('listener'));
             d.dispatchEvent(new Event('click'));
             log.push(typeof i.onclick, i.onclick.name, i.onclick.length);
             log.join('|')",
        );
        assert_eq!(
            log,
            "object,el,doc,form,true|attr|listener|function|onclick|1"
        );
    });
}

#[test]
fn handler_return_values_and_compile_errors() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<a id=a onclick='return false'>a</a>\
             <b id=b onclick='}); log.push(\"escaped\"); (function(){'>b</b>\
             <i id=c onclick='return true'>c</i>",
        );
        let (a, b, c) = (h.node("a"), h.node("b"), h.node("c"));
        h.expose("a", a);
        h.expose("b", b);
        h.expose("c", c);
        let out = h.eval(
            "var log = [];
             globalThis.addEventListener('error', e => log.push(e.constructor.name + ':' +
               (e.error instanceof SyntaxError)));
             const r1 = a.dispatchEvent(new Event('click', {cancelable: true}));
             const r2 = c.dispatchEvent(new Event('click', {cancelable: true}));
             const r3 = b.dispatchEvent(new Event('click', {cancelable: true}));
             [r1, r2, r3, b.onclick, log.join()].join()",
        );
        assert_eq!(out, "false,true,true,,ErrorEvent:true");
        assert_eq!(h.errors().len(), 1, "{:?}", h.errors());
        assert!(h.errors()[0].contains("SyntaxError"), "{:?}", h.errors());
    });
}

#[test]
fn attribute_changes_keep_or_reset_the_handler_position() {
    on_tab_thread(|| {
        let mut h = Harness::new("<div id=d onclick=\"log.push('one')\"></div>");
        let d = h.node("d");
        h.expose("d", d);
        h.eval(
            "var log = [];
             d.addEventListener('click', () => log.push('listener'));",
        );
        // Changing the value keeps the handler's place.
        h.set_attr(d, "onclick", Some("log.push('two')"));
        assert_eq!(
            h.eval("d.dispatchEvent(new Event('click')); log.join()"),
            "two,listener"
        );
        // Removing deactivates; setting again appends at the end.
        h.set_attr(d, "onclick", None);
        assert_eq!(
            h.eval("log = []; d.dispatchEvent(new Event('click')); String(d.onclick) + log"),
            "nulllistener"
        );
        h.set_attr(d, "onclick", Some("log.push('three')"));
        assert_eq!(
            h.eval("log = []; d.dispatchEvent(new Event('click')); log.join()"),
            "listener,three"
        );
        // The IDL attribute replaces the raw value in place; null
        // deactivates.
        assert_eq!(
            h.eval(
                "log = []; d.onclick = () => log.push('idl');
                 d.dispatchEvent(new Event('click'));
                 d.onclick = 5; d.dispatchEvent(new Event('click'));
                 [log.join(), d.onclick].join('|')"
            ),
            "listener,idl,listener|"
        );
        // Unrelated attributes and unknown handlers are ignored.
        h.set_attr(d, "onfoo", Some("log.push('foo')"));
        h.set_attr(d, "title", Some("t"));
        assert_eq!(
            h.eval("log = []; d.dispatchEvent(new Event('foo')); log.length"),
            "0"
        );
    });
}

#[test]
fn body_handlers_are_the_windows() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<body id=body onload=\"log.push('load:' + (this === globalThis) + ':' + \
             (event.target === doc))\" onclick=\"log.push('click')\" \
             onerror=\"log.push([event, source, lineno, colno, error.message].join()); \
             return true\">",
        );
        let (body, root) = (h.node("body"), h.root());
        h.expose("body", body);
        h.expose("doc", root);
        h.eval("var log = [];");
        assert!(h.fire(
            EventTarget::Window,
            "load",
            Flags::default(),
            EventInit::Plain
        ));
        assert_eq!(
            h.eval(
                "[log.join(), body.onload === globalThis.onload, typeof globalThis.onload, \
                 globalThis.onclick, typeof body.onclick].join('|')"
            ),
            "load:true:true|true|function||function"
        );
        // The body's onerror is the Window's: five arguments, and `true`
        // cancels (no console message).
        h.eval("log = []; void 0");
        h.runtime.evaluate("throw new TypeError('bad')");
        let log = h.eval("log.join()");
        assert!(
            log.starts_with("Uncaught TypeError: bad,https://example.test/dir/page.html,1,"),
            "{log}"
        );
        assert!(log.ends_with(",bad"), "{log}");
        assert!(h.errors().is_empty(), "{:?}", h.errors());
    });
}

#[test]
fn clicks_on_links_record_activation_unless_canceled() {
    on_tab_thread(|| {
        let mut h = Harness::new("<a id=a href='next.html'><span id=s>go</span></a>");
        let (a, s) = (h.node("a"), h.node("s"));
        h.expose("a", a);
        let click = |button: i16| {
            EventInit::MouseEvent(MouseInit {
                button,
                detail: 1,
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
                ..MouseInit::default()
            })
        };
        assert!(h.fire(EventTarget::Node(s), "click", bubbling(), click(0)));
        let activation = take_link_activation(&h.host()).expect("activation");
        assert_eq!(activation.link, a);
        assert_eq!(
            activation.url.as_str(),
            "https://example.test/dir/next.html"
        );
        assert!(activation.user_activated);
        assert!(activation.modifiers.shift);
        assert!(take_link_activation(&h.host()).is_none());

        h.eval("a.addEventListener('click', e => e.preventDefault())");
        assert!(!h.fire(EventTarget::Node(s), "click", bubbling(), click(0)));
        assert!(take_link_activation(&h.host()).is_none());

        // Synthetic clicks activate too, but are not user activation; a
        // plain Event named click is not an activation event.
        let mut h = Harness::new("<a id=a href='#frag'>x</a>");
        let a = h.node("a");
        h.expose("a", a);
        h.eval("a.dispatchEvent(new Event('click'))");
        assert!(take_link_activation(&h.host()).is_none());
        h.eval("a.dispatchEvent(new MouseEvent('click', {button: 1}))");
        let activation = take_link_activation(&h.host()).expect("synthetic activation");
        assert!(!activation.user_activated);
        assert_eq!(activation.button, 1);
    });
}

#[test]
fn mouse_coordinates_follow_scroll_and_the_padding_box() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<style>body{margin:0} #box{margin:30px 0 0 40px;border:5px solid;\
             width:100px;height:100px}</style><div id=box></div>",
        );
        let boxed = h.node("box");
        h.expose("box", boxed);
        {
            let mut page = h.page.borrow_mut();
            page.update_style();
            page.update_layout();
        }
        set_root_scroll(&h.host(), 10.0, 20.0);
        h.eval(
            "var seen;
             box.addEventListener('mousemove', e => seen = [e.clientX, e.clientY, e.pageX,
               e.pageY, e.offsetX, e.offsetY, e.x, e.screenX].join());",
        );
        let init = EventInit::MouseEvent(MouseInit {
            client_x: 60.0,
            client_y: 40.0,
            screen_x: 160.0,
            screen_y: 140.0,
            ..MouseInit::default()
        });
        h.fire(EventTarget::Node(boxed), "mousemove", bubbling(), init);
        // Page (70, 60); the padding box starts at (45, 35).
        assert_eq!(h.eval("seen"), "60,40,70,60,25,25,60,160");
        // Outside dispatch offsetX is pageX; untrusted events use the
        // scroll position.
        assert_eq!(
            h.eval(
                "var m = new MouseEvent('x', {clientX: 1, clientY: 2});
                 [m.pageX, m.pageY, m.offsetX, m.offsetY].join()"
            ),
            "11,22,11,22"
        );
    });
}

#[test]
fn trusted_keyboard_and_focus_events() {
    on_tab_thread(|| {
        let mut h = Harness::new("<input id=i><p id=p>");
        let (i, p) = (h.node("i"), h.node("p"));
        h.expose("i", i);
        h.expose("p", p);
        h.eval(
            "var seen = [];
             i.addEventListener('keydown', e => seen.push(e.constructor.name, e.key, e.code,
               e.keyCode, e.which, e.charCode, e.ctrlKey, e.isTrusted, e.view === globalThis));
             i.addEventListener('focus', e => seen.push(e.constructor.name,
               e.relatedTarget === p, e.bubbles));",
        );
        let key = EventInit::KeyboardEvent(KeyboardInit {
            key: "a".into(),
            code: "KeyA".into(),
            modifiers: Modifiers {
                control: true,
                ..Modifiers::default()
            },
            ..KeyboardInit::default()
        });
        h.fire(EventTarget::Node(i), "keydown", bubbling(), key);
        h.fire(
            EventTarget::Node(i),
            "focus",
            Flags::default(),
            EventInit::FocusEvent(Some(p)),
        );
        assert_eq!(
            h.eval("seen.join()"),
            "KeyboardEvent,a,KeyA,65,65,0,true,true,true,FocusEvent,true,false"
        );
    });
}

#[test]
fn load_targets_the_document_and_window_event_tracks_listeners() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p id=p>");
        let (p, root) = (h.node("p"), h.root());
        h.expose("p", p);
        h.expose("doc", root);
        h.eval(
            "var seen = [];
             globalThis.addEventListener('load', e => seen.push(e.target === doc,
               e.currentTarget === globalThis, globalThis.event === e));
             doc.addEventListener('load', () => seen.push('doc'));
             p.addEventListener('x', e => {
               seen.push(globalThis.event === e);
               p.dispatchEvent(new Event('y'));
               seen.push(globalThis.event === e);
             });
             p.addEventListener('y', e => seen.push('y', globalThis.event === e));",
        );
        h.fire(
            EventTarget::Window,
            "load",
            Flags::default(),
            EventInit::Plain,
        );
        h.eval("p.dispatchEvent(new Event('x'))");
        assert_eq!(
            h.eval("seen.join() + '|' + typeof globalThis.event"),
            "true,true,true,true,y,true,true|undefined"
        );
    });
}

#[test]
fn default_passive_listeners_on_the_document() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p id=p>");
        let (p, root) = (h.node("p"), h.root());
        h.expose("p", p);
        h.expose("doc", root);
        let out = h.eval(
            "var seen = [];
             doc.addEventListener('wheel', e => { e.preventDefault(); seen.push(e.defaultPrevented); });
             p.addEventListener('wheel', e => { e.preventDefault(); seen.push(e.defaultPrevented); });
             p.dispatchEvent(new WheelEvent('wheel', {bubbles: true, cancelable: true}));
             seen.join()",
        );
        // The element's listener is not passive; the document's is, so its
        // preventDefault() changes nothing (already canceled here).
        assert_eq!(out, "true,true");
        let out = h.eval(
            "seen = [];
             doc.dispatchEvent(new WheelEvent('wheel', {cancelable: true}));
             seen.join()",
        );
        assert_eq!(out, "false");
    });
}

#[test]
fn create_event_and_invalid_dispatches() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p id=p>");
        let (p, root) = (h.node("p"), h.root());
        h.expose("p", p);
        h.expose("doc", root);
        let out = h.eval(
            "const e = doc.createEvent('MouseEvents');
             const out = [e.constructor.name, e.type, e.isTrusted];
             try { p.dispatchEvent(e); } catch (x) { out.push(x.name); }
             e.initMouseEvent('click', true, true, globalThis, 2, 1, 2, 3, 4, true, false, false, false, 2, p);
             out.push(e.detail, e.clientY, e.ctrlKey, e.button, e.relatedTarget === p);
             p.addEventListener('click', ev => {
               try { p.dispatchEvent(ev); } catch (x) { out.push('nested:' + x.name); }
             });
             out.push(p.dispatchEvent(e));
             for (const name of ['customevent', 'HTMLEvents', 'KeyboardEvent', 'focusevent']) {
               out.push(doc.createEvent(name).constructor.name);
             }
             for (const name of ['TouchEvent', 'nope', 'PointerEvent']) {
               try { doc.createEvent(name); } catch (x) { out.push(x.name); }
             }
             try { doc.createEvent(); } catch (x) { out.push(x.constructor.name); }
             try { doc.createEvent.call(p, 'Event'); } catch (x) { out.push(x.constructor.name); }
             out.join()",
        );
        assert_eq!(
            out,
            "MouseEvent,,false,InvalidStateError,2,4,true,2,true,nested:InvalidStateError,true,\
             CustomEvent,Event,KeyboardEvent,FocusEvent,NotSupportedError,NotSupportedError,\
             NotSupportedError,TypeError,TypeError"
        );
    });
}

#[test]
fn listener_exceptions_are_reported_and_dispatch_continues() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p id=p>");
        let p = h.node("p");
        h.expose("p", p);
        let out = h.eval(
            "var seen = [];
             globalThis.onerror = (msg, src, line, col, err) => { seen.push(msg, err.message); };
             p.addEventListener('x', () => { throw new Error('boom'); });
             p.addEventListener('x', { handleEvent() { seen.push('second'); } });
             p.addEventListener('x', { handleEvent: 1 });
             p.addEventListener('x', () => seen.push('third'));
             p.dispatchEvent(new Event('x'));
             seen.join()",
        );
        assert_eq!(
            out,
            "Uncaught Error: boom,boom,second,Uncaught TypeError: 'handleEvent' is not a function.,\
             'handleEvent' is not a function.,third"
        );
        assert_eq!(
            h.errors(),
            vec![
                "Uncaught Error: boom".to_string(),
                "Uncaught TypeError: 'handleEvent' is not a function.".to_string()
            ]
        );
    });
}

#[test]
fn muted_errors_hide_their_details() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p>");
        h.eval(
            "var seen = [];
             globalThis.addEventListener('error', e => seen.push(e.message, e.filename, e.lineno,
               e.colno, e.error, e.cancelable, e.isTrusted));",
        );
        let host = h.host();
        let thrown = Throw(Value::from("secret"));
        host.report_exception(h.realm(), &thrown, true);
        assert_eq!(h.eval("seen.join()"), "Script error.,,0,0,,true,true");
        assert_eq!(h.errors(), vec!["Uncaught Script error.".to_string()]);
    });
}

#[test]
fn hostile_handler_bodies_and_attribute_floods() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p id=p>");
        let p = h.node("p");
        h.expose("p", p);
        h.eval("var log = [];");
        // A body that tries to close the wrapper never runs.
        h.set_attr(
            p,
            "onclick",
            Some("}}); log.push('escaped'); ({a: function(){"),
        );
        h.eval("p.dispatchEvent(new Event('click'))");
        // Strict bodies compile; `with` scopes don't leak `this[0]`.
        h.set_attr(
            p,
            "onclick",
            Some("'use strict'; log.push(typeof this, typeof arguments)"),
        );
        h.eval("p.dispatchEvent(new Event('click'))");
        assert_eq!(h.eval("log.join()"), "object,object");
        // Many handler attributes changed many times stay one listener each.
        for round in 0..50 {
            for name in ["onclick", "onkeydown", "onfocus", "onwheel"] {
                h.set_attr(p, name, Some(&format!("log.push({round})")));
            }
        }
        assert_eq!(
            h.eval("log = []; p.dispatchEvent(new Event('click')); log.join()"),
            "49"
        );
        let listeners = h
            .host()
            .bindings
            .listeners
            .borrow()
            .listeners(EventTarget::Node(p));
        assert_eq!(listeners.len(), 4);
    });
}

#[test]
fn object_targets_are_forgotten_without_listeners() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p>");
        h.eval(
            "var f = () => {};
             for (let i = 0; i < 100; i++) {
               const t = new EventTarget();
               t.addEventListener('x', f);
               t.removeEventListener('x', f);
               const s = AbortSignal.abort();
               s.onabort = f; s.onabort = null;
             }
             var kept = new EventTarget(); kept.addEventListener('x', f);",
        );
        let host = h.host();
        assert_eq!(host.bindings.events.objects.borrow().len(), 1);
        assert_eq!(host.bindings.listeners.borrow().target_count(), 1);
    });
}

#[test]
fn unhandled_rejections_fire_and_can_be_canceled() {
    on_tab_thread(|| {
        let mut h = Harness::new("<p>");
        h.eval(
            "var seen = [];
             globalThis.addEventListener('unhandledrejection', e => {
               seen.push(e.constructor.name, e.reason, e.cancelable, e.promise instanceof Promise);
               if (e.reason === 'quiet') e.preventDefault();
             });
             Promise.reject('quiet'); Promise.reject('loud');
             Promise.reject('handled').catch(() => {});",
        );
        assert_eq!(
            h.eval("seen.join()"),
            "PromiseRejectionEvent,quiet,true,true,PromiseRejectionEvent,loud,true,true"
        );
        assert_eq!(h.errors(), vec!["Uncaught (in promise) loud".to_string()]);
        // A rejection reported unhandled that gets a handler later fires
        // rejectionhandled once the realm says so.
        h.eval(
            "globalThis.addEventListener('rejectionhandled', e => seen.push('handled:' + e.reason));
             var late = Promise.reject('late');",
        );
        let promise = match h.runtime.evaluate("late") {
            Some(Value::Object(promise)) => promise,
            other => panic!("not a promise: {other:?}"),
        };
        h.host().rejection_handled(&promise);
        h.eval("late.catch(() => {}); 0");
        assert!(h.eval("seen.join()").ends_with("handled:late"));
    });
}

#[test]
fn transient_activation_lasts_five_seconds_after_a_trusted_trigger() {
    on_tab_thread(|| {
        let mut h = Harness::new("<div id=d>x</div>");
        let t0 = Instant::now();
        let clock = Clock::virtual_at(t0);
        h.runtime.set_clock(clock.clone());
        let d = EventTarget::Node(h.node("d"));
        let host = h.host();
        let key = |key: &str| {
            EventInit::KeyboardEvent(KeyboardInit {
                key: key.to_string(),
                ..KeyboardInit::default()
            })
        };
        let mouse = || EventInit::MouseEvent(MouseInit::default());
        let pointer = || EventInit::PointerEvent(MouseInit::default());
        // Not activation triggering: Escape, key releases, mouse movement,
        // script's own events.
        h.fire(d, "keydown", bubbling(), key("Escape"));
        h.fire(d, "keyup", bubbling(), key("a"));
        h.fire(d, "mousemove", bubbling(), mouse());
        h.fire(d, "mouseup", bubbling(), mouse());
        h.fire(d, "pointerup", bubbling(), pointer());
        assert!(!has_transient_activation(&host));
        // Triggering: other keys, mouse and pointer presses, clicks.
        for (type_, init) in [
            ("keydown", key("a")),
            ("mousedown", mouse()),
            ("pointerdown", pointer()),
            ("click", pointer()),
        ] {
            clear_transient_activation(&host);
            h.fire(d, type_, bubbling(), init);
            assert!(has_transient_activation(&host), "{type_}");
        }
        // For five seconds of the document's clock.
        clock.advance_to(t0 + Duration::from_millis(4999));
        assert!(has_transient_activation(&host));
        clock.advance_to(t0 + Duration::from_secs(5));
        assert!(!has_transient_activation(&host));
        // A browser-initiated navigation consumes it.
        h.fire(d, "click", bubbling(), pointer());
        assert!(has_transient_activation(&host));
        clear_transient_activation(&host);
        assert!(!has_transient_activation(&host));
        // A synthetic click is not a trigger.
        h.eval("document.getElementById('d').dispatchEvent(new MouseEvent('click'))");
        assert!(!has_transient_activation(&host));
    });
}
