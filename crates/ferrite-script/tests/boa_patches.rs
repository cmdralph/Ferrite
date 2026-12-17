//! Defects of Boa that its vendored copy fixes (vendor/README.md): values
//! left on the value stack, the order in which jumps and exceptions close
//! iterators and run `finally` blocks, async generators that never settle,
//! and built-ins that panic on page input.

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

/// The same for calls that are refused because they nest too deeply, whose
/// operands no frame takes over.
#[test]
fn refused_calls_leave_no_operands() {
    let mut failed = Vec::new();
    for refused in [
        "f(1, 2)",
        "f(...[1, 2])",
        "new Plain(1, 2)",
        "new Plain(...[1, 2])",
        "new Derived(1, 2)",
        "Math.max(1, 2)",
        "new Map([])",
        "bound(1, 2)",
        "proxy(1, 2)",
        "new proxy(1, 2)",
        "[1].map(f)",
        "Reflect.apply(f, 1, [2, 3])",
        "Reflect.construct(Plain, [2, 3])",
        "o.getter",
        "`${o}`",
        "f`${1}${2}`",
        "(0, eval)('1')",
    ] {
        let mut realm = realm_with_limits(Limits {
            recursion: 32,
            stack_size: 1 << 12,
            ..Limits::default()
        });
        let r = realm.as_mut();
        eval(
            r,
            "function f() {} class Plain {} class Derived extends Plain { constructor() { super(1, 2); } }\n\
             var bound = f.bind(1, 2, 3), proxy = new Proxy(function () {}, {}), refusals = 0;\n\
             var o = { get getter() { return 1; }, toString() { return 's'; } };\n\
             function list(a, b, c) { return `${a},${b},${c}`; }\n\
             function down(g) { try { return down(g); } catch { return g(); } }",
        );
        // `down` finds the deepest frame that can resume the generator, which can call nothing
        // there. What it leaves behind counts when it can.
        let got = eval_str(
            r,
            &format!(
                "const it = (function* () {{ for (let i = 0; i < 3000; i++) try {{ {refused}; }} catch {{ refusals++; }} yield; f(); return 2; }})();\n\
                 down(() => it.next()); list(1, it.next().value, 3)"
            ),
        );
        let refusals = eval_num(r, "refusals");
        if got != "1,2,3" || refusals != 3000.0 {
            failed.push(format!("{refused}: {got}, {refusals} refused"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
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
            "inner-finally-loop-end-v-true",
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

/// What leaves a `try` block or a loop, and how.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Leaves {
    /// Not at all: the `finally` block ends normally.
    Falls,
    ContinueInner,
    BreakInner,
    ContinueOuter,
    BreakOuter,
    BreakBlock,
    Return(&'static str),
    Throw(&'static str),
}

/// The iterators of these tests: `next`, then done. Closing one logs its
/// name and, with `bad`, throws. `drive` runs a function or generator, and
/// with `how` ends the generator where it waits.
const ITERATORS: &str = "
    var out; const log = x => { out.push(x); };
    const thrower = x => { throw x; };
    const iter = (name, bad, i = 0) => ({ [Symbol.iterator]: () => ({
        next: () => ({ value: undefined, done: i++ > 0 }),
        return() { log(name); if (bad) throw bad; return {}; } }) });
    const aiter = (name, bad, i = 0) => ({ [Symbol.asyncIterator]: () => ({
        next: async () => ({ value: undefined, done: i++ > 0 }),
        async return() { log(name); await 1; if (bad) throw bad; return {}; } }) });
    function drive(f, how) {
        out = [];
        try {
            let r = f();
            if (r && r.next) { let first = r.next(); r = (how ? r[how](how[0]) : first).value; }
            log('= ' + r);
        } catch (e) { log('! ' + e); }
        return out.join(' ');
    }
    async function driveAsync(f, how) {
        out = [];
        try {
            let r = f();
            if (r.next) { let first = await r.next(); r = (how ? await r[how](how[0]) : first).value; }
            log('= ' + await r);
        } catch (e) { log('! ' + e); }
        out = out.join(' ');
    }";

/// Every way out of two nested loops with a `finally` block in each, where
/// the inner block ends normally, jumps or throws, in every kind of
/// function. The expected orders follow from ECMA-262:
///
/// - §14.15.3 "Runtime Semantics: Evaluation" of `try` `finally`: "Let F be
///   Completion(Evaluation of Finally). If F is a normal completion, set F to
///   B": the block runs before anything outside it, and replaces what left
///   the `try` block unless it ends normally.
/// - §14.7.5.7 ForIn/OfBodyEvaluation, step 6.l to n: the body's completion
///   is complete, with the `finally` blocks in it, before LoopContinues is
///   false and "Return ? IteratorClose(iteratorRecord, status)"
///   (AsyncIteratorClose for `for await`).
/// - §14.7.1.1 LoopContinues: a `continue` for this loop closes nothing; one
///   for a loop outside, a `break`, a `return` and an exception do.
/// - §7.4.11 IteratorClose, steps 5 and 6, and §7.4.13 AsyncIteratorClose: an
///   exception of the `return` method replaces any completion but a throw.
/// - §27.5.3.7 GeneratorYield, §27.6.3.8 AsyncGeneratorYield and the `yield*`
///   of §15.5.5: `return()` is a return completion of the `yield` or
///   `yield*`, so that it goes through all of this like a `return`.
#[test]
fn jumps_run_finally_blocks_and_close_iterators_in_order() {
    use Leaves::*;

    /// What is logged after the inner `finally` block, or after the inner
    /// pattern's `try` statement.
    fn expected(how: Leaves, bad: bool) -> String {
        match how {
            Falls => unreachable!("replaced"),
            ContinueInner => "-b g -a end = undefined".to_string(),
            _ if bad && !matches!(how, Throw(_)) => "b g a ! z".to_string(),
            BreakInner => "b -b g -a end = undefined".to_string(),
            ContinueOuter => "b g -a end = undefined".to_string(),
            BreakOuter => "b g a -a end = undefined".to_string(),
            BreakBlock => "b g a end = undefined".to_string(),
            Return(value) => format!("b g a = {value}"),
            Throw(error) => format!("b g a ! {error}"),
        }
    }

    let mut realm = realm();
    let r = realm.as_mut();
    eval(r, ITERATORS);
    let mut failed = Vec::new();
    let mut count = 0;
    for (function, is_async, generator) in [
        ("function", false, false),
        ("function*", false, true),
        ("async function", true, false),
        ("async function*", true, true),
    ] {
        let mut jumps = vec![
            ("continue;", ContinueInner, None),
            ("break;", BreakInner, None),
            ("continue outer;", ContinueOuter, None),
            ("break outer;", BreakOuter, None),
            ("break block;", BreakBlock, None),
            ("return 1;", Return("1"), None),
            ("throw 2;", Throw("2"), None),
            ("thrower(2);", Throw("2"), None),
            // The jump is inside a `catch` that must not see anything.
            (
                "try { return 1; } catch { log('caught'); }",
                Return("1"),
                None,
            ),
            (
                "try { break outer; } catch { log('caught'); }",
                BreakOuter,
                None,
            ),
            ("for (const k in { a: 1 }) break outer;", BreakOuter, None),
            ("switch (1) { case 1: return 1; }", Return("1"), None),
            (
                "with ({}) { let l = 1; (() => l)(); return l; }",
                Return("1"),
                None,
            ),
        ];
        if generator {
            for wait in ["yield;", "yield* [1, 2];", "thrower(yield* [1, 2]);"] {
                jumps.push((wait, Return("r"), Some("return")));
            }
            jumps.push(("yield;", Throw("t"), Some("throw")));
            jumps.push((
                "yield* (function* () { yield; })();",
                Throw("t"),
                Some("throw"),
            ));
        }
        let loops: &[(&str, &str)] = if is_async {
            &[("", ""), ("await", "a")]
        } else {
            &[("", "")]
        };
        for (jump, leaves, how) in jumps {
            for (finally, replaced) in [
                ("", Falls),
                ("k = 1; continue;", ContinueInner),
                ("k = 1; break;", BreakInner),
                ("k = 1; continue outer;", ContinueOuter),
                ("k = 1; break block;", BreakBlock),
                ("return 3;", Return("3")),
                ("throw 4;", Throw("4")),
                ("try { throw 5; } catch {}", Falls),
                ("for (const c of iter('c')) { k = 1; break; }", Falls),
            ] {
                for (await_, a) in loops {
                    for bad in [false, true] {
                        let leaves = if replaced == Falls { leaves } else { replaced };
                        let mut order = format!("f {}", expected(leaves, bad));
                        if finally.contains("iter('c')") {
                            order.insert_str(2, "c ");
                        }
                        let bad = if bad { ", 'z'" } else { "" };
                        let body = format!(
                            "{function} () {{ var k = 0; block: {{ outer: for {await_}(const x of {a}iter('a')) {{ try {{\n\
                             for {await_}(const y of {a}iter('b'{bad})) {{ try {{ {jump} }} finally {{ log('f'); {finally} }} }}\n\
                             log('-b'); }} finally {{ log('g'); }} }} log('-a'); }} log('end'); }}"
                        );
                        let how = how.map_or("undefined".to_string(), |how| format!("'{how}'"));
                        let got = if is_async {
                            eval(r, &format!("driveAsync({body}, {how})"));
                            assert!(r.run_microtasks().is_empty());
                            eval_str(r, "String(out)")
                        } else {
                            eval_str(r, &format!("drive({body}, {how})"))
                        };
                        count += 1;
                        if got != order {
                            failed.push(format!(
                                "{body} {how}\n  is       {got}\n  expected {order}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {count} failed:\n{}",
        failed.len(),
        failed[..failed.len().min(10)].join("\n")
    );
}

/// The same for what leaves a pattern in the middle: §8.6.2 and §13.15.5.2
/// (array patterns): "If iteratorRecord.[[Done]] is false, return ?
/// IteratorClose(iteratorRecord, status)", before the statement around the
/// pattern sees the completion.
#[test]
fn patterns_close_their_iterators_in_order() {
    let mut realm = realm();
    let r = realm.as_mut();
    eval(r, ITERATORS);
    let mut failed = Vec::new();
    for pattern in [
        "const [p = X] = iter('b'B);",
        "[out.p = X] = iter('b'B);",
        "thrower([out.p = X] = iter('b'B));",
        "for (const [p = X] of [iter('b'B)]);",
        "const { q: [p = X] = iter('b'B) } = {};",
        "try { throw iter('b'B); } catch ([p = X]) {}",
    ] {
        for (x, how, left) in [
            ("thrower(2)", "undefined", "! 2"),
            ("(yield)", "'return'", "= r"),
            ("(yield* [1, 2])", "'return'", "= r"),
            ("(yield)", "'throw'", "! t"),
            // The inner pattern's iterator closes first.
            ("([k = (yield)] = iter('c'))", "'return'", "= r"),
        ] {
            for (finally, end) in [
                ("", format!("a {left}")),
                ("k = 1; continue;", "-a = undefined".to_string()),
                ("k = 1; break;", "a -a = undefined".to_string()),
                ("return 3;", "a = 3".to_string()),
                ("throw 4;", "a ! 4".to_string()),
            ] {
                for bad in [false, true] {
                    let inner = if x.contains("iter('c')") { "c " } else { "" };
                    // `for (const [p = X] of [...])` closes an array's iterator, too,
                    // which logs nothing.
                    let end = if bad && finally.is_empty() && !left.starts_with('!') {
                        "a ! z"
                    } else {
                        &end
                    };
                    let order = format!("{inner}b f {end}");
                    let statement = pattern
                        .replace('X', x)
                        .replace('B', if bad { ", 'z'" } else { "" });
                    let function = if how == "undefined" {
                        "function"
                    } else {
                        "function*"
                    };
                    let body = format!(
                        "{function} () {{ var k; for (const x of iter('a')) {{ try {{ {statement} }} finally {{ log('f'); {finally} }} }} log('-a'); }}"
                    );
                    let got = eval_str(r, &format!("drive({body}, {how})"));
                    if got != order {
                        failed.push(format!(
                            "{body} {how}\n  is       {got}\n  expected {order}"
                        ));
                    }
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Exceptions that a `finally` block or a loop holds on to, and iterators
/// that an exception leaves open: none may be taken for another's.
#[test]
fn nothing_stays_behind_for_a_later_return_or_loop() {
    for (name, src, expected) in [
        (
            "return() in the finally of a catch that threw (yield*)",
            "drive(function* () { try { throw 1; } catch { throw 2; } finally { yield* [1, 2]; } }, 'return')",
            "= r",
        ),
        (
            "return() in the finally of a catch that threw (yield)",
            "drive(function* () { try { throw 1; } catch { throw 2; } finally { yield; } }, 'return')",
            "= r",
        ),
        (
            "return() after a discarded exception (yield*)",
            "(function () { for (;;) { try { throw 1; } catch { throw 'stale'; } finally { break; } } })(); drive(function* () { yield* [1, 2]; }, 'return')",
            "= r",
        ),
        (
            "return() after a discarded exception (yield)",
            "(function () { for (;;) { try { throw 1; } catch { throw 'stale'; } finally { break; } } })(); drive(function* () { yield; }, 'return')",
            "= r",
        ),
        (
            "a catch in the finally after a catch that threw",
            "drive(function () { try { throw 1; } catch { throw 2; } finally { try { throw 3; } catch {} } })",
            "! 2",
        ),
        (
            "a cancelled return() has no value (yield*)",
            "drive(function* () { var k; l: { try { yield* [1, 2]; } finally { k = 1; break l; } } }, 'return')",
            "= undefined",
        ),
        (
            "a cancelled return() has no value (yield)",
            "drive(function* () { var k; l: { try { yield; } finally { k = 1; break l; } } }, 'return')",
            "= undefined",
        ),
        (
            "nor has one that an iterator's exception replaces",
            "drive(function* () { try { for (const x of iter('a', 'z')) yield; } catch (e) { log(e); } }, 'return')",
            "a z = undefined",
        ),
        (
            "a loop goes on after the return() of a delegate",
            "drive(function* () { for (const x of [1, 2]) { log(x); try { yield* [1, 2]; } finally { continue; } } }, 'return') + drive(function* () { for (const x of [1, 2, 3]) { try { yield* [1, 2]; } finally { continue; } } }, 'return')",
            "1 2 = 1= 1",
        ),
        (
            "an exception in for-in",
            "drive(function () { for (const x of [1, 2]) { log(x); try { for (const k in { k: 1 }) throw 1; } catch {} } })",
            "1 2 = undefined",
        ),
        (
            "for-in closes no iterator",
            "Object.prototype.return = function () { log('BAD'); return 1; }; try { drive(function () { for (const k in { a: 1 }) break; a: { for (const k in { a: 1 }) break a; } b: for (const x of iter('a', 'z')) for (const k in { a: 1 }) continue b; for (const k in { a: 1 }) return 1; }) + drive(function* () { for (const k in { a: 1 }) yield; }, 'return') } finally { delete Object.prototype.return; }",
            "= 1= r",
        ),
        (
            "next() of a pattern throws",
            "drive(function () { for (const x of [1, 2]) { log(x); try { const [a] = { [Symbol.iterator]: () => ({ next: () => thrower(3) }) }; } catch (e) { log(e); } } })",
            "1 3 2 3 = undefined",
        ),
        (
            "the value of a pattern throws",
            "drive(function () { for (const x of [1, 2]) { log(x); try { const [a] = { [Symbol.iterator]: () => ({ next: () => ({ get value() { return thrower(3); } }) }) }; } catch (e) { log(e); } } })",
            "1 3 2 3 = undefined",
        ),
        (
            "a pattern does not step an iterator that is done",
            "drive(function () { var i = 0; const [a, b, ...c] = { [Symbol.iterator]: () => ({ next: () => { log('next'); return { done: true }; } }) }; return c.length; })",
            "next = 0",
        ),
        (
            "the close of a loop in a catch inside it",
            "drive(function () { for (const x of iter('a', 'z')) { try { return 1; } catch (e) { log('caught'); } } })",
            "a ! z",
        ),
        (
            "the close of a loop in a catch around it",
            "drive(function () { for (const x of iter('a')) { try { for (const y of iter('b', 'z')) return 1; } catch (e) { log(e); } } return 2; })",
            "b z = 2",
        ),
        (
            "two jumps through two finally blocks",
            "[0, 1].map(which => drive(function () { l: { try { try { if (which) break l; return 1; } finally {} } finally {} } return 2; })).join()",
            "= 1,= 2",
        ),
        (
            "continue with the outer of two labels",
            "drive(function () { a: b: for (const x of [1, 2]) { log(x); continue a; } })",
            "1 2 = undefined",
        ),
    ] {
        let mut realm = realm_with_limits(Limits {
            loop_iterations: 1000,
            ..Limits::default()
        });
        let r = realm.as_mut();
        eval(r, ITERATORS);
        assert_eq!(eval_str(r, src), expected, "{name}");
    }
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
/// `join` concatenates long lists piece by piece.
#[test]
fn join_of_long_lists() {
    let mut realm = realm();
    let src = "\
        const failed = [];\n\
        for (const n of [1, 32768, 32769, 65537])\n\
            for (const sep of [',', '', '\u{20ac}'])\n\
                for (const at of [-1, 0, n - 1]) {\n\
                    const list = Array.from({ length: n }, (_, i) =>\n\
                        i === at ? '\u{1d11e}' : i % 7 ? String(i % 10) : null);\n\
                    let expected = '';\n\
                    for (let i = 0; i < n; i++)\n\
                        expected += (i ? sep : '') + (list[i] ?? '');\n\
                    if (list.join(sep) !== expected) failed.push([n, sep, at]);\n\
                }\n\
        [].join.call({ length: 200001 }, '-') === '-'.repeat(200000) && failed.length === 0\n\
            ? 'ok' : JSON.stringify(failed)";
    assert_eq!(eval_str(realm.as_mut(), src), "ok");
}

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

/// Attacks the functions `first`, `first + threads`, …, and returns the names
/// of those that panicked.
fn attack_functions(first: usize, threads: usize) -> Vec<String> {
    let start = || {
        let mut realm = realm();
        eval(realm.as_mut(), ATTACKS);
        realm
    };
    let mut realm = start();
    let functions = eval_num(realm.as_mut(), "functions.length") as usize;
    assert!(functions > 800, "{functions} functions");
    let mut panicked = Vec::new();
    for i in (first..functions).step_by(threads) {
        let attack = catch_unwind(AssertUnwindSafe(|| {
            eval(realm.as_mut(), &format!("attack({i})"));
            realm.run_microtasks();
        }));
        if attack.is_err() {
            // What a panic leaves behind is not to be used again.
            std::mem::forget(std::mem::replace(&mut realm, start()));
            panicked.push(eval_str(realm.as_mut(), &format!("functions[{i}].name")));
        }
    }
    panicked
}

#[test]
fn no_builtin_panics() {
    const THREADS: usize = 4;
    let threads: Vec<_> = (0..THREADS)
        .map(|first| {
            std::thread::spawn(move || on_tab_thread(move || attack_functions(first, THREADS)))
        })
        .collect();
    let panicked: Vec<String> = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect();
    assert!(
        panicked.is_empty(),
        "{} panicked:\n{}",
        panicked.len(),
        panicked.join("\n")
    );
}
