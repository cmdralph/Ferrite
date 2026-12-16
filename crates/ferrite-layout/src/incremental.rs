//! Incremental box-tree maintenance (ARCHITECTURE.md §6.3–6.4).
//!
//! Before each layout, [`update`] reconciles the persistent box tree with
//! the DOM and the style map:
//!
//! 1. It walks the DOM (skipping subtrees without boxes) and finds nodes
//!    whose boxes are stale: `CHILDREN_DIRTY` nodes, text nodes with
//!    `LAYOUT_DIRTY`, elements whose computed style `Arc` differs from the
//!    one their box holds (this also catches paint-only style changes,
//!    which do not set ancestor bits but still change the styles fragments
//!    carry), elements that gained a box, and images marked `LAYOUT_DIRTY`.
//!    The walk compares pointers; only when a style `Arc` changed are the
//!    values compared (memoized per style group): a full restyle (new
//!    stylesheets, a media query whose result changed) gives every element
//!    a new `Arc` with mostly unchanged values, and those elements keep
//!    their boxes and cached fragments (see `pseudo_boxes_unchanged` for
//!    the pseudo-element conditions). A plain viewport resize restyles
//!    only the elements whose styles resolved viewport units
//!    (`ferrite_css::Stylist`), so the other styles keep their `Arc`s.
//! 2. Each stale node maps to a *rebuild target*: the nearest element whose
//!    principal box is a block container (or table part) that keeps its
//!    box type. Its children are rebuilt by the box builder, reusing the
//!    box subtrees of clean block-level children that contain no stale
//!    node.
//! 3. The caches of rebuilt boxes and of every box-tree ancestor of a stale
//!    or `LAYOUT_DIRTY` node are cleared, so layout recomputes exactly the
//!    paths from changed boxes to the root while reusing the cached
//!    fragments of everything else.
//!
//! When too much changed (the root, or more garbage than live boxes) the
//! caller does a full rebuild instead.

use std::collections::HashSet;
use std::sync::Arc;

use ferrite_css::values::{Display, ListStylePosition};
use ferrite_css::{ComputedStyle, PseudoElement, StyleMap};
use ferrite_dom::{Document, NodeData, NodeFlags, NodeId, atoms};

use crate::ImageResources;
use crate::box_tree::build::{Builder, MAX_DEPTH};
use crate::box_tree::{BoxId, BoxKind, BoxTree, LayoutBox};
use crate::flow::BoxCache;
use crate::fxhash::FxHashMap;
use crate::inline::prepare::{has_first_line_child, is_first_line_candidate, passes_first_line_up};

pub(crate) enum UpdateResult {
    Done { built: u32 },
    NeedFull,
}

fn clear_cache_upwards(tree: &BoxTree, caches: &mut [BoxCache], from: BoxId) {
    let mut cur = Some(from);
    let mut guard = 0;
    while let Some(b) = cur {
        if let Some(c) = caches.get_mut(b.idx()) {
            *c = BoxCache::default();
        }
        cur = tree.get(b).and_then(|x| x.parent);
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }
}

/// The first in-flow child of `b` that can hold its first formatted line.
fn first_line_child(tree: &BoxTree, b: &LayoutBox) -> Option<BoxId> {
    b.children
        .iter()
        .copied()
        .find(|&c| tree.get(c).is_some_and(is_first_line_candidate))
}

/// `root` and the boxes below it whose first formatted line is `root`'s:
/// the chain of first in-flow block children (at most [`FIRST_LINE_DEPTH`]
/// boxes), appended to `chain` after clearing it.
fn first_line_chain(tree: &BoxTree, root: BoxId, chain: &mut Vec<BoxId>) {
    chain.clear();
    let mut cur = Some(root);
    while let Some(c) = cur
        && chain.len() < FIRST_LINE_DEPTH
    {
        chain.push(c);
        cur = tree.get(c).and_then(|x| {
            if !has_first_line_child(x) {
                return None;
            }
            first_line_child(tree, x).filter(|&k| tree.get(k).is_some_and(passes_first_line_up))
        });
    }
}

