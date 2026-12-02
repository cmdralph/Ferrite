//! Harness for `ferrite-css`'s CSS Syntax 3 layer: tokenizer, parser entry
//! points, serialization, An+B, unicode-range and stylesheet decoding.

use ferrite_css::parser::{
    BlockContents, BlockItem, MAX_NESTING_DEPTH, RawRule, parse_comma_separated_component_values,
    parse_unicode_range_descriptor,
};
use ferrite_css::syntax::{ComponentValue, Token, serialize_component_values, serialize_tokens};
use ferrite_css::tokenizer::{TokenStream, filter_code_points};
use ferrite_css::{
    decode_stylesheet_bytes, parse_anb, parse_block_contents, parse_component_value,
    parse_component_values, parse_declaration, parse_declaration_list, parse_rule,
    parse_stylesheet, parse_unicode_ranges, tokenize,
};

/// Transport labels for `decode_stylesheet_bytes` (index = control byte).
const TRANSPORT_LABELS: [Option<&str>; 8] = [
    None,
    Some("utf-8"),
    Some("windows-1252"),
    Some("utf-16le"),
    Some("utf-16be"),
    Some("shift_jis"),
    Some("replacement"),
    Some("bogus"),
];

/// Input layout: byte 0 selects the transport label (low 3 bits) and the
/// environment encoding (bit 3: windows-1252); the rest is the stylesheet,
/// as bytes (decoded per CSS Syntax 3 §3.2) and as lossy UTF-8 text.
///
/// Checks, beyond "no panic, no hang":
/// - token stream: offsets strictly increase, lines never decrease, one
///   token per input byte at most, and bracket matches point at closers;
/// - `tokenize(serialize_tokens(tokenize(x))) == tokenize(x)` and the same
///   for component values (`serialize_component_values` /
///   `parse_component_values`), modulo merged whitespace (the only
///   documented exception that tokenizer output can hit);
/// - parsed trees never nest deeper than `MAX_NESTING_DEPTH`;
/// - non-custom declaration names are lowercase, values carry no leading
///   or trailing whitespace, and lines are 1-based and in range;
/// - An+B and unicode-range results are well-formed.
pub fn parser(data: &[u8]) {
    let (control, payload) = match data.split_first() {
        Some((&c, rest)) => (c, rest),
        None => (0, data),
    };
    let text = String::from_utf8_lossy(payload);

    check_token_stream(&text);
    check_token_round_trip(&text);
    let values = parse_component_values(&text);
    check_values(&values, 0);
    check_value_round_trip(&values);

    let lines =
        text.matches('\n').count() + text.matches('\r').count() + text.matches('\x0C').count() + 1;
    let rules = parse_stylesheet(&text);
    for rule in &rules {
        check_rule(rule, 0, lines);
    }
    for decl in parse_declaration_list(&text) {
        check_decl(&decl, lines);
    }
    check_block(&parse_block_contents(&text), 0, lines);
    if let Ok(rule) = parse_rule(&text) {
        check_rule(&rule, 0, lines);
    }
    if let Ok(decl) = parse_declaration(&text) {
        check_decl(&decl, lines);
    }
    if let Ok(v) = parse_component_value(&text) {
        check_values(std::slice::from_ref(&v), 0);
    }
    for group in parse_comma_separated_component_values(&text) {
        assert!(
            !group
                .iter()
                .any(|v| matches!(v, ComponentValue::Token(Token::Comma))),
            "top-level comma inside a comma-separated group"
        );
        check_values(&group, 0);
    }

    if let Some((a, b)) = parse_anb(&values) {
        // Saturated to i32 by construction; serialization per §6.3 must parse
        // back to the same values when they are not saturated.
        if a.unsigned_abs() < i32::MAX as u32 && b.unsigned_abs() < i32::MAX as u32 {
            let s = serialize_anb(a, b);
            assert_eq!(
                parse_anb(&parse_component_values(&s)),
                Some((a, b)),
                "An+B {a} {b} serialized as {s:?}"
            );
        }
    }
    let urange = parse_unicode_range_descriptor(&text);
    check_values(&urange, 0);
    if let Some(ranges) = parse_unicode_ranges(&urange) {
        assert!(!ranges.is_empty());
        for (start, end) in ranges {
            assert!(
                start <= end && end <= 0x10FFFF,
                "bad range {start:x}-{end:x}"
            );
        }
    }

    let transport = TRANSPORT_LABELS
        .get(usize::from(control & 7))
        .copied()
        .flatten();
    let environment = (control & 8 != 0).then_some(encoding_rs::WINDOWS_1252);
    let (decoded, _encoding) = decode_stylesheet_bytes(payload, transport, environment);
    for rule in &parse_stylesheet(&decoded) {
        let lines = decoded
            .chars()
            .filter(|&c| matches!(c, '\n' | '\r' | '\x0C'))
            .count()
            + 1;
        check_rule(rule, 0, lines);
    }
}

/// §6.3 "serialize an `<an+b>` value".
fn serialize_anb(a: i32, b: i32) -> String {
    if a == 0 {
        return b.to_string();
    }
    let mut s = match a {
        1 => "n".to_string(),
        -1 => "-n".to_string(),
        a => format!("{a}n"),
    };
    if b > 0 {
        s.push_str(&format!("+{b}"));
    } else if b < 0 {
        s.push_str(&b.to_string());
    }
    s
}

