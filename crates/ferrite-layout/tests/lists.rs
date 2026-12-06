//! Lists, markers, counters and generated content (CSS Lists 3, CSS
//! Generated Content 3, CSS Counter Styles 3, CSS Pseudo 4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::computed::ContentGroup;
use ferrite_css::values::*;
use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_dom::NodeFlags;
use ferrite_gfx::{ImageKey, Point};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, Fragment, ReplacedContent};
use ferrite_layout::{ImageResources, LoadedImage};

fn content(s: &mut ComputedStyle) -> &mut ContentGroup {
    Arc::make_mut(&mut s.content)
}

fn changes(list: &[(&str, i32)]) -> Arc<[CounterChange]> {
    list.iter()
        .map(|(n, v)| CounterChange {
            name: Arc::from(*n),
            value: *v,
        })
        .collect::<Vec<_>>()
        .into()
}

fn items(v: Vec<ContentItem>) -> Content {
    Content::Items(v)
}

fn str_(s: &str) -> ContentItem {
    ContentItem::String(Arc::from(s))
}

/// UA rules for lists (HTML §15.3.7): `ol, ul { counter-reset: list-item }`,
/// `ol { list-style-type: decimal }`, and padding for the markers.
fn list_rules() -> Vec<Rule> {
    vec![
        rule("ol", |s| {
            content(s).counter_reset = changes(&[("list-item", 0)]);
            inh(s).list_style_type = ListStyleType::Decimal;
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)];
        }),
        rule("ul", |s| {
            content(s).counter_reset = changes(&[("list-item", 0)]);
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)];
        }),
    ]
}

/// The marker fragment of list item `#id` and its text.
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

fn marker_text(l: &Laid, id: &str) -> String {
    marker(l, id).map(|m| m.1).unwrap_or_default()
}

/// Text of the first line box inside `#id` (depth-first).
fn first_line(l: &Laid, id: &str) -> String {
    let (f, _) = l.frag(id);
    let mut stack: Vec<Fragment> = f.children.iter().rev().cloned().collect();
    while let Some(c) = stack.pop() {
        match c {
            Fragment::Line(line) => {
                let mut s = String::new();
                collect_text(&line.children, &mut s);
                return s;
            }
            Fragment::Box(b) => stack.extend(b.children.iter().rev().cloned()),
            Fragment::Text(_) => {}
        }
    }
    String::new()
}

fn with(mut base: Vec<Rule>, more: Vec<Rule>) -> Vec<Rule> {
    base.extend(more);
    base
}

#[test]
fn ordered_list_numbering_and_start_value() {
    // HTML hints: <ol start=5> → counter-reset: list-item 4;
    // <li value=10> → counter-set: list-item 10.
    let l = layout(
        "<body><ol id=o start=5><li id=a>a</li><li id=b>b</li><li id=c value=10>c</li><li id=d>d</li></ol></body>",
        &with(
            list_rules(),
            vec![
                rule("#o", |s| {
                    content(s).counter_reset = changes(&[("list-item", 4)])
                }),
                rule("#c", |s| {
                    content(s).counter_set = changes(&[("list-item", 10)])
                }),
            ],
        ),
    );
    assert_eq!(marker_text(&l, "a"), "5. ");
    assert_eq!(marker_text(&l, "b"), "6. ");
    assert_eq!(marker_text(&l, "c"), "10. ");
    assert_eq!(marker_text(&l, "d"), "11. ");
}

#[test]
fn reversed_lists() {
    let l = layout(
        "<body><ol reversed id=r><li id=a>a</li><li id=b>b</li><li id=c>c</li></ol>\
         <ol reversed start=10><li id=x>x</li><li id=y>y</li></ol>\
         <ol reversed><li id=p>p<ol><li id=q>q</li><li>q2</li></ol></li><li id=s>s</li></ol></body>",
        &list_rules(),
    );
    assert_eq!(marker_text(&l, "a"), "3. ");
    assert_eq!(marker_text(&l, "b"), "2. ");
    assert_eq!(marker_text(&l, "c"), "1. ");
    assert_eq!(marker_text(&l, "x"), "10. ");
    assert_eq!(marker_text(&l, "y"), "9. ");
    // Nested lists have their own (non-reversed) counter; the outer count
    // ignores their items.
    assert_eq!(marker_text(&l, "p"), "2. ");
    assert_eq!(marker_text(&l, "q"), "1. ");
    assert_eq!(marker_text(&l, "s"), "1. ");
}

