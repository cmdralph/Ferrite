//! Box generation (CSS Display 3 §2, CSS 2.1 §9.2, §17.2.1, HTML §15).
//!
//! The builder walks the DOM once. Inline elements do not get their own
//! container: their descendants are pushed into the enclosing block
//! container's [`Container`] with a stack of open inline boxes, which is
//! what makes block-in-inline splitting (CSS 2.1 §9.2.1.1) a local
//! operation. Recursion follows DOM depth and is capped at [`MAX_DEPTH`];
//! deeper content generates no boxes and is reported to the compat log.

use std::collections::HashSet;
use std::sync::Arc;

use ferrite_css::values::{
    Display, DisplayInside, DisplayInternal, DisplayOutside, Float, WhiteSpaceCollapse,
};
use ferrite_css::{ComputedStyle, PseudoElement, StyleMap};
use ferrite_dom::{Document, Namespace, NodeData, NodeFlags, NodeId, atoms};
use ferrite_gfx::compat::{self, CompatArea};

use super::{BoxId, BoxKind, BoxTree, LayoutBox, Outer, Replaced};
use crate::ImageResources;
use crate::fragment::ReplacedContent;

/// Maximum box-tree depth. Firefox stops reflowing at a few hundred
/// levels; the HTML parser itself caps the tree at 512, so only scripted
/// documents reach this.
pub(crate) const MAX_DEPTH: usize = 1000;

/// Flags that make a node's existing box subtree unusable for reuse.
/// (Style changes are detected by comparing style `Arc`s: layout runs after
/// restyle, so stale style bits carry no information here.)
const ANY_DIRTY: NodeFlags = NodeFlags(
    NodeFlags::CHILDREN_DIRTY.0 | NodeFlags::LAYOUT_DIRTY.0 | NodeFlags::DESCENDANT_LAYOUT_DIRTY.0,
);

pub(crate) struct Builder<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub images: &'a ImageResources,
    pub tree: &'a mut BoxTree,
    /// Reuse the boxes of clean block-level element children (incremental
    /// rebuilds only).
    pub reuse: bool,
    /// Nodes whose boxes, or boxes of whose descendants, are stale (stale
    /// nodes and their ancestors): their old subtrees are never reused.
    pub stale_paths: Option<&'a HashSet<NodeId>>,
    /// Old boxes reused by this build (not to be killed).
    pub reused: Vec<BoxId>,
    pub built: u32,
    depth_reported: bool,
    /// Font metrics for the intrinsic sizes of text inputs and textareas
    /// (their character width, HTML §15.5.6, §15.5.17); `None` falls back
    /// to an approximation. (Set by `LayoutTree::layout` and incremental
    /// rebuilds; added for the Milestone 3 form-control sizing.)
    pub text: Option<&'a dyn ferrite_gfx::TextMeasurer>,
}

/// Children being collected for one block container.
// (pub(crate) for the table and generated-content builders in
// `crate::table::build` and `crate::generated`.)
pub(crate) struct Container {
    pub(crate) style: Arc<ComputedStyle>,
    anon_style: Option<Arc<ComputedStyle>>,
    /// Flex/grid containers (laid out as blocks in M2) blockify children.
    pub(crate) blockify: bool,
    /// Grid containers (crate::grid): every child is block-level.
    pub(crate) grid: bool,
    inline_run: Vec<BoxId>,
    blocks: Vec<BoxId>,
    has_blocks: bool,
    /// Open inline box pieces, innermost last.
    pub(crate) open: Vec<BoxId>,
    /// Anonymous table wrapping misparented table-internal boxes.
    pub(crate) anon_table: Option<BoxId>,
}

impl Container {
    pub(crate) fn new(style: Arc<ComputedStyle>, blockify: bool) -> Self {
        Self {
            style,
            anon_style: None,
            blockify,
            grid: false,
            inline_run: Vec::new(),
            blocks: Vec::new(),
            has_blocks: false,
            open: Vec::new(),
            anon_table: None,
        }
    }
}

