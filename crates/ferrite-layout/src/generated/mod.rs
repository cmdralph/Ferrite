//! Generated content: list markers, `::before`/`::after` boxes, counters
//! and quotes (CSS Lists 3, CSS Generated Content 3, CSS Pseudo 4, CSS
//! Counter Styles 3, CSS 2.1 §12).
//!
//! # Pipeline
//!
//! 1. Before boxes are built, [`Generated::update`] runs the
//!    generated-content pass ([`counters`]) over the DOM in tree order when
//!    the document changed since the last layout. It resolves counters
//!    (`counter-reset`/`-increment`/`-set`, the implicit `list-item`
//!    counter, HTML `<ol reversed>`), quote depths and every
//!    `::before`/`::after`/`::marker` `content` into [`Piece`]s, and
//!    returns the elements whose generated content changed so incremental
//!    layout rebuilds their boxes.
//! 2. The box builder asks for the pieces: `Builder::build_marker` creates
//!    the `::marker` box of a list item (outside: attached to the list
//!    item's box as `LayoutBox::marker`; inside: an inline box at the start
//!    of its content), `Builder::build_pseudo` the `::before`/`::after`
//!    boxes (inline, block, floated or absolutely positioned per their
//!    `display`, `float` and `position`; table parts get anonymous table
//!    wrappers, CSS 2.1 §17.2.1, and columns generate nothing visible;
//!    flex and grid containers hold their content as items: text runs in
//!    anonymous blocks, images blockified).
//!    Text pieces become generated text boxes, `url()` images replaced
//!    boxes (when the image is available in `ImageResources::by_url`).
//! 3. Block layout places outside markers with [`layout_outside_marker`]:
//!    the marker's end edge touches the start edge of the item's first line
//!    box (moved by `text-indent` and floats; else the content box start
//!    edge; the right edge in `rtl`), its baseline the item's first
//!    baseline. An item without a line of its own gets one empty line box
//!    for the marker (`inline::layout`). The fragment kind is
//!    `BoxFragmentKind::Marker`.
//!
//! Marker contents (CSS Lists 3 §3.2): `::marker { content }` when not
//! `normal` (`none`: no marker); otherwise a loaded `list-style-image`
//! followed by a space; otherwise the `list-style-type` counter style
//! applied to the `list-item` counter with its prefix and suffix
//! ([`counter_style`]), or its string. When the style map has no
//! `::marker` style, the marker uses an anonymous style with the UA
//! sheet's `::marker` defaults (`white-space: pre`, `text-transform:
//! none`).
//!
//! Images (`list-style-image`, `content: url()`) take part only when
//! available in `ImageResources::by_url` at the time of the pass: when one
//! finishes loading, the engine must mark the elements using it (or any
//! element) `LAYOUT_DIRTY`, which reruns the pass; the changed pieces then
//! rebuild the affected boxes.
//!
//! List-item `::before`/`::after` get markers too (resolved into
//! `Generated::before_markers`/`after_markers`, with the UA `::marker`
//! defaults since `::before::marker` styles are not computed).
//!
//! Not supported (reported): `content` on elements (element replacement),
//! gradients in `content`/`list-style-image`, author `@counter-style`
//! rules and the predefined styles not in [`counter_style`] (decimal is
//! used), `reversed()` counters other than HTML `<ol reversed>` (the
//! computed `CounterChange` cannot express them), and alternative text
//! after `/` in `content` (not in the computed value).

pub(crate) mod counter_style;
mod counters;

use std::sync::Arc;

use ferrite_css::values::{
    Display, DisplayInside, DisplayInternal, DisplayOutside, ListStylePosition, TextTransform,
    TextWrapMode, WhiteSpaceCollapse,
};
use ferrite_css::{ComputedStyle, PseudoElement, StyleMap};
use ferrite_dom::{Document, NodeData, NodeFlags, NodeId};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Point, Rect, SideOffsets};

use crate::ImageResources;
use crate::box_tree::build::{Builder, Container, classify};
use crate::box_tree::{BoxId, BoxKind, Outer, Replaced};
use crate::flow::{Cb, Layouter, WidthMode, positioned};
use crate::fragment::{BoxFragmentKind, Fragment, ReplacedContent};
use crate::fxhash::FxHashMap;

/// One piece of generated content.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece {
    Text(Arc<str>),
    /// An image by absolute URL.
    Image(Arc<str>),
}

