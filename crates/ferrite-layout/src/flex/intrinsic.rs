//! Intrinsic sizes of flex containers (CSS Flexbox 1 §9.9) and the
//! unclamped content sizes of flex items.
//!
//! The container's inline sizes use the specification's Web-compatible
//! algorithm (§9.9.1): for row containers the max-content size is the sum
//! of the items' max-content contributions and the min-content size the
//! sum (single-line) or the largest (multi-line) of their min-content
//! contributions; contributions follow §9.9.3 (capped by the flex base size
//! when the item cannot grow, floored by it when it cannot shrink, clamped
//! by the min/max main sizes). Column containers (§9.9.2) use the largest
//! contribution, except multi-line column containers with a definite
//! height, whose max-content width is the sum of their columns' widths.

use ferrite_css::values::{
    Align, DisplayInside, FlexDirection, FlexWrap, Gap, LengthPercentage, MaxSize, Size,
    Visibility, WritingMode,
};

use super::layout_item;
use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{Cb, IntrinsicSizes, Layouter, WidthMode, inner_display, is_table_cell};
use crate::style::{
    self, border, clamp_len, clamp_min_max, lp_opt, margins, non_neg, padding, pb_h, pb_v,
    to_content,
};

/// A length that does not depend on a percentage basis (percentages of
/// an indefinite size behave as `auto` for intrinsic sizing).
fn fixed(l: &LengthPercentage) -> Option<f32> {
    (!l.has_percentage()).then(|| l.resolve(0.0))
}

fn fixed_gap(g: &Gap) -> f32 {
    match g {
        Gap::Normal => 0.0,
        Gap::Length(l) => fixed(l).map(non_neg).unwrap_or(0.0),
    }
}

/// Content-box min-/max-content widths of `id`'s contents, ignoring its own
/// `width`, `min-width` and `max-width` (cached per box).
pub(super) fn item_content_sizes(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    if let Some((c, pass)) = l
        .cache(id)
        .flex
        .as_deref()
        .and_then(|f| f.content.map(|c| (c, f.content_pass)))
        && l.pass_is_current(pass)
    {
        return c;
    }
    let (c, pass) = l.track_height_dependence(|l| compute_item_content_sizes(l, id));
    let f = l.cache(id).flex.get_or_insert_with(Default::default);
    f.content = Some(c);
    f.content_pass = pass;
    c
}

fn compute_item_content_sizes(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let b = l.b(id);
    let st = &b.style;
    let pbh = pb_h(&padding(st, 0.0), &border(st));
    let plain = matches!(st.box_.width, Size::Auto)
        && matches!(st.box_.min_width, Size::Auto)
        && matches!(st.box_.max_width, MaxSize::None);
    if matches!(b.kind, BoxKind::Table) {
        // A table's own width is a minimum in table layout, but not part
        // of its content sizes (WPT table-as-item-specified-width).
        let i = crate::table::intrinsic_content(l, id);
        IntrinsicSizes {
            min: non_neg(i.min - pbh),
            max: non_neg(i.max - pbh),
        }
    } else if plain || !matches!(b.kind, BoxKind::Block { .. }) || is_table_cell(st) {
        let i = l.intrinsic(id);
        IntrinsicSizes {
            min: non_neg(i.min - pbh),
            max: non_neg(i.max - pbh),
        }
    } else {
        let c = match inner_display(st) {
            Some(DisplayInside::Flex) => container_content_sizes(l, id),
            Some(DisplayInside::Grid) => match crate::grid::intrinsic_content(l, id) {
                Some(c) => c,
                None => l.block_intrinsic_content(id),
            },
            _ => l.block_intrinsic_content(id),
        };
        IntrinsicSizes {
            min: non_neg(c.min),
            max: non_neg(c.max.max(c.min)),
        }
    }
}

/// In-flow children of a flex container (its flex items), skipping
/// collapsed ones (§9.9.1 "non-collapsed").
fn item_children(l: &Layouter<'_>, id: BoxId) -> Vec<BoxId> {
    let mut v: Vec<BoxId> = l
        .b(id)
        .children
        .iter()
        .copied()
        .filter(|&c| {
            let b = l.b(c);
            !matches!(b.outer, Outer::Abspos | Outer::OutsideMarker)
                && b.style.inherited.visibility != Visibility::Collapse
        })
        .collect();
    // Order-modified document order (§5.4), which line breaking sees.
    v.sort_by_key(|&c| l.b(c).style.flex_grid.order);
    v
}

