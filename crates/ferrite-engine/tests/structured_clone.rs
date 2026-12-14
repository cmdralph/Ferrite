//! `structuredClone()` and the structured clone algorithm (HTML §2.7,
//! §8.1.3), through scripts on a real page.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::HeadlessPage;

fn page() -> HeadlessPage {
    js::page("<!doctype html><p id=p>x</p>")
}

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

/// Evaluate an expression in a function body that declares `clone`
/// (`structuredClone`) and `fails` (the `DOMException` name and code, or
/// `none`, of a call that must throw).
fn run(page: &mut HeadlessPage, body: &str) -> String {
    let source = format!(
        "(() => {{ \
         const fails = (f) => {{ try {{ f(); return 'none'; }} catch (e) {{ \
             return e instanceof DOMException ? e.name + ':' + e.code : 'js:' + e.name; }} }}; \
         {body} }})()"
    );
    eval(page, &source)
}

#[test]
fn clone_is_a_window_operation() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            eval(
                &mut p,
                "[typeof structuredClone, structuredClone.name, structuredClone.length, \
                 Object.getOwnPropertyDescriptor(window, 'structuredClone').enumerable, \
                 structuredClone.call(undefined, 3)].join()"
            ),
            "function,structuredClone,1,true,3"
        );
        assert_eq!(
            run(
                &mut p,
                "return [fails(() => structuredClone()), fails(() => structuredClone.call(5, 1)), \
                 fails(() => structuredClone(1, 5)), fails(() => structuredClone(1, null)), \
                 fails(() => structuredClone(1, { transfer: 5 })), \
                 fails(() => structuredClone(1, { transfer: [1] }))].join()"
            ),
            "js:TypeError,js:TypeError,js:TypeError,none,js:TypeError,js:TypeError"
        );
        // An empty transfer list is fine; a non-empty one is not supported.
        assert_eq!(
            run(
                &mut p,
                "const b = new ArrayBuffer(4); \
                 return [structuredClone(7, { transfer: [] }), structuredClone(7, {}), \
                 structuredClone(7, undefined), structuredClone(7, { transfer: undefined }), \
                 fails(() => structuredClone(b, { transfer: [b] })), b.byteLength].join()"
            ),
            "7,7,7,7,DataCloneError:25,4"
        );
    });
}

#[test]
fn primitives_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const c = structuredClone; \
                 return [c(undefined) === undefined, c(null) === null, c(true), c(false), c(42), \
                 c('héllo \\u{1F600}'), c(''), c(NaN) !== c(NaN), Object.is(c(-0), -0), \
                 c(Infinity), c(1e300), c(2n ** 80n) === 2n ** 80n, c(-5n) === -5n, c(0n) === 0n, \
                 typeof c(10n)].join()"
            ),
            "true,true,true,false,42,héllo \u{1F600},,true,true,Infinity,1e+300,true,true,true,bigint"
        );
        // Very large and negative BigInts keep every digit.
        assert_eq!(
            run(
                &mut p,
                "const big = -(2n ** 5000n) + 12345n; return structuredClone(big) === big"
            ),
            "true"
        );
    });
}

#[test]
fn wrapper_objects_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const b = structuredClone(new Boolean(false)); \
                 const n = structuredClone(new Number(-0)); \
                 const s = structuredClone(new String('abc')); \
                 const i = structuredClone(Object(7n)); \
                 return [typeof b, b.valueOf(), b instanceof Boolean, typeof n, Object.is(n.valueOf(), -0), \
                 typeof s, s.length, s.valueOf(), s instanceof String, typeof i, i.valueOf() === 7n].join()"
            ),
            "object,false,true,object,true,object,3,abc,true,object,true"
        );
        // A Symbol wrapper cannot be cloned.
        assert_eq!(
            run(
                &mut p,
                "return fails(() => structuredClone(Object(Symbol('s'))))"
            ),
            "DataCloneError:25"
        );
    });
}

