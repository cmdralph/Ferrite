//! The table grid: rows, columns, groups and the slots cells occupy
//! (CSS 2.1 §17.2 / §17.5, CSS Tables 3 §3.3 "dimensioning the table
//! grid", HTML §4.9.12 "processing model" for `colspan`/`rowspan`/`span`).
//!
//! Built from the box tree on demand (it is cheap: linear in the number of
//! table parts). Rows are kept in *visual* order: the first
//! `table-header-group` first, the first `table-footer-group` last, every
//! other row group and row in document order (CSS 2.1 §17.2; further
//! header/footer groups are treated as row groups, CSS Tables 3 §2.1).
//!
//! HTML rules applied to `<td>`/`<th>`/`<col>`/`<colgroup>` (HTML §4.9.11,
//! §4.9.12.1): `colspan` is clamped to 1..=1000 (0 → 1), `rowspan` to
//! 0..=65534, and `rowspan=0` extends the cell to the end of its row
//! group; `span` on `col`/`colgroup` is clamped to 1..=1000. Every
//! rowspan is cut at the end of the row group (CSS Tables 3: cells never
//! span across row groups). Non-HTML table cells/columns span 1.
//!
//! Hostile input: the column count is capped at [`MAX_GRID_COLS`]; cells
//! starting beyond it are dropped (reported). Slot occupancy is tracked
//! per column as "occupied until row r", so building is
//! O(cells × colspan) with no rows × columns allocation.

use ferrite_css::values::{Display, DisplayInternal};
use ferrite_dom::{Atom, atoms};
use ferrite_gfx::compat::{self, CompatArea};

use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::Layouter;

/// HTML: `colspan` and `span` are clamped to 1000.
pub(crate) const MAX_COLSPAN: u32 = 1000;
/// HTML: `rowspan` is clamped to 65534.
pub(crate) const MAX_ROWSPAN: u32 = 65_534;
/// Total columns of one table (hostile-input cap).
pub(crate) const MAX_GRID_COLS: usize = 16_384;

#[derive(Clone, Debug)]
pub(crate) struct GRow {
    /// The row box (`None` for the implicit row of loose cells).
    pub id: Option<BoxId>,
    /// Index into [`Grid::groups`].
    pub group: Option<u32>,
    /// Loose cells (direct table children) of an implicit row.
    pub loose: Vec<BoxId>,
}

