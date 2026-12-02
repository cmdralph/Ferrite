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
