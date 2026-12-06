//! White space processing Phase I (CSS Text 3 §4.1.1, segment break
//! transformation §4.1.3) and the hook into `text-transform` (§2.1.2:
//! transforms run after collapsing).
//!
//! The output of one inline formatting context is a single string in which:
//! - collapsible white space is collapsed to single U+0020 (across inline
//!   boundaries: [`WsState::prev_space`] carries over),
//! - preserved segment breaks are U+000A, preserved tabs U+0009, and
//!   preserved spaces U+0020 (or U+3000 with `full-width`),
//! - carriage returns are treated as spaces (§4, "carriage returns ... are
//!   treated identically to spaces").
//!
//! Phase II (trimming at line ends, hanging, tab stops) happens during line
//! layout.

use ferrite_css::ComputedStyle;
use ferrite_css::computed::FontVariantCaps;
use ferrite_css::values::{TextTransform, TextWrapMode, WhiteSpaceCollapse};

use super::prepare::is_bidi_control;
use super::transform::{CaseState, push_transformed};

/// Side outputs of [`process`] for one inline formatting context.
#[derive(Debug, Default)]
pub(crate) struct WsOut {
    /// Positions in the output of the soft wrap opportunities kept by
    /// white space collapsed away after a space of an earlier box (§4.1.1:
    /// "It is invisible, but retains its soft wrap opportunity, if any"),
    /// where the collapsed space's box allows wrapping.
    pub breaks: Vec<u32>,
    /// Byte ranges of the output holding lowercase letters replaced by
    /// uppercase ones for synthesized small capitals (`font-variant-caps:
    /// small-caps` without a small-caps face, CSS Fonts 4 §6.5): their
    /// text is set at a reduced size.
    pub small_caps: Vec<(u32, u32)>,
}

/// Size of synthesized small capitals relative to the font size (as Blink,
/// WebKit and Gecko).
pub(crate) const SMALL_CAPS_SCALE: f32 = 0.7;

/// Replace the lowercase letters among the characters at `out[at..]` by
/// their uppercase forms and record them in `small` (merging adjacent
/// ranges). Returns false when the UTF-8 length changed.
fn synthesize_small_caps(out: &mut String, at: usize, small: &mut Vec<(u32, u32)>) -> bool {
    let Some(tail) = out.get(at..) else {
        return true;
    };
    if !tail.chars().any(|c| c.is_lowercase()) {
        return true;
    }
    let old_len = tail.len();
    // Fast path: one character with a one-character uppercase form.
    let mut chars = tail.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let mut up = c.to_uppercase();
        if let (Some(u), None) = (up.next(), up.next())
            && u != c
        {
            out.truncate(at);
            out.push(u);
            let (a, b) = (
                u32::try_from(at).unwrap_or(u32::MAX),
                u32::try_from(out.len()).unwrap_or(u32::MAX),
            );
            match small.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => small.push((a, b)),
            }
            return out.len() - at == old_len;
        }
    }
    let mut new = String::with_capacity(old_len + 4);
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for c in tail.chars() {
        let mut up = c.to_uppercase();
        let lower = c.is_lowercase() && !(up.len() == 1 && up.clone().next() == Some(c));
        if lower {
            let a = at + new.len();
            new.extend(&mut up);
            let b = at + new.len();
            let (a, b) = (
                u32::try_from(a).unwrap_or(u32::MAX),
                u32::try_from(b).unwrap_or(u32::MAX),
            );
            match ranges.last_mut() {
                Some(r) if r.1 == a => r.1 = b,
                _ => ranges.push((a, b)),
            }
        } else {
            new.push(c);
        }
    }
    out.truncate(at);
    out.push_str(&new);
    for r in ranges {
        match small.last_mut() {
            Some(last) if last.1 == r.0 => last.1 = r.1,
            _ => small.push(r),
        }
    }
    new.len() == old_len
}

/// Bound on the recorded opportunities of collapsed white space per
/// inline formatting context (each costs one sorted insertion later).
const MAX_COLLAPSED_BREAKS: usize = 1 << 20;

/// Processing state carried across the text of one inline formatting
/// context.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WsState {
    /// The previous character was a collapsible space (or the start of the
    /// context, where collapsible spaces are removed by Phase II anyway).
    pub prev_space: bool,
    pub case: CaseState,
}

impl Default for WsState {
    fn default() -> Self {
        Self {
            prev_space: true,
            case: CaseState::default(),
        }
    }
}

/// Result flags of [`process`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Processed {
    /// Some character's transform changed its UTF-8 length.
    pub inexact: bool,
}

