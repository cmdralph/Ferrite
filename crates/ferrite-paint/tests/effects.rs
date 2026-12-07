//! Display-list checks for the Milestone 3 paint properties: `clip`,
//! `clip-path`, `position: sticky`, isolation, border images, underline
//! placement, tree order of positioned boxes, and table-track exceptions.

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{ImageData, ImageKey, Point, Rect};
use ferrite_layout::LoadedImage;
use ferrite_layout::fragment::{BoxFragmentKind, Fragment};
use ferrite_paint::display_list::{FillRule as DlFillRule, PathVerb};
use ferrite_paint::{DisplayItem, DisplayList, PaintInput, build_from_fragments};

fn with(st: St, f: impl FnOnce(&mut ferrite_css::ComputedStyle)) -> St {
    let mut st = st;
    f(&mut st.0);
    st
}

fn boxm(st: St, f: impl FnOnce(&mut ferrite_css::computed::BoxGroup)) -> St {
    with(st, |s| f(Arc::make_mut(&mut s.box_)))
}

fn page(children: Vec<Fragment>) -> ferrite_layout::fragment::FragmentTree {
    tree(
        block(1, r(0.0, 0.0, 400.0, 400.0), &St::block(), children),
        400.0,
        400.0,
    )
}

fn push_clips(list: &DisplayList) -> Vec<Rect> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::PushClip { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect()
}

fn index_of(list: &DisplayList, f: impl Fn(&DisplayItem) -> bool) -> usize {
    list.items
        .iter()
        .position(f)
        .unwrap_or_else(|| panic!("item not found in {:#?}", outline(list)))
}

fn is_color(i: &DisplayItem, c: u32) -> bool {
    matches!(i, DisplayItem::Rect { color, .. } if *color == rgb(c))
}

/// `clip` on an absolutely positioned box with `z-index: auto` (a pseudo
/// stacking context) clips its own background and its descendants,
/// relative to its border box; `auto` sides are the border edges.
#[test]
fn clip_rect_on_absolute_box() {
    let abs = boxm(St::block().position(Position::Absolute).bg(RED), |b| {
        b.clip = Some(ClipRect {
            top: Some(5.0),
            right: None,
            bottom: Some(20.0),
            left: Some(-10.0),
        });
    });
    let t = page(vec![block(
        2,
        r(50.0, 60.0, 100.0, 100.0),
        &abs,
        vec![block(
            3,
            r(0.0, 0.0, 300.0, 300.0),
            &St::block().bg(GREEN),
            vec![],
        )],
    )]);
    let list = build(&t);
    assert_eq!(push_clips(&list), vec![Rect::new(40.0, 65.0, 110.0, 15.0)]);
    let clip = index_of(&list, |i| matches!(i, DisplayItem::PushClip { .. }));
    let red = index_of(&list, |i| is_color(i, RED));
    let green = index_of(&list, |i| is_color(i, GREEN));
    let pop = index_of(&list, |i| matches!(i, DisplayItem::PopClip));
    assert!(
        clip < red && red < green && green < pop,
        "{:#?}",
        outline(&list)
    );
    // Not absolutely positioned: `clip` does not apply.
    let rel = boxm(St::block().position(Position::Relative).bg(RED), |b| {
        b.clip = Some(ClipRect::default());
    });
    let t = page(vec![block(2, r(0.0, 0.0, 10.0, 10.0), &rel, vec![])]);
    assert!(push_clips(&build(&t)).is_empty());
}

/// On a transformed stacking context the clip is in the element's local
/// space: it goes inside the context; without a transform it is outside
/// (applied after the group's effects).
#[test]
fn clip_rect_on_stacking_contexts() {
    let base = boxm(St::block().position(Position::Absolute).bg(RED), |b| {
        b.clip = Some(ClipRect {
            top: Some(0.0),
            right: Some(10.0),
            bottom: Some(10.0),
            left: Some(0.0),
        });
    });
    let t = page(vec![block(
        2,
        r(20.0, 20.0, 50.0, 50.0),
        &base.clone().opacity(0.5),
        vec![],
    )]);
    let list = build(&t);
    let clip = index_of(&list, |i| matches!(i, DisplayItem::PushClip { .. }));
    let sc = index_of(&list, |i| matches!(i, DisplayItem::PushStackingContext(_)));
    assert!(clip < sc, "{:#?}", outline(&list));
    let t = page(vec![block(
        2,
        r(20.0, 20.0, 50.0, 50.0),
        &base.transform(vec![TransformFunction::Scale(2.0, 2.0)]),
        vec![],
    )]);
    let list = build(&t);
    let clip = index_of(&list, |i| matches!(i, DisplayItem::PushClip { .. }));
    let sc = index_of(&list, |i| matches!(i, DisplayItem::PushStackingContext(_)));
    assert!(sc < clip, "{:#?}", outline(&list));
    assert!(list.validate().is_ok());
}

fn clip_paths(list: &DisplayList) -> Vec<&ferrite_paint::display_list::ClipPath> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::PushClipPath(p) => Some(p),
            _ => None,
        })
        .collect()
}

