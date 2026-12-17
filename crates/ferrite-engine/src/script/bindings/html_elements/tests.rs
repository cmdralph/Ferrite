//! Script-level tests of the HTML element bindings on a parsed page.
//!
//! The harness loads the markup without scripting (so nothing on the page
//! runs), creates a Boa realm with the bindings over that page, and adds
//! test-only globals: `$(id)`, the wrapper of the element with that ID,
//! `$tag(node)`, a node's local name (`#text` for text, `#fragment` for
//! fragments), and `$kids(node)`, its children's wrappers. The tests do
//! not depend on the `Document`, `Node` and `Element` bindings.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrite_dom::{Namespace, NodeData, NodeId};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::{BoaEngine, CallArgs, ErrorKind, Realm, ScriptOrigin, Throw, Value};
use url::Url;

use super::super::wrap::{self, NodeRef};
use super::super::{host, with_doc};
use super::{interface_name, is_valid_custom_element_name};
use crate::EventSink;
use crate::engine::{Engine, EngineSetup};
use crate::loader::Msg;
use crate::messages::{EngineEvent, TabId};
use crate::script::ScriptRuntime;

const URL: &str = "https://example.test/dir/page.html";

struct NullSink;

impl EventSink for NullSink {
    fn send(&self, _tab: TabId, _event: EngineEvent) {}
}

struct Harness {
    engine: Engine,
    rx: Mutex<Receiver<Msg>>,
    runtime: ScriptRuntime,
}

/// `$(id)`: the wrapper of the element with ID `id`, or `null`.
fn by_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let id = realm.to_string(args.arg(0))?;
    let node = with_doc(realm, |doc| doc.get_element_by_id(doc.root(), &id))?;
    wrap::node_value(realm, node)
}

/// `$tag(node)`.
fn tag(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(node) = wrap::node_of(realm, args.arg(0)) else {
        return Err(realm.new_error(ErrorKind::TypeError, "not a node"));
    };
    let name = with_doc(realm, |doc| match doc.get(node).map(|n| &n.data) {
        Some(NodeData::Element(e)) => e.name.local.to_string(),
        Some(NodeData::Text(_)) => "#text".to_string(),
        Some(NodeData::DocumentFragment) => "#fragment".to_string(),
        _ => "#other".to_string(),
    })?;
    Ok(name.into())
}

/// `$kids(node)`.
fn kids(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(node) = wrap::node_of(realm, args.arg(0)) else {
        return Err(realm.new_error(ErrorKind::TypeError, "not a node"));
    };
    let children: Vec<NodeId> = with_doc(realm, |doc| doc.children(node).collect())?;
    let mut items = Vec::with_capacity(children.len());
    for child in children {
        items.push(Value::Object(wrap::node_object(realm, child)?));
    }
    Ok(Value::Object(realm.new_array(items)))
}

