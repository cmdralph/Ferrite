//! Grid layout (CSS Grid Layout Module Level 2,
//! <https://drafts.csswg.org/css-grid-2/>).
//!
//! CONTRACT (internal to ferrite-layout, Milestone 3): `flow::Layouter`
//! calls [`layout_grid_container`] for every box whose computed `display`
//! has an inner display type of `grid` (block-level `grid` and
//! `inline-grid` alike) when it lays the box out as an independent
//! formatting context, and [`intrinsic_content`] when it needs the box's
//! min-/max-content contributions. The box tree blockifies grid items
//! (floats included: `float` does not apply to grid items, §6.1) and wraps
//! every contiguous run of inline content in an anonymous block box, which
//! is exactly an anonymous grid item (§6).
//!
//! # Structure
//!
//! - [`template`]: the explicit grid per axis (§7): track lists with
//!   `repeat()` and `auto-fill`/`auto-fit`, named lines, lines named by
//!   `grid-template-areas`, `grid-auto-*` sizes, and line resolution (§8.3).
//! - [`placement`]: conflict handling and the placement algorithm with
//!   sparse/dense packing and row/column flow (§8.3.1, §8.5).
//! - [`sizing`]: the track sizing algorithm (§12.3–§12.8).
//! - [`subgrid`]: subgrids (§9): spans, inherited line names, items sizing
//!   the parent's tracks with edge spacing and gutter differences, shared
//!   baseline groups, reversed directions, nesting.
//! - [`ratio`]: items with a preferred aspect ratio (transferred sizes).
//! - this module: the grid sizing algorithm (§12.1) tying them together,
//!   item contributions and the automatic minimum size (§6.6), alignment
//!   (§11: gutters, auto margins, self and content alignment, baselines and
//!   the container's baseline, §11.6), absolutely positioned boxes with
//!   grid-area containing blocks and aligned static positions (§10), and
//!   the container's intrinsic sizes (§5.2).
//!
//! Layout runs columns first (item contributions are min-/max-content
//! widths, cached per box), then rows (each item is laid out at its column
//! area width to measure its height; baseline shims join the
//! contributions), then lays every item out in its final grid area. Rows
//! with percentages or flexible sizes in an auto-height grid are sized
//! again against the resulting height, as browsers do. Items are emitted
//! in order-modified document order (§6.3), which paint uses for their
//! painting order (§6.5).
//!
//! Item layouts are cached per item by their inputs ([`ItemCache`], a few
//! entries): the measuring and final layouts of nested grids then repeat
//! at most a constant number of times per level instead of doubling
//! (`tests/grid_perf.rs`: 1000 auto-placed items about 6 ms, 80 nested
//! grids about 2 ms in release).
//!
//! Limits and unsupported features: vertical writing modes are laid out as
//! `horizontal-tb` (reported); masonry / `grid-lanes` is rejected by the
//! style system (reported there); baseline alignment in the inline axis
//! falls back to
//! `start`/`end`; a nested grid's last baseline is its first one (the
//! layout output has one slot for inline alignment); column contributions
//! do not see block sizes except through aspect ratios (§12.1 step 1);
//! grid lines are clamped to ±10000 (§5.4).

mod placement;
mod ratio;
mod sizing;
mod subgrid;
mod template;
mod used;

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Align, Direction, Gap, GridTemplate, MaxSize, Position, Size, TrackBreadth, TrackSize,
    WritingMode,
};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Point, Rect, SideOffsets};

use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{
    BoxOutput, Cb, Hoisted, IntrinsicSizes, Layouter, WidthMode, overflow_of,
    positioned_with_margin, relative_offset,
};
use crate::fragment::{BoxFragment, BoxFragmentKind, Fragment};
use crate::style::{
    self, border, clamp_len, clamp_min_max, key, key_opt, lp_opt, margins, non_neg, padding, pb_h,
    pb_v, to_content,
};

pub use used::{GridAxisTracks, GridTracks};

use placement::{Area, PlaceInput, Placement};
use sizing::{Constraint, Contribution, MaxFn, MinFn, Params, Track};
use template::{AxisTemplate, RepeatSpace};

/// Recent layouts of one grid item, keyed by their inputs (containing
/// block, width mode, forced height).
#[derive(Clone, Debug, Default)]
pub(crate) struct ItemCache {
    entries: Vec<(ItemKey, BoxOutput)>,
    /// The parent's tracks when the item is a subgrid (§9).
    subgrid: Option<subgrid::SubgridInput>,
    /// The tracks the box made when it was laid out as a grid container.
    used: used::Records,
}

impl ItemCache {
    /// The used track lists of the grid container whose last layout had a
    /// content box of `content` (width, height), see [`used`].
    pub(crate) fn tracks(&self, content: (f32, f32)) -> Option<Arc<GridTracks>> {
        self.used.get(content)
    }
}

type ItemKey = (u32, u64, (u8, u32), u64);

/// Entries kept per item: measuring and final layouts, for a couple of
/// different area sizes.
const ITEM_CACHE_ENTRIES: usize = 4;

/// Max-content contributions at least this large are "infinite" (tables
/// whose percentage columns add up to 100% report the layout limit).
const INFINITE_CONTRIBUTION: f32 = 1.0e6;

fn mode_key(m: WidthMode) -> (u8, u32) {
    match m {
        WidthMode::Fill(v) => (0, key(v)),
        WidthMode::Shrink(v) => (1, key(v)),
        WidthMode::Stretch(v) => (2, key(v)),
        WidthMode::Exact(v) => (3, key(v)),
    }
}

/// Lay out a grid item through the item cache.
fn layout_item(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced: Option<f32>,
) -> BoxOutput {
    if subgrid::flags(l, id) != (false, false) {
        return subgrid::layout_fresh(l, id, cb, mode, forced);
    }
    let k: ItemKey = (
        key(cb.width),
        key_opt(cb.height),
        mode_key(mode),
        key_opt(forced),
    );
    if let Some(c) = &l.cache(id).grid_item
        && let Some((_, out)) = c.entries.iter().find(|(ck, _)| *ck == k)
    {
        let out = out.clone();
        l.stats.boxes_reused += 1;
        return out;
    }
    let out = l.layout_independent(id, cb, mode, forced);
    let c = l.cache(id).grid_item.get_or_insert_with(Default::default);
    if c.entries.len() >= ITEM_CACHE_ENTRIES {
        c.entries.remove(0);
    }
    c.entries.push((k, out.clone()));
    out
}

// ----------------------------------------------------------------------
// Grid setup: explicit grid, items, placement
// ----------------------------------------------------------------------

/// Self-alignment of an item in one axis, resolved (Box Alignment 3 §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelfAlign {
    Stretch,
    Start,
    End,
    Center,
    Baseline,
    LastBaseline,
}

/// One in-flow grid item.
#[derive(Clone, Debug)]
struct Item {
    id: BoxId,
    style: Arc<ComputedStyle>,
    area: Area,
    replaced: bool,
    justify: SelfAlign,
    align: SelfAlign,
    /// `safe` overflow alignment (Box Alignment 3 §4.4) per axis.
    justify_safe: bool,
    align_safe: bool,
}

/// Whether an item's `justify-self` / `align-self` carries the `safe`
/// overflow position: its own, or the container's `justify-items` /
/// `align-items` one for `auto` (Box Alignment 3 §4.4, §6.1, §6.2).
fn safe_flags(
    st: &ComputedStyle,
    container: &ferrite_css::computed::FlexGridGroup,
) -> (bool, bool) {
    let fg = &st.flex_grid;
    let j = if fg.justify_self == Align::Auto {
        container.justify_items_safe
    } else {
        fg.justify_self_safe
    };
    let a = if fg.align_self == Align::Auto {
        container.align_items_safe
    } else {
        fg.align_self_safe
    };
    (j, a)
}

/// A grid container's items and their placement.
struct Grid {
    cols: AxisTemplate,
    rows: AxisTemplate,
    /// In-flow items in order-modified document order (§6.3).
    items: Vec<Item>,
    /// Absolutely positioned children, in document order.
    abspos: Vec<BoxId>,
    placement: Placement,
}

/// `grid-template-areas`: per axis, the number of tracks and the areas'
/// (name, start line, end line).
type AreaLines = (usize, Vec<(Arc<str>, i32, i32)>);

fn template_areas(st: &ComputedStyle) -> (AreaLines, AreaLines) {
    let Some(rows) = &st.flex_grid.grid_template_areas else {
        return ((0, Vec::new()), (0, Vec::new()));
    };
    let n_rows = rows.len();
    let n_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    // name → (row0, row1, col0, col1)
    let mut found: Vec<(Arc<str>, usize, usize, usize, usize)> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let Some(name) = cell else { continue };
            match found.iter_mut().find(|f| f.0 == *name) {
                Some(f) => {
                    f.1 = f.1.min(r);
                    f.2 = f.2.max(r + 1);
                    f.3 = f.3.min(c);
                    f.4 = f.4.max(c + 1);
                }
                None => found.push((name.clone(), r, r + 1, c, c + 1)),
            }
        }
    }
    let line = |v: usize| i32::try_from(v).unwrap_or(template::MAX_LINE);
    let row_areas = found
        .iter()
        .map(|f| (f.0.clone(), line(f.1), line(f.2)))
        .collect();
    let col_areas = found
        .iter()
        .map(|f| (f.0.clone(), line(f.3), line(f.4)))
        .collect();
    ((n_rows, row_areas), (n_cols, col_areas))
}

