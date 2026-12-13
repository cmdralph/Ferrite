//! CSS Syntax Level 3 data types: tokens (§4) and component values (§5).
//!
//! The tokenizer and parser that produce these live in `tokenizer` and
//! `parser`; the property code consumes [`ComponentValue`] slices.

use std::sync::Arc;

/// `<hash-token>` type flag (§4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HashKind {
    /// Would start an identifier: valid as an id selector.
    Id,
    Unrestricted,
}

/// A numeric value with its "type flag" (§4): integer vs number, plus
/// whether a sign character was present (needed by `An+B` parsing).
///
/// The tokenizer never produces NaN or infinities: out-of-range literals
/// are clamped to the largest finite `f64`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Numeric {
    pub value: f64,
    pub is_integer: bool,
    pub has_sign: bool,
}

/// A CSS token (CSS Syntax 3 §4).
#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Ident(Arc<str>),
    /// `<function-token>`: the name (without the `(`).
    Function(Arc<str>),
    AtKeyword(Arc<str>),
    Hash(Arc<str>, HashKind),
    String(Arc<str>),
    BadString,
    Url(Arc<str>),
    BadUrl,
    Delim(char),
    Number(Numeric),
    /// Value on the 0–100 scale.
    Percentage(Numeric),
    Dimension(Numeric, Arc<str>),
    /// `<unicode-range-token>` (§4): inclusive start and end code points
    /// (an empty range when end < start). Only produced when tokenizing
    /// the value of a `unicode-range` descriptor (§5.5.11); ordinary
    /// tokenization never yields it.
    UnicodeRange(u32, u32),
    Whitespace,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    OpenSquare,
    CloseSquare,
    OpenParen,
    CloseParen,
    OpenCurly,
    CloseCurly,
}

impl Token {
    pub fn is_whitespace(&self) -> bool {
        matches!(self, Token::Whitespace)
    }

