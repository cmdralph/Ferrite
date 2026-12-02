//! Tables (CSS 2.1 §17, CSS Tables 3). FIRST VERSION.
//!
//! Interface used by block layout: [`layout_table`] lays out a
//! [`BoxKind::Table`] box as an independent formatting context, and
//! [`intrinsic`] gives its min/max-content widths. The box builder
//! (`box_tree::build`) already generated the missing anonymous rows and
//! cells (CSS 2.1 §17.2.1, simplified).
//!
//! Algorithm: a simplified automatic table layout (CSS 2.1 §17.5.2.2):
//! build the slot grid with `colspan`/`rowspan`; column min/max widths from
//! the cells' min/max-content widths (spanning cells distribute their
//! excess evenly); the table width is the max-content width capped by the
//! available width (never below the min-content width) or the specified
//! width; columns get min + a share of the remaining space proportional to
//! (max − min), or max plus a share proportional to max. Cells are laid out
//! at their column widths, rows are as tall as their tallest single-row
//! cell (with baseline alignment), rowspanning cells grow their last row,
//! and cells are stretched to the row height with their content moved per
//! `vertical-align` (top, middle, bottom, baseline). `border-spacing`
//! separates cells; `border-collapse: collapse` is approximated as zero
//! spacing with full cell borders (reported).
//!
//! Not yet: `table-layout: fixed`, percentage column widths, collapsing
//! borders, `visibility: collapse`, column backgrounds.

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{BorderCollapse, CaptionSide, Display, DisplayInternal, VerticalAlign};
use ferrite_dom::atoms;
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Point, Rect, SideOffsets};

use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{
    BoxOutput, Cb, IntrinsicSizes, Layouter, WidthMode, overflow_of, positioned, relative_offset,
};
use crate::fragment::{BoxFragment, BoxFragmentKind, Fragment, LineFragment};
use crate::style::{
    border, margins_zero_auto, non_neg, padding, pb_h, pb_v, size_length, to_content,
};

const MAX_COLS: usize = 1000;
const MAX_SPAN_ROWS: usize = 65_534;

struct Cell {
    id: BoxId,
    row: usize,
    col: usize,
    colspan: usize,
    rowspan: usize,
}

struct Row {
    id: BoxId,
    group: Option<BoxId>,
}

struct Grid {
    rows: Vec<Row>,
    cells: Vec<Cell>,
    ncols: usize,
    captions: Vec<BoxId>,
}

fn span_attr(l: &Layouter<'_>, id: BoxId, attr: &ferrite_dom::Atom, max: usize) -> usize {
    let Some(node) = l.b(id).node else {
        return 1;
    };
    let Some(el) = l.doc.element(node) else {
        return 1;
    };
    if !(el.is_html(&atoms::TD) || el.is_html(&atoms::TH)) {
        return 1;
    }
    el.get_attr(attr)
        .and_then(|v| {
            let v = v.trim();
            let end = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
            v.get(..end)?.parse::<usize>().ok()
        })
        .filter(|&v| v >= 1)
        .unwrap_or(1)
        .min(max)
}

