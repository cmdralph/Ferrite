//! Incremental relayout (ARCHITECTURE.md §6.3–6.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_dom::NodeFlags;

fn doc_html(n: usize) -> String {
    let mut s = String::from("<body>");
    for i in 0..n {
        s.push_str(&format!(
            "<div class=row id=r{i}><p>para {i} text here</p><span>s{i}</span></div>"
        ));
    }
    s.push_str("</body>");
    s
}

#[test]
fn clean_relayout_reuses_everything() {
    let mut l = layout(&doc_html(50), &[]);
    assert!(l.stats.boxes_built > 0);
    let st = l.relayout();
    assert_eq!(st.boxes_built, 0);
    assert_eq!(st.boxes_laid_out, 0, "{st:?}");
    assert_eq!(st.boxes_reused, 1, "{st:?}");
}

#[test]
fn text_change_relayouts_only_its_path() {
    let mut l = layout(&doc_html(100), &[]);
    let p = l.doc.first_child(l.id("r50")).unwrap();
    let text = l.doc.first_child(p).unwrap();
    let long = "changed text that is a lot longer than before ".repeat(30);
    l.doc.set_character_data(text, long.clone());
    let st = l.relayout();
    assert!(st.boxes_built < 10, "{st:?}");
    assert!(st.boxes_laid_out < 20, "{st:?}");
    assert!(st.boxes_reused > 0, "{st:?}");
    let full = layout(&doc_html(100).replace("para 50 text here", &long), &[]);
    assert_eq!(l.rect("r99"), full.rect("r99"));
    assert_eq!(l.rect("r50"), full.rect("r50"));
    assert!(l.rect("r50").height() > 20.0);
}

#[test]
fn viewport_resize_reuses_box_tree() {
    let mut l = layout(&doc_html(20), &[]);
    l.viewport = GSize::new(300.0, 600.0);
    let st = l.relayout();
    assert_eq!(st.boxes_built, 0);
    assert!(st.boxes_laid_out > 0);
    assert_eq!(l.rect("r3").width(), 300.0);
    let full = layout_with(
        &doc_html(20),
        &[],
        GSize::new(300.0, 600.0),
        Default::default(),
    );
    assert_eq!(l.rect("r19"), full.rect("r19"));
}

#[test]
fn dom_insertion_rebuilds_the_parent_only() {
    let mut l = layout(&doc_html(30), &[]);
    let body = l.doc.body().unwrap();
    let div = l.doc.create_html_element("div", &[("id", "new")]);
    l.doc.append_text(div, "inserted").unwrap();
    let r10 = l.id("r10");
    l.doc.insert_before(body, div, Some(r10)).unwrap();
    // Style the new nodes (the stylist would do this); unchanged elements
    // keep their style Arcs in a real restyle, so copy the old ones over.
    let fresh = style(&l.doc, &[]);
    let all: Vec<_> = l.doc.descendants(l.doc.root()).collect();
    for n in all {
        if l.styles.get(n).is_none()
            && let Some(s) = fresh.get(n)
        {
            l.styles.set(n, s.clone());
        }
    }
    let st = l.relayout();
    assert!(st.boxes_built > 0 && st.boxes_built < 20, "{st:?}");
    assert_eq!(l.rect("new").y(), l.rect("r9").max_y());
    assert_eq!(l.rect("r10").y(), l.rect("new").max_y());
    assert!(
        !l.doc
            .node(body)
            .flags
            .intersects(NodeFlags::CHILDREN_DIRTY | NodeFlags::DESCENDANT_LAYOUT_DIRTY)
    );
}

#[test]
fn style_change_updates_fragment_styles() {
    let mut l = layout(&doc_html(10), &[]);
    let n = l.id("r4");
    let mut s = (**l.styles.get(n).unwrap()).clone();
    height(&mut s, 77.0);
    l.styles.set(n, Arc::new(s));
    l.doc.mark_dirty(n, NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.rect("r4").height(), 77.0);
    let (f, _) = l.frag("r4");
    assert!(Arc::ptr_eq(&f.style, l.styles.get(n).unwrap()));
}

