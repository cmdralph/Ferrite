//! Hostile inline content: huge and non-finite spacing, tab floods,
//! megabyte words, deep bidi embeddings, control characters, zero widths.
//! Layout must neither panic nor take super-linear time, and every
//! fragment coordinate must be finite.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrite_css::PseudoElement;
use ferrite_css::values::*;
use ferrite_layout::fragment::{Fragment, FragmentTree};

fn all_finite(t: &FragmentTree) -> bool {
    let Some(root) = &t.root else {
        return true;
    };
    let mut stack: Vec<&Fragment> = root.children.iter().collect();
    while let Some(f) = stack.pop() {
        match f {
            Fragment::Box(b) => {
                if !b.border_box.is_finite() {
                    return false;
                }
                stack.extend(b.children.iter());
            }
            Fragment::Line(l) => {
                if !l.rect.is_finite() || !l.baseline.is_finite() {
                    return false;
                }
                stack.extend(l.children.iter());
            }
            Fragment::Text(t) => {
                if !t.rect.is_finite()
                    || t.runs.iter().any(|r| {
                        r.glyphs
                            .iter()
                            .any(|g| !g.x.is_finite() || !g.y.is_finite())
                    })
                {
                    return false;
                }
            }
        }
    }
    true
}

fn timed(html: &str, rules: &[Rule]) -> (Laid, Duration) {
    let t0 = Instant::now();
    let l = layout(html, rules);
    let e = t0.elapsed();
    assert!(all_finite(l.frags()), "non-finite fragment");
    (l, e)
}

#[test]
fn hostile_spacing_values() {
    for v in [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1e30,
        -1e30,
        -5.0,
    ] {
        let (l, _) = timed(
            "<body><div id=d>aaa bbb <span>ccc\tddd</span> eee</div></body>",
            &[rule("#d", move |s| {
                width(s, 100.0);
                inh(s).letter_spacing = Some(v);
                inh(s).word_spacing = px(v);
                inh(s).text_indent = px(v);
                inh(s).tab_size = v;
                inh(s).text_align = TextAlign::Justify;
                font(s).line_height = LineHeight::Px(v);
                inh(s).white_space_collapse = WhiteSpaceCollapse::Preserve;
            })],
        );
        let _ = l.line_texts("d");
        let _ = l.tree.hit_test(ferrite_gfx::Point::new(5.0, 5.0));
    }
}

#[test]
fn hostile_font_sizes_and_vertical_align() {
    for v in [f32::NAN, f32::INFINITY, 0.0, 1e30, -3.0] {
        let (l, _) = timed(
            "<body><div id=d>x<span id=s>y<span>z</span></span><span id=ib></span></div></body>",
            &[
                rule("#s", move |s| {
                    font(s).size = v;
                    b(s).vertical_align = VerticalAlign::Length(px(v));
                }),
                rule("#ib", move |s| {
                    b(s).display = Display::INLINE_BLOCK;
                    b(s).vertical_align = VerticalAlign::Length(pct(v));
                    height(s, v);
                }),
            ],
        );
        let _ = l.lines("d");
    }
}

#[test]
fn tab_flood_with_zero_tab_size_is_linear() {
    let small = "a\t".repeat(20_000);
    let big = "a\t".repeat(80_000);
    let rules = || {
        vec![rule("#d", |s| {
            width(s, 300.0);
            inh(s).white_space_collapse = WhiteSpaceCollapse::Preserve;
            inh(s).tab_size = 0.0;
        })]
    };
    let (_, t1) = timed(&format!("<body><div id=d>{small}</div></body>"), &rules());
    let (_, t2) = timed(&format!("<body><div id=d>{big}</div></body>"), &rules());
    // 4x the input must not take anywhere near 16x the time.
    assert!(
        t2 < t1 * 10 + Duration::from_millis(200),
        "tab flood scales badly: {t1:?} -> {t2:?}"
    );
}