/// The track list of one axis of a container that is not a subgrid in it.
fn own_template(t: &GridTemplate) -> &GridTemplate {
    match t {
        GridTemplate::Subgrid(_) => &GridTemplate::None,
        t => t,
    }
}

fn resolve_self(
    v: Align,
    items: Align,
    inline_axis: bool,
    container_rtl: bool,
    item_rtl: bool,
    normal_is_start: bool,
) -> SelfAlign {
    let v = if v == Align::Auto { items } else { v };
    match v {
        Align::Normal | Align::Auto => {
            if normal_is_start {
                SelfAlign::Start
            } else {
                SelfAlign::Stretch
            }
        }
        Align::Stretch => SelfAlign::Stretch,
        Align::Start | Align::FlexStart => SelfAlign::Start,
        Align::End | Align::FlexEnd => SelfAlign::End,
        Align::Center => SelfAlign::Center,
        Align::SelfStart | Align::SelfEnd => {
            let start = v == Align::SelfStart;
            if inline_axis && container_rtl != item_rtl {
                if start {
                    SelfAlign::End
                } else {
                    SelfAlign::Start
                }
            } else if start {
                SelfAlign::Start
            } else {
                SelfAlign::End
            }
        }
        Align::Left | Align::Right if inline_axis => {
            if (v == Align::Left) != container_rtl {
                SelfAlign::Start
            } else {
                SelfAlign::End
            }
        }
        // Baseline alignment in the inline axis needs vertical baselines.
        Align::Baseline if inline_axis => SelfAlign::Start,
        Align::LastBaseline if inline_axis => SelfAlign::End,
        Align::Baseline => SelfAlign::Baseline,
        Align::LastBaseline => SelfAlign::LastBaseline,
        _ => SelfAlign::Start,
    }
}

/// Does `normal` self-alignment behave as `start` for this item, in the
/// inline and in the block axis (Grid 2 §6.2 "Grid Item Sizing", Box
/// Alignment 3 §6.1)? Replaced elements: in both. A non-replaced box with
/// a preferred aspect ratio is sized as a block-level box (CSS Sizing 4
/// §5.1): with an `auto` height it fills its area in the inline axis (an
/// `auto` width is stretch-fit, so an empty box is not zero wide) and its
/// height follows from the ratio; with a definite height its width follows
/// from the ratio (`start`). Its height is never stretched over the ratio.
fn normal_is_start(l: &Layouter<'_>, id: BoxId) -> (bool, bool) {
    let b = l.b(id);
    if matches!(b.kind, BoxKind::Replaced(_)) {
        (true, true)
    } else if b.style.box_.aspect_ratio.is_some() {
        (matches!(b.style.box_.height, Size::Length(_)), true)
    } else {
        (false, false)
    }
}

fn build_grid(
    l: &mut Layouter<'_>,
    id: BoxId,
    col_space: RepeatSpace,
    row_space: RepeatSpace,
) -> Grid {
    let b = l.b(id);
    let st = b.style.clone();
    let fg = &st.flex_grid;
    let ((n_area_rows, row_areas), (n_area_cols, col_areas)) = template_areas(&st);
    // A subgrid's explicit grid in a subgridded axis is the parent tracks
    // it spans, with the parent's line names (§9).
    let (sub_c, sub_r) = subgrid::flags(l, id);
    let input = if sub_c || sub_r {
        subgrid::input(l, id)
    } else {
        None
    };
    let sub_cols = input
        .as_ref()
        .and_then(|i| i.cols.as_ref())
        .filter(|_| sub_c);
    let sub_rows = input
        .as_ref()
        .and_then(|i| i.rows.as_ref())
        .filter(|_| sub_r);
    // A subgrid's own template areas and `<line-name-list>` still name its
    // lines, in addition to the inherited names (§7.2, §7.3.2, §9).
    let own_names = |a: &subgrid::SubgridAxis, areas: &[(Arc<str>, i32, i32)], t: &GridTemplate| {
        let n = i32::try_from(a.count).unwrap_or(template::MAX_LINE);
        let mut names = a.names.clone();
        for (name, s, e) in areas {
            names.push((Arc::from(format!("{name}-start")), (*s).min(n)));
            names.push((Arc::from(format!("{name}-end")), (*e).min(n)));
        }
        names.extend(subgrid::own_line_names(t, a.count));
        names
    };
    let cols = match sub_cols {
        Some(a) => AxisTemplate::subgrid(
            a.count,
            &own_names(a, &col_areas, &fg.grid_template_columns),
        ),
        None => AxisTemplate::new(
            own_template(&fg.grid_template_columns),
            n_area_cols,
            &col_areas,
            &fg.grid_auto_columns,
            col_space,
        ),
    };
    let rows = match sub_rows {
        Some(a) => {
            AxisTemplate::subgrid(a.count, &own_names(a, &row_areas, &fg.grid_template_rows))
        }
        None => AxisTemplate::new(
            own_template(&fg.grid_template_rows),
            n_area_rows,
            &row_areas,
            &fg.grid_auto_rows,
            row_space,
        ),
    };
    let rtl = st.inherited.direction == Direction::Rtl;
    let mut order: Vec<(i32, usize, BoxId)> = Vec::with_capacity(b.children.len());
    let mut abspos = Vec::new();
    for (i, &c) in b.children.iter().enumerate() {
        let cb = l.b(c);
        match cb.outer {
            Outer::Abspos => abspos.push(c),
            Outer::OutsideMarker => {}
            _ => order.push((cb.style.flex_grid.order, i, c)),
        }
    }
    order.sort_by_key(|&(o, i, _)| (o, i));
    let inputs: Vec<PlaceInput> = order
        .iter()
        .map(|&(_, _, c)| {
            // A subgrid with an automatic span takes its span from its
            // `<line-name-list>` (§9).
            let (sc, sr) = subgrid::flags(l, c);
            let s = &l.b(c).style.flex_grid;
            let span_c = if sc {
                subgrid::auto_span(&s.grid_template_columns)
            } else {
                1
            };
            let span_r = if sr {
                subgrid::auto_span(&s.grid_template_rows)
            } else {
                1
            };
            let col =
                placement::resolve_axis(&cols, &s.grid_column_start, &s.grid_column_end, span_c);
            let row = placement::resolve_axis(&rows, &s.grid_row_start, &s.grid_row_end, span_r);
            // Subgridded axes have no implicit tracks: lines past the
            // explicit grid are clamped into it before auto-placement (§9).
            PlaceInput {
                col: sub_cols.map_or(col, |a| placement::clamp_to(col, a.count)),
                row: sub_rows.map_or(row, |a| placement::clamp_to(row, a.count)),
            }
        })
        .collect();
    let mut placement = placement::place(&inputs, &cols, &rows, fg.grid_auto_flow);
    // No implicit tracks in subgridded axes: areas are clamped into the
    // explicit grid (§9).
    if let Some(a) = sub_cols {
        clamp_areas(&mut placement, a.count, true);
    }
    if let Some(a) = sub_rows {
        clamp_areas(&mut placement, a.count, false);
    }
    let items: Vec<Item> = order
        .iter()
        .zip(&placement.areas)
        .map(|(&(_, _, c), &area)| {
            let cs = l.b(c).style.clone();
            let (start_inline, start_block) = normal_is_start(l, c);
            let item_rtl = cs.inherited.direction == Direction::Rtl;
            let (justify_safe, align_safe) = safe_flags(&cs, fg);
            Item {
                id: c,
                justify_safe,
                align_safe,
                replaced: matches!(l.b(c).kind, BoxKind::Replaced(_)),
                justify: resolve_self(
                    cs.flex_grid.justify_self,
                    fg.justify_items,
                    true,
                    rtl,
                    item_rtl,
                    start_inline,
                ),
                align: resolve_self(
                    cs.flex_grid.align_self,
                    fg.align_items,
                    false,
                    rtl,
                    item_rtl,
                    start_block,
                ),
                style: cs,
                area,
            }
        })
        .collect();
    // Hand child subgrids their span and inherited line names.
    for it in &items {
        let (c, r) = subgrid::flags(l, it.id);
        if !(c || r) {
            continue;
        }
        let axis = |t: &AxisTemplate, span: (usize, usize), origin: i32, gap: f32| {
            let count = span.1.saturating_sub(span.0).max(1);
            let from = i32::try_from(span.0).unwrap_or(template::MAX_LINE) + origin;
            subgrid::SubgridAxis {
                count,
                names: t.names_in(from, count),
                parent_gap: gap,
                layout: None,
                baselines: None,
            }
        };
        let mut ci = c.then(|| axis(&cols, it.area.col, placement.col_origin, col_space.gap));
        // A subgrid of the opposite direction numbers the lines backwards.
        if (it.style.inherited.direction == Direction::Rtl) != rtl
            && let Some(a) = &mut ci
        {
            let n = i32::try_from(a.count).unwrap_or(template::MAX_LINE);
            for (_, line) in &mut a.names {
                *line = n - *line;
            }
        }
        let ri = r.then(|| axis(&rows, it.area.row, placement.row_origin, row_space.gap));
        subgrid::update_input(l, it.id, |i| {
            i.cols = ci;
            i.rows = ri;
        });
    }
    Grid {
        cols,
        rows,
        items,
        abspos,
        placement,
    }
}

