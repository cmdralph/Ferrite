//! Script execution and journal-driven document changes, through
//! [`HeadlessPage`] with a fake script engine.
//!
//! The fake realm runs a tiny command language instead of JavaScript, one
//! command per line, reaching the page the way bindings do: through the
//! realm's embedder data ([`ScriptHost`]).
//!
//! - `log:TEXT`: a console message (and a timestamped entry for the test)
//! - `write:MARKUP`: `document.write` (`<\/` stands for `</`, `\n` for a
//!   line break)
//! - `throw:MESSAGE`: throw
//! - `count:TAG`: log `TAG=N`, the number of `TAG` elements now
//! - `state`: log `document.readyState`; `current`: log the id of
//!   `document.currentScript`
//! - `appendinline:CODE`, `appendscript:URL`, `appendscript-inorder:URL`:
//!   insert a script element into `<body>` (the last one clears force
//!   async, like `script.async = false`)
//! - `attr:ID NAME VALUE`, `remove:ID`: change the document
//! - `reject:REASON`: an unhandled promise rejection; `microtask:TEXT`: a
//!   microtask logging TEXT

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::any::Any;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Resp, Server, png_data_url};
use ferrite_dom::{Atom, Document, NodeId, QualName};
use ferrite_engine::testing::ScriptHost;
use ferrite_engine::{ConsoleLevel, DocumentReadyState, HeadlessPage};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::{
    Builtin, Deferred, ErrorKind, ErrorMessage, ErrorReport, Handle, HostData, InterfaceDef,
    LegacyHooks, Microtask, NativeFn, Object, Opaque, OwnProperty, PropertyDef, Realm,
    RealmOptions, ScriptEngine, ScriptOrigin, Throw, Value, ViewKind,
};

type Log = Arc<Mutex<Vec<(String, Instant)>>>;

struct FakeEngine {
    log: Log,
}

impl ScriptEngine for FakeEngine {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn new_realm(&self, _options: &RealmOptions) -> Box<dyn Realm> {
        Box::new(FakeRealm {
            log: self.log.clone(),
            embedder: None,
            microtasks: VecDeque::new(),
            rejections: Vec::new(),
        })
    }
}

struct Dummy;

impl Handle for Dummy {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn same(&self, _other: &dyn Handle) -> bool {
        false
    }

    fn hash_identity(&self, _state: &mut dyn std::hash::Hasher) {}
}

fn object() -> Object {
    Object(Rc::new(Dummy))
}

fn fail<T>() -> Result<T, Throw> {
    Err(Throw(Value::Undefined))
}

struct FakeRealm {
    log: Log,
    embedder: Option<HostData>,
    microtasks: VecDeque<Microtask>,
    rejections: Vec<(Object, Value)>,
}

fn find(doc: &Document, id: &str) -> Option<NodeId> {
    doc.get_element_by_id(doc.root(), id)
}

fn append_to_body(doc: &mut Document, node: NodeId) {
    let body = doc.body().unwrap();
    doc.append_child(body, node).unwrap();
}

impl FakeRealm {
    fn log(&self, host: &ScriptHost, message: String) {
        self.log
            .lock()
            .unwrap()
            .push((message.clone(), Instant::now()));
        host.console_message(ConsoleLevel::Log, message);
    }

