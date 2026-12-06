//! Table layout proper: widths, row heights, cell placement and the
//! fragments of every table part (CSS 2.1 §17.4–17.6, CSS Tables 3 §3).

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    BorderCollapse, BorderSide, BoxSizing, CaptionSide, ColorValue, Direction, Display, EmptyCells,
    LengthPercentage, LineStyle, MaxSize, Position, Size, TableLayout, VerticalAlign, Visibility,
};
use ferrite_gfx::{Point, Rect, SideOffsets};

use super::collapse::{self, Collapsed};
use super::columns::{self, Columns, FixedWidth, Measure, SpanMeasure};
use super::grid::{self, Grid};
use crate::box_tree::build::is_collapsible_ws;
use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{
    BoxOutput, Cb, Hoisted, IntrinsicSizes, Layouter, WidthMode, overflow_of, positioned,
    relative_offset,
};
use crate::fragment::{BoxFragment, BoxFragmentKind, CollapsedBorders, Fragment, LineFragment};
use crate::fxhash::FxHashMap;
use crate::style::{self, border, clamp_len, lp_opt, margins_zero_auto, non_neg, padding};

/// Everything computed before widths are known.
struct Setup {
    st: Arc<ComputedStyle>,
    g: Grid,
    collapsed: Option<Collapsed>,
    hs: f32,
    vs: f32,
    /// Used table border and padding (collapsing model: half the outer
    /// borders, no padding).
    bd: SideOffsets,
    pd: SideOffsets,
    /// Per cell: the border inside its slot and the fragment's border.
    frames: Vec<CellFrame>,
    cols: Columns,
    /// Column widths for fixed table layout (`None`: automatic layout).
    fixed: Option<Vec<FixedWidth>>,
    capmin: f32,
    rtl: bool,
    /// Tracks without `visibility: collapse` (CSS 2.1 §17.5.5).
    row_visible: Vec<bool>,
    col_visible: Vec<bool>,
}

/// How a cell's layout box maps onto its grid slot.
#[derive(Clone, Copy, Debug)]
struct CellFrame {
    /// The cell's own (computed) border, used when it was laid out.
    style_border: SideOffsets,
    /// Border inside the slot: the cell's border (separated) or half the
    /// resolved borders (collapsing).
    slot_border: SideOffsets,
    /// The fragment's border: the cell's border (separated) or the full
    /// resolved borders (collapsing; the fragment extends half a border
    /// beyond its slot on every side).
    frag_border: SideOffsets,
}

impl CellFrame {
    fn out(&self) -> SideOffsets {
        SideOffsets::new(
            self.frag_border.top - self.slot_border.top,
            self.frag_border.right - self.slot_border.right,
            self.frag_border.bottom - self.slot_border.bottom,
            self.frag_border.left - self.slot_border.left,
        )
    }
    /// Width to lay the cell out with for a slot of width `w`.
    fn layout_width(&self, w: f32) -> f32 {
        non_neg(
            w - self.slot_border.left - self.slot_border.right
                + self.style_border.left
                + self.style_border.right,
        )
    }
    /// Slot height of a laid-out cell of border-box height `h`.
    fn slot_height(&self, h: f32) -> f32 {
        non_neg(
            h - self.style_border.top - self.style_border.bottom
                + self.slot_border.top
                + self.slot_border.bottom,
        )
    }
    fn layout_height(&self, slot_h: f32) -> f32 {
        non_neg(
            slot_h - self.slot_border.top - self.slot_border.bottom
                + self.style_border.top
                + self.style_border.bottom,
        )
    }
}

fn is_collapse(st: &ComputedStyle) -> bool {
    st.inherited.border_collapse == BorderCollapse::Collapse
}

/// `width`/`min-width` as a border-box length (`None` when not a length
/// or a percentage of an unknown basis).
fn outer_len(st: &ComputedStyle, s: &Size, basis: Option<f32>, pb: f32) -> Option<f32> {
    let v = style::size_length(s, basis)?;
    Some(match st.box_.box_sizing {
        BoxSizing::BorderBox => non_neg(v).max(pb),
        BoxSizing::ContentBox => non_neg(v) + pb,
    })
}

fn outer_max_len(st: &ComputedStyle, s: &MaxSize, basis: Option<f32>, pb: f32) -> Option<f32> {
    let v = style::max_size_length(s, basis)?;
    Some(match st.box_.box_sizing {
        BoxSizing::BorderBox => non_neg(v).max(pb),
        BoxSizing::ContentBox => non_neg(v) + pb,
    })
}

/// A `<percentage>` `width` (0–100), if that is what it is.
fn pct_of(s: &Size) -> Option<f32> {
    match s {
        Size::Length(LengthPercentage::Percent(p)) if p.is_finite() => Some(p.clamp(0.0, 100.0)),
        _ => None,
    }
}

fn max_pct_of(s: &MaxSize) -> Option<f32> {
    match s {
        MaxSize::Length(LengthPercentage::Percent(p)) if p.is_finite() => Some(p.clamp(0.0, 100.0)),
        _ => None,
    }
}

fn is_fixed_len(s: &Size) -> bool {
    matches!(s, Size::Length(l) if !l.has_percentage())
}

fn setup(l: &mut Layouter<'_>, id: BoxId, cb_width: Option<f32>) -> Setup {
    let st = l.b(id).style.clone();
    let g = grid::build(l, id);
    let collapse = is_collapse(&st);
    let rtl = st.inherited.direction == Direction::Rtl;
    let (row_visible, col_visible) = track_visibility(l, &g);
    let collapsed = collapse.then(|| collapse::resolve(l, &g, &st, &row_visible, &col_visible));
    let (hs, vs) = if collapse {
        (0.0, 0.0)
    } else {
        let (h, v) = st.inherited.border_spacing;
        (non_neg(h), non_neg(v))
    };
    let (bd, pd) = match &collapsed {
        Some(c) => (c.table_half, SideOffsets::ZERO),
        None => (border(&st), padding(&st, cb_width.unwrap_or(0.0))),
    };
    // Fixed table layout (CSS Tables 3 §3.5.1): `table-layout: fixed` and
    // a non-auto width. Cell contents do not matter then.
    let fixed_mode =
        st.content.table_layout == TableLayout::Fixed && matches!(st.box_.width, Size::Length(_));
    // Cell frames and measures.
    let mut frames = Vec::with_capacity(g.cells.len());
    let mut cell_measures = Vec::with_capacity(g.cells.len());
    // Per cell: horizontal padding plus slot border.
    let mut cell_offs = Vec::with_capacity(g.cells.len());
    for (ci, c) in g.cells.iter().enumerate() {
        let cst = l.b(c.id).style.clone();
        let style_border = border(&cst);
        let (slot_border, frag_border) = match collapsed
            .as_ref()
            .and_then(|x| Some((x.cells.get(ci)?, x.grid.is_some())))
        {
            Some((e, grid)) => {
                let full = SideOffsets::new(e[0].used(), e[1].used(), e[2].used(), e[3].used());
                let half = SideOffsets::new(
                    full.top / 2.0,
                    full.right / 2.0,
                    full.bottom / 2.0,
                    full.left / 2.0,
                );
                // With the edge grid the table paints the borders and the
                // cell's box ends at its grid lines; otherwise (huge
                // tables) the cell paints its own borders, extending half
                // a border past its grid lines.
                (half, if grid { half } else { full })
            }
            None => (style_border, style_border),
        };
        frames.push(CellFrame {
            style_border,
            slot_border,
            frag_border,
        });
        let cpd = padding(&cst, 0.0);
        let style_pbh = cpd.left + cpd.right + style_border.left + style_border.right;
        let i = if fixed_mode {
            IntrinsicSizes {
                min: style_pbh,
                max: style_pbh,
            }
        } else {
            l.intrinsic(c.id)
        };
        let offs = cpd.left + cpd.right + slot_border.left + slot_border.right;
        cell_offs.push(match cst.box_.box_sizing {
            BoxSizing::ContentBox => offs,
            BoxSizing::BorderBox => 0.0,
        });
        let content_min = non_neg(i.min - style_pbh);
        let content_max = non_neg(i.max - style_pbh).max(content_min);
        let w = outer_len(&cst, &cst.box_.width, None, offs);
        let minw = outer_len(&cst, &cst.box_.min_width, None, offs).unwrap_or(0.0);
        let maxw = outer_max_len(&cst, &cst.box_.max_width, None, offs);
        let min = minw.max(content_min + offs);
        // CSS 2.1 §10.4: `max-width` clamps `width`, `min-width` wins.
        let w = w.map(|w| maxw.map_or(w, |m| w.min(m)));
        let max = match w {
            Some(w) => minw.max(w).max(min),
            None => minw.max(min).max(match maxw {
                Some(m) => (content_max + offs).min(m),
                None => content_max + offs,
            }),
        };
        let pct = match (pct_of(&cst.box_.width), max_pct_of(&cst.box_.max_width)) {
            (Some(p), Some(m)) => p.min(m),
            (Some(p), None) => p,
            _ => 0.0,
        };
        cell_measures.push(SpanMeasure {
            col: c.col,
            span: c.colspan,
            m: Measure {
                min,
                max,
                pct,
                fixed: w.is_some() && is_fixed_len(&cst.box_.width),
            },
        });
    }
    // Column (and column group) measures.
    let ncols = g.ncols();
    let col_measure = |st: &ComputedStyle| -> Measure {
        let w = style::size_length(&st.box_.width, None).map(non_neg);
        let minw = style::size_length(&st.box_.min_width, None)
            .map(non_neg)
            .unwrap_or(0.0);
        let maxw = style::max_size_length(&st.box_.max_width, None).map(non_neg);
        match w {
            Some(w) => {
                // CSS 2.1 §10.4: `max-width`, then `min-width`.
                let w = minw.max(maxw.map_or(w, |m| m.min(w)));
                Measure {
                    min: w,
                    max: w,
                    pct: 0.0,
                    fixed: true,
                }
            }
            None => Measure {
                min: minw,
                max: minw,
                pct: pct_of(&st.box_.width).unwrap_or(0.0),
                fixed: false,
            },
        }
    };
    let mut col_measures = vec![Measure::default(); ncols];
    for (k, col) in g.cols.iter().enumerate() {
        let own = col.id.map(|i| col_measure(&l.b(i).style));
        let group = col
            .group
            .and_then(|gi| g.col_groups.get(gi as usize))
            .map(|cg| col_measure(&l.b(cg.id).style));
        col_measures[k] = match (own, group) {
            (Some(o), _) if o.fixed || o.pct > 0.0 => o,
            (_, Some(gm)) if gm.fixed || gm.pct > 0.0 => gm,
            (Some(o), _) => o,
            (None, Some(gm)) => gm,
            (None, None) => Measure::default(),
        };
    }
    let cols = columns::measure(ncols, &col_measures, &cell_measures, hs);
    let fixed = fixed_mode.then(|| fixed_columns(l, &g, &col_measures, &cell_measures, &cell_offs));
    let mut capmin = 0.0f32;
    for &c in &g.captions {
        capmin = capmin.max(l.contribution(c).min);
    }
    Setup {
        st,
        g,
        collapsed,
        hs,
        vs,
        bd,
        pd,
        frames,
        cols,
        fixed,
        capmin,
        rtl,
        row_visible,
        col_visible,
    }
}

