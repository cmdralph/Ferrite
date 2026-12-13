//! Hit testing and box queries over the fragment tree.
//!
//! [`hit_test`] returns the topmost box at a point in the painting order
//! of CSS 2.1 Appendix E, across stacking contexts: one walk of the
//! fragment tree builds the same stacking structure the paint builder
//! does (`ferrite-paint`'s stacking module) holding only the boxes and
//! text that contain the point, then the structure is searched in
//! reverse painting order. Per stacking context the painting order is: its
//! own background, child contexts with negative `z-index`, in-flow
//! block-level descendants, floats, inline content, positioned descendants
//! with `z-index: auto` or `0` and child contexts with `z-index: 0` (tree
//! order), then positive `z-index` contexts. Floats, atomic inlines and
//! positioned boxes with `z-index: auto` are painted as if they created a
//! stacking context, except that their positioned descendants and real
//! stacking contexts belong to the enclosing real one (§E.2).
//!
//! Boxes with `visibility: hidden`/`collapse` or `pointer-events: none`
//! are transparent to hits (their descendants can still be hit). Boxes that
//! clip their overflow (`overflow` other than `visible`) only accept
//! points inside their padding box for their descendants (fragment
//! children are containing-block descendants, so this is the clip chain
//! paint uses).
//!
//! Scroll offsets: the fragment tree is laid out at scroll position 0.
//! `point` is in page coordinates (the viewport point plus the root scroll
//! offset `root_scroll`). Offsets of nested scroll containers are passed
//! in `scroll`, keyed by `BoxFragment::scroll_id`: a container's
//! descendants are tested at `point + offset`, mirroring how paint
//! translates scrolled content.
//!
//! Fixed-position boxes are laid out in viewport coordinates and the root
//! scroll does not move them. Paint pins a `position: fixed` child of the
//! root fragment to the viewport, with its whole subtree, unless the root
//! itself is faded, transformed, filtered or blended (then it scrolls with
//! the page); a fixed box inside a transformed, filtered or contained
//! ancestor is a child of that ancestor instead and scrolls with it. Hits
//! follow: a pinned box and its descendants are tested at `point -
//! root_scroll`.

use std::collections::HashMap;

use ferrite_css::values::{
    BlendModeValue, Display, DisplayInside, DisplayInternal, Overflow, PointerEvents, Position,
    Visibility, ZIndex,
};
use ferrite_dom::NodeId;
use ferrite_gfx::{Point, Rect};

use std::sync::Arc;

use crate::HitTestResult;
use crate::fragment::{BoxFragment, BoxFragmentKind, Fragment, FragmentTree, TextFragment};
use crate::inline::TextCache;

/// Fragment nesting bound for the walk.
const MAX_DEPTH: usize = 4096;
/// Stacking nodes nested deeper than this are flattened into their parent
/// (as paint does).
const MAX_NODE_DEPTH: u16 = 128;
/// Most candidates [`hit_test_stack`] reports.
const MAX_STACK: usize = 100_000;

pub(crate) fn hit_test(
    tree: &FragmentTree,
    point: Point,
    root_scroll: Point,
    scroll: &HashMap<u64, Point>,
    propagated: Option<NodeId>,
    text: &TextCache,
) -> Option<HitTestResult> {
    let root = tree.root.as_ref()?;
    if !(point.x.is_finite() && point.y.is_finite()) {
        return None;
    }
    let mut w = Walker {
        root_scroll: finite_or_zero(root_scroll),
        scroll,
        propagated,
        text,
        point,
        nodes: vec![Node::default()],
    };
    let ctx = Ctx {
        origin: Point::ZERO,
        node: 0,
        real: 0,
        owner: None,
        flex_parent: false,
        node_depth: 0,
        pin: false,
    };
    w.visit_box(root, ctx, true, 0);
    w.search(0, 0)
}

