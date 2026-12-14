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
use std::ops::Range;
use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Direction, Display, DisplayInside, DisplayInternal, EmptyCells, LengthPercentageOrAuto,
    Overflow, Position, TextDecorationLine, TextDecorationStyle, ZIndex,
};
use ferrite_dom::NodeId;
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size};
use ferrite_layout::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, LineFragment, ReplacedContent, TextFragment,
};

use crate::border::{inner_radii, resolve_radii};
use crate::clip::{clip_path, css_clip_rect};
use crate::display_list::{ClipPath, ScrollId, StickyFrame};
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
    /// The style whose effects (opacity, filters, blending) the node
    /// applies instead of its fragment's: the inline ancestor of a block
    /// in an inline box (block-in-inline, CSS 2.1 §9.2.1.1).
    pub effects: Option<Arc<ComputedStyle>>,
    /// Real nodes: the `clip` rectangle (CSS 2.1 §11.1.2), applied to
    /// everything the context paints. (Pseudo nodes put theirs in the clip
    /// chain instead.)
    pub css_clip: Option<Rect>,
    /// Real nodes: the `clip-path` (CSS Masking 1 §5.1).
    pub clip_path: Option<ClipPath>,
    /// Real nodes: `position: sticky` parameters (CSS Position 3 §3.4).
    pub sticky: Option<StickyFrame>,
    /// Real nodes: a child stacking context blends (`mix-blend-mode`), so
    /// this context must be an isolated group (CSS Compositing 1 §3.2:
    /// "everything in CSS that creates a stacking context must be
    /// considered an 'isolated' group").
    pub blends: bool,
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
    /// `text-underline-offset` of the decorating box in px (`None` =
    /// `auto`; percentages are of its font size, §2.8).
    pub underline_offset: Option<f32>,
    /// `text-underline-position: under` (§2.7): measured from the
    /// text-under edge instead of the alphabetic baseline.
    pub underline_under: bool,
    /// `text-decoration-skip-ink` is not `none` (§2.5).
    pub skip_ink: bool,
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
    /// `box-decoration-break: slice` for inline boxes split into several
    /// pieces (CSS Fragmentation 3 §5.4): per piece (by fragment address),
    /// the inline offset of the piece within the unbroken box and the
    /// unbroken box's width, for positioning background images.
    pub inline_slices: HashMap<usize, (f32, f32)>,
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
    /// The viewport size (percentage basis of root-scroller sticky insets).
    pub viewport: Size,
    /// The `<body>` element, whose overflow propagates to the viewport when
    /// the root's is `visible` (CSS Overflow 3 §3.3).
    pub body: Option<NodeId>,
    /// The document, for the tree order of positioned boxes (§E.2 steps 3,
    /// 8 and 9 paint in tree order, while layout places out-of-flow
    /// fragments under their containing block).
    pub doc: Option<&'a ferrite_dom::Document>,
    /// Computed styles, for inline ancestors of blocks in inline boxes.
    pub styles: Option<&'a ferrite_css::StyleMap>,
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
    /// Absolute content box of the nearest block container ancestor: the
    /// containing block of a sticky box (CSS Position 3 §3.4).
    cb_content: Rect,
    /// The nearest ancestor scroll container: its scroll frame id and
    /// padding box (the scrollport at scroll offset zero).
    scroller: Option<(ScrollId, Rect)>,
    /// A direct child of the root fragment, when the root pins its fixed
    /// children ([`ferrite_layout::hit::root_pins_fixed`]): the only boxes
    /// that are emitted as fixed, as hit testing and the geometry index
    /// treat them.
    pins_fixed: bool,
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
    /// Pieces of inline boxes with background images, in visit order:
    /// (fragment address, element and pseudo-element key, width).
    inline_pieces: Vec<(usize, u64, f32)>,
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
        inline_pieces: Vec::new(),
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
        underline_offset: None,
        underline_under: false,
        skip_ink: false,
    });
    b.run(root);
    b.slice_inline_pieces();
    let mut order = env
        .doc
        .filter(|_| TreeOrder::needed(&b.tree))
        .map(TreeOrder::new);
    let mut tree = b.tree;
    for i in 0..tree.nodes.len() {
        // Stable: equal z-index keeps tree order (§E.2 steps 3, 8 and 9).
        // Fragment order is tree order except for out-of-flow boxes, which
        // layout places under their containing block: with the document,
        // sort by DOM tree order (pseudo-elements at their box-tree place)
        // the lists that hold one (the others already are in tree order).
        let order = order.as_mut().filter(|_| {
            tree.nodes
                .get(i)
                .is_some_and(|n| TreeOrder::node_may_be_out_of_order(&tree, n))
        });
        if let Some(order) = order {
            let Some(node) = tree.nodes.get(i) else { break };
            let zero = order.sorted(&tree, node.zero.iter().map(|&c| (0, c)));
            let neg = order.sorted(&tree, node.neg.iter().copied());
            let pos = order.sorted(&tree, node.pos.iter().copied());
            let Some(node) = tree.nodes.get_mut(i) else {
                break;
            };
            node.zero = zero.into_iter().map(|(_, c)| c).collect();
            node.neg = neg;
            node.pos = pos;
        } else if let Some(node) = tree.nodes.get_mut(i) {
            node.neg.sort_by_key(|&(z, _)| z);
            node.pos.sort_by_key(|&(z, _)| z);
        }
    }
    tree
}

