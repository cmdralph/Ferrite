//! Display-list construction from the layout tree, in CSS 2.1 Appendix E
//! painting order (stacking contexts, z-index layers, floats, inline
//! content, outlines).
//!
//! CONTRACT used by `ferrite-engine`. PLACEHOLDER body: paints only the
//! canvas background until Milestone 2 replaces it.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ferrite_css::StyleMap;
use ferrite_dom::Document;
use ferrite_gfx::{Color, ImageData, ImageKey, Point, Rect};
use ferrite_layout::{ImageResources, LayoutTree};

use crate::display_list::DisplayList;

/// Everything the display-list builder reads.
pub struct PaintContext<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub layout: &'a LayoutTree,
    /// Decoded images referenced by layout's `LoadedImage::key`s; copied
    /// (by `Arc`) into the display list's image table.
    pub images: &'a BTreeMap<ImageKey, Arc<ImageData>>,
    /// Image identities/sizes by element and by URL (CSS images such as
    /// `background-image` are looked up by absolute URL).
    pub resources: &'a ImageResources,
    /// Scroll offsets of element scroll containers, keyed by
    /// `BoxFragment::scroll_id` (the root scroller is handled by the
    /// compositor viewport, not here).
    pub scroll_offsets: &'a HashMap<u64, Point>,
    /// Visible region in page coordinates. The builder may skip content
    /// far outside it, but must include everything inside it.
    pub visible: Rect,
}

/// Build the full display list for the document.
pub fn build_display_list(ctx: &PaintContext<'_>) -> DisplayList {
    DisplayList::new(ctx.layout.content_size(), Color::WHITE)
}