/// Do `::first-line` / `::first-letter` styles reach the inline content
/// of the box `b` (or those below it that pass their first line up) from
/// `b` itself or an ancestor whose first formatted line is in `b`
/// (`inline::prepare::originating_pseudo`)? `first` memoizes the first
/// in-flow child of each parent, so that siblings do not rescan it.
fn first_line_styled(
    tree: &BoxTree,
    styles: &StyleMap,
    b: BoxId,
    first: &mut FxHashMap<BoxId, Option<BoxId>>,
) -> bool {
    let mut cur = b;
    for _ in 0..FIRST_LINE_DEPTH {
        let Some(x) = tree.get(cur) else {
            return false;
        };
        if let Some(n) = x.node
            && x.pseudo.is_none()
            && (styles.pseudo(n, PseudoElement::FirstLine).is_some()
                || styles.pseudo(n, PseudoElement::FirstLetter).is_some())
        {
            return true;
        }
        if !passes_first_line_up(x) {
            return false;
        }
        let Some(parent) = x.parent else {
            return false;
        };
        let Some(pb) = tree.get(parent) else {
            return false;
        };
        if !has_first_line_child(pb) {
            return false;
        }
        let f = *first
            .entry(parent)
            .or_insert_with(|| first_line_child(tree, pb));
        if f != Some(cur) {
            return false;
        }
        cur = parent;
    }
    false
}

/// Levels of first-in-flow-child chains followed for `::first-line` and
/// `::first-letter` (`inline::prepare::originating_pseudo`).
const FIRST_LINE_DEPTH: usize = 64;

/// Clear the caches of the boxes whose inline content was or is shaped by
/// a `::first-line` / `::first-letter` style of `roots` or their ancestors:
/// the chain of first in-flow block children below each root. A reused
/// child block keeps its cached inline content and fragments, which embed
/// the pseudo style of the ancestor they were made under (CSS Pseudo 4
/// §3.1, §3.2), so when that style appears, goes or changes, or the child
/// stops or starts being the ancestor's first in-flow child, the child's
/// cache is stale although its box is clean. The roots are the rebuilt
/// boxes (their chains from before the rebuild too: a child that stopped
/// being the first one keeps a first line it no longer has) and those of
/// elements with `LAYOUT_DIRTY` (which the stylist sets when a
/// pseudo-element style changes); the work is bounded by
/// [`FIRST_LINE_DEPTH`] per root.
fn clear_first_line_scopes(
    tree: &BoxTree,
    caches: &mut [BoxCache],
    styles: &StyleMap,
    roots: &[BoxId],
) {
    let mut first: FxHashMap<BoxId, Option<BoxId>> = FxHashMap::default();
    let mut chain: Vec<BoxId> = Vec::new();
    // Decided before anything is cleared: clearing a chain erases the
    // marks the chains above it are judged by.
    let mut stale: Vec<BoxId> = Vec::new();
    for &root in roots {
        first_line_chain(tree, root, &mut chain);
        let used = chain.iter().any(|&c| {
            caches
                .get(c.idx())
                .and_then(|k| k.ifc.as_ref())
                .is_some_and(|p| p.pseudo_origin)
        });
        if used || first_line_styled(tree, styles, root, &mut first) {
            stale.extend_from_slice(&chain);
        }
    }
    for c in stale {
        if let Some(k) = caches.get_mut(c.idx()) {
            *k = BoxCache::default();
        }
    }
}

fn live_principal(tree: &BoxTree, n: NodeId) -> Option<BoxId> {
    let b = tree.principal(n)?;
    let x = tree.get(b)?;
    (x.live && x.node == Some(n) && x.pseudo.is_none()).then_some(b)
}

/// Is `n`'s box a container whose children can be rebuilt in place?
fn rebuildable(tree: &BoxTree, n: NodeId) -> Option<BoxId> {
    let b = live_principal(tree, n)?;
    let x = tree.get(b)?;
    match x.kind {
        BoxKind::Block { .. } if x.as_replaced.is_none() => Some(b),
        BoxKind::Table | BoxKind::TableRowGroup | BoxKind::TableRow => Some(b),
        _ => None,
    }
}

