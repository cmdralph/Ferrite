//! Flex layout (CSS Flexible Box Layout Module Level 1,
//! <https://drafts.csswg.org/css-flexbox-1/>).
//!
//! CONTRACT (internal to ferrite-layout, Milestone 3): `flow::Layouter`
//! calls [`layout_flex_container`] for every box whose computed `display`
//! has an inner display type of `flex` (block-level `flex` and
//! `inline-flex` alike) when it lays the box out as an independent
//! formatting context, and [`intrinsic_content`] when it needs the box's
//! min-/max-content contributions. The box tree already blockifies flex
//! items (CSS Display 3 §2.7 through the computed `display`) and wraps
//! contiguous inline content in anonymous block boxes, which are exactly
//! anonymous flex items (§4).
//!
//! # Structure
//!
//! - [`algo`]: the flex layout algorithm (§9): flex lines, resolving
//!   flexible lengths (§9.7), cross sizes, alignment (§8, Box Alignment 3),
//!   baselines (§8.5), the static position of absolutely positioned
//!   children (§4.1), collapsed items (§4.4), and the container fragment.
//! - [`item`]: per-item setup: margins, flex factors, the flex base size
//!   and hypothetical main size (§9.2 step 3), min/max main sizes and the
//!   automatic minimum size (§4.5).
//! - [`intrinsic`]: the container's intrinsic sizes (§9.9) and the
//!   unclamped content sizes of items.
//!
//! # Coordinates and writing modes
//!
//! Only `horizontal-tb` is supported (other writing modes are reported to
//! `ferrite://compat` and laid out as horizontal): a `row` container's main
//! axis is horizontal, running right to left in `direction: rtl`, and a
//! `column` container's main axis runs top to bottom. Positions are
//! computed flex-relative (from main-start / cross-start) and mapped to
//! physical coordinates through [`algo::Ctx`].
//!
//! # Caching and performance
//!
//! Every item is an independent formatting context laid out through
//! `Layouter::layout_independent`, whose per-box cache holds one result.
//! Flex layout lays items out with several inputs (a measuring pass, then
//! a stretched or flexed final pass), so [`FlexCache`] keeps the most
//! recent results per item keyed by their inputs. With it, a flex container
//! nested in flex containers is laid out a bounded number of times per
//! distinct input instead of once per ancestor pass (which would be
//! exponential in the nesting depth); see `tests/flex_perf.rs`.

mod algo;
mod intrinsic;
mod item;

use crate::box_tree::BoxId;
use crate::flow::{BoxOutput, Cb, IntrinsicSizes, Layouter, WidthMode};
use crate::style::{key, key_opt};