impl Harness {
    fn new(html: &str) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let setup = EngineSetup {
            net: None,
            text: Arc::new(AhemFont),
            search_url: String::new(),
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            compat: ferrite_gfx::CompatLog::new(),
            headless: true,
            script: None,
            storage: crate::WebStorage::in_memory(),
        };
        let mut engine = Engine::new(TabId(0), setup, Arc::new(NullSink), tx);
        engine.load_html_document(html, Url::parse(URL).unwrap());
        let runtime = ScriptRuntime::new(&BoaEngine, engine.page.clone());
        let mut harness = Self {
            engine,
            rx: Mutex::new(rx),
            runtime,
        };
        harness.pump();
        harness.install_helpers();
        harness
    }

    fn realm(&mut self) -> &mut dyn Realm {
        &mut *self.runtime.realm
    }

    fn install_helpers(&mut self) {
        let realm = self.realm();
        let global = realm.global();
        for (name, f) in [
            ("$", by_id as ferrite_script::NativeFn),
            ("$tag", tag),
            ("$kids", kids),
        ] {
            let f = realm.new_function(name, 1, f, None);
            realm.set(&global, name, Value::Object(f)).unwrap();
        }
        // `form` and `select` wrappers are legacy platform objects, which
        // need the script backend's legacy object support; give them plain
        // platform objects of the same interface so the members can be
        // tested without it.
        let legacy: Vec<(NodeId, &'static str)> = with_doc(realm, |doc| {
            doc.descendants(doc.root())
                .filter_map(|n| match &doc.get(n)?.data {
                    NodeData::Element(e)
                        if e.name.ns == Namespace::Html
                            && super::legacy_hooks(&e.name.local).is_some() =>
                    {
                        Some((n, interface_name(&e.name.local)))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap();
        let host = host(realm).unwrap();
        for (node, iface) in legacy {
            let object = realm
                .new_platform_object(iface, std::rc::Rc::new(NodeRef(node)))
                .unwrap();
            host.bindings.wrappers.borrow_mut().insert(node, object);
        }
    }

    /// Deliver the page's loads (images from `data:` URLs) until it has
    /// no outstanding work.
    fn pump(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let rx = self.rx.lock().unwrap();
        loop {
            loop {
                match rx.try_recv() {
                    Ok(msg) => self.engine.handle(msg),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            self.engine.after_messages();
            if !self.engine.page.borrow().has_outstanding_work() {
                return;
            }
            assert!(Instant::now() < deadline, "page loads did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn run(&mut self, source: &str) -> Result<String, String> {
        let realm = &mut *self.runtime.realm;
        let result = realm.eval_script(source, &ScriptOrigin::new(URL.to_string()));
        if let Some(mut page) = self.engine.page.try_borrow_mut() {
            page.apply_mutations();
        }
        self.runtime.host.microtask_checkpoint(realm);
        match result {
            Ok(v) => Ok(realm.to_string(&v).unwrap()),
            Err(thrown) => Err(realm.error_report(&thrown).message),
        }
    }

    /// Evaluate `source`; panics if it threw.
    fn eval(&mut self, source: &str) -> String {
        match self.run(source) {
            Ok(s) => s,
            Err(e) => panic!("script threw: {e}\n--- script ---\n{source}"),
        }
    }

    /// The `name` of what `source` throws ("none" if it does not throw).
    fn throws(&mut self, source: &str) -> String {
        self.eval(&format!(
            "(() => {{ try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()"
        ))
    }

    fn attr(&self, id: &str, name: &str) -> Option<String> {
        let doc = &self.engine.page.borrow().doc;
        let node = doc.get_element_by_id(doc.root(), id)?;
        doc.element(node)?
            .get_attr(&ferrite_dom::Atom::from(name))
            .map(str::to_string)
    }
}

fn check(h: &mut Harness, cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(h.eval(source), *expected, "{source}");
    }
}

fn on_tab_thread(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(crate::TAB_STACK_SIZE)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

/// A `data:` URL for a solid `width`×`height` PNG.
fn png_url(width: u32, height: u32) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = crate::images::tests::png(width, height, [1, 2, 3, 255]);
    let mut s = String::from("data:image/png;base64,");
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= c.len() {
                s.push(A[(n >> shift) as usize & 63] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[test]
fn interface_names_follow_the_element_interface_steps() {
    for (local, iface) in [
        ("a", "HTMLAnchorElement"),
        ("applet", "HTMLUnknownElement"),
        ("blink", "HTMLUnknownElement"),
        ("acronym", "HTMLElement"),
        ("center", "HTMLElement"),
        ("listing", "HTMLPreElement"),
        ("xmp", "HTMLPreElement"),
        ("plaintext", "HTMLElement"),
        ("dir", "HTMLDirectoryElement"),
        ("frame", "HTMLFrameElement"),
        ("h3", "HTMLHeadingElement"),
        ("blockquote", "HTMLQuoteElement"),
        ("q", "HTMLQuoteElement"),
        ("ins", "HTMLModElement"),
        ("td", "HTMLTableCellElement"),
        ("th", "HTMLTableCellElement"),
        ("thead", "HTMLTableSectionElement"),
        ("col", "HTMLTableColElement"),
        ("colgroup", "HTMLTableColElement"),
        ("image", "HTMLUnknownElement"),
        ("section", "HTMLElement"),
        ("x-widget", "HTMLElement"),
        ("not-valid-", "HTMLElement"),
        ("annotation-xml", "HTMLUnknownElement"),
        ("frob", "HTMLUnknownElement"),
    ] {
        assert_eq!(
            interface_name(&ferrite_dom::Atom::from(local)),
            iface,
            "{local}"
        );
    }
    assert!(is_valid_custom_element_name("x-a"));
    assert!(is_valid_custom_element_name("math-ü"));
    assert!(!is_valid_custom_element_name("font-face"));
    assert!(!is_valid_custom_element_name("x"));
    assert!(!is_valid_custom_element_name("-x"));
    assert!(!is_valid_custom_element_name("X-a"));
}

#[test]
fn wrappers_have_the_element_interfaces() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><a id=a></a><frob id=f></frob><x-y id=c></x-y>\
             <svg id=s></svg><math id=m></math><table id=t><tr id=r><td id=d>",
        );
        check(
            &mut h,
            &[
                ("$('a') instanceof HTMLAnchorElement", "true"),
                ("$('a') instanceof HTMLElement", "true"),
                ("$('a') instanceof Element", "true"),
                (
                    "Object.prototype.toString.call($('f'))",
                    "[object HTMLUnknownElement]",
                ),
                (
                    "Object.getPrototypeOf($('c')) === HTMLElement.prototype",
                    "true",
                ),
                ("$('s') instanceof SVGElement", "true"),
                ("$('m') instanceof MathMLElement", "true"),
                ("$('d') instanceof HTMLTableCellElement", "true"),
                ("$('r') instanceof HTMLTableRowElement", "true"),
                ("'innerText' in HTMLElement.prototype", "true"),
                ("'tabIndex' in SVGElement.prototype", "true"),
                ("'dataset' in MathMLElement.prototype", "true"),
                ("'title' in SVGElement.prototype", "false"),
            ],
        );
        // Brand checks: members of one interface on another object.
        assert_eq!(
            h.throws(
                "Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'target')\
                 .get.call($('f'))"
            ),
            "TypeError"
        );
        assert_eq!(
            h.throws(
                "Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'title').get.call({})"
            ),
            "TypeError"
        );
        assert_eq!(
            h.throws(
                "Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'title').get.call($('s'))"
            ),
            "TypeError"
        );
        assert_eq!(h.throws("new HTMLElement()"), "TypeError");
    });
}

#[test]
fn html_element_members_reflect() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><div id=d title=t lang=fr dir=RTL hidden=UNTIL-FOUND \
             accesskey=k translate=no draggable=true spellcheck=false></div>\
             <p id=p></p><a id=a href=x>a</a><img id=i><span id=s autocapitalize=WORDS>",
        );
        check(
            &mut h,
            &[
                ("$('d').title", "t"),
                ("$('d').lang", "fr"),
                ("$('d').dir", "rtl"),
                ("$('d').hidden", "until-found"),
                ("$('d').accessKey", "k"),
                ("$('d').accessKeyLabel", ""),
                ("$('d').translate", "false"),
                ("$('p').translate", "true"),
                ("$('d').draggable", "true"),
                ("$('a').draggable", "true"),
                ("$('i').draggable", "true"),
                ("$('p').draggable", "false"),
                ("$('d').spellcheck", "false"),
                ("$('s').autocapitalize", "words"),
                ("$('p').autocapitalize", ""),
                ("$('p').autocorrect", "true"),
                ("$('p').inert", "false"),
                ("$('p').popover", "null"),
                ("$('p').enterKeyHint", ""),
                ("$('p').inputMode", ""),
                ("$('p').hidden", "false"),
                ("$('p').tabIndex", "-1"),
                ("$('a').tabIndex", "0"),
                ("$('p').nonce", ""),
                ("$('p').autofocus", "false"),
            ],
        );
        h.eval("$('p').dir = 'bogus'; $('p').title = 'x'; $('p').hidden = true");
        assert_eq!(h.attr("p", "dir").as_deref(), Some("bogus"));
        assert_eq!(h.eval("$('p').dir"), "");
        assert_eq!(h.attr("p", "title").as_deref(), Some("x"));
        assert_eq!(h.attr("p", "hidden").as_deref(), Some(""));
        h.eval("$('p').hidden = 'until-found'");
        assert_eq!(h.attr("p", "hidden").as_deref(), Some("until-found"));
        h.eval("$('p').hidden = 0");
        assert_eq!(h.attr("p", "hidden"), None);
        h.eval("$('p').translate = false; $('p').draggable = true; $('p').spellcheck = true");
        assert_eq!(h.attr("p", "translate").as_deref(), Some("no"));
        assert_eq!(h.attr("p", "draggable").as_deref(), Some("true"));
        assert_eq!(h.attr("p", "spellcheck").as_deref(), Some("true"));
        h.eval("$('p').tabIndex = 2 ** 32 + 5");
        assert_eq!(h.attr("p", "tabindex").as_deref(), Some("5"));
        h.eval("$('p').popover = 'MANUAL'");
        assert_eq!(h.eval("$('p').popover"), "manual");
        h.eval("$('p').popover = null");
        assert_eq!(h.attr("p", "popover"), None);
        h.eval("$('p').autocorrect = false");
        assert_eq!(h.attr("p", "autocorrect").as_deref(), Some("off"));
        // `nonce` reads the internal slot, which the attribute only sets.
        h.eval("$('p').nonce = 'abc'");
        assert_eq!(h.eval("$('p').nonce"), "abc");
        assert_eq!(h.attr("p", "nonce"), None);
    });
}

#[test]
fn numeric_reflection_and_index_size_errors() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><ol id=o start=' 7x'></ol><input id=i size=0 maxlength=-3>\
             <textarea id=t cols=0 rows=abc></textarea><table><tr><td id=c colspan=0 \
             rowspan=70000></table><canvas id=v width=-1></canvas><progress id=p max=-2>\
             </progress><meter id=m min=5 max=1 value=9></meter><img id=g>",
        );
        check(
            &mut h,
            &[
                ("$('o').start", "7"),
                ("$('o').reversed", "false"),
                ("$('i').size", "20"),
                ("$('i').maxLength", "-1"),
                ("$('t').cols", "20"),
                ("$('t').rows", "2"),
                ("$('c').colSpan", "1"),
                ("$('c').rowSpan", "65534"),
                ("$('v').width", "300"),
                ("$('v').height", "150"),
                ("$('p').max", "1"),
                ("$('m').min", "5"),
                ("$('m').max", "5"),
                ("$('m').value", "5"),
                ("$('m').low", "5"),
                ("$('m').high", "5"),
                ("$('m').optimum", "5"),
            ],
        );
        assert_eq!(h.throws("$('i').size = 0"), "IndexSizeError");
        assert_eq!(h.throws("$('i').maxLength = -1"), "IndexSizeError");
        // Limited to only positive numbers with fallback: 0 sets the
        // default instead of throwing.
        assert_eq!(h.throws("$('t').cols = 0"), "none");
        assert_eq!(h.attr("t", "cols").as_deref(), Some("20"));
        assert_eq!(h.throws("$('i').size = 3"), "none");
        assert_eq!(h.attr("i", "size").as_deref(), Some("3"));
        // Out-of-range unsigned long values reflect the default.
        h.eval("$('v').width = 2 ** 31");
        assert_eq!(h.attr("v", "width").as_deref(), Some("300"));
        h.eval("$('c').colSpan = 5000");
        assert_eq!(h.eval("$('c').colSpan"), "1000");
        assert_eq!(h.throws("$('m').value = NaN"), "TypeError");
        assert_eq!(h.throws("$('m').value = Infinity"), "TypeError");
        h.eval("$('m').value = 0.1");
        assert_eq!(h.attr("m", "value").as_deref(), Some("0.1"));
        h.eval("$('p').max = 1e21");
        assert_eq!(h.attr("p", "max").as_deref(), Some("1e+21"));
        h.eval("$('p').max = -5");
        assert_eq!(h.attr("p", "max").as_deref(), Some("1e+21"));
        assert_eq!(h.eval("$('p').value"), "0");
        assert_eq!(h.eval("$('p').position"), "-1");
        h.eval("$('p').value = 0.25e21");
        assert_eq!(h.eval("$('p').position"), "0.25");
    });
}

