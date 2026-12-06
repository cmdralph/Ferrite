//! The fragment tree: layout's output and the paint builder's input.
//!
//! CONTRACT between `ferrite-layout` (producer) and `ferrite-paint`
//! (consumer). Fragments are immutable once built and `Arc`-shared, so an
//! unchanged subtree is reused as-is by incremental layout.
//!
//! Coordinates: every fragment's rect is relative to its parent fragment's
//! border-box origin. The root fragment is in page (canvas) coordinates.
//! Paint and hit testing accumulate offsets during traversal, which is why
//! moving a subtree never touches its descendants.
//!
//! Tree shape:
//! - Block containers hold block-level child boxes, or line fragments
//!   (inline formatting context), never both.
//! - Inline boxes broken across lines produce one `BoxFragment` per line
//!   piece, with `inline_edges` telling paint which sides carry
//!   border/padding/margin.
//! - Floats are children of the fragment of the block container they are
//!   in (their parent box, or the block container of the inline content
//!   holding them), so they paint and move with it; a float whose position
//!   was still unresolved when that container was finished (an adjoining
//!   float in an empty block) is a child of its block formatting context
//!   root instead. Absolutely positioned boxes are children of their
//!   containing block's fragment (a relatively positioned inline's first
//!   fragment when it is the containing block), in tree order among their
//!   siblings. Fixed-position boxes are children of the root fragment
//!   (unless a transformed, filtered or contained ancestor contains them),
//!   positioned against the initial containing block;
//!   paint recognizes them by `style.box_.position == Position::Fixed` and
//!   emits them in a `StackingContext` with `fixed: true` so they do not move
//!   with the root scroll.
//! - Paint derives stacking order (CSS 2.1 Appendix E) from each fragment's
//!   `style` (position, z-index, float, opacity, ...), not from tree order.
//! - Tables (details in `crate::table`): an optional wrapper (only with
//!   captions; anonymous `flow-root` style carrying the table's position,
//!   float, z-index, transform, opacity and margins) holds the table grid
//!   box (`display: table`, first: captions paint above it) and the
//!   captions. The grid box's children are the collapsed borders (below),
//!   column groups/columns, then row groups/rows in visual order, then
//!   cells inside the row they start in; each part's border box is the area
//!   its tracks cover (CSS 2.1 §17.5.1; paint draws part backgrounds
//!   inside the cells only, CSS Tables 3 §5.3.2) and parts never carry
//!   borders. With `border-collapse: collapse` neither the table nor its
//!   cells carry borders in their styles: cells are laid out with half of
//!   their resolved borders (`border` field) and end at their grid lines,
//!   and the grid box's first child, of kind
//!   [`BoxFragmentKind::CollapsedBorders`], holds the resolved borders as
//!   pieces to paint ([`CollapsedBorders`]). An `empty-cells: hide` cell
//!   has no children and no borders in its style.
//! - List markers: an outside `::marker` is a `BoxFragmentKind::Marker`
//!   child of the list item (`pseudo: Some(Marker)`); its content is a
//!   `TextFragment` or line boxes (images, several pieces). Inside markers
//!   are ordinary inline box pieces with `pseudo: Some(Marker)`.

use std::sync::Arc;

use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_dom::NodeId;
use ferrite_gfx::{FontId, FontMetrics, GlyphId, ImageKey, Rect, SideOffsets};

#[derive(Clone, Debug)]
pub enum Fragment {
    Box(Arc<BoxFragment>),
    Line(Arc<LineFragment>),
    Text(Arc<TextFragment>),
}

impl Fragment {
    /// The fragment's rect relative to its parent.
    pub fn rect(&self) -> Rect {
        match self {
            Fragment::Box(b) => b.border_box,
            Fragment::Line(l) => l.rect,
            Fragment::Text(t) => t.rect,
        }
    }
}

/// Which sides of an inline box piece carry its border/padding/margin.
/// A box split across lines draws its start edge only on the first piece
/// and its end edge only on the last (`box-decoration-break: slice`).
/// `start`/`end` are the inline-start/end sides in the box's own
/// `direction` (the right side is the start of a `direction: rtl` box); a
/// box split by bidi reordering gets them in visual order (CSS Writing
/// Modes 3 §2.4.5). The fragment's `border`/`padding`/`margin` already have
/// the suppressed physical sides zeroed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineEdges {
    pub start: bool,
    pub end: bool,
}

impl Default for InlineEdges {
    fn default() -> Self {
        Self {
            start: true,
            end: true,
        }
    }
}

/// Content of a replaced element.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplacedContent {
    /// Decoded image, painted into the content box with `object-fit` /
    /// `object-position` (already resolved into `dest`, which is relative to
    /// the fragment's border box).
    Image { key: ImageKey, dest: Rect },
    /// Image not (yet) available: paint draws nothing, or the alt text
    /// (laid out as ordinary children).
    BrokenImage,
    /// `<canvas>` backing store (Milestone 10).
    Canvas { key: Option<ImageKey> },
    /// `<iframe>` (Milestone 10): painted by compositing the child document.
    Iframe { frame_id: u64 },
    /// Form control rendered by the UA (Milestone 5).
    FormControl,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BoxFragmentKind {
    /// Block container, flex/grid container, table wrapper, cell, and so on.
    Block,
    /// A piece of an inline box on one line.
    Inline {
        edges: InlineEdges,
    },
    /// Atomic inline (inline-block, inline-table, inline-flex, ...).
    AtomicInline,
    Replaced(ReplacedContent),
    /// List item marker (`::marker`, outside position).
    Marker,
    /// The collapsed borders of a table (CSS 2.1 §17.6.2), see
    /// [`CollapsedBorders`]: the first child of a collapsing table's grid
    /// box, anonymous, childless, covering the grid box's border box.
    CollapsedBorders(Arc<CollapsedBorders>),
}