    fn command(&mut self, host: &ScriptHost, line: &str) -> Result<(), Throw> {
        let (cmd, arg) = line.split_once(':').unwrap_or((line, ""));
        match cmd {
            "log" => self.log(host, arg.to_string()),
            "write" => {
                let markup = arg.replace("<\\/", "</").replace("\\n", "\n");
                if host.document_write(self, &markup).is_err() {
                    return Err(Throw(Value::from("InvalidStateError")));
                }
            }
            "throw" => return Err(Throw(Value::from(arg))),
            "count" => {
                let n = host
                    .with_document(|d| {
                        d.descendants(d.root())
                            .filter(|&n| {
                                d.element(n).is_some_and(|e| e.local_name().as_str() == arg)
                            })
                            .count()
                    })
                    .unwrap();
                self.log(host, format!("{arg}={n}"));
            }
            "state" => self.log(host, host.ready_state().as_str().to_string()),
            "current" => {
                let id = host
                    .current_script()
                    .and_then(|n| {
                        host.with_document(|d| {
                            d.element(n)
                                .and_then(|e| e.get_attr(&Atom::from("id")))
                                .map(str::to_string)
                        })
                        .flatten()
                    })
                    .unwrap_or_else(|| "none".to_string());
                self.log(host, format!("current={id}"));
            }
            "appendinline" => {
                host.with_document(|d| {
                    let s = d.create_html_element("script", &[]);
                    d.append_text(s, arg).unwrap();
                    append_to_body(d, s);
                })
                .unwrap();
            }
            "appendscript" | "appendscript-inorder" => {
                let node = host
                    .with_document(|d| d.create_html_element("script", &[("src", arg)]))
                    .unwrap();
                if cmd == "appendscript-inorder" {
                    assert!(host.clear_force_async(node));
                }
                host.with_document(|d| append_to_body(d, node)).unwrap();
            }
            "attr" => {
                let mut parts = arg.splitn(3, ' ');
                let (id, name, value) = (
                    parts.next().unwrap_or(""),
                    parts.next().unwrap_or(""),
                    parts.next().unwrap_or(""),
                );
                host.with_document(|d| {
                    let n = find(d, id).unwrap();
                    d.set_attribute(n, QualName::attr(Atom::from(name)), value.to_string());
                })
                .unwrap();
            }
            "remove" => {
                host.with_document(|d| {
                    let n = find(d, arg).unwrap();
                    d.detach(n);
                })
                .unwrap();
            }
            "reject" => self.rejections.push((object(), Value::from(arg))),
            "microtask" => {
                let text = arg.to_string();
                self.microtasks
                    .push_back(Microtask::Host(Box::new(move |realm| {
                        let host = ScriptHost::from_realm(realm).unwrap();
                        host.console_message(ConsoleLevel::Log, text);
                    })));
            }
            _ => return Err(Throw(Value::from(format!("unknown command {cmd}")))),
        }
        Ok(())
    }
}

impl Realm for FakeRealm {
    fn eval_script(&mut self, source: &str, _origin: &ScriptOrigin) -> Result<Value, Throw> {
        let host = ScriptHost::from_realm(self).expect("document realms have a host");
        for line in source.lines() {
            let line = line.trim();
            if !line.is_empty() {
                self.command(&host, line)?;
            }
        }
        Ok(Value::Undefined)
    }
    fn call(&mut self, _f: &Value, _this: &Value, _args: &[Value]) -> Result<Value, Throw> {
        fail()
    }
    fn construct(&mut self, _f: &Object, _args: &[Value]) -> Result<Object, Throw> {
        fail()
    }
    fn is_callable(&self, _v: &Value) -> bool {
        false
    }
    fn queue_microtask(&mut self, task: Microtask) {
        self.microtasks.push_back(task);
    }
    fn run_microtasks(&mut self) -> Vec<Throw> {
        while let Some(task) = self.microtasks.pop_front() {
            if let Microtask::Host(f) = task {
                f(self);
            }
        }
        Vec::new()
    }
    fn take_unhandled_rejections(&mut self) -> Vec<(Object, Value)> {
        std::mem::take(&mut self.rejections)
    }

