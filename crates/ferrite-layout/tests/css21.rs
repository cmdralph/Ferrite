//! CSS 2.1 conformance regressions (block formatting, floats, clearance,
//! positioning), styled through the real cascade (`ferrite-css`) and laid
//! out with the Ahem test font, so geometry is exact.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Rect, Size};
use ferrite_layout::fragment::{BoxFragment, Fragment};
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};

struct Page {
    doc: Document,
    tree: LayoutTree,
}

/// Parse `html`, style it with its `<style>` elements over the UA sheet
/// and lay it out in an 800×600 viewport.
fn page(html: &str) -> Page {
    page_with_images(html, &[])
}

/// [`page`] where the `<img>` elements with the given ids have loaded
/// images of the given natural sizes.
fn page_with_images(html: &str, imgs: &[(&str, u32, u32)]) -> Page {
    let mut doc = ferrite_html::parse_document(html, &Default::default());
    let mut images = ImageResources::default();
    for (i, &(id, w, h)) in imgs.iter().enumerate() {
        let n = doc.get_element_by_id(doc.root(), id).unwrap();
        images.by_node.insert(
            n,
            ferrite_layout::LoadedImage {
                key: ferrite_gfx::ImageKey(i as u64 + 1),
                width: w,
                height: h,
            },
        );
    }
    let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
    let sheets: Vec<Arc<Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &ferrite_dom::atoms::STYLE))
        .map(|n| {
            Arc::new(Stylesheet::parse(
                &doc.text_content(n),
                None,
                Origin::Author,
                quirks,
            ))
        })
        .collect();
    let viewport = Size::new(800.0, 600.0);
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(sheets);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let mut tree = LayoutTree::new();
    let ctx = LayoutContext {
        styles: &styles,
        text: &AhemFont,
        images: &images,
        viewport,
    };
    tree.layout(&mut doc, &ctx);
    Page { doc, tree }
}

impl Page {
    fn id(&self, id: &str) -> NodeId {
        self.doc
            .get_element_by_id(self.doc.root(), id)
            .unwrap_or_else(|| panic!("no element #{id}"))
    }

    /// Page-coordinate border box of the first box of `#id`.
    fn rect(&self, id: &str) -> Rect {
        *self
            .tree
            .border_boxes(self.id(id))
            .first()
            .unwrap_or_else(|| panic!("no box for #{id}"))
    }