impl<'a> Builder<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        styles: &'a StyleMap,
        images: &'a ImageResources,
        tree: &'a mut BoxTree,
    ) -> Self {
        Self {
            doc,
            styles,
            images,
            tree,
            reuse: false,
            stale_paths: None,
            reused: Vec::new(),
            built: 0,
            depth_reported: false,
            text: None,
        }
    }

    pub(crate) fn new_box(
        &mut self,
        node: Option<NodeId>,
        pseudo: Option<PseudoElement>,
        style: Arc<ComputedStyle>,
        kind: BoxKind,
        outer: Outer,
    ) -> BoxId {
        let id = BoxId(u32::try_from(self.tree.boxes.len()).unwrap_or(u32::MAX));
        self.tree.boxes.push(LayoutBox {
            node,
            pseudo,
            style,
            kind,
            outer,
            children: Vec::new(),
            parent: None,
            marker: None,
            as_replaced: None,
            live: true,
            enclosing_inlines: Box::default(),
        });
        self.built = self.built.saturating_add(1);
        let principal = pseudo.is_none()
            && !matches!(
                self.tree.boxes.last().map(|b| &b.kind),
                Some(
                    BoxKind::Text {
                        generated: true,
                        ..
                    } | BoxKind::Inline { first: false, .. }
                )
            );
        if principal && let Some(n) = node {
            self.tree.set_principal(n, id);
        }
        id
    }

    pub(crate) fn set_children(&mut self, parent: BoxId, children: Vec<BoxId>) {
        for &c in &children {
            if let Some(b) = self.tree.boxes.get_mut(c.idx()) {
                b.parent = Some(parent);
            }
        }
        if let Some(b) = self.tree.boxes.get_mut(parent.idx()) {
            b.children = children;
        }
    }

    pub(crate) fn push_child(&mut self, parent: BoxId, child: BoxId) {
        if let Some(b) = self.tree.boxes.get_mut(child.idx()) {
            b.parent = Some(parent);
        }
        if let Some(b) = self.tree.boxes.get_mut(parent.idx()) {
            b.children.push(child);
        }
    }

    pub(crate) fn depth_ok(&mut self, depth: usize) -> bool {
        if depth <= MAX_DEPTH {
            return true;
        }
        if !self.depth_reported {
            self.depth_reported = true;
            compat::report(
                CompatArea::Layout,
                "box tree depth limit",
                "elements nested deeper than 1000 levels generate no boxes",
            );
        }
        false
    }

    /// Build the box tree for the whole document. Returns the root box.
    pub(crate) fn build_root(&mut self) -> Option<BoxId> {
        let root_el = self.doc.document_element()?;
        let style = self.styles.get(root_el)?.clone();
        if style.display().is_none() || style.display() == Display::Contents {
            // `display: contents` on the root computes to `block` per
            // Display 3 §2.8, but with no box of its own we render nothing
            // rather than guess.
            return None;
        }
        // About one box per node (text runs and elements; anonymous boxes
        // roughly balance the nodes without boxes): no step-by-step regrowth
        // of the arena.
        self.tree.boxes.reserve(self.doc.len());
        self.tree.by_node.reserve(self.doc.len() + 1);
        // The root is always block-level and establishes a BFC.
        Some(self.build_element(root_el, &style, Outer::Block, 0))
    }

    /// Rebuild the children (and pseudo/marker boxes) of an existing block
    /// container box generated by `element`.
    pub(crate) fn rebuild_children(&mut self, b: BoxId, element: NodeId, depth: usize) {
        let Some(style) = self.styles.get(element).cloned() else {
            return;
        };
        let kind = self.tree.get(b).map(|x| x.kind.clone());
        let mut old: Vec<BoxId> = self
            .tree
            .get(b)
            .map(|x| x.children.clone())
            .unwrap_or_default();
        if let Some(m) = self.tree.get(b).and_then(|x| x.marker) {
            old.push(m);
        }
        self.reused.clear();
        match kind {
            Some(BoxKind::Block { .. }) => {
                let (children, inline_content, marker) =
                    self.build_contents(element, &style, depth);
                if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                    x.kind = BoxKind::Block { inline_content };
                    x.style = style;
                    x.marker = marker;
                }
                if let Some(m) = marker
                    && let Some(x) = self.tree.boxes.get_mut(m.idx())
                {
                    x.parent = Some(b);
                }
                self.set_children(b, children);
            }
            Some(BoxKind::Table | BoxKind::TableRowGroup | BoxKind::TableRow) => {
                let k = kind.unwrap_or(BoxKind::Table);
                let children = self.build_table_children(element, &style, &k, depth);
                if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                    x.style = style;
                }
                self.set_children(b, children);
            }
            _ => {}
        }
        let keep: std::collections::HashSet<BoxId> = self.reused.iter().copied().collect();
        for o in old {
            self.tree.kill_subtree(o, &|id| keep.contains(&id));
        }
    }

    /// Create the principal box of a non-inline-flow element and its
    /// descendants.
    pub(crate) fn build_element(
        &mut self,
        node: NodeId,
        style: &Arc<ComputedStyle>,
        outer: Outer,
        depth: usize,
    ) -> BoxId {
        if let Some(r) = self.replaced(node, style) {
            return match r {
                ReplacedOrAlt::Replaced(rep) => self.new_box(
                    Some(node),
                    None,
                    style.clone(),
                    BoxKind::Replaced(rep),
                    outer,
                ),
                ReplacedOrAlt::SizedAlt(alt) => {
                    let b = self.new_box(
                        Some(node),
                        None,
                        style.clone(),
                        BoxKind::Block {
                            inline_content: true,
                        },
                        outer,
                    );
                    if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                        x.as_replaced = Some(ReplacedContent::BrokenImage);
                    }
                    if let Some(alt) = alt {
                        let t = self.new_box(
                            Some(node),
                            None,
                            style.clone(),
                            BoxKind::Text {
                                text: alt,
                                generated: true,
                            },
                            Outer::Inline,
                        );
                        self.set_children(b, vec![t]);
                    }
                    b
                }
                ReplacedOrAlt::Label(label) => {
                    let b = self.new_box(
                        Some(node),
                        None,
                        style.clone(),
                        BoxKind::Block {
                            inline_content: true,
                        },
                        outer,
                    );
                    let t = self.new_box(
                        Some(node),
                        None,
                        style.clone(),
                        BoxKind::Text {
                            text: label,
                            generated: true,
                        },
                        Outer::Inline,
                    );
                    self.set_children(b, vec![t]);
                    b
                }
                ReplacedOrAlt::InlineAlt(_) | ReplacedOrAlt::Nothing => {
                    // Only reached for block-level/floated unavailable images
                    // without dimensions: an empty block (no alt to show
                    // inline at block level is simpler than guessing).
                    let b = self.new_box(
                        Some(node),
                        None,
                        style.clone(),
                        BoxKind::Block {
                            inline_content: true,
                        },
                        outer,
                    );
                    if let ReplacedOrAlt::InlineAlt(alt) = r {
                        let t = self.new_box(
                            Some(node),
                            None,
                            style.clone(),
                            BoxKind::Text {
                                text: alt,
                                generated: true,
                            },
                            Outer::Inline,
                        );
                        self.set_children(b, vec![t]);
                    }
                    b
                }
            };
        }
        match style.display() {
            Display::Normal {
                inside: DisplayInside::Table,
                ..
            } => {
                let b = self.new_box(Some(node), None, style.clone(), BoxKind::Table, outer);
                let children = self.build_table_children(node, style, &BoxKind::Table, depth);
                self.set_children(b, children);
                b
            }
            Display::Internal(
                DisplayInternal::TableRowGroup
                | DisplayInternal::TableHeaderGroup
                | DisplayInternal::TableFooterGroup,
            ) if outer == Outer::TableInternal => {
                let b = self.new_box(
                    Some(node),
                    None,
                    style.clone(),
                    BoxKind::TableRowGroup,
                    outer,
                );
                let children =
                    self.build_table_children(node, style, &BoxKind::TableRowGroup, depth);
                self.set_children(b, children);
                b
            }
            Display::Internal(DisplayInternal::TableRow) if outer == Outer::TableInternal => {
                let b = self.new_box(Some(node), None, style.clone(), BoxKind::TableRow, outer);
                let children = self.build_table_children(node, style, &BoxKind::TableRow, depth);
                self.set_children(b, children);
                b
            }
            Display::Internal(DisplayInternal::TableColumn) if outer == Outer::TableInternal => {
                self.new_box(Some(node), None, style.clone(), BoxKind::TableColumn, outer)
            }
            Display::Internal(DisplayInternal::TableColumnGroup)
                if outer == Outer::TableInternal =>
            {
                let b = self.new_box(
                    Some(node),
                    None,
                    style.clone(),
                    BoxKind::TableColumnGroup,
                    outer,
                );
                let mut cols = Vec::new();
                for c in self.doc.children(node) {
                    if let Some(cs) = self.styles.get(c).cloned()
                        && cs.display() == Display::Internal(DisplayInternal::TableColumn)
                    {
                        cols.push(self.new_box(
                            Some(c),
                            None,
                            cs,
                            BoxKind::TableColumn,
                            Outer::TableInternal,
                        ));
                    }
                }
                self.set_children(b, cols);
                b
            }
            display => {
                if let Display::Normal {
                    inside: DisplayInside::Ruby,
                    ..
                } = display
                {
                    compat::report(
                        CompatArea::Layout,
                        "display: ruby (laid out as inline)",
                        "ruby layout is not implemented",
                    );
                }
                let b = self.new_box(
                    Some(node),
                    None,
                    style.clone(),
                    BoxKind::Block {
                        inline_content: true,
                    },
                    outer,
                );
                let (children, inline_content, marker) = self.build_contents(node, style, depth);
                if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                    x.kind = BoxKind::Block { inline_content };
                    x.marker = marker;
                }
                if let Some(m) = marker
                    && let Some(x) = self.tree.boxes.get_mut(m.idx())
                {
                    x.parent = Some(b);
                }
                self.set_children(b, children);
                b
            }
        }
    }

    /// Children of a block container generated by `element`. Returns the
    /// children, whether they are inline-level, and an outside marker.
    fn build_contents(
        &mut self,
        element: NodeId,
        style: &Arc<ComputedStyle>,
        depth: usize,
    ) -> (Vec<BoxId>, bool, Option<BoxId>) {
        let blockify = matches!(
            style.display(),
            Display::Normal {
                inside: DisplayInside::Flex | DisplayInside::Grid,
                ..
            }
        );
        let mut cont = Container::new(style.clone(), blockify);
        cont.grid = matches!(
            style.display(),
            Display::Normal {
                inside: DisplayInside::Grid,
                ..
            }
        );
        // List marker and ::before/::after: contents resolved by the
        // generated-content pass (crate::generated).
        let marker = if let Display::Normal {
            list_item: true, ..
        } = style.display()
        {
            self.build_marker(&mut cont, element, style)
        } else {
            None
        };
        self.build_pseudo(&mut cont, element, PseudoElement::Before, depth + 1);
        let mut child = self.doc.first_child(element);
        while let Some(c) = child {
            self.handle(&mut cont, c, style, depth + 1);
            child = self.doc.next_sibling(c);
        }
        self.build_pseudo(&mut cont, element, PseudoElement::After, depth + 1);
        let (children, inline) = self.finish(&mut cont);
        (children, inline, marker)
    }

    fn anon_block_style(&self, cont: &mut Container) -> Arc<ComputedStyle> {
        cont.anon_style
            .get_or_insert_with(|| Arc::new(ComputedStyle::anonymous(&cont.style, Display::BLOCK)))
            .clone()
    }

    pub(crate) fn push_inline(&mut self, cont: &mut Container, b: BoxId) {
        cont.anon_table = None;
        if let Some(&top) = cont.open.last() {
            self.push_child(top, b);
        } else {
            cont.inline_run.push(b);
        }
    }

    pub(crate) fn push_out_of_flow(&mut self, cont: &mut Container, b: BoxId) {
        if cont.grid && cont.open.is_empty() {
            // Children of a grid container: floats are grid items (`float`
            // does not apply, CSS Grid 2 §6.1) and absolutely positioned
            // children stay children (§10.2); both end a run of text.
            self.flush_inline(cont);
            cont.blocks.push(b);
            cont.has_blocks = true;
            return;
        }
        if let Some(&top) = cont.open.last() {
            self.push_child(top, b);
        } else if cont.inline_run.is_empty() && cont.has_blocks {
            cont.blocks.push(b);
        } else if is_flex(&cont.style) {
            // A flex container's out-of-flow children are not part of an
            // anonymous item: they end the current text run (CSS Flexbox 1
            // §4, §4.1).
            self.flush_inline(cont);
            cont.blocks.push(b);
            cont.has_blocks = true;
        } else {
            cont.inline_run.push(b);
        }
    }

    pub(crate) fn push_block(&mut self, cont: &mut Container, b: BoxId) {
        if !cont.open.is_empty() {
            // Block-in-inline (CSS 2.1 §9.2.1.1): close the open inline
            // pieces, flush them into an anonymous block, add the block,
            // and continue with fresh pieces of the same inline boxes.
            for &p in &cont.open {
                if let Some(x) = self.tree.boxes.get_mut(p.idx())
                    && let BoxKind::Inline { last, .. } = &mut x.kind
                {
                    *last = false;
                }
            }
            self.flush_inline(cont);
            if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                x.enclosing_inlines = cont.open.clone().into_boxed_slice();
            }
            cont.blocks.push(b);
            cont.has_blocks = true;
            let old = std::mem::take(&mut cont.open);
            let mut parent: Option<BoxId> = None;
            for p in old {
                let (node, pseudo, style) = match self.tree.get(p) {
                    Some(x) => (x.node, x.pseudo, x.style.clone()),
                    None => continue,
                };
                let n = self.new_box(
                    node,
                    pseudo,
                    style,
                    BoxKind::Inline {
                        first: false,
                        last: true,
                    },
                    Outer::Inline,
                );
                match parent {
                    Some(pp) => self.push_child(pp, n),
                    None => cont.inline_run.push(n),
                }
                parent = Some(n);
                cont.open.push(n);
            }
        } else {
            self.flush_inline(cont);
            if let Some(x) = self.tree.boxes.get_mut(b.idx())
                && !x.enclosing_inlines.is_empty()
            {
                // A reused box that is no longer inside inline boxes.
                x.enclosing_inlines = Box::default();
            }
            cont.blocks.push(b);
            cont.has_blocks = true;
        }
    }

    fn flush_inline(&mut self, cont: &mut Container) {
        if cont.inline_run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut cont.inline_run);
        // In a flex container a run of only document white space is not
        // rendered, whatever `white-space` says (CSS Flexbox 1 §4).
        let flex = is_flex(&cont.style);
        let only_ws_and_oof = run.iter().all(|&b| match self.tree.get(b) {
            Some(x) => match &x.kind {
                BoxKind::Text { text, .. } if flex => text
                    .bytes()
                    .all(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')),
                BoxKind::Text { text, .. } => is_collapsible_ws(text, &x.style),
                _ => matches!(x.outer, Outer::Float | Outer::Abspos),
            },
            None => true,
        });
        if only_ws_and_oof {
            for b in run {
                let oof = self
                    .tree
                    .get(b)
                    .is_some_and(|x| matches!(x.outer, Outer::Float | Outer::Abspos));
                if oof {
                    cont.blocks.push(b);
                } else if let Some(x) = self.tree.boxes.get_mut(b.idx()) {
                    x.live = false;
                    self.tree.dead += 1;
                }
            }
            return;
        }
        let style = self.anon_block_style(cont);
        let anon = self.new_box(
            None,
            None,
            style,
            BoxKind::Block {
                inline_content: true,
            },
            Outer::Block,
        );
        self.set_children(anon, run);
        cont.blocks.push(anon);
    }

    pub(crate) fn finish(&mut self, cont: &mut Container) -> (Vec<BoxId>, bool) {
        // Grid containers hold only grid items: inline content becomes
        // anonymous grid items even with no block-level siblings (CSS Grid
        // 2 §6). A flex container's contiguous inline content is an
        // anonymous flex item (CSS Flexbox 1 §4), even when it is all its
        // content.
        if cont.grid && !cont.inline_run.is_empty() {
            cont.has_blocks = true;
        }
        if !cont.has_blocks && !is_flex(&cont.style) {
            return (std::mem::take(&mut cont.inline_run), true);
        }
        self.flush_inline(cont);
        (std::mem::take(&mut cont.blocks), false)
    }

    /// Generate boxes for one DOM child.
    pub(crate) fn handle(
        &mut self,
        cont: &mut Container,
        node: NodeId,
        parent_style: &Arc<ComputedStyle>,
        depth: usize,
    ) {
        if !self.depth_ok(depth) {
            return;
        }
        let doc = self.doc;
        match &doc.node(node).data {
            NodeData::Text(s) => {
                if s.is_empty() {
                    return;
                }
                // White space between two misparented table parts belongs
                // to their anonymous table and is dropped (crate::table::build).
                if cont.anon_table.is_some()
                    && crate::table::build::is_ws_only(s)
                    && self.table_part_follows(node, false)
                {
                    return;
                }
                let b = self.new_box(
                    Some(node),
                    None,
                    parent_style.clone(),
                    BoxKind::Text {
                        text: Arc::from(s.as_str()),
                        generated: false,
                    },
                    Outer::Inline,
                );
                self.push_inline(cont, b);
            }
            NodeData::Element(el) => {
                let Some(style) = self.styles.get(node).cloned() else {
                    return;
                };
                // Replaced elements never get table-internal boxes
                // (crate::table::build).
                let style = self.replaced_internal_as_inline(node, style);
                let display = style.display();
                if display.is_none() {
                    return;
                }
                let is_html = el.name.ns == Namespace::Html;
                let local = el.local_name().clone();
                if is_html
                    && local == atoms::INPUT
                    && el
                        .get_attr(&atoms::TYPE)
                        .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
                {
                    return;
                }
                if is_html && local == atoms::BR {
                    let b =
                        self.new_box(Some(node), None, style, BoxKind::LineBreak, Outer::Inline);
                    self.push_inline(cont, b);
                    return;
                }
                if is_html && local == atoms::WBR {
                    let b =
                        self.new_box(Some(node), None, style, BoxKind::WordBreak, Outer::Inline);
                    self.push_inline(cont, b);
                    return;
                }
                if display == Display::Contents {
                    // Display 3 §2.8: replaced and form elements with
                    // `display: contents` generate no boxes at all.
                    if is_unusual_for_contents(&local, is_html) {
                        return;
                    }
                    self.build_pseudo(cont, node, PseudoElement::Before, depth);
                    let mut child = doc.first_child(node);
                    while let Some(c) = child {
                        self.handle(cont, c, &style, depth + 1);
                        child = doc.next_sibling(c);
                    }
                    self.build_pseudo(cont, node, PseudoElement::After, depth);
                    return;
                }
                let outer = classify(&style, cont.blockify);
                // Reuse a clean block-level subtree from the previous tree.
                if self.reuse
                    && matches!(outer, Outer::Block | Outer::Float | Outer::Abspos)
                    && !doc.node(node).flags.intersects(ANY_DIRTY)
                    && !self.stale_paths.is_some_and(|s| s.contains(&node))
                    && let Some(old) = self.tree.principal(node)
                    && let Some(ob) = self.tree.get(old)
                    && ob.live
                    && ob.outer == outer
                    && Arc::ptr_eq(&ob.style, &style)
                {
                    self.reused.push(old);
                    match outer {
                        Outer::Block => self.push_block(cont, old),
                        _ => self.push_out_of_flow(cont, old),
                    }
                    return;
                }
                match outer {
                    Outer::Inline => {
                        let replaced = self.replaced(node, &style);
                        let atomic = replaced.is_some()
                            || !matches!(
                                display,
                                Display::Normal {
                                    inside: DisplayInside::Flow | DisplayInside::Ruby,
                                    ..
                                }
                            );
                        match replaced {
                            Some(ReplacedOrAlt::InlineAlt(alt)) => {
                                let b = self.new_box(
                                    Some(node),
                                    None,
                                    style.clone(),
                                    BoxKind::Inline {
                                        first: true,
                                        last: true,
                                    },
                                    Outer::Inline,
                                );
                                let t = self.new_box(
                                    Some(node),
                                    None,
                                    style,
                                    BoxKind::Text {
                                        text: alt,
                                        generated: true,
                                    },
                                    Outer::Inline,
                                );
                                self.set_children(b, vec![t]);
                                self.push_inline(cont, b);
                            }
                            Some(ReplacedOrAlt::Nothing) => {
                                let b = self.new_box(
                                    Some(node),
                                    None,
                                    style,
                                    BoxKind::Inline {
                                        first: true,
                                        last: true,
                                    },
                                    Outer::Inline,
                                );
                                self.push_inline(cont, b);
                            }
                            _ if atomic => {
                                let b = self.build_element(node, &style, Outer::Inline, depth);
                                self.push_inline(cont, b);
                            }
                            _ => {
                                let b = self.new_box(
                                    Some(node),
                                    None,
                                    style.clone(),
                                    BoxKind::Inline {
                                        first: true,
                                        last: true,
                                    },
                                    Outer::Inline,
                                );
                                self.push_inline(cont, b);
                                cont.open.push(b);
                                self.build_pseudo(cont, node, PseudoElement::Before, depth);
                                let mut child = doc.first_child(node);
                                while let Some(c) = child {
                                    self.handle(cont, c, &style, depth + 1);
                                    child = doc.next_sibling(c);
                                }
                                self.build_pseudo(cont, node, PseudoElement::After, depth);
                                cont.open.pop();
                            }
                        }
                    }
                    Outer::Block => {
                        cont.anon_table = None;
                        let b = self.build_element(node, &style, Outer::Block, depth);
                        self.push_block(cont, b);
                    }
                    Outer::Float | Outer::Abspos => {
                        let b = self.build_element(node, &style, outer, depth);
                        self.push_out_of_flow(cont, b);
                    }
                    Outer::TableInternal | Outer::OutsideMarker => {
                        // Misparented table-internal box: wrap runs of them
                        // in an anonymous table (CSS 2.1 §17.2.1 rule 3,
                        // crate::table::build).
                        self.misparented_table_part(cont, node, &style, depth);
                    }
                }
            }
            _ => {}
        }
    }

    /// Is `node` a replaced element (for `crate::table::build`)?
    pub(crate) fn is_replaced(&self, node: NodeId, style: &ComputedStyle) -> bool {
        self.replaced(node, style).is_some()
    }

    /// Replaced-element handling for HTML elements (HTML §15.4, §15.5).
    fn replaced(&self, node: NodeId, style: &ComputedStyle) -> Option<ReplacedOrAlt> {
        let el = self.doc.element(node)?;
        let local = el.local_name();
        if el.name.ns == Namespace::Svg {
            if *local != atoms::SVG {
                return None;
            }
            compat::report(
                CompatArea::Layout,
                "inline <svg> (placeholder box)",
                "SVG rendering is not implemented; the box is sized only",
            );
            let w = el.get_attr(&atoms::WIDTH).and_then(parse_px);
            let h = el.get_attr(&atoms::HEIGHT).and_then(parse_px);
            let ratio = el.get_attr(&atoms::VIEWBOX).and_then(viewbox_ratio);
            return Some(ReplacedOrAlt::Replaced(Box::new(Replaced {
                natural_width: w.or(if ratio.is_none() { Some(300.0) } else { None }),
                natural_height: h.or(if ratio.is_none() { Some(150.0) } else { None }),
                natural_ratio: ratio.or_else(|| match (w, h) {
                    (Some(w), Some(h)) if h > 0.0 => Some(w / h),
                    _ => None,
                }),
                content: ReplacedContent::BrokenImage,
            })));
        }
        if el.name.ns != Namespace::Html {
            return None;
        }
        let fs = style.font_size();
        let fixed = |w: f32, h: f32, content: ReplacedContent| {
            Some(ReplacedOrAlt::Replaced(Box::new(Replaced {
                natural_width: Some(w),
                natural_height: Some(h),
                natural_ratio: if h > 0.0 { Some(w / h) } else { None },
                content,
            })))
        };
        let control = |w: f32, h: f32| {
            Some(ReplacedOrAlt::Replaced(Box::new(Replaced {
                natural_width: Some(w),
                natural_height: Some(h),
                natural_ratio: None,
                content: ReplacedContent::FormControl,
            })))
        };
        // Approximate average character width and line height of the
        // control font (browsers use the font's average advance).
        let ch = fs * 0.55;
        let line = fs * 1.2;
        // Text inputs and textareas: the average character width of their
        // font, the `ch` unit's advance of "0" (HTML §15.5.6 converting a
        // character width to pixels: (size - 1) × avg + max, with the
        // maximum taken as the average).
        let avg = self
            .text
            .map(|t| {
                t.metrics(t.resolve_font(&style.font.descriptor()), fs)
                    .zero_advance
            })
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(ch);
        match local.as_str() {
            "img" => {
                if let Some(img) = self.images.by_node.get(&node) {
                    let (w, h) = (img.width as f32, img.height as f32);
                    return Some(ReplacedOrAlt::Replaced(Box::new(Replaced {
                        natural_width: Some(w),
                        natural_height: Some(h),
                        natural_ratio: if w > 0.0 && h > 0.0 {
                            Some(w / h)
                        } else {
                            None
                        },
                        content: ReplacedContent::Image {
                            key: img.key,
                            dest: ferrite_gfx::Rect::ZERO,
                        },
                    })));
                }
                // HTML §15.4.4: an image that is not available renders its
                // alt text, inline, unless the author gave it dimensions.
                let alt = el
                    .get_attr(&atoms::ALT)
                    .map(str::trim)
                    .filter(|a| !a.is_empty());
                let sized = matches!(style.box_.width, ferrite_css::values::Size::Length(_))
                    && matches!(style.box_.height, ferrite_css::values::Size::Length(_));
                Some(if sized {
                    ReplacedOrAlt::SizedAlt(alt.map(Arc::from))
                } else if let Some(a) = alt {
                    ReplacedOrAlt::InlineAlt(Arc::from(a))
                } else {
                    ReplacedOrAlt::Nothing
                })
            }
            "iframe" => {
                compat::report(
                    CompatArea::Layout,
                    "<iframe> (placeholder box)",
                    "iframes render in M10",
                );
                fixed(
                    300.0,
                    150.0,
                    ReplacedContent::Iframe {
                        frame_id: u64::from(node.to_u32()),
                    },
                )
            }
            "canvas" => {
                let w = el
                    .get_attr(&atoms::WIDTH)
                    .and_then(parse_uint)
                    .unwrap_or(300.0);
                let h = el
                    .get_attr(&atoms::HEIGHT)
                    .and_then(parse_uint)
                    .unwrap_or(150.0);
                fixed(w, h, ReplacedContent::Canvas { key: None })
            }
            // HTML §4.8.7 / §15.4.1: an `<object>` that does not represent
            // an image or a content navigable (no `data`, or a plugin type:
            // plugins are not supported) represents its children and is an
            // ordinary element.
            "object" if object_is_fallback(el) => {
                if el.get_attr(&atoms::DATA).is_some() {
                    compat::report(
                        CompatArea::Layout,
                        "<object> plugin content (fallback rendered)",
                        el.get_attr(&atoms::TYPE).unwrap_or(""),
                    );
                }
                None
            }
            "video" | "embed" | "object" => {
                compat::report(
                    CompatArea::Layout,
                    "<video>/<embed>/<object> (placeholder box)",
                    local.as_str(),
                );
                let w = el
                    .get_attr(&atoms::WIDTH)
                    .and_then(parse_px)
                    .unwrap_or(300.0);
                let h = el
                    .get_attr(&atoms::HEIGHT)
                    .and_then(parse_px)
                    .unwrap_or(150.0);
                fixed(w, h, ReplacedContent::BrokenImage)
            }
            "input" => {
                let ty = el
                    .get_attr(&atoms::TYPE)
                    .map(|t| t.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                match ty.as_str() {
                    "checkbox" | "radio" => control(13.0, 13.0),
                    "range" => control(129.0, 16.0),
                    "color" => control(50.0, 27.0),
                    "submit" | "reset" | "button" => {
                        let label = el
                            .get_attr(&atoms::VALUE)
                            .map(str::to_owned)
                            .unwrap_or_else(|| match ty.as_str() {
                                "submit" => "Submit".to_owned(),
                                "reset" => "Reset".to_owned(),
                                _ => String::new(),
                            });
                        Some(ReplacedOrAlt::Label(Arc::from(if label.is_empty() {
                            "\u{a0}"
                        } else {
                            label.as_str()
                        })))
                    }
                    "image" => {
                        if let Some(img) = self.images.by_node.get(&node) {
                            fixed(
                                img.width as f32,
                                img.height as f32,
                                ReplacedContent::Image {
                                    key: img.key,
                                    dest: ferrite_gfx::Rect::ZERO,
                                },
                            )
                        } else {
                            control(0.0, 0.0)
                        }
                    }
                    "file" => control(ch * 30.0, line),
                    // Text-entry states: `size` characters wide (§15.5.6,
                    // default 20), the control's natural width.
                    _ => {
                        let size = el
                            .get_attr(&atoms::SIZE)
                            .and_then(parse_uint)
                            .filter(|s| *s > 0.0)
                            .unwrap_or(20.0)
                            .min(10_000.0);
                        control(size * avg, line)
                    }
                }
            }
            "textarea" => {
                let cols = el
                    .get_attr(&atoms::COLS)
                    .and_then(parse_uint)
                    .filter(|s| *s > 0.0)
                    .unwrap_or(20.0)
                    .min(10_000.0);
                let rows = el
                    .get_attr(&atoms::ROWS)
                    .and_then(parse_uint)
                    .filter(|s| *s > 0.0)
                    .unwrap_or(2.0)
                    .min(10_000.0);
                // §15.5.17: the textarea effective width (`cols`
                // characters; no scroll bar is drawn) and height (`rows`
                // lines), as its natural size.
                control(cols * avg, rows * line)
            }
            "select" => {
                // Width of the longest option label plus the drop-down arrow.
                let mut longest = 0usize;
                for d in self.doc.descendants(node) {
                    if self.doc.is_html_element(d, &atoms::OPTION) {
                        longest = longest.max(self.doc.text_content(d).trim().chars().count());
                    }
                }
                control((longest.min(500) as f32) * ch + 20.0, line)
            }
            "meter" => control(fs * 5.0, fs),
            "progress" => control(fs * 10.0, fs),
            _ => None,
        }
    }
}

