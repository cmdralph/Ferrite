//! Microtasks, unhandled rejections, error reports, limits and hostile
//! nesting on the Boa backend.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::{
    TAB_NATIVE_STACK, eval, eval_bool, eval_err, eval_err_message, eval_str, on_tab_thread, realm,
    realm_with_limits,
};
use ferrite_script::{CallArgs, Limits, Microtask, Realm, ScriptOrigin, Throw, Value};

fn log(realm: &mut dyn Realm) -> String {
    eval_str(realm, "log.join(',')")
}

fn object(v: Value) -> ferrite_script::Object {
    match v {
        Value::Object(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

// ----- microtasks -----

#[test]
fn promise_jobs_and_host_microtasks_share_one_fifo_queue() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var log = []; Promise.resolve().then(function () { log.push('p1'); });",
    );
    realm.queue_microtask(Microtask::Host(Box::new(|realm: &mut dyn Realm| {
        let global = realm.global();
        let log = object(realm.get(&global, "log").expect("log"));
        let push = realm.get(&log, "push").expect("push");
        realm
            .call(&push, &Value::Object(log), &[Value::from("h1")])
            .expect("push h1");
    })));
    eval(
        realm.as_mut(),
        "Promise.resolve().then(function () { log.push('p2'); });",
    );
    let callback = object(eval(
        realm.as_mut(),
        "(function () {
           log.push('c1');
           Promise.resolve().then(function () { log.push('p4'); });
         })",
    ));
    realm.queue_microtask(Microtask::Callback(callback));
    eval(
        realm.as_mut(),
        "Promise.resolve().then(function () { log.push('p3'); });",
    );
    // Nothing runs until the checkpoint.
    assert_eq!(log(realm.as_mut()), "");
    let escaped = realm.run_microtasks();
    assert!(escaped.is_empty());
    assert_eq!(log(realm.as_mut()), "p1,h1,p2,c1,p3,p4");
    // The queue is empty afterwards.
    assert!(realm.run_microtasks().is_empty());
    assert_eq!(log(realm.as_mut()), "p1,h1,p2,c1,p3,p4");
}

#[test]
fn eval_script_runs_no_microtasks() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var done = false; Promise.resolve().then(function () { done = true; });",
    );
    assert!(!eval_bool(realm.as_mut(), "done"));
    realm.run_microtasks();
    assert!(eval_bool(realm.as_mut(), "done"));
}

#[test]
fn escaped_exceptions_are_returned_not_fatal() {
    let mut realm = realm_with_limits(Limits {
        loop_iterations: 10_000,
        ..Limits::default()
    });
    eval(realm.as_mut(), "var log = [];");
    let thrower = object(eval(
        realm.as_mut(),
        "(function () { throw new TypeError('from callback'); })",
    ));
    realm.queue_microtask(Microtask::Callback(thrower));
    eval(
        realm.as_mut(),
        "Promise.resolve().then(function () { while (true) {} });
         Promise.resolve().then(function () { log.push('after'); });
         Promise.resolve().then(function () { throw new Error('caught by the promise'); });",
    );
    let escaped = realm.run_microtasks();
    assert_eq!(escaped.len(), 2, "{escaped:?}");
    assert_eq!(
        realm.error_report(&escaped[0]).message,
        "TypeError: from callback"
    );
    assert!(
        realm
            .error_report(&escaped[1])
            .message
            .starts_with("RangeError")
    );
    assert_eq!(log(realm.as_mut()), "after");
}

#[test]
fn unhandled_rejections_exclude_handled_ones() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var p1 = Promise.reject(1);
         var p2 = Promise.reject(2); p2.catch(function () {});
         var p3 = Promise.reject(3);
         Promise.resolve().then(function () { p3.catch(function () {}); });
         var p4 = Promise.resolve().then(function () { throw 4; });",
    );
    realm.run_microtasks();
    let rejections = realm.take_unhandled_rejections();
    let reasons: Vec<f64> = rejections
        .iter()
        .map(|(_, reason)| reason.as_number().expect("number reason"))
        .collect();
    assert_eq!(reasons, vec![1.0, 4.0]);
    let p1 = eval(realm.as_mut(), "p1");
    assert!(Value::Object(rejections[0].0.clone()).strict_equals(&p1));
    // Taken: the list starts over.
    assert!(realm.take_unhandled_rejections().is_empty());

    // A deferred rejected from Rust without a handler.
    let deferred = realm.new_promise();
    realm
        .call(
            &Value::Object(deferred.reject.clone()),
            &Value::Undefined,
            &[Value::from("nope")],
        )
        .expect("reject");
    let rejections = realm.take_unhandled_rejections();
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].0, deferred.promise);
    assert_eq!(rejections[0].1.as_str(), Some("nope"));
}

