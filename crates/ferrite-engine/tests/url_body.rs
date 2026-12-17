//! `URL`, `URLSearchParams`, `TextEncoder`, `TextDecoder`, `Blob`, `File`,
//! `FileReader` and `FormData` (URL Standard §6, Encoding Standard §8,
//! File API, XMLHttpRequest Standard §4), on pages running real
//! JavaScript. Asynchronous results are stored in `window.log` by a script
//! and read by the next one: queued tasks run when a script finishes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::HeadlessPage;

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

/// A page with no content of its own.
fn blank() -> HeadlessPage {
    js::page("<!doctype html><p>x</p>")
}

/// Evaluate every `(script, expected)` pair in order on one page.
fn check(cases: &[(&str, &str)]) {
    let cases: Vec<(String, String)> = cases
        .iter()
        .map(|(s, e)| (s.to_string(), e.to_string()))
        .collect();
    js::on_tab_thread(move || {
        let mut page = blank();
        for (source, expected) in &cases {
            assert_eq!(&eval(&mut page, source), expected, "{source}");
        }
    });
}

/// Work that is linear in the size `n` of the script's input takes about
/// four times as long for 8,000 as for 2,000; quadratic work, sixteen times.
/// The best of two runs on fresh pages, with a floor for fast runs.
fn assert_linear(script: impl Fn(usize) -> String + Send + 'static) {
    js::on_tab_thread(move || {
        let time = |n: usize| {
            (0..2)
                .map(|_| {
                    let mut page = blank();
                    let source = script(n);
                    let start = std::time::Instant::now();
                    eval(&mut page, &source);
                    start.elapsed()
                })
                .min()
                .unwrap()
        };
        let small = time(2_000).max(std::time::Duration::from_millis(20));
        let large = time(8_000);
        assert!(
            large < small * 10,
            "4x the input took {large:?}, 1x took {small:?}"
        );
    });
}

/// The name of the error `source` throws, or "none".
const THROWS: &str = "function throws(f) { try { f(); return 'none'; } \
                      catch (e) { return e.name; } }";

// ----------------------------------------------------------------------
// URL
// ----------------------------------------------------------------------

#[test]
fn url_components_follow_the_url_standard() {
    check(&[
        (
            "var u = new URL('https://us:pw@Example.TEST:8080/a/./b/../c?x=1&y=2#frag'); \
             [u.href, u.origin, u.protocol, u.username, u.password, u.host, u.hostname, u.port, \
              u.pathname, u.search, u.hash].join('|')",
            "https://us:pw@example.test:8080/a/c?x=1&y=2#frag|https://example.test:8080|https:|\
             us|pw|example.test:8080|example.test|8080|/a/c|?x=1&y=2|#frag",
        ),
        (
            "var d = new URL('http://example.test:80/'); [d.port === '', d.host, d.href].join('|')",
            "true|example.test|http://example.test/",
        ),
        (
            "var e = new URL('data:text/plain,hi'); [e.origin, e.pathname, e.host === ''].join('|')",
            "null|text/plain,hi|true",
        ),
        // toString and toJSON are the href.
        (
            "var u = new URL('https://a.test/p'); \
             [String(u), u.toJSON(), JSON.stringify({u}), `${u}`].join('|')",
            "https://a.test/p|https://a.test/p|{\"u\":\"https://a.test/p\"}|https://a.test/p",
        ),
        // The interface shape.
        (
            "[typeof URL, URL.length, Object.prototype.toString.call(new URL('http://a.test')), \
              typeof URL.createObjectURL, typeof URL.revokeObjectURL, \
              Object.keys(URL.prototype).includes('href')].join()",
            "function,1,[object URL],undefined,undefined,true",
        ),
    ]);
}

#[test]
fn url_setters_apply_the_standards_setter_steps() {
    check(&[
        (
            "var u = new URL('https://example.test/a?q=1#h'); \
             u.protocol = 'http'; u.username = 'bob'; u.password = 'p w'; u.hostname = 'other.test'; \
             u.port = '81'; u.pathname = '/x y'; u.search = 'k=v'; u.hash = 'z'; u.href",
            "http://bob:p%20w@other.test:81/x%20y?k=v#z",
        ),
        // Invalid values leave the URL as it was.
        (
            "var u = new URL('https://example.test:81/'); u.port = '99999'; u.hostname = ''; \
             u.protocol = '1x'; u.href",
            "https://example.test:81/",
        ),
        // Setters that cannot apply to a cannot-be-a-base URL.
        (
            "var m = new URL('mailto:a@b.test'); m.host = 'x'; m.pathname = '/y'; m.port = '1'; m.href",
            "mailto:a@b.test",
        ),
        // Empty `search` and `hash` remove the component.
        (
            "var u = new URL('https://a.test/p?q#h'); u.search = ''; u.hash = ''; u.href",
            "https://a.test/p",
        ),
        // `origin` and `searchParams` are read-only.
        (
            "var u = new URL('https://a.test/'); u.origin = 'x'; var sp = u.searchParams; \
             u.searchParams = 1; [u.origin, u.searchParams === sp].join()",
            "https://a.test,true",
        ),
        // Brand checks.
        (
            &format!(
                "{THROWS}; [throws(() => Object.getOwnPropertyDescriptor(URL.prototype, 'href').get.call({{}})), \
                  throws(() => URL.prototype.toString.call(1))].join()"
            ),
            "TypeError,TypeError",
        ),
    ]);
}

#[test]
fn url_construction_parse_and_can_parse() {
    check(&[
        (THROWS, "undefined"),
        (
            "[new URL('../x?y#z', 'https://a.test/b/c/d').href, new URL('//other.test/p', 'https://a.test').href, \
              new URL('https://a.test', undefined).href].join('|')",
            "https://a.test/b/x?y#z|https://other.test/p|https://a.test/",
        ),
        (
            "[throws(() => new URL('/relative')), throws(() => new URL('/x', 'not a url')), \
              throws(() => new URL()), throws(() => new URL('https://exa mple.test')), \
              throws(() => URL('https://a.test')), throws(() => new URL('https://a.test/', 'bogus base'))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        (
            "[URL.canParse('https://a.test'), URL.canParse('/x'), URL.canParse('/x', 'https://a.test'), \
              URL.canParse('/x', 'nope'), throws(() => URL.canParse())].join()",
            "true,false,true,false,TypeError",
        ),
        (
            "var p = URL.parse('/x', 'https://a.test'); \
             [p instanceof URL, p.href, URL.parse('/x') === null, throws(() => URL.parse())].join()",
            "true,https://a.test/x,true,TypeError",
        ),
        // The `href` setter throws on a bad URL and keeps the old one.
        (
            "var u = new URL('https://a.test/'); var r = throws(() => { u.href = '/nope'; }); \
             u.href = 'https://b.test/q?z=1'; [r, u.href, u.searchParams.get('z')].join()",
            "TypeError,https://b.test/q?z=1,1",
        ),
        // Subclasses work (NewTarget).
        (
            "class MyURL extends URL { get tag() { return 'mine'; } } \
             var m = new MyURL('https://a.test/'); [m instanceof MyURL, m.tag, m.host].join()",
            "true,mine,a.test",
        ),
    ]);
}

