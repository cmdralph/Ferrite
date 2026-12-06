//! Subgrids (CSS Grid 2 §9).
//!
//! A grid item that is itself a grid container with `subgrid` as its
//! `grid-template-columns`/`-rows` uses its parent's tracks in that axis:
//! its explicit grid is the parent tracks its area spans (no implicit
//! tracks; items are clamped into it), its lines inherit the parent's line
//! names, and its items take part in the parent's track sizing as if they
//! were the parent's items, with the subgrid's margin, border and padding
//! (and half the difference between its gap and the parent's) as extra
//! margins at the edges. The subgrid itself acts as an empty item there,
//! is stretched over its area, and ignores `justify-content`/
//! `align-content` in subgridded axes.
//!
//! The parent hands each subgrid a [`SubgridInput`] through the subgrid's
//! [`super::ItemCache`]: the span and line names after placement, then the
//! final track positions once it has sized them. The subgrid's own
//! `<line-name-list>` names its lines in addition to the inherited names
//! ([`own_line_names`], §7.2), and gives an automatically spanned subgrid
//! its span ([`auto_span`]).

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Direction, DisplayInside, Gap, GridTemplate, SubgridLineNames};

use super::sizing::{Contribution, Track};
use super::{AxisLayout, Item, RepeatSpace};
use crate::box_tree::{BoxId, Outer};
use crate::flow::{BoxOutput, Cb, Layouter, WidthMode, inner_display};
use crate::style::{border, margins, padding};

/// Nesting bound for subgrids sizing their ancestors' tracks.
const MAX_SUBGRID_DEPTH: usize = 32;

/// What a subgrid receives from its parent in one axis.
#[derive(Clone, Debug, Default)]
pub(crate) struct SubgridAxis {
    /// Number of parent tracks the subgrid spans.
    pub(super) count: usize,
    /// Inherited line names (name, subgrid line).
    pub(super) names: Vec<(Arc<str>, i32)>,
    /// The parent's effective gutter in this axis.
    pub(super) parent_gap: f32,
    /// The tracks, relative to the subgrid's content-box start edge, once
    /// the parent has sized them.
    pub(super) layout: Option<AxisLayout>,
    /// The parent's baseline-sharing groups over the subgrid's rows (row
    /// axis only), relative to the subgrid's own tracks.
    pub(super) baselines: Option<super::BaselineGroups>,
}

/// Which baseline a subgrid item aligns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BaselineKind {
    First,
    Last,
}

/// A baseline-aligned item of a row subgrid, joining the baseline-sharing
/// group of the sized grid's row (§9): its first-baseline offset from the
/// top of row `line` (or last-baseline offset from the bottom of the row
/// ending at `line`), and the index of its contribution.
#[derive(Clone, Copy, Debug)]
pub(super) struct SubBaseline {
    pub(super) kind: BaselineKind,
    pub(super) line: usize,
    pub(super) offset: f32,
    pub(super) contribution: usize,
}

/// The parent's tracks for a subgrid, per subgridded axis.
#[derive(Clone, Debug, Default)]
pub(crate) struct SubgridInput {
    pub(super) cols: Option<SubgridAxis>,
    pub(super) rows: Option<SubgridAxis>,
}

/// Is `id` a subgrid in its columns / rows: a grid container that is an
/// in-flow grid item with a `subgrid` track list (§9)?
pub(super) fn flags(l: &Layouter<'_>, id: BoxId) -> (bool, bool) {
    let b = l.b(id);
    if b.outer == Outer::Abspos || inner_display(&b.style) != Some(DisplayInside::Grid) {
        return (false, false);
    }
    let Some(p) = b.parent else {
        return (false, false);
    };
    if inner_display(&l.b(p).style) != Some(DisplayInside::Grid) {
        return (false, false);
    }
    let fg = &b.style.flex_grid;
    (
        matches!(fg.grid_template_columns, GridTemplate::Subgrid(_)),
        matches!(fg.grid_template_rows, GridTemplate::Subgrid(_)),
    )
}