    /// ASCII case-insensitive identifier comparison.
    pub fn is_ident(&self, name: &str) -> bool {
        matches!(self, Token::Ident(s) if s.eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// `[ … ]`
    Square,
    /// `( … )`
    Paren,
    /// `{ … }`
    Curly,
}

/// A component value (§5): a preserved token, a function or a simple block.
#[derive(Clone, Debug, PartialEq)]
pub enum ComponentValue {
    Token(Token),
    Function {
        name: Arc<str>,
        args: Vec<ComponentValue>,
    },
    Block {
        kind: BlockKind,
        contents: Vec<ComponentValue>,
    },
}

impl ComponentValue {
    pub fn is_whitespace(&self) -> bool {
        matches!(self, ComponentValue::Token(Token::Whitespace))
    }

    pub fn as_token(&self) -> Option<&Token> {
        match self {
            ComponentValue::Token(t) => Some(t),
            _ => None,
        }
    }
}

/// A declaration as produced by the parser (§5.4.6 "consume a declaration"),
/// before property-specific parsing. `value` has leading/trailing whitespace
/// and the `!important` suffix removed.
#[derive(Clone, Debug, PartialEq)]
pub struct RawDeclaration {
    /// Property name as written (custom properties keep their case; other
    /// names are ASCII-lowercased by the parser).
    pub name: Arc<str>,
    pub value: Vec<ComponentValue>,
    pub important: bool,
    /// 1-based source line, for devtools and compat logging.
    pub line: u32,
}

// --- serialization (CSS Syntax 3 §9) ------------------------------------------

/// Serialize component values back to CSS text (CSS Syntax 3 §9). Used for
/// custom property values, `var()` substitution, and devtools.
///
/// The output round-trips: tokenizing and parsing it yields the same
/// component values, except that consecutive whitespace tokens may merge
/// into one, and except for token sequences the tokenizer itself never
/// produces (for example a `<bad-string-token>` not followed by
/// whitespace, or a `url` function whose first argument is not a string).
/// Empty comments (`/**/`) are inserted between token pairs that would
/// otherwise run together (the §9 table), plus `<` `!` (which could
/// otherwise form `<!--`).
pub fn serialize_component_values(values: &[ComponentValue]) -> String {
    let mut s = Serializer::default();
    for v in values {
        s.value(v);
    }
    s.out
}

/// Serialize a token sequence (CSS Syntax 3 §9) with the same round-trip
/// guarantee as [`serialize_component_values`].
pub fn serialize_tokens(tokens: &[Token]) -> String {
    let mut s = Serializer::default();
    for t in tokens {
        s.token(t);
    }
    s.out
}

/// Serialize a single token (no comment insertion: callers serializing a
/// sequence should use [`serialize_tokens`]).
pub fn serialize_token(t: &Token, out: &mut String) {
    write_token(t, out);
}

/// Token classes of the §9 comment-insertion table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Ident,
    /// The ident `--`: followed by `>` it would read as `-->`.
    DashDashIdent,
    Function,
    Url,
    BadUrl,
    AtKeyword,
    Hash,
    Number,
    Percentage,
    Dimension,
    Cdc,
    OpenParen,
    UnicodeRange,
    Delim(char),
    Other,
}

fn class_of(t: &Token) -> Class {
    match t {
        Token::Ident(s) if &**s == "--" => Class::DashDashIdent,
        Token::Ident(_) => Class::Ident,
        Token::Function(_) => Class::Function,
        Token::Url(_) => Class::Url,
        Token::BadUrl => Class::BadUrl,
        Token::AtKeyword(_) => Class::AtKeyword,
        Token::Hash(..) => Class::Hash,
        Token::Number(_) => Class::Number,
        Token::Percentage(_) => Class::Percentage,
        Token::Dimension(..) => Class::Dimension,
        Token::Cdc => Class::Cdc,
        Token::OpenParen => Class::OpenParen,
        Token::UnicodeRange(..) => Class::UnicodeRange,
        Token::Delim(c) => Class::Delim(*c),
        _ => Class::Other,
    }
}

/// Whether a comment must separate `a` and `b` (the §9 table).
fn needs_comment(a: Class, b: Class) -> bool {
    // Column index in the table: ident, function, url, bad url, -, number,
    // percentage, dimension, CDC, (, *, %.
    let col = match b {
        Class::Ident | Class::DashDashIdent => 0,
        Class::Function => 1,
        Class::Url => 2,
        Class::BadUrl => 3,
        Class::Delim('-') => 4,
        Class::Number => 5,
        Class::Percentage => 6,
        Class::Dimension => 7,
        Class::Cdc => 8,
        Class::OpenParen => 9,
        Class::Delim('*') => 10,
        Class::Delim('%') => 11,
        // Not in the table: `<` `!` could otherwise start `<!--`, the
        // ident `--` followed by `>` would read as `-->`, and a
        // unicode-range followed by `?` would extend it.
        Class::Delim('!') => return a == Class::Delim('<'),
        Class::Delim('>') => return a == Class::DashDashIdent,
        Class::Delim('?') => return a == Class::UnicodeRange,
        _ => return false,
    };
    match a {
        Class::Ident | Class::DashDashIdent => col <= 9,
        Class::AtKeyword
        | Class::Hash
        | Class::Dimension
        | Class::Delim('#')
        | Class::Delim('-')
        | Class::UnicodeRange => col <= 8,
        Class::Number => matches!(col, 0..=3 | 5..=8 | 11),
        Class::Delim('@') => matches!(col, 0..=4 | 8),
        Class::Delim('.') | Class::Delim('+') => matches!(col, 5..=7),
        Class::Delim('/') => col == 10,
        _ => false,
    }
}

#[derive(Default)]
struct Serializer {
    out: String,
    prev: Option<Class>,
}

impl Serializer {
    fn begin(&mut self, class: Class) {
        if let Some(prev) = self.prev
            && needs_comment(prev, class)
        {
            self.out.push_str("/**/");
        }
        self.prev = Some(class);
    }

    fn token(&mut self, t: &Token) {
        self.begin(class_of(t));
        write_token(t, &mut self.out);
    }

