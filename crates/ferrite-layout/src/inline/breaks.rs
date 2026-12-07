//! Soft wrap opportunities (CSS Text 3 §5): UAX #14 (`unicode-linebreak`)
//! tailored by the CSS rules.
//!
//! - §5.1: `word-break: break-all` adds opportunities between letters (they
//!   break like ideographs); `keep-all` suppresses opportunities between
//!   letter-like characters (classes AL, HL, NU, AI, ID and Hangul/SA).
//! - §5.1 Line Breaking Details: for an opportunity created by a space the
//!   box directly containing the space decides whether wrapping is allowed
//!   (`text-wrap-mode`); for the boundary between two characters (or atomic
//!   inlines) the nearest common ancestor decides. There is an opportunity
//!   before and after every atomic inline, even next to U+00A0, but not next
//!   to WJ/ZWJ/other GL characters.
//! - §4.1.1/§3: `white-space: break-spaces` adds an opportunity after every
//!   preserved space and tab.
//! - White space collapsed away keeps its opportunity (§4.1.1), decided by
//!   its own box even when the space it collapsed into may not wrap.
//! - `<wbr>` is an opportunity; U+00AD SOFT HYPHEN (class BA) is one with a
//!   visible hyphen when taken (`hyphens: manual`, §5.4).
//! - Forced breaks: preserved segment breaks and `<br>` (U+000A), and any
//!   character of class BK or NL whatever `white-space` says (§5.1).
//!
//! Emergency opportunities from `overflow-wrap` (§5.5) are not listed here;
//! the line breaker introduces them only when a line would overflow.

use unicode_linebreak::{BreakClass, BreakOpportunity, break_property};

use super::{F_BREAK_ALL, F_COLLAPSIBLE, F_HANG, F_KEEP_ALL, F_NOWRAP, IBox};

/// Forced break.
pub(crate) const B_MANDATORY: u8 = 1;
/// Break after U+00AD: a hyphen is shown at the end of the line.
pub(crate) const B_HYPHEN: u8 = 2;

/// A break opportunity before byte `pos`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Brk {
    pub pos: u32,
    pub flags: u8,
}

impl Brk {
    #[inline]
    pub(crate) fn mandatory(self) -> bool {
        self.flags & B_MANDATORY != 0
    }
    #[inline]
    pub(crate) fn hyphen(self) -> bool {
        self.flags & B_HYPHEN != 0
    }
}

/// Inputs of [`compute`].
pub(crate) struct BreakInput<'a> {
    pub text: &'a str,
    pub flags: &'a [u8],
    /// `(start, ibox)` of every text item, atomic inline and forced break,
    /// sorted by start.
    pub runs: &'a [(u32, u32)],
    pub boxes: &'a [IBox],
    /// Positions of `<wbr>` elements.
    pub wbr: &'a [u32],
    /// Opportunities kept by collapsed white space whose own box allows
    /// wrapping (CSS Text 3 §4.1.1), after a kept space of a box that may
    /// not: not subject to the `nowrap` check of the space before them.
    pub collapsed: &'a [u32],
    /// Positions of atomic inline placeholders (U+FFFC).
    pub atomics: &'a [u32],
}