#[test]
fn nested_lists_and_counter_styles() {
    let l = layout(
        "<body><ol id=o><li id=a>a<ol id=i><li id=b>b</li><li id=c>c</li></ol></li><li id=d>d</li></ol>\
         <ul><li id=u>u</li></ul></body>",
        &with(
            list_rules(),
            vec![
                rule("#i", |s| inh(s).list_style_type = ListStyleType::LowerRoman),
                rule("#d", |s| inh(s).list_style_type = ListStyleType::UpperAlpha),
            ],
        ),
    );
    assert_eq!(marker_text(&l, "a"), "1. ");
    assert_eq!(marker_text(&l, "b"), "i. ");
    assert_eq!(marker_text(&l, "c"), "ii. ");
    assert_eq!(marker_text(&l, "d"), "B. ");
    assert_eq!(marker_text(&l, "u"), "\u{2022} ");
}

#[test]
fn predefined_counter_styles_by_name() {
    let mut html = String::from("<body><ol>");
    let styles = [
        ("armenian", "Ա. "),
        ("georgian", "ა. "),
        ("hebrew", "א. "),
        ("cjk-decimal", "一、"),
        ("hiragana", "あ、"),
        ("katakana", "ア、"),
        ("lower-greek", "α. "),
        ("decimal-leading-zero", "01. "),
        ("upper-roman", "I. "),
        ("disclosure-open", "\u{25be} "),
        ("square", "\u{25aa} "),
        ("no-such-style", "1. "),
    ];
    for (i, _) in styles.iter().enumerate() {
        html.push_str(&format!("<li id=l{i} value=1>x</li>"));
    }
    html.push_str("</ol></body>");
    let mut rules = list_rules();
    for (i, (name, _)) in styles.iter().enumerate() {
        let name = name.to_string();
        rules.push(rule(&format!("#l{i}"), move |s| {
            inh(s).list_style_type = match name.as_str() {
                "lower-greek" => ListStyleType::LowerGreek,
                "decimal-leading-zero" => ListStyleType::DecimalLeadingZero,
                "upper-roman" => ListStyleType::UpperRoman,
                "disclosure-open" => ListStyleType::DisclosureOpen,
                "square" => ListStyleType::Square,
                n => ListStyleType::Other(Arc::from(n)),
            };
            content(s).counter_set = changes(&[("list-item", 1)]);
        }));
    }
    let l = layout(&html, &rules);
    for (i, (name, want)) in styles.iter().enumerate() {
        assert_eq!(marker_text(&l, &format!("l{i}")), *want, "{name}");
    }
}

#[test]
fn outside_marker_geometry_and_rtl() {
    let l = layout(
        "<body><ol><li id=a>x</li></ol><ol dir=rtl id=r><li id=b>y</li></ol></body>",
        &with(
            list_rules(),
            vec![rule("#r", |s| {
                inh(s).direction = Direction::Rtl;
                sp(s).padding = [px(0.0), px(40.0), px(0.0), px(0.0)];
            })],
        ),
    );
    let (m, t) = marker(&l, "a").unwrap();
    assert_eq!(t, "1. ");
    // "1. " is 30px wide and ends at the content box start.
    assert_eq!(m.border_box, ferrite_gfx::Rect::new(-30.0, 0.0, 30.0, 10.0));
    let (m, _) = marker(&l, "b").unwrap();
    let (li, _) = l.frag("b");
    assert_eq!(
        m.border_box.x(),
        li.border_box.width(),
        "starts at the content end"
    );
}

#[test]
fn inside_markers_are_inline_content() {
    let l = layout(
        "<body><ul><li id=a>item</li></ul></body>",
        &with(
            list_rules(),
            vec![rule("li", |s| {
                inh(s).list_style_position = ListStylePosition::Inside;
                inh(s).list_style_type = ListStyleType::Decimal;
            })],
        ),
    );
    assert!(marker(&l, "a").is_none());
    assert_eq!(l.line_texts("a"), vec!["1. item".to_string()]);
}

#[test]
fn marker_content_and_marker_styles() {
    let l = layout(
        "<body><ol><li id=a>a</li><li id=b>b</li><li id=c>c</li></ol></body>",
        &with(
            list_rules(),
            vec![
                pseudo_rule("#a", PseudoElement::Marker, |s| {
                    content(s).content = items(vec![
                        ContentItem::Counter(Arc::from("list-item"), ListStyleType::UpperRoman),
                        str_(") "),
                    ]);
                    font(s).size = 20.0;
                }),
                pseudo_rule("#b", PseudoElement::Marker, |s| {
                    content(s).content = Content::None
                }),
                rule("#c", |s| inh(s).list_style_type = ListStyleType::None),
            ],
        ),
    );
    let (m, t) = marker(&l, "a").unwrap();
    assert_eq!(t, "I) ");
    assert_eq!(m.border_box.height(), 20.0, "::marker font-size");
    assert!(marker(&l, "b").is_none(), "content: none");
    assert!(marker(&l, "c").is_none(), "list-style-type: none");
}

