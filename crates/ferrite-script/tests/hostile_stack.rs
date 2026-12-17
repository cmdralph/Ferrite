//! No script can end the process by overflowing the native stack or by
//! asking for an allocation of its own choosing: the constructs that did so
//! before Boa was patched (vendor/README.md). A regression does not fail a
//! test here, it aborts the test process.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Instant;

use common::{
    TAB_NATIVE_STACK, eval, eval_err_message, eval_num, eval_str, on_tab_thread, realm,
    realm_with_limits,
};
use ferrite_script::{
    CallArgs, ErrorKind, Limits, MAX_STRING_LENGTH, Realm, ScriptOrigin, Throw, Value,
};

/// How a script ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// "RangeError: Maximum call stack size exceeded".
    Overflow,
    /// A RangeError.
    TooLarge,
    /// A TypeError.
    Type,
    /// [`End::Overflow`] on a small stack; a larger one may suffice (more
    /// levels take Boa quadratic time to build).
    Deep,
    /// No error.
    Fine,
}

use End::{Deep, Fine, Overflow, TooLarge, Type};

/// Native recursion a script chooses the depth of.
const RECURSIONS: &[(&str, End, &str)] = &[
    // The prototype chain, in all four dispatchers.
    (
        "prototype chain: get",
        Overflow,
        "let o = {}; for (let i = 0; i < 1e5; i++) o = Object.create(o); o.x",
    ),
    (
        "prototype chain: has",
        Overflow,
        "let o = {}; for (let i = 0; i < 2e5; i++) o = Object.create(o); 'x' in o",
    ),
    (
        "prototype chain: set",
        Overflow,
        "let o = {}; for (let i = 0; i < 1e5; i++) o = Object.create(o); o.x = 1",
    ),
    (
        "prototype chain: try_get",
        Overflow,
        "let o = {}; for (let i = 0; i < 1e5; i++) o = Object.create(o); Object.defineProperty({}, 'a', o)",
    ),
    // Proxies without traps.
    (
        "proxy chain: get",
        Overflow,
        "let p = {}; for (let i = 0; i < 2e5; i++) p = new Proxy(p, Object.create(null)); p.x",
    ),
    (
        "proxy chain: keys",
        Overflow,
        "let p = {}; for (let i = 0; i < 2e5; i++) p = new Proxy(p, Object.create(null)); Object.keys(p)",
    ),
    (
        "proxy chain: getPrototypeOf",
        Overflow,
        "let p = {}; for (let i = 0; i < 2e5; i++) p = new Proxy(p, Object.create(null)); Object.getPrototypeOf(p)",
    ),
    (
        "proxy chain: isExtensible",
        Overflow,
        "let p = {}; for (let i = 0; i < 2e5; i++) p = new Proxy(p, Object.create(null)); Object.isExtensible(p)",
    ),
    (
        "proxy chain: delete",
        Overflow,
        "let p = {}; for (let i = 0; i < 2e5; i++) p = new Proxy(p, Object.create(null)); delete p.x",
    ),
    (
        "proxy chain: call",
        Fine,
        "let p = function () {}; for (let i = 0; i < 1e5; i++) p = new Proxy(p, Object.create(null)); p()",
    ),
    (
        "proxy chain: construct",
        Overflow,
        "let p = function () {}; for (let i = 0; i < 1e5; i++) p = new Proxy(p, Object.create(null)); new p()",
    ),
    (
        "proxy chain: handlers",
        Overflow,
        "let h = {}; for (let i = 0; i < 1e5; i++) h = new Proxy({}, h); h.x",
    ),
    (
        "proxy cycle: handler",
        Overflow,
        "let h = {}; let p = new Proxy({}, h); Object.setPrototypeOf(h, p); p.x",
    ),
    (
        "proxy cycle: prototype",
        Overflow,
        "let a = {}; Object.setPrototypeOf(a, new Proxy(a, {})); a.x",
    ),
    // Natives that call natives.
    (
        "Function.prototype.call",
        Overflow,
        "const c = Function.prototype.call; Reflect.apply(c, c, Array(2e4).fill(c))",
    ),
    (
        "Reflect as proxy handler",
        Overflow,
        "let p = {}; for (let i = 0; i < 1e5; i++) p = new Proxy(p, Reflect); p.x",
    ),
    (
        "bound functions: call",
        Fine,
        "let f = function () {}; for (let i = 0; i < 1e5; i++) { f = f.bind(); Object.defineProperty(f, 'name', { value: '' }); } f()",
    ),
    (
        "bound functions: construct",
        Fine,
        "let f = function () {}; for (let i = 0; i < 1e5; i++) { f = f.bind(); Object.defineProperty(f, 'name', { value: '' }); } new f()",
    ),
    (
        "RegExp.prototype.toString",
        Overflow,
        "let r = /x/; for (let i = 0; i < 1e5; i++) r = { toString: RegExp.prototype.toString, source: r, flags: '' }; '' + r",
    ),
    (
        "Error.prototype.toString",
        Overflow,
        "let e = ''; for (let i = 0; i < 1e5; i++) e = { toString: Error.prototype.toString, message: e }; '' + e",
    ),
    (
        "nested arrays: toString",
        Overflow,
        "let a = []; for (let i = 0; i < 1e5; i++) a = [a]; '' + a",
    ),
    (
        "cyclic array: toLocaleString",
        Overflow,
        "let b = []; b[0] = b; b.toLocaleString()",
    ),
    (
        "iterator helpers: next",
        Overflow,
        "let it = [1].values(); for (let i = 0; i < 1e5; i++) it = it.map(x => x); it.next()",
    ),
    (
        "iterator helpers: return",
        Overflow,
        "let it = [1].values(); for (let i = 0; i < 1e5; i++) it = it.map(x => x); it.return()",
    ),
    (
        "JSON.stringify",
        Overflow,
        "let a = []; for (let i = 0; i < 1e6; i++) a = [a]; JSON.stringify(a)",
    ),
    (
        "JSON.stringify: objects",
        Overflow,
        "let a = {}; for (let i = 0; i < 1e6; i++) a = { a }; JSON.stringify(a)",
    ),
    (
        "JSON.parse: reviver",
        Overflow,
        "JSON.parse('[0,0]', function (k, v) { if (k === '0') this[1] = this; return v; })",
    ),
    ("flat", Overflow, "let a = []; a[0] = a; a.flat(Infinity)"),
    (
        "instanceof",
        Overflow,
        "let f = function () {}; for (let i = 0; i < 1e5; i++) { f = f.bind(); Object.defineProperty(f, 'name', { value: '' }); } ({}) instanceof f",
    ),
    (
        "instanceof without natives",
        Deep,
        "let f = function () {}; for (let i = 0; i < 3e4; i++) { f = Function.prototype.bind.call(f); Object.setPrototypeOf(f, null); } ({}) instanceof f",
    ),
    // Bytecode entered from natives.
    (
        "toString within join",
        Overflow,
        "const o = { toString() { return [[[[o]]]].join() + { toString: o.toString }; } }; String(o)",
    ),
    ("map", Overflow, "function f() { return [0].map(f); } f()"),
    (
        "getter",
        Overflow,
        "var o = { get x() { return this.x; } }; o.x",
    ),
    ("constructors", Overflow, "class A { x = new A(); } new A()"),
    (
        "nested yield*",
        Overflow,
        "function* w(g) { yield* g; } let g = (function* () { yield 1; })(); for (let i = 0; i < 5000; i++) g = w(g); g.next()",
    ),
    ("calls", Overflow, "function f() { return f() + 1; } f()"),
    // Direct eval, which is not a call.
    (
        // The bound on nested scopes may end it first.
        "direct eval",
        TooLarge,
        "(function (eval, s) { eval(s); })(eval, 'eval(s)')",
    ),
    (
        "scopes nested by direct eval",
        TooLarge,
        "const s = '(s)=>eval(s)'; let f = eval(s); for (let i = 0; i < 1e5; i++) f = f(s); f = null",
    ),
    // Recursion that is now a loop.
    (
        "Array.isArray of proxies",
        Fine,
        "let p = []; for (let i = 0; i < 2e5; i++) p = new Proxy(p, {}); Array.isArray(p)",
    ),
    (
        "concat of proxies",
        Overflow,
        "let p = []; for (let i = 0; i < 2e5; i++) p = new Proxy(p, {}); [].concat(p)",
    ),
    (
        "GetFunctionRealm of bound functions",
        Fine,
        "let f = function () {}; for (let i = 0; i < 1e5; i++) { f = f.bind(); Object.defineProperty(f, 'name', { value: '' }); Object.setPrototypeOf(f, Function.prototype); } Object.defineProperty(f, 'prototype', { value: 1 }); Reflect.construct(Array, [], f)",
    ),
    // Displaying a value in an error message.
    (
        "display of nested objects",
        Type,
        "let o = {}; for (let i = 0; i < 1e5; i++) o = { a: o }; Function.prototype.call.call(o)",
    ),
    (
        "display of nested objects in apply",
        Type,
        "let o = {}; for (let i = 0; i < 1e5; i++) o = { a: o }; Function.prototype.apply.call(o)",
    ),
    (
        "display of a cyclic error",
        Type,
        "let e = new Error(''); e.message = e; Function.prototype.call.call(e)",
    ),
    (
        "display of nested promises",
        Type,
        "let p = Promise.reject(0); for (let i = 0; i < 1e5; i++) p = Promise.reject(p); Function.prototype.call.call(p)",
    ),
    // Strings.
    (
        "slices of slices",
        Fine,
        "let s = 'x'.repeat(2e6); for (let i = 0; i < 1e6; i++) s = s.slice(1); s = null",
    ),
    (
        "trims of slices",
        Fine,
        "let s = ' x'.repeat(1e6); for (let i = 0; i < 9e5; i++) s = s.slice(1).trim(); s = null",
    ),
    // Regular expressions.
    (
        "regular expression alternatives",
        TooLarge,
        "new RegExp('a|'.repeat(110000))",
    ),
    (
        "regular expression alternatives: compile",
        TooLarge,
        "/a/.compile('a|'.repeat(1e6))",
    ),
    (
        "regular expression alternatives: match",
        TooLarge,
        "'x'.match('a|'.repeat(1e6))",
    ),
    (
        "regular expression alternatives: search",
        TooLarge,
        "'x'.search('a|'.repeat(1e6))",
    ),
    (
        "regular expression alternatives: matchAll",
        TooLarge,
        "'x'.matchAll('a|'.repeat(1e6))",
    ),
];

