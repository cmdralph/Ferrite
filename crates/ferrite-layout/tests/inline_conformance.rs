//! Regression tests for CSS 2.1 inline formatting, text and generated
//! content conformance fixes (Milestone 3), at Ahem geometry level: every
//! glyph is a 1em box, ascent 0.8em, descent 0.2em.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::PseudoElement;
use ferrite_css::computed::FontVariantCaps;
use ferrite_css::values::{
    ColorValue, Content, ContentItem, Direction, Display, DisplayInternal, TextWrapMode,
    VerticalAlign,
};
use ferrite_gfx::{Color, Point};
use ferrite_layout::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, LineFragment, TextFragment,
};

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

/// The text inside the `::first-letter` boxes of the first line of `id`.
fn first_letter_text(l: &Laid, id: &str) -> String {
    let lines = line_frags(l, id);
    let mut s = String::new();
    for (_, b) in boxes(&lines[0]) {
        if b.pseudo == Some(PseudoElement::FirstLetter) {
            collect_text(&b.children, &mut s);
        }
    }
    s
}

// ---------------------------------------------------------------------
// ::first-letter punctuation (CSS Pseudo 4 §2.2.1, CSS 2.1 §5.12.2)
// ---------------------------------------------------------------------

#[test]
fn first_letter_includes_unicode_punctuation_classes() {
    // Ps, Pe, Pi, Pf, Po from the General_Category table, including
    // characters the old ASCII-based approximation missed.
    for (src, want) in [
        (")T)est", ")T)"),
        ("\u{FF65}T\u{FF65}est", "\u{FF65}T\u{FF65}"),
        ("\u{0E4F}T\u{0E4F}est", "\u{0E4F}T\u{0E4F}"),
        ("\u{2E1C}T\u{2E1D}est", "\u{2E1C}T\u{2E1D}"),
        ("\u{055D}T\u{055D}est", "\u{055D}T\u{055D}"),
        ("\u{AB}T\u{BB}est", "\u{AB}T\u{BB}"),
        // Opening punctuation and dashes after the letter are not part of
        // it; all punctuation before it is.
        ("(T(est", "(T"),
        ("-T-est", "-T"),
        // Spaces between leading punctuation and the letter are included.
        ("( Test", "( T"),
    ] {
        let html = format!("<body><div id=d>{src}</div></body>");
        let l = layout(
            &html,
            &[pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
                font(s).size = 30.0;
            })],
        );
        assert_eq!(first_letter_text(&l, "d"), want, "{src:?}");
    }
}

#[test]
fn first_letter_punctuation_in_generated_content_extends_to_the_letter() {
    // `::before` generates the opening quote; the letter is in the text
    // that follows: both are first-letter text (one box per piece).
    let l = layout(
        "<body><div id=d><span id=s>Test</span></div></body>",
        &[
            pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
                font(s).size = 30.0;
            }),
            pseudo_rule("#s", PseudoElement::Before, |s| {
                Arc::make_mut(&mut s.content).content =
                    Content::Items(vec![ContentItem::String(Arc::from("\""))]);
            }),
        ],
    );
    assert_eq!(first_letter_text(&l, "d"), "\"T");
    assert_eq!(l.line_texts("d"), vec!["\"Test"]);
    // Both pieces are 30px wide; "est" is 10px per letter.
    assert_eq!(l.lines("d")[0].height(), 30.0);
    // Punctuation followed by other content (a forced break) has no
    // letter: the quote stays unstyled, nothing is a first letter.
    let l = layout(
        "<body><div id=d>\" <br>Test</div></body>",
        &[pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
            font(s).size = 30.0;
        })],
    );
    assert_eq!(first_letter_text(&l, "d"), "");
    assert_eq!(l.lines("d")[0].height(), 10.0);
    assert_eq!(l.lines("d")[1].height(), 10.0);
}

#[test]
fn first_letter_punctuation_over_many_texts_is_bounded() {
    // Punctuation spread over thousands of elements before the letter: no
    // first letter (bounded work), and nothing panics.
    let html = format!(
        "<body><div id=d>{}T</div></body>",
        "<span>(</span>".repeat(20_000)
    );
    let l = layout(
        &html,
        &[pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
            font(s).size = 30.0;
        })],
    );
    assert_eq!(first_letter_text(&l, "d"), "");
    // A few pieces are fine.
    let l = layout(
        "<body><div id=d><span>(</span><b>\u{AB}</b>T</div></body>",
        &[pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
            font(s).size = 30.0;
        })],
    );
    assert_eq!(first_letter_text(&l, "d"), "(\u{AB}T");
}

