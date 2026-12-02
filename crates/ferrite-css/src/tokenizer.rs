//! The CSS tokenizer: CSS Syntax 3 §3.3 ("Preprocessing the input stream",
//! *filter code points*) and §4 ("Tokenization").
//!
//! <https://drafts.csswg.org/css-syntax-3/#tokenization>
//!
//! The tokenizer works on the UTF-8 bytes of an already-filtered `&str` and
//! only allocates for the string-valued tokens (idents, functions,
//! at-keywords, hashes, strings, urls and dimension units, as `Arc<str>`).
//! Values without escapes are copied straight from the source slice.
//!
//! Entry points:
//! - [`tokenize`]: filter + tokenize a whole string into [`Token`]s.
//! - [`Tokenizer`]: the on-demand tokenizer over filtered input (see
//!   [`filter_code_points`]), with source positions.
//! - [`TokenStream`]: tokens plus byte offsets, 1-based line numbers and a
//!   bracket-matching table; this is what the parser consumes.
//!
//! The tokenizer never fails and never panics: every input produces a token
//! sequence (parse errors are not reported; they are not normative).

use std::borrow::Cow;
use std::sync::Arc;

use crate::syntax::{HashKind, Numeric, Token};

/// "Filter code points" (CSS Syntax 3 §3.3): CR, FF and CR LF become LF;
/// NUL becomes U+FFFD. (Surrogates cannot occur in a Rust `&str`; decoders
/// already replace them.) Borrows the input when nothing needs replacing.
pub fn filter_code_points(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    if !bytes.iter().any(|&b| b == b'\r' || b == b'\x0C' || b == 0) {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len() + 16);
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(b' ');
        match b {
            b'\r' | b'\x0C' | 0 => {
                out.push_str(input.get(last..i).unwrap_or_default());
                if b == 0 {
                    out.push('\u{FFFD}');
                } else {
                    out.push('\n');
                }
                if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                last = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push_str(input.get(last..).unwrap_or_default());
    Cow::Owned(out)
}

/// Filter and tokenize `css` (CSS Syntax 3 §4 "tokenize"), returning every
/// token up to (not including) the EOF token.
pub fn tokenize(css: &str) -> Vec<Token> {
    let filtered = filter_code_points(css);
    let mut tokenizer = Tokenizer::new(&filtered);
    let mut out = Vec::with_capacity(filtered.len() / 4 + 1);
    while let Some(t) = tokenizer.next_token() {
        out.push(t);
    }
    out
}

/// A token stream (CSS Syntax 3 §5.3 "token stream"), fully tokenized up
/// front, with the source positions the parser needs.
#[derive(Clone, Debug, Default)]
pub struct TokenStream {
    /// The tokens, without the conceptual EOF token.
    pub tokens: Vec<Token>,
    /// Byte offset into the filtered source of each token's first code
    /// point, plus one trailing entry: the source length (the EOF token).
    pub offsets: Vec<u32>,
    /// 1-based line of each token's first code point, plus one trailing
    /// entry for EOF.
    pub lines: Vec<u32>,
    /// For each `(`, `[`, `{` and function token: the index of the token
    /// that closes it per "consume a simple block"/"consume a function"
    /// (§5.4.8, §5.4.9), or `tokens.len()` when EOF closes it. `u32::MAX`
    /// for every other token.
    pub matching: Vec<u32>,
}

/// Saturating `usize` → `u32` (sources over 4 GiB cannot occur in practice).
fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl TokenStream {
    /// Tokenize already-filtered input (see [`filter_code_points`]).
    pub fn new(filtered: &str, unicode_ranges_allowed: bool) -> Self {
        let mut tokenizer = Tokenizer::new(filtered);
        tokenizer.set_unicode_ranges_allowed(unicode_ranges_allowed);
        let estimate = filtered.len() / 4 + 1;
        let mut tokens = Vec::with_capacity(estimate);
        let mut offsets = Vec::with_capacity(estimate);
        let mut lines = Vec::with_capacity(estimate);
        let bytes = filtered.as_bytes();
        let mut line: u32 = 1;
        let mut counted = 0usize;
        while let Some(t) = tokenizer.next_token() {
            let start = tokenizer.token_start();
            line = line.saturating_add(to_u32(count_newlines(
                bytes.get(counted..start).unwrap_or_default(),
            )));
            counted = start;
            tokens.push(t);
            offsets.push(to_u32(start));
            lines.push(line);
        }
        line = line.saturating_add(to_u32(count_newlines(
            bytes.get(counted..).unwrap_or_default(),
        )));
        offsets.push(to_u32(filtered.len()));
        lines.push(line);
        let matching = compute_matching(&tokens);
        Self {
            tokens,
            offsets,
            lines,
            matching,
        }
    }

    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }
}

fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

/// The closing token kind an opening token waits for, if it opens a block.
fn closer_of(t: &Token) -> Option<u8> {
    match t {
        Token::OpenParen | Token::Function(_) => Some(b')'),
        Token::OpenSquare => Some(b']'),
        Token::OpenCurly => Some(b'}'),
        _ => None,
    }
}

fn close_kind(t: &Token) -> Option<u8> {
    match t {
        Token::CloseParen => Some(b')'),
        Token::CloseSquare => Some(b']'),
        Token::CloseCurly => Some(b'}'),
        _ => None,
    }
}

/// Bracket matching exactly as the component-value algorithms consume
/// tokens: inside a block only its mirror token closes it; other closing
/// tokens are ordinary tokens. Iterative, so any nesting depth is fine.
fn compute_matching(tokens: &[Token]) -> Vec<u32> {
    let mut matching = vec![u32::MAX; tokens.len()];
    let mut stack: Vec<(usize, u8)> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if let Some(c) = closer_of(t) {
            stack.push((i, c));
        } else if let Some(k) = close_kind(t)
            && stack.last().is_some_and(|&(_, c)| c == k)
            && let Some((open, _)) = stack.pop()
            && let Some(slot) = matching.get_mut(open)
        {
            *slot = to_u32(i);
        }
    }
    let end = to_u32(tokens.len());
    for (open, _) in stack {
        if let Some(slot) = matching.get_mut(open) {
            *slot = end;
        }
    }
    matching
}

