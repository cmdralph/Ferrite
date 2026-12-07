//! The `console` namespace (Console Standard): logging levels, the
//! Formatter's specifiers, the text printer, `assert`, `count`, `group`,
//! `time` and `trace`, and its bounds against hostile values.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use std::time::Duration;

use ferrite_engine::{ConsoleLevel, HeadlessPage};

/// The console entries `source` added, with their levels.
fn logged(page: &mut HeadlessPage, source: &str) -> Vec<(ConsoleLevel, String)> {
    let before = page.console().len();
    assert!(page.evaluate_script(source), "script did not run: {source}");
    page.console()
        .into_iter()
        .skip(before)
        .map(|e| (e.level, e.message))
        .collect()
}

/// The messages `source` added.
fn messages(page: &mut HeadlessPage, source: &str) -> Vec<String> {
    logged(page, source).into_iter().map(|(_, m)| m).collect()
}

/// The one message `source` added.
fn message(page: &mut HeadlessPage, source: &str) -> String {
    let all = messages(page, source);
    assert_eq!(all.len(), 1, "expected one message from {source}: {all:?}");
    all.into_iter().next().unwrap()
}

fn page() -> HeadlessPage {
    js::page("<!doctype html><body><p>text</p></body>")
}

// ----------------------------------------------------------------------
// The namespace
// ----------------------------------------------------------------------

#[test]
fn console_is_a_namespace_on_the_global() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            js::eval(
                &mut page,
                "const d = Object.getOwnPropertyDescriptor(window, 'console'); \
                 [d.writable, d.enumerable, d.configurable, typeof console].join()"
            ),
            "true,false,true,object"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "const m = Object.getOwnPropertyDescriptor(console, 'log'); \
                 [m.writable, m.enumerable, m.configurable, console.log.name, \
                  console.log.length].join()"
            ),
            "true,true,true,log,0"
        );
        let names = [
            "assert",
            "clear",
            "debug",
            "error",
            "info",
            "log",
            "table",
            "trace",
            "warn",
            "dir",
            "dirxml",
            "count",
            "countReset",
            "group",
            "groupCollapsed",
            "groupEnd",
            "time",
            "timeLog",
            "timeEnd",
        ];
        for name in names {
            assert_eq!(
                js::eval(&mut page, &format!("typeof console.{name}")),
                "function",
                "console.{name}"
            );
        }
        // Detached calls work, as in browsers.
        assert_eq!(
            message(&mut page, "const log = console.log; log('detached')"),
            "detached"
        );
        assert_eq!(
            message(&mut page, "console.log.call(42, 'other this')"),
            "other this"
        );
    });
}

#[test]
fn levels() {
    js::on_tab_thread(|| {
        let mut page = page();
        let entries = logged(
            &mut page,
            "console.log('l'); console.info('i'); console.warn('w'); console.error('e'); \
             console.debug('d'); console.dirxml('x'); console.table('t'); console.dir('r');",
        );
        assert_eq!(
            entries,
            vec![
                (ConsoleLevel::Log, "l".to_string()),
                (ConsoleLevel::Info, "i".to_string()),
                (ConsoleLevel::Warn, "w".to_string()),
                (ConsoleLevel::Error, "e".to_string()),
                (ConsoleLevel::Debug, "d".to_string()),
                (ConsoleLevel::Log, "x".to_string()),
                (ConsoleLevel::Log, "t".to_string()),
                (ConsoleLevel::Log, "r".to_string()),
            ]
        );
        assert_eq!(
            page.console().last().map(|e| e.source.clone()),
            Some(js::URL.to_string())
        );
    });
}

#[test]
fn no_arguments_log_nothing() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert!(
            messages(
                &mut page,
                "console.log(); console.info(); console.warn(); console.error(); \
                 console.debug(); console.table();"
            )
            .is_empty()
        );
        // `dir()` prints its (undefined) item.
        assert_eq!(message(&mut page, "console.dir()"), "undefined");
    });
}

// ----------------------------------------------------------------------
// The printer
// ----------------------------------------------------------------------

