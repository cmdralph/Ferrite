//! Display-list construction from the layout tree, in CSS 2.1 Appendix E
//! painting order (stacking contexts, z-index layers, floats, inline
//! content, outlines).
//!
//! CONTRACT used by `ferrite-engine`: [`PaintContext`] and
//! [`build_display_list`]. [`PaintInput`] / [`build_from_fragments`] are
//! the same builder for callers holding a bare [`FragmentTree`] (tests,
//! tools).
//!
//! # Pipeline
//!
//! 1. **Painting tree** (`stacking`): one iterative pre-order walk of the
//!    fragment tree sorts every box, line-box item and text run into the
//!    layers of §E.2 of its (pseudo) stacking context, hoisting positioned
//!    descendants and real stacking contexts to the nearest real stacking
//!    context. Entries carry absolute positions and a clip chain (overflow
//!    clips and scroll frames of fragment ancestors).
//!    Positioned boxes and stacking contexts are then ordered by DOM tree
//!    order (with the document): layout places out-of-flow fragments under
//!    their containing block, which is not tree order.
//! 2. **Emission** (`paint`): the painting tree is walked in §E.2 order:
//!    canvas background, own background, negative z, block backgrounds,
//!    floats, inline content, z = 0 / auto, positive z, outlines.
//!    Clip chains are opened and closed lazily (siblings share pushes), and
//!    stacking-context bounds are accumulated from the items inside.
//!
//! # Clipping, sticky positioning and compositing groups
//!
//! - `clip` (CSS 2.1 §11.1.2) and `clip-path` (CSS Masking 1 §5.1, `clip`
//!   module): a real stacking context opens them around everything it
//!   paints (`PushClip` / `PushClipPath`, outside its `StackingContext` so
//!   they apply after filters and opacity, or inside it when it is
//!   transformed or fixed, since they are in the element's local space).
//!   `clip` on an absolutely positioned box with `z-index: auto` extends
//!   the clip chain instead, which its positioned descendants inherit.
//! - `position: sticky` (CSS Position 3 §3.4): a `PushStickyFrame` around
//!   the sticky stacking context, with the nearest scroll container (or
//!   the root viewport), its scrollport, the box, its containing block and
//!   the resolved insets; layout keeps sticky boxes at their in-flow
//!   position and the compositor applies the offset.
//! - Isolation (CSS Compositing 1 §3.2): every stacking context with a
//!   blending child (`mix-blend-mode`) is emitted with `isolate: true`;
//!   without one, `isolation: isolate` changes nothing visible and forces
//!   no group.
//! - Blocks inside inline boxes (CSS 2.1 §9.2.1.1) take the opacity,
//!   filters, blending and z-order of an inline ancestor that creates a
//!   stacking context or is positioned (needs `PaintInput::styles`).
//! - Border images (`border_image`), sliced inline backgrounds
//!   (`box-decoration-break: slice`), underline offset and position, and
//!   `text-decoration-skip-ink` (reported: glyph outlines are not available
//!   to paint, so underlines are not interrupted).
//! - `background-clip: text` (CSS Backgrounds 4 §2.1): the clipped layers
//!   are emitted inside a `PushTextClip` holding the glyph runs of the
//!   box's in-flow text (`text_clip`).
//!
//! # Coordinate spaces
//!
//! Everything is in page coordinates as laid out. A transformed stacking
//! context's `transform` includes its transform origin in page coordinates,
//! so content inside keeps page coordinates; scroll frames translate their
//! content by `-offset`. Fixed-position content (laid out at scroll offset
//! 0, i.e. in viewport coordinates) is emitted as a top-level
//! `StackingContext` with `fixed: true` when it is a direct child of the
//! root fragment and the root opens no group of its own (the rule of
//! `ferrite_layout::hit::root_pins_fixed`, shared with hit testing and the
//! geometry index); under a transformed ancestor, or nested in a root with
//! opacity, a transform (even the identity) or a filter, it scrolls with
//! the page.
//!
//! A scroll container's content can be split across several
//! `PushScrollFrame` ranges with the same `ScrollId` when descendants paint
//! in different phases (e.g. a positioned child of a non-stacking-context
//! scroller): compositors apply the same offset to all of them.
//!
//! # `PaintContext::visible`
//!
//! The list covers the whole page so the UI can scroll without engine round
//! trips: no fragment is skipped. `visible` only bounds repeated background
//! tiles, which are emitted within `visible` grown by
//! [`TILE_MARGIN`](crate::background::TILE_MARGIN) (or twice the viewport,
//! whichever is larger) and capped at
//! [`MAX_TILES`](crate::background::MAX_TILES) per layer; it is also the
//! viewport that approximates `background-attachment: fixed`.
//!
//! # Reuse plan (not implemented in Milestone 2)
//!
//! Fragments are immutable and `Arc`-shared, so a later version can cache,
//! per real stacking context, the emitted item range keyed by the root
//! fragment's `Arc` pointer plus the inputs that affect painting from
//! outside (absolute origin, clip chain, scroll offsets of scroll frames
//! inside, visible-dependent tiling). An unchanged context's range is
//! copied (translated when only its origin moved) instead of rebuilt.
//! Building is linear and within budget without it: a synthetic page about
//! twice the size of Wikipedia's longest articles (158 000 fragments,
//! 883 000 glyphs, 142 000 display items) builds in about 14 ms in release
//! (`tests/perf.rs`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ferrite_css::StyleMap;
use ferrite_dom::Document;
use ferrite_gfx::{Color, ImageData, ImageKey, Point, Rect, Size};
use ferrite_layout::fragment::FragmentTree;
use ferrite_layout::{ImageResources, LayoutTree};

