//! The collapsing border model (CSS 2.1 §17.6.2, CSS Tables 3 §3.7.1):
//! border conflict resolution per grid edge segment.
//!
//! Every edge segment of the grid (one slot long) collects the borders of
//! the cells, rows, row groups, columns, column groups and the table that
//! touch it, and keeps the winner of §17.6.2.1: `hidden` beats everything,
//! `none` loses to everything, then the wider border, then the style
//! (double, solid, dashed, dotted, ridge, outset, groove, inset), then the
//! origin (cell, row, row group, column, column group, table), then the
//! box further left (right in `rtl` tables) or further up.
//!
//! Each cell then gets, per side, the widest winner along that side (a
//! cell spanning several rows or columns has several segments per side;
//! using one border per side is an approximation, see `crate::table`).
//! The table's own border widths are half of the outer winners (CSS 2.1
//! §17.6.2: the first row's first/last cells for left/right, the widest
//! along the top/bottom edges).
//!
//! Hostile input: resolution allocates two edge arrays of about rows ×
//! columns entries; tables above [`MAX_SLOTS`] slots fall back to each
//! cell keeping its own borders (reported).

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Direction, LineStyle};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Color, SideOffsets};

use super::grid::Grid;
use crate::flow::Layouter;
use crate::style::non_neg;

/// Largest grid (rows × columns) resolved edge by edge.
pub(crate) const MAX_SLOTS: usize = 4_000_000;

/// A resolved border: width, style and color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Edge {
    pub width: f32,
    pub style: LineStyle,
    pub color: Color,
    /// Origin precedence: cell 6, row 5, row group 4, column 3, column
    /// group 2, table 1 (0: nothing).
    origin: u8,
}

impl Edge {
    pub(crate) const NONE: Edge = Edge {
        width: 0.0,
        style: LineStyle::None,
        color: Color::TRANSPARENT,
        origin: 0,
    };

    /// Side `side` (0 top, 1 right, 2 bottom, 3 left) of `style`.
    fn of(style: &ComputedStyle, side: usize, origin: u8) -> Edge {
        let Some(s) = style.border.sides.get(side) else {
            return Edge::NONE;
        };
        let width = if matches!(s.style, LineStyle::None | LineStyle::Hidden) {
            0.0
        } else {
            non_neg(s.width)
        };
        Edge {
            width,
            style: s.style,
            color: style.border_color(side),
            origin,
        }
    }

    /// Does `self` beat `o` (CSS 2.1 §17.6.2.1)? Ties keep `o` (the
    /// earlier candidate: further left/up).
    fn beats(&self, o: &Edge) -> bool {
        if o.style == LineStyle::Hidden {
            return false;
        }
        if self.style == LineStyle::Hidden {
            return true;
        }
        if self.style == LineStyle::None || self.width <= 0.0 {
            return false;
        }
        if o.style == LineStyle::None || o.width <= 0.0 {
            return true;
        }
        if self.width != o.width {
            return self.width > o.width;
        }
        let (a, b) = (style_rank(self.style), style_rank(o.style));
        if a != b {
            return a > b;
        }
        self.origin > o.origin
    }

    /// The used width (0 for `none`/`hidden`).
    pub(crate) fn used(&self) -> f32 {
        if matches!(self.style, LineStyle::None | LineStyle::Hidden) {
            0.0
        } else {
            self.width
        }
    }
}

fn style_rank(s: LineStyle) -> u8 {
    match s {
        LineStyle::Double => 8,
        LineStyle::Solid => 7,
        LineStyle::Dashed => 6,
        LineStyle::Dotted => 5,
        LineStyle::Ridge => 4,
        LineStyle::Outset => 3,
        LineStyle::Groove => 2,
        LineStyle::Inset => 1,
        LineStyle::None | LineStyle::Hidden => 0,
    }
}

/// Result of conflict resolution.
#[derive(Clone, Debug, Default)]
pub(crate) struct Collapsed {
    /// Per cell (same order as `Grid::cells`): top, right, bottom, left.
    pub cells: Vec<[Edge; 4]>,
    /// The table's used border widths: half of the outer winners.
    pub table_half: SideOffsets,
}

const CELL: u8 = 6;
const ROW: u8 = 5;
const ROW_GROUP: u8 = 4;
const COL: u8 = 3;
const COL_GROUP: u8 = 2;
const TABLE: u8 = 1;

fn pick(best: &mut Edge, cand: Edge) {
    if cand.beats(best) {
        *best = cand;
    }
}