#[test]
fn enumerated_and_url_reflection() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><base href='https://base.test/b/'><form id=f method=PUT \
             enctype=bogus></form><img id=i crossorigin><img id=j>\
             <a id=a href='../x?q#h' referrerpolicy=NO-REFERRER></a><a id=e href='http://[x'></a>\
             <input id=n type=NUMBER><input id=u type=frob><link id=l as=FONT>",
        );
        check(
            &mut h,
            &[
                ("$('f').method", "get"),
                ("$('f').enctype", "application/x-www-form-urlencoded"),
                ("$('f').action", "https://example.test/dir/page.html"),
                ("$('i').crossOrigin", "anonymous"),
                ("$('j').crossOrigin", "null"),
                ("$('a').href", "https://base.test/x?q#h"),
                ("$('a').referrerPolicy", "no-referrer"),
                ("$('e').href", "http://[x"),
                ("$('j').src", ""),
                ("$('n').type", "number"),
                ("$('u').type", "text"),
                ("$('l').as", "font"),
            ],
        );
        h.eval("$('j').crossOrigin = 'USE-credentials'; $('f').method = 'dialog'");
        assert_eq!(h.eval("$('j').crossOrigin"), "use-credentials");
        assert_eq!(h.eval("$('f').method"), "dialog");
        h.eval("$('j').crossOrigin = null");
        assert_eq!(h.attr("j", "crossorigin"), None);
        h.eval("$('j').src = 'pic.png'");
        assert_eq!(h.attr("j", "src").as_deref(), Some("pic.png"));
        assert_eq!(h.eval("$('j').src"), "https://base.test/b/pic.png");
        h.eval("$('f').action = ''");
        assert_eq!(
            h.eval("$('f').action"),
            "https://example.test/dir/page.html"
        );
    });
}

