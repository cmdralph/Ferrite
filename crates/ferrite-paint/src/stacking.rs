//! Phase 1 of display-list construction: one iterative pre-order walk of
//! the fragment tree sorts every paintable piece into the painting layers
//! of CSS 2.1 Appendix E (§E.2).
//!
//! The result is a [`PaintTree`] of *painting nodes*. A node is either a
//! real stacking context (CSS 2.1 §9.9.1 plus the modern triggers listed by
//! [`ComputedStyle::creates_stacking_context`], and flex/grid items with a
//! non-`auto` `z-index`, CSS Flexbox 1 §5.4 / CSS Grid 1 §9.5) or a
//! *pseudo* stacking context: an element the painting algorithm treats "as
//! if it created a new stacking context, but any positioned descendants and
//! descendants which actually create a new stacking context should be
//! considered part of the parent stacking context" (§E.2 steps 5, 7.2.1.4
//! and 8): positioned boxes with `z-index: auto`, floats, atomic inlines and
//! flex/grid items (which "paint exactly the same as inline blocks", CSS
//! Flexbox 1 §5.4).
//!
//! Each node keeps its layers as flat lists in tree order:
//!
//! | list      | §E.2 step | contents |
//! |-----------|-----------|----------|
//! | `own`     | 1–2       | the node root's background and border (block-level roots) |
//! | `neg`     | 3         | child stacking contexts with negative `z-index` |
//! | `bg`      | 4         | backgrounds/borders of in-flow, non-positioned block-level descendants (tables layered, step 2) |
//! | `floats`  | 5         | float pseudo stacking contexts |
//! | `content` | 7         | line-box content: inline backgrounds, text, replaced content, atomic inlines; block-level replaced content |
//! | `zero`    | 8         | positioned `z-index: auto`/`0` descendants and other `z-index: 0` contexts, tree order |
//! | `pos`     | 9         | child stacking contexts with positive `z-index` |
//! | `outlines`| 10        | outlines (CSS UI 4 §4: drawn after the content of the stacking context) |
//!
//! Positioned descendants and real stacking contexts are hoisted to the
//! nearest *real* stacking context; everything else goes to the nearest
//! node of either kind. Every entry carries its absolute position (page
//! coordinates: layout positions fixed boxes at scroll offset 0, so their
//! page coordinates are viewport coordinates) and a [`ClipId`], the chain of
//! overflow clips and scroll frames of its fragment-tree ancestors (fragment
//! parents are containing blocks for out-of-flow boxes, CSS 2.1 §11.1.1).

use std::collections::HashMap;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Direction, Display, DisplayInside, DisplayInternal, EmptyCells, Overflow, Position,
    TextDecorationLine, TextDecorationStyle, ZIndex,
};
use ferrite_dom::NodeId;
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size};
use ferrite_layout::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, LineFragment, ReplacedContent, TextFragment,
};

use crate::border::{inner_radii, resolve_radii};
use crate::display_list::ScrollId;
use crate::util::{Reporter, add, finite_or, point_finite, rect_at, sanitize_sides};

pub(crate) type NodeIdx = u32;
/// Index into [`PaintTree::clips`]; [`NO_CLIP`] is the empty chain.
pub(crate) type ClipId = u32;
/// Index into [`PaintTree::decos`]; [`NO_DECO`] is "no decorations".
pub(crate) type DecoId = u32;

pub(crate) const NO_CLIP: ClipId = 0;
pub(crate) const NO_DECO: DecoId = 0;
const NO_TABLE: u32 = u32::MAX;

/// Painting nodes nested deeper than this are painted in their parent's
/// normal flow instead (hostile nesting; reported). Bounds the recursion of
/// the emitter.
pub(crate) const MAX_NODE_DEPTH: u16 = 128;
/// Clip chains deeper than this ignore further clips (reported).
const MAX_CLIP_DEPTH: u32 = 256;
/// Decoration chains deeper than this ignore further decorating boxes.
const MAX_DECO_DEPTH: u8 = 16;
/// Half-extent used for an axis an overflow clip does not clip
/// (`overflow-x: clip` with `overflow-y: visible`).
pub(crate) const UNCLIPPED_EXTENT: f32 = 4_194_304.0;