#[derive(Clone, Debug)]
pub(crate) struct GGroup {
    pub id: BoxId,
    /// Row range (visual order).
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GCell {
    pub id: BoxId,
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GCol {
    /// The `table-column` box covering this column, if any.
    pub id: Option<BoxId>,
    /// Index into [`Grid::col_groups`].
    pub group: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GColGroup {
    pub id: BoxId,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Grid {
    pub rows: Vec<GRow>,
    pub groups: Vec<GGroup>,
    pub cols: Vec<GCol>,
    pub col_groups: Vec<GColGroup>,
    /// Cells in row-major visual order.
    pub cells: Vec<GCell>,
    /// Captions in document order.
    pub captions: Vec<BoxId>,
}

impl Grid {
    pub(crate) fn ncols(&self) -> usize {
        self.cols.len()
    }
    pub(crate) fn nrows(&self) -> usize {
        self.rows.len()
    }
}

/// Is `id` a table cell box (a block container with `display: table-cell`)?
pub(crate) fn is_cell(l: &Layouter<'_>, id: BoxId) -> bool {
    let b = l.b(id);
    matches!(b.kind, BoxKind::Block { .. })
        && b.outer == Outer::TableInternal
        && b.style.display() == Display::Internal(DisplayInternal::TableCell)
}

fn is_caption(l: &Layouter<'_>, id: BoxId) -> bool {
    let b = l.b(id);
    matches!(b.kind, BoxKind::Block { .. })
        && b.outer == Outer::TableInternal
        && b.style.display() == Display::Internal(DisplayInternal::TableCaption)
}

/// HTML "rules for parsing non-negative integers" (§2.3.4.1), saturating.
pub(crate) fn parse_non_negative(s: &str) -> Option<u64> {
    let s = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let s = s.strip_prefix('+').unwrap_or(s);
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let digits = s.get(..end)?;
    if digits.is_empty() {
        return None;
    }
    let mut v: u64 = 0;
    for b in digits.bytes() {
        v = v.saturating_mul(10).saturating_add(u64::from(b - b'0'));
    }
    Some(v)
}

/// An HTML attribute of the element generating `id`, if it is one of `tags`.
fn html_attr<'a>(l: &Layouter<'a>, id: BoxId, tags: &[&Atom], attr: &Atom) -> Option<&'a str> {
    let node = l.b(id).node?;
    let el = l.doc.element(node)?;
    if !tags.iter().any(|t| el.is_html(t)) {
        return None;
    }
    el.get_attr(attr)
}

/// `colspan` of a cell (HTML §4.9.12.1 step "colspan": 0 → 1, ≤ 1000).
fn colspan(l: &Layouter<'_>, id: BoxId) -> usize {
    html_attr(l, id, &[&atoms::TD, &atoms::TH], &atoms::COLSPAN)
        .and_then(parse_non_negative)
        .map(|v| v.clamp(1, u64::from(MAX_COLSPAN)) as usize)
        .unwrap_or(1)
}

/// `rowspan` of a cell: `None` means 0 ("to the end of the row group").
fn rowspan(l: &Layouter<'_>, id: BoxId) -> Option<usize> {
    match html_attr(l, id, &[&atoms::TD, &atoms::TH], &atoms::ROWSPAN).and_then(parse_non_negative)
    {
        Some(0) => None,
        Some(v) => Some(v.min(u64::from(MAX_ROWSPAN)) as usize),
        None => Some(1),
    }
}

/// `span` of a `col`/`colgroup` (HTML §4.9.3, §4.9.4: 1..=1000).
pub(crate) fn col_span(l: &Layouter<'_>, id: BoxId) -> usize {
    html_attr(l, id, &[&atoms::COL, &atoms::COLGROUP], &atoms::SPAN)
        .and_then(parse_non_negative)
        .map(|v| v.clamp(1, u64::from(MAX_COLSPAN)) as usize)
        .unwrap_or(1)
}

/// Build the grid of table box `table`.
pub(crate) fn build(l: &Layouter<'_>, table: BoxId) -> Grid {
    let mut g = Grid::default();
    let t = l.b(table);
    // ---- columns (CSS 2.1 §17.3) ----
    let mut col_cap_reported = false;
    let mut push_cols = |g: &mut Grid, id: Option<BoxId>, group: Option<u32>, n: usize| {
        let room = MAX_GRID_COLS.saturating_sub(g.cols.len());
        if n > room && !col_cap_reported {
            col_cap_reported = true;
            compat::report(
                CompatArea::Layout,
                "table column limit",
                "columns beyond 16384 are ignored",
            );
        }
        for _ in 0..n.min(room) {
            g.cols.push(GCol { id, group });
        }
    };
    for &c in &t.children {
        match l.b(c).kind {
            BoxKind::TableColumnGroup => {
                let gi = u32::try_from(g.col_groups.len()).unwrap_or(u32::MAX);
                let start = g.cols.len();
                let kids = &l.b(c).children;
                let cols: Vec<BoxId> = kids
                    .iter()
                    .copied()
                    .filter(|&k| matches!(l.b(k).kind, BoxKind::TableColumn))
                    .collect();
                if cols.is_empty() {
                    push_cols(&mut g, None, Some(gi), col_span(l, c));
                } else {
                    for k in cols {
                        push_cols(&mut g, Some(k), Some(gi), col_span(l, k));
                    }
                }
                let end = g.cols.len();
                g.col_groups.push(GColGroup { id: c, start, end });
            }
            BoxKind::TableColumn => push_cols(&mut g, Some(c), None, col_span(l, c)),
            _ => {}
        }
    }
    // ---- rows in visual order ----
    let mut header: Option<BoxId> = None;
    let mut footer: Option<BoxId> = None;
    for &c in &t.children {
        if let BoxKind::TableRowGroup = l.b(c).kind {
            match l.b(c).style.display() {
                Display::Internal(DisplayInternal::TableHeaderGroup) if header.is_none() => {
                    header = Some(c);
                }
                Display::Internal(DisplayInternal::TableFooterGroup) if footer.is_none() => {
                    footer = Some(c);
                }
                _ => {}
            }
        }
    }
    let add_group = |g: &mut Grid, gid: BoxId| {
        let gi = u32::try_from(g.groups.len()).unwrap_or(u32::MAX);
        let start = g.rows.len();
        for &r in &l.b(gid).children {
            if matches!(l.b(r).kind, BoxKind::TableRow) {
                g.rows.push(GRow {
                    id: Some(r),
                    group: Some(gi),
                    loose: Vec::new(),
                });
            }
        }
        let end = g.rows.len();
        g.groups.push(GGroup {
            id: gid,
            start,
            end,
        });
    };
    if let Some(h) = header {
        add_group(&mut g, h);
    }
    let mut loose: Vec<BoxId> = Vec::new();
    for &c in &t.children {
        let b = l.b(c);
        if is_cell(l, c) {
            loose.push(c);
            continue;
        }
        if !loose.is_empty() && !matches!(b.kind, BoxKind::TableColumn | BoxKind::TableColumnGroup)
        {
            g.rows.push(GRow {
                id: None,
                group: None,
                loose: std::mem::take(&mut loose),
            });
        }
        match b.kind {
            BoxKind::TableRowGroup if Some(c) != header && Some(c) != footer => {
                add_group(&mut g, c);
            }
            BoxKind::TableRow => g.rows.push(GRow {
                id: Some(c),
                group: None,
                loose: Vec::new(),
            }),
            _ if is_caption(l, c) => g.captions.push(c),
            _ => {}
        }
    }
    if !loose.is_empty() {
        g.rows.push(GRow {
            id: None,
            group: None,
            loose,
        });
    }
    if let Some(f) = footer {
        add_group(&mut g, f);
    }
    // ---- cells: slot assignment (HTML §4.9.12.1, CSS 2.1 §17.5) ----
    let nrows = g.rows.len();
    // End (exclusive) of the row group of each row: rows outside groups
    // form implicit groups of consecutive rows.
    let mut group_end = vec![nrows; nrows];
    {
        let mut i = 0;
        while i < nrows {
            match g.rows[i].group {
                Some(gi) => {
                    let end = g.groups.get(gi as usize).map_or(i + 1, |x| x.end);
                    for e in group_end.iter_mut().take(end.min(nrows)).skip(i) {
                        *e = end;
                    }
                    i = end.max(i + 1);
                }
                None => {
                    let mut j = i;
                    while j < nrows && g.rows[j].group.is_none() {
                        j += 1;
                    }
                    for e in group_end.iter_mut().take(j).skip(i) {
                        *e = j;
                    }
                    i = j;
                }
            }
        }
    }
    let mut occupied_until: Vec<usize> = Vec::new();
    let mut ncols = g.cols.len();
    let mut dropped = false;
    for (ri, &end) in group_end.iter().enumerate() {
        let cells: Vec<BoxId> = match g.rows[ri].id {
            Some(r) => l
                .b(r)
                .children
                .iter()
                .copied()
                .filter(|&c| is_cell(l, c))
                .collect(),
            None => g.rows[ri].loose.clone(),
        };
        let mut col = 0usize;
        for c in cells {
            while occupied_until.get(col).is_some_and(|&u| u > ri) {
                col += 1;
            }
            if col >= MAX_GRID_COLS {
                dropped = true;
                break;
            }
            let cs = colspan(l, c).min(MAX_GRID_COLS - col);
            let rs = match rowspan(l, c) {
                Some(v) => v.min(end - ri).max(1),
                None => (end - ri).max(1),
            };
            if occupied_until.len() < col + cs {
                occupied_until.resize(col + cs, 0);
            }
            for u in occupied_until.iter_mut().skip(col).take(cs) {
                *u = ri + rs;
            }
            g.cells.push(GCell {
                id: c,
                row: ri,
                col,
                rowspan: rs,
                colspan: cs,
            });
            col += cs;
            ncols = ncols.max(col);
        }
    }
    if dropped {
        compat::report(
            CompatArea::Layout,
            "table column limit",
            "cells beyond column 16384 are ignored",
        );
    }
    g.cols.resize(ncols.min(MAX_GRID_COLS), GCol::default());
    g
}

#[cfg(test)]
mod tests {
    use super::parse_non_negative;

    #[test]
    fn non_negative_integers() {
        assert_eq!(parse_non_negative(" 3x"), Some(3));
        assert_eq!(parse_non_negative("+7"), Some(7));
        assert_eq!(parse_non_negative("-1"), None);
        assert_eq!(parse_non_negative(""), None);
        assert_eq!(
            parse_non_negative("99999999999999999999999999"),
            Some(u64::MAX)
        );
    }
}