#[test]
fn clip_path_shapes_become_paths() {
    let shaped = |shape: Option<BasicShape>, reference: GeometryBox| {
        boxm(
            St::block().bg(GREEN).border(10.0, LineStyle::Solid, BLACK),
            |b| {
                b.clip_path = ClipPathValue::Shape {
                    shape: shape.map(Arc::new),
                    reference,
                };
            },
        )
    };
    let build_one = |st: &St| {
        build(&page(vec![block(
            2,
            r(100.0, 100.0, 120.0, 80.0),
            st,
            vec![],
        )]))
    };
    // circle(closest-side) centered: radius 40 around (160, 140).
    let circle = shaped(
        Some(BasicShape::Circle {
            radius: ShapeRadius::ClosestSide,
            position: PositionValue::center(),
        }),
        GeometryBox::BorderBox,
    );
    let list = build_one(&circle);
    let paths = clip_paths(&list);
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].bounds, Rect::new(120.0, 100.0, 80.0, 80.0));
    assert!(matches!(paths[0].verbs.first(), Some(PathVerb::MoveTo(_))));
    assert_eq!(paths[0].verbs.last(), Some(&PathVerb::Close));
    // The clip encloses the element's own painting and is closed by PopClip.
    let push = index_of(&list, |i| matches!(i, DisplayItem::PushClipPath(_)));
    let green = index_of(&list, |i| is_color(i, GREEN));
    assert!(push < green);
    assert!(list.validate().is_ok());
    // inset() against the padding box, with insets reduced proportionally
    // when they exceed the box.
    let inset = shaped(
        Some(BasicShape::Inset {
            offsets: [
                LengthPercentage::Px(5.0),
                LengthPercentage::Percent(75.0),
                LengthPercentage::Px(5.0),
                LengthPercentage::Percent(75.0),
            ],
            radii: Default::default(),
        }),
        GeometryBox::PaddingBox,
    );
    let list = build_one(&inset);
    // Padding box (110, 110) 100x60; 75% + 75% of 100 → 50 + 50.
    assert_eq!(
        clip_paths(&list)[0].bounds,
        Rect::new(160.0, 115.0, 0.0, 50.0)
    );
    // polygon() keeps its fill rule; path() is offset to the box.
    let poly = shaped(
        Some(BasicShape::Polygon {
            fill_rule: FillRule::EvenOdd,
            points: Arc::from(vec![
                (LengthPercentage::ZERO, LengthPercentage::ZERO),
                (LengthPercentage::Percent(100.0), LengthPercentage::ZERO),
                (LengthPercentage::Px(0.0), LengthPercentage::Percent(100.0)),
            ]),
        }),
        GeometryBox::ContentBox,
    );
    let list = build_one(&poly);
    let p = clip_paths(&list)[0];
    assert_eq!(p.fill_rule, DlFillRule::EvenOdd);
    assert_eq!(p.bounds, Rect::new(110.0, 110.0, 100.0, 60.0));
    let path = shaped(
        Some(BasicShape::Path {
            fill_rule: FillRule::NonZero,
            commands: Arc::from(vec![
                PathCommand::MoveTo(0.0, 0.0),
                PathCommand::LineTo(10.0, 5.0),
                PathCommand::Close,
            ]),
        }),
        GeometryBox::BorderBox,
    );
    let list = build_one(&path);
    assert_eq!(
        clip_paths(&list)[0].verbs[1],
        PathVerb::LineTo(Point::new(110.0, 105.0))
    );
    // A reference box alone is the box itself.
    let list = build_one(&shaped(None, GeometryBox::ContentBox));
    assert_eq!(
        clip_paths(&list)[0].bounds,
        Rect::new(110.0, 110.0, 100.0, 60.0)
    );
    // url() references are reported and paint unclipped.
    let url = boxm(St::block().bg(GREEN), |b| {
        b.clip_path = ClipPathValue::Url(Arc::from("#c"));
    });
    let log = ferrite_gfx::CompatLog::new();
    let list = log.scope(None, || build_one(&url));
    assert!(clip_paths(&list).is_empty());
    assert!(
        log.entries()
            .iter()
            .any(|e| &*e.feature == "clip-path: url()")
    );
}

