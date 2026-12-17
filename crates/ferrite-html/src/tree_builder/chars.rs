//! Character tokens in every insertion mode and in foreign content (WHATWG
//! HTML §13.2.6.4.*, §13.2.6.5).
//!
//! The tokenizer coalesces character tokens into strings. The rules are
//! defined per character, and they only distinguish ASCII whitespace,
//! U+0000 NULL and everything else, so each handler consumes the longest
//! prefix whose characters it treats identically and reports how many bytes
//! it consumed. A handler that switches the insertion mode and asks for the
//! character to be reprocessed consumes nothing; the loop then dispatches
//! the same text again (re-running the tree construction dispatcher, as
//! "reprocess the token" does). All split points are ASCII bytes, hence
//! UTF-8 character boundaries.

use ferrite_dom::Document;

use super::stack::is_html_one_of;
use super::tags::is_html_whitespace;
use super::{InsertionMode, MAX_REPROCESS, TreeBuilder};

/// Length of the leading run of ASCII whitespace.
fn leading_whitespace(text: &str) -> usize {
    text.bytes().take_while(|&b| is_html_whitespace(b)).count()
}

/// Length of the leading run of non-whitespace characters.
fn leading_non_whitespace(text: &str) -> usize {
    text.bytes().take_while(|&b| !is_html_whitespace(b)).count()
}

/// Length of the leading run of U+0000.
fn leading_nuls(text: &str) -> usize {
    text.bytes().take_while(|&b| b == 0).count()
}

/// Length of the leading run of characters other than U+0000.
fn leading_non_nuls(text: &str) -> usize {
    text.bytes().take_while(|&b| b != 0).count()
}

fn has_non_whitespace(text: &str) -> bool {
    text.bytes().any(|b| !is_html_whitespace(b))
}

/// The suffix of `text` after `n` bytes (empty if out of range).
fn rest(text: &str, n: usize) -> &str {
    text.get(n..).unwrap_or("")
}

impl TreeBuilder {
    /// Process a run of character tokens through the tree construction
    /// dispatcher.
    pub(super) fn process_characters(&mut self, doc: &mut Document, text: &str) {
        self.process_characters_from(None, doc, text);
    }

    /// Process characters "using the rules for" `mode`: the first step uses
    /// `mode`'s rules; anything reprocessed goes through the dispatcher.
    pub(super) fn process_characters_in_mode(
        &mut self,
        mode: InsertionMode,
        doc: &mut Document,
        text: &str,
    ) {
        self.process_characters_from(Some(mode), doc, text);
    }

    fn process_characters_from(
        &mut self,
        mut first_mode: Option<InsertionMode>,
        doc: &mut Document,
        text: &str,
    ) {
        let mut text = text;
        let mut stalls = 0usize;
        while !text.is_empty() && !self.stopped {
            let consumed = match first_mode.take() {
                Some(mode) => self.chars_in_mode(mode, doc, text),
                None if self.chars_to_html(doc) => self.chars_in_mode(self.mode, doc, text),
                None => self.foreign_characters(doc, text),
            };
            if consumed == 0 {
                stalls += 1;
                if stalls > MAX_REPROCESS {
                    self.error("tree-builder-reprocess-limit");
                    return;
                }
            } else {
                stalls = 0;
            }
            text = rest(text, consumed);
        }
    }