#[test]
fn url_and_its_search_params_stay_in_sync() {
    check(&[
        (
            "var u = new URL('https://a.test/p?a=1&b=2#h'); var sp = u.searchParams; \
             [sp === u.searchParams, sp.get('a'), sp.size, sp.toString()].join()",
            "true,1,2,a=1&b=2",
        ),
        // Params to URL.
        (
            "sp.append('c', 'x y&z'); sp.set('a', '\u{e9}'); sp.delete('b'); [u.search, u.href].join('|')",
            "?a=%C3%A9&c=x+y%26z|https://a.test/p?a=%C3%A9&c=x+y%26z#h",
        ),
        // URL to params: `search`, then `href`.
        (
            "u.search = '?m=1&m=2'; [sp.getAll('m'), sp.size, sp.toString()].join('|')",
            "1,2|2|m=1&m=2",
        ),
        (
            "u.href = 'https://b.test/?z=9'; [sp === u.searchParams, sp.get('z'), sp.has('m')].join()",
            "true,9,false",
        ),
        // An empty list removes the query, and an empty `search` empties the list.
        (
            "sp.delete('z'); var gone = u.href; u.search = '?k=v'; var had = sp.size; u.search = ''; \
             [gone, had, sp.size, u.search === '', u.href].join('|')",
            "https://b.test/|1|0|true|https://b.test/",
        ),
        // Other setters keep pending list changes.
        (
            "sp.append('late', '1'); u.hash = 'x'; u.pathname = '/new'; u.href",
            "https://b.test/new?late=1#x",
        ),
        // Many appends stay fast: the query is serialized when read.
        (
            "var big = new URL('https://a.test/'); for (var i = 0; i < 20000; i++) \
             big.searchParams.append('k' + i, i); [big.searchParams.size, big.search.length > 100000].join()",
            "20000,true",
        ),
    ]);
}

// ----------------------------------------------------------------------
// URLSearchParams
// ----------------------------------------------------------------------