/// `position: sticky` emits a sticky frame with the nearest scroll
/// container, its scrollport, the box, its containing block and insets.
#[test]
fn sticky_frames() {
    let sticky = boxm(St::block().position(Position::Sticky).bg(GREEN), |b| {
        b.inset[0] = LengthPercentageOrAuto::Length(LengthPercentage::Px(10.0));
        b.inset[2] = LengthPercentageOrAuto::Length(LengthPercentage::Percent(10.0));
    });
    let mut scroller = (*bx(
        BoxFragmentKind::Block,
        5,
        r(20.0, 30.0, 200.0, 100.0),
        &St::block().overflow(Overflow::Auto),
        vec![block(
            6,
            r(0.0, 0.0, 200.0, 500.0),
            &St::block(),
            vec![block(7, r(0.0, 50.0, 200.0, 20.0), &sticky, vec![])],
        )],
    ))
    .clone();
    scroller.scroll_id = Some(77);
    scroller.scrollable_overflow = r(0.0, 0.0, 200.0, 500.0);
    let t = page(vec![Fragment::Box(Arc::new(scroller))]);
    let list = build(&t);
    let frames: Vec<_> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::PushStickyFrame(f) => Some(f.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "{:#?}", outline(&list));
    let f = &frames[0];
    assert_eq!(f.scroll, Some(ferrite_paint::ScrollId(77)));
    assert_eq!(f.scrollport, Some(Rect::new(20.0, 30.0, 200.0, 100.0)));
    assert_eq!(f.sticky_rect, Rect::new(20.0, 80.0, 200.0, 20.0));
    assert_eq!(f.containing_rect, Rect::new(20.0, 30.0, 200.0, 500.0));
    assert_eq!(f.insets, [Some(10.0), None, Some(10.0), None]);
    // The frame is inside the scroll frame and wraps the sticky content.
    let scroll = index_of(&list, |i| matches!(i, DisplayItem::PushScrollFrame { .. }));
    let push = index_of(&list, |i| matches!(i, DisplayItem::PushStickyFrame(_)));
    let green = index_of(&list, |i| is_color(i, GREEN));
    let pop = index_of(&list, |i| matches!(i, DisplayItem::PopStickyFrame));
    assert!(scroll < push && push < green && green < pop);
    // A direct child of the scroll container: its containing block spans
    // the scrolled content.
    let mut direct = (*bx(
        BoxFragmentKind::Block,
        5,
        r(20.0, 30.0, 200.0, 100.0),
        &St::block().overflow(Overflow::Auto),
        vec![block(7, r(0.0, 50.0, 200.0, 20.0), &sticky, vec![])],
    ))
    .clone();
    direct.scroll_id = Some(78);
    direct.scrollable_overflow = r(0.0, 0.0, 200.0, 500.0);
    let list = build(&page(vec![Fragment::Box(Arc::new(direct))]));
    let f = list
        .items
        .iter()
        .find_map(|i| match i {
            DisplayItem::PushStickyFrame(f) => Some(f.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no sticky frame"));
    assert_eq!(f.containing_rect, Rect::new(20.0, 30.0, 200.0, 500.0));
    // Root scroller: no scroll id; all-auto insets: no frame.
    let t = page(vec![block(2, r(0.0, 0.0, 10.0, 10.0), &sticky, vec![])]);
    let list = build(&t);
    assert!(list.items.iter().any(
        |i| matches!(i, DisplayItem::PushStickyFrame(f) if f.scroll.is_none() && f.scrollport.is_none())
    ));
    let plain = St::block().position(Position::Sticky);
    let t = page(vec![block(2, r(0.0, 0.0, 10.0, 10.0), &plain, vec![])]);
    assert!(
        !build(&t)
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::PushStickyFrame(_)))
    );
}

fn contexts(list: &DisplayList) -> Vec<&ferrite_paint::StackingContext> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::PushStackingContext(sc) => Some(sc),
            _ => None,
        })
        .collect()
}

/// CSS Compositing 1 §3.2: a stacking context whose children blend is an
/// isolated group; `isolation: isolate` alone needs no group.
#[test]
fn isolation_groups() {
    let blend = St::block().bg(RED).blend(BlendModeValue::Multiply);
    let isolated = boxm(St::block(), |b| b.isolation_isolate = true);
    let t = page(vec![block(
        2,
        r(0.0, 0.0, 100.0, 100.0),
        &isolated,
        vec![block(3, r(0.0, 0.0, 50.0, 50.0), &blend, vec![])],
    )]);
    let list = build(&t);
    let sc = contexts(&list);
    assert_eq!(sc.len(), 2, "{:#?}", outline(&list));
    assert!(sc[0].isolate && !sc[0].is_passthrough());
    assert_eq!(sc[1].blend_mode, ferrite_paint::BlendMode::Multiply);
    assert!(!sc[1].isolate);
    // Any stacking context isolates its blending children.
    let positioned = St::block().position(Position::Relative).z(0);
    let t = page(vec![block(
        2,
        r(0.0, 0.0, 100.0, 100.0),
        &positioned,
        vec![block(3, r(0.0, 0.0, 50.0, 50.0), &blend, vec![])],
    )]);
    assert!(contexts(&build(&t))[0].isolate);
    // No blending inside: nothing to isolate, no group.
    let t = page(vec![block(2, r(0.0, 0.0, 100.0, 100.0), &isolated, vec![])]);
    assert!(contexts(&build(&t)).is_empty());
}