// ---------------------------------------------------------------------
// text-indent (CSS 2.1 §16.1)
// ---------------------------------------------------------------------

#[test]
fn text_indent_skips_anonymous_blocks_that_are_not_first() {
    // "The first line of an anonymous block box is only affected if it is
    // the first child of its parent element": "aa" is indented (first
    // child), the inner div too (its own first line), "cc" is not.
    let l = layout(
        "<body><div id=d>aa<div id=i>bb</div>cc</div></body>",
        &[rule("#d", |s| inh(s).text_indent = px(30.0))],
    );
    let (d, dp) = l.frag("d");
    let mut xs = Vec::new();
    fn walk(f: &BoxFragment, o: Point, xs: &mut Vec<(String, f32)>) {
        for c in &f.children {
            match c {
                Fragment::Box(b) => walk(
                    b,
                    Point::new(o.x + b.border_box.x(), o.y + b.border_box.y()),
                    xs,
                ),
                Fragment::Line(line) => {
                    for (x, t) in texts(line) {
                        xs.push((t.text.to_string(), o.x + line.rect.x() + x));
                    }
                }
                Fragment::Text(_) => {}
            }
        }
    }
    walk(&d, dp, &mut xs);
    let rel: Vec<(String, f32)> = xs.into_iter().map(|(t, x)| (t, x - dp.x)).collect();
    assert_eq!(
        rel,
        vec![
            ("aa".to_owned(), 30.0),
            ("bb".to_owned(), 30.0),
            ("cc".to_owned(), 0.0)
        ]
    );
}

// ---------------------------------------------------------------------
// ::first-line box (CSS Pseudo 4 §2.1)
// ---------------------------------------------------------------------

#[test]
fn first_line_background_gets_a_box_around_the_line_content() {
    let l = layout(
        "<body><div id=d>aa bb cc dd</div></body>",
        &[
            rule("#d", |s| width(s, 50.0)),
            pseudo_rule("#d", PseudoElement::FirstLine, |s| {
                Arc::make_mut(&mut s.background).color = ColorValue::Rgba(Color::BLACK);
            }),
        ],
    );
    let lines = line_frags(&l, "d");
    assert_eq!(lines.len(), 2);
    // The first line holds one anonymous ::first-line box around "aa bb"
    // (50px; the content area of the 10px font around the baseline).
    let first = &lines[0].children;
    assert_eq!(first.len(), 1);
    let Fragment::Box(b) = &first[0] else {
        panic!("not a box")
    };
    assert_eq!(b.pseudo, Some(PseudoElement::FirstLine));
    assert_eq!(b.node, None);
    assert_eq!(b.border_box, r(0.0, 0.0, 50.0, 10.0));
    // Text keeps its line-relative geometry.
    assert_eq!(texts(&lines[0])[0].0, 0.0);
    assert_eq!(l.line_texts("d"), vec!["aa bb", "cc dd"]);
    // Other lines get none.
    assert!(
        lines[1]
            .children
            .iter()
            .all(|c| !matches!(c, Fragment::Box(_)))
    );
}

#[test]
fn first_line_vertical_align_moves_the_first_line_box() {
    // The ::first-line box is an inline box in the block's root inline
    // box: raised by 5px, the first line grows from 10px to 15px.
    let l = layout(
        "<body><div id=d>aa bb cc dd</div></body>",
        &[
            rule("#d", |s| width(s, 50.0)),
            pseudo_rule("#d", PseudoElement::FirstLine, |s| {
                b(s).vertical_align = VerticalAlign::Length(px(5.0));
            }),
        ],
    );
    let lines = l.lines("d");
    assert_eq!(lines[0].height(), 15.0);
    assert_eq!(lines[1].height(), 10.0);
    let lf = line_frags(&l, "d");
    assert_eq!(lf[0].baseline, 13.0);
    // The text sits 5px above the baseline: its top at 13 - 5 - 8.
    let (_, t) = &texts(&lf[0])[0];
    assert_eq!(t.rect.y(), 0.0);
}

// ---------------------------------------------------------------------
// White space (CSS Text 3 §4.1.1)
// ---------------------------------------------------------------------

#[test]
fn bidi_controls_are_transparent_to_white_space_collapsing() {
    // "x \u{202E} y": the space after the RLO collapses into the one
    // before it.
    let l = layout("<body><div id=d>x \u{202E} y\u{202C}</div></body>", &[]);
    assert_eq!(l.lines("d").len(), 1);
    // x, one space, y (the RLO and PDF are invisible): 30px.
    let lf = line_frags(&l, "d");
    let w: f32 = texts(&lf[0]).iter().map(|(_, t)| t.rect.width()).sum();
    assert_eq!(w, 30.0);
}