/// The width an item with an `aspect-ratio` (and `width: auto`) gets from
/// its fixed `height` and `min-height` through the ratio (CSS Sizing 4
/// §5.1 transferred sizes), as an outer (margin-box) width.
fn transferred_width(l: &Layouter<'_>, c: BoxId) -> Option<f32> {
    let b = l.b(c);
    let st = &b.style;
    if !matches!(st.box_.width, Size::Auto) || matches!(b.kind, BoxKind::Replaced(_)) {
        return None;
    }
    let ratio = super::item::item_ratio(b)?;
    let pbh = pb_h(&padding(st, 0.0), &border(st));
    let pbv = pb_v(&padding(st, 0.0), &border(st));
    let m = margins(st, 0.0);
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    let to_width = |h: f32| -> f32 {
        if super::item::ratio_on_border_box(b) {
            non_neg(h * ratio).max(pbh)
        } else {
            non_neg(non_neg(h - pbv) * ratio) + pbh
        }
    };
    // Border-box heights of `height` and `min-height`.
    let border_h = |s: &Size| match s {
        Size::Length(lv) => fixed(lv).map(|v| to_content(st, v, pbv) + pbv),
        _ => None,
    };
    let h = border_h(&st.box_.height)
        .into_iter()
        .chain(border_h(&st.box_.min_height))
        .fold(None, |acc: Option<f32>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        })?;
    Some(to_width(h) + mh)
}

