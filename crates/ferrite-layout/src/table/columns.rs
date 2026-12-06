//! Column measures and width distribution (CSS Tables 3 §3.8 "Computing
//! the column measures", §3.9 "Available width distribution"; CSS 2.1
//! §17.5.2.1 fixed table layout).
//!
//! All widths here are *outer* sizes of the column tracks: for the
//! separated-borders model the cells' border boxes, for the collapsing
//! model the distance between the grid lines (cell padding plus half of
//! each resolved border, CSS 2.1 §17.6.2 / CSS Tables 3 §3.8.2 "cell
//! intrinsic offsets").

use crate::style::non_neg;

/// Measures of one cell, column or column group, as contributed to the
/// columns it spans (CSS Tables 3 §3.8.2).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Measure {
    /// Outer min-content width.
    pub min: f32,
    /// Outer max-content width.
    pub max: f32,
    /// Percentage contribution, 0–100.
    pub pct: f32,
    /// Has a `width` that is a length (makes its column *constrained*).
    pub fixed: bool,
}

/// A cell's measure with its column range.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpanMeasure {
    pub col: usize,
    pub span: usize,
    pub m: Measure,
}

/// The column measures (CSS Tables 3 §3.8.3).
#[derive(Clone, Debug, Default)]
pub(crate) struct Columns {
    pub min: Vec<f32>,
    pub max: Vec<f32>,
    /// Intrinsic percentage width, 0–100.
    pub pct: Vec<f32>,
    pub constrained: Vec<bool>,
    /// Has at least one originating cell.
    pub has_cells: Vec<bool>,
}

impl Columns {
    pub(crate) fn sum_min(&self) -> f32 {
        self.min.iter().sum()
    }
    pub(crate) fn sum_max(&self) -> f32 {
        self.max.iter().sum()
    }
}

/// Compute the column measures from the column(-group) measures (`cols`,
/// one entry per column: the column's own measure, falling back to its
/// group's) and the cells' measures. `hs` is the horizontal border
/// spacing (spanning cells cover the spacing between their columns).
pub(crate) fn measure(ncols: usize, cols: &[Measure], cells: &[SpanMeasure], hs: f32) -> Columns {
    let mut c = Columns {
        min: vec![0.0; ncols],
        max: vec![0.0; ncols],
        pct: vec![0.0; ncols],
        constrained: vec![false; ncols],
        has_cells: vec![false; ncols],
    };
    // Span 1: columns and single-column cells.
    for (i, m) in cols.iter().enumerate().take(ncols) {
        c.min[i] = m.min;
        c.max[i] = m.max;
        c.pct[i] = m.pct;
        c.constrained[i] = m.fixed;
    }
    let mut multi: Vec<SpanMeasure> = Vec::new();
    for s in cells {
        if s.col >= ncols {
            continue;
        }
        c.has_cells[s.col] = true;
        if s.span <= 1 {
            let i = s.col;
            c.min[i] = c.min[i].max(s.m.min);
            c.max[i] = c.max[i].max(s.m.max);
            c.pct[i] = c.pct[i].max(s.m.pct);
            c.constrained[i] |= s.m.fixed;
        } else {
            multi.push(s.clone_clamped(ncols));
        }
    }
    for i in 0..ncols {
        c.max[i] = c.max[i].max(c.min[i]);
    }
    // Spanning cells, by increasing span (§3.8.3): each pass distributes
    // against the measures of the previous pass.
    multi.sort_by_key(|s| s.span);
    let mut i = 0;
    while i < multi.len() {
        let span = multi[i].span;
        let mut j = i;
        while j < multi.len() && multi[j].span == span {
            j += 1;
        }
        let prev_min = c.min.clone();
        let prev_max = c.max.clone();
        let prev_pct = c.pct.clone();
        for s in &multi[i..j] {
            spanning_contribution(&mut c, &prev_min, &prev_max, &prev_pct, s, hs);
        }
        i = j;
    }
    for i in 0..ncols {
        c.max[i] = non_neg(c.max[i].max(c.min[i]));
        c.min[i] = non_neg(c.min[i]);
    }
    // The intrinsic percentages of all columns add up to at most 100%,
    // left to right (§3.8.3, last step).
    let mut total = 0.0f32;
    for p in &mut c.pct {
        let v = p.clamp(0.0, (100.0 - total).max(0.0));
        *p = v;
        total += v;
    }
    c
}