#[test]
fn hyperlink_utils() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><a id=a href='https://u:p@example.com:8080/p/q?s=1#f'></a>\
             <a id=n></a><area id=r href='mailto:x@y'>",
        );
        check(
            &mut h,
            &[
                ("$('a').origin", "https://example.com:8080"),
                ("$('a').protocol", "https:"),
                ("$('a').username", "u"),
                ("$('a').password", "p"),
                ("$('a').host", "example.com:8080"),
                ("$('a').hostname", "example.com"),
                ("$('a').port", "8080"),
                ("$('a').pathname", "/p/q"),
                ("$('a').search", "?s=1"),
                ("$('a').hash", "#f"),
                ("String($('a'))", "https://u:p@example.com:8080/p/q?s=1#f"),
                ("$('n').href", ""),
                ("$('n').protocol", ":"),
                ("$('n').host", ""),
                ("$('r').pathname", "x@y"),
                ("$('r').origin", "null"),
            ],
        );
        h.eval("$('a').pathname = 'z z'; $('a').hash = ''; $('a').port = '444'");
        assert_eq!(
            h.attr("a", "href").as_deref(),
            Some("https://u:p@example.com:444/z%20z?s=1")
        );
        // The scheme's default port is dropped.
        h.eval("$('a').port = '443'");
        assert_eq!(h.eval("$('a').port"), "");
        h.eval("$('a').protocol = 'http'");
        assert_eq!(h.eval("$('a').href"), "http://u:p@example.com/z%20z?s=1");
        // Setters on a link without a URL change nothing.
        h.eval("$('n').hash = 'x'");
        assert_eq!(h.attr("n", "href"), None);
        // Hosts cannot be set on non-special opaque URLs.
        h.eval("$('r').host = 'evil.test'");
        assert_eq!(h.attr("r", "href").as_deref(), Some("mailto:x@y"));
    });
}

#[test]
fn inner_text_uses_the_rendering() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><style>.u{text-transform:uppercase}.n{display:none}</style>\
             <div id=d>  a   <b>b</b>\n c<p>para</p><span class=n>gone</span>\
             <span class=u>up</span><br>x<table><tr><td>1<td>2<tr><td>3</table>\
             <pre id=pre>  p  q\n r</pre><select><option>o1<option>o2</select></div>\
             <div id=hidden class=n>  raw  <b>t</b></div><div id=t>old</div>\
             <div id=w><i id=o>x</i>tail</div>",
        );
        assert_eq!(
            h.eval("$('d').innerText"),
            "a b c\n\npara\n\nUP\nx\n1\t2\n3\n  p  q\n r\no1\no2"
        );
        // Not being rendered: the text content.
        assert_eq!(h.eval("$('hidden').innerText"), "  raw  t");
        h.eval("$('t').innerText = 'a\\nb\\r\\nc\\rd'");
        assert_eq!(
            h.eval("$kids($('t')).map($tag).join()"),
            "#text,br,#text,br,#text,br,#text"
        );
        assert_eq!(h.eval("$('t').innerText"), "a\nb\nc\nd");
        assert_eq!(h.eval("$('t').outerText"), "a\nb\nc\nd");
        h.eval("globalThis.o = $('o'); o.outerText = 'new'");
        assert_eq!(h.eval("$('w').innerText"), "newtail");
        // The new text merged with the following text node.
        assert_eq!(h.eval("$kids($('w')).map($tag).join()"), "#text");
        assert_eq!(h.eval("o.innerText"), "x");
        let detached = h.eval(
            "(() => { const o = new Option('x'); \
             try { o.outerText = 'y'; return 'none'; } catch (e) { return e.name; } })()",
        );
        assert_eq!(detached, "NoModificationAllowedError");
        h.eval("$('t').innerText = ''");
        assert_eq!(h.eval("$('t').innerText"), "");
    });
}