fn check_token_stream(text: &str) {
    let filtered = filter_code_points(text);
    for unicode_ranges in [false, true] {
        let ts = TokenStream::new(&filtered, unicode_ranges);
        let n = ts.tokens.len();
        assert!(n <= filtered.len(), "more tokens than bytes");
        assert_eq!(ts.offsets.len(), n + 1);
        assert_eq!(ts.lines.len(), n + 1);
        assert_eq!(ts.matching.len(), n);
        assert_eq!(ts.offsets.last().copied(), Some(filtered.len() as u32));
        for w in ts.offsets.windows(2) {
            assert!(w[0] < w[1] || (w[0] == w[1] && w[1] as usize == filtered.len()));
        }
        assert!(ts.lines.first().is_some_and(|&l| l >= 1));
        for w in ts.lines.windows(2) {
            assert!(w[0] <= w[1], "line numbers decrease");
        }
        for (i, (t, &m)) in ts.tokens.iter().zip(&ts.matching).enumerate() {
            let opens = matches!(
                t,
                Token::OpenParen | Token::OpenSquare | Token::OpenCurly | Token::Function(_)
            );
            if !opens {
                assert_eq!(m, u32::MAX, "matching entry for a non-opener");
                continue;
            }
            let m = m as usize;
            assert!(m > i && m <= n, "bad match {m} for {i}");
            if m < n {
                let ok = matches!(
                    (t, &ts.tokens[m]),
                    (Token::OpenParen | Token::Function(_), Token::CloseParen)
                        | (Token::OpenSquare, Token::CloseSquare)
                        | (Token::OpenCurly, Token::CloseCurly)
                );
                assert!(ok, "token {i} matched by the wrong closer");
            }
        }
        if !unicode_ranges {
            assert!(
                !ts.tokens
                    .iter()
                    .any(|t| matches!(t, Token::UnicodeRange(..))),
                "unicode-range token outside unicode-range mode"
            );
        }
    }
}

fn collapse_whitespace(tokens: Vec<Token>) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::with_capacity(tokens.len());
    for t in tokens {
        if t.is_whitespace() && out.last().is_some_and(Token::is_whitespace) {
            continue;
        }
        out.push(t);
    }
    out
}

fn check_token_round_trip(text: &str) {
    let first = collapse_whitespace(tokenize(text));
    let serialized = serialize_tokens(&first);
    let second = collapse_whitespace(tokenize(&serialized));
    if first != second {
        let i = first
            .iter()
            .zip(&second)
            .position(|(a, b)| a != b)
            .unwrap_or(first.len().min(second.len()));
        panic!(
            "token round trip differs at {i}: {:?} vs {:?}\nserialized: {serialized:?}",
            first.get(i),
            second.get(i)
        );
    }
}

/// Collapse whitespace runs inside component values, recursively.
fn collapse_values(values: &[ComponentValue]) -> Vec<ComponentValue> {
    let mut out: Vec<ComponentValue> = Vec::with_capacity(values.len());
    for v in values {
        if v.is_whitespace() && out.last().is_some_and(ComponentValue::is_whitespace) {
            continue;
        }
        out.push(match v {
            ComponentValue::Token(t) => ComponentValue::Token(t.clone()),
            ComponentValue::Function { name, args } => ComponentValue::Function {
                name: name.clone(),
                args: collapse_values(args),
            },
            ComponentValue::Block { kind, contents } => ComponentValue::Block {
                kind: *kind,
                contents: collapse_values(contents),
            },
        });
    }
    out
}

fn check_value_round_trip(values: &[ComponentValue]) {
    let serialized = serialize_component_values(values);
    let again = parse_component_values(&serialized);
    assert!(
        collapse_values(values) == collapse_values(&again),
        "component value round trip differs; serialized: {serialized:?}"
    );
}

/// Depth-bounded tree walk (the parser guarantees the bound, so plain
/// recursion is safe here).
fn check_values(values: &[ComponentValue], depth: usize) {
    assert!(
        depth <= MAX_NESTING_DEPTH,
        "component values nested too deep"
    );
    for v in values {
        match v {
            ComponentValue::Token(t) => assert!(
                !matches!(
                    t,
                    Token::OpenParen | Token::OpenSquare | Token::OpenCurly | Token::Function(_)
                ),
                "opening token outside a block"
            ),
            ComponentValue::Function { args, .. } => check_values(args, depth + 1),
            ComponentValue::Block { contents, .. } => check_values(contents, depth + 1),
        }
    }
}

fn check_decl(d: &ferrite_css::RawDeclaration, lines: usize) {
    if !d.name.starts_with("--") {
        assert!(
            !d.name.bytes().any(|b| b.is_ascii_uppercase()),
            "property name not lowercased: {:?}",
            d.name
        );
    }
    assert!(!d.name.is_empty());
    assert!(!d.value.first().is_some_and(ComponentValue::is_whitespace));
    assert!(!d.value.last().is_some_and(ComponentValue::is_whitespace));
    assert!(
        d.line >= 1 && d.line as usize <= lines,
        "line {} out of range",
        d.line
    );
    check_values(&d.value, 0);
}

fn check_block(b: &BlockContents, depth: usize, lines: usize) {
    assert!(depth <= MAX_NESTING_DEPTH, "rules nested too deep");
    for item in &b.items {
        match item {
            BlockItem::Declarations(ds) => {
                assert!(!ds.is_empty(), "empty declaration run");
                for d in ds {
                    check_decl(d, lines);
                }
            }
            BlockItem::Rule(r) => check_rule(r, depth, lines),
        }
    }
}

fn check_rule(r: &RawRule, depth: usize, lines: usize) {
    assert!(r.line() >= 1 && r.line() as usize <= lines);
    check_values(r.prelude(), depth);
    if let Some(block) = r.block() {
        check_block(block, depth + 1, lines);
    }
}