#[test]
fn dates_and_regexps_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const d = new Date(1234567890123); const c = structuredClone(d); \
                 const bad = structuredClone(new Date(NaN)); \
                 return [c !== d, c instanceof Date, c.getTime(), isNaN(bad.getTime()), \
                 Object.getPrototypeOf(c) === Date.prototype].join()"
            ),
            "true,true,1234567890123,true,true"
        );
        assert_eq!(
            run(
                &mut p,
                "const r = /a\\/b[c-d]+/dgimsuy; r.lastIndex = 3; \
                 const c = structuredClone(r); \
                 const v = structuredClone(new RegExp('[\\\\p{L}--[a-z]]', 'v')); \
                 return [c !== r, c instanceof RegExp, c.flags, c.lastIndex, \
                 c.test('A/BC'), v.flags, v.unicodeSets, \
                 structuredClone(new RegExp('/')).source === new RegExp('/').source, \
                 structuredClone(/(?:)/).source, structuredClone(structuredClone(r)).source === c.source, \
                 c.source === r.source, structuredClone(/[/]\\\\\\//).test('/\\\\/')].join()"
            ),
            "true,true,dgimsuy,0,true,v,true,true,(?:),true,true,true"
        );
        // The page cannot change what a RegExp is cloned from.
        assert_eq!(
            run(
                &mut p,
                "const r = /x/gi; \
                 Object.defineProperty(r, 'flags', { value: 'zzz' }); \
                 Object.defineProperty(r, 'global', { value: false }); \
                 Object.defineProperty(r, 'source', { value: 'wrong' }); \
                 const sticky = Object.getOwnPropertyDescriptor(RegExp.prototype, 'sticky'); \
                 Object.defineProperty(RegExp.prototype, 'sticky', { get() { throw new Error('ran'); } }); \
                 const c = structuredClone(r); \
                 Object.defineProperty(RegExp.prototype, 'sticky', sticky); \
                 return c.source + c.flags"
            ),
            "xgi"
        );
    });
}

#[test]
fn binary_data_survives_and_views_share_their_buffer() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const buf = new ArrayBuffer(8); const u8 = new Uint8Array(buf); \
                 u8.set([1, 2, 3, 4, 5, 6, 7, 8]); \
                 const c = structuredClone(buf); \
                 u8[0] = 99; \
                 return [c !== buf, c.byteLength, new Uint8Array(c).join('')].join()"
            ),
            "true,8,12345678"
        );
        assert_eq!(
            run(
                &mut p,
                "const buf = new ArrayBuffer(16); \
                 new Uint8Array(buf).forEach((_, i, a) => { a[i] = i; }); \
                 const f = new Float64Array(buf, 8, 1); \
                 const dv = new DataView(buf, 2, 6); \
                 const i16 = new Int16Array(buf, 4, 2); \
                 const o = structuredClone({ buf, f, dv, i16, again: buf }); \
                 o.f[0] = 0; \
                 return [o.buf !== buf, o.again === o.buf, o.f.buffer === o.buf, o.dv.buffer === o.buf, \
                 o.i16.buffer === o.buf, o.f.byteOffset, o.f.length, o.dv.byteOffset, o.dv.byteLength, \
                 o.i16.byteOffset, o.i16.length, o.i16 instanceof Int16Array, o.dv instanceof DataView, \
                 new Uint8Array(o.buf).slice(8).join('-'), o.dv.getUint8(0)].join()"
            ),
            "true,true,true,true,true,8,1,2,6,4,2,true,true,0-0-0-0-0-0-0-0,2"
        );
        // Every element type.
        assert_eq!(
            run(
                &mut p,
                "const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, \
                 Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array]; \
                 return kinds.map((K) => { \
                   const a = new K(3); for (let i = 0; i < 3; i++) a[i] = typeof a[0] === 'bigint' ? BigInt(i + 1) : i + 1; \
                   const c = structuredClone(a); \
                   return (c instanceof K) + ':' + c.join('+'); }).join()"
            ),
            "true:1+2+3,true:1+2+3,true:1+2+3,true:1+2+3,true:1+2+3,true:1+2+3,true:1+2+3,\
             true:1+2+3,true:1+2+3,true:1+2+3,true:1+2+3"
        );
        // Shared buffers cannot be cloned.
        assert_eq!(
            run(
                &mut p,
                "return fails(() => structuredClone(new SharedArrayBuffer(4)))"
            ),
            "DataCloneError:25"
        );
    });
}