#[test]
fn text_form_controls_have_value_modes() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><input id=t value=' a\nb '><input id=n type=number value=abc>\
             <input id=c type=color value=#ABCDEF><input id=e type=email value=' x@y '>\
             <input id=r type=range min=0 max=10 value=50><input id=d type=date \
             value=2024-02-30><input id=h type=hidden value=v><input id=k type=checkbox>\
             <input id=f type=file><textarea id=a>\nline\r\nnext</textarea>",
        );
        check(
            &mut h,
            &[
                ("$('t').value", " ab "),
                ("$('n').value", ""),
                ("$('c').value", "#abcdef"),
                ("$('e').value", "x@y"),
                ("$('r').value", "10"),
                ("$('d').value", ""),
                ("$('h').value", "v"),
                ("$('k').value", "on"),
                ("$('f').value", ""),
                // The parser dropped the leading newline and normalized
                // CRLF.
                ("$('a').value", "line\nnext"),
                ("$('a').defaultValue", "line\nnext"),
                ("$('a').textLength", "9"),
                ("$('a').type", "textarea"),
            ],
        );
        // The value mode: setting the value makes it dirty, so the
        // attribute no longer changes it.
        h.eval("$('t').value = 'typed'; $('t').defaultValue = 'default'");
        assert_eq!(h.eval("$('t').value"), "typed");
        assert_eq!(h.attr("t", "value").as_deref(), Some("default"));
        h.eval("$('h').value = 'w'");
        assert_eq!(h.attr("h", "value").as_deref(), Some("w"));
        h.eval("$('k').value = 'yes'");
        assert_eq!(h.attr("k", "value").as_deref(), Some("yes"));
        assert_eq!(h.throws("$('f').value = 'C:/x'"), "InvalidStateError");
        assert_eq!(h.throws("$('f').value = ''"), "none");
        h.eval("$('n').value = '1e3'");
        assert_eq!(h.eval("$('n').value"), "1e3");
        h.eval("$('n').value = '1e'");
        assert_eq!(h.eval("$('n').value"), "");
        // Not dirty: the default value's line breaks are normalized in
        // the API value.
        h.eval("$('a').defaultValue = 'p\\r\\nq\\rr'");
        assert_eq!(h.eval("JSON.stringify($('a').value)"), "\"p\\nq\\nr\"");
        assert_eq!(h.eval("$('a').textLength"), "5");
        h.eval("$('a').value = 'x'; $('a').defaultValue = 'y'");
        assert_eq!(h.eval("$('a').value"), "x");
        // A type change re-sanitizes the value.
        h.eval("$('t').type = 'number'");
        assert_eq!(h.eval("$('t').value"), "");
        // Hostile: a large value is stored as is.
        assert_eq!(
            h.eval("$('a').value = 'x'.repeat(1 << 20); $('a').textLength"),
            "1048576"
        );
    });
}

#[test]
fn checkedness_and_radio_groups() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><form id=f><input id=a type=radio name=g checked>\
             <input id=b type=radio name=g><input id=x type=radio name=G></form>\
             <input id=o type=radio name=g checked><input id=c type=checkbox>",
        );
        check(
            &mut h,
            &[
                ("$('a').checked", "true"),
                ("$('b').checked", "false"),
                ("$('o').checked", "true"),
                ("$('c').checked", "false"),
                ("$('a').defaultChecked", "true"),
            ],
        );
        h.eval("$('b').checked = true");
        check(
            &mut h,
            &[
                ("$('a').checked", "false"),
                ("$('b').checked", "true"),
                // Other forms' radio buttons are other groups; names
                // compare case-sensitively.
                ("$('o').checked", "true"),
                ("$('x').checked", "false"),
                ("$('a').defaultChecked", "true"),
            ],
        );
        // Not dirty: the checked attribute sets the checkedness.
        h.eval("$('c').defaultChecked = true");
        assert_eq!(h.eval("$('c').checked"), "true");
        // Dirty: it does not.
        h.eval(
            "$('c').checked = false; $('c').defaultChecked = false; \
                $('c').defaultChecked = true",
        );
        assert_eq!(h.eval("$('c').checked"), "false");
        h.eval("$('c').indeterminate = true");
        assert_eq!(h.eval("$('c').indeterminate"), "true");
        assert_eq!(h.eval("$('a').form === $('f')"), "true");
        assert_eq!(h.eval("$('o').form"), "null");
    });
}