#[test]
fn search_params_constructor_accepts_every_init() {
    check(&[
        (THROWS, "undefined"),
        (
            "function show(sp) { return sp.toString(); } \
             [show(new URLSearchParams()), show(new URLSearchParams('?a=1&b=%20x+y&c')), \
              show(new URLSearchParams('a=1', 'ignored')), show(new URLSearchParams(null)), \
              show(new URLSearchParams(undefined))].join('|')",
            "|a=1&b=+x+y&c=|a=1|null=|",
        ),
        (
            "[show(new URLSearchParams([['a', '1'], ['a', '2'], ['b', 3]])), \
              show(new URLSearchParams({x: 'y', z: 1})), \
              show(new URLSearchParams(new Map([['m', 'n']]))), \
              show(new URLSearchParams(new URLSearchParams('q=1&q=2'))), \
              show(new URLSearchParams((function* () { yield ['g', 'h']; })()))].join('|')",
            "a=1&a=2&b=3|x=y&z=1|m=n|q=1&q=2|g=h",
        ),
        // Record order is the own enumerable string keys'; hidden keys are
        // ignored, symbols too when they are not enumerable.
        (
            "var r = {b: '1', a: '2'}; Object.defineProperty(r, Symbol('s'), {value: 'x'}); \
             Object.defineProperty(r, 'hid', {value: 'v'}); show(new URLSearchParams(r))",
            "b=1&a=2",
        ),
        // An enumerable symbol key cannot be converted to a USVString.
        (
            "var r = {a: '1'}; r[Symbol('s')] = 'x'; throws(() => new URLSearchParams(r))",
            "TypeError",
        ),
        // A key a getter deleted or hid is skipped (WebIDL record conversion
        // checks [[GetOwnProperty]] before each [[Get]]); the getters run in order.
        (
            "var order = []; var g = {a: 1, get b() { order.push('b'); delete this.c; \
             Object.defineProperty(this, 'd', {enumerable: false}); return 2; }, c: 3, d: 4, e: 5}; \
             show(new URLSearchParams(g)) + '|' + order.join()",
            "a=1&b=2&e=5|b",
        ),
        (
            "[throws(() => new URLSearchParams([['a']])), throws(() => new URLSearchParams([['a', 'b', 'c']])), \
              throws(() => new URLSearchParams([1])), throws(() => new URLSearchParams(['ab'])), \
              throws(() => URLSearchParams('a=1')), \
              throws(() => new URLSearchParams({[Symbol.iterator]: 1}))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        // A conversion error propagates before anything is built.
        (
            "throws(() => new URLSearchParams([['a', {toString() { throw new RangeError('x'); }}]]))",
            "RangeError",
        ),
        (
            "class Q extends URLSearchParams {} var q = new Q('a=1'); [q instanceof Q, q.get('a')].join()",
            "true,1",
        ),
    ]);
}

#[test]
fn search_params_methods_follow_the_url_standard() {
    check(&[
        (THROWS, "undefined"),
        (
            "var sp = new URLSearchParams('a=1&b=2&a=3&c=4'); \
             [sp.get('a'), sp.get('nope') === null, sp.getAll('a'), sp.getAll('nope').length, sp.has('a'), \
              sp.has('a', '3'), sp.has('a', '9'), sp.has('z', undefined), sp.size].join('|')",
            "1|true|1,3|0|true|true|false|false|4",
        ),
        (
            "sp.delete('a', '3'); var one = sp.toString(); sp.delete('a'); [one, sp.toString()].join('|')",
            "a=1&b=2&c=4|b=2&c=4",
        ),
        // `set` replaces the first in place and drops the rest.
        (
            "var s = new URLSearchParams('a=1&b=2&a=3&c=4&a=5'); s.set('a', 'x'); s.set('d', 'y'); s.toString()",
            "a=x&b=2&c=4&d=y",
        ),
        // `sort` is stable and compares UTF-16 code units: U+FFFD < U+10000 there.
        (
            "var t = new URLSearchParams(); t.append('\u{fffd}', '1'); t.append('\u{10000}', '2'); \
             t.append('b', '3'); t.append('a', '4'); t.append('b', '2'); t.append('a', '1'); t.sort(); \
             Array.from(t, ([k, v]) => k.codePointAt(0).toString(16) + v).join()",
            "614,611,623,622,100002,fffd1",
        ),
        // Values are USVStrings and stringified; missing arguments are TypeErrors.
        (
            "var u = new URLSearchParams(); u.append(1, {toString() { return 'obj'; }}); u.append('\\ud800', 'x'); \
             [u.toString(), throws(() => u.append('only')), throws(() => u.get()), throws(() => u.set('a')), \
              throws(() => u.delete()), throws(() => u.has()), throws(() => u.getAll())].join('|')",
            "1=obj&%EF%BF%BD=x|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError",
        ),
        (
            "[throws(() => URLSearchParams.prototype.get.call({}, 'a')), \
              throws(() => Object.getOwnPropertyDescriptor(URLSearchParams.prototype, 'size').get.call(1)), \
              Object.prototype.toString.call(new URLSearchParams()), URLSearchParams.length].join()",
            "TypeError,TypeError,[object URLSearchParams],0",
        ),
    ]);
}

#[test]
fn search_params_iterate_live_and_survive_mutation() {
    check(&[
        (
            "var sp = new URLSearchParams('a=1&b=2&c=3'); \
             [JSON.stringify([...sp]), [...sp.keys()], [...sp.values()], \
              sp[Symbol.iterator] === sp.entries, String(sp.entries()), \
              typeof URLSearchParams.prototype.forEach].join('|')",
            "[[\"a\",\"1\"],[\"b\",\"2\"],[\"c\",\"3\"]]|a,b,c|1,2,3|true|[object URLSearchParams Iterator]|function",
        ),
        // Deleting an earlier entry during iteration skips the next one.
        (
            "var seen = []; var s = new URLSearchParams('a=1&b=2&c=3&d=4'); \
             for (var [k] of s) { seen.push(k); if (k === 'a') s.delete('a'); } seen.join()",
            "a,c,d",
        ),
        // Appending during iteration extends it; so does forEach.
        (
            "var seen2 = []; var s2 = new URLSearchParams('a=1'); \
             s2.forEach(function (v, k, o) { seen2.push(k + v); if (seen2.length < 3) o.append('n' + seen2.length, v); }); \
             seen2.join()",
            "a1,n11,n21",
        ),
        // An iterator is an index into the live list (WebIDL §3.7.10.2): pairs added after the end show.
        (
            "var s3 = new URLSearchParams('a=1'); var it = s3.entries(); it.next(); var end = it.next().done; \
             s3.append('b', '2'); [end, it.next().done].join()",
            "true,false",
        ),
        // `set` during iteration.
        (
            "var s4 = new URLSearchParams('a=1&b=2&a=3'); var order = []; \
             for (var [k, v] of s4) { order.push(k + v); if (k === 'a' && v === '1') s4.set('a', '9'); } order.join()",
            "a1,b2",
        ),
        (THROWS, "undefined"),
        (
            "throws(() => URLSearchParams.prototype.forEach.call(new URLSearchParams()))",
            "TypeError",
        ),
    ]);
}

// ----------------------------------------------------------------------
// TextEncoder, TextDecoder
// ----------------------------------------------------------------------

#[test]
fn text_encoder_encodes_utf8() {
    check(&[
        (THROWS, "undefined"),
        (
            "var e = new TextEncoder(); \
             [e.encoding, Array.from(e.encode('a\u{e9}\u{20ac}\u{1f600}')), Array.from(e.encode()), \
              Array.from(e.encode('\\ud800x')), e.encode('hi') instanceof Uint8Array, \
              Array.from(e.encode(12))].join('|')",
            "utf-8|97,195,169,226,130,172,240,159,152,128||239,191,189,120|true|49,50",
        ),
        // `encodeInto` needs to write into the caller's buffer, which the engine contract cannot do.
        (
            "[typeof TextEncoder.prototype.encodeInto, \
              throws(() => TextEncoder.prototype.encode.call({})), \
              throws(() => TextEncoder()), \
              Object.prototype.toString.call(new TextEncoder())].join()",
            "undefined,TypeError,TypeError,[object TextEncoder]",
        ),
    ]);
}

#[test]
fn text_decoder_decodes_with_labels_flags_and_streams() {
    check(&[
        (THROWS, "undefined"),
        // Labels, names and flags.
        (
            "var names = ['utf-8', ' UTF8 ', 'latin1', 'unicode-1-1-utf-8', 'utf-16', 'shift_jis', 'gbk', \
              'ISO-8859-2', 'x-user-defined', 'macintosh'].map(l => new TextDecoder(l).encoding); names.join()",
            "utf-8,utf-8,windows-1252,utf-8,utf-16le,shift_jis,gbk,iso-8859-2,x-user-defined,macintosh",
        ),
        (
            "var d = new TextDecoder('utf-8', {fatal: true, ignoreBOM: true}); \
             [d.fatal, d.ignoreBOM, new TextDecoder().fatal, new TextDecoder().ignoreBOM].join()",
            "true,true,false,false",
        ),
        // Bad labels are RangeErrors, including the replacement encoding's labels.
        (
            "[throws(() => new TextDecoder('nope')), throws(() => new TextDecoder('replacement')), \
              throws(() => new TextDecoder('hz-gb-2312')), throws(() => new TextDecoder('')), \
              throws(() => TextDecoder()), throws(() => new TextDecoder('utf-8', 5))].join()",
            "RangeError,RangeError,RangeError,RangeError,TypeError,TypeError",
        ),
        // Decoding: replacement characters, the BOM, views and other encodings.
        (
            "var u = new TextDecoder(); \
             [u.decode(new Uint8Array([104, 105])), u.decode(), u.decode(new Uint8Array([0xff, 65])), \
              u.decode(new Uint8Array([0xef, 0xbb, 0xbf, 66])), \
              new TextDecoder('utf-8', {ignoreBOM: true}).decode(new Uint8Array([0xef, 0xbb, 0xbf, 66])).length, \
              u.decode(new Uint8Array([1, 67, 68]).subarray(1)), \
              u.decode(new Uint8Array([0xe2, 0x82, 0xac]).buffer), \
              u.decode(new DataView(new Uint8Array([0x41, 0x42]).buffer, 1))].join('|')",
            "hi||\u{fffd}A|B|2|CD|\u{20ac}|B",
        ),
        (
            "[new TextDecoder('windows-1252').decode(new Uint8Array([0x80, 0xe9])), \
              new TextDecoder('utf-16le').decode(new Uint8Array([0x41, 0, 0x3d, 0xd8, 0, 0xde])), \
              new TextDecoder('shift_jis').decode(new Uint8Array([0x82, 0xa0])), \
              new TextDecoder('utf-16le').decode(new Uint8Array([0xff, 0xfe, 0x41, 0])).length].join('|')",
            "\u{20ac}\u{e9}|A\u{1f600}|\u{3042}|1",
        ),
        // Fatal decoding throws and the decoder works again afterwards.
        (
            "var f = new TextDecoder('utf-8', {fatal: true}); \
             var r = throws(() => f.decode(new Uint8Array([0xc3, 0x28]))); \
             [r, f.decode(new Uint8Array([0xc3, 0xa9])), \
              throws(() => f.decode(new Uint8Array([0xe2, 0x82]))), f.decode(new Uint8Array([65]))].join()",
            "TypeError,\u{e9},TypeError,A",
        ),
        // Non-buffers are TypeErrors; the options are read after the input.
        (
            "[throws(() => u.decode('abc')), throws(() => u.decode({})), throws(() => u.decode(null)), \
              throws(() => TextDecoder.prototype.decode.call({}))].join()",
            "TypeError,TypeError,TypeError,TypeError",
        ),
    ]);
}

#[test]
fn text_decoder_streams_across_calls() {
    check(&[
        // A character split over calls; the euro sign is E2 82 AC.
        (
            "var d = new TextDecoder(); var o = {stream: true}; \
             var a = d.decode(new Uint8Array([0x61, 0xe2, 0x82]), o); \
             var b = d.decode(new Uint8Array([0xac, 0x62]), o); var c = d.decode(); \
             [a, b, c.length].join('|')",
            "a|\u{20ac}b|0",
        ),
        // The end of a stream flushes an incomplete sequence as U+FFFD, then starts afresh.
        (
            "var d2 = new TextDecoder(); d2.decode(new Uint8Array([0xe2, 0x82]), {stream: true}); \
             var flushed = d2.decode(); [flushed, d2.decode(new Uint8Array([0x7a]))].join('|')",
            "\u{fffd}|z",
        ),
        // The BOM is dropped once per stream, not per chunk.
        (
            "var d3 = new TextDecoder(); \
             var x = d3.decode(new Uint8Array([0xef, 0xbb, 0xbf, 65]), {stream: true}); \
             var y = d3.decode(new Uint8Array([0xef, 0xbb, 0xbf, 66])); \
             [x, y.length, y.charCodeAt(0).toString(16)].join('|')",
            "A|2|feff",
        ),
        // A BOM split over chunks is still dropped.
        (
            "var d4 = new TextDecoder(); \
             var p = d4.decode(new Uint8Array([0xef, 0xbb]), {stream: true}); \
             p + d4.decode(new Uint8Array([0xbf, 67]), {stream: true}) + d4.decode()",
            "C",
        ),
        // Fatal streaming errors reset the decoder.
        (
            &format!(
                "{THROWS}; var d5 = new TextDecoder('utf-8', {{fatal: true}}); \
                 d5.decode(new Uint8Array([0xe2]), {{stream: true}}); \
                 [throws(() => d5.decode(new Uint8Array([0x28]), {{stream: true}})), \
                  d5.decode(new Uint8Array([0x41]))].join()"
            ),
            "TypeError,A",
        ),
        // UTF-16 splits mid unit.
        (
            "var d6 = new TextDecoder('utf-16le'); \
             d6.decode(new Uint8Array([0x41]), {stream: true}) + \
             d6.decode(new Uint8Array([0x00, 0x42]), {stream: true}) + d6.decode(new Uint8Array([0]))",
            "AB",
        ),
    ]);
}

// ----------------------------------------------------------------------
// Blob and File
// ----------------------------------------------------------------------

#[test]
fn blob_construction_and_slicing() {
    check(&[
        (THROWS, "undefined"),
        (
            "var b = new Blob(['ab', new Uint8Array([99, 100]), new Blob(['ef']), new DataView(new Uint8Array([103]).buffer), \
              new Uint8Array([104, 105]).buffer, 1, {toString() { return 'j'; }}], {type: 'Text/Plain'}); \
             [b.size, b.type, new Blob().size, new Blob([]).type, Object.prototype.toString.call(b), \
              typeof b.stream, b instanceof Blob].join('|')",
            "11|text/plain|0||[object Blob]|undefined|true",
        ),
        // Type normalization.
        (
            "[new Blob([], {type: 'A/B;C=D'}).type, new Blob([], {type: 'text/\u{e9}'}).type, \
              new Blob([], {type: 'a\\tb'}).type, new Blob([], {type: undefined}).type, \
              new Blob([], {type: 5}).type, new Blob([], null).type, new Blob(undefined, {}).size].join('|')",
            "a/b;c=d||||5||0",
        ),
        // Line endings: native ones are the platform's, transparent ones stay as they are.
        (
            &format!(
                "var nl = new Blob(['a\\r\\nb\\rc\\nd'], {{endings: 'native'}}); \
                 var tr = new Blob(['a\\r\\nb\\rc\\nd'], {{endings: 'transparent'}}); \
                 [nl.size === {}, tr.size].join()",
                if cfg!(windows) { 10 } else { 7 }
            ),
            "true,8",
        ),
        // Errors.
        (
            "[throws(() => new Blob('abc')), throws(() => new Blob(1)), throws(() => new Blob(null)), \
              throws(() => new Blob([], {endings: 'weird'})), throws(() => new Blob([], 5)), \
              throws(() => new Blob([{toString() { throw new RangeError('x'); }}])), \
              throws(() => Blob()), throws(() => Blob.prototype.slice.call({})), \
              throws(() => Object.getOwnPropertyDescriptor(Blob.prototype, 'size').get.call({}))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,RangeError,TypeError,TypeError,TypeError",
        ),
        // A parts sequence that never ends is a RangeError, not a hang or a crash.
        (
            "throws(() => new Blob({[Symbol.iterator]() { return {next() { return {value: 'a', done: false}; }}; }}))",
            "RangeError",
        ),
        // Buffers are copied at construction.
        (
            "var src = new Uint8Array([1, 2, 3]); var cp = new Blob([src]); src[0] = 9; \
             cp.bytes().then(x => { window.log = Array.from(x).join(); }); ''",
            "",
        ),
        ("window.log", "1,2,3"),
        // slice.
        (
            "var s = new Blob(['0123456789']); \
             function sl(...a) { return s.slice(...a).size; } \
             [sl(), sl(2), sl(2, 5), sl(-3), sl(-3, -1), sl(5, 2), sl(20), sl(-20, 3), sl(0, -20), \
              sl(NaN, Infinity), sl(1.5, 3.5), sl('2', '4'), sl(undefined, 4), sl(2, undefined), sl(2 ** 70, 1)].join()",
            "10,8,3,3,2,0,0,3,0,10,2,2,4,8,0",
        ),
        (
            "var t = s.slice(1, 3, 'Text/HTML'); [t.type, t.size, s.slice(1, 3, 'bad\\u{1}').type === '', \
              s.slice(0, 1, undefined).type === ''].join()",
            "text/html,2,true,true",
        ),
        (
            "s.slice(3, 6).text().then(x => { window.log = x; }); ''",
            "",
        ),
        ("window.log", "345"),
    ]);
}

#[test]
fn blob_promises_settle_in_tasks() {
    js::on_tab_thread(|| {
        let mut page = blank();
        eval(
            &mut page,
            "window.log = []; var b = new Blob(['h\u{e9}llo'], {type: 'text/plain'}); \
             b.text().then(t => log.push('text:' + t)); \
             b.arrayBuffer().then(a => log.push('ab:' + (a instanceof ArrayBuffer) + a.byteLength)); \
             b.bytes().then(u => log.push('bytes:' + (u instanceof Uint8Array) + u.length)); \
             new Blob([new Uint8Array([0xef, 0xbb, 0xbf, 0x41, 0xff])]).text().then(t => log.push('bom:' + t)); \
             log.push('sync'); ''",
        );
        // Not settled before the tasks ran; `evaluate` waits for them, so all are in by the next script.
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "sync|text:h\u{e9}llo|ab:true6|bytes:true6|bom:A\u{fffd}"
        );
        // The promises are real promises.
        assert_eq!(
            eval(
                &mut page,
                "[b.text() instanceof Promise, b.arrayBuffer() instanceof Promise].join()"
            ),
            "true,true"
        );
    });
}

