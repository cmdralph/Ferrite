//! Layout: box tree generation and the formatting contexts (CSS 2.1 §9–10,
//! CSS Display 3, CSS Inline 3, CSS Text 3, Flexbox, Grid, Tables).
//!
//! CONTRACT used by `ferrite-engine` and `ferrite-paint`: [`LayoutTree`],
//! [`LayoutContext`], [`ImageResources`], [`HitTestResult`], and the
//! [`fragment`] tree consumed by the paint builder.
//!
//! # Internal architecture
//!
//! ```text
//! DOM + StyleMap ──▶ box_tree (build, incremental) ──▶ flow::Layouter ──▶ fragment::FragmentTree
//!                                                     ├─ flow       block formatting contexts, margins, BFC roots
//!                                                     ├─ float      FloatContext (exclusions, rules 1–9)
//!                                                     ├─ inline/    inline formatting contexts (lines, text)
//!                                                     ├─ table/     table layout
//!                                                     ├─ grid/      grid layout (CSS Grid 2, subgrids)
//!                                                     ├─ flex/      flex layout (CSS Flexbox 1)
//!                                                     ├─ generated/ list markers, ::before/::after text
//!                                                     ├─ positioned absolute/fixed (hoisting)
//!                                                     └─ replaced   replaced sizing, object-fit
//! hit                hit testing and border-box queries over the fragment tree
//! ```
//!
//! - [`box_tree`]: the persistent box tree, an arena of [`box_tree::LayoutBox`]
//!   addressed by `BoxId`, built per CSS Display 3 / CSS 2.1 §9.2 (anonymous
//!   boxes, block-in-inline splitting, whitespace between blocks,
//!   `::before`/`::after`/`::marker` boxes, replaced elements and form
//!   controls, `<br>`/`<wbr>`, anonymous table parts). The box tree depth
//!   is capped (`box_tree::build::MAX_DEPTH`).
//! - [`flow`]: the `Layouter`, which owns one layout pass. Block layout
//!   uses a sequential state (`Seq`) per block formatting context for
//!   margin collapsing and floats in BFC coordinates; boxes that establish
//!   an independent formatting context (BFC roots, tables, replaced
//!   elements, inline-blocks, floats, abspos) go through
//!   `Layouter::layout_independent`. Results are cached per box
//!   (`flow::BoxCache`) keyed by their inputs, so clean subtrees return
//!   their `Arc`'d fragments unchanged. Intrinsic (min/max-content) sizes
//!   are cached per box too, so nested shrink-to-fit stays linear.
//!   Margin collapsing (`flow::Seq`) follows CSS 2.1 §8.3.1 with the
//!   browsers' handling of its loose ends: floats placed while an
//!   enclosing block's top is unresolved are *adjoining* and move to where
//!   the margins resolve; a box with `clear` computes its hypothetical
//!   position with the margins of its first descendants, clears adjoining
//!   floats by resolving the margins before it, absorbs its children's
//!   adjoining margins, and keeps collapsed-through margins inside its
//!   parent; empty boxes collapsing with their parent's top margin take the
//!   parent's top edge. Boxes establishing a new formatting context are
//!   placed in layout opportunities beside the floats (as in Blink).
//!   Floats are children of the block container they are in, in tree
//!   order (so they paint with positioned ancestors).
//! - [`float`]: `FloatContext`, the exclusion API the inline code calls to
//!   shorten line boxes (`available_inline_space`), and float placement
//!   (CSS 2.1 §9.5.1 rules 1–9, counting floats outside the containing
//!   block).
//! - [`inline`]: inline formatting contexts — white space processing,
//!   `text-transform`, synthesized small capitals, UAX #14 line breaking
//!   with the CSS tailorings, UAX #9 bidi, shaping through [`TextMeasurer`]
//!   with a cross-layout LRU cache, inline boxes with `InlineEdges`, atomic
//!   inlines, `vertical-align` with the strut, alignment and justification,
//!   `::first-line` (with its own box for backgrounds and alignment) /
//!   `::first-letter`, `text-overflow`, and text hit testing (see its docs).
//! - `unicode`: the Unicode General_Category of every code point (Unicode
//!   18.0.0, generated from the vendored `data/UnicodeData.txt`), for
//!   `::first-letter` punctuation and case-related classes.
//! - [`flex`]: CSS Flexbox 1 flex containers (§9 algorithm, alignment,
//!   baselines, intrinsic sizes, abspos static positions), with per-item
//!   layout caches so nested flex containers stay linear (see its docs).
//! - [`table`]: CSS 2.1 §17 / CSS Tables 3 tables: anonymous table objects,
//!   the HTML table model (`colspan`/`rowspan`/`span`), automatic and
//!   fixed layout, separated and collapsing borders, captions, row and
//!   column part fragments for backgrounds (see its docs for the fragment
//!   shapes paint relies on).
//! - [`generated`]: counters, quotes, list markers (`::marker`, predefined
//!   counter styles, `list-style-image`) and `::before`/`::after` content,
//!   resolved by a tree-order pass before boxes are built.
//! - [`grid`]: grid containers (CSS Grid Layout 2): explicit/implicit
//!   grids, placement with auto-placement, the track sizing algorithm,
//!   alignment and baselines, abspos grid areas, intrinsic sizes and
//!   subgrids; items are laid out through `Layouter::layout_independent`
//!   with a small per-item cache (`BoxCache::grid_item`) so nested grids
//!   stay linear (see its docs).
//! - `positioned`: absolutely positioned and fixed boxes are hoisted with
//!   their static position to the containing block, which lays them out
//!   (CSS 2.1 §10.3.7/§10.3.8/§10.6.4/§10.6.5 with the §10.4/§10.7 min/max
//!   re-application; right-edge static positions in right-to-left
//!   containers). Containing blocks: positioned boxes, transformed/
//!   filtered/contained boxes (also for fixed boxes), relatively
//!   positioned inline boxes (their fragments' padding boxes, §10.1), the
//!   initial containing block. Positioned fragments are inserted among
//!   their containing block's children in tree order.
//! - [`hit`]: hit testing in full Appendix E order across stacking
//!   contexts.
//! - [`incremental`]: reconciles the box tree with DOM dirty bits and style
//!   changes before each pass, rebuilding only stale subtrees.
//!
//! Hostile input: every length is clamped to ±1e7 px and NaN-free
//! ([`style`]), recursion is bounded by the box-tree depth cap, inline
//! content per formatting context is bounded, and unsupported features are
//! reported to `ferrite://compat` through [`ferrite_gfx::compat::report`].
//!
//! Stack use: layout recurses once per box-tree level (a few frames per
//! level). The engine should run layout on a thread with at least 16 MiB
//! of stack for documents near the 1000-level depth cap (tested:
//! `tests/robustness.rs`); parser-built documents (≤ 512 levels) fit in 8 MiB.
//!
//! Performance (tests/perf.rs, 51k elements / 1.4 MB of HTML, Ahem font):
//! the first layout is dominated by preparing inline content (white space,
//! shaping-cache lookups, advances, break opportunities; about 40%) and by
//! building fragments (about 30%), about 38 ms in release on a quiet
//! machine; a one-leaf text change relays out only the path to the root
//! and replays every other box from its cache (a few ms); a no-op layout
//! costs one scan of the node arena. Scratch buffers live in the
//! `Layouter` for one pass (inline layout, measurement and preparation
//! reuse them across formatting contexts); prepared inline content is
//! built in them and then stored at its exact size. `real_page` in
//! tests/perf.rs measures a saved page with its stylesheets (full layout,
//! width change, restyling viewport change).
//!
//! # Work left to the next layout agents
//!
//! - INLINE (src/inline): automatic hyphenation (`hyphens: auto`, needs
//!   dictionaries), dictionary line breaking for Thai/Lao/Khmer/Myanmar,
//!   inter-character justification for CJK, floating `::first-letter`
//!   (needs a box-tree float), `::first-line` styles on floats and other
//!   out-of-flow descendants, `text-indent: each-line | hanging`,
//!   `line-break` strictness, `hanging-punctuation`, synthetic bold
//!   (`font-synthesis-weight`, a font-system concern).
//! - TABLES/LISTS (src/table, src/generated): clipping of cells spanning
//!   `visibility: collapse` tracks, vertical writing modes in tables,
//!   per-segment collapsed borders along spanning cells' sides, author
//!   `@counter-style`, `reversed()` counters outside HTML `<ol reversed>`
//!   and `content` alternative text (both need computed-value support).

