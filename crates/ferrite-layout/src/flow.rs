//! Block layout: the block formatting context (CSS 2.1 §9.4.1), widths and
//! heights of block-level boxes (§10.3, §10.6, §10.7), margin collapsing
//! (§8.3.1) with clearance (§9.5.2), and independent formatting contexts.
//!
//! # Coordinates and margin collapsing
//!
//! In-flow boxes of one BFC are laid out with a shared [`Seq`] state in the
//! BFC root's border-box coordinates. `Seq::cursor` is the block position
//! just below the last placed content, `Seq::pending` the set of adjoining
//! margins not yet resolved. Resolving (when content with a non-zero
//! extent appears, or a border/padding/clearance separates margins) adds
//! the collapsed margin to the cursor. A box whose top margin collapses
//! with its first child does not know its own position until that happens,
//! so it registers a *watcher* that the next resolution fills in
//! (`Seq::push_watcher`).
//!
//! Floats are placed in the BFC's [`FloatContext`] with the same
//! coordinates, using `cursor + pending` as the hypothetical position (as
//! Servo and Blink do).
//!
//! # Caching
//!
//! Each box caches its last result keyed by its inputs (see
//! [`BoxCache`]). In-flow (non-root) blocks replay their effect on `Seq`
//! translation-invariantly when no float is active around them and none
//! was placed inside; independent formatting contexts are keyed by their
//! containing block and width constraint.

use std::sync::Arc;

use ferrite_css::values::{Direction, DisplayInside, Float, Position, Size, TextAlign};
use ferrite_css::{ComputedStyle, values::Display};
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::{FontId, FontMetrics, Point, Rect, SideOffsets};

use crate::box_tree::{BoxId, BoxKind, BoxTree, LayoutBox, Outer};
use crate::float::{AT_AFTER_CURRENT, AT_END, FloatContext, FloatFragment, FloatSide};
use crate::fragment::{BoxFragment, BoxFragmentKind, Fragment, LineFragment};
use crate::inline::{self, PreparedIfc, TextCache};
use crate::style::{
    self, border, clamp_len, clamp_min_max, key, key_opt, lp_opt, margins, non_neg, padding, pb_h,
    pb_v, to_content,
};
use crate::{LayoutContext, LayoutStats};

/// The inner display type of a box's computed `display` (`None` for
/// `none`, `contents` and internal display types).
pub(crate) fn inner_display(style: &ComputedStyle) -> Option<DisplayInside> {
    match style.display() {
        Display::Normal { inside, .. } => Some(inside),
        _ => None,
    }
}

/// Containing-block dimensions used to resolve percentages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cb {
    pub width: f32,
    /// Definite height, if any (CSS 2.1 §10.5).
    pub height: Option<f32>,
}

/// A set of adjoining margins (CSS 2.1 §8.3.1): the largest positive and
/// the most negative margin.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CollapsedMargin {
    pub pos: f32,
    pub neg: f32,
}

impl CollapsedMargin {
    pub(crate) fn new(m: f32) -> Self {
        let m = clamp_len(m);
        if m >= 0.0 {
            Self { pos: m, neg: 0.0 }
        } else {
            Self { pos: 0.0, neg: m }
        }
    }
    pub(crate) fn adjoin(self, o: CollapsedMargin) -> Self {
        Self {
            pos: self.pos.max(o.pos),
            neg: self.neg.min(o.neg),
        }
    }
    pub(crate) fn solve(self) -> f32 {
        self.pos + self.neg
    }
}

/// Sequential layout state of one block formatting context.
#[derive(Debug)]
pub(crate) struct Seq {
    pub floats: FloatContext,
    pub cursor: f32,
    pub pending: CollapsedMargin,
    watchers: Vec<Option<f32>>,
    /// Floats placed while the position of an enclosing block was still
    /// unresolved ("adjoining floats"): the last `adjoining.len()` floats
    /// of `floats`. They move to the position the margins resolve to.
    adjoining: Vec<AdjoiningFloat>,
    /// `pending` holds the collapsed-through margins of a box with
    /// clearance, which do not collapse with the parent's bottom margin
    /// (CSS 2.1 §8.3.1).
    pub(crate) clearance_through: bool,
    /// Number of margin resolutions so far (content detection).
    resolutions: u64,
    /// Float fragments passed to an ancestor and not yet ordered.
    reowned: usize,
    /// Top border edge of the last block-level box placed (CSS 2.1 §9.5.1
    /// rule 6: a float's top is not above it).
    floor: f32,
}

/// What it takes to place an adjoining float again.
#[derive(Clone, Copy, Debug)]
struct AdjoiningFloat {
    /// Index of its fragment in `FloatContext::fragments`.
    frag: usize,
    side: FloatSide,
    /// Margin-box size.
    w: f32,
    h: f32,
    clear: ferrite_css::values::Clear,
    direction: Direction,
    left_limit: f32,
    right_limit: f32,
    /// Border-box origin relative to the margin-box corner, relative
    /// offset included.
    offset: Point,
    /// The block position it is currently placed for.
    at: f32,
}

impl Seq {
    pub(crate) fn new(cursor: f32) -> Self {
        Self {
            floats: FloatContext::new(),
            cursor,
            pending: CollapsedMargin::default(),
            watchers: Vec::new(),
            adjoining: Vec::new(),
            clearance_through: false,
            resolutions: 0,
            reowned: 0,
            floor: f32::NEG_INFINITY,
        }
    }

    /// Resolve the pending margins into the cursor. Returns the new cursor.
    pub(crate) fn resolve(&mut self) -> f32 {
        self.cursor = clamp_len(self.cursor + self.pending.solve());
        self.pending = CollapsedMargin::default();
        self.clearance_through = false;
        let y = self.cursor;
        self.resolved_at(y);
        y
    }

    /// Hypothetical position after the pending margins.
    pub(crate) fn position(&self) -> f32 {
        self.cursor + self.pending.solve()
    }

    /// Margins resolved at `y`: unresolved blocks start there, and so do
    /// the adjoining floats.
    fn resolved_at(&mut self, y: f32) {
        self.resolutions += 1;
        self.notify(y);
        self.settle_adjoining(y);
    }

    fn notify(&mut self, y: f32) {
        // Unresolved watchers always form a suffix of the stack.
        for w in self.watchers.iter_mut().rev() {
            if w.is_some() {
                break;
            }
            *w = Some(y);
        }
    }

    fn push_watcher(&mut self) -> usize {
        self.watchers.push(None);
        self.watchers.len() - 1
    }

    /// A watcher for a block whose position is already known.
    fn push_resolved_watcher(&mut self, y: f32) -> usize {
        self.watchers.push(Some(y));
        self.watchers.len() - 1
    }

    fn pop_watcher(&mut self, idx: usize) -> Option<f32> {
        let v = self.watchers.get(idx).copied().flatten();
        self.watchers.truncate(idx);
        v
    }

    /// Is the position of the innermost enclosing in-flow block still
    /// unknown (its top margin collapsing with what follows)?
    fn unresolved(&self) -> bool {
        matches!(self.watchers.last(), Some(None))
    }

    /// Are there adjoining floats on the sides `clear` clears?
    fn adjoining_cleared(&self, clear: ferrite_css::values::Clear, direction: Direction) -> bool {
        let (l, r) = crate::float::clear_sides(clear, direction);
        self.adjoining.iter().any(|a| match a.side {
            FloatSide::Left => l,
            FloatSide::Right => r,
        })
    }

    /// Place the adjoining floats again for block position `y` (CSS 2.1
    /// §9.5.1: a float's top is the hypothetical position of the block
    /// whose margins it is placed among), keeping them adjoining.
    fn move_adjoining(&mut self, y: f32) {
        if self.adjoining.iter().all(|a| a.at == y) {
            return;
        }
        self.floats.remove_last(self.adjoining.len());
        for a in &mut self.adjoining {
            let mut min_y = y;
            if let Some(c) = self.floats.clear_position(a.clear, a.direction) {
                min_y = min_y.max(c);
            }
            let (x, fy) = self
                .floats
                .place(a.side, a.w, a.h, min_y, a.left_limit, a.right_limit);
            a.at = y;
            if let Some(Some(FloatFragment {
                frag: Fragment::Box(f),
                ..
            })) = self.floats.fragments.get_mut(a.frag)
            {
                *f = positioned(f, Point::new(x + a.offset.x, fy + a.offset.y));
            }
        }
    }

    /// Take the settled float fragments that belong to block container
    /// `owner`, relative to its border-box origin `origin` (BFC
    /// coordinates), with their tree-order index among its in-flow
    /// children. Floats are children of the box they are in, so they paint
    /// with it (CSS 2.1 Appendix E: a float inside a positioned box paints
    /// above that box's background). Floats still adjoining (their
    /// position not final) pass to `parent`, after this box in tree order.
    /// With `all`, every float is taken (the BFC root).
    fn take_floats_of(
        &mut self,
        owner: BoxId,
        parent: Option<BoxId>,
        origin: Point,
        all: bool,
    ) -> Vec<(Fragment, usize)> {
        let mut out = Vec::new();
        for (i, slot) in self.floats.fragments.iter_mut().enumerate() {
            let Some(entry) = slot else { continue };
            if !all && entry.owner != owner {
                continue;
            }
            if !all && self.adjoining.iter().any(|a| a.frag == i) {
                if let Some(p) = parent {
                    entry.owner = p;
                    entry.at = AT_AFTER_CURRENT;
                    self.reowned += 1;
                }
                continue;
            }
            if let Some(e) = slot.take() {
                let at = if e.owner == owner { e.at } else { AT_END };
                let f = match e.frag {
                    Fragment::Box(b) => {
                        let o = b.border_box.origin;
                        Fragment::Box(positioned(&b, Point::new(o.x - origin.x, o.y - origin.y)))
                    }
                    other => other,
                };
                out.push((f, at));
            }
        }
        out
    }

    /// Floats passed up to block container `owner` by its in-flow child
    /// just laid out go after that child, the `index`-th.
    fn place_reowned(&mut self, owner: BoxId, index: usize) {
        if self.reowned == 0 {
            return;
        }
        for e in self.floats.fragments.iter_mut().flatten() {
            if e.owner == owner && e.at == AT_AFTER_CURRENT {
                e.at = index;
                self.reowned = self.reowned.saturating_sub(1);
            }
        }
    }

    /// Resolve the adjoining floats at `y`: they no longer move.
    fn settle_adjoining(&mut self, y: f32) {
        if self.adjoining.is_empty() {
            return;
        }
        self.move_adjoining(y);
        self.adjoining.clear();
    }
}

/// An absolutely positioned box waiting for its containing block.
#[derive(Clone, Debug)]
pub(crate) struct Hoisted {
    pub id: BoxId,
    /// Static position (CSS Position 3 §3.5.1) relative to the border box
    /// of the fragment currently holding it (or BFC coordinates inside
    /// [`Children`]).
    pub static_pos: Point,
    pub fixed: bool,
}

impl Hoisted {
    pub(crate) fn shifted(&self, dx: f32, dy: f32) -> Self {
        Self {
            id: self.id,
            static_pos: self.static_pos.translate(dx, dy),
            fixed: self.fixed,
        }
    }
}

/// Result of laying out a box as an independent formatting context.
#[derive(Clone, Debug)]
pub(crate) struct BoxOutput {
    /// Border box at the origin.
    pub frag: Arc<BoxFragment>,
    pub margin: SideOffsets,
    /// Static positions relative to the border box.
    pub hoisted: Vec<Hoisted>,
    /// Relative-positioning offset (CSS 2.1 §9.4.3), applied by the parent.
    pub rel: Point,
    /// Last line box baseline relative to the border-box top.
    pub last_baseline: Option<f32>,
}

/// How the used width of an independent box is determined.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WidthMode {
    /// In-flow block-level box: CSS 2.1 §10.3.3 against this available width.
    Fill(f32),
    /// Shrink-to-fit (floats §10.3.5, inline-blocks §10.3.9).
    Shrink(f32),
    /// Auto width fills this border-box width (BFC roots beside floats).
    Stretch(f32),
    /// Exact border-box width (table cells, solved abspos widths).
    Exact(f32),
}