/// The span of a subgrid whose placement in a subgridded axis has an
/// automatic span (Grid 2 §9: "the number of explicit tracks specified
/// for that axis by its grid-template-* properties, floored at one"): the
/// lines its `<line-name-list>` names, less one (an `auto-fill`
/// repetition repeats zero times against an automatic span).
pub(super) fn auto_span(t: &GridTemplate) -> i32 {
    let GridTemplate::Subgrid(list) = t else {
        return 1;
    };
    let named = list
        .iter()
        .filter(|e| matches!(e, SubgridLineNames::Names(_)))
        .count();
    i32::try_from(named.saturating_sub(1))
        .unwrap_or(super::template::MAX_LINE)
        .clamp(1, super::template::MAX_LINE)
}

/// The names a subgrid's own `<line-name-list>` gives the `count + 1`
/// lines of a subgridded axis spanning `count` tracks (Grid 2 §7.2): one
/// `<line-names>` per line from its first line, the `auto-fill`
/// repetition (§7.2.3.2) repeated as often as fits beside the other
/// entries (zero times if they already name every line), excess names
/// ignored. Lines are numbered from 0 in the subgrid's own direction.
pub(super) fn own_line_names(t: &GridTemplate, count: usize) -> Vec<(Arc<str>, i32)> {
    let GridTemplate::Subgrid(list) = t else {
        return Vec::new();
    };
    let lines = count.saturating_add(1);
    let fixed = list
        .iter()
        .filter(|e| matches!(e, SubgridLineNames::Names(_)))
        .count();
    let mut out = Vec::new();
    let mut line = 0usize;
    let name_line = |names: &[Arc<str>], line: &mut usize, out: &mut Vec<(Arc<str>, i32)>| {
        if *line < lines {
            let l = i32::try_from(*line).unwrap_or(super::template::MAX_LINE);
            out.extend(names.iter().map(|n| (n.clone(), l)));
        }
        *line += 1;
    };
    for e in list {
        if line >= lines {
            break;
        }
        match e {
            SubgridLineNames::Names(names) => name_line(names, &mut line, &mut out),
            SubgridLineNames::AutoFill(group) => {
                let reps = lines.saturating_sub(fixed) / group.len().max(1);
                for _ in 0..reps {
                    for names in group {
                        name_line(names, &mut line, &mut out);
                    }
                }
            }
        }
    }
    out
}

/// The input the parent stored for subgrid `id`.
pub(super) fn input(l: &mut Layouter<'_>, id: BoxId) -> Option<SubgridInput> {
    l.cache(id)
        .grid_item
        .as_ref()
        .and_then(|c| c.subgrid.clone())
}

/// Update the input of subgrid `id`.
pub(super) fn update_input(l: &mut Layouter<'_>, id: BoxId, f: impl FnOnce(&mut SubgridInput)) {
    let c = l.cache(id).grid_item.get_or_insert_with(Default::default);
    f(c.subgrid.get_or_insert_with(Default::default));
}

/// Lay out a subgrid item: its layout depends on the tracks in its input,
/// so cached results are bypassed.
pub(super) fn layout_fresh(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced: Option<f32>,
) -> BoxOutput {
    l.cache(id).indep = None;
    l.layout_independent(id, cb, mode, forced)
}

/// A subgrid's gutter: its own, or its parent's for `normal` (§9).
pub(super) fn effective_gap(g: &Gap, parent_gap: f32, basis: Option<f32>) -> f32 {
    match g {
        Gap::Normal => parent_gap,
        g => super::gap(g, basis),
    }
}

/// Margin, border and padding at a box's start and end edges in one axis
/// (logical; percentages against `basis`).
pub(super) fn edge_spacing(st: &ComputedStyle, cols: bool, rtl: bool, basis: f32) -> (f32, f32) {
    let m = margins(st, basis);
    let b = border(st);
    let p = padding(st, basis);
    if cols {
        let left = m[3].unwrap_or(0.0) + b.left + p.left;
        let right = m[1].unwrap_or(0.0) + b.right + p.right;
        if rtl { (right, left) } else { (left, right) }
    } else {
        (
            m[0].unwrap_or(0.0) + b.top + p.top,
            m[2].unwrap_or(0.0) + b.bottom + p.bottom,
        )
    }
}