/// East Asian Wide/Fullwidth/Halfwidth characters other than Hangul, for the
/// segment break transformation (approximate ranges).
fn east_asian_non_hangul(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{303E}'      // CJK radicals, Kangxi, CJK symbols and punctuation
        | '\u{3041}'..='\u{33FF}'    // Hiragana, Katakana, Bopomofo, CJK compatibility
        | '\u{3400}'..='\u{4DBF}'    // CJK Extension A
        | '\u{4E00}'..='\u{9FFF}'    // CJK Unified Ideographs
        | '\u{A000}'..='\u{A4CF}'    // Yi
        | '\u{F900}'..='\u{FAFF}'    // CJK Compatibility Ideographs
        | '\u{FE30}'..='\u{FE4F}'    // CJK Compatibility Forms
        | '\u{FF00}'..='\u{FF60}'    // Fullwidth forms
        | '\u{FFE0}'..='\u{FFE6}'
        | '\u{FF61}'..='\u{FF9F}'    // Halfwidth Katakana
        | '\u{20000}'..='\u{3FFFD}') // CJK Extensions B..
}

/// Segment Break Transformation Rules (§4.1.3) for a collapsible break
/// between `before` and `after`: removed when either side is U+200B ZERO
/// WIDTH SPACE or both sides are East Asian wide characters other than
/// Hangul (the conservative UA heuristic); otherwise it becomes a space.
fn break_removed(before: Option<char>, after: Option<char>) -> bool {
    match (before, after) {
        (Some('\u{200B}'), _) | (_, Some('\u{200B}')) => true,
        (Some(b), Some(a)) => east_asian_non_hangul(b) && east_asian_non_hangul(a),
        _ => false,
    }
}