#[test]
fn arrays_keep_holes_and_extra_properties() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const a = [1, , 3]; a.extra = 'x'; a[10] = 'ten'; \
                 const c = structuredClone(a); \
                 return [c !== a, Array.isArray(c), c.length, 1 in c, Object.keys(c).join('|'), c.extra, \
                 Object.getPrototypeOf(c) === Array.prototype].join()"
            ),
            "true,true,11,false,0|2|10|extra,x,true"
        );
        assert_eq!(
            run(
                &mut p,
                "const a = []; a.length = 4294967295; a[7] = 1; \
                 const c = structuredClone(a); \
                 return [c.length, Object.keys(c).join(), 0 in c].join()"
            ),
            "4294967295,7,false"
        );
        assert_eq!(
            run(
                &mut p,
                "return structuredClone([[1, [2, [3]]], [], [[]]]).toString() + '|' + JSON.stringify(structuredClone([[1, [2]], { a: [3] }]))"
            ),
            "1,2,3,,|[[1,[2]],{\"a\":[3]}]"
        );
    });
}

#[test]
fn objects_keep_own_enumerable_string_properties_in_order() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const sym = Symbol('s'); \
                 class Point { constructor() { this.x = 1; this.y = 2; } norm() { return 1; } } \
                 const o = Object.assign(new Point(), { b: 1, 2: 'two', a: 3, 1: 'one', [sym]: 4 }); \
                 Object.defineProperty(o, 'hidden', { value: 5, enumerable: false }); \
                 Object.prototype.inherited = 'no'; \
                 const c = structuredClone(o); \
                 delete Object.prototype.inherited; \
                 return [Object.keys(c).join(), Object.getOwnPropertySymbols(c).length, 'hidden' in c, \
                 'inherited' in c, c instanceof Point, Object.getPrototypeOf(c) === Object.prototype, \
                 typeof c.norm].join('|')"
            ),
            "1,2,x,y,b,a|0|false|false|false|true|undefined"
        );
        // The clone is independent and has ordinary properties.
        assert_eq!(
            run(
                &mut p,
                "const o = { n: { m: 1 } }; const c = structuredClone(o); c.n.m = 2; \
                 const d = Object.getOwnPropertyDescriptor(c, 'n'); \
                 return [o.n.m, c.n.m, d.writable, d.enumerable, d.configurable].join()"
            ),
            "1,2,true,true,true"
        );
        assert_eq!(
            run(
                &mut p,
                "const c = structuredClone(Object.create(null, { k: { value: 1, enumerable: true } })); \
                 return [c.k, Object.getPrototypeOf(c) === Object.prototype].join()"
            ),
            "1,true"
        );
    });
}

#[test]
fn clone_creates_properties_without_running_setters() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "let ran = 0; \
                 Object.defineProperty(Object.prototype, 'trap', { set(v) { ran++; }, configurable: true }); \
                 Object.defineProperty(Array.prototype, '0', { set(v) { ran++; }, configurable: true }); \
                 const src = JSON.parse('{\"__proto__\": {\"x\": 1}, \"trap\": 5}'); \
                 const c = structuredClone([src]); \
                 delete Object.prototype.trap; delete Array.prototype[0]; \
                 return [ran, Object.keys(c[0]).join(), Object.getPrototypeOf(c[0]) === Object.prototype, \
                 c[0].trap, c[0].x, Object.getOwnPropertyDescriptor(c[0], '__proto__').value.x].join()"
            ),
            "0,__proto__,trap,true,5,,1"
        );
        // Map and Set entries are added without Map.prototype.set / Set.prototype.add.
        assert_eq!(
            run(
                &mut p,
                "const set = Map.prototype.set, add = Set.prototype.add; let ran = 0; \
                 const source = new Map([[1, new Set([2])]]); \
                 Map.prototype.set = function () { ran++; return set.apply(this, arguments); }; \
                 Set.prototype.add = function () { ran++; return add.apply(this, arguments); }; \
                 const c = structuredClone(source); \
                 Map.prototype.set = set; Set.prototype.add = add; \
                 return [ran, c.get(1).has(2)].join()"
            ),
            "0,true"
        );
    });
}

