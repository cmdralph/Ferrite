//! The reserve of a tab's stack: scripts may use half of it
//! (`ferrite_script::Limits::native_stack`), and whatever they start from
//! the deepest point they can reach fits in the other half. Parsing,
//! compiling, layout, HTML parsing, regular expressions and the garbage
//! collector check no limit, so a reserve that is too small aborts the
//! test process here.
//!
//! `FERRITE_STACK_RESERVE` (bytes) replaces the reserve, to find out how
//! much of it the tests need.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::{HeadlessPage, TAB_STACK_SIZE};

fn on_tab_thread(body: impl FnOnce() + Send + 'static) {
    let reserve = std::env::var("FERRITE_STACK_RESERVE")
        .ok()
        .and_then(|bytes| bytes.parse::<usize>().ok())
        .unwrap_or(TAB_STACK_SIZE / 2);
    std::thread::Builder::new()
        .stack_size(TAB_STACK_SIZE / 2 + reserve)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap();
}

const TOO_LONG: &str = "RangeError: Invalid string length";

/// `atDeepest(action)` recurses until the native stack limit refuses a
/// call, and calls `action` at the first `catch` that still can: its result
/// as a string. `frames` is the number of calls that took, which must be
/// far below the limit on their number (2,048): then it was the native
/// stack that ended. Every call goes through a getter at the end of a long
/// prototype chain, so that it takes a lot of native stack.
const AT_DEEPEST: &str = "
    var frames, result;
    function atDeepest(action) {
        frames = 0;
        result = undefined;
        let o = { get x() { return down(); } };
        for (let i = 0; i < 300; i++) o = Object.create(o);
        function down() {
            frames++;
            try { return o.x; } catch (e) {
                if (!(e instanceof RangeError)) throw e;
                if (result === undefined) result = String(action());
            }
        }
        down();
        if (frames > 900) throw new Error('not the native stack: ' + frames);
        return result;
    }
";

/// A page with [`AT_DEEPEST`] whose body holds a chain of 1,000 elements;
/// `leaf` is the innermost.
fn page() -> HeadlessPage {
    let mut page = js::page("<!doctype html><title>t</title><body></body>");
    js::run_clean(&mut page, AT_DEEPEST);
    js::run_clean(
        &mut page,
        "var top_ = document.createElement('div'), leaf = top_;
         for (let i = 0; i < 999; i++) leaf = leaf.appendChild(document.createElement('div'));
         leaf.textContent = 'x';
         document.body.append(top_);",
    );
    page
}

/// Run `action` (an expression) at the deepest point and compare its
/// result; then check that the page still works.
fn at_deepest(page: &mut HeadlessPage, name: &str, action: &str, expected: &str) {
    let result = js::eval(page, &format!("atDeepest(() => {action})"));
    let frames = js::eval(page, "frames");
    println!("{name}: {frames} frames");
    assert_eq!(result, expected, "{name}");
    assert_eq!(
        js::eval(page, "[3, 1, 2].sort().join() + eval('1 + 1')"),
        "1,2,32",
        "after {name}"
    );
}

#[test]
fn layout_of_a_deep_document() {
    on_tab_thread(|| {
        let mut page = page();
        for display in ["block", "flex", "grid", "inline-block", "table-cell"] {
            js::run_clean(
                &mut page,
                &format!(
                    "document.head.append(Object.assign(document.createElement('style'), \
                     {{ textContent: 'div {{ display: {display} }}' }}));"
                ),
            );
            at_deepest(
                &mut page,
                display,
                "(top_.style.width = '300px', top_.offsetWidth)",
                "300",
            );
            js::run_clean(&mut page, "top_.style.width = ''");
        }
        at_deepest(
            &mut page,
            "computed style",
            "(top_.style.color = 'rgb(1, 2, 3)', getComputedStyle(leaf).color)",
            "rgb(1, 2, 3)",
        );
    });
}

#[test]
fn markup_and_trees() {
    on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "var box = document.createElement('section'), deep = '<div><b><i>'.repeat(5000) + 'x';",
        );
        for (name, action, expected) in [
            ("innerHTML", "(box.innerHTML = deep, box.textContent)", "x"),
            (
                "innerHTML in the document",
                "(leaf.innerHTML = deep, leaf.offsetWidth >= 0)",
                "true",
            ),
            ("outerHTML", "top_.outerHTML.length > 11000", "true"),
            ("cloneNode", "top_.cloneNode(true).textContent", "x"),
            (
                "querySelector",
                "document.querySelector(':not('.repeat(51) + 'p' + ')'.repeat(51)) !== null",
                "true",
            ),
            ("remove", "(top_.remove(), top_.isConnected)", "false"),
        ] {
            at_deepest(&mut page, name, action, expected);
        }
    });
}

