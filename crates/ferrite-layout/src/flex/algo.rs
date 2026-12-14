//! The flex layout algorithm (CSS Flexbox 1 §9) and the container
//! fragment.
//!
//! Steps, by section of the specification:
//!
//! 1. §9.1: items in order-modified document order (§5.4), absolutely
//!    positioned children set aside (§4.1).
//! 2. §9.2: available space, flex base sizes and hypothetical main sizes
//!    ([`FlexItem::new`]), the container's inner main size.
//! 3. §9.3: flex lines ([`collect_lines`]) and resolving flexible lengths
//!    ([`resolve_flexible_lengths`], §9.7).
//! 4. §9.4: hypothetical cross sizes (items laid out at their used main
//!    size), line cross sizes with baseline alignment, `align-content:
//!    stretch`, collapsed items (§4.4: a second pass with struts), the
//!    container's cross size and the used (stretched) cross sizes.
//! 5. §9.5: main-axis auto margins and `justify-content`.
//! 6. §9.6: cross-axis auto margins, `align-self`, `align-content`.
//! 7. §8.5: the container's first and last baselines.
//!
//! Alignment values follow CSS Box Alignment 3: `normal` behaves as
//! `stretch` (items, lines) or `flex-start` (`justify-content`); `start` /
//! `end` follow the container's writing mode (horizontal-tb here), and
//! `flex-start` / `flex-end` the flex directions; `left` / `right` are
//! physical for row containers and `start` otherwise; distributed
//! alignment falls back to `flex-start` (`space-between`) or `center`
//! (`space-around`, `space-evenly`) with one item or negative free space.
//! `safe` alignment (Box Alignment 3 §4.4) is honoured for
//! `justify-content`, `align-content` and `align-items`/`align-self`: an
//! overflowing subject goes to the start edge; without `safe` alignment is
//! unsafe, as in Blink.

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Align, Direction, FlexDirection, FlexWrap, Gap, Size, WritingMode};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Point, Rect};

use super::item::FlexItem;
use super::{layout_item, layout_item_indefinite};
use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{
    BoxOutput, Cb, Children, Hoisted, Layouter, Placed, WidthMode, positioned_with_margin,
    relative_offset,
};
use crate::style::{
    clamp_len, clamp_min_max, inset, lp_opt, margins_zero_auto, non_neg, pb_h, pb_v,
};

/// Physical sides, as indexes into margin arrays.
const TOP: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
const LEFT: usize = 3;

/// The flex container's axes and sizes for one layout.
pub(super) struct Ctx {
    /// The main axis is horizontal (`row`, `row-reverse`).
    pub row: bool,
    /// `flex-direction` is a `-reverse` value: main-start is the
    /// writing-mode end of the main axis.
    pub dir_rev: bool,
    /// Main-start is the physical right (row) or bottom (column) edge.
    pub main_phys_rev: bool,
    /// Multi-line (`wrap`, `wrap-reverse`).
    pub wrap: bool,
    /// `wrap-reverse`: cross-start is the writing-mode end of the cross
    /// axis.
    pub wrap_rev: bool,
    /// Cross-start is the physical bottom (row) or right (column) edge.
    pub cross_phys_rev: bool,
    pub rtl: bool,
    /// Inner (content-box) width of the container: definite.
    pub inner_w: f32,
    /// Inner height, when definite.
    pub def_h: Option<f32>,
    pub min_h: f32,
    pub max_h: Option<f32>,
    /// `gap` between items of a line and between lines.
    pub main_gap: f32,
    pub cross_gap: f32,
    pub align_items: Align,
    pub justify: Align,
    pub align_content: Align,
    /// The `safe` overflow position of `align-items`, `justify-content`
    /// and `align-content`.
    pub align_items_safe: bool,
    pub justify_safe: bool,
    pub align_content_safe: bool,
}

fn gap(g: &Gap, basis: Option<f32>) -> f32 {
    match g {
        Gap::Normal => 0.0,
        // Box Alignment 3 §8.1: percentages of an indefinite size resolve
        // to zero.
        Gap::Length(l) => lp_opt(l, basis).map(non_neg).unwrap_or(0.0),
    }
}

impl Ctx {
    pub(super) fn new(
        st: &ComputedStyle,
        inner_w: f32,
        def_h: Option<f32>,
        min_h: f32,
        max_h: Option<f32>,
    ) -> Ctx {
        let fg = &st.flex_grid;
        let row = matches!(
            fg.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let dir_rev = matches!(
            fg.flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        let wrap = fg.flex_wrap != FlexWrap::NoWrap;
        let wrap_rev = fg.flex_wrap == FlexWrap::WrapReverse;
        let rtl = st.inherited.direction == Direction::Rtl;
        let column_gap = gap(&fg.column_gap, Some(inner_w));
        let row_gap = gap(&fg.row_gap, def_h);
        Ctx {
            row,
            dir_rev,
            main_phys_rev: if row { rtl != dir_rev } else { dir_rev },
            wrap,
            wrap_rev,
            cross_phys_rev: if row { wrap_rev } else { rtl != wrap_rev },
            rtl,
            inner_w,
            def_h,
            min_h,
            max_h,
            main_gap: if row { column_gap } else { row_gap },
            cross_gap: if row { row_gap } else { column_gap },
            align_items: fg.align_items,
            justify: fg.justify_content,
            align_content: fg.align_content,
            align_items_safe: fg.align_items_safe,
            justify_safe: fg.justify_content_safe,
            align_content_safe: fg.align_content_safe,
        }
    }

    /// The flex-relative position of the writing-mode start of the main
    /// axis (where `safe` alignment puts overflowing subjects, Box
    /// Alignment 3 §4.4).
    fn main_safe_pos(&self) -> Pos {
        if self.dir_rev { Pos::End } else { Pos::Start }
    }

    /// The flex-relative position of the writing-mode start of the cross
    /// axis.
    fn cross_safe_pos(&self) -> Pos {
        if self.wrap_rev { Pos::End } else { Pos::Start }
    }

    /// The containing block of the items: the container's content box.
    pub(super) fn cb(&self) -> Cb {
        Cb {
            width: self.inner_w,
            height: self.def_h,
        }
    }

    /// Definite inner main size.
    pub(super) fn def_main(&self) -> Option<f32> {
        if self.row {
            Some(self.inner_w)
        } else {
            self.def_h
        }
    }

    /// Definite inner cross size.
    pub(super) fn def_cross(&self) -> Option<f32> {
        if self.row {
            self.def_h
        } else {
            Some(self.inner_w)
        }
    }

    /// Physical side of main-start / main-end.
    fn main_start_side(&self) -> usize {
        match (self.row, self.main_phys_rev) {
            (true, false) => LEFT,
            (true, true) => RIGHT,
            (false, false) => TOP,
            (false, true) => BOTTOM,
        }
    }

    fn main_end_side(&self) -> usize {
        (self.main_start_side() + 2) % 4
    }

    /// Physical low side of the cross axis (top or left).
    fn cross_low_side(&self) -> usize {
        if self.row { TOP } else { LEFT }
    }
}

/// Flex-relative position within a line or the container.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    Start,
    End,
    Center,
}

/// Content distribution.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Dist {
    None,
    Between,
    Around,
    Evenly,
    Stretch,
}

