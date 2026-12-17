//! Hostile nesting through scripts, `eval` and the `Function` constructor on
//! a tab thread's stack: the pre-parse scanner must turn it into an
//! exception (never a stack overflow, which aborts the process) without
//! rejecting ordinary code.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{eval, eval_str, on_tab_thread, realm};
use ferrite_script::{CallArgs, Realm, ScriptOrigin, Throw, Value};

/// Far more nested parentheses than Boa's parser survives.
fn parens() -> String {
    format!("{}1{}", "(".repeat(3000), ")".repeat(3000))
}

/// Sources that overflow Boa's stack, each hiding its nesting from a
/// scanner that lexes differently from Boa.
fn hostile_sources() -> Vec<(&'static str, String)> {
    let parens = parens();
    let mut sources = Vec::new();
    for ls in ['\u{2028}', '\u{2029}'] {
        // LS and PS do not end string literals.
        sources.push((
            "separator in a string after `}`",
            format!("x = {{}} / '{ls}' + {parens};"),
        ));
        sources.push((
            "separator in a string after `await`",
            format!("var await = 1; x = await / '{ls}' + {parens};"),
        ));
        sources.push((
            "separator in a string after `of`",
            format!("var of = 1; x = of / '{ls}' + {parens};"),
        ));
    }
    sources.extend([
        (
            "line breaks in a template substitution",
            format!("var of = 1;\nx = `${{ of / 1 + (0)\n}}` + {parens} + `\n`;"),
        ),
        (
            "optional chaining index",
            format!("var a = []; x = a?.[{}1];", "1,".repeat(100_000)),
        ),
        (
            "member accesses after a number",
            format!("x = 1..a{};", ".a".repeat(100_000)),
        ),
        (
            "member accesses after a fraction",
            format!("x = 1.5{};", ".a".repeat(100_000)),
        ),
        (
            "class heritage across lines",
            format!(
                "x = {}Object{};",
                "class A\nextends ".repeat(3000),
                " {}".repeat(3000)
            ),
        ),
        (
            "else if after semicolons",
            format!("if (0);{}", "else if (0);".repeat(20_000)),
        ),
        (
            "else if after do while",
            format!(
                "if (0) do x; while (0);{}",
                "else if (0) do x; while (0);".repeat(20_000)
            ),
        ),
        (
            "regular expression after async and a line break",
            format!("async\n/'/;{parens}"),
        ),
        (
            "regular expression after let and a line break",
            format!("let\n/'/;{parens}"),
        ),
        (
            "keyword property name",
            format!("x = {{default: {{}} / {parens} / 1}};"),
        ),
        ("for head", format!("for (;{{}} / {parens} / 1;) break;")),
        (
            "yielded object literal",
            format!("function* g() {{ yield {{a: {{}} / {parens} / 1}} }}"),
        ),
        (
            "class expression heritage",
            format!("x = class A extends class B {{}} {{}} / {parens} / 1;"),
        ),
        // After `of`, `yield` or `await` as a name, `++` and `--` are
        // postfix: a division follows, not a regular expression.
        (
            "division after a postfix increment of `of`",
            format!("var of = 0; of++ /{parens}/1;"),
        ),
        (
            "division after a postfix decrement of `yield`",
            format!("var yield = 0; yield-- /{parens}/1;"),
        ),
        (
            "division after a postfix increment of `await`",
            format!("var await = 0; await++ /{parens}/1;"),
        ),
        (
            "labels after a postfix increment of `of`",
            format!("var of = 0; of++\n{{{}0}}", "a:".repeat(20_000)),
        ),
        // `let` as a name, then a line break: a semicolon is inserted and
        // the `{` opens a block.
        (
            "labels in a block after `let`",
            format!("x = let\n{{{}0}}", "a:".repeat(20_000)),
        ),
        (
            "comma expression in a block after `let`",
            format!("x = let\n{{1{}}}", ",1".repeat(60_000)),
        ),
        (
            "labels in a block after `let` in an if statement",
            format!("if (1) let\n{{{}0}}", "a:".repeat(20_000)),
        ),
        // Boa parses the right operand of `||` by recursing.
        ("`||` chain", format!("x = a{}", "||a".repeat(8_500))),
        // Boa copies parenthesized expressions, `var` initializers,
        // function declarations, assignment targets and destructuring
        // defaults: a left-associative chain there costs twice as much.
        (
            "parenthesized member accesses",
            format!("x = (a{})", ".b".repeat(8_200)),
        ),
        (
            "parenthesized additions",
            format!("x = (a{})", "+a".repeat(9_500)),
        ),
        (
            "additions in a parenthesized function",
            format!("(function () {{ x = a{} }})()", "+a".repeat(9_500)),
        ),
        (
            "additions in a function declaration",
            format!("function f() {{ x = a{} }}", "+a".repeat(9_500)),
        ),
        (
            "additions in a var initializer",
            format!("var x = a{}", "+a".repeat(9_500)),
        ),
        (
            "member accesses assigned to",
            format!("a{} = 1", ".b".repeat(9_500)),
        ),
        (
            "additions in a destructuring default",
            format!("[x = a{}] = []", "+a".repeat(9_500)),
        ),
        // regress builds an alternation as a chain as deep as it is long,
        // and recurses over it as Boa's lexer has it validate the literal
        // (so even unexecuted) and as evaluating the literal compiles it.
        (
            "unexecuted regular expression alternation",
            format!("if (0) x = /{}/;", "|".repeat(270_000)),
        ),
        (
            "regular expression alternation",
            format!("x = /a{}/;", "|a".repeat(110_000)),
        ),
        (
            "regular expression alternation in groups",
            format!(
                "x = /{}a{}{}/;",
                "(?:".repeat(250),
                "|a".repeat(270_000),
                ")".repeat(250)
            ),
        ),
        // Boa's lexer reads these as regular expressions while the parser
        // peeks, before the parse fails (the other reading divides a
        // string).
        (
            "regular expression after a key",
            format!("if (0) x = {{ x /'{}'/ }};", "|".repeat(270_000)),
        ),
        (
            "regular expression after a parameter of a method",
            format!("class A {{ return(a /'{}'/) {{}} }}", "|".repeat(270_000)),
        ),
        (
            "regular expression after another in a binding pattern",
            format!("let {{ x /'/ /{}/ ' }} = y;", "|".repeat(270_000)),
        ),
        (
            "regular expression after a stray bracket",
            format!("x = y\n/= {{ ] /'{}'/", "|".repeat(270_000)),
        ),
        // regress makes each reference to a name that n groups share a chain
        // of n nodes: 3.6 GB here.
        (
            "references to duplicate named groups",
            format!(
                "if (0) x = /(?:{}){}/;",
                vec!["(?<a>a)"; 1_000].join("|"),
                "\\k<a>".repeat(40_000)
            ),
        ),
        // regress copies the rest of the literal at each `{`: 16 s here.
        (
            "braces in a regular expression",
            format!("if (0) x = /{}/;", "{".repeat(400_000)),
        ),
        // An unclosed `\u{` has it read the rest: minutes here.
        (
            "unclosed escapes in a regular expression",
            format!("if (0) x = /{}/;", "\\u{".repeat(200_000)),
        ),
    ]);
    sources
}

