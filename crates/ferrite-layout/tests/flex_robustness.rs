//! Flex layout on hostile input: deep nesting of flex containers, huge and
//! non-finite flex values, many items with extreme sizes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;

fn flex(s: &mut ferrite_css::ComputedStyle) -> &mut ferrite_css::computed::FlexGridGroup {
    Arc::make_mut(&mut s.flex_grid)
}

/// `levels` nested divs, alternating row and column flex containers, each
/// with a fixed height (so content heights are measured recursively).
fn deep_flex(levels: usize) -> (ferrite_dom::Document, Vec<Rule>) {
    let mut doc = parse("<body></body>");
    let mut cur = doc.body().unwrap();
    for i in 0..levels {
        let cls = if i % 2 == 0 { "r" } else { "c" };
        let d = doc.create_html_element("div", &[("class", cls)]);
        doc.append_child(cur, d).unwrap();
        // A sibling item at each level.
        let s = doc.create_html_element("p", &[]);
        doc.append_text(s, "x").unwrap();
        doc.append_child(cur, s).unwrap();
        cur = d;
    }
    doc.append_text(cur, "deep").unwrap();
    let rules = vec![
        rule("div", |s| {
            b(s).display = Display::Normal {
                outside: DisplayOutside::Block,
                inside: DisplayInside::Flex,
                list_item: false,
            };
            b(s).height = spx(50.0);
            flex(s).flex_grow = 1.0;
        }),
        rule(".c", |s| flex(s).flex_direction = FlexDirection::Column),
    ];
    (doc, rules)
}

fn lay(doc: &mut ferrite_dom::Document, rules: &[Rule]) -> ferrite_gfx::Size {
    let styles = style(doc, rules);
    let mut tree = ferrite_layout::LayoutTree::new();
    let images = Default::default();
    let ctx = ferrite_layout::LayoutContext {
        styles: &styles,
        text: &ferrite_gfx::test_font::AhemFont,
        images: &images,
        viewport: GSize::new(800.0, 600.0),
    };
    tree.layout(doc, &ctx);
    tree.content_size()
}

#[test]
fn deeply_nested_flex_containers_are_bounded() {
    let h = std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let (mut doc, rules) = deep_flex(3000);
            lay(&mut doc, &rules)
        })
        .unwrap();
    let size = h.join().unwrap();
    assert!(size.width >= 800.0 && size.height.is_finite(), "{size:?}");
}

#[test]
fn parser_depth_flex_nesting_fits_an_8mb_stack() {
    let h = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let (mut doc, rules) = deep_flex(512);
            lay(&mut doc, &rules)
        })
        .unwrap();
    assert!(h.join().unwrap().height > 0.0);
}

#[test]
fn huge_and_non_finite_flex_values_stay_finite() {
    let mut html = String::from("<body><div id=f>");
    for i in 0..40 {
        html.push_str(&format!("<p id=p{i}>x</p>"));
    }
    html.push_str("</div></body>");
    let l = layout(
        &html,
        &[
            rule("#f", |s| {
                b(s).display = Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::Flex,
                    list_item: false,
                };
                flex(s).flex_wrap = FlexWrap::Wrap;
                flex(s).row_gap = Gap::Length(px(f32::INFINITY));
                flex(s).column_gap = Gap::Length(px(1e30));
                flex(s).justify_content = Align::SpaceEvenly;
                flex(s).align_content = Align::SpaceAround;
            }),
            rule("p", |s| {
                let f = flex(s);
                f.flex_grow = f32::MAX;
                f.flex_shrink = f32::NAN;
                f.flex_basis = spx(1e30);
                f.order = i32::MIN;
                sp(s).margin = [
                    mpx(f32::NEG_INFINITY),
                    LengthPercentageOrAuto::Auto,
                    mpx(1e38),
                    mpx(f32::NAN),
                ];
                b(s).min_width = spx(-1e30);
                b(s).max_width = MaxSize::Length(px(f32::NAN));
            }),
            rule("#p3", |s| {
                flex(s).order = i32::MAX;
                b(s).aspect_ratio = Some((f32::MAX, f32::MIN_POSITIVE));
            }),
        ],
    );
    for i in 0..40 {
        let r = l.rect(&format!("p{i}"));
        assert!(
            r.x().is_finite() && r.y().is_finite() && r.width().is_finite(),
            "p{i}: {r:?}"
        );
    }
}

#[test]
fn many_tiny_and_huge_items_in_one_line() {
    let mut html = String::from("<body><div id=f>");
    for i in 0..2000 {
        html.push_str(&format!("<p class=i{}></p>", i % 3));
    }
    html.push_str("</div></body>");
    let l = layout(
        &html,
        &[
            rule("#f", |s| {
                b(s).display = Display::Normal {
                    outside: DisplayOutside::Block,
                    inside: DisplayInside::Flex,
                    list_item: false,
                };
                width(s, 500.0);
            }),
            rule(".i0", |s| {
                flex(s).flex_basis = spx(1e7);
                flex(s).flex_shrink = 1e-30;
            }),
            rule(".i1", |s| {
                flex(s).flex_basis = spx(0.0);
                flex(s).flex_grow = 1e-30;
                b(s).min_width = spx(1.0);
            }),
            rule(".i2", |s| {
                flex(s).flex_basis = spx(3.0);
                b(s).max_width = MaxSize::Length(px(2.0));
            }),
        ],
    );
    let r = l.rect("f");
    assert!(r.height().is_finite() && r.width() == 500.0, "{r:?}");
}