/// Which rows and columns are not `visibility: collapse` (CSS 2.1
/// §17.5.5; a collapsed row or column group collapses its tracks).
fn track_visibility(l: &Layouter<'_>, g: &Grid) -> (Vec<bool>, Vec<bool>) {
    let col_visible = g
        .cols
        .iter()
        .map(|c| {
            !(c.id.is_some_and(|i| collapsed_visibility(&l.b(i).style))
                || c.group
                    .and_then(|gi| g.col_groups.get(gi as usize))
                    .is_some_and(|cg| collapsed_visibility(&l.b(cg.id).style)))
        })
        .collect();
    let row_visible = g
        .rows
        .iter()
        .map(|r| {
            !(r.id.is_some_and(|i| collapsed_visibility(&l.b(i).style))
                || r.group
                    .and_then(|gi| g.groups.get(gi as usize))
                    .is_some_and(|gr| collapsed_visibility(&l.b(gr.id).style)))
        })
        .collect();
    (row_visible, col_visible)
}

/// Column widths for fixed layout: columns' own widths, else the widths
/// of the first row's cells (CSS 2.1 §17.5.2.1).
fn fixed_columns(
    l: &Layouter<'_>,
    g: &Grid,
    col_measures: &[Measure],
    cells: &[SpanMeasure],
    cell_offs: &[f32],
) -> Vec<FixedWidth> {
    let n = g.ncols();
    let mut out = vec![FixedWidth::Auto; n];
    for (k, m) in col_measures.iter().enumerate().take(n) {
        if m.fixed {
            out[k] = FixedWidth::Length(m.min);
        } else if m.pct > 0.0 {
            out[k] = FixedWidth::Percent(m.pct, 0.0);
        }
    }
    for ((c, sm), &offs) in g.cells.iter().zip(cells).zip(cell_offs) {
        if c.row != 0 {
            break;
        }
        let st = &l.b(c.id).style;
        let span = c.colspan.max(1) as f32;
        let w = if sm.m.fixed {
            Some(FixedWidth::Length(sm.m.max / span))
        } else {
            pct_of(&st.box_.width).map(|p| FixedWidth::Percent(p / span, offs / span))
        };
        if let Some(w) = w {
            for slot in out.iter_mut().skip(c.col).take(c.colspan) {
                if *slot == FixedWidth::Auto {
                    *slot = w;
                }
            }
        }
    }
    out
}

fn spacing_total(hs: f32, n: usize) -> f32 {
    if n > 0 { hs * (n as f32 + 1.0) } else { 0.0 }
}

/// Min/max-content widths of a table box (border box, including captions).
pub(crate) fn intrinsic(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let s = setup(l, id, None);
    let st = &s.st;
    let pbh = s.bd.left + s.bd.right + s.pd.left + s.pd.right;
    let sp = spacing_total(s.hs, s.g.ncols());
    let spec = outer_len(st, &st.box_.width, None, pbh);
    let minw = outer_len(st, &st.box_.min_width, None, pbh).unwrap_or(0.0);
    let maxw = outer_max_len(st, &st.box_.max_width, None, pbh);
    if let (Some(fixed), Some(w)) = (&s.fixed, spec) {
        let w = maxw.map_or(w, |m| w.min(m));
        let ws = columns::fixed_widths(fixed, non_neg(w - pbh - sp));
        let v = w
            .max(ws.iter().sum::<f32>() + pbh + sp)
            .max(s.capmin)
            .max(minw);
        return IntrinsicSizes { min: v, max: v };
    }
    if let Some(fixed) = &s.fixed {
        // A fixed-layout table whose width is a percentage (of a size not
        // known here) has an "infinite" max-content width, so it fills
        // the space it is offered, as in Gecko (FixedTableLayoutStrategy)
        // and Blink (WPT css-flexbox/fixed-table-layout-with-percentage-
        // width-in-flex-item). Its min-content width is that of its fixed
        // columns. Automatic-layout tables keep content-based widths
        // (CSS2 positioning/abspos-width-001).
        let ws = columns::fixed_widths(fixed, 0.0);
        let min = (ws.iter().sum::<f32>() + pbh + sp).max(s.capmin).max(minw);
        return IntrinsicSizes {
            min,
            max: style::MAX_LENGTH.max(min),
        };
    }
    let content = content_widths(&s, pbh, sp);
    let mut min = content.min.max(minw);
    let mut max = content.max.max(min);
    match &st.box_.width {
        // `width: min-content` / `max-content` (CSS Sizing 3 §3.2).
        Size::MinContent => max = min,
        Size::MaxContent => {
            min = (s.cols.sum_max() + sp + pbh).max(min);
            max = min;
        }
        _ => {}
    }
    if let Some(w) = spec {
        min = min.max(w);
        max = min;
    }
    IntrinsicSizes { min, max }
}

/// The table's content-based min/max-content widths (border box,
/// captions included): its columns, spacing, borders and padding, with
/// percentage columns making the maximum "infinite" (CSS Tables 3 §3.9.1
/// `GRIDMAX`), ignoring `width`, `min-width` and `max-width`.
fn content_widths(s: &Setup, pbh: f32, sp: f32) -> IntrinsicSizes {
    let min = (s.cols.sum_min() + sp + pbh).max(s.capmin);
    let max = (columns::max_with_percentages(&s.cols, style::MAX_LENGTH) + sp + pbh).max(min);
    IntrinsicSizes { min, max }
}

/// The table's min/max-content widths from its contents alone, ignoring
/// its own `width`, `min-width` and `max-width` (border box, captions
/// included): the content size suggestion of a table flex item, where the
/// specified width is not another minimum (WPT css-flexbox/table-as-item-
/// specified-width). Fixed-layout tables use their fixed columns. The
/// maximum is the `width: max-content` one, without the percentage
/// columns' expansion: a content-sized table item is sized like a
/// `max-content` table in a block (WPT css-flexbox/table-as-item-percent-
/// width-cell-001).
pub(crate) fn intrinsic_content(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let s = setup(l, id, None);
    let pbh = s.bd.left + s.bd.right + s.pd.left + s.pd.right;
    let sp = spacing_total(s.hs, s.g.ncols());
    if let Some(fixed) = &s.fixed {
        let ws = columns::fixed_widths(fixed, 0.0);
        let v = (ws.iter().sum::<f32>() + pbh + sp).max(s.capmin);
        return IntrinsicSizes { min: v, max: v };
    }
    let c = content_widths(&s, pbh, sp);
    IntrinsicSizes {
        min: c.min,
        max: (s.cols.sum_max() + sp + pbh).max(c.min),
    }
}