/// The resolved generated content of a document.
#[derive(Clone, Debug, Default)]
pub(crate) struct Generated {
    /// List items that have a `::marker` box, with its contents.
    pub(crate) markers: FxHashMap<NodeId, Arc<[Piece]>>,
    /// Elements whose `::before` generates a box, with its contents.
    pub(crate) before: FxHashMap<NodeId, Arc<[Piece]>>,
    /// Elements whose `::after` generates a box, with its contents.
    pub(crate) after: FxHashMap<NodeId, Arc<[Piece]>>,
    /// Markers of list-item `::before` / `::after` pseudo-elements, by
    /// originating element.
    pub(crate) before_markers: FxHashMap<NodeId, Arc<[Piece]>>,
    pub(crate) after_markers: FxHashMap<NodeId, Arc<[Piece]>>,
    /// Document generation the content was last resolved against.
    seen: Option<u64>,
}

impl Generated {
    /// Re-resolve the generated content if the document changed since the
    /// last layout (always when `force`, e.g. before a full box-tree
    /// rebuild). Returns the elements whose markers or pseudo-element
    /// contents changed (their boxes must be rebuilt).
    pub(crate) fn update(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        images: &ImageResources,
        force: bool,
    ) -> Vec<NodeId> {
        if !force && self.seen == Some(doc.generation()) {
            return Vec::new();
        }
        if !force && self.seen.is_some() && !element_dirty(doc) {
            // Only text changed since the last pass: generated content
            // depends on elements, their styles and attributes alone.
            return Vec::new();
        }
        let new = counters::Pass::new(doc, styles, images).run();
        let mut changed = Vec::new();
        for (old, new) in [
            (&self.markers, &new.markers),
            (&self.before, &new.before),
            (&self.after, &new.after),
            (&self.before_markers, &new.before_markers),
            (&self.after_markers, &new.after_markers),
        ] {
            for (k, v) in new {
                if old.get(k) != Some(v) {
                    changed.push(*k);
                }
            }
            for k in old.keys() {
                if !new.contains_key(k) {
                    changed.push(*k);
                }
            }
        }
        changed.sort();
        changed.dedup();
        let seen = self.seen;
        *self = new;
        self.seen = seen;
        changed
    }

    /// Record the document generation after a layout (layout itself bumps
    /// it when it clears dirty bits).
    pub(crate) fn mark_seen(&mut self, generation: u64) {
        self.seen = Some(generation);
    }
}

/// Does any element carry a dirty bit (children, style, layout, paint or
/// content: structure, style or attribute changes)? One scan of the node
/// arena, stopping at the first hit.
fn element_dirty(doc: &Document) -> bool {
    const MASK: NodeFlags = NodeFlags(
        NodeFlags::CHILDREN_DIRTY.0
            | NodeFlags::LAYOUT_DIRTY.0
            | NodeFlags::PAINT_DIRTY.0
            | NodeFlags::STYLE_DIRTY.0
            | NodeFlags::CONTENT_DIRTY.0,
    );
    let count = u32::try_from(doc.len()).unwrap_or(u32::MAX);
    (1..=count).any(|i| {
        NodeId::from_u32(i).is_some_and(|n| {
            let node = doc.node(n);
            node.flags.intersects(MASK) && matches!(node.data, NodeData::Element(_))
        })
    })
}

/// The `::marker` style of `element`, or an anonymous one with the UA
/// defaults of CSS Lists 3 §3.1 when the style map has none.
fn marker_style(
    styles: &StyleMap,
    element: NodeId,
    item: &Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    if let Some(s) = styles.pseudo(element, PseudoElement::Marker) {
        return s.clone();
    }
    default_marker_style(item)
}

/// A `::marker` style with the UA sheet's defaults (CSS Lists 3 §3.1),
/// inheriting from the list item styled `item`.
fn default_marker_style(item: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    let mut s = ComputedStyle::anonymous(item, Display::INLINE);
    s.pseudo = Some(PseudoElement::Marker);
    let inh = Arc::make_mut(&mut s.inherited);
    inh.white_space_collapse = WhiteSpaceCollapse::Preserve;
    inh.text_wrap_mode = TextWrapMode::NoWrap;
    inh.text_transform = TextTransform::None;
    Arc::new(s)
}