/// Which parts of a box's decorations an [`Item::Box`] paints (tables paint
/// all backgrounds before all borders, CSS 2.1 §E.2 step 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    All,
    Background,
    Border,
}

/// One entry of a painting layer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Item<'f> {
    /// Box shadows, background and border (CSS Backgrounds 3).
    Box {
        frag: &'f BoxFragment,
        origin: Point,
        clip: ClipId,
        part: Part,
    },
    /// Replaced content (image, canvas, iframe, form control).
    Replaced {
        frag: &'f BoxFragment,
        origin: Point,
        clip: ClipId,
    },
    /// A `disc`/`circle`/`square`/disclosure marker drawn as a shape.
    Bullet {
        frag: &'f BoxFragment,
        origin: Point,
        clip: ClipId,
    },
    Text {
        frag: &'f TextFragment,
        /// Absolute origin of the fragment's rect.
        origin: Point,
        clip: ClipId,
        deco: DecoId,
        /// Absolute baseline of the enclosing line box (NaN outside lines).
        line_baseline: f32,
    },
    Outline {
        frag: &'f BoxFragment,
        origin: Point,
        clip: ClipId,
    },
    /// A pseudo stacking context painted atomically at this point.
    Node(NodeIdx),
    /// A table's layered backgrounds and borders ([`TableLayers`]).
    Table(u32),
    /// A table's collapsed borders (`BoxFragmentKind::CollapsedBorders`,
    /// painted by `crate::table`).
    CollapsedBorders {
        frag: &'f BoxFragment,
        origin: Point,
        clip: ClipId,
    },
}

/// A painting node (real or pseudo stacking context).
#[derive(Debug)]
pub(crate) struct Node<'f> {
    pub frag: &'f BoxFragment,
    /// Absolute border-box origin.
    pub origin: Point,
    /// Clip chain for the node itself (its children extend it).
    pub clip: ClipId,
    pub real: bool,
    pub root: bool,
    /// `position: fixed` (emitted as a fixed top-level context when possible).
    pub fixed: bool,
    /// Stable identity for `StackingContext::id`.
    pub id: u64,
    pub own: Option<Item<'f>>,
    pub bg: Vec<Item<'f>>,
    pub floats: Vec<NodeIdx>,
    pub content: Vec<Item<'f>>,
    pub outlines: Vec<Item<'f>>,
    pub neg: Vec<(i32, NodeIdx)>,
    pub zero: Vec<NodeIdx>,
    pub pos: Vec<(i32, NodeIdx)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ClipKind {
    Rect {
        rect: Rect,
        radii: CornerRadii,
    },
    Scroll {
        id: ScrollId,
        clip: Rect,
        content_size: Size,
        offset: Point,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ClipNode {
    pub parent: ClipId,
    pub depth: u32,
    pub kind: ClipKind,
}

/// A decorating box (CSS Text Decoration 4 §2): its lines apply to all text
/// in its in-flow inline content.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deco {
    pub parent: DecoId,
    pub depth: u8,
    pub lines: TextDecorationLine,
    pub style: TextDecorationStyle,
    pub color: Color,
    /// Resolved `text-decoration-thickness` (`None` = `auto`).
    pub thickness: Option<f32>,
    /// Font size of the decorating box (thickness and offsets scale with it).
    pub font_size: f32,
    /// Absolute baseline of an inline decorating box (so its lines keep one
    /// position on each line, §2.9); `None` for block containers, which use
    /// the line box's baseline.
    pub baseline: Option<f32>,
}

/// A table's internal boxes in the layers of CSS 2.1 §E.2 step 2 /
/// §17.5.1: table, column groups and columns, row groups, rows, cells;
/// then all borders.
#[derive(Debug, Default)]
pub(crate) struct TableLayers<'f> {
    pub table: Option<Item<'f>>,
    pub columns: Vec<Item<'f>>,
    pub groups: Vec<Item<'f>>,
    pub rows: Vec<Item<'f>>,
    pub cells: Vec<Item<'f>>,
    /// Collapsed borders, painted after every other border.
    pub collapsed: Vec<Item<'f>>,
}