#[test]
fn deferreds_resolve_through_microtasks() {
    let mut realm = realm();
    let deferred = realm.new_promise();
    let global = realm.global();
    realm
        .set(&global, "p", Value::Object(deferred.promise.clone()))
        .expect("set");
    eval(
        realm.as_mut(),
        "var got; p.then(function (v) { got = v; });",
    );
    realm
        .call(
            &Value::Object(deferred.resolve),
            &Value::Undefined,
            &[Value::from(42)],
        )
        .expect("resolve");
    assert!(eval_bool(realm.as_mut(), "got === undefined"));
    realm.run_microtasks();
    assert!(eval_bool(realm.as_mut(), "got === 42"));
}

// ----- error reports -----

#[test]
fn error_reports_are_document_relative() {
    let mut realm = realm();
    let origin = ScriptOrigin {
        name: "https://example.test/page.html".to_string(),
        start_line: 10,
        muted_errors: false,
    };
    let thrown = realm
        .eval_script("var a = 1;\n\n  throw new TypeError('bad thing');", &origin)
        .expect_err("throws");
    let report = realm.error_report(&thrown);
    assert_eq!(report.message, "TypeError: bad thing");
    assert_eq!(report.filename, "https://example.test/page.html");
    assert_eq!(report.line, 12);
    assert!(report.column > 0);
    assert!(report.stack.is_some());

    // An engine-raised error inside a function: reported where it happened.
    let thrown = realm
        .eval_script(
            "function f() {\n  return null.x;\n}\nf();",
            &ScriptOrigin {
                start_line: 3,
                ..origin.clone()
            },
        )
        .expect_err("throws");
    let report = realm.error_report(&thrown);
    assert!(report.message.starts_with("TypeError"), "{report:?}");
    assert_eq!(report.line, 4);
    // Boa points at the property name: `x` in `  return null.x;`.
    assert_eq!(report.column, 15);

    // Syntax errors carry the parser's position.
    let thrown = realm
        .eval_script(
            "var ok = 1;\nvar = ;",
            &ScriptOrigin {
                start_line: 5,
                ..origin.clone()
            },
        )
        .expect_err("syntax error");
    let report = realm.error_report(&thrown);
    assert!(report.message.starts_with("SyntaxError"), "{report:?}");
    assert_eq!(report.filename, "https://example.test/page.html");
    assert_eq!(report.line, 6);

    // Thrown primitives.
    let thrown = realm
        .eval_script("\nthrow 42;", &origin)
        .expect_err("throws");
    let report = realm.error_report(&thrown);
    assert_eq!(report.message, "42");
    assert_eq!(report.line, 11);
}

/// Reports never throw and never run page code: a thrown object's own
/// `toString` and an error's `name`/`message` getters are not called (they
/// would let the reported error run script, or throw again, from the
/// host's error reporting).
#[test]
fn error_reports_never_throw() {
    let mut realm = realm();
    let r = realm.as_mut();
    eval(r, "var ran = [];");
    assert_eq!(
        eval_err_message(
            r,
            "throw { toString: function () { ran.push('a'); throw 1; } }"
        ),
        "[object Object]"
    );
    assert_eq!(
        eval_err_message(
            r,
            "throw { toString: function () { ran.push('b'); return 'custom'; } }"
        ),
        "[object Object]"
    );
    assert_eq!(
        eval_err_message(
            r,
            "throw { [Symbol.toStringTag]: 'Tagged', toString: class {} }"
        ),
        "[object Tagged]"
    );
    assert_eq!(
        eval_err_message(
            r,
            "throw Object.defineProperty({}, Symbol.toStringTag, { get() { ran.push('c'); return 'T'; } })"
        ),
        "[object Object]"
    );
    assert_eq!(
        eval_err_message(
            r,
            "var e = new Error('m'); Object.defineProperty(e, 'name', { get: function () { ran.push('d'); throw 1; } }); throw e"
        ),
        "Error: m"
    );
    assert_eq!(
        eval_err_message(
            r,
            "var e = new Error('m'); Object.defineProperty(e, 'message', { get: function () { ran.push('e'); return 'x'; } }); throw e"
        ),
        "Error"
    );
    assert_eq!(
        eval_err_message(
            r,
            "var e = new TypeError('m'); Object.setPrototypeOf(e, new Proxy(TypeError.prototype, { get() { ran.push('f'); return 'P'; } })); throw e"
        ),
        "Error: m"
    );
    assert_eq!(
        eval_err_message(r, "var e = new Error('m'); e.name = {}; throw e"),
        "Error: m"
    );
    assert_eq!(
        eval_err_message(r, "var e = new Error(); e.name = 7; throw e"),
        "7"
    );
    // An object inheriting Error.prototype.toString is described like an
    // error, from its data properties.
    assert_eq!(
        eval_err_message(
            r,
            "throw Object.assign(Object.create(Error.prototype), { name: 'Like', message: 'an error' })"
        ),
        "Like: an error"
    );
    assert_eq!(eval_str(r, "ran.join()"), "");
    assert_eq!(
        eval_err_message(r, "var e = new Error('m'); e.toString = null; throw e"),
        "Error: m"
    );
    assert_eq!(eval_err_message(r, "throw new Error()"), "Error");
    assert_eq!(eval_err_message(r, "throw Symbol('s')"), "Symbol(s)");
    let thrown = Throw(Value::Undefined);
    assert_eq!(realm.error_report(&thrown).message, "undefined");
    let made = realm.new_error(ferrite_script::ErrorKind::ReferenceError, "made");
    assert_eq!(realm.error_report(&made).message, "ReferenceError: made");
}

