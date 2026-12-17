//! Defects of Boa that its vendored copy fixes (vendor/README.md): values
//! left on the value stack, async generators that never settle, and
//! built-ins that panic on page input.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};

use common::{TAB_NATIVE_STACK, eval, eval_num, eval_str, on_tab_thread, realm, realm_with_limits};
use ferrite_script::{Limits, Realm, ScriptOrigin};

/// A realm whose value stack is full after a few thousand leftovers.
fn small_stack_realm() -> Box<dyn Realm> {
    realm_with_limits(Limits {
        stack_size: 1 << 12,
        native_stack: TAB_NATIVE_STACK,
        ..Limits::default()
    })
}

/// Statements that leave their frame's operands behind when they throw or
/// jump, and the number of times `n` grows in a round.
const LEFTOVERS: &[(&str, &str)] = &[
    (
        "pending operands of a call",
        "try { f(1, 2, g()); } catch { n++; }",
    ),
    (
        "pending operands of a construction",
        "try { new Plain(1, 2, g()); } catch { n++; }",
    ),
    ("not callable", "try { o.missing(1, 2); } catch { n++; }"),
    (
        "not callable, spread",
        "try { o.missing(...[1, 2]); } catch { n++; }",
    ),
    ("not a constructor", "try { new o(1, 2); } catch { n++; }"),
    ("a class without new", "try { Plain(1, 2); } catch { n++; }"),
    (
        "a throwing constructor",
        "try { new Throws(1, 2); } catch { n++; }",
    ),
    (
        "a throwing field initializer",
        "try { new Field(1, 2); } catch { n++; }",
    ),
    (
        "a throwing prototype getter",
        "try { Reflect.construct(Plain, [1], target); } catch { n++; }",
    ),
    (
        "a derived constructor without super",
        "try { new Derived(1, 2); } catch { n++; }",
    ),
    ("a revoked proxy", "try { revoked(1, 2); } catch { n++; }"),
    (
        "a revoked proxy as a constructor",
        "try { new revoked(1, 2); } catch { n++; }",
    ),
    (
        "a proxy whose trap throws",
        "try { trapped(1, 2); } catch { n++; }",
    ),
    (
        "direct eval",
        "try { f(1, eval('var a = 1; g(2)')); } catch { n++; }",
    ),
    (
        "indirect eval",
        "try { f(1, (0, eval)('g(2)')); } catch { n++; }",
    ),
    (
        "eval whose declarations are refused",
        "try { eval('let undeclared; g(undeclared)'); } catch { n++; }",
    ),
    (
        "the close of an iterator",
        "try { for (const x of iter) f(1, g()); } catch { n++; }",
    ),
    (
        "a destructuring default in an argument",
        "try { f(1, [a = g()] = []); } catch { n++; }",
    ),
    ("a tagged template", "try { f`${1}${g()}`; } catch { n++; }"),
    (
        "finally instead of catch",
        "try { f(1, g()); } finally { n++; continue; }",
    ),
    (
        "a rethrow",
        "try { try { f(1, g()); } finally { f(); } } catch { n++; }",
    ),
    (
        "a return that finally overrides",
        "try { return 1; } finally { n++; f(); continue; }",
    ),
];