#[test]
fn collapsed_space_keeps_its_wrap_opportunity() {
    // CSS Text 3 §4.1.1: the space between the spans collapses into the
    // (nowrap) space inside the first span, but keeps its own soft wrap
    // opportunity (its box allows wrapping).
    let l = layout(
        "<body><div id=d><span class=n>aa </span> <span class=n>bb </span></div></body>",
        &[
            rule("#d", |s| width(s, 30.0)),
            rule(".n", |s| inh(s).text_wrap_mode = TextWrapMode::NoWrap),
        ],
    );
    // (Trailing collapsible spaces are trimmed from the line.)
    assert_eq!(l.line_texts("d"), vec!["aa", "bb"]);
    // Within a run of spaces (preserved ones follow) there is no
    // opportunity (UAX #14 LB7); the one after the run belongs to the
    // last space's box, a nowrap one here: the line overflows.
    use ferrite_css::values::WhiteSpaceCollapse as W;
    let l = layout(
        "<body><div id=d>aa<span class=n> </span><span class=w> </span><span class=n> </span>\
         <span class=p>  </span>bb</div></body>",
        &[
            rule("#d", |s| width(s, 30.0)),
            rule(".w", |s| inh(s).text_wrap_mode = TextWrapMode::NoWrap),
            rule(".p", |s| {
                inh(s).white_space_collapse = W::Preserve;
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
            }),
        ],
    );
    assert_eq!(l.line_texts("d"), vec!["aa   bb"]);
}

#[test]
fn line_and_paragraph_separators_are_forced_breaks() {
    // CSS Text 3 §5.1: BK/NL characters break whatever `white-space` is.
    let l = layout("<body><div id=d>ab\u{2028}cd\u{2029}e</div></body>", &[]);
    assert_eq!(l.lines("d").len(), 3);
}

#[test]
fn tab_stops_use_the_block_containers_space() {
    // CSS Text 3 §4.2: tab-size counts spaces of the nearest block
    // container (10px here), not of the tab's own text with its
    // word-spacing.
    let l = layout(
        "<body><div id=d>a<span id=s>\tb</span></div></body>",
        &[
            rule("#d", |s| {
                inh(s).white_space_collapse = ferrite_css::values::WhiteSpaceCollapse::Preserve;
                inh(s).text_wrap_mode = TextWrapMode::NoWrap;
            }),
            rule("#s", |s| inh(s).word_spacing = px(40.0)),
        ],
    );
    let lf = line_frags(&l, "d");
    let b = texts(&lf[0])
        .into_iter()
        .find(|(_, t)| &*t.text == "b")
        .expect("b");
    assert_eq!(b.0, 80.0);
}

// ---------------------------------------------------------------------
// Synthesized small capitals (CSS 2.1 §15.8, CSS Fonts 4 §6.5)
// ---------------------------------------------------------------------

#[test]
fn small_caps_are_synthesized_from_scaled_capitals() {
    let l = layout(
        "<body><div id=d>Ab c</div></body>",
        &[rule("#d", |s| {
            font(s).variant_caps = FontVariantCaps::SmallCaps;
        })],
    );
    let lf = line_frags(&l, "d");
    let ts = texts(&lf[0]);
    // "A" (10px), "B" at 7px, " " (10px), "C" at 7px: lowercase letters
    // become uppercase glyphs at 0.7 times the size, on the baseline.
    let pieces: Vec<(String, f32, f32)> = ts
        .iter()
        .map(|(x, t)| (t.text.to_string(), *x, t.rect.width()))
        .collect();
    assert_eq!(
        pieces,
        vec![
            ("A".to_owned(), 0.0, 10.0),
            ("B".to_owned(), 10.0, 7.0),
            (" ".to_owned(), 17.0, 10.0),
            ("C".to_owned(), 27.0, 7.0),
        ]
    );
    // Same baseline: the small text's top is lower by the ascent change.
    let (_, b) = &ts[1];
    assert!((b.rect.y() - (8.0 - 5.6)).abs() < 1e-4, "{}", b.rect.y());
}

// ---------------------------------------------------------------------
// Lists (CSS Lists 3 §3)
// ---------------------------------------------------------------------

/// The marker fragment of list item `#id` with its text.
fn marker(l: &Laid, id: &str) -> Option<(Arc<BoxFragment>, String)> {
    let (li, _) = l.frag(id);
    li.children.iter().find_map(|c| match c {
        Fragment::Box(b) if b.kind == BoxFragmentKind::Marker => {
            let mut t = String::new();
            collect_text(&b.children, &mut t);
            Some((b.clone(), t))
        }
        _ => None,
    })
}