pub mod box_tree;
pub mod flex;
pub mod float;
pub mod flow;
pub mod fragment;
mod fxhash;
pub mod generated;
pub mod grid;
pub mod hit;
pub mod incremental;
pub mod inline;
mod positioned;
mod replaced;
pub mod style;
pub mod table;
// Unicode General_Category data (owned by the inline/text agent).
pub(crate) mod unicode;

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_css::StyleMap;
use ferrite_css::values::Overflow;
use ferrite_dom::{Document, NodeFlags, NodeId};
use ferrite_gfx::{ImageKey, Point, Rect, Size, TextMeasurer};

use box_tree::BoxTree;
use box_tree::build::Builder;
use flow::{BoxCache, Layouter};
use inline::TextCache;

/// A decoded image's identity and natural size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadedImage {
    pub key: ImageKey,
    /// The density-corrected natural size in CSS px (HTML §4.8.4.3
    /// "density-corrected natural width and height"): image pixels divided
    /// by the selected `srcset` candidate's density, rounded, at least 1.
    /// For CSS images (`by_url`) the density is 1, so this is the image's
    /// size in pixels.
    pub width: u32,
    pub height: u32,
}

/// Images available to layout: `<img>`/`<input type=image>` content by
/// element, CSS images (backgrounds, list-style-image, `content: url()`) by
/// absolute URL. Images still loading are absent (laid out per HTML §15.4.4
/// "images" rules for not-yet-available images).
#[derive(Clone, Debug, Default)]
pub struct ImageResources {
    pub by_node: HashMap<NodeId, LoadedImage>,
    pub by_url: HashMap<Arc<str>, LoadedImage>,
}

