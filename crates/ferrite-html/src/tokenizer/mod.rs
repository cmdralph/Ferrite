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
//! - The current Living Standard also tokenizes processing instructions
//!   (`<?target data?>`, §13.2.5.72–§13.2.5.76): they arrive as
//!   [`Token::ProcessingInstruction`], which the tree builder inserts like a
//!   comment (as a `ProcessingInstruction` node).
//!
//! # Implementation notes
//!
//! - **Input stream** (`input.rs`): newline normalization (§13.2.3.5) is done
//!   as chunks arrive, carrying a trailing CR across `feed` calls. Each
//!   character's preprocessing error (`control-character-in-input-stream`,
//!   `noncharacter-in-input-stream`) is reported the first time a state looks
//!   at it, so it precedes any state error for the same character.
//! - **State machine** (`machine.rs`): all 84 states of the current Living
//!   Standard (§13.2.5.1–§13.2.5.84, which now include the processing
//!   instruction states §13.2.5.72–§13.2.5.76). Every state can suspend when
//!   the buffered input runs out before `end()`; lookahead (markup
//!   declarations, `PUBLIC`/`SYSTEM`, named character references) never
//!   consumes input it cannot yet decide on.
//! - **Emission**: adjacent character tokens are coalesced into one
//!   [`Token::Characters`]. The machine stops stepping as soon as any other
//!   token is queued, so no input is consumed past a tag until the caller
//!   asks for the next token.
//! - **Errors** carry the spec error code and the 1-based line/column of the
//!   character being processed when the error was detected (the end-of-file
//!   position for EOF errors), matching the html5lib test suite. Columns
//!   count UTF-16 code units. Error locations are not normative; where the
//!   suite uses a different convention (EOF inside a processing
//!   instruction's data is reported where the PI token was created) we
//!   follow the suite.

/// The string that characters of the current attribute's value go to: the
/// value of the last attribute, or a scratch buffer when the current
/// attribute was dropped as a duplicate. A macro (not a method) so the
/// borrow stays limited to those fields.
macro_rules! attr_value {
    ($t:expr) => {
        match (&$t.attr_dropped, $t.tag_attrs.last_mut()) {
            (false, Some(attr)) => &mut attr.value,
            _ => &mut $t.attr_scratch,
        }
    };
}

mod char_ref;
mod input;
mod machine;
mod named_entities;
mod token;

#[cfg(test)]
mod tests;

use std::collections::{HashSet, VecDeque};

use ferrite_dom::Atom;

use self::input::Input;
use self::machine::{Step, TokState};
pub use token::{Doctype, ParseError, Tag, TagAttribute, Token};

/// Tokenizer states the tree builder may switch to (§13.2.5.1–§13.2.5.84
/// names; only the externally-settable ones are listed here, the tokenizer
/// has its full internal state enum).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
    CdataSection,
}

/// Whether the tag token being built is a start or an end tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagKind {
    Start,
    End,
}

/// Above this many attributes on one tag, duplicate detection switches from
/// a linear scan to a hash set so hostile tags stay linear-time.
const ATTR_SET_THRESHOLD: usize = 16;

/// At most this many parse errors are kept until [`Tokenizer::take_errors`];
/// later ones are dropped. Without a bound, hostile input (a megabyte of
/// U+0000, of duplicate attributes, of control characters…) would cost one
/// recorded error per input byte.
pub const MAX_RECORDED_ERRORS: usize = 1 << 16;

/// The replacement characters of the HTML named character reference
/// `name` (§13.5; without the `&`, including the final `;`, e.g.
/// `"nbsp;"`), by exact match. Added for the XML parser (`ferrite-xml`),
/// which declares these references for documents with an XHTML doctype
/// (HTML "Parsing XML documents").
pub fn named_character_reference(name: &str) -> Option<&'static str> {
    let table: &[(&str, &str)] = &named_entities::NAMED_ENTITIES;
    table
        .binary_search_by(|(n, _)| n.as_bytes().cmp(name.as_bytes()))
        .ok()
        .and_then(|i| table.get(i))
        .map(|(_, v)| *v)
}

/// Record `error` unless [`MAX_RECORDED_ERRORS`] are already pending.
#[inline]
pub(crate) fn record_error(errors: &mut Vec<ParseError>, error: ParseError) {
    if errors.len() < MAX_RECORDED_ERRORS {
        errors.push(error);
    }
}

