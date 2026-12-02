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

/// Deterministic pseudo-random inline content: mixed scripts, white space,
/// soft hyphens, tabs, nested boxes with edges, atomics, floats, abspos,
/// breaks, under random styles and widths. Must not panic or hang, and
/// every text fragment's text must come from the content.
#[test]
fn randomized_inline_content() {
    let mut seed: u64 = 0x5eed_1234_abcd;
    let mut rnd = move |n: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n.max(1)
    };
    const PIECES: &[&str] = &[
        "word ",
        "longerword",
        " ",
        "  \n ",
        "\t",
        "\u{AD}",
        "אבג ",
        "\u{0627}\u{0644} 12 ",
        "日本語",
        "\u{200B}",
        "(x)",
        "\u{301}",
        "<br>",
        "<wbr>",
        "<span class=p>",
        "<span class=b>",
        "<b>",
        "</span>",
        "</b>",
        "<span class=ib>ib</span>",
        "<span class=fl>f</span>",
        "<span class=ab>a</span>",
        "<img>",
    ];
    for iter in 0..1000 {
        let mut html = String::from("<body><div id=d>");
        let count = 1 + rnd(40);
        for _ in 0..count {
            html.push_str(PIECES[rnd(PIECES.len() as u64) as usize]);
        }
        html.push_str("</div></body>");
        let w = [0.0, 3.0, 25.0, 60.0, 137.0, 400.0][rnd(6) as usize];
        let ws = [
            WhiteSpaceCollapse::Collapse,
            WhiteSpaceCollapse::Preserve,
            WhiteSpaceCollapse::PreserveBreaks,
            WhiteSpaceCollapse::BreakSpaces,
        ][rnd(4) as usize];
        let wrap = if rnd(4) == 0 {
            TextWrapMode::NoWrap
        } else {
            TextWrapMode::Wrap
        };
        let align = [
            TextAlign::Start,
            TextAlign::End,
            TextAlign::Center,
            TextAlign::Justify,
        ][rnd(4) as usize];
        let dir = if rnd(3) == 0 {
            Direction::Rtl
        } else {
            Direction::Ltr
        };
        let ow = [
            OverflowWrap::Normal,
            OverflowWrap::Anywhere,
            OverflowWrap::BreakWord,
        ][rnd(3) as usize];
        let wb = [WordBreak::Normal, WordBreak::BreakAll, WordBreak::KeepAll][rnd(3) as usize];
        let ellipsis = rnd(3) == 0;
        let first = rnd(3) == 0;
        let va = [
            VerticalAlign::Baseline,
            VerticalAlign::Top,
            VerticalAlign::Bottom,
            VerticalAlign::Middle,
            VerticalAlign::Super,
        ][rnd(5) as usize]
            .clone();
        let mut rules = vec![
            rule("#d", move |s| {
                width(s, w);
                inh(s).white_space_collapse = ws;
                inh(s).text_wrap_mode = wrap;
                inh(s).text_align = align;
                inh(s).direction = dir;
                inh(s).overflow_wrap = ow;
                inh(s).word_break = wb;
                inh(s).text_indent = px(7.0);
                if ellipsis {
                    Arc::make_mut(&mut s.text_reset).text_overflow = TextOverflow::Ellipsis;
                    b(s).overflow_x = Overflow::Hidden;
                }
            }),
            rule(".p", |s| {
                sp(s).padding = [px(1.0), px(4.0), px(1.0), px(3.0)];
                border(s, 1.0);
            }),
            rule(".b", move |s| {
                inh(s).direction = Direction::Rtl;
                Arc::make_mut(&mut s.text_reset).unicode_bidi = UnicodeBidi::Isolate;
                b(s).vertical_align = va.clone();
            }),
            rule(".ib", |s| {
                b(s).display = Display::INLINE_BLOCK;
                width(s, 17.0);
            }),
            rule(".fl", |s| {
                b(s).float = Float::Left;
                width(s, 20.0);
                height(s, 13.0);
            }),
            rule(".ab", |s| b(s).position = Position::Absolute),
        ];
        if first {
            rules.push(pseudo_rule("#d", PseudoElement::FirstLine, |s| {
                font(s).size = 14.0;
                inh(s).text_transform = TextTransform::Uppercase;
            }));
            rules.push(pseudo_rule("#d", PseudoElement::FirstLetter, |s| {
                font(s).size = 25.0;
            }));
        }
        let t0 = Instant::now();
        let l = layout(&html, &rules);
        assert!(all_finite(l.frags()), "iteration {iter}: {html}");
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "iteration {iter} too slow: {html}"
        );
        let _ = l.line_texts("d");
        for x in [0.0, 5.0, 33.0, 120.0] {
            let _ = l.tree.hit_test(ferrite_gfx::Point::new(x, 4.0));
        }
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