/// DOM tree order of boxes, for the stacking-context lists that need
/// sorting. A key is a sequence compared lexicographically:
///
/// - while cheap, an element's path of sibling positions from the root
///   (each `+ 4`), then `1` for `::marker`, `2` for other pseudo-elements
///   before the children, `u64::MAX` for `::after` (box-tree order:
///   the element, `::marker`, `::before`, children, `::after`). Only the
///   ancestors of the boxes being sorted are visited, and each parent's
///   children are counted once;
/// - past a budget proportional to the document (deep trees, many boxes
///   to sort), one preorder walk of the whole document numbers every node
///   and keys are single positions (`::after` after its element's
///   subtree).
struct TreeOrder<'d> {
    doc: &'d ferrite_dom::Document,
    /// Per node, its position among its siblings (`u32::MAX`: not counted
    /// yet); all children of a parent are counted together.
    sibling: Vec<u32>,
    /// Preorder positions and the last position in each subtree, once
    /// paths went past the budget.
    full: Option<(Vec<u32>, Vec<u32>)>,
    /// Key storage for the list being sorted.
    keys: Vec<u64>,
    /// Path components pushed so far, against `budget`.
    spent: usize,
    budget: usize,
}

/// A path ran past the budget.
struct OverBudget;

impl<'d> TreeOrder<'d> {
    fn new(doc: &'d ferrite_dom::Document) -> Self {
        let len = doc.len().saturating_add(1);
        TreeOrder {
            doc,
            sibling: vec![u32::MAX; len],
            full: None,
            keys: Vec::new(),
            spent: 0,
            budget: len.saturating_mul(2).max(4096),
        }
    }

    /// Only when some stacking context paints an absolutely positioned
    /// box among other positioned boxes or contexts (otherwise fragment
    /// order already is tree order).
    fn needed(tree: &PaintTree<'_>) -> bool {
        tree.nodes
            .iter()
            .any(|n| Self::node_may_be_out_of_order(tree, n))
    }

    fn node_may_be_out_of_order(tree: &PaintTree<'_>, n: &Node<'_>) -> bool {
        Self::may_be_out_of_order(tree, n.zero.iter())
            || Self::may_be_out_of_order(tree, n.neg.iter().map(|(_, c)| c))
            || Self::may_be_out_of_order(tree, n.pos.iter().map(|(_, c)| c))
    }

