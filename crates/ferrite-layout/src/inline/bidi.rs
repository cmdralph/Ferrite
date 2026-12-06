//! Bidirectional text (UAX #9 via `unicode-bidi`) applied per CSS Writing
//! Modes 3 §2.
//!
//! - §2.4.1: the paragraph embedding level comes from the block
//!   container's `direction` (or, with `unicode-bidi: plaintext` on the
//!   container, from rules P2/P3 per paragraph).
//! - §2.4.2: the effect of `unicode-bidi` and `direction` on inline boxes is
//!   exactly that of inserting the bidi control codes of the §2.2 table at
//!   the box boundaries; [`resolve`] builds that string (the controls never
//!   reach the rendered text) and maps the resolved levels back.
//! - §2.4.3: atomic inlines are neutral (U+FFFC), except replaced elements
//!   with `unicode-bidi: embed` or `bidi-override`, which are strong in their
//!   `direction`.
//! - §2.4.4: forced paragraph breaks (preserved newlines, `<br>`, other
//!   bidi paragraph separators such as U+2029) close every open embedding;
//!   they are reopened after the break.
//! - Line-level reordering (UAX #9 L1/L2) is done by the line builder with
//!   [`visual_order`].

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Direction, UnicodeBidi};
use std::sync::LazyLock;

use unicode_bidi::{BidiClass, BidiDataSource, BidiInfo, Level, bidi_class};

use super::{Item, PreparedIfc};
use crate::box_tree::BoxKind;
use crate::flow::Layouter;

/// The hardcoded Unicode data with a table lookup for ASCII (most of the
/// text of most pages), instead of a binary search per character.
struct FastBidiData;

static ASCII_CLASSES: LazyLock<[BidiClass; 128]> =
    LazyLock::new(|| std::array::from_fn(|i| bidi_class(char::from(i as u8))));

impl BidiDataSource for FastBidiData {
    #[inline]
    fn bidi_class(&self, c: char) -> BidiClass {
        match ASCII_CLASSES.get(c as usize) {
            Some(&cls) => cls,
            None => bidi_class(c),
        }
    }
}

/// Does the text contain characters that can produce right-to-left levels
/// (strong R/AL, Arabic numbers, or explicit bidi controls)?
pub(crate) fn has_rtl_or_controls(text: &str) -> bool {
    // Every such character is at or above U+0590 (UTF-8 lead byte 0xD6) or
    // is a 3-byte format character (lead byte 0xE2 for U+200F..U+2069).
    if !text.bytes().any(|b| b >= 0xD6) {
        return false;
    }
    text.chars().any(|c| {
        // Only these blocks hold R, AL, AN or explicit controls; skipping
        // the rest avoids a table search per CJK (or other) character.
        let candidate = matches!(c,
            '\u{0590}'..='\u{08FF}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}');
        candidate
            && matches!(
                bidi_class(c),
                BidiClass::R
                    | BidiClass::AL
                    | BidiClass::AN
                    | BidiClass::RLE
                    | BidiClass::RLO
                    | BidiClass::RLI
                    | BidiClass::LRE
                    | BidiClass::LRO
                    | BidiClass::LRI
                    | BidiClass::FSI
            )
    })
}

/// Paragraph separators: the characters of bidi class B (UAX #9 P1; forced
/// breaks `\n` and U+2029 PARAGRAPH SEPARATOR among them).
fn is_para_sep(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{1C}'..='\u{1E}' | '\u{85}' | '\u{2029}')
}

/// Control codes for an inline box (CSS Writing Modes 3 §2.2 table):
/// (opening, closing).
fn controls(style: &ComputedStyle) -> Option<(&'static str, &'static str)> {
    let rtl = style.inherited.direction == Direction::Rtl;
    Some(match style.text_reset.unicode_bidi {
        UnicodeBidi::Normal => return None,
        UnicodeBidi::Embed => (if rtl { "\u{202B}" } else { "\u{202A}" }, "\u{202C}"),
        UnicodeBidi::Isolate => (if rtl { "\u{2067}" } else { "\u{2066}" }, "\u{2069}"),
        UnicodeBidi::BidiOverride => (if rtl { "\u{202E}" } else { "\u{202D}" }, "\u{202C}"),
        UnicodeBidi::IsolateOverride => (
            if rtl {
                "\u{2067}\u{202E}"
            } else {
                "\u{2066}\u{202D}"
            },
            "\u{202C}\u{2069}",
        ),
        UnicodeBidi::Plaintext => ("\u{2068}", "\u{2069}"),
    })
}

