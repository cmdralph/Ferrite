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
//! PLACEHOLDER: lays the container out as a block container until the
//! flex algorithm (§9) lands.

use crate::box_tree::BoxId;
use crate::flow::{BoxOutput, Cb, IntrinsicSizes, Layouter, WidthMode};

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
    l.layout_block_root(id, cb, mode, forced_height)
}

/// Min-content and max-content content sizes of the flex container `id`
/// (§9.9.1), or `None` to use the block-container computation.
pub(crate) fn intrinsic_content(_l: &mut Layouter<'_>, _id: BoxId) -> Option<IntrinsicSizes> {
    None
}