/// A block inside an inline box with `opacity` (block-in-inline, CSS 2.1
/// §9.2.1.1) is painted as part of the inline's stacking context, which
/// has no box around it: it gets the inline's opacity. A positioned inline
/// with `z-index` orders the block by it.
#[test]
fn block_in_inline_takes_the_inline_effects() {
    let mut doc = ferrite_dom::Document::new();
    let html = doc.create_html_element("html", &[]);
    let body = doc.create_html_element("body", &[]);
    let span = doc.create_html_element("span", &[]);
    let div = doc.create_html_element("div", &[]);
    let after = doc.create_html_element("div", &[]);
    let root = doc.root();
    doc.append_child(root, html).unwrap();
    doc.append_child(html, body).unwrap();
    doc.append_child(body, span).unwrap();
    doc.append_child(span, div).unwrap();
    doc.append_child(body, after).unwrap();
    let paint = |span_style: St| {
        let mut styles = ferrite_css::StyleMap::new();
        styles.set(span, span_style.arc());
        styles.set(body, St::block().arc());
        let id = |n: ferrite_dom::NodeId| n.to_u32();
        // The anonymous block wrapping the div, then a later sibling block
        // that overlaps it.
        let anon = Fragment::Box(Arc::new(ferrite_layout::fragment::BoxFragment {
            node: None,
            ..(*bx(
                BoxFragmentKind::Block,
                1,
                r(0.0, 0.0, 400.0, 100.0),
                &St::block(),
                vec![block(
                    id(div),
                    r(0.0, 0.0, 100.0, 100.0),
                    &St::block().bg(GREEN),
                    vec![],
                )],
            ))
            .clone()
        }));
        let later = block(
            id(after),
            r(0.0, 0.0, 100.0, 100.0),
            &St::block().bg(RED),
            vec![],
        );
        let body_frag = block(
            id(body),
            r(0.0, 0.0, 400.0, 200.0),
            &St::block(),
            vec![anon, later],
        );
        let t = tree(
            block(
                id(html),
                r(0.0, 0.0, 400.0, 400.0),
                &St::block(),
                vec![body_frag],
            ),
            400.0,
            400.0,
        );
        let inputs = Inputs::default();
        build_from_fragments(&PaintInput {
            fragments: &t,
            canvas_size: t.initial_containing_block.size,
            images: &inputs.images,
            resources: &inputs.resources,
            scroll_offsets: &inputs.scroll_offsets,
            visible: t.initial_containing_block,
            doc: Some(&doc),
            styles: Some(&styles),
        })
    };
    let list = paint(St::inline().opacity(0.5));
    let sc = contexts(&list);
    assert_eq!(sc.len(), 1, "{:#?}", outline(&list));
    assert_eq!(sc[0].opacity, 0.5);
    // A stacking context paints after the block backgrounds (step 8).
    assert_eq!(rect_colors(&list), vec![RED, GREEN]);
    let list = paint(St::inline().position(Position::Relative).z(-1));
    assert_eq!(
        rect_colors(&list),
        vec![GREEN, RED],
        "z-index -1: below the blocks"
    );
    // A plain inline changes nothing.
    let list = paint(St::inline());
    assert!(contexts(&list).is_empty());
    assert_eq!(rect_colors(&list), vec![GREEN, RED]);
}

/// §E.2 step 8: positioned descendants paint in tree order, even when
/// layout places an absolutely positioned box under a later containing
/// block.
#[test]
fn positioned_boxes_paint_in_tree_order() {
    let mut doc = ferrite_dom::Document::new();
    let html = doc.create_html_element("html", &[]);
    let body = doc.create_html_element("body", &[]);
    let abs_el = doc.create_html_element("div", &[]);
    let rel_el = doc.create_html_element("div", &[]);
    let root = doc.root();
    doc.append_child(root, html).unwrap();
    doc.append_child(html, body).unwrap();
    doc.append_child(body, abs_el).unwrap();
    doc.append_child(body, rel_el).unwrap();
    let id = |n: ferrite_dom::NodeId| n.to_u32();
    let rel = block(
        id(rel_el),
        r(0.0, 0.0, 100.0, 100.0),
        &St::block().position(Position::Relative).bg(GREEN),
        vec![],
    );
    let body_frag = block(id(body), r(0.0, 0.0, 400.0, 100.0), &St::block(), vec![rel]);
    // The absolutely positioned box (earlier in the DOM) is a fragment
    // child of the root, after the in-flow content.
    let abs = block(
        id(abs_el),
        r(0.0, 0.0, 100.0, 100.0),
        &St::block().position(Position::Absolute).bg(RED),
        vec![],
    );
    let t = tree(
        block(
            id(html),
            r(0.0, 0.0, 400.0, 400.0),
            &St::block(),
            vec![body_frag, abs],
        ),
        400.0,
        400.0,
    );
    let inputs = Inputs::default();
    let paint = |doc: Option<&ferrite_dom::Document>| {
        build_from_fragments(&PaintInput {
            fragments: &t,
            canvas_size: t.initial_containing_block.size,
            images: &inputs.images,
            resources: &inputs.resources,
            scroll_offsets: &inputs.scroll_offsets,
            visible: t.initial_containing_block,
            doc,
            styles: None,
        })
    };
    assert_eq!(rect_colors(&paint(Some(&doc))), vec![RED, GREEN]);
    // Without the document, fragment order is all there is.
    assert_eq!(rect_colors(&paint(None)), vec![GREEN, RED]);
}

