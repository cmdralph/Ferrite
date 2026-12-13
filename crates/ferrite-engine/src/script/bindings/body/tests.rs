//! `extract` and `package` on a page built directly: nothing else in the
//! engine calls them yet, so the tests reach them through two native
//! globals, `extract(value)` (an object with the bytes and the content
//! type) and `package(kind, bytes, type)`.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use ferrite_css::Device;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_net::{Bytes, CacheMode};
use ferrite_script::{BoaEngine, CallArgs, PropertyDef, Realm, Throw, Value};
use url::Url;

use super::{BodyKind, extract, package};
use crate::loader::{Loader, Msg};
use crate::messages::SecurityState;
use crate::page::{DocKind, Page, PageEnv, PageInit, PageRef};
use crate::script::ScriptRuntime;

const URL: &str = "https://example.test/dir/page.html";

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

struct Harness {
    runtime: ScriptRuntime,
    _page: PageRef,
    _loader: Receiver<Msg>,
}

fn native_extract(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let body = extract(realm, args.arg(0))?;
    let result = realm.new_object();
    realm.set(&result, "type", body.content_type.into())?;
    let bytes = realm.new_uint8_array(body.bytes.to_vec())?;
    realm.set(&result, "bytes", bytes.into())?;
    Ok(result.into())
}

fn native_package(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let kind = match args.arg(0).as_str() {
        Some("arraybuffer") => BodyKind::ArrayBuffer,
        Some("blob") => BodyKind::Blob,
        Some("bytes") => BodyKind::Bytes,
        Some("formdata") => BodyKind::FormData,
        Some("json") => BodyKind::Json,
        _ => BodyKind::Text,
    };
    let bytes = realm.buffer_source_bytes(args.arg(1)).unwrap_or_default();
    let content_type = args.arg(2).as_str().map(str::to_string);
    package(realm, kind, &Bytes::from(bytes), content_type.as_deref())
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
        let mut runtime = ScriptRuntime::new(&BoaEngine, page.clone());
        let global = runtime.realm.global();
        for (name, f) in [
            ("extract", native_extract as ferrite_script::NativeFn),
            ("package", native_package),
        ] {
            let function = runtime.realm.new_function(name, 1, f, None);
            runtime
                .realm
                .define_property(
                    &global,
                    name,
                    PropertyDef::Data {
                        value: Value::Object(function),
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    },
                )
                .expect("define");
        }
        Self {
            runtime,
            _page: page,
            _loader: rx,
        }
    }

    fn eval(&mut self, source: &str) -> String {
        let value = self.runtime.evaluate(source);
        match value.map(|v| self.runtime.realm.to_string(&v)) {
            Some(Ok(text)) => text,
            _ => panic!("script threw\n--- script ---\n{source}"),
        }
    }
}

const TEXT: &str = "function text(u) { return new TextDecoder().decode(u); }";

#[test]
fn extraction_follows_the_union_order() {
    on_tab_thread(|| {
        let mut h = Harness::new("<!doctype html><p>x</p>");
        h.eval(TEXT);
        // A blob: its bytes and type; no type means no content type.
        assert_eq!(
            h.eval(
                "var e = extract(new Blob(['ab', new Uint8Array([99])], {type: 'Text/X'})); \
                    e.type + '|' + text(e.bytes)"
            ),
            "text/x|abc"
        );
        assert_eq!(h.eval("extract(new Blob(['a'])).type"), "null");
        // A file is a blob.
        assert_eq!(
            h.eval("extract(new File(['f'], 'n.txt', {type: 'a/b'})).type"),
            "a/b"
        );
        // Buffers have no type; views honour their window.
        assert_eq!(
            h.eval(
                "var b = new Uint8Array([1, 2, 3, 4]); var e = extract(b.subarray(1, 3)); \
                    e.type + '|' + Array.from(e.bytes)"
            ),
            "null|2,3"
        );
        assert_eq!(
            h.eval("var e = extract(new Uint8Array([7]).buffer); e.bytes.length + String(e.type)"),
            "1null"
        );
        // URLSearchParams.
        assert_eq!(
            h.eval(
                "var e = extract(new URLSearchParams({a: 'b c', d: '\u{e9}'})); \
                    e.type + '|' + text(e.bytes)"
            ),
            "application/x-www-form-urlencoded;charset=UTF-8|a=b+c&d=%C3%A9"
        );
        // Everything else becomes a string.
        assert_eq!(
            h.eval("var e = extract({toString() { return 'obj'; }}); e.type + '|' + text(e.bytes)"),
            "text/plain;charset=UTF-8|obj"
        );
        assert_eq!(
            h.eval("var e = extract(12); e.type + '|' + text(e.bytes)"),
            "text/plain;charset=UTF-8|12"
        );
        // A conversion error propagates.
        assert_eq!(
            h.eval(
                "try { extract({toString() { throw new RangeError('x'); }}); 'no' } \
                    catch (e) { e.name }"
            ),
            "RangeError"
        );
    });
}