fn build_grid(l: &Layouter<'_>, table: BoxId) -> Grid {
    let t = l.b(table);
    let mut head = Vec::new();
    let mut body = Vec::new();
    let mut foot = Vec::new();
    let mut captions = Vec::new();
    for &c in &t.children {
        let b = l.b(c);
        match &b.kind {
            BoxKind::TableRowGroup => {
                let target = match b.style.display() {
                    Display::Internal(DisplayInternal::TableHeaderGroup) => &mut head,
                    Display::Internal(DisplayInternal::TableFooterGroup) => &mut foot,
                    _ => &mut body,
                };
                for &r in &b.children {
                    if matches!(l.b(r).kind, BoxKind::TableRow) {
                        target.push(Row {
                            id: r,
                            group: Some(c),
                        });
                    }
                }
            }
            BoxKind::TableRow => body.push(Row { id: c, group: None }),
            BoxKind::Block { .. }
                if b.outer == Outer::TableInternal
                    && b.style.display() == Display::Internal(DisplayInternal::TableCaption) =>
            {
                captions.push(c);
            }
            _ => {}
        }
    }
    let mut rows: Vec<Row> = Vec::with_capacity(head.len() + body.len() + foot.len());
    rows.extend(head);
    rows.extend(body);
    rows.extend(foot);
    let mut cells = Vec::new();
    // occupied[r] = columns taken by rowspans from above.
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); rows.len()];
    let mut ncols = 0usize;
    for (ri, row) in rows.iter().enumerate() {
        let mut col = 0usize;
        for &c in &l.b(row.id).children {
            let cb = l.b(c);
            if !matches!(cb.kind, BoxKind::Block { .. }) {
                continue;
            }
            while occupied
                .get(ri)
                .and_then(|o| o.get(col))
                .copied()
                .unwrap_or(false)
            {
                col += 1;
            }
            if col >= MAX_COLS {
                break;
            }
            let colspan = span_attr(l, c, &atoms::COLSPAN, MAX_COLS).min(MAX_COLS - col);
            let rowspan = span_attr(l, c, &atoms::ROWSPAN, MAX_SPAN_ROWS).min(rows.len() - ri);
            for rr in ri..ri + rowspan {
                if let Some(o) = occupied.get_mut(rr) {
                    if o.len() < col + colspan {
                        o.resize(col + colspan, false);
                    }
                    for slot in o.iter_mut().skip(col).take(colspan) {
                        *slot = true;
                    }
                }
            }
            cells.push(Cell {
                id: c,
                row: ri,
                col,
                colspan,
                rowspan,
            });
            col += colspan;
            ncols = ncols.max(col);
        }
    }
    Grid {
        rows,
        cells,
        ncols,
        captions,
    }
}

fn spacing(style: &ComputedStyle) -> (f32, f32) {
    if style.inherited.border_collapse == BorderCollapse::Collapse {
        compat::report(
            CompatArea::Layout,
            "border-collapse: collapse (approximated as separate, spacing 0)",
            "collapsing border resolution is not implemented",
        );
        return (0.0, 0.0);
    }
    let (h, v) = style.inherited.border_spacing;
    (non_neg(h), non_neg(v))
}

/// Column min/max widths.
fn columns(l: &mut Layouter<'_>, g: &Grid, hs: f32) -> (Vec<f32>, Vec<f32>) {
    let mut cmin = vec![0.0f32; g.ncols];
    let mut cmax = vec![0.0f32; g.ncols];
    let mut sorted: Vec<&Cell> = g.cells.iter().collect();
    sorted.sort_by_key(|c| c.colspan);
    for c in sorted {
        let i = l.intrinsic(c.id);
        if c.colspan == 1 {
            if let (Some(a), Some(b)) = (cmin.get_mut(c.col), cmax.get_mut(c.col)) {
                *a = a.max(i.min);
                *b = b.max(i.max);
            }
            continue;
        }
        let range = c.col..(c.col + c.colspan).min(g.ncols);
        let n = range.len().max(1) as f32;
        let sp = hs * (n - 1.0);
        let have_min: f32 = cmin
            .get(range.clone())
            .map(|s| s.iter().sum())
            .unwrap_or(0.0)
            + sp;
        let have_max: f32 = cmax
            .get(range.clone())
            .map(|s| s.iter().sum())
            .unwrap_or(0.0)
            + sp;
        if i.min > have_min {
            let extra = (i.min - have_min) / n;
            for v in cmin.get_mut(range.clone()).into_iter().flatten() {
                *v += extra;
            }
        }
        if i.max > have_max {
            let extra = (i.max - have_max) / n;
            for v in cmax.get_mut(range.clone()).into_iter().flatten() {
                *v += extra;
            }
        }
    }
    for (a, b) in cmin.iter().zip(cmax.iter_mut()) {
        *b = b.max(*a);
    }
    (cmin, cmax)
}

