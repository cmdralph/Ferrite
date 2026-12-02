//! Hit testing and box queries over the fragment tree.
//!
//! [`hit_test`] approximates the reverse of the CSS 2.1 Appendix E painting
//! order inside each box: positioned descendants with `z-index >= 0` (or
//! `auto`) from the highest `z-index` down (later siblings first on ties),
//! then floats, then in-flow content (blocks and line boxes, last first),
//! then negative `z-index` descendants, and finally the box itself. It is
//! not a full stacking-context sort across the tree: a positioned box only
//! competes with its siblings.
//!
//! Boxes with `visibility: hidden`/`collapse` or `pointer-events: none`
//! are transparent to hits (their descendants can still be hit). Boxes that
//! clip their overflow (`overflow` other than `visible`) only accept
//! points inside their border box for their whole subtree.
//!
//! Scroll offsets: the fragment tree is laid out at scroll position 0. The
//! root scroller is handled by the caller (convert viewport points to page
//! points by adding the root scroll offset before calling). Offsets of
//! nested scroll containers are passed in `scroll`, keyed by
//! `BoxFragment::scroll_id`: a container's descendants are tested at
//! `point + offset`, mirroring how paint translates scrolled content.

use std::collections::HashMap;

use ferrite_css::values::{
    Display, DisplayInternal, Overflow, PointerEvents, Position, Visibility, ZIndex,
};
use ferrite_dom::NodeId;
use ferrite_gfx::{Point, Rect};

use crate::HitTestResult;
use crate::fragment::{BoxFragment, Fragment, FragmentTree, LineFragment, TextFragment};

const MAX_DEPTH: usize = 4096;

pub(crate) fn hit_test(
    tree: &FragmentTree,
    point: Point,
    scroll: &HashMap<u64, Point>,
    propagated: Option<NodeId>,
) -> Option<HitTestResult> {
    let root = tree.root.as_ref()?;
    if !(point.x.is_finite() && point.y.is_finite()) {
        return None;
    }
    let cx = Ctx { scroll, propagated };
    cx.hit_box(root, Point::ZERO, point, None, 0)
}

struct Ctx<'a> {
    scroll: &'a HashMap<u64, Point>,
    propagated: Option<NodeId>,
}

fn is_table_column(b: &BoxFragment) -> bool {
    matches!(
        b.style.display(),
        Display::Internal(DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup)
    )
}

fn z(b: &BoxFragment) -> Option<i32> {
    if b.style.position() == Position::Static {
        return None;
    }
    Some(match b.style.box_.z_index {
        ZIndex::Auto => 0,
        ZIndex::Integer(i) => i,
    })
}