// ----- limits -----

fn small_limits() -> Limits {
    Limits {
        loop_iterations: 100_000,
        recursion: 512,
        stack_size: 1 << 16,
        native_stack: TAB_NATIVE_STACK,
    }
}

/// `callBack(f)`: calls `f()` from Rust.
fn call_back(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    realm.call(args.arg(0), &Value::Undefined, &[])
}

fn install_call_back(realm: &mut dyn Realm) {
    let function = realm.new_function("callBack", 1, call_back, None);
    let global = realm.global();
    realm
        .set(&global, "callBack", Value::Object(function))
        .expect("install");
}

#[test]
fn runaway_scripts_end_with_errors() {
    on_tab_thread(|| {
        let mut realm = realm_with_limits(small_limits());
        install_call_back(realm.as_mut());
        let r = realm.as_mut();
        let start = Instant::now();
        assert!(eval_err_message(r, "while (true) {}").starts_with("RangeError"));
        // Uncatchable: `catch` does not see it, even through a native.
        eval_err(r, "try { while (true) {} } catch (e) {}");
        eval_err(
            r,
            "for (;;) { try { callBack(function () { while (true) {} }); } catch (e) {} }",
        );
        assert!(eval_err_message(r, "function f() { f(); } f()").starts_with("RangeError"));
        // Too much recursion can be caught, as in browsers.
        let caught = "e instanceof RangeError && e.message === 'Maximum call stack size exceeded'";
        assert!(eval_bool(
            r,
            &format!(
                "function g() {{ try {{ return g(); }} catch (e) {{ return {caught}; }} }} g()"
            )
        ));
        // Recursion through natives.
        assert!(eval_err_message(r, "function h() { callBack(h); } h()").starts_with("RangeError"));
        assert!(eval_bool(
            r,
            &format!(
                "function k() {{ try {{ return callBack(k); }} catch (e) {{ return {caught}; }} }} k()"
            )
        ));
        // A getter recursing through the engine's own host calls.
        eval_err(r, "var o = { get x() { return this.x; } }; o.x");
        assert!(start.elapsed() < Duration::from_secs(60));
        // The realm is still usable afterwards.
        assert_eq!(eval_str(r, "'still ' + 'alive'"), "still alive");
    });
}

/// `swallow(f)`: calls `f()` from Rust and returns `undefined` whatever
/// happens — as an event dispatch reports a listener's exception and
/// returns normally.
fn swallow(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    match realm.call(args.arg(0), &Value::Undefined, &[]) {
        Ok(_) | Err(_) => Ok(Value::Undefined),
    }
}

/// `three(a, b, c)` joins its arguments; `big()` makes a call that needs
/// nearly all of [`small_limits`]' value stack, so it fails if earlier
/// host calls left values behind on it.
fn install_swallow(realm: &mut dyn Realm) {
    let function = realm.new_function("swallow", 1, swallow, None);
    let global = realm.global();
    realm
        .set(&global, "swallow", Value::Object(function))
        .expect("install");
    eval(
        realm,
        "function three(a, b, c) { return a + '-' + b + '-' + c; }\n\
         function big() { return (function () { return 'ok'; }).apply(null, new Array((1 << 16) - 2000)); }",
    );
}