/// `count` declarators `{prefix}0 = !a, {prefix}1 = !a, …`.
fn declarators(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|i| format!("{prefix}{i} = !a"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `s` as a JavaScript string literal.
fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// The error `src` throws (caught or not), or what it returns.
fn outcome(realm: &mut dyn Realm, src: &str) -> String {
    match realm.eval_script(src, &ScriptOrigin::new("hostile.js")) {
        Ok(Value::String(message)) => message,
        Ok(other) => format!("{other:?}"),
        Err(thrown) => realm.error_report(&thrown).message,
    }
}

fn assert_too_deep(name: &str, outcome: &str) {
    assert_eq!(outcome, "SyntaxError: source nests too deeply", "{name}");
}

fn assert_alive(realm: &mut dyn Realm) {
    assert_eq!(eval_str(realm, "'still ' + 'alive'"), "still alive");
}

#[test]
fn hostile_scripts_throw() {
    on_tab_thread(|| {
        let mut realm = realm();
        for (name, source) in hostile_sources() {
            let src = format!("{source}\n'accepted'");
            assert_too_deep(name, &outcome(realm.as_mut(), &src));
            assert_alive(realm.as_mut());
        }
    });
}

#[test]
fn hostile_eval_and_function_throw() {
    on_tab_thread(|| {
        let mut realm = realm();
        for (name, source) in hostile_sources() {
            let literal = js_string(&source);
            for call in [format!("eval({literal})"), format!("Function({literal})")] {
                let src = format!(
                    "try {{ {call}; 'accepted' }} catch (e) {{ e.name + ': ' + e.message }}"
                );
                assert_too_deep(name, &outcome(realm.as_mut(), &src));
                assert_alive(realm.as_mut());
            }
        }
    });
}

/// Boa parses the parameters and the body of a dynamic function as two
/// texts, and stops at a `)` in the first one: what the parameters leave
/// open must not hide the body from the scan.
#[test]
fn parameters_do_not_hide_the_body() {
    on_tab_thread(|| {
        let mut realm = realm();
        let r = realm.as_mut();
        eval(
            r,
            "var constructors = [function () {}, function* () {}, async function () {}, async function* () {}]\n\
               .map(f => f.constructor);\n\
             function attempt(F, ...args) {\n\
               try { F(...args); return 'accepted'; } catch (e) { return e.name + ': ' + e.message; }\n\
             }",
        );
        let too_deep = "SyntaxError: source nests too deeply";
        let body = "'('.repeat(1e5)";
        for open in [
            "'a) /*'",
            "'a) `'",
            "'a) //'",
            "'a) \"'",
            "'a) /['",
            "'a', 'b) /*'",
            "') /*'",
            "'a /*', '*/) `${'",
        ] {
            for i in 0..4 {
                let call = format!("attempt(constructors[{i}], {open}, {body})");
                assert_eq!(eval_str(r, &call), too_deep, "{call}");
            }
        }
        // The bound on alternations, and the parameters themselves.
        for args in [
            "'a) /*', 'return /' + '|'.repeat(3e5) + '/'",
            "'a = ' + '('.repeat(1e5), ''",
            "'a /*', '*/ b = ' + '['.repeat(1e5), ''",
            "'a /' + '|'.repeat(3e5) + '/', ''",
            // A body after parameters has the bound of any function's.
            "'a', 'a' + '+a'.repeat(4000)",
        ] {
            let call = format!("attempt(Function, {args})");
            assert_eq!(eval_str(r, &call), too_deep, "{call}");
        }
        // Ordinary ones still work, with comments, defaults and patterns.
        assert_eq!(
            eval_str(
                r,
                "[new Function('a /* first */', 'b = `x`, {c} = {c: 3} // last', '/* ) */ return a + b + c // end')(1),\n\
                  new Function('...a', '--> a comment\\nreturn a.length')(1, 2)].join()"
            ),
            "1x3,2"
        );
        assert_alive(r);
    });
}

#[test]
fn ordinary_code_runs() {
    on_tab_thread(|| {
        let mut realm = realm();
        let parens = "(".repeat(5000);
        let calls = "b(a, c);".repeat(300);
        let prelude = "var a = 0, c = 'x', b = function () {}, d = b, s = 'aa';\n";
        let sources = [
            // Minified: a regular expression after a block's `}`.
            format!("{prelude}if(a){{b()}}/x/.test(c)&&d();{calls}"),
            format!("{prelude}if(a){{b()}};/x/.test(c)&&d();{calls}"),
            format!("{prelude}x=function(){{}}/2;y={{}}/2;z=a?{{}}:/x/;{calls}"),
            format!("{prelude}for(const m of/a/g.exec(s))b(m);{calls}"),
            format!("{prelude}x=a\n/2;y=(a)/2/(c);{calls}"),
            // The parentheses are in strings, Boa's reading.
            format!("{prelude}x = {{}} /'/; {parens}';"),
            format!("{prelude}{{}} /`/;\n'{parens}';"),
            format!("{prelude}x = '\u{2028}{parens}' + '\u{2029}';"),
            format!("{prelude}x\n--> '{parens}'"),
            // Numbers before member accesses.
            format!("{prelude}x = 1.5e3 + .5e-3 + 0x1F + 1_000 + 1..toString().length;"),
            // Statements without semicolons.
            format!("{prelude}{}", "while (a) b()\n".repeat(20_000)),
            format!("{prelude}{}", "do b()\nwhile (a)\n".repeat(20_000)),
            format!("{prelude}{}", "do { b() } while (a)\n".repeat(20_000)),
            format!("{prelude}{}", "if (a) b()\nelse d()\n".repeat(20_000)),
            // Declarators are siblings, however many (§14.3).
            format!("{prelude}var {};", declarators("v", 12_000)),
            format!("{prelude}let {};", declarators("l", 12_000)),
            format!("{prelude}const {};", declarators("k", 12_000)),
            format!("{prelude}for (var {}; a; ) b();", declarators("i", 12_000)),
            // Outside a `for` head, `in` is an operator and `of` a name, and
            // `let` then a line break declares where a statement starts.
            format!(
                "{prelude}var o={{}},{};",
                (0..4000)
                    .map(|i| format!("vi{i}=\"x\" in o"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            format!(
                "{prelude}var of=1,{};",
                (0..4000)
                    .map(|i| format!("vo{i}=of"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            format!(
                "{prelude}let\n{};",
                (0..10_000)
                    .map(|i| format!("ln{i}=0"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            // A long top-level comma expression, as bundlers emit for
            // exports.
            format!(
                "{prelude}var e = {{}};\n{};",
                (0..9000)
                    .map(|i| format!("e.a{i} = b"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        ];
        for source in sources {
            let src = format!("{source}\n'ok'");
            let result = realm.eval_script(&src, &ScriptOrigin::new("ordinary.js"));
            match result {
                Ok(Value::String(s)) if s == "ok" => {}
                Ok(other) => panic!("{other:?} from {:.120}", source),
                Err(thrown) => panic!(
                    "{:?} from {:.120}",
                    realm.error_report(&thrown).message,
                    source
                ),
            }
        }
    });
}

fn call_back(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    realm.call(args.arg(0), &Value::Undefined, &[])
}

/// Natives re-entering script as deep as they may, then compiling source
/// at the scanner's budget, stay within the tab thread's stack.
#[test]
fn reentrant_natives_compile_at_the_budget() {
    on_tab_thread(|| {
        let mut realm = realm();
        let function = realm.new_function("callBack", 1, call_back, None);
        let global = realm.global();
        realm
            .set(&global, "callBack", Value::Object(function))
            .unwrap();
        let deep_sources = [
            "'('.repeat(250) + '1' + ')'.repeat(250)",
            "'!'.repeat(2500) + '1'",
            "'x=>'.repeat(2490) + '1'",
            "'x={' + 'a:{'.repeat(248) + '}'.repeat(249)",
            "'(function(){'.repeat(124) + '})'.repeat(124)",
            "'`${'.repeat(250) + '1' + '}`'.repeat(250)",
            "'0' + '||0'.repeat(2500)",
            "'(o' + '.o'.repeat(3320) + ')'",
            "'(1' + '+1'.repeat(3320) + ')'",
            "'(function () { return 1' + '+1'.repeat(3306) + ' })()'",
            "'var v = 1' + '+1'.repeat(3332)",
            "'o' + '.o'.repeat(3331) + '.p = 1'",
            "'1' + '+1'.repeat(10000)",
            "'1' + ',1'.repeat(10000)",
            // Regular expression literals at the scanner's bounds, compiled
            // and run.
            concat!(
                "'x = /' + '(?:'.repeat(250) + 'a' + '|a'.repeat(10000)",
                " + ')'.repeat(250) + '/; x.test(\"a\")'"
            ),
            concat!(
                "'x = /' + '(?:'.repeat(250) + '(?<a>a)' + '|(?<a>a)'.repeat(999)",
                " + '\\\\k<a>' + ')'.repeat(250) + '/; x.test(\"aa\")'"
            ),
            "'x = /' + '()'.repeat(5000) + '/; x.test(\"\")'",
        ];
        for deep in deep_sources {
            let src = format!(
                "var o = {{}}; o.o = o;
                var deep = {deep};
                function f(n) {{
                    return n ? callBack(function () {{ return f(n - 1); }}) : eval(deep);
                }}
                function g(n) {{
                    return n ? callBack(function () {{ return g(n - 1); }}) : Function(deep)();
                }}
                f(255); g(255); 'ok'"
            );
            assert_eq!(eval_str(realm.as_mut(), &src), "ok", "{deep}");
        }
        assert_eq!(eval(realm.as_mut(), "1 + 1").as_number(), Some(2.0));
    });
}

/// Scripts at the scanner's budget compile and run on a tab thread's stack.
/// They are parsed by the copy of Boa's parser compiled into this crate, so
/// this also holds in a `--profile dev` build (see the workspace
/// Cargo.toml).
#[test]
fn scripts_compile_at_the_budget() {
    on_tab_thread(|| {
        let mut realm = realm();
        eval(realm.as_mut(), "var o = {}; o.o = o;");
        let sources = [
            format!("{}1{}", "(".repeat(250), ")".repeat(250)),
            format!("{}1", "!".repeat(2500)),
            format!("{}1", "x=>".repeat(2490)),
            format!("x={{{}{}}}", "a:{".repeat(248), "}".repeat(248)),
            format!("{}{}", "(function(){".repeat(124), "})".repeat(124)),
            format!("{}1{}", "`${".repeat(250), "}`".repeat(250)),
            format!("{}1;", "if (1) ".repeat(2490)),
            format!("0{}", "||0".repeat(2500)),
            format!("(o{})", ".o".repeat(3320)),
            format!("(1{})", "+1".repeat(3320)),
            format!("(function () {{ return 1{} }})()", "+1".repeat(3306)),
            format!("var v = 1{}", "+1".repeat(3332)),
            format!("o{}.p = 1", ".o".repeat(3331)),
            format!("1{}", "+1".repeat(10_000)),
            format!("1{}", ",1".repeat(10_000)),
            format!(
                "x = /{}a{}{}/; x.test('a')",
                "(?:".repeat(250),
                "|a".repeat(10_000),
                ")".repeat(250)
            ),
        ];
        for source in sources {
            if let Err(thrown) = realm.eval_script(&source, &ScriptOrigin::new("deep.js")) {
                panic!(
                    "{:?} from {:.60}",
                    realm.error_report(&thrown).message,
                    source
                );
            }
        }
        assert_alive(realm.as_mut());
    });
}

/// Regular expression literals whose groups nest deeper than regress
/// allows are rejected before regress spends time on them.
#[test]
fn deep_regular_expression_groups_throw() {
    on_tab_thread(|| {
        let mut realm = realm();
        let groups = format!("{}{}", "(".repeat(300), ")".repeat(300));
        let source = format!("x = /{groups}/;");
        assert_too_deep("script", &outcome(realm.as_mut(), &source));
        let literal = js_string(&source);
        for call in [format!("eval({literal})"), format!("Function({literal})")] {
            let src =
                format!("try {{ {call}; 'accepted' }} catch (e) {{ e.name + ': ' + e.message }}");
            assert_too_deep(&call, &outcome(realm.as_mut(), &src));
        }
        let shallow = format!("{}{}", "(".repeat(255), ")".repeat(255));
        assert_eq!(
            eval_str(realm.as_mut(), &format!("/{shallow}/.test('') + ''")),
            "true"
        );
    });
}

/// Regular expression literals with more groups or named groups than the
/// scanner allows (regress takes quadratic time over them) are rejected.
#[test]
fn regular_expression_group_counts_throw() {
    on_tab_thread(|| {
        let mut realm = realm();
        let named = vec!["(?<a>a)"; 1_001].join("|");
        for (name, source) in [
            ("groups", format!("x = /{}/;", "()".repeat(40_000))),
            ("named groups", format!("x = /{named}/;")),
        ] {
            assert_too_deep(name, &outcome(realm.as_mut(), &source));
            let literal = js_string(&source);
            for call in [format!("eval({literal})"), format!("Function({literal})")] {
                let src = format!(
                    "try {{ {call}; 'accepted' }} catch (e) {{ e.name + ': ' + e.message }}"
                );
                assert_too_deep(name, &outcome(realm.as_mut(), &src));
            }
            assert_alive(realm.as_mut());
        }
    });
}

/// Literals compile if they are as long as the patterns of `RegExp` can be,
/// and no longer. Much longer ones are refused before Boa's lexer validates
/// them, evaluated or not.
#[test]
fn long_regular_expressions_throw() {
    let mut realm = realm();
    let r = realm.as_mut();
    let longest = "a".repeat(1 << 20);
    for source in [
        format!("/{longest}/.source.length + ''"),
        format!("new RegExp('{longest}').source.length + ''"),
    ] {
        assert_eq!(outcome(r, &source), "1048576");
    }
    for source in [
        format!("/{longest}a/"),
        format!("(0, eval)('/{longest}a/')"),
    ] {
        let outcome = outcome(r, &source);
        assert!(outcome.contains("expression too large"), "{outcome}");
    }
    let refused = "a".repeat(1 << 23);
    for source in [
        format!("/{refused}a/"),
        format!("if (0) x = /{refused}a/gi;"),
        format!("if (0) x = /{}/;", "\\a".repeat((1 << 22) + 1)),
        format!("(0, eval)('/{refused}a/')"),
        format!("function unused() {{ return /{refused}[a/]/u; }}"),
        // A division, but the scanner cannot exclude that Boa peeks at a
        // literal where arrow parameters may stand: valid code is refused.
        format!("var y = 4; (y /2 + ' {refused}' / 2)"),
    ] {
        assert_too_deep("a long literal", &outcome(r, &source));
    }
    // No literals, though a `/` begins and ends them.
    for source in [
        format!("var y = 4; (y /2 + ' {longest}' / 2) + ''"),
        format!("var y = 4; String(y/2, ' {longest}'.length/2)"),
        format!("var y = 4; if (y/2 > 1) y = ' {longest}'.length/2; y + ''"),
        format!("x = 1; /* {longest}a */ ''"),
        format!("// {longest}a/\n''"),
        format!("'/{longest}a/'.length + ''"),
        format!("var y = 4; x = 1 + y / 2 + ' {longest}' / 2; x + ''"),
    ] {
        let outcome = outcome(r, &source);
        assert!(!outcome.contains("Error"), "{outcome}");
    }
}

/// Regular expression literals at the scanner's bounds compile and run, in
/// scripts, `eval` and `Function`.
#[test]
fn regular_expressions_at_the_bounds_run() {
    on_tab_thread(|| {
        let mut realm = realm();
        let (open, close) = ("(?:".repeat(250), ")".repeat(250));
        let alternatives = vec!["a"; 10_000].join("|");
        let names = vec!["(?<a>a)"; 1_000].join("|");
        let named = format!("{names}\\k<a>");
        let long = "a".repeat(101);
        for (literal, input) in [
            (format!("/{alternatives}/"), "a"),
            (format!("/{open}{alternatives}{close}/"), "a"),
            (format!("/{open}{named}{close}/"), "aa"),
            (format!("/{}/", "()".repeat(5_000)), ""),
            (
                format!("/(?:{names}){}/", "\\k<a>".repeat(100)),
                long.as_str(),
            ),
            (format!("/{}|/", "{".repeat(22_000)), ""),
            (format!("/{}|/", "\\u{".repeat(4_000)), ""),
            (format!("/|{}/u", "\\p{L}".repeat(240)), ""),
        ] {
            let test = format!("{literal}.test('{input}')");
            assert_eq!(eval_str(realm.as_mut(), &format!("{test} + ''")), "true");
            let source = js_string(&test);
            assert_eq!(
                eval_str(realm.as_mut(), &format!("eval({source}) + ''")),
                "true"
            );
            let body = js_string(&format!("return {test}"));
            assert_eq!(
                eval_str(realm.as_mut(), &format!("Function({body})() + ''")),
                "true"
            );
        }
    });
}