/// Characters of line breaking class BK or NL other than U+000A, which are
/// forced line breaks "regardless of the white-space value" (CSS Text 3
/// §5.1); white space processing never removes them.
pub(crate) fn is_bk_or_nl(c: char) -> bool {
    matches!(
        c,
        '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

fn letter_like(c: BreakClass) -> bool {
    matches!(
        c,
        BreakClass::Alphabetic
            | BreakClass::HebrewLetter
            | BreakClass::Numeric
            | BreakClass::Ambiguous
            | BreakClass::Ideographic
            | BreakClass::ComplexContext
            | BreakClass::HangulLvSyllable
            | BreakClass::HangulLvtSyllable
            | BreakClass::HangulLJamo
            | BreakClass::HangulVJamo
            | BreakClass::HangulTJamo
            | BreakClass::ConditionalJapaneseStarter
    )
}

impl BreakInput<'_> {
    fn ibox_at(&self, pos: u32) -> u32 {
        let i = self.runs.partition_point(|&(s, _)| s <= pos);
        i.checked_sub(1)
            .and_then(|i| self.runs.get(i))
            .map_or(0, |r| r.1)
    }

    fn nowrap_box(&self, b: u32) -> bool {
        self.boxes.get(b as usize).is_some_and(|x| x.nowrap)
    }

    /// Nearest common ancestor of two inline boxes.
    fn nca(&self, mut a: u32, mut b: u32) -> u32 {
        let depth = |x: u32| self.boxes.get(x as usize).map_or(0, |bx| bx.depth);
        let parent = |x: u32| self.boxes.get(x as usize).map_or(0, |bx| bx.parent);
        let mut guard = 0;
        while a != b && guard < 100_000 {
            guard += 1;
            let (da, db) = (depth(a), depth(b));
            if da >= db {
                a = parent(a);
            }
            if db >= da {
                b = parent(b);
            }
        }
        a
    }

    fn char_before(&self, pos: usize) -> Option<(usize, char)> {
        let s = self.text.get(..pos)?;
        let c = s.chars().next_back()?;
        Some((pos - c.len_utf8(), c))
    }

    /// Is wrapping suppressed at the opportunity before `pos` (§5.1)?
    fn nowrap_at(&self, pos: usize) -> bool {
        let Some((bstart, before)) = self.char_before(pos) else {
            return false;
        };
        let fb = self.flags.get(bstart).copied().unwrap_or(0);
        if matches!(before, ' ' | '\t' | '\u{3000}') {
            // The box containing the space decides.
            return fb & F_NOWRAP != 0;
        }
        let a = self.ibox_at(u32::try_from(bstart).unwrap_or(u32::MAX));
        let b = self.ibox_at(u32::try_from(pos).unwrap_or(u32::MAX));
        if a == b {
            let fa = self.flags.get(pos).copied().unwrap_or(fb);
            return fb & F_NOWRAP != 0 && fa & F_NOWRAP != 0;
        }
        self.nowrap_box(self.nca(a, b))
    }
}

/// Compute the sorted soft wrap opportunities of a prepared text. The end of
/// the text is always included when the text is not empty (forced when the
/// text ends with a forced break).
pub(crate) fn compute(inp: &BreakInput<'_>) -> Vec<Brk> {
    let text = inp.text;
    let n = text.len();
    let mut out: Vec<Brk> = Vec::with_capacity(n / 5 + 4);
    let bytes = text.as_bytes();
    // Without `nowrap` text or boxes no opportunity is suppressed, and
    // without `keep-all` none is removed between letters: skip the
    // per-opportunity checks (most content).
    let any_flag = inp.flags.iter().fold(0u8, |a, f| a | f);
    let check_nowrap = any_flag & F_NOWRAP != 0 || inp.boxes.iter().any(|b| b.nowrap);
    let check_keep_all = any_flag & F_KEEP_ALL != 0;
    for (pos, opp) in unicode_linebreak::linebreaks(text) {
        if pos == 0 || pos >= n {
            continue;
        }
        let before = inp.char_before(pos);
        let forced = matches!(opp, BreakOpportunity::Mandatory)
            && before.is_some_and(|(_, c)| c == '\n' || is_bk_or_nl(c));
        if forced {
            out.push(Brk {
                pos: pos as u32,
                flags: B_MANDATORY,
            });
            continue;
        }
        if check_nowrap && inp.nowrap_at(pos) {
            continue;
        }
        // keep-all: no break between two letter-like characters.
        if check_keep_all
            && let Some((bs, cb)) = before
            && inp.flags.get(bs).is_some_and(|f| f & F_KEEP_ALL != 0)
            && let Some(ca) = text.get(pos..).and_then(|s| s.chars().next())
            && letter_like(break_property(cb as u32))
            && letter_like(break_property(ca as u32))
        {
            continue;
        }
        let hyphen = before.is_some_and(|(_, c)| c == '\u{00AD}');
        out.push(Brk {
            pos: pos as u32,
            flags: if hyphen { B_HYPHEN } else { 0 },
        });
    }
    let mut extra: Vec<u32> = Vec::new();
    // break-all: opportunities between letters (§5.2).
    let any_break_all = any_flag & F_BREAK_ALL != 0;
    if any_break_all {
        let mut prev: Option<(usize, BreakClass, bool)> = None;
        for (i, c) in text.char_indices() {
            let cls = break_property(c as u32);
            let ba = inp.flags.get(i).is_some_and(|f| f & F_BREAK_ALL != 0);
            if let Some((_, pc, pba)) = prev
                && ba
                && pba
                && letter_like(pc)
                && letter_like(cls)
                && !inp.nowrap_at(i)
            {
                extra.push(i as u32);
            }
            if !matches!(cls, BreakClass::CombiningMark | BreakClass::ZeroWidthJoiner) {
                prev = Some((i, cls, ba));
            }
        }
    }
    // break-spaces: after every preserved space or tab that neither hangs
    // nor collapses, in a wrapping box.
    for (i, &b) in bytes.iter().enumerate() {
        if (b == b' ' || b == b'\t') && i + 1 < n {
            let f = inp.flags.get(i).copied().unwrap_or(0);
            if f & (F_COLLAPSIBLE | F_HANG | F_NOWRAP) == 0 {
                extra.push((i + 1) as u32);
            }
        }
    }
    // Atomic inlines: before and after, except next to WJ/ZWJ/GL (other
    // than U+00A0).
    let glue = |c: Option<char>| {
        c.is_some_and(|c| {
            c != '\u{00A0}'
                && matches!(
                    break_property(c as u32),
                    BreakClass::WordJoiner
                        | BreakClass::ZeroWidthJoiner
                        | BreakClass::NonBreakingGlue
                )
        })
    };
    for &a in inp.atomics {
        let a = a as usize;
        let after = a + '\u{FFFC}'.len_utf8();
        if a > 0 && !glue(inp.char_before(a).map(|x| x.1)) && !inp.nowrap_at(a) {
            extra.push(a as u32);
        }
        if after < n
            && !glue(text.get(after..).and_then(|s| s.chars().next()))
            && !inp.nowrap_at(after)
        {
            extra.push(after as u32);
        }
    }
    for &w in inp.wbr {
        let w = w as usize;
        if w > 0 && w < n && text.is_char_boundary(w) && !inp.nowrap_at(w) {
            extra.push(w as u32);
        }
    }
    for &w in inp.collapsed {
        let w = w as usize;
        // Only where the run of spaces ends: within one (preserved spaces
        // follow) UAX #14 LB7 allows no break.
        if w > 0 && w < n && text.is_char_boundary(w) && !matches!(bytes.get(w), Some(b' ' | b'\t'))
        {
            extra.push(w as u32);
        }
    }
    if !extra.is_empty() {
        out.extend(extra.into_iter().map(|pos| Brk { pos, flags: 0 }));
        out.sort_by(|a, b| a.pos.cmp(&b.pos).then(b.flags.cmp(&a.flags)));
        out.dedup_by(|b, a| {
            if a.pos == b.pos {
                a.flags |= b.flags;
                true
            } else {
                false
            }
        });
    }
    if n > 0 {
        // The end of the text (UAX #14 LB3); a forced break when the text
        // ends with one (a trailing `<br>`: what follows it, floats and
        // abspos boxes, starts the next line).
        let forced = inp
            .char_before(n)
            .is_some_and(|(_, c)| c == '\n' || is_bk_or_nl(c));
        out.push(Brk {
            pos: u32::try_from(n).unwrap_or(u32::MAX),
            flags: if forced { B_MANDATORY } else { 0 },
        });
    }
    out
}
