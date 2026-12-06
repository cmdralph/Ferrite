//! Inline formatting and text layout with exact Ahem geometry (10px
//! characters, ascent 8, descent 2, `line-height: normal` = 10):
//! CSS Text 3/4 (white space, transforms, line breaking, alignment,
//! justification, spacing), CSS Overflow 3 `text-overflow`, CSS Pseudo 4
//! `::first-line` / `::first-letter`, CSS 2.1 §10.8 `vertical-align`,
//! UAX #9 bidi reordering, text hit testing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_gfx::Point;
use ferrite_layout::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, InlineEdges, LineFragment, TextFragment,
};

fn ws(s: &mut ComputedStyle, c: WhiteSpaceCollapse, w: TextWrapMode) {
    inh(s).white_space_collapse = c;
    inh(s).text_wrap_mode = w;
}

fn line_frags(l: &Laid, id: &str) -> Vec<Arc<LineFragment>> {
    let (f, _) = l.frag(id);
    f.children
        .iter()
        .filter_map(|c| match c {
            Fragment::Line(l) => Some(l.clone()),
            _ => None,
        })
        .collect()
}

/// Text fragments of a line in visual order with their x relative to the
/// line (descending into inline boxes).
fn texts(line: &LineFragment) -> Vec<(f32, Arc<TextFragment>)> {
    let mut out = Vec::new();
    fn walk(children: &[Fragment], x0: f32, out: &mut Vec<(f32, Arc<TextFragment>)>) {
        for c in children {
            match c {
                Fragment::Text(t) => out.push((x0 + t.rect.x(), t.clone())),
                Fragment::Box(b) => walk(&b.children, x0 + b.border_box.x(), out),
                Fragment::Line(_) => {}
            }
        }
    }
    walk(&line.children, 0.0, &mut out);
    out
}

/// Box fragments of a line (inline box pieces and atomics), with x/y
/// relative to the line.
fn boxes(line: &LineFragment) -> Vec<(Point, Arc<BoxFragment>)> {
    let mut out = Vec::new();
    fn walk(children: &[Fragment], o: Point, out: &mut Vec<(Point, Arc<BoxFragment>)>) {
        for c in children {
            if let Fragment::Box(b) = c {
                let p = Point::new(o.x + b.border_box.x(), o.y + b.border_box.y());
                out.push((p, b.clone()));
                if matches!(b.kind, BoxFragmentKind::Inline { .. }) {
                    walk(&b.children, p, out);
                }
            }
        }
    }
    walk(&line.children, Point::ZERO, &mut out);
    out
}

fn glyph_chars(t: &TextFragment) -> String {
    t.runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .filter_map(|g| char::from_u32(g.id.0))
        .collect()
}

fn glyph_xs(t: &TextFragment) -> Vec<f32> {
    t.runs
        .iter()
        .flat_map(|r| r.glyphs.iter().map(|g| g.x))
        .collect()
}

/// Visual glyph string of a whole line (glyph ids in visual order).
fn visual(line: &LineFragment) -> String {
    texts(line).iter().map(|(_, t)| glyph_chars(t)).collect()
}

// ---------------------------------------------------------------------
// White space (CSS Text 3 §4)
// ---------------------------------------------------------------------

#[test]
fn white_space_matrix() {
    let html = "<body><div id=d>  a  b\n  c  </div></body>";
    let case = |c: WhiteSpaceCollapse, w: TextWrapMode| {
        layout(
            html,
            &[rule("#d", move |s| {
                width(s, 1000.0);
                ws(s, c, w);
            })],
        )
        .line_texts("d")
    };
    use TextWrapMode::*;
    use WhiteSpaceCollapse::*;
    assert_eq!(case(Collapse, Wrap), vec!["a b c"]); // normal
    assert_eq!(case(Collapse, NoWrap), vec!["a b c"]); // nowrap
    assert_eq!(case(Preserve, NoWrap), vec!["  a  b", "  c  "]); // pre
    assert_eq!(case(Preserve, Wrap), vec!["  a  b", "  c  "]); // pre-wrap
    assert_eq!(case(BreakSpaces, Wrap), vec!["  a  b", "  c  "]); // break-spaces
    assert_eq!(case(PreserveBreaks, Wrap), vec!["a b", "c"]); // pre-line
}

#[test]
fn pre_wrap_spaces_hang_and_break_spaces_wrap() {
    let l = layout(
        "<body><div id=h>aaa   bbb</div><div id=r>aaa   bbb</div><div id=b>aa  bb</div></body>",
        &[
            rule("div", |s| width(s, 30.0)),
            rule("#h", |s| {
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap)
            }),
            rule("#r", |s| {
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap);
                inh(s).text_align = TextAlign::Right;
            }),
            rule("#b", |s| {
                ws(s, WhiteSpaceCollapse::BreakSpaces, TextWrapMode::Wrap)
            }),
        ],
    );
    // pre-wrap: the spaces stay on the first line and hang.
    assert_eq!(l.line_texts("h"), vec!["aaa   ", "bbb"]);
    // Hanging spaces do not count for alignment: "aaa" is flush right.
    let lr = line_frags(&l, "r");
    assert_eq!(texts(&lr[0])[0].0, 0.0);
    // break-spaces: spaces take up room and wrap.
    assert_eq!(l.line_texts("b"), vec!["aa ", " bb"]);
}

#[test]
fn preserved_newlines_make_lines() {
    let l = layout(
        "<body><pre id=p>a\n\nb</pre><div id=pl>a  \n  b</div></body>",
        &[
            rule("pre", |s| {
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap)
            }),
            rule("#pl", |s| {
                ws(s, WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Wrap)
            }),
        ],
    );
    assert_eq!(l.line_texts("p"), vec!["a", "", "b"]);
    assert_eq!(l.rect("p").height(), 30.0);
    assert_eq!(l.line_texts("pl"), vec!["a", "b"]);
}

#[test]
fn tabs_align_to_tab_stops() {
    let l = layout(
        "<body><pre id=a>a\tb</pre><pre id=b>a\tb</pre><pre id=c>aaaa\tb</pre></body>",
        &[
            rule("pre", |s| {
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap)
            }),
            rule("#b", |s| inh(s).tab_size = 4.0),
            rule("#c", |s| inh(s).tab_size = 4.5),
        ],
    );
    let x_of_b = |id: &str| {
        let lines = line_frags(&l, id);
        texts(&lines[0])
            .iter()
            .find(|(_, t)| &*t.text == "b")
            .map(|(x, _)| *x)
            .unwrap()
    };
    // Default tab-size 8 spaces = 80px.
    assert_eq!(x_of_b("a"), 80.0);
    assert_eq!(x_of_b("b"), 40.0);
    // Stops every 45px; "aaaa" ends at 40, 5px short of the stop: that
    // is not less than 0.5ch, so the tab goes to 45.
    assert_eq!(x_of_b("c"), 45.0);
}

