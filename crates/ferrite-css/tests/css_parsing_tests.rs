//! SimonSapin/css-parsing-tests, run through the public `ferrite_css` syntax
//! API. The suite is vendored in `tests/data/css-parsing-tests` (commit in
//! `VENDORED_COMMIT`); its format is described in that directory's
//! `README.rst`: each `.json` file is a flat array of (input, expected
//! output) pairs.
//!
//! The suite was written against the 2021 Candidate Recommendation of CSS
//! Syntax 3 (plus a 2024 `blocks_contents.json`), and we implement the
//! current Editor's Draft. Where they disagree, the spec wins and the test
//! is listed with its reason in `css_parsing_tests.allowlist` (one
//! `<file>#<index>` per line, the 0-based index of the pair in the file).
//! An allowlisted test that starts passing fails this harness, so the list
//! stays accurate. Every other test must pass, and [`PASS_FLOOR`] keeps the
//! total from silently shrinking.
//!
//! Normalizations that follow from the current spec (not allowlisted):
//! - Parse errors are not tokens: `["error", "eof-in-string"]` and
//!   `["error", "eof-in-url"]` markers are dropped from expected outputs,
//!   and so are `["error", "invalid"]` items in rule/declaration lists (the
//!   entry points return only what they parsed).
//! - Number representations are not kept; numbers compare by value, type
//!   flag and sign character.
//! - Declaration names: non-custom names are ASCII-lowercased (the
//!   `RawDeclaration` contract).
//! - Rule blocks: the 2021 model kept a rule's `{}` block as raw component
//!   values; the current parser parses it as block contents (declarations
//!   and nested rules, §5.5.5). The expected raw block is converted by
//!   serializing it and running `parse_block_contents` on the text, then
//!   compared with our block (this also exercises serialization).
//! - "Parse a list of declarations" (§5.4.5) now discards at-rules, so only
//!   the declarations of `declaration_list.json` outputs are compared.
//!
//! The `urange` suite: the pinned commit has no `urange.json`; the
//! unicode-range cases are the `component_value_list.json` tests whose
//! expected output contains `unicode-range` tokens. Ordinary tokenization
//! no longer produces those (allowlisted there), so they are re-run through
//! "consume the value of a unicode-range descriptor" (§5.5.11), which does.
//!
//! Set `FERRITE_CSS_TESTS_VERBOSE=1` to print every failure.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use ferrite_css::parser::{BlockContents, BlockItem, RawRule, SyntaxError};
use ferrite_css::syntax::{
    BlockKind, ComponentValue, HashKind, Numeric, RawDeclaration, Token, serialize_component_values,
};
use ferrite_css::{
    decode_stylesheet_bytes, parse_anb, parse_block_contents, parse_component_value,
    parse_component_values, parse_declaration, parse_declaration_list, parse_rule, parse_rule_list,
    parse_stylesheet,
};
use serde_json::{Value, json};

/// Minimum number of passing tests over all suites, raised whenever the
/// count improves.
const PASS_FLOOR: usize = 293;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/css-parsing-tests")
}

fn load(file: &str) -> Vec<(Value, Value)> {
    let text = std::fs::read_to_string(data_dir().join(file)).expect("readable test file");
    let Value::Array(items) = serde_json::from_str(&text).expect("valid JSON") else {
        panic!("{file}: not an array");
    };
    assert!(items.len() % 2 == 0, "{file}: odd number of items");
    items
        .chunks(2)
        .map(|c| (c[0].clone(), c[1].clone()))
        .collect()
}

// --- our output as JSON ----------------------------------------------------------

fn num(tag: &str, n: &Numeric) -> Value {
    json!([
        tag,
        n.has_sign,
        n.value,
        if n.is_integer { "integer" } else { "number" }
    ])
}