    /// The fragment of `#id` and its parent fragment's node.
    fn parent_of(&self, id: &str) -> Option<NodeId> {
        fn walk(f: &BoxFragment, target: NodeId, parent: Option<NodeId>) -> Option<Option<NodeId>> {
            if f.node == Some(target) {
                return Some(parent);
            }
            for c in &f.children {
                let found = match c {
                    Fragment::Box(b) => walk(b, target, f.node),
                    Fragment::Line(l) => l.children.iter().find_map(|c| match c {
                        Fragment::Box(b) => walk(b, target, f.node),
                        _ => None,
                    }),
                    Fragment::Text(_) => None,
                };
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        let root = self.tree.fragments().root.clone()?;
        walk(&root, self.id(id), None).flatten()
    }
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

/// Debugging aid: `FERRITE_DUMP=file.html cargo test -p ferrite-layout
/// --test css21 dump -- --ignored --nocapture` prints the fragment tree
/// (page coordinates) of a document styled like the reftests (`wpt show`
/// writes preprocessed XHTML tests as `test.preprocessed.html`).
#[test]
#[ignore = "debugging aid; needs FERRITE_DUMP"]
fn dump() {
    let Ok(path) = std::env::var("FERRITE_DUMP") else {
        return;
    };
    let html = std::fs::read_to_string(path).unwrap();
    let p = page(&html);
    fn walk(f: &Fragment, o: ferrite_gfx::Point, depth: usize, doc: &Document) {
        let pad = "  ".repeat(depth);
        match f {
            Fragment::Box(b) => {
                let r = b.border_box.translate(o.x, o.y);
                let name = b
                    .node
                    .and_then(|n| doc.element(n).map(|e| e.local_name().to_string()))
                    .unwrap_or_else(|| "anon".into());
                let id = b
                    .node
                    .and_then(|n| doc.element(n))
                    .and_then(|e| e.get_attr(&ferrite_dom::atoms::ID).map(str::to_owned))
                    .map(|i| format!("#{i}"))
                    .unwrap_or_default();
                println!(
                    "{pad}{name}{id} {:?} {:?} ({}, {}) {}x{}",
                    b.kind,
                    b.style.position(),
                    r.x(),
                    r.y(),
                    r.width(),
                    r.height()
                );
                for c in &b.children {
                    walk(c, r.origin, depth + 1, doc);
                }
            }
            Fragment::Line(l) => {
                let r = l.rect.translate(o.x, o.y);
                println!(
                    "{pad}line ({}, {}) {}x{}",
                    r.x(),
                    r.y(),
                    r.width(),
                    r.height()
                );
                for c in &l.children {
                    walk(c, r.origin, depth + 1, doc);
                }
            }
            Fragment::Text(t) => {
                let r = t.rect.translate(o.x, o.y);
                println!(
                    "{pad}text {:?} ({}, {}) {}x{}",
                    t.text,
                    r.x(),
                    r.y(),
                    r.width(),
                    r.height()
                );
            }
        }
    }
    if let Some(root) = p.tree.fragments().root.clone() {
        walk(&Fragment::Box(root), ferrite_gfx::Point::ZERO, 0, &p.doc);
    }
}

// ---------------------------------------------------------------------
// Absolute positioning (CSS 2.1 §10.3.7, §10.6.4)
// ---------------------------------------------------------------------

#[test]
fn abspos_static_position_in_rtl_container_is_the_right_edge() {
    // §10.3.7: with `left`/`right` auto in a right-to-left static-position
    // containing block, `right` is set to the static position.
    let p = page(
        "<style>body{margin:0} #c{position:relative;direction:rtl;width:200px;height:100px}
         #a{position:absolute;width:30px;height:10px}
         #b{position:absolute;font:10px/1 Ahem}</style>
         <div id=c><div id=a></div><div id=b>XX</div></div>",
    );
    assert_eq!(p.rect("a"), r(170.0, 0.0, 30.0, 10.0));
    // Shrink-to-fit width, right-aligned.
    assert_eq!(p.rect("b"), r(180.0, 0.0, 20.0, 10.0));
}

#[test]
fn abspos_overconstrained_uses_containing_block_direction() {
    let p = page(
        "<style>body{margin:0} #c{position:relative;direction:rtl;width:200px;height:100px}
         #a{position:absolute;left:10px;right:10px;width:50px;height:10px;direction:ltr}</style>
         <div id=c><div id=a></div></div>",
    );
    // The containing block is rtl: `left` is ignored.
    assert_eq!(p.rect("a").x(), 140.0);
}

#[test]
fn abspos_max_width_reapplies_the_rules() {
    // §10.4: `right` is set and `width` auto (rule 1): a max-width clamp
    // re-solves `left` so the right edge stays put.
    let p = page(
        "<style>body{margin:0} #c{position:relative;width:200px;height:100px}
         #a{position:absolute;right:20px;left:0;max-width:50px;height:10px}
         #b{position:absolute;right:20px;max-width:50px;font:10px/1 Ahem}</style>
         <div id=c><div id=a></div><div id=b>XXXXXXXXXX</div></div>",
    );
    // left + width + right over-constrained after the clamp: right ignored.
    assert_eq!(p.rect("a"), r(0.0, 0.0, 50.0, 10.0));
    assert_eq!(p.rect("b").x(), 130.0);
    assert_eq!(p.rect("b").width(), 50.0);
}

#[test]
fn abspos_vertical_auto_margins_center() {
    let p = page(
        "<style>body{margin:0} #c{position:relative;width:200px;height:100px}
         #a{position:absolute;top:0;bottom:0;height:40px;margin:auto 0;width:10px}</style>
         <div id=c><div id=a></div></div>",
    );
    assert_eq!(p.rect("a"), r(0.0, 30.0, 10.0, 40.0));
}

#[test]
fn fixed_inside_abspos_uses_the_viewport() {
    let p = page(
        "<style>body{margin:0} #a{position:absolute;left:100px;top:100px;width:50px;height:50px}
         #f{position:fixed;right:0;bottom:0;width:10px;height:10px}</style>
         <div id=a><div id=f></div></div>",
    );
    assert_eq!(p.rect("f"), r(790.0, 590.0, 10.0, 10.0));
}

#[test]
fn fixed_inside_transformed_ancestor_uses_it() {
    let p = page(
        "<style>body{margin:0} #t{transform:translate(0,0);margin-left:100px;width:50px;height:50px}
         #f{position:fixed;left:0;top:0;width:10px;height:10px}</style>
         <div id=t><div id=f></div></div>",
    );
    assert_eq!(p.rect("f"), r(100.0, 0.0, 10.0, 10.0));
}

#[test]
fn abspos_in_relpos_inline_uses_the_inline_as_containing_block() {
    // CSS 2.1 §10.1 item 4: the containing block is formed by the inline's
    // padding boxes.
    let p = page(
        "<style>body{margin:0;font:10px/1 Ahem} #s{position:relative;padding:5px}
         #a{position:absolute;left:0;top:0;width:3px;height:3px}
         #b{position:absolute;right:0;bottom:0;width:3px;height:3px}</style>
         <div>XX<span id=s>XXX<span id=a></span><span id=b></span></span></div>",
    );
    let s = p.rect("s");
    assert_eq!(s, r(20.0, -5.0, 40.0, 20.0));
    assert_eq!(p.rect("a"), r(20.0, -5.0, 3.0, 3.0));
    assert_eq!(p.rect("b"), r(57.0, 12.0, 3.0, 3.0));
    // The abspos boxes are children of the inline's fragment.
    assert_eq!(p.parent_of("a"), Some(p.id("s")));
}

#[test]
fn abspos_static_position_moves_with_relpos_inline() {
    let p = page(
        "<style>body{margin:0;font:10px/1 Ahem} #c{position:relative;margin-left:100px}
         #s{position:relative;left:-100px}
         #a{position:absolute;width:10px;height:10px;display:inline-block}</style>
         <div id=c><span id=s><span id=a></span></span></div>",
    );
    assert_eq!(p.rect("a").x(), 0.0);
}

#[test]
fn abspos_static_position_before_parent_resolves_is_its_top() {
    // WPT margin-padding-clear/margin-bottom-103: the margins around the
    // empty box resolve to 0 later, so the abspos box's static position is
    // the parent's top, not the tentative position after the pending
    // 16px margin.
    let p = page(
        "<style>body{margin:0} div{position:relative;width:192px} p{margin:0 0 16px;height:10px}
         #a{position:absolute;height:3px} #b{margin-bottom:50%} #c{margin-top:-96px;height:3px}</style>
         <p></p><div id=w><div id=a></div><div id=b></div><div id=c></div></div>",
    );
    assert_eq!(p.rect("w").y(), 10.0);
    assert_eq!(p.rect("a").y(), 10.0);
    assert_eq!(p.rect("c").y(), 10.0);
}

#[test]
fn positioned_boxes_stay_in_tree_order() {
    // An abspos box that is a direct child comes before one nested in a
    // later sibling (paint order of `z-index: auto` follows tree order).
    let p = page(
        "<style>body{margin:0} #c{position:relative} .a{position:absolute;width:5px;height:5px}</style>
         <div id=c><div id=x class=a></div><div><div id=y class=a></div></div></div>",
    );
    let root = p.tree.fragments().root.clone().unwrap();
    let mut order = Vec::new();
    fn walk(f: &BoxFragment, out: &mut Vec<NodeId>) {
        if let Some(n) = f.node {
            out.push(n);
        }
        for c in &f.children {
            if let Fragment::Box(b) = c {
                walk(b, out);
            }
        }
    }
    walk(&root, &mut order);
    let ix = order.iter().position(|&n| n == p.id("x")).unwrap();
    let iy = order.iter().position(|&n| n == p.id("y")).unwrap();
    assert!(ix < iy, "x must precede y in the fragment tree");
}

#[test]
fn abspos_precedes_later_positioned_sibling() {
    // WPT positioning/top-019: an abspos box is painted before a later
    // relatively positioned sibling (tree order, Appendix E step 8).
    let p = page(
        "<style>body{margin:0} div{position:relative}
         #a{position:absolute;width:5px;height:5px}</style>
         <div id=c><div id=a></div><div id=b>x</div></div>",
    );
    let (c, _) = {
        let root = p.tree.fragments().root.clone().unwrap();
        fn find(f: &std::sync::Arc<BoxFragment>, n: NodeId) -> Option<std::sync::Arc<BoxFragment>> {
            if f.node == Some(n) {
                return Some(f.clone());
            }
            f.children.iter().find_map(|c| match c {
                Fragment::Box(b) => find(b, n),
                _ => None,
            })
        }
        (find(&root, p.id("c")).unwrap(), ())
    };
    let kids: Vec<Option<NodeId>> = c
        .children
        .iter()
        .filter_map(|f| match f {
            Fragment::Box(b) => Some(b.node),
            _ => None,
        })
        .collect();
    assert_eq!(kids, vec![Some(p.id("a")), Some(p.id("b"))]);
}

// ---------------------------------------------------------------------
// Block formatting: margins, clearance, floats (CSS 2.1 §8.3.1, §9.5)
// ---------------------------------------------------------------------

#[test]
fn overconstrained_margins_follow_the_containing_block_direction() {
    // §10.3.3: an rtl block in an ltr containing block ignores its
    // margin-right, not its margin-left.
    let p = page(
        "<style>body{margin:0} #a{direction:rtl;width:100px;height:10px}</style>
         <div id=a></div>",
    );
    assert_eq!(p.rect("a").x(), 0.0);
}

#[test]
fn block_in_relpos_inline_moves_with_it() {
    // §9.2.1.1: the relative offset of the inline also moves the block
    // that splits it.
    let p = page(
        "<style>body{margin:0;font:10px/1 Ahem} #s{position:relative;left:20px;top:5px}
         #b{height:10px}</style>
         <div>A<span id=s>B<div id=b></div>B</span></div>",
    );
    assert_eq!(p.rect("b"), r(20.0, 15.0, 800.0, 10.0));
}

#[test]
fn clearance_past_adjoining_float() {
    // WPT floats-clear/adjoining-float-before-clearance: the float and the
    // cleared box cannot both collapse with the 400px margin.
    let p = page(
        "<style>body{margin:0}</style>
         <div id=o style='width:100px'><div>
           <div id=f style='float:left;width:100px;height:50px'></div></div>
         <div id=c style='margin-top:400px;clear:left;height:50px'></div></div>",
    );
    assert_eq!(p.rect("f"), r(0.0, 0.0, 100.0, 50.0));
    assert_eq!(p.rect("c"), r(0.0, 50.0, 100.0, 50.0));
    assert_eq!(p.rect("o").height(), 100.0);
}

#[test]
fn cleared_box_absorbs_child_margins() {
    // WPT floats-clear/clear-on-parent-with-margins.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='width:200px;height:200px'>
           <div id=f style='float:left;width:200px;height:100px'></div>
           <div style='clear:left;margin-top:100px'>
             <div id=c style='height:100px;margin-top:-1000px'></div></div></div>",
    );
    assert_eq!(p.rect("f").y(), 0.0);
    assert_eq!(p.rect("c").y(), 100.0);
}

#[test]
fn collapsed_through_margins_of_cleared_box_stay_in_parent() {
    // WPT floats-clear/margin-collapse-clear-012: 100px float + (140 - 40).
    let p = page(
        "<style>body{margin:0}</style>
         <div id=p style='border-top:1px solid;width:400px'>
           <div style='float:left;width:100px;height:100px'></div>
           <div style='clear:left;margin:40px 0 80px'></div>
           <div style='margin-bottom:140px'></div></div>
         <div id=n style='height:10px'></div>",
    );
    assert_eq!(p.rect("p").height(), 201.0);
    assert_eq!(p.rect("n").y(), 201.0);
}

#[test]
fn new_formatting_context_pulls_adjoining_float_down() {
    // WPT floats/new-fc-beside-adjoining-float.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='overflow:hidden;width:200px'>
           <div style='width:300px;margin-top:50px'>
             <div><div id=f style='float:left;width:200px;height:10px'></div></div>
             <div id=n style='margin-top:190px;overflow:hidden;width:100px;height:10px'></div>
           </div></div>",
    );
    assert_eq!(p.rect("f"), r(0.0, 190.0, 200.0, 10.0));
    assert_eq!(p.rect("n"), r(200.0, 190.0, 100.0, 10.0));
}

#[test]
fn new_formatting_context_that_does_not_fit_separates_from_float() {
    // WPT floats/new-fc-separates-from-float-2.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='overflow:hidden;width:200px;height:200px'>
           <div style='margin-top:-50px'>
             <div><div id=f style='float:left;width:200px;height:150px'></div></div>
             <div id=n style='margin-top:12345px;overflow:hidden;width:200px;height:100px'></div>
           </div></div>",
    );
    assert_eq!(p.rect("f"), r(0.0, -50.0, 200.0, 150.0));
    assert_eq!(p.rect("n"), r(0.0, 100.0, 200.0, 100.0));
}