/// However many exceptions a frame handles, its operands do not add up until
/// the value stack is full, which is an error that scripts cannot catch.
#[test]
fn handled_exceptions_leave_no_operands() {
    on_tab_thread(|| {
        let mut failed = Vec::new();
        for (name, statement) in LEFTOVERS {
            let mut realm = small_stack_realm();
            let r = realm.as_mut();
            eval(
                r,
                "function g() { throw 1; } function f() {} var o = {}, a;\n\
                 class Plain {} class Throws { constructor() { f(1, g()); } }\n\
                 class Field { x = g(); } class Derived extends Plain { constructor() { f(); } }\n\
                 var target = new Proxy(function () {}, { get: g });\n\
                 var { proxy: revoked, revoke } = Proxy.revocable(function () {}, {}); revoke();\n\
                 var trapped = new Proxy(function () {}, { apply: g });\n\
                 var iter = { [Symbol.iterator]: () => ({ next: () => ({ done: false }), return: g }) };",
            );
            for (kind, open, close) in [
                ("function", "(function () {", "})()"),
                (
                    "generator",
                    "(function* () { yield* (function* () {",
                    "})(); })().next().value",
                ),
            ] {
                let src = format!(
                    "{open} let n = 0; for (let i = 0; i < 5000; i++) {{ {statement} }} {} n; {close}",
                    if kind == "generator" {
                        "yield"
                    } else {
                        "return"
                    }
                );
                let ended = r.eval_script(&src, &ScriptOrigin::new("test.js"));
                if !matches!(ended, Ok(ferrite_script::Value::Number(5000.0))) {
                    let ended = ended.map_err(|e| r.error_report(&e).message);
                    failed.push(format!("{name} ({kind}): {ended:?}"));
                }
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    });
}

/// The same for `return()` while a generator waits in an argument.
#[test]
fn returned_generators_leave_no_operands() {
    on_tab_thread(|| {
        for waits in ["yield 1", "yield* [1, 2]"] {
            let mut realm = small_stack_realm();
            let r = realm.as_mut();
            assert_eq!(
                eval_num(
                    r,
                    &format!(
                        "function f() {{}} let n = 0;\n\
                         const it = (function* () {{ for (;;) try {{ f(1, {waits}); }} finally {{ f(); n++; continue; }} }})();\n\
                         it.next(); for (let i = 0; i < 5000; i++) it.return(); n"
                    )
                ),
                5000.0,
                "{waits}"
            );
        }
    });
}

/// What is dropped when an exception is caught is never a value in use: the
/// value of a `return` outlives the `finally` blocks it passes, whatever
/// they catch, and so do the operands of suspended and outer calls.
#[test]
fn handlers_keep_the_values_in_use() {
    const THROWN: &str = "try { f(1, g()); } catch {}";
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "return through finally",
            format!("(function () {{ try {{ return 'a'; }} finally {{ {THROWN} }} }})()"),
            "a",
        ),
        (
            "return through two",
            format!(
                "(function () {{ try {{ try {{ return 'a'; }} finally {{ {THROWN} }} }} finally {{ {THROWN} f(); }} }})()"
            ),
            "a",
        ),
        (
            "return from catch through finally",
            format!("(function () {{ try {{ g(); }} catch {{ return 'a'; }} finally {{ {THROWN} }} }})()"),
            "a",
        ),
        (
            "a return in finally that does not happen",
            format!(
                "(function () {{ try {{ return 'a'; }} finally {{ l: {{ try {{ return 'b'; }} finally {{ {THROWN} break l; }} }} }} }})()"
            ),
            "a",
        ),
        (
            "a return in finally that does",
            format!("(function () {{ try {{ return 'a'; }} finally {{ try {{ return 'b'; }} finally {{ {THROWN} }} }} }})()"),
            "b",
        ),
        (
            "return closes iterators",
            format!(
                "(function () {{ for (const x of closing(() => {{ {THROWN} return {{}}; }})) for (const y of closing(() => ({{}}))) try {{ return 'a'; }} finally {{ {THROWN} }} }})()"
            ),
            "a",
        ),
        (
            "return closes an iterator whose method is a getter",
            "(function () { for (const x of { [Symbol.iterator]: () => ({ next: () => ({ done: false }), get return() { f(); return undefined; } }) }) return 'a'; })()".to_string(),
            "a",
        ),
        (
            "return in switch, with and for",
            format!(
                "(function () {{ for (;;) with ({{ z: 1 }}) switch (z) {{ case 1: try {{ return 'a' + z; }} finally {{ {THROWN} }} }} }})()"
            ),
            "a1",
        ),
        (
            "a destructuring that catches inside an argument",
            "join('a', (() => { [k = h()] = []; return k; })(), [k = h()] = [], 'b')".to_string(),
            "a-7--b",
        ),
        (
            "a suspended call",
            format!(
                "(function () {{ const it = (function* () {{ return join('a', yield 1, (() => {{ {THROWN} return 'b'; }})(), yield 2); }})(); it.next(); it.next('x'); return it.next('y').value; }})()"
            ),
            "a-x-b-y",
        ),
        (
            "return() through yield* and finally",
            format!(
                "(function () {{ const it = (function* () {{ try {{ join('a', yield* (function* () {{ try {{ yield 1; }} finally {{ {THROWN} }} }})()); }} finally {{ {THROWN} }} }})(); it.next(); return it.return('r').value; }})()"
            ),
            "r",
        ),
        (
            "return() through yield*, loops, patterns and catch",
            "(function () { const log = [], it = (function* () { try { for (const x of closing(() => { log.push('loop'); return {}; })) try { const [p = join('a', yield* closing(() => { log.push('inner'); return { done: true, value: 'v' }; }))] = []; } catch { log.push('catch'); } finally { log.push('finally'); } } finally { log.push('end'); } })(); it.next(); const r = it.return('r'); return join(...log, r.value, r.done); })()".to_string(),
            "inner-loop-finally-end-v-true",
        ),
        (
            "throw() into a pending call",
            "(function () { const it = (function* () { try { join('a', yield 1); } catch (e) { return join(e, 'c'); } })(); it.next(); return it.throw('t').value; })()".to_string(),
            "t-c",
        ),
        (
            "a constructor",
            format!("new (class {{ v = 'a'; constructor() {{ try {{ return {{ v: 'b' }}; }} finally {{ {THROWN} }} }} }})().v"),
            "b",
        ),
        (
            "a class static block",
            format!("join('a', (class {{ static v = 'v'; static {{ {THROWN} this.w = this.v; }} }}).w)"),
            "a-v",
        ),
        (
            "rest parameters",
            format!("join('a', (function (p, ...rest) {{ try {{ return p + rest.join(''); }} finally {{ {THROWN} }} }})(1, 2, 3))"),
            "a-123",
        ),
        (
            "eval",
            format!("(function () {{ const q = 'q'; return join('a', eval(\"{THROWN} q\")); }})()"),
            "a-q",
        ),
    ];
    on_tab_thread(move || {
        let mut realm = realm();
        let r = realm.as_mut();
        eval(
            r,
            "var k, out = []; function g() { throw 1; } function f() {} function h() { try { g(); } catch { return 7; } }\n\
             function join(...parts) { return parts.join('-'); }\n\
             function closing(ret) { return { [Symbol.iterator]: () => ({ next: () => ({ done: false }), return: ret }) }; }",
        );
        for (name, src, expected) in &cases {
            assert_eq!(eval_str(r, src), *expected, "{name}");
        }
        // The same where a return waits for promises.
        eval(
            r,
            &format!(
                "const log = name => v => out.push(name + ':' + (v && typeof v === 'object' ? '' + v.value + v.done : v));\n\
                 const slow = {{ [Symbol.asyncIterator]: () => ({{ next: async () => ({{ done: false }}), return: async () => {{ {THROWN} return {{}}; }} }}) }};\n\
                 (async () => {{ try {{ return 'a'; }} finally {{ {THROWN} await 1; {THROWN} }} }})().then(log('async'));\n\
                 (async () => {{ for await (const x of slow) try {{ return 'b'; }} finally {{ await 1; }} }})().then(log('close'));\n\
                 (async () => join('c', await 1, await (async () => {{ {THROWN} return 2; }})()))().then(log('args'));\n\
                 (async () => {{ join(1, g()); }})().catch(log('reject'));\n\
                 const it = (async function* () {{ for await (const x of slow) try {{ yield 1; return 'd'; }} finally {{ {THROWN} await 2; }} }})();\n\
                 it.next().then(log('yield')); it.next().then(log('return')); it.next().then(log('done'));\n\
                 const de = (async function* () {{ try {{ join(1, yield* (async function* () {{ yield 1; }})()); }} finally {{ {THROWN} }} }})();\n\
                 de.next().then(() => de.return('r')).then(log('delegate'));"
            ),
        );
        assert!(r.run_microtasks().is_empty());
        assert_eq!(
            eval_str(r, "out.sort().join()"),
            "args:c-1-2,async:a,close:b,delegate:rtrue,done:undefinedtrue,reject:1,return:dtrue,yield:1false"
        );
    });
}