/// A copy of `s` that shares no `Arc` with it (as a full restyle produces).
fn fresh_copy(s: &ferrite_css::ComputedStyle) -> Arc<ferrite_css::ComputedStyle> {
    let mut c = s.clone();
    c.font = Arc::new((*s.font).clone());
    c.inherited = Arc::new((*s.inherited).clone());
    c.custom = Arc::new((*s.custom).clone());
    c.box_ = Arc::new((*s.box_).clone());
    c.spacing = Arc::new((*s.spacing).clone());
    c.border = Arc::new((*s.border).clone());
    c.background = Arc::new((*s.background).clone());
    c.text_reset = Arc::new((*s.text_reset).clone());
    c.flex_grid = Arc::new((*s.flex_grid).clone());
    c.content = Arc::new((*s.content).clone());
    Arc::new(c)
}

/// A full restyle (after a viewport change, say) recomputes every style:
/// new `Arc`s with the same values must not rebuild the box tree or lay
/// anything out again; a real change among them still does.
#[test]
fn restyle_with_equal_values_reuses_boxes_and_fragments() {
    let mut l = layout(
        &doc_html(40),
        &[rule("p", |s| margin(s, 5.0, 0.0, 5.0, 0.0))],
    );
    let before = l.rect("r30");
    let all: Vec<_> = l.doc.descendants(l.doc.root()).collect();
    for &n in &all {
        if let Some(s) = l.styles.get(n).cloned() {
            l.styles.set(n, fresh_copy(&s));
        }
    }
    let st = l.relayout();
    assert_eq!(st.boxes_built, 0, "{st:?}");
    assert_eq!(st.boxes_laid_out, 0, "{st:?}");
    assert_eq!(l.rect("r30"), before);
    // Again, with one real change among the fresh styles.
    for &n in &all {
        if let Some(s) = l.styles.get(n).cloned() {
            l.styles.set(n, fresh_copy(&s));
        }
    }
    let r7 = l.id("r7");
    let old_h = l.rect("r7").height();
    let mut s = (**l.styles.get(r7).unwrap()).clone();
    height(&mut s, 90.0);
    l.styles.set(r7, Arc::new(s));
    let st = l.relayout();
    assert!(st.boxes_built > 0 && st.boxes_built < 10, "{st:?}");
    assert_eq!(l.rect("r7").height(), 90.0);
    assert_eq!(l.rect("r30").y(), before.y() + 90.0 - old_h);
    let (f, _) = l.frag("r7");
    assert!(Arc::ptr_eq(&f.style, l.styles.get(r7).unwrap()));
}

/// Elements the stylist marked dirty, or whose `::before`/`::after` boxes
/// changed values, are rebuilt when their style `Arc` changes even if the
/// element's own values did not; pseudo boxes with equal values stay.
#[test]
fn restyle_marks_and_pseudo_styles() {
    use ferrite_css::PseudoElement;
    let before = |s: &mut ferrite_css::ComputedStyle| {
        Arc::make_mut(&mut s.content).content =
            ferrite_css::values::Content::Items(vec![ferrite_css::values::ContentItem::String(
                Arc::from("b"),
            )]);
    };
    let mut l = layout(
        "<body><div id=a>x</div><div id=b>y</div><div id=c>z</div><div id=d>w</div></body>",
        &[
            pseudo_rule("#b", PseudoElement::Before, before),
            pseudo_rule("#d", PseudoElement::Before, before),
        ],
    );
    let (a, b, c, d) = (l.id("a"), l.id("b"), l.id("c"), l.id("d"));
    for n in [a, b, c, d] {
        let s = l.styles.get(n).cloned().unwrap();
        l.styles.set(n, fresh_copy(&s));
    }
    // #b's ::before changes color; #d's gets an equal copy.
    let pb = l.styles.pseudo(b, PseudoElement::Before).cloned().unwrap();
    let mut pb2 = (*pb).clone();
    Arc::make_mut(&mut pb2.inherited).color = ferrite_gfx::Color::new(1.0, 0.0, 0.0, 1.0);
    l.styles.set_pseudo(b, PseudoElement::Before, Arc::new(pb2));
    let pd = l.styles.pseudo(d, PseudoElement::Before).cloned().unwrap();
    l.styles
        .set_pseudo(d, PseudoElement::Before, fresh_copy(&pd));
    l.doc.mark_dirty(c, NodeFlags::PAINT_DIRTY);
    let st = l.relayout();
    let frag_style = |l: &Laid, id: &str| l.frag(id).0.style.clone();
    // `a` and `d` kept their fragments (with old, equal styles); `b` and
    // `c` were rebuilt with their new styles.
    assert!(!Arc::ptr_eq(&frag_style(&l, "a"), l.styles.get(a).unwrap()));
    assert!(!Arc::ptr_eq(&frag_style(&l, "d"), l.styles.get(d).unwrap()));
    assert!(Arc::ptr_eq(&frag_style(&l, "b"), l.styles.get(b).unwrap()));
    assert!(Arc::ptr_eq(&frag_style(&l, "c"), l.styles.get(c).unwrap()));
    assert!(st.boxes_built > 0 && st.boxes_built < 10, "{st:?}");
}