#[test]
fn new_formatting_context_takes_a_narrower_opportunity() {
    // WPT floats/new-fc-relayout: at the top, the 50px-wide opportunity is
    // too short for the box; the 25px one beside both floats is not.
    let p = page(
        "<style>body{margin:0} .i{display:inline-block;width:25px}</style>
         <div style='width:100px;line-height:0'>
           <div style='float:right;width:50px;height:50px'></div>
           <div style='float:right;width:75px;height:50px'></div>
           <div id=n style='overflow:hidden'><div class=i style='height:75px'></div><div class=i style='height:25px'></div></div>
         </div>",
    );
    assert_eq!(p.rect("n"), r(0.0, 0.0, 25.0, 100.0));
}

// ---------------------------------------------------------------------
// Hit testing in painting order (CSS 2.1 Appendix E)
// ---------------------------------------------------------------------

#[test]
fn hit_test_sorts_positioned_boxes_across_the_stacking_context() {
    // #a (z-index 5) sits in a non-positioned block; #b (z-index 1) is a
    // later sibling of that block. Both stack in the root context: #a wins.
    let p = page(
        "<style>body{margin:0} div{height:50px}
         #a{position:relative;z-index:5}
         #b{position:relative;z-index:1;margin-top:-50px}</style>
         <div><div id=a></div></div><div id=b></div>",
    );
    let hit = p
        .tree
        .hit_test(ferrite_gfx::Point::new(10.0, 10.0))
        .unwrap();
    assert_eq!(hit.node, p.id("a"));
}