#[test]
fn empty_list_item_gets_a_line_for_its_marker() {
    let l = layout(
        "<body><ul><li id=a></li><li id=b>x</li></ul></body>",
        &[rule("ul", |s| {
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)]
        })],
    );
    // The empty item is one strut line tall (10px), like the other.
    assert_eq!(l.rect("a").height(), 10.0);
    assert_eq!(l.rect("b").y(), l.rect("a").y() + 10.0);
    let (ma, _) = marker(&l, "a").unwrap();
    let (mb, _) = marker(&l, "b").unwrap();
    assert_eq!(ma.border_box.y(), mb.border_box.y());
}

#[test]
fn outside_marker_sits_beside_floats() {
    // The empty item's line box is shortened by the float: the marker ends
    // at its start (60px into the item), not at the item's content edge.
    let l = layout(
        "<body><div id=f></div><ul><li id=a></li></ul></body>",
        &[
            rule("ul", |s| {
                sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)]
            }),
            rule("#f", |s| {
                b(s).float = ferrite_css::values::Float::Left;
                width(s, 100.0);
                height(s, 50.0);
            }),
        ],
    );
    let (m, _) = marker(&l, "a").unwrap();
    assert_eq!(m.border_box.x(), 60.0 - 20.0);
}

#[test]
fn outside_marker_follows_text_indent() {
    let l = layout(
        "<body><ul><li id=a>x</li></ul></body>",
        &[
            rule("ul", |s| {
                sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)]
            }),
            rule("li", |s| inh(s).text_indent = px(20.0)),
        ],
    );
    // The disc marker ("• ", 20px) ends where the indented line starts.
    let (m, _) = marker(&l, "a").unwrap();
    assert_eq!(m.border_box.x(), 0.0);
}

#[test]
fn list_item_pseudo_elements_get_markers() {
    let l = layout(
        "<body><div id=d>x</div></body>",
        &[pseudo_rule("#d", PseudoElement::After, |s| {
            Arc::make_mut(&mut s.content).content =
                Content::Items(vec![ContentItem::String(Arc::from("y"))]);
            b(s).display = Display::LIST_ITEM;
            b(s).original_display = Display::LIST_ITEM;
        })],
    );
    let (d, _) = l.frag("d");
    let after = d
        .children
        .iter()
        .find_map(|c| match c {
            Fragment::Box(b) if b.pseudo == Some(PseudoElement::After) => Some(b.clone()),
            _ => None,
        })
        .expect("::after box");
    let m = after
        .children
        .iter()
        .find_map(|c| match c {
            Fragment::Box(b) if b.kind == BoxFragmentKind::Marker => Some(b.clone()),
            _ => None,
        })
        .expect("marker");
    let mut t = String::new();
    collect_text(&m.children, &mut t);
    assert_eq!(t, "\u{2022} ");
}

#[test]
fn preserved_white_space_between_table_parts_is_dropped() {
    // CSS Tables 3 §3.2: white space before a table part (or at the end)
    // is irrelevant even when preserved; before inline content it is kept
    // (in the anonymous cell around that content).
    let l = layout(
        "<body><div id=t>  <div id=r><div id=c>x</div></div>  </div>\
         <div id=w><div id=u><div class=c>a</div> <span>b</span></div></div></body>",
        &[
            rule("#t", |s| {
                let d = Display::Normal {
                    outside: ferrite_css::values::DisplayOutside::Block,
                    inside: ferrite_css::values::DisplayInside::Table,
                    list_item: false,
                };
                b(s).display = d;
                b(s).original_display = d;
                inh(s).white_space_collapse = ferrite_css::values::WhiteSpaceCollapse::Preserve;
            }),
            rule("#u", |s| {
                let d = Display::Internal(DisplayInternal::TableRow);
                b(s).display = d;
                b(s).original_display = d;
                inh(s).white_space_collapse = ferrite_css::values::WhiteSpaceCollapse::Preserve;
            }),
            rule("#r", |s| {
                let d = Display::Internal(DisplayInternal::TableRow);
                b(s).display = d;
                b(s).original_display = d;
            }),
            rule("#c", |s| {
                let d = Display::Internal(DisplayInternal::TableCell);
                b(s).display = d;
                b(s).original_display = d;
            }),
            rule(".c", |s| {
                let d = Display::Internal(DisplayInternal::TableCell);
                b(s).display = d;
                b(s).original_display = d;
            }),
        ],
    );
    // One row, no anonymous rows of spaces.
    assert_eq!(l.rect("t").height(), 10.0);
    // The space before the span stays: " b" in the anonymous cell.
    let (w, _) = l.frag("w");
    let mut s = String::new();
    collect_text(&w.children, &mut s);
    assert_eq!(s, "a b");
}

