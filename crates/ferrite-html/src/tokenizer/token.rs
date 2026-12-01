//! Tokens produced by the tokenizer (WHATWG HTML §13.2.5).

use ferrite_dom::Atom;

/// An attribute on a tag token. Names are ASCII-lowercased by the tokenizer;
/// duplicate attributes are dropped (keeping the first) with a parse error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagAttribute {
    pub name: Atom,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    /// ASCII-lowercased tag name.
    pub name: Atom,
    pub self_closing: bool,
    pub attrs: Vec<TagAttribute>,
}

impl Tag {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name.as_str() == name)
            .map(|a| a.value.as_str())
    }
}

/// DOCTYPE token. `None` means "missing" (distinct from the empty string).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doctype {
    pub name: Option<String>,
    pub public_id: Option<String>,
    pub system_id: Option<String>,
    pub force_quirks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Doctype(Doctype),
    StartTag(Tag),
    EndTag(Tag),
    Comment(String),
    /// A run of character tokens. The tokenizer coalesces adjacent characters;
    /// consumers that need per-character behaviour split the string. May
    /// contain U+0000 (the tree builder handles NULs per insertion mode).
    Characters(String),
    /// A processing instruction token (`<?target data?>`), WHATWG HTML
    /// §13.2.5.72–§13.2.5.76. `target` is never empty and is never an ASCII
    /// case-insensitive match for "xml" or "xml-stylesheet" (those become
    /// bogus comments). The tree builder inserts a `ProcessingInstruction`
    /// node wherever it would insert a comment.
    ProcessingInstruction {
        target: String,
        data: String,
    },
    Eof,
}

/// A parse error with its WHATWG error code (e.g. `"eof-in-tag"`) and the
/// 1-based line/column where it was detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub code: &'static str,
    pub line: u32,
    pub column: u32,
}