#[test]
fn tab_closer_than_half_ch_skips_to_next_stop() {
    let l = layout(
        "<body><pre id=a>aaaa\tb</pre></body>",
        &[rule("pre", |s| {
            ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap);
            inh(s).tab_size = 4.2; // stops every 42px; "aaaa" ends at 40
        })],
    );
    let lines = line_frags(&l, "a");
    let (x, _) = texts(&lines[0])
        .into_iter()
        .find(|(_, t)| &*t.text == "b")
        .unwrap();
    assert_eq!(x, 84.0);
}

#[test]
fn text_transform() {
    let l = layout(
        "<body><div id=u>straße</div><div id=c>hello (world) don't</div><div id=f>ab</div></body>",
        &[
            rule("#u", |s| inh(s).text_transform = TextTransform::Uppercase),
            rule("#c", |s| inh(s).text_transform = TextTransform::Capitalize),
            rule("#f", |s| inh(s).text_transform = TextTransform::FullWidth),
        ],
    );
    assert_eq!(l.line_texts("u"), vec!["STRASSE"]);
    assert_eq!(l.line_texts("c"), vec!["Hello (World) Don't"]);
    assert_eq!(l.line_texts("f"), vec!["ａｂ"]);
    // Source ranges still cover the source text.
    let lines = line_frags(&l, "u");
    let t = &texts(&lines[0])[0].1;
    assert_eq!(t.source_range, Some(0.."straße".len()));
}

// ---------------------------------------------------------------------
// Line breaking (CSS Text 3 §5)
// ---------------------------------------------------------------------

#[test]
fn word_break_break_all_and_keep_all() {
    let l = layout(
        "<body><div id=a>aaaa bbbb</div><div id=k>日本語 テキスト</div><div id=n>日本語 テキスト</div></body>",
        &[
            rule("div", |s| width(s, 25.0)),
            rule("#a", |s| inh(s).word_break = WordBreak::BreakAll),
            rule("#k", |s| inh(s).word_break = WordBreak::KeepAll),
        ],
    );
    assert_eq!(l.line_texts("a"), vec!["aa", "aa", "bb", "bb"]);
    assert_eq!(l.line_texts("k"), vec!["日本語", "テキスト"]);
    assert_eq!(l.line_texts("n"), vec!["日本", "語", "テキ", "スト"]);
}

#[test]
fn overflow_wrap_and_min_content() {
    let l = layout(
        "<body><div id=any>aaaa bb</div><div id=bw>aaaa bb</div><div id=wb>aaaa bb</div>\
         <div id=nar>aaaaaaaaaa</div></body>",
        &[
            rule("#any", |s| {
                b(s).width = ferrite_css::values::Size::MinContent;
                inh(s).overflow_wrap = OverflowWrap::Anywhere;
            }),
            rule("#bw", |s| {
                b(s).width = ferrite_css::values::Size::MinContent;
                inh(s).overflow_wrap = OverflowWrap::BreakWord;
            }),
            rule("#wb", |s| {
                b(s).width = ferrite_css::values::Size::MinContent;
                inh(s).word_break = WordBreak::BreakWord;
            }),
            rule("#nar", |s| {
                width(s, 35.0);
                inh(s).overflow_wrap = OverflowWrap::BreakWord;
            }),
        ],
    );
    // anywhere counts for min-content: one character.
    assert_eq!(l.rect("any").width(), 10.0);
    assert_eq!(l.line_texts("any").len(), 6);
    // break-word does not: the longest word.
    assert_eq!(l.rect("bw").width(), 40.0);
    assert_eq!(l.line_texts("bw"), vec!["aaaa", "bb"]);
    // word-break: break-word behaves as overflow-wrap: anywhere.
    assert_eq!(l.rect("wb").width(), 10.0);
    assert_eq!(l.line_texts("nar"), vec!["aaa", "aaa", "aaa", "a"]);
}