pub(crate) fn update(
    tree: &mut BoxTree,
    caches: &mut Vec<BoxCache>,
    doc: &Document,
    styles: &StyleMap,
    images: &ImageResources,
    // Font metrics for form-control intrinsic sizes (box_tree::build).
    text: &dyn ferrite_gfx::TextMeasurer,
    // Elements whose generated content (markers, ::before/::after,
    // counters, quotes) changed: their boxes are stale too.
    generated_changed: &[NodeId],
) -> UpdateResult {
    let Some(root_el) = doc.document_element() else {
        return UpdateResult::NeedFull;
    };
    let Some(root_box) = tree.root else {
        return UpdateResult::NeedFull;
    };
    if tree.get(root_box).and_then(|b| b.node) != Some(root_el) {
        return UpdateResult::NeedFull;
    }
    let mut targets: Vec<NodeId> = Vec::new();
    let mut invalidate: Vec<BoxId> = Vec::new();
    // Does `n`'s parent render its children (has a non-replaced box, or is
    // `display: contents` inside such a parent)?
    let parent_renders = |n: NodeId| -> bool {
        let mut cur = doc.parent(n);
        let mut guard = 0;
        while let Some(p) = cur {
            if let Some(b) = live_principal(tree, p) {
                return tree.get(b).is_some_and(|x| {
                    !matches!(x.kind, BoxKind::Replaced(_)) && x.as_replaced.is_none()
                });
            }
            if styles.get(p).map(|s| s.display()) != Some(Display::Contents) {
                return false;
            }
            cur = doc.parent(p);
            guard += 1;
            if guard > MAX_DEPTH {
                return false;
            }
        }
        false
    };
    // Elements whose style `Arc` changed but whose computed values did not
    // (a full restyle, e.g. after a viewport change, recomputes every
    // style): their boxes take the new `Arc` and stay.
    let mut same = StyleEq::default();
    let mut adopt: Vec<(BoxId, Arc<ComputedStyle>)> = Vec::new();
    // Scan the node arena (cache-friendly, no traversal stack); only nodes
    // whose boxes are stale are examined further.
    let count = u32::try_from(doc.len()).unwrap_or(u32::MAX);
    for i in 1..=count {
        let Some(n) = NodeId::from_u32(i) else {
            continue;
        };
        let node = doc.node(n);
        let flags = node.flags;
        let stale = match &node.data {
            NodeData::Text(_) => {
                flags.contains(NodeFlags::LAYOUT_DIRTY)
                    && (live_principal(tree, n).is_some() || parent_renders(n))
            }
            NodeData::Element(el) => {
                let style = styles.get(n);
                let pb = live_principal(tree, n);
                let mut stale = false;
                match (pb, style) {
                    (Some(b), Some(s)) => {
                        if let Some(x) = tree.get(b) {
                            if !Arc::ptr_eq(&x.style, s) {
                                let keep =
                                    if flags.intersects(RESTYLE_MARKS) || !same.eq(&x.style, s) {
                                        None
                                    } else {
                                        pseudo_boxes_unchanged(tree, b, styles, n, &mut same)
                                    };
                                match keep {
                                    Some(pseudos) => {
                                        adopt.push((b, s.clone()));
                                        adopt.extend(pseudos);
                                    }
                                    None => stale = true,
                                }
                            } else if flags.contains(NodeFlags::LAYOUT_DIRTY) {
                                // The element's style is the same `Arc`; its
                                // pseudo-element styles may not be (the
                                // stylist marks only the element then).
                                match pseudo_boxes_unchanged(tree, b, styles, n, &mut same) {
                                    Some(pseudos) => adopt.extend(pseudos),
                                    None => stale = true,
                                }
                            }
                        }
                        if flags.contains(NodeFlags::LAYOUT_DIRTY) {
                            if el.is_html(&atoms::IMG) || el.is_html(&atoms::INPUT) {
                                stale = true;
                            }
                            invalidate.push(b);
                        }
                        if flags.contains(NodeFlags::CHILDREN_DIRTY) {
                            stale = true;
                        }
                    }
                    (Some(_), None) => stale = true,
                    (None, Some(s)) => {
                        let d = s.display();
                        let hidden_input = el.is_html(&atoms::INPUT)
                            && el
                                .get_attr(&atoms::TYPE)
                                .is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
                        let candidate = (!d.is_none() && !hidden_input && d != Display::Contents)
                            || (d == Display::Contents
                                && flags.contains(NodeFlags::CHILDREN_DIRTY));
                        if candidate && parent_renders(n) {
                            // Gained a box (or a contents element's children changed).
                            stale = true;
                        }
                    }
                    (None, None) => {}
                }
                stale
            }
            _ => false,
        };
        if stale && doc.is_connected(n) {
            targets.push(n);
        }
    }
    for (b, s) in adopt {
        if let Some(x) = tree.boxes.get_mut(b.idx()) {
            x.style = s;
        }
    }
    targets.extend(
        generated_changed
            .iter()
            .copied()
            .filter(|&n| doc.get(n).is_some() && doc.is_connected(n)),
    );
    // A reused old subtree must not contain a stale node (a paint-only
    // style change sets no ancestor bits; a style `Arc` that compared equal
    // was adopted): mark the stale nodes and their ancestors.
    let mut stale_paths: HashSet<NodeId> = HashSet::new();
    for &t in &targets {
        let mut cur = Some(t);
        while let Some(c) = cur {
            if !stale_paths.insert(c) {
                break;
            }
            cur = doc.parent(c);
        }
    }
    if targets.is_empty() {
        for &b in &invalidate {
            clear_cache_upwards(tree, caches, b);
        }
        clear_first_line_scopes(tree, caches, styles, &invalidate);
        return UpdateResult::Done { built: 0 };
    }
    // Map stale nodes to rebuild targets: the node itself when it keeps
    // its box type, else the nearest ancestor with a rebuildable box.
    let mut rebuild: Vec<NodeId> = Vec::new();
    for n in targets {
        let in_place =
            doc.is_element(n) && rebuildable(tree, n).is_some() && same_box_type(tree, styles, n);
        let mut cur = if in_place { Some(n) } else { doc.parent(n) };
        let mut found = None;
        while let Some(c) = cur {
            if doc.is_element(c) && rebuildable(tree, c).is_some() {
                found = Some(c);
                break;
            }
            cur = doc.parent(c);
        }
        match found {
            Some(t) => rebuild.push(t),
            None => return UpdateResult::NeedFull,
        }
    }
    rebuild.sort();
    rebuild.dedup();
    let set: HashSet<NodeId> = rebuild.iter().copied().collect();
    let rebuild: Vec<NodeId> = rebuild
        .into_iter()
        .filter(|&t| !doc.ancestors(t).skip(1).any(|a| set.contains(&a)))
        .collect();
    let mut built = 0u32;
    let mut scopes: Vec<BoxId> = invalidate.clone();
    let mut chain: Vec<BoxId> = Vec::new();
    for t in rebuild {
        let Some(b) = rebuildable(tree, t) else {
            return UpdateResult::NeedFull;
        };
        first_line_chain(tree, b, &mut chain);
        // The old chain below `b` (its box is a root anyway) as one root.
        scopes.extend(chain.get(1).copied());
        let depth = doc.ancestors(t).count();
        let mut builder = Builder::new(doc, styles, images, tree);
        builder.text = Some(text);
        builder.reuse = true;
        builder.stale_paths = Some(&stale_paths);
        builder.rebuild_children(b, t, depth);
        built = built.saturating_add(builder.built);
        if caches.len() < tree.boxes.len() {
            caches.resize(tree.boxes.len(), BoxCache::default());
        }
        clear_cache_upwards(tree, caches, b);
        scopes.push(b);
    }
    for b in invalidate {
        clear_cache_upwards(tree, caches, b);
    }
    clear_first_line_scopes(tree, caches, styles, &scopes);
    UpdateResult::Done { built }
}

