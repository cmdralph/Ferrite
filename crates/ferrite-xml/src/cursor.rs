//! A position in one entity's text, with the small lexical helpers every
//! production uses. Tokens never span entities (see `parser`), so each
//! token is read with one cursor.

use crate::chars::{is_name_char, is_name_start_char, is_space_byte};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Cur<'t> {
    pub s: &'t str,
    /// Byte offset into `s`, always on a character boundary.
    pub i: usize,
}

impl<'t> Cur<'t> {
    pub fn new(s: &'t str, i: usize) -> Self {
        Self {
            s,
            i: i.min(s.len()),
        }
    }

    pub fn rest(&self) -> &'t str {
        self.s.get(self.i..).unwrap_or("")
    }

    pub fn eof(&self) -> bool {
        self.i >= self.s.len()
    }

    pub fn peek_byte(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    pub fn starts_with(&self, p: &str) -> bool {
        self.rest().starts_with(p)
    }

    /// Consume `p` if the input continues with it.
    pub fn eat(&mut self, p: &str) -> bool {
        if self.starts_with(p) {
            self.i += p.len();
            true
        } else {
            false
        }
    }

    /// Skip `S` (production \[3\]); whether anything was skipped.
    pub fn skip_s(&mut self) -> bool {
        let start = self.i;
        while self.peek_byte().is_some_and(is_space_byte) {
            self.i += 1;
        }
        self.i > start
    }

    /// Consume a `Name` (production \[5\]).
    pub fn name(&mut self) -> Option<&'t str> {
        let rest = self.rest();
        let mut chars = rest.char_indices();
        let (_, first) = chars.next()?;
        if !is_name_start_char(first) {
            return None;
        }
        let end = chars
            .find(|&(_, c)| !is_name_char(c))
            .map_or(rest.len(), |(i, _)| i);
        self.i += end;
        rest.get(..end)
    }

    /// Consume an `Nmtoken` (production \[7\]).
    pub fn nmtoken(&mut self) -> Option<&'t str> {
        let rest = self.rest();
        let end = rest
            .char_indices()
            .find(|&(_, c)| !is_name_char(c))
            .map_or(rest.len(), |(i, _)| i);
        if end == 0 {
            return None;
        }
        self.i += end;
        rest.get(..end)
    }

    /// Consume up to and including the next `pat`; the text before it.
    pub fn until(&mut self, pat: &str) -> Option<&'t str> {
        let rest = self.rest();
        let at = rest.find(pat)?;
        self.i += at + pat.len();
        rest.get(..at)
    }
}