    /// Iterative over nested blocks and functions, so hostile nesting
    /// depth cannot overflow the stack.
    fn value(&mut self, v: &ComponentValue) {
        enum Step<'a> {
            Value(&'a ComponentValue),
            Close(char),
        }
        let mut stack = vec![Step::Value(v)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Close(c) => {
                    self.begin(Class::Other);
                    self.out.push(c);
                }
                Step::Value(ComponentValue::Token(t)) => self.token(t),
                Step::Value(ComponentValue::Function { name, args }) => {
                    self.begin(Class::Function);
                    serialize_ident(name, &mut self.out);
                    self.out.push('(');
                    stack.push(Step::Close(')'));
                    stack.extend(args.iter().rev().map(Step::Value));
                }
                Step::Value(ComponentValue::Block { kind, contents }) => {
                    let (open, close, class) = match kind {
                        BlockKind::Square => ('[', ']', Class::Other),
                        BlockKind::Paren => ('(', ')', Class::OpenParen),
                        BlockKind::Curly => ('{', '}', Class::Other),
                    };
                    self.begin(class);
                    self.out.push(open);
                    stack.push(Step::Close(close));
                    stack.extend(contents.iter().rev().map(Step::Value));
                }
            }
        }
    }
}

fn push_hex_escape(c: char, out: &mut String) {
    use std::fmt::Write as _;
    let _ = write!(out, "\\{:x} ", c as u32);
}

/// CSSOM §2.1 "serialize an identifier", using the CSS Syntax 3 ident code
/// point definition so the result tokenizes back to the same value.
pub(crate) fn serialize_ident(s: &str, out: &mut String) {
    let starts_with_dash = s.starts_with('-');
    let single = s.chars().nth(1).is_none();
    for (i, c) in s.chars().enumerate() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '\u{1}'..='\u{1F}' | '\u{7F}' => push_hex_escape(c, out),
            '0'..='9' if i == 0 || (i == 1 && starts_with_dash) => push_hex_escape(c, out),
            '-' if i == 0 && single => out.push_str("\\-"),
            c if crate::tokenizer::is_ident_code_point(c) => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
}

/// Serialize a name (the value of an unrestricted `<hash-token>`): like an
/// identifier but without the start-of-ident restrictions.
fn serialize_name(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '\u{1}'..='\u{1F}' | '\u{7F}' => push_hex_escape(c, out),
            c if crate::tokenizer::is_ident_code_point(c) => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
}

/// CSSOM §2.1 "serialize a string".
fn serialize_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\u{1}'..='\u{1F}' | '\u{7F}' => push_hex_escape(c, out),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The value of an unquoted `<url-token>`, escaped so that it tokenizes
/// back to a `<url-token>` with the same value.
fn serialize_url_value(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' | '\'' | '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' ' | '\u{1}'..='\u{1F}' | '\u{7F}' => push_hex_escape(c, out),
            c => out.push(c),
        }
    }
}

fn serialize_numeric(n: &Numeric, out: &mut String) {
    use std::fmt::Write as _;
    let value = if n.value.is_nan() {
        0.0
    } else {
        n.value.clamp(f64::MIN, f64::MAX)
    };
    if n.has_sign && !value.is_sign_negative() {
        out.push('+');
    }
    let start = out.len();
    let _ = write!(out, "{value}");
    // Keep the "number" type flag: `1.0` must not come back as `1`.
    if !n.is_integer
        && !out
            .get(start..)
            .is_some_and(|s| s.contains(['.', 'e', 'E']))
    {
        out.push_str(".0");
    }
}

/// A dimension unit: escapes a leading `e` that would otherwise read as
/// scientific notation (`1\65 3` must not become `1e3`).
fn serialize_unit(unit: &str, out: &mut String) {
    let mut chars = unit.chars();
    if let Some(first @ ('e' | 'E')) = chars.next() {
        let rest = chars.as_str();
        let mut r = rest.chars();
        let looks_like_exponent = match r.next() {
            Some(c) if c.is_ascii_digit() => true,
            Some('-' | '+') => r.next().is_some_and(|c| c.is_ascii_digit()),
            _ => false,
        };
        if looks_like_exponent {
            push_hex_escape(first, out);
            serialize_name(rest, out);
            return;
        }
    }
    serialize_ident(unit, out);
}