#[test]
fn getters_run_in_order_and_errors_propagate() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const log = []; \
                 const o = { get a() { log.push('a'); return { n: 1 }; }, \
                             get b() { log.push('b'); delete this.c; return 2; }, \
                             get c() { log.push('c'); return 3; }, \
                             get d() { log.push('d'); return { get e() { log.push('e'); return 5; } }; } }; \
                 const c = structuredClone(o); \
                 return [log.join(''), Object.keys(c).join(''), JSON.stringify(c), \
                 Object.getOwnPropertyDescriptor(c, 'a').get].join('|')"
            ),
            "abde|abd|{\"a\":{\"n\":1},\"b\":2,\"d\":{\"e\":5}}|"
        );
        assert_eq!(
            run(
                &mut p,
                "const err = new RangeError('from getter'); \
                 try { structuredClone({ get x() { throw err; } }); return 'no'; } \
                 catch (e) { return e === err; }"
            ),
            "true"
        );
        // A getter may also add a property after the keys were read: not cloned.
        assert_eq!(
            run(
                &mut p,
                "const o = { get a() { this.late = 1; return 1; } }; \
                 return Object.keys(structuredClone(o)).join()"
            ),
            "a"
        );
    });
}

#[test]
fn shared_references_and_cycles_are_preserved() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const shared = { v: 1 }; \
                 const o = { a: shared, b: [shared, shared], self: null }; o.self = o; \
                 o.b.push(o.b); \
                 const c = structuredClone(o); \
                 return [c.a === c.b[0], c.b[0] === c.b[1], c.self === c, c.b[2] === c.b, c.a !== shared, \
                 c !== o].join()"
            ),
            "true,true,true,true,true,true"
        );
        assert_eq!(
            run(
                &mut p,
                "const m = new Map(); const s = new Set(); \
                 m.set(m, s); m.set('s', s); s.add(m); s.add(s); \
                 const c = structuredClone(m); \
                 const cs = c.get('s'); \
                 return [c.get(c) === cs, cs.has(c), cs.has(cs), c.size, cs.size, c !== m].join()"
            ),
            "true,true,true,2,2,true"
        );
        // A value met twice in one call is cloned once.
        assert_eq!(
            run(
                &mut p,
                "const d = new Date(5); const r = structuredClone([d, d, { d }]); \
                 return [r[0] === r[1], r[2].d === r[0]].join()"
            ),
            "true,true"
        );
    });
}

#[test]
fn maps_and_sets_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const key = { k: 1 }; \
                 const m = new Map([[key, 'object key'], ['s', { deep: [1, 2] }], [NaN, 'nan'], [2n, 'big']]); \
                 const c = structuredClone(m); \
                 const ck = [...c.keys()]; \
                 return [c !== m, c instanceof Map, c.size, typeof ck[0], ck[0] !== key, ck[0].k, c.get(ck[0]), \
                 c.get('s').deep.join('+'), c.get(NaN), c.get(2n), ck.length].join()"
            ),
            "true,true,4,object,true,1,object key,1+2,nan,big,4"
        );
        assert_eq!(
            run(
                &mut p,
                "const s = new Set([1, 'two', { three: 3 }, 4n, undefined, null]); \
                 const c = structuredClone(s); const v = [...c]; \
                 return [c instanceof Set, c.size, v[0], v[1], v[2].three, v[3] === 4n, \
                 v[4] === undefined, v[5] === null, c.has(undefined)].join()"
            ),
            "true,6,1,two,3,true,true,true,true"
        );
        // Subclasses clone as the base type; extra properties of a Map are not kept.
        assert_eq!(
            run(
                &mut p,
                "class M extends Map {} const m = new M([[1, 2]]); m.extra = 1; \
                 const c = structuredClone(m); \
                 return [c instanceof Map, c.constructor === Map, c.get(1), c.extra].join()"
            ),
            "true,true,2,"
        );
    });
}