/// A paint-only style change deep inside a block whose parent is rebuilt
/// (it sets no ancestor bits): the block's old subtree must not be reused
/// with the stale style in it.
#[test]
fn paint_change_inside_a_reused_block_is_not_lost() {
    let mut l = layout(
        "<body><div id=o><div id=a><p id=t>text</p></div></div></body>",
        &[],
    );
    let o = l.id("o");
    let t = l.id("t");
    // A DOM insertion into #o rebuilds its children...
    let div = l.doc.create_html_element("div", &[("id", "new")]);
    l.doc.append_text(div, "new").unwrap();
    l.doc.append_child(o, div).unwrap();
    let fresh = style(&l.doc, &[]);
    l.styles.set(div, fresh.get(div).unwrap().clone());
    // ...while #t's color changes (paint only).
    let mut s = (**l.styles.get(t).unwrap()).clone();
    Arc::make_mut(&mut s.inherited).color = ferrite_gfx::Color::new(1.0, 0.0, 0.0, 1.0);
    l.styles.set(t, Arc::new(s));
    l.doc.mark_dirty(t, NodeFlags::PAINT_DIRTY);
    l.relayout();
    let (f, _) = l.frag("t");
    assert!(Arc::ptr_eq(&f.style, l.styles.get(t).unwrap()));
    assert_eq!(l.rect("new").y(), l.rect("a").max_y());
}

/// List items keep their boxes (outside marker included) when a full
/// restyle gives them and their `::marker` new styles with equal values.
#[test]
fn restyle_keeps_list_items_with_equal_marker_styles() {
    use ferrite_css::PseudoElement;
    let mut l = layout(
        "<body><ul><li id=a>a</li><li id=b>b</li><li id=c>c</li></ul></body>",
        &[pseudo_rule("li", PseudoElement::Marker, |s| {
            Arc::make_mut(&mut s.inherited).color = ferrite_gfx::Color::new(0.0, 0.0, 1.0, 1.0);
        })],
    );
    let ids = [l.id("a"), l.id("b"), l.id("c")];
    let all: Vec<_> = l.doc.descendants(l.doc.root()).collect();
    for &n in &all {
        if let Some(s) = l.styles.get(n).cloned() {
            l.styles.set(n, fresh_copy(&s));
        }
    }
    for n in ids {
        let m = l.styles.pseudo(n, PseudoElement::Marker).cloned().unwrap();
        l.styles
            .set_pseudo(n, PseudoElement::Marker, fresh_copy(&m));
    }
    let st = l.relayout();
    assert_eq!(st.boxes_built, 0, "{st:?}");
    assert_eq!(st.boxes_laid_out, 0, "{st:?}");
    // A marker color change rebuilds that item.
    let m = l
        .styles
        .pseudo(ids[1], PseudoElement::Marker)
        .cloned()
        .unwrap();
    let mut m2 = (*m).clone();
    Arc::make_mut(&mut m2.inherited).color = ferrite_gfx::Color::new(1.0, 0.0, 0.0, 1.0);
    l.styles
        .set_pseudo(ids[1], PseudoElement::Marker, Arc::new(m2));
    let s = l.styles.get(ids[1]).cloned().unwrap();
    l.styles.set(ids[1], fresh_copy(&s));
    let st = l.relayout();
    assert!(st.boxes_built > 0, "{st:?}");
}