#[test]
fn overflow_wrap_does_not_break_nowrap_text() {
    let l = layout(
        "<body><div id=d>aaaaaa bb</div><div id=m>aaaa</div></body>",
        &[
            rule("#d", |s| {
                width(s, 30.0);
                inh(s).overflow_wrap = OverflowWrap::Anywhere;
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
            }),
            rule("#m", |s| {
                b(s).width = ferrite_css::values::Size::MinContent;
                inh(s).overflow_wrap = OverflowWrap::Anywhere;
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["aaaaaa bb"]);
    assert_eq!(l.rect("m").width(), 40.0);
}

#[test]
fn soft_hyphen_shows_a_hyphen_when_broken() {
    let l = layout(
        "<body><div id=d>aaa\u{AD}bbb</div><div id=w>aaa\u{AD}bbb</div></body>",
        &[
            rule("#d", |s| width(s, 45.0)),
            rule("#w", |s| width(s, 100.0)),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["aaa\u{AD}", "bbb"]);
    let lines = line_frags(&l, "d");
    let t = &texts(&lines[0])[0].1;
    // Three letters and the hyphen (U+2010); the soft hyphen itself has
    // no glyph.
    assert_eq!(glyph_chars(t), "aaa\u{2010}");
    assert_eq!(t.rect.width(), 40.0);
    // Unbroken: invisible and zero width.
    let lines = line_frags(&l, "w");
    let t = &texts(&lines[0])[0].1;
    assert_eq!(glyph_chars(t), "aaabbb");
    assert_eq!(t.rect.width(), 60.0);
}

#[test]
fn wbr_and_nowrap_nearest_common_ancestor() {
    let l = layout(
        "<body><div id=w>aaa<wbr>bbb</div>\
         <div id=n>aaa <span id=s>bbb ccc</span> ddd</div></body>",
        &[
            rule("div", |s| width(s, 60.0)),
            rule("#w", |s| width(s, 45.0)),
            rule("#s", |s| inh(s).text_wrap_mode = TextWrapMode::NoWrap),
        ],
    );
    assert_eq!(l.line_texts("w"), vec!["aaa", "bbb"]);
    // Spaces inside the nowrap span do not wrap; the ones around it do.
    assert_eq!(l.line_texts("n"), vec!["aaa", "bbb ccc", "ddd"]);
}

#[test]
fn atomic_inlines_break_even_next_to_nbsp() {
    let l = layout(
        "<body><div id=d>aaa\u{A0}<span id=ib></span>\u{A0}bbb</div></body>",
        &[
            rule("#d", |s| width(s, 60.0)),
            rule("#ib", |s| {
                b(s).display = Display::INLINE_BLOCK;
                width(s, 20.0);
                height(s, 10.0);
            }),
        ],
    );
    assert_eq!(l.lines("d").len(), 2);
    assert_eq!(l.rect("ib"), r(40.0, 0.0, 20.0, 10.0));
}

// ---------------------------------------------------------------------
// Alignment, justification, spacing, indent (CSS Text 3 §6–8)
// ---------------------------------------------------------------------

#[test]
fn text_align_values_and_direction() {
    let l = layout(
        "<body><div id=s>aa</div><div id=e>aa</div><div id=rs>aa</div><div id=re>aa</div>\
         <div id=c>aaa</div><div id=mp><p id=child>aa</p></div></body>",
        &[
            rule("div", |s| width(s, 100.0)),
            rule("#s", |s| inh(s).text_align = TextAlign::Start),
            rule("#e", |s| inh(s).text_align = TextAlign::End),
            rule("#rs", |s| {
                inh(s).direction = Direction::Rtl;
                inh(s).text_align = TextAlign::Start;
            }),
            rule("#re", |s| {
                inh(s).direction = Direction::Rtl;
                inh(s).text_align = TextAlign::End;
            }),
            rule("#c", |s| inh(s).text_align = TextAlign::Center),
            rule("#mp", |s| inh(s).text_align = TextAlign::End),
            rule("#child", |s| {
                inh(s).direction = Direction::Rtl;
                inh(s).text_align = TextAlign::MatchParent;
            }),
        ],
    );
    let x = |id: &str| texts(&line_frags(&l, id)[0])[0].0;
    assert_eq!(x("s"), 0.0);
    assert_eq!(x("e"), 80.0);
    assert_eq!(x("rs"), 80.0);
    assert_eq!(x("re"), 0.0);
    assert_eq!(x("c"), 35.0);
    // match-parent: the parent's `end` in the parent's (ltr) direction.
    assert_eq!(x("child"), 80.0);
}

#[test]
fn justify_expands_word_separators() {
    let l = layout(
        "<body><div id=j>aaa bbb ccc ddd</div><div id=jl>aaa bbb ccc ddd</div>\
         <div id=jb>aa bb<br>cc dd</div></body>",
        &[
            rule("div", |s| {
                width(s, 100.0);
                inh(s).text_align = TextAlign::Justify;
            }),
            rule("#jl", |s| inh(s).text_align_last = TextAlign::Justify),
        ],
    );
    let lines = line_frags(&l, "j");
    assert_eq!(l.line_texts("j"), vec!["aaa bbb", "ccc ddd"]);
    let t = &texts(&lines[0])[0].1;
    // 30px of free space goes to the one separator.
    assert_eq!(glyph_xs(t), vec![0.0, 10.0, 20.0, 30.0, 70.0, 80.0, 90.0]);
    assert_eq!(t.rect.width(), 100.0);
    // The last line is start-aligned (text-align-last: auto).
    let t = &texts(&lines[1])[0].1;
    assert_eq!(glyph_xs(t), vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
    // text-align-last: justify justifies it too.
    let lines = line_frags(&l, "jl");
    let t = &texts(&lines[1])[0].1;
    assert_eq!(glyph_xs(t)[4], 70.0);
    // Lines ending in a forced break are not justified.
    let lines = line_frags(&l, "jb");
    assert_eq!(texts(&lines[0])[0].1.rect.width(), 50.0);
}

#[test]
fn justify_across_inline_boxes() {
    let l = layout(
        "<body><div id=j>aa <b id=b>bb</b> cc dd</div></body>",
        &[
            rule("#j", |s| {
                width(s, 100.0);
                inh(s).text_align = TextAlign::Justify;
            }),
            rule("b", |s| b(s).display = Display::INLINE),
        ],
    );
    // "aa bb cc" (80) + " dd" does not fit: two separators share 20px.
    assert_eq!(l.line_texts("j"), vec!["aa bb cc", "dd"]);
    assert_eq!(l.rect("b"), r(40.0, 0.0, 20.0, 10.0));
    let lines = line_frags(&l, "j");
    let ts = texts(&lines[0]);
    let last = ts.last().unwrap();
    assert_eq!(last.0 + last.1.rect.width(), 100.0);
}

#[test]
fn indent_letter_and_word_spacing() {
    let l = layout(
        "<body><div id=i>aa bb</div><div id=ir>aa</div><div id=ls>ab</div><div id=w>a b</div>\
         <div id=wp>a b</div></body>",
        &[
            rule("div", |s| width(s, 100.0)),
            rule("#i", |s| {
                inh(s).text_indent = px(20.0);
                width(s, 60.0);
            }),
            rule("#ir", |s| {
                inh(s).text_indent = px(20.0);
                inh(s).direction = Direction::Rtl;
            }),
            rule("#ls", |s| inh(s).letter_spacing = Some(3.0)),
            rule("#w", |s| inh(s).word_spacing = px(5.0)),
            rule("#wp", |s| inh(s).word_spacing = pct(50.0)),
        ],
    );
    // Indent on the first line only: "aa bb" (50) + 20 does not fit in 60.
    assert_eq!(l.line_texts("i"), vec!["aa", "bb"]);
    let li = line_frags(&l, "i");
    assert_eq!(texts(&li[0])[0].0, 20.0);
    assert_eq!(texts(&li[1])[0].0, 0.0);
    // RTL: the indent is at the right.
    assert_eq!(texts(&line_frags(&l, "ir")[0])[0].0, 60.0);
    let t = &texts(&line_frags(&l, "ls")[0])[0].1;
    assert_eq!(glyph_xs(t), vec![0.0, 13.0]);
    assert_eq!(t.rect.width(), 26.0);
    let t = &texts(&line_frags(&l, "w")[0])[0].1;
    assert_eq!(glyph_xs(t), vec![0.0, 10.0, 25.0]);
    let t = &texts(&line_frags(&l, "wp")[0])[0].1;
    assert_eq!(glyph_xs(t), vec![0.0, 10.0, 25.0]);
}

#[test]
fn text_overflow_ellipsis() {
    let l = layout(
        "<body><div id=e>aaaaaaaaaa</div><div id=v>aaaaaaaaaa</div><div id=r>abcdefghij</div></body>",
        &[
            rule("div", |s| {
                width(s, 50.0);
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
                Arc::make_mut(&mut s.text_reset).text_overflow = TextOverflow::Ellipsis;
                b(s).overflow_x = Overflow::Hidden;
                b(s).overflow_y = Overflow::Hidden;
            }),
            rule("#v", |s| {
                b(s).overflow_x = Overflow::Visible;
                b(s).overflow_y = Overflow::Visible;
            }),
            rule("#r", |s| inh(s).direction = Direction::Rtl),
        ],
    );
    assert_eq!(l.line_texts("e"), vec!["aaaa\u{2026}"]);
    let lines = line_frags(&l, "e");
    let ts = texts(&lines[0]);
    assert_eq!(ts[1].0, 40.0);
    assert_eq!(ts[1].1.rect.width(), 10.0);
    // Only clipping containers get an ellipsis.
    assert_eq!(l.line_texts("v"), vec!["aaaaaaaaaa"]);
    // Right-to-left: the end edge is on the left. The Latin run (level 2)
    // is start-aligned to the right edge, so its end ("ghij") stays.
    let lines = line_frags(&l, "r");
    let ts = texts(&lines[0]);
    assert_eq!(&*ts[0].1.text, "\u{2026}");
    assert_eq!(ts[0].0, 0.0);
    assert_eq!(glyph_chars(&ts[1].1), "ghij");
    assert_eq!(&*ts[1].1.text, "ghij");
    assert_eq!(ts[1].0, 10.0);
}

// ---------------------------------------------------------------------
// ::first-line and ::first-letter (CSS Pseudo 4)
// ---------------------------------------------------------------------

#[test]
fn first_line_styles_the_first_formatted_line() {
    let l = layout(
        "<body><div id=d>aa bb cc dd</div><div id=o><p id=p>aa bb cc dd</p></div></body>",
        &[
            rule("div", |s| width(s, 100.0)),
            pseudo_rule("#d", PseudoElement::FirstLine, |s| font(s).size = 20.0),
            pseudo_rule("#o", PseudoElement::FirstLine, |s| {
                font(s).size = 20.0;
                inh(s).text_transform = TextTransform::Uppercase;
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["aa bb", "cc dd"]);
    let lines = l.lines("d");
    assert_eq!(lines[0].height(), 20.0);
    assert_eq!(lines[1].height(), 10.0);
    let lf = line_frags(&l, "d");
    assert_eq!(texts(&lf[0])[0].1.rect.width(), 100.0);
    assert_eq!(texts(&lf[1])[0].1.rect.width(), 50.0);
    // Inherited into the first block child; transforms apply to it only.
    assert_eq!(l.line_texts("p"), vec!["AA BB", "cc dd"]);
}

#[test]
fn first_line_transform_that_changes_lengths() {
    // U+FB01 (3 bytes) uppercases to "FI" (2 bytes): the first line's end
    // is mapped back to the normal text through the source offsets.
    let l = layout(
        "<body><div id=d>\u{FB01}x \u{FB01}y \u{FB01}z</div></body>",
        &[
            rule("#d", |s| width(s, 40.0)),
            pseudo_rule("#d", PseudoElement::FirstLine, |s| {
                inh(s).text_transform = TextTransform::Uppercase;
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["FIX", "\u{FB01}y", "\u{FB01}z"]);
}

#[test]
fn first_letter_with_punctuation() {
    let l = layout(
        "<body><div id=d>\u{201C}Hello\u{201D} world</div></body>",
        &[pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
            font(s).size = 30.0;
        })],
    );
    let lines = line_frags(&l, "d");
    let bx = boxes(&lines[0]);
    let (p, fl) = bx
        .iter()
        .find(|(_, b)| b.pseudo == Some(PseudoElement::FirstLetter))
        .unwrap();
    // The opening quote and the H, at 30px each.
    assert_eq!(fl.border_box.width(), 60.0);
    assert_eq!(p.x, 0.0);
    assert_eq!(l.line_texts("d"), vec!["\u{201C}Hello\u{201D} world"]);
    // Line: root strut [-8, 2], first letter [-24, 6]: 30px tall.
    assert_eq!(l.lines("d")[0].height(), 30.0);
}

// ---------------------------------------------------------------------
// vertical-align (CSS 2.1 §10.8)
// ---------------------------------------------------------------------

fn valign_case(va: VerticalAlign, size: f32) -> (f32, f32, ferrite_gfx::Rect) {
    let l = layout(
        "<body><div id=d>x<span id=s>y</span></div></body>",
        &[rule("#s", move |s| {
            b(s).vertical_align = va.clone();
            font(s).size = size;
        })],
    );
    let line = &line_frags(&l, "d")[0];
    (line.rect.height(), line.baseline, l.rect("s"))
}

#[test]
fn vertical_align_keywords() {
    // sub: font-size / 5 + 1 = 3px down.
    let (h, bl, s) = valign_case(VerticalAlign::Sub, 10.0);
    assert_eq!((h, bl), (13.0, 8.0));
    assert_eq!(s, r(10.0, 3.0, 10.0, 10.0));
    // super: font-size / 3 + 1 up.
    let (h, bl, _) = valign_case(VerticalAlign::Super, 10.0);
    assert!((h - (10.0 + 10.0 / 3.0 + 1.0)).abs() < 1e-4, "{h}");
    assert!((bl - (8.0 + 10.0 / 3.0 + 1.0)).abs() < 1e-4, "{bl}");
    // text-top with a 20px font: its top at the parent's content top.
    let (h, bl, s) = valign_case(VerticalAlign::TextTop, 20.0);
    assert_eq!((h, bl), (20.0, 8.0));
    assert_eq!(s.y(), 0.0);
    // text-bottom: its bottom at the parent's content bottom.
    let (h, bl, s) = valign_case(VerticalAlign::TextBottom, 20.0);
    assert_eq!((h, bl), (20.0, 18.0));
    assert_eq!(s.y(), 0.0);
    // middle: midpoint at baseline - x-height / 2 (4px).
    let (h, bl, s) = valign_case(VerticalAlign::Middle, 20.0);
    assert_eq!((h, bl), (20.0, 14.0));
    assert_eq!(s.y(), 0.0);
    // Length and percentage (of the box's own line-height).
    let (h, _, _) = valign_case(VerticalAlign::Length(px(5.0)), 10.0);
    assert_eq!(h, 15.0);
    let (h, _, _) = valign_case(VerticalAlign::Length(pct(50.0)), 10.0);
    assert_eq!(h, 15.0);
}

#[test]
fn css21_line_height_from_strut_and_inline_boxes() {
    // CSS 2.1 §10.8.1: the line box spans the line-height boxes of the
    // strut and every inline box. Root: font 10px, line-height 20px
    // (half-leading 5: [-13, 7] around the baseline). The span: 20px font
    // with line-height 20px (no leading: [-16, 4]). Line: [-16, 7] = 23.
    let l = layout(
        "<body><div id=d>x<span id=s>Y</span>z</div></body>",
        &[
            rule("#d", |s| font(s).line_height = LineHeight::Px(20.0)),
            rule("#s", |s| font(s).size = 20.0),
        ],
    );
    let line = &line_frags(&l, "d")[0];
    assert_eq!(line.rect.height(), 23.0);
    assert_eq!(line.baseline, 16.0);
    // The span's content area (ascent 16) starts at the line top; the
    // root's text sits on the shared baseline.
    assert_eq!(l.rect("s"), r(10.0, 0.0, 20.0, 20.0));
    assert_eq!(texts(line)[0].1.rect.y(), 8.0);
    // A number line-height scales with each box's font: 1.5 → root
    // [-10.5, 4.5], span [-21, 9]: 30px.
    let l = layout(
        "<body><div id=d>x<span id=s>Y</span>z</div></body>",
        &[
            rule("#d", |s| font(s).line_height = LineHeight::Number(1.5)),
            rule("#s", |s| font(s).size = 20.0),
        ],
    );
    assert_eq!(line_frags(&l, "d")[0].rect.height(), 30.0);
}

#[test]
fn vertical_align_top_and_bottom_grow_the_line() {
    let case = |va: VerticalAlign| {
        let l = layout(
            "<body><div id=d>x<span id=ib></span></div></body>",
            &[rule("#ib", move |s| {
                b(s).display = Display::INLINE_BLOCK;
                b(s).vertical_align = va.clone();
                width(s, 10.0);
                height(s, 30.0);
            })],
        );
        let line = &line_frags(&l, "d")[0];
        (line.rect.height(), line.baseline, l.rect("ib"))
    };
    let (h, bl, ib) = case(VerticalAlign::Top);
    assert_eq!((h, bl), (30.0, 8.0));
    assert_eq!(ib.y(), 0.0);
    let (h, bl, ib) = case(VerticalAlign::Bottom);
    assert_eq!((h, bl), (30.0, 28.0));
    assert_eq!(ib.y(), 0.0);
}

#[test]
fn top_aligned_inline_box_carries_its_descendants() {
    let l = layout(
        "<body><div id=d>x<span id=t>a<span id=big>B</span></span></div></body>",
        &[
            rule("#t", |s| b(s).vertical_align = VerticalAlign::Top),
            rule("#big", |s| font(s).size = 30.0),
        ],
    );
    // The aligned subtree is 30px tall ([-24, 6] around its baseline) and
    // sits at the line top; the line grows to 30px.
    let line = &line_frags(&l, "d")[0];
    assert_eq!(line.rect.height(), 30.0);
    assert_eq!(line.baseline, 8.0);
    assert_eq!(l.rect("big").y(), 0.0);
    // The span's own content area: baseline 24 from the top, ascent 8.
    assert_eq!(l.rect("t").y(), 16.0);
}

#[test]
fn atomic_inline_baselines() {
    let l = layout(
        "<body><div id=a>x<span id=ib>a<br>b</span></div><div id=h>x<span id=oh>a</span></div>\
         <div id=e>x<span id=em></span></div></body>",
        &[
            rule("#ib", |s| b(s).display = Display::INLINE_BLOCK),
            rule("#oh", |s| {
                b(s).display = Display::INLINE_BLOCK;
                b(s).overflow_x = Overflow::Hidden;
                b(s).overflow_y = Overflow::Hidden;
                height(s, 20.0);
            }),
            rule("#em", |s| {
                b(s).display = Display::INLINE_BLOCK;
                width(s, 10.0);
                height(s, 15.0);
                margin(s, 0.0, 0.0, 5.0, 0.0);
            }),
        ],
    );
    // Last line box baseline (18) on the root baseline.
    assert_eq!(l.lines("a")[0].height(), 20.0);
    assert_eq!(l.rect("ib").y(), 0.0);
    // overflow: hidden: the bottom margin edge is the baseline.
    assert_eq!(l.lines("h")[0].height(), 22.0);
    assert_eq!(l.rect("oh").y(), l.rect("h").y());
    // No line boxes: the bottom margin edge (margin-bottom 5).
    let line = &line_frags(&l, "e")[0];
    assert_eq!(line.baseline, 20.0);
    assert_eq!(line.rect.height(), 22.0);
}

#[test]
fn inline_padding_does_not_affect_line_height() {
    let l = layout(
        "<body><div id=d>x<span id=s>y</span></div></body>",
        &[rule("#s", |s| {
            padding(s, 10.0);
            border(s, 2.0);
        })],
    );
    assert_eq!(l.lines("d")[0].height(), 10.0);
    // Border box: content area (0..10) outset by 12 vertically.
    assert_eq!(l.rect("s"), r(10.0, -12.0, 34.0, 34.0));
}

#[test]
fn empty_inline_boxes() {
    let l = layout(
        "<body><div id=p><span id=s></span></div><div id=n><span></span></div></body>",
        &[rule("#s", |s| {
            sp(s).padding = [px(0.0), px(10.0), px(0.0), px(10.0)];
        })],
    );
    // Padding makes the line exist; a bare empty span does not.
    assert_eq!(l.rect("p").height(), 10.0);
    assert_eq!(l.rect("s").width(), 20.0);
    assert_eq!(l.rect("n").height(), 0.0);
}

#[test]
fn end_edge_after_trimmed_space_counts_for_fitting() {
    let l = layout(
        "<body><div id=d>aaa <b id=b>bbb </b>ccc</div></body>",
        &[
            rule("#d", |s| width(s, 75.0)),
            rule("#b", |s| {
                sp(s).padding = [px(0.0), px(10.0), px(0.0), px(0.0)];
            }),
        ],
    );
    // "aaa bbb" (70) plus the 10px end edge after the trimmed space does
    // not fit in 75px; neither does "bbb" + edge + " ccc" (80).
    assert_eq!(l.line_texts("d"), vec!["aaa", "bbb", "ccc"]);
}

#[test]
fn css21_inline_box_split_across_lines() {
    // CSS 2.1 §9.4.2 example: an inline box split over lines with padding,
    // border and margin only on its first and last pieces.
    let l = layout(
        "<body><div id=d>aa <em id=e>bb cc dd</em> ee</div></body>",
        &[
            rule("#d", |s| width(s, 60.0)),
            rule("#e", |s| {
                margin(s, 0.0, 3.0, 0.0, 3.0);
                sp(s).padding = [px(0.0), px(2.0), px(0.0), px(2.0)];
                border(s, 1.0);
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["aa bb", "cc dd", "ee"]);
    let pieces = l.rects("e");
    assert_eq!(pieces.len(), 2);
    // First piece: after "aa " (30), left margin 3, then border+padding 3.
    // Content area 0..10, outset by the 1px border: y -1, height 12.
    assert_eq!(pieces[0], r(33.0, -1.0, 23.0, 12.0));
    // Second piece: "cc dd" (50) + padding 2 + border 1 + margin 3.
    assert_eq!(pieces[1], r(0.0, 9.0, 53.0, 12.0));
}

// ---------------------------------------------------------------------
// Bidi (UAX #9, CSS Writing Modes 3 §2)
// ---------------------------------------------------------------------

#[test]
fn bidi_hebrew_in_ltr_paragraph() {
    let l = layout("<body><div id=d>abc אבג def</div></body>", &[]);
    let line = &line_frags(&l, "d")[0];
    assert_eq!(visual(line), "abc גבא def");
    let ts = texts(line);
    // The RTL run sits between the two LTR runs.
    let rtl = ts.iter().find(|(_, t)| t.text.contains('א')).unwrap();
    assert_eq!(rtl.0, 40.0);
    assert_eq!(glyph_xs(&rtl.1), vec![0.0, 10.0, 20.0]);
}

#[test]
fn bidi_numbers_in_rtl_paragraph() {
    let l = layout(
        "<body><div id=d>אב 123 גד</div></body>",
        &[rule("#d", |s| {
            inh(s).direction = Direction::Rtl;
            width(s, 200.0);
        })],
    );
    let line = &line_frags(&l, "d")[0];
    assert_eq!(visual(line), "דג 123 בא");
    // Start alignment is the right edge.
    let ts = texts(line);
    let last = ts.last().unwrap();
    assert_eq!(last.0 + last.1.rect.width(), 200.0);
    assert_eq!(ts[0].0, 110.0);
}

#[test]
fn bidi_arabic_and_european_numbers() {
    let l = layout(
        "<body><div id=d>abc \u{0627}\u{0644}\u{0639} 45 xyz</div></body>",
        &[],
    );
    let line = &line_frags(&l, "d")[0];
    // "45" after Arabic letters is at level 2 inside the RTL run: the run
    // reverses around it.
    assert_eq!(visual(line), "abc 45 \u{0639}\u{0644}\u{0627} xyz");
}

#[test]
fn bidi_override_and_isolate() {
    let l = layout(
        "<body><div id=o>x<span id=s>abc</span>y</div><div id=i>אב <span id=iso>abc!</span> גד</div></body>",
        &[
            rule("#s", |s| {
                inh(s).direction = Direction::Rtl;
                Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::BidiOverride;
            }),
            rule("#i", |s| inh(s).direction = Direction::Rtl),
            rule("#iso", |s| {
                inh(s).direction = Direction::Ltr;
                Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::Isolate;
            }),
        ],
    );
    assert_eq!(visual(&line_frags(&l, "o")[0]), "xcbay");
    // The isolated LTR span keeps its "!" at its end (right).
    assert_eq!(visual(&line_frags(&l, "i")[0]), "דג abc! בא");
}

#[test]
fn bidi_splits_inline_boxes_with_edges_in_visual_order() {
    let l = layout(
        "<body><div id=d>x <span id=s>אב</span> גד</div></body>",
        &[rule("#s", |s| {
            sp(s).padding = [px(0.0), px(2.0), px(0.0), px(1.0)];
        })],
    );
    // Logical: "x " [span: "אב"] " גד"; visual: "x " "דג " "בא".
    let line = &line_frags(&l, "d")[0];
    assert_eq!(visual(line), "x דג בא");
    // One piece, at the right; it carries both edges.
    let pieces = l.rects("s");
    assert_eq!(pieces.len(), 1);
    assert_eq!(pieces[0], r(50.0, 0.0, 23.0, 10.0));
    let l = layout(
        "<body><div id=d>x <span id=s>y אב</span> גד</div></body>",
        &[rule("#s", |s| {
            sp(s).padding = [px(0.0), px(2.0), px(0.0), px(1.0)];
        })],
    );
    // Logical: "x " [span: "y " "אב"] " גד" → visual "x y " "דג " "בא":
    // the span is split in two pieces around the outer RTL text.
    let line = &line_frags(&l, "d")[0];
    assert_eq!(visual(line), "x y דג בא");
    let pieces = l.rects("s");
    assert_eq!(pieces.len(), 2);
    // Left piece: start (left) edge 1px + "y " (20).
    assert_eq!(pieces[0], r(20.0, 0.0, 21.0, 10.0));
    // Right piece: "בא" (20) + end (right) edge 2px.
    assert_eq!(pieces[1], r(71.0, 0.0, 22.0, 10.0));
    let kinds: Vec<_> = boxes(line)
        .iter()
        .filter(|(_, b)| b.pseudo.is_none() && matches!(b.kind, BoxFragmentKind::Inline { .. }))
        .map(|(_, b)| b.kind.clone())
        .collect();
    assert_eq!(
        kinds,
        vec![
            BoxFragmentKind::Inline {
                edges: InlineEdges {
                    start: true,
                    end: false
                }
            },
            BoxFragmentKind::Inline {
                edges: InlineEdges {
                    start: false,
                    end: true
                }
            },
        ]
    );
}

#[test]
fn rtl_inline_box_split_across_lines_puts_start_edge_on_the_right() {
    let l = layout(
        "<body><div id=d>אא <span id=s>בב גג</span></div></body>",
        &[
            rule("#d", |s| {
                inh(s).direction = Direction::Rtl;
                width(s, 60.0);
            }),
            rule("#s", |s| {
                sp(s).padding = [px(0.0), px(3.0), px(0.0), px(5.0)];
            }),
        ],
    );
    assert_eq!(l.lines("d").len(), 2);
    // Over-constrained margins: the containing block's direction (`ltr`,
    // the body) decides that the right margin gives way (CSS 2.1 §10.3.3),
    // so the RTL block sits at the left of the 800px body.
    let dx = l.rect("d").x();
    assert_eq!(dx, 0.0);
    let pieces: Vec<_> = l.rects("s").iter().map(|p| p.translate(-dx, 0.0)).collect();
    assert_eq!(pieces.len(), 2);
    // First line, right-aligned: "אא " (30) at the right, then the span's
    // start (right) edge of 3px and "בב" to its left.
    assert_eq!(pieces[0], r(60.0 - 30.0 - 23.0, 0.0, 23.0, 10.0));
    // Second line: "גג" with the end (left) edge of 5px.
    assert_eq!(pieces[1], r(60.0 - 25.0, 10.0, 25.0, 10.0));
}

// ---------------------------------------------------------------------
// Floats (CSS 2.1 §9.5)
// ---------------------------------------------------------------------

#[test]
fn tall_line_is_rechecked_against_floats_below_the_strut() {
    let l = layout(
        "<body><div id=c><div id=a></div><div id=bf></div>aaa <span id=ib></span></div></body>",
        &[
            rule("#c", |s| width(s, 100.0)),
            rule("#a", |s| {
                b(s).float = Float::Left;
                width(s, 20.0);
                height(s, 30.0);
            }),
            rule("#bf", |s| {
                b(s).float = Float::Right;
                b(s).clear = Clear::Left;
                width(s, 50.0);
                height(s, 10.0);
            }),
            rule("#ib", |s| {
                b(s).display = Display::INLINE_BLOCK;
                width(s, 30.0);
                height(s, 40.0);
            }),
        ],
    );
    assert_eq!(l.rect("bf"), r(50.0, 30.0, 50.0, 10.0));
    // "aaa " + the 40px tall inline-block (70) fits beside float a alone
    // (80px) but not over the line's real height, which reaches float bf
    // (30px wide band): the inline-block goes to the next line.
    let lines = l.lines("c");
    assert_eq!(lines[0].x(), 20.0);
    assert_eq!(l.line_texts("c")[0], "aaa");
}

// ---------------------------------------------------------------------
// Intrinsic sizes
// ---------------------------------------------------------------------

#[test]
fn shrink_to_fit_uses_inline_intrinsic_sizes() {
    let l = layout(
        "<body><div id=c><div id=f>aaa bbbb</div></div><div id=n><div id=g>aaa bbbb</div></div>\
         <div id=t><div id=tf>a\tb</div></div></body>",
        &[
            rule("#c", |s| width(s, 1000.0)),
            rule("#n", |s| width(s, 50.0)),
            rule("#f", |s| b(s).float = Float::Left),
            rule("#g", |s| b(s).float = Float::Left),
            rule("#tf", |s| {
                b(s).float = Float::Left;
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap);
                inh(s).tab_size = 4.0;
            }),
        ],
    );
    assert_eq!(l.rect("f").width(), 80.0);
    assert_eq!(l.rect("g").width(), 50.0);
    assert_eq!(l.line_texts("g"), vec!["aaa", "bbbb"]);
    // Tab stops count in max-content: "a" then a stop at 40, then "b".
    assert_eq!(l.rect("tf").width(), 50.0);
}

// ---------------------------------------------------------------------
// Hit testing
// ---------------------------------------------------------------------

#[test]
fn hit_testing_maps_x_to_source_offsets() {
    let l = layout(
        "<body><div id=d>ab  cd</div><div id=h>אבג</div><div id=p>xyz</div></body>",
        &[],
    );
    let text_node = |id: &str| {
        let n = l.id(id);
        l.doc.first_child(n).unwrap()
    };
    // Collapsed source "ab  cd": c is at byte 4.
    let hit = l.tree.hit_test(Point::new(32.0, 5.0)).unwrap();
    assert_eq!(hit.text_offset, Some((text_node("d"), 4)));
    let hit = l.tree.hit_test(Point::new(37.0, 5.0)).unwrap();
    assert_eq!(hit.text_offset, Some((text_node("d"), 5)));
    // Trivial mapping.
    let hit = l.tree.hit_test(Point::new(16.0, 25.0)).unwrap();
    assert_eq!(hit.text_offset, Some((text_node("p"), 2)));
    // RTL: the leftmost glyph is the last character; its left half is
    // after it (the logical end, byte 6).
    let hit = l.tree.hit_test(Point::new(2.0, 15.0)).unwrap();
    assert_eq!(hit.text_offset, Some((text_node("h"), 6)));
    let hit = l.tree.hit_test(Point::new(28.0, 15.0)).unwrap();
    assert_eq!(hit.text_offset, Some((text_node("h"), 0)));
}

#[test]
fn hit_testing_skips_soft_hyphens() {
    let l = layout(
        "<body><div id=d>ab\u{AD}cd</div></body>",
        &[rule("#d", |s| width(s, 100.0))],
    );
    let tn = l.doc.first_child(l.id("d")).unwrap();
    // "ab", an invisible soft hyphen (2 bytes), "cd": the glyph of "c" is
    // the third glyph, at source byte 4.
    let hit = l.tree.hit_test(Point::new(21.0, 5.0)).unwrap();
    assert_eq!(hit.text_offset, Some((tn, 4)));
    let hit = l.tree.hit_test(Point::new(39.0, 5.0)).unwrap();
    assert_eq!(hit.text_offset, Some((tn, 6)));
}

// ---------------------------------------------------------------------
// More paragraph-level behaviour
// ---------------------------------------------------------------------

#[test]
fn unicode_bidi_plaintext_detects_paragraph_direction() {
    let l = layout(
        "<body><div id=d>אב cd<br>ab גד</div></body>",
        &[rule("#d", |s| {
            width(s, 100.0);
            Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::Plaintext;
        })],
    );
    let lines = line_frags(&l, "d");
    // First paragraph starts with Hebrew: right-to-left, right-aligned.
    assert_eq!(visual(&lines[0]), "cd בא");
    let ts = texts(&lines[0]);
    let last = ts.last().unwrap();
    assert_eq!(last.0 + last.1.rect.width(), 100.0);
    // Second paragraph starts with Latin: left-to-right, left-aligned.
    assert_eq!(visual(&lines[1]), "ab דג");
    assert_eq!(texts(&lines[1])[0].0, 0.0);
}

#[test]
fn text_align_last_end_and_first_line_after_br() {
    let l = layout(
        "<body><div id=a>aaa bbb ccc</div><div id=b><br>xx yy</div></body>",
        &[
            rule("#a", |s| {
                width(s, 80.0);
                inh(s).text_align_last = TextAlign::End;
            }),
            rule("#b", |s| width(s, 100.0)),
            pseudo_rule("#b", PseudoElement::FirstLine, |s| font(s).size = 20.0),
        ],
    );
    // Only the last line is end-aligned.
    let lines = line_frags(&l, "a");
    assert_eq!(texts(&lines[0])[0].0, 0.0);
    assert_eq!(texts(&lines[1])[0].0, 50.0);
    // The first formatted line is the one ended by the <br>: it gets the
    // first-line style (20px strut); the text after it does not.
    let lines = l.lines("b");
    assert_eq!(lines[0].height(), 20.0);
    assert_eq!(lines[1].height(), 10.0);
}

#[test]
fn abspos_static_position_in_inline_content() {
    let l = layout(
        "<body><div id=c>aaa <span id=a></span>bbb<span id=blk></span></div></body>",
        &[
            rule("#c", |s| {
                width(s, 200.0);
                b(s).position = Position::Relative;
            }),
            rule("#a", |s| {
                b(s).position = Position::Absolute;
                width(s, 5.0);
                height(s, 5.0);
            }),
            rule("#blk", |s| {
                b(s).position = Position::Absolute;
                b(s).original_display = Display::BLOCK;
                width(s, 5.0);
                height(s, 5.0);
            }),
        ],
    );
    // Inline-level: at the pen position on the line.
    assert_eq!(l.rect("a"), r(40.0, 0.0, 5.0, 5.0));
    // Block-level after content on the line: below the line.
    assert_eq!(l.rect("blk"), r(0.0, 10.0, 5.0, 5.0));
}

#[test]
fn tabs_inside_inline_boxes_measure_from_the_content_edge() {
    let l = layout(
        "<body><pre id=p>a<span id=s>\tb</span></pre></body>",
        &[
            rule("pre", |s| {
                ws(s, WhiteSpaceCollapse::Preserve, TextWrapMode::NoWrap);
                inh(s).tab_size = 4.0;
            }),
            rule("#s", |s| {
                sp(s).padding = [px(0.0), px(0.0), px(0.0), px(15.0)]
            }),
        ],
    );
    // "a" (10) + padding (15) = 25: the next stop is 40.
    let lines = line_frags(&l, "p");
    let (x, _) = texts(&lines[0])
        .into_iter()
        .find(|(_, t)| &*t.text == "b")
        .unwrap();
    assert_eq!(x, 40.0);
}

fn intrinsic_case(cw: f32) -> f32 {
    let l = layout(
        "<body><div id=c><div id=f>aa <span id=s>bbb</span> <span id=ib></span></div></div></body>",
        &[
            rule("#c", move |s| width(s, cw)),
            rule("#f", |s| b(s).float = Float::Left),
            rule("#s", |s| {
                sp(s).padding = [px(0.0), px(7.0), px(0.0), px(3.0)];
            }),
            rule("#ib", |s| {
                b(s).display = Display::INLINE_BLOCK;
                width(s, 45.0);
                height(s, 5.0);
            }),
        ],
    );
    l.rect("f").width()
}

#[test]
fn intrinsic_sizes_include_inline_edges_and_atomics() {
    // min-content: max("aa" 20, "bbb" + 10 of padding = 40, inline-block 45).
    assert_eq!(intrinsic_case(20.0), 45.0);
    // max-content: "aa " 30 + 3 + "bbb" 30 + 7 + " " 10 + 45 = 125.
    assert_eq!(intrinsic_case(500.0), 125.0);
}

/// A measurer like a platform shaper: digits come from a fallback face
/// (half-width), and right-to-left text is returned in visual order with
/// decreasing clusters (as CoreText does).
struct FallbackShaper;

impl ferrite_gfx::TextMeasurer for FallbackShaper {
    fn resolve_font(&self, _: &ferrite_gfx::FontDescriptor) -> ferrite_gfx::FontId {
        ferrite_gfx::FontId(0)
    }
    fn metrics(&self, f: ferrite_gfx::FontId, size: f32) -> ferrite_gfx::FontMetrics {
        ferrite_gfx::test_font::AhemFont.metrics(f, size)
    }
    fn shape(&self, text: &str, _: ferrite_gfx::FontId, size: f32) -> ferrite_gfx::ShapedText {
        let rtl = text.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c));
        let mut glyphs: Vec<ferrite_gfx::ShapedGlyph> = text
            .char_indices()
            .map(|(i, c)| {
                let digit = c.is_ascii_digit();
                ferrite_gfx::ShapedGlyph {
                    id: ferrite_gfx::GlyphId(c as u32),
                    font: ferrite_gfx::FontId(u32::from(digit)),
                    x: 0.0,
                    y: 0.0,
                    advance: if digit { size / 2.0 } else { size },
                    cluster: i as u32,
                    is_color: false,
                }
            })
            .collect();
        if rtl {
            glyphs.reverse();
        }
        let mut x = 0.0;
        for g in &mut glyphs {
            g.x = x;
            x += g.advance;
        }
        ferrite_gfx::ShapedText { glyphs, width: x }
    }
}

#[test]
fn fallback_runs_and_platform_rtl_order() {
    let html = "<body><div id=d>ab12cd</div><div id=h>xy אבג</div></body>";
    let mut doc = parse(html);
    let styles = style(&doc, &[]);
    let images = ferrite_layout::ImageResources::default();
    let ctx = ferrite_layout::LayoutContext {
        styles: &styles,
        text: &FallbackShaper,
        images: &images,
        viewport: GSize::new(800.0, 600.0),
    };
    let mut tree = ferrite_layout::LayoutTree::new();
    tree.layout(&mut doc, &ctx);
    let find_lines = |id: &str| {
        let n = doc.get_element_by_id(doc.root(), id).unwrap();
        let (f, _) = find(tree.fragments(), n).unwrap();
        f.children
            .iter()
            .filter_map(|c| match c {
                Fragment::Line(l) => Some(l.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let lines = find_lines("d");
    let ts = texts(&lines[0]);
    assert_eq!(ts.len(), 1);
    let t = &ts[0].1;
    // One fragment, three runs: primary, fallback (digits), primary.
    let fonts: Vec<u32> = t.runs.iter().map(|r| r.font.0).collect();
    assert_eq!(fonts, vec![0, 1, 0]);
    assert_eq!(t.rect.width(), 50.0);
    assert_eq!(t.runs[2].glyphs[0].x, 30.0);
    // The platform's visual order is kept (not reversed twice).
    let lines = find_lines("h");
    assert_eq!(visual(&lines[0]), "xy גבא");
    // Hit testing on the right-to-left run: the right half of its
    // rightmost glyph (א, bytes 3..5 of the text) is before it.
    let tn = doc
        .first_child(doc.get_element_by_id(doc.root(), "h").unwrap())
        .unwrap();
    let hit = tree.hit_test(Point::new(58.0, 15.0)).unwrap();
    assert_eq!(hit.text_offset, Some((tn, 3)));
}

#[test]
fn shaping_cache_survives_relayout_and_text_changes_reshape_only_their_run() {
    let mut l = layout(
        "<body><div id=d>alpha beta</div><div id=e>gamma delta</div></body>",
        &[],
    );
    assert!(l.stats.text_runs_shaped >= 2);
    let t = l.doc.first_child(l.id("d")).unwrap();
    l.doc.set_character_data(t, "alpha beta!".to_owned());
    let st = l.relayout();
    assert_eq!(st.text_runs_shaped, 1);
    assert_eq!(l.line_texts("d"), vec!["alpha beta!"]);
    l.viewport = GSize::new(300.0, 600.0);
    let st = l.relayout();
    assert_eq!(st.text_runs_shaped, 0);
}
