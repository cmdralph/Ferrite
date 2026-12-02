//! The tokenizer's input stream: newline normalization and preprocessing
//! errors (WHATWG HTML §13.2.3.5), position tracking, and the bounded
//! lookahead the tokenizer states need.
//!
//! The stream is a growable `String` with a cursor (`pos`, a byte offset that
//! is always on a `char` boundary). States *peek* the next input character
//! and *bump* it once they decide to consume it; "reconsume" is simply not
//! bumping. Nothing is ever un-consumed, so line/column tracking only moves
//! forward.

use super::token::ParseError;

/// Result of looking at the next input character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Peek {
    Char(char),
    /// End of input has been signalled and every character is consumed.
    Eof,
    /// The buffer is exhausted but more input may still arrive.
    NeedMore,
}

/// Result of matching a fixed string against the upcoming input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lookahead {
    Match,
    NoMatch,
    /// The available input is a proper prefix of the pattern and more input
    /// may still arrive, so the question cannot be decided yet.
    NeedMore,
}

/// Compact the buffer once at least this many bytes are consumed (and the
/// consumed prefix is at least half the buffer), so long streaming documents
/// do not keep every byte alive.
const COMPACT_THRESHOLD: usize = 64 * 1024;

pub(super) const CONTROL_CHARACTER_IN_INPUT_STREAM: &str = "control-character-in-input-stream";
pub(super) const NONCHARACTER_IN_INPUT_STREAM: &str = "noncharacter-in-input-stream";

/// The preprocessing parse error for `c`, if any (§13.2.3.5): controls other
/// than ASCII whitespace and U+0000, and noncharacters. Surrogates cannot
/// occur in a Rust `str`, so `surrogate-in-input-stream` is never produced.
pub(super) fn preprocessing_error(c: char) -> Option<&'static str> {
    let cp = u32::from(c);
    if matches!(cp, 0x01..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F..=0x9F) {
        Some(CONTROL_CHARACTER_IN_INPUT_STREAM)
    } else if is_noncharacter(cp) {
        Some(NONCHARACTER_IN_INPUT_STREAM)
    } else {
        None
    }
}

/// Infra "noncharacter": U+FDD0..U+FDEF and the last two code points of every
/// plane.
pub(super) fn is_noncharacter(cp: u32) -> bool {
    (0xFDD0..=0xFDEF).contains(&cp) || (cp <= 0x10FFFF && (cp & 0xFFFE) == 0xFFFE)
}

/// Column width of `c`: its length in UTF-16 code units (1 or 2).
#[inline]
fn utf16_width(c: char) -> u32 {
    if u32::from(c) > 0xFFFF { 2 } else { 1 }
}

/// ASCII bytes that are preprocessing errors (the ASCII subset of
/// [`preprocessing_error`]).
#[inline]
fn is_problem_ascii(b: u8) -> bool {
    matches!(b, 0x01..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F)
}

/// Appends `s` to `out` with CR LF and lone CR normalized to LF
/// (§13.2.3.5 "normalize newlines"). Returns true if `s` ends with a CR, in
/// which case a LF at the start of the following text belongs to that pair.
fn normalize_newlines_into(s: &str, out: &mut String) -> bool {
    let mut rest = s;
    loop {
        match rest.find('\r') {
            None => {
                out.push_str(rest);
                return false;
            }
            Some(i) => {
                out.push_str(rest.get(..i).unwrap_or(""));
                out.push('\n');
                let after = rest.get(i + 1..).unwrap_or("");
                if after.is_empty() {
                    return true;
                }
                rest = after.strip_prefix('\n').unwrap_or(after);
            }
        }
    }
}

/// Whether the preprocessing error of the character at `at` is still to be
/// reported (it was not checked before; see [`Input`]'s `suppress`).
fn first_sighting(at: usize, checked: usize, suppress: &mut Vec<usize>) -> bool {
    if at < checked {
        return false;
    }
    match suppress.iter().position(|&s| s == at) {
        Some(i) => {
            suppress.swap_remove(i);
            false
        }
        None => true,
    }
}