#[test]
fn form_data_extracts_to_multipart_with_a_fresh_boundary() {
    on_tab_thread(|| {
        let mut h = Harness::new("<!doctype html><p>x</p>");
        h.eval(TEXT);
        let source = "var fd = new FormData(); fd.append('a', 'x\\ny'); fd.append('q\"', 'v');\
                      fd.append('f', new Blob(['data'], {type: 'T/U'}), 'a\"b.txt');\
                      var e = extract(fd); var m = /^multipart\\/form-data; boundary=(.+)$/.exec(e.type);\
                      var s = text(e.bytes), B = m[1];\
                      [s.split('--' + B).length, s.includes('name=\"a\"\\r\\n\\r\\nx\\r\\ny\\r\\n'),\
                       s.includes('name=\"q%22\"'),\
                       s.includes('name=\"f\"; filename=\"a%22b.txt\"\\r\\nContent-Type: t/u\\r\\n\\r\\ndata\\r\\n'),\
                       s.endsWith('--' + B + '--\\r\\n'), B !== /boundary=(.+)$/.exec(extract(fd).type)[1]].join()";
        assert_eq!(h.eval(source), "5,true,true,true,true,true");
    });
}

#[test]
fn packaging_builds_blobs_and_form_data() {
    on_tab_thread(|| {
        let mut h = Harness::new("<!doctype html><p>x</p>");
        h.eval(TEXT);
        assert_eq!(
            h.eval(
                "var b = package('blob', new Uint8Array([104, 105]), 'Text/Plain'); \
                    [b instanceof Blob, b.size, b.type].join()"
            ),
            "true,2,text/plain"
        );
        assert_eq!(
            h.eval("package('blob', new Uint8Array(0), null).type === ''"),
            "true"
        );
        // Multipart.
        let multipart = "'--B\\r\\nContent-Disposition: form-data; name=\"a\"\\r\\n\\r\\n1\\r\\n\
            --B\\r\\nContent-Disposition: form-data; name=\"f\"; filename=\"n.bin\"\\r\\n\
            Content-Type: image/png\\r\\n\\r\\n\\u00ff\\r\\n--B--'";
        h.eval(&format!("var mp = new TextEncoder().encode({multipart});"));
        assert_eq!(
            h.eval(
                "var fd = package('formdata', mp, 'multipart/form-data; boundary=B'); \
                    var f = fd.get('f'); \
                    [fd.get('a'), f instanceof File, f.name, f.type, f.size].join()"
            ),
            "1,true,n.bin,image/png,2"
        );
        // Urlencoded.
        assert_eq!(
            h.eval(
                "var fd = package('formdata', new TextEncoder().encode('a=1&b=%C3%A9+x&a=2'), \
                    'application/x-www-form-urlencoded'); \
                    [fd.getAll('a'), fd.get('b')].join('|')"
            ),
            "1,2|\u{e9} x"
        );
        // Anything else is a TypeError.
        for ty in [
            "null",
            "'text/plain'",
            "'multipart/form-data'",
            "'multipart/form-data; boundary=zz'",
        ] {
            assert_eq!(
                h.eval(&format!(
                    "try {{ package('formdata', mp, {ty}); 'no' }} catch (e) {{ e.name }}"
                )),
                "TypeError",
                "{ty}"
            );
        }
        // The other kinds.
        assert_eq!(
            h.eval("var b = package('bytes', new Uint8Array([1, 2]), null); \
                    [b instanceof Uint8Array, b.length, package('text', new Uint8Array([0xef, 0xbb, 0xbf, 65]), null)].join()"),
            "true,2,A"
        );
    });
}