    fn take_handled_rejections(&mut self) -> Vec<Object> {
        Vec::new()
    }
    fn to_string(&mut self, v: &Value) -> Result<String, Throw> {
        Ok(v.as_str().unwrap_or("").to_string())
    }
    fn to_number(&mut self, _v: &Value) -> Result<f64, Throw> {
        fail()
    }
    fn global(&self) -> Object {
        object()
    }
    fn new_object(&mut self) -> Object {
        object()
    }
    fn new_array(&mut self, _items: Vec<Value>) -> Object {
        object()
    }
    fn is_array(&mut self, _v: &Value) -> Result<bool, Throw> {
        Ok(false)
    }
    fn get(&mut self, _obj: &Object, _key: &str) -> Result<Value, Throw> {
        fail()
    }
    fn set(&mut self, _obj: &Object, _key: &str, _value: Value) -> Result<(), Throw> {
        fail()
    }
    fn has(&mut self, _obj: &Object, _key: &str) -> Result<bool, Throw> {
        fail()
    }
    fn delete(&mut self, _obj: &Object, _key: &str) -> Result<bool, Throw> {
        fail()
    }
    fn define_property(
        &mut self,
        _obj: &Object,
        _key: &str,
        _def: PropertyDef,
    ) -> Result<(), Throw> {
        fail()
    }
    fn own_keys(&mut self, _obj: &Object) -> Result<Vec<String>, Throw> {
        fail()
    }
    fn is_proxy(&self, _obj: &Object) -> bool {
        false
    }
    fn own_property(&mut self, _obj: &Object, _key: &str) -> Result<Option<OwnProperty>, Throw> {
        fail()
    }
    fn own_keys_within(
        &mut self,
        _obj: &Object,
        _max: usize,
        _budget: usize,
    ) -> Result<Option<(Vec<String>, usize)>, Throw> {
        fail()
    }
    fn to_string_tag(&mut self, _obj: &Object) -> String {
        "Object".to_string()
    }
    fn get_prototype(&mut self, _obj: &Object) -> Result<Option<Object>, Throw> {
        fail()
    }
    fn set_prototype(&mut self, _obj: &Object, _proto: Option<&Object>) -> Result<(), Throw> {
        fail()
    }
    fn iterate(&mut self, _iterable: &Value, _max: usize) -> Result<Vec<Value>, Throw> {
        fail()
    }
    fn new_function(
        &mut self,
        _name: &str,
        _length: u32,
        _f: NativeFn,
        _data: Option<HostData>,
    ) -> Object {
        object()
    }
    fn define_interface(&mut self, _def: &InterfaceDef) -> Result<(), Throw> {
        fail()
    }
    fn define_legacy_factory(
        &mut self,
        _name: &'static str,
        _interface: &str,
        _constructor: NativeFn,
        _length: u32,
    ) -> Result<(), Throw> {
        fail()
    }
    fn interface_object(&self, _name: &str) -> Option<Object> {
        None
    }
    fn interface_prototype(&self, _name: &str) -> Option<Object> {
        None
    }
    fn new_platform_object(&mut self, _name: &str, _data: HostData) -> Result<Object, Throw> {
        fail()
    }
    fn new_platform_object_with_proto(&mut self, _proto: &Object, _data: HostData) -> Object {
        object()
    }
    fn host_data(&self, _obj: &Object) -> Option<HostData> {
        None
    }
    fn new_legacy_platform_object(
        &mut self,
        _name: &str,
        _data: HostData,
        _hooks: &'static LegacyHooks,
    ) -> Result<Object, Throw> {
        fail()
    }
    fn new_legacy_platform_object_with_proto(
        &mut self,
        _proto: &Object,
        _data: HostData,
        _hooks: &'static LegacyHooks,
    ) -> Object {
        object()
    }
    fn define_indexed_iteration(
        &mut self,
        _name: &str,
        _value_iterator: bool,
    ) -> Result<(), Throw> {
        fail()
    }
    fn new_iterator_prototype(&mut self, _tag: &str, _next: NativeFn) -> Result<Object, Throw> {
        fail()
    }
    fn define_iterator_method(&mut self, _obj: &Object, _method: &Object) -> Result<(), Throw> {
        fail()
    }
    fn new_error(&mut self, _kind: ErrorKind, message: &str) -> Throw {
        Throw(Value::from(message))
    }
    fn error_report(&mut self, thrown: &Throw) -> ErrorReport {
        ErrorReport {
            message: thrown.0.as_str().unwrap_or("error").to_string(),
            ..ErrorReport::default()
        }
    }
    fn new_promise(&mut self) -> Deferred {
        Deferred {
            promise: object(),
            resolve: object(),
            reject: object(),
        }
    }
    fn new_array_buffer(&mut self, _bytes: Vec<u8>) -> Result<Object, Throw> {
        fail()
    }
    fn new_uint8_array(&mut self, _bytes: Vec<u8>) -> Result<Object, Throw> {
        fail()
    }
    fn buffer_source_bytes(&mut self, _v: &Value) -> Option<Vec<u8>> {
        None
    }
    fn builtin(&mut self, _obj: &Object, _budget: usize) -> Builtin {
        Builtin::Other
    }
    fn map_entries(&mut self, _obj: &Object, _budget: usize) -> Option<Vec<(Value, Value)>> {
        Some(Vec::new())
    }
    fn set_values(&mut self, _obj: &Object, _budget: usize) -> Option<Vec<Value>> {
        Some(Vec::new())
    }
    fn bigint_bits(&self, _v: &Opaque) -> Option<u64> {
        None
    }
    fn bigint_digits(&self, _v: &Opaque) -> Option<String> {
        None
    }
    fn error_message(&mut self, _obj: &Object, _budget: usize) -> Result<ErrorMessage, Throw> {
        Ok(ErrorMessage::Absent)
    }
    fn new_bigint(&mut self, _digits: &str) -> Result<Value, Throw> {
        fail()
    }
    fn new_wrapper(&mut self, _primitive: &Value) -> Result<Object, Throw> {
        fail()
    }
    fn new_date(&mut self, _time: f64) -> Result<Object, Throw> {
        fail()
    }
    fn new_regexp(&mut self, _source: &str, _flags: &str) -> Result<Object, Throw> {
        fail()
    }
    fn new_resizable_array_buffer(
        &mut self,
        _bytes: Vec<u8>,
        _max_byte_length: u64,
    ) -> Result<Object, Throw> {
        fail()
    }
    fn new_view(
        &mut self,
        _kind: ViewKind,
        _buffer: &Object,
        _byte_offset: u64,
        _byte_length: Option<u64>,
    ) -> Result<Object, Throw> {
        fail()
    }
    fn new_map(&mut self) -> Object {
        object()
    }
    fn map_insert(&mut self, _map: &Object, _key: Value, _value: Value) -> Result<(), Throw> {
        fail()
    }
    fn new_set(&mut self) -> Object {
        object()
    }
    fn set_insert(&mut self, _set: &Object, _value: Value) -> Result<(), Throw> {
        fail()
    }
    fn json_parse(&mut self, _text: &str) -> Result<Value, Throw> {
        fail()
    }
    fn json_stringify(&mut self, _v: &Value) -> Result<Option<String>, Throw> {
        fail()
    }
    fn set_embedder_data(&mut self, data: HostData) {
        self.embedder = Some(data);
    }
    fn embedder_data(&self) -> Option<HostData> {
        self.embedder.clone()
    }
}