/// Does this `<object>` fall back to its children (HTML §4.8.7): no
/// `data`, or a `type` that is neither an image nor a document type (a
/// plugin, which Ferrite does not support)?
fn object_is_fallback(el: &ferrite_dom::ElementData) -> bool {
    let data = el.get_attr(&atoms::DATA).map(str::trim).unwrap_or("");
    if data.is_empty() {
        return true;
    }
    let Some(ty) = el.get_attr(&atoms::TYPE) else {
        return false;
    };
    let ty = ty.trim().to_ascii_lowercase();
    let essence = ty.split(';').next().unwrap_or("").trim();
    !(essence.is_empty()
        || essence.starts_with("image/")
        || essence == "text/html"
        || essence.ends_with("+xml")
        || essence.ends_with("/xml"))
}

enum ReplacedOrAlt {
    Replaced(Box<Replaced>),
    /// Unavailable image with author dimensions: a sized box with the alt
    /// text inside.
    SizedAlt(Option<Arc<str>>),
    /// Unavailable image without dimensions: its alt text, inline.
    InlineAlt(Arc<str>),
    /// Unavailable image representing nothing: an empty inline.
    Nothing,
    /// `<input type=submit|reset|button>`: an inline-block with a label.
    Label(Arc<str>),
}

/// Outer display classification (CSS Display 3 §2.1, CSS 2.1 §9.7).
/// A flex container (`flex` / `inline-flex`), whose inline content forms
/// anonymous flex items.
fn is_flex(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Normal {
            inside: DisplayInside::Flex,
            ..
        }
    )
}