#[test]
fn hit_test_respects_nested_stacking_contexts() {
    // #a has z-index 100 inside a z-index 1 context; #b (z-index 2) is
    // above the whole context.
    let p = page(
        "<style>body{margin:0} div{height:50px}
         #c{position:relative;z-index:1}
         #a{position:absolute;z-index:100;top:0;left:0;width:50px}
         #b{position:relative;z-index:2;margin-top:-50px}</style>
         <div id=c><div id=a></div></div><div id=b></div>",
    );
    let hit = p
        .tree
        .hit_test(ferrite_gfx::Point::new(10.0, 10.0))
        .unwrap();
    assert_eq!(hit.node, p.id("b"));
}

#[test]
fn hit_test_float_above_block_below_inline() {
    // A float paints above in-flow block backgrounds but below inline
    // content (Appendix E steps 4, 5, 7).
    let p = page(
        "<style>body{margin:0;font:10px/1 Ahem}
         #f{float:left;width:100px;height:30px}
         #n{height:30px}</style>
         <div id=f></div><div id=n><span id=s>X</span></div>",
    );
    let on_text = p
        .tree
        .hit_test(ferrite_gfx::Point::new(105.0, 5.0))
        .unwrap();
    assert_eq!(on_text.node, p.id("s"));
    let on_float = p
        .tree
        .hit_test(ferrite_gfx::Point::new(50.0, 20.0))
        .unwrap();
    assert_eq!(on_float.node, p.id("f"));
}

