//! The tokenizer state machine: WHATWG HTML §13.2.5.1–§13.2.5.84.
//!
//! Each call to [`Tokenizer::step`] runs one state for (at most) one input
//! character, or one fast-path run of ordinary characters, and returns
//! [`Step::Suspend`] when the state cannot proceed until more input arrives.
//! "Reconsume in X" is implemented as switching to X without consuming.

use super::char_ref::{self, NamedMatch};
use super::input::{Lookahead, Peek};
use super::{TagKind, Tokenizer};

/// Every tokenizer state of §13.2.5, named after its section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokState {
    Data,                                     // §13.2.5.1
    Rcdata,                                   // §13.2.5.2
    Rawtext,                                  // §13.2.5.3
    ScriptData,                               // §13.2.5.4
    Plaintext,                                // §13.2.5.5
    TagOpen,                                  // §13.2.5.6
    EndTagOpen,                               // §13.2.5.7
    TagName,                                  // §13.2.5.8
    RcdataLessThanSign,                       // §13.2.5.9
    RcdataEndTagOpen,                         // §13.2.5.10
    RcdataEndTagName,                         // §13.2.5.11
    RawtextLessThanSign,                      // §13.2.5.12
    RawtextEndTagOpen,                        // §13.2.5.13
    RawtextEndTagName,                        // §13.2.5.14
    ScriptDataLessThanSign,                   // §13.2.5.15
    ScriptDataEndTagOpen,                     // §13.2.5.16
    ScriptDataEndTagName,                     // §13.2.5.17
    ScriptDataEscapeStart,                    // §13.2.5.18
    ScriptDataEscapeStartDash,                // §13.2.5.19
    ScriptDataEscaped,                        // §13.2.5.20
    ScriptDataEscapedDash,                    // §13.2.5.21
    ScriptDataEscapedDashDash,                // §13.2.5.22
    ScriptDataEscapedLessThanSign,            // §13.2.5.23
    ScriptDataEscapedEndTagOpen,              // §13.2.5.24
    ScriptDataEscapedEndTagName,              // §13.2.5.25
    ScriptDataDoubleEscapeStart,              // §13.2.5.26
    ScriptDataDoubleEscaped,                  // §13.2.5.27
    ScriptDataDoubleEscapedDash,              // §13.2.5.28
    ScriptDataDoubleEscapedDashDash,          // §13.2.5.29
    ScriptDataDoubleEscapedLessThanSign,      // §13.2.5.30
    ScriptDataDoubleEscapeEnd,                // §13.2.5.31
    BeforeAttributeName,                      // §13.2.5.32
    AttributeName,                            // §13.2.5.33
    AfterAttributeName,                       // §13.2.5.34
    BeforeAttributeValue,                     // §13.2.5.35
    AttributeValueDoubleQuoted,               // §13.2.5.36
    AttributeValueSingleQuoted,               // §13.2.5.37
    AttributeValueUnquoted,                   // §13.2.5.38
    AfterAttributeValueQuoted,                // §13.2.5.39
    SelfClosingStartTag,                      // §13.2.5.40
    BogusComment,                             // §13.2.5.41
    MarkupDeclarationOpen,                    // §13.2.5.42
    CommentStart,                             // §13.2.5.43
    CommentStartDash,                         // §13.2.5.44
    Comment,                                  // §13.2.5.45
    CommentLessThanSign,                      // §13.2.5.46
    CommentLessThanSignBang,                  // §13.2.5.47
    CommentLessThanSignBangDash,              // §13.2.5.48
    CommentLessThanSignBangDashDash,          // §13.2.5.49
    CommentEndDash,                           // §13.2.5.50
    CommentEnd,                               // §13.2.5.51
    CommentEndBang,                           // §13.2.5.52
    Doctype,                                  // §13.2.5.53
    BeforeDoctypeName,                        // §13.2.5.54
    DoctypeName,                              // §13.2.5.55
    AfterDoctypeName,                         // §13.2.5.56
    AfterDoctypePublicKeyword,                // §13.2.5.57
    BeforeDoctypePublicIdentifier,            // §13.2.5.58
    DoctypePublicIdentifierDoubleQuoted,      // §13.2.5.59
    DoctypePublicIdentifierSingleQuoted,      // §13.2.5.60
    AfterDoctypePublicIdentifier,             // §13.2.5.61
    BetweenDoctypePublicAndSystemIdentifiers, // §13.2.5.62
    AfterDoctypeSystemKeyword,                // §13.2.5.63
    BeforeDoctypeSystemIdentifier,            // §13.2.5.64
    DoctypeSystemIdentifierDoubleQuoted,      // §13.2.5.65
    DoctypeSystemIdentifierSingleQuoted,      // §13.2.5.66
    AfterDoctypeSystemIdentifier,             // §13.2.5.67
    BogusDoctype,                             // §13.2.5.68
    CdataSection,                             // §13.2.5.69
    CdataSectionBracket,                      // §13.2.5.70
    CdataSectionEnd,                          // §13.2.5.71
    ProcessingInstructionOpen,                // §13.2.5.72
    ProcessingInstructionTarget,              // §13.2.5.73
    AfterProcessingInstructionTarget,         // §13.2.5.74
    ProcessingInstructionData,                // §13.2.5.75
    ProcessingInstructionQuestionable,        // §13.2.5.76
    CharacterReference,                       // §13.2.5.77
    NamedCharacterReference,                  // §13.2.5.78
    AmbiguousAmpersand,                       // §13.2.5.79
    NumericCharacterReference,                // §13.2.5.80
    HexadecimalCharacterReferenceStart,       // §13.2.5.81
    HexadecimalCharacterReference,            // §13.2.5.82
    DecimalCharacterReference,                // §13.2.5.83
    NumericCharacterReferenceEnd,             // §13.2.5.84
}

/// Outcome of one state machine step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Progress was made (input consumed, state switched or token emitted).
    Continue,
    /// The buffered input is exhausted; nothing was consumed.
    Suspend,
}

const REPLACEMENT: char = '\u{FFFD}';

const UNEXPECTED_NULL_CHARACTER: &str = "unexpected-null-character";
const EOF_IN_TAG: &str = "eof-in-tag";
const EOF_IN_COMMENT: &str = "eof-in-comment";
const EOF_IN_DOCTYPE: &str = "eof-in-doctype";
const EOF_IN_SCRIPT: &str = "eof-in-script-html-comment-like-text";
const EOF_IN_PI: &str = "eof-in-processing-instruction";
const EOF_BEFORE_TAG_NAME: &str = "eof-before-tag-name";
const INVALID_FIRST_CHARACTER_OF_TAG_NAME: &str = "invalid-first-character-of-tag-name";
const ABRUPT_CLOSING_OF_EMPTY_COMMENT: &str = "abrupt-closing-of-empty-comment";
const MISSING_SEMICOLON: &str = "missing-semicolon-after-character-reference";
const ABSENCE_OF_DIGITS: &str = "absence-of-digits-in-numeric-character-reference";
const MISSING_QUOTE_BEFORE_PUBLIC: &str = "missing-quote-before-doctype-public-identifier";
const MISSING_QUOTE_BEFORE_SYSTEM: &str = "missing-quote-before-doctype-system-identifier";
const MISSING_DOCTYPE_PUBLIC_IDENTIFIER: &str = "missing-doctype-public-identifier";
const MISSING_DOCTYPE_SYSTEM_IDENTIFIER: &str = "missing-doctype-system-identifier";