// --- code point classes (§4.2) ------------------------------------------------

#[inline]
fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

#[inline]
fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

#[inline]
fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// Non-printable code point (§4.2).
#[inline]
fn is_non_printable(b: u8) -> bool {
    matches!(b, 0x00..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F)
}

/// "Non-ASCII ident code point" (§4.2): the ranges allowed in HTML valid
/// custom element names.
pub fn is_non_ascii_ident_code_point(c: char) -> bool {
    matches!(c as u32,
        0xB7
        | 0xC0..=0xD6
        | 0xD8..=0xF6
        | 0xF8..=0x37D
        | 0x37F..=0x1FFF
        | 0x200C
        | 0x200D
        | 0x203F
        | 0x2040
        | 0x2070..=0x218F
        | 0x2C00..=0x2FEF
        | 0x3001..=0xD7FF
        | 0xF900..=0xFDCF
        | 0xFDF0..=0xFFFD
        | 0x10000..)
}

/// "Ident-start code point" (§4.2).
pub fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && is_non_ascii_ident_code_point(c))
}

/// "Ident code point" (§4.2).
pub fn is_ident_code_point(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit() || c == '-'
}

#[inline]
fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Hex digit value (only called on hex digits).
fn hex_value(b: u8) -> u32 {
    match b {
        b'0'..=b'9' => u32::from(b - b'0'),
        b'a'..=b'f' => u32::from(b - b'a' + 10),
        b'A'..=b'F' => u32::from(b - b'A' + 10),
        _ => 0,
    }
}

/// The on-demand tokenizer ("consume a token", §4.3.1).
///
/// The input must already be filtered ([`filter_code_points`]); unfiltered
/// input is still tokenized without panicking, but CR/FF are then not
/// newlines and a NUL byte becomes a `<delim-token>`.
#[derive(Clone, Debug)]
pub struct Tokenizer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    token_start: usize,
    unicode_ranges: bool,
}

impl<'a> Tokenizer<'a> {
    pub fn new(filtered: &'a str) -> Self {
        Self {
            src: filtered,
            bytes: filtered.as_bytes(),
            pos: 0,
            token_start: 0,
            unicode_ranges: false,
        }
    }

    /// The "unicode ranges allowed" flag of "consume a token" (§4.3.1),
    /// used only by "consume the value of a unicode-range descriptor".
    pub fn set_unicode_ranges_allowed(&mut self, allowed: bool) {
        self.unicode_ranges = allowed;
    }