/// Allocations a script chooses the size of.
const ALLOCATIONS: &[(&str, End, &str)] = &[
    ("join", TooLarge, "[].join.call({ length: 2 ** 53 - 1 })"),
    (
        "join of a long array",
        TooLarge,
        "new Array(2 ** 32 - 1).join()",
    ),
    (
        "toLocaleString",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); Array.prototype.toLocaleString.call({ length: 2 ** 53 - 1, 0: s, 1: s, 2: s })",
    ),
    (
        "sort",
        Fine,
        "let n = 0; try { [].sort.call(new Proxy({ length: 2 ** 53 - 1 }, { has() { if (n++ > 10) throw 1; return false; } })); } catch (e) { if (e !== 1) throw e; }",
    ),
    (
        "JSON.stringify of a long array-like",
        Fine,
        "let n = 0; try { JSON.stringify(new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 28 - 12; if (n++ > 10) throw 1; } })); } catch (e) { if (e !== 1) throw e; }",
    ),
    // The levels around an array or object count, too: no element is visited.
    (
        "JSON.stringify of a long array-like in another array",
        TooLarge,
        "JSON.stringify([[new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 28 - 12; if (k !== 'toJSON') throw 1; } })]])",
    ),
    (
        "toLocaleString of a long array-like in another one",
        TooLarge,
        "let inner = new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 27; if (k === 'toLocaleString') return t[k]; throw 1; } }); Array.prototype.toLocaleString.call({ length: 2 ** 27, 0: inner })",
    ),
    // So does what is unfinished when one of them calls a script that calls them again.
    (
        "JSON.stringify of a long array-like in toJSON",
        TooLarge,
        "JSON.stringify([[{ toJSON() { return JSON.stringify(new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 28 - 12; if (k !== 'toJSON') throw 1; } })); } }]])",
    ),
    (
        "toLocaleString of a long array-like in a getter",
        TooLarge,
        "let inner = new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 27; throw 1; } }); Array.prototype.toLocaleString.call({ length: 2 ** 27, get 0() { return Array.prototype.toLocaleString.call(inner); } })",
    ),
    (
        "JSON.stringify and toLocaleString: an error is not unfinished",
        Fine,
        "let n = 0; let long = { length: 2 ** 27, get 0() { throw 1; } }, like = new Proxy([], { get(t, k) { if (k === 'length') return 2 ** 28 - 12; if (k !== 'toJSON') throw 1; } });\
         for (let i = 0; i < 9; i++) { try { Array.prototype.toLocaleString.call(long); } catch (e) { n += e; } try { JSON.stringify(like); } catch (e) { n += e; } } if (n !== 18) throw n;",
    ),
    // Too long whatever its elements are (V8 also refuses these at once).
    (
        "JSON.stringify of a longer array-like",
        TooLarge,
        "JSON.stringify(new Proxy([], { get(t, k) { return k === 'length' ? 2 ** 53 - 1 : undefined; } }))",
    ),
    (
        "JSON.stringify of a sparse array",
        TooLarge,
        "let a = []; a.length = 2 ** 32 - 1; JSON.stringify(a)",
    ),
    (
        "JSON.stringify: separators",
        TooLarge,
        "let a = []; a.length = 4.2e7; JSON.stringify(a, null, 10)",
    ),
    (
        "JSON.stringify: indentation in an array",
        TooLarge,
        "let a = Array(6e4); for (let i = 0; i < 1000; i++) a = [a]; JSON.stringify(a, null, 10)",
    ),
    (
        "JSON.stringify: indentation in an object",
        TooLarge,
        "let a = {}; for (let i = 0; i < 6e4; i++) a['k' + i] = 0; for (let i = 0; i < 1000; i++) a = { a }; JSON.stringify(a, null, 10)",
    ),
    (
        "JSON.stringify of one string in many places",
        TooLarge,
        "JSON.stringify(Array(1000).fill('x'.repeat(2 ** 20)))",
    ),
    (
        "apply",
        TooLarge,
        "Reflect.apply(function () {}, null, { length: 2 ** 53 - 1 })",
    ),
    ("repeat", TooLarge, "'x'.repeat(2 ** 32 - 1)"),
    ("padStart", TooLarge, "'x'.padStart(2 ** 32 - 1)"),
    ("padEnd", TooLarge, "'x'.padEnd(2 ** 40, 'abc')"),
    (
        "concatenation",
        TooLarge,
        "let s = 'x'.repeat(2 ** 20); for (let i = 0; i < 20; i++) s += s",
    ),
    (
        "template",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); `${s}${s}${s}`",
    ),
    (
        "String.prototype.concat",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); s.concat(s, s, s)",
    ),
    (
        "replaceAll",
        TooLarge,
        "'a'.repeat(2 ** 12).replaceAll('a', 'b'.repeat(2 ** 20))",
    ),
    (
        "replace with a pattern",
        TooLarge,
        "'a'.repeat(2 ** 12).replace(/a/g, 'b'.repeat(2 ** 20))",
    ),
    (
        "replacement patterns",
        TooLarge,
        "'a'.repeat(2 ** 20).replace(/a+/, '$&'.repeat(2 ** 12))",
    ),
    (
        "String.raw",
        TooLarge,
        "String.raw({ raw: new Proxy({}, { get: (t, k) => k === 'length' ? 2 ** 53 - 1 : 'x'.repeat(2 ** 24) }) })",
    ),
    (
        "Error.prototype.toString of long strings",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); Error.prototype.toString.call({ name: s, message: s })",
    ),
    (
        "RegExp.prototype.toString of long strings",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); RegExp.prototype.toString.call({ source: s, flags: s })",
    ),
    (
        "replace",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); ('a' + s).replace('a', s)",
    ),
    (
        "replace: the rest after the last match",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); ('a' + s).replace(/a/, s)",
    ),
    ("anchor", TooLarge, "''.anchor('\"'.repeat(2 ** 27))"),
    (
        "anchor of a long string",
        TooLarge,
        "let s = 'x'.repeat(2 ** 28); s.anchor(s)",
    ),
    (
        "RegExp.escape",
        TooLarge,
        "RegExp.escape(' '.repeat(2 ** 28))",
    ),
    (
        "normalize",
        TooLarge,
        "'\\ufdfa'.repeat(2 ** 25).normalize('NFKD')",
    ),
    (
        "toUpperCase",
        TooLarge,
        "'\\xdf'.repeat(2 ** 28).toUpperCase()",
    ),
    (
        "BigInt multiplication",
        TooLarge,
        "let x = 1n << 600000000n; for (;;) x = x * x",
    ),
    ("BigInt shift", TooLarge, "1n << (2n ** 31n - 1n)"),
    ("BigInt shift right", TooLarge, "1n >> -(2n ** 31n - 1n)"),
    ("ArrayBuffer", TooLarge, "new ArrayBuffer(2 ** 53 - 1)"),
    (
        "ArrayBuffer: maxByteLength",
        TooLarge,
        "new ArrayBuffer(0, { maxByteLength: 2 ** 40 })",
    ),
    (
        "SharedArrayBuffer: maxByteLength",
        TooLarge,
        "new SharedArrayBuffer(0, { maxByteLength: 2 ** 40 })",
    ),
    (
        "JSON.stringify of control characters",
        TooLarge,
        "JSON.stringify('\\x01'.repeat(2 ** 28))",
    ),
    (
        "JSON.stringify of a key",
        TooLarge,
        "JSON.stringify({ ['\\x01'.repeat(2 ** 28)]: 1 })",
    ),
    ("escape", TooLarge, "escape('\\u0100'.repeat(2 ** 28))"),
    (
        "encodeURI",
        TooLarge,
        "encodeURI('\\u0800'.repeat(2 ** 28))",
    ),
    ("Array", TooLarge, "new Array(-1)"),
    (
        "regular expression: a long pattern",
        TooLarge,
        "new RegExp('a'.repeat(2 ** 20)).test(''); new RegExp('a'.repeat(2 ** 20 + 1))",
    ),
    (
        "regular expression: a group per character",
        TooLarge,
        "/(a)*b/.test('a'.repeat(2 ** 23) + 'b')",
    ),
    (
        "regular expression: many groups per character",
        TooLarge,
        "new RegExp('(?:' + '()'.repeat(1000) + 'a)*b').test('a'.repeat(2 ** 14) + 'b')",
    ),
    (
        "regular expression: a loop without characters",
        TooLarge,
        "/(?:()){4294967295}x/.test('')",
    ),
    (
        "regular expression: lazy",
        TooLarge,
        "/(a)*?b/.test('a'.repeat(2 ** 23) + 'b')",
    ),
    // Each lookahead keeps a stack of its own.
    (
        "regular expression: nested lookaheads",
        TooLarge,
        "new RegExp('(?=(?:()){2000000}'.repeat(8) + ')'.repeat(8)).test('')",
    ),
    (
        "regular expression: a negative lookahead",
        TooLarge,
        "/(?!(?:()){4294967295}x)/u.test('\\u0100')",
    ),
];