/// A pseudo-element's style changes while the element's own style `Arc`
/// stays (the stylist marks the element `LAYOUT_DIRTY` only): the pseudo
/// box must take the new values (CSS Pseudo 4 §3).
#[test]
fn pseudo_style_change_with_the_same_element_style_is_not_lost() {
    use ferrite_css::PseudoElement;
    let mut l = layout(
        "<body><div id=a>x</div><div id=b>y</div></body>",
        &[pseudo_rule("#a", PseudoElement::Before, |s| {
            Arc::make_mut(&mut s.content).content = ferrite_css::values::Content::Items(vec![
                ferrite_css::values::ContentItem::String(Arc::from("b")),
            ]);
            b(s).display = ferrite_css::values::Display::BLOCK;
            height(s, 10.0);
        })],
    );
    let a = l.id("a");
    assert_eq!(l.rect("b").y(), l.rect("a").max_y());
    let before = l.rect("a").height();
    let p = l.styles.pseudo(a, PseudoElement::Before).cloned().unwrap();
    let mut p2 = (*p).clone();
    height(&mut p2, 30.0);
    l.styles.set_pseudo(a, PseudoElement::Before, Arc::new(p2));
    l.doc.mark_dirty(a, NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.rect("a").height(), before + 20.0);
    assert_eq!(l.rect("b").y(), l.rect("a").max_y());
}

/// A reused block that resolved the margins before it (a leaf with a
/// height) must tell its ancestors where they start, as a fresh layout
/// does (WPT css/css-grid/grid-lanes/…/row-auto-repeat-auto-008).
#[test]
fn a_reused_leaf_resolves_the_position_of_its_ancestors() {
    let html = "<body><p id=before>x</p>\
                <div id=t><div id=g><div id=c></div></div></div><p id=after>y</p></body>";
    let rules = |h: f32| {
        [
            rule("p", |s| margin(s, 10.0, 0.0, 10.0, 0.0)),
            rule("#t", move |s| height(s, h)),
            rule("#c", |s| height(s, 50.0)),
        ]
    };
    let mut l = layout(html, &rules(0.0));
    let t = l.id("t");
    let mut s = (**l.styles.get(t).unwrap()).clone();
    height(&mut s, 100.0);
    l.styles.set(t, Arc::new(s));
    l.doc.mark_dirty(t, NodeFlags::LAYOUT_DIRTY);
    let st = l.relayout();
    assert!(st.boxes_reused > 0, "{st:?}");
    let fresh = layout(html, &rules(100.0));
    for id in ["t", "g", "c", "after"] {
        assert_eq!(l.rect(id), fresh.rect(id), "#{id}");
    }
    assert_eq!(l.rect("g").height(), 50.0);
}

const FIRST_LINE_HTML: &str =
    "<body><div id=d><p id=p>aa bb cc dd</p></div><div id=e><p id=q>aa bb cc dd</p></div></body>";

fn big_first_line(l: &Laid, n: ferrite_dom::NodeId) -> Arc<ferrite_css::ComputedStyle> {
    let mut ps = ferrite_css::ComputedStyle::inherit_from(l.styles.get(n).unwrap());
    ps.pseudo = Some(ferrite_css::PseudoElement::FirstLine);
    font(&mut ps).size = 20.0;
    Arc::new(ps)
}