#[test]
fn primitives() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            message(
                &mut page,
                "console.log('a', 1, -0, 1.5, NaN, -Infinity, true, null, undefined, 10n, \
                 Symbol('s'), Symbol())"
            ),
            "a 1 -0 1.5 NaN -Infinity true null undefined 10n Symbol(s) Symbol()"
        );
        // Top-level strings are raw, nested ones quoted.
        assert_eq!(
            message(&mut page, "console.log(['a', \"it's\", 'x\\ny', -0, 2n])"),
            "['a', 'it\\'s', 'x\\ny', -0, 2n]"
        );
        assert_eq!(
            message(&mut page, "console.log('line1\\nline2')"),
            "line1\nline2"
        );
    });
}

#[test]
fn arrays() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(message(&mut page, "console.log([1, 2, 3])"), "[1, 2, 3]");
        assert_eq!(message(&mut page, "console.log([])"), "[]");
        assert_eq!(
            message(&mut page, "console.log([1, , 3])"),
            "[1, empty × 1, 3]"
        );
        assert_eq!(
            message(&mut page, "console.log(new Array(5))"),
            "[empty × 5]"
        );
        assert_eq!(
            message(&mut page, "console.log([[[[1]]]])"),
            "[[[Array(1)]]]"
        );
        let long = message(
            &mut page,
            "console.log(Array.from({length: 150}, (_, i) => i))",
        );
        assert!(long.starts_with("[0, 1, 2, "), "{long}");
        assert!(long.ends_with("99, … 50 more items]"), "{long}");
        // A huge sparse array costs bounded work.
        let sparse = message(&mut page, "const s = []; s[1e9] = 1; console.log(s)");
        assert!(sparse.starts_with("[empty × "), "{sparse}");
        assert!(sparse.ends_with("more items]"), "{sparse}");
    });
}

#[test]
fn objects() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            message(&mut page, "console.log({a: 1, b: 'x', 'a-b': 2, 3: true})"),
            "{3: true, a: 1, b: 'x', 'a-b': 2}"
        );
        assert_eq!(message(&mut page, "console.log({})"), "{}");
        assert_eq!(message(&mut page, "console.log(Object.create(null))"), "{}");
        assert_eq!(
            message(
                &mut page,
                "class Foo { constructor() { this.x = 1; } } console.log(new Foo())"
            ),
            "Foo {x: 1}"
        );
        assert_eq!(
            message(&mut page, "console.log({a: {b: {c: {d: 1}}}})"),
            "{a: {b: {c: {…}}}}"
        );
        // Symbol-keyed and non-enumerable properties are not shown.
        assert_eq!(
            message(
                &mut page,
                "const o = {v: 1}; o[Symbol('k')] = 2; \
                 Object.defineProperty(o, 'hidden', {value: 3}); console.log(o)"
            ),
            "{v: 1}"
        );
        let wide = message(
            &mut page,
            "const w = {}; for (let i = 0; i < 1000; i++) w['k' + i] = i; console.log(w)",
        );
        assert!(wide.starts_with("{k0: 0, k1: 1, "), "{wide}");
        assert!(wide.ends_with("k99: 99, … 900 more}"), "{wide}");
    });
}

#[test]
fn cycles_print_circular() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            message(&mut page, "const a = {n: 1}; a.self = a; console.log(a)"),
            "{n: 1, self: [Circular]}"
        );
        assert_eq!(
            message(&mut page, "const x = [1]; x.push(x); console.log(x)"),
            "[1, [Circular]]"
        );
        // The same object twice side by side is not a cycle.
        assert_eq!(
            message(&mut page, "const s = {v: 1}; console.log([s, s])"),
            "[{v: 1}, {v: 1}]"
        );
    });
}