/// Content-box min-/max-content inline sizes of flex container `id`.
pub(super) fn container_content_sizes(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let b = l.b(id);
    // Containers laid out as block containers (see `algo::layout`).
    if matches!(
        b.kind,
        BoxKind::Block {
            inline_content: true
        }
    ) || b.style.inherited.writing_mode != WritingMode::HorizontalTb
    {
        return l.block_intrinsic_content(id);
    }
    let st = b.style.clone();
    // CSS Sizing 4 §5.1: with a preferred aspect ratio and a definite
    // height, the intrinsic widths are the height transferred through the
    // ratio.
    if matches!(st.box_.width, Size::Auto)
        && let Some((rw, rh)) = st.box_.aspect_ratio
        && rw.is_finite()
        && rh.is_finite()
        && rw > 0.0
        && rh > 0.0
        && let Some(h) = definite_block_size(l, id, &st)
    {
        let w = non_neg(h * rw / rh);
        return IntrinsicSizes { min: w, max: w };
    }
    let fg = &st.flex_grid;
    let row = matches!(
        fg.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let wrap = fg.flex_wrap != FlexWrap::NoWrap;
    let children = item_children(l, id);
    let n = children.len();
    if n == 0 {
        return IntrinsicSizes::default();
    }
    let column_gap = fixed_gap(&fg.column_gap);
    if row {
        let gaps = column_gap * (n - 1) as f32;
        // A single-line container with a definite height stretches its
        // items to it (§9.8 rule 3), which items with an aspect ratio
        // transfer to their widths.
        let fixed_h = if !wrap
            && children
                .iter()
                .any(|&c| super::item::item_ratio(l.b(c)).is_some())
        {
            definite_block_size(l, id, &st)
        } else {
            None
        };
        let (mut sum_min, mut sum_max, mut max_min) = (0.0f32, 0.0f32, 0.0f32);
        for c in children {
            let (mn, mx) = match fixed_h.and_then(|h| stretched_ratio_width(l, &st, c, h)) {
                Some(w) => (w, w),
                None => row_contribution(l, c),
            };
            sum_min += mn;
            sum_max += mx;
            max_min = max_min.max(mn);
        }
        let min = if wrap { max_min } else { sum_min + gaps };
        return IntrinsicSizes {
            min: non_neg(min),
            max: non_neg((sum_max + gaps).max(min)),
        };
    }
    let mut min = 0.0f32;
    let mut max = 0.0f32;
    for &c in &children {
        let ci = l.contribution(c);
        let t = transferred_width(l, c).unwrap_or(0.0);
        min = min.max(ci.min).max(t);
        max = max.max(ci.max).max(t);
    }
    if wrap && let Some(limit) = column_limit(l, id, &st) {
        max = max.max(column_wrap_width(
            l,
            &children,
            limit,
            column_gap,
            fixed_gap(&fg.row_gap),
        ));
    }
    IntrinsicSizes {
        min: non_neg(min),
        max: non_neg(max.max(min)),
    }
}

/// The outer width of row item `c` with an aspect ratio, stretched to the
/// container's inner height `h` (the item's height is `auto`, its
/// `align-self` stretches it and its width is `auto`), or `None`.
fn stretched_ratio_width(
    l: &mut Layouter<'_>,
    container: &ferrite_css::ComputedStyle,
    c: BoxId,
    h: f32,
) -> Option<f32> {
    let b = l.b(c);
    let st = &b.style;
    let ratio = super::item::item_ratio(b)?;
    let align = match st.flex_grid.align_self {
        Align::Auto => container.flex_grid.align_items,
        a => a,
    };
    let m = margins(st, 0.0);
    if !matches!(align, Align::Normal | Align::Stretch | Align::Auto)
        || !matches!(st.box_.height, Size::Auto)
        || !matches!(st.box_.width, Size::Auto)
        || !matches!(st.flex_grid.flex_basis, Size::Auto | Size::MaxContent)
        || m[0].is_none()
        || m[2].is_none()
    {
        return None;
    }
    let pbh = pb_h(&padding(st, 0.0), &border(st));
    let pbv = pb_v(&padding(st, 0.0), &border(st));
    let mv = m[0].unwrap_or(0.0) + m[2].unwrap_or(0.0);
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    let bw = if super::item::ratio_on_border_box(b) {
        non_neg(non_neg(h - mv) * ratio).max(pbh)
    } else {
        non_neg(non_neg(h - mv - pbv) * ratio) + pbh
    };
    Some(bw + mh)
}

/// §9.9.3: min-/max-content contributions (margin box) of a row item.
fn row_contribution(l: &mut Layouter<'_>, c: BoxId) -> (f32, f32) {
    let st = l.b(c).style.clone();
    let pbh = pb_h(&padding(&st, 0.0), &border(&st));
    let m = margins(&st, 0.0);
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    // Margin-box contributions; negative margins may make them negative
    // (an item can take up less than no space).
    let ci = {
        let i = l.intrinsic(c);
        IntrinsicSizes {
            min: i.min + mh,
            max: i.max + mh,
        }
    };
    let fg = &st.flex_grid;
    let width = match &st.box_.width {
        Size::Length(lv) => fixed(lv).map(|v| to_content(&st, v, pbh)),
        _ => None,
    };
    // The flex base size against an indefinite container (§9.2 step 3).
    let basis = match &fg.flex_basis {
        Size::Auto => width,
        Size::Length(lv) => fixed(lv).map(|v| to_content(&st, v, pbh)),
        _ => None,
    };
    // The flex base size caps / floors the contributions of items that
    // cannot grow / shrink. A content-based flex base size does not (it
    // is the max-content size, so flooring would turn the min-content
    // contribution into the max-content one, which browsers do not do;
    // WPT css-flexbox/intrinsic-size/row-001).
    let (mut mn, mut mx) = (ci.min, ci.max);
    if let Some(v) = basis {
        let base = v + pbh + mh;
        if fg.flex_grow <= 0.0 {
            mn = mn.min(base);
            mx = mx.min(base);
        }
        if fg.flex_shrink <= 0.0 {
            mn = mn.max(base);
            mx = mx.max(base);
        }
    }
    // Clamp by the min/max main sizes (outer), including the automatic
    // minimum size (§4.5).
    let max_main = match &st.box_.max_width {
        MaxSize::Length(lv) => fixed(lv).map(|v| to_content(&st, v, pbh) + pbh + mh),
        _ => None,
    };
    let min_main = match &st.box_.min_width {
        Size::Length(lv) => fixed(lv).map_or(0.0, |v| to_content(&st, v, pbh)) + pbh + mh,
        Size::Auto => {
            let (ox, oy) = l.used_overflow(l.b(c));
            if style::is_scroll_container(ox, oy) {
                pbh + mh
            } else {
                let content = if matches!(l.b(c).kind, BoxKind::Block { .. }) {
                    item_content_sizes(l, c).min
                } else {
                    non_neg(l.intrinsic(c).min - pbh)
                };
                let s = match width {
                    Some(w) => content.min(w),
                    None => content,
                };
                let s = match max_main {
                    Some(mx) => s.min(mx - pbh - mh),
                    None => s,
                };
                non_neg(s) + pbh + mh
            }
        }
        _ => pbh + mh,
    };
    let clamp = |v: f32| {
        let v = match max_main {
            Some(m) if v > m => m,
            _ => v,
        };
        clamp_len(v.max(min_main))
    };
    (clamp(mn), clamp(mx))
}

/// The content-box height of flex container `id` known from styles alone
/// (as in `replaced`, sizes known only from layout are ignored): its
/// `height` (a percentage resolving against a definite containing block
/// height), else its stretched height as a flex item (§9.8). CSS Sizing 3
/// §5.1: percentages and stretched sizes resolve in intrinsic sizing when
/// they are definite. Records the dependence on the ancestors' heights.
fn definite_block_size(
    l: &mut Layouter<'_>,
    id: BoxId,
    st: &ferrite_css::ComputedStyle,
) -> Option<f32> {
    let pbv = pb_v(&padding(st, 0.0), &border(st));
    match &st.box_.height {
        Size::Length(lv) if !lv.has_percentage() => Some(to_content(st, lv.resolve(0.0), pbv)),
        Size::Length(lv) => {
            l.note_height_dependence();
            let basis = crate::replaced::definite_cb_height(l, id);
            lp_opt(lv, basis).map(|v| to_content(st, v, pbv))
        }
        Size::Auto => {
            l.note_height_dependence();
            super::stretched_item_height(l, id)
        }
        _ => None,
    }
}

/// The height at which a multi-line column container breaks its lines
/// for intrinsic sizing: its definite `height`, else its `max-height` (a
/// percentage resolving as for [`definite_block_size`]).
fn column_limit(l: &mut Layouter<'_>, id: BoxId, st: &ferrite_css::ComputedStyle) -> Option<f32> {
    if let Some(h) = definite_block_size(l, id, st) {
        return Some(h);
    }
    let pbv = pb_v(&padding(st, 0.0), &border(st));
    let MaxSize::Length(lv) = &st.box_.max_height else {
        return None;
    };
    if !lv.has_percentage() {
        return Some(to_content(st, lv.resolve(0.0), pbv));
    }
    l.note_height_dependence();
    let basis = crate::replaced::definite_cb_height(l, id);
    lp_opt(lv, basis).map(|v| to_content(st, v, pbv))
}

/// §9.9.2: the max-content width of a multi-line column container: its
/// items, each at its max-content contribution width, broken into columns
/// at `limit`; the sum of the columns' widths.
fn column_wrap_width(
    l: &mut Layouter<'_>,
    children: &[BoxId],
    limit: f32,
    column_gap: f32,
    row_gap: f32,
) -> f32 {
    let mut total = 0.0f32;
    let mut lines = 0usize;
    let mut line_w = 0.0f32;
    let mut line_h = 0.0f32;
    let mut count = 0usize;
    for &c in children {
        let ci = l.contribution(c);
        let st = l.b(c).style.clone();
        let m = margins(&st, 0.0);
        let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
        let mv = m[0].unwrap_or(0.0) + m[2].unwrap_or(0.0);
        let pbv = pb_v(&padding(&st, 0.0), &border(&st));
        let fixed_h = |s: &Size| match s {
            Size::Length(lv) => fixed(lv).map(|v| to_content(&st, v, pbv)),
            _ => None,
        };
        let basis = match &st.flex_grid.flex_basis {
            Size::Auto => fixed_h(&st.box_.height),
            s => fixed_h(s),
        };
        let content_h = match basis {
            Some(v) => v,
            None => {
                let bw = non_neg(ci.max - mh);
                let out = layout_item(
                    l,
                    c,
                    Cb {
                        width: bw,
                        height: None,
                    },
                    WidthMode::Exact(bw),
                    None,
                );
                non_neg(out.frag.border_box.height() - pbv)
            }
        };
        let min_h = fixed_h(&st.box_.min_height).unwrap_or(0.0);
        let max_h = match &st.box_.max_height {
            MaxSize::Length(lv) => fixed(lv).map(|v| to_content(&st, v, pbv)),
            _ => None,
        };
        let outer_h = clamp_min_max(content_h, min_h, max_h) + pbv + mv;
        let add = if count == 0 {
            outer_h
        } else {
            outer_h + row_gap
        };
        if count > 0 && line_h + add > limit + 0.001 {
            total += line_w;
            lines += 1;
            line_w = 0.0;
            line_h = outer_h;
            count = 1;
            line_w = line_w.max(ci.max);
            continue;
        }
        line_h += add;
        count += 1;
        line_w = line_w.max(ci.max);
    }
    if count > 0 {
        total += line_w;
        lines += 1;
    }
    total + column_gap * lines.saturating_sub(1) as f32
}