fn token_json(t: &Token) -> Value {
    match t {
        Token::Ident(s) => json!(["ident", &**s]),
        Token::Function(s) => json!(["function-token", &**s]),
        Token::AtKeyword(s) => json!(["at-keyword", &**s]),
        Token::Hash(s, HashKind::Id) => json!(["hash", &**s, "id"]),
        Token::Hash(s, HashKind::Unrestricted) => json!(["hash", &**s, "unrestricted"]),
        Token::String(s) => json!(["string", &**s]),
        Token::BadString => json!(["error", "bad-string"]),
        Token::Url(s) => json!(["url", &**s]),
        Token::BadUrl => json!(["error", "bad-url"]),
        Token::Delim(c) => json!(c.to_string()),
        Token::Number(n) => num("number", n),
        Token::Percentage(n) => num("percentage", n),
        Token::Dimension(n, unit) => {
            let mut v = num("dimension", n);
            if let Value::Array(a) = &mut v {
                a.push(json!(&**unit));
            }
            v
        }
        Token::UnicodeRange(s, e) => json!(["unicode-range", s, e]),
        Token::Whitespace => json!(" "),
        Token::Cdo => json!("<!--"),
        Token::Cdc => json!("-->"),
        Token::Colon => json!(":"),
        Token::Semicolon => json!(";"),
        Token::Comma => json!(","),
        Token::CloseSquare => json!(["error", "]"]),
        Token::CloseParen => json!(["error", ")"]),
        Token::CloseCurly => json!(["error", "}"]),
        Token::OpenSquare => json!("["),
        Token::OpenParen => json!("("),
        Token::OpenCurly => json!("{"),
    }
}

fn cv_json(v: &ComponentValue) -> Value {
    match v {
        ComponentValue::Token(t) => token_json(t),
        ComponentValue::Function { name, args } => {
            let mut a = vec![json!("function"), json!(&**name)];
            a.extend(args.iter().map(cv_json));
            Value::Array(a)
        }
        ComponentValue::Block { kind, contents } => {
            let tag = match kind {
                BlockKind::Curly => "{}",
                BlockKind::Square => "[]",
                BlockKind::Paren => "()",
            };
            let mut a = vec![json!(tag)];
            a.extend(contents.iter().map(cv_json));
            Value::Array(a)
        }
    }
}

fn cvs_json(vs: &[ComponentValue]) -> Value {
    Value::Array(vs.iter().map(cv_json).collect())
}

fn decl_json(d: &RawDeclaration) -> Value {
    json!(["declaration", &*d.name, cvs_json(&d.value), d.important])
}

fn block_json(b: &BlockContents) -> Value {
    let mut out = Vec::new();
    for item in &b.items {
        match item {
            BlockItem::Declarations(ds) => out.extend(ds.iter().map(decl_json)),
            BlockItem::Rule(r) => out.push(rule_json(r)),
        }
    }
    Value::Array(out)
}

fn rule_json(r: &RawRule) -> Value {
    match r {
        RawRule::Qualified { prelude, block, .. } => {
            json!(["qualified rule", cvs_json(prelude), block_json(block)])
        }
        RawRule::At {
            name,
            prelude,
            block,
            ..
        } => json!([
            "at-rule",
            &**name,
            cvs_json(prelude),
            block.as_ref().map_or(Value::Null, block_json)
        ]),
    }
}

fn error_json(e: SyntaxError) -> Value {
    match e {
        SyntaxError::Empty => json!(["error", "empty"]),
        SyntaxError::Invalid => json!(["error", "invalid"]),
        SyntaxError::ExtraInput => json!(["error", "extra-input"]),
    }
}

// --- expected output normalization -------------------------------------------------

fn tag(v: &Value) -> Option<&str> {
    v.as_array().and_then(|a| a.first()).and_then(Value::as_str)
}

fn is_parse_error_marker(v: &Value) -> bool {
    tag(v) == Some("error")
        && matches!(
            v.get(1).and_then(Value::as_str),
            Some("eof-in-string" | "eof-in-url")
        )
}

fn repr_has_sign(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| s.starts_with('+') || s.starts_with('-'))
}