/// Clamp every area into the first `n` tracks of one axis (a subgrid's
/// explicit grid), as for overly large grids (§9, §5.4).
fn clamp_areas(p: &mut Placement, n: usize, cols: bool) {
    let n = n.max(1);
    let origin = if cols { p.col_origin } else { p.row_origin };
    let n_i = i32::try_from(n).unwrap_or(template::MAX_LINE);
    for a in &mut p.areas {
        let (s, e) = if cols { a.col } else { a.row };
        let to_explicit = |v: usize| i32::try_from(v).unwrap_or(template::MAX_LINE) + origin;
        let s = to_explicit(s).clamp(0, n_i - 1);
        let e = to_explicit(e).clamp(s + 1, n_i);
        let r = (
            usize::try_from(s).unwrap_or(0),
            usize::try_from(e).unwrap_or(1),
        );
        if cols {
            a.col = r;
        } else {
            a.row = r;
        }
    }
    if cols {
        p.col_origin = 0;
        p.cols = n;
    } else {
        p.row_origin = 0;
        p.rows = n;
    }
}

/// Resolve one track size into min/max track sizing functions against
/// `basis` (percentages of an indefinite basis behave as `auto`, §7.2.1).
fn track_fns(ts: &TrackSize, basis: Option<f32>) -> (MinFn, MaxFn) {
    let min = |b: &TrackBreadth| match b {
        TrackBreadth::Length(l) => {
            lp_opt(l, basis).map_or(MinFn::Auto, |v| MinFn::Fixed(non_neg(v)))
        }
        TrackBreadth::MinContent => MinFn::MinContent,
        TrackBreadth::MaxContent => MinFn::MaxContent,
        // A flexible minimum is invalid; `<flex>` alone is
        // `minmax(auto, <flex>)`.
        TrackBreadth::Fr(_) | TrackBreadth::Auto => MinFn::Auto,
    };
    let max = |b: &TrackBreadth| match b {
        TrackBreadth::Length(l) => {
            lp_opt(l, basis).map_or(MaxFn::Auto, |v| MaxFn::Fixed(non_neg(v)))
        }
        TrackBreadth::Fr(f) => MaxFn::Flex(if f.is_finite() { f.max(0.0) } else { 0.0 }),
        TrackBreadth::MinContent => MaxFn::MinContent,
        TrackBreadth::MaxContent => MaxFn::MaxContent,
        TrackBreadth::Auto => MaxFn::Auto,
    };
    match ts {
        TrackSize::Breadth(b) => (min(b), max(b)),
        TrackSize::MinMax(a, b) => (min(a), max(b)),
        TrackSize::FitContent(l) => (
            MinFn::Auto,
            MaxFn::FitContent(lp_opt(l, basis).map_or(f32::INFINITY, non_neg)),
        ),
    }
}

/// Tracks of one axis of the implicit grid, with empty `auto-fit` tracks
/// collapsed (§7.2.3.2).
fn make_tracks(
    t: &AxisTemplate,
    origin: i32,
    count: usize,
    basis: Option<f32>,
    used: &[bool],
) -> Vec<Track> {
    (0..count)
        .map(|i| {
            let explicit = i32::try_from(i).unwrap_or(template::MAX_LINE) + origin;
            if let Some((s, e)) = t.auto_fit
                && explicit >= s
                && explicit < e
                && !used.get(i).copied().unwrap_or(false)
            {
                return Track::collapsed();
            }
            let (min, max) = track_fns(t.track(explicit), basis);
            Track::new(min, max)
        })
        .collect()
}

/// Which tracks hold an item (for `auto-fit` collapsing).
fn used_tracks(items: &[Item], count: usize, col: bool) -> Vec<bool> {
    let mut used = vec![false; count];
    for it in items {
        let (s, e) = if col { it.area.col } else { it.area.row };
        for u in used.iter_mut().take(e).skip(s) {
            *u = true;
        }
    }
    used
}

/// Does any track of the axis have a percentage sizing function?
fn has_percent_tracks(t: &AxisTemplate, origin: i32, count: usize) -> bool {
    let pct = |b: &TrackBreadth| matches!(b, TrackBreadth::Length(l) if l.has_percentage());
    (0..count).any(|i| {
        let explicit = i32::try_from(i).unwrap_or(template::MAX_LINE) + origin;
        match t.track(explicit) {
            TrackSize::Breadth(b) => pct(b),
            TrackSize::MinMax(a, b) => pct(a) || pct(b),
            TrackSize::FitContent(l) => l.has_percentage(),
        }
    })
}

/// A gutter size (§11.1, Box Alignment 3 §8.1): `normal` is 0 for grids;
/// percentages of an indefinite basis resolve against 0 (the fixed part of
/// a `calc()` remains) until the size is known.
fn gap(g: &Gap, basis: Option<f32>) -> f32 {
    match g {
        Gap::Normal => 0.0,
        Gap::Length(l) => non_neg(lp_opt(l, basis).unwrap_or_else(|| style::lp(l, 0.0))),
    }
}

fn report_unsupported(st: &ComputedStyle) {
    if st.inherited.writing_mode != WritingMode::HorizontalTb {
        compat::report(
            CompatArea::Layout,
            "grid in a vertical writing mode",
            "laid out as horizontal-tb",
        );
    }
}

// ----------------------------------------------------------------------
// Item contributions (§6.6, §12.5)
// ----------------------------------------------------------------------

/// Does the automatic minimum size apply to an item spanning `ts` (§6.6)?
fn auto_min_applies(scroll: bool, ts: &[Track]) -> bool {
    !scroll
        && ts.iter().any(|t| t.min == MinFn::Auto)
        && (ts.len() <= 1 || !ts.iter().any(Track::is_flex))
}

/// The stretch fit into the spanned tracks' fixed maximums (§6.6), when
/// every spanned track has a fixed max track sizing function.
fn fixed_max_span(ts: &[Track], gap: f32) -> Option<f32> {
    let mut sum = 0.0f32;
    for t in ts {
        match t.max {
            MaxFn::Fixed(v) => sum += v,
            _ => return None,
        }
    }
    Some(sum + gap * ts.len().saturating_sub(1) as f32)
}

/// Column-axis contributions of an item.
fn column_contribution(
    l: &mut Layouter<'_>,
    it: &Item,
    tracks: &[Track],
    gap: f32,
) -> Contribution {
    let st = &it.style;
    let (s, e) = it.area.col;
    let ts = tracks.get(s..e).unwrap_or(&[]);
    let m = margins(st, 0.0);
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    let pbh = pb_h(&padding(st, 0.0), &border(st));
    let i = l.intrinsic(it.id);
    // Keyword sizes (CSS Sizing 3 §3.2): the min-/max-content
    // contributions follow the preferred size, floored by `min-width` and
    // capped by `max-width`.
    let (mut min_c, mut max_c) = match &st.box_.width {
        Size::MinContent => (i.min, i.min),
        Size::MaxContent => (i.max, i.max),
        _ => (i.min, i.max),
    };
    let cap = match &st.box_.max_width {
        MaxSize::MinContent => Some(i.min),
        MaxSize::MaxContent => Some(i.max),
        _ => None,
    };
    let floor = match &st.box_.min_width {
        Size::MinContent | Size::FitContent(_) => Some(i.min),
        Size::MaxContent => Some(i.max),
        _ => None,
    };
    if let Some(c) = cap {
        min_c = min_c.min(c);
        max_c = max_c.min(c);
    }
    if let Some(f) = floor {
        min_c = min_c.max(f);
        max_c = max_c.max(f);
    }
    let behaves_auto = match &st.box_.width {
        Size::Auto | Size::Stretch => true,
        Size::Length(l) => l.has_percentage(),
        _ => false,
    };
    let minimum = if behaves_auto {
        // The outer size with the used minimum size as the preferred size
        // (§12.5 "minimum contribution").
        match &st.box_.min_width {
            Size::Length(lv) if !lv.has_percentage() => {
                to_content(st, lv.resolve(0.0), pbh) + pbh + mh
            }
            Size::Auto => {
                let scroll = st.box_.overflow_x.is_scrollable();
                if auto_min_applies(scroll, ts) {
                    // Content-based minimum: the content size suggestion,
                    // capped by `max-width` and, across fixed tracks, by
                    // the area (§6.6).
                    let mut v = i.min;
                    if let MaxSize::Length(lv) = &st.box_.max_width
                        && !lv.has_percentage()
                    {
                        v = v.min(to_content(st, lv.resolve(0.0), pbh) + pbh);
                    }
                    if let Some(c) = cap {
                        v = v.min(c);
                    }
                    if let Some(cap) = fixed_max_span(ts, gap) {
                        v = v.min(non_neg(cap - mh));
                    }
                    non_neg(v).max(pbh) + mh
                } else {
                    pbh + mh
                }
            }
            Size::MinContent | Size::FitContent(_) => i.min + mh,
            Size::MaxContent => i.max + mh,
            _ => pbh + mh,
        }
    } else {
        min_c + mh
    };
    Contribution {
        start: s,
        end: e,
        min_content: non_neg(min_c + mh),
        max_content: non_neg(max_c.max(min_c) + mh),
        minimum: non_neg(minimum),
    }
}

/// Logical extent of the tracks of one axis after alignment.
#[derive(Clone, Debug, Default)]
struct AxisLayout {
    /// Start of each track from the content-box start edge.
    pos: Vec<f32>,
    size: Vec<f32>,
}

