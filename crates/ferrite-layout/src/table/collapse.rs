//! The collapsing border model (CSS 2.1 §17.6.2, CSS Tables 3 §3.7.1):
//! border conflict resolution per grid edge segment, and the painted
//! pieces of the resolved borders (CSS Tables 3 §5.3.3.1).
//!
//! Every edge segment of the grid (one slot long) collects the borders of
//! the cells, rows, row groups, columns, column groups and the table that
//! touch it, and keeps the winner of §17.6.2.1: `hidden` beats everything,
//! `none` loses to everything, then the wider border, then the style
//! (double, solid, dashed, dotted, ridge, outset, groove, inset), then the
//! origin (cell, row, row group, column, column group, table), then the
//! box further left (right in `rtl` tables) or further up.
//!
//! Rows and columns with `visibility: collapse` are removed from the grid
//! first (CSS 2.1 §17.5.5: "as if" they were not there), so the borders on
//! either side of a collapsed track meet and are resolved against each
//! other.
//!
//! Layout gives each cell, per side, the widest winner along that side (a
//! cell spanning several rows or columns has several segments per side)
//! and lays it out with half of it (CSS 2.1 §17.6.2: borders are centred
//! on the grid lines). The table's own border widths are half of the
//! widest outer winners on each side (CSS Tables 3 §3.7.1: "half the
//! maximum width"; CSS 2.1 used the first row for left and right).
//!
//! [`segments`] then turns the edge grid into the pieces paint draws
//! ([`CollapsedBorders`]): each segment centred on its grid line, joints
//! owned by the winner of the borders meeting there, runs merged.
//!
//! Hostile input: resolution allocates two edge arrays of about rows ×
//! columns entries; tables above [`MAX_SLOTS`] slots fall back to each
//! cell keeping and painting its own borders (reported).

use ferrite_css::ComputedStyle;
use ferrite_css::values::{Direction, LineStyle};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Color, Rect, SideOffsets};

use super::grid::Grid;
use crate::flow::Layouter;
use crate::fragment::{CollapsedBorderSegment, CollapsedBorders};
use crate::style::non_neg;