/// Consumes nothing; yields the next input character (`None` at EOF), or
/// returns [`Step::Suspend`] from the enclosing state if more input is
/// needed.
macro_rules! next_char {
    ($t:ident) => {
        match $t.input.peek(&mut $t.errors) {
            Peek::Char(c) => Some(c),
            Peek::Eof => None,
            Peek::NeedMore => return Step::Suspend,
        }
    };
}

/// Tab, LF, FF and space: the whitespace the tokenizer states switch on.
#[inline]
fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{000C}' | ' ')
}

#[inline]
fn is_ws_byte(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0C | b' ')
}

/// Which DOCTYPE identifier a shared helper is working on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DoctypeId {
    Public,
    System,
}

impl Tokenizer {
    /// Runs one step of the state machine.
    pub(super) fn step(&mut self) -> Step {
        use TokState as S;
        match self.state {
            S::Data => self.data(),
            S::Rcdata => self.rcdata(),
            S::Rawtext => self.rawtext(),
            S::ScriptData => self.script_data(),
            S::Plaintext => self.plaintext(),
            S::TagOpen => self.tag_open(),
            S::EndTagOpen => self.end_tag_open(),
            S::TagName => self.tag_name(),
            S::RcdataLessThanSign => self.text_less_than_sign(S::RcdataEndTagOpen, S::Rcdata),
            S::RcdataEndTagOpen => self.text_end_tag_open(S::RcdataEndTagName, S::Rcdata),
            S::RcdataEndTagName => self.text_end_tag_name(S::Rcdata),
            S::RawtextLessThanSign => self.text_less_than_sign(S::RawtextEndTagOpen, S::Rawtext),
            S::RawtextEndTagOpen => self.text_end_tag_open(S::RawtextEndTagName, S::Rawtext),
            S::RawtextEndTagName => self.text_end_tag_name(S::Rawtext),
            S::ScriptDataLessThanSign => self.script_data_less_than_sign(),
            S::ScriptDataEndTagOpen => {
                self.text_end_tag_open(S::ScriptDataEndTagName, S::ScriptData)
            }
            S::ScriptDataEndTagName => self.text_end_tag_name(S::ScriptData),
            S::ScriptDataEscapeStart => self.script_data_escape_start(S::ScriptDataEscapeStartDash),
            S::ScriptDataEscapeStartDash => {
                self.script_data_escape_start(S::ScriptDataEscapedDashDash)
            }
            S::ScriptDataEscaped => self.script_data_escaped(),
            S::ScriptDataEscapedDash => self.script_data_escaped_dash(),
            S::ScriptDataEscapedDashDash => self.script_data_escaped_dash_dash(),
            S::ScriptDataEscapedLessThanSign => self.script_data_escaped_less_than_sign(),
            S::ScriptDataEscapedEndTagOpen => {
                self.text_end_tag_open(S::ScriptDataEscapedEndTagName, S::ScriptDataEscaped)
            }
            S::ScriptDataEscapedEndTagName => self.text_end_tag_name(S::ScriptDataEscaped),
            S::ScriptDataDoubleEscapeStart => self.script_data_double_escape_boundary(
                S::ScriptDataDoubleEscaped,
                S::ScriptDataEscaped,
            ),
            S::ScriptDataDoubleEscaped => self.script_data_double_escaped(),
            S::ScriptDataDoubleEscapedDash => self.script_data_double_escaped_dash(),
            S::ScriptDataDoubleEscapedDashDash => self.script_data_double_escaped_dash_dash(),
            S::ScriptDataDoubleEscapedLessThanSign => {
                self.script_data_double_escaped_less_than_sign()
            }
            S::ScriptDataDoubleEscapeEnd => self.script_data_double_escape_boundary(
                S::ScriptDataEscaped,
                S::ScriptDataDoubleEscaped,
            ),
            S::BeforeAttributeName => self.before_attribute_name(),
            S::AttributeName => self.attribute_name(),
            S::AfterAttributeName => self.after_attribute_name(),
            S::BeforeAttributeValue => self.before_attribute_value(),
            S::AttributeValueDoubleQuoted => self.attribute_value_quoted(b'"'),
            S::AttributeValueSingleQuoted => self.attribute_value_quoted(b'\''),
            S::AttributeValueUnquoted => self.attribute_value_unquoted(),
            S::AfterAttributeValueQuoted => self.after_attribute_value_quoted(),
            S::SelfClosingStartTag => self.self_closing_start_tag(),
            S::BogusComment => self.bogus_comment(),
            S::MarkupDeclarationOpen => self.markup_declaration_open(),
            S::CommentStart => self.comment_start(),
            S::CommentStartDash => self.comment_start_dash(),
            S::Comment => self.comment_state(),
            S::CommentLessThanSign => self.comment_less_than_sign(),
            S::CommentLessThanSignBang => self.comment_less_than_sign_bang(),
            S::CommentLessThanSignBangDash => self.comment_less_than_sign_bang_dash(),
            S::CommentLessThanSignBangDashDash => self.comment_less_than_sign_bang_dash_dash(),
            S::CommentEndDash => self.comment_end_dash(),
            S::CommentEnd => self.comment_end(),
            S::CommentEndBang => self.comment_end_bang(),
            S::Doctype => self.doctype_state(),
            S::BeforeDoctypeName => self.before_doctype_name(),
            S::DoctypeName => self.doctype_name(),
            S::AfterDoctypeName => self.after_doctype_name(),
            S::AfterDoctypePublicKeyword => self.after_doctype_keyword(DoctypeId::Public),
            S::BeforeDoctypePublicIdentifier => self.before_doctype_identifier(DoctypeId::Public),
            S::DoctypePublicIdentifierDoubleQuoted => {
                self.doctype_identifier_quoted(DoctypeId::Public, '"')
            }
            S::DoctypePublicIdentifierSingleQuoted => {
                self.doctype_identifier_quoted(DoctypeId::Public, '\'')
            }
            S::AfterDoctypePublicIdentifier => self.after_doctype_public_identifier(),
            S::BetweenDoctypePublicAndSystemIdentifiers => {
                self.between_doctype_public_and_system_identifiers()
            }
            S::AfterDoctypeSystemKeyword => self.after_doctype_keyword(DoctypeId::System),
            S::BeforeDoctypeSystemIdentifier => self.before_doctype_identifier(DoctypeId::System),
            S::DoctypeSystemIdentifierDoubleQuoted => {
                self.doctype_identifier_quoted(DoctypeId::System, '"')
            }
            S::DoctypeSystemIdentifierSingleQuoted => {
                self.doctype_identifier_quoted(DoctypeId::System, '\'')
            }
            S::AfterDoctypeSystemIdentifier => self.after_doctype_system_identifier(),
            S::BogusDoctype => self.bogus_doctype(),
            S::CdataSection => self.cdata_section(),
            S::CdataSectionBracket => self.cdata_section_bracket(),
            S::CdataSectionEnd => self.cdata_section_end(),
            S::ProcessingInstructionOpen => self.processing_instruction_open(),
            S::ProcessingInstructionTarget => self.processing_instruction_target(),
            S::AfterProcessingInstructionTarget => self.after_processing_instruction_target(),
            S::ProcessingInstructionData => self.processing_instruction_data(),
            S::ProcessingInstructionQuestionable => self.processing_instruction_questionable(),
            S::CharacterReference => self.character_reference(),
            S::NamedCharacterReference => self.named_character_reference(),
            S::AmbiguousAmpersand => self.ambiguous_ampersand(),
            S::NumericCharacterReference => self.numeric_character_reference(),
            S::HexadecimalCharacterReferenceStart => self.hexadecimal_character_reference_start(),
            S::HexadecimalCharacterReference => self.numeric_digits(16),
            S::DecimalCharacterReference => self.numeric_digits(10),
            S::NumericCharacterReferenceEnd => self.numeric_character_reference_end(),
        }
    }