    /// Characters in HTML content using the rules for `mode`. Returns the
    /// number of bytes consumed (0 = reprocess in the new insertion mode).
    fn chars_in_mode(&mut self, mode: InsertionMode, doc: &mut Document, text: &str) -> usize {
        use InsertionMode as M;
        let ws = leading_whitespace(text);
        match mode {
            M::Initial => {
                if ws > 0 {
                    return ws;
                }
                self.initial_anything_else(doc);
                0
            }
            M::BeforeHtml => {
                if ws > 0 {
                    return ws;
                }
                self.before_html_anything_else(doc);
                0
            }
            M::BeforeHead => {
                if ws > 0 {
                    return ws;
                }
                self.before_head_anything_else(doc);
                0
            }
            M::InHead => {
                if ws > 0 {
                    self.insert_text(doc, text.get(..ws).unwrap_or(""));
                    return ws;
                }
                self.in_head_anything_else(doc);
                0
            }
            M::InHeadNoscript => {
                if ws > 0 {
                    return self.chars_in_mode(M::InHead, doc, text);
                }
                self.in_head_noscript_anything_else(doc);
                0
            }
            M::AfterHead => {
                if ws > 0 {
                    self.insert_text(doc, text.get(..ws).unwrap_or(""));
                    return ws;
                }
                self.after_head_anything_else(doc);
                0
            }
            M::InBody | M::InCaption | M::InCell | M::InTemplate => {
                self.in_body_characters(doc, text)
            }
            M::Text => {
                self.insert_text(doc, text);
                text.len()
            }
            M::InTable | M::InTableBody | M::InRow => {
                if self.current_node().is_some_and(|n| {
                    is_html_one_of(
                        doc,
                        n,
                        &["table", "tbody", "template", "tfoot", "thead", "tr"],
                    )
                }) {
                    self.pending_table_text.clear();
                    self.pending_table_text_non_ws = false;
                    self.original_mode = self.mode;
                    self.mode = M::InTableText;
                    0
                } else {
                    // "Anything else": in body rules with foster parenting.
                    self.error("foster-parented-character-in-table");
                    self.foster_parenting = true;
                    let n = self.in_body_characters(doc, text);
                    self.foster_parenting = false;
                    n
                }
            }
            M::InTableText => {
                for (i, segment) in text.split('\0').enumerate() {
                    if i > 0 {
                        self.error("unexpected-null-character");
                    }
                    if !segment.is_empty() {
                        self.pending_table_text_non_ws |= has_non_whitespace(segment);
                        self.pending_table_text.push_str(segment);
                    }
                }
                text.len()
            }
            M::InColumnGroup => {
                if ws > 0 {
                    self.insert_text(doc, text.get(..ws).unwrap_or(""));
                    return ws;
                }
                if self.current_is(doc, "colgroup") {
                    self.pop(doc);
                    self.mode = M::InTable;
                    0
                } else {
                    self.error("unexpected-character-in-column-group");
                    leading_non_whitespace(text)
                }
            }
            M::AfterBody | M::AfterAfterBody => {
                if ws > 0 {
                    return self.in_body_characters(doc, text.get(..ws).unwrap_or(""));
                }
                self.error("unexpected-character-after-body");
                self.mode = M::InBody;
                0
            }
            M::InFrameset | M::AfterFrameset => {
                if ws > 0 {
                    self.insert_text(doc, text.get(..ws).unwrap_or(""));
                    return ws;
                }
                self.error("unexpected-character-in-frameset");
                leading_non_whitespace(text)
            }
            M::AfterAfterFrameset => {
                if ws > 0 {
                    return self.in_body_characters(doc, text.get(..ws).unwrap_or(""));
                }
                self.error("unexpected-character-after-frameset");
                leading_non_whitespace(text)
            }
        }
    }

    /// Characters in the "in body" insertion mode: U+0000 is a parse error
    /// and ignored; anything else reconstructs the active formatting
    /// elements and is inserted, non-whitespace also clearing frameset-ok.
    fn in_body_characters(&mut self, doc: &mut Document, text: &str) -> usize {
        let nuls = leading_nuls(text);
        if nuls > 0 {
            self.error("unexpected-null-character");
            return nuls;
        }
        let n = leading_non_nuls(text);
        let chunk = text.get(..n).unwrap_or("");
        self.reconstruct_active_formatting(doc);
        self.insert_text(doc, chunk);
        if has_non_whitespace(chunk) {
            self.frameset_ok = false;
        }
        n
    }

    /// Characters in foreign content (§13.2.6.5): U+0000 becomes U+FFFD with
    /// a parse error; non-whitespace clears frameset-ok.
    pub(super) fn foreign_characters(&mut self, doc: &mut Document, text: &str) -> usize {
        if text.contains('\0') {
            self.error("unexpected-null-character");
            let replaced = text.replace('\0', "\u{FFFD}");
            self.insert_text(doc, &replaced);
        } else {
            self.insert_text(doc, text);
        }
        if text.bytes().any(|b| b != 0 && !is_html_whitespace(b)) {
            self.frameset_ok = false;
        }
        text.len()
    }

    /// The length of the pending table character tokens (§13.2.6.4.10).
    pub(crate) fn pending_table_text_bytes(&self) -> usize {
        self.pending_table_text.len()
    }

    /// Leave "in table text": insert the pending table character tokens,
    /// foster-parenting them if any is not ASCII whitespace
    /// (§13.2.6.4.10 "Anything else").
    pub(super) fn flush_pending_table_text(&mut self, doc: &mut Document) {
        let text = std::mem::take(&mut self.pending_table_text);
        let non_ws = std::mem::take(&mut self.pending_table_text_non_ws);
        if text.is_empty() {
            return;
        }
        if non_ws {
            self.error("foster-parented-character-in-table");
            self.foster_parenting = true;
            let mut remaining = text.as_str();
            while !remaining.is_empty() {
                let n = self.in_body_characters(doc, remaining);
                if n == 0 {
                    break;
                }
                remaining = rest(remaining, n);
            }
            self.foster_parenting = false;
        } else {
            self.insert_text(doc, &text);
        }
    }
}