/// The WHATWG HTML tokenizer. See the module documentation for the contract.
pub struct Tokenizer {
    input: Input,
    state: TokState,
    /// §13.2.5 "return state" used by the character reference states.
    return_state: TokState,
    /// Tokens ready to be handed out, oldest first.
    queue: VecDeque<Token>,
    /// Character tokens emitted but not yet queued (coalescing buffer).
    chars: String,
    errors: Vec<ParseError>,

    // ---- current tag token ----
    tag_kind: TagKind,
    tag_name: String,
    tag_self_closing: bool,
    tag_attrs: Vec<TagAttribute>,
    /// Bytes in `tag_attrs` without the value of the last one, which may grow.
    tag_attrs_bytes: usize,
    /// Name of the attribute currently in the attribute name state.
    attr_name: String,
    /// The current attribute was a duplicate and has been removed from the
    /// token; its value is collected into `attr_scratch` and discarded.
    attr_dropped: bool,
    attr_scratch: String,
    /// Attribute names of the current tag, populated once the tag has more
    /// than [`ATTR_SET_THRESHOLD`] attributes.
    attr_set: HashSet<Atom>,

    // ---- other tokens under construction ----
    comment: String,
    doctype: Doctype,
    pi_target: String,
    pi_data: String,
    /// Where the current processing instruction token was created (the
    /// character that ended its target). EOF inside the PI's data is
    /// reported here, the location convention of the html5lib suite.
    pi_position: (u32, u32),

    /// §13.2.5 "temporary buffer".
    temp: String,
    /// §13.2.5.80 "character reference code".
    char_ref_code: u32,

    last_start_tag: Option<Atom>,
    cdata_allowed: bool,
    eof_emitted: bool,
}

impl Default for Tokenizer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Tokenizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokenizer")
            .field("state", &self.state)
            .field("position", &self.input.position())
            .field("queued", &self.queue.len())
            .field("eof_emitted", &self.eof_emitted)
            .finish_non_exhaustive()
    }
}

impl Tokenizer {
    pub fn new() -> Self {
        Self {
            input: Input::default(),
            state: TokState::Data,
            return_state: TokState::Data,
            queue: VecDeque::new(),
            chars: String::new(),
            errors: Vec::new(),
            tag_kind: TagKind::Start,
            tag_name: String::new(),
            tag_self_closing: false,
            tag_attrs: Vec::new(),
            tag_attrs_bytes: 0,
            attr_name: String::new(),
            attr_dropped: false,
            attr_scratch: String::new(),
            attr_set: HashSet::new(),
            comment: String::new(),
            doctype: Doctype::default(),
            pi_target: String::new(),
            pi_data: String::new(),
            pi_position: (1, 1),
            temp: String::new(),
            char_ref_code: 0,
            last_start_tag: None,
            cdata_allowed: false,
            eof_emitted: false,
        }
    }

    /// Appends a chunk of input. Chunks may split anywhere (inside a CRLF
    /// pair, a character reference, a tag...). Input fed after [`end`] is
    /// ignored.
    ///
    /// [`end`]: Tokenizer::end
    pub fn feed(&mut self, input: &str) {
        self.input.push(input);
    }

    /// Inserts text immediately before the next unconsumed input character
    /// (`document.write`). It is newline-normalized independently of the
    /// surrounding input.
    pub fn insert_input(&mut self, input: &str) {
        self.input.insert(input);
    }

    /// Marks the end of the input stream.
    pub fn end(&mut self) {
        self.input.end();
    }

    /// Switches the tokenizer state (tree construction, §13.2.6).
    pub fn set_state(&mut self, state: State) {
        self.state = match state {
            State::Data => TokState::Data,
            State::Rcdata => TokState::Rcdata,
            State::Rawtext => TokState::Rawtext,
            State::ScriptData => TokState::ScriptData,
            State::Plaintext => TokState::Plaintext,
            State::CdataSection => TokState::CdataSection,
        };
    }

    /// Sets "the tag name of the last start tag to have been emitted from
    /// this tokenizer" (used for the appropriate end tag check; fragment
    /// parsing sets it to the context element). Emitting a start tag updates
    /// it automatically.
    pub fn set_last_start_tag(&mut self, name: Option<Atom>) {
        self.last_start_tag = name;
    }

