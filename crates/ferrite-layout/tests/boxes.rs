//! Positioning, replaced elements, tables, lists and hit testing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{ImageKey, Point, Rect};
use ferrite_layout::fragment::{BoxFragmentKind, Fragment, ReplacedContent};
use ferrite_layout::{ImageResources, LoadedImage};

fn abs(
    s: &mut ferrite_css::ComputedStyle,
    t: Option<f32>,
    rr: Option<f32>,
    bo: Option<f32>,
    l: Option<f32>,
) {
    let f = |v: Option<f32>| v.map(mpx).unwrap_or(LengthPercentageOrAuto::Auto);
    b(s).position = Position::Absolute;
    b(s).inset = [f(t), f(rr), f(bo), f(l)];
    let d = s.display().blockified();
    b(s).display = d;
}

#[test]
fn absolute_insets_against_positioned_ancestor() {
    let l = layout(
        "<body><div id=rel><div id=a></div><div id=b></div><div id=s>aa bb</div></div></body>",
        &[
            rule("#rel", |s| {
                b(s).position = Position::Relative;
                margin(s, 0.0, 0.0, 0.0, 50.0);
                width(s, 300.0);
                height(s, 200.0);
                border(s, 2.0);
            }),
            rule("#a", |s| {
                abs(s, Some(20.0), None, None, Some(10.0));
                width(s, 30.0);
                height(s, 40.0);
            }),
            rule("#b", |s| {
                abs(s, None, Some(10.0), Some(10.0), None);
                width(s, 30.0);
                height(s, 40.0);
            }),
            rule("#s", |s| abs(s, Some(0.0), None, None, Some(0.0))),
        ],
    );
    // Containing block: the padding box (inside the 2px border).
    assert_eq!(l.rect("a"), r(50.0 + 2.0 + 10.0, 2.0 + 20.0, 30.0, 40.0));
    assert_eq!(
        l.rect("b"),
        r(
            50.0 + 2.0 + 300.0 - 10.0 - 30.0,
            2.0 + 200.0 - 10.0 - 40.0,
            30.0,
            40.0
        )
    );
    // Shrink-to-fit: max-content width of "aa bb".
    assert_eq!(l.rect("s"), r(52.0, 2.0, 50.0, 10.0));
}

#[test]
fn absolute_static_position_and_left_right_width() {
    let l = layout(
        "<body><div id=p><div id=x></div><div id=a></div><div id=w></div></div></body>",
        &[
            rule("#p", |s| b(s).position = Position::Relative),
            rule("#x", |s| height(s, 33.0)),
            rule("#a", |s| {
                abs(s, None, None, None, None);
                width(s, 10.0);
                height(s, 10.0);
            }),
            rule("#w", |s| {
                abs(s, Some(0.0), Some(100.0), None, Some(100.0));
                height(s, 5.0);
            }),
        ],
    );
    assert_eq!(l.rect("a"), r(0.0, 33.0, 10.0, 10.0));
    assert_eq!(l.rect("w"), r(100.0, 0.0, 600.0, 5.0));
    assert_eq!(l.rect("p").height(), 33.0, "abspos boxes take no space");
}

#[test]
fn absolute_auto_margins_center() {
    let l = layout(
        "<body><div id=a></div></body>",
        &[rule("#a", |s| {
            abs(s, Some(0.0), Some(0.0), Some(0.0), Some(0.0));
            width(s, 100.0);
            height(s, 100.0);
            sp(s).margin = std::array::from_fn(|_| LengthPercentageOrAuto::Auto);
        })],
    );
    assert_eq!(l.rect("a"), r(350.0, 250.0, 100.0, 100.0));
}