/// Every box at `point`, topmost first (CSSOM View `elementsFromPoint`):
/// the candidates [`hit_test`] chooses its topmost from, in the same
/// reverse painting order. A node can appear several times (its box and
/// its text); callers keep the first of each.
pub(crate) fn hit_test_stack(
    tree: &FragmentTree,
    point: Point,
    root_scroll: Point,
    scroll: &HashMap<u64, Point>,
    propagated: Option<NodeId>,
    text: &TextCache,
) -> Vec<HitTestResult> {
    let mut out = Vec::new();
    let Some(root) = tree.root.as_ref() else {
        return out;
    };
    if !(point.x.is_finite() && point.y.is_finite()) {
        return out;
    }
    let mut w = Walker {
        root_scroll: finite_or_zero(root_scroll),
        scroll,
        propagated,
        text,
        point,
        nodes: vec![Node::default()],
    };
    let ctx = Ctx {
        origin: Point::ZERO,
        node: 0,
        real: 0,
        owner: None,
        flex_parent: false,
        node_depth: 0,
        pin: false,
    };
    w.visit_box(root, ctx, true, 0);
    w.collect(0, 0, &mut out);
    out
}

/// An entry of a painting layer: a hit candidate or a nested node.
#[derive(Debug)]
enum Entry {
    Hit(HitTestResult),
    Node(u32),
}

/// A stacking context (`real`) or an element painted as if it created
/// one, with the hit candidates of each painting layer in painting order.
#[derive(Debug, Default)]
struct Node {
    own: Option<HitTestResult>,
    neg: Vec<(i32, u32)>,
    blocks: Vec<HitTestResult>,
    floats: Vec<u32>,
    content: Vec<Entry>,
    zero: Vec<u32>,
    pos: Vec<(i32, u32)>,
}

#[derive(Clone, Copy, Debug)]
struct Ctx {
    /// Origin the fragment's rect is relative to (page coordinates).
    origin: Point,
    /// Nearest node of either kind, and nearest real stacking context.
    node: u32,
    real: u32,
    /// Element reported for anonymous boxes and text.
    owner: Option<NodeId>,
    /// The parent is a flex or grid container (its items paint like
    /// inline blocks and stack with `z-index` without being positioned).
    flex_parent: bool,
    node_depth: u16,
    /// A `position: fixed` box here is pinned to the viewport: the parent
    /// is the root fragment and paint pins its fixed children.
    pin: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NewNode {
    Real(i32),
    Positioned,
    Float,
    Atomic,
}

struct Walker<'a> {
    /// The root scroll offset (what pinned fixed boxes do not move with).
    root_scroll: Point,
    scroll: &'a HashMap<u64, Point>,
    propagated: Option<NodeId>,
    /// Glyph clusters of text fragments (inline layout's side table).
    text: &'a TextCache,
    point: Point,
    nodes: Vec<Node>,
}

fn finite_or_zero(p: Point) -> Point {
    if p.x.is_finite() && p.y.is_finite() {
        p
    } else {
        Point::ZERO
    }
}

/// Whether paint pins the `position: fixed` children of `root` (the root
/// fragment) to the viewport: only when the root opens no group of its own
/// (`ferrite-paint`'s `StackingContext::is_passthrough`). Otherwise they
/// scroll with the page.
pub fn root_pins_fixed(root: &BoxFragment) -> bool {
    let b = &root.style.box_;
    b.opacity >= 1.0
        && b.transform.is_empty()
        && b.filter.is_empty()
        && b.mix_blend_mode == BlendModeValue::Normal
}

fn is_table_column(b: &BoxFragment) -> bool {
    matches!(
        b.style.display(),
        Display::Internal(DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup)
    )
}

fn is_flex_or_grid(b: &BoxFragment) -> bool {
    matches!(
        b.style.display(),
        Display::Normal {
            inside: DisplayInside::Flex | DisplayInside::Grid,
            ..
        }
    )
}