    /// Whether a stacking context's child list can be out of tree order:
    /// it holds an absolutely positioned box among other entries.
    fn may_be_out_of_order<'a>(
        tree: &PaintTree<'_>,
        mut list: impl ExactSizeIterator<Item = &'a NodeIdx>,
    ) -> bool {
        list.len() > 1
            && list.any(|idx| {
                tree.nodes
                    .get(*idx as usize)
                    .is_some_and(|n| n.frag.style.box_.position.is_absolutely_positioned())
            })
    }

    /// The entries stably sorted by z-index, then tree order. Boxes without
    /// an element (anonymous boxes) keep the key of the entry before them.
    fn sorted(
        &mut self,
        tree: &PaintTree<'_>,
        list: impl Iterator<Item = (i32, NodeIdx)> + Clone,
    ) -> Vec<(i32, NodeIdx)> {
        loop {
            let full = self.full.is_some();
            self.keys.clear();
            let mut prev = 0..0;
            let keyed: Vec<(i32, Range<usize>, NodeIdx)> = list
                .clone()
                .map(|(z, c)| {
                    if let Some(k) = tree.nodes.get(c as usize).and_then(|n| self.key(n.frag)) {
                        prev = k;
                    }
                    (z, prev.clone(), c)
                })
                .collect();
            if self.full.is_some() != full {
                // Switched to preorder positions part way: key the whole
                // list again so that all its keys compare alike.
                continue;
            }
            let mut keyed = keyed;
            let keys = &self.keys;
            keyed.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| keys.get(a.1.clone()).cmp(&keys.get(b.1.clone())))
            });
            return keyed.into_iter().map(|(z, _, c)| (z, c)).collect();
        }
    }

    /// Pushes the tree-order key of a box (its element or pseudo-element)
    /// and returns where it is in `keys`; `None` for anonymous boxes and
    /// nodes outside the document tree.
    fn key(&mut self, b: &BoxFragment) -> Option<Range<usize>> {
        let n = b.node?;
        let start = self.keys.len();
        if self.full.is_none() {
            match self.push_path(n) {
                Ok(true) => {
                    self.keys.push(match b.pseudo {
                        None => return Some(start..self.keys.len()),
                        Some(ferrite_css::PseudoElement::Marker) => 1,
                        Some(ferrite_css::PseudoElement::After) => u64::MAX,
                        Some(_) => 2,
                    });
                    return Some(start..self.keys.len());
                }
                Ok(false) => {
                    self.keys.truncate(start);
                    return None;
                }
                Err(OverBudget) => {
                    self.keys.truncate(start);
                    self.full = Some(preorder(self.doc));
                }
            }
        }
        let (pre, end) = self.full.as_ref()?;
        let p = u64::from(*pre.get(n.index()).filter(|&&p| p != u32::MAX)?);
        self.keys.push(match b.pseudo {
            None => p * 4,
            Some(ferrite_css::PseudoElement::Marker) => p * 4 + 1,
            Some(ferrite_css::PseudoElement::After) => {
                u64::from(end.get(n.index()).copied().unwrap_or(0)) * 4 + 3
            }
            Some(_) => p * 4 + 2,
        });
        Some(start..self.keys.len())
    }

    /// Pushes the sibling positions from the root down to `n`; `false`
    /// when `n` is not in the document tree.
    fn push_path(&mut self, n: NodeId) -> Result<bool, OverBudget> {
        let start = self.keys.len();
        let root = self.doc.root();
        let mut cur = n;
        while cur != root {
            let Some(parent) = self.doc.parent(cur) else {
                return Ok(false);
            };
            if self.spent >= self.budget {
                return Err(OverBudget);
            }
            self.spent += 1;
            let position = self.sibling_position(parent, cur);
            self.keys.push(u64::from(position) + 4);
            cur = parent;
        }
        if let Some(path) = self.keys.get_mut(start..) {
            path.reverse();
        }
        Ok(true)
    }

    fn sibling_position(&mut self, parent: NodeId, child: NodeId) -> u32 {
        if self.sibling.get(child.index()) == Some(&u32::MAX) {
            let mut position = 0u32;
            let mut next = self.doc.first_child(parent);
            while let Some(c) = next {
                if let Some(slot) = self.sibling.get_mut(c.index()) {
                    *slot = position;
                }
                position = position.saturating_add(1);
                next = self.doc.next_sibling(c);
            }
        }
        self.sibling.get(child.index()).copied().unwrap_or(0)
    }
}

