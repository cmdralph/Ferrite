//! [`LineEditor`]: the address bar's editing model, a pure single-line text
//! buffer with a selection, IME composition (marked text), word movement,
//! undo/redo and clipboard helpers. It has no GPUI dependency, so every
//! behaviour is unit-tested here; `address_bar.rs` is a thin view on top.
//!
//! Offsets are UTF-8 byte offsets into [`LineEditor::text`] and always lie on
//! `char` boundaries (caret movement additionally stops only at extended
//! grapheme cluster boundaries, UAX #29). Platform text services speak
//! UTF-16, so conversions are provided ([`LineEditor::offset_to_utf16`] and
//! friends) that clamp hostile input instead of panicking.
//!
//! Word movement follows the two platform conventions: macOS (Option+arrow)
//! moves to the *end* of the next word and the *start* of the previous one,
//! skipping punctuation; Windows and Linux (Ctrl+arrow) move to the *start*
//! of the next word, treating runs of punctuation as words of their own
//! ([`WordStyle`]).

use std::collections::VecDeque;
use std::ops::Range;

use unicode_segmentation::GraphemeCursor;

/// Longest text the editor holds, in bytes. Longer insertions are truncated
/// (on a `char` boundary): shaping a multi-megabyte line every frame would
/// stall the UI, and no address-bar input needs more.
pub const MAX_LEN: usize = 32 * 1024;

/// Undo snapshots kept (the oldest are dropped).
pub const MAX_UNDO: usize = 100;

/// Bytes of input [`sanitize_single_line`] examines.
pub const MAX_SANITIZE_INPUT: usize = 4 * MAX_LEN;

/// Word-movement convention (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordStyle {
    /// Option+Left/Right on macOS: previous word start / next word end.
    MacOs,
    /// Ctrl+Left/Right on Windows and Linux: previous / next word start,
    /// punctuation runs count as words.
    Windows,
}

impl WordStyle {
    /// The convention of the platform this binary was built for.
    pub fn platform() -> Self {
        if cfg!(target_os = "macos") {
            WordStyle::MacOs
        } else {
            WordStyle::Windows
        }
    }
}

/// A caret movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// One grapheme cluster left.
    Left,
    /// One grapheme cluster right.
    Right,
    /// One word left.
    WordLeft(WordStyle),
    /// One word right.
    WordRight(WordStyle),
    /// To the start of the line (Home, Cmd+Left).
    LineStart,
    /// To the end of the line (End, Cmd+Right).
    LineEnd,
}

/// Character classes for word movement and double-click selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punctuation,
}

fn class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punctuation
    }
}

/// What the last edit was, to group consecutive typing into one undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    /// Typed text that may be extended by more typing at its end.
    Typing,
    /// Backspace/Delete of single graphemes.
    Deleting,
    /// An IME composition in progress (one undo step for the whole
    /// composition, however many updates it receives).
    Composing,
    /// Anything else (paste, cut, word deletion): never merged.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    text: String,
    anchor: usize,
    head: usize,
}

/// A single-line editable text with a selection. See the module docs.
#[derive(Clone, Debug, Default)]
pub struct LineEditor {
    text: String,
    /// Where the selection started; the fixed end.
    anchor: usize,
    /// Where the caret is; the moving end.
    head: usize,
    /// The IME composition range, if any.
    marked: Option<Range<usize>>,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    /// The last edit and the caret position right after it, for undo
    /// grouping (a caret that moved in between starts a new group).
    last_edit: Option<(EditKind, usize)>,
}

/// Remove characters that cannot appear in a single-line field: line breaks
/// together with the whitespace around them are dropped entirely (so a URL
/// wrapped over several lines pastes as one URL, as Chromium's omnibox does
/// with `CollapseWhitespace(text, true)`), tabs become spaces, and other C0/C1
/// controls are removed.
///
/// Only the first [`MAX_SANITIZE_INPUT`] bytes are examined: the editor
/// keeps at most [`MAX_LEN`] bytes anyway, and a multi-megabyte clipboard or
/// URL must not cost the UI thread more than that.
pub fn sanitize_single_line(text: &str) -> String {
    let text = truncate_to(text, MAX_SANITIZE_INPUT);
    let mut out = String::with_capacity(text.len().min(MAX_LEN));
    // Whitespace seen since the last non-whitespace char; dropped if it
    // contains a line break.
    let mut pending = String::new();
    let mut pending_has_break = false;
    for c in text.chars() {
        match c {
            '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                pending_has_break = true;
                continue;
            }
            // Tabs and other control whitespace (VT, FF, ...) become spaces.
            c if c.is_whitespace() => {
                pending.push(if c.is_control() { ' ' } else { c });
                continue;
            }
            c if c.is_control() => continue,
            _ => {}
        }
        if !pending_has_break {
            out.push_str(&pending);
        }
        pending.clear();
        pending_has_break = false;
        out.push(c);
    }
    if !pending_has_break {
        out.push_str(&pending);
    }
    out
}