    /// Whether `<![CDATA[` starts a CDATA section: true iff there is an
    /// adjusted current node and it is not an element in the HTML namespace.
    ///
    /// The flag is only consulted once every token preceding the `<![CDATA[`
    /// has been returned, so the tree builder can keep it current by
    /// updating it after processing each token.
    pub fn set_cdata_allowed(&mut self, allowed: bool) {
        self.cdata_allowed = allowed;
    }

    /// Returns the next token, or `None` if more input is needed first
    /// (never after [`end`]). After `Token::Eof` it keeps returning
    /// `Token::Eof`.
    ///
    /// [`end`]: Tokenizer::end
    pub fn next_token(&mut self) -> Option<Token> {
        loop {
            if let Some(token) = self.queue.pop_front() {
                if token == Token::Eof {
                    self.eof_emitted = true;
                }
                return Some(token);
            }
            if self.eof_emitted {
                return Some(Token::Eof);
            }
            match self.step() {
                Step::Continue => {}
                Step::Suspend => {
                    if self.chars.is_empty() {
                        return None;
                    }
                    return Some(Token::Characters(std::mem::take(&mut self.chars)));
                }
            }
        }
    }

    /// The bytes held for the token that the input so far has begun and not
    /// ended (a comment, a tag…), in constant time. Text is no such token:
    /// [`Tokenizer::next_token`] returns what there is of it.
    pub fn unfinished_bytes(&self) -> usize {
        if matches!(
            self.state,
            TokState::Data
                | TokState::Rcdata
                | TokState::Rawtext
                | TokState::ScriptData
                | TokState::Plaintext
                | TokState::CdataSection
        ) {
            return 0;
        }
        let doctype = &self.doctype;
        [&doctype.name, &doctype.public_id, &doctype.system_id]
            .into_iter()
            .flatten()
            .chain([
                &self.tag_name,
                &self.attr_name,
                &self.attr_scratch,
                &self.comment,
                &self.pi_target,
                &self.pi_data,
                &self.temp,
            ])
            .chain(self.tag_attrs.last().map(|a| &a.value))
            .map(String::len)
            .sum::<usize>()
            .saturating_add(self.tag_attrs_bytes)
    }

    /// Takes the parse errors reported so far, in input order (at most
    /// [`MAX_RECORDED_ERRORS`] since the last call).
    pub fn take_errors(&mut self) -> Vec<ParseError> {
        std::mem::take(&mut self.errors)
    }

    /// Current 1-based (line, column) of the input position (the next
    /// unconsumed character).
    pub fn position(&self) -> (u32, u32) {
        self.input.position()
    }

    // ------------------------------------------------------------------
    // Emission helpers used by the state machine.
    // ------------------------------------------------------------------

    /// Reports a parse error at the character currently being processed.
    fn err(&mut self, code: &'static str) {
        let (line, column) = self.input.current_position();
        record_error(&mut self.errors, ParseError { code, line, column });
    }

    /// Reports a parse error at an explicit (line, column).
    fn err_at(&mut self, code: &'static str, (line, column): (u32, u32)) {
        record_error(&mut self.errors, ParseError { code, line, column });
    }

    /// Reports a parse error at the next unconsumed input character.
    fn err_at_cursor(&mut self, code: &'static str) {
        let (line, column) = self.input.position();
        record_error(&mut self.errors, ParseError { code, line, column });
    }

    fn emit_char(&mut self, c: char) {
        self.chars.push(c);
    }

    fn emit_str(&mut self, s: &str) {
        self.chars.push_str(s);
    }

    /// Queues pending character data as one `Characters` token.
    fn flush_chars(&mut self) {
        if !self.chars.is_empty() {
            self.queue
                .push_back(Token::Characters(std::mem::take(&mut self.chars)));
        }
    }

    fn emit(&mut self, token: Token) {
        self.flush_chars();
        self.queue.push_back(token);
    }

    fn emit_eof(&mut self) {
        self.emit(Token::Eof);
    }

    fn new_tag(&mut self, kind: TagKind) {
        self.tag_kind = kind;
        self.tag_name.clear();
        self.tag_self_closing = false;
        self.tag_attrs.clear();
        self.tag_attrs_bytes = 0;
        self.reset_attr_set();
        self.attr_dropped = false;
    }