impl Builder<'_> {
    /// Generate the `::marker` box of list item `element` (CSS Lists 3 §3).
    /// An outside marker is returned (the caller attaches it to the list
    /// item's box); an inside marker is pushed into `cont` as an inline
    /// box and `None` returned.
    pub(crate) fn build_marker(
        &mut self,
        cont: &mut Container,
        element: NodeId,
        style: &Arc<ComputedStyle>,
    ) -> Option<BoxId> {
        let pieces = self.tree.generated.markers.get(&element).cloned()?;
        let mstyle = marker_style(self.styles, element, style);
        let m = self.marker_box(element, style, mstyle, &pieces);
        if let Some(Outer::Inline) = self.tree.get(m).map(|x| x.outer) {
            self.push_inline(cont, m);
            return None;
        }
        Some(m)
    }

    /// The `::marker` box with `pieces` for a list item styled `style`: an
    /// outside marker (`Outer::OutsideMarker`), or an inside one (an
    /// inline box).
    fn marker_box(
        &mut self,
        element: NodeId,
        style: &Arc<ComputedStyle>,
        mstyle: Arc<ComputedStyle>,
        pieces: &[Piece],
    ) -> BoxId {
        let marker = Some(PseudoElement::Marker);
        if style.inherited.list_style_position == ListStylePosition::Outside {
            if let [Piece::Text(t)] = pieces {
                return self.new_box(
                    Some(element),
                    marker,
                    mstyle,
                    BoxKind::Marker(t.clone()),
                    Outer::OutsideMarker,
                );
            }
            let m = self.new_box(
                Some(element),
                marker,
                mstyle.clone(),
                BoxKind::Block {
                    inline_content: true,
                },
                Outer::OutsideMarker,
            );
            let kids = self.piece_boxes(element, PseudoElement::Marker, &mstyle, pieces);
            self.set_children(m, kids);
            return m;
        }
        let m = self.new_box(
            Some(element),
            marker,
            mstyle.clone(),
            BoxKind::Inline {
                first: true,
                last: true,
            },
            Outer::Inline,
        );
        let kids = self.piece_boxes(element, PseudoElement::Marker, &mstyle, pieces);
        self.set_children(m, kids);
        m
    }

    /// `::before` / `::after` boxes (CSS Generated Content 3 §2, CSS 2.1
    /// §12.1), with their content resolved by the generated-content pass.
    pub(crate) fn build_pseudo(
        &mut self,
        cont: &mut Container,
        element: NodeId,
        pseudo: PseudoElement,
        depth: usize,
    ) {
        let map = match pseudo {
            PseudoElement::Before => &self.tree.generated.before,
            PseudoElement::After => &self.tree.generated.after,
            _ => return,
        };
        let Some(pieces) = map.get(&element).cloned() else {
            return;
        };
        let Some(style) = self.styles.pseudo(element, pseudo).cloned() else {
            return;
        };
        if !self.depth_ok(depth + 1) {
            return;
        }
        if matches!(
            style.display(),
            Display::Internal(DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup)
        ) && !style.is_out_of_flow()
        {
            // A column (group) gets an anonymous table of its own (CSS 2.1
            // §17.2.1 rule 3.2); columns render none of their contents
            // (rules 1.1, 1.2), so the table is empty and nothing shows.
            return;
        }
        if let Display::Internal(internal) = style.display()
            && !style.is_out_of_flow()
            && !cont.blockify
        {
            self.pseudo_table_part(cont, element, pseudo, &style, internal, &pieces);
            return;
        }
        let outer = classify(&style, cont.blockify);
        if outer == Outer::TableInternal {
            // A table part: wrapped in an anonymous table like an element
            // (crate::table::build).
            self.misparented_table_pseudo(cont, element, pseudo, &style, depth + 1);
            return;
        }
        if let Display::Internal(_) = style.display() {
            compat::report(
                CompatArea::Layout,
                "internal display on ::before/::after",
                "laid out as a block container",
            );
        }
        // A flex or grid container (`flex`, `grid`, `inline-flex`,
        // `inline-grid`): laid out by crate::flex / crate::grid, with its
        // content as items (below).
        let flex_grid = match style.display() {
            Display::Normal {
                inside: inside @ (DisplayInside::Flex | DisplayInside::Grid),
                ..
            } => Some(inside),
            _ => None,
        };
        let table = matches!(
            style.display(),
            Display::Normal {
                inside: DisplayInside::Table,
                ..
            }
        );
        let inline_flow = outer == Outer::Inline
            && matches!(
                style.display(),
                Display::Normal {
                    inside: DisplayInside::Flow,
                    ..
                }
            );
        let kind = if table {
            BoxKind::Table
        } else if flex_grid.is_some() {
            BoxKind::Block {
                inline_content: false,
            }
        } else if inline_flow {
            BoxKind::Inline {
                first: true,
                last: true,
            }
        } else {
            BoxKind::Block {
                inline_content: true,
            }
        };
        // Table-internal displays on pseudo-elements are laid out as blocks.
        let outer = if outer == Outer::TableInternal {
            Outer::Block
        } else {
            outer
        };
        let block = matches!(kind, BoxKind::Block { .. }) && flex_grid.is_none();
        let b = self.new_box(Some(element), Some(pseudo), style.clone(), kind, outer);
        let mut kids = self.piece_boxes(element, pseudo, &style, &pieces);
        if let Some(inside) = flex_grid {
            // The content of a flex/grid pseudo-element forms its items
            // (CSS Flexbox 1 §4, CSS Grid 2 §6): each run of text is an
            // anonymous block item and each image (an anonymous replaced
            // box) an item of its own.
            let items = self.flex_grid_items(&style, inside, kids);
            self.set_children(b, items);
            match outer {
                Outer::Inline => self.push_inline(cont, b),
                Outer::Float | Outer::Abspos => self.push_out_of_flow(cont, b),
                _ => self.push_block(cont, b),
            }
            return;
        }
        // A list-item pseudo-element has a marker (CSS Lists 3 §3; its
        // `::marker` takes the UA defaults): outside, attached to its box;
        // inside, its first inline child.
        let markers = match pseudo {
            PseudoElement::Before => &self.tree.generated.before_markers,
            _ => &self.tree.generated.after_markers,
        };
        if let Some(mpieces) = markers.get(&element).cloned()
            && block
        {
            let ms = default_marker_style(&style);
            let m = self.marker_box(element, &style, ms, &mpieces);
            if let Some(x) = self.tree.boxes.get_mut(m.idx()) {
                if x.outer == Outer::Inline {
                    kids.insert(0, m);
                } else {
                    x.parent = Some(b);
                    if let Some(bx) = self.tree.boxes.get_mut(b.idx()) {
                        bx.marker = Some(m);
                    }
                }
            }
        }
        if table {
            // A table pseudo-element: its content goes into an anonymous
            // row and cell (CSS 2.1 §17.2.1 rules 2.1, 2.3); an empty one
            // (the "clearfix" idiom) is an empty table.
            if !kids.is_empty() {
                let rs = Arc::new(ComputedStyle::anonymous(
                    &style,
                    Display::Internal(DisplayInternal::TableRow),
                ));
                let row = self.new_box(
                    None,
                    None,
                    rs.clone(),
                    BoxKind::TableRow,
                    Outer::TableInternal,
                );
                let cs = Arc::new(ComputedStyle::anonymous(
                    &rs,
                    Display::Internal(DisplayInternal::TableCell),
                ));
                let cell = self.new_box(
                    None,
                    None,
                    cs,
                    BoxKind::Block {
                        inline_content: true,
                    },
                    Outer::TableInternal,
                );
                self.set_children(cell, kids);
                self.set_children(row, vec![cell]);
                self.set_children(b, vec![row]);
            }
        } else {
            self.set_children(b, kids);
        }
        match outer {
            Outer::Inline => self.push_inline(cont, b),
            Outer::Float | Outer::Abspos => self.push_out_of_flow(cont, b),
            _ => self.push_block(cont, b),
        }
    }

    /// The items of a flex or grid `::before`/`::after` (`inside`) made of
    /// its content boxes `kids`: images are blockified (CSS Display 3
    /// §2.7) and runs of text wrapped in anonymous block items.
    fn flex_grid_items(
        &mut self,
        style: &Arc<ComputedStyle>,
        inside: DisplayInside,
        kids: Vec<BoxId>,
    ) -> Vec<BoxId> {
        let mut c = Container::new(style.clone(), true);
        c.grid = inside == DisplayInside::Grid;
        for k in kids {
            let image = self
                .tree
                .get(k)
                .is_some_and(|x| matches!(x.kind, BoxKind::Replaced(_)));
            if image {
                if let Some(x) = self.tree.boxes.get_mut(k.idx()) {
                    x.style = Arc::new(ComputedStyle::anonymous(style, Display::BLOCK));
                    x.outer = Outer::Block;
                }
                self.push_block(&mut c, k);
            } else {
                self.push_inline(&mut c, k);
            }
        }
        self.finish(&mut c).0
    }

    /// A `::before`/`::after` with a table-internal display outside a
    /// table: its box (with an anonymous row and/or cell around the content
    /// where needed, CSS 2.1 §17.2.1 rule 2) inside an anonymous table that
    /// consecutive table parts share (rule 3).
    fn pseudo_table_part(
        &mut self,
        cont: &mut Container,
        element: NodeId,
        pseudo: PseudoElement,
        style: &Arc<ComputedStyle>,
        internal: DisplayInternal,
        pieces: &[Piece],
    ) {
        let kids = self.piece_boxes(element, pseudo, style, pieces);
        let tp = Outer::TableInternal;
        let anon = |b: &mut Self, parent: &Arc<ComputedStyle>, d: DisplayInternal, kind| {
            let s = Arc::new(ComputedStyle::anonymous(parent, Display::Internal(d)));
            let id = b.new_box(None, None, s.clone(), kind, tp);
            (id, s)
        };
        let cell_kind = || BoxKind::Block {
            inline_content: true,
        };
        let me = Some(element);
        let part = match internal {
            DisplayInternal::TableRowGroup
            | DisplayInternal::TableHeaderGroup
            | DisplayInternal::TableFooterGroup => {
                let g = self.new_box(me, Some(pseudo), style.clone(), BoxKind::TableRowGroup, tp);
                if !kids.is_empty() {
                    let (row, rs) = anon(self, style, DisplayInternal::TableRow, BoxKind::TableRow);
                    let (cell, _) = anon(self, &rs, DisplayInternal::TableCell, cell_kind());
                    self.set_children(cell, kids);
                    self.set_children(row, vec![cell]);
                    self.set_children(g, vec![row]);
                }
                g
            }
            DisplayInternal::TableRow => {
                let r = self.new_box(me, Some(pseudo), style.clone(), BoxKind::TableRow, tp);
                if !kids.is_empty() {
                    let (cell, _) = anon(self, style, DisplayInternal::TableCell, cell_kind());
                    self.set_children(cell, kids);
                    self.set_children(r, vec![cell]);
                }
                r
            }
            DisplayInternal::TableCell | DisplayInternal::TableCaption => {
                let c = self.new_box(me, Some(pseudo), style.clone(), cell_kind(), tp);
                self.set_children(c, kids);
                c
            }
            _ => return,
        };
        // The anonymous table (an inline table in an inline context).
        let table = match cont.anon_table {
            Some(t) => t,
            None => {
                let inline = !cont.open.is_empty();
                let ts = Arc::new(ComputedStyle::anonymous(
                    &cont.style,
                    Display::Normal {
                        outside: if inline {
                            DisplayOutside::Inline
                        } else {
                            DisplayOutside::Block
                        },
                        inside: DisplayInside::Table,
                        list_item: false,
                    },
                ));
                let outer = if inline { Outer::Inline } else { Outer::Block };
                let t = self.new_box(None, None, ts, BoxKind::Table, outer);
                if inline {
                    self.push_inline(cont, t);
                } else {
                    self.push_block(cont, t);
                }
                cont.anon_table = Some(t);
                t
            }
        };
        if internal == DisplayInternal::TableCell {
            // Consecutive cells share one anonymous row (rule 3.1).
            let last = self
                .tree
                .get(table)
                .and_then(|t| t.children.last().copied());
            let row = match last {
                Some(r)
                    if self.tree.get(r).is_some_and(|x| {
                        x.node.is_none() && matches!(x.kind, BoxKind::TableRow)
                    }) =>
                {
                    r
                }
                _ => {
                    let ts = self
                        .tree
                        .get(table)
                        .map(|t| t.style.clone())
                        .unwrap_or_else(|| cont.style.clone());
                    let (r, _) = anon(self, &ts, DisplayInternal::TableRow, BoxKind::TableRow);
                    self.push_child(table, r);
                    r
                }
            };
            self.push_child(row, part);
        } else {
            self.push_child(table, part);
        }
    }

    /// Inline boxes for generated content pieces: generated text, and
    /// replaced boxes for available images (missing images generate
    /// nothing).
    pub(crate) fn piece_boxes(
        &mut self,
        element: NodeId,
        pseudo: PseudoElement,
        style: &Arc<ComputedStyle>,
        pieces: &[Piece],
    ) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(pieces.len());
        for p in pieces {
            match p {
                Piece::Text(t) if !t.is_empty() => out.push(self.new_box(
                    Some(element),
                    Some(pseudo),
                    style.clone(),
                    BoxKind::Text {
                        text: t.clone(),
                        generated: true,
                    },
                    Outer::Inline,
                )),
                Piece::Text(_) => {}
                Piece::Image(url) => {
                    let Some(img) = self.images.by_url.get(url).copied() else {
                        continue;
                    };
                    let (w, h) = (img.width as f32, img.height as f32);
                    // The image is an anonymous replaced box inside the
                    // pseudo-element: sizing properties do not apply to it.
                    let istyle = Arc::new(ComputedStyle::anonymous(style, Display::INLINE));
                    out.push(self.new_box(
                        Some(element),
                        Some(pseudo),
                        istyle,
                        BoxKind::Replaced(Box::new(Replaced {
                            natural_width: Some(w),
                            natural_height: Some(h),
                            natural_ratio: (w > 0.0 && h > 0.0).then(|| w / h),
                            content: ReplacedContent::Image {
                                key: img.key,
                                dest: Rect::ZERO,
                            },
                        })),
                        Outer::Inline,
                    ));
                }
            }
        }
        out
    }
}