/// Resolve the collapsed borders of `g` (table style `table`).
pub(crate) fn resolve(l: &Layouter<'_>, g: &Grid, table: &ComputedStyle) -> Collapsed {
    let nr = g.nrows();
    let nc = g.ncols();
    let rtl = table.inherited.direction == Direction::Rtl;
    let style_of = |id: Option<crate::box_tree::BoxId>| -> Option<Arc<ComputedStyle>> {
        id.map(|i| l.b(i).style.clone())
    };
    if nr == 0 || nc == 0 || nr.saturating_mul(nc) > MAX_SLOTS {
        if nr.saturating_mul(nc) > MAX_SLOTS {
            compat::report(
                CompatArea::Layout,
                "border-collapse on a huge table",
                "cells keep their own borders above 4M grid slots",
            );
        }
        let cells = g
            .cells
            .iter()
            .map(|c| {
                let s = &l.b(c.id).style;
                [0, 1, 2, 3].map(|i| Edge::of(s, i, CELL))
            })
            .collect();
        let t = [0, 1, 2, 3].map(|i| Edge::of(table, i, TABLE).used() / 2.0);
        return Collapsed {
            cells,
            table_half: SideOffsets::new(t[0], t[1], t[2], t[3]),
        };
    }
    // Slot owners (cell index, u32::MAX for empty slots).
    let mut owner = vec![u32::MAX; nr * nc];
    for (ci, c) in g.cells.iter().enumerate() {
        for r in c.row..(c.row + c.rowspan).min(nr) {
            for k in c.col..(c.col + c.colspan).min(nc) {
                if let Some(o) = owner.get_mut(r * nc + k) {
                    *o = u32::try_from(ci).unwrap_or(u32::MAX);
                }
            }
        }
    }
    let cell_style: Vec<Arc<ComputedStyle>> =
        g.cells.iter().map(|c| l.b(c.id).style.clone()).collect();
    let row_style: Vec<Option<Arc<ComputedStyle>>> =
        g.rows.iter().map(|r| style_of(r.id)).collect();
    let group_style: Vec<Arc<ComputedStyle>> =
        g.groups.iter().map(|x| l.b(x.id).style.clone()).collect();
    let col_style: Vec<Option<Arc<ComputedStyle>>> =
        g.cols.iter().map(|c| style_of(c.id)).collect();
    let colgroup_style: Vec<Arc<ComputedStyle>> = g
        .col_groups
        .iter()
        .map(|x| l.b(x.id).style.clone())
        .collect();
    let own = |r: usize, k: usize| -> Option<usize> {
        owner
            .get(r * nc + k)
            .copied()
            .filter(|&o| o != u32::MAX)
            .map(|o| o as usize)
    };
    // Horizontal edges: (nr + 1) × nc, edge r above row r.
    let mut h = vec![Edge::NONE; (nr + 1) * nc];
    for r in 0..=nr {
        for k in 0..nc {
            let above = if r > 0 { own(r - 1, k) } else { None };
            let below = if r < nr { own(r, k) } else { None };
            if above.is_some() && above == below {
                continue; // inside a row-spanning cell
            }
            let mut best = Edge::NONE;
            if let Some(a) = above
                && let Some(c) = g.cells.get(a)
                && c.row + c.rowspan == r
            {
                pick(&mut best, Edge::of(&cell_style[a], 2, CELL));
            }
            if let Some(b) = below
                && let Some(c) = g.cells.get(b)
                && c.row == r
            {
                pick(&mut best, Edge::of(&cell_style[b], 0, CELL));
            }
            if r > 0
                && let Some(Some(s)) = row_style.get(r - 1)
            {
                pick(&mut best, Edge::of(s, 2, ROW));
            }
            if r < nr
                && let Some(Some(s)) = row_style.get(r)
            {
                pick(&mut best, Edge::of(s, 0, ROW));
            }
            if r > 0
                && let Some(gi) = g.rows[r - 1].group
                && let Some(gr) = g.groups.get(gi as usize)
                && gr.end == r
            {
                pick(&mut best, Edge::of(&group_style[gi as usize], 2, ROW_GROUP));
            }
            if r < nr
                && let Some(gi) = g.rows[r].group
                && let Some(gr) = g.groups.get(gi as usize)
                && gr.start == r
            {
                pick(&mut best, Edge::of(&group_style[gi as usize], 0, ROW_GROUP));
            }
            if r == 0 || r == nr {
                let side = if r == 0 { 0 } else { 2 };
                if let Some(Some(s)) = col_style.get(k) {
                    pick(&mut best, Edge::of(s, side, COL));
                }
                if let Some(gi) = g.cols[k].group {
                    pick(
                        &mut best,
                        Edge::of(&colgroup_style[gi as usize], side, COL_GROUP),
                    );
                }
                pick(&mut best, Edge::of(table, side, TABLE));
            }
            h[r * nc + k] = best;
        }
    }
    // Vertical edges: nr × (nc + 1), edge k before (inline-start side of)
    // column k. In `rtl` tables column 0 is the rightmost one, so the
    // physical sides are mirrored: a box before the edge contributes its
    // inline-end side. Candidates are offered in logical order (the box
    // further left in `ltr`, further right in `rtl`, wins ties).
    let (start_side, end_side) = if rtl { (1, 3) } else { (3, 1) };
    let w = nc + 1;
    let mut v = vec![Edge::NONE; nr * w];
    for r in 0..nr {
        for k in 0..=nc {
            let before = if k > 0 { own(r, k - 1) } else { None };
            let after = if k < nc { own(r, k) } else { None };
            if before.is_some() && before == after {
                continue; // inside a column-spanning cell
            }
            let mut best = Edge::NONE;
            if let Some(a) = before
                && let Some(c) = g.cells.get(a)
                && c.col + c.colspan == k
            {
                pick(&mut best, Edge::of(&cell_style[a], end_side, CELL));
            }
            if let Some(b) = after
                && let Some(c) = g.cells.get(b)
                && c.col == k
            {
                pick(&mut best, Edge::of(&cell_style[b], start_side, CELL));
            }
            if k == 0 || k == nc {
                let side = if k == 0 { start_side } else { end_side };
                if let Some(Some(s)) = row_style.get(r) {
                    pick(&mut best, Edge::of(s, side, ROW));
                }
                if let Some(gi) = g.rows[r].group {
                    pick(
                        &mut best,
                        Edge::of(&group_style[gi as usize], side, ROW_GROUP),
                    );
                }
            }
            if k > 0
                && let Some(Some(s)) = col_style.get(k - 1)
            {
                pick(&mut best, Edge::of(s, end_side, COL));
            }
            if k < nc
                && let Some(Some(s)) = col_style.get(k)
            {
                pick(&mut best, Edge::of(s, start_side, COL));
            }
            if k > 0
                && let Some(gi) = g.cols[k - 1].group
                && let Some(cg) = g.col_groups.get(gi as usize)
                && cg.end == k
            {
                pick(
                    &mut best,
                    Edge::of(&colgroup_style[gi as usize], end_side, COL_GROUP),
                );
            }
            if k < nc
                && let Some(gi) = g.cols[k].group
                && let Some(cg) = g.col_groups.get(gi as usize)
                && cg.start == k
            {
                pick(
                    &mut best,
                    Edge::of(&colgroup_style[gi as usize], start_side, COL_GROUP),
                );
            }
            if k == 0 || k == nc {
                let side = if k == 0 { start_side } else { end_side };
                pick(&mut best, Edge::of(table, side, TABLE));
            }
            v[r * w + k] = best;
        }
    }
    // Per cell: the widest winner along each side.
    let widest = |edges: &mut dyn Iterator<Item = Edge>| -> Edge {
        let mut best = Edge::NONE;
        for e in edges {
            if e.used() > best.used() || (best.used() <= 0.0 && e.style == LineStyle::Hidden) {
                best = e;
            }
        }
        best
    };
    let cells = g
        .cells
        .iter()
        .map(|c| {
            let ks = c.col..(c.col + c.colspan).min(nc);
            let rs = c.row..(c.row + c.rowspan).min(nr);
            let top = widest(&mut ks.clone().map(|k| h[c.row * nc + k]));
            let bottom = widest(&mut ks.clone().map(|k| h[rs.end * nc + k]));
            let start = widest(&mut rs.clone().map(|r| v[r * w + c.col]));
            let end = widest(&mut rs.clone().map(|r| v[r * w + ks.end]));
            if rtl {
                [top, start, bottom, end]
            } else {
                [top, end, bottom, start]
            }
        })
        .collect();
    let top = (0..nc).map(|k| h[k].used()).fold(0.0f32, f32::max);
    let bottom = (0..nc)
        .map(|k| h[nr * nc + k].used())
        .fold(0.0f32, f32::max);
    // CSS 2.1 §17.6.2: the first row's outer cells give the side widths.
    let (l_edge, r_edge) = if rtl { (nc, 0) } else { (0, nc) };
    let left = v[l_edge].used();
    let right = v[r_edge].used();
    Collapsed {
        cells,
        table_half: SideOffsets::new(top / 2.0, right / 2.0, bottom / 2.0, left / 2.0),
    }
}