/// Paints `t` with `doc` for DOM tree order.
fn paint_with_doc(
    t: &ferrite_layout::fragment::FragmentTree,
    doc: &ferrite_dom::Document,
) -> DisplayList {
    let inputs = Inputs::default();
    build_from_fragments(&PaintInput {
        fragments: t,
        canvas_size: t.initial_containing_block.size,
        images: &inputs.images,
        resources: &inputs.resources,
        scroll_offsets: &inputs.scroll_offsets,
        visible: t.initial_containing_block,
        doc: Some(doc),
        styles: None,
    })
}

/// An absolutely positioned box for `node` (or its pseudo-element).
fn abs_box(
    node: ferrite_dom::NodeId,
    pseudo: Option<ferrite_css::PseudoElement>,
    color: u32,
) -> Fragment {
    let st = St::block().position(Position::Absolute).bg(color);
    let mut b = (*bx(
        BoxFragmentKind::Block,
        node.to_u32(),
        r(0.0, 0.0, 10.0, 10.0),
        &st,
        vec![],
    ))
    .clone();
    b.pseudo = pseudo;
    Fragment::Box(Arc::new(b))
}

/// Tree order puts an element's `::before` before its children and its
/// `::after` after them, whatever order layout left the boxes in.
#[test]
fn positioned_pseudo_elements_paint_in_box_tree_order() {
    use ferrite_css::PseudoElement;
    let mut doc = ferrite_dom::Document::new();
    let el = |doc: &mut ferrite_dom::Document, parent| {
        let e = doc.create_html_element("div", &[]);
        doc.append_child(parent, e).unwrap();
        e
    };
    let root = doc.root();
    let html = el(&mut doc, root);
    let body = el(&mut doc, html);
    let a = el(&mut doc, body);
    let b = el(&mut doc, body);
    let b1 = el(&mut doc, b);
    let c = el(&mut doc, body);
    let rel = block(
        b.to_u32(),
        r(0.0, 0.0, 100.0, 100.0),
        &St::block().position(Position::Relative).bg(GREEN),
        vec![],
    );
    let body_frag = block(
        body.to_u32(),
        r(0.0, 0.0, 400.0, 100.0),
        &St::block(),
        vec![rel],
    );
    let t = tree(
        block(
            html.to_u32(),
            r(0.0, 0.0, 400.0, 400.0),
            &St::block(),
            vec![
                body_frag,
                abs_box(c, None, 0x000011),
                abs_box(b, Some(PseudoElement::After), 0x000022),
                abs_box(b1, None, 0x000033),
                abs_box(a, None, RED),
                abs_box(b, Some(PseudoElement::Before), BLUE),
            ],
        ),
        400.0,
        400.0,
    );
    assert_eq!(
        rect_colors(&paint_with_doc(&t, &doc)),
        vec![RED, GREEN, BLUE, 0x000033, 0x000022, 0x000011]
    );
}

/// Deep documents switch from per-box ancestor paths to one preorder walk
/// part way through a list; the list still comes out in tree order.
#[test]
fn positioned_boxes_in_deep_documents_paint_in_tree_order() {
    let mut doc = ferrite_dom::Document::new();
    let el = |doc: &mut ferrite_dom::Document, parent| {
        let e = doc.create_html_element("div", &[]);
        doc.append_child(parent, e).unwrap();
        e
    };
    let root = doc.root();
    let html = el(&mut doc, root);
    let body = el(&mut doc, html);
    let p = el(&mut doc, body);
    let mut deep = el(&mut doc, body);
    for _ in 0..4000 {
        deep = el(&mut doc, deep);
    }
    let q = el(&mut doc, deep);
    let r_ = el(&mut doc, deep);
    let s = el(&mut doc, deep);
    let t_ = el(&mut doc, body);
    let t = tree(
        block(
            html.to_u32(),
            r(0.0, 0.0, 400.0, 400.0),
            &St::block(),
            vec![
                block(
                    body.to_u32(),
                    r(0.0, 0.0, 400.0, 100.0),
                    &St::block(),
                    vec![],
                ),
                abs_box(s, None, 0x000004),
                abs_box(t_, None, 0x000005),
                abs_box(q, None, 0x000002),
                abs_box(p, None, 0x000001),
                abs_box(r_, None, 0x000003),
            ],
        ),
        400.0,
        400.0,
    );
    assert_eq!(rect_colors(&paint_with_doc(&t, &doc)), vec![1, 2, 3, 4, 5]);
}

/// `overflow` does not clip table rows and row groups (CSS 2.1 §11.1.1:
/// it applies to block containers); columns take no outline (§17.3).
#[test]
fn table_tracks_neither_clip_nor_outline() {
    let group = St::block()
        .display(Display::Internal(DisplayInternal::TableRowGroup))
        .overflow(Overflow::Hidden);
    let column = St::block()
        .display(Display::Internal(DisplayInternal::TableColumn))
        .outline(5.0, OutlineStyle::Line(LineStyle::Solid), RED, 0.0);
    let table = St::block().display(Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Table,
        list_item: false,
    });
    let t = page(vec![block(
        2,
        r(0.0, 0.0, 100.0, 20.0),
        &table,
        vec![
            block(3, r(0.0, 0.0, 50.0, 20.0), &column, vec![]),
            block(
                4,
                r(0.0, 0.0, 100.0, 20.0),
                &group,
                vec![block(
                    5,
                    r(0.0, 0.0, 300.0, 20.0),
                    &St::block().bg(GREEN),
                    vec![],
                )],
            ),
        ],
    )]);
    let list = build(&t);
    assert!(push_clips(&list).is_empty(), "{:#?}", outline(&list));
    assert!(
        !list
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::Border(_)))
    );
}