fn scripted(net: bool) -> (HeadlessPage, Log) {
    let log: Log = Arc::default();
    let mut page = HeadlessPage::new(
        Arc::new(AhemFont),
        net.then(|| common::net() as Arc<dyn ferrite_net::Fetcher>),
        Size::new(800.0, 600.0),
    );
    page.set_script_engine(Some(Arc::new(FakeEngine { log: log.clone() })));
    (page, log)
}

fn logs(page: &HeadlessPage) -> Vec<String> {
    page.console()
        .into_iter()
        .filter(|e| e.level == ConsoleLevel::Log)
        .map(|e| e.message)
        .collect()
}

fn position(logs: &[String], what: &str) -> usize {
    logs.iter()
        .position(|l| l == what)
        .unwrap_or_else(|| panic!("{what} not logged: {logs:?}"))
}

fn by_id(page: &HeadlessPage, id: &str) -> NodeId {
    find(&page.document(), id).unwrap_or_else(|| panic!("no #{id}"))
}

/// Elements in the document (what a full restyle styles).
fn element_count(page: &HeadlessPage) -> u32 {
    let doc = page.document();
    let n = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .count();
    u32::try_from(n).unwrap()
}

fn js(body: &str) -> Resp {
    Resp::new(200, "text/javascript", body)
}

#[test]
fn inline_external_deferred_and_async_scripts_run_in_order() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><title>t</title>\
             <script src=/defer1.js defer></script>\
             <script>log:inline1\nstate\ncurrent</script>\
             <script id=blocking src=/blocking.js></script>\
             <script id=inline2>log:inline2\ncount:p\ncurrent</script>\
             <script src=/async.js async></script>\
             <script src=/defer2.js defer></script>\
             <p>end</p>",
        ),
        "/blocking.js" => js("log:blocking\ncount:p\ncurrent").delay(Duration::from_millis(100)),
        "/defer1.js" => js("log:defer1\nstate\ncount:p").delay(Duration::from_millis(200)),
        "/defer2.js" => js("log:defer2"),
        "/async.js" => js("log:async").delay(Duration::from_millis(600)),
        _ => Resp::not_found(),
    });
    let (mut page, _) = scripted(true);
    page.load_url(&server.url("/")).unwrap();
    assert_eq!(
        logs(&page),
        [
            "inline1",
            "loading",
            "current=none",
            "blocking",
            "p=0",
            "current=blocking",
            "inline2",
            "p=0",
            "current=inline2",
            "defer1",
            "interactive",
            "p=1",
            "defer2",
            "async",
        ]
    );
    assert_eq!(page.ready_state(), DocumentReadyState::Complete);
    assert_eq!(page.current_script(), None);
    assert!(page.timings().scripts_run >= 6);
}