#[test]
fn list_style_image_and_fallback() {
    let mut images = ImageResources::default();
    images.by_url.insert(
        Arc::from("https://x.test/dot.png"),
        LoadedImage {
            key: ImageKey(7),
            width: 6,
            height: 6,
        },
    );
    let l = layout_with(
        "<body><ul><li id=a>a</li><li id=b>b</li></ul></body>",
        &with(
            list_rules(),
            vec![
                rule("#a", |s| {
                    inh(s).list_style_image =
                        Some(ImageValue::Url(Arc::from("https://x.test/dot.png")))
                }),
                rule("#b", |s| {
                    inh(s).list_style_image =
                        Some(ImageValue::Url(Arc::from("https://x.test/missing.png")))
                }),
            ],
        ),
        GSize::new(800.0, 600.0),
        images,
    );
    let (m, t) = marker(&l, "a").unwrap();
    assert_eq!(t, " ");
    let mut has_image = false;
    let mut stack: Vec<Fragment> = m.children.clone();
    while let Some(f) = stack.pop() {
        match f {
            Fragment::Box(b) => {
                if let BoxFragmentKind::Replaced(ReplacedContent::Image { key, .. }) = b.kind {
                    assert_eq!(key, ImageKey(7));
                    has_image = true;
                }
                stack.extend(b.children.iter().cloned());
            }
            Fragment::Line(l) => stack.extend(l.children.iter().cloned()),
            Fragment::Text(_) => {}
        }
    }
    assert!(has_image);
    // Image width 6 + a space of 10: the marker ends at the content edge.
    assert_eq!(m.border_box.max_x(), 0.0);
    assert_eq!(m.border_box.width(), 16.0);
    // A missing image falls back to list-style-type.
    assert_eq!(marker_text(&l, "b"), "\u{2022} ");
}

#[test]
fn counters_with_nesting_in_before() {
    // CSS Lists 3 §4.6 example: hierarchical numbering with counters().
    let l = layout(
        "<body><ol id=o><li id=a>a<ol><li id=b>b</li><li id=c>c<ol><li id=d>d</li></ol></li></ol></li>\
         <li id=e>e</li></ol></body>",
        &[
            rule("ol", |s| {
                content(s).counter_reset = changes(&[("item", 0)]);
                inh(s).list_style_type = ListStyleType::None;
            }),
            rule("li", |s| {
                content(s).counter_increment = changes(&[("item", 1)])
            }),
            pseudo_rule("li", PseudoElement::Before, |s| {
                content(s).content = items(vec![
                    ContentItem::Counters(
                        Arc::from("item"),
                        Arc::from("."),
                        ListStyleType::Decimal,
                    ),
                    str_(" "),
                ]);
            }),
        ],
    );
    let first = |id: &str| first_line(&l, id);
    assert_eq!(first("a"), "1 a");
    assert_eq!(first("b"), "1.1 b");
    assert_eq!(first("c"), "1.2 c");
    assert_eq!(first("d"), "1.2.1 d");
    assert_eq!(first("e"), "2 e");
}

#[test]
fn counter_scope_of_siblings_and_reset_on_pseudo() {
    // A counter reset by an element is visible to its following siblings
    // (CSS Lists 3 §4.4.1); a reset by a later sibling replaces it.
    let l = layout(
        "<body><div id=w><h2 id=h1>A</h2><p id=p1>x</p><p id=p2>y</p><h2 id=h2>B</h2><p id=p3>z</p></div></body>",
        &[
            rule("h2", |s| {
                content(s).counter_reset = changes(&[("para", 0)]);
                content(s).counter_increment = changes(&[("chapter", 1)]);
            }),
            rule("p", |s| {
                content(s).counter_increment = changes(&[("para", 1)])
            }),
            pseudo_rule("p", PseudoElement::Before, |s| {
                content(s).content = items(vec![
                    ContentItem::Counter(Arc::from("chapter"), ListStyleType::Decimal),
                    str_("."),
                    ContentItem::Counter(Arc::from("para"), ListStyleType::LowerAlpha),
                    str_(" "),
                ]);
            }),
        ],
    );
    let first = |id: &str| l.line_texts(id).first().cloned().unwrap_or_default();
    assert_eq!(first("p1"), "1.a x");
    assert_eq!(first("p2"), "1.b y");
    assert_eq!(first("p3"), "2.a z");
}

