//! Inline formatting context geometry (CSS 2.1 §9.4.2, §10.8; CSS Text 3)
//! with the Ahem font: 10px characters, ascent 8, descent 2, line 10.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use ferrite_css::values::*;
use ferrite_layout::fragment::{BoxFragmentKind, Fragment};

#[test]
fn greedy_line_breaking_and_whitespace_collapsing() {
    let l = layout(
        "<body><div id=d>  aaa   bbb\n ccc  </div></body>",
        &[rule("#d", |s| width(s, 75.0))],
    );
    assert_eq!(l.line_texts("d"), vec!["aaa bbb", "ccc"]);
    let lines = l.lines("d");
    assert_eq!(lines[0], r(0.0, 0.0, 75.0, 10.0));
    assert_eq!(lines[1], r(0.0, 10.0, 75.0, 10.0));
    assert_eq!(l.rect("d").height(), 20.0);
}

#[test]
fn text_fragments_have_glyphs_and_source_ranges() {
    let l = layout("<body><div id=d>ab  cd</div></body>", &[]);
    let (f, _) = l.frag("d");
    let Fragment::Line(line) = &f.children[0] else {
        panic!("expected a line")
    };
    let Fragment::Text(t) = &line.children[0] else {
        panic!("expected text")
    };
    assert_eq!(&*t.text, "ab cd");
    assert_eq!(t.rect, r(0.0, 0.0, 50.0, 10.0));
    assert_eq!(t.baseline, 8.0);
    assert_eq!(t.runs[0].glyphs.len(), 5);
    assert_eq!(t.runs[0].glyphs[3].x, 30.0);
    // "ab  cd": the collapsed text maps back to bytes 0..6 of the source.
    assert_eq!(t.source_range, Some(0..6));
}

#[test]
fn preserved_newlines_and_nowrap() {
    let l = layout(
        "<body><pre id=p>a b\ncc</pre><div id=n>aaa bbb ccc</div></body>",
        &[
            rule("pre", |s| {
                inh(s).white_space_collapse = WhiteSpaceCollapse::Preserve
            }),
            rule("pre", |s| inh(s).text_wrap_mode = TextWrapMode::NoWrap),
            rule("#n", |s| {
                width(s, 40.0);
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
            }),
        ],
    );
    assert_eq!(l.line_texts("p"), vec!["a b", "cc"]);
    assert_eq!(l.line_texts("n"), vec!["aaa bbb ccc"]);
}

#[test]
fn text_align_center_and_right() {
    let l = layout(
        "<body><div id=c>aa</div><div id=r>aa</div></body>",
        &[
            rule("div", |s| width(s, 100.0)),
            rule("#c", |s| inh(s).text_align = TextAlign::Center),
            rule("#r", |s| inh(s).text_align = TextAlign::Right),
        ],
    );
    let text_x = |id: &str| {
        let (f, _) = l.frag(id);
        let Fragment::Line(line) = &f.children[0] else {
            panic!()
        };
        line.children[0].rect().x()
    };
    assert_eq!(text_x("c"), 40.0);
    assert_eq!(text_x("r"), 80.0);
}

#[test]
fn baseline_alignment_with_larger_font() {
    let l = layout(
        "<body><div id=d>x<span id=big>X</span>y</div></body>",
        &[rule("#big", |s| font(s).size = 20.0)],
    );
    // Strut: ascent 8, descent 2; big: ascent 16, descent 4.
    let lines = l.lines("d");
    assert_eq!(lines[0].height(), 20.0);
    let (f, _) = l.frag("d");
    let Fragment::Line(line) = &f.children[0] else {
        panic!()
    };
    assert_eq!(line.baseline, 16.0);
    // "x" text fragment top = baseline - ascent.
    assert_eq!(line.children[0].rect(), r(0.0, 8.0, 10.0, 10.0));
    // The span piece's content area is 20px tall at the top of the line.
    assert_eq!(l.rect("big"), r(10.0, 0.0, 20.0, 20.0));
}

#[test]
fn line_height_and_vertical_align_length() {
    let l = layout(
        "<body><div id=d>x<span id=s>y</span></div></body>",
        &[
            rule("#d", |s| font(s).line_height = LineHeight::Px(30.0)),
            rule("#s", |s| {
                b(s).vertical_align = VerticalAlign::Length(px(5.0))
            }),
        ],
    );
    // Strut: half-leading 10 => baseline at 18, line [0, 30); raising the
    // span by 5 extends its line-height box to [-15, 15] around baseline
    // 18 - 5... the line grows to 35.
    let lines = l.lines("d");
    assert_eq!(lines[0].height(), 35.0);
}