/// Whether the realm still works: operators, calls, natives that call back,
/// exceptions, `eval`, the value stack.
fn assert_alive(realm: &mut dyn Realm, after: &str) {
    let alive = eval_str(
        realm,
        "(function () {\n\
           let out = [3, 1, 2].sort((a, b) => a - b).map(x => x + 1).join('-');\n\
           try { null.x; } catch (e) { out += e.name; }\n\
           function three(a, b, c) { return a + b + c; }\n\
           return out + three(1, eval('1 + 1'), 3) + JSON.stringify({ a: [1] });\n\
         })()",
    );
    assert_eq!(alive, "2-3-4TypeError6{\"a\":[1]}", "after {after}");
}

/// Run every script caught and uncaught, in one realm.
fn run_all(realm: &mut dyn Realm, scripts: &[(&str, End, &str)]) {
    let mut unexpected = Vec::new();
    for &(name, end, script) in scripts {
        let start = Instant::now();
        let caught = eval_str(
            realm,
            &format!(
                "(function () {{\n\
                   try {{ {script}; }} catch (e) {{\n\
                     return e.name + (e.message === 'Maximum call stack size exceeded' ? ' overflow' : '');\n\
                   }}\n\
                   return 'fine';\n\
                 }})()"
            ),
        );
        let expected = match end {
            Deep if caught == "fine" => "fine",
            Overflow | Deep => "RangeError overflow",
            TooLarge => "RangeError",
            Type => "TypeError",
            Fine => "fine",
        };
        if !caught.starts_with(expected) {
            unexpected.push(format!("{name}: {caught}, not {expected}"));
            continue;
        }
        assert_alive(realm, name);
        let source = format!("{{ {script}; }}");
        if expected == "fine" {
            eval(realm, &source);
        } else {
            let message = eval_err_message(realm, &source);
            let kind = expected.split(' ').next().unwrap();
            assert!(message.starts_with(kind), "{name}: {message}");
        }
        assert_alive(realm, name);
        println!("{name}: {end:?} in {:?}", start.elapsed());
    }
    assert!(unexpected.is_empty(), "{unexpected:#?}");
}