#[test]
fn floats_are_children_of_their_block_and_move_with_it() {
    // WPT floats/floats-placement-001: a float inside a relatively
    // positioned box paints above its background, so it must be in that
    // box's fragment subtree; relative positioning moves it too.
    let p = page(
        "<style>body{margin:0} #c{position:relative;left:10px;top:5px;width:100px;height:100px}
         #f{float:right;width:30px;height:50px}</style>
         <div id=c><div id=f></div></div>",
    );
    assert_eq!(p.parent_of("f"), Some(p.id("c")));
    assert_eq!(p.rect("f"), r(80.0, 5.0, 30.0, 50.0));
}

#[test]
fn empty_box_collapsing_with_parent_top_takes_parents_top_edge() {
    // CSS 2.1 §8.3.1 (WPT margin-collapse-137): the empty relpos box's
    // margins collapse with its parent's top margin, so its top border
    // edge is the parent's, after the whole collapsed margin.
    let p = page(
        "<style>body{margin:8px} #r{position:relative;margin:0 0 100px}
         #a{position:absolute;top:0;left:0;width:10px;height:10px} #s{height:10px}</style>
         <div id=r><div id=a></div></div><div id=s></div>",
    );
    assert_eq!(p.rect("s").y(), 100.0);
    assert_eq!(p.rect("r").y(), 100.0);
    assert_eq!(p.rect("a").y(), 100.0);
}