/// Dirty bits the stylist sets on an element whose own style, or whose
/// pseudo-elements' styles or boxes, changed.
const RESTYLE_MARKS: NodeFlags =
    NodeFlags(NodeFlags::LAYOUT_DIRTY.0 | NodeFlags::PAINT_DIRTY.0 | NodeFlags::CHILDREN_DIRTY.0);

/// For an element whose own style kept its values: do its pseudo-element
/// boxes stay valid too? Returns the pseudo boxes whose new style to adopt,
/// or `None` to rebuild the element.
///
/// - `::before` / `::after` (the style map only holds those that generate
///   a box): their boxes, among the element box's children or the children
///   of its anonymous children, must exist and keep their values.
/// - An outside `::marker` box must keep its values; without one (a
///   `list-style: none` item) nothing depends on the marker style. Whether
///   there is a marker, and its text, come from the generated-content pass,
///   whose changes rebuild the item.
/// - Elements with `::first-line`, `::first-letter` or `::placeholder`
///   styles, or an inside marker, are rebuilt (conservatively).
///
/// Pseudo boxes that appear or disappear come with `CHILDREN_DIRTY` from
/// the stylist.
fn pseudo_boxes_unchanged(
    tree: &BoxTree,
    b: BoxId,
    styles: &StyleMap,
    n: NodeId,
    same: &mut StyleEq,
) -> Option<Vec<(BoxId, Arc<ComputedStyle>)>> {
    let rebuilt = [
        PseudoElement::FirstLine,
        PseudoElement::FirstLetter,
        PseudoElement::Placeholder,
    ];
    if rebuilt.into_iter().any(|p| styles.pseudo(n, p).is_some()) {
        return None;
    }
    let x = tree.get(b)?;
    let mut adopt = Vec::new();
    for p in [PseudoElement::Before, PseudoElement::After] {
        let Some(ps) = styles.pseudo(n, p) else {
            continue;
        };
        let is_it = |c: BoxId| {
            tree.get(c)
                .is_some_and(|cb| cb.node == Some(n) && cb.pseudo == Some(p))
        };
        let mut found = false;
        for &c in &x.children {
            let Some(cb) = tree.get(c) else {
                continue;
            };
            let candidates: Box<dyn Iterator<Item = BoxId>> = if cb.node.is_none() {
                Box::new(cb.children.iter().copied())
            } else {
                Box::new(std::iter::once(c))
            };
            for k in candidates {
                if !is_it(k) {
                    continue;
                }
                let kb = tree.get(k)?;
                if !(Arc::ptr_eq(&kb.style, ps) || same.eq(&kb.style, ps)) {
                    return None;
                }
                adopt.push((k, ps.clone()));
                found = true;
            }
        }
        if !found {
            return None;
        }
    }
    if let Some(ms) = styles.pseudo(n, PseudoElement::Marker) {
        match x.marker {
            Some(m) => {
                let mb = tree.get(m)?;
                if !(Arc::ptr_eq(&mb.style, ms) || same.eq(&mb.style, ms)) {
                    return None;
                }
                adopt.push((m, ms.clone()));
            }
            None if x.style.inherited.list_style_position == ListStylePosition::Outside => {}
            None => return None,
        }
    }
    Some(adopt)
}