#[test]
fn recursion_on_a_tab_thread() {
    on_tab_thread(|| run_all(realm().as_mut(), RECURSIONS));
}

/// With the default limits, on a thread of Rust's default size.
#[test]
fn recursion_on_a_default_thread() {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(|| run_all(realm().as_mut(), RECURSIONS))
        .unwrap()
        .join()
        .unwrap();
}

/// The reserve of a thread of Rust's default size: what a script starts from
/// the deepest point it can reach, close to the bounds for that size (625
/// points, 1,024 alternatives and 16 levels of JSON).
/// `crates/ferrite-engine/tests/` does this for tabs.
#[test]
fn reserve_on_a_default_thread() {
    let run = || {
        let mut realm = realm();
        let r = realm.as_mut();
        for (source, expected) in [
            ("eval('('.repeat(13) + '1' + ')'.repeat(13))", "1"),
            ("eval('['.repeat(13) + ']'.repeat(13)).length", "1"),
            ("eval('!'.repeat(150) + '1')", "true"),
            ("eval('var v = 1' + '+1'.repeat(200) + '; v')", "201"),
            (
                "typeof eval('(function () {' + 'x=>'.repeat(120) + '1})')",
                "function",
            ),
            (
                "typeof eval('(function () {' + 'for(;;)'.repeat(110) + '1})')",
                "function",
            ),
            ("new RegExp('a|'.repeat(1024) + 'b', 'i').test('B')", "true"),
            (
                "new RegExp('('.repeat(250) + 'a' + ')'.repeat(250)).test('a')",
                "true",
            ),
            (
                "new RegExp('(?<='.repeat(250) + 'a' + ')'.repeat(250)).test('a')",
                "true",
            ),
            ("JSON.parse('['.repeat(16) + ']'.repeat(16)).length", "1"),
            (
                "JSON.parse('{\"]\\\\\"[\":'.repeat(16) + '1' + '}'.repeat(16), (k, v) => v) !== 1",
                "true",
            ),
            // Deeper ones are refused, whatever the depth.
            (
                "(() => { try { JSON.parse('['.repeat(17) + ']'.repeat(17)) } catch (e) { return e } })()",
                "SyntaxError: JSON text nests too deeply",
            ),
            (
                "(() => { try { JSON.parse('['.repeat(127) + ']'.repeat(127)) } catch (e) { return e } })()",
                "SyntaxError: JSON text nests too deeply",
            ),
            (
                "(() => { try { JSON.parse('['.repeat(1e6)) } catch (e) { return e.name } })()",
                "SyntaxError",
            ),
            (
                "JSON.parse('[\"' + '['.repeat(1000) + '\"]')[0].length",
                "1000",
            ),
        ] {
            let result = eval_str(
                r,
                &format!(
                    "(function () {{\n\
                       let result;\n\
                       (function down() {{\n\
                         try {{ [[[[{{ toString: down }}]]]].join(); }} catch (e) {{\n\
                           if (!(e instanceof RangeError)) throw e;\n\
                           if (result === undefined) result = String({source});\n\
                         }}\n\
                         return '';\n\
                       }})();\n\
                       return result;\n\
                     }})()"
                ),
            );
            assert_eq!(result, expected, "{source}");
            assert_alive(r, source);
        }
    };
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn allocations() {
    on_tab_thread(|| run_all(realm().as_mut(), ALLOCATIONS));
}

/// `twice(s)`, also as an accessor: a string that the host makes longer.
fn twice(_: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    match args.args.first().unwrap_or(args.this) {
        Value::String(s) => Ok(Value::String(s.repeat(2))),
        _ => Ok(Value::String("x".repeat(1 << 29))),
    }
}

/// Whatever calls it, a native function returns no string that is longer
/// than `+` can make one.
#[test]
fn strings_from_native_functions() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        let function = r.new_function("twice", 1, twice, None);
        let global = r.global();
        r.set(&global, "twice", Value::Object(function)).unwrap();
        for call in [
            "let s = 'x'.repeat(2 ** 20); for (;;) s = twice(s)",
            "Object.defineProperty({}, 'x', { get: twice }).x",
            "Object.create(Object.defineProperty({}, 'x', { get: twice })).x",
            "Reflect.get(Object.defineProperty({}, 'x', { get: twice }), 'x')",
            "twice.call()",
            "Reflect.apply(twice, undefined, [{}])",
            "twice.bind(null, {})()",
            "[{}].map(twice)",
            "new Proxy({}, { get: twice }).x",
            "`${{ toString: twice }}`",
            "'a'.replace('a', twice.bind(null, {}))",
        ] {
            let result = eval_str(
                r,
                &format!("(() => {{ try {{ {call} }} catch (e) {{ return String(e) }} }})()"),
            );
            assert_eq!(result, "RangeError: Invalid string length", "{call}");
            assert_alive(r, call);
        }
        assert_eq!(eval_str(r, "twice('ab')"), "abab");
        // The constant for hosts is the engine's limit.
        eval_str(r, "var half = 'x'.repeat(2 ** 28); ''");
        let max = MAX_STRING_LENGTH;
        let rest = max - (1 << 28);
        assert_eq!(
            eval_str(r, &format!("String((half + half.slice(0, {rest})).length)")),
            max.to_string()
        );
        let longer = format!("try {{ half + half.slice(0, {rest} + 1) }} catch (e) {{ e.name }}");
        assert_eq!(eval_str(r, &longer), "RangeError");
    });
}