pub(crate) fn classify(style: &ComputedStyle, blockify: bool) -> Outer {
    if style.box_.position.is_absolutely_positioned() {
        return Outer::Abspos;
    }
    if style.box_.float != Float::None {
        return Outer::Float;
    }
    match style.display() {
        Display::Normal {
            outside: DisplayOutside::Inline,
            ..
        } => {
            if blockify {
                Outer::Block
            } else {
                Outer::Inline
            }
        }
        Display::Normal {
            outside: DisplayOutside::RunIn,
            ..
        } => {
            compat::report(
                CompatArea::Layout,
                "display: run-in (laid out as block)",
                "run-in boxes are not implemented",
            );
            Outer::Block
        }
        Display::Internal(DisplayInternal::TableCaption)
        | Display::Internal(
            DisplayInternal::TableCell
            | DisplayInternal::TableRow
            | DisplayInternal::TableRowGroup
            | DisplayInternal::TableHeaderGroup
            | DisplayInternal::TableFooterGroup
            | DisplayInternal::TableColumn
            | DisplayInternal::TableColumnGroup,
        ) => {
            if blockify {
                Outer::Block
            } else {
                Outer::TableInternal
            }
        }
        Display::Internal(_) => Outer::Inline,
        _ => Outer::Block,
    }
}