#[test]
fn select_and_options() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><select id=s><option id=a value=1>One<option id=b selected>\
             \n Two  <i>2</i>\n<optgroup><option id=c label=L disabled>3</optgroup></select>\
             <select id=m multiple><option id=x>x<option id=y>y</select>",
        );
        check(
            &mut h,
            &[
                ("$('s').type", "select-one"),
                ("$('m').type", "select-multiple"),
                ("$('s').selectedIndex", "1"),
                ("$('s').value", "Two 2"),
                ("$('s').length", "3"),
                ("$('a').index", "0"),
                ("$('c').index", "2"),
                ("$('b').text", "Two 2"),
                ("$('c').label", "L"),
                ("$('c').text", "3"),
                ("$('a').value", "1"),
                ("$('b').form", "null"),
                ("$('m').selectedIndex", "-1"),
                ("$('s').size", "0"),
            ],
        );
        h.eval("$('s').selectedIndex = 0");
        assert_eq!(h.eval("$('b').selected"), "false");
        assert_eq!(h.eval("$('a').selected"), "true");
        h.eval("$('s').value = '3'");
        assert_eq!(h.eval("$('s').selectedIndex"), "2");
        h.eval("$('s').value = 'nothing'");
        assert_eq!(h.eval("$('s').selectedIndex"), "-1");
        h.eval("$('x').selected = true; $('y').selected = true");
        assert_eq!(h.eval("$('x').selected && $('y').selected"), "true");
        // `defaultSelected` reflects `selected`.
        h.eval("$('a').defaultSelected = true");
        assert_eq!(h.attr("a", "selected").as_deref(), Some(""));
        // Growing the list appends blank options; hostile lengths are
        // refused.
        h.eval("$('m').length = 4");
        assert_eq!(h.eval("$('m').length"), "4");
        h.eval("$('m').length = 1e9");
        assert_eq!(h.eval("$('m').length"), "4");
        h.eval("$('m').length = 1");
        assert_eq!(h.eval("$('m').length"), "1");
        let option = h.eval(
            "const o = new Option('t', 'v', true, false); \
             [o instanceof HTMLOptionElement, o.text, o.value, o.defaultSelected, \
              o.selected, Option.name, typeof Option.prototype].join()",
        );
        assert_eq!(option, "true,t,v,true,false,Option,object");
        assert_eq!(h.eval("new Option().text"), "");
        assert_eq!(
            h.eval(
                "const n = new Option('n', 'nv'); $('s').add(n, 0); [$('s').length, n.index].join()"
            ),
            "4,0"
        );
        assert_eq!(h.eval("$tag($kids($('s'))[0])"), "option");
        h.eval("$('s').remove(0)");
        assert_eq!(h.eval("$('s').length"), "3");
        assert_eq!(h.throws("$('s').add($('s'))"), "TypeError");
        assert_eq!(
            h.throws("$('s').add(new Option(), $('x'))"),
            "NotFoundError"
        );
    });
}

#[test]
fn legacy_factory_functions() {
    on_tab_thread(|| {
        let mut h = Harness::new("<!doctype html><p>");
        check(
            &mut h,
            &[
                (
                    "[Image.prototype === HTMLImageElement.prototype, \
                      Audio.prototype === HTMLAudioElement.prototype, \
                      Option.prototype === HTMLOptionElement.prototype].join()",
                    "true,true,true",
                ),
                (
                    "const d = Object.getOwnPropertyDescriptor(Image, 'prototype'); \
                     [d.writable, d.enumerable, d.configurable].join()",
                    "false,false,false",
                ),
                (
                    "[new Image(3) instanceof Image, new Image().width, new Image(3).getAttribute('width'), \
                      Object.getPrototypeOf(Image) === Function.prototype, Image.length].join()",
                    "true,0,3,true,0",
                ),
                (
                    "const g = Object.getOwnPropertyDescriptor(globalThis, 'Option'); \
                     [g.writable, g.enumerable, g.configurable].join()",
                    "true,false,true",
                ),
            ],
        );
        assert_eq!(h.throws("Image()"), "TypeError");
    });
}

#[test]
fn options_collection_indexed_setter() {
    on_tab_thread(|| {
        let mut h =
            Harness::new("<!doctype html><form id=f><select id=s><option id=a>a</select></form>");
        // The legacy idiom: append through the next index.
        assert_eq!(
            h.eval(
                "const o = $('s').options; o[o.length] = new Option('b', 'bv'); \
                 [o.length, o[1].value, o === $('s').options].join()"
            ),
            "2,bv,true"
        );
        // Past the end, blank options pad the list.
        assert_eq!(
            h.eval(
                "const p = $('s').options; p[4] = new Option('e'); [p.length, p[3].text].join()"
            ),
            "5,"
        );
        // Replacing and removing.
        assert_eq!(
            h.eval("const q = $('s').options; q[0] = new Option('z'); q[2] = null; [q.length, q[0].text].join()"),
            "4,z"
        );
        assert_eq!(
            h.throws("'use strict'; $('s').options[0] = $('f')"),
            "TypeError"
        );
        // The subclass members reject other collections.
        assert_eq!(
            h.throws(
                "Object.getOwnPropertyDescriptor(HTMLOptionsCollection.prototype, 'length')\
                 .get.call($('f').elements)"
            ),
            "TypeError"
        );
        assert_eq!(
            h.eval(
                "Object.getPrototypeOf($('f').elements) === HTMLFormControlsCollection.prototype"
            ),
            "true"
        );
    });
}