#[derive(Debug)]
pub(super) struct Input {
    buf: String,
    /// Byte offset of the next input character.
    pos: usize,
    /// 1-based line/column of the next input character. Columns count
    /// UTF-16 code units (an astral character is two columns), the
    /// convention of the html5lib suite and of JavaScript source positions.
    line: u32,
    col: u32,
    /// Position of the character most recently peeked (the "current input
    /// character" that state errors are reported at).
    cur_line: u32,
    cur_col: u32,
    /// Every character starting before this offset has had its
    /// preprocessing errors reported. Monotonic except across
    /// [`Input::insert`].
    checked: usize,
    /// Offsets (at or after `checked`) of characters that were already
    /// checked before [`Input::insert`] moved them, so their errors are not
    /// reported twice. Almost always empty.
    suppress: Vec<usize>,
    /// The last fed chunk ended with CR: drop a LF that starts the next one.
    skip_lf: bool,
    ended: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            buf: String::new(),
            pos: 0,
            line: 1,
            col: 1,
            cur_line: 1,
            cur_col: 1,
            checked: 0,
            suppress: Vec::new(),
            skip_lf: false,
            ended: false,
        }
    }
}

impl Input {
    /// Appends a chunk of the input stream, normalizing newlines across chunk
    /// boundaries. Input after [`Input::end`] is ignored.
    pub(super) fn push(&mut self, chunk: &str) {
        if self.ended {
            tracing::warn!("HTML tokenizer: input fed after end of input was ignored");
            return;
        }
        let mut chunk = chunk;
        if chunk.is_empty() {
            return;
        }
        if self.skip_lf {
            self.skip_lf = false;
            chunk = chunk.strip_prefix('\n').unwrap_or(chunk);
        }
        self.compact();
        self.skip_lf = normalize_newlines_into(chunk, &mut self.buf);
    }

