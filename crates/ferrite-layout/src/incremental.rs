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
//!    The walk compares pointers only, so it costs well under a millisecond
//!    for 50k elements.
//! 2. Each stale node maps to a *rebuild target*: the nearest element whose
//!    principal box is a block container (or table part) that keeps its
//!    box type. Its children are rebuilt by the box builder, reusing the
//!    box subtrees of clean block-level children unchanged.
//! 3. The caches of rebuilt boxes and of every box-tree ancestor of a stale
//!    or `LAYOUT_DIRTY` node are cleared, so layout recomputes exactly the
//!    paths from changed boxes to the root while reusing the cached
//!    fragments of everything else.
//!
//! When too much changed (the root, or more garbage than live boxes) the
//! caller does a full rebuild instead.

use std::collections::HashSet;
use std::sync::Arc;

use ferrite_css::StyleMap;
use ferrite_css::values::Display;
use ferrite_dom::{Document, NodeData, NodeFlags, NodeId, atoms};

use crate::ImageResources;
use crate::box_tree::build::{Builder, MAX_DEPTH};
use crate::box_tree::{BoxId, BoxKind, BoxTree};
use crate::flow::BoxCache;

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
    // (target element, rebuild in place)
    let mut targets: Vec<NodeId> = Vec::new();
    let mut invalidate: Vec<BoxId> = Vec::new();
    // Explicit stack: (node, depth).
    let mut stack: Vec<(NodeId, usize)> = vec![(root_el, 0)];
    while let Some((n, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let node = doc.node(n);
        let flags = node.flags;
        match &node.data {
            NodeData::Text(_) => {
                if flags.contains(NodeFlags::LAYOUT_DIRTY) {
                    targets.push(n);
                }
            }
            NodeData::Element(el) => {
                let style = styles.get(n);
                let pb = live_principal(tree, n);
                let display = style.map(|s| s.display());
                let mut stale = flags.contains(NodeFlags::CHILDREN_DIRTY);
                match (pb, style) {
                    (Some(b), Some(s)) => {
                        if tree.get(b).is_some_and(|x| !Arc::ptr_eq(&x.style, s)) {
                            stale = true;
                        }
                        if flags.contains(NodeFlags::LAYOUT_DIRTY) {
                            if el.is_html(&atoms::IMG) || el.is_html(&atoms::INPUT) {
                                stale = true;
                            }
                            invalidate.push(b);
                        }
                    }
                    (Some(_), None) => stale = true,
                    (None, Some(s)) => {
                        let d = s.display();
                        let hidden_input = el.is_html(&atoms::INPUT)
                            && el
                                .get_attr(&atoms::TYPE)
                                .is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
                        if !d.is_none() && d != Display::Contents && !hidden_input {
                            // Gained a box (or never had one because of an
                            // ancestor we do not descend into).
                            stale = true;
                        }
                    }
                    (None, None) => {}
                }
                if stale {
                    targets.push(n);
                    continue;
                }
                // Descend only where boxes exist (or display: contents).
                let descend = match pb {
                    Some(b) => {
                        !matches!(tree.get(b).map(|x| &x.kind), Some(BoxKind::Replaced(_)))
                            && tree.get(b).is_some_and(|x| x.as_replaced.is_none())
                    }
                    None => display == Some(Display::Contents),
                };
                if descend {
                    let mut c = doc.first_child(n);
                    while let Some(ch) = c {
                        stack.push((ch, depth + 1));
                        c = doc.next_sibling(ch);
                    }
                }
            }
            _ => {}
        }
    }
    if targets.is_empty() {
        for b in invalidate {
            clear_cache_upwards(tree, caches, b);
        }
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
    for t in rebuild {
        let Some(b) = rebuildable(tree, t) else {
            return UpdateResult::NeedFull;
        };
        let depth = doc.ancestors(t).count();
        let mut builder = Builder::new(doc, styles, images, tree);
        builder.reuse = true;
        builder.rebuild_children(b, t, depth);
        built = built.saturating_add(builder.built);
        if caches.len() < tree.boxes.len() {
            caches.resize(tree.boxes.len(), BoxCache::default());
        }
        clear_cache_upwards(tree, caches, b);
    }
    for b in invalidate {
        clear_cache_upwards(tree, caches, b);
    }
    UpdateResult::Done { built }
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