/// The limits leave the results alone that are within them.
#[test]
fn results_below_the_limits() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        for (source, expected) in [
            ("0n << 1500000000n", "0"),
            ("0n >> -1500000000n", "0"),
            ("0n << (1n << 40n)", "0"),
            ("0n >> -(1n << 40n)", "0"),
            ("(1n << 999999999n) * 1n === 1n << 999999999n", "true"),
            ("(1n << 999999999n) * 0n", "0"),
            (
                "(1n << 500000000n) * (1n << 499999999n) === 1n << 999999999n",
                "true",
            ),
            ("(-3n) * 7n", "-21"),
            (
                "JSON.stringify([1, [], {}, [undefined, , () => 1], { a: 1, u: undefined, b: ['x'] }])",
                r#"[1,[],{},[null,null,null],{"a":1,"b":["x"]}]"#,
            ),
            (
                "JSON.stringify([1, [], {}, [undefined, ,], { a: 1, u: undefined, b: ['x'], '\"': {} }], null, '--')",
                "[\n--1,\n--[],\n--{},\n--[\n----null,\n----null\n--],\n--{\n----\"a\": 1,\n----\"b\": [\n------\"x\"\n----],\n----\"\\\"\": {}\n--}\n]",
            ),
            (
                "JSON.stringify({ u: undefined }, null, 2) + JSON.stringify({ b: 1, a: 2, c: 3 }, ['a', 'b'], 1)",
                "{}{\n \"a\": 2,\n \"b\": 1\n}",
            ),
            (
                "JSON.stringify({ a: [() => 1, { b: undefined, c: { d: undefined } }], e() {}, f: 1n < 2 }, null, ' ')",
                "{\n \"a\": [\n  null,\n  {\n   \"c\": {}\n  }\n ],\n \"f\": true\n}",
            ),
            (
                "typeof JSON.stringify(() => 1) + JSON.stringify('\\ud83d\\ude00\\ud800\"\\n') + JSON.stringify(-0) + JSON.stringify([NaN, null, new String('s')])",
                "undefined\"\u{1f600}\\ud800\\\"\\n\"0[null,null,\"s\"]",
            ),
            (
                "[1, [2, [], [3, null, 4]], , 'x'].toLocaleString() + (() => { try { [{ toLocaleString() { throw 1; } }].toLocaleString(); } catch { return '|' + [1, 2].toLocaleString(); } })()",
                "1, 2, , 3, , 4, , x|1, 2",
            ),
            (
                "/(a)*b/.exec('a'.repeat(2 ** 20) + 'b')[0].length + /(?=(a)*b)(?!(a)*c)/.exec('a'.repeat(1e6) + 'b')[1]",
                "1048577a",
            ),
            ("/[^]*a(?:b|c)$/.test('a'.repeat(2 ** 25) + 'b')", "true"),
            (
                "RegExp.escape('a-1 /\\n\\u2028\\ud800\\u{1f600}é')",
                "\\x61\\x2d1\\x20\\/\\n\\u2028\\ud800\u{1f600}é",
            ),
            (
                "'a\"b'.anchor('\"&\"')",
                "<a name=\"&quot;&&quot;\">a\"b</a>",
            ),
            (
                "'\\u00e9'.repeat(3e7).normalize('NFD').length + '\\ud800'.repeat(3e7).normalize('NFKC').length",
                "90000000",
            ),
            (
                "('\\xdf\\ud800'.repeat(9e7).toUpperCase().length)",
                "270000000",
            ),
        ] {
            assert_eq!(
                eval_str(r, &format!("String({source})")),
                expected,
                "{source}"
            );
        }
    });
}

