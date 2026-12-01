//! html5lib tokenizer conformance suite
//! (`tests/data/html5lib-tests/tokenizer/*.test`, format described in that
//! directory's README).
//!
//! Every test runs once per initial state, and each run happens twice: once
//! feeding the whole input in one `feed` call and once feeding it one
//! character per call (draining tokens after every chunk). Both runs must
//! produce identical tokens and errors.
//!
//! Reported metrics:
//! - **tokens**: the coalesced token stream matches `output`;
//! - **tokens + error codes**: additionally the list of error codes matches
//!   `errors` in order;
//! - **tokens + errors with positions**: additionally every line/column
//!   matches.
//!
//! Tests whose (double-escaped) input or output contains a lone surrogate
//! cannot be represented as a Rust `str` and are counted as skipped, as is
//! `xmlViolation.test` (it expects the "coercing an HTML DOM into an infoset"
//! tweaks, which are not part of the tokenizer).
//!
//! Set `FERRITE_HTML5LIB_VERBOSE=1` to print every failure.

// Test harness: malformed test data is a test failure, so panicking helpers
// are intended here.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use ferrite_html::tokenizer::{State, Token, Tokenizer};
use serde_json::Value;

/// Achieved counts, recorded so they can never silently regress.
const TOKEN_PASS_FLOOR: usize = 7042;
const ERROR_CODE_PASS_FLOOR: usize = 7042;
const ERROR_POSITION_PASS_FLOOR: usize = 7042;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Doctype {
        name: Option<String>,
        public_id: Option<String>,
        system_id: Option<String>,
        correctness: bool,
    },
    StartTag {
        name: String,
        attrs: BTreeMap<String, String>,
        self_closing: bool,
    },
    EndTag(String),
    Comment(String),
    Character(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Error {
    code: String,
    line: u64,
    col: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Outcome {
    tokens: Vec<Tok>,
    errors: Vec<Error>,
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/html5lib-tests/tokenizer")
}

/// Merges adjacent `Character` tokens.
fn coalesce(tokens: Vec<Tok>) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let Tok::Character(s) = &tok
            && let Some(Tok::Character(prev)) = out.last_mut()
        {
            prev.push_str(s);
            continue;
        }
        out.push(tok);
    }
    out
}

/// The extra unescaping round of `doubleEscaped` tests: `\uXXXX` becomes the
/// code point. Returns `None` if the result would contain a lone surrogate.
fn unescape(s: &str) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut buf = [0u16; 2];
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'u') {
            let mut probe = chars.clone();
            probe.next();
            let hex: String = probe.by_ref().take(4).collect();
            if hex.len() == 4
                && let Ok(unit) = u16::from_str_radix(&hex, 16)
            {
                units.push(unit);
                chars = probe;
                continue;
            }
        }
        units.extend_from_slice(c.encode_utf16(&mut buf));
    }
    String::from_utf16(&units).ok()
}

fn string_field(v: &Value, double_escaped: bool) -> Option<Option<String>> {
    match v {
        Value::Null => Some(None),
        Value::String(s) if double_escaped => unescape(s).map(Some),
        Value::String(s) => Some(Some(s.clone())),
        _ => panic!("expected string or null, got {v}"),
    }
}

fn req_string(v: &Value, double_escaped: bool) -> Option<String> {
    string_field(v, double_escaped).map(|s| s.expect("non-null string"))
}