/// `justify-content` as a flex-relative distribution and position.
fn justify_mode(ctx: &Ctx) -> (Dist, Pos) {
    let start = if ctx.dir_rev { Pos::End } else { Pos::Start };
    let end = if ctx.dir_rev { Pos::Start } else { Pos::End };
    match ctx.justify {
        Align::SpaceBetween => (Dist::Between, Pos::Start),
        Align::SpaceAround => (Dist::Around, Pos::Center),
        Align::SpaceEvenly => (Dist::Evenly, Pos::Center),
        Align::FlexEnd => (Dist::None, Pos::End),
        Align::Center => (Dist::None, Pos::Center),
        Align::Start => (Dist::None, start),
        Align::End => (Dist::None, end),
        // Physical for row containers, `start` otherwise (Box Alignment 3
        // §6.1).
        Align::Left if ctx.row => (
            Dist::None,
            if ctx.main_phys_rev {
                Pos::End
            } else {
                Pos::Start
            },
        ),
        Align::Right if ctx.row => (
            Dist::None,
            if ctx.main_phys_rev {
                Pos::Start
            } else {
                Pos::End
            },
        ),
        Align::Left | Align::Right => (Dist::None, start),
        // `normal` and `stretch` behave as `flex-start` (§8.2).
        _ => (Dist::None, Pos::Start),
    }
}

/// `align-content` as a flex-relative distribution and position.
fn align_content_mode(ctx: &Ctx) -> (Dist, Pos) {
    let start = if ctx.wrap_rev { Pos::End } else { Pos::Start };
    let end = if ctx.wrap_rev { Pos::Start } else { Pos::End };
    match ctx.align_content {
        Align::Normal | Align::Stretch => (Dist::Stretch, Pos::Start),
        Align::SpaceBetween => (Dist::Between, Pos::Start),
        Align::SpaceAround => (Dist::Around, Pos::Center),
        Align::SpaceEvenly => (Dist::Evenly, Pos::Center),
        Align::FlexEnd => (Dist::None, Pos::End),
        Align::Center => (Dist::None, Pos::Center),
        Align::Start => (Dist::None, start),
        Align::End => (Dist::None, end),
        _ => (Dist::None, Pos::Start),
    }
}

/// Leading offset and extra space between `count` subjects sharing `free`
/// space (Box Alignment 3 §5.1 with the flex fallbacks).
fn distribute(dist: Dist, pos: Pos, free: f32, count: usize) -> (f32, f32) {
    let n = count as f32;
    if free > 0.0 && count > 0 {
        match dist {
            Dist::Between if count > 1 => return (0.0, free / (n - 1.0)),
            Dist::Around => return (free / n / 2.0, free / n),
            Dist::Evenly => return (free / (n + 1.0), free / (n + 1.0)),
            Dist::Between | Dist::Stretch => return (0.0, 0.0),
            Dist::None => {}
        }
    }
    // Fallbacks: `space-between` and `stretch` fall back to `flex-start`,
    // `space-around` and `space-evenly` to `safe center` (start when the
    // subjects overflow).
    let pos = match dist {
        Dist::Between | Dist::Stretch => Pos::Start,
        Dist::Around | Dist::Evenly if free < 0.0 => Pos::Start,
        Dist::Around | Dist::Evenly => Pos::Center,
        Dist::None => pos,
    };
    (pos_offset(pos, free), 0.0)
}

/// Offset of a subject positioned at `pos` with `free` space (negative
/// when it overflows).
fn pos_offset(pos: Pos, free: f32) -> f32 {
    match pos {
        Pos::Start => 0.0,
        Pos::End => free,
        Pos::Center => free / 2.0,
    }
}

/// Cross-axis alignment of an item, flex-relative.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CrossAlign {
    Pos(Pos),
    Baseline,
    LastBaseline,
}

/// Does `it` participate in baseline alignment (§8.3: no auto cross
/// margins; in column containers along synthesized inline-axis
/// baselines)?
fn first_baseline_item(ctx: &Ctx, it: &FlexItem) -> bool {
    it.align == Align::Baseline && !it.cross_auto_margin(ctx)
}

fn last_baseline_item(ctx: &Ctx, it: &FlexItem) -> bool {
    it.align == Align::LastBaseline && !it.cross_auto_margin(ctx)
}

fn cross_align(ctx: &Ctx, it: &FlexItem) -> CrossAlign {
    let start = if ctx.wrap_rev { Pos::End } else { Pos::Start };
    let end = if ctx.wrap_rev { Pos::Start } else { Pos::End };
    // `self-start`/`self-end` use the item's own writing mode: in a column
    // container the cross axis is the inline axis, so the item's
    // `direction` matters.
    let flipped = !ctx.row && (it.style.inherited.direction == Direction::Rtl) != ctx.rtl;
    match it.align {
        Align::FlexEnd => CrossAlign::Pos(Pos::End),
        Align::Center => CrossAlign::Pos(Pos::Center),
        Align::Start => CrossAlign::Pos(start),
        Align::End => CrossAlign::Pos(end),
        Align::SelfStart => CrossAlign::Pos(if flipped { end } else { start }),
        Align::SelfEnd => CrossAlign::Pos(if flipped { start } else { end }),
        Align::Baseline if first_baseline_item(ctx, it) => CrossAlign::Baseline,
        Align::LastBaseline if last_baseline_item(ctx, it) => CrossAlign::LastBaseline,
        // Box Alignment 3 §9.3: the fallback of `last baseline` is
        // `safe self-end`.
        Align::LastBaseline => CrossAlign::Pos(if flipped { start } else { end }),
        _ => CrossAlign::Pos(Pos::Start),
    }
}