#[test]
fn quotes_nesting_and_custom_quotes() {
    let l = layout(
        "<body><p id=a><q>one <q>two</q> three</q></p><p id=b lang=de><q>vier</q></p>\
         <p id=c><q>x</q></p></body>",
        &[
            pseudo_rule("q", PseudoElement::Before, |s| {
                content(s).content = items(vec![ContentItem::OpenQuote])
            }),
            pseudo_rule("q", PseudoElement::After, |s| {
                content(s).content = items(vec![ContentItem::CloseQuote])
            }),
            rule("#c", |s| {
                inh(s).quotes = Some(Arc::from(vec![(Arc::from("<<"), Arc::from(">>"))]))
            }),
        ],
    );
    assert_eq!(l.line_texts("a"), vec!["“one ‘two’ three”".to_string()]);
    assert_eq!(l.line_texts("b"), vec!["„vier“".to_string()]);
    assert_eq!(l.line_texts("c"), vec!["<<x>>".to_string()]);
}

#[test]
fn attr_and_url_content_and_pseudo_display_types() {
    let mut images = ImageResources::default();
    images.by_url.insert(
        Arc::from("https://x.test/i.png"),
        LoadedImage {
            key: ImageKey(3),
            width: 20,
            height: 10,
        },
    );
    let l = layout_with(
        "<body><div id=w><a id=a href=x.html>link</a></div><div id=f>text</div><div id=abs>t</div></body>",
        &[
            pseudo_rule("a", PseudoElement::After, |s| {
                content(s).content = items(vec![
                    str_(" ("),
                    ContentItem::Attr(Arc::from("href")),
                    str_(")"),
                ]);
            }),
            pseudo_rule("a", PseudoElement::Before, |s| {
                content(s).content = items(vec![ContentItem::Image(ImageValue::Url(Arc::from(
                    "https://x.test/i.png",
                )))]);
                // Sizing properties apply to the pseudo-element box, not
                // to the image inside it.
                width(s, 100.0);
            }),
            pseudo_rule("#f", PseudoElement::Before, |s| {
                content(s).content = items(vec![str_("F")]);
                b(s).float = Float::Left;
                b(s).display = Display::BLOCK;
                width(s, 30.0);
            }),
            pseudo_rule("#abs", PseudoElement::After, |s| {
                content(s).content = items(vec![str_("A")]);
                b(s).position = Position::Absolute;
                b(s).display = Display::BLOCK;
                b(s).inset = [
                    mpx(50.0),
                    LengthPercentageOrAuto::Auto,
                    LengthPercentageOrAuto::Auto,
                    mpx(60.0),
                ];
            }),
            rule("body", |s| b(s).position = Position::Relative),
        ],
        GSize::new(800.0, 600.0),
        images,
    );
    assert_eq!(l.line_texts("w"), vec!["link (x.html)".to_string()]);
    // The image is a replaced box of its natural size, before the text.
    let lines = l.lines("w");
    assert_eq!(lines.len(), 1);
    let a_boxes = l.rects("a");
    assert_eq!(a_boxes.len(), 1);
    assert_eq!(a_boxes[0].width(), 20.0 + 130.0, "image + 'link (x.html)'");
    // The floated ::before is 30px wide; the text flows beside it.
    let f_lines = l.lines("f");
    assert_eq!(f_lines[0].x(), 30.0);
    // The absolutely positioned ::after.
    let abs = l.rect("abs");
    assert!(abs.height() >= 10.0);
    let hit = l.tree.hit_test(Point::new(62.0, 52.0)).unwrap();
    assert_eq!(
        hit.node,
        l.id("abs"),
        "pseudo-element boxes hit-test as their element"
    );
}

#[test]
fn display_none_elements_do_not_count() {
    let l = layout(
        "<body><ol><li id=a>a</li><li id=h>h</li><li id=b>b</li></ol></body>",
        &with(
            list_rules(),
            vec![rule("#h", |s| b(s).display = Display::None)],
        ),
    );
    assert_eq!(marker_text(&l, "b"), "2. ");
}