/// Value equality of computed styles, group by group: groups with the same
/// `Arc` are equal without a look, and comparisons of distinct groups are
/// memoized by their addresses (restyles share group `Arc`s widely, e.g.
/// one custom-property map per inheritance chain). Both styles stay alive
/// for the whole update, so the addresses are stable.
#[derive(Default)]
struct StyleEq {
    memo: FxHashMap<(u8, usize, usize), bool>,
}

impl StyleEq {
    fn group<T: PartialEq>(&mut self, tag: u8, a: &Arc<T>, b: &Arc<T>) -> bool {
        if Arc::ptr_eq(a, b) {
            return true;
        }
        let k = (tag, Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
        if let Some(&v) = self.memo.get(&k) {
            return v;
        }
        let v = **a == **b;
        if self.memo.len() < 1 << 16 {
            self.memo.insert(k, v);
        }
        v
    }

    fn eq(&mut self, a: &ComputedStyle, b: &ComputedStyle) -> bool {
        // Exhaustive: a new style group must be compared here too.
        let ComputedStyle {
            font,
            inherited,
            custom,
            box_,
            spacing,
            border,
            background,
            text_reset,
            flex_grid,
            content,
            pseudo,
            // Not a computed value: it only schedules restyles.
            inherits_reset: _,
        } = a;
        *pseudo == b.pseudo
            && self.group(0, font, &b.font)
            && self.group(1, inherited, &b.inherited)
            && self.group(2, custom, &b.custom)
            && self.group(3, box_, &b.box_)
            && self.group(4, spacing, &b.spacing)
            && self.group(5, border, &b.border)
            && self.group(6, background, &b.background)
            && self.group(7, text_reset, &b.text_reset)
            && self.group(8, flex_grid, &b.flex_grid)
            && self.group(9, content, &b.content)
    }
}

/// Does `n`'s new style still produce the same kind of principal box
/// (same display, float and position), so it can be rebuilt in place?
fn same_box_type(tree: &BoxTree, styles: &StyleMap, n: NodeId) -> bool {
    let (Some(b), Some(s)) = (live_principal(tree, n), styles.get(n)) else {
        return false;
    };
    let Some(x) = tree.get(b) else {
        return false;
    };
    x.style.display() == s.display()
        && x.style.box_.float == s.box_.float
        && x.style.box_.position == s.box_.position
        && x.style.box_.overflow_x == s.box_.overflow_x
        && x.style.box_.overflow_y == s.box_.overflow_y
}