#[test]
fn inline_box_edges_split_across_lines() {
    let l = layout(
        "<body><div id=d>aa <span id=s>bb cc</span></div></body>",
        &[
            rule("#d", |s| width(s, 60.0)),
            rule("#s", |s| {
                sp(s).padding = [px(0.0), px(5.0), px(0.0), px(5.0)];
                border(s, 1.0);
            }),
        ],
    );
    // Line 1: "aa " + start edge (6) + "bb" = 20 + 10... "aa bb" fits in 60
    // with the 6px start edge (56); "cc" + end edge goes to line 2.
    assert_eq!(l.line_texts("d"), vec!["aa bb", "cc"]);
    let pieces = l.rects("s");
    assert_eq!(pieces.len(), 2);
    let (f, _) = l.frag("d");
    let kinds: Vec<_> = f
        .children
        .iter()
        .filter_map(|c| match c {
            Fragment::Line(line) => line.children.iter().find_map(|c| match c {
                Fragment::Box(b) => Some(b.kind.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            BoxFragmentKind::Inline {
                edges: ferrite_layout::fragment::InlineEdges {
                    start: true,
                    end: false
                }
            },
            BoxFragmentKind::Inline {
                edges: ferrite_layout::fragment::InlineEdges {
                    start: false,
                    end: true
                }
            },
        ]
    );
    // First piece: starts after "aa " at 30, border-box width 1+5+20 = 26.
    assert_eq!(pieces[0].x(), 30.0);
    assert_eq!(pieces[0].width(), 26.0);
    // Second piece: "cc" + 5 + 1.
    assert_eq!(pieces[1].x(), 0.0);
    assert_eq!(pieces[1].width(), 26.0);
}

/// `box-decoration-break: clone` (CSS Fragmentation 3 §5.4): "each box
/// fragment is independently wrapped with the border, padding, and
/// margin", so every piece of a split inline box has both edges, and they
/// take room on each line (changing where lines break).
#[test]
fn inline_box_edges_cloned_across_lines() {
    let edges_of = |l: &Laid| -> Vec<(bool, bool)> {
        let (f, _) = l.frag("d");
        f.children
            .iter()
            .filter_map(|c| match c {
                Fragment::Line(line) => line.children.iter().find_map(|c| match c {
                    Fragment::Box(b) => match b.kind {
                        BoxFragmentKind::Inline { edges } => Some((edges.start, edges.end)),
                        _ => None,
                    },
                    _ => None,
                }),
                _ => None,
            })
            .collect()
    };
    let at = |w: f32| {
        layout(
            "<body><div id=d>aa <span id=s>bb cc</span></div></body>",
            &[
                rule("#d", move |s| width(s, w)),
                rule("#s", |s| {
                    sp(s).padding = [px(0.0), px(5.0), px(0.0), px(5.0)];
                    border(s, 1.0);
                    b(s).box_decoration_break = BoxDecorationBreak::Clone;
                }),
            ],
        )
    };
    // 70px: "aa " + 6 + "bb" + 6 (the cloned end edge) = 62 fits.
    let l = at(70.0);
    assert_eq!(l.line_texts("d"), vec!["aa bb", "cc"]);
    assert_eq!(edges_of(&l), vec![(true, true), (true, true)]);
    let pieces = l.rects("s");
    assert_eq!(pieces.len(), 2);
    assert_eq!((pieces[0].x(), pieces[0].width()), (30.0, 32.0));
    assert_eq!((pieces[1].x(), pieces[1].width()), (0.0, 32.0));
    // The text after each start edge.
    let (f, _) = l.frag("d");
    let Some(Fragment::Line(second)) = f.children.get(1) else {
        panic!("expected a second line")
    };
    let Some(Fragment::Box(piece)) = second.children.first() else {
        panic!("expected the span's piece")
    };
    let Some(Fragment::Text(t)) = piece.children.first() else {
        panic!("expected text in the piece")
    };
    assert_eq!(piece.border_box.x() + t.rect.x(), 6.0);
    // 60px: with `slice` "aa bb" (56) would fit; with `clone` it needs 62,
    // so the span breaks onto lines of its own, each piece wrapped.
    let l = at(60.0);
    assert_eq!(l.line_texts("d"), vec!["aa", "bb", "cc"]);
    assert_eq!(edges_of(&l), vec![(true, true), (true, true)]);
    let pieces = l.rects("s");
    assert_eq!(
        pieces
            .iter()
            .map(|p| (p.x(), p.width()))
            .collect::<Vec<_>>(),
        vec![(0.0, 32.0), (0.0, 32.0)]
    );
}

#[test]
fn inline_block_shrink_to_fit_and_baseline() {
    let l = layout(
        "<body><div id=d>a<span id=ib>bb<br>c</span></div></body>",
        &[rule("#ib", |s| b(s).display = Display::INLINE_BLOCK)],
    );
    assert_eq!(l.rect("ib"), r(10.0, 0.0, 20.0, 20.0));
    // Its last line's baseline (18) aligns with the strut baseline, so the
    // line box is 20 tall.
    assert_eq!(l.lines("d")[0].height(), 20.0);
}

#[test]
fn br_forces_breaks_and_empty_lines() {
    let l = layout("<body><div id=d>a<br><br>b</div></body>", &[]);
    assert_eq!(l.line_texts("d"), vec!["a", "", "b"]);
    assert_eq!(l.rect("d").height(), 30.0);
}

#[test]
fn lines_shorten_beside_floats() {
    let l = layout(
        "<body><div id=c><div id=f></div>aaa bbb ccc</div></body>",
        &[
            rule("#c", |s| width(s, 100.0)),
            rule("#f", |s| {
                b(s).float = Float::Left;
                width(s, 30.0);
                height(s, 20.0);
            }),
        ],
    );
    assert_eq!(l.line_texts("c"), vec!["aaa bbb", "ccc"]);
    let lines = l.lines("c");
    assert_eq!(lines[0].x(), 30.0);
    assert_eq!(lines[0].width(), 70.0);
    assert_eq!(lines[1].x(), 30.0);
    assert_eq!(l.rect("f"), r(0.0, 0.0, 30.0, 20.0));
}

#[test]
fn word_too_wide_beside_float_moves_below_it() {
    let l = layout(
        "<body><div id=c><div id=f></div>aaaaaaaa</div></body>",
        &[
            rule("#c", |s| width(s, 100.0)),
            rule("#f", |s| {
                b(s).float = Float::Left;
                width(s, 30.0);
                height(s, 20.0);
            }),
        ],
    );
    let lines = l.lines("c");
    assert_eq!(lines[0], r(0.0, 20.0, 100.0, 10.0));
}

#[test]
fn inline_float_in_middle_of_text() {
    let l = layout(
        "<body><div id=c>aa <span id=f>ff</span>bb</div></body>",
        &[
            rule("#c", |s| width(s, 100.0)),
            rule("#f", |s| b(s).float = Float::Right),
        ],
    );
    assert_eq!(l.rect("f"), r(80.0, 0.0, 20.0, 10.0));
    assert_eq!(l.line_texts("c"), vec!["aa bb"]);
}

#[test]
fn overflow_wrap_breaks_long_words() {
    let l = layout(
        "<body><div id=d>aaaaaaaaaa</div></body>",
        &[rule("#d", |s| {
            width(s, 40.0);
            inh(s).overflow_wrap = OverflowWrap::BreakWord;
        })],
    );
    assert_eq!(l.line_texts("d"), vec!["aaaa", "aaaa", "aa"]);
}

#[test]
fn text_indent_and_letter_spacing() {
    let l = layout(
        "<body><div id=d>ab</div><div id=e>ab</div></body>",
        &[
            rule("#d", |s| inh(s).text_indent = px(15.0)),
            rule("#e", |s| inh(s).letter_spacing = Some(2.0)),
        ],
    );
    let (f, _) = l.frag("d");
    let Fragment::Line(line) = &f.children[0] else {
        panic!()
    };
    assert_eq!(line.children[0].rect().x(), 15.0);
    let (f, _) = l.frag("e");
    let Fragment::Line(line) = &f.children[0] else {
        panic!()
    };
    assert_eq!(line.children[0].rect().width(), 24.0);
}

#[test]
fn generated_content_before_after() {
    let l = layout(
        "<body><div id=d title=T>x</div></body>",
        &[
            pseudo_rule("#d", ferrite_css::PseudoElement::Before, |s| {
                std::sync::Arc::make_mut(&mut s.content).content = Content::Items(vec![
                    ContentItem::String("[".into()),
                    ContentItem::Attr("title".into()),
                ]);
            }),
            pseudo_rule("#d", ferrite_css::PseudoElement::After, |s| {
                std::sync::Arc::make_mut(&mut s.content).content =
                    Content::Items(vec![ContentItem::String("]".into())]);
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["[Tx]"]);
}