#[test]
fn fixed_boxes_are_root_children_against_the_viewport() {
    let l = layout(
        "<body><div id=m><div id=f></div></div></body>",
        &[
            rule("#m", |s| {
                margin(s, 40.0, 0.0, 0.0, 0.0);
                b(s).position = Position::Relative;
            }),
            rule("#f", |s| {
                abs(s, None, Some(0.0), Some(0.0), None);
                b(s).position = Position::Fixed;
                width(s, 10.0);
                height(s, 10.0);
            }),
        ],
    );
    let root = l.frags().root.clone().unwrap();
    let f = l.id("f");
    assert!(
        root.children
            .iter()
            .any(|c| matches!(c, Fragment::Box(b) if b.node == Some(f)))
    );
    // Root is at y=40 (margins collapse through body); the fixed box sits at
    // the viewport's bottom-right corner in page coordinates.
    assert_eq!(l.rect("f"), r(790.0, 590.0, 10.0, 10.0));
}

fn image(l_key: u64, w: u32, h: u32) -> LoadedImage {
    LoadedImage {
        key: ImageKey(l_key),
        width: w,
        height: h,
    }
}

fn layout_img(html: &str, rules: &[Rule], imgs: &[(&str, LoadedImage)]) -> Laid {
    let doc = parse(html);
    let mut images = ImageResources::default();
    for (id, img) in imgs {
        let n = doc.get_element_by_id(doc.root(), id).unwrap();
        images.by_node.insert(n, *img);
    }
    layout_with(html, rules, GSize::new(800.0, 600.0), images)
}

#[test]
fn replaced_sizing_ratio_and_constraints() {
    let l = layout_img(
        "<body><img id=a><img id=b><img id=c><div><img id=d></div></body>",
        &[
            rule("#b", |s| width(s, 200.0)),
            rule("#c", |s| b(s).max_width = MaxSize::Length(px(50.0))),
            rule("#d", |s| {
                b(s).display = Display::BLOCK;
                width(s, 100.0);
                height(s, 100.0);
                b(s).object_fit = ObjectFit::Contain;
            }),
        ],
        &[
            ("a", image(1, 100, 50)),
            ("b", image(2, 100, 50)),
            ("c", image(3, 100, 50)),
            ("d", image(4, 100, 50)),
        ],
    );
    assert_eq!(l.rect("a").size, ferrite_gfx::Size::new(100.0, 50.0));
    assert_eq!(l.rect("b").size, ferrite_gfx::Size::new(200.0, 100.0));
    assert_eq!(l.rect("c").size, ferrite_gfx::Size::new(50.0, 25.0));
    // Inline replaced boxes sit on the baseline (bottom margin edge); the
    // 100px-tall #b sets the baseline at 100.
    assert_eq!(l.rect("a").y(), 50.0);
    let (d, _) = l.frag("d");
    match &d.kind {
        BoxFragmentKind::Replaced(ReplacedContent::Image { key, dest }) => {
            assert_eq!(*key, ImageKey(4));
            assert_eq!(*dest, Rect::new(0.0, 25.0, 100.0, 50.0));
        }
        k => panic!("unexpected kind {k:?}"),
    }
}

#[test]
fn unavailable_images_show_alt_text_or_sized_box() {
    let l = layout(
        "<body><div id=d><img id=a alt=hello></div><img id=b alt=x></body>",
        &[rule("#b", |s| {
            width(s, 40.0);
            height(s, 30.0);
        })],
    );
    assert_eq!(l.line_texts("d"), vec!["hello"]);
    let (bf, _) = l.frag("b");
    assert!(matches!(
        bf.kind,
        BoxFragmentKind::Replaced(ReplacedContent::BrokenImage)
    ));
    assert_eq!(bf.border_box.size, ferrite_gfx::Size::new(40.0, 30.0));
}