/// Min/max-content widths of a table box (border box).
pub(crate) fn intrinsic(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let st = l.b(id).style.clone();
    let g = build_grid(l, id);
    let (hs, _) = spacing(&st);
    let (cmin, cmax) = columns(l, &g, hs);
    let sp = if g.ncols > 0 {
        hs * (g.ncols as f32 + 1.0)
    } else {
        0.0
    };
    let pbh = pb_h(&padding(&st, 0.0), &border(&st));
    let mut min = cmin.iter().sum::<f32>() + sp + pbh;
    let mut max = cmax.iter().sum::<f32>() + sp + pbh;
    if let Some(w) = size_length(&st.box_.width, None) {
        let w = to_content(&st, w, pbh) + pbh;
        min = min.max(w);
        max = max.max(w);
    }
    for c in &g.captions {
        let ci = l.contribution(*c);
        min = min.max(ci.min);
    }
    IntrinsicSizes {
        min,
        max: max.max(min),
    }
}

/// Lay out a table (wrapper + grid) as an independent formatting context.
pub(crate) fn layout_table(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    let b = l.b(id);
    let st = b.style.clone();
    let g = build_grid(l, id);
    let (hs, vs) = spacing(&st);
    let bd = border(&st);
    let pd = padding(&st, cb.width);
    let pbh = pb_h(&pd, &bd);
    let pbv = pb_v(&pd, &bd);
    let margin = margins_zero_auto(&st, cb.width);
    let (cmin, cmax) = columns(l, &g, hs);
    let n = g.ncols;
    let sp = if n > 0 { hs * (n as f32 + 1.0) } else { 0.0 };
    let total_min: f32 = cmin.iter().sum::<f32>() + sp;
    let total_max: f32 = cmax.iter().sum::<f32>() + sp;
    let avail = match mode {
        WidthMode::Fill(a) => non_neg(a - margin.left - margin.right - pbh),
        WidthMode::Shrink(a) => non_neg(a - margin.left - margin.right - pbh),
        WidthMode::Stretch(bw) | WidthMode::Exact(bw) => non_neg(bw - pbh),
    };
    let specified = size_length(&st.box_.width, Some(cb.width)).map(|w| to_content(&st, w, pbh));
    let used = match (mode, specified) {
        (WidthMode::Exact(bw), _) => non_neg(bw - pbh).max(total_min),
        (_, Some(w)) => w.max(total_min),
        _ => total_max.min(avail).max(total_min),
    };
    // Distribute the width over the columns.
    let mut widths = cmin.clone();
    if n > 0 {
        let inner = used - sp;
        let smin: f32 = cmin.iter().sum();
        let smax: f32 = cmax.iter().sum();
        if inner >= smax {
            let extra = inner - smax;
            for (i, w) in widths.iter_mut().enumerate() {
                let share = if smax > 0.0 {
                    cmax[i] / smax
                } else {
                    1.0 / n as f32
                };
                *w = cmax[i] + extra * share;
            }
        } else if inner > smin && smax > smin {
            let t = (inner - smin) / (smax - smin);
            for (i, w) in widths.iter_mut().enumerate() {
                *w = cmin[i] + (cmax[i] - cmin[i]) * t;
            }
        }
    }
    let mut col_x = Vec::with_capacity(n + 1);
    let mut x = hs;
    for w in &widths {
        col_x.push(x);
        x += w + hs;
    }
    col_x.push(x);
    // Lay out cells at their widths.
    let nrows = g.rows.len();
    let mut outs: Vec<BoxOutput> = Vec::with_capacity(g.cells.len());
    let mut row_h = vec![0.0f32; nrows];
    let mut row_base = vec![0.0f32; nrows];
    let mut row_below = vec![0.0f32; nrows];
    for (ri, r) in g.rows.iter().enumerate() {
        if let Some(h) = size_length(&l.b(r.id).style.box_.height, None) {
            row_h[ri] = non_neg(h);
        }
    }
    for c in &g.cells {
        let x0 = col_x.get(c.col).copied().unwrap_or(0.0);
        let x1 = col_x.get((c.col + c.colspan).min(n)).copied().unwrap_or(x0) - hs;
        let w = non_neg(x1 - x0);
        let o = l.layout_independent(
            c.id,
            Cb {
                width: used,
                height: None,
            },
            WidthMode::Exact(w),
            None,
        );
        let h = o.frag.border_box.height();
        if c.rowspan == 1 {
            let va = &l.b(c.id).style.box_.vertical_align;
            if matches!(va, VerticalAlign::Baseline)
                && let Some(bl) = o.frag.baseline
            {
                row_base[c.row] = row_base[c.row].max(bl);
                row_below[c.row] = row_below[c.row].max(h - bl);
            }
            row_h[c.row] = row_h[c.row].max(h);
        }
        outs.push(o);
    }
    for ri in 0..nrows {
        row_h[ri] = row_h[ri].max(row_base[ri] + row_below[ri]);
    }
    // Rowspanning cells grow their last row.
    for (c, o) in g.cells.iter().zip(&outs) {
        if c.rowspan > 1 {
            let last = (c.row + c.rowspan - 1).min(nrows.saturating_sub(1));
            let have: f32 = row_h[c.row..=last].iter().sum::<f32>() + vs * (c.rowspan as f32 - 1.0);
            let h = o.frag.border_box.height();
            if h > have {
                row_h[last] += h - have;
            }
        }
    }
    let rows_total: f32 = row_h.iter().sum::<f32>()
        + if nrows > 0 {
            vs * (nrows as f32 + 1.0)
        } else {
            0.0
        };
    let spec_h = size_length(&st.box_.height, cb.height).map(|h| to_content(&st, h, pbv));
    let content_h = match forced_height {
        Some(f) => non_neg(f - pbv).max(rows_total),
        None => spec_h.unwrap_or(0.0).max(rows_total),
    };
    if content_h > rows_total && nrows > 0 {
        let extra = (content_h - rows_total) / nrows as f32;
        for h in &mut row_h {
            *h += extra;
        }
    }
    let mut row_y = Vec::with_capacity(nrows);
    let mut y = vs;
    for h in &row_h {
        row_y.push(y);
        y += h + vs;
    }
    // Cell fragments, stretched to their rows.
    let ox = bd.left + pd.left;
    let oy = bd.top + pd.top;
    let mut row_children: Vec<Vec<Fragment>> = (0..nrows).map(|_| Vec::new()).collect();
    let mut hoisted = Vec::new();
    for (c, o) in g.cells.iter().zip(outs) {
        let last = (c.row + c.rowspan - 1).min(nrows.saturating_sub(1));
        let top = row_y.get(c.row).copied().unwrap_or(0.0);
        let bottom =
            row_y.get(last).copied().unwrap_or(top) + row_h.get(last).copied().unwrap_or(0.0);
        let cell_h = non_neg(bottom - top);
        let h = o.frag.border_box.height();
        let free = non_neg(cell_h - h);
        let va = &l.b(c.id).style.box_.vertical_align;
        let shift = match va {
            VerticalAlign::Middle => free / 2.0,
            VerticalAlign::Bottom => free,
            VerticalAlign::Baseline if c.rowspan == 1 => {
                non_neg(row_base[c.row] - o.frag.baseline.unwrap_or(row_base[c.row]))
            }
            _ => 0.0,
        };
        let x = col_x.get(c.col).copied().unwrap_or(0.0);
        let stretched = stretch_cell(&o.frag, cell_h, shift);
        // Cells are placed relative to their row fragment.
        let pos = Point::new(x - hs + hs, 0.0);
        let _ = pos;
        let frag = positioned(&stretched, Point::new(x + o.rel.x, o.rel.y));
        for h in &o.hoisted {
            hoisted.push(h.shifted(ox + x, oy + top));
        }
        row_children[c.row].push(Fragment::Box(frag));
    }
    // Row and row-group fragments.
    let mut grid_children: Vec<Fragment> = Vec::new();
    let mut group_rows: Vec<(BoxId, Vec<Fragment>, f32, f32)> = Vec::new();
    for (ri, (r, kids)) in g.rows.iter().zip(row_children).enumerate() {
        let rb = l.b(r.id);
        let rect = Rect::new(0.0, row_y[ri], used, row_h[ri]);
        let row = row_fragment(rb.node, rb.pseudo, rb.style.clone(), rect, kids);
        match r.group {
            Some(gid) => match group_rows.last_mut() {
                Some((g0, list, _, bottom)) if *g0 == gid => {
                    list.push(row);
                    *bottom = row_y[ri] + row_h[ri];
                }
                _ => group_rows.push((gid, vec![row], row_y[ri], row_y[ri] + row_h[ri])),
            },
            None => {
                flush_groups(l, &mut group_rows, &mut grid_children, used);
                grid_children.push(row);
            }
        }
    }
    flush_groups(l, &mut group_rows, &mut grid_children, used);
    // Grid offsets: rows are relative to the table content box.
    let grid_children: Vec<Fragment> = grid_children
        .into_iter()
        .map(|f| match f {
            Fragment::Box(b) => {
                let o = b.border_box.origin;
                Fragment::Box(positioned(&b, Point::new(o.x + ox, o.y + oy)))
            }
            other => other,
        })
        .collect();
    let tw = used + pbh;
    let th = content_h + pbv;
    let clip = false;
    let first_baseline = grid_children.iter().find_map(|f| match f {
        Fragment::Box(b) => b.baseline.map(|v| v + b.border_box.min_y()),
        _ => None,
    });
    let table_frag = BoxFragment {
        node: b.node,
        pseudo: b.pseudo,
        style: st.clone(),
        kind: if b.outer == Outer::Inline {
            BoxFragmentKind::AtomicInline
        } else {
            BoxFragmentKind::Block
        },
        border_box: Rect::new(0.0, 0.0, tw, th),
        border: bd,
        padding: pd,
        margin,
        scrollable_overflow: overflow_of(tw, th, &bd, &grid_children, clip),
        children: grid_children,
        baseline: first_baseline,
        scroll_id: None,
    };
    let rel = relative_offset(&st, cb);
    if g.captions.is_empty() {
        return BoxOutput {
            frag: Arc::new(table_frag),
            margin,
            hoisted,
            rel,
            last_baseline: first_baseline,
        };
    }
    // Table wrapper box with captions (CSS 2.1 §17.4).
    let mut children = Vec::new();
    let mut y = 0.0;
    let caption_cb = Cb {
        width: tw,
        height: None,
    };
    let (top_caps, bottom_caps): (Vec<BoxId>, Vec<BoxId>) = g
        .captions
        .iter()
        .partition(|&&c| l.b(c).style.inherited.caption_side == CaptionSide::Top);
    for c in &top_caps {
        let o = l.layout_independent(*c, caption_cb, WidthMode::Fill(tw), None);
        y += o.margin.top;
        children.push(Fragment::Box(positioned(
            &o.frag,
            Point::new(o.margin.left, y),
        )));
        y += o.frag.border_box.height() + o.margin.bottom;
    }
    let table_y = y;
    children.push(Fragment::Box(positioned(
        &Arc::new(table_frag),
        Point::new(0.0, y),
    )));
    y += th;
    for c in &bottom_caps {
        let o = l.layout_independent(*c, caption_cb, WidthMode::Fill(tw), None);
        y += o.margin.top;
        children.push(Fragment::Box(positioned(
            &o.frag,
            Point::new(o.margin.left, y),
        )));
        y += o.frag.border_box.height() + o.margin.bottom;
    }
    let wrapper_style = Arc::new(ComputedStyle::anonymous(&st, Display::BLOCK));
    let wrapper = BoxFragment {
        node: b.node,
        pseudo: b.pseudo,
        style: wrapper_style,
        kind: BoxFragmentKind::Block,
        border_box: Rect::new(0.0, 0.0, tw, y),
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin,
        scrollable_overflow: overflow_of(tw, y, &SideOffsets::ZERO, &children, false),
        children,
        baseline: first_baseline.map(|v| v + table_y),
        scroll_id: None,
    };
    BoxOutput {
        frag: Arc::new(wrapper),
        margin,
        hoisted: hoisted
            .into_iter()
            .map(|h| h.shifted(0.0, table_y))
            .collect(),
        rel,
        last_baseline: first_baseline.map(|v| v + table_y),
    }
}