#[test]
fn parser_blocking_script_waits_for_pending_style_sheet() {
    let requested: Arc<Mutex<Option<Instant>>> = Arc::default();
    let at = requested.clone();
    let server = Server::start(move |req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><link rel=stylesheet href=/slow.css>\
             <script>log:after-css</script><p>x</p>",
        ),
        "/slow.css" => {
            *at.lock().unwrap() = Some(Instant::now());
            Resp::new(200, "text/css", "p { color: red }").delay(Duration::from_millis(300))
        }
        _ => Resp::not_found(),
    });
    let (mut page, log) = scripted(true);
    page.load_url(&server.url("/")).unwrap();
    let requested = requested.lock().unwrap().expect("sheet requested");
    let ran = log
        .lock()
        .unwrap()
        .iter()
        .find(|(m, _)| m == "after-css")
        .map(|(_, t)| *t)
        .expect("script ran");
    assert!(
        ran >= requested + Duration::from_millis(250),
        "the inline script ran before the script-blocking sheet arrived"
    );
}

#[test]
fn dynamic_scripts_run_after_the_inserting_script() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><body><script>log:A\nappendinline:log:B\nlog:C\n\
             appendscript:/slow.js\nappendscript:/fast.js\n\
             appendscript-inorder:/slow2.js\nappendscript-inorder:/fast2.js</script>\
             <script>log:D</script>",
        ),
        "/slow.js" => js("log:slow").delay(Duration::from_millis(300)),
        "/fast.js" => js("log:fast"),
        "/slow2.js" => js("log:slow2").delay(Duration::from_millis(300)),
        "/fast2.js" => js("log:fast2"),
        _ => Resp::not_found(),
    });
    let (mut page, _) = scripted(true);
    page.load_url(&server.url("/")).unwrap();
    let l = logs(&page);
    assert_eq!(&l[..4], ["A", "C", "B", "D"], "{l:?}");
    // Async (force-async) scripts run as they arrive; in-order ones keep
    // their order.
    assert!(position(&l, "fast") < position(&l, "slow"), "{l:?}");
    assert!(position(&l, "slow2") < position(&l, "fast2"), "{l:?}");
    assert_eq!(l.len(), 8, "{l:?}");
}

#[test]
fn changing_src_of_a_connected_unstarted_script_prepares_it() {
    let (mut page, _) = scripted(false);
    page.load_html(
        "<!DOCTYPE html><body><script id=s></script>\
         <script>attr:s src data:text/javascript,log:late-src</script>",
        "https://example.test/",
    );
    // The empty parser-inserted script was not started (no source); a
    // `src` set later prepares it as a script that is not parser-inserted.
    assert_eq!(logs(&page), ["late-src"]);
}

#[test]
fn document_write_inserts_markup_and_runs_written_scripts() {
    let (mut page, _) = scripted(false);
    page.load_html(
        "<!DOCTYPE html><body>\
         <script>write:<p id=w>w</p><script id=nested>log:nested\\ncurrent<\\/script>\n\
         log:after-write\ncurrent</script>\
         <script>write:<script>write:<b id=b>1</b><\\/script><i id=i>2</i></script>\
         <p id=x>x</p>",
        "https://example.test/",
    );
    assert_eq!(
        logs(&page),
        ["nested", "current=nested", "after-write", "current=none"]
    );
    let doc = page.document();
    let body = doc.body().unwrap();
    let ids: Vec<String> = doc
        .children(body)
        .filter_map(|n| {
            doc.element(n)?
                .get_attr(&Atom::from("id"))
                .map(str::to_string)
        })
        .collect();
    // Written markup lands at the insertion point, nested writes before
    // the rest of the outer write.
    assert_eq!(ids, ["w", "nested", "b", "i", "x"], "{}", page.dump_dom());
}

#[test]
fn written_external_script_blocks_the_parser_after_the_writer_returns() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><body>\
             <script>write:<script src=/w.js><\\/script><p id=after-w></p>\nlog:writer-done</script>\
             <p id=tail></p>",
        ),
        "/w.js" => js("log:w\ncount:p").delay(Duration::from_millis(100)),
        _ => Resp::not_found(),
    });
    let (mut page, _) = scripted(true);
    page.load_url(&server.url("/")).unwrap();
    // The written script is parsing-blocking: the write returns at once,
    // and neither the rest of the written markup nor the document's tail
    // is parsed before it ran.
    assert_eq!(logs(&page), ["writer-done", "w", "p=0"]);
    by_id(&page, "after-w");
    by_id(&page, "tail");
}