/// Parses an expected output token; `None` means "not representable".
fn parse_expected(v: &Value, double_escaped: bool) -> Option<Tok> {
    let arr = v.as_array().expect("token array");
    let kind = arr[0].as_str().expect("token kind");
    Some(match kind {
        "DOCTYPE" => Tok::Doctype {
            name: string_field(&arr[1], double_escaped)?,
            public_id: string_field(&arr[2], double_escaped)?,
            system_id: string_field(&arr[3], double_escaped)?,
            correctness: arr[4].as_bool().expect("correctness"),
        },
        "StartTag" => {
            let mut attrs = BTreeMap::new();
            for (k, v) in arr[2].as_object().expect("attrs") {
                let k = if double_escaped {
                    unescape(k)?
                } else {
                    k.clone()
                };
                attrs.insert(k, req_string(v, double_escaped)?);
            }
            Tok::StartTag {
                name: req_string(&arr[1], double_escaped)?,
                attrs,
                self_closing: arr.get(3).and_then(Value::as_bool).unwrap_or(false),
            }
        }
        "EndTag" => Tok::EndTag(req_string(&arr[1], double_escaped)?),
        "Comment" => Tok::Comment(req_string(&arr[1], double_escaped)?),
        "Character" => Tok::Character(req_string(&arr[1], double_escaped)?),
        "ProcessingInstruction" => Tok::ProcessingInstruction {
            target: req_string(&arr[1], double_escaped)?,
            data: req_string(&arr[2], double_escaped)?,
        },
        other => panic!("unknown token kind {other}"),
    })
}

fn convert(token: Token, out: &mut Vec<Tok>) {
    match token {
        Token::Doctype(d) => out.push(Tok::Doctype {
            name: d.name,
            public_id: d.public_id,
            system_id: d.system_id,
            correctness: !d.force_quirks,
        }),
        Token::StartTag(t) => out.push(Tok::StartTag {
            name: t.name.to_string(),
            attrs: t
                .attrs
                .into_iter()
                .map(|a| (a.name.to_string(), a.value))
                .collect(),
            self_closing: t.self_closing,
        }),
        Token::EndTag(t) => out.push(Tok::EndTag(t.name.to_string())),
        Token::Comment(c) => out.push(Tok::Comment(c)),
        Token::Characters(s) => out.push(Tok::Character(s)),
        Token::ProcessingInstruction { target, data } => {
            out.push(Tok::ProcessingInstruction { target, data })
        }
        Token::Eof => {}
    }
}

fn initial_state(name: &str) -> State {
    match name {
        "Data state" => State::Data,
        "PLAINTEXT state" => State::Plaintext,
        "RCDATA state" => State::Rcdata,
        "RAWTEXT state" => State::Rawtext,
        "Script data state" => State::ScriptData,
        "CDATA section state" => State::CdataSection,
        other => panic!("unknown initial state {other}"),
    }
}

/// Tokenizes `input` to EOF. With `per_char`, input is fed one character
/// per `feed` call and tokens are drained after each.
fn run(
    input: &str,
    state: State,
    last_start_tag: Option<&str>,
    per_char: bool,
) -> Result<Outcome, String> {
    let mut tokenizer = Tokenizer::new();
    tokenizer.set_state(state);
    tokenizer.set_last_start_tag(last_start_tag.map(ferrite_dom::Atom::from));
    let mut tokens = Vec::new();
    // Generous bound: a correct tokenizer needs far fewer calls.
    let mut budget = 64 + 8 * input.len();
    let mut drain = |tokenizer: &mut Tokenizer, tokens: &mut Vec<Tok>| -> Result<bool, String> {
        loop {
            if budget == 0 {
                return Err("tokenizer did not terminate".to_string());
            }
            budget -= 1;
            match tokenizer.next_token() {
                None => return Ok(false),
                Some(Token::Eof) => return Ok(true),
                Some(t) => convert(t, tokens),
            }
        }
    };
    if per_char {
        let mut buf = [0u8; 4];
        for c in input.chars() {
            tokenizer.feed(c.encode_utf8(&mut buf));
            if drain(&mut tokenizer, &mut tokens)? {
                return Err("EOF before end()".to_string());
            }
        }
    } else {
        tokenizer.feed(input);
    }
    tokenizer.end();
    if !drain(&mut tokenizer, &mut tokens)? {
        return Err("next_token returned None after end()".to_string());
    }
    if tokenizer.next_token() != Some(Token::Eof) {
        return Err("EOF was not sticky".to_string());
    }
    let errors = tokenizer
        .take_errors()
        .into_iter()
        .map(|e| Error {
            code: e.code.to_string(),
            line: u64::from(e.line),
            col: u64::from(e.column),
        })
        .collect();
    Ok(Outcome {
        tokens: coalesce(tokens),
        errors,
    })
}