/// The tracks a subgrid sees: the parent's tracks `span`, relative to the
/// subgrid's content box `content` (start and end, in the parent's logical
/// coordinates), with half the gutter difference taken off the edges next
/// to inner gutters and the subgrid's edge spacing `edges` off its first
/// and last tracks (the extra margins of §9). `reversed`: the subgrid's
/// inline direction is opposite to its parent's, so its first track is the
/// parent's last (§9 "numbering follows the subgrid's writing mode").
pub(super) fn sub_layout(
    parent: &AxisLayout,
    span: (usize, usize),
    content: (f32, f32),
    half_diff: f32,
    edges: (f32, f32),
    reversed: bool,
) -> AxisLayout {
    let n = span.1.saturating_sub(span.0);
    let mut out = AxisLayout::default();
    for k in 0..n {
        let i = if reversed { span.1 - 1 - k } else { span.0 + k };
        let (Some(&p), Some(&s)) = (parent.pos.get(i), parent.size.get(i)) else {
            break;
        };
        let a = if k > 0 { half_diff } else { edges.0 };
        let b = if k + 1 < n { half_diff } else { edges.1 };
        let start = if reversed {
            content.1 - (p + s)
        } else {
            p - content.0
        };
        out.pos.push(start + a);
        out.size.push(s - a - b);
    }
    out
}

fn is_rtl(st: &ComputedStyle) -> bool {
    st.inherited.direction == Direction::Rtl
}

/// Map a subgrid track range to its parent's tracks.
fn to_parent(base: usize, n: usize, (s, e): (usize, usize), reversed: bool) -> (usize, usize) {
    if reversed {
        (base + n.saturating_sub(e), base + n.saturating_sub(s))
    } else {
        (base + s, base + e)
    }
}

/// Hypothetical items standing for a subgrid's edge spacing at edges no
/// item touches (§9): the spacing spans the empty tracks between the edge
/// and the nearest occupied track (the occupied track already holds its
/// real items, so the spacing goes to the empty ones, as in Gecko), or the
/// whole subgrid when it has no items. `local` holds the subgrid's own
/// items as (subgrid track range, contribution).
fn edge_items(
    local: &[((usize, usize), Contribution)],
    any_items: bool,
    n: usize,
    lead: f32,
    trail: f32,
) -> Vec<((usize, usize), f32, f32, f32)> {
    let mut out = Vec::new();
    if n == 0 {
        return out;
    }
    if !any_items {
        let v = lead + trail;
        if v > 0.0 {
            out.push(((0, n), v, v, v));
        }
        return out;
    }
    if lead > 0.0
        && let Some(first) = local.iter().map(|(r, _)| r.0).min()
        && first > 0
    {
        out.push(((0, first), lead, lead, lead));
    }
    if trail > 0.0
        && let Some(last) = local.iter().map(|(r, _)| r.1).max()
        && last < n
    {
        out.push(((last, n), trail, trail, trail));
    }
    out
}