/// Lay out the outside marker `marker` of a list item whose content box
/// starts at (`content_left`, `content_top`) and is `content_width` wide,
/// with first baseline `first_baseline` (CSS Lists 3 §3.1, all relative to
/// the item's border box). `children` are the item's fragments: when its
/// first line box is among them, the marker sits against that line's start
/// (beside floats that shorten it).
pub(crate) fn layout_outside_marker(
    l: &mut Layouter<'_>,
    marker: BoxId,
    first_baseline: Option<f32>,
    content_left: f32,
    content_top: f32,
    content_width: f32,
    children: &[Fragment],
) -> Option<Fragment> {
    let mb = l.b(marker);
    let rtl = mb.style.inherited.direction == ferrite_css::values::Direction::Rtl;
    // The marker sits against the start of the item's first line box,
    // which floats can shorten and `text-indent` (inherited by the marker)
    // moves (as in Blink and Gecko; CSS 2.1 §12.5.1 leaves the position to
    // the UA).
    let (line_left, line_right) = children
        .iter()
        .find_map(|c| match c {
            Fragment::Line(line) => Some((line.rect.min_x(), line.rect.max_x())),
            _ => None,
        })
        .unwrap_or((content_left, content_left + content_width));
    let indent = crate::style::lp(&mb.style.inherited.text_indent, content_width);
    let (start_left, start_right) = (line_left + indent, line_right - indent);
    match mb.kind {
        BoxKind::Marker(_) => {
            let f =
                crate::inline::layout_marker(l, marker, first_baseline, start_left, content_top)?;
            match f {
                Fragment::Box(b) if rtl => {
                    let o = Point::new(start_right, b.border_box.min_y());
                    Some(Fragment::Box(positioned(&b, o)))
                }
                other => Some(other),
            }
        }
        BoxKind::Block { .. } => {
            let out = l.layout_independent(
                marker,
                Cb {
                    width: content_width,
                    height: None,
                },
                WidthMode::Shrink(crate::style::MAX_LENGTH),
                None,
            );
            let w = out.frag.border_box.width();
            let h = out.frag.border_box.height();
            let bl = out.frag.baseline.unwrap_or(h);
            let target = first_baseline.unwrap_or(content_top + bl);
            let x = if rtl { start_right } else { start_left - w };
            let mut f = (*out.frag).clone();
            f.kind = BoxFragmentKind::Marker;
            f.border_box.origin = Point::new(
                crate::style::clamp_len(x),
                crate::style::clamp_len(target - bl),
            );
            f.margin = SideOffsets::ZERO;
            Some(Fragment::Box(Arc::new(f)))
        }
        _ => None,
    }
}