#[test]
fn a_first_line_style_that_appears_reaches_the_reused_first_block_child() {
    // CSS Pseudo 4 §3.1: the ::first-line of #d applies to the first
    // formatted line of its first in-flow block child #p. The stylist marks
    // only #d; #p is clean and keeps its box, but not its cached lines.
    let rules = [rule("div", |s| width(s, 100.0))];
    let mut l = layout(FIRST_LINE_HTML, &rules);
    assert_eq!(l.lines("p")[0].height(), 10.0);
    let d = l.id("d");
    let ps = big_first_line(&l, d);
    l.styles
        .set_pseudo(d, ferrite_css::PseudoElement::FirstLine, ps);
    l.doc
        .mark_dirty(d, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.lines("p")[0].height(), 20.0);
    assert_eq!(l.lines("p")[1].height(), 10.0);
    // Another block's first line is unaffected.
    assert_eq!(l.lines("q")[0].height(), 10.0);
    let full = layout(
        FIRST_LINE_HTML,
        &[
            rule("div", |s| width(s, 100.0)),
            pseudo_rule("#d", ferrite_css::PseudoElement::FirstLine, |s| {
                font(s).size = 20.0
            }),
        ],
    );
    assert_eq!(l.rect("p"), full.rect("p"));
    assert_eq!(l.rect("e"), full.rect("e"));
}

#[test]
fn a_first_line_style_that_goes_leaves_no_stale_first_line_in_the_reused_child() {
    let rules = [
        rule("div", |s| width(s, 100.0)),
        pseudo_rule("#d", ferrite_css::PseudoElement::FirstLine, |s| {
            font(s).size = 20.0
        }),
    ];
    let mut l = layout(FIRST_LINE_HTML, &rules);
    assert_eq!(l.lines("p")[0].height(), 20.0);
    let d = l.id("d");
    l.styles
        .remove_pseudo(d, ferrite_css::PseudoElement::FirstLine);
    l.doc
        .mark_dirty(d, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.lines("p")[0].height(), 10.0);
    let full = layout(FIRST_LINE_HTML, &[rule("div", |s| width(s, 100.0))]);
    assert_eq!(l.rect("p"), full.rect("p"));
}

#[test]
fn a_block_that_stops_being_the_first_child_loses_the_first_line_style() {
    // A new first child makes #p the second: the ::first-line of #d is no
    // longer in it.
    let rules = [
        rule("div", |s| width(s, 100.0)),
        pseudo_rule("#d", ferrite_css::PseudoElement::FirstLine, |s| {
            font(s).size = 20.0
        }),
    ];
    let mut l = layout(FIRST_LINE_HTML, &rules);
    assert_eq!(l.lines("p")[0].height(), 20.0);
    let d = l.id("d");
    let p = l.id("p");
    let new = l.doc.create_html_element("p", &[("id", "n")]);
    l.doc.append_text(new, "x").unwrap();
    l.doc.insert_before(d, new, Some(p)).unwrap();
    let fresh = style(&l.doc, &rules);
    let all: Vec<_> = l.doc.descendants(l.doc.root()).collect();
    for n in all {
        if l.styles.get(n).is_none()
            && let Some(s) = fresh.get(n)
        {
            l.styles.set(n, s.clone());
        }
    }
    l.relayout();
    assert_eq!(l.lines("n")[0].height(), 20.0);
    assert_eq!(l.lines("p")[0].height(), 10.0);
}

#[test]
fn a_first_letter_style_that_goes_leaves_no_stale_letter_in_the_reused_child() {
    let rules = [
        rule("div", |s| width(s, 100.0)),
        pseudo_rule("#d", ferrite_css::PseudoElement::FirstLetter, |s| {
            font(s).size = 20.0
        }),
    ];
    let mut l = layout(FIRST_LINE_HTML, &rules);
    assert_eq!(l.lines("p")[0].height(), 20.0);
    let d = l.id("d");
    l.styles
        .remove_pseudo(d, ferrite_css::PseudoElement::FirstLetter);
    l.doc
        .mark_dirty(d, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
    l.relayout();
    assert_eq!(l.lines("p")[0].height(), 10.0);
}