/// Column contributions of a column subgrid's items to the tracks of the
/// grid being sized (§9), recursing into nested column subgrids. `sub`'s
/// area is in that grid's track indices; `parent_gap` is the gutter of the
/// subgrid's parent, `root_rtl` the direction of the grid being sized, and
/// `extra` the edge spacing accumulated so far (in the subgrid's own
/// direction).
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_cols(
    l: &mut Layouter<'_>,
    sub: &Item,
    tracks: &[Track],
    root_gap: f32,
    parent_gap: f32,
    root_rtl: bool,
    extra: (f32, f32),
    out: &mut Vec<Contribution>,
    depth: usize,
) {
    if depth > MAX_SUBGRID_DEPTH {
        return;
    }
    let st = sub.style.clone();
    let rtl = is_rtl(&st);
    // `sub.area` is in the sized grid's tracks: map against its direction.
    let reversed = rtl != root_rtl;
    let sub_gap = effective_gap(&st.flex_grid.column_gap, parent_gap, None);
    let half = (sub_gap - parent_gap) / 2.0;
    let (es, ee) = edge_spacing(&st, true, rtl, 0.0);
    let grid = super::build_grid(
        l,
        sub.id,
        RepeatSpace {
            gap: sub_gap,
            ..RepeatSpace::default()
        },
        RepeatSpace::default(),
    );
    let base = sub.area.col.0;
    let n = sub.area.col.1.saturating_sub(base);
    let mut local: Vec<((usize, usize), Contribution)> = Vec::new();
    for si in &grid.items {
        let (s, e) = si.area.col;
        let xs = if s == 0 { extra.0 + es } else { half };
        let xe = if e >= n { extra.1 + ee } else { half };
        let mut t = si.clone();
        t.area.col = to_parent(base, n, (s, e), reversed);
        if flags(l, si.id).0 {
            let nested_rev = is_rtl(&si.style) != rtl;
            let x = if nested_rev { (xe, xs) } else { (xs, xe) };
            collect_cols(
                l,
                &t,
                tracks,
                root_gap,
                sub_gap,
                root_rtl,
                x,
                out,
                depth + 1,
            );
            local.push(((s, e), Contribution::default()));
            continue;
        }
        let mut c = super::column_contribution(l, &t, tracks, root_gap);
        c.min_content += xs + xe;
        c.max_content += xs + xe;
        c.minimum += xs + xe;
        out.push(c);
        local.push(((s, e), c));
    }
    for (r, a, b, c) in edge_items(
        &local,
        !grid.items.is_empty(),
        n,
        extra.0 + es,
        extra.1 + ee,
    ) {
        let (ps, pe) = to_parent(base, n, r, reversed);
        out.push(Contribution {
            start: ps,
            end: pe,
            min_content: a,
            max_content: b,
            minimum: c,
        });
    }
}

/// The column tracks an item of a grid with column layout `cols` (column
/// gutter `gap`, direction `container_rtl`) sees inside itself: the
/// parent's tracks when it is a column subgrid (also stored as its input),
/// else its own columns sized for its area width.
pub(super) fn item_columns(
    l: &mut Layouter<'_>,
    it: &Item,
    cols: &AxisLayout,
    gap: f32,
    container_rtl: bool,
) -> AxisLayout {
    let (start, w) = cols.span(it.area.col);
    let st = it.style.clone();
    let rtl = is_rtl(&st);
    let (es, ee) = edge_spacing(&st, true, rtl, w);
    if flags(l, it.id).0 {
        let reversed = rtl != container_rtl;
        let content = if reversed {
            (start + ee, start + w - es)
        } else {
            (start + es, start + w - ee)
        };
        let sub_gap = effective_gap(&st.flex_grid.column_gap, gap, Some(w));
        let lay = sub_layout(
            cols,
            it.area.col,
            content,
            (sub_gap - gap) / 2.0,
            (es, ee),
            reversed,
        );
        update_input(l, it.id, |i| {
            if let Some(c) = &mut i.cols {
                c.layout = Some(lay.clone());
            }
        });
        return lay;
    }
    let content_w = (w - es - ee).max(0.0);
    let own_gap = super::gap(&st.flex_grid.column_gap, Some(content_w));
    let grid = super::build_grid(
        l,
        it.id,
        RepeatSpace {
            size: Some(content_w),
            gap: own_gap,
            ..RepeatSpace::default()
        },
        RepeatSpace::default(),
    );
    let (_, lay) = super::size_columns(
        l,
        &st,
        &grid,
        Some(content_w),
        own_gap,
        super::sizing::Constraint::None,
        None,
    );
    lay
}