/// Per-box flex caches, stored in `flow::BoxCache::flex` and cleared with
/// the rest of the box's cache by incremental layout.
#[derive(Clone, Debug, Default)]
pub(crate) struct FlexCache {
    /// Content-box min-/max-content inline sizes of the box's contents,
    /// ignoring its own `width`/`min-width`/`max-width` (flex base sizes and
    /// content size suggestions need them unclamped).
    content: Option<IntrinsicSizes>,
    /// The pass `content` is limited to when it depends on an ancestor's
    /// height (`BoxCache::intrinsic_pass`), else 0.
    content_pass: u64,
    /// Recent layouts of the box as a flex item, most recent last.
    layouts: Vec<(LayoutKey, BoxOutput)>,
    /// Content heights of the box as a flex container
    /// (`algo::content_height`).
    heights: Vec<(LayoutKey, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutKey {
    cb_w: u32,
    cb_h: u64,
    mode: (u8, u32),
    forced: u64,
    /// The forced height is not definite (§9.8).
    indefinite: bool,
}

/// Layouts kept per item: a measuring and a final layout per container
/// pass, for a couple of container inputs.
pub(crate) const LAYOUT_CACHE_SIZE: usize = 6;

fn mode_key(mode: WidthMode) -> (u8, u32) {
    match mode {
        WidthMode::Fill(v) => (0, key(v)),
        WidthMode::Shrink(v) => (1, key(v)),
        WidthMode::Stretch(v) => (2, key(v)),
        WidthMode::Exact(v) => (3, key(v)),
    }
}

/// `Layouter::layout_independent` with a multi-entry cache for flex items.
pub(crate) fn layout_item(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    layout_item_indefinite(l, id, cb, mode, forced_height, false)
}

/// [`layout_item`] through `Layouter::layout_independent_indefinite`:
/// with `indefinite`, the forced height is the item's used main size but
/// not a definite one (§9.8).
pub(crate) fn layout_item_indefinite(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
    indefinite: bool,
) -> BoxOutput {
    let indefinite = indefinite && forced_height.is_some();
    let k = LayoutKey {
        cb_w: key(cb.width),
        cb_h: key_opt(cb.height),
        mode: mode_key(mode),
        forced: key_opt(forced_height),
        indefinite,
    };
    if let Some(fc) = l.cache(id).flex.as_deref()
        && let Some((_, out)) = fc.layouts.iter().rev().find(|(ck, _)| *ck == k)
    {
        let out = out.clone();
        l.stats.boxes_reused += 1;
        return out;
    }
    let out = l.layout_independent_indefinite(id, cb, mode, forced_height, indefinite);
    let fc = l.cache(id).flex.get_or_insert_with(Default::default);
    if fc.layouts.len() >= LAYOUT_CACHE_SIZE {
        fc.layouts.remove(0);
    }
    fc.layouts.push((k, out.clone()));
    out
}

/// Lay out the flex container `id` (border box at the origin), per the
/// flex layout algorithm (§9). Same contract as
/// `Layouter::layout_independent`.
pub(crate) fn layout_flex_container(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    algo::layout(l, id, cb, mode, forced_height)
}

/// The content-box height of `id` when, from styles alone, it is a
/// stretched item of a single-line row flex container with a fixed
/// height: §9.8 makes such an item's stretched cross size definite, so
/// percentage heights inside it resolve against it, in its intrinsic size
/// contributions too (CSS Sizing 3 §5.1; WPT css-flexbox/aspect-ratio-
/// intrinsic-size-001, where a `height: 100%` canvas gives its flex item
/// its width through its aspect ratio). Like `replaced`'s fixed
/// containing-block heights, it ignores sizes known only from layout.
pub(crate) fn stretched_item_height(l: &Layouter<'_>, id: BoxId) -> Option<f32> {
    use ferrite_css::values::{Align, DisplayInside, FlexDirection, FlexWrap, Size, WritingMode};

    use crate::style::{border, clamp_min_max, margins, padding, pb_v, to_content};
    let b = l.b(id);
    if matches!(
        b.outer,
        crate::box_tree::Outer::Abspos | crate::box_tree::Outer::OutsideMarker
    ) {
        return None;
    }
    let p = l.b(b.parent?);
    let pst = &p.style;
    let fg = &pst.flex_grid;
    if crate::flow::inner_display(pst) != Some(DisplayInside::Flex)
        || !matches!(
            fg.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        )
        || fg.flex_wrap != FlexWrap::NoWrap
        || pst.inherited.writing_mode != WritingMode::HorizontalTb
    {
        return None;
    }
    let st = &b.style;
    let align = match st.flex_grid.align_self {
        Align::Auto => fg.align_items,
        a => a,
    };
    if !matches!(align, Align::Stretch | Align::Normal) || st.box_.height != Size::Auto {
        return None;
    }
    let fixed = |s: &ferrite_css::ComputedStyle, v: &Size, pb: f32| match v {
        Size::Length(lp) if !lp.has_percentage() => Some(to_content(s, lp.resolve(0.0), pb)),
        _ => None,
    };
    let max = |s: &ferrite_css::ComputedStyle, v: &ferrite_css::values::MaxSize, pb: f32| match v {
        ferrite_css::values::MaxSize::Length(lp) if !lp.has_percentage() => {
            Some(to_content(s, lp.resolve(0.0), pb))
        }
        _ => None,
    };
    let ppbv = pb_v(&padding(pst, 0.0), &border(pst));
    let inner = fixed(pst, &pst.box_.height, ppbv)?;
    let inner = clamp_min_max(
        inner,
        fixed(pst, &pst.box_.min_height, ppbv).unwrap_or(0.0),
        max(pst, &pst.box_.max_height, ppbv),
    );
    let m = margins(st, 0.0);
    let (Some(mt), Some(mb)) = (m[0], m[2]) else {
        // Auto margins take the free space instead (§8.1).
        return None;
    };
    let pbv = pb_v(&padding(st, 0.0), &border(st));
    let h = crate::style::non_neg(inner - mt - mb - pbv);
    Some(clamp_min_max(
        h,
        fixed(st, &st.box_.min_height, pbv).unwrap_or(0.0),
        max(st, &st.box_.max_height, pbv),
    ))
}

/// Min-content and max-content content sizes of the flex container `id`
/// (§9.9.1, §9.9.2), or `None` to use the block-container computation.
pub(crate) fn intrinsic_content(l: &mut Layouter<'_>, id: BoxId) -> Option<IntrinsicSizes> {
    Some(intrinsic::container_content_sizes(l, id))
}