#[test]
fn file_has_a_name_and_a_modification_time() {
    check(&[
        (THROWS, "undefined"),
        (
            "var before = Date.now(); var f = new File(['abc', new Blob(['d'])], 'n.txt', {type: 'Text/X', lastModified: 1234.9}); \
             var g = new File([], 'now'); var after = Date.now(); \
             [f.name, f.size, f.type, f.lastModified, f instanceof Blob, f instanceof File, \
              g.lastModified >= before && g.lastModified <= after, Object.prototype.toString.call(f), \
              new File([], 'x', {lastModified: -5}).lastModified, new File([], 'x', {lastModified: NaN}).lastModified].join('|')",
            "n.txt|4|text/x|1234|true|true|true|[object File]|-5|0",
        ),
        (
            "[throws(() => new File(['a'])), throws(() => new File('a', 'n')), throws(() => File('a', 'n')), \
              throws(() => new File([], 'n', {endings: 'x'})), \
              throws(() => Object.getOwnPropertyDescriptor(File.prototype, 'name').get.call(new Blob()))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        // A file slices to a plain blob, and Blob methods work on files.
        (
            "var sl = f.slice(1, 3); [sl instanceof File, sl instanceof Blob, sl.size, sl.type].join()",
            "false,true,2,",
        ),
        (
            "class MyFile extends File {} var m = new MyFile([], 'm'); [m instanceof MyFile, m.name].join()",
            "true,m",
        ),
    ]);
}

// ----------------------------------------------------------------------
// FileReader
// ----------------------------------------------------------------------

/// A reader that logs its events: `readyState` and `result` at each event.
const LOGGING: &str = "window.log = []; function reader(name) { var r = new FileReader(); \
    ['loadstart', 'progress', 'load', 'error', 'abort', 'loadend'].forEach(t => \
    r.addEventListener(t, e => log.push(name + ':' + t + '/' + r.readyState + (r.result === null ? '' : '+') \
    + (e instanceof ProgressEvent) + e.loaded + '/' + e.total))); return r; }";

#[test]
fn file_reader_reads_in_all_four_ways() {
    js::on_tab_thread(|| {
        let mut page = blank();
        eval(&mut page, LOGGING);
        eval(
            &mut page,
            "var blob = new Blob(['h\u{e9}!'], {type: 'text/plain;charset=utf-8'}); \
             var rt = new FileReader(), ra = new FileReader(), rd = new FileReader(), rb = new FileReader(); \
             rt.onload = () => log.push('text=' + rt.result); \
             ra.onload = () => log.push('buf=' + (ra.result instanceof ArrayBuffer) + new Uint8Array(ra.result).join('.')); \
             rd.onload = () => log.push('url=' + rd.result); \
             rb.onload = () => log.push('bin=' + rb.result.length + rb.result.charCodeAt(1)); \
             rt.readAsText(blob); ra.readAsArrayBuffer(blob); rd.readAsDataURL(blob); rb.readAsBinaryString(blob); \
             log.push('sync:' + rt.readyState + String(rt.result)); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "sync:1null|text=h\u{e9}!|buf=true104.195.169.33|url=data:text/plain;charset=utf-8;base64,aMOpIQ==|bin=4195"
        );
        // Encodings: the label, then the blob's charset, then UTF-8; a BOM wins.
        eval(
            &mut page,
            "window.log = []; var latin = new Blob([new Uint8Array([0xe9, 0x41])]); \
             var l1 = new FileReader(); l1.onload = () => log.push(l1.result); l1.readAsText(latin, 'latin1'); \
             var l2 = new FileReader(); l2.onload = () => log.push(l2.result); \
             l2.readAsText(new Blob([new Uint8Array([0xe9])], {type: 'text/plain; charset=\"windows-1252\"'})); \
             var l3 = new FileReader(); l3.onload = () => log.push(l3.result.length + l3.result.charCodeAt(0)); \
             l3.readAsText(new Blob([new Uint8Array([0xff, 0xfe, 0x41, 0])]), 'utf-8'); \
             var l4 = new FileReader(); l4.onload = () => log.push(l4.result); l4.readAsText(latin, 'bogus'); \
             var l5 = new FileReader(); l5.onload = () => log.push(l5.result); l5.readAsDataURL(new Blob(['x'])); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "\u{e9}A|\u{e9}|66|\u{fffd}A|data:application/octet-stream;base64,eA=="
        );
    });
}

#[test]
fn file_reader_fires_events_in_order() {
    js::on_tab_thread(|| {
        let mut page = blank();
        eval(&mut page, LOGGING);
        eval(
            &mut page,
            "var r = reader('r'); r.readAsText(new Blob(['abc'])); \
             var e = reader('e'); e.readAsArrayBuffer(new Blob([])); \
             log.push('const:' + [FileReader.EMPTY, FileReader.LOADING, FileReader.DONE, \
                 FileReader.prototype.DONE, r.readyState].join('')); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "const:01221|r:loadstart/1true0/3|r:progress/1true3/3|r:load/2+true3/3|\
             r:loadend/2+true3/3|e:loadstart/1true0/0|e:load/2+true0/0|e:loadend/2+true0/0"
        );
        // Handlers get the events too, and `this`.
        eval(
            &mut page,
            "window.log = []; var h = new FileReader(); \
             ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend'].forEach(t => { \
                h['on' + t] = function (ev) { log.push(t + (this === h) + (ev.target === h) + ev.type); }; }); \
             log.push(typeof h.onload + String(new FileReader().onerror)); \
             h.readAsText(new Blob(['z'])); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "functionnull|loadstarttruetrueloadstart|progresstruetrueprogress|\
             loadtruetrueload|loadendtruetrueloadend"
        );
        // A second read after the first finished works and clears the result first.
        assert_eq!(
            eval(
                &mut page,
                "window.log = []; h.onload = null; h.onloadend = () => log.push(h.result); \
                 h.readAsText(new Blob(['second'])); log.push(String(h.result)); ''"
            ),
            ""
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "null|loadstarttruetrueloadstart|progresstruetrueprogress|second"
        );
    });
}

#[test]
fn file_reader_rejects_misuse_and_aborts() {
    js::on_tab_thread(|| {
        let mut page = blank();
        eval(&mut page, LOGGING);
        eval(&mut page, THROWS);
        eval(
            &mut page,
            "var r = reader('r'); \
             var errs = [throws(() => r.readAsText()), throws(() => r.readAsText('str')), \
                 throws(() => r.readAsArrayBuffer({})), throws(() => FileReader()), \
                 throws(() => FileReader.prototype.readAsText.call({}, new Blob())), \
                 throws(() => FileReader.prototype.abort.call({}))]; \
             r.readAsText(new Blob(['abc'])); \
             errs.push(throws(() => r.readAsText(new Blob(['x']))), throws(() => r.readAsDataURL(new Blob()))); \
             window.errs = errs.join(); ''",
        );
        assert_eq!(
            eval(&mut page, "errs"),
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,InvalidStateError,InvalidStateError"
        );
        // The refused calls started nothing: one read, with the usual events.
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "r:loadstart/1true0/3|r:progress/1true3/3|r:load/2+true3/3|r:loadend/2+true3/3"
        );
        // Aborting a read discards its queued tasks and fires abort, loadend synchronously.
        eval(
            &mut page,
            "window.log = []; var a = reader('a'); a.readAsText(new Blob(['abc'])); a.abort(); \
             log.push('after:' + a.readyState + String(a.result)); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "a:abort/2true0/0|a:loadend/2true0/0|after:2null"
        );
        // Abort outside a read only clears the result; abort in a handler.
        eval(
            &mut page,
            "window.log = []; var b = reader('b'); b.abort(); b.readAsText(new Blob(['q'])); \
             b.addEventListener('loadstart', () => b.abort()); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "b:loadstart/1true0/1|b:abort/2true0/0|b:loadend/2true0/0"
        );
        // A read started from the abort handler is the one that completes.
        eval(
            &mut page,
            "window.log = []; var c = reader('c'); var again = true; \
             c.addEventListener('abort', () => { if (again) { again = false; c.readAsText(new Blob(['n'])); } }); \
             c.readAsText(new Blob(['o'])); c.abort(); ''",
        );
        assert_eq!(
            eval(&mut page, "log.join('|')"),
            "c:abort/2true0/0|c:loadstart/1true0/1|c:progress/1true1/1|\
             c:load/2+true1/1|c:loadend/2+true1/1"
        );
        // A load handler that starts another read suppresses this read's loadend.
        eval(
            &mut page,
            "window.log = []; var d = reader('d'); var n = 0; \
             d.addEventListener('load', () => { if (n++ === 0) d.readAsText(new Blob(['again'])); }); \
             d.readAsText(new Blob(['first'])); ''",
        );
        assert_eq!(
            eval(
                &mut page,
                "log.filter(x => /loadend|load\\//.test(x)).map(x => x.split('/')[0]).join('|')"
            ),
            "d:load|d:load|d:loadend"
        );
    });
}