/// Row contributions of a row subgrid's items to the rows of the grid
/// being sized (§9), measuring each item at its column area width.
/// `sub_cols` is the subgrid's column layout (relative to its content
/// box), `parent_gap` the row gutter of the subgrid's parent.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_rows(
    l: &mut Layouter<'_>,
    sub: &Item,
    sub_cols: &AxisLayout,
    tracks: &[Track],
    root_gap: f32,
    parent_gap: f32,
    extra: (f32, f32),
    out: &mut Vec<Contribution>,
    baselines: &mut Vec<SubBaseline>,
    depth: usize,
) {
    if depth > MAX_SUBGRID_DEPTH {
        return;
    }
    let st = sub.style.clone();
    let rtl = is_rtl(&st);
    let sub_gap = effective_gap(&st.flex_grid.row_gap, parent_gap, None);
    let half = (sub_gap - parent_gap) / 2.0;
    let (es, ee) = edge_spacing(&st, false, false, 0.0);
    // The subgrid's column gutter (its parent's for `normal` when it is
    // also a column subgrid).
    let parent_col_gap = input(l, sub.id)
        .and_then(|i| i.cols)
        .filter(|_| flags(l, sub.id).0)
        .map(|a| a.parent_gap);
    let sub_col_gap = match parent_col_gap {
        Some(pg) => effective_gap(&st.flex_grid.column_gap, pg, None),
        None => super::gap(&st.flex_grid.column_gap, None),
    };
    let grid = super::build_grid(
        l,
        sub.id,
        RepeatSpace {
            gap: sub_col_gap,
            ..RepeatSpace::default()
        },
        RepeatSpace {
            gap: sub_gap,
            ..RepeatSpace::default()
        },
    );
    let base = sub.area.row.0;
    let n = sub.area.row.1.saturating_sub(base);
    let mut local: Vec<((usize, usize), Contribution)> = Vec::new();
    for si in &grid.items {
        let (s, e) = si.area.row;
        let xs = if s == 0 { extra.0 + es } else { half };
        let xe = if e >= n { extra.1 + ee } else { half };
        let mut t = si.clone();
        t.area.row = (base + s, base + e);
        let (fc, fr) = flags(l, si.id);
        if fr {
            let si_cols = item_columns(l, si, sub_cols, sub_col_gap, rtl);
            collect_rows(
                l,
                &t,
                &si_cols,
                tracks,
                root_gap,
                sub_gap,
                (xs, xe),
                out,
                baselines,
                depth + 1,
            );
            local.push(((s, e), Contribution::default()));
            continue;
        }
        let (_, w) = sub_cols.span(si.area.col);
        if fc {
            item_columns(l, si, sub_cols, sub_col_gap, rtl);
        }
        let (mode, forced) = super::item_inputs(l, si, w, None);
        let cb = Cb {
            width: w,
            height: None,
        };
        let o = super::layout_item(l, si.id, cb, mode, forced);
        let mut c = super::row_contribution(&t, &o, 0.0, tracks, root_gap);
        c.min_content += xs + xe;
        c.max_content += xs + xe;
        c.minimum += xs + xe;
        let (a, d) = super::item_baselines(si, &o);
        match si.align {
            super::SelfAlign::Baseline => baselines.push(SubBaseline {
                kind: BaselineKind::First,
                line: base + s,
                offset: xs + a,
                contribution: out.len(),
            }),
            super::SelfAlign::LastBaseline => baselines.push(SubBaseline {
                kind: BaselineKind::Last,
                line: base + e,
                offset: xe + d,
                contribution: out.len(),
            }),
            _ => {}
        }
        out.push(c);
        local.push(((s, e), c));
    }
    for (r, a, b, c) in edge_items(
        &local,
        !grid.items.is_empty(),
        n,
        extra.0 + es,
        extra.1 + ee,
    ) {
        out.push(Contribution {
            start: base + r.0,
            end: base + r.1,
            min_content: a,
            max_content: b,
            minimum: c,
        });
    }
}
