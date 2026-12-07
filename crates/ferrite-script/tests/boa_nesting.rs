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
    ]);
    sources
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
        ];
        for deep in deep_sources {
            let src = format!(
                "var deep = {deep};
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
