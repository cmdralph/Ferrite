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
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{FontId, FontMetrics, Point, Rect, SideOffsets};

use crate::box_tree::{BoxId, BoxKind, BoxTree, LayoutBox, Outer};
use crate::float::{FloatContext, FloatSide};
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
}

impl Seq {
    pub(crate) fn new(cursor: f32) -> Self {
        Self {
            floats: FloatContext::new(),
            cursor,
            pending: CollapsedMargin::default(),
            watchers: Vec::new(),
        }
    }

    /// Resolve the pending margins into the cursor. Returns the new cursor.
    pub(crate) fn resolve(&mut self) -> f32 {
        self.cursor = clamp_len(self.cursor + self.pending.solve());
        self.pending = CollapsedMargin::default();
        let y = self.cursor;
        self.notify(y);
        y
    }

    /// Hypothetical position after the pending margins.
    pub(crate) fn position(&self) -> f32 {
        self.cursor + self.pending.solve()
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

    fn pop_watcher(&mut self, idx: usize) -> Option<f32> {
        let v = self.watchers.get(idx).copied().flatten();
        self.watchers.truncate(idx);
        v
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
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InFlowKey {
    cb_w: u32,
    cb_h: u64,
    pending: (u32, u32),
    /// Active floats relative to the entry position (see
    /// `FloatContext::signature`).
    floats: Vec<(bool, [u32; 4])>,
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
    pub ifc: Option<Arc<PreparedIfc>>,
    /// A table cell's placed fragment (crate::table), reused while its
    /// layout and placement are unchanged.
    pub table_cell: Option<Box<crate::table::PlacedCell>>,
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
}

/// Recursion cap for layout (box depth is already capped by the builder;
/// this protects against pathological anonymous nesting).
const MAX_LAYOUT_DEPTH: usize = 1100;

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
        }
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

    /// The containing block's `direction`, which decides the margin that
    /// gives way when the horizontal geometry is over-constrained (CSS 2.1
    /// §10.3.3). (Inline/text agent, Milestone 3: was the box's own.)
    /// (Items of flex and grid containers, which are laid out as blocks
    /// until those layouts land, keep their own direction: their margins
    /// are not resolved by §10.3.3 at all.)
    fn cb_direction(&self, id: BoxId) -> Direction {
        let b = self.b(id);
        match b.parent.map(|p| &self.b(p).style) {
            Some(ps) if !is_flex_or_grid(ps) => ps.inherited.direction,
            _ => b.style.inherited.direction,
        }
    }

    /// Horizontal geometry (CSS 2.1 §10.3) and specified vertical sizes.
    pub(crate) fn geometry(&mut self, id: BoxId, cb: Cb, mode: WidthMode) -> Geometry {
        let parent_align = self.parent_align(id);
        let cb_direction = self.cb_direction(id);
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
                    let (l, r) =
                        resolve_auto_margins(ml, mr, a, w + pbh, cb_direction, parent_align);
                    ml = Some(l);
                    mr = Some(r);
                }
                w
            }
        };
        let height = self.height_value(st, &st.box_.height, cb.height, pbv);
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
        let out = self.layout_independent(root, icb, WidthMode::Fill(icb.width), None);
        let origin = Point::new(out.margin.left + out.rel.x, out.margin.top + out.rel.y);
        // Remaining hoisted boxes: fixed ones, and absolute ones without a
        // positioned ancestor, use the initial containing block.
        let mut frag = (*out.frag).clone();
        frag.border_box.origin = origin;
        if !out.hoisted.is_empty() {
            let cb_rect = Rect::new(-origin.x, -origin.y, icb.width, icb.height.unwrap_or(0.0));
            for h in &out.hoisted {
                let f = self.layout_abspos(h.id, cb_rect, h.static_pos);
                frag.children.push(Fragment::Box(f));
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
        let k = IndepKey {
            cb_w: key(cb.width),
            cb_h: key_opt(cb.height),
            mode: mode.key(),
            forced_h: key_opt(forced_height),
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
                _ => self.layout_block_root(id, cb, mode, forced_height),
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
        let floats = std::mem::take(&mut seq.floats.fragments);
        let b = self.b(id);
        let rel = relative_offset(&b.style, cb);
        let (frag, hoisted, last_baseline) = self.finish(id, &g, h, Point::ZERO, kids, floats);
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
                    let min_y = seq.position();
                    let hoisted =
                        self.layout_float(c, child_cb, content_x, content_width, min_y, seq);
                    kids.hoisted.extend(hoisted);
                }
                Outer::Abspos => {
                    kids.hoisted.push(Hoisted {
                        id: c,
                        static_pos: Point::new(content_x, seq.position()),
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
                    // (The block-end margin edge baseline of a clipping
                    // child, CSS Align 3 §9.1, is for block containers;
                    // flex and grid containers, laid out as blocks until
                    // those layouts land, take item baselines by their
                    // own rules.)
                    if let Some(bl) = p.last_baseline
                        && !(is_flex_or_grid(&b.style)
                            && style::clips(
                                p.frag.style.box_.overflow_x,
                                p.frag.style.box_.overflow_y,
                            ))
                    {
                        kids.last_baseline = Some(p.origin.y + bl);
                    }
                    kids.placed.push(p);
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
        let origin = Point::new(x + m.left, y + m.top);
        let frag = positioned(&out.frag, origin.translate(out.rel.x, out.rel.y));
        seq.floats.fragments.push(Fragment::Box(frag));
        out.hoisted
            .iter()
            .map(|hh| hh.shifted(origin.x, origin.y))
            .collect()
    }

    /// Clearance for an in-flow box (CSS 2.1 §9.5.2). Returns the clearance
    /// amount if any.
    fn clearance(&self, style: &ComputedStyle, mt: f32, seq: &Seq) -> Option<f32> {
        let cy = seq
            .floats
            .clear_position(style.box_.clear, style.inherited.direction)?;
        let hypothetical = seq.cursor + seq.pending.adjoin(CollapsedMargin::new(mt)).solve();
        if hypothetical >= cy {
            return None;
        }
        let without = seq.cursor + seq.pending.solve() + mt;
        Some((cy - without).max(hypothetical - without))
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
        let clearance = self.clearance(&st, mt, seq);
        let y0 = match clearance {
            Some(c) => {
                let y = seq.resolve();
                seq.cursor = y + c + mt;
                seq.cursor
            }
            None => {
                seq.pending = seq.pending.adjoin(CollapsedMargin::new(mt));
                seq.position()
            }
        };
        let cb_left = content_x;
        let cb_right = content_x + cb.width;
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
            let ml = m[3].unwrap_or(0.0);
            let mr = m[1].unwrap_or(0.0);
            let parent_align = self.parent_align(id);
            let cb_direction = self.cb_direction(id);
            let mut y = y0;
            let mut probe_h = 0.0;
            let mut guard = seq.floats.count() + 2;
            loop {
                let (l, r) = seq
                    .floats
                    .available_inline_space(y, probe_h, cb_left, cb_right);
                let left = (cb_left + ml).max(l);
                let right = (cb_right - mr).min(r);
                let out = self.layout_independent(
                    id,
                    cb,
                    WidthMode::Stretch(non_neg(right - left)),
                    None,
                );
                let w = out.frag.border_box.width();
                let h = out.frag.border_box.height();
                // Auto margins (and legacy alignment) share out the space
                // left beside the floats, as in Blink and Gecko; `left` and
                // `right` already include the non-auto margins.
                let (dx, _) = resolve_auto_margins(
                    m[3].map(|_| 0.0),
                    m[1].map(|_| 0.0),
                    non_neg(right - left),
                    w,
                    cb_direction,
                    parent_align,
                );
                let x = left + dx.max(0.0);
                let (l2, r2) = seq.floats.available_inline_space(y, h, cb_left, cb_right);
                let fits = l2 <= x + 0.01 && r2 + 0.01 >= x + w;
                guard = guard.saturating_sub(1);
                if fits || guard == 0 {
                    break (out, x, y);
                }
                match seq.floats.next_bottom(y, h.max(1.0)) {
                    Some(nb) if nb > y => {
                        y = nb;
                        probe_h = h;
                    }
                    _ => break (out, x, y),
                }
            }
        };
        let t0 = if clearance.is_some() {
            seq.cursor
        } else {
            seq.resolve()
        };
        let top = t0.max(y);
        let h = out.frag.border_box.height();
        seq.cursor = top + h;
        seq.pending = CollapsedMargin::new(mb);
        Placed {
            frag: out.frag.clone(),
            origin: Point::new(x, top),
            rel: out.rel,
            last_baseline: out.last_baseline,
            hoisted: out.hoisted,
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
        };
        if let Some(entry) = &self.cache(id).in_flow
            && let (ck, c) = &**entry
            && *ck == ik
        {
            let c = c.clone();
            self.stats.boxes_reused += 1;
            let c0 = seq.cursor;
            if let Some(r) = c.first_res_off {
                seq.notify(c0 + r);
            }
            seq.cursor = c0 + c.cursor_end_off;
            seq.pending = c.pending_end;
            return Placed {
                origin: Point::new(content_x + c.margin_left, c0 + c.border_top_off),
                frag: c.frag,
                rel: c.rel,
                last_baseline: c.last_baseline,
                hoisted: c.hoisted,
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
        let watcher = seq.push_watcher();
        let clearance = self.clearance(&st, mt, seq);
        let collapse_top = clearance.is_none() && g.border.top == 0.0 && g.padding.top == 0.0;
        let mut border_top: Option<f32> = None;
        if let Some(c) = clearance {
            let y = seq.resolve();
            border_top = Some(y + c + mt);
        } else {
            seq.pending = seq.pending.adjoin(CollapsedMargin::new(mt));
            if !collapse_top {
                border_top = Some(seq.resolve());
            }
        }
        if let Some(t) = border_top {
            seq.cursor = t + g.border.top + g.padding.top;
        }
        let spec_h = g
            .height
            .map(|h| clamp_min_max(h, g.min_height, g.max_height));
        let child_cb = Cb {
            width: g.content_width,
            height: spec_h,
        };
        let content_x_in = bfc_x + g.border.left + g.padding.left;
        let kids = self.layout_block_children(id, content_x_in, g.content_width, child_cb, seq);
        let first_res = seq.pop_watcher(watcher);
        let resolved_top = border_top.or(if collapse_top { first_res } else { None });
        let pbv = pb_v(&g.padding, &g.border);
        let collapse_bottom =
            g.height.is_none() && g.border.bottom == 0.0 && g.padding.bottom == 0.0;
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
                    seq.pending = seq.pending.adjoin(CollapsedMargin::new(mb));
                    (t, 0.0)
                } else {
                    let t = seq.resolve();
                    seq.cursor = t + used + pbv;
                    seq.pending = CollapsedMargin::new(mb);
                    (t, used)
                }
            }
        };
        let rel = relative_offset(&st, cb);
        let (frag, hoisted, last_baseline) =
            self.finish(id, &g, used_h, Point::new(bfc_x, top), kids, Vec::new());
        let frag = Arc::new(frag);
        self.depth -= 1;
        if seq.floats.count() == floats_before {
            let cached = InFlowCached {
                frag: frag.clone(),
                hoisted: hoisted.clone(),
                rel,
                margin_left: g.margin.left,
                border_top_off: top - c0,
                cursor_end_off: seq.cursor - c0,
                pending_end: seq.pending,
                first_res_off: first_res.map(|r| r - c0),
                last_baseline,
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
        }
    }

    /// Build the fragment of a block container from its laid-out children.
    /// `origin` is the border-box origin in the coordinates `kids` use.
    /// Returns the fragment, the hoisted boxes it does not contain
    /// (relative to its border box) and its last baseline.
    pub(crate) fn finish(
        &mut self,
        id: BoxId,
        g: &Geometry,
        content_h: f32,
        origin: Point,
        kids: Children,
        floats: Vec<Fragment>,
    ) -> (BoxFragment, Vec<Hoisted>, Option<f32>) {
        let b = self.b(id);
        let w = g.content_width + pb_h(&g.padding, &g.border);
        let h = non_neg(content_h) + pb_v(&g.padding, &g.border);
        let mut children: Vec<Fragment> =
            Vec::with_capacity(kids.placed.len() + kids.lines.len() + floats.len());
        let mut hoisted: Vec<Hoisted> = Vec::new();
        let content_left = g.border.left + g.padding.left;
        let content_top = g.border.top + g.padding.top;
        for p in kids.placed {
            let o = Point::new(
                p.origin.x - origin.x + p.rel.x,
                p.origin.y - origin.y + p.rel.y,
            );
            hoisted.extend(p.hoisted.iter().map(|hh| hh.shifted(o.x, o.y)));
            children.push(Fragment::Box(positioned(&p.frag, o)));
        }
        let first_baseline = kids.first_baseline.map(|v| v - origin.y);
        let last_baseline = kids.last_baseline.map(|v| v - origin.y);
        if let Some(t) = kids.ifc_top {
            let dy = t - origin.y;
            for mut l in kids.lines {
                l.rect.origin.x += content_left;
                l.rect.origin.y += dy;
                children.push(Fragment::Line(Arc::new(l)));
            }
        }
        for hh in kids.hoisted {
            hoisted.push(hh.shifted(-origin.x, -origin.y));
        }
        children.extend(floats);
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
        // (CSS 2.1 §10.1: the padding box of the nearest positioned ancestor).
        let positioned_cb =
            b.style.position() != Position::Static || !b.style.box_.transform.is_empty();
        if b.style.position() == Position::Sticky {
            compat::report(
                CompatArea::Layout,
                "position: sticky (laid out as relative)",
                "sticky boxes keep their in-flow position",
            );
        }
        let mut remaining = Vec::new();
        if positioned_cb && !hoisted.is_empty() {
            let pad = Rect::new(
                g.border.left,
                g.border.top,
                non_neg(w - g.border.left - g.border.right),
                non_neg(h - g.border.top - g.border.bottom),
            );
            for hh in hoisted {
                if hh.fixed && b.style.box_.transform.is_empty() {
                    remaining.push(hh);
                } else {
                    let f = self.layout_abspos(hh.id, pad, hh.static_pos);
                    children.push(Fragment::Box(f));
                }
            }
        } else {
            remaining = hoisted;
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
        // none or clips its overflow (CSS 2.1 §10.8.1). A block container
        // that clips has a last baseline at its block-end margin edge, also
        // for the boxes containing it (CSS Align 3 §9.1, legacy scroll
        // container rule; inline/text agent, Milestone 3: was none).
        let last = if clip {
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

    // ------------------------------------------------------------------
    // Intrinsic sizes (CSS Sizing 3 §5)
    // ------------------------------------------------------------------

    /// Border-box min-content and max-content widths of `id`, cached.
    pub(crate) fn intrinsic(&mut self, id: BoxId) -> IntrinsicSizes {
        if let Some(i) = self.cache(id).intrinsic {
            return i;
        }
        if self.depth > MAX_LAYOUT_DEPTH {
            return IntrinsicSizes::default();
        }
        self.depth += 1;
        let i = self.compute_intrinsic(id);
        self.depth -= 1;
        let i = IntrinsicSizes {
            min: non_neg(i.min),
            max: non_neg(i.max.max(i.min)),
        };
        self.cache(id).intrinsic = Some(i);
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
});

/// A flex or grid container (`display: [inline-]flex | [inline-]grid`).
fn is_flex_or_grid(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Normal {
            inside: DisplayInside::Flex | DisplayInside::Grid,
            ..
        }
    )
}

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

/// Relative positioning offset (CSS 2.1 §9.4.3, CSS Position 3 §3.4).
pub(crate) fn relative_offset(style: &ComputedStyle, cb: Cb) -> Point {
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
    let rtl = style.inherited.direction == Direction::Rtl;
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

/// The fragment at `origin` (reusing the `Arc` when it is already there).
pub(crate) fn positioned(frag: &Arc<BoxFragment>, origin: Point) -> Arc<BoxFragment> {
    if frag.border_box.origin == origin {
        return frag.clone();
    }
    let mut f = (**frag).clone();
    f.border_box.origin = Point::new(clamp_len(origin.x), clamp_len(origin.y));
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