#[test]
fn new_formatting_context_margins_apply_against_the_containing_block() {
    // WPT floats/floats-wrap-bfc-with-margin-006 and -009: a negative
    // margin reaches past the containing block's edge, but never over a
    // float.
    let p = page(
        "<style>body{margin:0} .w{width:50px;margin-left:50px}
         .f{float:right;width:25px;height:50px}
         .b{overflow:hidden;height:50px;margin-left:-50px}</style>
         <div class=w><div class=f></div><div id=b class=b></div></div>",
    );
    assert_eq!(p.rect("b"), r(0.0, 0.0, 75.0, 50.0));
    let p = page(
        "<style>body{margin:0}</style>
         <div style='width:100px'><div style='float:left;width:50px;height:50px'></div>
         <div style='margin-left:50px'><div id=b style='overflow:hidden;width:100px;height:50px;margin-left:-50px'></div></div></div>",
    );
    assert_eq!(p.rect("b"), r(0.0, 50.0, 100.0, 50.0));
    // WPT floats/new-fc-beside-float-with-margin: a positive margin on the
    // free side does not stop a fixed-width box fitting beside the float.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='width:100px;height:100px'><div style='float:left;width:50px;height:100px'></div>
         <div id=b style='overflow:hidden;margin-right:1px;width:50px;height:100px'></div></div>",
    );
    assert_eq!(p.rect("b"), r(50.0, 0.0, 50.0, 100.0));
    // WPT floats/floats-wrap-bfc-with-margin-005: in rtl, a box whose
    // margin leaves no room beside the float goes below it.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='display:flow-root;width:100px;direction:rtl'>
         <div style='float:left;width:50px;height:40px'></div>
         <div id=b style='display:flow-root;height:60px;margin-right:51px'></div></div>",
    );
    assert_eq!(p.rect("b"), r(0.0, 40.0, 49.0, 60.0));
}

#[test]
fn float_between_blocks_goes_below_the_collapsed_margins() {
    // WPT margin-collapse-039: a float after a block with a bottom margin
    // sits where the next block's border edge would (Blink's "next border
    // edge"), like an abspos static position.
    let p = page(
        "<!DOCTYPE html><style>body{margin:0} p{margin:0 0 16px;height:10px}</style>
         <p></p><div id=a style='position:absolute'></div><div id=f style='float:left;width:10px;height:10px'></div>",
    );
    assert_eq!(p.rect("f").y(), 26.0);
    assert_eq!(p.rect("a").y(), 26.0);
}

#[test]
fn float_with_negative_margin_box_width_fits() {
    // WPT floats/negative-margin-float-positioning: the second float's
    // margin box is -100px wide; it fits beside the first at x = 150.
    let p = page(
        "<!DOCTYPE html><style>body{margin:0}</style><div style='width:100px'>
         <div id=a style='float:left;width:50px;height:100px;margin:0 50px'></div>
         <div id=b style='float:left;width:50px;height:100px;margin-left:-150px'></div></div>",
    );
    assert_eq!(p.rect("a"), r(50.0, 0.0, 50.0, 100.0));
    assert_eq!(p.rect("b"), r(0.0, 0.0, 50.0, 100.0));
}

