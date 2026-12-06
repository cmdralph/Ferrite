//! Grid item placement (CSS Grid 2 §8): line-based placement with
//! conflict handling (§8.3, §8.3.1) and the grid item placement algorithm
//! with sparse and dense packing (§8.5).
//!
//! Placement works in explicit line indices (see [`super::template`]) and
//! returns areas in *implicit* track indices: track 0 is the first track of
//! the implicit grid, which may lie before the explicit grid.

use ferrite_css::values::{GridAutoFlow, GridLine};

use super::template::{AxisTemplate, Edge, MAX_LINE};

/// An item's placement in one axis before auto-placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AxisPlacement {
    /// Start and end lines (explicit indices), `start < end`.
    Definite(i32, i32),
    /// Auto-placed with this span.
    Auto(i32),
}

/// Resolve the placement properties of one axis (§8.3, conflict handling
/// §8.3.1). `auto_span` is the span of an item with no `span` and at most
/// one line: 1, or for a subgrid with a `<line-name-list>` the number of
/// tracks the list names (Grid 2 §9).
pub(super) fn resolve_axis(
    t: &AxisTemplate,
    start: &GridLine,
    end: &GridLine,
    auto_span: i32,
) -> AxisPlacement {
    let (s, sname) = t.edge(start, true);
    let (e, ename) = t.edge(end, false);
    let d = auto_span.clamp(1, MAX_LINE);
    match (s, e) {
        (Edge::Line(a), Edge::Line(b)) => {
            let (a, b) = if a > b { (b, a) } else { (a, b) };
            if a == b {
                AxisPlacement::Definite(a, a + 1)
            } else {
                AxisPlacement::Definite(a, b)
            }
        }
        (Edge::Line(a), Edge::Auto) => AxisPlacement::Definite(a, a.saturating_add(d)),
        (Edge::Auto, Edge::Line(b)) => AxisPlacement::Definite(b.saturating_sub(d), b),
        (Edge::Line(a), Edge::Span(n)) => {
            AxisPlacement::Definite(a, t.span_from(a, n, ename.as_deref(), true).max(a + 1))
        }
        (Edge::Span(n), Edge::Line(b)) => {
            AxisPlacement::Definite(t.span_from(b, n, sname.as_deref(), false).min(b - 1), b)
        }
        // Two spans: the end one is ignored; a span for a named line alone
        // becomes span 1 (§8.3.1).
        (Edge::Span(n), _) => AxisPlacement::Auto(if sname.is_some() { 1 } else { span(n) }),
        (Edge::Auto, Edge::Span(n)) => {
            AxisPlacement::Auto(if ename.is_some() { 1 } else { span(n) })
        }
        (Edge::Auto, Edge::Auto) => AxisPlacement::Auto(d),
    }
}

/// Clamp a placement into the first `n` tracks (a subgrid's explicit grid).
pub(super) fn clamp_to(p: AxisPlacement, n: usize) -> AxisPlacement {
    let n = i32::try_from(n.max(1)).unwrap_or(MAX_LINE);
    match p {
        AxisPlacement::Definite(a, b) => {
            let a = a.clamp(0, n - 1);
            AxisPlacement::Definite(a, b.clamp(a + 1, n))
        }
        AxisPlacement::Auto(s) => AxisPlacement::Auto(s.clamp(1, n)),
    }
}

fn span(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(MAX_LINE).clamp(1, 2 * MAX_LINE)
}

/// Placement of an absolutely positioned child of a grid container
/// (§10.1): per edge, a line or `None` for the padding edge. Spans
/// against an `auto` edge, and lines outside the implicit grid, become
/// `auto`.
pub(super) fn resolve_abspos_axis(
    t: &AxisTemplate,
    start: &GridLine,
    end: &GridLine,
) -> (Option<i32>, Option<i32>) {
    let (s, sname) = t.edge(start, true);
    let (e, ename) = t.edge(end, false);
    match (s, e) {
        (Edge::Line(a), Edge::Line(b)) => {
            let (a, b) = if a > b { (b, a) } else { (a, b) };
            if a == b {
                (Some(a), Some(a + 1))
            } else {
                (Some(a), Some(b))
            }
        }
        (Edge::Line(a), Edge::Span(n)) => {
            (Some(a), Some(t.span_from(a, n, ename.as_deref(), true)))
        }
        (Edge::Span(n), Edge::Line(b)) => {
            (Some(t.span_from(b, n, sname.as_deref(), false)), Some(b))
        }
        (Edge::Line(a), _) => (Some(a), None),
        (_, Edge::Line(b)) => (None, Some(b)),
        _ => (None, None),
    }
}