/// The table's border-box width and its column widths.
fn table_width(s: &Setup, cb: Cb, mode: WidthMode, margin: &SideOffsets) -> (f32, Vec<f32>) {
    let st = &s.st;
    let n = s.g.ncols();
    let pbh = s.bd.left + s.bd.right + s.pd.left + s.pd.right;
    let sp = spacing_total(s.hs, n);
    let avail = match mode {
        WidthMode::Fill(a) | WidthMode::Shrink(a) => non_neg(a - margin.left - margin.right),
        WidthMode::Stretch(bw) | WidthMode::Exact(bw) => non_neg(bw),
    };
    let spec = outer_len(st, &st.box_.width, Some(cb.width), pbh);
    let minw = outer_len(st, &st.box_.min_width, Some(cb.width), pbh).unwrap_or(0.0);
    let maxw = outer_max_len(st, &st.box_.max_width, Some(cb.width), pbh);
    if let (Some(fixed), Some(w)) = (&s.fixed, spec) {
        // CSS 2.1 §10.4: `max-width`, then `min-width`. A width imposed
        // by the parent (a flex or grid item's used size) replaces both.
        let w = match mode {
            WidthMode::Exact(bw) => non_neg(bw).max(s.capmin),
            _ => maxw.map_or(w, |m| w.min(m)).max(minw).max(s.capmin),
        };
        let ws = columns::fixed_widths(fixed, non_neg(w - pbh - sp));
        let used = w.max(ws.iter().sum::<f32>() + pbh + sp);
        return (used, ws);
    }
    let gridmin = s.cols.sum_min() + sp + pbh;
    let gridmax = columns::max_with_percentages(&s.cols, non_neg(avail - sp - pbh)) + sp + pbh;
    let used_min = minw.max(s.capmin).max(gridmin);
    let mut used = match (mode, spec, &st.box_.width) {
        (WidthMode::Exact(bw), _, _) => non_neg(bw).max(used_min),
        (_, Some(w), _) => w.max(used_min),
        // Intrinsic size keywords (CSS Sizing 3 §3.2): the min-content
        // width (WPT css-flexbox/table-as-item-percent-width-cell-001's
        // reference), the max-content width without the percentage
        // columns' expansion, or the available width.
        (_, None, Size::MinContent) => used_min,
        (_, None, Size::MaxContent) => (s.cols.sum_max() + sp + pbh).max(used_min),
        (_, None, Size::Stretch) => avail.max(used_min),
        _ => gridmax.min(avail).max(used_min),
    };
    if let Some(m) = maxw {
        used = used.min(m).max(used_min);
    }
    let used = non_neg(used);
    let assignable = non_neg(used - pbh - sp);
    (used, columns::distribute(&s.cols, assignable))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
}

/// CSS 2.1 §17.5.4: other values behave as `baseline`.
fn valign(st: &ComputedStyle) -> VAlign {
    match st.box_.vertical_align {
        VerticalAlign::Top => VAlign::Top,
        VerticalAlign::Middle => VAlign::Middle,
        VerticalAlign::Bottom => VAlign::Bottom,
        _ => VAlign::Baseline,
    }
}

/// A cell with no in-flow content other than collapsible white space
/// (CSS 2.1 §17.6.1.1).
fn is_empty_cell(l: &Layouter<'_>, id: BoxId) -> bool {
    let b = l.b(id);
    b.marker.is_none()
        && b.children.iter().all(|&c| {
            let x = l.b(c);
            match &x.kind {
                BoxKind::Text {
                    text,
                    generated: false,
                } => is_collapsible_ws(text, &x.style),
                _ => false,
            }
        })
}

/// A style with its borders removed (rows, columns and groups never draw
/// borders themselves; neither does a collapsing-model table).
fn without_borders(st: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    if st
        .border
        .sides
        .iter()
        .all(|s| s.style == LineStyle::None || s.width <= 0.0)
    {
        return st.clone();
    }
    let mut s = (**st).clone();
    Arc::make_mut(&mut s.border).sides = Default::default();
    Arc::new(s)
}

/// The fragment style of a cell in the collapsing model: its borders are
/// the resolved winners (shared between cells resolving identically).
fn collapsed_style(
    cache: &mut FxHashMap<(usize, [u32; 24]), Arc<ComputedStyle>>,
    st: &Arc<ComputedStyle>,
    e: &[collapse::Edge; 4],
    key: [u32; 24],
) -> Arc<ComputedStyle> {
    let k = (Arc::as_ptr(st) as usize, key);
    if let Some(s) = cache.get(&k) {
        return s.clone();
    }
    let mut s = (**st).clone();
    let bg = Arc::make_mut(&mut s.border);
    for (side, edge) in bg.sides.iter_mut().zip(e.iter()) {
        *side = BorderSide {
            width: edge.used(),
            style: edge.style,
            color: ColorValue::Rgba(edge.color),
        };
    }
    let s = Arc::new(s);
    cache.insert(k, s.clone());
    s
}

/// How a cell's fragment style is derived from its own style.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CellStyle {
    Own,
    /// No borders: `empty-cells: hide`, or collapsed borders painted by
    /// the table ([`crate::fragment::CollapsedBorders`]).
    NoBorders,
    /// Collapsing borders painted by the cell (huge tables): the resolved
    /// winners (see `collapsed_style`).
    Collapsed([u32; 24]),
}

/// Everything a placed cell fragment depends on besides its layout.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PlaceKey {
    size: (u32, u32),
    origin: (u32, u32),
    shift: u32,
    border: [u32; 4],
    empty: bool,
    style: CellStyle,
    base_style: usize,
    /// Content cut off by collapsed tracks, and clipping.
    cut: (u32, u32),
    clip: bool,
}

/// The placed fragment of a table cell, cached in the cell's `BoxCache`
/// and reused while the cell's layout (`source`) and placement are
/// unchanged (incremental relayout of big tables).
#[derive(Clone, Debug)]
pub(crate) struct PlacedCell {
    /// The laid-out cell (kept alive so pointer equality is meaningful).
    source: Arc<BoxFragment>,
    key: PlaceKey,
    result: Arc<BoxFragment>,
}

fn edges_key(e: &[collapse::Edge; 4]) -> [u32; 24] {
    let mut key = [0u32; 24];
    for (i, side) in e.iter().enumerate() {
        let c = side.color;
        key[i * 6..i * 6 + 6].copy_from_slice(&[
            side.used().to_bits(),
            side.style as u32,
            c.r.to_bits(),
            c.g.to_bits(),
            c.b.to_bits(),
            c.a.to_bits(),
        ]);
    }
    key
}

/// Move a laid-out cell into its slot: resize it, give it its fragment
/// border and shift its content (vertical alignment, collapsed borders).
#[allow(clippy::too_many_arguments)]
fn place_cell_content(
    frag: &Arc<BoxFragment>,
    frame: &CellFrame,
    origin: Point,
    size: (f32, f32),
    cut: (f32, f32),
    empty: bool,
    style: Option<Arc<ComputedStyle>>,
) -> Arc<BoxFragment> {
    // `cut`: how far the content moves left and up (a negative `y` moves
    // it down: vertical alignment).
    let dx = frame.frag_border.left - frame.style_border.left - cut.0;
    let dy = frame.frag_border.top - frame.style_border.top - cut.1;
    let mut f = (**frag).clone();
    f.border_box.origin = Point::new(clamp_len(origin.x), clamp_len(origin.y));
    f.border_box.size.width = non_neg(size.0);
    f.border_box.size.height = non_neg(size.1);
    f.border = frame.frag_border;
    if empty {
        f.children.clear();
    } else if dx != 0.0 || dy != 0.0 {
        f.children = f
            .children
            .iter()
            .map(|c| shift_fragment(c, dx, dy))
            .collect();
    }
    f.baseline = f.baseline.map(|b| clamp_len(b + dy));
    if let Some(s) = style {
        f.style = s;
    }
    let clip = style::clips(f.style.box_.overflow_x, f.style.box_.overflow_y);
    f.scrollable_overflow = overflow_of(
        f.border_box.width(),
        f.border_box.height(),
        &f.border,
        &f.children,
        clip,
    );
    Arc::new(f)
}

fn shift_fragment(c: &Fragment, dx: f32, dy: f32) -> Fragment {
    match c {
        Fragment::Box(b) => {
            let o = b.border_box.origin;
            Fragment::Box(positioned(b, Point::new(o.x + dx, o.y + dy)))
        }
        Fragment::Line(line) => {
            let mut nl: LineFragment = (**line).clone();
            nl.rect.origin.x = clamp_len(nl.rect.origin.x + dx);
            nl.rect.origin.y = clamp_len(nl.rect.origin.y + dy);
            Fragment::Line(Arc::new(nl))
        }
        Fragment::Text(t) => {
            let mut nt = (**t).clone();
            nt.rect.origin.x = clamp_len(nt.rect.origin.x + dx);
            nt.rect.origin.y = clamp_len(nt.rect.origin.y + dy);
            Fragment::Text(Arc::new(nt))
        }
    }
}

/// A cell style clipping its content to its border box: cells spanning
/// collapsed tracks (CSS Tables 3 §5.4).
fn with_clip(st: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    use ferrite_css::values::Overflow;
    let mut s = (**st).clone();
    let b = Arc::make_mut(&mut s.box_);
    b.overflow_x = Overflow::Clip;
    b.overflow_y = Overflow::Clip;
    Arc::new(s)
}