impl SpanMeasure {
    fn clone_clamped(&self, ncols: usize) -> SpanMeasure {
        SpanMeasure {
            col: self.col,
            span: self.span.min(ncols - self.col),
            m: self.m,
        }
    }
}

/// One spanning cell's contribution to the columns it spans (CSS Tables 3
/// §3.8.3, "min-content/max-content width of a column based on cells of
/// span up to N").
fn spanning_contribution(
    c: &mut Columns,
    prev_min: &[f32],
    prev_max: &[f32],
    prev_pct: &[f32],
    s: &SpanMeasure,
    hs: f32,
) {
    let r = s.col..s.col + s.span;
    let base_min: f32 = prev_min[r.clone()].iter().sum();
    let base_max: f32 = prev_max[r.clone()].iter().sum();
    let spacing = hs * (s.span.saturating_sub(1)) as f32;
    let n = s.span as f32;
    // Min-content.
    let want_min = non_neg(s.m.min - spacing);
    if want_min > base_min {
        let range = base_max - base_min;
        let to_max = (want_min - base_min).min(range.max(0.0));
        let beyond = non_neg(want_min - base_max);
        for k in r.clone() {
            let mut v = prev_min[k];
            if range > 0.0 {
                v += (prev_max[k] - prev_min[k]) / range * to_max;
            }
            if beyond > 0.0 {
                v += if base_max > 0.0 {
                    prev_max[k] / base_max * beyond
                } else {
                    beyond / n
                };
            }
            c.min[k] = c.min[k].max(v);
        }
    }
    // Max-content.
    let want_max = non_neg(s.m.max - spacing);
    if want_max > base_max {
        let extra = want_max - base_max;
        for k in r.clone() {
            let v = prev_max[k]
                + if base_max > 0.0 {
                    prev_max[k] / base_max * extra
                } else {
                    extra / n
                };
            c.max[k] = c.max[k].max(v);
        }
    }
    // Percentages: only columns without one share the cell's excess.
    if s.m.pct > 0.0 {
        let have: f32 = prev_pct[r.clone()].iter().sum();
        let excess = non_neg(s.m.pct - have);
        if excess > 0.0 {
            let free: Vec<usize> = r.clone().filter(|&k| prev_pct[k] <= 0.0).collect();
            let free_max: f32 = free.iter().map(|&k| prev_max[k]).sum();
            for &k in &free {
                let share = if free_max > 0.0 {
                    prev_max[k] / free_max
                } else {
                    1.0 / free.len().max(1) as f32
                };
                c.pct[k] = c.pct[k].max(excess * share);
            }
        }
    }
}

/// The table's max-content width contribution of the columns, taking
/// percentage columns into account the way browsers do: a column of
/// `p%` with max-content `m` needs a table of `m / p%`, and the
/// non-percentage columns need `sum / (100% - total%)`.
pub(crate) fn max_with_percentages(c: &Columns, cap: f32) -> f32 {
    let sum_max = c.sum_max();
    let total_pct: f32 = c.pct.iter().sum();
    if total_pct <= 0.0 {
        return sum_max;
    }
    let mut need = sum_max;
    let mut rest = 0.0f32;
    for i in 0..c.max.len() {
        if c.pct[i] > 0.0 {
            need = need.max(c.max[i] * 100.0 / c.pct[i]);
        } else {
            rest += c.max[i];
        }
    }
    if rest > 0.0 {
        if total_pct >= 100.0 {
            need = cap;
        } else {
            need = need.max(rest * 100.0 / (100.0 - total_pct));
        }
    }
    non_neg(need.min(cap.max(sum_max)))
}