/// Async generators that are resumed where the stack ends: the call is
/// refused, but the generator is not left waiting for ever.
#[test]
fn async_generators_end_at_the_limit() {
    // Resumes `it` (`how`) in the deepest frame that can call a native.
    let at_the_limit = |how: &str| {
        format!(
            "var log = [], refused, done = false;\n\
             function f() {{\n\
               try {{ f(); }} catch {{\n\
                 if (done) return;\n\
                 Math.max();\n\
                 done = true;\n\
                 try {{ {how}; }} catch (e) {{ refused = e; }}\n\
               }}\n\
             }}\n\
             try {{ f(); }} catch {{}}\n\
             it.next().then(v => log.push('next ' + v.done), e => log.push('next ' + e));\n\
             it.return(5).then(v => log.push('return ' + v.value));\n\
             it.throw(6).catch(e => log.push('throw ' + e));"
        )
    };
    let ended = "true next true,return 5,throw 6";
    for (name, generator, how) in [
        ("start", "async function* g() { yield 1; }", "it.next()"),
        (
            "start, handled in the body",
            "async function* g() { try { yield 1; } catch {} }",
            "it.next()",
        ),
    ] {
        let generator = generator.to_string();
        let script = at_the_limit(how);
        on_tab_thread(move || {
            let mut realm = realm();
            let r = realm.as_mut();
            eval(r, &format!("{generator} var it = g();"));
            eval(r, &script);
            assert!(r.run_microtasks().is_empty(), "{name}");
            let log = eval_str(r, "(refused instanceof RangeError) + ' ' + log.join()");
            assert_eq!(log, ended, "{name}");
        });
    }
}