/// The fragment style of a row, row group, column or column group: no
/// borders (see [`without_borders`]), no overflow clipping (`overflow`
/// applies to block containers only, CSS Overflow 3 §3), and for columns
/// and column groups no outline (CSS 2.1 §17.3: only `border`,
/// `background`, `width` and `visibility` apply to them).
fn part_style(st: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    use ferrite_css::values::{DisplayInternal, OutlineStyle, Overflow};
    let st = without_borders(st);
    let column = matches!(
        st.display(),
        Display::Internal(DisplayInternal::TableColumn | DisplayInternal::TableColumnGroup)
    );
    let clips = st.box_.overflow_x != Overflow::Visible || st.box_.overflow_y != Overflow::Visible;
    let outline = column && st.border.outline_style != OutlineStyle::None;
    if !clips && !outline {
        return st;
    }
    let mut s = (*st).clone();
    if clips {
        let b = Arc::make_mut(&mut s.box_);
        b.overflow_x = Overflow::Visible;
        b.overflow_y = Overflow::Visible;
    }
    if outline {
        Arc::make_mut(&mut s.border).outline_style = OutlineStyle::None;
    }
    Arc::new(s)
}

/// A part box's fragment (row, row group, column, column group).
fn part_fragment(
    l: &Layouter<'_>,
    id: Option<BoxId>,
    anon: &Arc<ComputedStyle>,
    rect: Rect,
    children: Vec<Fragment>,
    baseline: Option<f32>,
) -> Fragment {
    let (node, pseudo, style) = match id {
        Some(i) => {
            let b = l.b(i);
            (b.node, b.pseudo, part_style(&b.style))
        }
        None => (None, None, anon.clone()),
    };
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
        border_box: Rect::new(
            clamp_len(rect.x()),
            clamp_len(rect.y()),
            non_neg(rect.width()),
            non_neg(rect.height()),
        ),
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children,
        scrollable_overflow: ov,
        baseline,
        scroll_id: None,
    }))
}

/// The fragment carrying a table's collapsed borders: anonymous, covering
/// the table grid box, with the painted pieces as its kind.
fn borders_fragment(
    table: &Arc<ComputedStyle>,
    borders: CollapsedBorders,
    tw: f32,
    th: f32,
) -> Fragment {
    let bounds = Rect::new(0.0, 0.0, non_neg(tw), non_neg(th));
    let ov = borders
        .segments
        .iter()
        .fold(bounds, |acc, seg| acc.union(&seg.rect));
    Fragment::Box(Arc::new(BoxFragment {
        node: None,
        pseudo: None,
        style: Arc::new(ComputedStyle::anonymous(table, Display::BLOCK)),
        kind: BoxFragmentKind::CollapsedBorders(Arc::new(borders)),
        border_box: bounds,
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children: Vec::new(),
        scrollable_overflow: ov,
        baseline: None,
        scroll_id: None,
    }))
}

fn collapsed_visibility(st: &ComputedStyle) -> bool {
    st.inherited.visibility == Visibility::Collapse
}

/// Can the layout of cell `id`'s content depend on the cell's final
/// height: a child (or a child of its anonymous or inline boxes) with a
/// percentage height, min-height or max-height, or an absolutely
/// positioned one? (Deeper percentages resolve against those children.)
/// Unsure after a bounded walk: yes.
fn depends_on_cell_height(l: &Layouter<'_>, id: BoxId) -> bool {
    fn pct(st: &ComputedStyle) -> bool {
        let b = &st.box_;
        matches!(&b.height, Size::Length(lp) if lp.has_percentage())
            || matches!(&b.min_height, Size::Length(lp) if lp.has_percentage())
            || matches!(&b.max_height, MaxSize::Length(lp) if lp.has_percentage())
    }
    let mut stack: Vec<(BoxId, u8)> = l.b(id).children.iter().map(|&c| (c, 0)).collect();
    let mut steps = 0;
    while let Some((c, depth)) = stack.pop() {
        steps += 1;
        if steps > 512 {
            return true;
        }
        let b = l.b(c);
        if pct(&b.style) || b.style.box_.position.is_absolutely_positioned() {
            return true;
        }
        let through = b.node.is_none() || matches!(b.kind, BoxKind::Inline { .. });
        if through && depth < 4 {
            stack.extend(b.children.iter().map(|&k| (k, depth + 1)));
        }
    }
    false
}

/// Bottom of a laid-out cell's in-flow content plus its bottom padding
/// and border, relative to its border-box top (its height without the
/// effect of its own `height`).
fn content_extent(f: &BoxFragment) -> f32 {
    let mut bottom = f.border.top + f.padding.top;
    for c in &f.children {
        let b = match c {
            Fragment::Box(b) => {
                if b.style.box_.position.is_absolutely_positioned() {
                    continue;
                }
                b.border_box.max_y() + b.margin.bottom.max(trailing_margin(b, 8)).max(0.0)
            }
            Fragment::Line(line) => line.rect.max_y(),
            Fragment::Text(t) => t.rect.max_y(),
        };
        if b.is_finite() {
            bottom = bottom.max(b);
        }
    }
    bottom + f.padding.bottom + f.border.bottom
}