/// Largest grid (rows × columns) resolved edge by edge.
pub(crate) const MAX_SLOTS: usize = 500_000;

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

    /// Is anything drawn for this border?
    fn drawn(&self) -> bool {
        self.used() > 0.0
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

/// The resolved edges of the grid of visible tracks.
#[derive(Clone, Debug, Default)]
pub(crate) struct EdgeGrid {
    /// Visible rows and columns (indices into `Grid::rows`/`Grid::cols`),
    /// in order: the compact grid the edges are indexed by.
    pub rows: Vec<usize>,
    pub cols: Vec<usize>,
    /// `(rows + 1) × cols` horizontal edges, edge `(i, k)` above compact
    /// row `i`, at `i * cols + k`.
    h: Vec<Edge>,
    /// `rows × (cols + 1)` vertical edges, edge `(i, k)` before (on the
    /// inline-start side of) compact column `k`, at `i * (cols + 1) + k`.
    v: Vec<Edge>,
}

/// Result of conflict resolution.
#[derive(Clone, Debug, Default)]
pub(crate) struct Collapsed {
    /// Per cell (same order as `Grid::cells`): top, right, bottom, left
    /// (fully collapsed cells: none).
    pub cells: Vec<[Edge; 4]>,
    /// The table's used border widths: half of the outer winners.
    pub table_half: SideOffsets,
    /// The edge grid (`None` when cells keep their own borders: no
    /// visible rows or columns, or a huge table).
    pub grid: Option<EdgeGrid>,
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

/// Prefix counts of visible tracks: `map[i]` is the number of visible
/// tracks before track `i` (`map.len() == visible.len() + 1`), so a track
/// range `a..b` covers compact tracks `map[a]..map[b]`.
fn compact_map(visible: &[bool]) -> (Vec<usize>, Vec<usize>) {
    let mut map = Vec::with_capacity(visible.len() + 1);
    let mut kept = Vec::new();
    for (i, &v) in visible.iter().enumerate() {
        map.push(kept.len());
        if v {
            kept.push(i);
        }
    }
    map.push(kept.len());
    (kept, map)
}

/// Resolve the collapsed borders of `g` (table style `table`), leaving
/// out the tracks whose `*_visible` entry is false.
pub(crate) fn resolve<'a>(
    l: &Layouter<'a>,
    g: &Grid,
    table: &ComputedStyle,
    row_visible: &[bool],
    col_visible: &[bool],
) -> Collapsed {
    let rtl = table.inherited.direction == Direction::Rtl;
    let (vrows, rmap) = compact_map(row_visible);
    let (vcols, cmap) = compact_map(col_visible);
    let nr = vrows.len();
    let nc = vcols.len();
    let at = |map: &[usize], i: usize| map.get(i).or(map.last()).copied().unwrap_or(0);
    // Compact slot ranges of the cells: rows r0..r1, columns c0..c1.
    let ranges: Vec<(usize, usize, usize, usize)> = g
        .cells
        .iter()
        .map(|c| {
            let r1 = (c.row + c.rowspan).min(row_visible.len());
            let c1 = (c.col + c.colspan).min(col_visible.len());
            (
                at(&rmap, c.row),
                at(&rmap, r1),
                at(&cmap, c.col),
                at(&cmap, c1),
            )
        })
        .collect();
    if nr == 0 || nc == 0 || nr.saturating_mul(nc) > MAX_SLOTS {
        if nr.saturating_mul(nc) > MAX_SLOTS {
            compat::report(
                CompatArea::Layout,
                "border-collapse on a huge table",
                "cells keep their own borders above 500k grid slots",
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
            grid: None,
        };
    }
    // Slot owners (cell index, u32::MAX for empty slots), compact grid.
    let mut owner = vec![u32::MAX; nr * nc];
    for (ci, &(r0, r1, c0, c1)) in ranges.iter().enumerate() {
        for r in r0..r1.min(nr) {
            for k in c0..c1.min(nc) {
                if let Some(o) = owner.get_mut(r * nc + k) {
                    *o = u32::try_from(ci).unwrap_or(u32::MAX);
                }
            }
        }
    }
    // Borrowed styles (the box tree outlives this pass).
    let style_of = |id: Option<crate::box_tree::BoxId>| -> Option<&'a ComputedStyle> {
        id.map(|i| &*l.b(i).style)
    };
    let cell_style: Vec<&ComputedStyle> = g.cells.iter().map(|c| &*l.b(c.id).style).collect();
    let row_style: Vec<Option<&ComputedStyle>> =
        vrows.iter().map(|&r| style_of(g.rows[r].id)).collect();
    let col_style: Vec<Option<&ComputedStyle>> =
        vcols.iter().map(|&k| style_of(g.cols[k].id)).collect();
    // Groups per compact track, with their compact ranges.
    let row_group: Vec<Option<(&ComputedStyle, usize, usize)>> = vrows
        .iter()
        .map(|&r| {
            let gi = g.rows[r].group?;
            let gr = g.groups.get(gi as usize)?;
            Some((
                &*l.b(gr.id).style,
                at(&rmap, gr.start),
                at(&rmap, gr.end.min(row_visible.len())),
            ))
        })
        .collect();
    let col_group: Vec<Option<(&ComputedStyle, usize, usize)>> = vcols
        .iter()
        .map(|&k| {
            let gi = g.cols[k].group?;
            let cg = g.col_groups.get(gi as usize)?;
            Some((
                &*l.b(cg.id).style,
                at(&cmap, cg.start),
                at(&cmap, cg.end.min(col_visible.len())),
            ))
        })
        .collect();
    let own = |r: usize, k: usize| -> Option<usize> {
        owner
            .get(r * nc + k)
            .copied()
            .filter(|&o| o != u32::MAX)
            .map(|o| o as usize)
    };
    // Horizontal edges: (nr + 1) × nc, edge r above compact row r.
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
                && ranges.get(a).is_some_and(|x| x.1 == r)
            {
                pick(&mut best, Edge::of(cell_style[a], 2, CELL));
            }
            if let Some(b) = below
                && ranges.get(b).is_some_and(|x| x.0 == r)
            {
                pick(&mut best, Edge::of(cell_style[b], 0, CELL));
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
                && let Some(Some((s, _, end))) = row_group.get(r - 1)
                && *end == r
            {
                pick(&mut best, Edge::of(s, 2, ROW_GROUP));
            }
            if r < nr
                && let Some(Some((s, start, _))) = row_group.get(r)
                && *start == r
            {
                pick(&mut best, Edge::of(s, 0, ROW_GROUP));
            }
            if r == 0 || r == nr {
                let side = if r == 0 { 0 } else { 2 };
                if let Some(Some(s)) = col_style.get(k) {
                    pick(&mut best, Edge::of(s, side, COL));
                }
                if let Some(Some((s, _, _))) = col_group.get(k) {
                    pick(&mut best, Edge::of(s, side, COL_GROUP));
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
                && ranges.get(a).is_some_and(|x| x.3 == k)
            {
                pick(&mut best, Edge::of(cell_style[a], end_side, CELL));
            }
            if let Some(b) = after
                && ranges.get(b).is_some_and(|x| x.2 == k)
            {
                pick(&mut best, Edge::of(cell_style[b], start_side, CELL));
            }
            if k == 0 || k == nc {
                let side = if k == 0 { start_side } else { end_side };
                if let Some(Some(s)) = row_style.get(r) {
                    pick(&mut best, Edge::of(s, side, ROW));
                }
                if let Some(Some((s, _, _))) = row_group.get(r) {
                    pick(&mut best, Edge::of(s, side, ROW_GROUP));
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
                && let Some(Some((s, _, end))) = col_group.get(k - 1)
                && *end == k
            {
                pick(&mut best, Edge::of(s, end_side, COL_GROUP));
            }
            if k < nc
                && let Some(Some((s, start, _))) = col_group.get(k)
                && *start == k
            {
                pick(&mut best, Edge::of(s, start_side, COL_GROUP));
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
    let cells = ranges
        .iter()
        .map(|&(r0, r1, c0, c1)| {
            if r0 >= r1 || c0 >= c1 {
                return [Edge::NONE; 4];
            }
            let ks = c0..c1.min(nc);
            let rs = r0..r1.min(nr);
            let top = widest(&mut ks.clone().map(|k| h[r0 * nc + k]));
            let bottom = widest(&mut ks.clone().map(|k| h[rs.end * nc + k]));
            let start = widest(&mut rs.clone().map(|r| v[r * w + c0]));
            let end = widest(&mut rs.clone().map(|r| v[r * w + ks.end]));
            if rtl {
                [top, start, bottom, end]
            } else {
                [top, end, bottom, start]
            }
        })
        .collect();
    let max_used = |it: &mut dyn Iterator<Item = Edge>| it.map(|e| e.used()).fold(0.0f32, f32::max);
    let top = max_used(&mut (0..nc).map(|k| h[k]));
    let bottom = max_used(&mut (0..nc).map(|k| h[nr * nc + k]));
    let start = max_used(&mut (0..nr).map(|r| v[r * w]));
    let end = max_used(&mut (0..nr).map(|r| v[r * w + nc]));
    let (left, right) = if rtl { (end, start) } else { (start, end) };
    Collapsed {
        cells,
        table_half: SideOffsets::new(top / 2.0, right / 2.0, bottom / 2.0, left / 2.0),
        grid: Some(EdgeGrid {
            rows: vrows,
            cols: vcols,
            h,
            v,
        }),
    }
}

/// Who owns a joint (a grid-line crossing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Nobody,
    /// The horizontal segment before the joint (inline-start side).
    Before,
    Above,
    After,
    Below,
}

#[derive(Clone, Copy, Debug)]
struct Joint {
    owner: Owner,
    /// Widest vertical (`vw`) and horizontal (`hw`) border meeting here.
    vw: f32,
    hw: f32,
}

/// CSS 2.1 §17.6.3: `inset` is drawn as `ridge`, `outset` as `groove` in
/// the collapsing border model.
fn drawn_style(s: LineStyle) -> LineStyle {
    match s {
        LineStyle::Inset => LineStyle::Ridge,
        LineStyle::Outset => LineStyle::Groove,
        s => s,
    }
}

/// A run of segments being merged along one grid line.
struct Run {
    start: f32,
    end: f32,
    edge: Edge,
}

fn same_border(a: &Edge, b: &Edge) -> bool {
    a.used() == b.used() && drawn_style(a.style) == drawn_style(b.style) && a.color == b.color
}

/// The painted pieces of the resolved borders (see
/// [`crate::fragment::CollapsedBorders`]). `xs` are the compact column
/// lines (`cols + 1` offsets from the table's inline-start border edge),
/// `ys` the compact row lines (`rows + 1`), `tw` the table's width
/// (mirrors `xs` in `rtl` tables). Segments are relative to the table
/// grid box.
pub(crate) fn segments(
    grid: &EdgeGrid,
    xs: &[f32],
    ys: &[f32],
    rtl: bool,
    tw: f32,
) -> CollapsedBorders {
    let nr = grid.rows.len();
    let nc = grid.cols.len();
    let mut out = CollapsedBorders::default();
    if xs.len() != nc + 1 || ys.len() != nr + 1 {
        return out;
    }
    let w = nc + 1;
    let hedge = |i: usize, k: usize| grid.h.get(i * nc + k).copied().unwrap_or(Edge::NONE);
    let vedge = |i: usize, k: usize| grid.v.get(i * w + k).copied().unwrap_or(Edge::NONE);
    // Joint owners: candidates in tie order (before, above, after, below).
    let mut joints = Vec::with_capacity((nr + 1) * w);
    for i in 0..=nr {
        for k in 0..=nc {
            let cands = [
                (Owner::Before, (k > 0).then(|| hedge(i, k - 1))),
                (Owner::Above, (i > 0).then(|| vedge(i - 1, k))),
                (Owner::After, (k < nc).then(|| hedge(i, k))),
                (Owner::Below, (i < nr).then(|| vedge(i, k))),
            ];
            let mut owner = Owner::Nobody;
            let mut best = Edge::NONE;
            let (mut vw, mut hw) = (0.0f32, 0.0f32);
            for (who, e) in cands {
                let Some(e) = e.filter(Edge::drawn) else {
                    continue;
                };
                match who {
                    Owner::Before | Owner::After => hw = hw.max(e.used()),
                    _ => vw = vw.max(e.used()),
                }
                if owner == Owner::Nobody || e.beats(&best) {
                    owner = who;
                    best = e;
                }
            }
            joints.push(Joint { owner, vw, hw });
        }
    }
    let joint = |i: usize, k: usize| {
        joints.get(i * w + k).copied().unwrap_or(Joint {
            owner: Owner::Nobody,
            vw: 0.0,
            hw: 0.0,
        })
    };
    let phys_x = |x: f32| if rtl { tw - x } else { x };
    let flush = |run: Option<Run>, line: f32, horizontal: bool, out: &mut CollapsedBorders| {
        let Some(run) = run else { return };
        let width = run.edge.used();
        let len = run.end - run.start;
        if !(len > 0.0 && width > 0.0) || run.edge.color.is_transparent() {
            return;
        }
        let rect = if horizontal {
            let (a, b) = (phys_x(run.start), phys_x(run.end));
            Rect::new(a.min(b), line - width / 2.0, len, width)
        } else {
            Rect::new(phys_x(line) - width / 2.0, run.start, width, len)
        };
        if !rect.is_finite() {
            return;
        }
        out.segments.push(CollapsedBorderSegment {
            rect,
            horizontal,
            style: drawn_style(run.edge.style),
            color: run.edge.color,
        });
    };
    // Horizontal lines, segments in logical order.
    for (i, &y) in ys.iter().enumerate() {
        let mut run: Option<Run> = None;
        for k in 0..nc {
            let e = hedge(i, k);
            if !e.drawn() {
                flush(run.take(), y, true, &mut out);
                continue;
            }
            let (j0, j1) = (joint(i, k), joint(i, k + 1));
            let start = xs[k]
                + if j0.owner == Owner::After {
                    -j0.vw / 2.0
                } else {
                    j0.vw / 2.0
                };
            let end = xs[k + 1]
                + if j1.owner == Owner::Before {
                    j1.vw / 2.0
                } else {
                    -j1.vw / 2.0
                };
            match &mut run {
                Some(r) if same_border(&r.edge, &e) && (r.end - start).abs() < 0.01 => {
                    r.end = end;
                }
                _ => {
                    flush(run.take(), y, true, &mut out);
                    run = Some(Run {
                        start,
                        end,
                        edge: e,
                    });
                }
            }
        }
        flush(run.take(), y, true, &mut out);
    }
    // Vertical lines, top to bottom.
    for (k, &x) in xs.iter().enumerate() {
        let mut run: Option<Run> = None;
        for i in 0..nr {
            let e = vedge(i, k);
            if !e.drawn() {
                flush(run.take(), x, false, &mut out);
                continue;
            }
            let (j0, j1) = (joint(i, k), joint(i + 1, k));
            let start = ys[i]
                + if j0.owner == Owner::Below {
                    -j0.hw / 2.0
                } else {
                    j0.hw / 2.0
                };
            let end = ys[i + 1]
                + if j1.owner == Owner::Above {
                    j1.hw / 2.0
                } else {
                    -j1.hw / 2.0
                };
            match &mut run {
                Some(r) if same_border(&r.edge, &e) && (r.end - start).abs() < 0.01 => {
                    r.end = end;
                }
                _ => {
                    flush(run.take(), x, false, &mut out);
                    run = Some(Run {
                        start,
                        end,
                        edge: e,
                    });
                }
            }
        }
        flush(run.take(), x, false, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: f32, color: Color, origin: u8) -> Edge {
        Edge {
            width,
            style: LineStyle::Solid,
            color,
            origin,
        }
    }

    /// A 1×2 grid: the shared vertical edge is wider than the horizontal
    /// ones, so it owns the joints on the top and bottom lines and the
    /// horizontal borders stop at its edges.
    #[test]
    fn joints_belong_to_the_widest_border() {
        let red = Color::new(1.0, 0.0, 0.0, 1.0);
        let blue = Color::new(0.0, 0.0, 1.0, 1.0);
        let thin = solid(2.0, red, CELL);
        let wide = solid(6.0, blue, CELL);
        let grid = EdgeGrid {
            rows: vec![0],
            cols: vec![0, 1],
            h: vec![thin, thin, thin, thin],
            v: vec![thin, wide, thin],
        };
        let out = segments(&grid, &[0.0, 50.0, 100.0], &[0.0, 20.0], false, 100.0);
        let hs: Vec<Rect> = out
            .segments
            .iter()
            .filter(|s| s.horizontal)
            .map(|s| s.rect)
            .collect();
        // Top line: [-1, 47) owned left corner, then (53, 101].
        assert_eq!(hs[0], Rect::new(-1.0, -1.0, 48.0, 2.0));
        assert_eq!(hs[1], Rect::new(53.0, -1.0, 48.0, 2.0));
        let wide_seg = out
            .segments
            .iter()
            .find(|s| !s.horizontal && s.color == blue)
            .map(|s| s.rect);
        // The wide border covers both joints fully (top -1 to bottom 21).
        assert_eq!(wide_seg, Some(Rect::new(47.0, -1.0, 6.0, 22.0)));
    }

    /// Equal borders: the joint goes to the one before it (left in
    /// `ltr`), so identical runs merge across it.
    #[test]
    fn equal_borders_merge_into_runs() {
        let c = Color::new(0.0, 0.5, 0.0, 1.0);
        let e = solid(4.0, c, CELL);
        let grid = EdgeGrid {
            rows: vec![0, 1],
            cols: vec![0, 1],
            h: vec![e; 6],
            v: vec![e; 6],
        };
        let out = segments(&grid, &[0.0, 10.0, 20.0], &[0.0, 10.0, 20.0], false, 20.0);
        // Three horizontal runs; the top one owns both top corners, the
        // others start after the left edge (whose joints go to the border
        // above them, the first candidate there).
        let hs: Vec<Rect> = out
            .segments
            .iter()
            .filter(|s| s.horizontal)
            .map(|s| s.rect)
            .collect();
        assert_eq!(hs.len(), 3);
        assert_eq!(hs[0], Rect::new(-2.0, -2.0, 24.0, 4.0));
        assert_eq!(hs[1], Rect::new(2.0, 8.0, 20.0, 4.0));
        let vs: Vec<Rect> = out
            .segments
            .iter()
            .filter(|s| !s.horizontal)
            .map(|s| s.rect)
            .collect();
        // The left line is one run through its joints; the inner and
        // right lines stop at the horizontal runs (two 6px pieces each).
        assert_eq!(vs.len(), 5);
        assert_eq!(vs[0], Rect::new(-2.0, 2.0, 4.0, 20.0));
        assert_eq!(vs[1], Rect::new(8.0, 2.0, 4.0, 6.0));
        // No overlap and no gap: the pieces cover the 24×24 square minus
        // the four 6×6 cell interiors exactly once.
        let area: f32 = out
            .segments
            .iter()
            .map(|s| s.rect.width() * s.rect.height())
            .sum();
        assert_eq!(area, 24.0 * 24.0 - 4.0 * 36.0);
    }

    #[test]
    fn rtl_mirrors_and_styles_map() {
        let c = Color::BLACK;
        let inset = Edge {
            width: 2.0,
            style: LineStyle::Inset,
            color: c,
            origin: CELL,
        };
        let grid = EdgeGrid {
            rows: vec![0],
            cols: vec![0, 1],
            h: vec![Edge::NONE, inset, Edge::NONE, Edge::NONE],
            v: vec![Edge::NONE; 3],
        };
        // Logical column 1 is on the left in rtl: [0, 40) of a 100px table
        // whose columns are 60 (logical 0) and 40 wide.
        let out = segments(&grid, &[0.0, 60.0, 100.0], &[0.0, 10.0], true, 100.0);
        assert_eq!(out.segments.len(), 1);
        assert_eq!(out.segments[0].rect, Rect::new(0.0, -1.0, 40.0, 2.0));
        assert_eq!(out.segments[0].style, LineStyle::Ridge);
    }
}