/// A stack trace repeats the names of functions and scripts, which a script
/// chooses.
#[test]
fn stack_traces_are_short() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        let source = "var f = eval('(function ' + 'x'.repeat(2 ** 20) + '(n) { return n ? f(n - 1) : new Error().stack })');\n\
             var g = Object.defineProperty(() => [0].map(h)[0], 'name', { value: 'y'.repeat(2 ** 20) });\n\
             var h = () => new Error().stack;\n\
             [f(60), g()].join()";
        let origin = ScriptOrigin::new("z".repeat(1 << 20));
        match r.eval_script(source, &origin).unwrap() {
            Value::String(stack) => {
                assert!(stack.contains(&"x".repeat(1024)));
                assert!(stack.len() < 50 * 70_000, "{}", stack.len());
            }
            other => panic!("{other:?}"),
        }
        let trace = eval_str(r, "(function short() { return new Error().stack })()");
        assert!(trace.contains("at short (test.js:1:"), "{trace}");
    });
}

/// The queue of an async generator is drained in a loop, and every request
/// settles.
#[test]
fn async_generator_queue() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        eval(
            r,
            "var R, rejected = 0, p = Promise.resolve();\n\
             Object.defineProperty(p, 'constructor', { get() { throw 0; } });\n\
             var g = (async function* () { await new Promise(r => R = r); })();\n\
             var first = g.next();\n\
             for (let i = 0; i < 1e5; i++) g.return(p).catch(() => rejected++);\n\
             var last; g.next().then(v => last = v.done);\n\
             R();",
        );
        assert!(r.run_microtasks().is_empty());
        assert_eq!(eval_num(r, "rejected"), 1e5);
        assert_eq!(eval_str(r, "String(last)"), "true");
        // A request to a generator that is done goes the same way.
        eval(
            r,
            "rejected = 0; last = 0; g.return(p).catch(() => rejected++); g.return(7).then(v => last = v.value);",
        );
        assert!(r.run_microtasks().is_empty());
        assert_eq!(eval_str(r, "rejected + '-' + last"), "1-7");
        assert_alive(r, "the generator");
    });
}