#[test]
fn functions_and_built_ins() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            message(&mut page, "function foo() {} console.log(foo)"),
            "ƒ foo()"
        );
        assert_eq!(message(&mut page, "console.log([() => 1])"), "[ƒ ()]");
        assert_eq!(message(&mut page, "console.log(class Bar {})"), "ƒ Bar()");
        assert_eq!(
            message(&mut page, "console.log(new Map([['a', 1], [{k: 2}, [3]]]))"),
            "Map(2) {'a' => 1, {k: 2} => [3]}"
        );
        assert_eq!(
            message(&mut page, "console.log(new Set([1, 'two']))"),
            "Set(2) {1, 'two'}"
        );
        assert_eq!(message(&mut page, "console.log(new Map())"), "Map(0) {}");
        assert_eq!(message(&mut page, "console.log(/a+b/gi)"), "/a+b/gi");
        let date = js::eval(&mut page, "new Date(0).toString()");
        assert_eq!(message(&mut page, "console.log(new Date(0))"), date);
        // Objects that only inherit from the built-ins' prototypes print
        // as plain objects.
        assert_eq!(
            message(
                &mut page,
                "const fake = Object.create(Map.prototype); fake.x = 1; console.log(fake)"
            ),
            "Map {x: 1}"
        );
        // Platform objects print with their interface name.
        assert_eq!(message(&mut page, "console.log(navigator)"), "Navigator {}");
        // Otherwise, by their @@toStringTag.
        assert_eq!(
            message(&mut page, "console.log(Math, [JSON])"),
            "Math {} [JSON {}]"
        );
    });
}

#[test]
fn errors() {
    js::on_tab_thread(|| {
        let mut page = page();
        let top = message(&mut page, "console.log(new TypeError('bad'))");
        assert!(top.starts_with("TypeError: bad"), "{top}");
        for line in top.lines().skip(1) {
            assert!(line.starts_with("    at "), "{top}");
        }
        assert_eq!(
            message(&mut page, "console.log({e: new RangeError('r')})"),
            "{e: RangeError: r}"
        );
        assert_eq!(
            message(
                &mut page,
                "class MyError extends Error { constructor(m) { super(m); this.name = 'MyError'; } } \
                 console.log([new MyError('mine')])"
            ),
            "[MyError: mine]"
        );
        let dom = message(
            &mut page,
            "try { atob('!'); } catch (e) { console.log([e]); }",
        );
        assert!(dom.starts_with("[InvalidCharacterError: "), "{dom}");
        let error = logged(&mut page, "console.error(new Error('x'))");
        assert_eq!(error.len(), 1);
        assert_eq!(error[0].0, ConsoleLevel::Error);
        assert!(error[0].1.starts_with("Error: x"), "{:?}", error[0]);
    });
}

#[test]
fn dom_nodes_print_as_markup() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(message(&mut page, "console.log(document)"), "#document");
        assert_eq!(
            message(&mut page, "console.log({doc: document}, [document])"),
            "{doc: #document} [#document]"
        );
    });
}

// ----------------------------------------------------------------------
// The Formatter
// ----------------------------------------------------------------------

#[test]
fn format_specifiers() {
    js::on_tab_thread(|| {
        let mut page = page();
        let cases = [
            ("'%s is %d years', 'Bob', 42.9", "Bob is 42 years"),
            ("'%i', '12px'", "12"),
            ("'%d', 'abc'", "NaN"),
            ("'%d', Symbol('q')", "NaN"),
            ("'%f', '1.5e1x'", "15"),
            ("'%s', Symbol('q')", "Symbol(q)"),
            ("'%s', {toString() { return 'custom'; }}", "custom"),
            ("'%o', {a: 1}", "{a: 1}"),
            ("'%O', [1, 'x']", "[1, 'x']"),
            ("'%o', 'str'", "'str'"),
            ("'%cred%c text', 'color: red', ''", "red text"),
            ("'100%% sure', 1", "100% sure 1"),
            ("'%s and %s', 'a'", "a and %s"),
            ("'%s', 'a', 'b', {c: 1}", "a b {c: 1}"),
            ("'%x %s', 'y'", "%x y"),
            ("'end %', 1", "end % 1"),
            ("1, '%s'", "1 %s"),
            ("'100%'", "100%"),
            ("'%s'", "%s"),
        ];
        for (args, expected) in cases {
            assert_eq!(
                message(&mut page, &format!("console.log({args})")),
                expected,
                "console.log({args})"
            );
        }
        // A throwing conversion prints the exception instead of throwing.
        let thrown = message(
            &mut page,
            "console.log('%s', {toString() { throw new Error('nope'); }})",
        );
        assert_eq!(thrown, "[Exception: Error: nope]");
    });
}

// ----------------------------------------------------------------------
// assert, count, group, time, trace, clear
// ----------------------------------------------------------------------