/// Calls from Rust that fail before the callee runs (a class constructor
/// without `new`, a revoked proxy, a throwing `apply` trap lookup) or that
/// end in an uncatchable runtime limit used to leave their operands on
/// Boa's value stack: a native that then returned normally misaligned the
/// calling script's pending call (its arguments shifted), and the leftovers
/// accumulated until every call failed on the stack size limit.
#[test]
fn failed_host_calls_leave_the_caller_intact() {
    on_tab_thread(|| {
        let mut realm = realm_with_limits(small_limits());
        install_swallow(realm.as_mut());
        let r = realm.as_mut();
        eval(
            r,
            "var revoked = Proxy.revocable(function () {}, {}); revoked.revoke();\n\
             var trapless = new Proxy(function () {}, Object.defineProperty({}, 'apply', { get() { throw 1; } }));\n\
             function rec() { return rec(); }\n\
             var callees = [class {}, revoked.proxy, trapless, rec, function () { for (;;) {} }];",
        );
        for i in 0..5 {
            assert_eq!(
                eval_str(r, &format!("three(1, swallow(callees[{i}]), 2)")),
                "1-undefined-2",
                "callee {i}"
            );
        }
        eval(
            r,
            "for (var i = 0; i < 5000; i++) three(1, swallow(callees[i % 3]), 2);",
        );
        eval(
            r,
            "for (var i = 0; i < 20; i++) swallow(callees[3 + i % 2]);",
        );
        assert_eq!(eval_str(r, "big()"), "ok");
        assert_eq!(eval_str(r, "three(1, 2, 3)"), "1-2-3");
    });
}

/// The guard frame host calls run in is checked against the recursion and
/// value stack limits before it is entered, so a host call refused at the
/// limit leaves nothing behind either, at every depth around the limit.
#[test]
fn host_calls_at_the_limits_leave_the_caller_intact() {
    on_tab_thread(|| {
        let mut realm = realm_with_limits(small_limits());
        install_swallow(realm.as_mut());
        let r = realm.as_mut();
        eval(
            r,
            "function down(n) { return n === 0 ? three(1, swallow(class {}), 2) : down(n - 1); }\n\
             function mapped(n) { return n === 0 ? three(1, swallow(class {}), 2) : [0].map(() => mapped(n - 1))[0]; }\n\
             function wide(n, k) { return n === 0 ? three(1, swallow(class {}), 2) : wide.apply(null, [n - 1].concat(new Array(k))); }",
        );
        // Each call either completes intact or ends in a limit error;
        // returns (completed, limited).
        let sweep = |r: &mut dyn Realm, calls: Vec<String>| {
            let (mut completed, mut limited) = (0, 0);
            for call in calls {
                match r.eval_script(&call, &ScriptOrigin::new("t.js")) {
                    Ok(Value::String(s)) => {
                        assert_eq!(s, "1-undefined-2", "{call}");
                        completed += 1;
                    }
                    Ok(other) => panic!("{call} returned {other:?}"),
                    Err(thrown) => {
                        let message = r.error_report(&thrown).message;
                        assert!(message.starts_with("RangeError"), "{call}: {message}");
                        limited += 1;
                    }
                }
            }
            (completed, limited)
        };
        // Around the recursion limit (512).
        for f in ["down", "mapped"] {
            let calls = (100..530).map(|n| format!("{f}({n})")).collect();
            let (completed, limited) = sweep(r, calls);
            assert!(completed > 0 && limited > 0, "{f}: {completed} {limited}");
        }
        // Around the value stack limit (1 << 16 values): `n` frames holding
        // `k` arguments each.
        let calls = (200..208)
            .flat_map(|k| (250..340).map(move |n| format!("wide({n}, {k})")))
            .collect();
        let (completed, limited) = sweep(r, calls);
        assert!(completed > 0 && limited > 0, "wide: {completed} {limited}");
        assert_eq!(eval_str(r, "big()"), "ok");
        assert_eq!(eval_str(r, "three(1, 2, 3)"), "1-2-3");
    });
}

/// Promise jobs and `queueMicrotask` callbacks that fail before running
/// leave nothing on the value stack either.
#[test]
fn failed_microtasks_leave_the_stack_empty() {
    on_tab_thread(|| {
        let mut realm = realm_with_limits(small_limits());
        install_swallow(realm.as_mut());
        let r = realm.as_mut();
        eval(
            r,
            "for (var i = 0; i < 5000; i++) Promise.resolve(i).then(class {});",
        );
        // The handlers' TypeErrors reject the derived promises.
        assert!(r.run_microtasks().is_empty());
        assert_eq!(r.take_unhandled_rejections().len(), 5000);
        let class = object(eval(r, "(class {})"));
        for _ in 0..5000 {
            r.queue_microtask(Microtask::Callback(class.clone()));
        }
        assert_eq!(r.run_microtasks().len(), 5000);
        assert_eq!(eval_str(r, "big()"), "ok");
    });
}