/// True when `text` consists only of white space that `white-space`
/// collapses away between blocks (CSS Text 3 §4.1.1).
pub(crate) fn is_collapsible_ws(text: &str, style: &ComputedStyle) -> bool {
    match style.inherited.white_space_collapse {
        WhiteSpaceCollapse::Collapse => text
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')),
        WhiteSpaceCollapse::PreserveBreaks => text
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\x0c')),
        _ => false,
    }
}

fn is_unusual_for_contents(local: &ferrite_dom::Atom, is_html: bool) -> bool {
    is_html
        && matches!(
            local.as_str(),
            "img"
                | "input"
                | "textarea"
                | "select"
                | "button"
                | "iframe"
                | "canvas"
                | "video"
                | "audio"
                | "object"
                | "embed"
                | "meter"
                | "progress"
                | "br"
                | "wbr"
                | "legend"
                | "fieldset"
        )
}

/// HTML "rules for parsing dimension values" (simplified: leading number,
/// percentages ignored).
fn parse_px(s: &str) -> Option<f32> {
    let s = s.trim();
    if s.ends_with('%') {
        return None;
    }
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let v: f32 = s.get(..end)?.parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| v.min(crate::style::MAX_LENGTH))
}

/// HTML "rules for parsing non-negative integers".
fn parse_uint(s: &str) -> Option<f32> {
    let s = s.trim();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let v: u64 = s.get(..end)?.parse().ok()?;
    Some((v as f32).min(crate::style::MAX_LENGTH))
}

fn viewbox_ratio(s: &str) -> Option<f32> {
    let v: Vec<f32> = s
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    match v.as_slice() {
        [_, _, w, h] if *w > 0.0 && *h > 0.0 && w.is_finite() && h.is_finite() => Some(w / h),
        _ => None,
    }
}