/// The same when a script is terminated within the functions that resume or
/// end a generator.
#[test]
fn async_generators_end_with_a_terminated_script() {
    for terminated in [
        "var it = (async function* () { for (;;); })(); it.next();",
        "var it = (async function* () {})(), v = Promise.resolve();\n\
         Object.defineProperty(v, 'constructor', { get() { for (;;); } }); it.return(v);",
    ] {
        let mut realm = realm_with_limits(Limits {
            loop_iterations: 1000,
            ..Limits::default()
        });
        let r = realm.as_mut();
        let ended = r.eval_script(terminated, &ScriptOrigin::new("test.js"));
        assert!(ended.is_err(), "{terminated}");
        r.run_microtasks();
        eval(r, "var done; it.next().then(v => done = v.done);");
        assert!(r.run_microtasks().is_empty());
        assert_eq!(eval_str(r, "String(done)"), "true", "{terminated}");
    }
}

/// A generator whose body handles the refusal to end it goes on.
#[test]
fn async_generators_go_on_after_the_limit() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        eval(
            r,
            "var p = Promise.resolve(), first, log = [], done = false;\n\
             var it = (async function* () { try { return; } catch { await p; yield 7; yield 8; } })();\n\
             function f() { try { f(); } catch { if (done) return; Math.max(); done = true; first = it.next(); } }\n\
             f(); first.then(v => log.push(v.value));",
        );
        assert!(r.run_microtasks().is_empty());
        eval(
            r,
            "it.next().then(v => log.push(v.value)); it.next().then(v => log.push(v.done));",
        );
        assert!(r.run_microtasks().is_empty());
        assert_eq!(eval_str(r, "log.join()"), "7,8,true");
    });
}

/// Accessors without a setter (Boa's own have no such field).
#[test]
fn lookup_of_absent_accessors() {
    let mut realm = realm();
    assert_eq!(
        eval_str(
            realm.as_mut(),
            "[Map.prototype.__lookupSetter__('size'), new Map().__lookupSetter__('size'), Map.__lookupSetter__(Symbol.species),\n\
              RegExp.prototype.__lookupSetter__('flags'), Symbol.prototype.__lookupSetter__('description'),\n\
              Object.defineProperty({}, 'x', { set(v) {} }).__lookupGetter__('x'), Object.defineProperty({}, 'x', { get() {} }).__lookupSetter__('x'),\n\
              typeof Map.prototype.__lookupGetter__('size')].join()"
        ),
        ",,,,,,,function"
    );
}