impl AxisLayout {
    fn new(tracks: &[Track], gap: f32, offset: f32, extra: f32) -> Self {
        let mut pos = Vec::with_capacity(tracks.len());
        let mut size = Vec::with_capacity(tracks.len());
        let mut p = offset;
        let mut first = true;
        for t in tracks {
            if t.collapsed {
                pos.push(p);
                size.push(0.0);
                continue;
            }
            if !first {
                p += gap + extra;
            }
            first = false;
            pos.push(clamp_len(p));
            size.push(t.base);
            p += t.base;
        }
        AxisLayout { pos, size }
    }

    /// Start and size of the area spanning tracks `[s, e)`.
    fn span(&self, (s, e): (usize, usize)) -> (f32, f32) {
        let (Some(&a), Some(&ep), Some(&es)) = (
            self.pos.get(s),
            self.pos.get(e.saturating_sub(1)),
            self.size.get(e.saturating_sub(1)),
        ) else {
            return (0.0, 0.0);
        };
        (a, non_neg(ep + es - a))
    }

    /// Position of the start edge of line `i` (for abspos areas): the
    /// start of track `i`, or the end of the last track.
    fn line_start(&self, i: usize) -> f32 {
        match self.pos.get(i) {
            Some(&p) => p,
            None => self.end(),
        }
    }

    /// Position of the end edge of line `i`: the end of track `i - 1`.
    fn line_end(&self, i: usize) -> f32 {
        if i == 0 {
            return self.pos.first().copied().unwrap_or(0.0);
        }
        match (self.pos.get(i - 1), self.size.get(i - 1)) {
            (Some(&p), Some(&s)) => p + s,
            _ => self.end(),
        }
    }

    fn end(&self) -> f32 {
        match (self.pos.last(), self.size.last()) {
            (Some(&p), Some(&s)) => p + s,
            _ => 0.0,
        }
    }
}

/// Content distribution offset and extra gutter (Box Alignment 3 §5.1)
/// for `free` space over `n` (non-collapsed) tracks. With `safe` (§4.4),
/// overflowing tracks are aligned as `start`.
fn content_distribution(
    a: Align,
    safe: bool,
    free: f32,
    n: usize,
    inline_axis: bool,
    rtl: bool,
) -> (f32, f32) {
    let n = n.max(1);
    if safe && free < 0.0 {
        return (0.0, 0.0);
    }
    match a {
        Align::End | Align::FlexEnd | Align::LastBaseline => (free, 0.0),
        Align::Center => (free / 2.0, 0.0),
        Align::Left if inline_axis && rtl => (free, 0.0),
        Align::Right if inline_axis && !rtl => (free, 0.0),
        Align::SpaceBetween if free > 0.0 && n > 1 => (0.0, free / (n - 1) as f32),
        Align::SpaceAround if free > 0.0 => (free / n as f32 / 2.0, free / n as f32),
        Align::SpaceEvenly if free > 0.0 => {
            let s = free / (n + 1) as f32;
            (s, s)
        }
        // Normal/stretch (auto tracks already stretched), start, and the
        // fallbacks of the distributed values with no positive free space.
        _ => (0.0, 0.0),
    }
}

/// Offset of a box of outer size `outer` in an area of size `size`
/// (self-alignment; unsafe by default as in Blink, and with `safe` an
/// overflowing box is aligned as `start`, Box Alignment 3 §4.4).
fn self_offset(a: SelfAlign, safe: bool, size: f32, outer: f32) -> f32 {
    let free = size - outer;
    if safe && free < 0.0 {
        return 0.0;
    }
    match a {
        SelfAlign::End | SelfAlign::LastBaseline => free,
        SelfAlign::Center => free / 2.0,
        _ => 0.0,
    }
}

// ----------------------------------------------------------------------
// Entry points
// ----------------------------------------------------------------------

/// Column contributions of the items of `grid` (§12.1 step 1), with the
/// items of column subgrids standing in for them (§9).
fn column_contributions(
    l: &mut Layouter<'_>,
    grid: &Grid,
    tracks: &[Track],
    col_gap: f32,
    available: Option<f32>,
    rtl: bool,
    rows: Option<(&[Track], f32)>,
) -> Vec<Contribution> {
    let mut out = Vec::with_capacity(grid.items.len());
    for it in &grid.items {
        if subgrid::flags(l, it.id).0 {
            let x = (0.0, 0.0);
            subgrid::collect_cols(l, it, tracks, col_gap, col_gap, rtl, x, &mut out, 0);
            continue;
        }
        let mut c = column_contribution(l, it, tracks, col_gap);
        // A definite height transfers through a preferred aspect ratio.
        if let Some((rt, rg)) = rows
            && let Some(w) = ratio::transferred_width(
                l,
                it,
                rt.get(it.area.row.0..it.area.row.1).unwrap_or(&[]),
                rg,
            )
        {
            let m = margins(&it.style, 0.0);
            let v = non_neg(w + m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0));
            c.min_content = v;
            c.max_content = v;
            c.minimum = c.minimum.min(v);
        }
        // An "infinite" max-content width (a table with 100% columns; CSS
        // Tables 3 leaves it undefined) behaves as the available space, as
        // in shrink-to-fit sizing.
        if c.max_content >= INFINITE_CONTRIBUTION
            && let Some(a) = available
        {
            c.max_content = c.min_content.max(a);
        }
        out.push(c);
    }
    out
}

/// Size the columns of `grid` (container style `st`) for a content width
/// (`None`: under `constraint`), and align them (`justify-content`).
fn size_columns(
    l: &mut Layouter<'_>,
    st: &ComputedStyle,
    grid: &Grid,
    available: Option<f32>,
    col_gap: f32,
    constraint: Constraint,
    rows: Option<(&[Track], f32)>,
) -> (Vec<Track>, AxisLayout) {
    let fg = &st.flex_grid;
    let used = used_tracks(&grid.items, grid.placement.cols, true);
    let mut cols = make_tracks(
        &grid.cols,
        grid.placement.col_origin,
        grid.placement.cols,
        available,
        &used,
    );
    let rtl = st.inherited.direction == Direction::Rtl;
    let contribs = column_contributions(l, grid, &cols, col_gap, available, rtl, rows);
    sizing::size_tracks(
        &mut cols,
        &contribs,
        &Params {
            gap: col_gap,
            available,
            constraint,
            stretch_auto: matches!(fg.justify_content, Align::Normal | Align::Stretch),
            min_size: None,
            max_size: None,
        },
    );
    let (off, extra) = match available {
        Some(w) => {
            let n = cols.iter().filter(|t| !t.collapsed).count();
            let free = w - sizing::grid_size(&cols, col_gap);
            content_distribution(
                fg.justify_content,
                fg.justify_content_safe,
                free,
                n,
                true,
                rtl,
            )
        }
        None => (0.0, 0.0),
    };
    let layout = AxisLayout::new(&cols, col_gap, off, extra);
    (cols, layout)
}

/// Min-content and max-content content sizes of the grid container `id`
/// (§5.2: the grid sizing algorithm under min-/max-content constraints),
/// or `None` to use the block-container computation.
pub(crate) fn intrinsic_content(l: &mut Layouter<'_>, id: BoxId) -> Option<IntrinsicSizes> {
    let b = l.b(id);
    if matches!(
        b.kind,
        BoxKind::Block {
            inline_content: true
        }
    ) && !b.children.is_empty()
    {
        return None;
    }
    let st = b.style.clone();
    let fg = &st.flex_grid;
    let pbh = pb_h(&padding(&st, 0.0), &border(&st));
    let fixed = |s: &Size| match s {
        Size::Length(lv) if !lv.has_percentage() => Some(to_content(&st, lv.resolve(0.0), pbh)),
        _ => None,
    };
    let max_w = match &st.box_.max_width {
        MaxSize::Length(lv) if !lv.has_percentage() => Some(to_content(&st, lv.resolve(0.0), pbh)),
        _ => None,
    };
    let sub_c = subgrid::flags(l, id).0;
    let parent_gap = subgrid::input(l, id)
        .and_then(|i| i.cols)
        .filter(|_| sub_c)
        .map(|a| a.parent_gap);
    let col_gap = match parent_gap {
        Some(pg) => subgrid::effective_gap(&fg.column_gap, pg, None),
        None => gap(&fg.column_gap, None),
    };
    let grid = build_grid(
        l,
        id,
        RepeatSpace {
            size: None,
            max: max_w,
            min: fixed(&st.box_.min_width),
            gap: col_gap,
        },
        RepeatSpace {
            gap: gap(&fg.row_gap, None),
            ..RepeatSpace::default()
        },
    );
    let used_r = used_tracks(&grid.items, grid.placement.rows, false);
    let rows = make_tracks(
        &grid.rows,
        grid.placement.row_origin,
        grid.placement.rows,
        None,
        &used_r,
    );
    let hint = Some((rows.as_slice(), gap(&fg.row_gap, None)));
    let (min_t, _) = size_columns(l, &st, &grid, None, col_gap, Constraint::MinContent, hint);
    let (max_t, _) = size_columns(l, &st, &grid, None, col_gap, Constraint::MaxContent, hint);
    let min = sizing::grid_size(&min_t, col_gap);
    let max = sizing::grid_size(&max_t, col_gap);
    Some(IntrinsicSizes {
        min: non_neg(min),
        max: non_neg(max.max(min)),
    })
}