#[test]
fn writes_without_an_insertion_point_are_ignored() {
    let (mut page, _) = scripted(false);
    page.load_html(
        "<!DOCTYPE html><body><script defer src='data:text/javascript,write:<p id=late></p>'>\
         </script><p id=x>x</p>",
        "https://example.test/",
    );
    assert!(find(&page.document(), "late").is_none());
    assert!(find(&page.document(), "x").is_some());
    assert!(
        page.compat()
            .entries()
            .iter()
            .any(|e| e.feature.contains("document.write")),
        "{:?}",
        page.compat().entries()
    );
    // After loading: no insertion point either; the document is kept.
    assert!(page.evaluate_script("write:<p id=later></p>\nlog:still-here"));
    assert!(find(&page.document(), "later").is_none());
    assert!(find(&page.document(), "x").is_some());
    assert_eq!(logs(&page), ["still-here"]);
}

#[test]
fn exceptions_and_rejections_are_reported_to_the_console() {
    let (mut page, _) = scripted(false);
    page.load_html(
        "<!DOCTYPE html><script>log:a\nthrow:boom\nlog:never</script>\
         <script>reject:nope\nmicrotask:in-microtask\nlog:b</script>",
        "https://example.test/",
    );
    let console = page.console();
    let messages: Vec<(ConsoleLevel, &str)> = console
        .iter()
        .map(|e| (e.level, e.message.as_str()))
        .collect();
    assert_eq!(
        messages,
        [
            (ConsoleLevel::Log, "a"),
            (ConsoleLevel::Error, "Uncaught boom"),
            (ConsoleLevel::Log, "b"),
            (ConsoleLevel::Log, "in-microtask"),
            (ConsoleLevel::Error, "Uncaught (in promise) nope"),
        ]
    );
}

#[test]
fn cross_origin_script_errors_are_muted() {
    let other = Server::start(|req| match req.path.as_str() {
        "/x.js" => js("throw:secret detail"),
        _ => Resp::not_found(),
    });
    let html = format!(
        "<!DOCTYPE html><script src={}></script><script src=/same.js></script>",
        other.url("/x.js")
    );
    let main = Server::start(move |req| match req.path.as_str() {
        "/" => Resp::html(&html),
        "/same.js" => js("throw:same-origin detail"),
        _ => Resp::not_found(),
    });
    let (mut page, _) = scripted(true);
    page.load_url(&main.url("/")).unwrap();
    let errors: Vec<String> = page
        .console()
        .into_iter()
        .filter(|e| e.level == ConsoleLevel::Error)
        .map(|e| e.message)
        .collect();
    assert_eq!(
        errors,
        ["Uncaught Script error.", "Uncaught same-origin detail"]
    );
}

#[test]
fn failed_and_blocked_script_fetches_are_recorded() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><script src=/missing.js></script>\
             <script src=/image.js></script><script>log:parsed-on</script>",
        ),
        "/image.js" => Resp::new(200, "image/png", "log:never"),
        _ => Resp::not_found(),
    });
    let (mut page, _) = scripted(true);
    page.load_url(&server.url("/")).unwrap();
    assert_eq!(logs(&page), ["parsed-on"]);
    let failed = page.failed_subresources();
    assert!(
        failed.iter().any(|f| f.url.ends_with("/missing.js")),
        "{failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|f| f.url.ends_with("/image.js") && f.reason.contains("MIME")),
        "{failed:?}"
    );
}

#[test]
fn module_and_unknown_type_scripts_do_not_run() {
    let (mut page, _) = scripted(false);
    page.load_html(
        "<!DOCTYPE html><script type=module>log:module</script>\
         <script type=text/plain>log:plain</script>\
         <script nomodule>log:nomodule</script>\
         <script language=javascript>log:language</script>\
         <script event=onload for=window>log:legacy-onload</script>\
         <script event=onclick for=window>log:legacy-click</script>",
        "https://example.test/",
    );
    assert_eq!(logs(&page), ["nomodule", "language", "legacy-onload"]);
    assert!(
        page.compat()
            .entries()
            .iter()
            .any(|e| e.feature.contains("module scripts"))
    );
}