/// Deleting an entry while an iterator is live leaves a hole in Boa's
/// table; cloning steps over it.
#[test]
fn maps_and_sets_with_entries_deleted_during_iteration_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const m = new Map([['a', 1], ['b', 2], ['c', 3]]); const it = m.keys(); \
                 m.delete(it.next().value); const c = structuredClone(m); \
                 history.replaceState(m, ''); \
                 return [c.size, c.has('a'), [...c].join('+'), history.state.size].join()"
            ),
            "2,false,b,2+c,3,2"
        );
        assert_eq!(
            run(
                &mut p,
                "const s = new Set([1, 2, 3]); const it = s.values(); \
                 s.delete(it.next().value); return [...structuredClone(s)].join()"
            ),
            "2,3"
        );
        assert_eq!(
            run(
                &mut p,
                "const m = new Map([['a', 1], ['b', 2]]); let n; \
                 m.forEach((v, k) => { if (k === 'a') { m.delete('a'); n = structuredClone(m).size; } }); \
                 return n"
            ),
            "1"
        );
    });
}

#[test]
fn errors_keep_name_and_message() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const kinds = [Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError]; \
                 return kinds.map((K) => { \
                   const e = new K('msg ' + K.name); const c = structuredClone(e); \
                   return [c !== e, c instanceof K, c.name, c.message, \
                           Object.getOwnPropertyDescriptor(c, 'message').enumerable].join(':'); }).join('/')"
            ),
            [
                "Error",
                "EvalError",
                "RangeError",
                "ReferenceError",
                "SyntaxError",
                "TypeError",
                "URIError"
            ]
            .iter()
            .map(|n| format!("true:true:{n}:msg {n}:false"))
            .collect::<Vec<_>>()
            .join("/")
        );
        assert_eq!(
            run(
                &mut p,
                "const e = new Error(); \
                 const c = structuredClone(e); \
                 const custom = new Error('x'); custom.name = 'Weird'; \
                 const cc = structuredClone(custom); \
                 const sub = new (class MyError extends TypeError {})('sub'); \
                 const cs = structuredClone(sub); \
                 const noMsg = new Error('gone'); delete noMsg.message; \
                 return [Object.prototype.hasOwnProperty.call(c, 'message'), c.message, \
                 cc.name, cc instanceof Error, cc.message, cs.name, cs instanceof TypeError, \
                 Object.prototype.hasOwnProperty.call(structuredClone(noMsg), 'message')].join()"
            ),
            "false,,Error,true,x,TypeError,true,false"
        );
        assert_eq!(
            run(
                &mut p,
                "const e = new Error('inner'); e.extra = 1; e.cause = new Error('c'); \
                 const c = structuredClone({ e }); \
                 return [c.e.extra, c.e.cause, typeof c.e.stack].join()"
            ),
            ",,string"
        );
    });
}

#[test]
fn values_that_cannot_be_cloned_throw_data_clone_error() {
    js::on_tab_thread(|| {
        let mut p = page();
        let cases = [
            "() => 1",
            "function f() {}",
            "class K {}",
            "Math.max",
            "Symbol('s')",
            "Symbol.iterator",
            "document",
            "document.getElementById('p')",
            "document.createTextNode('t')",
            "window",
            "document.getElementById('p').classList",
            "new Event('e')",
            "new Promise(() => {})",
            "new WeakMap()",
            "new WeakSet()",
            "new Proxy({}, {})",
            "new Proxy([], {})",
            "(function () { return arguments; })()",
            "[1, () => 2]",
            "{ nested: { fn() {} } }",
            "new Map([[1, () => 1]])",
            "new Set([Symbol()])",
            "(function* () {})()",
        ];
        for case in cases {
            let source = format!(
                "const v = ({case}); \
                 let r; try {{ structuredClone(v); r = 'cloned'; }} catch (e) {{ \
                   r = [e instanceof DOMException, e.name, e.code, typeof e.message].join(); }} return r;"
            );
            assert_eq!(
                run(&mut p, &source),
                "true,DataCloneError,25,string",
                "case {case}"
            );
        }
        // The error carries a message and is a DOMException of this realm.
        assert_eq!(
            run(
                &mut p,
                "try { structuredClone(() => 1); } catch (e) { return [e.message.length > 0, \
                 Object.getPrototypeOf(e) === DOMException.prototype].join(); }"
            ),
            "true,true"
        );
    });
}