impl Ctx<'_> {
    fn clips(&self, b: &BoxFragment) -> bool {
        if b.node.is_some() && b.node == self.propagated && b.pseudo.is_none() {
            return false;
        }
        b.style.box_.overflow_x != Overflow::Visible || b.style.box_.overflow_y != Overflow::Visible
    }

    fn hit_box(
        &self,
        b: &BoxFragment,
        parent_origin: Point,
        p: Point,
        owner: Option<NodeId>,
        depth: usize,
    ) -> Option<HitTestResult> {
        if depth > MAX_DEPTH || is_table_column(b) {
            // Columns and column groups only carry backgrounds; their area
            // belongs to the rows and cells (crate::table).
            return None;
        }
        let bb = b.border_box.translate(parent_origin.x, parent_origin.y);
        if self.clips(b) && !bb.contains(p) {
            return None;
        }
        // Quick reject using the scrollable overflow area.
        if !self.clips(b) {
            let ov = b
                .scrollable_overflow
                .translate(bb.min_x(), bb.min_y())
                .union(&bb);
            if !ov.contains(p) && !b.children.iter().any(|c| matches!(c, Fragment::Box(cb) if cb.style.position() == Position::Fixed || cb.style.position() == Position::Absolute)) {
                return None;
            }
        }
        // Pseudo-element boxes (::before/::after/::marker) carry their
        // originating element, which is what hits inside them report.
        let owner_here = b.node.or(owner);
        let mut origin = bb.origin;
        if let Some(id) = b.scroll_id
            && let Some(off) = self.scroll.get(&id)
        {
            origin = origin.translate(-off.x, -off.y);
        }
        // Children in reverse painting order.
        let mut pos: Vec<(i32, usize)> = Vec::new();
        let mut neg: Vec<(i32, usize)> = Vec::new();
        let mut floats: Vec<usize> = Vec::new();
        let mut flow: Vec<usize> = Vec::new();
        for (i, c) in b.children.iter().enumerate() {
            match c {
                Fragment::Box(cb) => match z(cb) {
                    Some(zv) if zv < 0 => neg.push((zv, i)),
                    Some(zv) => pos.push((zv, i)),
                    None if cb.style.is_floating() => floats.push(i),
                    None => flow.push(i),
                },
                _ => flow.push(i),
            }
        }
        pos.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        neg.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let order = pos
            .iter()
            .map(|x| x.1)
            .chain(floats.iter().rev().copied())
            .chain(flow.iter().rev().copied())
            .chain(neg.iter().map(|x| x.1));
        for i in order {
            let Some(c) = b.children.get(i) else { continue };
            let r = match c {
                Fragment::Box(cb) => self.hit_box(cb, origin, p, owner_here, depth + 1),
                Fragment::Line(l) => self.hit_line(l, origin, p, owner_here, depth + 1),
                Fragment::Text(t) => hit_text(t, origin, p, owner_here),
            };
            if r.is_some() {
                return r;
            }
        }
        let visible = b.style.inherited.visibility == Visibility::Visible
            && b.style.inherited.pointer_events != PointerEvents::None;
        if visible && bb.contains(p) {
            let node = b.node.or(owner)?;
            return Some(HitTestResult {
                node,
                local: Point::new(p.x - bb.min_x(), p.y - bb.min_y()),
                text_offset: None,
            });
        }
        None
    }

    fn hit_line(
        &self,
        l: &LineFragment,
        parent_origin: Point,
        p: Point,
        owner: Option<NodeId>,
        depth: usize,
    ) -> Option<HitTestResult> {
        let r = l.rect.translate(parent_origin.x, parent_origin.y);
        for c in l.children.iter().rev() {
            let hit = match c {
                Fragment::Box(b) => self.hit_box(b, r.origin, p, owner, depth + 1),
                Fragment::Text(t) => hit_text(t, r.origin, p, owner),
                Fragment::Line(nl) => self.hit_line(nl, r.origin, p, owner, depth + 1),
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }
}

fn hit_text(
    t: &TextFragment,
    origin: Point,
    p: Point,
    owner: Option<NodeId>,
) -> Option<HitTestResult> {
    let r: Rect = t.rect.translate(origin.x, origin.y);
    if !r.contains(p)
        || t.style.inherited.visibility != Visibility::Visible
        || t.style.inherited.pointer_events == PointerEvents::None
    {
        return None;
    }
    let node = owner?;
    let local_x = p.x - r.min_x();
    let text_offset = t.source_range.as_ref().map(|range| {
        // Count glyphs left of the point's midpoint; map to a byte offset
        // through the rendered text (1:1 with the source for uncollapsed
        // runs, an approximation otherwise).
        let glyphs: Vec<f32> = t
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.x))
            .collect();
        let mut i = 0;
        for (gi, gx) in glyphs.iter().enumerate() {
            let next = glyphs.get(gi + 1).copied().unwrap_or(r.width());
            if local_x >= (gx + next) / 2.0 {
                i = gi + 1;
            }
        }
        let byte = t
            .text
            .char_indices()
            .nth(i)
            .map(|(b, _)| b)
            .unwrap_or(t.text.len());
        (t.node, (range.start + byte).min(range.end.max(range.start)))
    });
    Some(HitTestResult {
        node,
        local: Point::new(local_x, p.y - r.min_y()),
        text_offset,
    })
}

/// Border boxes (page coordinates) of the fragments generated by `node`.
pub(crate) fn border_boxes(tree: &FragmentTree, node: NodeId) -> Vec<Rect> {
    let mut out = Vec::new();
    let Some(root) = tree.root.as_ref() else {
        return out;
    };
    // (fragment, parent origin, the parent box is a principal box of `node`)
    let mut stack: Vec<(&Fragment, Point, bool)> = Vec::new();
    let root_is = root.node == Some(node) && root.pseudo.is_none();
    if root_is {
        out.push(root.border_box);
    }
    let o = root.border_box.origin;
    for c in root.children.iter().rev() {
        stack.push((c, o, root_is));
    }
    while let Some((f, origin, parent_is)) = stack.pop() {
        match f {
            Fragment::Box(b) => {
                let r = b.border_box.translate(origin.x, origin.y);
                let is = b.node == Some(node) && b.pseudo.is_none();
                // A box directly inside another box of the same element
                // (the table grid box inside its wrapper) is not reported
                // separately.
                if is && !parent_is {
                    out.push(r);
                }
                for c in b.children.iter().rev() {
                    stack.push((c, r.origin, is));
                }
            }
            Fragment::Line(l) => {
                let r = l.rect.translate(origin.x, origin.y);
                for c in l.children.iter().rev() {
                    stack.push((c, r.origin, false));
                }
            }
            Fragment::Text(t) => {
                if t.node == node && t.source_range.is_some() {
                    out.push(t.rect.translate(origin.x, origin.y));
                }
            }
        }
    }
    out
}