#[test]
fn tables() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><table id=t><tbody><tr id=r1><td id=c1>a<td id=c2>b</table>\
             <table id=e></table>",
        );
        check(
            &mut h,
            &[
                ("$('r1').rowIndex", "0"),
                ("$('r1').sectionRowIndex", "0"),
                ("$('c2').cellIndex", "1"),
                ("$('t').caption", "null"),
                ("$('t').tHead", "null"),
            ],
        );
        h.eval("$('t').createTHead().insertRow().insertCell()");
        assert_eq!(h.eval("$('r1').rowIndex"), "1");
        assert_eq!(h.eval("$('r1').sectionRowIndex"), "0");
        assert_eq!(h.eval("$('t').createTHead() === $('t').tHead"), "true");
        h.eval("$('t').createCaption()");
        assert_eq!(h.eval("$kids($('t'))[0] === $('t').caption"), "true");
        assert_eq!(
            h.eval("$kids($('t')).map($tag).join()"),
            "caption,thead,tbody"
        );
        // A section that is not a thead; a cell is not a section at all.
        assert_eq!(
            h.throws("$('t').tHead = $('t').createTBody()"),
            "HierarchyRequestError"
        );
        assert_eq!(h.throws("$('t').tHead = $('c1')"), "TypeError");
        assert_eq!(h.throws("$('t').caption = $('c1')"), "TypeError");
        assert_eq!(h.throws("$('t').insertRow(10)"), "IndexSizeError");
        assert_eq!(h.throws("$('t').insertRow(-2)"), "IndexSizeError");
        assert_eq!(h.throws("$('t').deleteRow(10)"), "IndexSizeError");
        assert_eq!(h.throws("$('r1').insertCell(5)"), "IndexSizeError");
        assert_eq!(
            h.throws("globalThis.c2 = $('c2'); $('r1').deleteCell(-1)"),
            "none"
        );
        assert_eq!(h.eval("$('c1').cellIndex"), "0");
        assert_eq!(h.eval("c2.cellIndex"), "-1");
        // An empty table gets a tbody for its first row.
        h.eval("$('e').insertRow(0)");
        assert_eq!(h.eval("$kids($('e')).map($tag).join()"), "tbody");
        assert_eq!(h.eval("$kids($kids($('e'))[0]).map($tag).join()"), "tr");
        h.eval("$('e').deleteRow(-1)");
        assert_eq!(h.eval("$kids($kids($('e'))[0]).length"), "0");
        h.eval("$('t').deleteTHead(); $('t').deleteCaption()");
        assert_eq!(
            h.eval("$('t').tHead === null && $('t').caption === null"),
            "true"
        );
        assert_eq!(h.eval("$('r1').rowIndex"), "0");
    });
}

#[test]
fn images_report_their_state() {
    on_tab_thread(|| {
        let src = png_url(7, 5);
        let mut h = Harness::new(&format!(
            "<!doctype html><img id=i src='{src}'><img id=s src='{src}' \
             style='width:20px;padding:3px;border:2px solid'><img id=b \
             src='data:image/png;base64,AAAA'><img id=e><img id=n src='{src}' hidden>"
        ));
        check(
            &mut h,
            &[
                ("$('i').naturalWidth", "7"),
                ("$('i').naturalHeight", "5"),
                ("$('i').complete", "true"),
                ("$('i').width", "7"),
                ("$('i').height", "5"),
                ("$('s').width", "20"),
                ("$('i').currentSrc.startsWith('data:image/png')", "true"),
                ("$('b').complete", "true"),
                ("$('b').naturalWidth", "0"),
                ("$('e').complete", "true"),
                ("$('e').currentSrc", ""),
                ("$('n').width", "7"),
            ],
        );
        h.eval("$('e').width = 33");
        assert_eq!(h.attr("e", "width").as_deref(), Some("33"));
        // No source and no box: neither rendered nor available.
        assert_eq!(h.eval("$('e').width"), "0");
        let image = h.eval(
            "const img = new Image(10, 20); \
             [img instanceof HTMLImageElement, img.width, img.height, \
              Image.name, Image.length].join()",
        );
        assert_eq!(image, "true,0,0,Image,0");
        assert_eq!(h.eval("new Image(3).naturalWidth"), "0");
        // decode(): resolved for available images, rejected with
        // EncodingError for broken ones, after the loads settle.
        h.eval(
            "globalThis.log = []; \
             $('i').decode().then(v => log.push('ok:' + v), e => log.push('i:' + e.name)); \
             $('b').decode().then(() => log.push('b:ok'), e => log.push('b:' + e.name)); \
             $('e').decode().then(() => log.push('e:ok'), e => log.push('e:' + e.name));",
        );
        h.pump();
        super::settle_image_decodes(h.realm()).unwrap();
        h.runtime.host.microtask_checkpoint(&mut *h.runtime.realm);
        assert_eq!(
            h.eval("log.slice().sort().join()"),
            "b:EncodingError,e:EncodingError,ok:undefined"
        );
    });
}