/// Per-item results of the final layout.
struct Final {
    out: BoxOutput,
    /// Border-box origin relative to the container's border box, before
    /// the item's relative offset.
    origin: Point,
    /// The used margins: the fragment's, with `auto` margins solved
    /// (the item is laid out with an exact size, where they are 0).
    margin: SideOffsets,
}

/// Lay out the grid container `id` (border box at the origin), per grid
/// item placement (§8) and the grid sizing algorithm (§12). Same contract
/// as `Layouter::layout_independent`.
pub(crate) fn layout_grid_container(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    let b = l.b(id);
    if matches!(
        b.kind,
        BoxKind::Block {
            inline_content: true
        }
    ) && !b.children.is_empty()
    {
        // Not produced by the box tree builder for grid containers; keep
        // the block behaviour rather than drop content.
        return l.layout_block_root(id, cb, mode, forced_height);
    }
    let st = b.style.clone();
    report_unsupported(&st);
    let fg = st.flex_grid.clone();
    let g = l.geometry(id, cb, mode);
    let pbv = pb_v(&g.padding, &g.border);
    let pbh = pb_h(&g.padding, &g.border);
    let content_w = g.content_width;
    let def_h: Option<f32> = match forced_height {
        Some(f) => Some(non_neg(f - pbv)),
        None => g
            .height
            .map(|h| clamp_min_max(h, g.min_height, g.max_height)),
    };
    let rtl = st.inherited.direction == Direction::Rtl;
    // A subgrid takes its tracks (and, for `normal` gaps, its gutters)
    // from its parent in subgridded axes (§9).
    let (sub_c, sub_r) = subgrid::flags(l, id);
    let sub_in = if sub_c || sub_r {
        subgrid::input(l, id)
    } else {
        None
    };
    let sub_cols = sub_in
        .as_ref()
        .and_then(|i| i.cols.clone())
        .filter(|_| sub_c);
    let sub_rows = sub_in
        .as_ref()
        .and_then(|i| i.rows.clone())
        .filter(|_| sub_r);
    let sub_counts = (
        sub_cols.as_ref().map(|a| a.count),
        sub_rows.as_ref().map(|a| a.count),
    );
    let col_gap = match &sub_cols {
        Some(a) => subgrid::effective_gap(&fg.column_gap, a.parent_gap, Some(content_w)),
        None => gap(&fg.column_gap, Some(content_w)),
    };
    let row_gap = match &sub_rows {
        Some(a) => subgrid::effective_gap(&fg.row_gap, a.parent_gap, def_h),
        None => gap(&fg.row_gap, def_h),
    };
    let min_h = (g.min_height > 0.0).then_some(g.min_height);
    let grid = build_grid(
        l,
        id,
        RepeatSpace {
            size: Some(content_w),
            max: None,
            min: None,
            gap: col_gap,
        },
        RepeatSpace {
            size: def_h,
            max: if def_h.is_none() { g.max_height } else { None },
            min: if def_h.is_none() { min_h } else { None },
            gap: row_gap,
        },
    );

    // §12.1 step 1: columns.
    let col_layout = match sub_cols.and_then(|a| a.layout) {
        Some(lay) => lay,
        None => {
            let used_r = used_tracks(&grid.items, grid.placement.rows, false);
            let rows0 = make_tracks(
                &grid.rows,
                grid.placement.row_origin,
                grid.placement.rows,
                def_h,
                &used_r,
            );
            let hint = Some((rows0.as_slice(), row_gap));
            size_columns(
                l,
                &st,
                &grid,
                Some(content_w),
                col_gap,
                Constraint::None,
                hint,
            )
            .1
        }
    };
    // Column subgrids among the items see these tracks.
    for it in &grid.items {
        if subgrid::flags(l, it.id).0 {
            subgrid::item_columns(l, it, &col_layout, col_gap, rtl);
        }
    }
    let Grid {
        items,
        abspos,
        placement: pl,
        cols: col_t,
        rows: row_t,
    } = grid;

    // §12.1 step 2: rows, measuring every item at its column area width;
    // row subgrids act as empty items and their items stand in (§9).
    let used_r = used_tracks(&items, pl.rows, false);
    let mut rows = make_tracks(&row_t, pl.row_origin, pl.rows, def_h, &used_r);
    let mut items = items;
    exclude_cyclic_baselines(&mut items, &rows, &st, def_h.is_some());
    let sub_rows_baselines = sub_rows.as_ref().and_then(|a| a.baselines.clone());
    let given_rows = sub_rows.and_then(|a| a.layout);
    let mut measured: Vec<Option<BoxOutput>> = Vec::with_capacity(items.len());
    let mut sub_contribs: Vec<Contribution> = Vec::new();
    let mut sub_baselines: Vec<subgrid::SubBaseline> = Vec::new();
    if given_rows.is_none() {
        for it in &items {
            if subgrid::flags(l, it.id).1 {
                let sub_cols = subgrid::item_columns(l, it, &col_layout, col_gap, rtl);
                subgrid::collect_rows(
                    l,
                    it,
                    &sub_cols,
                    &rows,
                    row_gap,
                    row_gap,
                    (0.0, 0.0),
                    &mut sub_contribs,
                    &mut sub_baselines,
                    0,
                );
                measured.push(None);
                continue;
            }
            let (_, area_w) = col_layout.span(it.area.col);
            let (mode, forced) = item_inputs(l, it, area_w, None);
            let out = layout_item(
                l,
                it.id,
                Cb {
                    width: area_w,
                    height: None,
                },
                mode,
                forced,
            );
            measured.push(Some(out));
        }
    }
    // Baseline-sharing groups: seeded by the parent when this is a row
    // subgrid, and by the items of row subgrids among the items (§9).
    let mut seed = BaselineGroups::default();
    if let Some(b) = sub_rows_baselines {
        seed = b;
    }
    for b in &sub_baselines {
        seed.add(b);
    }
    let mut measure_groups = seed.clone();
    let shims = baseline_shims(&items, &measured, &mut measure_groups);
    for b in &sub_baselines {
        if let Some(c) = sub_contribs.get_mut(b.contribution) {
            let shim = measure_groups.shim(b);
            c.min_content += shim;
            c.max_content += shim;
            c.minimum += shim;
        }
    }
    let row_contribs_for = |rows: &[Track], row_gap: f32| -> Vec<Contribution> {
        let mut v: Vec<Contribution> = items
            .iter()
            .zip(&measured)
            .zip(&shims)
            .filter_map(|((it, out), &shim)| {
                out.as_ref()
                    .map(|o| row_contribution(it, o, shim, rows, row_gap))
            })
            .collect();
        v.extend(sub_contribs.iter().copied());
        v
    };
    let mut rows_total;
    let content_h;
    let row_layout = if let Some(lay) = given_rows {
        rows_total = lay.end();
        content_h = def_h.unwrap_or(rows_total);
        lay
    } else {
        let contribs = row_contribs_for(&rows, row_gap);
        sizing::size_tracks(
            &mut rows,
            &contribs,
            &Params {
                gap: row_gap,
                available: def_h,
                constraint: Constraint::None,
                stretch_auto: matches!(fg.align_content, Align::Normal | Align::Stretch),
                min_size: if def_h.is_none() { min_h } else { None },
                max_size: if def_h.is_none() { g.max_height } else { None },
            },
        );
        rows_total = sizing::grid_size(&rows, row_gap);
        content_h = def_h.unwrap_or_else(|| clamp_min_max(rows_total, g.min_height, g.max_height));
        let mut row_gap = row_gap;
        if def_h.is_none()
            && (has_percent_tracks(&row_t, pl.row_origin, pl.rows)
                || rows.iter().any(Track::is_flex)
                || matches!(&fg.row_gap, Gap::Length(lv) if lv.has_percentage()))
        {
            // §7.2.1: percentages of the auto height were sized as `auto`;
            // they now resolve against the resulting height for layout.
            // Flexible rows are likewise sized again against the definite
            // height (as Blink, Gecko and WebKit do: css/css-grid/
            // layout-algorithm/flex-sizing-rows-indefinite-height*).
            row_gap = gap(&fg.row_gap, Some(content_h));
            rows = make_tracks(&row_t, pl.row_origin, pl.rows, Some(content_h), &used_r);
            let contribs = row_contribs_for(&rows, row_gap);
            sizing::size_tracks(
                &mut rows,
                &contribs,
                &Params {
                    gap: row_gap,
                    available: Some(content_h),
                    constraint: Constraint::None,
                    stretch_auto: matches!(fg.align_content, Align::Normal | Align::Stretch),
                    min_size: None,
                    max_size: None,
                },
            );
            rows_total = sizing::grid_size(&rows, row_gap);
        }
        let n_rows = rows.iter().filter(|t| !t.collapsed).count();
        let (r_off, r_extra) = content_distribution(
            fg.align_content,
            fg.align_content_safe,
            content_h - rows_total,
            n_rows,
            false,
            false,
        );
        AxisLayout::new(&rows, row_gap, r_off, r_extra)
    };
    // Row subgrids among the items see these tracks.
    for it in &items {
        if subgrid::flags(l, it.id).1 {
            let (ay, ah) = row_layout.span(it.area.row);
            let (_, aw) = col_layout.span(it.area.col);
            let (es, ee) = subgrid::edge_spacing(&it.style, false, false, aw);
            let parent_gap = row_gap;
            let sub_gap = subgrid::effective_gap(&it.style.flex_grid.row_gap, parent_gap, None);
            let half = (sub_gap - parent_gap) / 2.0;
            let lay = subgrid::sub_layout(
                &row_layout,
                it.area.row,
                (ay + es, ay + ah - ee),
                half,
                (es, ee),
                false,
            );
            // The parent's baseline groups over the subgrid's rows.
            let (base, end) = it.area.row;
            let n = end.saturating_sub(base);
            let mut bl = BaselineGroups::default();
            for k in 0..n {
                let top = if k == 0 { es } else { half };
                let bottom = if k + 1 == n { ee } else { half };
                if let Some(&a) = measure_groups.first.get(&(base + k)) {
                    bl.add_first(k, a - top);
                }
                if let Some(&d) = measure_groups.last.get(&(base + k + 1)) {
                    bl.add_last(k + 1, d - bottom);
                }
            }
            subgrid::update_input(l, it.id, |i| {
                if let Some(r) = &mut i.rows {
                    r.layout = Some(lay);
                    r.baselines = Some(bl);
                }
            });
        }
    }

    // Final layout of every item in its grid area.
    let content_left = g.border.left + g.padding.left;
    let content_top = g.border.top + g.padding.top;
    let to_phys_x = |lx: f32, w: f32| {
        if rtl {
            content_left + content_w - lx - w
        } else {
            content_left + lx
        }
    };
    let mut finals: Vec<Final> = Vec::with_capacity(items.len());
    for it in &items {
        let (ax, aw) = col_layout.span(it.area.col);
        let (ay, ah) = row_layout.span(it.area.row);
        let (mode, forced) = item_inputs(l, it, aw, Some(ah));
        let out = layout_item(
            l,
            it.id,
            Cb {
                width: aw,
                height: Some(ah),
            },
            mode,
            forced,
        );
        let bw = out.frag.border_box.width();
        // Inline axis (logical: from the inline-start edge).
        let m = margins(&it.style, aw);
        let (ms, me) = if rtl { (m[1], m[3]) } else { (m[3], m[1]) };
        let outer_w = bw + ms.unwrap_or(0.0) + me.unwrap_or(0.0);
        let free_w = aw - outer_w;
        // Auto margins absorb the free space (none when it is negative).
        let auto_share = match (ms, me) {
            (None, None) => (free_w / 2.0).max(0.0),
            _ => free_w.max(0.0),
        };
        let mut margin = out.frag.margin;
        let (start_used, end_used) = (ms.unwrap_or(auto_share), me.unwrap_or(auto_share));
        if rtl {
            (margin.right, margin.left) = (start_used, end_used);
        } else {
            (margin.left, margin.right) = (start_used, end_used);
        }
        let off_x = match (ms, me) {
            (None, None) => (free_w / 2.0).max(0.0),
            (None, Some(_)) => free_w.max(0.0),
            (Some(_), None) => 0.0,
            (Some(_), Some(_)) => self_offset(it.justify, it.justify_safe, aw, outer_w),
        };
        let lx = ax + off_x + ms.unwrap_or(0.0);
        let x = to_phys_x(lx, bw);
        finals.push(Final {
            out,
            origin: Point::new(x, content_top + ay),
            margin,
        });
    }
    // Block axis, with baseline groups (§11.4, Box Alignment 3 §9).
    let mut final_groups = seed.clone();
    let groups = baseline_groups(&items, &finals, &mut final_groups);
    for (i, it) in items.iter().enumerate() {
        let (ay, ah) = row_layout.span(it.area.row);
        let f = &finals[i];
        let bh = f.out.frag.border_box.height();
        let m = margins(&it.style, col_layout.span(it.area.col).1);
        let (mt, mb) = (m[0], m[2]);
        let outer_h = bh + mt.unwrap_or(0.0) + mb.unwrap_or(0.0);
        let free_h = ah - outer_h;
        let auto_share = match (mt, mb) {
            (None, None) => (free_h / 2.0).max(0.0),
            _ => free_h.max(0.0),
        };
        finals[i].margin.top = mt.unwrap_or(auto_share);
        finals[i].margin.bottom = mb.unwrap_or(auto_share);
        let off_y = match (mt, mb) {
            (None, None) => (free_h / 2.0).max(0.0),
            (None, Some(_)) => free_h.max(0.0),
            (Some(_), None) => 0.0,
            (Some(_), Some(_)) => match it.align {
                SelfAlign::Baseline => groups[i],
                SelfAlign::LastBaseline => free_h - groups[i],
                a => self_offset(a, it.align_safe, ah, outer_h),
            },
        };
        finals[i].origin.y = content_top + ay + off_y + mt.unwrap_or(0.0);
    }

    // The container's fragment.
    let w = content_w + pbh;
    let h = content_h + pbv;
    let positioned_cb = st.position() != Position::Static || !st.box_.transform.is_empty();
    let mut children: Vec<Fragment> = Vec::with_capacity(finals.len() + abspos.len());
    let mut origins: std::collections::HashMap<BoxId, usize> = std::collections::HashMap::new();
    for (i, f) in finals.iter().enumerate() {
        let o = Point::new(f.origin.x + f.out.rel.x, f.origin.y + f.out.rel.y);
        children.push(Fragment::Box(positioned_with_margin(
            &f.out.frag,
            o,
            f.margin,
        )));
        origins.insert(items[i].id, i);
    }
    let pad = Rect::new(
        g.border.left,
        g.border.top,
        non_neg(w - g.border.left - g.border.right),
        non_neg(h - g.border.top - g.border.bottom),
    );
    // Absolutely positioned children (§10) and the items' absolutely
    // positioned descendants, in tree order.
    let keeps_fixed = !st.box_.transform.is_empty();
    let mut remaining: Vec<Hoisted> = Vec::new();
    for &a in &l.b(id).children {
        if let Some(&i) = origins.get(&a) {
            let f = &finals[i];
            let o = Point::new(f.origin.x + f.out.rel.x, f.origin.y + f.out.rel.y);
            for hh in &f.out.hoisted {
                let hh = hh.shifted(o.x, o.y);
                if positioned_cb && (!hh.fixed || keeps_fixed) {
                    // A grid container that is the containing block of an
                    // absolutely positioned box (child or not) gives it the
                    // grid area of its placement properties (§10.1).
                    let s = l.b(hh.id).style.flex_grid.clone();
                    let area = abspos_area(
                        &col_t,
                        &row_t,
                        &pl,
                        (&s.grid_column_start, &s.grid_column_end),
                        (&s.grid_row_start, &s.grid_row_end),
                        &col_layout,
                        &row_layout,
                        pad,
                        Point::new(content_left, content_top),
                        content_w,
                        rtl,
                    );
                    let f = l.layout_abspos(hh.id, area, hh.static_pos);
                    children.push(Fragment::Box(f));
                } else {
                    remaining.push(hh);
                }
            }
            continue;
        }
        if l.b(a).outer != Outer::Abspos {
            continue;
        }
        let ast = &l.b(a).style;
        let fixed = ast.position() == Position::Fixed;
        if positioned_cb && (!fixed || keeps_fixed) {
            let s = &ast.flex_grid;
            let area = abspos_area(
                &col_t,
                &row_t,
                &pl,
                (&s.grid_column_start, &s.grid_column_end),
                (&s.grid_row_start, &s.grid_row_end),
                &col_layout,
                &row_layout,
                pad,
                Point::new(content_left, content_top),
                content_w,
                rtl,
            );
            let sp = abspos_static_position(l, a, area, &st, rtl);
            let f = l.layout_abspos(a, area, sp);
            children.push(Fragment::Box(f));
        } else {
            // §10.2: the static position is that of the sole item in an
            // area covering the content box.
            let content = Rect::new(content_left, content_top, content_w, content_h);
            let sp = abspos_static_position(l, a, content, &st, rtl);
            remaining.push(Hoisted {
                id: a,
                static_pos: sp,
                fixed,
            });
        }
    }
    let first_baseline = container_baseline(&items, &finals);
    let b = l.b(id);
    let (ox, oy) = l.used_overflow(b);
    let clip = style::clips(ox, oy);
    let scroll_id = if style::is_scroll_container(ox, oy) {
        b.node.map(|n| u64::from(n.to_u32()))
    } else {
        None
    };
    let mut scrollable_overflow = overflow_of(w, h, &g.border, &children, clip);
    if clip {
        // §5.3: the grid area (with the end padding) is scrollable overflow.
        let grid_w = col_layout.end().max(0.0);
        let grid_h = row_layout.end().max(0.0);
        let x0 = if rtl {
            content_left + content_w - grid_w - g.padding.left
        } else {
            g.border.left
        };
        let area = Rect::new(
            x0,
            g.border.top,
            grid_w + g.padding.left + g.padding.right,
            grid_h + g.padding.top + g.padding.bottom,
        );
        if area.is_finite() {
            scrollable_overflow = scrollable_overflow.union(&area);
        }
    }
    let kind = match &b.as_replaced {
        Some(r) => BoxFragmentKind::Replaced(r.clone()),
        None if b.outer == Outer::Inline => BoxFragmentKind::AtomicInline,
        None => BoxFragmentKind::Block,
    };
    let axis_used = |layout: &AxisLayout,
                     origin: i32,
                     t: &AxisTemplate,
                     template: &GridTemplate,
                     sub_count: Option<usize>| {
        let lines = sub_count.map(|n| {
            used::group_by_line(&subgrid::own_line_names(template, n), n.saturating_add(1))
        });
        let has_tracks = t.count() > 0 || sub_count.is_some() || !items.is_empty();
        used::axis_tracks(layout, origin, t.auto_repeats(), lines, has_tracks)
    };
    let tracks = GridTracks {
        columns: axis_used(
            &col_layout,
            pl.col_origin,
            &col_t,
            &fg.grid_template_columns,
            sub_counts.0,
        ),
        rows: axis_used(
            &row_layout,
            pl.row_origin,
            &row_t,
            &fg.grid_template_rows,
            sub_counts.1,
        ),
    };
    l.cache(id)
        .grid_item
        .get_or_insert_with(Default::default)
        .used
        .record((content_w, content_h), tracks);
    let frag = BoxFragment {
        node: b.node,
        pseudo: b.pseudo,
        style: st.clone(),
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
    BoxOutput {
        frag: Arc::new(frag),
        margin: g.margin,
        hoisted: remaining,
        rel: relative_offset(&st, cb),
        // Inline-level grid containers align by their first baseline
        // (CSS Inline 3 `baseline-source: auto`); inline layout reads
        // `last_baseline` for atomic inlines.
        last_baseline: first_baseline,
    }
}

/// The layout inputs of an item in an area of width `aw` and, once rows
/// are sized, height `ah`: its width mode and forced border-box height.
/// Subgrids fill their area in subgridded axes (§9); a preferred aspect
/// ratio transfers a definite size to the other axis ([`ratio`]); other
/// items follow self-alignment ([`item_inline_mode`],
/// [`item_block_stretch`]).
fn item_inputs(
    l: &mut Layouter<'_>,
    it: &Item,
    aw: f32,
    ah: Option<f32>,
) -> (WidthMode, Option<f32>) {
    let (sc, sr) = subgrid::flags(l, it.id);
    if sc || sr {
        let m = margins(&it.style, aw);
        let mode = if sc {
            WidthMode::Exact(non_neg(aw - m[1].unwrap_or(0.0) - m[3].unwrap_or(0.0)))
        } else {
            item_inline_mode(it, aw).0
        };
        let forced = match ah {
            Some(ah) if sr => Some(non_neg(ah - m[0].unwrap_or(0.0) - m[2].unwrap_or(0.0))),
            Some(ah) => item_block_stretch(it, aw, ah),
            None => None,
        };
        return (mode, forced);
    }
    if let Some((w, h)) = ratio::ratio_sizes(l, it, aw, ah) {
        return (WidthMode::Exact(w), Some(h));
    }
    let mut mode = item_inline_mode(it, aw).0;
    // A table stretched over its area takes that width (table layout
    // otherwise shrinks to fit within a `Stretch` width).
    if let (WidthMode::Stretch(bw), BoxKind::Table) = (mode, &l.b(it.id).kind) {
        mode = WidthMode::Exact(bw);
    }
    (mode, ah.and_then(|ah| item_block_stretch(it, aw, ah)))
}

/// The width mode of an item in an area of width `aw` (§11.3): stretched
/// items with an auto width fill the area, others are fit-content sized.
/// Returns the mode and whether the item is stretched.
fn item_inline_mode(it: &Item, aw: f32) -> (WidthMode, bool) {
    let st = &it.style;
    let m = margins(st, aw);
    let auto_margin = m[1].is_none() || m[3].is_none();
    let width_auto = matches!(st.box_.width, Size::Auto);
    let stretch = it.justify == SelfAlign::Stretch && width_auto && !auto_margin;
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    if it.replaced {
        if stretch {
            // Replaced elements ignore the width mode except `Exact`.
            let bd = border(st);
            let pd = padding(st, aw);
            let pbh = pb_h(&pd, &bd);
            let min_w = match &st.box_.min_width {
                Size::Length(lv) => lp_opt(lv, Some(aw)).map_or(0.0, |v| to_content(st, v, pbh)),
                _ => 0.0,
            };
            let max_w = match &st.box_.max_width {
                MaxSize::Length(lv) => lp_opt(lv, Some(aw)).map(|v| to_content(st, v, pbh)),
                _ => None,
            };
            let w = clamp_min_max(non_neg(aw - mh - pbh), min_w, max_w);
            return (WidthMode::Exact(w + pbh), true);
        }
        return (WidthMode::Shrink(aw), false);
    }
    if stretch {
        (WidthMode::Stretch(non_neg(aw - mh)), true)
    } else {
        (WidthMode::Shrink(aw), false)
    }
}

/// The forced border-box height of an item stretched in the block axis
/// (§11.4): the area height less margins, clamped by `min-`/`max-height`.
fn item_block_stretch(it: &Item, aw: f32, ah: f32) -> Option<f32> {
    let st = &it.style;
    if it.align != SelfAlign::Stretch || !matches!(st.box_.height, Size::Auto) {
        return None;
    }
    let m = margins(st, aw);
    if m[0].is_none() || m[2].is_none() {
        return None;
    }
    let bd = border(st);
    let pd = padding(st, aw);
    let pbv = pb_v(&pd, &bd);
    let min_h = match &st.box_.min_height {
        Size::Length(lv) => lp_opt(lv, Some(ah)).map_or(0.0, |v| to_content(st, v, pbv)),
        _ => 0.0,
    };
    let max_h = match &st.box_.max_height {
        MaxSize::Length(lv) => lp_opt(lv, Some(ah)).map(|v| to_content(st, v, pbv)),
        _ => None,
    };
    let content = non_neg(ah - m[0].unwrap_or(0.0) - m[2].unwrap_or(0.0) - pbv);
    Some(clamp_min_max(content, min_h, max_h) + pbv)
}

/// Items whose block size depends on an intrinsically sized row they span
/// (percentage heights, orthogonal flows) do not take part in baseline
/// alignment and use the fallback alignment instead (§11.4 "baseline
/// alignment cycles"; flexible rows count as intrinsic when the container
/// height is indefinite).
fn exclude_cyclic_baselines(
    items: &mut [Item],
    rows: &[Track],
    container: &ComputedStyle,
    definite_height: bool,
) {
    let pct = |s: &Size| matches!(s, Size::Length(l) if l.has_percentage());
    for it in items.iter_mut() {
        if !matches!(it.align, SelfAlign::Baseline | SelfAlign::LastBaseline) {
            continue;
        }
        let st = &it.style;
        let depends = pct(&st.box_.height)
            || pct(&st.box_.min_height)
            || matches!(&st.box_.max_height, MaxSize::Length(l) if l.has_percentage())
            || st.inherited.writing_mode != container.inherited.writing_mode;
        let intrinsic_row = rows
            .get(it.area.row.0..it.area.row.1)
            .unwrap_or(&[])
            .iter()
            .any(|t| {
                !matches!(t.min, MinFn::Fixed(_))
                    || matches!(
                        t.max,
                        MaxFn::MinContent | MaxFn::MaxContent | MaxFn::Auto | MaxFn::FitContent(_)
                    )
                    || (t.is_flex() && !definite_height)
            });
        if depends && intrinsic_row {
            it.align = if it.align == SelfAlign::Baseline {
                SelfAlign::Start
            } else {
                SelfAlign::End
            };
        }
    }
}

/// An item's first baseline offset from its margin-box top, and its last
/// baseline's offset from its margin-box bottom (synthesized from the
/// border box when it has none).
fn item_baselines(it: &Item, out: &BoxOutput) -> (f32, f32) {
    let _ = it;
    let h = out.frag.border_box.height();
    let (mt, mb) = (out.margin.top, out.margin.bottom);
    let first = out.frag.baseline.unwrap_or(h);
    let last = out.last_baseline.unwrap_or(h);
    (mt + first, h - last + mb)
}

/// Baseline-sharing groups (§11.4, Box Alignment 3 §9.3): items aligned to
/// their first baseline that start in the same row, and items aligned to
/// their last baseline that end in the same row. Returns, per item, the
/// shim placed before (first) or after (last) its margin box.
fn baseline_offsets(
    items: &[Item],
    outs: &[Option<&BoxOutput>],
    groups: &mut BaselineGroups,
) -> Vec<f32> {
    let BaselineGroups { first, last } = groups;
    let bl: Vec<Option<(f32, f32)>> = items
        .iter()
        .zip(outs)
        .map(|(it, o)| o.map(|o| item_baselines(it, o)))
        .collect();
    for (it, b) in items.iter().zip(&bl) {
        let Some((a, d)) = *b else { continue };
        match it.align {
            SelfAlign::Baseline => {
                let e = first.entry(it.area.row.0).or_insert(a);
                *e = e.max(a);
            }
            SelfAlign::LastBaseline => {
                let e = last.entry(it.area.row.1).or_insert(d);
                *e = e.max(d);
            }
            _ => {}
        }
    }
    items
        .iter()
        .zip(&bl)
        .map(|(it, b)| {
            let Some((a, d)) = *b else { return 0.0 };
            match it.align {
                SelfAlign::Baseline => first.get(&it.area.row.0).map_or(0.0, |m| m - a),
                SelfAlign::LastBaseline => last.get(&it.area.row.1).map_or(0.0, |m| m - d),
                _ => 0.0,
            }
        })
        .collect()
}

/// Baseline shims for row sizing (§12.5 step 1).
fn baseline_shims(
    items: &[Item],
    measured: &[Option<BoxOutput>],
    groups: &mut BaselineGroups,
) -> Vec<f32> {
    let outs: Vec<Option<&BoxOutput>> = measured.iter().map(Option::as_ref).collect();
    baseline_offsets(items, &outs, groups)
}

/// Baseline shims of the final layouts (used to position the items).
fn baseline_groups(items: &[Item], finals: &[Final], groups: &mut BaselineGroups) -> Vec<f32> {
    let outs: Vec<Option<&BoxOutput>> = finals.iter().map(|f| Some(&f.out)).collect();
    baseline_offsets(items, &outs, groups)
}

/// The shared alignment baselines of baseline-sharing groups (Box
/// Alignment 3 §9.3): the largest first-baseline offset from the top of
/// each row, by start row, and the largest last-baseline offset from the
/// bottom, by end line. Items of row subgrids join their parent's groups
/// (§9), so groups can be seeded before a grid's own items are added.
#[derive(Clone, Debug, Default)]
pub(crate) struct BaselineGroups {
    first: std::collections::HashMap<usize, f32>,
    last: std::collections::HashMap<usize, f32>,
}

impl BaselineGroups {
    fn add_first(&mut self, row: usize, a: f32) {
        let e = self.first.entry(row).or_insert(a);
        *e = e.max(a);
    }

    fn add_last(&mut self, line: usize, d: f32) {
        let e = self.last.entry(line).or_insert(d);
        *e = e.max(d);
    }

    fn add(&mut self, b: &subgrid::SubBaseline) {
        match b.kind {
            subgrid::BaselineKind::First => self.add_first(b.line, b.offset),
            subgrid::BaselineKind::Last => self.add_last(b.line, b.offset),
        }
    }

    /// The shim of a subgrid item that joined these groups.
    fn shim(&self, b: &subgrid::SubBaseline) -> f32 {
        let g = match b.kind {
            subgrid::BaselineKind::First => self.first.get(&b.line),
            subgrid::BaselineKind::Last => self.last.get(&b.line),
        };
        g.map_or(0.0, |m| non_neg(m - b.offset))
    }
}

/// Row-axis contributions of an item from its measuring layout.
fn row_contribution(
    it: &Item,
    out: &BoxOutput,
    shim: f32,
    tracks: &[Track],
    gap: f32,
) -> Contribution {
    let st = &it.style;
    let (s, e) = it.area.row;
    let ts = tracks.get(s..e).unwrap_or(&[]);
    let mv = out.margin.top + out.margin.bottom;
    let bh = out.frag.border_box.height();
    let outer = non_neg(bh + mv + shim);
    let pbv = pb_v(&out.frag.padding, &out.frag.border);
    let behaves_auto = match &st.box_.height {
        Size::Auto | Size::Stretch => true,
        Size::Length(l) => l.has_percentage(),
        _ => false,
    };
    let minimum = if behaves_auto && !it.replaced {
        match &st.box_.min_height {
            Size::Length(lv) if !lv.has_percentage() => {
                to_content(st, lv.resolve(0.0), pbv) + pbv + mv
            }
            Size::Auto => {
                let scroll = st.box_.overflow_y.is_scrollable();
                if auto_min_applies(scroll, ts) {
                    let mut v = bh;
                    if let Some(cap) = fixed_max_span(ts, gap) {
                        v = v.min(non_neg(cap - mv)).max(pbv);
                    }
                    v + mv + shim
                } else {
                    pbv + mv
                }
            }
            _ => outer,
        }
    } else {
        outer
    };
    Contribution {
        start: s,
        end: e,
        min_content: outer,
        max_content: outer,
        minimum: non_neg(minimum),
    }
}

/// The grid container's first baseline (§11.6), relative to its border
/// box: the shared baseline of the first row's baseline-aligned items, or
/// the baseline of the first item in grid order in the first row.
fn container_baseline(items: &[Item], finals: &[Final]) -> Option<f32> {
    let first_row = items.iter().map(|it| it.area.row.0).min()?;
    let in_row: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].area.row.0 == first_row)
        .collect();
    let pick = in_row
        .iter()
        .copied()
        .find(|&i| items[i].align == SelfAlign::Baseline)
        .or_else(|| {
            in_row
                .iter()
                .copied()
                .min_by_key(|&i| (items[i].area.col.0, i))
        })?;
    let f = &finals[pick];
    let h = f.out.frag.border_box.height();
    let bl = f.out.frag.baseline.unwrap_or(h);
    Some(clamp_len(f.origin.y + bl))
}