#[test]
fn assert_logs_only_failures() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert!(messages(&mut page, "console.assert(true, 'x'); console.assert(1)").is_empty());
        let entries = logged(
            &mut page,
            "console.assert(false); console.assert(0, 'x %s', 'y'); \
             console.assert('', {a: 1}); console.assert(null, 'extra', 2);",
        );
        assert_eq!(
            entries,
            vec![
                (ConsoleLevel::Error, "Assertion failed".to_string()),
                (ConsoleLevel::Error, "Assertion failed: x y".to_string()),
                (ConsoleLevel::Error, "Assertion failed: {a: 1}".to_string()),
                (ConsoleLevel::Error, "Assertion failed: extra 2".to_string()),
            ]
        );
        assert_eq!(message(&mut page, "console.assert()"), "Assertion failed");
    });
}

#[test]
fn count_and_count_reset() {
    js::on_tab_thread(|| {
        let mut page = page();
        let entries = logged(
            &mut page,
            "console.count(); console.count(undefined); console.count('a'); \
             console.countReset(); console.count('default'); console.count(1); \
             console.countReset('nope');",
        );
        assert_eq!(
            entries,
            vec![
                (ConsoleLevel::Info, "default: 1".to_string()),
                (ConsoleLevel::Info, "default: 2".to_string()),
                (ConsoleLevel::Info, "a: 1".to_string()),
                (ConsoleLevel::Info, "default: 1".to_string()),
                (ConsoleLevel::Info, "1: 1".to_string()),
                (
                    ConsoleLevel::Warn,
                    "Count for 'nope' does not exist".to_string()
                ),
            ]
        );
        // A label containing a specifier is not formatted.
        assert_eq!(message(&mut page, "console.count('%s')"), "%s: 1");
        // DOMString conversion of a Symbol throws a TypeError.
        assert_eq!(
            js::eval(
                &mut page,
                "try { console.count(Symbol()); 'no' } catch (e) { e instanceof TypeError }"
            ),
            "true"
        );
    });
}

#[test]
fn groups_indent() {
    js::on_tab_thread(|| {
        let mut page = page();
        let all = messages(
            &mut page,
            "console.group('G'); console.log('in'); console.groupCollapsed(); \
             console.warn('deeper\\nsecond'); console.groupEnd(); console.groupEnd(); \
             console.groupEnd(); console.log('out'); console.group('%s!', 'H'); \
             console.clear(); console.log('cleared');",
        );
        // `clear()` empties the console and closes the groups.
        assert_eq!(all, vec!["cleared"]);
        let all = messages(
            &mut page,
            "console.group('G'); console.log('in'); console.groupCollapsed(); \
             console.warn('deeper\\nsecond'); console.groupEnd(); console.groupEnd(); \
             console.groupEnd(); console.log('out'); console.group('%s!', 'H');",
        );
        assert_eq!(
            all,
            vec![
                "G",
                "  in",
                "  console.group",
                "    deeper\n    second",
                "out",
                "H!"
            ]
        );
    });
}

#[test]
fn deep_groups_indent_a_bounded_amount() {
    js::on_tab_thread(|| {
        let mut page = page();
        // `group()` itself logs, so look at the last entry only.
        let all = messages(
            &mut page,
            "for (let i = 0; i < 100; i++) console.group(i); console.log('x');",
        );
        let last = all.last().unwrap();
        assert_eq!(last.trim_start(), "x");
        assert_eq!(last.len() - 1, 64, "{last:?}");
    });
}

#[test]
fn timers_use_the_document_clock() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.enable_virtual_time();
        page.load_html("<!doctype html>", js::URL);
        assert!(messages(&mut page, "console.time(); console.time('t')").is_empty());
        page.advance_time(Duration::from_millis(1500));
        assert_eq!(
            logged(&mut page, "console.timeLog('t', 'data', {n: 1})"),
            vec![(ConsoleLevel::Info, "t: 1500 ms data {n: 1}".to_string())]
        );
        page.advance_time(Duration::from_millis(250));
        let entries = logged(
            &mut page,
            "console.timeEnd('t'); console.timeEnd('t'); console.timeLog('t'); \
             console.time(); console.timeEnd(undefined);",
        );
        assert_eq!(
            entries,
            vec![
                (ConsoleLevel::Info, "t: 1750 ms".to_string()),
                (ConsoleLevel::Warn, "Timer 't' does not exist".to_string()),
                (ConsoleLevel::Warn, "Timer 't' does not exist".to_string()),
                (
                    ConsoleLevel::Warn,
                    "Timer 'default' already exists".to_string()
                ),
                (ConsoleLevel::Info, "default: 1750 ms".to_string()),
            ]
        );
        // A `%` in a label is not a specifier.
        assert_eq!(
            message(&mut page, "console.time('%s'); console.timeEnd('%s')"),
            "%s: 0 ms"
        );
    });
}