/// One flex line: items `start..end` of the item list.
#[derive(Clone, Debug, Default)]
pub(super) struct Line {
    pub start: usize,
    pub end: usize,
    /// Cross size.
    pub cross: f32,
    /// Cross offset of the line's cross-start edge from the content box's
    /// cross-start edge (flex-relative).
    pub pos: f32,
    /// Largest distance from cross-start margin edge to first baseline of
    /// first-baseline-aligned items.
    first_asc: f32,
    /// Largest distance from cross-end margin edge to last baseline of
    /// last-baseline-aligned items.
    last_desc: f32,
}

/// Result of one pass of the algorithm.
struct Pass {
    lines: Vec<Line>,
    inner_main: f32,
    inner_cross: f32,
}

/// Lay out flex container `id` (see `super::layout_flex_container`).
pub(super) fn layout(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    let b = l.b(id);
    if let BoxKind::Block {
        inline_content: true,
    } = b.kind
        && !b.children.is_empty()
    {
        // The box tree wraps a flex container's inline content in
        // anonymous items; laying out a container built otherwise as a
        // block keeps its content visible.
        return l.layout_block_root(id, cb, mode, forced_height);
    }
    let st = b.style.clone();
    if st.inherited.writing_mode != WritingMode::HorizontalTb {
        // Block layout ignores writing modes too, so a vertical flex
        // container laid out as a block container stacks its items along
        // the block axis, as it did before flex layout existed.
        compat::report(
            CompatArea::Layout,
            "flex container in a vertical writing mode (laid out as a block container)",
            "vertical writing modes are not implemented",
        );
        return l.layout_block_root(id, cb, mode, forced_height);
    }
    let g = l.geometry(id, cb, mode);
    let pbv = pb_v(&g.padding, &g.border);
    let def_h = match forced_height {
        Some(f) => Some(non_neg(f - pbv)),
        None => g
            .height
            .or_else(|| ratio_height(&st, &g))
            .map(|h| clamp_min_max(h, g.min_height, g.max_height)),
    };
    let ctx = Ctx::new(&st, g.content_width, def_h, g.min_height, g.max_height);
    let (mut items, abspos) = collect_items(l, id, &ctx);
    let pass = run_with_collapse(l, &ctx, &mut items);

    let content_left = g.border.left + g.padding.left;
    let content_top = g.border.top + g.padding.top;
    let inner_h = if ctx.row {
        pass.inner_cross
    } else {
        pass.inner_main
    };

    // Fragments in order-modified document order (paint follows it).
    let mut kids = Children::default();
    for it in &items {
        if it.collapsed && it.strut.is_some() {
            continue;
        }
        let Some(out) = &it.out else { continue };
        // Items are laid out with an exact size, where `auto` margins are
        // 0: store the solved ones.
        let mut margin = out.frag.margin;
        let sides = [
            &mut margin.top,
            &mut margin.right,
            &mut margin.bottom,
            &mut margin.left,
        ];
        for (side, (specified, used)) in sides.into_iter().zip(it.margin.iter().zip(it.used_margin))
        {
            if specified.is_none() {
                *side = used;
            }
        }
        kids.placed.push(Placed {
            frag: positioned_with_margin(&out.frag, out.frag.border_box.origin, margin),
            origin: Point::new(content_left + it.x, content_top + it.y),
            rel: out.rel,
            last_baseline: out.last_baseline,
            hoisted: out.hoisted.clone(),
            pinned: false,
        });
    }
    let (first, last) = container_baselines(&ctx, &items, &pass.lines);
    let first = first.map(|v| v + content_top);
    let last = last.map(|v| v + content_top);
    kids.first_baseline = first;
    kids.last_baseline = last;

    // §4.1: static positions of absolutely positioned children.
    let w = g.content_width + pb_h(&g.padding, &g.border);
    let h = inner_h + pbv;
    let content = Rect::new(content_left, content_top, ctx.inner_w, inner_h);
    let pad = Rect::new(
        g.border.left,
        g.border.top,
        non_neg(w - g.border.left - g.border.right),
        non_neg(h - g.border.top - g.border.bottom),
    );
    for c in abspos {
        let is_cb =
            st.position() != ferrite_css::values::Position::Static || !st.box_.transform.is_empty();
        let static_pos = static_position(l, &ctx, c, content, pad, is_cb);
        kids.hoisted.push(Hoisted {
            id: c,
            static_pos,
            fixed: l.b(c).style.position() == ferrite_css::values::Position::Fixed,
        });
    }

    let (frag, hoisted, _) = l.finish(id, &g, inner_h, Point::ZERO, kids, Vec::new());
    // An inline-level flex container aligns by its first baseline in its
    // line (CSS Inline 3 / Flexbox §8.5), which inline layout reads from
    // `last_baseline` (as for inline tables); a block-level one exposes its
    // last baseline to an enclosing inline-block.
    let inline_level = l.b(id).outer == Outer::Inline;
    let rel = relative_offset(&st, cb);
    BoxOutput {
        frag: Arc::new(frag),
        margin: g.margin,
        hoisted,
        rel,
        last_baseline: if inline_level { first } else { last },
    }
}

/// The content height of a container with `height: auto` and an
/// `aspect-ratio` (CSS Sizing 4 §2.1; the ratio applies to the
/// `box-sizing` box).
fn ratio_height(st: &ComputedStyle, g: &crate::flow::Geometry) -> Option<f32> {
    let (rw, rh) = st.box_.aspect_ratio?;
    if !(rw.is_finite() && rh.is_finite() && rw > 0.0 && rh > 0.0) {
        return None;
    }
    let pbh = pb_h(&g.padding, &g.border);
    let pbv = pb_v(&g.padding, &g.border);
    Some(match st.box_.box_sizing {
        ferrite_css::values::BoxSizing::BorderBox => {
            non_neg((g.content_width + pbh) * rh / rw - pbv)
        }
        ferrite_css::values::BoxSizing::ContentBox => non_neg(g.content_width * rh / rw),
    })
}