/// Everything layout reads besides the document itself (which
/// [`LayoutTree::layout`] takes mutably so it can clear dirty bits).
pub struct LayoutContext<'a> {
    pub styles: &'a StyleMap,
    pub text: &'a dyn TextMeasurer,
    pub images: &'a ImageResources,
    /// Initial containing block size (viewport) in CSS px.
    pub viewport: Size,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutStats {
    pub boxes_built: u32,
    pub boxes_laid_out: u32,
    pub boxes_reused: u32,
    pub text_runs_shaped: u32,
}

/// Result of a hit test, in page (canvas) coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct HitTestResult {
    /// Innermost node hit (a Text node's parent element is reported for text).
    pub node: NodeId,
    /// Point relative to the hit box's border box.
    pub local: Point,
    /// Text node and UTF-8 byte offset when the point is over text (for
    /// selection and carets, Milestone 5).
    pub text_offset: Option<(NodeId, usize)>,
}

/// The box/fragment tree for one document, updated incrementally.
#[derive(Debug, Default)]
pub struct LayoutTree {
    content_size: Size,
    fragments: fragment::FragmentTree,
    boxes: BoxTree,
    caches: Vec<BoxCache>,
    text: TextCache,
    viewport_overflow: (Overflow, Overflow),
    propagated_overflow: Option<NodeId>,
}

