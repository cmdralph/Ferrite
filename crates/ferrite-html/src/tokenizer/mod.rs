//! HTML tokenizer (WHATWG HTML §13.2.5).
//!
//! CONTRACT (other modules depend on exactly this API):
//! - `Tokenizer::new()`; input arrives via `feed(&str)` in arbitrary chunks
//!   (chunk boundaries may fall anywhere, including inside a character
//!   reference or a CRLF pair); `end()` marks end of input.
//! - `next_token()` returns exactly one token, or `None` when it needs more
//!   input (only possible before `end()`); after `end()` it eventually
//!   returns `Some(Token::Eof)` and then keeps returning `Some(Token::Eof)`.
//! - After returning a `StartTag`, the tokenizer must not consume more input
//!   until the next call, so the tree builder can switch state in between.
//! - `set_state` / `set_last_start_tag` / `set_cdata_allowed` are called by
//!   the tree builder between tokens.
//! - `insert_input(&str)` inserts text at the current position (for
//!   `document.write`, Milestone 4).
//!
//! THIS FILE IS A PLACEHOLDER replaced by the real state machine.

mod token;

pub use token::{Doctype, ParseError, Tag, TagAttribute, Token};

/// Tokenizer states the tree builder may switch to (§13.2.5.1–§13.2.5.80
/// names; only the externally-settable ones are listed here, the real
/// tokenizer has its full internal state enum).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
    CdataSection,
}

#[derive(Default)]
pub struct Tokenizer {
    buf: String,
    ended: bool,
    eof_sent: bool,
    errors: Vec<ParseError>,
}

impl Tokenizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, input: &str) {
        self.buf.push_str(input);
    }

    pub fn insert_input(&mut self, input: &str) {
        self.buf.insert_str(0, input);
    }

    pub fn end(&mut self) {
        self.ended = true;
    }

    pub fn set_state(&mut self, _state: State) {}

    pub fn set_last_start_tag(&mut self, _name: Option<ferrite_dom::Atom>) {}

    /// Whether `<![CDATA[` starts a CDATA section: true iff there is an
    /// adjusted current node and it is not an element in the HTML namespace.
    pub fn set_cdata_allowed(&mut self, _allowed: bool) {}

    pub fn next_token(&mut self) -> Option<Token> {
        if !self.buf.is_empty() {
            return Some(Token::Characters(std::mem::take(&mut self.buf)));
        }
        if self.ended {
            self.eof_sent = true;
            return Some(Token::Eof);
        }
        None
    }

    pub fn take_errors(&mut self) -> Vec<ParseError> {
        std::mem::take(&mut self.errors)
    }

    /// Current 1-based (line, column) of the input position.
    pub fn position(&self) -> (u32, u32) {
        (1, 1)
    }
}