/// Distribute `assignable` among the columns (CSS Tables 3 §3.9.3, auto
/// layout): interpolate between the min-content, min-content-percentage,
/// min-content-specified and max-content sizing guesses, then hand out
/// any excess by the §3.9.3.2 rules.
pub(crate) fn distribute(c: &Columns, assignable: f32) -> Vec<f32> {
    let n = c.min.len();
    if n == 0 {
        return Vec::new();
    }
    let assignable = non_neg(assignable);
    let pct_w = |i: usize| (c.pct[i] / 100.0 * assignable).max(c.min[i]);
    let g1: Vec<f32> = c.min.clone();
    let g2: Vec<f32> = (0..n)
        .map(|i| if c.pct[i] > 0.0 { pct_w(i) } else { c.min[i] })
        .collect();
    let g3: Vec<f32> = (0..n)
        .map(|i| {
            if c.pct[i] > 0.0 {
                pct_w(i)
            } else if c.constrained[i] {
                c.max[i]
            } else {
                c.min[i]
            }
        })
        .collect();
    let g4: Vec<f32> = (0..n)
        .map(|i| if c.pct[i] > 0.0 { pct_w(i) } else { c.max[i] })
        .collect();
    let guesses = [&g1, &g2, &g3, &g4];
    let sums: Vec<f32> = guesses.iter().map(|g| g.iter().sum()).collect();
    if assignable <= sums[0] {
        return g1;
    }
    for k in 1..4 {
        if assignable <= sums[k] {
            let (a, b) = (guesses[k - 1], guesses[k]);
            let span = sums[k] - sums[k - 1];
            let t = if span > 0.0 {
                ((assignable - sums[k - 1]) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            return (0..n).map(|i| a[i] + (b[i] - a[i]) * t).collect();
        }
    }
    // Wider than every guess: distribute the excess (§3.9.3.2).
    let mut w = g4;
    let excess = assignable - sums[3];
    grow(&mut w, excess, c);
    w
}

/// Give `excess` to the columns of `w` per CSS Tables 3 §3.9.3.2.
fn grow(w: &mut [f32], excess: f32, c: &Columns) {
    let n = w.len();
    let pick = |f: &dyn Fn(usize) -> bool| -> Vec<usize> { (0..n).filter(|&i| f(i)).collect() };
    let proportional = |w: &mut [f32], set: &[usize], weight: &dyn Fn(usize) -> f32| {
        let total: f32 = set.iter().map(|&i| weight(i)).sum();
        for &i in set {
            w[i] += if total > 0.0 {
                excess * weight(i) / total
            } else {
                excess / set.len() as f32
            };
        }
    };
    let set = pick(&|i| !c.constrained[i] && c.pct[i] <= 0.0 && c.has_cells[i] && c.max[i] > 0.0);
    if !set.is_empty() {
        return proportional(w, &set, &|i| c.max[i]);
    }
    let set = pick(&|i| !c.constrained[i] && c.pct[i] <= 0.0 && c.has_cells[i]);
    if !set.is_empty() {
        return proportional(w, &set, &|_| 1.0);
    }
    let set = pick(&|i| c.constrained[i] && c.pct[i] <= 0.0 && c.max[i] > 0.0);
    if !set.is_empty() {
        return proportional(w, &set, &|i| c.max[i]);
    }
    let set = pick(&|i| c.pct[i] > 0.0);
    if !set.is_empty() {
        return proportional(w, &set, &|i| c.pct[i]);
    }
    let set = pick(&|i| c.has_cells[i]);
    if !set.is_empty() {
        return proportional(w, &set, &|_| 1.0);
    }
    let all: Vec<usize> = (0..n).collect();
    proportional(w, &all, &|_| 1.0);
}

/// A column's width in fixed table layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FixedWidth {
    Auto,
    /// Outer width in px.
    Length(f32),
    /// Percentage of the assignable width (0–100) plus the cell's
    /// horizontal padding and border (a cell's percentage `width` sizes
    /// its content box, CSS 2.1 §17.5.2.1).
    Percent(f32, f32),
}

/// Fixed table layout (CSS 2.1 §17.5.2.1, CSS Tables 3 §3.9.3.1):
/// columns with a width keep it (percentages of `assignable`, scaled down
/// when they overflow), the others share what is left equally; any
/// excess goes to the auto columns, then to the length columns, then to
/// the percentage columns, then equally.
pub(crate) fn fixed_widths(cols: &[FixedWidth], assignable: f32) -> Vec<f32> {
    let n = cols.len();
    let assignable = non_neg(assignable);
    let mut w: Vec<f32> = cols
        .iter()
        .map(|c| match c {
            FixedWidth::Length(v) => non_neg(*v),
            FixedWidth::Percent(p, extra) => non_neg(p / 100.0 * assignable + extra),
            FixedWidth::Auto => 0.0,
        })
        .collect();
    let pct_total: f32 = (0..n)
        .filter(|&i| matches!(cols[i], FixedWidth::Percent(..)))
        .map(|i| w[i])
        .sum();
    let len_total: f32 = (0..n)
        .filter(|&i| matches!(cols[i], FixedWidth::Length(_)))
        .map(|i| w[i])
        .sum();
    if pct_total > 0.0 && pct_total + len_total > assignable {
        let room = non_neg(assignable - len_total);
        let k = room / pct_total;
        for i in 0..n {
            if matches!(cols[i], FixedWidth::Percent(..)) {
                w[i] *= k;
            }
        }
    }
    let used: f32 = w.iter().sum();
    let left = non_neg(assignable - used);
    if left <= 0.0 {
        return w;
    }
    let autos: Vec<usize> = (0..n).filter(|&i| cols[i] == FixedWidth::Auto).collect();
    if !autos.is_empty() {
        let each = left / autos.len() as f32;
        for i in autos {
            w[i] += each;
        }
        return w;
    }
    for kind in 0..2 {
        let set: Vec<usize> = (0..n)
            .filter(|&i| match cols[i] {
                FixedWidth::Length(v) => kind == 0 && v > 0.0,
                FixedWidth::Percent(p, _) => kind == 1 && p > 0.0,
                FixedWidth::Auto => false,
            })
            .collect();
        let total: f32 = set.iter().map(|&i| w[i]).sum();
        if !set.is_empty() && total > 0.0 {
            for &i in &set {
                w[i] += left * w[i] / total;
            }
            return w;
        }
    }
    if n > 0 {
        let each = left / n as f32;
        for v in &mut w {
            *v += each;
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(min: f32, max: f32) -> Measure {
        Measure {
            min,
            max,
            ..Measure::default()
        }
    }

    fn cell(col: usize, span: usize, m: Measure) -> SpanMeasure {
        SpanMeasure { col, span, m }
    }

    #[test]
    fn guesses_interpolate_and_excess_follows_max() {
        let c = measure(
            2,
            &[Measure::default(); 2],
            &[cell(0, 1, m(10.0, 100.0)), cell(1, 1, m(20.0, 50.0))],
            0.0,
        );
        // Between min (30) and max (150): proportional to max - min.
        let w = distribute(&c, 90.0);
        assert!((w[0] - 10.0 - 90.0 * 0.5).abs() < 0.01, "{w:?}");
        assert!((w[0] + w[1] - 90.0).abs() < 0.01);
        // Wider than max: proportional to max.
        let w = distribute(&c, 300.0);
        assert!((w[0] - 200.0).abs() < 0.01, "{w:?}");
        assert!((w[1] - 100.0).abs() < 0.01, "{w:?}");
    }

    #[test]
    fn percentage_columns() {
        let pct = Measure {
            min: 10.0,
            max: 10.0,
            pct: 50.0,
            fixed: false,
        };
        let c = measure(
            2,
            &[Measure::default(); 2],
            &[cell(0, 1, pct), cell(1, 1, m(10.0, 20.0))],
            0.0,
        );
        let w = distribute(&c, 400.0);
        assert_eq!(w[0], 200.0, "{w:?}");
        assert_eq!(w[1], 200.0, "{w:?}");
        // 50% of a column with max 10 and another with max 20: 40 total.
        assert_eq!(max_with_percentages(&c, 1e6), 40.0);
    }

    #[test]
    fn spanning_cells_distribute_by_max() {
        let c = measure(
            2,
            &[Measure::default(); 2],
            &[
                cell(0, 1, m(10.0, 10.0)),
                cell(1, 1, m(10.0, 30.0)),
                cell(0, 2, m(100.0, 200.0)),
            ],
            4.0,
        );
        // 100 - 4 spacing = 96 min across [10, 10]..[10, 30]: beyond max (40)
        // by 56, split 1:3.
        assert!((c.min[0] + c.min[1] - 96.0).abs() < 0.01, "{c:?}");
        assert!((c.max[0] + c.max[1] - 196.0).abs() < 0.01, "{c:?}");
        assert!(c.max[1] > c.max[0]);
    }

    #[test]
    fn fixed_layout_columns() {
        let w = fixed_widths(
            &[
                FixedWidth::Length(100.0),
                FixedWidth::Auto,
                FixedWidth::Percent(25.0, 0.0),
            ],
            400.0,
        );
        assert_eq!(w, vec![100.0, 200.0, 100.0]);
        let w = fixed_widths(
            &[FixedWidth::Length(100.0), FixedWidth::Length(100.0)],
            400.0,
        );
        assert_eq!(w, vec![200.0, 200.0]);
        // Overflowing percentages are scaled down.
        let w = fixed_widths(
            &[
                FixedWidth::Percent(80.0, 0.0),
                FixedWidth::Percent(80.0, 0.0),
            ],
            100.0,
        );
        assert_eq!(w, vec![50.0, 50.0]);
    }
}