/// An `<img>` delays the load event until its event task has run (HTML
/// §4.8.4.3), and a task the full queue refuses does not delay it forever.
#[test]
fn image_event_tasks_delay_the_load_event_until_they_run() {
    use crate::script::event_loop::{MAX_QUEUED_TASKS, TaskSource};
    on_tab_thread(|| {
        let mut h = Harness::new("<!doctype html><body></body>");
        h.engine.page.borrow_mut().scripts = crate::script::loading::ScriptState::new(true);
        let pending = |h: &Harness| h.engine.page.borrow().img_event_pending();
        let add =
            "document.body.append(Object.assign(document.createElement('img'), { src: '' }));";
        // An `error` is due at once; its task is queued, run, and counted.
        h.eval(add);
        assert!(pending(&h));
        super::settle_image_decodes(h.realm()).unwrap();
        assert!(pending(&h), "the queued task has not run");
        assert!(h.runtime.host.bindings.event_loop.borrow().has_tasks());
        h.runtime.run_turn();
        assert!(!pending(&h));
        // The queue is full: the task is refused and nothing waits for it.
        {
            let mut queue = h.runtime.host.bindings.event_loop.borrow_mut();
            while queue.task_count() < MAX_QUEUED_TASKS {
                queue.queue_task(TaskSource::Other, Box::new(|_, _| {}));
            }
        }
        h.eval(add);
        assert!(pending(&h));
        super::settle_image_decodes(h.realm()).unwrap();
        assert!(!pending(&h));
    });
}

#[test]
fn element_specific_members() {
    on_tab_thread(|| {
        let mut h = Harness::new(
            "<!doctype html><title id=ti>  The\n  title </title><base id=bs href='/b/'>\
             <body id=bd bgcolor=red><script id=sc>let a = 1;</script>\
             <template id=tp><p>t</p></template><dialog id=dl></dialog>\
             <details id=dt open></details><iframe id=if></iframe><object id=ob></object>\
             <video id=v></video><marquee id=mq loop=-5></marquee><a id=a>x<b>y</b></a>\
             <label id=lb for=in></label><input id=in><output id=ou>o</output>\
             <fieldset id=fs><input></fieldset><style id=st></style>",
        );
        check(
            &mut h,
            &[
                // The child text content, not stripped (unlike
                // `document.title`).
                ("$('ti').text", "  The\n  title "),
                ("$('bs').href", "https://example.test/b/"),
                ("$('bd').bgColor", "red"),
                ("$('sc').text", "let a = 1;"),
                ("$('sc').async", "false"),
                ("HTMLScriptElement.supports('classic')", "true"),
                ("HTMLScriptElement.supports('module')", "false"),
                ("HTMLScriptElement.supports('importmap')", "false"),
                ("$('tp').content instanceof DocumentFragment", "true"),
                ("$('tp').content === $('tp').content", "true"),
                ("$tag($kids($('tp').content)[0])", "p"),
                ("$kids($('tp')).length", "0"),
                ("$('dl').open", "false"),
                ("$('dl').returnValue", ""),
                ("$('dt').open", "true"),
                ("$('if').contentDocument", "null"),
                ("$('if').contentWindow", "null"),
                ("$('ob').contentDocument", "null"),
                ("$('v').networkState", "0"),
                ("$('v').readyState", "0"),
                ("HTMLMediaElement.HAVE_ENOUGH_DATA", "4"),
                ("$('v').NETWORK_NO_SOURCE", "3"),
                ("$('v').canPlayType('video/mp4')", ""),
                ("$('v').preload", "metadata"),
                ("$('mq').loop", "-1"),
                ("$('a').text", "xy"),
                ("$('lb').htmlFor", "in"),
                ("$('lb').control === $('in')", "true"),
                ("$('ou').type", "output"),
                ("$('ou').value", "o"),
                ("$('fs').type", "fieldset"),
                ("$('st').media", ""),
                ("new Audio() instanceof HTMLAudioElement", "true"),
                ("new Audio('x.ogg').src", "https://example.test/b/x.ogg"),
                ("new Audio().preload", "auto"),
            ],
        );
        h.eval("$('bd').bgColor = null");
        assert_eq!(h.attr("bd", "bgcolor").as_deref(), Some(""));
        h.eval("$('ti').text = 'New'");
        assert_eq!(h.eval("$('ti').text"), "New");
        h.eval("$('dl').returnValue = 'r'; $('sc').async = true");
        assert_eq!(h.eval("$('dl').returnValue"), "r");
        assert_eq!(h.attr("sc", "async").as_deref(), Some(""));
        // Force async: true for scripts script creates, false for parsed
        // ones (fragment parsing included) until `async` is set.
        assert_eq!(
            h.eval(
                "const fr = document.createElement('div'); fr.innerHTML = '<script></script>'; \
                 const cs = document.createElement('script'); const before = cs.async; \
                 cs.async = false; [before, cs.async, fr.firstChild.async].join()"
            ),
            "true,false,false"
        );
        assert_eq!(h.throws("$('mq').loop = 0"), "IndexSizeError");
        h.eval("$('ou').value = 'set'");
        assert_eq!(
            h.eval("$('ou').value + '/' + $('ou').defaultValue"),
            "set/o"
        );
        h.eval("$('a').text = 'z'");
        assert_eq!(h.eval("$('a').text"), "z");
    });
}