/// Output of phase 1.
#[derive(Debug, Default)]
pub(crate) struct PaintTree<'f> {
    pub nodes: Vec<Node<'f>>,
    pub clips: Vec<ClipNode>,
    pub decos: Vec<Deco>,
    pub tables: Vec<TableLayers<'f>>,
}

impl PaintTree<'_> {
    /// A capacity hint for the display list: one item per entry.
    pub(crate) fn item_count_hint(&self) -> usize {
        let entries: usize = self
            .nodes
            .iter()
            .map(|n| n.bg.len() + n.content.len() + n.outlines.len() + 4)
            .sum();
        entries.min(1 << 22)
    }

    pub(crate) fn clip(&self, id: ClipId) -> Option<&ClipNode> {
        if id == NO_CLIP {
            None
        } else {
            self.clips.get(id as usize)
        }
    }

    pub(crate) fn deco(&self, id: DecoId) -> Option<&Deco> {
        if id == NO_DECO {
            None
        } else {
            self.decos.get(id as usize)
        }
    }
}

/// Inputs of phase 1 besides the fragments.
pub(crate) struct TreeEnv<'a> {
    pub scroll_offsets: &'a HashMap<u64, Point>,
    /// The `<body>` element, whose overflow propagates to the viewport when
    /// the root's is `visible` (CSS Overflow 3 §3.3).
    pub body: Option<NodeId>,
}

/// Traversal state handed from a fragment to its children.
#[derive(Clone, Copy, Debug)]
struct Ctx {
    /// Absolute origin the child rects are relative to.
    origin: Point,
    clip: ClipId,
    node: NodeIdx,
    real: NodeIdx,
    deco: DecoId,
    in_line: bool,
    line_baseline: f32,
    flex_parent: bool,
    table: u32,
    depth: u16,
}

enum Work<'f> {
    Frag(&'f Fragment, Ctx),
}

#[derive(Clone, Copy)]
enum NewNode {
    Real(i32),
    Positioned,
    Float,
    Atomic,
}

struct TreeBuilder<'f, 'a, 'r> {
    tree: PaintTree<'f>,
    env: &'a TreeEnv<'a>,
    rep: &'r mut Reporter,
    /// Number of stacking contexts created per node (split inline pieces).
    ordinals: HashMap<u64, u32>,
    anon_ids: u64,
    root_overflow_visible: bool,
}

/// Build the painting tree for `root` (the root element's fragment).
pub(crate) fn build_tree<'f>(
    root: &'f BoxFragment,
    env: &TreeEnv<'_>,
    rep: &mut Reporter,
) -> PaintTree<'f> {
    let mut b = TreeBuilder {
        tree: PaintTree::default(),
        env,
        rep,
        ordinals: HashMap::new(),
        anon_ids: 0,
        root_overflow_visible: root.style.box_.overflow_x == Overflow::Visible
            && root.style.box_.overflow_y == Overflow::Visible,
    };
    // Index 0 of the clip and decoration arenas are the empty chains.
    b.tree.clips.push(ClipNode {
        parent: NO_CLIP,
        depth: 0,
        kind: ClipKind::Rect {
            rect: Rect::ZERO,
            radii: CornerRadii::ZERO,
        },
    });
    b.tree.decos.push(Deco {
        parent: NO_DECO,
        depth: 0,
        lines: TextDecorationLine::NONE,
        style: TextDecorationStyle::Solid,
        color: Color::TRANSPARENT,
        thickness: None,
        font_size: 0.0,
        baseline: None,
    });
    b.run(root);
    for node in &mut b.tree.nodes {
        // Stable: equal z-index keeps tree order (§E.2 steps 3 and 9).
        node.neg.sort_by_key(|&(z, _)| z);
        node.pos.sort_by_key(|&(z, _)| z);
    }
    b.tree
}

fn is_flex_or_grid(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Normal {
            inside: DisplayInside::Flex | DisplayInside::Grid,
            ..
        }
    )
}