#[test]
fn default_limits_stop_infinite_loops() {
    on_tab_thread(|| {
        let mut realm = realm();
        let start = Instant::now();
        assert!(eval_err_message(realm.as_mut(), "while (true) {}").starts_with("RangeError"));
        assert!(start.elapsed() < Duration::from_secs(120));
    });
}

/// Hostile source shapes that would overflow Boa's recursive parser,
/// compiler or AST destructor.
fn hostile_sources() -> Vec<(&'static str, String)> {
    const N: usize = 100_000;
    vec![
        ("parens", format!("{}1{}", "(".repeat(N), ")".repeat(N))),
        ("arrays", format!("{}{}", "[".repeat(N), "]".repeat(N))),
        ("blocks", format!("{}{}", "{".repeat(N), "}".repeat(N))),
        (
            "objects",
            format!("x = {}1{}", "{a:".repeat(N), "}".repeat(N)),
        ),
        (
            "functions",
            format!("{}{}", "function f(){".repeat(N), "}".repeat(N)),
        ),
        (
            "templates",
            format!("{}{}", "`${".repeat(N), "}`".repeat(N)),
        ),
        ("unclosed parens", "(".repeat(N)),
        ("nots", format!("{}1", "!".repeat(N))),
        ("ternaries", format!("{}1", "a?a:".repeat(N))),
        ("arrows", format!("x = {}1", "x=>".repeat(N))),
        ("ifs", format!("{}1", "if(1)".repeat(N))),
        ("else ifs", format!("if(0){{}}{}", "else if(0){}".repeat(N))),
        ("sums", format!("1{}", "+1".repeat(N))),
        ("members", format!("a{}", ".a".repeat(N))),
        ("commas", format!("1{}", ",1".repeat(N))),
        ("assignments", format!("var a; {}1", "a=".repeat(N))),
        ("news", format!("{}Object", "new ".repeat(N))),
        (
            "eval",
            format!("eval('{}1{}')", "(".repeat(N), ")".repeat(N)),
        ),
        (
            "Function",
            format!("Function('return {}1{}')", "[".repeat(N), "]".repeat(N)),
        ),
        (
            "JSON.parse",
            format!("JSON.parse('{}1{}')", "[".repeat(N), "]".repeat(N)),
        ),
        (
            "JSON.parse objects",
            format!("JSON.parse('{}1{}')", "{\"a\":".repeat(N), "}".repeat(N)),
        ),
        ("RegExp", format!("new RegExp('{}')", "(".repeat(N))),
    ]
}

#[test]
fn deep_nesting_neither_crashes_nor_hangs() {
    on_tab_thread(|| {
        let mut realm = realm();
        for (name, source) in hostile_sources() {
            let start = Instant::now();
            let result = realm.eval_script(&source, &ScriptOrigin::new("hostile.js"));
            let thrown = match result {
                Ok(v) => panic!("{name}: evaluated to {v:?}"),
                Err(thrown) => thrown,
            };
            let report = realm.error_report(&thrown);
            assert!(
                report.message.starts_with("SyntaxError")
                    || report.message.starts_with("RangeError"),
                "{name}: {report:?}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{name} took {:?}",
                start.elapsed()
            );
        }
        // Rust-side JSON parsing of deep text.
        let deep = format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(realm.json_parse(&deep).is_err());
        // Ordinary nesting still works.
        let fine = format!("{}1{}", "(".repeat(100), ")".repeat(100));
        assert_eq!(eval(realm.as_mut(), &fine).as_number(), Some(1.0));
    });
}

#[test]
fn nesting_errors_point_at_the_source() {
    let mut realm = realm();
    let source = format!("var x = 1;\n{}", "[".repeat(10_000));
    let thrown = realm
        .eval_script(
            &source,
            &ScriptOrigin {
                name: "deep.js".to_string(),
                start_line: 20,
                muted_errors: false,
            },
        )
        .expect_err("too deep");
    let report = realm.error_report(&thrown);
    assert!(report.message.starts_with("SyntaxError"), "{report:?}");
    assert_eq!(report.filename, "deep.js");
    assert_eq!(report.line, 21);
}