fn write_token(t: &Token, out: &mut String) {
    use std::fmt::Write as _;
    match t {
        Token::Ident(s) => serialize_ident(s, out),
        Token::Function(s) => {
            serialize_ident(s, out);
            out.push('(');
        }
        Token::AtKeyword(s) => {
            out.push('@');
            serialize_ident(s, out);
        }
        Token::Hash(s, HashKind::Id) => {
            out.push('#');
            serialize_ident(s, out);
        }
        Token::Hash(s, HashKind::Unrestricted) => {
            out.push('#');
            serialize_name(s, out);
        }
        Token::String(s) => serialize_string(s, out),
        // A quote followed by a newline: the newline ends the string.
        Token::BadString => out.push_str("\"\n"),
        Token::Url(s) => {
            out.push_str("url(");
            serialize_url_value(s, out);
            out.push(')');
        }
        // `(` is invalid in an unquoted url, which makes this a bad url.
        Token::BadUrl => out.push_str("url(()"),
        // §9: a `\` delim is followed by a newline.
        Token::Delim('\\') => out.push_str("\\\n"),
        Token::Delim(c) => out.push(*c),
        Token::Number(n) => serialize_numeric(n, out),
        Token::Percentage(n) => {
            serialize_numeric(n, out);
            out.push('%');
        }
        Token::Dimension(n, unit) => {
            serialize_numeric(n, out);
            serialize_unit(unit, out);
        }
        Token::UnicodeRange(start, end) => {
            if start == end {
                let _ = write!(out, "U+{start:X}");
            } else {
                let _ = write!(out, "U+{start:X}-{end:X}");
            }
        }
        Token::Whitespace => out.push(' '),
        Token::Cdo => out.push_str("<!--"),
        Token::Cdc => out.push_str("-->"),
        Token::Colon => out.push(':'),
        Token::Semicolon => out.push(';'),
        Token::Comma => out.push(','),
        Token::OpenSquare => out.push('['),
        Token::CloseSquare => out.push(']'),
        Token::OpenParen => out.push('('),
        Token::CloseParen => out.push(')'),
        Token::OpenCurly => out.push('{'),
        Token::CloseCurly => out.push('}'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::tokenize;

    fn collapse(v: Vec<Token>) -> Vec<Token> {
        let mut out: Vec<Token> = Vec::new();
        for t in v {
            if t.is_whitespace() && out.last().is_some_and(Token::is_whitespace) {
                continue;
            }
            out.push(t);
        }
        out
    }

    /// tokenize(serialize(tokenize(s))) == tokenize(s), modulo merged
    /// whitespace.
    fn round_trip(s: &str) {
        let first = collapse(tokenize(s));
        let text = serialize_tokens(&first);
        let second = collapse(tokenize(&text));
        assert_eq!(first, second, "input {s:?} serialized as {text:?}");
    }

    #[test]
    fn round_trips() {
        for s in [
            "a/**/b",
            "a/**/(",
            "1/**/2",
            "1/**/%",
            "-/**/1",
            "#a/**/b",
            "@a/**/-",
            "./**/5",
            "+/**/5",
            "//**/*",
            "<!/**/-->",
            "--/**/>",
            "<!/**/--",
            "url(a\\)b) url(a\\ b) url(\\\"x)",
            "url(()",
            "\"a\nb",
            "\\\nfoo",
            "1\\65 3 1\\65-3 1e3 1.0 -0 +0 +.5",
            "#123 #-1 #\\31 23 #a\\ b",
            "\\31 a -\\31 a \\- \\-- --",
            "\u{a0}x \\a0 x \\e000",
            "'\\0' \"\\7f\" '\\\\'",
            "a(b(c[d{e}]))",
        ] {
            round_trip(s);
        }
    }

    #[test]
    fn comment_between_idents() {
        let t = tokenize("a/**/b");
        assert_eq!(serialize_tokens(&t), "a/**/b");
    }

    #[test]
    fn deep_nesting_serializes_iteratively() {
        let mut v = ComponentValue::Token(Token::Whitespace);
        for _ in 0..100_000 {
            v = ComponentValue::Block {
                kind: BlockKind::Paren,
                contents: vec![v],
            };
        }
        let s = serialize_component_values(std::slice::from_ref(&v));
        assert_eq!(s.len(), 200_001);
        // The derived drop is recursive (parser output is depth-bounded);
        // take this artificial tree apart iteratively.
        let mut stack = vec![v];
        while let Some(v) = stack.pop() {
            if let ComponentValue::Block { contents, .. } = v {
                stack.extend(contents);
            }
        }
    }
}