#[test]
fn trace_prints_label_and_stack() {
    js::on_tab_thread(|| {
        let mut page = page();
        let entries = logged(
            &mut page,
            "function inner() { console.trace('here %d', 1); } inner(); console.trace();",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, ConsoleLevel::Log);
        let mut lines = entries[0].1.lines();
        assert_eq!(lines.next(), Some("here 1"));
        // The stack starts at the caller (not at `trace` itself).
        let caller = lines.next().unwrap_or_default();
        assert!(caller.starts_with("    at inner ("), "{:?}", entries[0].1);
        for line in lines {
            assert!(line.starts_with("    at "), "{:?}", entries[0].1);
        }
        assert!(
            entries[1].1.starts_with("console.trace"),
            "{:?}",
            entries[1]
        );
    });
}

// ----------------------------------------------------------------------
// Hostile values
// ----------------------------------------------------------------------

/// Printing runs no page code: getters show as `[Getter]` (Node's text
/// form) without being called, and proxies print without their traps
/// running (a revoked one included).
#[test]
fn getters_and_proxies_print_without_running() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(&mut page, "globalThis.ran = [];");
        assert_eq!(
            message(
                &mut page,
                "console.log({ok: 1, get bad() { ran.push('get'); throw new Error('boom'); }})"
            ),
            "{ok: 1, bad: [Getter]}"
        );
        assert_eq!(
            message(
                &mut page,
                "console.log({get a() { ran.push('a'); }, set a(v) {}, set b(v) { ran.push('b'); }})"
            ),
            "{a: [Getter/Setter], b: [Setter]}"
        );
        let proxy = message(
            &mut page,
            "console.log(new Proxy({}, {ownKeys() { ran.push('keys'); throw new TypeError('trap'); }, \
             getPrototypeOf() { ran.push('proto'); return null; }}))",
        );
        assert_eq!(proxy, "Proxy {…}");
        let revoked = message(
            &mut page,
            "const r = Proxy.revocable({}, {}); r.revoke(); console.log([r.proxy])",
        );
        assert_eq!(revoked, "[Proxy {…}]");
        // A proxy on the prototype chain is not asked for the constructor.
        assert_eq!(
            message(
                &mut page,
                "console.log(Object.create(new Proxy({}, {get() { ran.push('ctor'); }, \
                 getOwnPropertyDescriptor() { ran.push('gopd'); }})))"
            ),
            "{}"
        );
        // Getters on the prototype chain, for the constructor's name and
        // the @@toStringTag, are not called either.
        assert_eq!(
            message(
                &mut page,
                "class A {}; Object.defineProperty(A.prototype, 'constructor', \
                 {get() { ran.push('constructor'); return A; }}); \
                 Object.defineProperty(A.prototype, Symbol.toStringTag, \
                 {get() { ran.push('tag'); return 'T'; }}); console.log(new A())"
            ),
            "{}"
        );
        assert_eq!(js::eval(&mut page, "ran.join()"), "");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// Arrays print their accessor elements without calling them, and a
/// regular expression prints from its internal slots.
#[test]
fn accessor_elements_and_regexp_properties_are_not_read() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(&mut page, "globalThis.ran = [];");
        assert_eq!(
            message(
                &mut page,
                "const a = [1, , 3]; Object.defineProperty(a, 1, {get() { ran.push('1'); return 2; }}); \
                 console.log(a)"
            ),
            "[1, [Getter], 3]"
        );
        assert_eq!(
            message(
                &mut page,
                "const re = /a+b/gi; Object.defineProperty(re, 'source', {get() { ran.push('s'); return 'x'; }}); \
                 Object.defineProperty(re, 'flags', {get() { ran.push('f'); return 'y'; }}); console.log(re)"
            ),
            "/a+b/gi"
        );
        assert_eq!(js::eval(&mut page, "ran.join()"), "");
    });
}