impl LayoutTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bring the tree up to date: rebuild boxes under `CHILDREN_DIRTY` /
    /// display-changed nodes, re-lay out `LAYOUT_DIRTY` boxes and their
    /// dependents (reusing cached fragments otherwise), then clear layout
    /// dirty bits. Callers must pass `&mut Document` so bits can be cleared.
    pub fn layout(&mut self, doc: &mut Document, ctx: &LayoutContext<'_>) -> LayoutStats {
        let mut stats = LayoutStats::default();
        let root_el = doc.document_element();
        let need_full = self.boxes.root.is_none()
            || root_el.is_none()
            || self.boxes.dead > self.boxes.live_count().max(1024)
            || self
                .boxes
                .root
                .and_then(|r| self.boxes.get(r))
                .and_then(|b| b.node)
                != root_el;
        let mut full = need_full;
        // Counters, quotes and markers are resolved in tree order before
        // boxes are built; elements whose generated content changed are
        // rebuilt (crate::generated).
        let generated_changed = self
            .boxes
            .generated
            .update(doc, ctx.styles, ctx.images, need_full);
        if !full {
            match incremental::update(
                &mut self.boxes,
                &mut self.caches,
                doc,
                ctx.styles,
                ctx.images,
                ctx.text,
                &generated_changed,
            ) {
                incremental::UpdateResult::Done { built } => stats.boxes_built = built,
                incremental::UpdateResult::NeedFull => full = true,
            }
        }
        if full {
            self.boxes = BoxTree {
                generated: std::mem::take(&mut self.boxes.generated),
                ..BoxTree::default()
            };
            self.caches.clear();
            let mut b = Builder::new(doc, ctx.styles, ctx.images, &mut self.boxes);
            b.text = Some(ctx.text);
            let root = b.build_root();
            stats.boxes_built = b.built;
            self.boxes.root = root;
        }
        // Viewport overflow propagation (CSS Overflow 3 §3.3).
        let (vo, from) = viewport_overflow(doc, ctx.styles);
        if from != self.propagated_overflow {
            // Scroll-container status of the root/body changes: drop caches.
            for c in &mut self.caches {
                *c = BoxCache::default();
            }
        }
        self.viewport_overflow = vo;
        self.propagated_overflow = from;
        let vw = clean(ctx.viewport.width);
        let vh = clean(ctx.viewport.height);
        // Inline layout: shaping caches are per measurer (cleared on change).
        self.text.begin(ctx.text);
        let root_frag = {
            let mut l = Layouter::new(&self.boxes, &mut self.caches, doc, ctx, &mut self.text);
            l.propagated_overflow = from;
            let r = self.boxes.root.map(|r| l.layout_root(r));
            stats.boxes_laid_out = l.stats.boxes_laid_out;
            stats.boxes_reused = l.stats.boxes_reused;
            stats.text_runs_shaped = l.stats.text_runs_shaped;
            r
        };
        let icb = Rect::new(0.0, 0.0, vw, vh);
        let mut content = Size::new(vw, vh);
        if let Some(r) = &root_frag {
            let ov = r
                .scrollable_overflow
                .translate(r.border_box.min_x(), r.border_box.min_y())
                .union(&r.border_box);
            content.width = content.width.max(clean(ov.max_x()));
            content.height = content.height.max(clean(ov.max_y()));
        }
        self.content_size = content;
        self.fragments = fragment::FragmentTree {
            root: root_frag,
            initial_containing_block: icb,
            canvas_background: canvas_background(doc, ctx.styles),
        };
        clear_layout_bits(doc, full);
        self.boxes.generated.mark_seen(doc.generation());
        stats
    }

    /// The current fragment tree (paint input).
    pub fn fragments(&self) -> &fragment::FragmentTree {
        &self.fragments
    }

    /// Scrollable overflow size of the root (the canvas size).
    pub fn content_size(&self) -> Size {
        self.content_size
    }

    /// The `overflow-x`/`overflow-y` values that apply to the viewport after
    /// propagation from the root or `<body>` (CSS Overflow 3 §3.3).
    pub fn viewport_overflow(&self) -> (Overflow, Overflow) {
        self.viewport_overflow
    }

    /// Topmost box at `point` (page coordinates), honouring z-order,
    /// `visibility`, `pointer-events` and clipping. The root and nested
    /// scroll containers are assumed unscrolled; see
    /// [`LayoutTree::hit_test_scrolled`].
    pub fn hit_test(&self, point: Point) -> Option<HitTestResult> {
        hit::hit_test(
            &self.fragments,
            point,
            Point::ZERO,
            &HashMap::new(),
            self.propagated_overflow,
            &self.text,
        )
    }

    /// [`LayoutTree::hit_test`] with the scroll offsets of nested scroll
    /// containers, keyed by `BoxFragment::scroll_id` (the same map paint
    /// uses). `point` is in page coordinates (viewport point plus the root
    /// scroll offset `root_scroll`); boxes fixed to the viewport are
    /// tested at the point minus `root_scroll`.
    pub fn hit_test_scrolled(
        &self,
        point: Point,
        root_scroll: Point,
        scroll_offsets: &HashMap<u64, Point>,
    ) -> Option<HitTestResult> {
        hit::hit_test(
            &self.fragments,
            point,
            root_scroll,
            scroll_offsets,
            self.propagated_overflow,
            &self.text,
        )
    }

    /// Every box at `point`, topmost first ([`LayoutTree::hit_test_scrolled`]
    /// returns the first): for `elementsFromPoint`. A node can appear
    /// several times; at most 100000 results.
    pub fn hit_test_stack(
        &self,
        point: Point,
        root_scroll: Point,
        scroll_offsets: &HashMap<u64, Point>,
    ) -> Vec<HitTestResult> {
        hit::hit_test_stack(
            &self.fragments,
            point,
            root_scroll,
            scroll_offsets,
            self.propagated_overflow,
            &self.text,
        )
    }

    /// The used track lists of the grid container that `node` generates
    /// (CSS Grid 2 §7.2.6), as its latest layout with a content box of
    /// `content` made them: the basis of the resolved value of
    /// `grid-template-columns` / `-rows`. `None` when `node` has no grid
    /// container box or none was laid out with that content box.
    pub fn grid_tracks(&self, node: NodeId, content: Size) -> Option<Arc<grid::GridTracks>> {
        let id = self.boxes.principal(node)?;
        self.caches
            .get(id.idx())?
            .grid_item
            .as_ref()?
            .tracks((content.width, content.height))
    }

    /// Border-box rectangles (page coordinates) of the boxes generated by
    /// `node` (several for split inlines). Used by devtools, `scrollIntoView`
    /// and `getBoundingClientRect`.
    pub fn border_boxes(&self, node: NodeId) -> Vec<Rect> {
        hit::border_boxes(&self.fragments, node)
    }
}