    #[inline]
    fn bump(&mut self, c: char) {
        self.input.bump(c);
    }

    // ------------------------------------------------------------------
    // §13.2.5.1–§13.2.5.5: the content states (with fast paths).
    // ------------------------------------------------------------------

    /// §13.2.5.1 Data state.
    fn data(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'&' | b'<' | 0),
            &mut self.errors,
            &mut self.chars,
            false,
        );
        match next_char!(self) {
            Some('&') => {
                self.bump('&');
                self.return_state = TokState::Data;
                self.state = TokState::CharacterReference;
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::TagOpen;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char('\0');
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => self.emit_eof(),
        }
        Step::Continue
    }

    /// §13.2.5.2 RCDATA state.
    fn rcdata(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'&' | b'<' | 0),
            &mut self.errors,
            &mut self.chars,
            false,
        );
        match next_char!(self) {
            Some('&') => {
                self.bump('&');
                self.return_state = TokState::Rcdata;
                self.state = TokState::CharacterReference;
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::RcdataLessThanSign;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => self.emit_eof(),
        }
        Step::Continue
    }

    /// §13.2.5.3 RAWTEXT state and §13.2.5.4 script data state differ only
    /// in the state `<` switches to.
    fn raw_content(&mut self, less_than: TokState) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'<' | 0),
            &mut self.errors,
            &mut self.chars,
            false,
        );
        match next_char!(self) {
            Some('<') => {
                self.bump('<');
                self.state = less_than;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => self.emit_eof(),
        }
        Step::Continue
    }

    /// §13.2.5.3 RAWTEXT state.
    fn rawtext(&mut self) -> Step {
        self.raw_content(TokState::RawtextLessThanSign)
    }

    /// §13.2.5.4 Script data state.
    fn script_data(&mut self) -> Step {
        self.raw_content(TokState::ScriptDataLessThanSign)
    }

    /// §13.2.5.5 PLAINTEXT state.
    fn plaintext(&mut self) -> Step {
        self.input
            .scan_into(|b| b == 0, &mut self.errors, &mut self.chars, false);
        match next_char!(self) {
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => self.emit_eof(),
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.6–§13.2.5.8: tags.
    // ------------------------------------------------------------------

    /// §13.2.5.6 Tag open state.
    fn tag_open(&mut self) -> Step {
        match next_char!(self) {
            Some('!') => {
                self.bump('!');
                self.state = TokState::MarkupDeclarationOpen;
            }
            Some('/') => {
                self.bump('/');
                self.state = TokState::EndTagOpen;
            }
            Some(c) if c.is_ascii_alphabetic() => {
                self.new_tag(TagKind::Start);
                self.state = TokState::TagName;
            }
            Some('?') => {
                self.bump('?');
                self.temp.clear();
                self.state = TokState::ProcessingInstructionOpen;
            }
            None => {
                self.err(EOF_BEFORE_TAG_NAME);
                self.emit_char('<');
                self.emit_eof();
            }
            Some(_) => {
                self.err(INVALID_FIRST_CHARACTER_OF_TAG_NAME);
                self.emit_char('<');
                self.state = TokState::Data;
            }
        }
        Step::Continue
    }

    /// §13.2.5.7 End tag open state.
    fn end_tag_open(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if c.is_ascii_alphabetic() => {
                self.new_tag(TagKind::End);
                self.state = TokState::TagName;
            }
            Some('>') => {
                self.err("missing-end-tag-name");
                self.bump('>');
                self.state = TokState::Data;
            }
            None => {
                self.err(EOF_BEFORE_TAG_NAME);
                self.emit_str("</");
                self.emit_eof();
            }
            Some(_) => {
                self.err(INVALID_FIRST_CHARACTER_OF_TAG_NAME);
                self.comment.clear();
                self.state = TokState::BogusComment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.8 Tag name state.
    fn tag_name(&mut self) -> Step {
        self.input.scan_into(
            |b| is_ws_byte(b) || matches!(b, b'/' | b'>' | 0),
            &mut self.errors,
            &mut self.tag_name,
            true,
        );
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::BeforeAttributeName;
            }
            Some('/') => {
                self.bump('/');
                self.state = TokState::SelfClosingStartTag;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.tag_name.push(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.tag_name.push(c.to_ascii_lowercase());
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.9–§13.2.5.17 and §13.2.5.24–25: end tags inside RCDATA,
    // RAWTEXT and script data. The three families are identical apart from
    // the state they fall back to.
    // ------------------------------------------------------------------

    /// §13.2.5.9 RCDATA / §13.2.5.12 RAWTEXT less-than sign state.
    fn text_less_than_sign(&mut self, end_tag_open: TokState, fallback: TokState) -> Step {
        match next_char!(self) {
            Some('/') => {
                self.bump('/');
                self.temp.clear();
                self.state = end_tag_open;
            }
            _ => {
                self.emit_char('<');
                self.state = fallback;
            }
        }
        Step::Continue
    }

    /// §13.2.5.10 / .13 / .16 / .24: the "end tag open" states.
    fn text_end_tag_open(&mut self, end_tag_name: TokState, fallback: TokState) -> Step {
        match next_char!(self) {
            Some(c) if c.is_ascii_alphabetic() => {
                self.new_tag(TagKind::End);
                self.state = end_tag_name;
            }
            _ => {
                self.emit_str("</");
                self.state = fallback;
            }
        }
        Step::Continue
    }

    /// §13.2.5.11 / .14 / .17 / .25: the "end tag name" states.
    fn text_end_tag_name(&mut self, fallback: TokState) -> Step {
        let c = next_char!(self);
        match c {
            Some(c) if is_ws(c) && self.is_appropriate_end_tag() => {
                self.bump(c);
                self.state = TokState::BeforeAttributeName;
            }
            Some('/') if self.is_appropriate_end_tag() => {
                self.bump('/');
                self.state = TokState::SelfClosingStartTag;
            }
            Some('>') if self.is_appropriate_end_tag() => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            Some(c) if c.is_ascii_alphabetic() => {
                self.bump(c);
                self.tag_name.push(c.to_ascii_lowercase());
                self.temp.push(c);
            }
            _ => {
                self.chars.push_str("</");
                self.chars.push_str(&self.temp);
                self.temp.clear();
                self.tag_name.clear();
                self.state = fallback;
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.15–§13.2.5.31: script data escapes.
    // ------------------------------------------------------------------

    /// §13.2.5.15 Script data less-than sign state.
    fn script_data_less_than_sign(&mut self) -> Step {
        match next_char!(self) {
            Some('/') => {
                self.bump('/');
                self.temp.clear();
                self.state = TokState::ScriptDataEndTagOpen;
            }
            Some('!') => {
                self.bump('!');
                self.state = TokState::ScriptDataEscapeStart;
                self.emit_str("<!");
            }
            _ => {
                self.emit_char('<');
                self.state = TokState::ScriptData;
            }
        }
        Step::Continue
    }

    /// §13.2.5.18 Script data escape start state and §13.2.5.19 script data
    /// escape start dash state: a `-` advances to `next`, anything else
    /// reconsumes in the script data state.
    fn script_data_escape_start(&mut self, next: TokState) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = next;
                self.emit_char('-');
            }
            _ => self.state = TokState::ScriptData,
        }
        Step::Continue
    }

    /// §13.2.5.20 Script data escaped state.
    fn script_data_escaped(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'-' | b'<' | 0),
            &mut self.errors,
            &mut self.chars,
            false,
        );
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::ScriptDataEscapedDash;
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataEscapedLessThanSign;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.21 Script data escaped dash state.
    fn script_data_escaped_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::ScriptDataEscapedDashDash;
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataEscapedLessThanSign;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.state = TokState::ScriptDataEscaped;
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.state = TokState::ScriptDataEscaped;
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.22 Script data escaped dash dash state.
    fn script_data_escaped_dash_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataEscapedLessThanSign;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::ScriptData;
                self.emit_char('>');
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.state = TokState::ScriptDataEscaped;
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.state = TokState::ScriptDataEscaped;
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.23 Script data escaped less-than sign state.
    fn script_data_escaped_less_than_sign(&mut self) -> Step {
        match next_char!(self) {
            Some('/') => {
                self.bump('/');
                self.temp.clear();
                self.state = TokState::ScriptDataEscapedEndTagOpen;
            }
            Some(c) if c.is_ascii_alphabetic() => {
                self.temp.clear();
                self.emit_char('<');
                self.state = TokState::ScriptDataDoubleEscapeStart;
            }
            _ => {
                self.emit_char('<');
                self.state = TokState::ScriptDataEscaped;
            }
        }
        Step::Continue
    }

    /// §13.2.5.26 Script data double escape start state and §13.2.5.31
    /// script data double escape end state: they share their logic, with
    /// the target states swapped. On a boundary character the temporary
    /// buffer decides: `"script"` switches to `if_script`, anything else to
    /// `otherwise`.
    fn script_data_double_escape_boundary(
        &mut self,
        if_script: TokState,
        otherwise: TokState,
    ) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) || c == '/' || c == '>' => {
                self.bump(c);
                self.state = if self.temp == "script" {
                    if_script
                } else {
                    otherwise
                };
                self.emit_char(c);
            }
            Some(c) if c.is_ascii_alphabetic() => {
                self.bump(c);
                self.temp.push(c.to_ascii_lowercase());
                self.emit_char(c);
            }
            // Anything else reconsumes in the state the potential boundary
            // was entered from: escaped for "start", double escaped for
            // "end" -- which is `otherwise` in both cases.
            _ => self.state = otherwise,
        }
        Step::Continue
    }

    /// §13.2.5.27 Script data double escaped state.
    fn script_data_double_escaped(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'-' | b'<' | 0),
            &mut self.errors,
            &mut self.chars,
            false,
        );
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::ScriptDataDoubleEscapedDash;
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataDoubleEscapedLessThanSign;
                self.emit_char('<');
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.28 Script data double escaped dash state.
    fn script_data_double_escaped_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::ScriptDataDoubleEscapedDashDash;
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataDoubleEscapedLessThanSign;
                self.emit_char('<');
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.state = TokState::ScriptDataDoubleEscaped;
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.state = TokState::ScriptDataDoubleEscaped;
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.29 Script data double escaped dash dash state.
    fn script_data_double_escaped_dash_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.emit_char('-');
            }
            Some('<') => {
                self.bump('<');
                self.state = TokState::ScriptDataDoubleEscapedLessThanSign;
                self.emit_char('<');
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::ScriptData;
                self.emit_char('>');
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.state = TokState::ScriptDataDoubleEscaped;
                self.emit_char(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.state = TokState::ScriptDataDoubleEscaped;
                self.emit_char(c);
            }
            None => {
                self.err(EOF_IN_SCRIPT);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.30 Script data double escaped less-than sign state.
    fn script_data_double_escaped_less_than_sign(&mut self) -> Step {
        match next_char!(self) {
            Some('/') => {
                self.bump('/');
                self.temp.clear();
                self.state = TokState::ScriptDataDoubleEscapeEnd;
                self.emit_char('/');
            }
            _ => self.state = TokState::ScriptDataDoubleEscaped,
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.32–§13.2.5.40: attributes and self-closing tags.
    // ------------------------------------------------------------------

    /// §13.2.5.32 Before attribute name state.
    fn before_attribute_name(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('/' | '>') | None => self.state = TokState::AfterAttributeName,
            Some('=') => {
                self.err("unexpected-equals-sign-before-attribute-name");
                self.bump('=');
                self.start_attribute();
                self.attr_name.push('=');
                self.state = TokState::AttributeName;
            }
            Some(_) => {
                self.start_attribute();
                self.state = TokState::AttributeName;
            }
        }
        Step::Continue
    }

    /// §13.2.5.33 Attribute name state.
    fn attribute_name(&mut self) -> Step {
        self.input.scan_into(
            |b| is_ws_byte(b) || matches!(b, b'/' | b'>' | b'=' | 0 | b'"' | b'\'' | b'<'),
            &mut self.errors,
            &mut self.attr_name,
            true,
        );
        match next_char!(self) {
            Some(c) if is_ws(c) || c == '/' || c == '>' => {
                self.finish_attribute_name();
                self.state = TokState::AfterAttributeName;
            }
            None => {
                self.finish_attribute_name();
                self.state = TokState::AfterAttributeName;
            }
            Some('=') => {
                self.finish_attribute_name();
                self.bump('=');
                self.state = TokState::BeforeAttributeValue;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.attr_name.push(REPLACEMENT);
            }
            Some(c @ ('"' | '\'' | '<')) => {
                self.err("unexpected-character-in-attribute-name");
                self.bump(c);
                self.attr_name.push(c);
            }
            Some(c) => {
                self.bump(c);
                self.attr_name.push(c.to_ascii_lowercase());
            }
        }
        Step::Continue
    }

    /// §13.2.5.34 After attribute name state.
    fn after_attribute_name(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('/') => {
                self.bump('/');
                self.state = TokState::SelfClosingStartTag;
            }
            Some('=') => {
                self.bump('=');
                self.state = TokState::BeforeAttributeValue;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
            Some(_) => {
                self.start_attribute();
                self.state = TokState::AttributeName;
            }
        }
        Step::Continue
    }

    /// §13.2.5.35 Before attribute value state.
    fn before_attribute_value(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('"') => {
                self.bump('"');
                self.state = TokState::AttributeValueDoubleQuoted;
            }
            Some('\'') => {
                self.bump('\'');
                self.state = TokState::AttributeValueSingleQuoted;
            }
            Some('>') => {
                self.err("missing-attribute-value");
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            _ => self.state = TokState::AttributeValueUnquoted,
        }
        Step::Continue
    }

    /// §13.2.5.36 Attribute value (double-quoted) state and §13.2.5.37
    /// attribute value (single-quoted) state.
    fn attribute_value_quoted(&mut self, quote: u8) -> Step {
        self.input.scan_into(
            |b| b == quote || b == b'&' || b == 0,
            &mut self.errors,
            attr_value!(self),
            false,
        );
        let this = if quote == b'"' {
            TokState::AttributeValueDoubleQuoted
        } else {
            TokState::AttributeValueSingleQuoted
        };
        match next_char!(self) {
            Some(c) if u32::from(c) == u32::from(quote) => {
                self.bump(c);
                self.state = TokState::AfterAttributeValueQuoted;
            }
            Some('&') => {
                self.bump('&');
                self.return_state = this;
                self.state = TokState::CharacterReference;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                attr_value!(self).push(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                attr_value!(self).push(c);
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.38 Attribute value (unquoted) state.
    fn attribute_value_unquoted(&mut self) -> Step {
        self.input.scan_into(
            |b| is_ws_byte(b) || matches!(b, b'&' | b'>' | 0 | b'"' | b'\'' | b'<' | b'=' | b'`'),
            &mut self.errors,
            attr_value!(self),
            false,
        );
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::BeforeAttributeName;
            }
            Some('&') => {
                self.bump('&');
                self.return_state = TokState::AttributeValueUnquoted;
                self.state = TokState::CharacterReference;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                attr_value!(self).push(REPLACEMENT);
            }
            Some(c @ ('"' | '\'' | '<' | '=' | '`')) => {
                self.err("unexpected-character-in-unquoted-attribute-value");
                self.bump(c);
                attr_value!(self).push(c);
            }
            Some(c) => {
                self.bump(c);
                attr_value!(self).push(c);
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.39 After attribute value (quoted) state.
    fn after_attribute_value_quoted(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::BeforeAttributeName;
            }
            Some('/') => {
                self.bump('/');
                self.state = TokState::SelfClosingStartTag;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_tag();
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
            Some(_) => {
                self.err("missing-whitespace-between-attributes");
                self.state = TokState::BeforeAttributeName;
            }
        }
        Step::Continue
    }

    /// §13.2.5.40 Self-closing start tag state.
    fn self_closing_start_tag(&mut self) -> Step {
        match next_char!(self) {
            Some('>') => {
                self.bump('>');
                self.tag_self_closing = true;
                self.state = TokState::Data;
                self.emit_tag();
            }
            None => {
                self.err(EOF_IN_TAG);
                self.emit_eof();
            }
            Some(_) => {
                self.err("unexpected-solidus-in-tag");
                self.state = TokState::BeforeAttributeName;
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.41–§13.2.5.52: comments and markup declarations.
    // ------------------------------------------------------------------

    /// §13.2.5.41 Bogus comment state.
    fn bogus_comment(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'>' | 0),
            &mut self.errors,
            &mut self.comment,
            false,
        );
        match next_char!(self) {
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_comment();
            }
            None => {
                self.emit_comment();
                self.emit_eof();
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.comment.push(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.comment.push(c);
            }
        }
        Step::Continue
    }

    /// §13.2.5.42 Markup declaration open state. The lookahead never
    /// consumes a partial match: with too little input to decide, it
    /// suspends and re-examines the same characters next time.
    fn markup_declaration_open(&mut self) -> Step {
        // Look at the next character first so its preprocessing error (if
        // any) is reported before any error of this state.
        let _ = next_char!(self);
        match self.input.lookahead("--", false) {
            Lookahead::Match => {
                self.input.bump_ascii(2);
                self.comment.clear();
                self.state = TokState::CommentStart;
                return Step::Continue;
            }
            Lookahead::NeedMore => return Step::Suspend,
            Lookahead::NoMatch => {}
        }
        match self.input.lookahead("DOCTYPE", true) {
            Lookahead::Match => {
                self.input.bump_ascii(7);
                self.state = TokState::Doctype;
                return Step::Continue;
            }
            Lookahead::NeedMore => return Step::Suspend,
            Lookahead::NoMatch => {}
        }
        match self.input.lookahead("[CDATA[", false) {
            Lookahead::Match => {
                // Whether CDATA is allowed depends on the adjusted current
                // node, so every earlier token must reach the tree builder
                // before the flag is read.
                if !self.chars.is_empty() {
                    self.flush_chars();
                    return Step::Continue;
                }
                if self.cdata_allowed {
                    self.input.bump_ascii(7);
                    self.state = TokState::CdataSection;
                } else {
                    // The error is reported at the last character of
                    // "[CDATA[" (the current input character once all seven
                    // are consumed).
                    self.input.bump_ascii(6);
                    self.err_at_cursor("cdata-in-html-content");
                    self.input.bump_ascii(1);
                    self.comment.clear();
                    self.comment.push_str("[CDATA[");
                    self.state = TokState::BogusComment;
                }
                return Step::Continue;
            }
            Lookahead::NeedMore => return Step::Suspend,
            Lookahead::NoMatch => {}
        }
        self.err("incorrectly-opened-comment");
        self.comment.clear();
        self.state = TokState::BogusComment;
        Step::Continue
    }

    /// §13.2.5.43 Comment start state.
    fn comment_start(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentStartDash;
            }
            Some('>') => {
                self.err(ABRUPT_CLOSING_OF_EMPTY_COMMENT);
                self.bump('>');
                self.state = TokState::Data;
                self.emit_comment();
            }
            _ => self.state = TokState::Comment,
        }
        Step::Continue
    }

    /// §13.2.5.44 Comment start dash state.
    fn comment_start_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentEnd;
            }
            Some('>') => {
                self.err(ABRUPT_CLOSING_OF_EMPTY_COMMENT);
                self.bump('>');
                self.state = TokState::Data;
                self.emit_comment();
            }
            None => {
                self.err(EOF_IN_COMMENT);
                self.emit_comment();
                self.emit_eof();
            }
            Some(_) => {
                self.comment.push('-');
                self.state = TokState::Comment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.45 Comment state.
    fn comment_state(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'<' | b'-' | 0),
            &mut self.errors,
            &mut self.comment,
            false,
        );
        match next_char!(self) {
            Some('<') => {
                self.bump('<');
                self.comment.push('<');
                self.state = TokState::CommentLessThanSign;
            }
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentEndDash;
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.comment.push(REPLACEMENT);
            }
            Some(c) => {
                self.bump(c);
                self.comment.push(c);
            }
            None => {
                self.err(EOF_IN_COMMENT);
                self.emit_comment();
                self.emit_eof();
            }
        }
        Step::Continue
    }

    /// §13.2.5.46 Comment less-than sign state.
    fn comment_less_than_sign(&mut self) -> Step {
        match next_char!(self) {
            Some('!') => {
                self.bump('!');
                self.comment.push('!');
                self.state = TokState::CommentLessThanSignBang;
            }
            Some('<') => {
                self.bump('<');
                self.comment.push('<');
            }
            _ => self.state = TokState::Comment,
        }
        Step::Continue
    }

    /// §13.2.5.47 Comment less-than sign bang state.
    fn comment_less_than_sign_bang(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentLessThanSignBangDash;
            }
            _ => self.state = TokState::Comment,
        }
        Step::Continue
    }

    /// §13.2.5.48 Comment less-than sign bang dash state.
    fn comment_less_than_sign_bang_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentLessThanSignBangDashDash;
            }
            _ => self.state = TokState::CommentEndDash,
        }
        Step::Continue
    }

    /// §13.2.5.49 Comment less-than sign bang dash dash state.
    fn comment_less_than_sign_bang_dash_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('>') | None => self.state = TokState::CommentEnd,
            Some(_) => {
                self.err("nested-comment");
                self.state = TokState::CommentEnd;
            }
        }
        Step::Continue
    }

    /// §13.2.5.50 Comment end dash state.
    fn comment_end_dash(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.state = TokState::CommentEnd;
            }
            None => {
                self.err(EOF_IN_COMMENT);
                self.emit_comment();
                self.emit_eof();
            }
            Some(_) => {
                self.comment.push('-');
                self.state = TokState::Comment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.51 Comment end state.
    fn comment_end(&mut self) -> Step {
        match next_char!(self) {
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_comment();
            }
            Some('!') => {
                self.bump('!');
                self.state = TokState::CommentEndBang;
            }
            Some('-') => {
                self.bump('-');
                self.comment.push('-');
            }
            None => {
                self.err(EOF_IN_COMMENT);
                self.emit_comment();
                self.emit_eof();
            }
            Some(_) => {
                self.comment.push_str("--");
                self.state = TokState::Comment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.52 Comment end bang state.
    fn comment_end_bang(&mut self) -> Step {
        match next_char!(self) {
            Some('-') => {
                self.bump('-');
                self.comment.push_str("--!");
                self.state = TokState::CommentEndDash;
            }
            Some('>') => {
                self.err("incorrectly-closed-comment");
                self.bump('>');
                self.state = TokState::Data;
                self.emit_comment();
            }
            None => {
                self.err(EOF_IN_COMMENT);
                self.emit_comment();
                self.emit_eof();
            }
            Some(_) => {
                self.comment.push_str("--!");
                self.state = TokState::Comment;
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.53–§13.2.5.68: DOCTYPE.
    // ------------------------------------------------------------------

    /// EOF inside a DOCTYPE token: force quirks, emit it and EOF.
    fn eof_in_doctype(&mut self) {
        self.err(EOF_IN_DOCTYPE);
        self.doctype.force_quirks = true;
        self.emit_doctype();
        self.emit_eof();
    }

    /// §13.2.5.53 DOCTYPE state.
    fn doctype_state(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::BeforeDoctypeName;
            }
            Some('>') => self.state = TokState::BeforeDoctypeName,
            None => {
                self.new_doctype();
                self.eof_in_doctype();
            }
            Some(_) => {
                self.err("missing-whitespace-before-doctype-name");
                self.state = TokState::BeforeDoctypeName;
            }
        }
        Step::Continue
    }

    /// §13.2.5.54 Before DOCTYPE name state.
    fn before_doctype_name(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.new_doctype();
                self.doctype.name = Some(REPLACEMENT.to_string());
                self.state = TokState::DoctypeName;
            }
            Some('>') => {
                self.err("missing-doctype-name");
                self.bump('>');
                self.new_doctype();
                self.doctype.force_quirks = true;
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => {
                self.new_doctype();
                self.eof_in_doctype();
            }
            Some(c) => {
                self.bump(c);
                self.new_doctype();
                self.doctype.name = Some(c.to_ascii_lowercase().to_string());
                self.state = TokState::DoctypeName;
            }
        }
        Step::Continue
    }

    /// §13.2.5.55 DOCTYPE name state.
    fn doctype_name(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::AfterDoctypeName;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.doctype
                    .name
                    .get_or_insert_with(String::new)
                    .push(REPLACEMENT);
            }
            None => self.eof_in_doctype(),
            Some(c) => {
                self.bump(c);
                self.doctype
                    .name
                    .get_or_insert_with(String::new)
                    .push(c.to_ascii_lowercase());
            }
        }
        Step::Continue
    }

    /// §13.2.5.56 After DOCTYPE name state.
    fn after_doctype_name(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                for (keyword, next) in [
                    ("PUBLIC", TokState::AfterDoctypePublicKeyword),
                    ("SYSTEM", TokState::AfterDoctypeSystemKeyword),
                ] {
                    match self.input.lookahead(keyword, true) {
                        Lookahead::Match => {
                            self.input.bump_ascii(keyword.len());
                            self.state = next;
                            return Step::Continue;
                        }
                        Lookahead::NeedMore => return Step::Suspend,
                        Lookahead::NoMatch => {}
                    }
                }
                self.err("invalid-character-sequence-after-doctype-name");
                self.doctype.force_quirks = true;
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    fn set_doctype_id(&mut self, which: DoctypeId, value: String) {
        match which {
            DoctypeId::Public => self.doctype.public_id = Some(value),
            DoctypeId::System => self.doctype.system_id = Some(value),
        }
    }

    fn doctype_id_mut(&mut self, which: DoctypeId) -> &mut String {
        match which {
            DoctypeId::Public => self.doctype.public_id.get_or_insert_with(String::new),
            DoctypeId::System => self.doctype.system_id.get_or_insert_with(String::new),
        }
    }

    fn quoted_id_state(which: DoctypeId, quote: char) -> TokState {
        match (which, quote) {
            (DoctypeId::Public, '"') => TokState::DoctypePublicIdentifierDoubleQuoted,
            (DoctypeId::Public, _) => TokState::DoctypePublicIdentifierSingleQuoted,
            (DoctypeId::System, '"') => TokState::DoctypeSystemIdentifierDoubleQuoted,
            (DoctypeId::System, _) => TokState::DoctypeSystemIdentifierSingleQuoted,
        }
    }

    /// §13.2.5.57 After DOCTYPE public keyword state and §13.2.5.63 after
    /// DOCTYPE system keyword state.
    fn after_doctype_keyword(&mut self, which: DoctypeId) -> Step {
        let (missing_ws, missing_id, missing_quote, before) = match which {
            DoctypeId::Public => (
                "missing-whitespace-after-doctype-public-keyword",
                MISSING_DOCTYPE_PUBLIC_IDENTIFIER,
                MISSING_QUOTE_BEFORE_PUBLIC,
                TokState::BeforeDoctypePublicIdentifier,
            ),
            DoctypeId::System => (
                "missing-whitespace-after-doctype-system-keyword",
                MISSING_DOCTYPE_SYSTEM_IDENTIFIER,
                MISSING_QUOTE_BEFORE_SYSTEM,
                TokState::BeforeDoctypeSystemIdentifier,
            ),
        };
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = before;
            }
            Some(q @ ('"' | '\'')) => {
                self.err(missing_ws);
                self.bump(q);
                self.set_doctype_id(which, String::new());
                self.state = Self::quoted_id_state(which, q);
            }
            Some('>') => {
                self.err(missing_id);
                self.bump('>');
                self.doctype.force_quirks = true;
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                self.err(missing_quote);
                self.doctype.force_quirks = true;
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    /// §13.2.5.58 Before DOCTYPE public identifier state and §13.2.5.64
    /// before DOCTYPE system identifier state.
    fn before_doctype_identifier(&mut self, which: DoctypeId) -> Step {
        let (missing_id, missing_quote) = match which {
            DoctypeId::Public => (
                MISSING_DOCTYPE_PUBLIC_IDENTIFIER,
                MISSING_QUOTE_BEFORE_PUBLIC,
            ),
            DoctypeId::System => (
                MISSING_DOCTYPE_SYSTEM_IDENTIFIER,
                MISSING_QUOTE_BEFORE_SYSTEM,
            ),
        };
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some(q @ ('"' | '\'')) => {
                self.bump(q);
                self.set_doctype_id(which, String::new());
                self.state = Self::quoted_id_state(which, q);
            }
            Some('>') => {
                self.err(missing_id);
                self.bump('>');
                self.doctype.force_quirks = true;
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                self.err(missing_quote);
                self.doctype.force_quirks = true;
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    /// §13.2.5.59/60 DOCTYPE public identifier (double/single-quoted) states
    /// and §13.2.5.65/66 DOCTYPE system identifier (double/single-quoted)
    /// states.
    fn doctype_identifier_quoted(&mut self, which: DoctypeId, quote: char) -> Step {
        match next_char!(self) {
            Some(c) if c == quote => {
                self.bump(c);
                self.state = match which {
                    DoctypeId::Public => TokState::AfterDoctypePublicIdentifier,
                    DoctypeId::System => TokState::AfterDoctypeSystemIdentifier,
                };
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
                self.doctype_id_mut(which).push(REPLACEMENT);
            }
            Some('>') => {
                self.err(match which {
                    DoctypeId::Public => "abrupt-doctype-public-identifier",
                    DoctypeId::System => "abrupt-doctype-system-identifier",
                });
                self.bump('>');
                self.doctype.force_quirks = true;
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => self.eof_in_doctype(),
            Some(c) => {
                self.bump(c);
                self.doctype_id_mut(which).push(c);
            }
        }
        Step::Continue
    }

    /// §13.2.5.61 After DOCTYPE public identifier state.
    fn after_doctype_public_identifier(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => {
                self.bump(c);
                self.state = TokState::BetweenDoctypePublicAndSystemIdentifiers;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            Some(q @ ('"' | '\'')) => {
                self.err("missing-whitespace-between-doctype-public-and-system-identifiers");
                self.bump(q);
                self.set_doctype_id(DoctypeId::System, String::new());
                self.state = Self::quoted_id_state(DoctypeId::System, q);
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                self.err(MISSING_QUOTE_BEFORE_SYSTEM);
                self.doctype.force_quirks = true;
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    /// §13.2.5.62 Between DOCTYPE public and system identifiers state.
    fn between_doctype_public_and_system_identifiers(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            Some(q @ ('"' | '\'')) => {
                self.bump(q);
                self.set_doctype_id(DoctypeId::System, String::new());
                self.state = Self::quoted_id_state(DoctypeId::System, q);
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                self.err(MISSING_QUOTE_BEFORE_SYSTEM);
                self.doctype.force_quirks = true;
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    /// §13.2.5.67 After DOCTYPE system identifier state.
    fn after_doctype_system_identifier(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            None => self.eof_in_doctype(),
            Some(_) => {
                // This does not set the force-quirks flag.
                self.err("unexpected-character-after-doctype-system-identifier");
                self.state = TokState::BogusDoctype;
            }
        }
        Step::Continue
    }

    /// §13.2.5.68 Bogus DOCTYPE state.
    fn bogus_doctype(&mut self) -> Step {
        match next_char!(self) {
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_doctype();
            }
            Some('\0') => {
                self.err(UNEXPECTED_NULL_CHARACTER);
                self.bump('\0');
            }
            None => {
                self.emit_doctype();
                self.emit_eof();
            }
            Some(c) => self.bump(c),
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.69–§13.2.5.71: CDATA sections.
    // ------------------------------------------------------------------

    /// §13.2.5.69 CDATA section state. U+0000 is passed through; the tree
    /// builder handles it (rules for parsing tokens in foreign content).
    fn cdata_section(&mut self) -> Step {
        self.input
            .scan_into(|b| b == b']', &mut self.errors, &mut self.chars, false);
        match next_char!(self) {
            Some(']') => {
                self.bump(']');
                self.state = TokState::CdataSectionBracket;
            }
            None => {
                self.err("eof-in-cdata");
                self.emit_eof();
            }
            Some(c) => {
                self.bump(c);
                self.emit_char(c);
            }
        }
        Step::Continue
    }

    /// §13.2.5.70 CDATA section bracket state.
    fn cdata_section_bracket(&mut self) -> Step {
        match next_char!(self) {
            Some(']') => {
                self.bump(']');
                self.state = TokState::CdataSectionEnd;
            }
            _ => {
                self.emit_char(']');
                self.state = TokState::CdataSection;
            }
        }
        Step::Continue
    }

    /// §13.2.5.71 CDATA section end state.
    fn cdata_section_end(&mut self) -> Step {
        match next_char!(self) {
            Some(']') => {
                self.bump(']');
                self.emit_char(']');
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
            }
            _ => {
                self.emit_str("]]");
                self.state = TokState::CdataSection;
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.72–§13.2.5.76: processing instructions.
    // ------------------------------------------------------------------

    /// §13.2.5.72 Processing instruction open state.
    fn processing_instruction_open(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.state = TokState::ProcessingInstructionTarget;
            }
            None => {
                self.err(EOF_IN_PI);
                self.emit_eof();
            }
            Some(_) => {
                self.err("invalid-first-character-of-processing-instruction-target");
                self.temp_to_comment();
                self.state = TokState::BogusComment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.73 Processing instruction target state.
    fn processing_instruction_target(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) || c == '?' || c == '>' => {
                if self.temp.eq_ignore_ascii_case("xml")
                    || self.temp.eq_ignore_ascii_case("xml-stylesheet")
                {
                    self.err("disallowed-processing-instruction-target");
                    self.temp_to_comment();
                    self.state = TokState::BogusComment;
                } else {
                    self.pi_target = std::mem::take(&mut self.temp);
                    self.pi_data.clear();
                    self.pi_position = self.input.current_position();
                    self.state = TokState::AfterProcessingInstructionTarget;
                }
            }
            Some(c) if c.is_ascii_alphanumeric() || c == '-' || c == '_' => {
                self.bump(c);
                self.temp.push(c);
            }
            None => {
                self.err(EOF_IN_PI);
                self.emit_eof();
            }
            Some(_) => {
                self.err("invalid-processing-instruction-target");
                self.temp_to_comment();
                self.state = TokState::BogusComment;
            }
        }
        Step::Continue
    }

    /// §13.2.5.74 After processing instruction target state.
    fn after_processing_instruction_target(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if is_ws(c) => self.bump(c),
            _ => self.state = TokState::ProcessingInstructionData,
        }
        Step::Continue
    }

    /// §13.2.5.75 Processing instruction data state.
    fn processing_instruction_data(&mut self) -> Step {
        self.input.scan_into(
            |b| matches!(b, b'?' | b'>'),
            &mut self.errors,
            &mut self.pi_data,
            false,
        );
        match next_char!(self) {
            Some('?') => {
                self.bump('?');
                self.state = TokState::ProcessingInstructionQuestionable;
            }
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_processing_instruction();
            }
            None => {
                self.err_at(EOF_IN_PI, self.pi_position);
                self.emit_eof();
            }
            Some(c) => {
                self.bump(c);
                self.pi_data.push(c);
            }
        }
        Step::Continue
    }

    /// §13.2.5.76 Processing instruction questionable state.
    fn processing_instruction_questionable(&mut self) -> Step {
        match next_char!(self) {
            Some('>') => {
                self.bump('>');
                self.state = TokState::Data;
                self.emit_processing_instruction();
            }
            None => {
                self.err_at(EOF_IN_PI, self.pi_position);
                self.emit_eof();
            }
            Some(_) => {
                self.pi_data.push('?');
                self.state = TokState::ProcessingInstructionData;
            }
        }
        Step::Continue
    }

    // ------------------------------------------------------------------
    // §13.2.5.77–§13.2.5.84: character references.
    // ------------------------------------------------------------------

    /// §13.2.5.77 Character reference state.
    fn character_reference(&mut self) -> Step {
        let c = next_char!(self);
        self.temp.clear();
        self.temp.push('&');
        match c {
            Some(c) if c.is_ascii_alphanumeric() => {
                self.state = TokState::NamedCharacterReference;
            }
            Some('#') => {
                self.bump('#');
                self.temp.push('#');
                self.state = TokState::NumericCharacterReference;
            }
            _ => {
                self.flush_char_ref();
                self.state = self.return_state;
            }
        }
        Step::Continue
    }

    /// §13.2.5.78 Named character reference state. The longest-match search
    /// looks ahead without consuming; it suspends (consuming nothing) while
    /// a longer identifier could still match, or while the "in attribute"
    /// rule needs the character after a semicolon-less match.
    fn named_character_reference(&mut self) -> Step {
        let ended = self.input.is_ended();
        let rest = self.input.rest().as_bytes();
        let (len, value, next) = match char_ref::match_named(rest, ended) {
            NamedMatch::NeedMore => return Step::Suspend,
            NamedMatch::NoMatch => {
                self.flush_char_ref();
                self.state = TokState::AmbiguousAmpersand;
                return Step::Continue;
            }
            NamedMatch::Found { len, value } => (len, value, rest.get(len).copied()),
        };
        let matched = rest.get(..len).unwrap_or_default();
        let semicolon = matched.last() == Some(&b';');
        if !semicolon && next.is_none() && !ended {
            // Defensive: the matcher always sees past a semicolon-less match
            // before answering, but never decide without the next character.
            return Step::Suspend;
        }
        // Names are ASCII alphanumerics and ';'.
        self.temp.extend(matched.iter().map(|&b| char::from(b)));
        self.input.bump_ascii(len);
        let historical = self.char_ref_in_attribute()
            && !semicolon
            && next.is_some_and(|b| b == b'=' || b.is_ascii_alphanumeric());
        if !historical {
            if !semicolon {
                self.err_at_cursor(MISSING_SEMICOLON);
            }
            self.temp.clear();
            self.temp.push_str(value);
        }
        self.flush_char_ref();
        self.state = self.return_state;
        Step::Continue
    }

    /// §13.2.5.79 Ambiguous ampersand state.
    fn ambiguous_ampersand(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if c.is_ascii_alphanumeric() => {
                self.bump(c);
                if self.char_ref_in_attribute() {
                    attr_value!(self).push(c);
                } else {
                    self.emit_char(c);
                }
            }
            Some(';') => {
                self.err("unknown-named-character-reference");
                self.state = self.return_state;
            }
            _ => self.state = self.return_state,
        }
        Step::Continue
    }

    /// §13.2.5.80 Numeric character reference state.
    fn numeric_character_reference(&mut self) -> Step {
        let c = next_char!(self);
        self.char_ref_code = 0;
        match c {
            Some(c @ ('x' | 'X')) => {
                self.bump(c);
                self.temp.push(c);
                self.state = TokState::HexadecimalCharacterReferenceStart;
            }
            Some(c) if c.is_ascii_digit() => {
                self.state = TokState::DecimalCharacterReference;
            }
            _ => {
                self.err(ABSENCE_OF_DIGITS);
                self.flush_char_ref();
                self.state = self.return_state;
            }
        }
        Step::Continue
    }

    /// §13.2.5.81 Hexadecimal character reference start state.
    fn hexadecimal_character_reference_start(&mut self) -> Step {
        match next_char!(self) {
            Some(c) if c.is_ascii_hexdigit() => {
                self.state = TokState::HexadecimalCharacterReference;
            }
            _ => {
                self.err(ABSENCE_OF_DIGITS);
                self.flush_char_ref();
                self.state = self.return_state;
            }
        }
        Step::Continue
    }

    /// §13.2.5.82 Hexadecimal character reference state (`radix` 16) and
    /// §13.2.5.83 decimal character reference state (`radix` 10). The code
    /// saturates just above U+10FFFF so arbitrarily long digit runs cannot
    /// overflow.
    fn numeric_digits(&mut self, radix: u32) -> Step {
        match next_char!(self) {
            Some(c) if c.is_digit(radix) => {
                self.bump(c);
                if self.char_ref_code <= 0x10FFFF {
                    let digit = c.to_digit(radix).unwrap_or(0);
                    self.char_ref_code = self.char_ref_code * radix + digit;
                }
            }
            Some(';') => {
                self.bump(';');
                self.state = TokState::NumericCharacterReferenceEnd;
            }
            _ => {
                self.err(MISSING_SEMICOLON);
                self.state = TokState::NumericCharacterReferenceEnd;
            }
        }
        Step::Continue
    }

    /// §13.2.5.84 Numeric character reference end state.
    fn numeric_character_reference_end(&mut self) -> Step {
        let (c, error) = char_ref::resolve_numeric(self.char_ref_code);
        if let Some(code) = error {
            self.err_at_cursor(code);
        }
        self.temp.clear();
        self.temp.push(c);
        self.flush_char_ref();
        self.state = self.return_state;
        Step::Continue
    }
}