impl Walker<'_> {
    fn clips(&self, b: &BoxFragment) -> bool {
        if b.node.is_some() && b.node == self.propagated && b.pseudo.is_none() {
            return false;
        }
        b.style.box_.overflow_x != Overflow::Visible || b.style.box_.overflow_y != Overflow::Visible
    }

    fn node_mut(&mut self, i: u32) -> Option<&mut Node> {
        self.nodes.get_mut(i as usize)
    }

    /// Visit a box fragment: record it if it contains the point, then its
    /// children. `is_root` marks the root fragment (its node exists).
    fn visit_box(&mut self, b: &BoxFragment, ctx: Ctx, is_root: bool, depth: usize) {
        if depth > MAX_DEPTH || is_table_column(b) {
            // Columns and column groups only carry backgrounds; their area
            // belongs to the rows and cells (crate::table).
            return;
        }
        let style = &*b.style;
        if style.display().is_none() {
            return;
        }
        let position = style.position();
        let mut ctx = ctx;
        if ctx.pin && position == Position::Fixed {
            // Laid out in viewport coordinates: testing the subtree at
            // `point - root_scroll` is moving its origin by the scroll.
            ctx.origin = ctx.origin.translate(self.root_scroll.x, self.root_scroll.y);
        }
        let bb = b.border_box.translate(ctx.origin.x, ctx.origin.y);
        if !bb.is_finite() {
            return;
        }
        let p = self.point;
        let clips = self.clips(b);
        // Quick reject: nothing of this subtree can contain the point.
        // (Scrollable overflow includes positioned descendants, which are
        // children of their containing block's fragment.) Not for the root:
        // its pinned fixed children are outside its page-space overflow.
        if !bb.contains(p) && !is_root {
            if clips {
                return;
            }
            let ov = b
                .scrollable_overflow
                .translate(bb.min_x(), bb.min_y())
                .union(&bb);
            if !ov.contains(p) {
                return;
            }
        }
        let positioned = position != Position::Static;
        let flex_item = ctx.flex_parent && !position.is_absolutely_positioned();
        let z = match style.box_.z_index {
            ZIndex::Integer(i) => Some(i),
            ZIndex::Auto => None,
        };
        let kind = if is_root {
            None
        } else if style.creates_stacking_context() || (flex_item && z.is_some()) {
            Some(NewNode::Real(if positioned || flex_item {
                z.unwrap_or(0)
            } else {
                0
            }))
        } else if positioned {
            Some(NewNode::Positioned)
        } else if !ctx.flex_parent && style.is_floating() {
            Some(NewNode::Float)
        } else if matches!(b.kind, BoxFragmentKind::AtomicInline) || flex_item {
            Some(NewNode::Atomic)
        } else {
            None
        };
        let kind = kind.filter(|_| ctx.node_depth < MAX_NODE_DEPTH);
        let node = kind.map(|k| self.new_node(ctx, k));
        let target = if is_root {
            ctx.node
        } else {
            node.unwrap_or(ctx.node)
        };
        // Pseudo-element boxes (::before/::after/::marker) carry their
        // originating element, which is what hits inside them report.
        let owner = b.node.or(ctx.owner);
        // ---- the box itself ----
        let visible = style.inherited.visibility == Visibility::Visible
            && style.inherited.pointer_events != PointerEvents::None;
        if visible
            && bb.contains(p)
            && let Some(n) = owner
        {
            let hit = HitTestResult {
                node: n,
                local: Point::new(p.x - bb.min_x(), p.y - bb.min_y()),
                text_offset: None,
            };
            let in_line = matches!(
                b.kind,
                BoxFragmentKind::Inline { .. } | BoxFragmentKind::Marker
            );
            if let Some(nd) = self.node_mut(target) {
                if is_root || node.is_some() {
                    nd.own = Some(hit);
                } else if in_line {
                    nd.content.push(Entry::Hit(hit));
                } else {
                    nd.blocks.push(hit);
                }
            }
        }
        // ---- the children ----
        if clips
            && !b
                .padding_box()
                .translate(bb.min_x(), bb.min_y())
                .contains(p)
        {
            return;
        }
        let mut origin = bb.origin;
        if let Some(id) = b.scroll_id
            && let Some(off) = self.scroll.get(&id)
        {
            origin = origin.translate(-off.x, -off.y);
        }
        let mut child = Ctx {
            origin,
            node: target,
            real: ctx.real,
            owner,
            flex_parent: is_flex_or_grid(b),
            node_depth: ctx.node_depth,
            pin: is_root && root_pins_fixed(b),
        };
        if let Some(n) = node {
            child.node_depth = ctx.node_depth.saturating_add(1);
            if matches!(kind, Some(NewNode::Real(_))) {
                child.real = n;
            }
        }
        for c in &b.children {
            match c {
                Fragment::Box(cb) => self.visit_box(cb, child, false, depth + 1),
                Fragment::Line(l) => {
                    let lo = origin.translate(l.rect.origin.x, l.rect.origin.y);
                    let line = Ctx {
                        origin: lo,
                        flex_parent: false,
                        pin: false,
                        ..child
                    };
                    for lc in &l.children {
                        match lc {
                            Fragment::Box(cb) => self.visit_box(cb, line, false, depth + 1),
                            Fragment::Text(t) => self.visit_text(t, line),
                            Fragment::Line(_) => {}
                        }
                    }
                }
                Fragment::Text(t) => self.visit_text(t, child),
            }
        }
    }

    fn new_node(&mut self, ctx: Ctx, kind: NewNode) -> u32 {
        let idx = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        self.nodes.push(Node::default());
        match kind {
            NewNode::Real(z) => {
                if let Some(parent) = self.node_mut(ctx.real) {
                    match z {
                        z if z < 0 => parent.neg.push((z, idx)),
                        0 => parent.zero.push(idx),
                        z => parent.pos.push((z, idx)),
                    }
                }
            }
            NewNode::Positioned => {
                if let Some(parent) = self.node_mut(ctx.real) {
                    parent.zero.push(idx);
                }
            }
            NewNode::Float => {
                if let Some(parent) = self.node_mut(ctx.node) {
                    parent.floats.push(idx);
                }
            }
            NewNode::Atomic => {
                if let Some(parent) = self.node_mut(ctx.node) {
                    parent.content.push(Entry::Node(idx));
                }
            }
        }
        idx
    }

    fn visit_text(&mut self, t: &Arc<TextFragment>, ctx: Ctx) {
        if let Some(hit) = hit_text(self.text, t, ctx.origin, self.point, ctx.owner)
            && let Some(n) = self.node_mut(ctx.node)
        {
            n.content.push(Entry::Hit(hit));
        }
    }

    /// The topmost candidate of node `i` (reverse painting order).
    fn search(&self, i: u32, depth: u16) -> Option<HitTestResult> {
        let n = self.nodes.get(i as usize)?;
        if depth > MAX_NODE_DEPTH {
            return None;
        }
        let sub = |j: u32| self.search(j, depth + 1);
        // Positive z-index, highest first (later first on ties).
        let mut pos: Vec<&(i32, u32)> = n.pos.iter().collect();
        pos.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        if let Some(h) = pos.iter().find_map(|&&(_, j)| sub(j)) {
            return Some(h);
        }
        if let Some(h) = n.zero.iter().rev().find_map(|&j| sub(j)) {
            return Some(h);
        }
        for e in n.content.iter().rev() {
            match e {
                Entry::Hit(h) => return Some(h.clone()),
                Entry::Node(j) => {
                    if let Some(h) = sub(*j) {
                        return Some(h);
                    }
                }
            }
        }
        if let Some(h) = n.floats.iter().rev().find_map(|&j| sub(j)) {
            return Some(h);
        }
        if let Some(h) = n.blocks.last() {
            return Some(h.clone());
        }
        let mut neg: Vec<&(i32, u32)> = n.neg.iter().collect();
        neg.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        if let Some(h) = neg.iter().find_map(|&&(_, j)| sub(j)) {
            return Some(h);
        }
        n.own.clone()
    }
}