#[test]
fn source_text() {
    on_tab_thread(|| {
        let mut page = page();
        for (name, action, expected) in [
            (
                "JSON.parse",
                "JSON.parse('['.repeat(100) + ']'.repeat(100)).length",
                "1",
            ),
            // The deepest text that is accepted.
            (
                "JSON.parse with a reviver",
                "JSON.parse('{\"a\":'.repeat(127) + '1' + '}'.repeat(127), (k, v) => v).b",
                "undefined",
            ),
            (
                "JSON.stringify",
                "JSON.stringify(JSON.parse('['.repeat(20) + ']'.repeat(20))).length",
                "40",
            ),
            // Close to the pre-parse bound, 10,000 points (boa/nesting.rs):
            // 40 for a bracket, 4 or 3 for an operator.
            (
                "parentheses",
                "eval('('.repeat(245) + '1' + ')'.repeat(245))",
                "1",
            ),
            (
                "arrays",
                "eval('['.repeat(245) + ']'.repeat(245)).length",
                "1",
            ),
            (
                "blocks",
                "eval('{'.repeat(245) + '1' + '}'.repeat(245))",
                "1",
            ),
            (
                "functions",
                "typeof eval('(()=>{return '.repeat(115) + '1' + '})'.repeat(115))",
                "function",
            ),
            ("prefixes", "eval('!'.repeat(2400) + '1')", "true"),
            (
                "assignments",
                "eval('var a; ' + 'a='.repeat(2400) + '1')",
                "1",
            ),
            (
                "arrows",
                "typeof eval('x=>'.repeat(2400) + '1')",
                "function",
            ),
            ("conditionals", "eval('0?0:'.repeat(1200) + '1')", "1"),
            (
                "sums",
                "eval('var a = 1' + '+1'.repeat(3200) + '; a')",
                "3201",
            ),
            ("commas", "eval('1' + ',1'.repeat(9500))", "1"),
            // The constructs with the least margin.
            (
                "arrows in a function",
                "typeof eval('(function(){' + 'x=>'.repeat(2460) + '1})')",
                "function",
            ),
            (
                "for loops in a function",
                "typeof eval('(function(){' + 'for(;;)'.repeat(2450) + '1})')",
                "function",
            ),
            (
                "copied sums",
                "typeof eval('(function(){return 1' + '+1'.repeat(3290) + '})')",
                "function",
            ),
            (
                "assigned members",
                "eval('var o={};o.o=o;o' + '.o'.repeat(3300) + '.p=1')",
                "1",
            ),
            ("ifs", "eval('if(1)'.repeat(2400) + '1')", "1"),
            (
                "new Function",
                "new Function('return ' + '('.repeat(240) + '1' + ')'.repeat(240))()",
                "1",
            ),
        ] {
            at_deepest(&mut page, name, action, expected);
        }
    });
}

#[test]
fn regular_expressions() {
    on_tab_thread(|| {
        let mut page = page();
        for (name, action, expected) in [
            // The bound for literals is 10,000 `|`s, for strings 16,384.
            (
                "literal",
                "eval('/' + 'a|'.repeat(9999) + 'b/').test('b')",
                "true",
            ),
            (
                "string",
                "new RegExp('a|'.repeat(16384) + 'b').test('b')",
                "true",
            ),
            (
                "string with flags",
                "new RegExp('a|'.repeat(16384) + 'b', 'iv').test('B')",
                "true",
            ),
            (
                "string with groups",
                "new RegExp('('.repeat(200) + 'a|'.repeat(16384) + 'b' + ')'.repeat(200)).test('b')",
                "true",
            ),
            (
                "lookbehind",
                "new RegExp('(?<=' + 'a|'.repeat(16384) + 'b)c').test('bc')",
                "true",
            ),
            (
                "backtracking",
                "new RegExp('(a*)*b').test('a'.repeat(18))",
                "false",
            ),
        ] {
            at_deepest(&mut page, name, action, expected);
        }
    });
}