fn image_inputs(url: &str, w: u32, h: u32) -> Inputs {
    let mut inputs = Inputs::default();
    let key = ImageKey(9);
    let data = ImageData::new(w, h, vec![255; (w * h * 4) as usize])
        .unwrap_or_else(|| panic!("bad image"));
    inputs.images.insert(key, Arc::new(data));
    inputs.resources.by_url.insert(
        Arc::from(url),
        LoadedImage {
            key,
            width: w,
            height: h,
        },
    );
    inputs
}

/// A 1×1 image repeated over a page-sized box is drawn as a pre-repeated
/// 64×64 image on the same grid (no capped tiles, few items); `space`
/// axes keep single tiles.
#[test]
fn tiny_repeated_backgrounds_use_repeated_tiles() {
    let url = "https://example.org/dot.png";
    let layer = |rx, ry| BackgroundLayer {
        image: Some(ImageValue::Url(Arc::from(url))),
        repeat_x: rx,
        repeat_y: ry,
        ..BackgroundLayer::default()
    };
    let st = St::block().layers(vec![layer(
        BackgroundRepeatKeyword::Repeat,
        BackgroundRepeatKeyword::Repeat,
    )]);
    let t = page(vec![block(2, r(0.0, 0.0, 400.0, 300.0), &st, vec![])]);
    let list = build_with(&t, &image_inputs(url, 1, 1));
    let images: Vec<(Rect, ImageKey)> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Image { rect, image, .. } => Some((*rect, *image)),
            _ => None,
        })
        .collect();
    // ceil(400 / 64) × ceil(300 / 64) tiles of 64×64 px.
    assert_eq!(images.len(), 7 * 5);
    assert!(
        images
            .iter()
            .all(|(r, k)| r.width() == 64.0 && *k != ImageKey(9))
    );
    let composed = &list.images[&images[0].1];
    assert_eq!((composed.width, composed.height), (64, 64));
    assert!(composed.rgba.iter().all(|&b| b == 255));
    // The union of the tiles covers the box.
    let all = images.iter().fold(images[0].0, |a, (r, _)| a.union(r));
    assert!(all.min_x() <= 0.0 && all.max_x() >= 400.0 && all.max_y() >= 300.0);
    // `space` vertically: rows stay single tiles, columns are combined.
    let st = St::block().layers(vec![layer(
        BackgroundRepeatKeyword::Repeat,
        BackgroundRepeatKeyword::Space,
    )]);
    let t = page(vec![block(2, r(0.0, 0.0, 400.0, 30.0), &st, vec![])]);
    let list = build_with(&t, &image_inputs(url, 1, 1));
    assert!(list.items.iter().all(|i| match i {
        DisplayItem::Image { rect, .. } => rect.height() == 1.0 && rect.width() == 64.0,
        _ => true,
    }));
}

/// A 30×30 image sliced at 10 into a box with 10px borders: four corners
/// and four stretched edges, each an image item mapping its slice; the
/// border styles do not paint.
#[test]
fn border_image_nine_patch() {
    let url = "https://example.org/b.png";
    let st = with(St::block().border(10.0, LineStyle::Solid, RED), |s| {
        let bi = &mut Arc::make_mut(&mut s.border).border_image;
        bi.source = Some(ImageValue::Url(Arc::from(url)));
        bi.slice = [NumberOrPercentage::Number(10.0); 4];
    });
    let t = page(vec![block(2, r(0.0, 0.0, 100.0, 60.0), &st, vec![])]);
    let list = build_with(&t, &image_inputs(url, 30, 30));
    let images: Vec<(Rect, Rect)> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Image { rect, clip, .. } => Some((*rect, *clip)),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 8, "{:#?}", outline(&list));
    assert!(
        !list
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::Border(_)))
    );
    // Top-left corner: the image at its natural scale.
    assert!(images.contains(&(
        Rect::new(0.0, 0.0, 30.0, 30.0),
        Rect::new(0.0, 0.0, 10.0, 10.0)
    )));
    // Top edge stretched over 80px: the 10px middle slice scales 8×.
    assert!(
        images.contains(&(
            Rect::new(-70.0, 0.0, 240.0, 30.0),
            Rect::new(10.0, 0.0, 80.0, 10.0)
        )),
        "{images:?}"
    );
    // `fill` adds the middle; `round` tiles whole repetitions.
    let st = with(st, |s| {
        let bi = &mut Arc::make_mut(&mut s.border).border_image;
        bi.fill = true;
        bi.repeat = (BorderImageRepeat::Round, BorderImageRepeat::Stretch);
    });
    let t = page(vec![block(2, r(0.0, 0.0, 100.0, 60.0), &st, vec![])]);
    let list = build_with(&t, &image_inputs(url, 30, 30));
    let count = list
        .items
        .iter()
        .filter(|i| matches!(i, DisplayItem::Image { .. }))
        .count();
    // 4 corners + 2 × 8 round tiles on top/bottom + 2 sides + 8 middle tiles.
    assert_eq!(count, 4 + 16 + 2 + 8);
    // Not loaded: the border styles paint.
    let list = build(&t);
    assert!(
        list.items
            .iter()
            .any(|i| matches!(i, DisplayItem::Border(_)))
    );
}