/// §9.1 / §5.4: the flex items of `id` in order-modified document order,
/// and its absolutely positioned children.
fn collect_items(l: &mut Layouter<'_>, id: BoxId, ctx: &Ctx) -> (Vec<FlexItem>, Vec<BoxId>) {
    let b = l.b(id);
    let mut ids: Vec<BoxId> = Vec::with_capacity(b.children.len());
    let mut abspos: Vec<BoxId> = Vec::new();
    for &c in &b.children {
        match l.b(c).outer {
            Outer::Abspos => abspos.push(c),
            Outer::OutsideMarker => {}
            _ => ids.push(c),
        }
    }
    // A stable sort keeps document order among equal `order` values.
    ids.sort_by_key(|&c| l.b(c).style.flex_grid.order);
    let items = ids.iter().map(|&c| FlexItem::new(l, c, ctx)).collect();
    (items, abspos)
}

/// The algorithm with collapsed items (§4.4): they keep the cross size of
/// the line they were in as a strut, and the items are laid out again
/// without them.
fn run_with_collapse(l: &mut Layouter<'_>, ctx: &Ctx, items: &mut [FlexItem]) -> Pass {
    let pass = run(l, ctx, items);
    if !items.iter().any(|i| i.collapsed) {
        return pass;
    }
    for line in &pass.lines {
        for it in &mut items[line.start..line.end] {
            if it.collapsed {
                it.strut = Some(line.cross);
            }
        }
    }
    run(l, ctx, items)
}

/// Nesting bound for [`content_height`], which recurses into nested flex
/// containers outside `Layouter::layout_independent`'s depth guard.
const MAX_CONTENT_HEIGHT_DEPTH: usize = 64;

thread_local! {
    static CONTENT_HEIGHT_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The content height of flex container `id` at border-box width `bw`
/// with an indefinite height and no min/max height: its max-content
/// block size (used for the content size suggestion of a flex item that is
/// itself a flex container with a specified height, §4.5). `None` when
/// nested too deeply (callers fall back to the laid-out content extent).
pub(super) fn content_height(l: &mut Layouter<'_>, id: BoxId, cb: Cb, bw: f32) -> Option<f32> {
    let k = super::LayoutKey {
        cb_w: crate::style::key(cb.width),
        cb_h: crate::style::key_opt(cb.height),
        mode: super::mode_key(WidthMode::Exact(bw)),
        forced: 0,
        indefinite: false,
    };
    if let Some(fc) = l.cache(id).flex.as_deref()
        && let Some((_, h)) = fc.heights.iter().find(|(ck, _)| *ck == k)
    {
        return Some(*h);
    }
    /// Restores the nesting depth when dropped (also on unwinding, so a
    /// caught panic cannot leave the thread's counter raised).
    struct DepthGuard(usize);
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            CONTENT_HEIGHT_DEPTH.with(|d| d.set(self.0));
        }
    }
    let depth = CONTENT_HEIGHT_DEPTH.with(|d| d.get());
    if depth >= MAX_CONTENT_HEIGHT_DEPTH {
        return None;
    }
    CONTENT_HEIGHT_DEPTH.with(|d| d.set(depth + 1));
    let guard = DepthGuard(depth);
    let st = l.b(id).style.clone();
    let g = l.geometry(id, cb, WidthMode::Exact(bw));
    let ctx = Ctx::new(&st, g.content_width, None, 0.0, None);
    let (mut items, _) = collect_items(l, id, &ctx);
    let pass = run_with_collapse(l, &ctx, &mut items);
    drop(guard);
    let h = if ctx.row {
        pass.inner_cross
    } else {
        pass.inner_main
    };
    let fc = l.cache(id).flex.get_or_insert_with(Default::default);
    if fc.heights.len() >= super::LAYOUT_CACHE_SIZE {
        fc.heights.remove(0);
    }
    fc.heights.push((k, h));
    Some(h)
}

/// One pass of §9.2–§9.6 over `items` (already set up).
fn run(l: &mut Layouter<'_>, ctx: &Ctx, items: &mut [FlexItem]) -> Pass {
    for it in items.iter_mut() {
        it.used_margin = [
            it.margin[0].unwrap_or(0.0),
            it.margin[1].unwrap_or(0.0),
            it.margin[2].unwrap_or(0.0),
            it.margin[3].unwrap_or(0.0),
        ];
        it.target = it.hypo;
        it.frozen = false;
        it.out = None;
        it.stretched = false;
    }

    // §9.3 step 5: flex lines. Without a definite main size a column
    // container breaks lines at its maximum height (as browsers do).
    let limit = ctx
        .def_main()
        .or(if ctx.row { None } else { ctx.max_h })
        .unwrap_or(f32::INFINITY);
    let mut lines = collect_lines(ctx, items, limit);

    // §9.2 step 4: the container's inner main size.
    let inner_main = match ctx.def_main() {
        Some(m) => m,
        None => {
            let longest = lines
                .iter()
                .map(|ln| line_hypo_sum(ctx, &items[ln.start..ln.end]))
                .fold(0.0f32, f32::max);
            clamp_min_max(longest, ctx.min_h, ctx.max_h)
        }
    };

    // §9.7 per line.
    for ln in &lines {
        resolve_flexible_lengths(ctx, &mut items[ln.start..ln.end], inner_main);
    }

    // §9.4 step 7: hypothetical cross sizes.
    let single_definite = !ctx.wrap && ctx.def_cross().is_some();
    for it in items.iter_mut() {
        hypothetical_cross(l, ctx, it, single_definite);
    }

    // §9.4 step 8: line cross sizes.
    for ln in &mut lines {
        line_cross_size(ctx, &items[ln.start..ln.end], ln, single_definite);
    }
    if !ctx.wrap
        && let Some(ln) = lines.first_mut()
        && ctx.row
        && ctx.def_h.is_none()
    {
        // Single-line: clamp the line by the container's min/max cross size.
        ln.cross = clamp_min_max(ln.cross, ctx.min_h, ctx.max_h);
    }

    // §9.6 step 15: the container's inner cross size.
    let n_lines = lines.len();
    let gaps = ctx.cross_gap * n_lines.saturating_sub(1) as f32;
    let lines_sum: f32 = lines.iter().map(|ln| ln.cross).sum::<f32>() + gaps;
    let inner_cross = match ctx.def_cross() {
        Some(c) => c,
        None => clamp_min_max(lines_sum, ctx.min_h, ctx.max_h),
    };

    // §9.4 step 9 and §9.6 step 16: align-content.
    if !ctx.wrap {
        if let Some(ln) = lines.first_mut() {
            ln.cross = inner_cross;
            ln.pos = 0.0;
        }
    } else {
        let (dist, pos) = align_content_mode(ctx);
        let free = inner_cross - lines_sum;
        if dist == Dist::Stretch && free > 0.0 && n_lines > 0 {
            let extra = free / n_lines as f32;
            for ln in &mut lines {
                ln.cross += extra;
            }
        }
        let free = if dist == Dist::Stretch && free > 0.0 {
            0.0
        } else {
            free
        };
        let (offset, between) = if ctx.align_content_safe && free < 0.0 {
            (pos_offset(ctx.cross_safe_pos(), free), 0.0)
        } else {
            distribute(dist, pos, free, n_lines)
        };
        let mut p = offset;
        for ln in &mut lines {
            ln.pos = p;
            p += ln.cross + between + ctx.cross_gap;
        }
    }

    // §9.4 step 11: used cross sizes, and the final layout of each item.
    for ln in &lines {
        for it in &mut items[ln.start..ln.end] {
            final_layout(l, ctx, it, ln.cross);
        }
    }

    // §9.5 and §9.6: alignment.
    for ln in &lines {
        align_line(
            ctx,
            &mut items[ln.start..ln.end],
            ln,
            inner_main,
            inner_cross,
        );
    }

    Pass {
        lines,
        inner_main,
        inner_cross,
    }
}