/// Normalize an expected component value (and drop parse-error markers in
/// lists).
fn norm_cv(v: &Value) -> Value {
    let Some(a) = v.as_array() else {
        return v.clone();
    };
    match tag(v) {
        Some(t @ ("number" | "percentage")) => json!([t, repr_has_sign(&a[1]), a[2], a[3]]),
        Some("dimension") => json!(["dimension", repr_has_sign(&a[1]), a[2], a[3], a[4]]),
        Some("{}" | "[]" | "()") => {
            let mut out = vec![a[0].clone()];
            out.extend(norm_list(&a[1..]));
            Value::Array(out)
        }
        Some("function") => {
            let mut out = vec![a[0].clone(), a[1].clone()];
            out.extend(norm_list(&a[2..]));
            Value::Array(out)
        }
        _ => v.clone(),
    }
}

fn norm_list(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .filter(|v| !is_parse_error_marker(v))
        .map(norm_cv)
        .collect()
}

fn norm_cvs(v: &Value) -> Value {
    Value::Array(norm_list(v.as_array().map_or(&[][..], Vec::as_slice)))
}

fn norm_decl(v: &Value) -> Value {
    let a = v.as_array().expect("declaration array");
    let name = a[1].as_str().unwrap_or_default();
    let name = if name.starts_with("--") {
        name.to_string()
    } else {
        name.to_ascii_lowercase()
    };
    json!(["declaration", name, norm_cvs(&a[2]), a[3]])
}

/// Convert an expected (raw, 2021-model) component value back to ours.
fn cv_from_json(v: &Value) -> Option<ComponentValue> {
    let tok = |t| Some(ComponentValue::Token(t));
    let s =
        |i: usize| -> Arc<str> { Arc::from(v.get(i).and_then(Value::as_str).unwrap_or_default()) };
    let numeric = || Numeric {
        value: v.get(2).and_then(Value::as_f64).unwrap_or(0.0),
        is_integer: v.get(3).and_then(Value::as_str) == Some("integer"),
        has_sign: v.get(1).is_some_and(repr_has_sign),
    };
    if let Some(text) = v.as_str() {
        return match text {
            " " => tok(Token::Whitespace),
            ":" => tok(Token::Colon),
            ";" => tok(Token::Semicolon),
            "," => tok(Token::Comma),
            "<!--" => tok(Token::Cdo),
            "-->" => tok(Token::Cdc),
            _ => {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => tok(Token::Delim(c)),
                    // Former match tokens (`~=`, `||`, ...) are delims now;
                    // only one-token conversions are needed here.
                    _ => None,
                }
            }
        };
    }
    let a = v.as_array()?;
    match tag(v)? {
        "ident" => tok(Token::Ident(s(1))),
        "at-keyword" => tok(Token::AtKeyword(s(1))),
        "hash" => tok(Token::Hash(
            s(1),
            if a.get(2).and_then(Value::as_str) == Some("id") {
                HashKind::Id
            } else {
                HashKind::Unrestricted
            },
        )),
        "string" => tok(Token::String(s(1))),
        "url" => tok(Token::Url(s(1))),
        "number" => tok(Token::Number(numeric())),
        "percentage" => tok(Token::Percentage(numeric())),
        "dimension" => tok(Token::Dimension(numeric(), s(4))),
        "unicode-range" => tok(Token::UnicodeRange(
            a.get(1).and_then(Value::as_u64).unwrap_or(0) as u32,
            a.get(2).and_then(Value::as_u64).unwrap_or(0) as u32,
        )),
        "error" => match a.get(1).and_then(Value::as_str)? {
            "bad-string" => tok(Token::BadString),
            "bad-url" => tok(Token::BadUrl),
            "}" => tok(Token::CloseCurly),
            "]" => tok(Token::CloseSquare),
            ")" => tok(Token::CloseParen),
            _ => None,
        },
        t @ ("{}" | "[]" | "()") => Some(ComponentValue::Block {
            kind: match t {
                "{}" => BlockKind::Curly,
                "[]" => BlockKind::Square,
                _ => BlockKind::Paren,
            },
            contents: a[1..].iter().filter_map(cv_from_json).collect(),
        }),
        "function" => Some(ComponentValue::Function {
            name: s(1),
            args: a[2..].iter().filter_map(cv_from_json).collect(),
        }),
        _ => None,
    }
}