fn clean(v: f32) -> f32 {
    style::non_neg(v)
}

/// The viewport's overflow values and the element they came from.
fn viewport_overflow(doc: &Document, styles: &StyleMap) -> ((Overflow, Overflow), Option<NodeId>) {
    let visible = (Overflow::Visible, Overflow::Visible);
    let Some(root) = doc.document_element() else {
        return (visible, None);
    };
    let pick = |n: NodeId| {
        styles
            .get(n)
            .map(|s| (s.box_.overflow_x, s.box_.overflow_y))
            .filter(|&o| o != visible)
    };
    if let Some(o) = pick(root) {
        return (normalize(o), Some(root));
    }
    if doc.is_html_element(root, &ferrite_dom::atoms::HTML)
        && let Some(body) = doc.body_child()
        && doc.parent(body) == Some(root)
        && let Some(o) = pick(body)
    {
        return (normalize(o), Some(body));
    }
    (visible, None)
}

/// `clip` propagates as `hidden` to the viewport (Overflow 3 §3.3).
fn normalize((x, y): (Overflow, Overflow)) -> (Overflow, Overflow) {
    let f = |o| {
        if o == Overflow::Clip {
            Overflow::Hidden
        } else {
            o
        }
    };
    (f(x), f(y))
}

/// The element whose background paints the canvas (CSS Backgrounds 3
/// §2.11.2): the root, or the HTML `<body>` when the root's background is
/// transparent with no image.
fn canvas_background(
    doc: &Document,
    styles: &StyleMap,
) -> Option<(NodeId, Arc<ferrite_css::ComputedStyle>)> {
    let root = doc.document_element()?;
    let rs = styles.get(root)?;
    if rs.display().is_none() {
        // The root's background still paints the canvas without a root
        // box (as browsers do; WPT css/CSS2/box-display/root-box-003).
        return Some((root, rs.clone()));
    }
    let transparent = |s: &ferrite_css::ComputedStyle| {
        s.background_color().a <= 0.0 && s.background.layers.iter().all(|l| l.image.is_none())
    };
    if transparent(rs)
        && doc.is_html_element(root, &ferrite_dom::atoms::HTML)
        && let Some(body) = doc.body_child()
        && doc.parent(body) == Some(root)
        && let Some(bs) = styles.get(body)
        && !bs.display().is_none()
    {
        return Some((body, bs.clone()));
    }
    Some((root, rs.clone()))
}

/// Clear the layout dirty bits: everything after a full build, otherwise
/// only along dirty paths.
fn clear_layout_bits(doc: &mut Document, full: bool) {
    let flags =
        NodeFlags::LAYOUT_DIRTY | NodeFlags::DESCENDANT_LAYOUT_DIRTY | NodeFlags::CHILDREN_DIRTY;
    let root = doc.root();
    if full {
        // Every node, by arena index (no traversal allocation).
        let count = u32::try_from(doc.len()).unwrap_or(u32::MAX);
        for i in 1..=count {
            if let Some(n) = NodeId::from_u32(i) {
                doc.node_mut(n).flags.remove(flags);
            }
        }
        return;
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let f = doc.node(n).flags;
        if !f.intersects(flags) && n != root {
            continue;
        }
        let descend = f.intersects(NodeFlags::DESCENDANT_LAYOUT_DIRTY | NodeFlags::CHILDREN_DIRTY)
            || n == root;
        doc.node_mut(n).flags.remove(flags);
        if descend {
            let mut c = doc.first_child(n);
            while let Some(ch) = c {
                stack.push(ch);
                c = doc.next_sibling(ch);
            }
        }
    }
}