fn flush_groups(
    l: &Layouter<'_>,
    groups: &mut Vec<(BoxId, Vec<Fragment>, f32, f32)>,
    out: &mut Vec<Fragment>,
    width: f32,
) {
    for (gid, rows, top, bottom) in groups.drain(..) {
        let gb = l.b(gid);
        let rows: Vec<Fragment> = rows
            .into_iter()
            .map(|f| match f {
                Fragment::Box(b) => {
                    let o = b.border_box.origin;
                    Fragment::Box(positioned(&b, Point::new(o.x, o.y - top)))
                }
                other => other,
            })
            .collect();
        let rect = Rect::new(0.0, top, width, non_neg(bottom - top));
        out.push(row_fragment(
            gb.node,
            gb.pseudo,
            gb.style.clone(),
            rect,
            rows,
        ));
    }
}

fn row_fragment(
    node: Option<ferrite_dom::NodeId>,
    pseudo: Option<ferrite_css::PseudoElement>,
    style: Arc<ComputedStyle>,
    rect: Rect,
    children: Vec<Fragment>,
) -> Fragment {
    let baseline = children.iter().find_map(|f| match f {
        Fragment::Box(b) => b.baseline.map(|v| v + b.border_box.min_y()),
        _ => None,
    });
    let ov = overflow_of(
        rect.width(),
        rect.height(),
        &SideOffsets::ZERO,
        &children,
        false,
    );
    Fragment::Box(Arc::new(BoxFragment {
        node,
        pseudo,
        style,
        kind: BoxFragmentKind::Block,
        border_box: rect,
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children,
        scrollable_overflow: ov,
        baseline,
        scroll_id: None,
    }))
}