#[test]
fn megabyte_word_with_overflow_wrap() {
    let word = "x".repeat(1 << 20);
    let (l, t) = timed(
        &format!("<body><div id=d>{word}</div></body>"),
        &[rule("#d", |s| {
            width(s, 1000.0);
            inh(s).overflow_wrap = OverflowWrap::Anywhere;
        })],
    );
    // 100 characters per line.
    assert_eq!(l.lines("d").len(), (1 << 20) / 100 + 1);
    assert!(t < Duration::from_secs(20), "{t:?}");
}

#[test]
fn megabyte_word_without_breaks_overflows_one_line() {
    let word = "y".repeat(1 << 20);
    let (l, _) = timed(
        &format!("<body><div id=d>{word}</div></body>"),
        &[rule("#d", |s| width(s, 100.0))],
    );
    assert_eq!(l.lines("d").len(), 1);
}

#[test]
fn deep_bidi_embeddings_and_controls() {
    let mut html = String::from("<body><div id=d>");
    for i in 0..300 {
        html.push_str(if i % 2 == 0 {
            "<span class=r>א"
        } else {
            "<span class=l>b"
        });
    }
    html.push_str("\u{202E}\u{2067}x\u{202C}\u{2069}\u{200F}\u{061C}\u{FEFF}\u{0}\u{1}\u{7f}");
    for _ in 0..300 {
        html.push_str("</span>");
    }
    html.push_str("</div></body>");
    let (l, _) = timed(
        &html,
        &[
            rule(".r", |s| {
                inh(s).direction = Direction::Rtl;
                Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::Embed;
            }),
            rule(".l", |s| {
                Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::IsolateOverride;
            }),
            rule("#d", |s| width(s, 50.0)),
        ],
    );
    assert!(!l.lines("d").is_empty());
}

#[test]
fn many_inline_boxes_with_edges_on_narrow_lines() {
    let html = format!(
        "<body><div id=d>{}</div></body>",
        "<span class=p>ab</span> ".repeat(20_000)
    );
    let (l, t) = timed(
        &html,
        &[
            rule("#d", |s| width(s, 5.0)),
            rule(".p", |s| {
                sp(s).padding = [px(1.0), px(1.0), px(1.0), px(1.0)];
                border(s, 1.0);
            }),
        ],
    );
    assert_eq!(l.lines("d").len(), 20_000);
    assert!(t < Duration::from_secs(20), "{t:?}");
}

#[test]
fn first_line_and_first_letter_with_odd_content() {
    for html in [
        "<body><div id=d></div></body>",
        "<body><div id=d>   </div></body>",
        "<body><div id=d><br>x</div></body>",
        "<body><div id=d>\u{201C}\u{201D}</div></body>",
        "<body><div id=d><span>\u{0301}</span>ab</div></body>",
        "<body><div id=d><img>x</div></body>",
    ] {
        let (_, _) = timed(
            html,
            &[
                pseudo_rule("#d", PseudoElement::FirstLine, |s| {
                    font(s).size = 30.0;
                    inh(s).text_transform = TextTransform::Uppercase;
                }),
                pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
                    font(s).size = f32::NAN;
                    b(s).float = Float::Left;
                }),
            ],
        );
    }
}

#[test]
fn ellipsis_in_tiny_and_rtl_containers() {
    for w in [0.0, 1.0, 9.0, 15.0] {
        for dir in [Direction::Ltr, Direction::Rtl] {
            let (_, _) = timed(
                "<body><div id=d>abc <b>אבג</b> <span id=i></span>def</div></body>",
                &[
                    rule("#d", move |s| {
                        width(s, w);
                        inh(s).direction = dir;
                        inh(s).text_wrap_mode = TextWrapMode::NoWrap;
                        Arc::make_mut(&mut s.text_reset).text_overflow = TextOverflow::Ellipsis;
                        b(s).overflow_x = Overflow::Hidden;
                    }),
                    rule("#i", |s| {
                        b(s).display = Display::INLINE_BLOCK;
                        width(s, 30.0);
                        height(s, 5.0);
                    }),
                ],
            );
        }
    }
}