/// Input of one item to the placement algorithm.
#[derive(Clone, Copy, Debug)]
pub(super) struct PlaceInput {
    pub col: AxisPlacement,
    pub row: AxisPlacement,
}

/// A placed item: implicit track ranges `[start, end)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Area {
    pub col: (usize, usize),
    pub row: (usize, usize),
}

/// The result of placement.
#[derive(Clone, Debug, Default)]
pub(super) struct Placement {
    /// Areas, parallel to the input.
    pub areas: Vec<Area>,
    /// Explicit index of implicit track 0, per axis (≤ 0).
    pub col_origin: i32,
    pub row_origin: i32,
    /// Number of tracks in the implicit grid.
    pub cols: usize,
    pub rows: usize,
}

/// Occupied cells, as sorted disjoint intervals of minor-axis tracks per
/// major-axis track (rows for `grid-auto-flow: row`).
#[derive(Default)]
struct Occupancy {
    lines: Vec<Vec<(usize, usize)>>,
}

impl Occupancy {
    /// The first minor index ≥ `minor` from which `[minor, minor+span)`
    /// would be free in every major track of `major`, or `None` when it is
    /// free at `minor` itself. Returns `Some(next candidate)` on overlap.
    fn conflict(&self, major: (usize, usize), minor: usize, span: usize) -> Option<usize> {
        let end = minor.saturating_add(span);
        let mut next: Option<usize> = None;
        for m in major.0..major.1 {
            let Some(iv) = self.lines.get(m) else {
                break;
            };
            for &(a, b) in iv {
                if a >= end {
                    break;
                }
                if b > minor {
                    next = Some(next.map_or(b, |n: usize| n.max(b)));
                }
            }
        }
        next
    }

    fn occupy(&mut self, major: (usize, usize), minor: (usize, usize)) {
        if minor.0 >= minor.1 {
            return;
        }
        if self.lines.len() < major.1 {
            self.lines.resize_with(major.1, Vec::new);
        }
        for m in major.0..major.1 {
            let iv = &mut self.lines[m];
            let pos = iv.partition_point(|&(a, _)| a < minor.0);
            iv.insert(pos, minor);
            // Merge overlapping or touching intervals.
            let mut merged: Vec<(usize, usize)> = Vec::with_capacity(iv.len());
            for &(a, b) in iv.iter() {
                match merged.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => merged.push((a, b)),
                }
            }
            *iv = merged;
        }
    }
}

/// Track ranges of a placed item in the major and minor axes.
type MajorMinor = ((usize, usize), (usize, usize));