fn line_hypo_sum(ctx: &Ctx, items: &[FlexItem]) -> f32 {
    let n = items.iter().filter(|i| !is_strut(i)).count();
    let sum: f32 = items.iter().map(|i| i.outer_hypo(ctx)).sum();
    sum + ctx.main_gap * n.saturating_sub(1) as f32
}

/// A collapsed item reduced to a strut (second pass of §4.4).
fn is_strut(it: &FlexItem) -> bool {
    it.collapsed && it.strut.is_some()
}

/// §9.3 step 5: collect items into flex lines.
fn collect_lines(ctx: &Ctx, items: &[FlexItem], limit: f32) -> Vec<Line> {
    let mut lines = Vec::new();
    if items.is_empty() {
        return lines;
    }
    if !ctx.wrap {
        lines.push(Line {
            start: 0,
            end: items.len(),
            ..Line::default()
        });
        return lines;
    }
    let mut start = 0;
    let mut sum = 0.0f32;
    let mut count = 0usize;
    for (i, it) in items.iter().enumerate() {
        let outer = it.outer_hypo(ctx);
        let strut = is_strut(it);
        let add = if count == 0 || strut {
            outer
        } else {
            outer + ctx.main_gap
        };
        // A line holds at least one item; struts never break lines.
        if count > 0 && !strut && sum + add > limit + 0.001 {
            lines.push(Line {
                start,
                end: i,
                ..Line::default()
            });
            start = i;
            sum = outer;
            count = 1;
            continue;
        }
        sum += add;
        if !strut {
            count += 1;
        }
    }
    lines.push(Line {
        start,
        end: items.len(),
        ..Line::default()
    });
    lines
}

/// §9.7 Resolving flexible lengths, for the items of one line.
fn resolve_flexible_lengths(ctx: &Ctx, items: &mut [FlexItem], inner_main: f32) {
    let n = items.iter().filter(|i| !is_strut(i)).count();
    let gaps = ctx.main_gap * n.saturating_sub(1) as f32;
    let avail = inner_main - gaps;
    // Step 1: grow or shrink.
    let hypo_sum: f32 = items.iter().map(|i| i.outer_hypo(ctx)).sum();
    let grow = hypo_sum < avail;
    // Step 2: inflexible items.
    for it in items.iter_mut() {
        let f = if grow { it.grow } else { it.shrink };
        it.target = it.hypo;
        it.frozen =
            is_strut(it) || f == 0.0 || (grow && it.base > it.hypo) || (!grow && it.base < it.hypo);
        if is_strut(it) {
            it.target = 0.0;
        }
    }
    let outer_fixed = |it: &FlexItem| -> f32 {
        if is_strut(it) {
            0.0
        } else {
            it.main_pb + it.main_margins(ctx)
        }
    };
    let used_space = |items: &[FlexItem]| -> f32 {
        items
            .iter()
            .map(|it| {
                outer_fixed(it)
                    + if it.frozen || is_strut(it) {
                        it.target
                    } else {
                        it.base
                    }
            })
            .sum()
    };
    // Step 3: initial free space.
    let initial_free = avail - used_space(items);
    // Step 4: loop (each round freezes at least one item).
    for _ in 0..=items.len() {
        if items.iter().all(|i| i.frozen) {
            break;
        }
        let sum_factors: f32 = items
            .iter()
            .filter(|i| !i.frozen)
            .map(|i| if grow { i.grow } else { i.shrink })
            .sum();
        let mut remaining = avail - used_space(items);
        if sum_factors < 1.0 {
            let v = initial_free * sum_factors;
            if v.abs() < remaining.abs() {
                remaining = v;
            }
        }
        if grow && remaining > 0.0 && sum_factors > 0.0 {
            for it in items.iter_mut().filter(|i| !i.frozen) {
                it.target = it.base + remaining * (it.grow / sum_factors);
            }
        } else if !grow && remaining < 0.0 {
            let sum_scaled: f32 = items
                .iter()
                .filter(|i| !i.frozen)
                .map(|i| i.shrink * i.base)
                .sum();
            for it in items.iter_mut().filter(|i| !i.frozen) {
                it.target = if sum_scaled > 0.0 {
                    it.base - remaining.abs() * (it.shrink * it.base / sum_scaled)
                } else {
                    it.base
                };
            }
        } else {
            for it in items.iter_mut().filter(|i| !i.frozen) {
                it.target = it.base;
            }
        }
        // Clamp (min/max violations), floor the content box at zero.
        let mut total = 0.0f32;
        for it in items.iter_mut().filter(|i| !i.frozen) {
            let t = clamp_len(it.target);
            let clamped = clamp_min_max(t, it.min_main, it.max_main);
            it.violation = clamped - t;
            total += it.violation;
            it.target = clamped;
        }
        // Freeze over-flexed items.
        for it in items.iter_mut().filter(|i| !i.frozen) {
            let freeze = if total.abs() < 1e-4 {
                true
            } else if total > 0.0 {
                it.violation > 0.0
            } else {
                it.violation < 0.0
            };
            if freeze {
                it.frozen = true;
            }
        }
    }
    for it in items.iter_mut() {
        it.target = non_neg(it.target);
    }
}

