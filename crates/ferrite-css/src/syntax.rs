//! CSS Syntax Level 3 data types: tokens (§4) and component values (§5).
//!
//! The tokenizer and parser that produce these live in `tokenizer` and
//! `parser`; the property code consumes [`ComponentValue`] slices.

use std::sync::Arc;

/// `<hash-token>` type flag (§4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HashKind {
    /// Would start an identifier: valid as an id selector.
    Id,
    Unrestricted,
}

/// A numeric value with its "type flag" (§4.2): integer vs number, plus
/// whether a sign character was present (needed by `An+B` parsing).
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

/// Serialize component values back to CSS text (CSS Syntax 3 §9). Used for
/// custom property values, `var()` substitution, and devtools.
pub fn serialize_component_values(values: &[ComponentValue]) -> String {
    let mut out = String::new();
    for v in values {
        serialize_component_value(v, &mut out);
    }
    out
}

fn serialize_numeric(n: &Numeric, out: &mut String) {
    if n.is_integer && n.value.abs() < 1e15 {
        if n.has_sign && n.value >= 0.0 {
            out.push('+');
        }
        out.push_str(&format!("{}", n.value as i64));
    } else {
        if n.has_sign && n.value >= 0.0 {
            out.push('+');
        }
        out.push_str(&format!("{}", n.value));
    }
}

fn serialize_ident(s: &str, out: &mut String) {
    // Escape enough to round-trip: CSSOM §2.1 "serialize an identifier".
    for (i, c) in s.chars().enumerate() {
        let needs_escape = match c {
            '\0' => {
                out.push('\u{FFFD}');
                continue;
            }
            '\u{1}'..='\u{1F}' | '\u{7F}' => true,
            '0'..='9' => i == 0 || (i == 1 && s.starts_with('-')),
            '-' => i == 0 && s.len() == 1,
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() => false,
            _ => {
                out.push('\\');
                out.push(c);
                continue;
            }
        };
        if needs_escape {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else {
            out.push(c);
        }
    }
}

fn serialize_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\u{1}'..='\u{1F}' | '\u{7F}' => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn serialize_component_value(v: &ComponentValue, out: &mut String) {
    match v {
        ComponentValue::Token(t) => serialize_token(t, out),
        ComponentValue::Function { name, args } => {
            serialize_ident(name, out);
            out.push('(');
            for a in args {
                serialize_component_value(a, out);
            }
            out.push(')');
        }
        ComponentValue::Block { kind, contents } => {
            let (open, close) = match kind {
                BlockKind::Square => ('[', ']'),
                BlockKind::Paren => ('(', ')'),
                BlockKind::Curly => ('{', '}'),
            };
            out.push(open);
            for c in contents {
                serialize_component_value(c, out);
            }
            out.push(close);
        }
    }
}

/// Serialize a single token.
pub fn serialize_token(t: &Token, out: &mut String) {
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
        Token::Hash(s, _) => {
            out.push('#');
            serialize_ident(s, out);
        }
        Token::String(s) => serialize_string(s, out),
        Token::BadString => out.push_str("\"\n"),
        Token::Url(s) => {
            out.push_str("url(");
            serialize_string(s, out);
            out.push(')');
        }
        Token::BadUrl => out.push_str("url(\u{FFFD})"),
        Token::Delim(c) => out.push(*c),
        Token::Number(n) => serialize_numeric(n, out),
        Token::Percentage(n) => {
            serialize_numeric(n, out);
            out.push('%');
        }
        Token::Dimension(n, unit) => {
            serialize_numeric(n, out);
            serialize_ident(unit, out);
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