/// Gradient border images have no natural size: the image is the border
/// image area (grown by the outset).
#[test]
fn border_image_gradient_with_outset() {
    let st = with(St::block().border(4.0, LineStyle::Solid, RED), |s| {
        let bi = &mut Arc::make_mut(&mut s.border).border_image;
        bi.source = Some(ImageValue::Gradient(Arc::new(Gradient::Linear {
            direction: LinearDirection::Angle(std::f32::consts::PI),
            items: vec![
                GradientItem::Stop {
                    color: ColorValue::Rgba(rgb(BLUE)),
                    position: None,
                },
                GradientItem::Stop {
                    color: ColorValue::Rgba(rgb(GREEN)),
                    position: None,
                },
            ],
            repeating: false,
        })));
        bi.slice = [NumberOrPercentage::Percent(25.0); 4];
        bi.outset = [BorderImageOutset::Px(2.0); 4];
    });
    let t = page(vec![block(2, r(10.0, 10.0, 40.0, 40.0), &st, vec![])]);
    let list = build(&t);
    let gradients: Vec<Rect> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::LinearGradient(g) => Some(g.rect),
            _ => None,
        })
        .collect();
    assert_eq!(gradients.len(), 8, "{:#?}", outline(&list));
    let area = gradients.iter().fold(gradients[0], |a, g| a.union(g));
    assert_eq!(area, Rect::new(8.0, 8.0, 44.0, 44.0));
}