/// §9.4 step 7: the hypothetical cross size of an item, laying it out at
/// its used main size when needed.
fn hypothetical_cross(l: &mut Layouter<'_>, ctx: &Ctx, it: &mut FlexItem, single_definite: bool) {
    if is_strut(it) {
        it.hypo_cross = 0.0;
        return;
    }
    let main_bw = it.target + it.main_pb;
    if !ctx.row {
        // The cross size is the width the item was measured at; a replaced
        // item with an auto width follows its flexed height.
        let mut bw = it.measure_cross_bw(l, ctx);
        if it.def_cross.is_none()
            && it.replaced
            && !(it.stretch_candidate(ctx) && !ctx.wrap)
            && let Some(c) = it.main_to_cross(ctx, it.target)
        {
            bw = it.clamp_cross(c) + it.cross_pb;
        }
        it.hypo_cross = bw;
        return;
    }
    if single_definite && it.stretch_candidate(ctx) {
        // Stretched to the container's definite cross size: no measure.
        it.hypo_cross = 0.0;
        return;
    }
    if let Some(c) = replaced_or_ratio_cross(l, ctx, it) {
        it.hypo_cross = c;
        // Step 8 sizes the line from the items' baselines before the final
        // layout (step 11) lays this item out at `c`. Replaced items can
        // have one too (form controls showing a line of text), so a
        // baseline-aligned item gets the baselines of that layout now.
        if first_baseline_item(ctx, it) || last_baseline_item(ctx, it) {
            let out = layout_item(l, it.id, ctx.cb(), WidthMode::Exact(main_bw), Some(c));
            it.baseline = out.frag.baseline;
            it.last_baseline = out.last_baseline;
        }
        return;
    }
    let out = layout_item(l, it.id, ctx.cb(), WidthMode::Exact(main_bw), None);
    it.hypo_cross = out.frag.border_box.height();
    it.baseline = out.frag.baseline;
    it.last_baseline = out.last_baseline;
    it.out = Some(out);
}

/// The border-box cross size (height) of a row item whose height follows
/// its width through an aspect ratio (replaced elements, `aspect-ratio`)
/// or is the natural height of a replaced element.
fn replaced_or_ratio_cross(l: &mut Layouter<'_>, ctx: &Ctx, it: &FlexItem) -> Option<f32> {
    if !it.replaced && (it.ratio.is_none() || !it.cross_auto) {
        return None;
    }
    let c = match it.def_cross {
        Some(c) => c,
        None => match it.main_to_cross(ctx, it.target) {
            Some(c) => {
                let c = it.clamp_cross(c);
                if it.replaced {
                    c
                } else {
                    // `aspect-ratio` on a non-replaced box: at least as tall
                    // as its content (CSS Sizing 4 §5.1, automatic minimum).
                    let out = layout_item(
                        l,
                        it.id,
                        ctx.cb(),
                        WidthMode::Exact(it.target + it.main_pb),
                        None,
                    );
                    c.max(out.frag.border_box.height() - it.cross_pb)
                }
            }
            None => match &l.b(it.id).kind {
                BoxKind::Replaced(r) => {
                    it.clamp_cross(crate::replaced::used_size(l, it.id, r, ctx.cb()).1)
                }
                _ => return None,
            },
        },
    };
    Some(non_neg(c) + it.cross_pb)
}

/// Distance from an item's cross-start margin edge to its first baseline
/// (§9.4 step 8), synthesized from the border box when it has none.
fn first_asc(ctx: &Ctx, it: &FlexItem) -> f32 {
    let size = it.hypo_cross;
    // Position of the baseline from the physical low (top / left) border
    // edge. Column containers align along the items' inline axis, where
    // horizontal items have no baseline: one is synthesized at their
    // line-left border edge (Box Alignment 3 §9.1).
    let bl = if ctx.row {
        it.baseline.unwrap_or(size)
    } else {
        0.0
    };
    from_cross_start(ctx, it, bl)
}

/// Distance from an item's cross-end margin edge to its last baseline.
fn last_desc(ctx: &Ctx, it: &FlexItem) -> f32 {
    let size = it.hypo_cross;
    let bl = if ctx.row {
        it.last_baseline.unwrap_or(size)
    } else {
        0.0
    };
    let outer = size + it.cross_margins(ctx);
    outer - from_cross_start(ctx, it, bl)
}

/// Distance from an item's flex cross-start margin edge to a line at `bl`
/// from its physical low (top / left) border edge.
fn from_cross_start(ctx: &Ctx, it: &FlexItem, bl: f32) -> f32 {
    let low = ctx.cross_low_side();
    let high = (low + 2) % 4;
    if ctx.cross_phys_rev {
        it.used_margin[high] + (it.hypo_cross - bl)
    } else {
        it.used_margin[low] + bl
    }
}

/// §9.4 step 8: the cross size of one line. With baseline alignment the
/// largest distances above and below the shared baseline add up (either
/// may be negative when a baseline lies outside its item).
fn line_cross_size(ctx: &Ctx, items: &[FlexItem], ln: &mut Line, single_definite: bool) {
    let mut max_outer = 0.0f32;
    let neg = f32::NEG_INFINITY;
    let (mut fa, mut fd, mut la, mut ld) = (neg, neg, neg, neg);
    for it in items {
        if let Some(s) = it.strut.filter(|_| it.collapsed) {
            max_outer = max_outer.max(s);
            continue;
        }
        let outer = it.hypo_cross + it.cross_margins(ctx);
        if first_baseline_item(ctx, it) {
            let a = first_asc(ctx, it);
            fa = fa.max(a);
            fd = fd.max(outer - a);
        } else if last_baseline_item(ctx, it) {
            let d = last_desc(ctx, it);
            ld = ld.max(d);
            la = la.max(outer - d);
        } else {
            max_outer = max_outer.max(outer);
        }
    }
    let first = if fa > neg { fa + fd } else { 0.0 };
    let last = if ld > neg { la + ld } else { 0.0 };
    ln.first_asc = if fa > neg { fa } else { 0.0 };
    ln.last_desc = if ld > neg { ld } else { 0.0 };
    ln.cross = if single_definite {
        ctx.def_cross().unwrap_or(0.0)
    } else {
        non_neg(max_outer.max(first).max(last))
    };
}