/// The longest prefix of `text` that is at most `max` bytes, cut on a `char`
/// boundary.
fn truncate_to(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

impl LineEditor {
    /// An empty editor.
    pub fn new() -> Self {
        Self::default()
    }

    /// An editor holding `text` (sanitized and truncated to [`MAX_LEN`]),
    /// with the caret at the end and no undo history.
    pub fn with_text(text: &str) -> Self {
        let mut editor = Self::new();
        editor.set_text(text);
        editor
    }

    /// Replace the whole text (sanitized, truncated to [`MAX_LEN`]), put the
    /// caret at the end and clear the undo history and any composition.
    pub fn set_text(&mut self, text: &str) {
        let clean = sanitize_single_line(text);
        self.text = truncate_to(&clean, MAX_LEN).to_owned();
        self.anchor = self.text.len();
        self.head = self.text.len();
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.last_edit = None;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// The caret (moving end of the selection).
    pub fn cursor(&self) -> usize {
        self.head
    }

    /// The fixed end of the selection.
    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// The selection as an ordered range (empty when there is only a caret).
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Whether the caret is at the start of the selection.
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn has_selection(&self) -> bool {
        self.anchor != self.head
    }

    pub fn selected_text(&self) -> &str {
        self.text.get(self.selection()).unwrap_or("")
    }

    /// Whether everything is selected (an empty text counts).
    pub fn is_all_selected(&self) -> bool {
        self.selection() == (0..self.text.len())
    }

    /// The IME composition range.
    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    // --- offsets --------------------------------------------------------

    /// `offset` clamped to the text and moved back to a `char` boundary.
    pub fn clamp_offset(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while offset > 0 && !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn clamp_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.clamp_offset(range.start);
        let end = self.clamp_offset(range.end);
        start.min(end)..start.max(end)
    }

    /// The grapheme cluster boundary before `offset` (0 at the start).
    pub fn prev_grapheme(&self, offset: usize) -> usize {
        let offset = self.clamp_offset(offset);
        let mut cursor = GraphemeCursor::new(offset, self.text.len(), true);
        match cursor.prev_boundary(&self.text, 0) {
            Ok(Some(b)) => b,
            Ok(None) => 0,
            // Only reachable with partial chunks; we always pass the whole
            // text. Fall back to the previous `char`.
            Err(_) => self.prev_char(offset),
        }
    }

    /// The grapheme cluster boundary after `offset` (the length at the end).
    pub fn next_grapheme(&self, offset: usize) -> usize {
        let offset = self.clamp_offset(offset);
        let mut cursor = GraphemeCursor::new(offset, self.text.len(), true);
        match cursor.next_boundary(&self.text, 0) {
            Ok(Some(b)) => b,
            Ok(None) => self.text.len(),
            Err(_) => self.next_char(offset),
        }
    }

    fn prev_char(&self, offset: usize) -> usize {
        self.text
            .get(..offset)
            .and_then(|s| s.char_indices().next_back())
            .map_or(0, |(i, _)| i)
    }

    fn next_char(&self, offset: usize) -> usize {
        self.text
            .get(offset..)
            .and_then(|s| s.chars().next())
            .map_or(self.text.len(), |c| offset + c.len_utf8())
    }

    fn char_before(&self, offset: usize) -> Option<char> {
        self.text.get(..offset)?.chars().next_back()
    }

    fn char_after(&self, offset: usize) -> Option<char> {
        self.text.get(offset..)?.chars().next()
    }

    /// Skip backwards over chars while `keep` holds.
    fn skip_back(&self, mut offset: usize, keep: impl Fn(CharClass) -> bool) -> usize {
        while let Some(c) = self.char_before(offset) {
            if !keep(class(c)) {
                break;
            }
            offset -= c.len_utf8();
        }
        offset
    }

    /// Skip forwards over chars while `keep` holds.
    fn skip_forward(&self, mut offset: usize, keep: impl Fn(CharClass) -> bool) -> usize {
        while let Some(c) = self.char_after(offset) {
            if !keep(class(c)) {
                break;
            }
            offset += c.len_utf8();
        }
        offset
    }

    /// Where a word movement to the left from `offset` lands.
    pub fn word_left(&self, offset: usize, style: WordStyle) -> usize {
        let offset = self.clamp_offset(offset);
        match style {
            WordStyle::MacOs => {
                let o = self.skip_back(offset, |c| c != CharClass::Word);
                self.skip_back(o, |c| c == CharClass::Word)
            }
            WordStyle::Windows => {
                let o = self.skip_back(offset, |c| c == CharClass::Whitespace);
                match self.char_before(o).map(class) {
                    Some(k) => self.skip_back(o, |c| c == k),
                    None => o,
                }
            }
        }
    }

    /// Where a word movement to the right from `offset` lands.
    pub fn word_right(&self, offset: usize, style: WordStyle) -> usize {
        let offset = self.clamp_offset(offset);
        match style {
            WordStyle::MacOs => {
                let o = self.skip_forward(offset, |c| c != CharClass::Word);
                self.skip_forward(o, |c| c == CharClass::Word)
            }
            WordStyle::Windows => {
                let o = match self.char_after(offset).map(class) {
                    Some(CharClass::Whitespace) | None => offset,
                    Some(k) => self.skip_forward(offset, |c| c == k),
                };
                self.skip_forward(o, |c| c == CharClass::Whitespace)
            }
        }
    }

    /// The word (or whitespace run, or punctuation run) around `offset`, for
    /// double-click selection.
    pub fn word_range_at(&self, offset: usize) -> Range<usize> {
        let offset = self.clamp_offset(offset);
        let Some(k) = self
            .char_after(offset)
            .or_else(|| self.char_before(offset))
            .map(class)
        else {
            return offset..offset;
        };
        // At the end of the text the class comes from the char before.
        let start = self.skip_back(offset, |c| c == k);
        let end = self.skip_forward(offset, |c| c == k);
        start..end
    }

    fn motion_target(&self, motion: Motion) -> usize {
        match motion {
            Motion::Left => self.prev_grapheme(self.head),
            Motion::Right => self.next_grapheme(self.head),
            Motion::WordLeft(style) => self.word_left(self.head, style),
            Motion::WordRight(style) => self.word_right(self.head, style),
            Motion::LineStart => 0,
            Motion::LineEnd => self.text.len(),
        }
    }

    // --- selection ------------------------------------------------------

    /// Move the caret. With `extend`, the selection grows from its anchor;
    /// without, a non-empty selection collapses (Left/Right collapse to the
    /// selection's edge, as every platform text field does).
    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        let target = if !extend && self.has_selection() {
            match motion {
                Motion::Left => self.selection().start,
                Motion::Right => self.selection().end,
                _ => self.motion_target(motion),
            }
        } else {
            self.motion_target(motion)
        };
        self.move_to(target, extend);
    }

    /// Put the caret at `offset`, extending the selection if `extend`.
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.clamp_offset(offset);
        self.head = offset;
        if !extend {
            self.anchor = offset;
        }
        self.break_undo_group();
    }

    /// Select `range` with the caret at its end (or start if `reversed`).
    pub fn set_selection(&mut self, range: Range<usize>, reversed: bool) {
        let range = self.clamp_range(range);
        if reversed {
            self.anchor = range.end;
            self.head = range.start;
        } else {
            self.anchor = range.start;
            self.head = range.end;
        }
        self.break_undo_group();
    }

    pub fn select_all(&mut self) {
        self.set_selection(0..self.text.len(), false);
    }

    /// Select the word at `offset` (double click).
    pub fn select_word_at(&mut self, offset: usize) {
        let range = self.word_range_at(offset);
        self.set_selection(range, false);
    }

    /// Extend a word-granular selection (double-click drag) to cover
    /// `original` (the word first double-clicked) and the word at `offset`.
    pub fn select_words_to(&mut self, original: Range<usize>, offset: usize) {
        let original = self.clamp_range(original);
        let word = self.word_range_at(offset);
        if word.start < original.start {
            self.anchor = original.end;
            self.head = word.start;
        } else {
            self.anchor = original.start;
            self.head = word.end.max(original.end);
        }
        self.break_undo_group();
    }

    fn break_undo_group(&mut self) {
        self.last_edit = None;
    }

    // --- editing --------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            head: self.head,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.text = s.text;
        self.anchor = self.clamp_offset(s.anchor);
        self.head = self.clamp_offset(s.head);
        self.marked = None;
        self.last_edit = None;
    }

    /// Record the state before an edit of `kind`, unless it continues the
    /// previous edit's group.
    fn begin_edit(&mut self, kind: EditKind) {
        let continues = matches!(
            (self.last_edit, kind),
            (Some((EditKind::Typing, at)), EditKind::Typing)
                | (Some((EditKind::Deleting, at)), EditKind::Deleting)
                if at == self.head && !self.has_selection()
        ) || matches!(
            (self.last_edit, kind),
            (Some((EditKind::Composing, _)), EditKind::Composing)
        );
        if !continues {
            if self.undo.len() >= MAX_UNDO {
                self.undo.pop_front();
            }
            let snapshot = self.snapshot();
            self.undo.push_back(snapshot);
        }
        self.redo.clear();
    }

    fn end_edit(&mut self, kind: EditKind) {
        self.last_edit = Some((kind, self.head));
    }

    /// Replace `range` with `text` (already sanitized), truncating `text` so
    /// the result fits [`MAX_LEN`]. Returns the inserted byte length. Clears
    /// the composition.
    fn splice(&mut self, range: Range<usize>, text: &str) -> usize {
        let range = self.clamp_range(range);
        let room = MAX_LEN.saturating_sub(self.text.len() - range.len());
        let text = truncate_to(text, room);
        self.text.replace_range(range.clone(), text);
        let caret = range.start + text.len();
        self.anchor = caret;
        self.head = caret;
        self.marked = None;
        text.len()
    }

    /// Type or paste `text` over the selection (or the composition, if one
    /// is active). Line breaks and control characters are removed first
    /// ([`sanitize_single_line`]).
    pub fn insert(&mut self, text: &str) {
        let clean = sanitize_single_line(text);
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        if clean.is_empty() && range.is_empty() {
            return;
        }
        let composing = self.marked.is_some();
        let single = !composing && clean.chars().count() == 1 && !self.has_selection();
        let kind = if composing {
            EditKind::Composing
        } else if single {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        self.begin_edit(kind);
        self.splice(range, &clean);
        self.end_edit(if single {
            EditKind::Typing
        } else {
            EditKind::Other
        });
    }

    /// Paste text from the clipboard: like [`Self::insert`], never merged
    /// with typing into one undo step.
    pub fn paste(&mut self, text: &str) {
        let clean = sanitize_single_line(text);
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        if clean.is_empty() && range.is_empty() {
            return;
        }
        self.begin_edit(EditKind::Other);
        self.splice(range, &clean);
        self.end_edit(EditKind::Other);
    }

    /// Delete `range` as one edit of `kind`. Returns false if nothing was
    /// deleted.
    fn delete_range(&mut self, range: Range<usize>, kind: EditKind) -> bool {
        let range = self.clamp_range(range);
        if range.is_empty() {
            return false;
        }
        self.begin_edit(kind);
        self.splice(range, "");
        self.end_edit(kind);
        true
    }

    /// Delete the selection, or the grapheme before the caret. Returns false
    /// if there was nothing to delete (the view plays the system bell).
    pub fn backspace(&mut self) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        let start = self.prev_grapheme(self.head);
        self.delete_range(start..self.head, EditKind::Deleting)
    }

    /// Delete the selection, or the grapheme after the caret.
    pub fn delete_forward(&mut self) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        let end = self.next_grapheme(self.head);
        self.delete_range(self.head..end, EditKind::Deleting)
    }

    /// Delete the selection, or back to the previous word boundary.
    pub fn delete_word_backward(&mut self, style: WordStyle) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        let start = self.word_left(self.head, style);
        self.delete_range(start..self.head, EditKind::Other)
    }

    /// Delete the selection, or forward to the next word boundary.
    pub fn delete_word_forward(&mut self, style: WordStyle) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        let end = self.word_right(self.head, style);
        self.delete_range(self.head..end, EditKind::Other)
    }

    /// Delete the selection, or everything before the caret (Cmd+Backspace).
    pub fn delete_to_line_start(&mut self) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        self.delete_range(0..self.head, EditKind::Other)
    }

    /// Delete the selection, or everything after the caret.
    pub fn delete_to_line_end(&mut self) -> bool {
        if self.has_selection() {
            return self.delete_range(self.selection(), EditKind::Other);
        }
        self.delete_range(self.head..self.text.len(), EditKind::Other)
    }

    /// The selected text for the clipboard (`None` when nothing is selected).
    pub fn copy(&self) -> Option<String> {
        self.has_selection()
            .then(|| self.selected_text().to_owned())
    }

    /// Remove the selection and return it for the clipboard.
    pub fn cut(&mut self) -> Option<String> {
        let text = self.copy()?;
        self.delete_range(self.selection(), EditKind::Other);
        Some(text)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undo the last edit group. Returns false if there is none.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop_back() else {
            return false;
        };
        let current = self.snapshot();
        self.redo.push(current);
        self.restore(previous);
        true
    }

    /// Redo the last undone edit group. Returns false if there is none.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        if self.undo.len() >= MAX_UNDO {
            self.undo.pop_front();
        }
        let current = self.snapshot();
        self.undo.push_back(current);
        self.restore(next);
        true
    }

    // --- IME (platform input handler) -----------------------------------

    /// Replace `range` (or the composition, or the selection) with committed
    /// `text`, ending any composition (`insertText:` on macOS).
    pub fn replace_range(&mut self, range: Option<Range<usize>>, text: &str) {
        let clean = sanitize_single_line(text);
        let range = range
            .map(|r| self.clamp_range(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let composing = self.marked.is_some();
        if clean.is_empty() && range.is_empty() && !composing {
            return;
        }
        let single = !composing && clean.chars().count() == 1 && range.is_empty();
        self.begin_edit(if composing {
            EditKind::Composing
        } else if single {
            EditKind::Typing
        } else {
            EditKind::Other
        });
        self.splice(range, &clean);
        self.end_edit(if single {
            EditKind::Typing
        } else {
            EditKind::Other
        });
    }

    /// Replace `range` (or the composition, or the selection) with
    /// uncommitted composition `text` and mark it (`setMarkedText:`).
    /// `selected` is the selection within the new text, in bytes relative to
    /// its start; `None` puts the caret after it.
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let clean = sanitize_single_line(text);
        let range = range
            .map(|r| self.clamp_range(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        self.begin_edit(EditKind::Composing);
        let start = range.start;
        let inserted = self.splice(range, &clean);
        self.marked = (inserted > 0).then(|| start..start + inserted);
        if let Some(sel) = selected {
            let a = self.clamp_offset(start + sel.start.min(inserted));
            let b = self.clamp_offset(start + sel.end.min(inserted));
            self.anchor = a.min(b);
            self.head = a.max(b);
        }
        self.end_edit(EditKind::Composing);
    }

    /// End the composition, keeping its text (`unmarkText`).
    pub fn unmark(&mut self) {
        self.marked = None;
        self.last_edit = None;
    }

    /// UTF-8 `offset` → UTF-16 code units from the start (clamped).
    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        let offset = self.clamp_offset(offset);
        self.text
            .get(..offset)
            .map_or(0, |s| s.encode_utf16().count())
    }

    /// UTF-16 `offset` → UTF-8 offset (clamped to the text; an offset inside
    /// a surrogate pair moves past that character).
    pub fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf16 = 0;
        for (i, c) in self.text.char_indices() {
            if utf16 >= offset {
                return i;
            }
            utf16 += c.len_utf16();
        }
        self.text.len()
    }

    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.offset_from_utf16(range.start);
        let end = self.offset_from_utf16(range.end);
        start.min(end)..start.max(end)
    }

    /// Length of the text in UTF-16 code units.
    pub fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: WordStyle = WordStyle::MacOs;
    const WIN: WordStyle = WordStyle::Windows;

    fn ed(text: &str) -> LineEditor {
        LineEditor::with_text(text)
    }

    /// Render the editor as text with `|` at the caret and `[`/`]` around a
    /// selection (`<` marks the caret at a reversed selection's start).
    fn show(e: &LineEditor) -> String {
        let t = e.text();
        let sel = e.selection();
        if sel.is_empty() {
            format!("{}|{}", &t[..e.cursor()], &t[e.cursor()..])
        } else if e.is_reversed() {
            format!("{}<[{}]{}", &t[..sel.start], &t[sel.clone()], &t[sel.end..])
        } else {
            format!("{}[{}]>{}", &t[..sel.start], &t[sel.clone()], &t[sel.end..])
        }
    }

    #[test]
    fn new_editor_has_caret_at_end() {
        let e = ed("hello");
        assert_eq!(show(&e), "hello|");
        assert!(!e.has_selection());
        assert!(!e.can_undo());
        assert_eq!(e.len(), 5);
        assert!(!e.is_empty());
        assert!(LineEditor::new().is_empty());
        assert!(LineEditor::new().is_all_selected());
    }

    #[test]
    fn typing_inserts_at_caret_and_replaces_selection() {
        let mut e = ed("ac");
        e.move_to(1, false);
        e.insert("b");
        assert_eq!(show(&e), "ab|c");
        e.select_all();
        e.insert("x");
        assert_eq!(show(&e), "x|");
        e.insert("");
        assert_eq!(show(&e), "x|");
    }

    #[test]
    fn left_right_move_by_grapheme() {
        // "e" + combining acute, a flag (two regional indicators), and a
        // family emoji joined with ZWJs: each is one grapheme.
        let text = "ae\u{301}🇩🇪👨‍👩‍👧z";
        let mut e = ed(text);
        e.move_to(0, false);
        let mut stops = vec![e.cursor()];
        for _ in 0..10 {
            e.move_caret(Motion::Right, false);
            stops.push(e.cursor());
        }
        stops.dedup();
        let expected: Vec<usize> = {
            let a = 0;
            let b = 1;
            let c = b + "e\u{301}".len();
            let d = c + "🇩🇪".len();
            let f = d + "👨‍👩‍👧".len();
            vec![a, b, c, d, f, f + 1]
        };
        assert_eq!(stops, expected);
        let mut back = vec![e.cursor()];
        for _ in 0..10 {
            e.move_caret(Motion::Left, false);
            back.push(e.cursor());
        }
        back.dedup();
        let mut rev = expected.clone();
        rev.reverse();
        assert_eq!(back, rev);
    }

    #[test]
    fn left_right_collapse_selection() {
        let mut e = ed("abcdef");
        e.set_selection(2..4, false);
        e.move_caret(Motion::Left, false);
        assert_eq!(show(&e), "ab|cdef");
        e.set_selection(2..4, true);
        e.move_caret(Motion::Right, false);
        assert_eq!(show(&e), "abcd|ef");
        // Home/End do not collapse to the edge; they go to the line ends.
        e.set_selection(2..4, false);
        e.move_caret(Motion::LineStart, false);
        assert_eq!(show(&e), "|abcdef");
        e.move_caret(Motion::LineEnd, false);
        assert_eq!(show(&e), "abcdef|");
    }

    #[test]
    fn shift_arrows_extend_and_reverse() {
        let mut e = ed("abcd");
        e.move_to(2, false);
        e.move_caret(Motion::Right, true);
        assert_eq!(show(&e), "ab[c]>d");
        e.move_caret(Motion::Left, true);
        e.move_caret(Motion::Left, true);
        assert_eq!(show(&e), "a<[b]cd");
        assert!(e.is_reversed());
        assert_eq!(e.anchor(), 2);
        e.move_caret(Motion::LineStart, true);
        assert_eq!(show(&e), "<[ab]cd");
        e.move_caret(Motion::LineEnd, true);
        assert_eq!(show(&e), "ab[cd]>");
        assert_eq!(e.selected_text(), "cd");
    }

    #[test]
    fn mac_word_movement() {
        let mut e = ed("https://en.wikipedia.org/wiki/Foo_bar baz");
        e.move_to(0, false);
        let mut stops = Vec::new();
        for _ in 0..8 {
            e.move_caret(Motion::WordRight(MAC), false);
            stops.push(e.cursor());
        }
        let t = e.text().to_owned();
        let words: Vec<&str> = stops.iter().map(|&s| &t[..s]).collect();
        assert_eq!(
            words,
            [
                "https",
                "https://en",
                "https://en.wikipedia",
                "https://en.wikipedia.org",
                "https://en.wikipedia.org/wiki",
                "https://en.wikipedia.org/wiki/Foo_bar",
                "https://en.wikipedia.org/wiki/Foo_bar baz",
                "https://en.wikipedia.org/wiki/Foo_bar baz",
            ]
        );
        let mut back = Vec::new();
        for _ in 0..3 {
            e.move_caret(Motion::WordLeft(MAC), false);
            back.push(e.cursor());
        }
        assert_eq!(
            back.iter().map(|&s| &t[s..]).collect::<Vec<_>>(),
            ["baz", "Foo_bar baz", "wiki/Foo_bar baz"]
        );
    }

    #[test]
    fn windows_word_movement() {
        let mut e = ed("foo  bar://baz qux");
        e.move_to(0, false);
        let t = e.text().to_owned();
        let mut stops = Vec::new();
        for _ in 0..6 {
            e.move_caret(Motion::WordRight(WIN), false);
            stops.push(&t[e.cursor()..]);
        }
        assert_eq!(
            stops,
            ["bar://baz qux", "://baz qux", "baz qux", "qux", "", ""]
        );
        let mut back = Vec::new();
        for _ in 0..6 {
            e.move_caret(Motion::WordLeft(WIN), false);
            back.push(&t[e.cursor()..]);
        }
        assert_eq!(
            back,
            [
                "qux",
                "baz qux",
                "://baz qux",
                "bar://baz qux",
                "foo  bar://baz qux",
                "foo  bar://baz qux"
            ]
        );
    }

    #[test]
    fn word_movement_with_unicode_words() {
        let mut e = ed("größe naïve 東京");
        e.move_to(0, false);
        e.move_caret(Motion::WordRight(MAC), false);
        assert_eq!(&e.text()[..e.cursor()], "größe");
        e.move_caret(Motion::WordRight(MAC), true);
        assert_eq!(e.selected_text(), " naïve");
        e.move_caret(Motion::WordRight(MAC), false);
        assert_eq!(e.cursor(), e.len());
    }

    #[test]
    fn double_click_selects_word_or_run() {
        let mut e = ed("see https://ex.am/ple now");
        e.select_word_at(6);
        assert_eq!(e.selected_text(), "https");
        e.select_word_at(9);
        assert_eq!(e.selected_text(), "://");
        e.select_word_at(3);
        assert_eq!(e.selected_text(), " ");
        e.select_word_at(e.len());
        assert_eq!(e.selected_text(), "now");
        e.select_word_at(0);
        assert_eq!(e.selected_text(), "see");
        let mut empty = LineEditor::new();
        empty.select_word_at(4);
        assert_eq!(show(&empty), "|");
    }

    #[test]
    fn double_click_drag_extends_by_words() {
        let mut e = ed("one two three four");
        let original = e.word_range_at(5); // "two"
        e.select_words_to(original.clone(), 10); // into "three"
        assert_eq!(e.selected_text(), "two three");
        assert!(!e.is_reversed());
        e.select_words_to(original.clone(), 1); // back into "one"
        assert_eq!(e.selected_text(), "one two");
        assert!(e.is_reversed());
        e.select_words_to(original, 5);
        assert_eq!(e.selected_text(), "two");
    }

    #[test]
    fn backspace_and_delete() {
        let mut e = ed("ab🇩🇪c");
        e.move_to(2 + "🇩🇪".len(), false);
        assert!(e.backspace());
        assert_eq!(show(&e), "ab|c");
        assert!(e.delete_forward());
        assert_eq!(show(&e), "ab|");
        assert!(!e.delete_forward());
        e.move_to(0, false);
        assert!(!e.backspace());
        e.set_selection(0..1, false);
        assert!(e.delete_forward());
        assert_eq!(show(&e), "|b");
        e.select_all();
        assert!(e.backspace());
        assert_eq!(show(&e), "|");
    }

    #[test]
    fn word_and_line_deletion() {
        let mut e = ed("https://example.com/path");
        assert!(e.delete_word_backward(MAC));
        assert_eq!(show(&e), "https://example.com/|");
        assert!(e.delete_word_backward(MAC));
        assert_eq!(show(&e), "https://example.|");
        assert!(e.delete_word_backward(WIN));
        assert_eq!(show(&e), "https://example|");
        e.move_to(5, false);
        assert!(e.delete_word_forward(MAC));
        assert_eq!(show(&e), "https|");
        e.move_to(2, false);
        assert!(e.delete_to_line_end());
        assert_eq!(show(&e), "ht|");
        assert!(!e.delete_to_line_end());
        assert!(e.delete_to_line_start());
        assert_eq!(show(&e), "|");
        assert!(!e.delete_to_line_start());
        assert!(!e.delete_word_backward(MAC));
        assert!(!e.delete_word_forward(WIN));
        // With a selection, word deletion deletes the selection.
        let mut e = ed("abc def");
        e.set_selection(1..2, false);
        assert!(e.delete_word_backward(MAC));
        assert_eq!(show(&e), "a|c def");
        e.set_selection(0..2, false);
        assert!(e.delete_word_forward(WIN));
        e.set_selection(0..1, false);
        assert!(e.delete_to_line_start());
        e.set_selection(0..1, false);
        assert!(e.delete_to_line_end());
        assert_eq!(show(&e), "|ef");
    }

    #[test]
    fn clipboard_helpers() {
        let mut e = ed("hello world");
        assert_eq!(e.copy(), None);
        assert_eq!(e.cut(), None);
        e.select_word_at(8);
        assert_eq!(e.copy().as_deref(), Some("world"));
        assert_eq!(e.cut().as_deref(), Some("world"));
        assert_eq!(show(&e), "hello |");
        e.paste("there\n");
        assert_eq!(show(&e), "hello there|");
        assert!(e.undo());
        assert_eq!(show(&e), "hello |");
        assert!(e.undo());
        assert_eq!(show(&e), "hello [world]>");
    }

    #[test]
    fn paste_strips_newlines_and_controls() {
        assert_eq!(
            sanitize_single_line(
                "https://en.wikipedia.org/wiki/\n  Rust_(programming_language)\r\n"
            ),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(sanitize_single_line("a\tb\u{b}c"), "a b c");
        assert_eq!(sanitize_single_line("a\u{85}b"), "ab");
        assert_eq!(sanitize_single_line("a\u{0}b\u{7}c\u{9b}d"), "abcd");
        assert_eq!(
            sanitize_single_line("  lead and trail  "),
            "  lead and trail  "
        );
        assert_eq!(sanitize_single_line("one two\u{2028}three"), "one twothree");
        assert_eq!(sanitize_single_line("\n\n"), "");
        let mut e = ed("");
        e.paste("line one\nline two");
        assert_eq!(e.text(), "line oneline two");
        e.insert("\r\n");
        assert_eq!(e.text(), "line oneline two");
    }

    #[test]
    fn typing_groups_into_one_undo_step() {
        let mut e = ed("");
        for c in ["w", "i", "k", "i"] {
            e.insert(c);
        }
        assert_eq!(e.text(), "wiki");
        assert!(e.undo());
        assert_eq!(show(&e), "|");
        assert!(!e.undo());
        assert!(e.redo());
        assert_eq!(show(&e), "wiki|");
        assert!(!e.redo());
    }

    #[test]
    fn caret_movement_breaks_undo_groups() {
        let mut e = ed("");
        e.insert("a");
        e.insert("b");
        e.move_caret(Motion::Left, false);
        e.insert("x");
        assert_eq!(show(&e), "ax|b");
        assert!(e.undo());
        assert_eq!(show(&e), "a|b");
        assert!(e.undo());
        assert_eq!(show(&e), "|");
    }

    #[test]
    fn backspaces_group_and_redo_is_cleared_by_edits() {
        let mut e = ed("abcdef");
        e.backspace();
        e.backspace();
        e.backspace();
        assert_eq!(show(&e), "abc|");
        e.undo();
        assert_eq!(show(&e), "abcdef|");
        assert!(e.can_redo());
        e.insert("g");
        assert!(!e.can_redo());
        assert_eq!(show(&e), "abcdefg|");
        // A typing group never swallows a deletion group.
        e.undo();
        assert_eq!(show(&e), "abcdef|");
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut e = ed("");
        for i in 0..(MAX_UNDO + 50) {
            e.paste(&i.to_string());
        }
        let mut undone = 0;
        while e.undo() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO);
        let mut redone = 0;
        while e.redo() {
            redone += 1;
        }
        assert_eq!(redone, MAX_UNDO);
    }

    #[test]
    fn set_text_resets_history_and_composition() {
        let mut e = ed("abc");
        e.insert("d");
        e.replace_and_mark(None, "か", None);
        e.set_text("new\ntext");
        assert_eq!(show(&e), "newtext|");
        assert_eq!(e.marked_range(), None);
        assert!(!e.can_undo());
    }

    #[test]
    fn huge_input_costs_bounded_work() {
        let started = std::time::Instant::now();
        // 32 MB of controls: only the first MAX_SANITIZE_INPUT bytes are
        // looked at, so nothing survives.
        let mut e = ed(&("\u{0}".repeat(32 << 20) + "tail"));
        assert!(e.is_empty());
        e.paste(&"x".repeat(32 << 20));
        assert_eq!(e.len(), MAX_LEN);
        assert_eq!(
            sanitize_single_line(&"é".repeat(1 << 20)).len(),
            MAX_SANITIZE_INPUT
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn length_is_capped() {
        let big = "a".repeat(MAX_LEN + 100);
        let mut e = ed(&big);
        assert_eq!(e.len(), MAX_LEN);
        e.insert("b");
        assert_eq!(e.len(), MAX_LEN);
        e.select_all();
        e.paste(&"é".repeat(MAX_LEN));
        assert!(e.len() <= MAX_LEN);
        assert!(e.text().chars().all(|c| c == 'é'));
        assert_eq!(e.cursor(), e.len());
        // Replacing a selection frees its room first.
        e.set_selection(0..4, false);
        e.paste("xyz");
        assert!(e.text().starts_with("xyz"));
    }

    #[test]
    fn ime_composition_marks_and_commits() {
        let mut e = ed("A🙂Z");
        e.move_to(1, false);
        e.replace_and_mark(None, "k", None);
        assert_eq!(e.text(), "Ak🙂Z");
        assert_eq!(e.marked_range(), Some(1..2));
        e.replace_and_mark(None, "か", Some(3..3));
        assert_eq!(e.text(), "Aか🙂Z");
        assert_eq!(e.marked_range(), Some(1..4));
        assert_eq!(e.cursor(), 4);
        e.replace_range(None, "漢");
        assert_eq!(e.text(), "A漢🙂Z");
        assert_eq!(e.marked_range(), None);
        assert_eq!(e.cursor(), 4);
        // The whole composition is one undo step.
        assert!(e.undo());
        assert_eq!(show(&e), "A|🙂Z");
    }

    #[test]
    fn ime_empty_composition_and_unmark() {
        let mut e = ed("ab");
        e.replace_and_mark(None, "x", None);
        assert_eq!(e.marked_range(), Some(2..3));
        e.replace_and_mark(None, "", None);
        assert_eq!(e.text(), "ab");
        assert_eq!(e.marked_range(), None);
        e.replace_and_mark(None, "yz", Some(0..1));
        assert_eq!(e.selected_text(), "y");
        e.unmark();
        assert_eq!(e.marked_range(), None);
        assert_eq!(e.text(), "abyz");
        // Typing replaces the selection inside the former composition.
        e.insert("Q");
        assert_eq!(show(&e), "abQ|z");
    }

    #[test]
    fn ime_explicit_ranges_are_clamped() {
        let mut e = ed("abc");
        e.replace_range(Some(1..99), "Z");
        assert_eq!(e.text(), "aZ");
        e.replace_and_mark(Some(Range { start: 5, end: 0 }), "W", Some(9..99));
        assert_eq!(e.text(), "W");
        assert_eq!(e.marked_range(), Some(0..1));
        assert_eq!(e.selection(), 1..1);
    }

    #[test]
    fn utf16_conversions() {
        let e = ed("e🙂漢");
        assert_eq!(e.len_utf16(), 4);
        assert_eq!(e.offset_to_utf16(0), 0);
        assert_eq!(e.offset_to_utf16(1), 1);
        assert_eq!(e.offset_to_utf16(5), 3);
        assert_eq!(e.offset_to_utf16(8), 4);
        // Inside a char: snapped back to its start.
        assert_eq!(e.offset_to_utf16(3), 1);
        assert_eq!(e.offset_to_utf16(999), 4);
        assert_eq!(e.offset_from_utf16(1), 1);
        assert_eq!(e.offset_from_utf16(3), 5);
        // Inside the surrogate pair: moves past the emoji.
        assert_eq!(e.offset_from_utf16(2), 5);
        assert_eq!(e.offset_from_utf16(usize::MAX), 8);
        assert_eq!(e.range_from_utf16(&Range { start: 3, end: 1 }), 1..5);
        assert_eq!(e.range_to_utf16(&(1..8)), 1..4);
    }

    #[test]
    fn hostile_offsets_never_panic() {
        let mut e = ed("ü🙂");
        for offset in [0, 1, 2, 3, 4, 5, 6, 7, usize::MAX] {
            e.move_to(offset, false);
            assert!(e.text().is_char_boundary(e.cursor()));
            e.move_to(offset, true);
            e.set_selection(offset..0, true);
            e.select_word_at(offset);
            let _ = e.word_left(offset, MAC);
            let _ = e.word_right(offset, WIN);
            let _ = e.prev_grapheme(offset);
            let _ = e.next_grapheme(offset);
            e.select_words_to(offset..usize::MAX, offset);
            assert!(e.text().is_char_boundary(e.selection().start));
            assert!(e.text().is_char_boundary(e.selection().end));
        }
    }
}