#[test]
fn page_replacements_of_builtins_do_not_affect_cloning() {
    js::on_tab_thread(|| {
        let mut p = page();
        assert_eq!(
            run(
                &mut p,
                "const isArray = Array.isArray, keys = Object.keys, stringify = JSON.stringify; \
                 Array.isArray = () => false; Object.keys = () => []; JSON.stringify = () => 'x'; \
                 Object.defineProperty(Object.prototype, 'constructor', { value: Map, configurable: true, writable: true }); \
                 const c = structuredClone({ a: [1, 2], d: new Date(1) }); \
                 Array.isArray = isArray; Object.keys = keys; JSON.stringify = stringify; \
                 return [Array.isArray(c.a), c.a.length, c.d instanceof Date, c.d.getTime()].join()"
            ),
            "true,2,true,1"
        );
    });
}

#[test]
fn deep_nesting_does_not_recurse() {
    js::on_tab_thread(|| {
        let mut p = page();
        // A million nested arrays (and objects, maps, sets) clone, and walking
        // the result finds every level.
        assert_eq!(
            run(
                &mut p,
                "let a = []; for (let i = 0; i < 1000000; i++) a = [a]; \
                 const c = structuredClone(a); \
                 let depth = 0, x = c; while (x.length) { x = x[0]; depth++; } \
                 return [depth, c !== a].join()"
            ),
            "1000000,true"
        );
        assert_eq!(
            run(
                &mut p,
                "let a = {}; for (let i = 0; i < 100000; i++) a = { o: a, m: new Map([[1, a]]), s: new Set([a]) }; \
                 const c = structuredClone(a); \
                 let depth = 0, x = c; while (x.o) { x = x.o; depth++; } \
                 return [depth, c.m.get(1) === c.o, c.s.has(c.o)].join()"
            ),
            "100000,true,true"
        );
    });
}

#[test]
fn oversized_values_are_refused() {
    js::on_tab_thread(|| {
        let mut p = page();
        // More than 256 MiB of binary data (the buffers are not even copied).
        assert_eq!(
            run(
                &mut p,
                "return [fails(() => structuredClone(new ArrayBuffer(300 << 20))), \
                 fails(() => structuredClone([new ArrayBuffer(100 << 20), new ArrayBuffer(100 << 20), \
                                              new ArrayBuffer(100 << 20)])), \
                 structuredClone(new ArrayBuffer(1 << 20)).byteLength].join()"
            ),
            "DataCloneError:25,DataCloneError:25,1048576"
        );
        // More than ten million records.
        assert_eq!(
            run(
                &mut p,
                "return fails(() => structuredClone(new Array(10500000).fill(0)))"
            ),
            "DataCloneError:25"
        );
    });
}

#[test]
fn honest_values_within_the_limit_still_clone() {
    js::on_tab_thread(|| {
        let mut p = page();
        // Snapshots of containers count against the limit, but a value that
        // fits it clones: a Map sharing a 1 MiB string between entries, a Set
        // of distinct large strings, and a 1 MiB key and value.
        assert_eq!(
            run(
                &mut p,
                "const s = 'x'.repeat(1 << 20), m = new Map(); \
                 for (let i = 0; i < 20; i++) m.set(i, s); \
                 const set = new Set(); for (let i = 0; i < 20; i++) set.add(s + i); \
                 const o = { [s]: 1, big: s }; \
                 const c = structuredClone({ m, set, o }); \
                 return [c.m.size, c.m.get(19).length, c.set.size, Object.keys(c.o)[0].length, \
                         c.o.big.length].join();"
            ),
            "20,1048576,20,1048576,1048576"
        );
    });
}