/// §9.4 step 11: an item's used cross size (stretching), and its final
/// layout.
fn final_layout(l: &mut Layouter<'_>, ctx: &Ctx, it: &mut FlexItem, line_cross: f32) {
    if is_strut(it) {
        return;
    }
    it.stretched = it.stretch_candidate(ctx);
    let stretched_bw =
        || it.clamp_cross(non_neg(line_cross - it.cross_margins(ctx) - it.cross_pb)) + it.cross_pb;
    let main_bw = it.target + it.main_pb;
    if ctx.row {
        let forced = if it.stretched {
            Some(stretched_bw())
        } else if it.replaced || (it.ratio.is_some() && it.cross_auto) {
            Some(it.hypo_cross)
        } else {
            None
        };
        let out = match (forced, it.out.take()) {
            (None, Some(out)) => out,
            _ => layout_item(l, it.id, ctx.cb(), WidthMode::Exact(main_bw), forced),
        };
        it.cross_bw = out.frag.border_box.height();
        it.baseline = out.frag.baseline;
        it.last_baseline = out.last_baseline;
        it.out = Some(out);
    } else {
        let bw = if it.stretched {
            stretched_bw()
        } else if ctx.wrap && it.def_cross.is_none() && !it.replaced {
            // An item sized fit-content in a multi-line container was
            // measured against the container; once its line's cross size is
            // known it is sized against the line (§9.4 step 11: its cross
            // size depends on the available space).
            let g = l.geometry(it.id, ctx.cb(), WidthMode::Shrink(line_cross));
            g.content_width + it.cross_pb
        } else {
            it.hypo_cross
        };
        // §9.8: the post-flexing main size is definite when the container's
        // main size or the item's flex basis is. Otherwise percentages
        // inside the item stay indefinite, even against the item's own
        // specified `height` (WPT css-flexbox/percentage-heights-016): the
        // height is forced without being definite. An item keeping its
        // natural height with an auto `height` reuses its measuring
        // layout, which is the same.
        let indefinite = ctx.def_h.is_none() && !it.basis_definite;
        let natural = it
            .natural_bw
            .is_some_and(|(w, h)| w == bw && (h - main_bw).abs() < 0.01);
        let own_height = match &l.b(it.id).style.box_.height {
            Size::Length(lp) => lp_opt(lp, None).is_some(),
            _ => false,
        };
        let forced = if indefinite && natural && !own_height {
            None
        } else {
            Some(main_bw)
        };
        let out =
            layout_item_indefinite(l, it.id, ctx.cb(), WidthMode::Exact(bw), forced, indefinite);
        it.cross_bw = out.frag.border_box.width();
        it.baseline = out.frag.baseline;
        it.last_baseline = out.last_baseline;
        it.out = Some(out);
    }
}

/// §9.5 and §9.6: position the items of one line (content-box relative
/// physical coordinates in `it.x` / `it.y`).
fn align_line(ctx: &Ctx, items: &mut [FlexItem], ln: &Line, inner_main: f32, inner_cross: f32) {
    let count = items.iter().filter(|i| !is_strut(i)).count();
    // Main axis: auto margins take positive free space, then
    // justify-content.
    let used: f32 = items
        .iter()
        .filter(|i| !is_strut(i))
        .map(|i| i.outer_target(ctx))
        .sum::<f32>()
        + ctx.main_gap * count.saturating_sub(1) as f32;
    let free = inner_main - used;
    let ms = ctx.main_start_side();
    let me = ctx.main_end_side();
    let n_auto: usize = items
        .iter()
        .filter(|i| !is_strut(i))
        .map(|i| usize::from(i.margin[ms].is_none()) + usize::from(i.margin[me].is_none()))
        .sum();
    let auto_each = if free > 0.0 && n_auto > 0 {
        free / n_auto as f32
    } else {
        0.0
    };
    let free = if n_auto > 0 && free > 0.0 { 0.0 } else { free };
    let (dist, pos) = justify_mode(ctx);
    let (offset, between) = if ctx.justify_safe && free < 0.0 {
        (pos_offset(ctx.main_safe_pos(), free), 0.0)
    } else {
        distribute(dist, pos, free, count)
    };
    let mut p = offset;
    // Cross axis: the line's physical start.
    let line_low = if ctx.cross_phys_rev {
        inner_cross - ln.pos - ln.cross
    } else {
        ln.pos
    };
    let low = ctx.cross_low_side();
    let high = (low + 2) % 4;
    let mut first = true;
    for it in items.iter_mut() {
        if is_strut(it) {
            continue;
        }
        if !first {
            p += ctx.main_gap;
        }
        first = false;
        let m_start = it.margin[ms].unwrap_or(auto_each);
        let m_end = it.margin[me].unwrap_or(auto_each);
        it.used_margin[ms] = m_start;
        it.used_margin[me] = m_end;
        p += m_start;
        let size = it.target + it.main_pb;
        let main = if ctx.main_phys_rev {
            inner_main - p - size
        } else {
            p
        };
        p += size + m_end + between;

        // Cross axis (§9.6 steps 13–14).
        let cross = it.cross_bw;
        let fixed_low = it.margin[low].unwrap_or(0.0);
        let fixed_high = it.margin[high].unwrap_or(0.0);
        let outer = cross + fixed_low + fixed_high;
        let low_margin = if it.cross_auto_margin(ctx) {
            let rem = ln.cross - outer;
            let (a_low, a_high) = (it.margin[low].is_none(), it.margin[high].is_none());
            let (ml, mh) = if rem > 0.0 {
                match (a_low, a_high) {
                    (true, true) => (rem / 2.0, rem / 2.0),
                    (true, false) => (rem, fixed_high),
                    _ => (fixed_low, rem),
                }
            } else {
                // Overflowing: the start auto margin becomes zero and the
                // item overflows toward the end.
                (fixed_low, rem + fixed_high)
            };
            it.used_margin[low] = ml;
            it.used_margin[high] = mh;
            ml
        } else {
            let fo = match cross_align(ctx, it) {
                // `safe`: an overflowing item goes to the start.
                CrossAlign::Pos(_) if it.align_safe && ln.cross < outer => {
                    pos_offset(ctx.cross_safe_pos(), ln.cross - outer)
                }
                CrossAlign::Pos(p) => pos_offset(p, ln.cross - outer),
                CrossAlign::Baseline => ln.first_asc - first_asc(ctx, it),
                CrossAlign::LastBaseline => ln.cross - outer - (ln.last_desc - last_desc(ctx, it)),
            };
            let phys = if ctx.cross_phys_rev {
                ln.cross - fo - outer
            } else {
                fo
            };
            phys + fixed_low
        };
        let cross_pos = line_low + low_margin;
        if ctx.row {
            it.x = clamp_len(main);
            it.y = clamp_len(cross_pos);
        } else {
            it.x = clamp_len(cross_pos);
            it.y = clamp_len(main);
        }
    }
}