/// Where the stack ends, calls are refused at every kind of call site;
/// whatever each one had on the value stack must be gone.
#[test]
fn refused_calls_leave_nothing_behind() {
    on_tab_thread(|| {
        // A value stack that the calls below would fill if they leaked.
        let mut realm = realm_with_limits(Limits {
            stack_size: 1 << 16,
            native_stack: TAB_NATIVE_STACK,
            ..Limits::default()
        });
        let r = realm.as_mut();
        let survived = eval_num(
            r,
            "function leaf(a, b, c) { return a + b + c; }\n\
             class Leaf { constructor(a, b, c) { this.sum = a + b + c; } }\n\
             var sites = [\n\
               () => leaf(1, 2, 3), () => new Leaf(1, 2, 3), () => Math.max(1, 2, 3), () => new Array(1, 2, 3),\n\
               () => [1, 2, 3].map(leaf), () => Reflect.construct(Leaf, [1, 2, 3]), () => leaf(...[1, 2, 3]),\n\
               () => new Promise(() => leaf(1, 2, 3)), () => ({ get x() { return 1; } }).x,\n\
             ];\n\
             var refused = 0, seen = false;\n\
             // At the first frame that cannot call, try each site many times, then go on.\n\
             function probe() {\n\
               for (const site of sites) for (let i = 0; i < 10000; i++) {\n\
                 try { site(); } catch (e) { if (!(e instanceof RangeError)) throw e; refused++; }\n\
               }\n\
               seen = true;\n\
             }\n\
             function down() {\n\
               try { return [0].map(down)[0]; } catch (e) {\n\
                 if (!(e instanceof RangeError)) throw e;\n\
                 if (!seen) { try { probe(); } catch (e) { if (!(e instanceof RangeError)) throw e; } }\n\
                 return 1;\n\
               }\n\
             }\n\
             down();\n\
             // Nearly the whole value stack.\n\
             (function () { return arguments.length; }).apply(null, new Array((1 << 16) - 2000));\n\
             refused",
        );
        assert!(survived > 0.0);
        assert_alive(r, "refused calls");
    });
}