#[test]
fn iframe_canvas_and_form_controls_have_default_sizes() {
    let l = layout(
        "<body><iframe id=i></iframe><canvas id=c width=50 height=20></canvas><input id=t><input id=k type=checkbox><input id=s type=submit value=Go></body>",
        &[],
    );
    assert_eq!(l.rect("i").size, ferrite_gfx::Size::new(300.0, 150.0));
    assert_eq!(l.rect("c").size, ferrite_gfx::Size::new(50.0, 20.0));
    assert_eq!(l.rect("k").size, ferrite_gfx::Size::new(13.0, 13.0));
    let (t, _) = l.frag("t");
    assert!(matches!(
        t.kind,
        BoxFragmentKind::Replaced(ReplacedContent::FormControl)
    ));
    // Submit buttons lay out their label as an inline-block.
    assert_eq!(l.rect("s").size, ferrite_gfx::Size::new(20.0, 10.0));
}

#[test]
fn simple_table_columns_and_spacing() {
    let l = layout(
        "<body><table id=t><tr><td id=a>aaaa</td><td id=b>bb</td></tr><tr><td id=c colspan=2>cccccccc</td></tr></table></body>",
        &[rule("table", |s| inh(s).border_spacing = (2.0, 3.0))],
    );
    // Columns: 40 and 20, then the colspan cell (80) needs 80 over
    // 40+2+20 = 62: the 18px excess goes in proportion to the columns'
    // max-content widths (CSS Tables 3 §3.8.3): 52 and 26.
    assert_eq!(l.rect("a"), r(2.0, 3.0, 52.0, 10.0));
    assert_eq!(l.rect("b"), r(56.0, 3.0, 26.0, 10.0));
    assert_eq!(l.rect("c"), r(2.0, 16.0, 80.0, 10.0));
    assert_eq!(l.rect("t"), r(0.0, 0.0, 84.0, 29.0));
}

#[test]
fn table_cells_stretch_and_align_vertically() {
    let l = layout(
        "<body><table><tr><td id=a>a<br>b<br>c</td><td id=m>m</td><td id=bt>z</td></tr></table></body>",
        &[
            rule("#m", |s| b(s).vertical_align = VerticalAlign::Middle),
            rule("#bt", |s| b(s).vertical_align = VerticalAlign::Bottom),
        ],
    );
    assert_eq!(l.rect("m").height(), 30.0);
    let (m, _) = l.frag("m");
    let Fragment::Line(line) = &m.children[0] else {
        panic!()
    };
    assert_eq!(line.rect.y(), 10.0);
    let (bt, _) = l.frag("bt");
    let Fragment::Line(line) = &bt.children[0] else {
        panic!()
    };
    assert_eq!(line.rect.y(), 20.0);
}

#[test]
fn table_width_shrinks_to_available() {
    let l = layout(
        "<body><div id=w><table id=t><tr><td>aaa bbb ccc ddd</td><td id=b>x</td></tr></table></div></body>",
        &[rule("#w", |s| width(s, 100.0))],
    );
    assert_eq!(l.rect("t").width(), 100.0);
    assert_eq!(l.rect("b").width(), 10.0, "min = max for 'x'");
}

#[test]
fn list_markers_outside() {
    let l = layout(
        "<body><ol id=o><li id=a>x</li><li id=b>y</li></ol></body>",
        &[rule("ol", |s| {
            sp(s).padding = [px(0.0), px(0.0), px(0.0), px(40.0)];
            inh(s).list_style_type = ListStyleType::Decimal;
        })],
    );
    let (li, o) = l.frag("b");
    let marker = li
        .children
        .iter()
        .find_map(|c| match c {
            Fragment::Box(b) if b.kind == BoxFragmentKind::Marker => Some(b.clone()),
            _ => None,
        })
        .expect("marker");
    // "2. " = 30px wide, ending at the content edge.
    assert_eq!(marker.border_box, Rect::new(-30.0, 0.0, 30.0, 10.0));
    assert_eq!(o, Point::new(40.0, 10.0));
    let mut t = String::new();
    collect_text(&marker.children, &mut t);
    assert_eq!(t, "2. ");
}