/// The (positive) bottom margin of `f`'s last in-flow block child when it
/// collapses through `f`'s bottom edge (CSS 2.1 §8.3.1), recursively up
/// to `depth` levels: block layout does not record it on `f`.
fn trailing_margin(f: &BoxFragment, depth: u8) -> f32 {
    use ferrite_css::values::Overflow;
    let bx = &f.style.box_;
    if depth == 0
        || f.border.bottom > 0.0
        || f.padding.bottom > 0.0
        || !matches!(bx.height, Size::Auto)
        || bx.overflow_x != Overflow::Visible
        || bx.overflow_y != Overflow::Visible
        || f.kind != BoxFragmentKind::Block
        || !matches!(
            f.style.display(),
            Display::Normal {
                inside: ferrite_css::values::DisplayInside::Flow,
                ..
            }
        )
    {
        return 0.0;
    }
    let last = f.children.iter().rev().find(|c| match c {
        Fragment::Box(b) => !b.style.is_out_of_flow(),
        _ => true,
    });
    match last {
        Some(Fragment::Box(b)) if b.border_box.max_y() >= f.border_box.height() - 0.01 => {
            b.margin.bottom.max(trailing_margin(b, depth - 1)).max(0.0)
        }
        _ => 0.0,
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
    let s = setup(l, id, Some(cb.width));
    let b = l.b(id);
    let st = s.st.clone();
    let g = &s.g;
    let nr = g.nrows();
    let nc = g.ncols();
    let margin = margins_zero_auto(&st, cb.width);
    let (bd, pd) = (s.bd, s.pd);
    let pbh = bd.left + bd.right + pd.left + pd.right;
    let pbv = bd.top + bd.bottom + pd.top + pd.bottom;
    let (hs, vs) = (s.hs, s.vs);
    let (mut tw, widths) = table_width(&s, cb, mode, &margin);

    // ---- visibility: collapse (CSS 2.1 §17.5.5) ----
    // The table is laid out as if every track were visible; collapsed
    // tracks are then removed, and cells spanning them clipped to their
    // remaining part, their content keeping its place relative to the
    // visible tracks ("the suppression does not otherwise affect the
    // layout of the table").
    let col_visible = &s.col_visible;
    let row_visible = &s.row_visible;
    let full_widths = widths.clone();
    let mut widths = widths;
    for (k, w) in widths.iter_mut().enumerate() {
        if !col_visible[k] {
            tw = non_neg(tw - *w - hs);
            *w = 0.0;
        }
    }
    let vis_cols = col_visible.iter().filter(|v| **v).count();
    if vis_cols == 0 && nc > 0 {
        tw = non_neg(tw - hs);
    }
    // Filling a containing block (the root): auto margins share the free
    // space (CSS 2.1 §10.3.3). Block formatting contexts place tables
    // themselves (crate::flow) and ignore these.
    let margin = match mode {
        WidthMode::Fill(a) => fill_margins(l, id, &st, cb.width, a, tw, margin),
        _ => margin,
    };

    // ---- column positions (logical, from the inline-start border edge) ----
    let start_bp = if s.rtl {
        bd.right + pd.right
    } else {
        bd.left + pd.left
    };
    let mut col_left = Vec::with_capacity(nc);
    let mut x = start_bp + if vis_cols > 0 { hs } else { 0.0 };
    for k in 0..nc {
        col_left.push(x);
        if col_visible[k] {
            x += widths[k] + hs;
        }
    }
    let col_right = |k: usize| col_left[k] + widths[k];
    // A cell's visible columns (first, last), if any.
    let vis_span = |c: &grid::GCell| -> Option<(usize, usize)> {
        let end = (c.col + c.colspan).min(nc);
        let a = (c.col..end).find(|&k| col_visible[k])?;
        let z = (c.col..end).rev().find(|&k| col_visible[k])?;
        Some((a, z))
    };
    // Logical [start, end) → physical x of the left edge.
    let phys = |l0: f32, l1: f32| if s.rtl { tw - l1 } else { l0 };
    let content_w = non_neg(tw - pbh);
    let cell_cb = Cb {
        width: content_w,
        height: None,
    };

    // ---- lay out the cells at their widths ----
    let spec_table_h = outer_len_h(&st, cb.height, pbv);
    let mut outs: Vec<BoxOutput> = Vec::with_capacity(g.cells.len());
    let mut slot_w: Vec<f32> = Vec::with_capacity(g.cells.len());
    // Per cell spanning collapsed columns: the part of its full box cut
    // off on the physical left.
    let mut cut_x: Vec<f32> = vec![0.0; g.cells.len()];
    let mut clipped: Vec<bool> = vec![false; g.cells.len()];
    let mut lay_w: Vec<f32> = Vec::with_capacity(g.cells.len());
    for (ci, c) in g.cells.iter().enumerate() {
        let end = (c.col + c.colspan).min(nc);
        let (w, layout_w) = match vis_span(c) {
            Some((a, z)) => {
                let w = non_neg(col_right(z) - col_left[a]);
                if end - c.col > z + 1 - a || (a..=z).any(|k| !col_visible[k]) {
                    // Lay it out as wide as all its columns.
                    let full: f32 =
                        full_widths[c.col..end].iter().sum::<f32>() + hs * (end - c.col - 1) as f32;
                    // The collapsed columns' widths (their spacing goes
                    // to the content's end), as browsers do.
                    let before: f32 = full_widths[c.col..a].iter().sum();
                    let after: f32 = full_widths[(z + 1).min(end)..end].iter().sum();
                    cut_x[ci] = if s.rtl { after } else { before };
                    clipped[ci] = true;
                    (w, full)
                } else {
                    (w, w)
                }
            }
            None => (0.0, 0.0),
        };
        slot_w.push(w);
        lay_w.push(layout_w);
        let frame = &s.frames[ci];
        let o = l.layout_independent(
            c.id,
            cell_cb,
            WidthMode::Exact(frame.layout_width(layout_w)),
            None,
        );
        outs.push(o);
    }

    // ---- row heights (CSS Tables 3 §3.10.2, CSS 2.1 §17.5.3) ----
    let row_pct_basis = spec_table_h
        .filter(|_| matches!(st.box_.height, Size::Length(_)))
        .map(|h| non_neg(h - pbv));
    let mut row_h = vec![0.0f32; nr];
    let mut row_spec = vec![false; nr];
    for (r, row) in g.rows.iter().enumerate() {
        if let Some(rid) = row.id
            && let Some(h) = style::size_length(&l.b(rid).style.box_.height, row_pct_basis)
        {
            row_h[r] = non_neg(h);
            row_spec[r] = true;
        }
    }
    // Baselines of the rows with baseline-aligned cells that have content.
    let mut row_base: Vec<Option<f32>> = vec![None; nr];
    let mut row_below = vec![0.0f32; nr];
    // Per cell: natural slot height, height of its in-flow content (for
    // alignment), baseline (slot coordinates), alignment.
    let mut nat_h = Vec::with_capacity(g.cells.len());
    let mut cell_content_h = Vec::with_capacity(g.cells.len());
    let mut cell_base = Vec::with_capacity(g.cells.len());
    let mut aligns = Vec::with_capacity(g.cells.len());
    // Per cell: does it take part in its row's baseline alignment?
    let mut on_baseline = Vec::with_capacity(g.cells.len());
    for (ci, c) in g.cells.iter().enumerate() {
        let frame = &s.frames[ci];
        let o = &outs[ci];
        let cst = &l.b(c.id).style;
        let h = frame.slot_height(o.frag.border_box.height());
        let cpd = padding(cst, cb.width);
        let pbv_slot = frame.slot_border.top + frame.slot_border.bottom + cpd.top + cpd.bottom;
        let base = match o.frag.baseline {
            Some(bl) => bl - frame.style_border.top + frame.slot_border.top,
            // No line box or row: the bottom of the content box.
            None => h - frame.slot_border.bottom - cpd.bottom,
        };
        let spec = style::size_length(&cst.box_.height, None).map(|v| match cst.box_.box_sizing {
            BoxSizing::BorderBox => non_neg(v).max(pbv_slot),
            BoxSizing::ContentBox => non_neg(v) + pbv_slot,
        });
        if spec.is_some() && c.rowspan == 1 {
            row_spec[c.row] = true;
        }
        let eff = h.max(spec.unwrap_or(0.0));
        let va = valign(cst);
        // Empty cells do not take part in baseline alignment: they are
        // placed at the top and give their row a baseline only when no
        // other cell does (as browsers do; CSS Tables 3 §3.10.2 "row
        // baseline").
        let joins = va == VAlign::Baseline && !o.frag.children.is_empty();
        if joins {
            let rb = row_base[c.row].get_or_insert(0.0);
            *rb = rb.max(base);
        }
        // A cell's `height` makes it taller than its content; alignment
        // moves the content within it (CSS 2.1 §17.5.4). Without one the
        // laid-out height is the content's.
        cell_content_h.push(if spec.is_some() {
            frame.slot_height(content_extent(&o.frag)).min(h)
        } else {
            h
        });
        if c.rowspan == 1 {
            if joins {
                row_below[c.row] = row_below[c.row].max(eff - base);
            } else {
                row_h[c.row] = row_h[c.row].max(eff);
            }
        }
        nat_h.push(eff);
        cell_base.push(base);
        aligns.push(va);
        on_baseline.push(joins);
    }
    for r in 0..nr {
        row_h[r] = row_h[r].max(row_base[r].unwrap_or(0.0) + row_below[r]);
    }
    // Row-spanning cells, shortest spans first: grow their rows in
    // proportion to the rows' heights (equally when all are empty).
    let mut spanning: Vec<usize> = (0..g.cells.len())
        .filter(|&ci| g.cells[ci].rowspan > 1)
        .collect();
    spanning.sort_by_key(|&ci| g.cells[ci].rowspan);
    for ci in spanning {
        let c = &g.cells[ci];
        let rows: Vec<usize> = (c.row..(c.row + c.rowspan).min(nr)).collect();
        if rows.is_empty() || !rows.iter().any(|&r| row_visible[r]) {
            continue;
        }
        let have: f32 =
            rows.iter().map(|&r| row_h[r]).sum::<f32>() + vs * (rows.len() as f32 - 1.0);
        let need = nat_h[ci];
        if need > have {
            distribute_rows(&mut row_h, &rows, need - have);
        }
    }
    // Row groups with a height.
    for gr in &g.groups {
        if let Some(h) = style::size_length(&l.b(gr.id).style.box_.height, row_pct_basis) {
            let rows: Vec<usize> = (gr.start..gr.end.min(nr))
                .filter(|&r| row_visible[r])
                .collect();
            if rows.is_empty() {
                continue;
            }
            let have: f32 =
                rows.iter().map(|&r| row_h[r]).sum::<f32>() + vs * (rows.len() as f32 - 1.0);
            if h > have {
                let extra = (h - have) / rows.len() as f32;
                for &r in &rows {
                    row_h[r] += extra;
                }
            }
        }
    }
    let full_row_h = row_h.clone();
    for (r, h) in row_h.iter_mut().enumerate() {
        if !row_visible[r] {
            *h = 0.0;
        }
        *h = non_neg(*h);
    }
    let vis_rows = row_visible.iter().filter(|v| **v).count();
    let rows_total: f32 = row_h.iter().sum::<f32>() + spacing_total(vs, vis_rows);
    // Table height (CSS Tables 3 §3.10.1, §3.10.5): a specified height is a
    // minimum; extra height goes to the auto rows, else to all rows.
    // A forced height (a stretched or flexed flex or grid item, CSS
    // Flexbox 1 §9.4 step 11, Grid 2 §6.2) sizes the table wrapper box,
    // captions included: the grid box gets what the captions leave, as in
    // browsers (`height` itself sizes the grid box alone, CSS 2.1 §17.4).
    let forced_height = forced_height.map(|f| {
        if s.g.captions.is_empty() {
            f
        } else {
            non_neg(f - captions_height(l, &s.g.captions, tw))
        }
    });
    let target = forced_height.or(spec_table_h);
    let mut content_h = rows_total;
    if let Some(t) = target {
        let want = non_neg(t - pbv);
        if want > rows_total {
            let visible: Vec<usize> = (0..nr).filter(|&r| row_visible[r]).collect();
            let autos: Vec<usize> = visible.iter().copied().filter(|&r| !row_spec[r]).collect();
            let set = if autos.is_empty() { &visible } else { &autos };
            if !set.is_empty() {
                let extra = (want - rows_total) / set.len() as f32;
                for &r in set {
                    row_h[r] += extra;
                }
            }
            content_h = want;
        }
    }
    let th = non_neg(content_h + pbv);
    let mut row_y = Vec::with_capacity(nr);
    let mut y = bd.top + pd.top + if vis_rows > 0 { vs } else { 0.0 };
    for r in 0..nr {
        row_y.push(y);
        if row_visible[r] {
            y += row_h[r] + vs;
        }
    }

    // ---- place the cells ----
    let first_vis_col = (0..nc).find(|&k| col_visible[k]);
    let last_vis_col = (0..nc).rev().find(|&k| col_visible[k]);
    let (rows_l0, rows_l1) = match (first_vis_col, last_vis_col) {
        (Some(a), Some(z)) => (col_left[a], col_right(z)),
        _ => (start_bp, start_bp),
    };
    let rows_x = phys(rows_l0, rows_l1);
    let rows_w = non_neg(rows_l1 - rows_l0);
    let collapse_cache = &mut FxHashMap::default();
    let pct_second_pass = matches!(st.box_.height, Size::Length(_));
    let mut row_children: Vec<Vec<Fragment>> = (0..nr).map(|_| Vec::new()).collect();
    let mut row_baseline: Vec<Option<f32>> = row_base.clone();
    // Rows without baseline-aligned content: the bottom of the content
    // box of their lowest cell (CSS 2.1 §17.5.3, CSS Tables 3 §3.10.2).
    let mut row_fallback: Vec<Option<f32>> = vec![None; nr];
    let mut hoisted: Vec<Hoisted> = Vec::new();

    for (ci, c) in g.cells.iter().enumerate() {
        let last_row = (c.row + c.rowspan).min(nr).saturating_sub(1);
        let last_col = (c.col + c.colspan).min(nc).saturating_sub(1);
        let any_row = (c.row..=last_row).any(|r| row_visible.get(r).copied().unwrap_or(false));
        let any_col = (c.col..=last_col).any(|k| col_visible.get(k).copied().unwrap_or(false));
        if !any_row || !any_col || c.col >= nc || c.row >= nr {
            continue;
        }
        let frame = s.frames[ci];
        let top = row_y[c.row];
        // The last visible row and column it spans (collapsed tracks at the
        // end of a span take no space).
        let last_vis_row = (c.row..=last_row)
            .rev()
            .find(|&r| row_visible[r])
            .unwrap_or(last_row);
        let first_vis_row = (c.row..=last_row)
            .find(|&r| row_visible[r])
            .unwrap_or(c.row);
        let (first_col, last_col) = vis_span(c).unwrap_or((c.col, last_col));
        let bottom = row_y[last_vis_row] + row_h[last_vis_row];
        let cell_h = non_neg(bottom - top);
        // Collapsed rows before its first visible one are cut off its top.
        let cut_y: f32 = full_row_h[c.row..first_vis_row].iter().sum();
        if cut_y > 0.0 || last_vis_row != last_row {
            clipped[ci] = true;
        }
        let mut content_h = cell_content_h[ci];
        let cid = c.id;
        let cst = l.b(cid).style.clone();
        // Second pass for percentage heights inside cells with a definite
        // height (CSS Tables 3 §3.10.6), when something inside can depend
        // on it; the content is then measured again for alignment.
        if cell_h - content_h > 0.01
            && (pct_second_pass || matches!(cst.box_.height, Size::Length(_)))
            && depends_on_cell_height(l, cid)
        {
            let w = lay_w[ci];
            outs[ci] = l.layout_independent(
                cid,
                cell_cb,
                WidthMode::Exact(frame.layout_width(w)),
                Some(frame.layout_height(cell_h)),
            );
            content_h = frame
                .slot_height(content_extent(&outs[ci].frag))
                .min(cell_h);
        }
        let free = non_neg(cell_h - content_h);
        let base = cell_base[ci];
        let shift = match aligns[ci] {
            VAlign::Top => 0.0,
            VAlign::Middle => free / 2.0,
            VAlign::Bottom => free,
            VAlign::Baseline if on_baseline[ci] => {
                non_neg(row_base[c.row].map_or(0.0, |rb| rb - base)).min(free)
            }
            VAlign::Baseline => 0.0,
        };
        let o = &outs[ci];
        let out = frame.out();
        let empty = is_empty_cell(l, cid);
        let hide = empty && s.collapsed.is_none() && cst.inherited.empty_cells == EmptyCells::Hide;
        let edges = s
            .collapsed
            .as_ref()
            .filter(|x| x.grid.is_none())
            .and_then(|x| x.cells.get(ci));
        let style_choice = match edges {
            Some(e) => CellStyle::Collapsed(edges_key(e)),
            None if hide || s.collapsed.is_some() => CellStyle::NoBorders,
            None => CellStyle::Own,
        };
        let size = (
            slot_w[ci] + out.left + out.right,
            cell_h + out.top + out.bottom,
        );
        let x_phys = phys(col_left[first_col], col_right(last_col));
        let rel = o.rel;
        let origin = Point::new(
            x_phys - out.left - rows_x + rel.x,
            -out.top + (top - row_y[c.row]) + rel.y,
        );
        let key = PlaceKey {
            size: (size.0.to_bits(), size.1.to_bits()),
            origin: (origin.x.to_bits(), origin.y.to_bits()),
            shift: shift.to_bits(),
            border: [
                frame.frag_border.top.to_bits(),
                frame.frag_border.right.to_bits(),
                frame.frag_border.bottom.to_bits(),
                frame.frag_border.left.to_bits(),
            ],
            empty,
            style: style_choice,
            base_style: Arc::as_ptr(&cst) as usize,
            cut: (cut_x[ci].to_bits(), cut_y.to_bits()),
            clip: clipped[ci],
        };
        let cached = l
            .cache(cid)
            .table_cell
            .as_ref()
            .filter(|pc| pc.key == key && Arc::ptr_eq(&pc.source, &o.frag))
            .map(|pc| pc.result.clone());
        let placed = match cached {
            Some(f) => f,
            None => {
                let style = match (style_choice, edges) {
                    (CellStyle::Collapsed(k), Some(e)) => {
                        Some(collapsed_style(collapse_cache, &cst, e, k))
                    }
                    (CellStyle::NoBorders, _) => Some(without_borders(&cst)),
                    _ => None,
                };
                // Cells spanning collapsed tracks are clipped to their box.
                let style = if clipped[ci] {
                    Some(with_clip(style.as_ref().unwrap_or(&cst)))
                } else {
                    style
                };
                let f = place_cell_content(
                    &o.frag,
                    &frame,
                    origin,
                    size,
                    (cut_x[ci], cut_y - shift),
                    empty,
                    style,
                );
                l.cache(cid).table_cell = Some(Box::new(PlacedCell {
                    source: o.frag.clone(),
                    key,
                    result: f.clone(),
                }));
                f
            }
        };
        if row_base[c.row].is_none() && c.rowspan == 1 {
            // The bottom of the cell's content box: an empty baseline cell's
            // at its final height, otherwise where its content ends.
            let cpd = padding(&cst, cb.width);
            let pb = frame.slot_border.bottom + cpd.bottom;
            if aligns[ci] == VAlign::Baseline {
                let v = non_neg(cell_h - pb);
                let fb = row_fallback[c.row].get_or_insert(v);
                *fb = fb.max(v);
            } else if row_fallback[c.row].is_none() {
                row_fallback[c.row] = Some(non_neg(shift + nat_h[ci] - pb));
            }
        }
        for h in &o.hoisted {
            hoisted.push(h.shifted(x_phys - out.left + rel.x, top - out.top + rel.y));
        }
        row_children[c.row].push(Fragment::Box(placed));
    }

    for (bl, fb) in row_baseline.iter_mut().zip(&row_fallback) {
        if bl.is_none() {
            *bl = *fb;
        }
    }

    // ---- rows and row groups ----
    let anon_row = Arc::new(ComputedStyle::anonymous(
        &st,
        Display::Internal(ferrite_css::values::DisplayInternal::TableRow),
    ));
    let mut grid_children: Vec<Fragment> = Vec::new();
    // The collapsed borders, painted by the table (CSS 2.1 §17.6.2).
    if let Some(eg) = s.collapsed.as_ref().and_then(|c| c.grid.as_ref())
        && let (Some(&lc), Some(&lr)) = (eg.cols.last(), eg.rows.last())
    {
        let mut xs: Vec<f32> = eg.cols.iter().map(|&k| col_left[k]).collect();
        xs.push(col_right(lc));
        let mut ys: Vec<f32> = eg.rows.iter().map(|&r| row_y[r]).collect();
        ys.push(row_y[lr] + row_h[lr]);
        let borders = collapse::segments(eg, &xs, &ys, s.rtl, tw);
        grid_children.push(borders_fragment(&st, borders, tw, th));
    }
    // Columns and column groups first (painted below rows, CSS 2.1 §17.5.1).
    let first_row_y = (0..nr).find(|&r| row_visible[r]).map(|r| row_y[r]);
    let last_row_bottom = (0..nr)
        .rev()
        .find(|&r| row_visible[r])
        .map(|r| row_y[r] + row_h[r]);
    let (cols_top, cols_h) = match (first_row_y, last_row_bottom) {
        (Some(a), Some(z)) => (a, non_neg(z - a)),
        _ => (bd.top + pd.top, 0.0),
    };
    let col_rect = |k0: usize, k1: usize| -> Option<Rect> {
        let ks: Vec<usize> = (k0..k1.min(nc)).filter(|&k| col_visible[k]).collect();
        let a = *ks.first()?;
        let z = *ks.last()?;
        Some(Rect::new(
            phys(col_left[a], col_right(z)),
            cols_top,
            non_neg(col_right(z) - col_left[a]),
            cols_h,
        ))
    };
    let anon_col = Arc::new(ComputedStyle::anonymous(
        &st,
        Display::Internal(ferrite_css::values::DisplayInternal::TableColumn),
    ));
    {
        // Column boxes, each covering the columns it spans.
        let mut k = 0;
        let mut group_cols: Vec<Vec<Fragment>> = vec![Vec::new(); g.col_groups.len()];
        let mut loose_cols: Vec<(usize, Fragment)> = Vec::new();
        while k < nc {
            let col = g.cols[k];
            let mut e = k + 1;
            while e < nc && col.id.is_some() && g.cols[e].id == col.id {
                e += 1;
            }
            if let Some(cid) = col.id
                && let Some(rect) = col_rect(k, e)
            {
                match col
                    .group
                    .and_then(|gi| g.col_groups.get(gi as usize).map(|x| (gi, x)))
                {
                    Some((gi, cg)) => {
                        let gr = col_rect(cg.start, cg.end).unwrap_or(rect);
                        let rel = Rect::new(
                            rect.x() - gr.x(),
                            rect.y() - gr.y(),
                            rect.width(),
                            rect.height(),
                        );
                        if let Some(list) = group_cols.get_mut(gi as usize) {
                            list.push(part_fragment(
                                l,
                                Some(cid),
                                &anon_col,
                                rel,
                                Vec::new(),
                                None,
                            ));
                        }
                    }
                    None => loose_cols.push((
                        k,
                        part_fragment(l, Some(cid), &anon_col, rect, Vec::new(), None),
                    )),
                }
            }
            k = e;
        }
        let mut parts: Vec<(usize, Fragment)> = loose_cols;
        for (cg, kids) in g.col_groups.iter().zip(group_cols) {
            let rect =
                col_rect(cg.start, cg.end).unwrap_or(Rect::new(rows_x, cols_top, 0.0, cols_h));
            parts.push((
                cg.start,
                part_fragment(l, Some(cg.id), &anon_col, rect, kids, None),
            ));
        }
        parts.sort_by_key(|p| p.0);
        grid_children.extend(parts.into_iter().map(|p| p.1));
    }
    let mut first_baseline: Option<f32> = None;
    let mut groups: Vec<(u32, Vec<Fragment>)> = Vec::new();
    for (r, (row, kids)) in g.rows.iter().zip(row_children).enumerate() {
        let y = row_y[r];
        let h = if row_visible[r] { row_h[r] } else { 0.0 };
        let bl = row_baseline[r].unwrap_or(h);
        if first_baseline.is_none() && row_visible[r] {
            first_baseline = Some(y + bl);
        }
        let rel = row
            .id
            .map(|i| relative_offset(&l.b(i).style, cell_cb))
            .unwrap_or(Point::ZERO);
        // Rows in a group are placed relative to it (its top is its first
        // row's top, its left the rows' left).
        let (gx, gy) = match row.group.and_then(|gi| g.groups.get(gi as usize)) {
            Some(gr) => (rows_x, row_y.get(gr.start).copied().unwrap_or(0.0)),
            None => (0.0, 0.0),
        };
        let rect = Rect::new(rows_x - gx + rel.x, y - gy + rel.y, rows_w, h);
        let rf = part_fragment(l, row.id, &anon_row, rect, kids, Some(bl));
        match row.group {
            Some(gi) => match groups.last_mut() {
                Some((g0, list)) if *g0 == gi => list.push(rf),
                _ => groups.push((gi, vec![rf])),
            },
            None => {
                flush_groups(
                    l,
                    g,
                    &mut groups,
                    &mut grid_children,
                    &anon_row,
                    &row_y,
                    &row_h,
                    rows_x,
                    rows_w,
                );
                grid_children.push(rf);
            }
        }
    }
    flush_groups(
        l,
        g,
        &mut groups,
        &mut grid_children,
        &anon_row,
        &row_y,
        &row_h,
        rows_x,
        rows_w,
    );
    if first_baseline.is_none() {
        // No rows: the bottom content edge (CSS Tables 3 §3.10.2).
        first_baseline = Some(non_neg(th - bd.bottom - pd.bottom));
    }

    // ---- the table grid box ----
    let collapsed_mode = s.collapsed.is_some();
    let table_style = if collapsed_mode {
        without_borders(&st)
    } else {
        st.clone()
    };
    let positioned_cb = st.position() != Position::Static || !st.box_.transform.is_empty();
    let has_captions = !s.g.captions.is_empty();
    // Abspos boxes whose containing block is the table (when it has no
    // wrapper; the wrapper takes positioning otherwise).
    if positioned_cb && !has_captions && !hoisted.is_empty() {
        let pad = Rect::new(
            bd.left,
            bd.top,
            non_neg(tw - bd.left - bd.right),
            non_neg(th - bd.top - bd.bottom),
        );
        let mut remaining = Vec::new();
        for hh in std::mem::take(&mut hoisted) {
            if hh.fixed && st.box_.transform.is_empty() {
                remaining.push(hh);
            } else {
                let f = l.layout_abspos(hh.id, pad, hh.static_pos);
                grid_children.push(Fragment::Box(f));
            }
        }
        hoisted = remaining;
    }
    let rel = relative_offset(&st, cb);
    let table_frag =
        |style: Arc<ComputedStyle>, kind: BoxFragmentKind, children: Vec<Fragment>| BoxFragment {
            node: b.node,
            pseudo: b.pseudo,
            style,
            kind,
            border_box: Rect::new(0.0, 0.0, tw, th),
            border: bd,
            padding: pd,
            margin,
            scrollable_overflow: overflow_of(tw, th, &bd, &children, false),
            children,
            baseline: first_baseline,
            scroll_id: None,
        };
    let outer_kind = if b.outer == Outer::Inline {
        BoxFragmentKind::AtomicInline
    } else {
        BoxFragmentKind::Block
    };
    if !has_captions {
        return BoxOutput {
            frag: Arc::new(table_frag(table_style, outer_kind, grid_children)),
            margin,
            hoisted,
            rel,
            last_baseline: first_baseline,
        };
    }

    // ---- the table wrapper box with captions (CSS 2.1 §17.4) ----
    let (wrapper_style, grid_style) = split_wrapper_styles(&table_style);
    let grid = Arc::new(table_frag(
        grid_style,
        BoxFragmentKind::Block,
        grid_children,
    ));
    let caption_cb = Cb {
        width: tw,
        height: None,
    };
    let mut caps = Captions {
        cb: caption_cb,
        tw,
        y: 0.0,
        prev_mb: None,
        children: Vec::new(),
        hoisted: Vec::new(),
    };
    let (top_caps, bottom_caps): (Vec<BoxId>, Vec<BoxId>) =
        s.g.captions
            .iter()
            .partition(|&&c| l.b(c).style.inherited.caption_side == CaptionSide::Top);
    for c in top_caps {
        caps.place(l, c);
    }
    // Caption margins do not collapse with the table box.
    let table_y = caps.y;
    let grid_frag = Fragment::Box(positioned(&grid, Point::new(0.0, table_y)));
    caps.y += th;
    caps.prev_mb = None;
    for c in bottom_caps {
        caps.place(l, c);
    }
    let Captions {
        y,
        mut children,
        hoisted: caption_hoisted,
        ..
    } = caps;
    // The grid box is the wrapper's first child: captions paint (and are
    // hit) above the table's background and borders, as in browsers (a
    // caption pulled over the table by a negative margin covers it).
    children.insert(0, grid_frag);
    let wh = non_neg(y);
    let mut all_hoisted: Vec<Hoisted> = hoisted
        .into_iter()
        .map(|h| h.shifted(0.0, table_y))
        .collect();
    all_hoisted.extend(caption_hoisted);
    if positioned_cb && !all_hoisted.is_empty() {
        let pad = Rect::new(0.0, 0.0, tw, wh);
        let mut remaining = Vec::new();
        for hh in all_hoisted {
            if hh.fixed && st.box_.transform.is_empty() {
                remaining.push(hh);
            } else {
                let f = l.layout_abspos(hh.id, pad, hh.static_pos);
                children.push(Fragment::Box(f));
            }
        }
        all_hoisted = remaining;
    }
    let baseline = first_baseline.map(|v| v + table_y);
    let wrapper = BoxFragment {
        node: b.node,
        pseudo: b.pseudo,
        style: wrapper_style,
        kind: outer_kind,
        border_box: Rect::new(0.0, 0.0, tw, wh),
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin,
        scrollable_overflow: overflow_of(tw, wh, &SideOffsets::ZERO, &children, false),
        children,
        baseline,
        scroll_id: None,
    };
    BoxOutput {
        frag: Arc::new(wrapper),
        margin,
        hoisted: all_hoisted,
        rel,
        last_baseline: baseline,
    }
}

/// Horizontal margins of a table filling width `avail` with auto margins
/// resolved (CSS 2.1 §10.3.3, by the containing block's direction).
fn fill_margins(
    l: &Layouter<'_>,
    id: BoxId,
    st: &ComputedStyle,
    cb_width: f32,
    avail: f32,
    tw: f32,
    zero_auto: SideOffsets,
) -> SideOffsets {
    let m = style::margins(st, cb_width);
    if m[1].is_some() && m[3].is_some() {
        return zero_auto;
    }
    let b = l.b(id);
    let dir = b
        .parent
        .map_or(st.inherited.direction, |p| l.b(p).style.inherited.direction);
    let (ml, mr) = crate::flow::resolve_auto_margins(m[3], m[1], avail, tw, dir, None);
    SideOffsets::new(zero_auto.top, mr, zero_auto.bottom, ml)
}

/// The total outer height of table `id`'s captions when its wrapper box
/// is `tw` wide: what a flex item's main size adds to the table's grid
/// box height (crate::flex; WPT css-flexbox/table-as-item-inflexible-in-
/// column-2, where `flex-basis` sizes the grid box like `height` does).
pub(crate) fn captions_outer_height(l: &mut Layouter<'_>, id: BoxId, tw: f32) -> f32 {
    let captions: Vec<BoxId> = l
        .b(id)
        .children
        .iter()
        .copied()
        .filter(|&c| grid::is_caption(l, c))
        .collect();
    if captions.is_empty() {
        return 0.0;
    }
    captions_height(l, &captions, tw)
}

/// The total outer height of a table's captions laid out at width `tw`:
/// the top ones stacked, then the bottom ones, as [`layout_table`] places
/// them (their layouts are cached, so placing them again is cheap).
fn captions_height(l: &mut Layouter<'_>, captions: &[BoxId], tw: f32) -> f32 {
    let mut caps = Captions {
        cb: Cb {
            width: tw,
            height: None,
        },
        tw,
        y: 0.0,
        prev_mb: None,
        children: Vec::new(),
        hoisted: Vec::new(),
    };
    let (top, bottom): (Vec<BoxId>, Vec<BoxId>) = captions
        .iter()
        .partition(|&&c| l.b(c).style.inherited.caption_side == CaptionSide::Top);
    for c in top {
        caps.place(l, c);
    }
    caps.prev_mb = None;
    for c in bottom {
        caps.place(l, c);
    }
    caps.y
}

/// Captions stacked above and below the table grid box.
struct Captions {
    cb: Cb,
    tw: f32,
    y: f32,
    prev_mb: Option<f32>,
    children: Vec<Fragment>,
    hoisted: Vec<Hoisted>,
}

impl Captions {
    fn place(&mut self, l: &mut Layouter<'_>, c: BoxId) {
        let o = l.layout_independent(c, self.cb, WidthMode::Fill(self.tw), None);
        // Adjoining caption margins collapse (CSS Tables 3 §3.11).
        let mt = o.margin.top;
        self.y += match self.prev_mb {
            Some(pm) => pm.max(mt) - pm,
            None => mt,
        };
        let origin = Point::new(o.margin.left + o.rel.x, self.y + o.rel.y);
        for h in &o.hoisted {
            self.hoisted.push(h.shifted(origin.x, origin.y));
        }
        self.children
            .push(Fragment::Box(positioned(&o.frag, origin)));
        self.y += o.frag.border_box.height() + o.margin.bottom;
        self.prev_mb = Some(o.margin.bottom);
    }
}

/// Specified table height as a border-box length.
/// The table's height as a border-box minimum for its rows: `height`
/// clamped by `max-height` and `min-height` (CSS 2.1 §10.7, §17.5.3), or
/// `min-height` alone.
fn outer_len_h(st: &ComputedStyle, cb_h: Option<f32>, pbv: f32) -> Option<f32> {
    let outer = |v: f32| match st.box_.box_sizing {
        BoxSizing::BorderBox => non_neg(v).max(pbv),
        BoxSizing::ContentBox => non_neg(v) + pbv,
    };
    let h = match &st.box_.height {
        Size::Length(lp) => lp_opt(lp, cb_h).map(outer),
        _ => None,
    };
    let max = match &st.box_.max_height {
        MaxSize::Length(lp) => lp_opt(lp, cb_h).map(outer),
        _ => None,
    };
    let min = match &st.box_.min_height {
        Size::Length(lp) => lp_opt(lp, cb_h).map(outer).filter(|&m| m > pbv),
        _ => None,
    };
    let h = match (h, max) {
        (Some(h), Some(m)) => Some(h.min(m)),
        (h, _) => h,
    };
    match (h, min) {
        (Some(h), Some(m)) => Some(h.max(m)),
        (None, m) => m,
        (h, None) => h,
    }
}

/// Grow `rows` by `extra` in proportion to their heights (equally when
/// they are all empty).
fn distribute_rows(row_h: &mut [f32], rows: &[usize], extra: f32) {
    let total: f32 = rows
        .iter()
        .map(|&r| row_h.get(r).copied().unwrap_or(0.0))
        .sum();
    for &r in rows {
        if let Some(h) = row_h.get_mut(r) {
            *h += if total > 0.0 {
                extra * *h / total
            } else {
                extra / rows.len() as f32
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_groups(
    l: &Layouter<'_>,
    g: &Grid,
    groups: &mut Vec<(u32, Vec<Fragment>)>,
    out: &mut Vec<Fragment>,
    anon: &Arc<ComputedStyle>,
    row_y: &[f32],
    row_h: &[f32],
    rows_x: f32,
    rows_w: f32,
) {
    for (gi, rows) in groups.drain(..) {
        let Some(gr) = g.groups.get(gi as usize) else {
            out.extend(rows);
            continue;
        };
        let top = row_y.get(gr.start).copied().unwrap_or(0.0);
        let bottom = gr
            .end
            .checked_sub(1)
            .and_then(|r| Some(row_y.get(r)? + row_h.get(r)?))
            .unwrap_or(top);
        let baseline = rows.iter().find_map(|f| match f {
            Fragment::Box(b) => b.baseline.map(|v| v + b.border_box.min_y()),
            _ => None,
        });
        let rel = relative_offset(
            &l.b(gr.id).style,
            Cb {
                width: rows_w,
                height: None,
            },
        );
        out.push(part_fragment(
            l,
            Some(gr.id),
            anon,
            Rect::new(rows_x + rel.x, top + rel.y, rows_w, non_neg(bottom - top)),
            rows,
            baseline,
        ));
    }
}

/// Styles of the table wrapper box and the table grid box (CSS 2.1 §17.4:
/// `position`, `float`, `margin-*`, `top`/`right`/`bottom`/`left` and
/// `z-index` apply to the wrapper; CSS Tables 3 adds the other properties
/// that make the whole table one stacking unit: transforms, opacity,
/// filters, blending and isolation).
fn split_wrapper_styles(st: &Arc<ComputedStyle>) -> (Arc<ComputedStyle>, Arc<ComputedStyle>) {
    let mut wrapper = ComputedStyle::anonymous(st, Display::BLOCK);
    {
        let wb = Arc::make_mut(&mut wrapper.box_);
        wb.display = st.box_.display;
        wb.original_display = st.box_.original_display;
        wb.position = st.box_.position;
        wb.float = st.box_.float;
        wb.clear = st.box_.clear;
        wb.inset = st.box_.inset.clone();
        wb.z_index = st.box_.z_index.clone();
        wb.transform = st.box_.transform.clone();
        wb.transform_origin = st.box_.transform_origin.clone();
        wb.opacity = st.box_.opacity;
        wb.filter = st.box_.filter.clone();
        wb.mix_blend_mode = st.box_.mix_blend_mode;
        wb.isolation_isolate = st.box_.isolation_isolate;
        // The wrapper is a block container, not a table: paint must not
        // treat it as a table box.
        wb.display = match st.box_.display {
            Display::Normal { outside, .. } => Display::Normal {
                outside,
                inside: ferrite_css::values::DisplayInside::FlowRoot,
                list_item: false,
            },
            d => d,
        };
    }
    // The wrapper takes the margins; the padding stays on the grid box.
    Arc::make_mut(&mut wrapper.spacing).margin = st.spacing.margin.clone();
    let mut grid = (**st).clone();
    {
        let gb = Arc::make_mut(&mut grid.box_);
        let init = ComputedStyle::initial();
        gb.position = Position::Static;
        gb.float = init.box_.float;
        gb.clear = init.box_.clear;
        gb.inset = init.box_.inset.clone();
        gb.z_index = init.box_.z_index.clone();
        gb.transform = init.box_.transform.clone();
        gb.opacity = 1.0;
        gb.filter = init.box_.filter.clone();
        gb.mix_blend_mode = init.box_.mix_blend_mode;
        gb.isolation_isolate = false;
    }
    Arc::make_mut(&mut grid.spacing).margin = ComputedStyle::initial().spacing.margin.clone();
    (Arc::new(wrapper), Arc::new(grid))
}