/// The results of views, buffers and Temporal objects that their arguments
/// change on the way.
#[test]
fn receivers_changed_by_their_arguments() {
    let mut realm = realm();
    let r = realm.as_mut();
    for (src, expected) in [
        (
            "const v = new DataView(new ArrayBuffer(8)); v.setInt8(1, 5); return v.getInt8({ valueOf() { v.x = 1; return 1; } }) + '-' + v.x",
            "5-1",
        ),
        (
            "const v = new DataView(new ArrayBuffer(8)); v.setInt8(1, { valueOf() { Object.setPrototypeOf(v, null); return 6; } }); return DataView.prototype.getInt8.call(v, 1) + ''",
            "6",
        ),
        (
            "const b = new ArrayBuffer(8, { maxByteLength: 8 }), v = new DataView(b); let e; try { v.getInt8({ valueOf() { b.resize(0); return 0; } }); } catch (x) { e = x; } return e.name",
            "RangeError",
        ),
        (
            "const b = bytes(); return Array.from(new Uint8Array(b.slice({ valueOf() { b.resize(0); return 0; } }))).join('')",
            "00000000",
        ),
        (
            "const b = bytes(); return Array.from(new Uint8Array(b.slice(1, { valueOf() { b.resize(3); return 8; } }))).join('')",
            "2300000",
        ),
        (
            "const b = bytes(); b.constructor = { [Symbol.species]: function (n) { b.resize(2); return new ArrayBuffer(n); } }; return Array.from(new Uint8Array(b.slice(4))).join('')",
            "0000",
        ),
        (
            "const b = bytes(); return Array.from(new Uint8Array(b.slice(2, 5))).join('')",
            "345",
        ),
        (
            "const d = new Temporal.Duration(1); return d.toString({ get smallestUnit() { d.x = 1; } }) + d.x",
            "P1Y1",
        ),
        (
            "const i = Temporal.Instant.fromEpochMilliseconds(0); return i.equals({ toString() { i.x = 1; return '1970-01-01T00:00Z'; } }) + '-' + i.x",
            "true-1",
        ),
        (
            "const out = []; for (const [to, from] of [['PlainDate', 'PlainDateTime'], ['PlainDate', 'ZonedDateTime'], ['PlainDateTime', 'PlainDate'], ['PlainDateTime', 'ZonedDateTime'], ['PlainTime', 'PlainTime'], ['PlainTime', 'PlainDateTime'], ['PlainTime', 'ZonedDateTime'], ['PlainYearMonth', 'PlainYearMonth'], ['PlainMonthDay', 'PlainMonthDay'], ['ZonedDateTime', 'ZonedDateTime']]) { const o = Temporal[from].from('2020-01-02T03:04:05[UTC]'); Temporal[to].from(o, { get overflow() { o.x = 1; } }); out.push(o.x); } return out.join('')",
            "1111111111",
        ),
    ] {
        assert_eq!(
            eval_str(
                r,
                &format!(
                    "(function () {{ function bytes() {{ const b = new ArrayBuffer(8, {{ maxByteLength: 8 }}); new Uint8Array(b).set([1, 2, 3, 4, 5, 6, 7, 8]); return b; }} {src}; }})()"
                )
            ),
            expected,
            "{src}"
        );
    }
}

/// Calls every function of the standard library on a receiver that its
/// arguments change whenever it looks at them.
const ATTACKS: &str = include_str!("boa_attacks.js");

#[test]
fn no_builtin_panics() {
    on_tab_thread(|| {
        let start = || {
            let mut realm = realm();
            eval(realm.as_mut(), ATTACKS);
            realm
        };
        let mut realm = start();
        let functions = eval_num(realm.as_mut(), "functions.length") as usize;
        assert!(functions > 800, "{functions} functions");
        let mut panicked = Vec::new();
        for i in 0..functions {
            let name = eval_str(realm.as_mut(), &format!("functions[{i}].name"));
            let attack = catch_unwind(AssertUnwindSafe(|| {
                eval(realm.as_mut(), &format!("attack({i})"));
                realm.run_microtasks();
            }));
            if attack.is_err() {
                panicked.push(name);
                // What a panic leaves behind is not to be used again.
                std::mem::forget(std::mem::replace(&mut realm, start()));
            }
        }
        assert!(
            panicked.is_empty(),
            "{} panicked:\n{}",
            panicked.len(),
            panicked.join("\n")
        );
    });
}