#[test]
fn incremental_renumbering_after_insertion() {
    let mut l = layout(
        "<body><ol id=o><li id=a>a</li><li id=b>b</li></ol><p id=p>after</p></body>",
        &list_rules(),
    );
    assert_eq!(marker_text(&l, "b"), "2. ");
    let o = l.id("o");
    let first = l.id("a");
    let li = l.doc.create_html_element("li", &[("id", "n")]);
    l.doc.insert_before(o, li, Some(first)).unwrap();
    let t = l.doc.create_text("new");
    l.doc.append_child(li, t).unwrap();
    l.doc.mark_dirty(o, NodeFlags::CHILDREN_DIRTY);
    l.styles = style(&l.doc, &list_rules());
    l.relayout();
    assert_eq!(marker_text(&l, "n"), "1. ");
    assert_eq!(marker_text(&l, "a"), "2. ");
    assert_eq!(marker_text(&l, "b"), "3. ");
}

#[test]
fn attribute_change_updates_generated_content() {
    let rules = || {
        vec![pseudo_rule("a", PseudoElement::After, |s| {
            content(s).content = items(vec![ContentItem::Attr(Arc::from("title"))]);
        })]
    };
    let mut l = layout("<body><p id=p><a id=a title=one>x</a></p></body>", &rules());
    assert_eq!(l.line_texts("p"), vec!["xone".to_string()]);
    let a = l.id("a");
    l.doc
        .element_mut(a)
        .unwrap()
        .set_attr(ferrite_dom::Atom::from("title"), "three".to_string());
    l.relayout();
    assert_eq!(l.line_texts("p"), vec!["xthree".to_string()]);
}

