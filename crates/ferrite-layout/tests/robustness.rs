//! Hostile input: deep trees, huge and non-finite values.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use ferrite_css::values::*;

fn deep_doc(levels: usize) -> ferrite_dom::Document {
    let mut doc = parse("<body></body>");
    let mut cur = doc.body().unwrap();
    for i in 0..levels {
        let tag = if i % 3 == 0 { "span" } else { "div" };
        let d = doc.create_html_element(tag, &[]);
        doc.append_child(cur, d).unwrap();
        cur = d;
    }
    doc.append_text(cur, "deep").unwrap();
    doc
}

fn lay(doc: &mut ferrite_dom::Document) -> ferrite_gfx::Size {
    let styles = style(
        doc,
        &[rule("div", |s| {
            sp(s).padding = [px(1.0), px(0.0), px(0.0), px(0.0)]
        })],
    );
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
fn deep_nesting_beyond_the_cap_is_bounded() {
    let h = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            let mut doc = deep_doc(5000);
            lay(&mut doc)
        })
        .unwrap();
    let size = h.join().unwrap();
    assert!(size.width >= 800.0);
    // Boxes stop at depth 1000: about 2/3 of them are padded divs.
    assert!(size.height < 1000.0, "{size:?}");
}

#[test]
fn parser_depth_documents_lay_out_on_an_8mb_stack() {
    let h = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let mut doc = deep_doc(512);
            lay(&mut doc)
        })
        .unwrap();
    assert!(h.join().unwrap().height > 0.0);
}

#[test]
fn huge_and_non_finite_values_are_clamped() {
    let l = layout(
        "<body><div id=a>x</div><div id=b></div><div id=c><img id=i></div><div id=d>aaa</div></body>",
        &[
            rule("#a", |s| {
                width(s, 1e30);
                height(s, f32::NAN);
                margin(s, f32::INFINITY, 0.0, -1e38, f32::NEG_INFINITY);
            }),
            rule("#b", |s| {
                b(s).width = Size::Length(LengthPercentage::Calc(std::sync::Arc::new(
                    CalcExpr::Product(Box::new(CalcExpr::Percent(1e30)), 1e30),
                )));
                height(s, -50.0);
                padding(s, f32::NAN);
            }),
            rule("#i", |s| {
                b(s).aspect_ratio = Some((f32::INFINITY, 0.0));
                b(s).aspect_ratio_auto = false;
            }),
            rule("#d", |s| {
                font(s).size = 1e30;
                inh(s).letter_spacing = Some(f32::NAN);
                font(s).line_height = LineHeight::Px(f32::INFINITY);
            }),
        ],
    );
    for id in ["a", "b", "d"] {
        let r = l.rect(id);
        assert!(r.is_finite(), "{id}: {r:?}");
        assert!(
            r.width().abs() <= 1.0e8 && r.height().abs() <= 1.0e8,
            "{id}: {r:?}"
        );
    }
    let cs = l.tree.content_size();
    assert!(cs.width.is_finite() && cs.height.is_finite());
}

#[test]
fn many_floats_and_huge_spans() {
    let mut html = String::from("<body><div>");
    for _ in 0..2000 {
        html.push_str("<span class=f>x</span>");
    }
    html.push_str(
        "</div><table><tr><td colspan=999999 rowspan=999999>a</td><td>b</td></tr></table></body>",
    );
    let l = layout(&html, &[rule(".f", |s| b(s).float = Float::Left)]);
    assert!(l.tree.content_size().height > 0.0);
}

#[test]
fn hit_test_with_nan_point_is_none() {
    let l = layout("<body>x</body>", &[]);
    assert!(
        l.tree
            .hit_test(ferrite_gfx::Point::new(f32::NAN, 1.0))
            .is_none()
    );
}