/// `box-decoration-break: slice`: the pieces of an inline box split across
/// lines position background images as one unbroken box; `clone` keeps
/// each piece's own positioning area.
#[test]
fn sliced_inline_backgrounds() {
    let gradient = ImageValue::Gradient(Arc::new(Gradient::Linear {
        direction: LinearDirection::Angle(std::f32::consts::FRAC_PI_2),
        items: vec![
            GradientItem::Stop {
                color: ColorValue::Rgba(rgb(BLUE)),
                position: None,
            },
            GradientItem::Stop {
                color: ColorValue::Rgba(rgb(GREEN)),
                position: None,
            },
        ],
        repeating: false,
    }));
    let starts = |bdb: BoxDecorationBreak| {
        let st = boxm(
            St::inline().layers(vec![BackgroundLayer {
                image: Some(gradient.clone()),
                ..BackgroundLayer::default()
            }]),
            |b| b.box_decoration_break = bdb,
        );
        let t = page(vec![
            line(
                r(0.0, 0.0, 400.0, 20.0),
                16.0,
                vec![inline(2, r(300.0, 0.0, 100.0, 20.0), &st, vec![])],
            ),
            line(
                r(0.0, 20.0, 400.0, 20.0),
                16.0,
                vec![inline(2, r(0.0, 0.0, 50.0, 20.0), &st, vec![])],
            ),
        ]);
        let list = build(&t);
        list.items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::LinearGradient(g) => Some((g.start.x, g.end.x)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        starts(BoxDecorationBreak::Slice),
        vec![(300.0, 450.0), (-100.0, 50.0)]
    );
    assert_eq!(
        starts(BoxDecorationBreak::Clone),
        vec![(300.0, 400.0), (0.0, 50.0)]
    );
}

/// `text-underline-offset` moves the underline from the alphabetic
/// baseline; `text-underline-position: under` measures from the
/// text-under edge.
#[test]
fn underline_offset_and_position() {
    let underline = |f: &dyn Fn(&mut ferrite_css::computed::InheritedGroup)| {
        let st = with(
            St::inline().font_size(20.0).decoration(
                TextDecorationLine::UNDERLINE,
                TextDecorationStyle::Solid,
                BLUE,
            ),
            |s| {
                Arc::make_mut(&mut s.text_reset).text_decoration_thickness =
                    Some(LengthPercentage::Px(2.0));
                f(Arc::make_mut(&mut s.inherited));
            },
        );
        let t = page(vec![line(
            r(0.0, 0.0, 400.0, 20.0),
            16.0,
            vec![inline(
                2,
                r(0.0, 0.0, 40.0, 20.0),
                &st,
                vec![text(3, 0.0, 0.0, "XX", 20.0, &st)],
            )],
        )]);
        let list = build(&t);
        list.items
            .iter()
            .find_map(|i| match i {
                DisplayItem::Rect { rect, color, .. } if *color == rgb(BLUE) => Some(rect.y()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no underline in {:#?}", outline(&list)))
    };
    let baseline = 16.0;
    assert_eq!(
        underline(&|i| i.text_underline_offset = Some(LengthPercentage::Px(3.0))),
        baseline + 3.0
    );
    assert_eq!(
        underline(&|i| i.text_underline_offset = Some(LengthPercentage::Percent(-10.0))),
        baseline - 2.0
    );
    // Ahem descent is 0.2em: the under edge is 4px below the baseline.
    assert_eq!(
        underline(&|i| i.text_underline_position.under = true),
        baseline + 4.0
    );
}

/// CSS Flexbox 1 §5.4 / Grid 2 §9: `z-index` on a non-positioned flex or
/// grid item creates a stacking context ordered by it (the parent
/// fragment's display decides).
#[test]
fn z_index_on_flex_and_grid_items() {
    for inside in [DisplayInside::Flex, DisplayInside::Grid] {
        let container = St::block().display(Display::Normal {
            outside: DisplayOutside::Block,
            inside,
            list_item: false,
        });
        let t = page(vec![block(
            2,
            r(0.0, 0.0, 200.0, 100.0),
            &container,
            vec![
                block(
                    3,
                    r(0.0, 0.0, 100.0, 100.0),
                    &St::block().bg(RED).z(2),
                    vec![],
                ),
                block(
                    4,
                    r(50.0, 0.0, 100.0, 100.0),
                    &St::block().bg(GREEN).z(1),
                    vec![],
                ),
                block(
                    5,
                    r(100.0, 0.0, 100.0, 100.0),
                    &St::block().bg(BLUE).z(-1),
                    vec![],
                ),
            ],
        )]);
        assert_eq!(
            rect_colors(&build(&t)),
            vec![BLUE, GREEN, RED],
            "{inside:?}"
        );
        // In a block container, `z-index` on static boxes does nothing.
        let t = page(vec![block(
            2,
            r(0.0, 0.0, 200.0, 100.0),
            &St::block(),
            vec![
                block(
                    3,
                    r(0.0, 0.0, 100.0, 100.0),
                    &St::block().bg(RED).z(2),
                    vec![],
                ),
                block(
                    4,
                    r(50.0, 0.0, 100.0, 100.0),
                    &St::block().bg(GREEN).z(1),
                    vec![],
                ),
            ],
        )]);
        assert_eq!(rect_colors(&build(&t)), vec![RED, GREEN]);
    }
}

/// `background-clip: text` (CSS Backgrounds 4 §2.1): the background color
/// (clipped like the bottom-most layer, §2.10) is painted inside a text
/// clip holding the glyphs of the box's in-flow text at their absolute
/// positions, within the border box. The text of an absolutely positioned
/// descendant is not part of it, and a box without text paints no
/// background at all.
#[test]
fn background_clip_text_wraps_the_background_in_a_text_clip() {
    let clip_text = St::block().bg(RED).layers(vec![BackgroundLayer {
        clip: BoxArea::Text,
        ..Default::default()
    }]);
    let abs = St::block().position(Position::Absolute);
    let t = page(vec![
        block(
            2,
            r(10.0, 20.0, 200.0, 50.0),
            &clip_text,
            vec![
                line(
                    r(0.0, 0.0, 200.0, 20.0),
                    16.0,
                    vec![text(3, 5.0, 0.0, "ab", 20.0, &St::inline())],
                ),
                block(
                    4,
                    r(0.0, 20.0, 100.0, 20.0),
                    &abs,
                    vec![line(
                        r(0.0, 0.0, 100.0, 20.0),
                        16.0,
                        vec![text(5, 0.0, 0.0, "zzz", 20.0, &St::inline())],
                    )],
                ),
            ],
        ),
        block(6, r(10.0, 100.0, 200.0, 50.0), &clip_text, vec![]),
    ]);
    let list = build(&t);
    let clips: Vec<usize> = (0..list.items.len())
        .filter(|&i| matches!(list.items[i], DisplayItem::PushTextClip { .. }))
        .collect();
    assert_eq!(clips.len(), 1, "{:#?}", outline(&list));
    let i = clips[0];
    let DisplayItem::PushTextClip { runs, bounds } = &list.items[i] else {
        unreachable!()
    };
    let glyphs: Vec<(f32, f32)> = runs
        .iter()
        .flat_map(|r| r.glyphs.iter().map(|g| (g.origin.x, g.origin.y)))
        .collect();
    assert_eq!(glyphs, vec![(15.0, 36.0), (35.0, 36.0)]);
    let border_box = r(10.0, 20.0, 200.0, 50.0);
    let ink = r(15.0, 20.0, 40.0, 20.0);
    assert!(
        border_box.intersection(bounds) == Some(*bounds) && bounds.intersection(&ink) == Some(ink),
        "{bounds:?}"
    );
    assert!(is_color(&list.items[i + 1], RED), "{:#?}", outline(&list));
    assert!(matches!(list.items[i + 2], DisplayItem::PopClip));
    // The text-less box paints no background.
    assert_eq!(
        list.items.iter().filter(|it| is_color(it, RED)).count(),
        1,
        "{:#?}",
        outline(&list)
    );
}
