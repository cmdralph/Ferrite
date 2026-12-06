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
//! final track positions once it has sized them. Line name lists after the
//! `subgrid` keyword are not kept by the style system and are ignored.

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Direction, DisplayInside, Gap, GridTemplate};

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
        fg.grid_template_columns == GridTemplate::Subgrid,
        fg.grid_template_rows == GridTemplate::Subgrid,
    )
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
/// subgrid's content-box start `offset` (parent coordinates), with half the
/// gutter difference taken off the edges next to inner gutters and the
/// subgrid's edge spacing `edges` off its first and last tracks (the
/// extra margins of §9).
pub(super) fn sub_layout(
    parent: &AxisLayout,
    span: (usize, usize),
    offset: f32,
    half_diff: f32,
    edges: (f32, f32),
) -> AxisLayout {
    let n = span.1.saturating_sub(span.0);
    let mut out = AxisLayout::default();
    for k in 0..n {
        let i = span.0 + k;
        let (Some(&p), Some(&s)) = (parent.pos.get(i), parent.size.get(i)) else {
            break;
        };
        let a = if k > 0 { half_diff } else { edges.0 };
        let b = if k + 1 < n { half_diff } else { edges.1 };
        out.pos.push(p - offset + a);
        out.size.push(s - a - b);
    }
    out
}

fn is_rtl(st: &ComputedStyle) -> bool {
    st.inherited.direction == Direction::Rtl
}

/// Column contributions of a column subgrid's items to the tracks of the
/// grid being sized (§9), recursing into nested column subgrids. `sub`'s
/// area is in that grid's track indices; `parent_gap` is the gutter of the
/// subgrid's parent and `extra` the edge spacing accumulated so far.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_cols(
    l: &mut Layouter<'_>,
    sub: &Item,
    tracks: &[Track],
    root_gap: f32,
    parent_gap: f32,
    extra: (f32, f32),
    out: &mut Vec<Contribution>,
    depth: usize,
) {
    if depth > MAX_SUBGRID_DEPTH {
        return;
    }
    let st = sub.style.clone();
    let rtl = is_rtl(&st);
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
    let n = sub.area.col.1.saturating_sub(sub.area.col.0);
    for si in &grid.items {
        let (s, e) = si.area.col;
        let xs = if s == 0 { extra.0 + es } else { half };
        let xe = if e >= n { extra.1 + ee } else { half };
        let mut t = si.clone();
        t.area.col = (sub.area.col.0 + s, sub.area.col.0 + e);
        if flags(l, si.id).0 {
            collect_cols(l, &t, tracks, root_gap, sub_gap, (xs, xe), out, depth + 1);
            continue;
        }
        let mut c = super::column_contribution(l, &t, tracks, root_gap);
        c.min_content += xs + xe;
        c.max_content += xs + xe;
        c.minimum += xs + xe;
        out.push(c);
    }
}

/// The column tracks an item of a grid with column layout `cols` (and
/// column gutter `gap`) sees inside itself: the parent's tracks when it is
/// a column subgrid, else its own columns sized for its area width.
pub(super) fn item_columns(
    l: &mut Layouter<'_>,
    it: &Item,
    cols: &AxisLayout,
    gap: f32,
) -> AxisLayout {
    let (start, w) = cols.span(it.area.col);
    let st = it.style.clone();
    let rtl = is_rtl(&st);
    let (es, ee) = edge_spacing(&st, true, rtl, w);
    if flags(l, it.id).0 {
        let sub_gap = effective_gap(&st.flex_grid.column_gap, gap, Some(w));
        let lay = sub_layout(
            cols,
            it.area.col,
            start + es,
            (sub_gap - gap) / 2.0,
            (es, ee),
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
    depth: usize,
) {
    if depth > MAX_SUBGRID_DEPTH {
        return;
    }
    let st = sub.style.clone();
    let sub_gap = effective_gap(&st.flex_grid.row_gap, parent_gap, None);
    let half = (sub_gap - parent_gap) / 2.0;
    let (es, ee) = edge_spacing(&st, false, false, 0.0);
    let col_gap = st.flex_grid.column_gap.clone();
    let grid = super::build_grid(
        l,
        sub.id,
        RepeatSpace::default(),
        RepeatSpace {
            gap: sub_gap,
            ..RepeatSpace::default()
        },
    );
    let sub_col_gap = super::gap(&col_gap, None);
    let n = sub.area.row.1.saturating_sub(sub.area.row.0);
    for si in &grid.items {
        let (s, e) = si.area.row;
        let xs = if s == 0 { extra.0 + es } else { half };
        let xe = if e >= n { extra.1 + ee } else { half };
        let mut t = si.clone();
        t.area.row = (sub.area.row.0 + s, sub.area.row.0 + e);
        let (fc, fr) = flags(l, si.id);
        if fr {
            let si_cols = item_columns(l, si, sub_cols, sub_col_gap);
            collect_rows(
                l,
                &t,
                &si_cols,
                tracks,
                root_gap,
                sub_gap,
                (xs, xe),
                out,
                depth + 1,
            );
            continue;
        }
        let (_, w) = sub_cols.span(si.area.col);
        if fc {
            item_columns(l, si, sub_cols, sub_col_gap);
        }
        let (mode, _) = super::item_inline_mode(si, w);
        let cb = Cb {
            width: w,
            height: None,
        };
        let o = if fc {
            layout_fresh(l, si.id, cb, mode, None)
        } else {
            super::layout_item(l, si.id, cb, mode, None)
        };
        let mut c = super::row_contribution(&t, &o, 0.0, tracks, root_gap);
        c.min_content += xs + xe;
        c.max_content += xs + xe;
        c.minimum += xs + xe;
        out.push(c);
    }
}