#[test]
fn zero_width_floats_do_not_narrow_new_formatting_contexts() {
    // WPT floats/zero-width-floats.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='margin-left:50px;width:100px'>
           <div style='float:left;width:0;height:50px'></div>
           <div style='float:right;clear:left;width:0;height:150px'></div>
           <div id=b style='overflow:hidden;margin:0 -50px;height:100px'></div></div>",
    );
    assert_eq!(p.rect("b"), r(0.0, 0.0, 200.0, 100.0));
}

#[test]
fn float_rules_count_floats_outside_the_containing_block() {
    // WPT floats/floats-rule3-outside-left-002 and
    // floats-rule7-outside-left-001.
    let p = page(
        "<style>body{margin:0}</style>
         <div style='float:left;width:500px;height:500px'>
           <div style='float:right;width:50px;height:300px'></div>
           <div style='margin-right:100px'><div id=f style='float:left;width:475px;height:10px'></div></div></div>",
    );
    assert_eq!(p.rect("f"), r(0.0, 300.0, 475.0, 10.0));
    let p = page(
        "<style>body{margin:0}</style>
         <div style='float:left;width:500px;height:500px'>
           <div style='float:left;width:50px;height:300px'></div>
           <div style='margin-left:100px'><div id=f style='float:left;width:425px;height:10px'></div></div></div>",
    );
    assert_eq!(p.rect("f"), r(100.0, 300.0, 425.0, 10.0));
}

// ---------------------------------------------------------------------
// Replaced elements (CSS 2.1 §10.3.2, §10.4, §10.6.2, §10.7)
// ---------------------------------------------------------------------

#[test]
fn replaced_min_max_reapply_through_the_ratio() {
    // WPT normal-flow/inline-replaced-width-016 and -height-010: the
    // clamped dimension becomes the computed one and the other follows the
    // natural ratio.
    let p = page_with_images(
        "<style>body{margin:0} #a{height:200px;max-height:100px} #b{width:200px;max-width:100px}</style>
         <div><img id=a></div><div><img id=b></div>",
        &[("a", 15, 15), ("b", 30, 15)],
    );
    assert_eq!(p.rect("a").size, Size::new(100.0, 100.0));
    assert_eq!(p.rect("b").size, Size::new(100.0, 50.0));
}

/// Element ids of the box fragments in fragment-tree pre-order (the order
/// paint visits them).
fn preorder_ids(p: &Page) -> Vec<String> {
    fn walk(f: &Fragment, doc: &Document, out: &mut Vec<String>) {
        match f {
            Fragment::Box(b) => {
                if let Some(id) = b
                    .node
                    .and_then(|n| doc.element(n))
                    .and_then(|e| e.get_attr(&ferrite_dom::atoms::ID))
                {
                    out.push(id.to_owned());
                }
                for c in &b.children {
                    walk(c, doc, out);
                }
            }
            Fragment::Line(l) => {
                for c in &l.children {
                    walk(c, doc, out);
                }
            }
            Fragment::Text(_) => {}
        }
    }
    let mut out = Vec::new();
    if let Some(root) = p.tree.fragments().root.clone() {
        walk(&Fragment::Box(root), &p.doc, &mut out);
    }
    out
}

#[test]
fn floats_keep_tree_order_across_their_blocks() {
    // WPT floats/non-overhanging-float-paint-order and
    // float-in-block-inside-inline-paint-order: the later float paints
    // over the earlier one.
    for html in [
        "<div id=c style='width:200px'><div id=a style='float:left;width:100px;height:100px'></div>
         <div id=b style='height:100px'><div id=g style='float:left;width:150px;height:100px;margin-left:-100px'></div></div></div>",
        "<div id=c style='width:200px'><span><div id=a style='float:left;width:100px;height:100px'></div>
         <div id=b style='height:100px'><div id=g style='float:left;width:150px;height:100px;margin-left:-100px'></div></div></span></div>",
    ] {
        let p = page(html);
        let order = preorder_ids(&p);
        let ia = order.iter().position(|x| x == "a").unwrap();
        let ig = order.iter().position(|x| x == "g").unwrap();
        assert!(ia < ig, "{order:?}");
    }
}