#[test]
fn encoding_restart_with_scripting() {
    // windows-1252 by default; the <meta> declares ISO-8859-2, where 0xB1
    // is "ą" (in windows-1252 it is "±").
    // The declarations come after the prescan's 1024 bytes, so the
    // encoding is tentative (the default) until the parser reaches them.
    let pad = format!("<!DOCTYPE html><!--{}-->", "x".repeat(1100));
    let mut early = pad.clone().into_bytes();
    early.extend_from_slice(b"<meta charset=iso-8859-2><title>\xB1</title>");
    early.extend_from_slice(b"<script>log:early</script><p id=p>\xB1</p>");
    let (mut page, _) = scripted(false);
    page.load_bytes(&early, "text/html", "https://example.test/early");
    assert_eq!(page.title().as_deref(), Some("ą"));
    assert_eq!(logs(&page), ["early"], "restarted before any script ran");

    // A declaration after a script ran: the document is committed again
    // from its bytes in the declared encoding.
    let mut late = pad.into_bytes();
    late.extend_from_slice(b"<script>log:late</script>");
    late.extend_from_slice(b"<meta charset=iso-8859-2><title>\xB1</title><p id=p>\xB1</p>");
    let (mut page, _) = scripted(false);
    page.load_bytes(&late, "text/html", "https://example.test/late");
    assert_eq!(page.title().as_deref(), Some("ą"));
    let p = by_id(&page, "p");
    assert_eq!(page.document().text_content(p), "ą");
    assert_eq!(logs(&page), ["late"]);
}

#[test]
fn scripting_disabled_leaves_documents_unchanged() {
    let html = "<!DOCTYPE html><body><noscript><p id=ns>no script</p></noscript>\
                <script>log:x</script>";
    let mut plain = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
    plain.load_html(html, "https://example.test/");
    assert!(
        find(&plain.document(), "ns").is_some(),
        "<noscript> is markup"
    );
    assert!(plain.console().is_empty());
    assert_eq!(plain.ready_state(), DocumentReadyState::Complete);
    assert!(!plain.evaluate_script("log:y"));
    assert!(plain.compat().entries().iter().any(|e| {
        e.feature
            .contains("script not executed (scripting disabled)")
    }));

    let (mut page, _) = scripted(false);
    page.load_html(html, "https://example.test/");
    assert!(find(&page.document(), "ns").is_none(), "<noscript> is text");
    assert_eq!(logs(&page), ["x"]);
    // `about:blank` documents run script too.
    page.load_html("<script>log:blank</script>", "about:blank");
    assert_eq!(logs(&page), ["blank"]);
}

// ----------------------------------------------------------------------
// Journal-driven processing (no script engine needed)
// ----------------------------------------------------------------------

fn offline() -> HeadlessPage {
    HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0))
}

fn color_of(page: &HeadlessPage, id: &str) -> ferrite_gfx::Color {
    let n = by_id(page, id);
    page.styles().get(n).unwrap().inherited.color
}

#[allow(non_snake_case)]
fn GREEN() -> ferrite_gfx::Color {
    ferrite_gfx::Color::from_rgba8(0, 128, 0, 255)
}

#[allow(non_snake_case)]
fn BLACK() -> ferrite_gfx::Color {
    ferrite_gfx::Color::from_rgba8(0, 0, 0, 255)
}

fn element(doc: &mut Document, local: &str, attrs: &[(&str, &str)]) -> NodeId {
    doc.create_html_element(local, attrs)
}

#[test]
fn inserted_link_and_style_sheets_load_apply_and_unapply() {
    let mut page = offline();
    page.load_html(
        "<!DOCTYPE html><head></head><body><p id=p>x</p>",
        "https://example.test/",
    );
    let _ = page.render();
    assert_eq!(color_of(&page, "p"), BLACK());
    let href = "data:text/css,p%7Bcolor:rgb(0,128,0)%7D";
    page.mutate(|d| {
        let link = element(
            d,
            "link",
            &[("rel", "stylesheet"), ("href", href), ("id", "l")],
        );
        let head = d.head().unwrap();
        d.append_child(head, link).unwrap();
    });
    assert_eq!(page.stylesheets().len(), 1, "{:?}", page.stylesheets());
    assert!(page.stylesheets()[0].starts_with("data:text/css,"));
    let _ = page.render();
    assert_eq!(color_of(&page, "p"), GREEN());

    // A `<style>` inserted later wins (tree order); its text changes are
    // applied; removing it unapplies it.
    page.mutate(|d| {
        let style = element(d, "style", &[("id", "s")]);
        d.append_text(style, "p { color: rgb(0 0 9) }").unwrap();
        let body = d.body().unwrap();
        d.append_child(body, style).unwrap();
    });
    let _ = page.render();
    assert_eq!(
        color_of(&page, "p"),
        ferrite_gfx::Color::from_rgba8(0, 0, 9, 255)
    );
    page.mutate(|d| {
        let style = find(d, "s").unwrap();
        d.replace_all_with_text(style, "p { color: rgb(0 0 7) }");
    });
    let _ = page.render();
    assert_eq!(
        color_of(&page, "p"),
        ferrite_gfx::Color::from_rgba8(0, 0, 7, 255)
    );
    page.mutate(|d| {
        let style = find(d, "s").unwrap();
        d.detach(style);
    });
    let _ = page.render();
    assert_eq!(color_of(&page, "p"), GREEN());
    // Disabling the link unapplies it too.
    page.mutate(|d| {
        let link = find(d, "l").unwrap();
        d.set_attribute(link, QualName::attr(Atom::from("disabled")), String::new());
    });
    let _ = page.render();
    assert_eq!(color_of(&page, "p"), BLACK());
    assert!(page.stylesheets().is_empty());
}