impl Walker<'_> {
    /// Every candidate of node `i`, topmost first: [`Walker::search`]'s
    /// order, without stopping at the first. At most [`MAX_STACK`].
    fn collect(&self, i: u32, depth: u16, out: &mut Vec<HitTestResult>) {
        let Some(n) = self.nodes.get(i as usize) else {
            return;
        };
        if depth > MAX_NODE_DEPTH {
            return;
        }
        let mut pos: Vec<&(i32, u32)> = n.pos.iter().collect();
        pos.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        for &&(_, j) in &pos {
            self.collect(j, depth + 1, out);
        }
        for &j in n.zero.iter().rev() {
            self.collect(j, depth + 1, out);
        }
        for e in n.content.iter().rev() {
            match e {
                Entry::Hit(h) => out.push(h.clone()),
                Entry::Node(j) => self.collect(*j, depth + 1, out),
            }
        }
        for &j in n.floats.iter().rev() {
            self.collect(j, depth + 1, out);
        }
        out.extend(n.blocks.iter().rev().cloned());
        let mut neg: Vec<&(i32, u32)> = n.neg.iter().collect();
        neg.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        for &&(_, j) in &neg {
            self.collect(j, depth + 1, out);
        }
        out.extend(n.own.clone());
        out.truncate(MAX_STACK);
    }
}

fn hit_text(
    cache: &TextCache,
    t: &Arc<TextFragment>,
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
    // Glyph clusters map x to a source offset (crate::inline).
    let text_offset = crate::inline::hit_text_offset(cache, t, local_x).map(|o| (t.node, o));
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