/// Process `src` per `style` and append it to `out`. `map` receives
/// `(offset in out, offset in src)` segments: within a segment the mapping
/// is 1:1 in bytes (offsets relative to the start of this call's output).
/// Side outputs go to `extra` (see [`WsOut`]).
pub(crate) fn process(
    src: &str,
    style: &ComputedStyle,
    out: &mut String,
    st: &mut WsState,
    map: &mut Vec<(u32, u32)>,
    extra: &mut WsOut,
) -> Processed {
    let mode = style.inherited.white_space_collapse;
    let tt = style.inherited.text_transform;
    let small_caps = style.font.variant_caps == FontVariantCaps::SmallCaps;
    let base = out.len();
    let mut res = Processed::default();
    let push_seg = |map: &mut Vec<(u32, u32)>, o: usize, s: usize| {
        let o = u32::try_from(o).unwrap_or(u32::MAX);
        let s = u32::try_from(s).unwrap_or(u32::MAX);
        if let Some(&(lo, ls)) = map.last()
            && o.wrapping_sub(lo) == s.wrapping_sub(ls)
        {
            return;
        }
        map.push((o, s));
    };
    let collapse = matches!(
        mode,
        WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
    );
    let bytes = src.as_bytes();
    out.reserve(src.len());
    let mut last_plain: Option<char> = None;
    let mut i = 0usize;
    while i < src.len() {
        // Fast path: a run of characters other than white space, copied
        // as is (white space bytes are ASCII, so the run ends on a char
        // boundary; no transform applies).
        if tt == TextTransform::None
            && !small_caps
            && bytes
                .get(i)
                .is_some_and(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            let j = bytes
                .get(i..)
                .and_then(|r| {
                    r.iter()
                        .position(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                })
                .map_or(src.len(), |k| i + k);
            if let Some(run) = src.get(i..j) {
                // Bidi formatting characters are ignored by white space
                // processing: a run of only those keeps a preceding
                // collapsible space collapsing the next one.
                if !run.chars().all(is_bidi_control) {
                    st.prev_space = false;
                    last_plain = run.chars().rev().find(|&c| !is_bidi_control(c));
                }
                push_seg(map, out.len() - base, i);
                out.push_str(run);
                i = j;
                continue;
            }
        }
        let Some(c) = src.get(i..).and_then(|s| s.chars().next()) else {
            break;
        };
        let clen = c.len_utf8();
        if is_bidi_control(c) {
            // CSS Text 3 §4.1.1: processed "ignoring bidi formatting
            // characters as if they were not there" (copied unchanged).
            push_seg(map, out.len() - base, i);
            out.push(c);
            i += clen;
            continue;
        }
        let is_ws = matches!(c, ' ' | '\t' | '\n' | '\r');
        if collapse && is_ws {
            // A run of white space (spaces, tabs, CR, segment breaks).
            let start = i;
            let mut j = i;
            let mut has_break = false;
            while let Some(&b) = bytes.get(j) {
                match b {
                    b' ' | b'\t' | b'\r' => {}
                    b'\n' => has_break = true,
                    _ => break,
                }
                j += 1;
            }
            if mode == WhiteSpaceCollapse::PreserveBreaks && has_break {
                // Spaces around preserved segment breaks are removed
                // (§4.1.1 step 1); each break is kept as U+000A.
                while out.len() > base && out.ends_with(' ') {
                    out.pop();
                }
                for (k, b) in bytes.get(start..j).unwrap_or(&[]).iter().enumerate() {
                    if *b == b'\n' {
                        push_seg(map, out.len() - base, start + k);
                        out.push('\n');
                    }
                }
                st.prev_space = true;
                st.case.boundary();
                last_plain = None;
            } else {
                let before = out.chars().rev().find(|&c| !is_bidi_control(c));
                let after = src
                    .get(j..)
                    .and_then(|s| s.chars().find(|&c| !is_bidi_control(c)));
                let removed = has_break && break_removed(before, after);
                if !st.prev_space && !removed {
                    push_seg(map, out.len() - base, start);
                    out.push(' ');
                    st.prev_space = true;
                } else if st.prev_space
                    && !removed
                    && !out.is_empty()
                    && style.inherited.text_wrap_mode == TextWrapMode::Wrap
                    && extra.breaks.len() < MAX_COLLAPSED_BREAKS
                {
                    extra
                        .breaks
                        .push(u32::try_from(out.len()).unwrap_or(u32::MAX));
                }
                st.case.boundary();
                last_plain = None;
            }
            i = j;
            continue;
        }
        let rel = out.len() - base;
        if !collapse && is_ws {
            push_seg(map, rel, i);
            match c {
                '\n' => out.push('\n'),
                '\t' => out.push('\t'),
                _ => out.push(if tt == TextTransform::FullWidth {
                    '\u{3000}'
                } else {
                    ' '
                }),
            }
            st.prev_space = false;
            st.case.boundary();
            last_plain = None;
            i += clen;
            continue;
        }
        st.prev_space = false;
        push_seg(map, rel, i);
        if tt == TextTransform::None && !small_caps {
            // Fast path: the case state only matters at the end of this
            // text (for a transformed text that follows).
            out.push(c);
            last_plain = Some(c);
        } else {
            let next = src.get(i + clen..).and_then(|s| s.chars().next());
            let at = out.len();
            if !push_transformed(c, next, tt, &mut st.case, out) {
                res.inexact = true;
            }
            if small_caps && !synthesize_small_caps(out, at, &mut extra.small_caps) {
                res.inexact = true;
            }
        }
        i += clen;
    }
    if let Some(c) = last_plain
        && !st.prev_space
    {
        st.case.observe(c);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn run(src: &str, mode: WhiteSpaceCollapse) -> (String, Vec<(u32, u32)>) {
        let mut style = ComputedStyle::initial();
        Arc::make_mut(&mut style.inherited).white_space_collapse = mode;
        let mut out = String::new();
        let mut st = WsState {
            prev_space: false,
            ..Default::default()
        };
        let mut map = Vec::new();
        process(
            src,
            &style,
            &mut out,
            &mut st,
            &mut map,
            &mut WsOut::default(),
        );
        (out, map)
    }

    #[test]
    fn white_space_matrix() {
        let src = " a \t b\n\n c\r\nd ";
        assert_eq!(run(src, WhiteSpaceCollapse::Collapse).0, " a b c d ");
        assert_eq!(
            run(src, WhiteSpaceCollapse::PreserveBreaks).0,
            " a b\n\nc\nd "
        );
        assert_eq!(
            run(src, WhiteSpaceCollapse::Preserve).0,
            " a \t b\n\n c \nd "
        );
        assert_eq!(
            run(src, WhiteSpaceCollapse::BreakSpaces).0,
            " a \t b\n\n c \nd "
        );
    }

    #[test]
    fn segment_breaks_between_cjk_are_removed() {
        assert_eq!(run("日本\n語", WhiteSpaceCollapse::Collapse).0, "日本語");
        assert_eq!(run("한\n국", WhiteSpaceCollapse::Collapse).0, "한 국");
        assert_eq!(
            run("a\u{200B}\nb", WhiteSpaceCollapse::Collapse).0,
            "a\u{200B}b"
        );
    }

    #[test]
    fn runs_with_multibyte_text_keep_the_source_map() {
        let (out, map) = run("  héllo  wörld\n日本 ", WhiteSpaceCollapse::Collapse);
        assert_eq!(out, " héllo wörld 日本 ");
        // A new segment starts wherever the output-to-source offset
        // changes: after each collapsed run of spaces.
        assert_eq!(map, vec![(0, 0), (1, 2), (8, 10)]);
        let (out, _) = run("a\u{200B}\nb", WhiteSpaceCollapse::Collapse);
        assert_eq!(out, "a\u{200B}b");
    }

    #[test]
    fn source_map_segments() {
        let (out, map) = run("ab   cd", WhiteSpaceCollapse::Collapse);
        assert_eq!(out, "ab cd");
        assert_eq!(map, vec![(0, 0), (3, 5)]);
    }

    #[test]
    fn small_caps_synthesis_marks_lowercase_runs() {
        let mut style = ComputedStyle::initial();
        Arc::make_mut(&mut style.font).variant_caps = FontVariantCaps::SmallCaps;
        let mut out = String::from(">");
        let mut st = WsState::default();
        let mut extra = WsOut::default();
        let res = process(
            "Abc d\u{FB01}!",
            &style,
            &mut out,
            &mut st,
            &mut Vec::new(),
            &mut extra,
        );
        // Lowercase letters become capitals (the fi ligature as FI, which
        // changes the length).
        assert_eq!(out, ">ABC DFI!");
        assert_eq!(extra.small_caps, vec![(2, 4), (5, 8)]);
        assert!(res.inexact);
    }
}
