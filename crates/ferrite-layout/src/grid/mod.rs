//! Grid layout (CSS Grid Layout Module Level 2,
//! <https://drafts.csswg.org/css-grid-2/>).
//!
//! CONTRACT (internal to ferrite-layout, Milestone 3): `flow::Layouter`
//! calls [`layout_grid_container`] for every box whose computed `display`
//! has an inner display type of `grid` (block-level `grid` and
//! `inline-grid` alike) when it lays the box out as an independent
//! formatting context, and [`intrinsic_content`] when it needs the box's
//! min-/max-content contributions. The box tree already blockifies grid
//! items and wraps contiguous inline content in anonymous block boxes,
//! which are exactly anonymous grid items (§6).
//!
//! PLACEHOLDER: lays the container out as a block container until the
//! grid algorithm (§11, §12) lands.

use crate::box_tree::BoxId;
use crate::flow::{BoxOutput, Cb, IntrinsicSizes, Layouter, WidthMode};

/// Lay out the grid container `id` (border box at the origin), per grid
/// item placement (§8) and the grid sizing algorithm (§12). Same contract
/// as `Layouter::layout_independent`.
pub(crate) fn layout_grid_container(
    l: &mut Layouter<'_>,
    id: BoxId,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    l.layout_block_root(id, cb, mode, forced_height)
}

/// Min-content and max-content content sizes of the grid container `id`
/// (§12.1 with min-/max-content constraints), or `None` to use the
/// block-container computation.
pub(crate) fn intrinsic_content(_l: &mut Layouter<'_>, _id: BoxId) -> Option<IntrinsicSizes> {
    None
}