    fn emit_tag(&mut self) {
        let tag = Tag {
            name: Atom::from(self.tag_name.as_str()),
            self_closing: self.tag_self_closing,
            attrs: std::mem::take(&mut self.tag_attrs),
        };
        // Nothing of it counts in `unfinished_bytes` any more.
        self.tag_name.clear();
        self.attr_name.clear();
        self.attr_scratch.clear();
        self.tag_attrs_bytes = 0;
        self.reset_attr_set();
        match self.tag_kind {
            TagKind::Start => {
                self.last_start_tag = Some(tag.name.clone());
                self.emit(Token::StartTag(tag));
            }
            TagKind::End => {
                if !tag.attrs.is_empty() {
                    self.err("end-tag-with-attributes");
                }
                if tag.self_closing {
                    self.err("end-tag-with-trailing-solidus");
                }
                self.emit(Token::EndTag(tag));
            }
        }
    }

    /// Empty the duplicate-attribute set, releasing its memory if a huge tag
    /// grew it (a hostile tag with millions of attributes would otherwise
    /// keep that table alive for the rest of the document).
    fn reset_attr_set(&mut self) {
        if self.attr_set.capacity() > 4 * ATTR_SET_THRESHOLD {
            self.attr_set = HashSet::new();
        } else {
            self.attr_set.clear();
        }
    }

    /// §13.2.5 "appropriate end tag token".
    fn is_appropriate_end_tag(&self) -> bool {
        self.tag_kind == TagKind::End
            && self
                .last_start_tag
                .as_ref()
                .is_some_and(|last| last.as_str() == self.tag_name)
    }

    /// "Start a new attribute in the current tag token."
    fn start_attribute(&mut self) {
        self.attr_name.clear();
        self.attr_scratch.clear();
        self.attr_dropped = false;
    }

    /// Runs when the attribute name state is left (§13.2.5.33): a duplicate
    /// name is a `duplicate-attribute` error and the attribute is removed
    /// (its value, still to come, is discarded).
    fn finish_attribute_name(&mut self) {
        let name = Atom::from(self.attr_name.as_str());
        if self.tag_attrs.len() >= ATTR_SET_THRESHOLD && self.attr_set.is_empty() {
            self.attr_set
                .extend(self.tag_attrs.iter().map(|a| a.name.clone()));
        }
        let duplicate = if self.attr_set.is_empty() {
            self.tag_attrs.iter().any(|a| a.name == name)
        } else {
            self.attr_set.contains(&name)
        };
        if duplicate {
            self.err("duplicate-attribute");
            self.attr_dropped = true;
            return;
        }
        if !self.attr_set.is_empty() {
            self.attr_set.insert(name.clone());
        }
        let last_value = self.tag_attrs.last().map_or(0, |a| a.value.len());
        self.tag_attrs_bytes += last_value + self.attr_name.len();
        self.tag_attrs.push(TagAttribute {
            name,
            value: String::new(),
        });
        self.attr_dropped = false;
    }

    /// §13.2.5 "consumed as part of an attribute".
    fn char_ref_in_attribute(&self) -> bool {
        matches!(
            self.return_state,
            TokState::AttributeValueDoubleQuoted
                | TokState::AttributeValueSingleQuoted
                | TokState::AttributeValueUnquoted
        )
    }

    /// §13.2.5 "flush code points consumed as a character reference".
    fn flush_char_ref(&mut self) {
        if self.char_ref_in_attribute() {
            attr_value!(self).push_str(&self.temp);
        } else {
            self.chars.push_str(&self.temp);
        }
        self.temp.clear();
    }

    fn new_doctype(&mut self) {
        self.doctype = Doctype::default();
    }

    fn emit_doctype(&mut self) {
        let doctype = std::mem::take(&mut self.doctype);
        self.emit(Token::Doctype(doctype));
    }

    fn emit_comment(&mut self) {
        let data = std::mem::take(&mut self.comment);
        self.emit(Token::Comment(data));
    }

    /// §13.2.5 "convert the temporary buffer to a comment".
    fn temp_to_comment(&mut self) {
        self.comment.clear();
        self.comment.push('?');
        self.comment.push_str(&self.temp);
    }

    fn emit_processing_instruction(&mut self) {
        let target = std::mem::take(&mut self.pi_target);
        let data = std::mem::take(&mut self.pi_data);
        self.emit(Token::ProcessingInstruction { target, data });
    }
}