/// Only the keys shown are listed: logging a huge typed array or String
/// object costs time bounded by what is printed, not by its length.
#[test]
fn huge_typed_arrays_and_string_objects_print_in_bounded_time() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "window.ta = new Uint8Array(5000000); window.so = new String('x'.repeat(2000000)); \
             window.fa = new Float32Array(10000000);",
        );
        let start = std::time::Instant::now();
        let all = messages(
            &mut page,
            "console.log(ta); console.log(so); console.log(fa)",
        );
        let elapsed = start.elapsed();
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(
            all[0].starts_with("Uint8Array {0: 0, 1: 0,") && all[0].ends_with(", … 4999900 more}"),
            "{}",
            all[0]
        );
        assert!(
            all[1].starts_with("String {0: 'x', 1: 'x',") && all[1].ends_with(", … 1999900 more}"),
            "{}",
            all[1]
        );
        assert!(all[2].starts_with("Float32Array {0: 0,"), "{}", all[2]);
        assert!(
            elapsed < Duration::from_millis(250),
            "console.log took {elapsed:?}"
        );
    });
}

#[test]
fn replaced_globals_do_not_change_printing() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert_eq!(
            message(
                &mut page,
                "String = null; parseInt = null; Map.prototype.entries = null; \
                 Set.prototype.values = null; Object.prototype.toString = null; \
                 console.log('%s %d', Symbol('a'), '7', new Map([[1, 2]]), new Set([3]))"
            ),
            "Symbol(a) 7 Map(1) {1 => 2} Set(1) {3}"
        );
        assert_eq!(
            message(
                &mut page,
                "Object.defineProperty(Error.prototype, 'stack', {get() { throw 1; }}); \
                 console.log([new Error('e')])"
            ),
            "[Error: e]"
        );
    });
}

#[test]
fn huge_values_are_bounded() {
    js::on_tab_thread(|| {
        let mut page = page();
        let big = message(&mut page, "console.log('x'.repeat(1 << 20))");
        assert!(big.len() <= 32 * 1024 + 3, "{}", big.len());
        assert!(big.ends_with('…'));
        let nested = message(
            &mut page,
            "console.log(Array.from({length: 100}, () => Array.from({length: 100}, () => \
             ({a: 'long string value'}))))",
        );
        assert!(nested.ends_with('…'), "{}", nested.len());
        assert!(nested.len() <= 32 * 1024 + 3);
        let deep = message(
            &mut page,
            "let d = {}; for (let i = 0; i < 100000; i++) d = {d}; console.log(d)",
        );
        assert_eq!(deep, "{d: {d: {d: {…}}}}");
        // A string with many specifiers and few arguments.
        let specs = message(&mut page, "console.log('%s'.repeat(100000), 1)");
        assert!(specs.starts_with("1%s%s"), "{}", &specs[..10]);
        assert!(specs.len() <= 32 * 1024 + 3);
    });
}

#[test]
fn logging_from_a_getter_is_bounded() {
    js::on_tab_thread(|| {
        let mut page = page();
        // The getter is not called by printing, so it cannot log again.
        let all = messages(
            &mut page,
            "const o = {get a() { console.log(o); return 1; }}; console.log(o); 'done'",
        );
        assert_eq!(all, vec!["{a: [Getter]}".to_string()]);
        // A `%s` conversion does run page code; logging from it is bounded.
        let all = messages(
            &mut page,
            "let n = 0; const p = {toString() { if (n++ < 20) console.log('%s', {toString: () => p.toString()}); return 'p'; }}; \
             console.log('%s', p)",
        );
        assert!(!all.is_empty());
        assert!(all.len() <= 8, "{all:?}");
        assert!(all.iter().all(|m| m == "p"), "{all:?}");
        // The console still works afterwards.
        assert_eq!(message(&mut page, "console.log('after')"), "after");
    });
}

#[test]
fn console_can_be_replaced_by_the_page() {
    js::on_tab_thread(|| {
        let mut page = page();
        assert!(
            messages(
                &mut page,
                "const saved = console; console = {log() {}}; console.log('hidden'); \
                 saved.log('saved works'); window.console = saved;"
            ) == vec!["saved works".to_string()]
        );
        assert_eq!(js::eval(&mut page, "typeof console.log"), "function");
    });
}