impl WidthMode {
    fn key(self) -> (u8, u32) {
        match self {
            WidthMode::Fill(v) => (0, key(v)),
            WidthMode::Shrink(v) => (1, key(v)),
            WidthMode::Stretch(v) => (2, key(v)),
            WidthMode::Exact(v) => (3, key(v)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndepKey {
    cb_w: u32,
    cb_h: u64,
    mode: (u8, u32),
    forced_h: u64,
    /// See [`Layouter::layout_independent_indefinite`].
    indefinite: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InFlowKey {
    cb_w: u32,
    cb_h: u64,
    pending: (u32, u32),
    /// Active floats relative to the entry position (see
    /// `FloatContext::signature`).
    floats: Vec<(bool, [u32; 4])>,
    /// Adjoining floats, unresolved enclosing block, clearance-through
    /// margins (see [`Seq`]).
    state: (usize, bool, bool),
}

#[derive(Clone, Debug)]
pub(crate) struct InFlowCached {
    frag: Arc<BoxFragment>,
    hoisted: Vec<Hoisted>,
    rel: Point,
    margin_left: f32,
    border_top_off: f32,
    cursor_end_off: f32,
    pending_end: CollapsedMargin,
    first_res_off: Option<f32>,
    last_baseline: Option<f32>,
    pinned: bool,
}

/// Min-content and max-content inline sizes (CSS Sizing 3 §2).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct IntrinsicSizes {
    pub min: f32,
    pub max: f32,
}

/// Per-box layout caches (ARCHITECTURE.md §6.4).
#[derive(Clone, Debug, Default)]
pub(crate) struct BoxCache {
    pub indep: Option<Box<(IndepKey, BoxOutput)>>,
    pub in_flow: Option<Box<(InFlowKey, InFlowCached)>>,
    /// Border-box intrinsic widths of the box (without margins).
    pub intrinsic: Option<IntrinsicSizes>,
    /// The layout pass `intrinsic` was computed in when it depends on an
    /// ancestor's height ([`Layouter::note_height_dependence`]), else 0:
    /// such an entry is only valid within its pass.
    pub intrinsic_pass: u64,
    pub ifc: Option<Arc<PreparedIfc>>,
    /// A table cell's placed fragment (crate::table), reused while its
    /// layout and placement are unchanged.
    pub table_cell: Option<Box<crate::table::PlacedCell>>,
    /// A grid item's recent layouts by input (crate::grid): grid sizing
    /// lays items out more than once (measuring, then placing), and the
    /// extra entries keep nested grids linear.
    pub grid_item: Option<Box<crate::grid::ItemCache>>,
    /// Flex item measurements and recent layouts keyed by their inputs
    /// (crate::flex), so nested flex containers stay linear.
    pub flex: Option<Box<crate::flex::FlexCache>>,
}

/// Used horizontal and specified vertical sizes of a box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    pub content_width: f32,
    pub margin: SideOffsets,
    pub padding: SideOffsets,
    pub border: SideOffsets,
    /// Specified (definite) content height.
    pub height: Option<f32>,
    pub min_height: f32,
    pub max_height: Option<f32>,
}

/// An in-flow child placed in BFC coordinates.
pub(crate) struct Placed {
    pub frag: Arc<BoxFragment>,
    /// Border-box origin in BFC coordinates (before relative offsets).
    pub origin: Point,
    pub rel: Point,
    pub last_baseline: Option<f32>,
    /// Hoisted boxes relative to this child's border box.
    pub hoisted: Vec<Hoisted>,
    /// An empty box whose margins collapse through it together with its
    /// parent's top margin: its top border edge is the parent's (CSS 2.1
    /// §8.3.1), known only once the parent's position resolves.
    pub pinned: bool,
}

/// Laid-out children of a block container, in BFC coordinates.
#[derive(Default)]
pub(crate) struct Children {
    pub placed: Vec<Placed>,
    /// Lines (relative to the content box at `ifc_top`), for inline content.
    pub lines: Vec<LineFragment>,
    pub ifc_top: Option<f32>,
    pub ifc_height: f32,
    /// Hoisted boxes in BFC coordinates.
    pub hoisted: Vec<Hoisted>,
    /// For each entry of `hoisted`, the number of `placed` children before
    /// it (keeps positioned boxes in tree order, which paint relies on for
    /// `z-index: auto`, CSS 2.1 Appendix E step 8).
    pub hoisted_at: Vec<usize>,
    /// Entries of `hoisted` (direct abspos children) whose static position
    /// was taken while this box's top was unresolved: it is this box's
    /// content top (CSS 2.1 §8.3.1, the hypothetical box collapses through
    /// with the parent's top margin).
    pub hoisted_pinned: Vec<usize>,
    /// First / last baseline, BFC block coordinate.
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
}

/// The layout pass: borrows the box tree immutably and the caches mutably.
pub(crate) struct Layouter<'a> {
    pub tree: &'a BoxTree,
    pub caches: &'a mut Vec<BoxCache>,
    pub doc: &'a Document,
    pub ctx: &'a LayoutContext<'a>,
    pub text: &'a mut TextCache,
    pub stats: LayoutStats,
    /// Element whose overflow was propagated to the viewport (its used
    /// overflow is `visible`, CSS Overflow 3 §3.3).
    pub propagated_overflow: Option<NodeId>,
    pub fonts: crate::fxhash::FxHashMap<usize, (FontId, FontMetrics, f32, f32)>,
    /// Inline layout buffers reused across inline formatting contexts.
    pub(crate) inline_bufs: Option<Box<inline::LayoutBufs>>,
    /// Buffers for preparing inline content (crate::inline::prepare).
    pub(crate) prepare_bufs: Option<Box<inline::prepare::PrepareBufs>>,
    depth: usize,
    /// Identifies this layout pass (never 0).
    pass: u64,
    /// Whether the intrinsic sizes being computed read an ancestor's
    /// height ([`Layouter::note_height_dependence`]).
    height_dependent: bool,
}

/// The next layout pass number (see `Layouter::pass`).
static NEXT_PASS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Recursion cap for layout (box depth is already capped by the builder;
/// this protects against pathological anonymous nesting).
pub(crate) const MAX_LAYOUT_DEPTH: usize = 1100;

impl<'a> Layouter<'a> {
    pub(crate) fn new(
        tree: &'a BoxTree,
        caches: &'a mut Vec<BoxCache>,
        doc: &'a Document,
        ctx: &'a LayoutContext<'a>,
        text: &'a mut TextCache,
    ) -> Self {
        if caches.len() < tree.boxes.len() {
            caches.resize(tree.boxes.len(), BoxCache::default());
        }
        Self {
            tree,
            caches,
            doc,
            ctx,
            text,
            stats: LayoutStats::default(),
            propagated_overflow: None,
            fonts: crate::fxhash::FxHashMap::default(),
            inline_bufs: None,
            prepare_bufs: None,
            depth: 0,
            pass: NEXT_PASS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            height_dependent: false,
        }
    }

    /// Record that the intrinsic sizes being computed depend on the
    /// height of an ancestor (a percentage height or a stretched height
    /// resolved from styles, CSS Sizing 3 §5.1). Those heights change
    /// without clearing the caches of the boxes below the ancestor, so
    /// every intrinsic size built on them (the box's and its ancestors')
    /// is only kept for the current pass.
    pub(crate) fn note_height_dependence(&mut self) {
        self.height_dependent = true;
    }

    /// Whether a cache entry stamped `pass` (see `BoxCache::intrinsic_pass`)
    /// is still valid: it does not depend on an ancestor's height, or it
    /// was made in this pass, in which case the value the caller builds on
    /// it depends on that height too.
    pub(crate) fn pass_is_current(&mut self, pass: u64) -> bool {
        if pass == 0 {
            true
        } else if pass == self.pass {
            self.height_dependent = true;
            true
        } else {
            false
        }
    }

    /// Run `f`, returning its result and the pass number to stamp it with:
    /// this pass if it noted a dependence on an ancestor's height, else 0.
    /// The dependence stays noted for the caller's own bookkeeping.
    pub(crate) fn track_height_dependence<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, u64) {
        let outer = std::mem::replace(&mut self.height_dependent, false);
        let r = f(self);
        let dep = self.height_dependent;
        self.height_dependent = outer || dep;
        (r, if dep { self.pass } else { 0 })
    }

    #[inline]
    pub(crate) fn b(&self, id: BoxId) -> &'a LayoutBox {
        let tree: &'a BoxTree = self.tree;
        match tree.boxes.get(id.idx()) {
            Some(b) => b,
            None => &FALLBACK_BOX,
        }
    }

    #[inline]
    pub(crate) fn cache(&mut self, id: BoxId) -> &mut BoxCache {
        let i = id.idx();
        if self.caches.len() <= i {
            self.caches.resize(i + 1, BoxCache::default());
        }
        &mut self.caches[i]
    }

    /// Font, metrics, used line height and font size of a style: they
    /// depend on the font group alone, so they are cached per `FontGroup`
    /// allocation for this pass (the styles outlive it).
    pub(crate) fn font_info(&mut self, style: &ComputedStyle) -> (FontId, FontMetrics, f32, f32) {
        let k = Arc::as_ptr(&style.font) as usize;
        if let Some(f) = self.fonts.get(&k) {
            return *f;
        }
        let font = self.ctx.text.resolve_font(&style.font.descriptor());
        let size = inline::prepare::font_size(style);
        let m = self.text.metrics(self.ctx.text, font, size);
        let normal = m.ascent + m.descent + m.line_gap;
        // CSS Inline 3 §4 / CSS 2.1 §10.8.1: `normal` uses the font
        // metrics; numbers and lengths as computed. Negative values are
        // invalid.
        let lh = non_neg(style.font.line_height.resolve(size, normal));
        let info = (font, m, lh, size);
        self.fonts.insert(k, info);
        info
    }

    /// Used overflow values (after viewport propagation).
    pub(crate) fn used_overflow(
        &self,
        b: &LayoutBox,
    ) -> (ferrite_css::values::Overflow, ferrite_css::values::Overflow) {
        if b.node.is_some() && b.node == self.propagated_overflow && b.pseudo.is_none() {
            return (
                ferrite_css::values::Overflow::Visible,
                ferrite_css::values::Overflow::Visible,
            );
        }
        (b.style.box_.overflow_x, b.style.box_.overflow_y)
    }

    /// Does this block-level box establish an independent formatting
    /// context (CSS 2.1 §9.4.1, CSS Display 3 §3.3)?
    pub(crate) fn establishes_independent(&self, id: BoxId) -> bool {
        let b = self.b(id);
        match b.kind {
            BoxKind::Replaced(_) | BoxKind::Table => true,
            BoxKind::Block { .. } => {
                if b.parent.is_none() || b.outer != Outer::Block || b.as_replaced.is_some() {
                    return true;
                }
                let (ox, oy) = self.used_overflow(b);
                let inside_independent = matches!(
                    b.style.display(),
                    Display::Normal {
                        inside: DisplayInside::FlowRoot | DisplayInside::Flex | DisplayInside::Grid,
                        ..
                    } | Display::Internal(_)
                );
                inside_independent
                    || style::is_scroll_container(ox, oy)
                    || b.style.box_.contain_layout
                    || b.style.box_.contain_paint
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // Geometry
    // ------------------------------------------------------------------

    /// Resolve a `width`-like size to a content-box width.
    fn width_value(&mut self, id: BoxId, s: &Size, cb_w: f32, pbh: f32, avail: f32) -> Option<f32> {
        let style = &self.b(id).style;
        match s {
            Size::Auto => None,
            Size::Length(l) => lp_opt(l, Some(cb_w)).map(|v| to_content(style, v, pbh)),
            Size::MinContent => Some(non_neg(self.intrinsic(id).min - pbh)),
            Size::MaxContent => Some(non_neg(self.intrinsic(id).max - pbh)),
            Size::FitContent(limit) => {
                let i = self.intrinsic(id);
                let a = match limit {
                    Some(l) => lp_opt(l, Some(cb_w)).map(|v| to_content(style, v, pbh) + pbh),
                    None => None,
                }
                .unwrap_or(avail);
                Some(non_neg(i.max.min(a.max(i.min)) - pbh))
            }
            // CSS Sizing 4 §3.1 `stretch`: fill the available space less
            // the box's margins (auto margins count as 0).
            Size::Stretch => {
                let m = crate::style::margins_zero_auto(style, cb_w);
                Some(non_neg(avail - m.left - m.right - pbh))
            }
        }
    }

    fn height_value(
        &self,
        style: &ComputedStyle,
        s: &Size,
        cb_h: Option<f32>,
        pbv: f32,
    ) -> Option<f32> {
        match s {
            Size::Length(l) => lp_opt(l, cb_h).map(|v| to_content(style, v, pbv)),
            // `stretch` against a definite containing-block height (CSS
            // Sizing 4 §3.1); behaves as `auto` when that height is
            // indefinite. Vertical margins resolve against the width, which
            // is not known here, so only fixed-length margins are removed.
            Size::Stretch => cb_h.map(|h| {
                let m = &style.spacing.margin;
                let fixed = |v: &ferrite_css::values::LengthPercentageOrAuto| match v {
                    ferrite_css::values::LengthPercentageOrAuto::Length(l) => {
                        lp_opt(l, None).unwrap_or(0.0)
                    }
                    ferrite_css::values::LengthPercentageOrAuto::Auto => 0.0,
                };
                non_neg(h - fixed(&m[0]) - fixed(&m[2]) - pbv)
            }),
            _ => None,
        }
    }

    /// The containing block's `text-align`, for HTML's legacy alignment of
    /// block-level children (`-webkit-center` etc., HTML §15.3.3; see
    /// [`resolve_auto_margins`]).
    fn parent_align(&self, id: BoxId) -> Option<TextAlign> {
        self.b(id)
            .parent
            .map(|p| self.b(p).style.inherited.text_align)
    }

    /// Relative offset of in-flow block-level box `id` (CSS 2.1 §9.4.3),
    /// including the inline boxes it sits in (§9.2.1.1: their relative
    /// positioning moves a block-in-inline too).
    fn block_relative_offset(&self, id: BoxId, st: &ComputedStyle, cb: Cb) -> Point {
        let own = relative_offset_in(st, cb, self.cb_direction(id));
        let inl = self.enclosing_inline_offset(id, cb);
        own.translate(inl.x, inl.y)
    }

    /// Sum of the relative offsets of the inline boxes enclosing a
    /// block-in-inline box.
    fn enclosing_inline_offset(&self, id: BoxId, cb: Cb) -> Point {
        let mut p = Point::ZERO;
        for &i in self.b(id).enclosing_inlines.iter() {
            let ib = self.b(i);
            let r = relative_offset_in(&ib.style, cb, self.cb_direction(i));
            p = p.translate(r.x, r.y);
        }
        p
    }

    /// The height a percentage height of `id` resolves against under the
    /// quirks-mode percentage height calculation quirk (Quirks Mode §3.5):
    /// the nearest block-container ancestor with a non-`auto` height
    /// (its content height when that is a length), stopping at absolutely
    /// positioned boxes, non-block containers and table cells; the
    /// viewport's height at the top.
    pub(crate) fn quirk_percentage_basis(&self, id: BoxId) -> Option<f32> {
        let mut p = self.b(id).parent;
        for _ in 0..MAX_LAYOUT_DEPTH {
            let Some(pid) = p else {
                return Some(non_neg(self.ctx.viewport.height));
            };
            let pb = self.b(pid);
            let st = &pb.style;
            if is_table_cell(st) {
                return None;
            }
            if let Size::Length(l) = &st.box_.height {
                // A fixed length; a percentage would need its own basis.
                return (!l.has_percentage()).then(|| {
                    let pbv = pb_v(&padding(st, 0.0), &border(st));
                    to_content(st, l.resolve(0.0), pbv)
                });
            }
            if st.position().is_absolutely_positioned() || !matches!(pb.kind, BoxKind::Block { .. })
            {
                return None;
            }
            p = pb.parent;
        }
        None
    }

    /// The containing block's `direction`, which decides over-constrained
    /// horizontal margins (CSS 2.1 §10.3.3): the parent box's.
    fn cb_direction(&self, id: BoxId) -> Direction {
        let b = self.b(id);
        b.parent.map_or(b.style.inherited.direction, |p| {
            self.b(p).style.inherited.direction
        })
    }

    /// Horizontal geometry (CSS 2.1 §10.3) and specified vertical sizes.
    pub(crate) fn geometry(&mut self, id: BoxId, cb: Cb, mode: WidthMode) -> Geometry {
        let parent_align = self.parent_align(id);
        let cb_dir = self.cb_direction(id);
        let b = self.b(id);
        let st = &b.style;
        let bd = border(st);
        let pd = padding(st, cb.width);
        let pbh = pb_h(&pd, &bd);
        let pbv = pb_v(&pd, &bd);
        let m = margins(st, cb.width);
        let avail = match mode {
            WidthMode::Fill(a)
            | WidthMode::Shrink(a)
            | WidthMode::Stretch(a)
            | WidthMode::Exact(a) => non_neg(a),
        };
        let min_w = self
            .width_value(id, &st.box_.min_width, cb.width, pbh, avail)
            .unwrap_or(0.0);
        let max_w = match &st.box_.max_width {
            ferrite_css::values::MaxSize::None => None,
            ferrite_css::values::MaxSize::Length(l) => {
                lp_opt(l, Some(cb.width)).map(|v| to_content(st, v, pbh))
            }
            ferrite_css::values::MaxSize::MinContent => Some(non_neg(self.intrinsic(id).min - pbh)),
            ferrite_css::values::MaxSize::MaxContent => Some(non_neg(self.intrinsic(id).max - pbh)),
            ferrite_css::values::MaxSize::FitContent(_) => None,
            ferrite_css::values::MaxSize::Stretch => {
                let m = crate::style::margins_zero_auto(st, cb.width);
                Some(non_neg(avail - m.left - m.right - pbh))
            }
        };
        let specified = self.width_value(id, &st.box_.width.clone(), cb.width, pbh, avail);
        let mut ml = m[3];
        let mut mr = m[1];
        let w = match mode {
            WidthMode::Exact(bw) => non_neg(bw - pbh),
            WidthMode::Stretch(bw) => {
                let w = specified.unwrap_or(non_neg(bw - pbh));
                clamp_min_max(w, min_w, max_w)
            }
            WidthMode::Shrink(a) => {
                let w = match specified {
                    Some(w) => w,
                    None => {
                        // CSS 2.1 §10.3.5: min(max(preferred minimum, available), preferred).
                        let i = self.intrinsic(id);
                        let margins_h = ml.unwrap_or(0.0) + mr.unwrap_or(0.0);
                        let avail_c = a - margins_h - pbh;
                        non_neg((i.min - pbh).max(avail_c).min(i.max - pbh))
                    }
                };
                clamp_min_max(w, min_w, max_w)
            }
            WidthMode::Fill(a) => {
                // CSS 2.1 §10.3.3.
                let w = match specified {
                    Some(w) => clamp_min_max(w, min_w, max_w),
                    None => {
                        let w = non_neg(a - ml.unwrap_or(0.0) - mr.unwrap_or(0.0) - pbh);
                        clamp_min_max(w, min_w, max_w)
                    }
                };
                let auto_width = specified.is_none()
                    && (w - non_neg(a - ml.unwrap_or(0.0) - mr.unwrap_or(0.0) - pbh)).abs() < 0.001;
                if !auto_width {
                    let (l, r) = resolve_auto_margins(ml, mr, a, w + pbh, cb_dir, parent_align);
                    ml = Some(l);
                    mr = Some(r);
                }
                w
            }
        };
        // Quirks mode: a percentage `height` against an `auto`-height
        // containing block uses the nearest ancestor with a height (the
        // percentage height calculation quirk, Quirks Mode §3.5).
        let height_basis = match (&st.box_.height, cb.height) {
            (Size::Length(l), None)
                if l.has_percentage()
                    && self.doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks
                    && !st.position().is_absolutely_positioned()
                    && !matches!(st.display(), Display::Internal(_)) =>
            {
                self.quirk_percentage_basis(id)
            }
            _ => cb.height,
        };
        let height = self.height_value(st, &st.box_.height, height_basis, pbv);
        let min_height = self
            .height_value(st, &st.box_.min_height, cb.height, pbv)
            .unwrap_or(0.0);
        let max_height = match &st.box_.max_height {
            ferrite_css::values::MaxSize::Length(l) => {
                lp_opt(l, cb.height).map(|v| to_content(st, v, pbv))
            }
            _ => None,
        };
        Geometry {
            content_width: non_neg(w),
            margin: SideOffsets::new(
                m[0].unwrap_or(0.0),
                clamp_len(mr.unwrap_or(0.0)),
                m[2].unwrap_or(0.0),
                clamp_len(ml.unwrap_or(0.0)),
            ),
            padding: pd,
            border: bd,
            height,
            min_height,
            max_height,
        }
    }

    // ------------------------------------------------------------------
    // Root
    // ------------------------------------------------------------------

    /// Lay out the root box against the initial containing block.
    pub(crate) fn layout_root(&mut self, root: BoxId) -> Arc<BoxFragment> {
        let vp = self.ctx.viewport;
        let icb = Cb {
            width: non_neg(vp.width),
            height: Some(non_neg(vp.height)),
        };
        let rst = self.b(root).style.clone();
        // The initial containing block takes the root's `direction` (CSS
        // 2.1 §10.1 item 2).
        let cb_rtl = rst.inherited.direction == Direction::Rtl;
        let icb_rect = Rect::new(0.0, 0.0, icb.width, icb.height.unwrap_or(0.0));
        let (mut frag, hoisted) = if rst.position().is_absolutely_positioned() {
            // An absolutely positioned root is placed in the initial
            // containing block (CSS 2.1 §10.1 item 2, §10.3.7).
            let (f, rest) = self.layout_abspos_in(root, icb_rect, Point::ZERO, cb_rtl);
            let o = f.border_box.origin;
            let rest: Vec<Hoisted> = rest.iter().map(|h| h.shifted(-o.x, -o.y)).collect();
            ((*f).clone(), rest)
        } else if rst.is_floating() {
            // A floating root is shrink-to-fit and goes to its side of the
            // initial containing block (CSS 2.1 §9.5.1, §10.3.5).
            let out = self.layout_independent(root, icb, WidthMode::Shrink(icb.width), None);
            let w = out.frag.border_box.width() + out.margin.left + out.margin.right;
            let right = match rst.box_.float {
                Float::Right => true,
                Float::InlineEnd => !cb_rtl,
                Float::InlineStart => cb_rtl,
                _ => false,
            };
            let x = if right { icb.width - w } else { 0.0 };
            let origin = Point::new(x + out.margin.left + out.rel.x, out.margin.top + out.rel.y);
            let mut f = (*out.frag).clone();
            f.border_box.origin = origin;
            (f, out.hoisted)
        } else {
            let out = self.layout_independent(root, icb, WidthMode::Fill(icb.width), None);
            let origin = Point::new(out.margin.left + out.rel.x, out.margin.top + out.rel.y);
            let mut f = (*out.frag).clone();
            f.border_box.origin = origin;
            (f, out.hoisted)
        };
        let origin = frag.border_box.origin;
        // Remaining hoisted boxes: fixed ones, and absolute ones without a
        // positioned ancestor, use the initial containing block.
        if !hoisted.is_empty() {
            let cb_rect = Rect::new(-origin.x, -origin.y, icb.width, icb.height.unwrap_or(0.0));
            let mut queue: std::collections::VecDeque<Hoisted> = hoisted.into();
            while let Some(h) = queue.pop_front() {
                let (f, rest) = self.layout_abspos_in(h.id, cb_rect, h.static_pos, cb_rtl);
                frag.children.push(Fragment::Box(f));
                queue.extend(rest);
            }
            let clip = {
                let b = self.b(root);
                let (ox, oy) = self.used_overflow(b);
                style::clips(ox, oy)
            };
            frag.scrollable_overflow = overflow_of(
                frag.border_box.size.width,
                frag.border_box.size.height,
                &frag.border,
                &frag.children,
                clip,
            );
        }
        Arc::new(frag)
    }

    // ------------------------------------------------------------------
    // Independent formatting contexts
    // ------------------------------------------------------------------

    /// Lay out `id` as an independent formatting context. `forced_height`
    /// is a border-box height imposed by the parent (abspos insets, table
    /// rows).
    pub(crate) fn layout_independent(
        &mut self,
        id: BoxId,
        cb: Cb,
        mode: WidthMode,
        forced_height: Option<f32>,
    ) -> BoxOutput {
        self.layout_independent_indefinite(id, cb, mode, forced_height, false)
    }

    /// [`Self::layout_independent`] where, with `indefinite`, the forced
    /// height is the box's used height but not a definite one: percentage
    /// heights of a block container's children stay unresolved, as in a
    /// flex item whose post-flexing main size is not definite (CSS
    /// Flexbox 1 §9.8). Other kinds of boxes treat it as definite.
    pub(crate) fn layout_independent_indefinite(
        &mut self,
        id: BoxId,
        cb: Cb,
        mode: WidthMode,
        forced_height: Option<f32>,
        indefinite: bool,
    ) -> BoxOutput {
        let indefinite = indefinite && forced_height.is_some();
        let k = IndepKey {
            cb_w: key(cb.width),
            cb_h: key_opt(cb.height),
            mode: mode.key(),
            forced_h: key_opt(forced_height),
            indefinite,
        };
        if let Some(entry) = &self.cache(id).indep
            && let (ck, out) = &**entry
            && *ck == k
        {
            let out = out.clone();
            self.stats.boxes_reused += 1;
            return out;
        }
        if self.depth > MAX_LAYOUT_DEPTH {
            return self.empty_output(id);
        }
        self.depth += 1;
        self.stats.boxes_laid_out += 1;
        let b = self.b(id);
        let out = match &b.kind {
            BoxKind::Replaced(r) => {
                crate::replaced::layout_replaced(self, id, r, cb, mode, forced_height)
            }
            BoxKind::Table => crate::table::layout_table(self, id, cb, mode, forced_height),
            _ => match inner_display(&b.style) {
                Some(DisplayInside::Flex) => {
                    crate::flex::layout_flex_container(self, id, cb, mode, forced_height)
                }
                Some(DisplayInside::Grid) => {
                    crate::grid::layout_grid_container(self, id, cb, mode, forced_height)
                }
                _ => self.block_root(id, cb, mode, forced_height, indefinite),
            },
        };
        self.depth -= 1;
        self.cache(id).indep = Some(Box::new((k, out.clone())));
        out
    }

    fn empty_output(&mut self, id: BoxId) -> BoxOutput {
        let b = self.b(id);
        BoxOutput {
            frag: Arc::new(BoxFragment {
                node: b.node,
                pseudo: b.pseudo,
                style: b.style.clone(),
                kind: BoxFragmentKind::Block,
                border_box: Rect::ZERO,
                border: SideOffsets::ZERO,
                padding: SideOffsets::ZERO,
                margin: SideOffsets::ZERO,
                children: Vec::new(),
                scrollable_overflow: Rect::ZERO,
                baseline: None,
                scroll_id: None,
            }),
            margin: SideOffsets::ZERO,
            hoisted: Vec::new(),
            rel: Point::ZERO,
            last_baseline: None,
        }
    }

    /// A block container that establishes a new BFC.
    pub(crate) fn layout_block_root(
        &mut self,
        id: BoxId,
        cb: Cb,
        mode: WidthMode,
        forced_height: Option<f32>,
    ) -> BoxOutput {
        self.block_root(id, cb, mode, forced_height, false)
    }

    /// [`Self::layout_block_root`]; with `indefinite_forced`, the forced
    /// height is not a definite containing-block height for the children
    /// (see [`Self::layout_independent_indefinite`]).
    fn block_root(
        &mut self,
        id: BoxId,
        cb: Cb,
        mode: WidthMode,
        forced_height: Option<f32>,
        indefinite_forced: bool,
    ) -> BoxOutput {
        let mut g = self.geometry(id, cb, mode);
        // CSS 2.1 §17.5.3: a table cell's `height` only influences its row;
        // the cell box is as tall as its content until the table stretches
        // it (with `forced_height`, crate::table).
        if is_table_cell(&self.b(id).style) {
            g.height = None;
            g.max_height = None;
        }
        let content_top = g.border.top + g.padding.top;
        let content_left = g.border.left + g.padding.left;
        let mut seq = Seq::new(content_top);
        let child_h = match forced_height {
            Some(_) if indefinite_forced => None,
            Some(f) => Some(non_neg(f - pb_v(&g.padding, &g.border))),
            None => g
                .height
                .map(|h| clamp_min_max(h, g.min_height, g.max_height)),
        };
        let child_cb = Cb {
            width: g.content_width,
            height: child_h,
        };
        let kids =
            self.layout_block_children(id, content_left, g.content_width, child_cb, &mut seq);
        let end = seq.position();
        seq.settle_adjoining(end);
        // CSS 2.1 §10.6.7: auto heights of BFC roots include the margins of
        // the last in-flow child and floats' bottom margin edges.
        let mut bottom = seq.position();
        if kids.ifc_top.is_some() {
            bottom = bottom.max(kids.ifc_top.unwrap_or(0.0) + kids.ifc_height);
        }
        bottom = bottom.max(seq.floats.max_bottom());
        let auto_h = non_neg(bottom - content_top);
        let h = match forced_height {
            Some(f) => non_neg(f - pb_v(&g.padding, &g.border)),
            None => clamp_min_max(g.height.unwrap_or(auto_h), g.min_height, g.max_height),
        };
        let floats = seq.take_floats_of(id, None, Point::ZERO, true);
        let b = self.b(id);
        let rel = relative_offset_in(&b.style, cb, self.cb_direction(id));
        let (frag, hoisted, last_baseline) =
            self.finish_ordered(id, &g, h, Point::ZERO, kids, floats);
        BoxOutput {
            frag: Arc::new(frag),
            margin: g.margin,
            hoisted,
            rel,
            last_baseline,
        }
    }

    // ------------------------------------------------------------------
    // Children of block containers
    // ------------------------------------------------------------------

    /// Lay out the children of block container `id` whose content box
    /// starts at `content_x` (BFC coordinates) and the current `seq`
    /// cursor.
    pub(crate) fn layout_block_children(
        &mut self,
        id: BoxId,
        content_x: f32,
        content_width: f32,
        child_cb: Cb,
        seq: &mut Seq,
    ) -> Children {
        let b = self.b(id);
        let mut kids = Children::default();
        if let BoxKind::Block {
            inline_content: true,
        } = b.kind
        {
            // (An empty list item with an outside marker still gets a line
            // box for the marker, see `inline::layout`.)
            if b.children.is_empty() && b.marker.is_none() {
                return kids;
            }
            let out = inline::layout(self, id, content_width, content_x, child_cb, seq);
            kids.ifc_top = out.top;
            kids.ifc_height = out.height;
            if let Some(t) = out.top {
                kids.first_baseline = out.first_baseline.map(|v| v + t);
                kids.last_baseline = out.last_baseline.map(|v| v + t);
            }
            kids.lines = out.lines;
            kids.hoisted = out.hoisted;
            return kids;
        }
        for &c in &b.children {
            let cbx = self.b(c);
            match cbx.outer {
                Outer::Float => {
                    // A float between blocks goes where the next block's
                    // border edge would be: after the margins collapsed so
                    // far (Blink's "next border edge"; WPT
                    // margin-collapse-039). While an enclosing block's top
                    // is unresolved it is adjoining and moves with later
                    // margins too.
                    let min_y = seq.position().max(seq.floor);
                    let hoisted =
                        self.layout_float(c, child_cb, content_x, content_width, min_y, seq);
                    // Tree order: before the next in-flow child.
                    if let Some(Some(e)) = seq.floats.fragments.last_mut() {
                        e.at = kids.placed.len();
                    }
                    kids.hoisted_at
                        .extend(std::iter::repeat_n(kids.placed.len(), hoisted.len()));
                    kids.hoisted.extend(hoisted);
                }
                Outer::Abspos => {
                    // CSS 2.1 §10.3.7: in a right-to-left static-position
                    // containing block the static position is the right
                    // edge (crate::positioned).
                    let x = if self.static_end_edge(c) {
                        content_x + content_width
                    } else {
                        content_x
                    };
                    kids.hoisted_at.push(kids.placed.len());
                    if seq.unresolved() {
                        kids.hoisted_pinned.push(kids.hoisted.len());
                    }
                    kids.hoisted.push(Hoisted {
                        id: c,
                        static_pos: Point::new(x, seq.position()),
                        fixed: cbx.style.position() == Position::Fixed,
                    });
                }
                Outer::OutsideMarker => {}
                _ => {
                    let p = if self.establishes_independent(c) {
                        self.place_independent_in_flow(c, child_cb, content_x, seq)
                    } else {
                        self.layout_in_flow_block(c, child_cb, content_x, seq)
                    };
                    if kids.first_baseline.is_none()
                        && let Some(bl) = p.frag.baseline
                    {
                        kids.first_baseline = Some(p.origin.y + bl);
                    }
                    // (A flex or grid container reaches block flow only in a
                    // reported fallback: a vertical writing mode, or inline
                    // content. Its items take baselines by flex/grid rules,
                    // where a scroll container's block-end margin edge,
                    // CSS Align 3 §9.1, is not one.)
                    if let Some(bl) = p.last_baseline
                        && !(crate::positioned::is_flex_or_grid(&b.style)
                            && p.frag.style.box_.overflow_y.is_scrollable())
                    {
                        kids.last_baseline = Some(p.origin.y + bl);
                    }
                    kids.placed.push(p);
                    seq.place_reowned(id, kids.placed.len());
                }
            }
        }
        kids
    }

    /// Lay out and place a float (CSS 2.1 §9.5.1). Returns its hoisted
    /// boxes in BFC coordinates.
    pub(crate) fn layout_float(
        &mut self,
        id: BoxId,
        cb: Cb,
        content_x: f32,
        content_width: f32,
        min_y: f32,
        seq: &mut Seq,
    ) -> Vec<Hoisted> {
        let out = self.layout_independent(id, cb, WidthMode::Shrink(cb.width), None);
        let st = &self.b(id).style;
        let m = out.margin;
        let w = out.frag.border_box.width() + m.left + m.right;
        let h = out.frag.border_box.height() + m.top + m.bottom;
        let rtl = st.inherited.direction == Direction::Rtl;
        let side = match st.box_.float {
            Float::Right => FloatSide::Right,
            Float::InlineEnd if !rtl => FloatSide::Right,
            Float::InlineStart if rtl => FloatSide::Right,
            _ => FloatSide::Left,
        };
        // A float placed while the enclosing block's position depends on
        // margins still collapsing is adjoining: it moves to where they
        // resolve (as in Blink and Gecko). Its hypothetical position is
        // `min_y` (the current position, or the top of the current line).
        let adjoining = seq.unresolved() && (min_y - seq.position()).abs() < 0.001;
        if !adjoining && !seq.adjoining.is_empty() {
            // Floats before a non-adjoining one cannot move any more (the
            // adjoining floats are always the last ones placed).
            let y = seq.position();
            seq.settle_adjoining(y);
        }
        let at = min_y;
        let mut min_y = min_y;
        if let Some(c) = seq
            .floats
            .clear_position(st.box_.clear, st.inherited.direction)
        {
            min_y = min_y.max(c);
        }
        let (x, y) = seq
            .floats
            .place(side, w, h, min_y, content_x, content_x + content_width);
        // The float belongs to the block container it is in; relatively
        // positioned inline boxes around it move it too (CSS 2.1
        // §9.2.1.1, §9.4.3: a visual shift that leaves the exclusion in
        // place).
        let mut owner = self.b(id).parent;
        let mut shift = out.rel;
        for _ in 0..MAX_LAYOUT_DEPTH {
            match owner {
                Some(o) if matches!(self.b(o).kind, BoxKind::Inline { .. }) => {
                    let r = relative_offset_in(
                        &self.b(o).style,
                        Cb {
                            width: content_width,
                            height: None,
                        },
                        self.cb_direction(o),
                    );
                    shift = shift.translate(r.x, r.y);
                    owner = self.b(o).parent;
                }
                _ => break,
            }
        }
        let origin = Point::new(x + m.left, y + m.top);
        let frag = positioned(&out.frag, origin.translate(shift.x, shift.y));
        if adjoining {
            seq.adjoining.push(AdjoiningFloat {
                frag: seq.floats.fragments.len(),
                side,
                w,
                h,
                clear: st.box_.clear,
                direction: st.inherited.direction,
                left_limit: content_x,
                right_limit: content_x + content_width,
                offset: Point::new(m.left + shift.x, m.top + shift.y),
                at,
            });
        }
        seq.floats.fragments.push(Some(FloatFragment {
            frag: Fragment::Box(frag),
            owner: owner.unwrap_or(id),
            at: AT_END,
        }));
        let o = origin.translate(shift.x, shift.y);
        out.hoisted.iter().map(|hh| hh.shifted(o.x, o.y)).collect()
    }

    /// Clearance for an in-flow box (CSS 2.1 §9.5.2) whose top margin,
    /// collapsed with the margins of its first descendants that adjoin it,
    /// is `chain`. Returns the box's border-box top when it has clearance;
    /// the margins before it are then resolved without its own.
    ///
    /// A box that clears floats adjoining it (placed among the margins it
    /// would collapse with) cannot collapse with them: those margins are
    /// resolved first, the floats placed there, and the box goes right
    /// below the floats, its own margin absorbed by (possibly negative)
    /// clearance, as Blink and Gecko do.
    fn clear_to(
        &self,
        style: &ComputedStyle,
        chain: CollapsedMargin,
        seq: &mut Seq,
    ) -> Option<f32> {
        let (clear, dir) = (style.box_.clear, style.inherited.direction);
        if clear == ferrite_css::values::Clear::None {
            return None;
        }
        if seq.adjoining_cleared(clear, dir) {
            let y = seq.resolve();
            let cy = seq.floats.clear_position(clear, dir).unwrap_or(y);
            return Some(cy.max(y));
        }
        let cy = seq.floats.clear_position(clear, dir)?;
        // The hypothetical position: where the border edge would be with
        // `clear: none`.
        let hypothetical = seq.cursor + seq.pending.adjoin(chain).solve();
        if hypothetical >= cy {
            return None;
        }
        // Clearance places the border edge even with the floats' bottom
        // (the larger of that and the hypothetical position).
        seq.resolve();
        Some(cy)
    }

    /// The top margin of in-flow block `id` collapsed with the top margins
    /// of the first in-flow descendants that adjoin it (CSS 2.1 §8.3.1),
    /// for the hypothetical position of clearance. Percentages resolve
    /// against `cb_width` at every level (an approximation for nested
    /// percentage margins).
    fn top_margin_chain(&self, id: BoxId, cb_width: f32) -> CollapsedMargin {
        let mut cur = id;
        let first = margins(&self.b(id).style, cb_width)[0].unwrap_or(0.0);
        let mut acc = CollapsedMargin::new(first);
        for _ in 0..MAX_LAYOUT_DEPTH {
            let b = self.b(cur);
            let st = &b.style;
            if self.establishes_independent(cur)
                || border(st).top > 0.0
                || padding(st, cb_width).top > 0.0
                || !matches!(
                    b.kind,
                    BoxKind::Block {
                        inline_content: false
                    }
                )
            {
                break;
            }
            let Some(&c) = b
                .children
                .iter()
                .find(|&&c| matches!(self.b(c).outer, Outer::Block))
            else {
                break;
            };
            // A descendant with `clear` is assumed not to have clearance
            // itself (WPT no-clearance-due-to-large-margin-after-left-right).
            let cs = &self.b(c).style;
            acc = acc.adjoin(CollapsedMargin::new(
                margins(cs, cb_width)[0].unwrap_or(0.0),
            ));
            cur = c;
        }
        acc
    }

    /// Place an in-flow block-level box that establishes an independent
    /// formatting context, avoiding floats (CSS 2.1 §9.5).
    fn place_independent_in_flow(
        &mut self,
        id: BoxId,
        cb: Cb,
        content_x: f32,
        seq: &mut Seq,
    ) -> Placed {
        let st = self.b(id).style.clone();
        let m = margins(&st, cb.width);
        let mt = m[0].unwrap_or(0.0);
        let mb = m[2].unwrap_or(0.0);
        // The margins of a box establishing a new formatting context never
        // collapse with its children's.
        let own = CollapsedMargin::new(mt);
        let cleared = self.clear_to(&st, own, seq);
        let y0 = match cleared {
            Some(t) => {
                seq.cursor = t;
                t
            }
            None if !seq.adjoining.is_empty() => {
                // CSS 2.1 §9.5: the box must not overlap the floats. If it
                // fits beside the adjoining floats with its top margin
                // collapsed (pulling them down with it), it goes there;
                // otherwise the floats are placed without its margin and
                // the box goes below them (Blink's behaviour).
                let with = seq.cursor + seq.pending.adjoin(own).solve();
                seq.move_adjoining(with);
                let fit = self.fit_beside_floats(id, cb, content_x, seq, with, false);
                if fit.3 {
                    seq.pending = seq.pending.adjoin(own);
                    seq.resolve()
                } else {
                    seq.resolve()
                }
            }
            None => {
                seq.pending = seq.pending.adjoin(own);
                seq.position()
            }
        };
        let cb_left = content_x;
        let (out, x, y) = if seq.floats.clear_below(y0) {
            let out = self.layout_independent(id, cb, WidthMode::Fill(cb.width), None);
            let w = out.frag.border_box.width();
            let (ml, _) = resolve_auto_margins(
                m[3],
                m[1],
                cb.width,
                w,
                self.cb_direction(id),
                self.parent_align(id),
            );
            (out, cb_left + ml, y0)
        } else {
            let (out, x, y, _) = self.fit_beside_floats(id, cb, content_x, seq, y0, true);
            (out, x, y)
        };
        let t0 = seq.resolve();
        let top = t0.max(y);
        let h = out.frag.border_box.height();
        seq.floor = seq.floor.max(top);
        seq.cursor = top + h;
        seq.pending = CollapsedMargin::new(mb);
        let inl = self.enclosing_inline_offset(id, cb);
        Placed {
            frag: out.frag.clone(),
            origin: Point::new(x, top),
            rel: out.rel.translate(inl.x, inl.y),
            last_baseline: out.last_baseline,
            hoisted: out.hoisted,
            pinned: false,
        }
    }

    /// Find where an in-flow box establishing an independent formatting
    /// context fits beside the floats (CSS 2.1 §9.5: its border box must
    /// not overlap their margin boxes), starting at block position `y0`
    /// and, with `move_down`, moving down past float bottoms. At each
    /// position the box is laid out in the space left beside the floats
    /// over its own height, narrowing while it grows taller (layout
    /// opportunities, as in Blink). Returns the layout, its border-box
    /// x and y, and whether it fits at `y0`.
    fn fit_beside_floats(
        &mut self,
        id: BoxId,
        cb: Cb,
        content_x: f32,
        seq: &Seq,
        y0: f32,
        move_down: bool,
    ) -> (BoxOutput, f32, f32, bool) {
        let m = margins(&self.b(id).style, cb.width);
        let dir = self.cb_direction(id);
        let parent_align = self.parent_align(id);
        let cb_left = content_x;
        let cb_right = content_x + cb.width;
        let ml = m[3].unwrap_or(0.0);
        let mr = m[1].unwrap_or(0.0);
        let mut y = y0;
        let mut probe_h = 0.0f32;
        let mut guard = 2 * seq.floats.count() + 4;
        const EPS: f32 = 0.01;
        // The layout opportunity over `[y, y + h)` (as in Blink): the
        // containing block narrowed by the floats there (floats of zero
        // width exclude nothing), and on which sides floats bound it.
        let opportunity = |y: f32, h: f32| -> (f32, f32, bool, bool) {
            let (lf, rf) = seq.floats.edges(y, h, true);
            let ol = lf.map_or(cb_left, |l| l.max(cb_left));
            let or = rf.map_or(cb_right, |r| r.min(cb_right));
            (
                ol,
                or,
                lf.is_some_and(|l| l >= cb_left - EPS),
                rf.is_some_and(|r| r <= cb_right + EPS),
            )
        };
        // Where the border box may go: margins apply against the
        // containing block's edges; on a side bounded by floats the border
        // box never crosses them (a negative margin there does not pull
        // it over the float), on a free side a negative margin reaches
        // past the containing block (WPT floats-wrap-bfc-with-margin-*).
        let band = |(ol, or, hl, hr): (f32, f32, bool, bool)| -> (f32, f32) {
            let left = if hl {
                ol.max(cb_left + ml.max(0.0))
            } else {
                cb_left + ml
            };
            let right = if hr {
                or.min(cb_right - mr.max(0.0))
            } else {
                cb_right - mr
            };
            (left, right)
        };
        loop {
            let (left, right) = band(opportunity(y, probe_h));
            let avail = non_neg(right - left);
            let out = self.layout_independent(id, cb, WidthMode::Stretch(avail), None);
            let w = out.frag.border_box.width();
            let h = out.frag.border_box.height();
            // Auto margins (and legacy alignment) share out the space left
            // beside the floats, as in Blink and Gecko; `left` and `right`
            // already include the non-auto margins.
            let (dx, _) = resolve_auto_margins(
                m[3].map(|_| 0.0),
                m[1].map(|_| 0.0),
                avail,
                w,
                dir,
                parent_align,
            );
            let x = if dir == Direction::Rtl && m[3].is_some() && m[1].is_some() {
                right - w
            } else {
                left + dx.max(0.0)
            };
            // Over the box's whole height: it must not cross a float, and
            // must fit between the floats (a free side may take negative
            // margins, not positive ones).
            let full = opportunity(y, h);
            let (ol, or, hl, hr) = full;
            let fit_left = if hl { ol } else { cb_left + ml.min(0.0) };
            let fit_right = if hr { or } else { cb_right - mr.min(0.0) };
            let fits = !(hl || hr)
                || ((!hl || x >= ol - EPS)
                    && (!hr || x + w <= or + EPS)
                    && w <= fit_right - fit_left + EPS);
            guard = guard.saturating_sub(1);
            if fits || guard == 0 {
                return (out, x, y, fits && y == y0);
            }
            // A narrower opportunity at the same position, over the box's
            // full height.
            let (l2, r2) = band(full);
            let narrower = non_neg(r2 - l2);
            if h > probe_h && narrower + EPS < avail {
                probe_h = h;
                continue;
            }
            if !move_down {
                return (out, x, y, false);
            }
            match seq.floats.next_bottom(y, h.max(1.0)) {
                Some(nb) if nb > y => {
                    y = nb;
                    probe_h = 0.0;
                }
                _ => return (out, x, y, false),
            }
        }
    }

    /// Lay out an in-flow block container that participates in the
    /// current BFC (CSS 2.1 §10.3.3, §10.6.3, §8.3.1).
    fn layout_in_flow_block(&mut self, id: BoxId, cb: Cb, content_x: f32, seq: &mut Seq) -> Placed {
        let ik = InFlowKey {
            cb_w: key(cb.width),
            cb_h: key_opt(cb.height),
            pending: (key(seq.pending.pos), key(seq.pending.neg)),
            floats: seq
                .floats
                .signature(content_x, seq.cursor + seq.pending.neg.min(0.0)),
            state: (seq.adjoining.len(), seq.unresolved(), seq.clearance_through),
        };
        if let Some(entry) = &self.cache(id).in_flow
            && let (ck, c) = &**entry
            && *ck == ik
        {
            let c = c.clone();
            self.stats.boxes_reused += 1;
            let c0 = seq.cursor;
            if let Some(r) = c.first_res_off {
                seq.resolved_at(c0 + r);
                seq.clearance_through = false;
            }
            seq.cursor = c0 + c.cursor_end_off;
            seq.pending = c.pending_end;
            // Enclosing inline boxes are not part of the cache key.
            let rel = if self.b(id).enclosing_inlines.is_empty() {
                c.rel
            } else {
                let st = self.b(id).style.clone();
                self.block_relative_offset(id, &st, cb)
            };
            seq.floor = seq.floor.max(c0 + c.border_top_off);
            return Placed {
                origin: Point::new(content_x + c.margin_left, c0 + c.border_top_off),
                frag: c.frag,
                rel,
                last_baseline: c.last_baseline,
                hoisted: c.hoisted,
                pinned: c.pinned,
            };
        }
        if self.depth > MAX_LAYOUT_DEPTH {
            let out = self.empty_output(id);
            return Placed {
                frag: out.frag,
                origin: Point::new(content_x, seq.position()),
                rel: Point::ZERO,
                last_baseline: None,
                hoisted: Vec::new(),
                pinned: false,
            };
        }
        self.depth += 1;
        self.stats.boxes_laid_out += 1;
        let floats_before = seq.floats.count();
        let c0 = seq.cursor;
        let g = self.geometry(id, cb, WidthMode::Fill(cb.width));
        let st = self.b(id).style.clone();
        let bfc_x = content_x + g.margin.left;
        let mt = g.margin.top;
        let mb = g.margin.bottom;
        let no_top_edge = g.border.top == 0.0 && g.padding.top == 0.0;
        let chain = if st.box_.clear == ferrite_css::values::Clear::None {
            CollapsedMargin::new(mt)
        } else {
            self.top_margin_chain(id, cb.width)
        };
        let clearance = self.clear_to(&st, chain, seq);
        // A box with clearance has a known position: floats inside it are
        // not adjoining.
        let watcher = match clearance {
            Some(t) => seq.push_resolved_watcher(t),
            None => seq.push_watcher(),
        };
        let resolutions = seq.resolutions;
        let collapse_top = clearance.is_none() && no_top_edge;
        let mut border_top: Option<f32> = None;
        if let Some(t) = clearance {
            border_top = Some(t);
        } else {
            seq.pending = seq.pending.adjoin(CollapsedMargin::new(mt));
            if !collapse_top {
                border_top = Some(seq.resolve());
            }
        }
        if let Some(t) = border_top {
            seq.cursor = t + g.border.top + g.padding.top;
            if clearance.is_some() && no_top_edge {
                // The top margins of the first children collapse with this
                // box's above its border edge, where clearance absorbed
                // them (CSS 2.1 §8.3.1, §9.5.2): they must not push the
                // children down again.
                seq.cursor = t - chain.solve();
                seq.pending = chain;
            }
        }
        let spec_h = g
            .height
            .map(|h| clamp_min_max(h, g.min_height, g.max_height));
        // Percentages ignore anonymous block boxes: they refer to the
        // closest non-anonymous ancestor (CSS 2.1 §9.2.1.1).
        let anonymous = {
            let b = self.b(id);
            b.node.is_none() && b.pseudo.is_none()
        };
        let child_cb = Cb {
            width: g.content_width,
            height: if anonymous { cb.height } else { spec_h },
        };
        let content_x_in = bfc_x + g.border.left + g.padding.left;
        let kids = self.layout_block_children(id, content_x_in, g.content_width, child_cb, seq);
        let first_res = seq.pop_watcher(watcher);
        let resolved_top = border_top.or(if collapse_top { first_res } else { None });
        let pbv = pb_v(&g.padding, &g.border);
        let no_bottom_edge = g.border.bottom == 0.0 && g.padding.bottom == 0.0;
        // The collapsed-through margins of a last child with clearance stay
        // inside this box (CSS 2.1 §8.3.1).
        let collapse_bottom = g.height.is_none() && no_bottom_edge && !seq.clearance_through;
        let mut pinned = false;
        // Where this box itself resolved the margins before it, after its
        // watcher was popped: a replay must tell the enclosing blocks.
        let mut own_res = None;
        let (top, used_h) = match resolved_top {
            Some(t) => {
                let content_top = t + g.border.top + g.padding.top;
                let mut content_bottom = seq.cursor;
                if let Some(it) = kids.ifc_top {
                    content_bottom = content_bottom.max(it + kids.ifc_height);
                }
                let auto_h = if collapse_bottom {
                    non_neg(content_bottom - content_top)
                } else {
                    non_neg(content_bottom + seq.pending.solve() - content_top)
                };
                let used = clamp_min_max(g.height.unwrap_or(auto_h), g.min_height, g.max_height);
                let through = clearance.is_some()
                    && seq.resolutions == resolutions
                    && kids.ifc_top.is_none()
                    && used <= 0.0
                    && collapse_bottom
                    && no_top_edge;
                if through {
                    // A box with clearance whose margins collapse through
                    // it: its top border edge is at `t`, and its collapsed
                    // margins start where its top margin does; they
                    // collapse with following siblings' but not with the
                    // parent's bottom margin (CSS 2.1 §8.3.1).
                    seq.pending = seq.pending.adjoin(CollapsedMargin::new(mb));
                    seq.clearance_through = true;
                    seq.floor = seq.floor.max(t);
                    let rel = self.block_relative_offset(id, &st, cb);
                    let (frag, hoisted, last_baseline) = {
                        let parent = self.b(id).parent;
                        let floats = seq.take_floats_of(id, parent, Point::new(bfc_x, t), false);
                        self.finish_ordered(id, &g, 0.0, Point::new(bfc_x, t), kids, floats)
                    };
                    self.depth -= 1;
                    self.cache(id).in_flow = None;
                    return Placed {
                        frag: Arc::new(frag),
                        origin: Point::new(bfc_x, t),
                        rel,
                        last_baseline,
                        hoisted,
                        pinned: false,
                    };
                }
                seq.clearance_through = false;
                // The last child's bottom margin collapses with this box's
                // when its computed height is `auto` (CSS 2.1 §8.3.1) and
                // `min-height`/`max-height` did not change it (as in Blink;
                // WPT max-height-separates-margin, margin-collapse-min-
                // height-001; margin-collapse-038 expects otherwise).
                if collapse_bottom && (used - auto_h).abs() < 0.001 {
                    seq.pending = seq.pending.adjoin(CollapsedMargin::new(mb));
                } else {
                    seq.pending = CollapsedMargin::new(mb);
                }
                seq.cursor = content_top + used + g.padding.bottom + g.border.bottom;
                (t, used)
            }
            None => {
                let used = clamp_min_max(g.height.unwrap_or(0.0), g.min_height, g.max_height);
                if used <= 0.0 && pbv <= 0.0 {
                    // Margins collapse through this box (CSS 2.1 §8.3.1).
                    let t = seq.position();
                    if seq.unresolved() {
                        // Collapsing with the parent's top margin: the top
                        // border edge is the parent's (CSS 2.1 §8.3.1).
                        pinned = true;
                    } else {
                        // Floats inside an empty box whose parent's
                        // position is known start where the box does.
                        seq.settle_adjoining(t);
                    }
                    seq.pending = seq.pending.adjoin(CollapsedMargin::new(mb));
                    (t, 0.0)
                } else {
                    let t = seq.resolve();
                    own_res = Some(t);
                    seq.cursor = t + used + pbv;
                    seq.pending = CollapsedMargin::new(mb);
                    (t, used)
                }
            }
        };
        seq.floor = seq.floor.max(top);
        let rel = self.block_relative_offset(id, &st, cb);
        let (frag, hoisted, last_baseline) = {
            let parent = self.b(id).parent;
            let floats = seq.take_floats_of(id, parent, Point::new(bfc_x, top), false);
            self.finish_ordered(id, &g, used_h, Point::new(bfc_x, top), kids, floats)
        };
        let frag = Arc::new(frag);
        self.depth -= 1;
        // Boxes with clearance resolve the margins before them at another
        // position than their own top: not replayable.
        if seq.floats.count() == floats_before
            && ik.state.0 == 0
            && seq.adjoining.is_empty()
            && clearance.is_none()
        {
            let cached = InFlowCached {
                frag: frag.clone(),
                hoisted: hoisted.clone(),
                rel,
                margin_left: g.margin.left,
                border_top_off: top - c0,
                cursor_end_off: seq.cursor - c0,
                pending_end: seq.pending,
                first_res_off: first_res.or(own_res).map(|r| r - c0),
                last_baseline,
                pinned,
            };
            self.cache(id).in_flow = Some(Box::new((ik, cached)));
        } else {
            self.cache(id).in_flow = None;
        }
        Placed {
            frag,
            origin: Point::new(bfc_x, top),
            rel,
            last_baseline,
            hoisted,
            pinned,
        }
    }

    /// Build the fragment of a block container from its laid-out children.
    /// `origin` is the border-box origin in the coordinates `kids` use.
    /// Returns the fragment, the hoisted boxes it does not contain
    /// (relative to its border box) and its last baseline.
    // Kept for the other formatting contexts (flex, grid, tables), which
    // build block-like fragments from laid-out children.
    pub(crate) fn finish(
        &mut self,
        id: BoxId,
        g: &Geometry,
        content_h: f32,
        origin: Point,
        kids: Children,
        floats: Vec<Fragment>,
    ) -> (BoxFragment, Vec<Hoisted>, Option<f32>) {
        let floats = floats.into_iter().map(|f| (f, AT_END)).collect();
        self.finish_ordered(id, g, content_h, origin, kids, floats)
    }

    /// [`Layouter::finish`] with floats that go before the in-flow child
    /// of the given index (tree order; [`AT_END`] after all children).
    fn finish_ordered(
        &mut self,
        id: BoxId,
        g: &Geometry,
        content_h: f32,
        origin: Point,
        kids: Children,
        mut floats: Vec<(Fragment, usize)>,
    ) -> (BoxFragment, Vec<Hoisted>, Option<f32>) {
        let b = self.b(id);
        let w = g.content_width + pb_h(&g.padding, &g.border);
        let h = non_neg(content_h) + pb_v(&g.padding, &g.border);
        let mut children: Vec<Fragment> =
            Vec::with_capacity(kids.placed.len() + kids.lines.len() + floats.len());
        // Hoisted boxes with the index in `children` where they belong in
        // tree order (paint orders `z-index: auto` positioned boxes by
        // fragment order, CSS 2.1 Appendix E step 8).
        let mut hoisted: Vec<(Hoisted, usize)> = Vec::new();
        let content_left = g.border.left + g.padding.left;
        let content_top = g.border.top + g.padding.top;
        // Direct children's (and floats') entries go before the placed
        // child that followed them.
        let mut direct_hoisted = kids.hoisted;
        for &i in &kids.hoisted_pinned {
            if let Some(hh) = direct_hoisted.get_mut(i) {
                hh.static_pos.y = origin.y + content_top_of(g);
            }
        }
        let mut direct = direct_hoisted
            .into_iter()
            .zip(
                kids.hoisted_at
                    .into_iter()
                    .chain(std::iter::repeat(usize::MAX)),
            )
            .peekable();
        // Stable: floats with equal indices keep their placement order.
        floats.sort_by_key(|f| f.1);
        let mut floats = floats.into_iter().peekable();
        for (i, p) in kids.placed.into_iter().enumerate() {
            while let Some((f, _)) = floats.next_if(|(_, at)| *at <= i) {
                children.push(f);
            }
            while let Some((hh, _)) = direct.next_if(|(_, at)| *at <= i) {
                hoisted.push((hh.shifted(-origin.x, -origin.y), children.len()));
            }
            // A pinned child's top border edge is this box's content top
            // (which is its border top: the margins collapsed through).
            let y = if p.pinned {
                content_top
            } else {
                p.origin.y - origin.y
            };
            let o = Point::new(p.origin.x - origin.x + p.rel.x, y + p.rel.y);
            let before = children.len();
            children.push(Fragment::Box(positioned(&p.frag, o)));
            let after = children.len();
            hoisted.extend(p.hoisted.iter().map(|hh| {
                let at = if self.leads_anonymous_block(hh.id, id) {
                    before
                } else {
                    after
                };
                (hh.shifted(o.x, o.y), at)
            }));
        }
        let first_baseline = kids.first_baseline.map(|v| v - origin.y);
        let last_baseline = kids.last_baseline.map(|v| v - origin.y);
        let mut lines: Vec<LineFragment> = Vec::new();
        // Without a resolved top the lines are the zero-height ones that
        // keep positioned inline boxes of an otherwise empty block (CSS 2.1
        // §10.1, `inline::layout`): at the block's content top, which the
        // collapsed margins do not move.
        let dy = match kids.ifc_top {
            Some(t) => Some(t - origin.y),
            None if !kids.lines.is_empty() => Some(content_top),
            None => None,
        };
        if let Some(dy) = dy {
            lines.reserve(kids.lines.len());
            for mut l in kids.lines {
                l.rect.origin.x += content_left;
                l.rect.origin.y += dy;
                lines.push(l);
            }
        }
        let line_hoisted: Vec<Hoisted> = direct
            .map(|(hh, _)| hh.shifted(-origin.x, -origin.y))
            .collect();
        let ifc = matches!(
            b.kind,
            BoxKind::Block {
                inline_content: true
            }
        );
        let line_hoisted = if ifc {
            // Positioned boxes inside inline content: relatively positioned
            // inline ancestors move them and may be their containing block.
            self.place_in_inline_cbs(id, g.content_width, &mut lines, line_hoisted)
        } else {
            line_hoisted
        };
        children.extend(lines.into_iter().map(|l| Fragment::Line(Arc::new(l))));
        let at = children.len();
        hoisted.extend(line_hoisted.into_iter().map(|hh| (hh, at)));
        children.extend(floats.map(|(f, _)| f));
        // Outside list marker (CSS Lists 3 §3.1, crate::generated).
        if let Some(m) = b.marker
            && let Some(f) = crate::generated::layout_outside_marker(
                self,
                m,
                first_baseline,
                content_left,
                content_top,
                g.content_width,
                &children,
            )
        {
            children.push(f);
        }
        // Absolutely positioned descendants whose containing block this is
        // (CSS 2.1 §10.1: the padding box of the nearest positioned
        // ancestor; CSS Transforms 1 §3, Filter Effects 1 §5 and CSS
        // Contain 2 add containing blocks for fixed boxes too).
        let is_root = b.parent.is_none();
        let abs_cb = crate::positioned::establishes_abspos_cb(&b.style, is_root);
        let fixed_cb = crate::positioned::establishes_fixed_cb(&b.style, is_root);
        let mut remaining = Vec::new();
        if (abs_cb || fixed_cb) && !hoisted.is_empty() {
            let pad = Rect::new(
                g.border.left,
                g.border.top,
                non_neg(w - g.border.left - g.border.right),
                non_neg(h - g.border.top - g.border.bottom),
            );
            let cb_rtl = b.style.inherited.direction == Direction::Rtl;
            let mut laid: Vec<(Fragment, usize)> = Vec::new();
            let mut queue: std::collections::VecDeque<(Hoisted, usize)> = hoisted.into();
            while let Some((hh, at)) = queue.pop_front() {
                if (hh.fixed && !fixed_cb) || (!hh.fixed && !abs_cb) {
                    remaining.push(hh);
                    continue;
                }
                let (f, rest) = self.layout_abspos_in(hh.id, pad, hh.static_pos, cb_rtl);
                laid.push((Fragment::Box(f), at));
                // Fixed descendants of that box still looking for their
                // containing block.
                queue.extend(rest.into_iter().map(|r| (r, at)));
            }
            children = insert_in_order(children, laid);
        } else {
            remaining = hoisted.into_iter().map(|(hh, _)| hh).collect();
        }
        let (ox, oy) = self.used_overflow(b);
        let clip = style::clips(ox, oy);
        let scroll_id = if style::is_scroll_container(ox, oy) {
            b.node.map(|n| u64::from(n.to_u32()))
        } else {
            None
        };
        let scrollable_overflow = overflow_of(w, h, &g.border, &children, clip);
        let kind = match &b.as_replaced {
            Some(r) => BoxFragmentKind::Replaced(r.clone()),
            None if b.outer == Outer::Inline => BoxFragmentKind::AtomicInline,
            None => BoxFragmentKind::Block,
        };
        // An inline-block's baseline is its last line box's, unless it has
        // none or is a scroll container (CSS 2.1 §10.8.1). "For legacy
        // reasons", a block container that is a block-axis scroll container
        // has a last baseline at its block-end margin edge, also for the
        // boxes containing it (CSS Align 3 §9.1; inline/text agent,
        // Milestone 3: was none). `overflow: clip` does not make a scroll
        // container (CSS Overflow 3 §3.1), so it keeps its content
        // baselines: inputs and buttons, which the UA sheet clips, line up
        // with the text around them.
        let last = if oy.is_scrollable() {
            Some(h + g.margin.bottom)
        } else {
            last_baseline
        };
        let frag = BoxFragment {
            node: b.node,
            pseudo: b.pseudo,
            style: b.style.clone(),
            kind,
            border_box: Rect::new(0.0, 0.0, w, h),
            border: g.border,
            padding: g.padding,
            margin: g.margin,
            children,
            scrollable_overflow,
            baseline: first_baseline,
            scroll_id,
        };
        (frag, remaining, last)
    }

    /// Is positioned box `abs` a child of an anonymous block child of
    /// `parent` with no positioned, floating or atomic box before it? Then
    /// it precedes everything that paints in that block's subtree, and goes
    /// before it in tree order (anonymous boxes are transparent to tree
    /// order: WPT csswg-issues anonymous-boxes-001).
    fn leads_anonymous_block(&self, abs: BoxId, parent: BoxId) -> bool {
        let Some(anon) = self.b(abs).parent else {
            return false;
        };
        let a = self.b(anon);
        if a.node.is_some() || a.pseudo.is_some() || a.parent != Some(parent) {
            return false;
        }
        for &c in &a.children {
            if c == abs {
                return true;
            }
            let cb = self.b(c);
            let plain_text = matches!(cb.kind, BoxKind::Text { .. });
            if !plain_text {
                return false;
            }
        }
        false
    }

    /// Positioned boxes hoisted out of the inline formatting context of
    /// block container `container` (`hoisted` and `lines` in its border-box
    /// coordinates). Their static positions move with the relatively
    /// positioned inline boxes around them, and the nearest positioned
    /// inline ancestor is the containing block of an absolutely positioned
    /// box (CSS 2.1 §10.1 item 4, CSS Position 3 §2.1): it is laid out
    /// against the rectangle from the start-most padding edges of that
    /// inline's first fragment to the end-most padding edges of its last,
    /// and becomes a child of the first fragment. Returns the boxes whose
    /// containing block is further up.
    fn place_in_inline_cbs(
        &mut self,
        container: BoxId,
        content_width: f32,
        lines: &mut [LineFragment],
        hoisted: Vec<Hoisted>,
    ) -> Vec<Hoisted> {
        let mut rest = Vec::with_capacity(hoisted.len());
        for hh in hoisted {
            // Walk the box-tree ancestors inside this container.
            let mut shift = Point::ZERO;
            let mut cb_inline: Option<BoxId> = None;
            let mut p = self.b(hh.id).parent;
            let mut guard = 0usize;
            while let Some(pid) = p {
                if pid == container || guard > MAX_LAYOUT_DEPTH {
                    break;
                }
                guard += 1;
                let pb = self.b(pid);
                if matches!(pb.kind, BoxKind::Inline { .. }) {
                    let r = relative_offset(
                        &pb.style,
                        Cb {
                            width: content_width,
                            height: None,
                        },
                    );
                    shift = shift.translate(r.x, r.y);
                    // `transform` does not apply to non-atomic inline boxes,
                    // so they never contain fixed boxes.
                    if cb_inline.is_none() && !hh.fixed && pb.style.position() != Position::Static {
                        cb_inline = Some(pid);
                    }
                }
                p = pb.parent;
            }
            // (Inline layout reports the static position of a block-level
            // hypothetical box at the container's start edge, its right
            // edge in a right-to-left container: `inline::layout`,
            // crate::positioned::static_end_edge.)
            let hh = hh.shifted(shift.x, shift.y);
            let Some(ib) = cb_inline else {
                rest.push(hh);
                continue;
            };
            let ibox = self.b(ib);
            let rtl = ibox.style.inherited.direction == Direction::Rtl;
            let pieces = inline_pieces(lines, ibox.node, ibox.pseudo);
            let (Some(first), Some(last)) = (
                pick_piece(&pieces, true, rtl),
                pick_piece(&pieces, false, rtl),
            ) else {
                // The inline has no fragment here (e.g. it is empty and
                // was dropped): fall back to the next containing block.
                rest.push(hh);
                continue;
            };
            let (p1, p2) = (first.pad, last.pad);
            let (top, bottom) = (p1.min_y(), p2.max_y().max(p1.min_y()));
            let (x0, x1) = if rtl {
                (p2.min_x(), p1.max_x())
            } else {
                (p1.min_x(), p2.max_x())
            };
            let (left, right) = (x0.min(x1), x0.max(x1));
            let o = first.origin;
            let cb_rect = Rect::new(left - o.x, top - o.y, right - left, bottom - top);
            let (f, more) =
                self.layout_abspos_in(hh.id, cb_rect, hh.static_pos.translate(-o.x, -o.y), rtl);
            rest.extend(more.into_iter().map(|m| m.shifted(o.x, o.y)));
            if let Some(line) = lines.get_mut(first.line) {
                attach_to_inline(&mut line.children, &first.path, Fragment::Box(f), 0);
            }
        }
        rest
    }

    // ------------------------------------------------------------------
    // Intrinsic sizes (CSS Sizing 3 §5)
    // ------------------------------------------------------------------

    /// Border-box min-content and max-content widths of `id`, cached.
    pub(crate) fn intrinsic(&mut self, id: BoxId) -> IntrinsicSizes {
        let c = self.cache(id);
        if let (Some(i), pass) = (c.intrinsic, c.intrinsic_pass)
            && self.pass_is_current(pass)
        {
            return i;
        }
        if self.depth > MAX_LAYOUT_DEPTH {
            return IntrinsicSizes::default();
        }
        self.depth += 1;
        let (i, pass) = self.track_height_dependence(|l| l.compute_intrinsic(id));
        self.depth -= 1;
        let i = IntrinsicSizes {
            min: non_neg(i.min),
            max: non_neg(i.max.max(i.min)),
        };
        let c = self.cache(id);
        c.intrinsic = Some(i);
        c.intrinsic_pass = pass;
        i
    }

    /// Content min-/max-content sizes of a block container: its inline
    /// formatting context, or the largest contribution of its block-level
    /// children (floats in a row add up at max-content).
    pub(crate) fn block_intrinsic_content(&mut self, id: BoxId) -> IntrinsicSizes {
        let b = self.b(id);
        if let BoxKind::Block {
            inline_content: true,
        } = b.kind
        {
            return inline::intrinsic(self, id);
        }
        let children = b.children.clone();
        let mut acc = IntrinsicSizes::default();
        let mut float_row = 0.0f32;
        for c in children {
            let outer = self.b(c).outer;
            if matches!(outer, Outer::Abspos | Outer::OutsideMarker) {
                continue;
            }
            let ci = self.contribution(c);
            acc.min = acc.min.max(ci.min);
            if outer == Outer::Float {
                // Adjacent floats sit side by side at max-content.
                float_row += ci.max;
                acc.max = acc.max.max(float_row);
            } else {
                float_row = 0.0;
                acc.max = acc.max.max(ci.max);
            }
        }
        acc
    }

    fn compute_intrinsic(&mut self, id: BoxId) -> IntrinsicSizes {
        let b = self.b(id);
        let st = &b.style;
        let bd = border(st);
        // Percentages of an indefinite basis behave as 0 here.
        let pd = padding(st, 0.0);
        let pbh = pb_h(&pd, &bd);
        // Table cells report their content's sizes: the table applies their
        // `width`/`min-width`/`max-width` (CSS Tables 3 §3.8.2).
        let cell = is_table_cell(st);
        let fixed = match &st.box_.width {
            Size::Length(l) if !l.has_percentage() && !cell => {
                Some(to_content(st, l.resolve(0.0), pbh))
            }
            _ => None,
        };
        let content = match &b.kind {
            BoxKind::Replaced(r) => {
                return crate::replaced::intrinsic_width(self, id, r);
            }
            BoxKind::Table => {
                return crate::table::intrinsic(self, id);
            }
            _ if fixed.is_some() => IntrinsicSizes::default(),
            // Flex and grid containers size their content with their own
            // algorithms (CSS Flexbox 1 §9.9.1, CSS Grid 2 §12).
            BoxKind::Block { .. } if inner_display(st) == Some(DisplayInside::Flex) => {
                match crate::flex::intrinsic_content(self, id) {
                    Some(c) => c,
                    None => self.block_intrinsic_content(id),
                }
            }
            BoxKind::Block { .. } if inner_display(st) == Some(DisplayInside::Grid) => {
                match crate::grid::intrinsic_content(self, id) {
                    Some(c) => c,
                    None => self.block_intrinsic_content(id),
                }
            }
            BoxKind::Block { .. } => self.block_intrinsic_content(id),
            _ => IntrinsicSizes::default(),
        };
        let (mut min, mut max) = match fixed {
            Some(w) => (w, w),
            None => (content.min, content.max),
        };
        let min_w = match &st.box_.min_width {
            Size::Length(l) if !l.has_percentage() && !cell => to_content(st, l.resolve(0.0), pbh),
            // CSS Sizing 3 §3.1: intrinsic keywords as minimums (the
            // content sizes are known when the width is not fixed).
            Size::MinContent if fixed.is_none() && !cell => content.min,
            Size::MaxContent if fixed.is_none() && !cell => content.max,
            _ => 0.0,
        };
        let max_w = match &st.box_.max_width {
            ferrite_css::values::MaxSize::Length(l) if !l.has_percentage() && !cell => {
                Some(to_content(st, l.resolve(0.0), pbh))
            }
            _ => None,
        };
        min = clamp_min_max(min, min_w, max_w);
        max = clamp_min_max(max, min_w, max_w);
        IntrinsicSizes {
            min: min + pbh,
            max: max + pbh,
        }
    }

    /// Outer (margin-box) intrinsic contribution of a child.
    pub(crate) fn contribution(&mut self, id: BoxId) -> IntrinsicSizes {
        let i = self.intrinsic(id);
        let st = &self.b(id).style;
        let m = margins(st, 0.0);
        let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
        IntrinsicSizes {
            min: non_neg(i.min + mh),
            max: non_neg(i.max + mh),
        }
    }
}

static FALLBACK_BOX: std::sync::LazyLock<LayoutBox> = std::sync::LazyLock::new(|| LayoutBox {
    node: None,
    pseudo: None,
    style: Arc::new(ComputedStyle::initial()),
    kind: BoxKind::Block {
        inline_content: true,
    },
    outer: Outer::Block,
    children: Vec::new(),
    parent: None,
    marker: None,
    as_replaced: None,
    live: false,
    enclosing_inlines: Box::default(),
});

/// Resolve the horizontal margins of a block-level box of border-box width
/// `w` in a containing block of width `avail` (CSS 2.1 §10.3.3): auto
/// margins take the free space (centering when both are auto; treated as
/// zero when the box is over-wide), and an over-constrained end margin
/// gives way.
///
/// `parent_align` is the containing block's `text-align`: with HTML's
/// legacy values (`-webkit-center` / `-webkit-left` / `-webkit-right`, set
/// by `<center>`, `align=center` and friends) a box whose margins are both
/// non-auto is aligned within the free space with its margins kept (HTML
/// §15.3.3 "align descendants"), as WebKit, Blink and Gecko do for every
/// block-level box (tables and replaced elements included).
pub(crate) fn resolve_auto_margins(
    ml: Option<f32>,
    mr: Option<f32>,
    avail: f32,
    w: f32,
    direction: Direction,
    parent_align: Option<TextAlign>,
) -> (f32, f32) {
    let rtl = direction == Direction::Rtl;
    let fixed = ml.unwrap_or(0.0) + mr.unwrap_or(0.0);
    let (mut ml, mut mr) = if w + fixed > avail {
        // Over-wide: auto margins are treated as zero.
        (Some(ml.unwrap_or(0.0)), Some(mr.unwrap_or(0.0)))
    } else {
        (ml, mr)
    };
    if let (Some(l), Some(r), Some(align)) = (ml, mr, parent_align) {
        let free = avail - w - l - r;
        if free > 0.0 {
            match align {
                TextAlign::WebkitCenter => {
                    ml = Some(l + free / 2.0);
                    mr = Some(r + free / 2.0);
                }
                TextAlign::WebkitRight if !rtl => ml = Some(l + free),
                TextAlign::WebkitLeft if rtl => mr = Some(r + free),
                _ => {}
            }
        }
    }
    match (ml, mr) {
        (None, None) => ((avail - w) / 2.0, (avail - w) / 2.0),
        (None, Some(r)) => (avail - w - r, r),
        (Some(l), None) => (l, avail - w - l),
        // Over-constrained: the end margin gives way.
        (Some(l), Some(r)) => {
            if rtl {
                (avail - w - r, r)
            } else {
                (l, avail - w - l)
            }
        }
    }
}

/// `display: table-cell` (sized by the table, crate::table).
pub(crate) fn is_table_cell(style: &ComputedStyle) -> bool {
    style.display() == Display::Internal(ferrite_css::values::DisplayInternal::TableCell)
}

/// Relative positioning offset (CSS 2.1 §9.4.3, CSS Position 3 §3.4),
/// with the box's own `direction` standing in for its containing block's.
pub(crate) fn relative_offset(style: &ComputedStyle, cb: Cb) -> Point {
    relative_offset_in(style, cb, style.inherited.direction)
}

/// Relative positioning offset (CSS 2.1 §9.4.3): when `left` and `right`
/// are both set, the containing block's direction `cb_dir` picks the one
/// that wins.
pub(crate) fn relative_offset_in(style: &ComputedStyle, cb: Cb, cb_dir: Direction) -> Point {
    if style.position() != Position::Relative {
        return Point::ZERO;
    }
    let left = style::inset(style, 3, cb.width);
    let right = style::inset(style, 1, cb.width);
    let top = match style.box_.inset.first() {
        Some(ferrite_css::values::LengthPercentageOrAuto::Length(l)) => lp_opt(l, cb.height),
        _ => None,
    };
    let bottom = match style.box_.inset.get(2) {
        Some(ferrite_css::values::LengthPercentageOrAuto::Length(l)) => lp_opt(l, cb.height),
        _ => None,
    };
    let rtl = cb_dir == Direction::Rtl;
    let dx = match (left, right) {
        (Some(l), Some(r)) => {
            if rtl {
                -r
            } else {
                l
            }
        }
        (Some(l), None) => l,
        (None, Some(r)) => -r,
        (None, None) => 0.0,
    };
    let dy = match (top, bottom) {
        (Some(t), _) => t,
        (None, Some(b)) => -b,
        (None, None) => 0.0,
    };
    Point::new(clamp_len(dx), clamp_len(dy))
}

/// Content-box top relative to the border-box top.
fn content_top_of(g: &Geometry) -> f32 {
    g.border.top + g.padding.top
}

/// `children` with each fragment of `extra` inserted before the child at
/// its index (in order; indices past the end append).
fn insert_in_order(children: Vec<Fragment>, mut extra: Vec<(Fragment, usize)>) -> Vec<Fragment> {
    if extra.is_empty() {
        return children;
    }
    // Stable: equal indices keep their order.
    extra.sort_by_key(|e| e.1);
    let mut out = Vec::with_capacity(children.len() + extra.len());
    let mut extra = extra.into_iter().peekable();
    for (i, c) in children.into_iter().enumerate() {
        while let Some((f, _)) = extra.next_if(|e| e.1 <= i) {
            out.push(f);
        }
        out.push(c);
    }
    out.extend(extra.map(|e| e.0));
    out
}

/// One fragment of an inline box inside a block container's line boxes.
struct InlinePiece {
    line: usize,
    /// Child indices from the line down to the piece.
    path: Vec<usize>,
    /// Border-box origin in the block container's coordinates.
    origin: Point,
    /// Padding box in the block container's coordinates.
    pad: Rect,
}

/// Nesting bound for walks through inline box fragments.
const MAX_INLINE_NESTING: usize = 256;

/// The fragments of the inline box generated by (`node`, `pseudo`) in
/// `lines`, in line order and visual order within each line.
fn inline_pieces(
    lines: &[LineFragment],
    node: Option<NodeId>,
    pseudo: Option<ferrite_css::PseudoElement>,
) -> Vec<InlinePiece> {
    fn walk(
        children: &[Fragment],
        origin: Point,
        line: usize,
        path: &mut Vec<usize>,
        key: (Option<NodeId>, Option<ferrite_css::PseudoElement>),
        out: &mut Vec<InlinePiece>,
    ) {
        if path.len() > MAX_INLINE_NESTING {
            return;
        }
        for (i, c) in children.iter().enumerate() {
            let Fragment::Box(b) = c else { continue };
            if !matches!(b.kind, BoxFragmentKind::Inline { .. }) {
                continue;
            }
            let o = origin.translate(b.border_box.origin.x, b.border_box.origin.y);
            path.push(i);
            if b.node == key.0 && b.pseudo == key.1 {
                let pad = b.padding_box();
                out.push(InlinePiece {
                    line,
                    path: path.clone(),
                    origin: o,
                    pad: pad.translate(o.x, o.y),
                });
            } else {
                walk(&b.children, o, line, path, key, out);
            }
            path.pop();
        }
    }
    let mut out = Vec::new();
    if node.is_none() {
        return out;
    }
    let mut path = Vec::new();
    for (li, l) in lines.iter().enumerate() {
        walk(
            &l.children,
            l.rect.origin,
            li,
            &mut path,
            (node, pseudo),
            &mut out,
        );
    }
    out
}

/// The first (start-most fragment on the first line) or last (end-most on
/// the last line) piece of an inline box (CSS Position 3 §2.1).
fn pick_piece(pieces: &[InlinePiece], first: bool, rtl: bool) -> Option<&InlinePiece> {
    let line = if first {
        pieces.iter().map(|p| p.line).min()?
    } else {
        pieces.iter().map(|p| p.line).max()?
    };
    let on_line = pieces.iter().filter(|p| p.line == line);
    // Start-most is leftmost in ltr; end-most is rightmost.
    let leftmost = first != rtl;
    if leftmost {
        on_line.min_by(|a, b| a.pad.min_x().total_cmp(&b.pad.min_x()))
    } else {
        on_line.max_by(|a, b| a.pad.max_x().total_cmp(&b.pad.max_x()))
    }
}

/// Append `frag` to the children of the inline box fragment at `path`,
/// updating the scrollable overflow of the boxes along the way.
fn attach_to_inline(children: &mut [Fragment], path: &[usize], frag: Fragment, depth: usize) {
    let Some((&i, rest)) = path.split_first() else {
        return;
    };
    if depth > MAX_INLINE_NESTING {
        return;
    }
    let Some(Fragment::Box(b)) = children.get_mut(i) else {
        return;
    };
    let bm = Arc::make_mut(b);
    if rest.is_empty() {
        bm.children.push(frag);
    } else {
        attach_to_inline(&mut bm.children, rest, frag, depth + 1);
    }
    bm.scrollable_overflow = overflow_of(
        bm.border_box.width(),
        bm.border_box.height(),
        &bm.border,
        &bm.children,
        false,
    );
}

/// The fragment at `origin` (reusing the `Arc` when it is already there).
pub(crate) fn positioned(frag: &Arc<BoxFragment>, origin: Point) -> Arc<BoxFragment> {
    positioned_with_margin(frag, origin, frag.margin)
}

/// [`positioned`], also storing the used `margin`: boxes laid out with an
/// exact size have their `auto` margins resolved by their parent, after
/// the fragment is built.
pub(crate) fn positioned_with_margin(
    frag: &Arc<BoxFragment>,
    origin: Point,
    margin: SideOffsets,
) -> Arc<BoxFragment> {
    if frag.border_box.origin == origin && frag.margin == margin {
        return frag.clone();
    }
    let mut f = (**frag).clone();
    f.border_box.origin = Point::new(clamp_len(origin.x), clamp_len(origin.y));
    f.margin = margin;
    Arc::new(f)
}

/// Scrollable overflow rectangle (CSS Overflow 3 §2.2) relative to the
/// border-box origin: the padding box plus the border boxes and (unless
/// clipped) the overflow of the children; line boxes and text included.
pub(crate) fn overflow_of(
    w: f32,
    h: f32,
    border: &SideOffsets,
    children: &[Fragment],
    clip: bool,
) -> Rect {
    let pad = Rect::new(
        border.left,
        border.top,
        non_neg(w - border.left - border.right),
        non_neg(h - border.top - border.bottom),
    );
    let mut r = pad;
    // Box fragments contribute their own precomputed overflow, so only line
    // boxes are looked into (their children are boxes and text runs).
    let add = |r: Rect, f: &Fragment, dx: f32, dy: f32| match f {
        Fragment::Box(b) => {
            let bb = b.border_box.translate(dx, dy);
            let r = union_nonempty(r, bb);
            let child_clip = !matches!(
                (b.style.box_.overflow_x, b.style.box_.overflow_y),
                (
                    ferrite_css::values::Overflow::Visible,
                    ferrite_css::values::Overflow::Visible
                )
            ) && b.scroll_id.is_some();
            if child_clip {
                r
            } else {
                union_nonempty(r, b.scrollable_overflow.translate(bb.min_x(), bb.min_y()))
            }
        }
        Fragment::Text(t) => union_nonempty(r, t.rect.translate(dx, dy)),
        // Lines never contain lines.
        Fragment::Line(_) => r,
    };
    for f in children {
        match f {
            Fragment::Line(l) => {
                let o = l.rect.origin;
                for c in &l.children {
                    r = add(r, c, o.x, o.y);
                }
            }
            f => r = add(r, f, 0.0, 0.0),
        }
    }
    if clip {
        // Scrollable overflow of a scroll container is clipped at the start
        // edges of its padding box.
        let min_x = r.min_x().max(pad.min_x());
        let min_y = r.min_y().max(pad.min_y());
        r = Rect::from_points(
            Point::new(min_x, min_y),
            Point::new(r.max_x().max(min_x), r.max_y().max(min_y)),
        );
    }
    if r.is_finite() { r } else { pad }
}

fn union_nonempty(a: Rect, b: Rect) -> Rect {
    if !b.is_finite() {
        return a;
    }
    // Zero-area boxes still extend overflow (e.g. a 0-width tall box).
    let min_x = a.min_x().min(b.min_x());
    let min_y = a.min_y().min(b.min_y());
    let max_x = a.max_x().max(b.max_x());
    let max_y = a.max_y().max(b.max_y());
    if b.width() <= 0.0 && b.height() <= 0.0 {
        return a;
    }
    Rect::from_points(Point::new(min_x, min_y), Point::new(max_x, max_y))
}