/// Natives that handle an exception and return normally (a promise executor,
/// an iterator being closed) do so in the middle of other calls: the
/// exception must leave those calls' operands alone, from however many
/// frames it came.
#[test]
fn caught_exceptions_leave_nothing_behind() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        assert_eq!(
            eval_str(
                r,
                "var fail = { overflow: () => { (function f() { f(); })(); }, thrown: (() => { null.x; }), deep: () => fail.thrown(1, 2, 3) };\n\
                 var out = [];\n\
                 for (const how in fail) {\n\
                   const p = [].concat(1, new Promise(() => fail[how](7, 8, 9)).catch(() => {}) instanceof Promise, 2);\n\
                   const it = { [Symbol.iterator]: () => ({ next: () => ({ done: false, value: 1 }), return() { fail[how](7, 8); } }) };\n\
                   let e; try { for (const x of it) throw 'body'; } catch (caught) { e = caught; }\n\
                   out.push(p.join('-') + '-' + e);\n\
                 }\n\
                 out.join()"
            ),
            "1-true-2-body,1-true-2-body,1-true-2-body"
        );
        // More exceptions, in one frame, than the value stack has room for.
        assert_eq!(
            eval_num(
                r,
                "(function () { let n = 0; for (let i = 0; i < 4e5; i++) try { fail.deep(1, 2, 3); } catch { n++; } return n; })()"
            ),
            4e5
        );
        assert_alive(r, "caught exceptions");
    });
}

/// `try`/`finally` around an overflow, and an overflow in a promise
/// executor, an async function and a generator.
#[test]
fn overflows_can_be_handled() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        assert_eq!(
            eval_str(
                r,
                "function f() { return f() + 1; }\n\
                 var log = [];\n\
                 try { try { f(); } finally { log.push('finally'); } } catch (e) { log.push(e instanceof RangeError, e.message); }\n\
                 new Promise(() => f()).catch(e => log.push('promise ' + e.name));\n\
                 (async () => { await null; f(); })().catch(e => log.push('async ' + e.name));\n\
                 var g = (function* () { yield 1; f(); })(); g.next();\n\
                 try { g.next(); } catch (e) { log.push('generator ' + e.name); }\n\
                 log.push(g.next().done);\n\
                 log.join()"
            ),
            "finally,true,Maximum call stack size exceeded,generator RangeError,true"
        );
        assert!(r.run_microtasks().is_empty());
        assert_eq!(
            eval_str(r, "log.slice(-2).join()"),
            "promise RangeError,async RangeError"
        );
        assert_alive(r, "handled overflows");
    });
}

/// How deeply this recursion goes before the stack ends.
const DEPTH: &str =
    "function down() { try { return 1 + [0].map(down)[0]; } catch (e) { return 1; } } down()";

/// `nest()`: the [`DEPTH`] a new realm reaches.
fn nest(outer: &mut dyn Realm, _: &CallArgs<'_>) -> Result<Value, Throw> {
    realm()
        .eval_script(DEPTH, &ScriptOrigin::new("nested.js"))
        // Too deep even to start the script.
        .map_err(|_| outer.new_error(ErrorKind::RangeError, "nested"))
}

/// Realms that a script creates share the stack of the thread's first one:
/// with an allowance of their own, they would add up.
#[test]
fn nested_realms_share_the_stack() {
    on_tab_thread(|| {
        let mut realm = realm_with_limits(Limits {
            // The native stack ends first.
            recursion: 1 << 16,
            native_stack: TAB_NATIVE_STACK,
            ..Limits::default()
        });
        let r = realm.as_mut();
        let function = r.new_function("nest", 0, nest, None);
        let global = r.global();
        r.set(&global, "nest", Value::Object(function)).unwrap();
        let fresh = eval_num(r, "nest()");
        let nested = eval_num(
            r,
            "var inner;\n\
             function deep() { try { [0].map(deep); } catch (e) { if (inner === undefined) inner = nest(); } }\n\
             deep(); inner",
        );
        println!("depth of a fresh realm: {fresh}, of a nested one: {nested}");
        assert!(nested < fresh / 2.0, "{nested} of {fresh}");
        assert_alive(r, "nested realms");
    });
}