/// The static position (margin-box top-left) of an absolutely positioned
/// child of a grid container within the rectangle `rect` (its grid area,
/// or the content box, §10.2), aligned by its `justify-self`/`align-self`
/// (Box Alignment 3 §6.1: `normal` and `stretch` behave as `start`). The
/// box is measured against `rect` when the alignment needs its size.
fn abspos_static_position(
    l: &mut Layouter<'_>,
    a: BoxId,
    rect: Rect,
    container: &ComputedStyle,
    rtl: bool,
) -> Point {
    // Vertical writing modes are laid out as horizontal-tb: their
    // alignment axes cannot be mapped, so the start corner is used.
    if container.inherited.writing_mode != WritingMode::HorizontalTb {
        return rect.origin;
    }
    let st = l.b(a).style.clone();
    let item_rtl = st.inherited.direction == Direction::Rtl;
    let fg = &container.flex_grid;
    let j = resolve_self(
        st.flex_grid.justify_self,
        fg.justify_items,
        true,
        rtl,
        item_rtl,
        true,
    );
    let al = resolve_self(
        st.flex_grid.align_self,
        fg.align_items,
        false,
        rtl,
        item_rtl,
        true,
    );
    let at_start = |a: SelfAlign| {
        matches!(
            a,
            SelfAlign::Start | SelfAlign::Stretch | SelfAlign::Baseline
        )
    };
    if !rtl && at_start(j) && at_start(al) {
        return rect.origin;
    }
    let out = layout_item(
        l,
        a,
        Cb {
            width: rect.width(),
            height: Some(rect.height()),
        },
        WidthMode::Shrink(rect.width()),
        None,
    );
    let m = out.margin;
    let outer_w = out.frag.border_box.width() + m.left + m.right;
    let outer_h = out.frag.border_box.height() + m.top + m.bottom;
    let align_of = |a: SelfAlign| match a {
        SelfAlign::Stretch | SelfAlign::Baseline => SelfAlign::Start,
        a => a,
    };
    let (j_safe, al_safe) = safe_flags(&st, fg);
    let off_x = self_offset(align_of(j), j_safe, rect.width(), outer_w);
    let off_y = self_offset(align_of(al), al_safe, rect.height(), outer_h);
    // Overflow alignment is unsafe by default, as in Blink and Gecko
    // (css/css-grid/abspos/grid-abspos-staticpos-*).
    let x = if rtl {
        rect.max_x() - off_x - outer_w
    } else {
        rect.x() + off_x
    };
    Point::new(clamp_len(x), clamp_len(rect.y() + off_y))
}