/// The collector runs at any depth, and drops what it finds there: here the
/// longest chain of scopes that direct eval can nest.
#[test]
fn garbage_collection() {
    on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "var chains = [];
             for (let c = 0; c < 4; c++) {
                 const s = '(s)=>eval(s)'; let f = eval(s);
                 try { for (;;) f = f(s); } catch (e) { if (!(e instanceof RangeError)) throw e; }
                 chains.push(f);
             }
             var list = null;
             for (let i = 0; i < 100000; i++) list = { list };",
        );
        at_deepest(
            &mut page,
            "collection",
            "{ chains = list = null; let n = 0; \
               for (let i = 0; i < 300000; i++) n += [i, {}].length; return n; }",
            "600000",
        );
    });
}

#[test]
fn recursion_through_the_dom() {
    on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "var t = new EventTarget(), depth = 0, deepest = 0;
             t.addEventListener('x', () => {
                 deepest = Math.max(deepest, ++depth);
                 try { t.dispatchEvent(new Event('x')); } catch (e) { if (!(e instanceof RangeError)) throw e; }
                 depth--;
             });
             t.dispatchEvent(new Event('x'));
             if (deepest < 50 || depth !== 0) throw new Error('listeners: ' + deepest + ', ' + depth);",
        );
        // Listeners that let the error through: each is reported, none
        // reaches the dispatching script.
        page.evaluate_script(
            "var u = new EventTarget(), dispatched = 0;
             u.addEventListener('x', () => { [[[[{ toString() { u.dispatchEvent(new Event('x')); return ''; } }]]]].join(); });
             dispatched = u.dispatchEvent(new Event('x'));",
        );
        assert_eq!(js::eval(&mut page, "dispatched"), "true");
        // A toString that natives call: through setAttribute and through
        // nested arrays.
        assert_eq!(
            js::eval(
                &mut page,
                "const evil = () => ({ toString() { document.body.setAttribute('a', [[[[evil()]]]]); return 'x'; } }); var ended;
                 try { document.body.setAttribute('a', evil()); } catch (e) { ended = e.name + ': ' + e.message; } ended",
            ),
            "RangeError: Maximum call stack size exceeded"
        );
        assert_eq!(
            js::eval(&mut page, "[3, 1, 2].sort().join() + eval('1 + 1')"),
            "1,2,32"
        );
    });
}

/// Strings that the bindings build are no longer than those of the
/// language. (url_body.rs: the same for texts that no native returns.)
#[test]
fn long_strings() {
    on_tab_thread(|| {
        let mut page = js::page("<!doctype html><title>t</title><body></body>");
        js::run_clean(
            &mut page,
            "var s = 'x'.repeat(2 ** 28), t = new Text(), p = document.createElement('p'), euros;
             function attempt(f) { try { return f(); } catch (e) { return String(e); } }",
        );
        for (name, action, expected) in [
            (
                "at the limit",
                "t.data = s, t.appendData(s.slice(24)), t.replaceData(1, 2, 'xy'), t.length",
                "536870888",
            ),
            ("appendData", "t.appendData('x')", TOO_LONG),
            ("insertData", "t.insertData(1, 'x')", TOO_LONG),
            ("replaceData", "t.replaceData(1, 2, 'xyz')", TOO_LONG),
            ("the data is unchanged", "t.length", "536870888"),
            // More bytes than the limit, but fewer code units.
            (
                "beyond ASCII",
                "t.data = euros = '\\u20ac'.repeat(2 ** 26), t.appendData(euros), t.appendData(euros), t.length",
                "201326592",
            ),
            ("clean up", "(t.data = euros = '', t.length)", "0"),
            ("normalize", "p.append(s, s), p.normalize()", TOO_LONG),
            (
                "outerText",
                "p.lastChild.remove(), p.append(document.createElement('b')), p.lastChild.outerText = s",
                TOO_LONG,
            ),
            (
                "normalize and outerText, shorter",
                "p.textContent = 'a', p.append('b', document.createElement('i'), '', 'c'), \
                 p.children[0].outerText = 'x', p.normalize(), p.childNodes.length + p.innerHTML",
                "1abxc",
            ),
            (
                "a getter",
                "p.textContent = '\\xa0'.repeat(9e7), p.innerHTML",
                TOO_LONG,
            ),
        ] {
            assert_eq!(
                js::eval(&mut page, &format!("attempt(() => ({action}))")),
                expected,
                "{name}"
            );
        }
    });
}