use crate::display_list::DisplayList;
use crate::emit::Emitter;
use crate::paint::{Env, Painter};
use crate::stacking::{TreeEnv, build_tree};
use crate::util::{Reporter, over_white};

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
    build_from_fragments(&PaintInput {
        fragments: ctx.layout.fragments(),
        canvas_size: ctx.layout.content_size(),
        images: ctx.images,
        resources: ctx.resources,
        scroll_offsets: ctx.scroll_offsets,
        visible: ctx.visible,
        doc: Some(ctx.doc),
        styles: Some(ctx.styles),
    })
}

/// Inputs of [`build_from_fragments`]: a [`PaintContext`] without the
/// `LayoutTree` wrapper (and with the document optional; it is only read
/// for `<body>` overflow propagation and form-control kinds).
pub struct PaintInput<'a> {
    pub fragments: &'a FragmentTree,
    /// Page canvas size (the root's scrollable overflow).
    pub canvas_size: Size,
    pub images: &'a BTreeMap<ImageKey, Arc<ImageData>>,
    pub resources: &'a ImageResources,
    pub scroll_offsets: &'a HashMap<u64, Point>,
    pub visible: Rect,
    pub doc: Option<&'a Document>,
    /// Computed styles of elements, for elements without boxes of their
    /// own whose effects reach blocks inside them (an inline box with
    /// `opacity` around a block, CSS 2.1 §9.2.1.1). Optional, like `doc`.
    pub styles: Option<&'a StyleMap>,
}

fn sanitize_size(s: Size) -> Size {
    let f = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0e7)
        } else {
            0.0
        }
    };
    Size::new(f(s.width), f(s.height))
}

/// Build the display list for a fragment tree.
pub fn build_from_fragments(input: &PaintInput<'_>) -> DisplayList {
    let frags = input.fragments;
    let canvas_size = sanitize_size(input.canvas_size);
    let canvas_bg = frags.canvas_background.as_ref();
    // CSS Backgrounds 3 §2.11.1: the canvas shows the propagated
    // background color; a non-opaque canvas shows the UA's white behind it.
    let canvas_color = canvas_bg.map_or(Color::WHITE, |(_, s)| over_white(s.background_color()));
    let mut list = DisplayList::new(canvas_size, canvas_color);
    let Some(root) = frags.root.as_deref() else {
        return list;
    };
    let mut rep = Reporter::default();
    let icb = if frags.initial_containing_block.is_finite() {
        frags.initial_containing_block
    } else {
        Rect::ZERO
    };
    let tree = build_tree(
        root,
        &TreeEnv {
            scroll_offsets: input.scroll_offsets,
            viewport: icb.size,
            body: input.doc.and_then(|d| d.body_child()),
            doc: input.doc,
            styles: input.styles,
        },
        &mut rep,
    );
    let canvas = Rect::new(0.0, 0.0, canvas_size.width, canvas_size.height);
    let root_box = Rect {
        origin: root.border_box.origin,
        size: root.border_box.size,
    };
    let mut canvas_rect = canvas.union(&icb);
    if root_box.is_finite() {
        canvas_rect = canvas_rect.union(&root_box);
    }
    let visible = if input.visible.is_finite() && !input.visible.is_empty() {
        input.visible
    } else if !icb.is_empty() {
        icb
    } else {
        canvas_rect
    };
    let env = Env {
        images: input.images,
        resources: input.resources,
        doc: input.doc,
        canvas_rect,
        viewport: visible,
        icb,
        canvas_node: canvas_bg.map(|(n, _)| *n),
        canvas_style: canvas_bg.map(|(_, s)| &**s),
    };
    let mut painter = Painter {
        env: &env,
        tree: &tree,
        em: Emitter::new(visible, tree.item_count_hint()),
        rep: &mut rep,
        images: BTreeMap::new(),
        scratch: Vec::new(),
        effect_ids: 0,
        composed: HashMap::new(),
        text_clip: None,
    };
    painter.emit_node(0);
    let images = std::mem::take(&mut painter.images);
    let em = std::mem::replace(&mut painter.em, Emitter::new(visible, 0));
    list.items = em.finish(&tree);
    list.images = images;
    list
}