/// An expected raw rule block, parsed with today's block-contents rules.
fn norm_raw_block(v: &Value) -> Value {
    let cvs: Vec<ComponentValue> = v
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(cv_from_json)
        .collect();
    block_json(&parse_block_contents(&serialize_component_values(&cvs)))
}

fn norm_rule(v: &Value) -> Value {
    let a = v.as_array().expect("rule array");
    match tag(v) {
        Some("at-rule") => json!([
            "at-rule",
            a[1],
            norm_cvs(&a[2]),
            if a[3].is_null() {
                Value::Null
            } else {
                norm_raw_block(&a[3])
            }
        ]),
        Some("qualified rule") => json!(["qualified rule", norm_cvs(&a[1]), norm_raw_block(&a[2])]),
        Some("declaration") => norm_decl(v),
        _ => v.clone(),
    }
}

/// A list of rules/declarations, without `["error", ...]` items.
fn norm_items(v: &Value) -> Value {
    Value::Array(
        v.as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|i| tag(i) != Some("error"))
            .map(norm_rule)
            .collect(),
    )
}

// --- comparison -------------------------------------------------------------------

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        _ => a == b,
    }
}

// --- suites -----------------------------------------------------------------------

type Runner = fn(&Value, &Value) -> (Value, Value);

fn input_str(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn run_component_value_list(input: &Value, expected: &Value) -> (Value, Value) {
    (
        cvs_json(&parse_component_values(input_str(input))),
        norm_cvs(expected),
    )
}

fn run_one_component_value(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = match parse_component_value(input_str(input)) {
        Ok(v) => cv_json(&v),
        Err(e) => error_json(e),
    };
    (actual, norm_cv(expected))
}

fn run_declaration_list(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = Value::Array(
        parse_declaration_list(input_str(input))
            .iter()
            .map(decl_json)
            .collect(),
    );
    let expected = Value::Array(
        expected
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|i| tag(i) == Some("declaration"))
            .map(norm_decl)
            .collect(),
    );
    (actual, expected)
}

fn run_one_declaration(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = match parse_declaration(input_str(input)) {
        Ok(d) => decl_json(&d),
        Err(e) => error_json(e),
    };
    let expected = if tag(expected) == Some("declaration") {
        norm_decl(expected)
    } else {
        expected.clone()
    };
    (actual, expected)
}

fn run_rule_list(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = Value::Array(
        parse_rule_list(input_str(input))
            .iter()
            .map(rule_json)
            .collect(),
    );
    (actual, norm_items(expected))
}

fn run_one_rule(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = match parse_rule(input_str(input)) {
        Ok(r) => rule_json(&r),
        Err(e) => error_json(e),
    };
    let expected = if tag(expected) == Some("error") {
        expected.clone()
    } else {
        norm_rule(expected)
    };
    (actual, expected)
}

fn run_stylesheet(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = Value::Array(
        parse_stylesheet(input_str(input))
            .iter()
            .map(rule_json)
            .collect(),
    );
    (actual, norm_items(expected))
}

fn run_blocks_contents(input: &Value, expected: &Value) -> (Value, Value) {
    (
        block_json(&parse_block_contents(input_str(input))),
        norm_items(expected),
    )
}

fn run_stylesheet_bytes(input: &Value, expected: &Value) -> (Value, Value) {
    // `css_bytes` code points U+0000..U+00FF are bytes.
    let bytes: Vec<u8> = input["css_bytes"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .map(|c| c as u32 as u8)
        .collect();
    let transport = input.get("protocol_encoding").and_then(Value::as_str);
    let environment = input
        .get("environment_encoding")
        .and_then(Value::as_str)
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()));
    let (text, encoding) = decode_stylesheet_bytes(&bytes, transport, environment);
    let rules: Vec<Value> = parse_stylesheet(&text).iter().map(rule_json).collect();
    let actual = json!([rules, encoding.name().to_ascii_lowercase()]);
    let expected = json!([norm_items(&expected[0]), expected[1]]);
    (actual, expected)
}

fn run_anb(input: &Value, expected: &Value) -> (Value, Value) {
    let actual = match parse_anb(&parse_component_values(input_str(input))) {
        Some((a, b)) => json!([a, b]),
        None => Value::Null,
    };
    (actual, expected.clone())
}