#[test]
fn quirks_percentage_height_uses_nearest_ancestor_with_height() {
    // WPT normal-flow/float-percentage-resolution-quirks-mode (no doctype).
    let p = page(
        "<style>body{margin:0}</style>
         <div style='width:100px;height:100px'><div><div></div>
         <div id=f style='float:left;width:100%;height:100%'></div></div></div>",
    );
    assert_eq!(p.rect("f"), r(0.0, 0.0, 100.0, 100.0));
    // Standards mode: the percentage behaves as auto.
    let p = page(
        "<!DOCTYPE html><style>body{margin:0}</style>
         <div style='width:100px;height:100px'><div><div></div>
         <div id=f style='float:left;width:100%;height:100%'></div></div></div>",
    );
    assert_eq!(p.rect("f").height(), 0.0);
}

#[test]
fn object_without_data_or_with_plugin_type_renders_its_children() {
    // HTML §4.8.7 / §15.4.1 (WPT generated-content/content-151).
    let p = page(
        "<!DOCTYPE html><style>body{margin:0} param{display:block;height:10px}</style>
         <object><param id=a></object>
         <object data=movie.swf type=application/x-shockwave-flash><span id=b>fallback</span></object>
         <object id=c data=doc.html type=text/html><span id=d>fallback</span></object>",
    );
    assert_eq!(p.rect("a").height(), 10.0);
    assert!(p.rect("b").width() > 0.0);
    // A document type needs a content navigable, which Ferrite cannot
    // render yet: like any object without an image, it shows its fallback.
    assert!(p.rect("d").width() > 0.0);
    assert!(p.rect("c").width() > 0.0, "an inline around its fallback");
}

/// HTML §4.8.7: an `<object>` whose resource the engine decoded as an image
/// (published in `ImageResources::by_node`) is a replaced element with the
/// image's natural size, and its fallback content is not rendered; `width`
/// and `height` apply to it (Acid2's eyes).
#[test]
fn object_showing_an_image_is_replaced() {
    let html = "<!DOCTYPE html><style>body{margin:0;font:20px/1 Ahem}
         #s{width:7px;height:7px;padding:0 12px 0 11px}</style>
         <div><object id=o data=a.png><span id=f>fallback</span></object></div>
         <div><object id=s data=b.png><span id=g>fallback</span></object></div>";
    let p = page_with_images(html, &[("o", 96, 24), ("s", 30, 10)]);
    assert_eq!(p.rect("o"), r(0.0, 0.0, 96.0, 24.0));
    assert!(
        p.tree.border_boxes(p.id("f")).is_empty(),
        "fallback content is not rendered"
    );
    // Sized by CSS like any replaced element; padding outside.
    assert_eq!(p.rect("s").size, Size::new(30.0, 7.0));
    // Without an image the same markup renders its fallback.
    let p = page(html);
    assert!(p.rect("f").width() > 0.0);
}

#[test]
fn abspos_leading_anonymous_block_precedes_it_in_tree_order() {
    // WPT csswg-issues/submitted/css2.1/anonymous-boxes-001: the abspos box
    // comes before the relatively positioned float in tree order, so it
    // paints below it; the float's percentage height resolves against the
    // non-anonymous parent (CSS 2.1 §9.2.1.1).
    let p = page(
        "<!DOCTYPE html><style>body{margin:0} #p{height:200px;position:relative}
         #c{float:left;height:50%;width:100px;position:relative}
         #b{position:absolute;top:0;left:0;width:100px;height:100px}</style>
         <div id=p><div id=b></div><div id=c></div>&nbsp;<div></div></div>",
    );
    assert_eq!(p.rect("c"), r(0.0, 0.0, 100.0, 100.0));
    let order = preorder_ids(&p);
    let ib = order.iter().position(|x| x == "b").unwrap();
    let ic = order.iter().position(|x| x == "c").unwrap();
    assert!(ib < ic, "{order:?}");
}