fn is_table_box(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Normal {
            inside: DisplayInside::Table,
            ..
        }
    )
}

/// Does a marker fragment already carry its content (glyphs or an image)?
fn marker_has_content(b: &BoxFragment) -> bool {
    fn text_has_glyphs(t: &TextFragment) -> bool {
        t.runs.iter().any(|r| !r.glyphs.is_empty())
    }
    fn direct(f: &Fragment) -> bool {
        match f {
            Fragment::Text(t) => text_has_glyphs(t),
            Fragment::Box(b) => {
                matches!(b.kind, BoxFragmentKind::Replaced(_))
                    || b.children.iter().any(|c| match c {
                        Fragment::Text(t) => text_has_glyphs(t),
                        _ => false,
                    })
            }
            Fragment::Line(_) => false,
        }
    }
    b.children.iter().any(|c| match c {
        Fragment::Line(l) => l.children.iter().any(direct),
        other => direct(other),
    })
}

impl<'f> TreeBuilder<'f, '_, '_> {
    fn run(&mut self, root: &'f BoxFragment) {
        let origin = root.border_box.origin;
        let origin = if point_finite(origin) {
            origin
        } else {
            Point::ZERO
        };
        let id = self.context_id(root);
        let idx = self.push_node(Node {
            frag: root,
            origin,
            clip: NO_CLIP,
            real: true,
            root: true,
            fixed: false,
            id,
            own: None,
            bg: Vec::new(),
            floats: Vec::new(),
            content: Vec::new(),
            outlines: Vec::new(),
            neg: Vec::new(),
            zero: Vec::new(),
            pos: Vec::new(),
        });
        let ctx = Ctx {
            origin: Point::ZERO,
            clip: NO_CLIP,
            node: idx,
            real: idx,
            deco: NO_DECO,
            in_line: false,
            line_baseline: f32::NAN,
            flex_parent: false,
            table: NO_TABLE,
            depth: 0,
        };
        let mut stack: Vec<Work<'f>> = Vec::new();
        self.visit_box(root, ctx, Some(idx), &mut stack);
        while let Some(work) = stack.pop() {
            let Work::Frag(frag, ctx) = work;
            match frag {
                Fragment::Box(b) => self.visit_box(b, ctx, None, &mut stack),
                Fragment::Line(l) => self.visit_line(l, ctx, &mut stack),
                Fragment::Text(t) => self.visit_text(t, ctx),
            }
        }
    }

    fn push_node(&mut self, node: Node<'f>) -> NodeIdx {
        let idx = self.tree.nodes.len() as NodeIdx;
        self.tree.nodes.push(node);
        idx
    }