/// Run the grid item placement algorithm (§8.5) over items in
/// order-modified document order.
pub(super) fn place(
    items: &[PlaceInput],
    cols: &AxisTemplate,
    rows: &AxisTemplate,
    flow: GridAutoFlow,
) -> Placement {
    // Work in major/minor terms: rows are major for `grid-auto-flow: row`.
    let column_flow = flow.column;
    let (major_t, minor_t) = if column_flow {
        (cols, rows)
    } else {
        (rows, cols)
    };
    let get = |p: &PlaceInput| {
        if column_flow {
            (p.col, p.row)
        } else {
            (p.row, p.col)
        }
    };

    // Implicit grid extent from definitely placed items (step 3 for the
    // minor axis; the major axis only grows at the end afterwards).
    let mut minor_min = 0i32;
    let mut minor_max = minor_t.count();
    let mut major_min = 0i32;
    let mut major_max = major_t.count();
    let mut max_auto_minor_span = 1i32;
    for p in items {
        let (ma, mi) = get(p);
        if let AxisPlacement::Definite(a, b) = mi {
            minor_min = minor_min.min(a);
            minor_max = minor_max.max(b);
        } else if let AxisPlacement::Auto(s) = mi {
            max_auto_minor_span = max_auto_minor_span.max(s);
        }
        if let AxisPlacement::Definite(a, b) = ma {
            major_min = major_min.min(a);
            major_max = major_max.max(b);
        }
    }
    let to_idx = |line: i32, origin: i32| usize::try_from(line - origin).unwrap_or(0);
    let mut minor_count = to_idx(minor_max, minor_min);
    let mut major_count = to_idx(major_max, major_min);
    let mut occ = Occupancy::default();
    let mut out: Vec<Option<MajorMinor>> = vec![None; items.len()];

    // Step 1: items with a definite position in both axes.
    for (i, p) in items.iter().enumerate() {
        if let (AxisPlacement::Definite(a, b), AxisPlacement::Definite(c, d)) = get(p) {
            let ma = (to_idx(a, major_min), to_idx(b, major_min));
            let mi = (to_idx(c, minor_min), to_idx(d, minor_min));
            occ.occupy(ma, mi);
            out[i] = Some((ma, mi));
        }
    }
    // Step 2: items locked to a major track (definite major, auto minor).
    let mut row_cursor: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (i, p) in items.iter().enumerate() {
        if let (AxisPlacement::Definite(a, b), AxisPlacement::Auto(span)) = get(p) {
            let ma = (to_idx(a, major_min), to_idx(b, major_min));
            let span = usize::try_from(span).unwrap_or(1);
            let mut c = if flow.dense {
                0
            } else {
                row_cursor.get(&ma.0).copied().unwrap_or(0)
            };
            let mut guard = 0usize;
            while let Some(next) = occ.conflict(ma, c, span) {
                c = next.max(c + 1);
                guard += 1;
                if guard > 4 * MAX_LINE as usize {
                    break;
                }
            }
            let mi = (c, c + span);
            minor_count = minor_count.max(mi.1);
            occ.occupy(ma, mi);
            row_cursor.insert(ma.0, mi.1);
            out[i] = Some((ma, mi));
        }
    }
    // Step 3: the auto items' largest minor span widens the grid.
    minor_count = minor_count.max(usize::try_from(max_auto_minor_span).unwrap_or(1));
    let major_limit = 2 * MAX_LINE as usize + 1;

    // Step 4: the remaining items.
    let mut cursor = (0usize, 0usize); // (major, minor)
    for (i, p) in items.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        let (ma, mi) = get(p);
        let mspan = match ma {
            AxisPlacement::Auto(s) => usize::try_from(s).unwrap_or(1),
            AxisPlacement::Definite(..) => 1,
        };
        match mi {
            AxisPlacement::Definite(c, d) => {
                let minor = (to_idx(c, minor_min), to_idx(d, minor_min));
                if flow.dense {
                    cursor.0 = 0;
                } else if minor.0 < cursor.1 {
                    cursor.0 += 1;
                }
                cursor.1 = minor.0;
                let mut guard = 0usize;
                while occ
                    .conflict((cursor.0, cursor.0 + mspan), minor.0, minor.1 - minor.0)
                    .is_some()
                    && cursor.0 < major_limit
                {
                    cursor.0 += 1;
                    guard += 1;
                    if guard > major_limit {
                        break;
                    }
                }
                let major = (cursor.0, cursor.0 + mspan);
                occ.occupy(major, minor);
                major_count = major_count.max(major.1);
                out[i] = Some((major, minor));
            }
            AxisPlacement::Auto(s) => {
                let span = usize::try_from(s).unwrap_or(1).min(minor_count.max(1));
                if flow.dense {
                    cursor = (0, 0);
                }
                loop {
                    let mut found = None;
                    while cursor.1 + span <= minor_count {
                        match occ.conflict((cursor.0, cursor.0 + mspan), cursor.1, span) {
                            None => {
                                found = Some(cursor.1);
                                break;
                            }
                            Some(next) => cursor.1 = next.max(cursor.1 + 1),
                        }
                    }
                    if let Some(c) = found {
                        let major = (cursor.0, cursor.0 + mspan);
                        let minor = (c, c + span);
                        occ.occupy(major, minor);
                        major_count = major_count.max(major.1);
                        out[i] = Some((major, minor));
                        if !flow.dense {
                            cursor.1 = c + span;
                        }
                        break;
                    }
                    cursor.0 += 1;
                    cursor.1 = 0;
                    if cursor.0 >= major_limit {
                        // The grid is at its size limit: overlap the last track.
                        let major = (major_limit - 1, major_limit);
                        let minor = (0, span);
                        major_count = major_count.max(major.1);
                        out[i] = Some((major, minor));
                        break;
                    }
                }
            }
        }
    }
    let mut placement = Placement {
        areas: Vec::with_capacity(items.len()),
        ..Placement::default()
    };
    for o in out {
        let (ma, mi) = o.unwrap_or(((0, 1), (0, 1)));
        major_count = major_count.max(ma.1);
        minor_count = minor_count.max(mi.1);
        placement.areas.push(if column_flow {
            Area { col: ma, row: mi }
        } else {
            Area { col: mi, row: ma }
        });
    }
    if column_flow {
        placement.cols = major_count;
        placement.rows = minor_count;
        placement.col_origin = major_min;
        placement.row_origin = minor_min;
    } else {
        placement.cols = minor_count;
        placement.rows = major_count;
        placement.col_origin = minor_min;
        placement.row_origin = major_min;
    }
    placement
}