fn run_guarded(
    input: &str,
    state: State,
    last_start_tag: Option<&str>,
    per_char: bool,
) -> Result<Outcome, String> {
    match catch_unwind(AssertUnwindSafe(|| {
        run(input, state, last_start_tag, per_char)
    })) {
        Ok(result) => result,
        Err(_) => Err("tokenizer panicked".to_string()),
    }
}

#[derive(Default)]
struct Stats {
    cases: usize,
    skipped_surrogates: usize,
    skipped_xml: usize,
    tokens: usize,
    error_codes: usize,
    error_positions: usize,
    streaming_mismatches: usize,
    crashes: usize,
}

impl Stats {
    fn add(&mut self, o: &Stats) {
        self.cases += o.cases;
        self.skipped_surrogates += o.skipped_surrogates;
        self.skipped_xml += o.skipped_xml;
        self.tokens += o.tokens;
        self.error_codes += o.error_codes;
        self.error_positions += o.error_positions;
        self.streaming_mismatches += o.streaming_mismatches;
        self.crashes += o.crashes;
    }
}

fn pct(n: usize, d: usize) -> f64 {
    if d == 0 {
        100.0
    } else {
        100.0 * n as f64 / d as f64
    }
}

#[test]
fn html5lib_tokenizer_suite() {
    let verbose = std::env::var_os("FERRITE_HTML5LIB_VERBOSE").is_some();
    let mut files: Vec<PathBuf> = std::fs::read_dir(data_dir())
        .expect("html5lib tokenizer test directory")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "test"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no html5lib tokenizer tests found");

    let mut total = Stats::default();
    let mut failures: Vec<String> = Vec::new();
    println!(
        "{:<32} {:>6} {:>7} {:>13} {:>13} {:>13} {:>8}",
        "file", "cases", "skipped", "tokens", "+err codes", "+err pos", "stream≠"
    );
    for path in &files {
        let file_name = path
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .to_string();
        let text = std::fs::read_to_string(path).expect("read test file");
        let json: Value = serde_json::from_str(&text).expect("parse test JSON");
        let mut stats = Stats::default();
        if let Some(tests) = json.get("xmlViolationTests").and_then(Value::as_array) {
            stats.skipped_xml += tests.len();
        }
        let tests = json
            .get("tests")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for test in &tests {
            let description = test["description"].as_str().unwrap_or("?");
            let double_escaped = test
                .get("doubleEscaped")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let states: Vec<State> = match test.get("initialStates").and_then(Value::as_array) {
                Some(s) => s
                    .iter()
                    .map(|v| initial_state(v.as_str().expect("state name")))
                    .collect(),
                None => vec![State::Data],
            };
            let last_start_tag = test.get("lastStartTag").and_then(Value::as_str);
            let raw_input = test["input"].as_str().expect("input");
            let input = if double_escaped {
                unescape(raw_input)
            } else {
                Some(raw_input.to_string())
            };
            let expected: Option<Vec<Tok>> = test["output"]
                .as_array()
                .expect("output")
                .iter()
                .map(|t| parse_expected(t, double_escaped))
                .collect();
            let (Some(input), Some(expected)) = (input, expected) else {
                stats.skipped_surrogates += states.len();
                continue;
            };
            let expected = coalesce(expected);
            let expected_errors: Vec<Error> = test
                .get("errors")
                .and_then(Value::as_array)
                .map(|errs| {
                    errs.iter()
                        .map(|e| Error {
                            code: e["code"].as_str().expect("code").to_string(),
                            line: e["line"].as_u64().expect("line"),
                            col: e["col"].as_u64().expect("col"),
                        })
                        .collect()
                })
                .unwrap_or_default();

            for &state in &states {
                stats.cases += 1;
                let whole = run_guarded(&input, state, last_start_tag, false);
                let chunked = run_guarded(&input, state, last_start_tag, true);
                let label = format!("{file_name}: {description} [{state:?}] input={input:?}");
                let (whole, chunked) = match (whole, chunked) {
                    (Ok(w), Ok(c)) => (w, c),
                    (w, c) => {
                        stats.crashes += 1;
                        failures.push(format!(
                            "{label}\n  CRASH whole={:?} chunked={:?}",
                            w.err(),
                            c.err()
                        ));
                        continue;
                    }
                };
                if whole != chunked {
                    stats.streaming_mismatches += 1;
                    failures.push(format!(
                        "{label}\n  STREAMING MISMATCH\n  whole:   {:?}\n  chunked: {:?}",
                        whole, chunked
                    ));
                }
                if whole.tokens != expected {
                    failures.push(format!(
                        "{label}\n  TOKENS\n  expected: {expected:?}\n  actual:   {:?}",
                        whole.tokens
                    ));
                    continue;
                }
                stats.tokens += 1;
                let codes =
                    |errs: &[Error]| errs.iter().map(|e| e.code.clone()).collect::<Vec<_>>();
                if codes(&whole.errors) != codes(&expected_errors) {
                    failures.push(format!(
                        "{label}\n  ERROR CODES\n  expected: {expected_errors:?}\n  actual:   {:?}",
                        whole.errors
                    ));
                    continue;
                }
                stats.error_codes += 1;
                if whole.errors != expected_errors {
                    failures.push(format!(
                        "{label}\n  ERROR POSITIONS\n  expected: {expected_errors:?}\n  actual:   {:?}",
                        whole.errors
                    ));
                    continue;
                }
                stats.error_positions += 1;
            }
        }
        println!(
            "{:<32} {:>6} {:>7} {:>6} {:>5.1}% {:>6} {:>5.1}% {:>6} {:>5.1}% {:>8}",
            file_name,
            stats.cases,
            stats.skipped_surrogates + stats.skipped_xml,
            stats.tokens,
            pct(stats.tokens, stats.cases),
            stats.error_codes,
            pct(stats.error_codes, stats.cases),
            stats.error_positions,
            pct(stats.error_positions, stats.cases),
            stats.streaming_mismatches,
        );
        total.add(&stats);
    }

    let shown = if verbose {
        failures.len()
    } else {
        failures.len().min(25)
    };
    for f in failures.iter().take(shown) {
        println!("FAIL {f}");
    }
    if shown < failures.len() {
        println!(
            "... {} more failures (set FERRITE_HTML5LIB_VERBOSE=1 to show all)",
            failures.len() - shown
        );
    }
    println!(
        "TOTAL: {} cases (test x initial state); skipped {} (lone surrogates) + {} (xmlViolation)",
        total.cases, total.skipped_surrogates, total.skipped_xml
    );
    println!(
        "TOTAL tokens:                 {}/{} ({:.2}%)",
        total.tokens,
        total.cases,
        pct(total.tokens, total.cases)
    );
    println!(
        "TOTAL tokens + error codes:   {}/{} ({:.2}%)",
        total.error_codes,
        total.cases,
        pct(total.error_codes, total.cases)
    );
    println!(
        "TOTAL tokens + error codes + positions: {}/{} ({:.2}%)",
        total.error_positions,
        total.cases,
        pct(total.error_positions, total.cases)
    );
    println!(
        "TOTAL streaming mismatches: {}, crashes/hangs: {}",
        total.streaming_mismatches, total.crashes
    );

    assert_eq!(total.crashes, 0, "tokenizer panicked or did not terminate");
    assert_eq!(
        total.streaming_mismatches, 0,
        "one-char-per-feed results differ from whole-input results"
    );
    assert!(
        total.tokens >= TOKEN_PASS_FLOOR,
        "token pass count regressed: {} < {TOKEN_PASS_FLOOR}",
        total.tokens
    );
    assert!(
        total.error_codes >= ERROR_CODE_PASS_FLOOR,
        "token+error-code pass count regressed: {} < {ERROR_CODE_PASS_FLOOR}",
        total.error_codes
    );
    assert!(
        total.error_positions >= ERROR_POSITION_PASS_FLOOR,
        "token+error-position pass count regressed: {} < {ERROR_POSITION_PASS_FLOOR}",
        total.error_positions
    );
}