fn run_urange(input: &Value, expected: &Value) -> (Value, Value) {
    let values = ferrite_css::parser::parse_unicode_range_descriptor(input_str(input));
    (cvs_json(&values), norm_cvs(expected))
}

fn contains_unicode_range(v: &Value) -> bool {
    tag(v) == Some("unicode-range")
        || v.as_array()
            .is_some_and(|a| a.iter().any(contains_unicode_range))
}

fn allowlist() -> BTreeMap<String, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/css_parsing_tests.allowlist");
    let text = std::fs::read_to_string(path).expect("allowlist file");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(|l| match l.split_once(char::is_whitespace) {
            Some((id, reason)) => (id.to_string(), reason.trim().to_string()),
            None => (l.to_string(), String::new()),
        })
        .collect()
}

#[test]
fn css_parsing_tests() {
    let verbose = std::env::var_os("FERRITE_CSS_TESTS_VERBOSE").is_some();
    let allow = allowlist();
    let suites: &[(&str, &str, Runner)] = &[
        (
            "component_value_list",
            "component_value_list.json",
            run_component_value_list,
        ),
        (
            "one_component_value",
            "one_component_value.json",
            run_one_component_value,
        ),
        (
            "declaration_list",
            "declaration_list.json",
            run_declaration_list,
        ),
        (
            "one_declaration",
            "one_declaration.json",
            run_one_declaration,
        ),
        ("rule_list", "rule_list.json", run_rule_list),
        ("one_rule", "one_rule.json", run_one_rule),
        ("stylesheet", "stylesheet.json", run_stylesheet),
        (
            "stylesheet_bytes",
            "stylesheet_bytes.json",
            run_stylesheet_bytes,
        ),
        (
            "blocks_contents",
            "blocks_contents.json",
            run_blocks_contents,
        ),
        ("An+B", "An+B.json", run_anb),
        ("urange", "component_value_list.json", run_urange),
    ];
    let mut seen_ids = BTreeSet::new();
    let mut report = String::new();
    let mut unexpected = Vec::new();
    let mut stale = Vec::new();
    let (mut total_pass, mut total) = (0usize, 0usize);
    for &(suite, file, run) in suites {
        let (mut pass, mut count, mut allowed) = (0usize, 0usize, 0usize);
        for (i, (input, expected)) in load(file).iter().enumerate() {
            if suite == "urange" && !contains_unicode_range(expected) {
                continue;
            }
            let id = if suite == "urange" {
                format!("urange:{file}#{i}")
            } else {
                format!("{file}#{i}")
            };
            seen_ids.insert(id.clone());
            count += 1;
            let (actual, expected) = run(input, expected);
            let ok = same(&actual, &expected);
            match (ok, allow.contains_key(&id)) {
                (true, false) => pass += 1,
                (true, true) => stale.push(id.clone()),
                (false, true) => allowed += 1,
                (false, false) => unexpected.push(format!(
                    "{id}\n  input:    {input}\n  expected: {expected}\n  actual:   {actual}"
                )),
            }
            if verbose && !ok {
                eprintln!(
                    "{id}\n  input:    {input}\n  expected: {expected}\n  actual:   {actual}"
                );
            }
        }
        report.push_str(&format!(
            "  {suite:<22} {pass:>3} / {count:<3} pass, {allowed} allowlisted (spec differs)\n"
        ));
        total_pass += pass;
        total += count;
    }
    eprintln!("css-parsing-tests:\n{report}  total: {total_pass} / {total}");
    let unknown: Vec<_> = allow.keys().filter(|k| !seen_ids.contains(*k)).collect();
    assert!(
        unknown.is_empty(),
        "allowlist names unknown tests: {unknown:?}"
    );
    assert!(
        stale.is_empty(),
        "allowlisted tests now pass; remove them from the allowlist: {stale:?}"
    );
    assert!(
        unexpected.is_empty(),
        "{} unexpected failures:\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );
    assert!(
        total_pass >= PASS_FLOOR,
        "{total_pass} tests pass, below PASS_FLOOR = {PASS_FLOOR}"
    );
}