#[cfg(test)]
mod tests {
    use super::super::template::RepeatSpace;
    use super::*;
    use ferrite_css::values::{GridTemplate, TrackBreadth, TrackListItem, TrackSize};
    use std::sync::Arc;

    fn axis(n: usize) -> AxisTemplate {
        AxisTemplate::new(
            &GridTemplate::Tracks(vec![
                TrackListItem::Track(TrackSize::Breadth(
                    TrackBreadth::Auto
                ));
                n
            ]),
            0,
            &[],
            &Arc::from(vec![TrackSize::Breadth(TrackBreadth::Auto)]),
            RepeatSpace::default(),
        )
    }

    fn auto(span: i32) -> AxisPlacement {
        AxisPlacement::Auto(span)
    }

    #[test]
    fn sparse_and_dense_auto_placement() {
        let cols = axis(3);
        let rows = axis(0);
        let items = [
            PlaceInput {
                col: auto(2),
                row: auto(1),
            },
            PlaceInput {
                col: auto(2),
                row: auto(1),
            },
            PlaceInput {
                col: auto(1),
                row: auto(1),
            },
        ];
        let p = place(&items, &cols, &rows, GridAutoFlow::default());
        assert_eq!(
            p.areas[0],
            Area {
                col: (0, 2),
                row: (0, 1)
            }
        );
        assert_eq!(
            p.areas[1],
            Area {
                col: (0, 2),
                row: (1, 2)
            }
        );
        assert_eq!(
            p.areas[2],
            Area {
                col: (2, 3),
                row: (1, 2)
            }
        );
        let dense = place(
            &items,
            &cols,
            &rows,
            GridAutoFlow {
                column: false,
                dense: true,
            },
        );
        assert_eq!(
            dense.areas[2],
            Area {
                col: (2, 3),
                row: (0, 1)
            }
        );
        assert_eq!(dense.rows, 2);
    }

    #[test]
    fn negative_lines_extend_the_implicit_grid_backwards() {
        let cols = axis(2);
        let rows = axis(1);
        let items = [
            PlaceInput {
                col: AxisPlacement::Definite(-2, -1),
                row: AxisPlacement::Definite(0, 1),
            },
            PlaceInput {
                col: auto(1),
                row: auto(1),
            },
        ];
        let p = place(&items, &cols, &rows, GridAutoFlow::default());
        assert_eq!(p.col_origin, -2);
        assert_eq!(p.cols, 4);
        assert_eq!(p.areas[0].col, (0, 1));
        // The cursor starts at the implicit grid's first column.
        assert_eq!(
            p.areas[1],
            Area {
                col: (1, 2),
                row: (0, 1)
            }
        );
    }

    #[test]
    fn row_locked_items_and_definite_columns() {
        let cols = axis(3);
        let rows = axis(2);
        let items = [
            PlaceInput {
                col: auto(1),
                row: AxisPlacement::Definite(1, 2),
            },
            PlaceInput {
                col: auto(1),
                row: AxisPlacement::Definite(1, 2),
            },
            PlaceInput {
                col: AxisPlacement::Definite(0, 1),
                row: auto(1),
            },
            PlaceInput {
                col: AxisPlacement::Definite(0, 1),
                row: auto(1),
            },
        ];
        let p = place(&items, &cols, &rows, GridAutoFlow::default());
        assert_eq!(
            p.areas[0],
            Area {
                col: (0, 1),
                row: (1, 2)
            }
        );
        assert_eq!(
            p.areas[1],
            Area {
                col: (1, 2),
                row: (1, 2)
            }
        );
        assert_eq!(
            p.areas[2],
            Area {
                col: (0, 1),
                row: (0, 1)
            }
        );
        // Column 1 of row 1 is taken: the next free row is 2.
        assert_eq!(
            p.areas[3],
            Area {
                col: (0, 1),
                row: (2, 3)
            }
        );
    }
}