#[test]
fn image_changes_rebind_and_restyle_incrementally() {
    let mut page = offline();
    let mut html = String::from("<!DOCTYPE html><body>");
    for i in 0..200 {
        html.push_str(&format!("<div id=d{i}>filler</div>"));
    }
    html.push_str(&format!("<img id=i src='{}'>", png_data_url(3, 2)));
    page.load_html(&html, "https://example.test/");
    let _ = page.render();
    let total = element_count(&page);
    let img = by_id(&page, "i");
    assert_eq!(
        page.image_resources().by_node.get(&img).map(|i| i.width),
        Some(3)
    );

    // Changing `src` fetches and binds the new image.
    let next = png_data_url(5, 4);
    page.mutate(|d| {
        d.set_attribute(img, QualName::attr(Atom::from("src")), next.clone());
    });
    assert_eq!(
        page.image_resources()
            .by_node
            .get(&img)
            .map(|i| (i.width, i.height)),
        Some((5, 4))
    );

    // An inserted image is discovered and loads; only the change restyles.
    let before = page.timings().elements_styled_total;
    let inserted = png_data_url(7, 1);
    page.mutate(|d| {
        let new = element(d, "img", &[("id", "n"), ("src", &inserted)]);
        let body = d.body().unwrap();
        d.append_child(body, new).unwrap();
    });
    let n = by_id(&page, "n");
    assert_eq!(
        page.image_resources().by_node.get(&n).map(|i| i.width),
        Some(7)
    );
    let _ = page.render();
    let restyled = page.timings().elements_styled_total - before;
    assert!(
        restyled < u64::from(total) / 4,
        "incremental restyle: {restyled} of {total}"
    );

    // A removed image is unbound.
    page.mutate(|d| d.detach(n));
    assert!(!page.image_resources().by_node.contains_key(&n));
}

#[test]
fn attribute_changes_restyle_through_attribute_selectors() {
    let mut page = offline();
    let mut html =
        String::from("<!DOCTYPE html><style>[data-x] { color: rgb(0, 128, 0) }</style><body>");
    for i in 0..200 {
        html.push_str(&format!("<div id=d{i}>filler</div>"));
    }
    page.load_html(&html, "https://example.test/");
    let _ = page.render();
    let total = element_count(&page);
    assert_eq!(color_of(&page, "d7"), BLACK());
    let d7 = by_id(&page, "d7");
    let before = page.timings().elements_styled_total;
    page.mutate(|d| {
        d.set_attribute(d7, QualName::attr(Atom::from("data-x")), "1".into());
    });
    let _ = page.render();
    assert_eq!(color_of(&page, "d7"), GREEN());
    assert_eq!(color_of(&page, "d8"), BLACK());
    let restyled = page.timings().elements_styled_total - before;
    assert!(
        restyled < u64::from(total) / 4,
        "incremental restyle: {restyled} of {total}"
    );
}

#[test]
fn title_and_base_changes_apply() {
    let mut page = offline();
    page.load_html(
        "<!DOCTYPE html><title>one</title><body><img id=i src=a.png>",
        "https://example.test/dir/",
    );
    page.mutate(|d| {
        let title = d
            .descendants(d.root())
            .find(|&n| d.is_html_element(n, &ferrite_dom::atoms::TITLE))
            .unwrap();
        d.replace_all_with_text(title, "two");
        let base = element(d, "base", &[("href", "https://other.test/")]);
        let head = d.head().unwrap();
        d.append_child(head, base).unwrap();
    });
    assert_eq!(page.title().as_deref(), Some("two"));
    assert_eq!(
        page.document().base_url.as_deref(),
        Some("https://other.test/")
    );
}