/// The collapsed borders of one table (CSS 2.1 §17.6.2, CSS Tables 3
/// §3.7 and §5.3.3.1), resolved and placed by layout (`crate::table`):
/// the straight pieces to paint, each painted once, in order, after all
/// the table's backgrounds (CSS 2.1 Appendix E.2 step 2).
///
/// Every grid edge segment (one row or column long) holds the winner of
/// the conflict resolution of §17.6.2.1, centred on its grid line. Where
/// grid lines cross, the joint (as wide as the widest vertical border
/// there and as tall as the widest horizontal one) belongs to the winner
/// of the borders meeting there (wider, then by style, then by origin;
/// ties: the one before the joint in the row direction, then above it,
/// then after it, then below it); the others stop at the joint's edge.
/// Consecutive segments of one line with the same border and nothing
/// between them are merged into one piece (so dashes run continuously).
/// The cells' fragments carry no borders in this model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CollapsedBorders {
    pub segments: Vec<CollapsedBorderSegment>,
}

/// One painted piece of a collapsed border.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollapsedBorderSegment {
    /// The area covered, relative to the carrying fragment's border box.
    pub rect: Rect,
    /// Along a horizontal grid line: painted like the top border of
    /// `rect` (`rect.height()` wide); otherwise like its left border.
    pub horizontal: bool,
    /// The style to draw: never `none` or `hidden`; `inset` and `outset`
    /// are already mapped to `ridge` and `groove` (CSS 2.1 §17.6.3).
    pub style: ferrite_css::values::LineStyle,
    /// Absolute color.
    pub color: ferrite_gfx::Color,
}

/// A CSS box (or one line-piece of an inline box).
#[derive(Clone, Debug)]
pub struct BoxFragment {
    /// Generating element (`None` for anonymous boxes).
    pub node: Option<NodeId>,
    pub pseudo: Option<PseudoElement>,
    pub style: Arc<ComputedStyle>,
    pub kind: BoxFragmentKind,
    /// Border box, relative to the parent fragment's border-box origin.
    pub border_box: Rect,
    /// Used border widths (0 for sides suppressed by `inline_edges`).
    pub border: SideOffsets,
    /// Used padding.
    pub padding: SideOffsets,
    /// Used margins (for devtools and the box-model overlay).
    pub margin: SideOffsets,
    pub children: Vec<Fragment>,
    /// Scrollable overflow rectangle, relative to this fragment's border-box
    /// origin (CSS Overflow 3 §2.2). Includes the padding box.
    pub scrollable_overflow: Rect,
    /// First baseline relative to the border-box top, if any (alignment, tables, flex).
    pub baseline: Option<f32>,
    /// For scroll containers: stable id for the compositor's scroll frames.
    pub scroll_id: Option<u64>,
}

impl BoxFragment {
    pub fn padding_box(&self) -> Rect {
        Rect::new(0.0, 0.0, self.border_box.width(), self.border_box.height()).inset(&self.border)
    }

    pub fn content_box(&self) -> Rect {
        self.padding_box().inset(&self.padding)
    }
}

/// One line box of an inline formatting context (CSS 2.1 §9.4.2).
#[derive(Clone, Debug)]
pub struct LineFragment {
    /// Relative to the containing block container's border-box origin.
    pub rect: Rect,
    /// Baseline position relative to `rect`'s top.
    pub baseline: f32,
    /// Inline box pieces, text runs and atomic inlines on this line, in
    /// visual order (bidi-reordered).
    pub children: Vec<Fragment>,
}

/// One shaped glyph positioned relative to the text fragment's origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    pub id: GlyphId,
    /// Pen position relative to the fragment's left edge.
    pub x: f32,
    /// Vertical offset from the fragment's baseline (usually 0).
    pub y: f32,
}

/// Glyphs of one font (fallback may split a fragment into several runs).
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphRunData {
    pub font: FontId,
    /// Font size in CSS px.
    pub size: f32,
    pub glyphs: Vec<PositionedGlyph>,
    pub is_color: bool,
}

/// A run of text on one line with uniform style.
#[derive(Clone, Debug)]
pub struct TextFragment {
    /// The Text node (or the element, for generated content and markers).
    pub node: NodeId,
    /// Style of the box the text belongs to (the parent element, or the
    /// pseudo-element for generated content).
    pub style: Arc<ComputedStyle>,
    /// Relative to the parent fragment (the line, or an inline box piece).
    pub rect: Rect,
    /// Baseline position relative to `rect`'s top.
    pub baseline: f32,
    pub runs: Vec<GlyphRunData>,
    /// Metrics of the primary font (paint uses them for text decorations).
    pub metrics: FontMetrics,
    /// UTF-8 byte range in the Text node's data, for selection and hit
    /// testing (`None` for generated text).
    pub source_range: Option<std::ops::Range<usize>>,
    /// The rendered text after whitespace processing and text-transform
    /// (for find-in-page, copy and reader mode).
    pub text: Arc<str>,
}

/// The complete output of a layout pass.
#[derive(Clone, Debug, Default)]
pub struct FragmentTree {
    /// Fragment of the root element (`None` for an empty document).
    pub root: Option<Arc<BoxFragment>>,
    /// The initial containing block (viewport rect at the scroll origin).
    pub initial_containing_block: Rect,
    /// Element whose background propagates to the canvas (CSS Backgrounds 3
    /// §2.11.2: the root, or `<body>` when the root's background is
    /// transparent), with its computed style.
    pub canvas_background: Option<(NodeId, Arc<ComputedStyle>)>,
}