/// §8.5: first and last baselines of the container, relative to its
/// content-box top.
fn container_baselines(
    ctx: &Ctx,
    items: &[FlexItem],
    lines: &[Line],
) -> (Option<f32>, Option<f32>) {
    let visible = |it: &&FlexItem| !is_strut(it) && it.out.is_some();
    let border_h = |it: &FlexItem| it.out.as_ref().map_or(0.0, |o| o.frag.border_box.height());
    // The first baseline comes from the block-start-most line (the last
    // one with wrap-reverse) and, in column containers, its block-start-most
    // item (the last one with column-reverse); the last baseline from the
    // other end.
    let (top_line, bottom_line) = if ctx.row && ctx.cross_phys_rev {
        (lines.last(), lines.first())
    } else {
        (lines.first(), lines.last())
    };
    let reverse_items = !ctx.row && ctx.main_phys_rev;
    let first = top_line.and_then(|ln| {
        let line = &items[ln.start..ln.end];
        // Items aligned by their (horizontal) first baselines share them
        // (row containers); otherwise the startmost item gives it.
        let startmost = if reverse_items {
            line.iter().rev().find(visible)
        } else {
            line.iter().find(visible)
        };
        let it = line
            .iter()
            .filter(visible)
            .find(|it| ctx.row && first_baseline_item(ctx, it))
            .or(startmost)?;
        Some(it.y + it.baseline.unwrap_or_else(|| border_h(it)))
    });
    let last = bottom_line.and_then(|ln| {
        let line = &items[ln.start..ln.end];
        let endmost = if reverse_items {
            line.iter().find(visible)
        } else {
            line.iter().rev().find(visible)
        };
        let it = line
            .iter()
            .filter(visible)
            .find(|it| ctx.row && last_baseline_item(ctx, it))
            .or(endmost)?;
        Some(it.y + it.last_baseline.unwrap_or_else(|| border_h(it)))
    });
    (first, last)
}

/// §4.1: the static position of an absolutely positioned child: where its
/// margin box would sit as the sole flex item (auto margins as zero),
/// aligned by the container's `justify-content` and the child's
/// `align-self`. Returns the margin-box origin in the container's
/// border-box coordinates. `content` is the container's content box and
/// `pad` its padding box (used to size the child when alignment needs its
/// size; exact when the container is its containing block).
fn static_position(
    l: &mut Layouter<'_>,
    ctx: &Ctx,
    c: BoxId,
    content: Rect,
    pad: Rect,
    container_is_cb: bool,
) -> Point {
    let st = l.b(c).style.clone();
    let uses_x = inset(&st, LEFT, 0.0).is_none() && inset(&st, RIGHT, 0.0).is_none();
    let uses_y = inset(&st, TOP, 0.0).is_none() && inset(&st, BOTTOM, 0.0).is_none();
    // Main axis: justify-content (flex-relative), as a physical fraction
    // of the free space (0 = low edge, 1 = high edge).
    let (dist, pos) = justify_mode(ctx);
    let main_pos = match dist {
        Dist::Around | Dist::Evenly => Pos::Center,
        Dist::Between | Dist::Stretch => Pos::Start,
        Dist::None => pos,
    };
    let to_frac = |p: Pos, phys_rev: bool| -> f32 {
        let f = match p {
            Pos::Start => 0.0,
            Pos::Center => 0.5,
            Pos::End => 1.0,
        };
        if phys_rev { 1.0 - f } else { f }
    };
    let main_frac = to_frac(main_pos, ctx.main_phys_rev);
    // Cross axis: the child's align-self.
    let (align, align_safe) = match st.flex_grid.align_self {
        Align::Auto => (ctx.align_items, ctx.align_items_safe),
        a => (a, st.flex_grid.align_self_safe),
    };
    let start = if ctx.wrap_rev { Pos::End } else { Pos::Start };
    let end = if ctx.wrap_rev { Pos::Start } else { Pos::End };
    let cross_pos = match align {
        Align::FlexEnd => Pos::End,
        Align::Center => Pos::Center,
        Align::Start | Align::SelfStart => start,
        Align::End | Align::SelfEnd | Align::LastBaseline => end,
        _ => Pos::Start,
    };
    let cross_frac = to_frac(cross_pos, ctx.cross_phys_rev);
    let (fx, fy) = if ctx.row {
        (main_frac, cross_frac)
    } else {
        (cross_frac, main_frac)
    };
    let need_x = uses_x && fx != 0.0;
    let need_y = uses_y && fy != 0.0;
    if !need_x && !need_y {
        return content.origin;
    }
    let f = l.layout_abspos(c, pad, content.origin);
    let m = margins_zero_auto(&st, pad.width());
    let outer_w = f.border_box.width() + m.left + m.right;
    let outer_h = f.border_box.height() + m.top + m.bottom;
    // `safe` alignment puts an overflowing box at the start. Overflow is
    // judged against the containing block (CSS Align 3 §4.4.1.2, csswg
    // issue 11934): only checked here when the container is it.
    let (main_size, cross_size) = if !container_is_cb {
        (true, true)
    } else if ctx.row {
        (outer_w <= content.width(), outer_h <= content.height())
    } else {
        (outer_h <= content.height(), outer_w <= content.width())
    };
    let main_frac = if ctx.justify_safe && !main_size {
        to_frac(ctx.main_safe_pos(), ctx.main_phys_rev)
    } else {
        main_frac
    };
    let cross_frac = if align_safe && !cross_size {
        to_frac(ctx.cross_safe_pos(), ctx.cross_phys_rev)
    } else {
        cross_frac
    };
    let (fx, fy) = if ctx.row {
        (main_frac, cross_frac)
    } else {
        (cross_frac, main_frac)
    };
    let x = if need_x {
        content.x() + (content.width() - outer_w) * fx
    } else {
        content.x()
    };
    let y = if need_y {
        content.y() + (content.height() - outer_h) * fy
    } else {
        content.y()
    };
    Point::new(clamp_len(x), clamp_len(y))
}