/// Every node's preorder position in the document, and the last position
/// in its subtree, in one walk.
fn preorder(doc: &ferrite_dom::Document) -> (Vec<u32>, Vec<u32>) {
    let len = doc.len().saturating_add(1);
    let mut pre = vec![u32::MAX; len];
    let mut end = vec![0u32; len];
    let root = doc.root();
    let mut next: u32 = 0;
    let mut cur = Some(root);
    while let Some(n) = cur {
        if let Some(slot) = pre.get_mut(n.index()) {
            *slot = next;
        }
        next = next.saturating_add(1);
        if let Some(child) = doc.first_child(n) {
            cur = Some(child);
            continue;
        }
        // Leave `n` and every ancestor whose last child it ends.
        let mut up = n;
        cur = loop {
            if let Some(slot) = end.get_mut(up.index()) {
                *slot = next - 1;
            }
            if up == root {
                break None;
            }
            if let Some(s) = doc.next_sibling(up) {
                break Some(s);
            }
            match doc.parent(up) {
                Some(p) => up = p,
                None => break None,
            }
        };
    }
    (pre, end)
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

/// Table rows, row groups, columns and column groups (internal table
/// boxes that are not block containers).
fn is_table_track_or_group(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Internal(
            DisplayInternal::TableRowGroup
                | DisplayInternal::TableHeaderGroup
                | DisplayInternal::TableFooterGroup
                | DisplayInternal::TableRow
                | DisplayInternal::TableColumnGroup
                | DisplayInternal::TableColumn
        )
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
        let root_clip_path = clip_path(root, origin, self.rep);
        let idx = self.push_node(Node {
            frag: root,
            origin,
            clip: NO_CLIP,
            real: true,
            root: true,
            fixed: false,
            id,
            effects: None,
            css_clip: None,
            clip_path: root_clip_path,
            sticky: None,
            blends: false,
            own: None,
            bg: Vec::new(),
            floats: Vec::new(),
            content: Vec::new(),
            outlines: Vec::new(),
            neg: Vec::new(),
            zero: Vec::new(),
            pos: Vec::new(),
        });
        let icb = Rect {
            origin: Point::ZERO,
            size: self.env.viewport,
        };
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
            cb_content: icb,
            scroller: None,
            pins_fixed: false,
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
            // A block inside an inline box that creates a stacking context
            // or is positioned paints as part of that inline (CSS 2.1
            // §9.2.1.1 block-in-inline; the inline has no box around it).
            let owner = match (&want, &b.kind) {
                (None, BoxFragmentKind::Block) if !ctx.in_line => self.inline_owner(b),
                _ => None,
            };
            let want = match &owner {
                Some(o) if o.creates_stacking_context() => Some(NewNode::Real(
                    match (o.box_.position != Position::Static, &o.box_.z_index) {
                        (true, ZIndex::Integer(z)) => *z,
                        _ => 0,
                    },
                )),
                Some(_) => Some(NewNode::Positioned),
                None => want,
            };
            match want {
                Some(_) if ctx.depth >= MAX_NODE_DEPTH => {
                    self.rep.report(
                        "stacking contexts nested too deeply",
                        "deeper boxes are painted in their parent's normal flow",
                    );
                    None
                }
                Some(kind) => {
                    let idx = self.new_node(b, abs, ctx, kind, position);
                    if let Some(o) = owner
                        && let Some(n) = self.node_mut(idx)
                    {
                        n.effects = Some(o);
                    }
                    Some(idx)
                }
                None => None,
            }
        };
        let target = node_idx.unwrap_or(ctx.node);
        let is_table = is_table_box(style);

        // ---- clipping of the box itself and its descendants ----
        // `clip` (CSS 2.1 §11.1.2) and `clip-path` (CSS Masking 1 §5.1)
        // clip the element's own painting and its descendants'. Real
        // stacking contexts apply them around everything they paint
        // (hoisted descendants included); other boxes (`clip` on an
        // absolutely positioned box with `z-index: auto`) extend the clip
        // chain, which their hoisted positioned descendants inherit through
        // the fragment tree (the box is their containing block).
        let real_node = node_idx
            .and_then(|n| self.tree.nodes.get(n as usize))
            .is_some_and(|n| n.real);
        let css_clip = if root_node.is_none() {
            css_clip_rect(b, abs)
        } else {
            None
        };
        let mut own_clip = ctx.clip;
        if let Some(rect) = css_clip {
            if real_node {
                if let Some(n) = node_idx.and_then(|n| self.node_mut(n)) {
                    n.css_clip = Some(rect);
                }
            } else {
                own_clip = self.push_clip_node(
                    ctx.clip,
                    ClipKind::Rect {
                        rect,
                        radii: CornerRadii::ZERO,
                    },
                );
                if let Some(n) = node_idx.and_then(|n| self.node_mut(n)) {
                    n.clip = own_clip;
                }
            }
        }

        // ---- the box's own decorations ----
        let deco_item = Item::Box {
            frag: b,
            origin: abs,
            clip: own_clip,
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
            BoxFragmentKind::Inline { .. } => {
                // `clone` (CSS Fragmentation 3 §5.4) repeats borders,
                // padding and radii on every piece: layout gives each piece
                // both edges (`InlineEdges`) and paint follows them, positioning
                // backgrounds per piece.
                if style.box_.box_decoration_break == ferrite_css::values::BoxDecorationBreak::Slice
                    && style.background.layers.iter().any(|l| l.image.is_some())
                    && let Some(n) = b.node
                {
                    let key =
                        (u64::from(n.to_u32()) << 8) | b.pseudo.map_or(0u64, |p| p as u64 + 1);
                    let addr = std::ptr::from_ref::<BoxFragment>(b) as usize;
                    self.inline_pieces.push((
                        addr,
                        key,
                        finite_or(b.border_box.width(), 0.0).max(0.0),
                    ));
                }
                self.push_content(target, deco_item)
            }
            BoxFragmentKind::Marker => {
                self.push_content(target, deco_item);
                if !marker_has_content(b) {
                    self.push_content(
                        target,
                        Item::Bullet {
                            frag: b,
                            origin: abs,
                            clip: own_clip,
                        },
                    );
                }
            }
            BoxFragmentKind::Replaced(_) => {
                let content = Item::Replaced {
                    frag: b,
                    origin: abs,
                    clip: own_clip,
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
        // Columns and column groups take only borders, backgrounds, width
        // and visibility (CSS 2.1 §17.3): no outline.
        if has_outline(style)
            && !matches!(
                style.display(),
                Display::Internal(DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup)
            )
            && let Some(node) = self.node_mut(target)
        {
            node.outlines.push(Item::Outline {
                frag: b,
                origin: abs,
                clip: own_clip,
            });
        }

        // ---- context for the children ----
        let mut child = ctx;
        child.origin = abs;
        child.pins_fixed = root_node.is_some() && ferrite_layout::hit::root_pins_fixed(b);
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
        // Sticky boxes' containing block: the nearest block container
        // (table rows and groups are not; sticky cells stick in the table).
        if matches!(
            b.kind,
            BoxFragmentKind::Block | BoxFragmentKind::AtomicInline
        ) && !is_table_track_or_group(style)
        {
            let pad = sanitize_sides(&b.padding);
            let mut content = rect_at(abs, b.border_box.size)
                .inset(&sanitize_sides(&b.border))
                .inset(&pad);
            // In a scroll container the containing block extends over the
            // scrolled content: a sticky child sticks while any of it
            // scrolls by (as browsers use the scrollable overflow area).
            if b.scroll_id.is_some() {
                let so = b.scrollable_overflow.translate(abs.x, abs.y);
                if so.is_finite() {
                    content = content.union(&Rect::from_points(
                        content.origin,
                        Point::new(so.max_x() - pad.right, so.max_y() - pad.bottom),
                    ));
                }
            }
            if content.is_finite() {
                child.cb_content = content;
            }
        }
        child.clip = self.children_clip(b, abs, own_clip, root_node.is_some(), &mut child);
        for c in b.children.iter().rev() {
            stack.push(Work::Frag(c, child));
        }
    }

    /// Offsets and widths of the unbroken boxes of sliced inline pieces
    /// (pieces are visited in line order, left to right on each line).
    fn slice_inline_pieces(&mut self) {
        if self.inline_pieces.is_empty() {
            return;
        }
        let mut totals: HashMap<u64, (f32, u32)> = HashMap::new();
        for &(_, key, w) in &self.inline_pieces {
            let e = totals.entry(key).or_insert((0.0, 0));
            e.0 += w;
            e.1 += 1;
        }
        let mut offsets: HashMap<u64, f32> = HashMap::new();
        for &(addr, key, w) in &self.inline_pieces {
            let Some(&(total, count)) = totals.get(&key) else {
                continue;
            };
            if count < 2 {
                continue;
            }
            let off = offsets.entry(key).or_insert(0.0);
            self.tree.inline_slices.insert(addr, (*off, total));
            *off += w;
        }
    }

    /// For an in-flow block whose DOM parent is an inline box (the block
    /// split the inline, CSS 2.1 §9.2.1.1): the style of the nearest
    /// inline ancestor (up to the block container) that creates a stacking
    /// context or is positioned. Needs the document and the styles.
    fn inline_owner(&mut self, b: &BoxFragment) -> Option<Arc<ComputedStyle>> {
        let (doc, styles) = (self.env.doc?, self.env.styles?);
        let n = b.node?;
        if b.pseudo.is_some() || b.style.is_out_of_flow() {
            return None;
        }
        let mut cur = doc.parent_element(n);
        for _ in 0..MAX_DECO_DEPTH {
            let p = cur?;
            let s = styles.get(p)?;
            if s.display() != Display::INLINE {
                return None;
            }
            if s.creates_stacking_context() || s.position() != Position::Static {
                return Some(Arc::clone(s));
            }
            cur = doc.parent_element(p);
        }
        None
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
        let (clip_path, sticky) = if real {
            (
                clip_path(b, abs, self.rep),
                if position == Position::Sticky {
                    self.sticky_frame(b, abs, ctx, id)
                } else {
                    None
                },
            )
        } else {
            (None, None)
        };
        if real
            && b.style.box_.mix_blend_mode != ferrite_css::values::BlendModeValue::Normal
            && let Some(parent) = self.node_mut(ctx.real)
        {
            parent.blends = true;
        }
        let idx = self.push_node(Node {
            frag: b,
            origin: abs,
            clip: ctx.clip,
            real,
            root: false,
            fixed: real && position == Position::Fixed && ctx.pins_fixed,
            id,
            effects: None,
            css_clip: None,
            clip_path,
            sticky,
            blends: false,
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
            underline_offset: style
                .inherited
                .text_underline_offset
                .as_ref()
                .map(|o| finite_or(o.resolve(font_size), 0.0).clamp(-1.0e4, 1.0e4)),
            underline_under: style.inherited.text_underline_position.under,
            skip_ink: style.inherited.text_decoration_skip_ink
                != ferrite_css::values::TextDecorationSkipInk::None,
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
    fn children_clip(
        &mut self,
        b: &BoxFragment,
        abs: Point,
        parent: ClipId,
        root: bool,
        child: &mut Ctx,
    ) -> ClipId {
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
        // boxes (CSS Overflow 3 §3, CSS Contain 2 §3.3), nor to internal
        // table boxes other than cells: `overflow` applies to block
        // containers (CSS 2.1 §11.1.1), and table rows, row groups,
        // columns and column groups are not.
        if matches!(
            b.kind,
            BoxFragmentKind::Inline { .. } | BoxFragmentKind::Marker
        ) || is_table_track_or_group(style)
        {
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
            child.scroller = Some((ScrollId(sid), pb));
        }
        id
    }

    /// The `position: sticky` frame of a box (CSS Position 3 §3.4): its
    /// border box, its containing block's content box, the nearest
    /// scrollport (the nearest ancestor scroll container's padding box,
    /// or the viewport) and the resolved insets. Percentage insets are of
    /// the scrollport's size. Rects are in page coordinates at scroll
    /// offset zero (scroll frame content keeps its laid-out coordinates).
    /// `None` when every inset is `auto` (the box never sticks).
    fn sticky_frame(
        &mut self,
        b: &BoxFragment,
        abs: Point,
        ctx: Ctx,
        id: u64,
    ) -> Option<StickyFrame> {
        let (scroll, port) = match ctx.scroller {
            Some((sid, pb)) => (Some(sid), Some(pb)),
            None => (None, None),
        };
        let basis = port.map_or(self.env.viewport, |p| p.size);
        let inset = |k: usize, along: f32| -> Option<f32> {
            match b.style.box_.inset.get(k)? {
                LengthPercentageOrAuto::Auto => None,
                LengthPercentageOrAuto::Length(l) => {
                    Some(finite_or(l.resolve(along), 0.0).clamp(-1.0e7, 1.0e7))
                }
            }
        };
        let insets = [
            inset(0, basis.height),
            inset(1, basis.width),
            inset(2, basis.height),
            inset(3, basis.width),
        ];
        if insets.iter().all(Option::is_none) {
            return None;
        }
        let sticky_rect = rect_at(abs, b.border_box.size);
        if !sticky_rect.is_finite() || !ctx.cb_content.is_finite() {
            return None;
        }
        Some(StickyFrame {
            id,
            scroll,
            scrollport: port,
            sticky_rect,
            containing_rect: ctx.cb_content,
            insets,
        })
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