// ----------------------------------------------------------------------
// FormData
// ----------------------------------------------------------------------

#[test]
fn form_data_methods_follow_the_xhr_standard() {
    check(&[
        (THROWS, "undefined"),
        (
            "var fd = new FormData(); fd.append('a', '1'); fd.append('b', 2); fd.append('a', {toString() { return 'x'; }}); \
             [fd.get('a'), fd.getAll('a'), fd.get('none') === null, fd.getAll('none').length, fd.has('b'), fd.has('z'), \
              Array.from(fd, ([k, v]) => k + v).join('+')].join('|')",
            "1|1,x|true|0|true|false|a1+b2+ax",
        ),
        (
            "fd.set('a', 'new'); fd.set('c', 'last'); fd.delete('b'); Array.from(fd).join(';')",
            "a,new;c,last",
        ),
        // Blobs become files: "blob" by default, or the given name; files keep their own name.
        (
            "var bl = new Blob(['xyz'], {type: 'T/U'}); var fl = new File(['f'], 'orig.txt'); \
             var g = new FormData(); g.append('b', bl); g.append('n', bl, 'named.bin'); g.append('f', fl); \
             g.append('r', fl, 'renamed'); \
             var v = ['b', 'n', 'f', 'r'].map(k => g.get(k)); \
             v.map(x => [x instanceof File, x.name, x.size, x.type].join('/')).join('|')",
            "true/blob/3/t/u|true/named.bin/3/t/u|true/orig.txt/1/|true/renamed/1/",
        ),
        // The same file object comes back (not a copy) when no name is given.
        (
            "[g.get('f') === fl, g.get('b') === bl, g.getAll('b')[0] === g.get('b')].join()",
            "true,false,true",
        ),
        // `set` with a blob replaces in place.
        (
            "g.set('b', 'plain'); g.set('n', bl); Array.from(g, ([k, v]) => k + (typeof v === 'string' ? '=' + v : ':file')).join()",
            "b=plain,n:file,f:file,r:file",
        ),
        // Overloads and errors.
        (
            "[throws(() => g.append('x', 'notblob', 'name')), throws(() => g.append('x')), throws(() => g.get()), \
              throws(() => g.set('x')), throws(() => g.delete()), throws(() => g.has()), throws(() => g.getAll()), \
              throws(() => new FormData(5)), throws(() => new FormData(null)), throws(() => new FormData({})), \
              throws(() => new FormData(document.body)), throws(() => FormData()), \
              throws(() => FormData.prototype.get.call({}, 'a'))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        // Names and values are stringified with Symbol-safe conversions; lone surrogates become U+FFFD.
        (
            "var h = new FormData(); h.append(1, true); h.append('\\ud800', 'v'); Array.from(h).join(';')",
            "1,true;\u{fffd},v",
        ),
        (
            "class MyFD extends FormData {} var my = new MyFD(); [my instanceof MyFD, my.has('a'), \
              Object.prototype.toString.call(my), String(my.entries()), FormData.length].join()",
            "true,false,[object FormData],[object FormData Iterator],0",
        ),
    ]);
}

#[test]
fn form_data_iterates_live() {
    check(&[
        (
            "var fd = new FormData(); fd.append('a', '1'); fd.append('b', '2'); fd.append('c', '3'); \
             var seen = []; for (var [k] of fd) { seen.push(k); if (k === 'a') fd.delete('a'); } seen.join()",
            "a,c",
        ),
        (
            "var gd = new FormData(); gd.append('a', '1'); var seen2 = []; \
             gd.forEach((v, k, o) => { seen2.push(k + v); if (seen2.length < 3) o.append('n' + seen2.length, v); }); \
             [seen2.join(), gd[Symbol.iterator] === gd.entries, [...gd.keys()], [...gd.values()]].join('|')",
            "a1,n11,n21|true|a,n1,n2|1,1,1",
        ),
        // `set` keeps the position of the first entry while iterating.
        (
            "var hd = new FormData(); hd.append('x', '1'); hd.append('y', '2'); hd.append('x', '3'); var order = []; \
             for (var [k, v] of hd) { order.push(k + v); if (v === '1') hd.set('x', 'z'); } order.join()",
            "x1,y2",
        ),
    ]);
}

const FORM_PAGE: &str = r#"<!doctype html>
<form id=f>
  <input name=text value=hello>
  <input name=dirtext dirname=dirtext.dir value=r dir=rtl>
  <input type=checkbox name=on checked>
  <input type=checkbox name=off>
  <input type=checkbox name=custom value=cv checked>
  <input type=radio name=rad value=r1>
  <input type=radio name=rad value=r2 checked>
  <input name=disabled disabled value=no>
  <input name=nonamevalue value=x>
  <input value=unnamed>
  <input name="" value=emptyname>
  <input type=hidden name=hid value=h>
  <input type=hidden name=_CHARSET_ value=ignored>
  <input type=number name=num value=12>
  <input type=file name=file>
  <select name=one><option value=a>A<option value=b selected>B<option value=c></select>
  <select name=many multiple><option value=1 selected>one<option selected>two<option value=3 disabled selected>three<option value=4></select>
  <select name=none></select>
  <textarea name=area dirname=area.dir>line1
line2</textarea>
  <button name=btn value=bv>b</button>
  <button type=submit name=submit value=sv>s</button>
  <button type=reset name=reset value=rv>r</button>
  <button type=button name=plain value=pv>p</button>
  <input type=submit name=isub value=iv>
  <input type=image name=img>
  <input type=image>
  <fieldset disabled><input name=infs value=no><legend><input name=inlegend value=yes></legend></fieldset>
  <datalist><input name=indatalist value=no></datalist>
  <output name=out>o</output>
  <object name=obj></object>
  <div><input name=nested value=n></div>
</form>
<input name=outside form=f value=ext>
<input name=elsewhere value=no>
<form id=g><button id=gb name=gbtn value=1>x</button></form>
<form id=h><input name=hh value=1></form>
"#;

/// The entries of a form, as `name=value` strings (files as `name:file/size/type/name`).
const ENTRIES: &str = "function entries(fd) { return Array.from(fd, ([k, v]) => typeof v === 'string' ? \
    k + '=' + v : k + ':file/' + v.size + '/' + v.type + '/' + v.name).join('|'); }";

#[test]
fn form_data_of_a_form_follows_the_html_standard() {
    js::on_tab_thread(|| {
        let mut page = js::page(FORM_PAGE);
        eval(&mut page, ENTRIES);
        eval(&mut page, THROWS);
        // Without a submitter: no buttons; checked boxes, selected options, the file placeholder,
        // `_charset_`, dirnames, controls attached with `form=`, and disabled and datalist exclusions.
        assert_eq!(
            eval(
                &mut page,
                "var form = document.getElementById('f'); entries(new FormData(form))"
            ),
            "text=hello|dirtext=r|dirtext.dir=rtl|on=on|custom=cv|rad=r2|nonamevalue=x|hid=h|_CHARSET_=UTF-8|\
             num=12|file:file/0/application/octet-stream/|one=b|many=1|many=two|area=line1\nline2|area.dir=ltr|\
             inlegend=yes|nested=n|outside=ext"
        );
        // With a submitter, its entry appears in tree order.
        assert_eq!(
            eval(
                &mut page,
                "var fdb = entries(new FormData(form, form.querySelector('[name=btn]'))); \
                 fdb.split('|').filter(x => /^(btn|submit|isub|img)/.test(x)).join('|')"
            ),
            "btn=bv"
        );
        assert_eq!(
            eval(
                &mut page,
                "entries(new FormData(form, form.querySelector('[name=submit]'))).includes('|submit=sv|')"
            ),
            "true"
        );
        assert_eq!(
            eval(
                &mut page,
                "entries(new FormData(form, form.querySelector('[name=isub]'))).includes('isub=iv')"
            ),
            "true"
        );
        // An image button contributes its coordinates; unnamed ones use plain x and y.
        assert_eq!(
            eval(
                &mut page,
                "var img = entries(new FormData(form, form.querySelector('[name=img]'))); \
                 [img.includes('img.x=0|img.y=0'), img.includes('img=')].join()"
            ),
            "true,false"
        );
        assert_eq!(
            eval(
                &mut page,
                "var un = entries(new FormData(form, form.querySelector('[type=image]:not([name])'))); \
                 [un.includes('|x=0|y=0|'), un.endsWith('outside=ext')].join()"
            ),
            "true,true"
        );
        // Controls reflect their live state, not their attributes.
        assert_eq!(
            eval(
                &mut page,
                "form.querySelector('[name=text]').value = 'changed'; form.querySelector('[name=off]').checked = true; \
                 form.querySelector('[name=on]').checked = false; \
                 form.querySelector('[name=one]').value = 'c'; form.querySelector('[name=area]').value = 'a\\nb'; \
                 form.querySelector('[name=rad][value=r1]').checked = true; \
                 var live = entries(new FormData(form)); \
                 ['text=changed', '|off=on|', '|on=on', 'one=c', 'area=a\\nb', 'rad=r1', 'rad=r2'].map(x => live.includes(x)).join()"
            ),
            "true,true,false,true,true,true,false"
        );
        // Submitter checks: not a submit button is a TypeError; another form's button is NotFoundError.
        assert_eq!(
            eval(
                &mut page,
                "[throws(() => new FormData(form, form.querySelector('[name=text]'))), \
                  throws(() => new FormData(form, form.querySelector('[name=plain]'))), \
                  throws(() => new FormData(form, form.querySelector('[name=reset]'))), \
                  throws(() => new FormData(form, document.getElementById('gb'))), \
                  throws(() => new FormData(form, {})), throws(() => new FormData(form, 5)), \
                  new FormData(form, null).has('btn'), new FormData(form, undefined).has('btn'), \
                  throws(() => new FormData(document.getElementById('h'), form.querySelector('[name=btn]')))].join()"
            ),
            "TypeError,TypeError,TypeError,NotFoundError,TypeError,TypeError,false,false,NotFoundError"
        );
        // Another form is separate; the result is a plain FormData that can be edited.
        assert_eq!(
            eval(
                &mut page,
                "var other = new FormData(document.getElementById('g'), document.getElementById('gb')); \
                 other.append('extra', 'e'); [entries(other), new FormData(document.getElementById('h')).get('hh')].join('/')"
            ),
            "gbtn=1|extra=e/1"
        );
    });
}

#[test]
fn form_data_of_a_form_sees_a_changing_document() {
    js::on_tab_thread(|| {
        let mut page = js::page(FORM_PAGE);
        eval(&mut page, ENTRIES);
        // A control retargeted with `form=`, or removed, follows its form owner.
        assert_eq!(
            eval(
                &mut page,
                "var f = document.getElementById('f'), h = document.getElementById('h'); \
                 f.querySelector('[name=text]').setAttribute('form', 'h'); \
                 f.querySelector('[name=nested]').setAttribute('form', 'h'); \
                 f.querySelector('[name=hid]').remove(); \
                 var a = new FormData(f), b = new FormData(h); \
                 [a.has('text'), a.has('nested'), a.has('hid'), a.has('num'), entries(b)].join('/')"
            ),
            "false/false/false/true/text=hello|nested=n|hh=1"
        );
        // `disabled` toggles and a `disabled` fieldset exclude controls.
        assert_eq!(
            eval(
                &mut page,
                "f.querySelector('[name=num]').disabled = true; \
                 f.querySelector('[name=one]').setAttribute('disabled', ''); \
                 var c = new FormData(f); [c.has('num'), c.has('one'), c.has('outside')].join()"
            ),
            "false,false,true"
        );
    });
}

#[test]
fn the_search_setter_parses_the_raw_input_for_the_query_object() {
    // URL Standard §6.1 `search` setter: the list is the result of parsing
    // the given value, which the URL parser strips tabs and newlines from.
    check(&[
        (
            "var u = new URL('https://a.test/'); var sp = u.searchParams; u.search = '?a=x\\ty'; \
             [sp.get('a') === 'x\\ty', u.href === 'https://a.test/?a=xy'].join()",
            "true,true",
        ),
        // Also when `searchParams` is first read after the assignment.
        (
            "var v = new URL('https://a.test/'); v.search = '?a=x\\ty&b=1'; \
             [v.searchParams.get('a') === 'x\\ty', v.searchParams.get('b'), v.href].join('|')",
            "true|1|https://a.test/?a=xy&b=1",
        ),
        // The `href` setter parses the URL's query instead.
        (
            "var w = new URL('https://a.test/'); w.search = '?q=1\\t2'; w.href = 'https://a.test/?z=9'; \
             [w.searchParams.get('z'), w.searchParams.has('q')].join()",
            "9,false",
        ),
        // An empty value empties the list.
        (
            "var x = new URL('https://a.test/?k=v'); x.search = ''; x.searchParams.size",
            "0",
        ),
    ]);
}

#[test]
fn blob_read_methods_reject_instead_of_throwing() {
    check(&[
        (
            "window.out = []; ['text', 'arrayBuffer', 'bytes'].forEach(m => { \
               try { var r = Blob.prototype[m].call({}); out.push(r instanceof Promise); \
                     r.catch(e => out.push(m + ':' + e.name)); } \
               catch (e) { out.push('threw ' + e.name); } }); out.join()",
            "true,true,true",
        ),
        (
            "out.join()",
            "true,true,true,text:TypeError,arrayBuffer:TypeError,bytes:TypeError",
        ),
        // A full task queue rejects the promise too.
        (
            "var thrown = 'none', ps = []; \
             try { for (var i = 0; i < 100001; i++) ps.push(new Blob(['a']).text()); } \
             catch (e) { thrown = e.name; } \
             window.names = []; ps[ps.length - 1].catch(e => names.push(e.name)); \
             thrown + ':' + ps.length",
            "none:100001",
        ),
        ("names.join()", "QuotaExceededError"),
    ]);
}

#[test]
fn form_data_of_a_disabled_fieldset_takes_linear_time() {
    assert_linear(|n| {
        format!(
            "var f = document.createElement('form'); \
             f.innerHTML = '<fieldset disabled>' + '<input name=a>'.repeat({n}) + '</fieldset>'; \
             String(Array.from(new FormData(f)).length)"
        )
    });
    // The first legend is exempt from the fieldset, and what is outside it
    // still counts.
    check(&[(
        "var f = document.createElement('form'); \
         f.innerHTML = '<input name=o><fieldset disabled><legend><input name=l></legend>\
         <input name=d><legend><input name=l2></legend></fieldset>'; \
         Array.from(new FormData(f), e => e[0]).join()",
        "o,l",
    )]);
}

// ----------------------------------------------------------------------
// Hostile sizes
// ----------------------------------------------------------------------

#[test]
fn hostile_sizes_throw_instead_of_aborting() {
    check(&[
        (THROWS, "undefined"),
        // Sequences that never end are RangeErrors.
        (
            "var endless = {[Symbol.iterator]() { return {next() { return {value: ['k', 'v'], done: false}; }}; }}; \
             [throws(() => new URLSearchParams(endless)), throws(() => new Blob(endless)), \
              throws(() => new File(endless, 'n'))].join()",
            "RangeError,RangeError,RangeError",
        ),
        // A pair that never ends is bounded too.
        (
            "throws(() => new URLSearchParams([{[Symbol.iterator]() { return {next() { return {value: 'x', done: false}; }}; }}]))",
            "RangeError",
        ),
        // Deeply repeated slices share one allocation.
        (
            "var s = new Blob([new Uint8Array(1 << 20)]); for (var i = 0; i < 2000; i++) s = s.slice(1); s.size",
            "1046576",
        ),
    ]);
}

/// A text that reaches script through a promise or an iterator is no longer
/// than the strings of the language.
#[test]
fn texts_have_the_length_limit_of_strings() {
    check(&[
        ("var s = 'x'.repeat(2 ** 28), result; s.length", "268435456"),
        (
            "try { [...new Headers([['a', s], ['a', s]])] } catch (e) { String(e) }",
            "RangeError: Invalid string length",
        ),
        (
            "new Response(new Blob([s, s])).text()
                 .then(v => result = v.length, e => result = String(e)); 1",
            "1",
        ),
        ("result", "RangeError: Invalid string length"),
        (
            "new Response(new Blob(['\"', s, s, '\"'])).json()
                 .then(v => result = v.length, e => result = 'JSON ' + e); 1",
            "1",
        ),
        ("result", "JSON RangeError: Invalid string length"),
    ]);
}

/// Values that grow by one call after the other, without a way through
/// script, have the same limit.
#[test]
fn joined_values_have_the_length_limit_of_strings() {
    check(&[
        ("var s = 'x'.repeat(2 ** 28); s.length", "268435456"),
        (
            "var x = new XMLHttpRequest(); x.open('GET', 'http://a.test/');
             x.setRequestHeader('a', s);
             try { x.setRequestHeader('A', s) } catch (e) { String(e) }",
            "RangeError: Invalid string length",
        ),
        (
            "var c = document.createElement('p').classList; c.add(s);
             try { c.add('a', 'b' + s) } catch (e) { String(e) }",
            "RangeError: Invalid string length",
        ),
        // Present tokens add nothing.
        (
            "c.add(s, s, 'a'); [c.length, c.toggle(s), c.value]",
            "2,false,a",
        ),
    ]);
}