    /// Byte offset of the next code point to consume.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Byte offset where the most recently returned token starts (after
    /// any comments preceding it).
    pub fn token_start(&self) -> usize {
        self.token_start
    }

    /// The byte at `pos + off`, or 0 (never present in filtered input) at
    /// EOF.
    #[inline]
    fn byte(&self, off: usize) -> u8 {
        self.bytes.get(self.pos + off).copied().unwrap_or(0)
    }

    #[inline]
    fn byte_at(&self, i: usize) -> u8 {
        self.bytes.get(i).copied().unwrap_or(0)
    }

    #[inline]
    fn at_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// The code point at byte offset `i` (a char boundary) and its length.
    #[inline]
    fn char_at(&self, i: usize) -> Option<char> {
        self.src.get(i..).and_then(|s| s.chars().next())
    }

    /// Is the code point at byte offset `i` an ident-start code point?
    #[inline]
    fn ident_start_at(&self, i: usize) -> bool {
        let b = self.byte_at(i);
        if b < 0x80 {
            b.is_ascii_alphabetic() || b == b'_'
        } else {
            self.char_at(i).is_some_and(is_ident_start)
        }
    }

    /// Is the code point at byte offset `i` an ident code point?
    #[inline]
    fn ident_cp_at(&self, i: usize) -> bool {
        let b = self.byte_at(i);
        if b < 0x80 {
            is_ascii_ident_byte(b)
        } else {
            self.char_at(i).is_some_and(is_ident_start)
        }
    }

    /// §4.3.8 "check if two code points are a valid escape", for the code
    /// points at byte offsets `i` and `i + 1` (`\` is one byte).
    #[inline]
    fn valid_escape_at(&self, i: usize) -> bool {
        self.byte_at(i) == b'\\' && (i < self.bytes.len()) && self.byte_at(i + 1) != b'\n'
    }

    /// §4.3.9 "check if three code points would start an ident sequence",
    /// starting at byte offset `i`.
    fn would_start_ident_at(&self, i: usize) -> bool {
        match self.byte_at(i) {
            b'-' => {
                let b2 = self.byte_at(i + 1);
                b2 == b'-' || self.ident_start_at(i + 1) || self.valid_escape_at(i + 1)
            }
            b'\\' => self.valid_escape_at(i),
            _ => i < self.bytes.len() && self.ident_start_at(i),
        }
    }

    /// §4.3.10 "check if three code points would start a number".
    fn would_start_number_at(&self, i: usize) -> bool {
        match self.byte_at(i) {
            b'+' | b'-' => {
                let b2 = self.byte_at(i + 1);
                is_digit(b2) || (b2 == b'.' && is_digit(self.byte_at(i + 2)))
            }
            b'.' => is_digit(self.byte_at(i + 1)),
            b => is_digit(b),
        }
    }

    /// §4.3.2 "consume comments".
    fn consume_comments(&mut self) {
        while self.byte(0) == b'/' && self.byte(1) == b'*' {
            let rest = self.src.get(self.pos + 2..).unwrap_or_default();
            match rest.find("*/") {
                Some(end) => self.pos += 2 + end + 2,
                None => self.pos = self.bytes.len(),
            }
        }
    }

    fn consume_whitespace(&mut self) {
        while is_whitespace(self.byte(0)) && !self.at_eof() {
            self.pos += 1;
        }
    }