    /// Inserts text immediately before the next input character
    /// (`document.write`). The inserted text is newline-normalized on its own.
    pub(super) fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut normalized = String::with_capacity(text.len());
        normalize_newlines_into(text, &mut normalized);
        if !self.buf.is_char_boundary(self.pos) {
            // Unreachable by construction (`pos` only advances by whole
            // characters); refuse rather than corrupt the buffer.
            tracing::error!("HTML tokenizer: cursor not on a char boundary; insert dropped");
            return;
        }
        let pos = self.pos;
        let len = normalized.len();
        for offset in &mut self.suppress {
            if *offset >= pos {
                *offset += len;
            }
        }
        if self.checked > pos {
            // The character at the cursor was already checked; it moves to
            // just after the inserted text.
            self.suppress.push(pos + len);
        }
        self.checked = pos;
        self.buf.insert_str(self.pos, &normalized);
    }

    pub(super) fn end(&mut self) {
        self.ended = true;
        self.skip_lf = false;
    }

    pub(super) fn is_ended(&self) -> bool {
        self.ended
    }

    /// 1-based (line, column) of the next input character.
    pub(super) fn position(&self) -> (u32, u32) {
        (self.line, self.col)
    }

    /// 1-based (line, column) of the most recently peeked character.
    pub(super) fn current_position(&self) -> (u32, u32) {
        (self.cur_line, self.cur_col)
    }

    /// The unconsumed input that has arrived so far.
    pub(super) fn rest(&self) -> &str {
        self.buf.get(self.pos..).unwrap_or("")
    }

    /// Drops the consumed prefix of the buffer when it is large.
    fn compact(&mut self) {
        let pos = self.pos;
        if pos < COMPACT_THRESHOLD || pos < self.buf.len() / 2 || !self.buf.is_char_boundary(pos) {
            return;
        }
        self.buf.drain(..pos);
        self.pos = 0;
        self.checked = self.checked.saturating_sub(pos);
        self.suppress
            .retain_mut(|offset| match offset.checked_sub(pos) {
                Some(shifted) => {
                    *offset = shifted;
                    true
                }
                None => false,
            });
    }

    /// Looks at the next input character without consuming it, reporting its
    /// preprocessing error the first time it is seen.
    pub(super) fn peek(&mut self, errors: &mut Vec<ParseError>) -> Peek {
        self.cur_line = self.line;
        self.cur_col = self.col;
        match self.rest().chars().next() {
            Some(c) => {
                let at = self.pos;
                if let Some(code) = preprocessing_error(c)
                    && first_sighting(at, self.checked, &mut self.suppress)
                {
                    super::record_error(
                        errors,
                        ParseError {
                            code,
                            line: self.line,
                            column: self.col,
                        },
                    );
                }
                self.checked = self.checked.max(at + c.len_utf8());
                Peek::Char(c)
            }
            None if self.ended => Peek::Eof,
            None => Peek::NeedMore,
        }
    }

    /// Consumes `c`, which must be the character just peeked.
    #[inline]
    pub(super) fn bump(&mut self, c: char) {
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line = self.line.saturating_add(1);
            self.col = 1;
        } else {
            self.col = self.col.saturating_add(utf16_width(c));
        }
        self.checked = self.checked.max(self.pos);
    }

    /// Consumes `n` upcoming bytes that the caller has verified (through
    /// [`Input::lookahead`] or entity matching) to be ASCII and not LF; such
    /// characters never carry preprocessing errors.
    pub(super) fn bump_ascii(&mut self, n: usize) {
        let n = n.min(self.buf.len().saturating_sub(self.pos));
        self.pos += n;
        self.col = self
            .col
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
        self.checked = self.checked.max(self.pos);
    }

    /// Matches `pat` (ASCII) against the upcoming input, optionally ASCII
    /// case-insensitively, without consuming anything.
    pub(super) fn lookahead(&self, pat: &str, case_insensitive: bool) -> Lookahead {
        let rest = self.rest().as_bytes();
        let pat = pat.as_bytes();
        let all_eq = rest.iter().zip(pat.iter()).all(|(&a, &b)| {
            if case_insensitive {
                a.eq_ignore_ascii_case(&b)
            } else {
                a == b
            }
        });
        if !all_eq {
            Lookahead::NoMatch
        } else if rest.len() >= pat.len() {
            Lookahead::Match
        } else if self.ended {
            Lookahead::NoMatch
        } else {
            Lookahead::NeedMore
        }
    }

    /// Fast path: consumes a run of characters up to (not including) the
    /// first ASCII byte for which `stop` returns true, or the end of the
    /// buffered input, appending the run to `out` (ASCII-lowercased if
    /// `lowercase`). Preprocessing errors inside the run are reported in
    /// order. `stop` must return true for `\0` wherever U+0000 needs special
    /// handling; it is never consulted for non-ASCII bytes.
    #[inline]
    pub(super) fn scan_into<F: Fn(u8) -> bool>(
        &mut self,
        stop: F,
        errors: &mut Vec<ParseError>,
        out: &mut String,
        lowercase: bool,
    ) {
        let start = self.pos;
        let mut i = start;
        let mut line = self.line;
        let mut col = self.col;
        let checked = self.checked;
        let suppress = &mut self.suppress;
        let mut problem = |at: usize, code: &'static str, line: u32, column: u32| {
            if first_sighting(at, checked, suppress) {
                super::record_error(errors, ParseError { code, line, column });
            }
        };
        let bytes = self.buf.as_bytes();
        while let Some(&b) = bytes.get(i) {
            if b < 0x80 {
                if stop(b) {
                    break;
                }
                if b == b'\n' {
                    line = line.saturating_add(1);
                    col = 1;
                } else {
                    if is_problem_ascii(b) {
                        problem(i, CONTROL_CHARACTER_IN_INPUT_STREAM, line, col);
                    }
                    col = col.saturating_add(1);
                }
                i += 1;
            } else {
                let Some(c) = self.buf.get(i..).and_then(|s| s.chars().next()) else {
                    break;
                };
                if let Some(code) = preprocessing_error(c) {
                    problem(i, code, line, col);
                }
                col = col.saturating_add(utf16_width(c));
                i += c.len_utf8();
            }
        }
        if i == start {
            return;
        }
        let run = self.buf.get(start..i).unwrap_or("");
        let from = out.len();
        out.push_str(run);
        if lowercase && let Some(appended) = out.get_mut(from..) {
            appended.make_ascii_lowercase();
        }
        self.pos = i;
        self.line = line;
        self.col = col;
        self.checked = self.checked.max(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(chunks: &[&str]) -> String {
        let mut input = Input::default();
        for c in chunks {
            input.push(c);
        }
        input.end();
        input.rest().to_string()
    }

    #[test]
    fn newline_normalization_across_chunks() {
        assert_eq!(collect(&["a\r\nb"]), "a\nb");
        assert_eq!(collect(&["a\r", "\nb"]), "a\nb");
        assert_eq!(collect(&["a\r", "", "\nb"]), "a\nb");
        assert_eq!(collect(&["a\r", "\n", "\nb"]), "a\n\nb");
        assert_eq!(collect(&["a\r\r\n\r"]), "a\n\n\n");
        assert_eq!(collect(&["\r", "\r", "\n"]), "\n\n");
        assert_eq!(collect(&["\n\r"]), "\n\n");
    }

    #[test]
    fn insert_before_checked_char_reports_once() {
        let mut input = Input::default();
        let mut errors = Vec::new();
        input.push("\u{1}");
        assert_eq!(input.peek(&mut errors), Peek::Char('\u{1}'));
        assert_eq!(errors.len(), 1);
        input.insert("\u{2}a");
        assert_eq!(input.peek(&mut errors), Peek::Char('\u{2}'));
        input.bump('\u{2}');
        let mut out = String::new();
        input.scan_into(|_| false, &mut errors, &mut out, false);
        assert_eq!(out, "a\u{1}");
        let cols: Vec<u32> = errors.iter().map(|e| e.column).collect();
        assert_eq!(
            cols,
            vec![1, 1],
            "the moved U+0001 must not be reported again"
        );
        input.end();
        assert_eq!(input.peek(&mut errors), Peek::Eof);
        assert_eq!(input.position(), (1, 4));
    }

    #[test]
    fn repeated_inserts_before_checked_chars_report_once() {
        let mut input = Input::default();
        let mut errors = Vec::new();
        input.push("\u{1}");
        assert_eq!(input.peek(&mut errors), Peek::Char('\u{1}'));
        input.insert("\u{2}");
        assert_eq!(input.peek(&mut errors), Peek::Char('\u{2}'));
        input.insert("\u{3}");
        let mut out = String::new();
        input.scan_into(|_| false, &mut errors, &mut out, false);
        assert_eq!(out, "\u{3}\u{2}\u{1}");
        assert_eq!(errors.len(), 3);
    }

    #[test]
    fn noncharacters() {
        assert!(is_noncharacter(0xFDD0));
        assert!(is_noncharacter(0xFFFE));
        assert!(is_noncharacter(0x10FFFF));
        assert!(is_noncharacter(0x1FFFE));
        assert!(!is_noncharacter(0xFFFD));
        assert!(!is_noncharacter(0x10000));
    }

    #[test]
    fn lookahead_states() {
        let mut input = Input::default();
        input.push("DOC");
        assert_eq!(input.lookahead("doctype", true), Lookahead::NeedMore);
        assert_eq!(input.lookahead("doctype", false), Lookahead::NoMatch);
        input.push("TYPE html");
        assert_eq!(input.lookahead("doctype", true), Lookahead::Match);
        input.end();
        assert_eq!(input.lookahead("DOCTYPE html>", false), Lookahead::NoMatch);
    }
}