/// The containing block of an absolutely positioned child of a positioned
/// grid container (§10.1): the grid area its placement properties name,
/// with `auto` edges (and lines outside the implicit grid) at the padding
/// edges. Returned in the container's border-box coordinates.
#[allow(clippy::too_many_arguments)]
fn abspos_area(
    col_t: &AxisTemplate,
    row_t: &AxisTemplate,
    pl: &Placement,
    col: (
        &ferrite_css::values::GridLine,
        &ferrite_css::values::GridLine,
    ),
    row: (
        &ferrite_css::values::GridLine,
        &ferrite_css::values::GridLine,
    ),
    col_layout: &AxisLayout,
    row_layout: &AxisLayout,
    pad: Rect,
    content_origin: Point,
    content_w: f32,
    rtl: bool,
) -> Rect {
    let (cs, ce) = placement::resolve_abspos_axis(col_t, col.0, col.1);
    let (rs, re) = placement::resolve_abspos_axis(row_t, row.0, row.1);
    let to_track = |line: Option<i32>, origin: i32, count: usize| -> Option<usize> {
        let l = line? - origin;
        let u = usize::try_from(l).ok()?;
        (u <= count).then_some(u)
    };
    let cs = to_track(cs, pl.col_origin, pl.cols);
    let ce = to_track(ce, pl.col_origin, pl.cols);
    let rs = to_track(rs, pl.row_origin, pl.rows);
    let re = to_track(re, pl.row_origin, pl.rows);
    // Inline axis: logical offsets from the content start, then physical.
    let (x0, x1) = {
        let ls = cs.map(|i| col_layout.line_start(i));
        let le = ce.map(|i| col_layout.line_end(i));
        let phys = |lx: f32| {
            if rtl {
                content_origin.x + content_w - lx
            } else {
                content_origin.x + lx
            }
        };
        let (start_phys, end_phys) = if rtl {
            (pad.max_x(), pad.min_x())
        } else {
            (pad.min_x(), pad.max_x())
        };
        let a = ls.map_or(start_phys, phys);
        let b = le.map_or(end_phys, phys);
        if rtl { (b, a) } else { (a, b) }
    };
    let y0 = rs.map_or(pad.min_y(), |i| content_origin.y + row_layout.line_start(i));
    let y1 = re.map_or(pad.max_y(), |i| content_origin.y + row_layout.line_end(i));
    Rect::new(x0, y0, non_neg(x1 - x0), non_neg(y1 - y0))
}