    /// Advance over one code point and return it.
    fn next_char(&mut self) -> Option<char> {
        let c = self.char_at(self.pos)?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// §4.3.1 "consume a token". Returns `None` for the EOF token.
    pub fn next_token(&mut self) -> Option<Token> {
        self.consume_comments();
        self.token_start = self.pos;
        if self.at_eof() {
            return None;
        }
        let b = self.byte(0);
        let token = match b {
            b' ' | b'\t' | b'\n' => {
                self.consume_whitespace();
                Token::Whitespace
            }
            b'"' | b'\'' => {
                self.pos += 1;
                self.consume_string(b)
            }
            b'#' => {
                self.pos += 1;
                if self.ident_cp_at(self.pos) || self.valid_escape_at(self.pos) {
                    let kind = if self.would_start_ident_at(self.pos) {
                        HashKind::Id
                    } else {
                        HashKind::Unrestricted
                    };
                    Token::Hash(self.consume_ident_sequence(), kind)
                } else {
                    Token::Delim('#')
                }
            }
            b'(' => self.single(Token::OpenParen),
            b')' => self.single(Token::CloseParen),
            b'+' | b'.' => {
                if self.would_start_number_at(self.pos) {
                    self.consume_numeric()
                } else {
                    self.single(Token::Delim(b as char))
                }
            }
            b',' => self.single(Token::Comma),
            b'-' => {
                if self.would_start_number_at(self.pos) {
                    self.consume_numeric()
                } else if self.byte(1) == b'-' && self.byte(2) == b'>' {
                    self.pos += 3;
                    Token::Cdc
                } else if self.would_start_ident_at(self.pos) {
                    self.consume_ident_like()
                } else {
                    self.single(Token::Delim('-'))
                }
            }
            b':' => self.single(Token::Colon),
            b';' => self.single(Token::Semicolon),
            b'<' => {
                if self.byte(1) == b'!' && self.byte(2) == b'-' && self.byte(3) == b'-' {
                    self.pos += 4;
                    Token::Cdo
                } else {
                    self.single(Token::Delim('<'))
                }
            }
            b'@' => {
                self.pos += 1;
                if self.would_start_ident_at(self.pos) {
                    Token::AtKeyword(self.consume_ident_sequence())
                } else {
                    Token::Delim('@')
                }
            }
            b'[' => self.single(Token::OpenSquare),
            b'\\' => {
                if self.valid_escape_at(self.pos) {
                    self.consume_ident_like()
                } else {
                    // Parse error.
                    self.single(Token::Delim('\\'))
                }
            }
            b']' => self.single(Token::CloseSquare),
            b'{' => self.single(Token::OpenCurly),
            b'}' => self.single(Token::CloseCurly),
            b'0'..=b'9' => self.consume_numeric(),
            b'u' | b'U'
                if self.unicode_ranges
                    && self.byte(1) == b'+'
                    && (self.byte(2) == b'?' || is_hex(self.byte(2))) =>
            {
                self.consume_unicode_range()
            }
            _ => {
                if self.ident_start_at(self.pos) {
                    self.consume_ident_like()
                } else {
                    match self.next_char() {
                        Some(c) => Token::Delim(c),
                        None => {
                            // Not on a char boundary (cannot happen); skip a byte.
                            self.pos += 1;
                            Token::Delim('\u{FFFD}')
                        }
                    }
                }
            }
        };
        Some(token)
    }

    #[inline]
    fn single(&mut self, t: Token) -> Token {
        self.pos += 1;
        t
    }

    /// §4.3.7 "consume an escaped code point" (the `\` is already consumed
    /// and the escape is known to be valid).
    fn consume_escape(&mut self) -> char {
        if self.at_eof() {
            return '\u{FFFD}';
        }
        let b = self.byte(0);
        if is_hex(b) {
            let mut value: u32 = 0;
            let mut n = 0;
            while n < 6 && is_hex(self.byte(0)) && !self.at_eof() {
                value = value * 16 + hex_value(self.byte(0));
                self.pos += 1;
                n += 1;
            }
            if is_whitespace(self.byte(0)) && !self.at_eof() {
                self.pos += 1;
            }
            if value == 0 || value > 0x10FFFF || (0xD800..=0xDFFF).contains(&value) {
                return '\u{FFFD}';
            }
            return char::from_u32(value).unwrap_or('\u{FFFD}');
        }
        self.next_char().unwrap_or('\u{FFFD}')
    }

    /// §4.3.11 "consume an ident sequence".
    fn consume_ident_sequence(&mut self) -> Arc<str> {
        let start = self.pos;
        // Fast path: plain ident code points, sliced from the source.
        loop {
            let b = self.byte(0);
            if b < 0x80 {
                if is_ascii_ident_byte(b) && !self.at_eof() {
                    self.pos += 1;
                    continue;
                }
                break;
            }
            match self.char_at(self.pos) {
                Some(c) if is_ident_start(c) => self.pos += c.len_utf8(),
                _ => break,
            }
        }
        if !self.valid_escape_at(self.pos) {
            return Arc::from(self.src.get(start..self.pos).unwrap_or_default());
        }
        let mut s = String::from(self.src.get(start..self.pos).unwrap_or_default());
        loop {
            let b = self.byte(0);
            if b < 0x80 {
                if is_ascii_ident_byte(b) && !self.at_eof() {
                    s.push(b as char);
                    self.pos += 1;
                } else if self.valid_escape_at(self.pos) {
                    self.pos += 1;
                    s.push(self.consume_escape());
                } else {
                    break;
                }
            } else {
                match self.char_at(self.pos) {
                    Some(c) if is_ident_start(c) => {
                        s.push(c);
                        self.pos += c.len_utf8();
                    }
                    _ => break,
                }
            }
        }
        Arc::from(s)
    }

    /// §4.3.12 "consume a number": (value, is_integer, has_sign).
    fn consume_number(&mut self) -> Numeric {
        let start = self.pos;
        let mut is_integer = true;
        let has_sign = matches!(self.byte(0), b'+' | b'-');
        if has_sign {
            self.pos += 1;
        }
        while is_digit(self.byte(0)) {
            self.pos += 1;
        }
        if self.byte(0) == b'.' && is_digit(self.byte(1)) {
            self.pos += 1;
            while is_digit(self.byte(0)) {
                self.pos += 1;
            }
            is_integer = false;
        }
        if matches!(self.byte(0), b'e' | b'E') {
            let b1 = self.byte(1);
            let digit_at = if matches!(b1, b'+' | b'-') { 2 } else { 1 };
            if is_digit(self.byte(digit_at)) {
                self.pos += digit_at;
                while is_digit(self.byte(0)) {
                    self.pos += 1;
                }
                is_integer = false;
            }
        }
        let repr = self.src.get(start..self.pos).unwrap_or_default();
        Numeric {
            value: parse_number_repr(repr),
            is_integer,
            has_sign,
        }
    }

    /// §4.3.3 "consume a numeric token".
    fn consume_numeric(&mut self) -> Token {
        let number = self.consume_number();
        if self.would_start_ident_at(self.pos) {
            let unit = self.consume_ident_sequence();
            Token::Dimension(number, unit)
        } else if self.byte(0) == b'%' {
            self.pos += 1;
            Token::Percentage(number)
        } else {
            Token::Number(number)
        }
    }

    /// §4.3.4 "consume an ident-like token".
    fn consume_ident_like(&mut self) -> Token {
        let name = self.consume_ident_sequence();
        if self.byte(0) == b'(' {
            self.pos += 1;
            if name.eq_ignore_ascii_case("url") {
                while is_whitespace(self.byte(0)) && is_whitespace(self.byte(1)) {
                    self.pos += 1;
                }
                let b0 = self.byte(0);
                let quoted = b0 == b'"'
                    || b0 == b'\''
                    || (is_whitespace(b0) && matches!(self.byte(1), b'"' | b'\''));
                if quoted {
                    return Token::Function(name);
                }
                return self.consume_url();
            }
            return Token::Function(name);
        }
        Token::Ident(name)
    }

    /// §4.3.5 "consume a string token" (the opening quote is consumed).
    fn consume_string(&mut self, quote: u8) -> Token {
        let start = self.pos;
        // Fast path: no escapes.
        loop {
            if self.at_eof() {
                return Token::String(Arc::from(self.src.get(start..).unwrap_or_default()));
            }
            let b = self.byte(0);
            if b == quote {
                let s = Arc::from(self.src.get(start..self.pos).unwrap_or_default());
                self.pos += 1;
                return Token::String(s);
            }
            if b == b'\n' {
                return Token::BadString;
            }
            if b == b'\\' {
                break;
            }
            self.pos += 1;
        }
        let mut s = String::from(self.src.get(start..self.pos).unwrap_or_default());
        loop {
            if self.at_eof() {
                return Token::String(Arc::from(s));
            }
            let b = self.byte(0);
            if b == quote {
                self.pos += 1;
                return Token::String(Arc::from(s));
            }
            match b {
                b'\n' => return Token::BadString,
                b'\\' => {
                    self.pos += 1;
                    if self.at_eof() {
                        // Do nothing.
                    } else if self.byte(0) == b'\n' {
                        self.pos += 1;
                    } else {
                        s.push(self.consume_escape());
                    }
                }
                _ => {
                    // Copy a run of ordinary bytes at once.
                    let run_start = self.pos;
                    while !self.at_eof() {
                        let c = self.byte(0);
                        if c == quote || c == b'\n' || c == b'\\' {
                            break;
                        }
                        self.pos += 1;
                    }
                    s.push_str(self.src.get(run_start..self.pos).unwrap_or_default());
                }
            }
        }
    }

    /// §4.3.6 "consume a url token" (`url(` and up to one whitespace run
    /// are handled by the caller).
    fn consume_url(&mut self) -> Token {
        self.consume_whitespace();
        let start = self.pos;
        let mut owned: Option<String> = None;
        loop {
            if self.at_eof() {
                return Token::Url(self.url_value(start, owned));
            }
            let b = self.byte(0);
            match b {
                b')' => {
                    let v = self.url_value(start, owned);
                    self.pos += 1;
                    return Token::Url(v);
                }
                b' ' | b'\t' | b'\n' => {
                    let v = self.url_value(start, owned);
                    self.consume_whitespace();
                    if self.at_eof() {
                        return Token::Url(v);
                    }
                    if self.byte(0) == b')' {
                        self.pos += 1;
                        return Token::Url(v);
                    }
                    self.consume_bad_url_remnants();
                    return Token::BadUrl;
                }
                b'"' | b'\'' | b'(' => {
                    self.consume_bad_url_remnants();
                    return Token::BadUrl;
                }
                b if is_non_printable(b) => {
                    self.consume_bad_url_remnants();
                    return Token::BadUrl;
                }
                b'\\' => {
                    if self.valid_escape_at(self.pos) {
                        let s = owned.get_or_insert_with(|| {
                            String::from(self.src.get(start..self.pos).unwrap_or_default())
                        });
                        self.pos += 1;
                        let c = self.consume_escape();
                        s.push(c);
                    } else {
                        self.consume_bad_url_remnants();
                        return Token::BadUrl;
                    }
                }
                _ => {
                    let c = self.char_at(self.pos).unwrap_or('\u{FFFD}');
                    if let Some(s) = owned.as_mut() {
                        s.push(c);
                    }
                    self.pos += c.len_utf8().max(1);
                }
            }
        }
    }

    fn url_value(&self, start: usize, owned: Option<String>) -> Arc<str> {
        match owned {
            Some(s) => Arc::from(s),
            None => Arc::from(self.src.get(start..self.pos).unwrap_or_default()),
        }
    }

    /// §4.3.14 "consume the remnants of a bad url".
    fn consume_bad_url_remnants(&mut self) {
        loop {
            if self.at_eof() {
                return;
            }
            let b = self.byte(0);
            if b == b')' {
                self.pos += 1;
                return;
            }
            if self.valid_escape_at(self.pos) {
                self.pos += 1;
                self.consume_escape();
            } else {
                match self.char_at(self.pos) {
                    Some(c) => self.pos += c.len_utf8(),
                    None => self.pos += 1,
                }
            }
        }
    }

    /// §4.3.13 "consume a unicode-range token" (the stream is known to
    /// start a unicode-range).
    fn consume_unicode_range(&mut self) -> Token {
        self.pos += 2;
        let mut digits = 0;
        let mut start: u32 = 0;
        while digits < 6 && is_hex(self.byte(0)) && !self.at_eof() {
            start = start * 16 + hex_value(self.byte(0));
            self.pos += 1;
            digits += 1;
        }
        let mut questions = 0;
        while digits + questions < 6 && self.byte(0) == b'?' {
            self.pos += 1;
            questions += 1;
        }
        if questions > 0 {
            let shift = 4 * questions;
            let low = start << shift;
            let high = low | ((1u32 << shift) - 1);
            return Token::UnicodeRange(low, high);
        }
        if self.byte(0) == b'-' && is_hex(self.byte(1)) {
            self.pos += 1;
            let mut end: u32 = 0;
            let mut n = 0;
            while n < 6 && is_hex(self.byte(0)) && !self.at_eof() {
                end = end * 16 + hex_value(self.byte(0));
                self.pos += 1;
                n += 1;
            }
            return Token::UnicodeRange(start, end);
        }
        Token::UnicodeRange(start, start)
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        self.next_token()
    }
}

/// Interpret the representation of a number (§4.3.12 steps 9-10). Values
/// beyond the `f64` range are clamped to the largest finite value (CSS
/// Values 4 §5.1: out-of-range values are clamped), so tokens never carry
/// infinities or NaN.
fn parse_number_repr(repr: &str) -> f64 {
    let v: f64 = repr.parse().unwrap_or(0.0);
    if v.is_nan() {
        0.0
    } else {
        v.clamp(f64::MIN, f64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Token> {
        tokenize(s)
    }

    fn ident(s: &str) -> Token {
        Token::Ident(Arc::from(s))
    }

    #[test]
    fn filter() {
        assert_eq!(
            filter_code_points("a\r\nb\rc\x0Cd\0e"),
            "a\nb\nc\nd\u{FFFD}e"
        );
        assert!(matches!(filter_code_points("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn basic_tokens() {
        assert_eq!(
            toks("a{b:c}"),
            vec![
                ident("a"),
                Token::OpenCurly,
                ident("b"),
                Token::Colon,
                ident("c"),
                Token::CloseCurly
            ]
        );
        assert_eq!(toks("/* x */"), vec![]);
        assert_eq!(
            toks("<!-- -->"),
            vec![Token::Cdo, Token::Whitespace, Token::Cdc]
        );
    }

    #[test]
    fn numbers() {
        let n = |value, is_integer, has_sign| Numeric {
            value,
            is_integer,
            has_sign,
        };
        assert_eq!(toks("12"), vec![Token::Number(n(12.0, true, false))]);
        assert_eq!(toks("+.5"), vec![Token::Number(n(0.5, false, true))]);
        assert_eq!(toks("1e3"), vec![Token::Number(n(1000.0, false, false))]);
        assert_eq!(
            toks("10px"),
            vec![Token::Dimension(n(10.0, true, false), Arc::from("px"))]
        );
        assert_eq!(toks("50%"), vec![Token::Percentage(n(50.0, true, false))]);
        assert_eq!(
            toks("1e999999"),
            vec![Token::Number(n(f64::MAX, false, false))]
        );
    }

    #[test]
    fn urls_and_strings() {
        assert_eq!(toks("url(a.png)"), vec![Token::Url(Arc::from("a.png"))]);
        assert_eq!(
            toks("url( 'a' )"),
            vec![
                Token::Function(Arc::from("url")),
                Token::Whitespace,
                Token::String(Arc::from("a")),
                Token::Whitespace,
                Token::CloseParen
            ]
        );
        assert_eq!(toks("url(a b)"), vec![Token::BadUrl]);
        assert_eq!(toks("'a\\62 c'"), vec![Token::String(Arc::from("abc"))]);
        assert_eq!(toks("'a\nb'")[0], Token::BadString);
    }

    #[test]
    fn unicode_range_mode() {
        let ts = TokenStream::new("U+0-7F, u+4??", true);
        assert_eq!(
            ts.tokens,
            vec![
                Token::UnicodeRange(0, 0x7F),
                Token::Comma,
                Token::Whitespace,
                Token::UnicodeRange(0x400, 0x4FF)
            ]
        );
        // Not in normal mode.
        assert!(matches!(toks("U+0-7F")[0], Token::Ident(_)));
    }

    #[test]
    fn lines_and_offsets() {
        let ts = TokenStream::new("a\n/* x\n */b\n\nc", false);
        assert_eq!(ts.lines, vec![1, 1, 3, 3, 5, 5]);
        assert_eq!(ts.offsets.last().copied(), Some(14));
    }

    #[test]
    fn matching_table() {
        let ts = TokenStream::new("f( [ ) ] ) {", false);
        // f( → closed by the last `)` (index 8); `[` by `]`; `{` by EOF.
        assert_eq!(ts.matching[0], 8);
        assert_eq!(ts.matching[2], 6);
        assert_eq!(ts.matching[10], ts.tokens.len() as u32);
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        for s in [
            "\\",
            "#\\",
            "@\\",
            "url(\\",
            "'\\",
            "u+",
            "1e",
            "1e+",
            "-",
            "--",
            "-\\",
            ".",
            "\u{10FFFF}",
            "\u{FFFD}\u{0080}",
            "url(\u{1F600}",
            "#\u{1F600}",
        ] {
            let _ = toks(s);
            let _ = TokenStream::new(s, true);
        }
        let deep = "(".repeat(100_000);
        assert_eq!(toks(&deep).len(), 100_000);
    }
}