/// Is bidi processing needed at all for this content? (Pure left-to-right
/// content in a left-to-right block skips it.)
pub(crate) fn needed(l: &Layouter<'_>, p: &PreparedIfc, container: &ComputedStyle) -> bool {
    if container.inherited.direction == Direction::Rtl
        || matches!(
            container.text_reset.unicode_bidi,
            UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride
        )
    {
        return true;
    }
    if has_rtl_or_controls(&p.text) {
        return true;
    }
    p.items.iter().any(|it| match it {
        Item::Start { ibox, .. } => p.boxes.get(*ibox as usize).is_some_and(|b| {
            b.style.inherited.direction == Direction::Rtl
                && b.style.text_reset.unicode_bidi != UnicodeBidi::Normal
        }),
        Item::Atomic { id, .. } => {
            let s = &l.b(*id).style;
            s.inherited.direction == Direction::Rtl
                && s.text_reset.unicode_bidi != UnicodeBidi::Normal
        }
        _ => false,
    })
}

/// Resolved levels of the prepared text (one per byte) and the paragraph
/// level of each paragraph (start offset, level).
pub(crate) struct Levels {
    pub levels: Vec<u8>,
    pub paras: Vec<(u32, u8)>,
}

/// Run UAX #9 over the content with the CSS control codes injected.
pub(crate) fn resolve(l: &Layouter<'_>, p: &PreparedIfc, container: &ComputedStyle) -> Levels {
    let text = &p.text;
    let rtl = container.inherited.direction == Direction::Rtl;
    let block_override = match container.text_reset.unicode_bidi {
        UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride => {
            Some(if rtl { "\u{202E}" } else { "\u{202D}" })
        }
        _ => None,
    };
    let plaintext = container.text_reset.unicode_bidi == UnicodeBidi::Plaintext;
    // (our start, our len, bidi start, bidi len) of each copied chunk.
    let mut spans: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut bt = String::with_capacity(text.len() + 64);
    let mut open: Vec<&'static str> = Vec::new();
    let mut box_controls: Vec<Option<&'static str>> = Vec::new();
    let reopen = |bt: &mut String, open: &[&'static str]| {
        if let Some(o) = block_override {
            bt.push_str(o);
        }
        for o in open {
            bt.push_str(o);
        }
    };
    reopen(&mut bt, &open);
    let mut copied = 0usize;
    let len32 = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    // Copy our text up to `to`, reopening embeddings after newlines.
    let copy = |bt: &mut String,
                spans: &mut Vec<(u32, u32, u32, u32)>,
                copied: &mut usize,
                to: usize,
                open: &[&'static str]| {
        while *copied < to {
            let chunk_end = text
                .get(*copied..to)
                .and_then(|s| s.char_indices().find(|&(_, c)| is_para_sep(c)))
                .map_or(to, |(i, c)| *copied + i + c.len_utf8());
            let s = text.get(*copied..chunk_end).unwrap_or("");
            spans.push((
                len32(*copied),
                len32(s.len()),
                len32(bt.len()),
                len32(s.len()),
            ));
            bt.push_str(s);
            *copied = chunk_end;
            if s.chars().next_back().is_some_and(is_para_sep) {
                reopen(bt, open);
            }
        }
    };
    for it in &p.items {
        match it {
            Item::Start { ibox, pos } => {
                copy(&mut bt, &mut spans, &mut copied, *pos as usize, &open);
                let c = p.boxes.get(*ibox as usize).and_then(|b| controls(&b.style));
                if let Some((o, _)) = c {
                    bt.push_str(o);
                    open.push(o);
                }
                box_controls.push(c.map(|(_, cl)| cl));
            }
            Item::End { pos, .. } => {
                copy(&mut bt, &mut spans, &mut copied, *pos as usize, &open);
                if let Some(Some(cl)) = box_controls.pop() {
                    bt.push_str(cl);
                    open.pop();
                }
            }
            Item::Atomic { id, pos, .. } => {
                copy(&mut bt, &mut spans, &mut copied, *pos as usize, &open);
                let b = l.b(*id);
                let strong = matches!(b.kind, BoxKind::Replaced(_))
                    && matches!(
                        b.style.text_reset.unicode_bidi,
                        UnicodeBidi::Embed | UnicodeBidi::BidiOverride
                    );
                let sub = if strong {
                    if b.style.inherited.direction == Direction::Rtl {
                        "\u{05D0}"
                    } else {
                        "a"
                    }
                } else {
                    "\u{FFFC}"
                };
                let our_len = text
                    .get(*pos as usize..)
                    .and_then(|s| s.chars().next())
                    .map_or(0, char::len_utf8);
                spans.push((*pos, len32(our_len), len32(bt.len()), len32(sub.len())));
                bt.push_str(sub);
                copied = *pos as usize + our_len;
            }
            _ => {}
        }
    }
    copy(&mut bt, &mut spans, &mut copied, text.len(), &open);
    let para = if plaintext {
        None
    } else if rtl {
        Some(Level::rtl())
    } else {
        Some(Level::ltr())
    };
    let info = BidiInfo::new_with_data_source(&FastBidiData, &bt, para);
    let mut levels = vec![if rtl { 1u8 } else { 0u8 }; text.len()];
    for &(o, ol, b, bl) in &spans {
        let (o, ol, b, bl) = (o as usize, ol as usize, b as usize, bl as usize);
        if ol == bl {
            // Copied text: byte for byte.
            if let (Some(dst), Some(src)) = (levels.get_mut(o..o + ol), info.levels.get(b..b + bl))
            {
                for (d, s) in dst.iter_mut().zip(src) {
                    *d = s.number();
                }
            }
        } else if let Some(lv) = info.levels.get(b) {
            // A substituted atomic inline: every byte gets its level.
            for d in levels.get_mut(o..o + ol).into_iter().flatten() {
                *d = lv.number();
            }
        }
    }
    // Paragraph levels: paragraphs are separated by the newlines, which
    // were copied one-to-one.
    let mut paras = Vec::with_capacity(info.paragraphs.len());
    let mut start = 0u32;
    let mut pi = info.paragraphs.iter();
    let mut last = if rtl { 1 } else { 0 };
    loop {
        if let Some(pinfo) = pi.next() {
            last = pinfo.level.number();
        }
        paras.push((start, last));
        match text
            .get(start as usize..)
            .and_then(|s| s.char_indices().find(|&(_, c)| is_para_sep(c)))
        {
            Some((i, c)) => start += len32(i + c.len_utf8()),
            None => break,
        }
        if start as usize >= text.len() {
            break;
        }
    }
    Levels { levels, paras }
}