#[test]
fn resizable_buffers_and_length_tracking_views_survive() {
    js::on_tab_thread(|| {
        let mut p = page();
        // A resizable buffer keeps its maximum and can grow in the clone.
        assert_eq!(
            run(
                &mut p,
                "const b = new ArrayBuffer(8, { maxByteLength: 16 }); \
                 new Uint8Array(b).set([1, 2, 3, 4, 5, 6, 7, 8]); \
                 const c = structuredClone(b); \
                 const before = [c.resizable, c.maxByteLength, c.byteLength].join(); \
                 c.resize(16); \
                 return [before, c.byteLength, new Uint8Array(c).join('')].join('|')"
            ),
            "true,16,8|16|1234567800000000"
        );
        // A fixed-length buffer stays fixed.
        assert_eq!(
            run(
                &mut p,
                "const c = structuredClone(new ArrayBuffer(8)); \
                 return [c.resizable, c.maxByteLength, fails(() => c.resize(4))].join()"
            ),
            "false,8,js:TypeError"
        );
        // A length-tracking typed array tracks the clone's buffer; a view
        // with an explicit length stays fixed.
        assert_eq!(
            run(
                &mut p,
                "const b = new ArrayBuffer(8, { maxByteLength: 16 }); \
                 const o = structuredClone({ b, t: new Uint8Array(b), t2: new Uint16Array(b, 2), \
                                             f: new Uint8Array(b, 0, 4) }); \
                 const before = [o.t.length, o.t2.length, o.f.length].join(); \
                 o.b.resize(16); \
                 return [before, o.t.length, o.t2.length, o.f.length, o.t.buffer === o.b].join('|')"
            ),
            "8,3,4|16|7|4|true"
        );
        // A view out of bounds, or a DataView on a resizable buffer (whether
        // it tracks the length cannot be told), is a DataCloneError.
        assert_eq!(
            run(
                &mut p,
                "const b = new ArrayBuffer(8, { maxByteLength: 16 }); \
                 const v = new Uint8Array(b, 0, 8); b.resize(4); \
                 return [fails(() => structuredClone(v)), \
                         fails(() => structuredClone(new DataView(new ArrayBuffer(8, { maxByteLength: 16 }))))].join()"
            ),
            "DataCloneError:25,DataCloneError:25"
        );
    });
}

#[test]
fn snapshots_of_shared_strings_count_against_the_limit() {
    js::on_tab_thread(|| {
        let mut p = page();
        // One 4 MiB string shared by many Map entries or nested keys: the copies
        // the serializer holds pass 256 MiB long before the value has been
        // visited, so it is refused up front. A getter at the end of the
        // walk (a tripwire) must never run: a serializer that copies every
        // string first and charges them as it visits only fails after
        // reaching it, with the getter's error and the copies alive.
        assert_eq!(
            run(
                &mut p,
                "const trip = { get g() { throw new Error('ran'); } }; \
                 const s = 'x'.repeat(4 << 20), m = new Map([[trip, 0]]); \
                 for (let i = 0; i < 100; i++) m.set(i, s); \
                 const K = 'k'.repeat(4 << 20); let o = trip; \
                 for (let i = 0; i < 100; i++) o = { a: o, [K]: 0 }; \
                 return [fails(() => structuredClone(m)), fails(() => structuredClone(o)), \
                         fails(() => history.pushState(o, ''))].join()"
            ),
            "DataCloneError:25,DataCloneError:25,DataCloneError:25"
        );
    });
}

#[test]
fn a_string_near_the_limit_is_charged_once() {
    js::on_tab_thread(|| {
        let mut p = page();
        // 130 MiB is just over half the limit: a snapshot share that is
        // charged again when its entry is visited would be refused.
        assert_eq!(
            run(
                &mut p,
                "const s = 'x'.repeat(130 << 20); \
                 const m = structuredClone(new Map([[1, s]])); \
                 const l1 = m.get(1).length; \
                 const set = structuredClone(new Set([s])); \
                 const l2 = [...set][0].length; \
                 const o = structuredClone({ [s]: 1 }); \
                 const l3 = Object.keys(o)[0].length; \
                 return [l1, l2, l3, fails(() => structuredClone(new Map([[1, s], [2, s]]))), \
                         fails(() => structuredClone([s, s]))].join()"
            ),
            "136314880,136314880,136314880,DataCloneError:25,DataCloneError:25"
        );
    });
}