/// A cell fragment stretched to `height` with its in-flow content moved
/// down by `shift` (CSS 2.1 §17.5.4 vertical alignment in cells).
fn stretch_cell(frag: &Arc<BoxFragment>, height: f32, shift: f32) -> Arc<BoxFragment> {
    if (frag.border_box.height() - height).abs() < 0.001 && shift == 0.0 {
        return frag.clone();
    }
    let mut f = (**frag).clone();
    f.border_box.size.height = height.max(f.border_box.height());
    if shift != 0.0 {
        f.children = f
            .children
            .iter()
            .map(|c| match c {
                Fragment::Box(b) => {
                    let o = b.border_box.origin;
                    Fragment::Box(positioned(b, Point::new(o.x, o.y + shift)))
                }
                Fragment::Line(line) => {
                    let mut nl: LineFragment = (**line).clone();
                    nl.rect.origin.y += shift;
                    Fragment::Line(Arc::new(nl))
                }
                Fragment::Text(t) => Fragment::Text(t.clone()),
            })
            .collect();
        f.baseline = f.baseline.map(|b| b + shift);
    }
    f.scrollable_overflow = overflow_of(
        f.border_box.width(),
        f.border_box.height(),
        &f.border,
        &f.children,
        f.scroll_id.is_some(),
    );
    Arc::new(f)
}