/// UAX #9 rule L2: the visual order of items with the given levels
/// (indices into `levels`, left to right).
pub(crate) fn visual_order(levels: &[u8], order: &mut Vec<usize>) {
    order.clear();
    order.extend(0..levels.len());
    let Some(&max) = levels.iter().max() else {
        return;
    };
    let Some(min_odd) = levels.iter().copied().filter(|l| l % 2 == 1).min() else {
        // No odd level: nothing is reversed (levels 0/2/... runs are LTR).
        if max == 0 {
            return;
        }
        // Even levels above 0 still reverse at odd thresholds below them.
        reverse_from(levels, order, max, 1);
        return;
    };
    reverse_from(levels, order, max, min_odd);
}

fn reverse_from(levels: &[u8], order: &mut [usize], max: u8, min: u8) {
    let mut lv: Vec<u8> = order
        .iter()
        .map(|&i| levels.get(i).copied().unwrap_or(0))
        .collect();
    let mut level = max;
    while level >= min && level > 0 {
        let mut i = 0;
        while i < lv.len() {
            if lv[i] >= level {
                let mut j = i;
                while j < lv.len() && lv[j] >= level {
                    j += 1;
                }
                order[i..j].reverse();
                lv[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
        level -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vo(levels: &[u8]) -> Vec<usize> {
        let mut o = Vec::new();
        visual_order(levels, &mut o);
        o
    }

    #[test]
    fn l2_reordering() {
        assert_eq!(vo(&[0, 0, 0]), vec![0, 1, 2]);
        assert_eq!(vo(&[1, 1, 1]), vec![2, 1, 0]);
        // LTR paragraph with an RTL run containing a number (level 2).
        assert_eq!(vo(&[0, 1, 2, 1, 0]), vec![0, 3, 2, 1, 4]);
        assert_eq!(vo(&[2, 2]), vec![0, 1]);
    }

    #[test]
    fn rtl_detection() {
        assert!(!has_rtl_or_controls("hello wörld 日本"));
        assert!(has_rtl_or_controls("hello שלום"));
        assert!(has_rtl_or_controls("x\u{202E}y"));
        assert!(has_rtl_or_controls("٣"));
    }
}