#[test]
fn flex_and_grid_pseudo_elements_lay_out_their_content_as_items() {
    let mut images = ImageResources::default();
    images.by_url.insert(
        Arc::from("https://x.test/i.png"),
        LoadedImage {
            key: ImageKey(3),
            width: 20,
            height: 10,
        },
    );
    // A grid ::before with two 50px columns: "A", the image and "B" are
    // three items (CSS Grid 2 §6); "B" goes to the second row.
    let l = layout_with(
        "<body><div id=g>x</div><div id=f>y</div></body>",
        &[
            rule("body", |s| margin(s, 0.0, 0.0, 0.0, 0.0)),
            rule("*", |s| font(s).size = 10.0),
            pseudo_rule("#g", PseudoElement::Before, |s| {
                content(s).content = items(vec![
                    str_("A"),
                    ContentItem::Image(ImageValue::Url(Arc::from("https://x.test/i.png"))),
                    str_("B"),
                ]);
                b(s).display = Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::Grid,
                    list_item: false,
                };
                Arc::make_mut(&mut s.flex_grid).grid_template_columns = GridTemplate::Tracks(vec![
                    TrackListItem::Track(TrackSize::Breadth(TrackBreadth::Length(px(50.0)))),
                    TrackListItem::Track(TrackSize::Breadth(TrackBreadth::Length(px(50.0)))),
                ]);
            }),
            // A flex ::after: its text is one anonymous item, pushed to the
            // end of a 100px container.
            pseudo_rule("#f", PseudoElement::After, |s| {
                content(s).content = items(vec![str_("CD")]);
                b(s).display = Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::Flex,
                    list_item: false,
                };
                width(s, 100.0);
                Arc::make_mut(&mut s.flex_grid).justify_content = Align::FlexEnd;
            }),
        ],
        GSize::new(800.0, 600.0),
        images,
    );
    let (g, _) = l.frag("g");
    let before = g
        .children
        .iter()
        .find_map(|c| match c {
            Fragment::Box(b) if b.pseudo == Some(PseudoElement::Before) => Some(b.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no ::before fragment"));
    let items: Vec<ferrite_gfx::Rect> = before
        .children
        .iter()
        .filter_map(|c| match c {
            Fragment::Box(b) => Some(b.border_box),
            _ => None,
        })
        .collect();
    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!((items[0].x(), items[0].y()), (0.0, 0.0));
    assert_eq!((items[1].x(), items[1].y()), (50.0, 0.0));
    assert_eq!((items[1].width(), items[1].height()), (20.0, 10.0));
    assert_eq!((items[2].x(), items[2].y()), (0.0, 10.0));
    let (f, _) = l.frag("f");
    let after = f
        .children
        .iter()
        .find_map(|c| match c {
            Fragment::Box(b) if b.pseudo == Some(PseudoElement::After) => Some(b.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no ::after fragment"));
    assert_eq!(after.children.len(), 1);
    let Fragment::Box(item) = &after.children[0] else {
        panic!("not a box");
    };
    assert_eq!(item.border_box.x(), 80.0, "flex-end: 100 - 2 × 10px");
    assert_eq!(item.border_box.width(), 20.0);
}

#[test]
fn attr_matches_html_attribute_names_case_insensitively() {
    // DOM §4.9 "get an attribute by name": HTML elements in HTML documents
    // lowercase the requested name (WPT content-attr-case-001); XML
    // documents match case-sensitively (content-attr-case-002.xht).
    let rules = || {
        vec![pseudo_rule("a", PseudoElement::After, |s| {
            content(s).content = items(vec![ContentItem::Attr(Arc::from("TiTle"))]);
        })]
    };
    let mut l = layout("<body><p id=p><a id=a title=one>x</a></p></body>", &rules());
    assert_eq!(l.line_texts("p"), vec!["xone".to_string()]);
    l.doc.kind = ferrite_dom::DocumentKind::Xml;
    let a = l.id("a");
    l.doc.mark_dirty(a, NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.line_texts("p"), vec!["x".to_string()]);
}

#[test]
fn images_that_load_later_appear_after_relayout() {
    let rules = || {
        let mut r = list_rules();
        r.push(rule("li", |s| {
            inh(s).list_style_image = Some(ImageValue::Url(Arc::from("https://x.test/m.png")))
        }));
        r.push(pseudo_rule("#p", PseudoElement::Before, |s| {
            content(s).content = items(vec![ContentItem::Image(ImageValue::Url(Arc::from(
                "https://x.test/b.png",
            )))]);
        }));
        r
    };
    let mut l = layout(
        "<body><ul><li id=a>a</li></ul><p id=p>text</p></body>",
        &rules(),
    );
    let has_image = |l: &Laid| {
        let (f, _) = l.frag("p");
        let mut stack: Vec<Fragment> = f.children.clone();
        while let Some(c) = stack.pop() {
            match c {
                Fragment::Box(b) => {
                    if matches!(b.kind, BoxFragmentKind::Replaced(_)) {
                        return true;
                    }
                    stack.extend(b.children.iter().cloned());
                }
                Fragment::Line(line) => stack.extend(line.children.iter().cloned()),
                Fragment::Text(_) => {}
            }
        }
        false
    };
    assert_eq!(marker_text(&l, "a"), "\u{2022} ", "fallback while loading");
    assert!(!has_image(&l));
    for (url, key) in [("https://x.test/m.png", 1), ("https://x.test/b.png", 2)] {
        l.images.by_url.insert(
            Arc::from(url),
            LoadedImage {
                key: ImageKey(key),
                width: 8,
                height: 8,
            },
        );
    }
    let (a, p) = (l.id("a"), l.id("p"));
    l.doc.mark_dirty(a, NodeFlags::LAYOUT_DIRTY);
    l.doc.mark_dirty(p, NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(marker_text(&l, "a"), " ", "image + space");
    assert!(has_image(&l));
}

#[test]
fn hostile_counters_and_deep_lists() {
    // Saturating counter arithmetic.
    let l = layout(
        "<body><ol id=o><li id=a>a</li><li id=b>b</li></ol></body>",
        &with(
            list_rules(),
            vec![
                rule("#o", |s| {
                    content(s).counter_reset = changes(&[("list-item", i32::MAX)])
                }),
                rule("li", |s| {
                    content(s).counter_increment = changes(&[("list-item", i32::MAX)])
                }),
            ],
        ),
    );
    assert_eq!(marker_text(&l, "b"), format!("{}. ", i32::MAX));
    // Deep nesting of reversed lists (bounded look-ahead).
    let n = 400;
    let html = format!(
        "<body>{}x{}</body>",
        "<ol reversed><li>".repeat(n),
        "</li></ol>".repeat(n)
    );
    let l = layout(&html, &list_rules());
    assert!(l.frags().root.is_some());
    // Many counters() levels.
    let html = format!("<body>{}x{}</body>", "<div>".repeat(n), "</div>".repeat(n));
    let l = layout(
        &html,
        &[
            rule("div", |s| content(s).counter_reset = changes(&[("c", 1)])),
            pseudo_rule("div", PseudoElement::Before, |s| {
                content(s).content = items(vec![ContentItem::Counters(
                    Arc::from("c"),
                    Arc::from("."),
                    ListStyleType::Decimal,
                )]);
            }),
        ],
    );
    assert!(l.frags().root.is_some());
}