#[test]
fn hit_testing_finds_innermost_and_respects_z_order() {
    let l = layout(
        "<body><div id=a><span id=s>hello</span></div><div id=p></div><div id=hid></div></body>",
        &[
            rule("#a", |s| height(s, 50.0)),
            rule("#p", |s| {
                abs(s, Some(0.0), None, None, Some(0.0));
                width(s, 20.0);
                height(s, 20.0);
            }),
            rule("#hid", |s| {
                abs(s, Some(30.0), None, None, Some(0.0));
                width(s, 20.0);
                height(s, 20.0);
                inh(s).visibility = Visibility::Hidden;
            }),
        ],
    );
    let h = l.tree.hit_test(Point::new(5.0, 5.0)).unwrap();
    assert_eq!(h.node, l.id("p"), "positioned box is on top");
    let h = l.tree.hit_test(Point::new(23.0, 5.0)).unwrap();
    assert_eq!(h.node, l.id("s"));
    let text = l.doc.first_child(l.id("s")).unwrap();
    assert_eq!(h.text_offset, Some((text, 2)));
    let h = l.tree.hit_test(Point::new(5.0, 35.0)).unwrap();
    assert_eq!(h.node, l.id("a"), "visibility: hidden is transparent");
    assert_eq!(h.local, Point::new(5.0, 35.0));
}

#[test]
fn hit_test_pins_fixed_boxes_to_the_viewport() {
    let l = layout(
        "<body><div id=f><div id=in></div></div><div id=tall></div></body>",
        &[
            rule("#f", |s| {
                abs(s, Some(0.0), None, None, Some(0.0));
                b(s).position = Position::Fixed;
                width(s, 100.0);
                height(s, 50.0);
            }),
            rule("#in", |s| {
                width(s, 20.0);
                height(s, 20.0);
            }),
            rule("#tall", |s| height(s, 3000.0)),
        ],
    );
    let hit = |x: f32, y: f32, scroll: f32| {
        l.tree
            .hit_test_scrolled(
                Point::new(x, y + scroll),
                Point::new(0.0, scroll),
                &std::collections::HashMap::new(),
            )
            .map(|h| h.node)
    };
    // Unscrolled, and scrolled by 1000: the same viewport points.
    for scroll in [0.0, 1000.0] {
        assert_eq!(hit(10.0, 10.0, scroll), Some(l.id("in")), "{scroll}");
        assert_eq!(hit(50.0, 30.0, scroll), Some(l.id("f")), "{scroll}");
    }
    assert_eq!(hit(50.0, 60.0, 1000.0), Some(l.id("tall")));
    // Without the scroll offset the fixed box stays at its page position.
    assert_eq!(
        l.tree.hit_test(Point::new(10.0, 1010.0)).map(|h| h.node),
        Some(l.id("tall"))
    );
}

#[test]
fn hit_test_with_scrolled_container() {
    let l = layout(
        "<body><div id=sc><div id=a></div><div id=b></div></div></body>",
        &[
            rule("#sc", |s| {
                height(s, 20.0);
                b(s).overflow_x = Overflow::Auto;
                b(s).overflow_y = Overflow::Auto;
            }),
            rule("#a", |s| height(s, 20.0)),
            rule("#b", |s| height(s, 20.0)),
        ],
    );
    let (sc, _) = l.frag("sc");
    let id = sc.scroll_id.unwrap();
    assert_eq!(sc.scrollable_overflow, Rect::new(0.0, 0.0, 800.0, 40.0));
    assert_eq!(
        l.tree.hit_test(Point::new(1.0, 1.0)).unwrap().node,
        l.id("a")
    );
    let mut offs = std::collections::HashMap::new();
    offs.insert(id, Point::new(0.0, 20.0));
    assert_eq!(
        l.tree
            .hit_test_scrolled(Point::new(1.0, 1.0), Point::ZERO, &offs)
            .unwrap()
            .node,
        l.id("b")
    );
    // Outside the clip: the overflowing child is not hit.
    assert_ne!(
        l.tree.hit_test(Point::new(1.0, 30.0)).map(|h| h.node),
        Some(l.id("b"))
    );
}