#[test]
fn table_column_pseudo_elements_generate_nothing() {
    let l = layout(
        "<body><div id=d>x</div></body>",
        &[pseudo_rule("#d", PseudoElement::Before, |s| {
            Arc::make_mut(&mut s.content).content =
                Content::Items(vec![ContentItem::String(Arc::from("FAIL"))]);
            let d = Display::Internal(DisplayInternal::TableColumn);
            b(s).display = d;
            b(s).original_display = d;
        })],
    );
    assert_eq!(l.line_texts("d"), vec!["x"]);
}

#[test]
fn table_cell_pseudo_elements_share_an_anonymous_table_row() {
    // CSS 2.1 §17.2.1: the two cells get one anonymous table and row, so
    // they sit side by side.
    let cell = |s: &mut ferrite_css::ComputedStyle, text: &str| {
        Arc::make_mut(&mut s.content).content =
            Content::Items(vec![ContentItem::String(Arc::from(text))]);
        let d = Display::Internal(DisplayInternal::TableCell);
        b(s).display = d;
        b(s).original_display = d;
    };
    let l = layout(
        "<body><div id=d></div></body>",
        &[
            pseudo_rule("#d", PseudoElement::Before, move |s| cell(s, "aa")),
            pseudo_rule("#d", PseudoElement::After, move |s| cell(s, "b")),
        ],
    );
    fn find(f: &BoxFragment, o: Point, p: PseudoElement) -> Option<(Point, f32)> {
        for c in &f.children {
            if let Fragment::Box(b) = c {
                let q = Point::new(o.x + b.border_box.x(), o.y + b.border_box.y());
                if b.pseudo == Some(p) {
                    return Some((q, b.border_box.width()));
                }
                if let Some(r) = find(b, q, p) {
                    return Some(r);
                }
            }
        }
        None
    }
    let (d, o) = l.frag("d");
    let (pb, wb) = find(&d, o, PseudoElement::Before).expect("::before cell");
    let (pa, _) = find(&d, o, PseudoElement::After).expect("::after cell");
    assert_eq!(pa.y, pb.y);
    assert_eq!(pa.x, pb.x + wb);
    assert_eq!(wb, 20.0);
}

// ---------------------------------------------------------------------
// Baselines (CSS 2.1 §10.8.1, CSS Align 3 §9.1)
// ---------------------------------------------------------------------

#[test]
fn clipping_block_child_gives_its_inline_block_parent_a_baseline() {
    // The inner block clips its overflow and has no line boxes: its last
    // baseline is its block-end margin edge (30px + 5px margin), which is
    // the inline-block's baseline too (not its bottom, 20px lower).
    let l = layout(
        "<body><div id=w><div id=o><div id=i></div></div>x</div></body>",
        &[
            rule("#o", |s| {
                b(s).display = Display::INLINE_BLOCK;
                b(s).original_display = Display::INLINE_BLOCK;
                sp(s).padding = [px(0.0), px(0.0), px(20.0), px(0.0)];
            }),
            rule("#i", |s| {
                width(s, 30.0);
                height(s, 30.0);
                margin(s, 0.0, 0.0, 5.0, 0.0);
                b(s).overflow_x = ferrite_css::values::Overflow::Hidden;
                b(s).overflow_y = ferrite_css::values::Overflow::Hidden;
            }),
        ],
    );
    let lf = line_frags(&l, "w");
    assert_eq!(lf[0].baseline, 35.0);
}

// ---------------------------------------------------------------------
// Bidi box model (CSS 2.1 §10.3.3)
// ---------------------------------------------------------------------

#[test]
fn over_constrained_margins_follow_the_containing_block_direction() {
    // An rtl block in an ltr containing block keeps its left margin: the
    // right one gives way (it is the containing block's direction that
    // counts).
    let l = layout(
        "<body><div id=w><div id=r>x</div></div></body>",
        &[
            rule("#w", |s| width(s, 200.0)),
            rule("#r", |s| {
                width(s, 50.0);
                margin(s, 0.0, 0.0, 0.0, 10.0);
                inh(s).direction = Direction::Rtl;
            }),
        ],
    );
    assert_eq!(l.rect("r").x() - l.rect("w").x(), 10.0);
}