    fn node_mut(&mut self, idx: NodeIdx) -> Option<&mut Node<'f>> {
        self.tree.nodes.get_mut(idx as usize)
    }

    /// Stable stacking-context identity: DOM node, pseudo-element and the
    /// piece number (split inlines produce one context per line piece).
    fn context_id(&mut self, b: &BoxFragment) -> u64 {
        match b.node {
            Some(n) => {
                let pseudo = b.pseudo.map_or(0u64, |p| p as u64 + 1);
                let key = (u64::from(n.to_u32()) << 8) | pseudo;
                let ord = self.ordinals.entry(key).or_insert(0);
                let piece = u64::from(*ord);
                *ord = ord.saturating_add(1);
                (key << 20) | (piece & 0xF_FFFF)
            }
            None => {
                self.anon_ids += 1;
                (1u64 << 63) | self.anon_ids
            }
        }
    }

    fn visit_line(&mut self, l: &'f LineFragment, ctx: Ctx, stack: &mut Vec<Work<'f>>) {
        let abs = add(ctx.origin, l.rect.origin);
        if !point_finite(abs) {
            return;
        }
        let mut child = ctx;
        child.origin = abs;
        child.in_line = true;
        child.line_baseline = abs.y + finite_or(l.baseline, 0.0);
        child.table = NO_TABLE;
        child.flex_parent = false;
        for c in l.children.iter().rev() {
            stack.push(Work::Frag(c, child));
        }
    }

    fn visit_text(&mut self, t: &'f TextFragment, ctx: Ctx) {
        let origin = add(ctx.origin, t.rect.origin);
        if !point_finite(origin) || !t.rect.is_finite() {
            return;
        }
        let item = Item::Text {
            frag: t,
            origin,
            clip: ctx.clip,
            deco: ctx.deco,
            line_baseline: ctx.line_baseline,
        };
        if let Some(n) = self.node_mut(ctx.node) {
            n.content.push(item);
        }
    }

    /// Visit a box fragment. `root_node` is set for the root fragment, whose
    /// node already exists.
    fn visit_box(
        &mut self,
        b: &'f BoxFragment,
        ctx: Ctx,
        root_node: Option<NodeIdx>,
        stack: &mut Vec<Work<'f>>,
    ) {
        let abs = add(ctx.origin, b.border_box.origin);
        if !point_finite(abs) || !b.border_box.is_finite() {
            return;
        }
        let style = &*b.style;
        if style.display().is_none() {
            return;
        }
        let bx = &style.box_;
        let position = bx.position;
        let positioned = position != Position::Static;
        let abspos = position.is_absolutely_positioned();
        let flex_item = ctx.flex_parent && !abspos;
        let z = match bx.z_index {
            ZIndex::Integer(i) => Some(i),
            ZIndex::Auto => None,
        };
        let floating = !ctx.flex_parent && style.is_floating();
        let atomic = matches!(b.kind, BoxFragmentKind::AtomicInline);
        let replaced = matches!(b.kind, BoxFragmentKind::Replaced(_));
        if position == Position::Sticky {
            self.rep.report(
                "position: sticky",
                "painted at its laid-out position; the compositor does not stick it",
            );
        }

        let node_idx = if let Some(idx) = root_node {
            Some(idx)
        } else {
            let real_sc = style.creates_stacking_context() || (flex_item && z.is_some());
            let want = if real_sc {
                Some(NewNode::Real(if positioned || flex_item {
                    z.unwrap_or(0)
                } else {
                    0
                }))
            } else if positioned {
                Some(NewNode::Positioned)
            } else if floating {
                Some(NewNode::Float)
            } else if atomic || flex_item {
                Some(NewNode::Atomic)
            } else {
                None
            };
            match want {
                Some(_) if ctx.depth >= MAX_NODE_DEPTH => {
                    self.rep.report(
                        "stacking contexts nested too deeply",
                        "deeper boxes are painted in their parent's normal flow",
                    );
                    None
                }
                Some(kind) => Some(self.new_node(b, abs, ctx, kind, position)),
                None => None,
            }
        };
        let target = node_idx.unwrap_or(ctx.node);
        let is_table = is_table_box(style);

        // ---- the box's own decorations ----
        let deco_item = Item::Box {
            frag: b,
            origin: abs,
            clip: ctx.clip,
            part: Part::All,
        };
        let mut child_table = NO_TABLE;
        match &b.kind {
            BoxFragmentKind::CollapsedBorders(_) => {
                let item = Item::CollapsedBorders {
                    frag: b,
                    origin: abs,
                    clip: ctx.clip,
                };
                match self.tree.tables.get_mut(ctx.table as usize) {
                    Some(layers) => layers.collapsed.push(item),
                    None => self.push_content(target, item),
                }
            }
            BoxFragmentKind::Inline { .. } => self.push_content(target, deco_item),
            BoxFragmentKind::Marker => {
                self.push_content(target, deco_item);
                if !marker_has_content(b) {
                    self.push_content(
                        target,
                        Item::Bullet {
                            frag: b,
                            origin: abs,
                            clip: ctx.clip,
                        },
                    );
                }
            }
            BoxFragmentKind::Replaced(_) => {
                let content = Item::Replaced {
                    frag: b,
                    origin: abs,
                    clip: ctx.clip,
                };
                if let Some(n) = node_idx {
                    if let Some(node) = self.node_mut(n) {
                        node.own = Some(deco_item);
                        node.content.push(content);
                    }
                } else if ctx.in_line {
                    self.push_content(target, deco_item);
                    self.push_content(target, content);
                } else {
                    self.push_block_decorations(ctx, target, b, deco_item);
                    self.push_content(target, content);
                }
            }
            BoxFragmentKind::Block | BoxFragmentKind::AtomicInline => {
                let item = if is_table {
                    child_table = self.tree.tables.len() as u32;
                    self.tree.tables.push(TableLayers {
                        table: Some(deco_item),
                        ..TableLayers::default()
                    });
                    Item::Table(child_table)
                } else {
                    deco_item
                };
                if let Some(n) = node_idx {
                    if let Some(node) = self.node_mut(n) {
                        node.own = Some(item);
                    }
                } else if is_table {
                    if let Some(node) = self.node_mut(target) {
                        node.bg.push(item);
                    }
                } else {
                    self.push_block_decorations(ctx, target, b, item);
                }
            }
        }
        if has_outline(style)
            && let Some(node) = self.node_mut(target)
        {
            node.outlines.push(Item::Outline {
                frag: b,
                origin: abs,
                clip: ctx.clip,
            });
        }

        // ---- context for the children ----
        let mut child = ctx;
        child.origin = abs;
        child.in_line = matches!(
            b.kind,
            BoxFragmentKind::Inline { .. } | BoxFragmentKind::Marker
        );
        child.flex_parent = is_flex_or_grid(style);
        if let Some(n) = node_idx {
            child.node = n;
            child.depth = ctx.depth.saturating_add(1);
            if self
                .tree
                .nodes
                .get(n as usize)
                .is_some_and(|node| node.real)
            {
                child.real = n;
            }
        }
        child.table = if is_table {
            child_table
        } else if node_idx.is_some() {
            // A positioned or stacking row/group paints its cells itself.
            NO_TABLE
        } else if matches!(
            style.display(),
            Display::Internal(
                DisplayInternal::TableRowGroup
                    | DisplayInternal::TableHeaderGroup
                    | DisplayInternal::TableFooterGroup
                    | DisplayInternal::TableRow
                    | DisplayInternal::TableColumnGroup
            )
        ) {
            ctx.table
        } else {
            NO_TABLE
        };
        // Text Decoration 4 §2: not propagated to out-of-flow descendants
        // nor into atomic inlines (and replaced content is not decorated).
        if floating || abspos || atomic || replaced {
            child.deco = NO_DECO;
        }
        if !style.text_reset.text_decoration_line.is_none() {
            child.deco = self.push_deco(child.deco, b, abs);
        }
        child.clip = self.children_clip(b, abs, ctx.clip, root_node.is_some());
        for c in b.children.iter().rev() {
            stack.push(Work::Frag(c, child));
        }
    }

    fn push_content(&mut self, node: NodeIdx, item: Item<'f>) {
        if let Some(n) = self.node_mut(node) {
            n.content.push(item);
        }
    }

    /// Step 4 entry for a block-level box, or a table layer for table-internal boxes.
    fn push_block_decorations(
        &mut self,
        ctx: Ctx,
        target: NodeIdx,
        b: &'f BoxFragment,
        item: Item<'f>,
    ) {
        let style = &*b.style;
        if ctx.table != NO_TABLE
            && let Some(layers) = self.tree.tables.get_mut(ctx.table as usize)
            && let Display::Internal(internal) = style.display()
        {
            let list = match internal {
                DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup => {
                    Some(&mut layers.columns)
                }
                DisplayInternal::TableRowGroup
                | DisplayInternal::TableHeaderGroup
                | DisplayInternal::TableFooterGroup => Some(&mut layers.groups),
                DisplayInternal::TableRow => Some(&mut layers.rows),
                DisplayInternal::TableCell => {
                    // CSS 2.1 §17.6.1.1: `empty-cells: hide` suppresses the
                    // background and borders of cells with no content.
                    let hidden = style.inherited.empty_cells == EmptyCells::Hide
                        && style.inherited.border_collapse
                            == ferrite_css::values::BorderCollapse::Separate
                        && b.children.is_empty();
                    if hidden {
                        return;
                    }
                    Some(&mut layers.cells)
                }
                _ => None,
            };
            if let Some(list) = list {
                list.push(item);
                return;
            }
        }
        if let Some(n) = self.node_mut(target) {
            n.bg.push(item);
        }
    }

    fn new_node(
        &mut self,
        b: &'f BoxFragment,
        abs: Point,
        ctx: Ctx,
        kind: NewNode,
        position: Position,
    ) -> NodeIdx {
        let real = matches!(kind, NewNode::Real(_));
        let id = if real { self.context_id(b) } else { 0 };
        let idx = self.push_node(Node {
            frag: b,
            origin: abs,
            clip: ctx.clip,
            real,
            root: false,
            fixed: real && position == Position::Fixed,
            id,
            own: None,
            bg: Vec::new(),
            floats: Vec::new(),
            content: Vec::new(),
            outlines: Vec::new(),
            neg: Vec::new(),
            zero: Vec::new(),
            pos: Vec::new(),
        });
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
            NewNode::Atomic => self.push_content(ctx.node, Item::Node(idx)),
        }
        idx
    }

    fn push_deco(&mut self, parent: DecoId, b: &BoxFragment, abs: Point) -> DecoId {
        let style = &*b.style;
        let tr = &style.text_reset;
        let depth = self
            .tree
            .deco(parent)
            .map_or(0, |d| d.depth)
            .saturating_add(1);
        if depth > MAX_DECO_DEPTH {
            self.rep.report(
                "text decorations nested too deeply",
                "further decorating boxes are ignored",
            );
            return parent;
        }
        if tr.text_decoration_line.contains(TextDecorationLine::BLINK) {
            self.rep
                .report("text-decoration-line: blink", "not animated (CSS allows)");
        }
        let font_size = finite_or(style.font.size, 16.0).max(0.0);
        let thickness = tr
            .text_decoration_thickness
            .as_ref()
            .map(|t| finite_or(t.resolve(font_size), 0.0).clamp(0.0, 1.0e4));
        let baseline = match b.kind {
            BoxFragmentKind::Inline { .. } => {
                b.baseline.filter(|v| v.is_finite()).map(|v| abs.y + v)
            }
            _ => None,
        };
        let id = self.tree.decos.len() as DecoId;
        self.tree.decos.push(Deco {
            parent,
            depth,
            lines: tr.text_decoration_line,
            style: tr.text_decoration_style,
            color: tr.text_decoration_color.resolve(style.color()),
            thickness,
            font_size,
            baseline,
        });
        id
    }

    fn push_clip_node(&mut self, parent: ClipId, kind: ClipKind) -> ClipId {
        let depth = self.tree.clip(parent).map_or(0, |c| c.depth) + 1;
        if depth > MAX_CLIP_DEPTH {
            self.rep.report(
                "overflow clips nested too deeply",
                "deeper overflow clips are ignored",
            );
            return parent;
        }
        let id = self.tree.clips.len() as ClipId;
        self.tree.clips.push(ClipNode {
            parent,
            depth,
            kind,
        });
        id
    }

    /// The clip chain for `b`'s descendants: `parent` extended by `b`'s
    /// overflow clip or scroll frame (CSS Overflow 3 §3; `contain: paint`,
    /// CSS Contain 2 §3.3; replaced content clipped to the content box).
    fn children_clip(&mut self, b: &BoxFragment, abs: Point, parent: ClipId, root: bool) -> ClipId {
        let bx = &b.style.box_;
        if bx.overflow_x == Overflow::Visible
            && bx.overflow_y == Overflow::Visible
            && !bx.contain_paint
            && !matches!(
                b.kind,
                BoxFragmentKind::Replaced(ReplacedContent::BrokenImage)
            )
        {
            return parent;
        }
        let style = &*b.style;
        let bb = rect_at(abs, b.border_box.size);
        let widths = sanitize_sides(&b.border);
        if let BoxFragmentKind::Replaced(ReplacedContent::BrokenImage) = b.kind {
            if b.children.is_empty() {
                return parent;
            }
            let padding = sanitize_sides(&b.padding);
            let content = bb.inset(&widths).inset(&padding);
            let radii = inner_radii(
                &resolve_radii(style, &b.kind, bb.size),
                &crate::util::sides_add(&widths, &padding),
            );
            return self.push_clip_node(
                parent,
                ClipKind::Rect {
                    rect: content,
                    radii,
                },
            );
        }
        // `overflow` and `contain: paint` do not apply to non-atomic inline
        // boxes (CSS Overflow 3 §3, CSS Contain 2 §3.3).
        if matches!(
            b.kind,
            BoxFragmentKind::Inline { .. } | BoxFragmentKind::Marker
        ) {
            return parent;
        }
        // The root's overflow (and `<body>`'s when the root's is `visible`)
        // applies to the viewport, not to the element (CSS Overflow 3 §3.3).
        let propagated =
            root || (self.root_overflow_visible && b.node.is_some() && b.node == self.env.body);
        let contain = bx.contain_paint && !root;
        let (ox, oy) = if propagated {
            (Overflow::Visible, Overflow::Visible)
        } else {
            (bx.overflow_x, bx.overflow_y)
        };
        let clip_x = ox != Overflow::Visible || contain;
        let clip_y = oy != Overflow::Visible || contain;
        if !clip_x && !clip_y {
            return parent;
        }
        let pb = bb.inset(&widths);
        let mut rect = pb;
        if !clip_x {
            rect.origin.x -= UNCLIPPED_EXTENT;
            rect.size.width += 2.0 * UNCLIPPED_EXTENT;
        }
        if !clip_y {
            rect.origin.y -= UNCLIPPED_EXTENT;
            rect.size.height += 2.0 * UNCLIPPED_EXTENT;
        }
        let radii = if clip_x && clip_y {
            inner_radii(&resolve_radii(style, &b.kind, bb.size), &widths)
        } else {
            CornerRadii::ZERO
        };
        let scroll = b
            .scroll_id
            .filter(|_| clip_x && clip_y && (ox.is_scrollable() || oy.is_scrollable()));
        let mut id = parent;
        if scroll.is_none() || !radii.is_zero() {
            id = self.push_clip_node(id, ClipKind::Rect { rect, radii });
        }
        if let Some(sid) = scroll {
            let so = b.scrollable_overflow;
            let so = if so.is_finite() {
                so.translate(abs.x, abs.y)
            } else {
                pb
            };
            let content_size = Size::new(
                (so.max_x().max(pb.max_x()) - pb.min_x()).max(0.0),
                (so.max_y().max(pb.max_y()) - pb.min_y()).max(0.0),
            );
            let max_x = (content_size.width - pb.width()).max(0.0);
            let max_y = (content_size.height - pb.height()).max(0.0);
            let off = self
                .env
                .scroll_offsets
                .get(&sid)
                .copied()
                .unwrap_or(Point::ZERO);
            let offset = Point::new(
                finite_or(off.x, 0.0).clamp(0.0, max_x),
                finite_or(off.y, 0.0).clamp(0.0, max_y),
            );
            id = self.push_clip_node(
                id,
                ClipKind::Scroll {
                    id: ScrollId(sid),
                    clip: pb,
                    content_size,
                    offset,
                },
            );
        }
        id
    }
}

/// Does the style draw an outline (CSS UI 4 §4)?
pub(crate) fn has_outline(style: &ComputedStyle) -> bool {
    use ferrite_css::values::{LineStyle, OutlineStyle};
    let b = &style.border;
    let w = finite_or(b.outline_width, 0.0);
    w > 0.0
        && match b.outline_style {
            OutlineStyle::None => false,
            OutlineStyle::Auto => true,
            OutlineStyle::Line(s) => !matches!(s, LineStyle::None | LineStyle::Hidden),
        }
}

/// Is the inline direction right-to-left (for inline-piece edge slicing)?
pub(crate) fn is_rtl(style: &ComputedStyle) -> bool {
    style.inherited.direction == Direction::Rtl
}
