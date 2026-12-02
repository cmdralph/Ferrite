//! Backend-independent display-list walker.
//!
//! Responsibilities:
//! - viewport culling of items and whole structural ranges, plus skipping of
//!   whole runs of off-screen items through a precomputed [`ListIndex`]
//!   (scrolling a 60k-item page visits only what is near the viewport),
//! - mapping scroll frames to clip + translate (with UI-side scroll overrides so
//!   scrolling never waits for the engine),
//! - pinning fixed-position stacking contexts (`StackingContext::fixed`) to
//!   the viewport, so they do not move with the root scroll offset,
//! - deciding, per item / per structural range, whether the backend can draw it
//!   natively or whether it must be rasterized by the software backend into a
//!   cached [`RasterLayer`] (the "GPUI-native vs software-fallback split"),
//! - caching those layers across frames, keyed by content hash, so unchanged
//!   fallback content is never re-rasterized (layer bounds are snapped to a
//!   coarse grid so that scrolling does not change them every frame).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use ferrite_gfx::{CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::{
    BorderSide, BorderStyle, DisplayItem, DisplayList, ExtendMode, Filter, ImageData, ImageKey,
    ImageRendering, ScrollId, StackingContext,
};

use crate::backend::{Capabilities, Compositor, FallbackRasterizer, FrameParams, RasterLayer};

/// Largest fallback layer edge in device pixels; bigger layers are rasterized
/// at a reduced scale (blurrier but bounded memory).
pub const MAX_LAYER_EDGE: f32 = 4096.0;

/// Fallback layers cover their content's extent intersected with the
/// viewport rounded out to this grid (CSS px of the layer's space), so that
/// a partly visible layer keeps its bounds, and its cached raster, while the
/// page scrolls within one grid cell.
pub const LAYER_GRID: f32 = 256.0;

/// Largest fallback layer, in device pixels, that may be grown to the grid
/// (beyond it the layer covers exactly the visible part).
const MAX_GRID_LAYER_PIXELS: f32 = 8.0 * 1024.0 * 1024.0;

/// Consecutive sibling entries (leaves or whole structural ranges) grouped
/// into one [`ListIndex`] span.
const SPAN_ENTRIES: u32 = 32;

/// Statistics for the performance overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompositeStats {
    pub items_drawn: u32,
    pub items_culled: u32,
    pub layers_rasterized: u32,
    pub layers_reused: u32,
}

struct CachedLayer {
    content_hash: u64,
    layer: RasterLayer,
    last_used: u64,
}

/// Fallback-layer cache. Entries unused for `max_idle_frames` are evicted.
pub struct LayerCache {
    entries: HashMap<u64, CachedLayer>,
    frame: u64,
    max_idle_frames: u64,
    max_bytes: usize,
}

impl Default for LayerCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            frame: 0,
            max_idle_frames: 120,
            max_bytes: 256 * 1024 * 1024,
        }
    }
}

impl LayerCache {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.entries.values().map(|e| e.layer.pixels.len()).sum()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn end_frame(&mut self) {
        let frame = self.frame;
        let idle = self.max_idle_frames;
        self.entries
            .retain(|_, e| frame.saturating_sub(e.last_used) <= idle);
        // Enforce the memory cap by evicting least recently used entries.
        let mut total = self.bytes();
        if total > self.max_bytes {
            let mut by_age: Vec<(u64, u64, usize)> = self
                .entries
                .iter()
                .map(|(k, e)| (e.last_used, *k, e.layer.pixels.len()))
                .collect();
            by_age.sort_unstable();
            for (_, k, len) in by_age {
                if total <= self.max_bytes {
                    break;
                }
                self.entries.remove(&k);
                total = total.saturating_sub(len);
            }
        }
        self.frame += 1;
    }
}

/// Walks display lists for one surface (one tab's content area).
pub struct Driver {
    pub cache: LayerCache,
    /// Whether top-level fixed stacking contexts are pinned to the viewport.
    /// Off for the driver that renders fallback layers (a layer's frame is
    /// not the page viewport; its parent driver already placed the context).
    honor_fixed: bool,
    /// Index of the list last composited with [`Driver::composite_shared`].
    /// Holding the `Arc` keeps that list alive and immutable, so pointer
    /// identity cannot be fooled by a freed and reused allocation.
    index: Option<(Arc<DisplayList>, ListIndex)>,
}

impl Default for Driver {
    fn default() -> Self {
        Self {
            cache: LayerCache::default(),
            honor_fixed: true,
            index: None,
        }
    }
}

/// What a structural push did on the backend, so the matching pop can undo
/// it: pushes happen in the order clip, transforms, group; pops in reverse.
#[derive(Clone, Copy, Default)]
struct Opened {
    clip: bool,
    /// `push_transform` / `push_viewport_transform` calls.
    transforms: u8,
    group: bool,
    /// Entries pushed onto the driver's own space stack.
    spaces: u8,
    /// A stacking context or scroll frame (fixed contexts are only honoured
    /// outside of these).
    context: bool,
}

/// A coordinate space while walking: the transform to root (page) space and
/// the viewport expressed in this space (for culling and layer bounds).
#[derive(Clone, Copy)]
struct Space {
    to_root: Transform2D,
    viewport: Rect,
}

impl Space {
    /// The space `transform` (local → `self`) establishes.
    fn child(&self, transform: &Transform2D, root_viewport: &Rect) -> Space {
        let to_root = transform.then(&self.to_root);
        let viewport = to_root
            .inverse()
            .map(|inv| inv.outer_rect(root_viewport))
            .unwrap_or(*root_viewport);
        Space { to_root, viewport }
    }
}

struct HashWriter<'a, H: Hasher>(&'a mut H);

impl<H: Hasher> std::fmt::Write for HashWriter<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

/// Content hash of a run of items (Debug-formatted into the hasher: f32
/// fields are not `Hash`, and fallback ranges are small and rare).
fn hash_items(items: &[DisplayItem], extra: &[u64]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for item in items {
        let _ = write!(HashWriter(&mut h), "{item:?}");
    }
    extra.hash(&mut h);
    h.finish()
}

fn needs_rounded(radii: &CornerRadii) -> bool {
    !radii.is_zero()
}

/// Whether a border side paints anything (CSS Backgrounds 3 §4.3: `none`
/// and `hidden` sides have no border, whatever their width).
fn side_paints(s: &BorderSide) -> bool {
    // NaN widths count as painting (and so are never treated as a no-op).
    s.style.is_visible() && (s.width > 0.0 || s.width.is_nan())
}

/// Whether a border is within the native border capabilities: no visible
/// side, uniform solid, or (with `per_side_solid_borders`) solid sides with
/// per-side widths/colors and either square corners or a single color.
fn border_supported(b: &ferrite_paint::Border, caps: &Capabilities) -> bool {
    if caps.complex_borders || b.is_uniform_solid() {
        return true;
    }
    let mut painting = b.sides().into_iter().filter(|s| side_paints(s)).peekable();
    let Some(first) = painting.peek().copied() else {
        return true;
    };
    if !caps.per_side_solid_borders {
        return false;
    }
    let mut one_color = true;
    for s in painting {
        if s.style != BorderStyle::Solid {
            return false;
        }
        one_color &= s.color == first.color;
    }
    one_color || b.radii.is_zero()
}

/// Per-leaf-item native support check.
fn leaf_supported(item: &DisplayItem, caps: &Capabilities) -> bool {
    let radii_ok = |r: &CornerRadii| caps.elliptical_radii || r.is_circular();
    match item {
        DisplayItem::Rect { radii, .. } => radii_ok(radii),
        DisplayItem::Border(b) => radii_ok(&b.radii) && border_supported(b, caps),
        DisplayItem::LinearGradient(g) => {
            radii_ok(&g.radii)
                && (caps.multi_stop_linear_gradients
                    || (g.stops.len() <= 2 && g.extend == ExtendMode::Clamp))
        }
        DisplayItem::RadialGradient(g) => caps.radial_gradients && radii_ok(&g.radii),
        DisplayItem::ConicGradient(g) => caps.conic_gradients && radii_ok(&g.radii),
        DisplayItem::BoxShadow(s) => radii_ok(&s.radii),
        DisplayItem::Image {
            radii, rendering, ..
        } => radii_ok(radii) && (caps.pixelated_images || *rendering != ImageRendering::Pixelated),
        DisplayItem::Text(_) => true,
        _ => true,
    }
}

/// Whether a stacking context can be expressed with backend primitives.
fn stacking_supported(sc: &StackingContext, caps: &Capabilities) -> bool {
    let t = &sc.transform;
    let transform_ok = t.is_translation()
        || (t.is_axis_aligned() && caps.scale_transforms)
        || caps.non_axis_aligned_transforms;
    let opacity_ok = sc.opacity >= 1.0 || caps.group_opacity;
    let blend_ok = sc.blend_mode == ferrite_paint::BlendMode::Normal || caps.blend_modes;
    let filters_ok = sc.filters.is_empty() || caps.filters;
    transform_ok && opacity_ok && blend_ok && filters_ok
}

/// Whether the driver draws the leaf `item` with the backend's own primitives
/// on a backend with `caps` (`false`: it is rasterized into a fallback layer).
/// Structural items report `true`; see [`is_stacking_context_native`] and
/// [`is_clip_native`] for those. Used by tools that attribute rendering
/// differences to compositor paths (`ferrite --compare-backends`).
pub fn is_leaf_native(item: &DisplayItem, caps: &Capabilities) -> bool {
    leaf_supported(item, caps)
}

/// Whether a stacking context is expressed with backend primitives on a
/// backend with `caps` (`false`: its whole range becomes one fallback layer).
pub fn is_stacking_context_native(sc: &StackingContext, caps: &Capabilities) -> bool {
    stacking_supported(sc, caps)
}

/// Whether a clip with `radii` is applied by the backend (`false`: the clipped
/// range becomes one fallback layer).
pub fn is_clip_native(radii: &CornerRadii, caps: &Capabilities) -> bool {
    !needs_rounded(radii) || caps.rounded_clips
}

/// What a stacking context may paint, in its parent's space: its bounds grown
/// by the reach of its filters ([`filter_reach`]), mapped through its
/// transform. This is the extent the driver culls with and rasterizes
/// fallback layers for.
pub fn stacking_context_extent(sc: &StackingContext) -> Rect {
    sc.transform
        .outer_rect(&filter_reach(&sc.bounds, &sc.filters))
}

/// Where a filter chain can paint, in local units, given content inside
/// `bounds`, following the chain forwards (Filter Effects 1 §13.1):
/// `blur(σ)` spreads every pixel by its Gaussian's visible reach (3σ);
/// `drop-shadow(offset, σ)` adds the content shifted by `offset` and spread
/// by 3σ (the source stays where it is). Color functions keep the region.
/// Filters with non-finite values are ignored, as the software backend
/// drops them.
pub fn filter_reach(bounds: &Rect, filters: &[Filter]) -> Rect {
    let mut reach = *bounds;
    for f in filters {
        match *f {
            Filter::Blur(sigma) if sigma.is_finite() => {
                let r = 3.0 * sigma.max(0.0);
                reach = reach.inflate(r, r);
            }
            Filter::DropShadow { offset, blur, .. }
                if offset.x.is_finite() && offset.y.is_finite() && blur.is_finite() =>
            {
                let r = 3.0 * blur.max(0.0);
                let shadow = reach.translate(offset.x, offset.y).inflate(r, r);
                reach = reach.union(&shadow);
            }
            _ => {}
        }
    }
    reach
}

/// For every push item, the index of its matching pop (or `items.len()` if unclosed).
fn match_pops(items: &[DisplayItem]) -> Vec<usize> {
    let mut out = vec![usize::MAX; items.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushStackingContext(_)
            | DisplayItem::PushScrollFrame { .. } => stack.push(i),
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame => {
                if let Some(open) = stack.pop() {
                    out[open] = i;
                }
            }
            _ => {}
        }
    }
    for open in stack {
        out[open] = items.len();
    }
    out
}

/// A run of consecutive sibling entries and the union of what they can paint.
#[derive(Clone, Copy, Debug)]
struct Span {
    /// One past the last item of the run.
    end: usize,
    /// Union of the entries' culling extents, slightly grown so that float
    /// rounding in the union can never make it smaller than an entry.
    bounds: Rect,
    entries: u32,
}

/// A span being collected for one nesting level.
struct OpenSpan {
    start: usize,
    end: usize,
    entries: u32,
    bounds: Rect,
    skippable: bool,
}

/// Precomputed structure of one display list: matching pops, plus "spans"
/// of up to 32 consecutive sibling entries (a leaf, or a whole clip /
/// stacking-context / scroll-frame range) with the union of the extents the
/// driver culls them by. When a span's union misses the viewport, the driver
/// skips the whole run in one step; the result is exactly what culling each
/// entry would give. Building is linear in the list; compositing a frame
/// then costs about (items near the viewport + spans), so scrolling a long
/// page does not touch most of its items. Used by
/// [`Driver::composite_shared`], which caches it per list.
///
/// Entries the driver cannot cull by a static extent (top-level fixed
/// contexts, whose extent moves with the scroll offset, and stray pops) end
/// or poison their span.
pub struct ListIndex {
    pops: Vec<usize>,
    /// `span id + 1` for items that start a span, 0 elsewhere.
    span_at: Vec<u32>,
    spans: Vec<Span>,
}

impl ListIndex {
    pub fn new(items: &[DisplayItem]) -> Self {
        let pops = match_pops(items);
        let mut index = ListIndex {
            span_at: vec![0; items.len()],
            spans: Vec::new(),
            pops: Vec::new(),
        };
        // One open span per nesting level, and whether each nested level is a
        // stacking context or scroll frame.
        let mut levels: Vec<Option<OpenSpan>> = vec![None];
        let mut contexts: Vec<bool> = Vec::new();
        let mut contexts_open = 0usize;
        for (i, item) in items.iter().enumerate() {
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushStackingContext(_)
                | DisplayItem::PushScrollFrame { .. } => {
                    let end = pops
                        .get(i)
                        .map_or(items.len(), |&p| p.saturating_add(1))
                        .min(items.len());
                    let (extent, is_context) = match item {
                        DisplayItem::PushClip { rect, .. } => (Some(*rect), false),
                        DisplayItem::PushStackingContext(sc) => (
                            (!(sc.fixed && contexts_open == 0))
                                .then(|| stacking_context_extent(sc)),
                            true,
                        ),
                        DisplayItem::PushScrollFrame { clip, .. } => (Some(*clip), true),
                        _ => (None, false),
                    };
                    if let Some(level) = levels.last_mut() {
                        index.add_entry(level, i, end, extent);
                    }
                    levels.push(None);
                    contexts.push(is_context);
                    contexts_open += usize::from(is_context);
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame => {
                    if levels.len() > 1 {
                        if let Some(Some(open)) = levels.pop() {
                            index.close(open);
                        }
                        if contexts.pop() == Some(true) {
                            contexts_open = contexts_open.saturating_sub(1);
                        }
                    } else if let Some(open) = levels.first_mut().and_then(Option::take) {
                        // A stray pop: the driver ignores it, but keep it out
                        // of spans anyway.
                        index.close(open);
                    }
                }
                leaf => {
                    let bounds = leaf.paint_bounds();
                    if let Some(level) = levels.last_mut() {
                        index.add_entry(level, i, i + 1, Some(bounds.unwrap_or(Rect::ZERO)));
                    }
                }
            }
        }
        for open in levels.into_iter().flatten() {
            index.close(open);
        }
        index.pops = pops;
        index
    }

    /// Number of spans (for tests and statistics).
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    /// Add the entry `start..end` with culling extent `extent` (`None`: never
    /// skip the span) to a level's open span.
    fn add_entry(
        &mut self,
        level: &mut Option<OpenSpan>,
        start: usize,
        end: usize,
        extent: Option<Rect>,
    ) {
        let span = level.get_or_insert(OpenSpan {
            start,
            end,
            entries: 0,
            bounds: Rect::ZERO,
            skippable: true,
        });
        span.end = end;
        span.entries += 1;
        match extent {
            None => span.skippable = false,
            // Non-finite and empty extents are always culled: they add nothing.
            Some(r) if r.is_finite() && !r.is_empty() => span.bounds = span.bounds.union(&r),
            Some(_) => {}
        }
        if span.entries >= SPAN_ENTRIES
            && let Some(full) = level.take()
        {
            self.close(full);
        }
    }

    fn close(&mut self, span: OpenSpan) {
        if !span.skippable || span.entries < 2 || !span.bounds.is_finite() {
            return;
        }
        let b = span.bounds;
        let slack = 1.0
            + 1e-5
                * b.min_x()
                    .abs()
                    .max(b.min_y().abs())
                    .max(b.max_x().abs())
                    .max(b.max_y().abs());
        let bounds = if b.is_empty() {
            b
        } else {
            b.inflate(slack, slack)
        };
        if !bounds.is_finite() {
            return;
        }
        let Ok(id) = u32::try_from(self.spans.len() + 1) else {
            return;
        };
        if let Some(slot) = self.span_at.get_mut(span.start) {
            *slot = id;
            self.spans.push(Span {
                end: span.end,
                bounds,
                entries: span.entries,
            });
        }
    }

    fn span(&self, i: usize) -> Option<&Span> {
        let id = *self.span_at.get(i)?;
        self.spans.get(id.checked_sub(1)? as usize)
    }
}

/// The layer rectangle for fallback content with `extent` in a space whose
/// viewport is `viewport`: the visible part, grown to [`LAYER_GRID`] when
/// that stays small (see the constant).
fn layer_bounds(extent: &Rect, viewport: &Rect, scale: f32) -> Option<Rect> {
    let exact = extent.intersection(viewport)?.round_out();
    let g = LAYER_GRID;
    let grid = Rect::from_points(
        Point::new(
            (viewport.min_x() / g).floor() * g,
            (viewport.min_y() / g).floor() * g,
        ),
        Point::new(
            (viewport.max_x() / g).ceil() * g,
            (viewport.max_y() / g).ceil() * g,
        ),
    );
    let Some(wide) = extent.intersection(&grid).map(|r| r.round_out()) else {
        return Some(exact);
    };
    let longest = |r: &Rect| r.width().max(r.height()) * scale;
    let pixels = wide.width() * wide.height() * scale * scale;
    let fits = wide.is_finite()
        && longest(&wide) <= MAX_LAYER_EDGE
        && pixels <= MAX_GRID_LAYER_PIXELS
        // Never let the grid push a layer into reduced-scale rendering.
        && (longest(&exact) > MAX_LAYER_EDGE || longest(&wide) <= MAX_LAYER_EDGE);
    Some(if fits { wide } else { exact })
}

impl Driver {
    pub fn new() -> Self {
        Self::default()
    }

    /// A driver for rendering fallback layers: fixed contexts are drawn in
    /// place (the parent driver already moved them to the viewport).
    pub(crate) fn for_layers() -> Self {
        Self {
            honor_fixed: false,
            ..Self::default()
        }
    }

    /// Composite `list` onto `backend`. `scroll_offsets` overrides the scroll
    /// position of scroll frames (UI-driven smooth scrolling).
    ///
    /// This walks every item. A surface that composites the same list for
    /// many frames (scrolling) should use [`Driver::composite_shared`].
    pub fn composite<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        list: &DisplayList,
        params: &FrameParams,
        scroll_offsets: &HashMap<ScrollId, Point>,
        backend: &mut C,
        fallback: &mut F,
    ) -> CompositeStats {
        self.composite_items(
            &list.items,
            &list.images,
            params,
            scroll_offsets,
            backend,
            fallback,
        )
    }

    /// [`Driver::composite`] for a shared list: the list's [`ListIndex`] is
    /// built on first use and kept while the same `Arc` comes back, so each
    /// frame only visits the items near the viewport.
    pub fn composite_shared<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        list: &Arc<DisplayList>,
        params: &FrameParams,
        scroll_offsets: &HashMap<ScrollId, Point>,
        backend: &mut C,
        fallback: &mut F,
    ) -> CompositeStats {
        let (shared, index) = match self.index.take() {
            Some((cached, index)) if Arc::ptr_eq(&cached, list) => (cached, index),
            _ => (Arc::clone(list), ListIndex::new(&list.items)),
        };
        let stats = self.walk(
            &shared.items,
            &shared.images,
            params,
            scroll_offsets,
            backend,
            fallback,
            &index.pops,
            Some(&index),
        );
        self.index = Some((shared, index));
        stats
    }

    /// Slice-based variant of [`Driver::composite`]: composite `items` (with
    /// their image table) onto `backend` as one frame. Used by the software
    /// [`FallbackRasterizer`] to render a sub-range of a display list.
    pub fn composite_items<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        items: &[DisplayItem],
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        params: &FrameParams,
        scroll_offsets: &HashMap<ScrollId, Point>,
        backend: &mut C,
        fallback: &mut F,
    ) -> CompositeStats {
        let pops = match_pops(items);
        self.walk(
            items,
            images,
            params,
            scroll_offsets,
            backend,
            fallback,
            &pops,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn walk<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        items: &[DisplayItem],
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        params: &FrameParams,
        scroll_offsets: &HashMap<ScrollId, Point>,
        backend: &mut C,
        fallback: &mut F,
        pops: &[usize],
        index: Option<&ListIndex>,
    ) -> CompositeStats {
        let caps = backend.capabilities();
        let mut stats = CompositeStats::default();

        backend.begin_frame(params);

        // Same clamp as the software backend: hostile or degenerate scales
        // must not blow up fallback-layer sizes or rasterization time.
        let scale = if params.scale.is_finite() && params.scale > 0.0 {
            params.scale.clamp(1.0 / 64.0, 64.0)
        } else {
            1.0
        };
        // A non-finite viewport shows nothing (and must not cull nothing).
        let root_viewport = params.viewport;
        if !root_viewport.is_finite() || root_viewport.is_empty() {
            backend.end_frame();
            return stats;
        }
        let root = Space {
            to_root: Transform2D::IDENTITY,
            viewport: root_viewport,
        };
        // The space of top-level fixed contexts: the viewport at (0,0),
        // placed at the scroll position in page space.
        let fixed_space = Space {
            to_root: Transform2D::translation(root_viewport.x(), root_viewport.y()),
            viewport: Rect {
                origin: Point::ZERO,
                size: root_viewport.size,
            },
        };

        // The stack of coordinate spaces, and of what each open push did on
        // the backend.
        let mut spaces: Vec<Space> = vec![root];
        let mut opened: Vec<Opened> = Vec::new();
        // Open stacking contexts and scroll frames.
        let mut contexts_open = 0usize;

        let mut i = 0usize;
        while i < items.len() {
            let space = *spaces.last().unwrap_or(&root);
            if let Some(span) = index.and_then(|ix| ix.span(i))
                && span.bounds.intersection(&space.viewport).is_none()
            {
                stats.items_culled = stats.items_culled.saturating_add(span.entries);
                i = span.end.max(i + 1);
                continue;
            }
            let end = pops.get(i).copied().unwrap_or(items.len());
            match &items[i] {
                DisplayItem::PushClip { rect, radii } => {
                    if rect.intersection(&space.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if needs_rounded(radii) && !caps.rounded_clips {
                        self.draw_fallback(
                            items, i, end, *rect, &space, scale, images, backend, fallback,
                            &mut stats,
                        );
                        i = end.saturating_add(1);
                        continue;
                    }
                    backend.push_clip(*rect, radii);
                    opened.push(Opened {
                        clip: true,
                        ..Opened::default()
                    });
                }
                DisplayItem::PushStackingContext(sc) => {
                    // CSS Position 3 §2.3: fixed boxes are positioned against
                    // the viewport, so they do not move with the root scroll.
                    let fixed = self.honor_fixed && sc.fixed && contexts_open == 0;
                    let outer = if fixed { fixed_space } else { space };
                    let extent = stacking_context_extent(sc);
                    if sc.opacity <= 0.0 || extent.intersection(&outer.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if fixed {
                        backend.push_viewport_transform(root_viewport.origin);
                    }
                    if !stacking_supported(sc, &caps) {
                        self.draw_fallback(
                            items, i, end, extent, &outer, scale, images, backend, fallback,
                            &mut stats,
                        );
                        if fixed {
                            backend.pop_transform();
                        }
                        i = end.saturating_add(1);
                        continue;
                    }
                    let mut o = Opened {
                        context: true,
                        ..Opened::default()
                    };
                    if fixed {
                        spaces.push(outer);
                        o.transforms += 1;
                        o.spaces += 1;
                    }
                    if !sc.transform.is_identity() {
                        backend.push_transform(&sc.transform);
                        spaces.push(outer.child(&sc.transform, &root_viewport));
                        o.transforms += 1;
                        o.spaces += 1;
                    }
                    if sc.opacity < 1.0
                        || sc.blend_mode != ferrite_paint::BlendMode::Normal
                        || !sc.filters.is_empty()
                    {
                        backend.push_group(sc.bounds, sc.opacity, sc.blend_mode, &sc.filters);
                        o.group = true;
                    }
                    opened.push(o);
                    contexts_open += 1;
                }
                DisplayItem::PushScrollFrame {
                    id, clip, offset, ..
                } => {
                    if clip.intersection(&space.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    let off = scroll_offsets.get(id).copied().unwrap_or(*offset);
                    let t = Transform2D::translation(-off.x, -off.y);
                    backend.push_clip(*clip, &CornerRadii::ZERO);
                    backend.push_transform(&t);
                    spaces.push(space.child(&t, &root_viewport));
                    opened.push(Opened {
                        clip: true,
                        transforms: 1,
                        spaces: 1,
                        context: true,
                        ..Opened::default()
                    });
                    contexts_open += 1;
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame => {
                    if let Some(o) = opened.pop() {
                        Self::close(o, backend, &mut spaces, &mut contexts_open);
                    }
                }
                leaf => {
                    let Some(bounds) = leaf.paint_bounds() else {
                        i += 1;
                        continue;
                    };
                    if !bounds.is_finite() || bounds.intersection(&space.viewport).is_none() {
                        stats.items_culled += 1;
                        i += 1;
                        continue;
                    }
                    if leaf_supported(leaf, &caps) {
                        Self::draw_leaf(leaf, images, backend);
                        stats.items_drawn += 1;
                    } else {
                        self.draw_fallback(
                            items, i, i, bounds, &space, scale, images, backend, fallback,
                            &mut stats,
                        );
                    }
                }
            }
            i += 1;
        }

        // Close anything left open by an unbalanced list.
        while let Some(o) = opened.pop() {
            Self::close(o, backend, &mut spaces, &mut contexts_open);
        }

        backend.end_frame();
        self.cache.end_frame();
        stats
    }

    /// Undo what a push did (see [`Opened`]).
    fn close<C: Compositor + ?Sized>(
        o: Opened,
        backend: &mut C,
        spaces: &mut Vec<Space>,
        contexts_open: &mut usize,
    ) {
        if o.group {
            backend.pop_group();
        }
        for _ in 0..o.transforms {
            backend.pop_transform();
        }
        if o.clip {
            backend.pop_clip();
        }
        // The root space is never popped.
        let keep = spaces.len().saturating_sub(usize::from(o.spaces)).max(1);
        spaces.truncate(keep);
        if o.context {
            *contexts_open = contexts_open.saturating_sub(1);
        }
    }

    fn draw_leaf<C: Compositor + ?Sized>(
        item: &DisplayItem,
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        backend: &mut C,
    ) {
        match item {
            DisplayItem::Rect { rect, radii, color } => backend.fill_rect(*rect, radii, *color),
            DisplayItem::Border(b) => {
                if b.sides()
                    .iter()
                    .any(|s| s.style != BorderStyle::None && s.width > 0.0)
                {
                    backend.draw_border(b)
                }
            }
            DisplayItem::LinearGradient(g) => backend.draw_linear_gradient(g),
            DisplayItem::RadialGradient(g) => backend.draw_radial_gradient(g),
            DisplayItem::ConicGradient(g) => backend.draw_conic_gradient(g),
            DisplayItem::BoxShadow(s) => backend.draw_box_shadow(s),
            DisplayItem::Text(run) => backend.draw_glyphs(run),
            DisplayItem::Image {
                rect,
                clip,
                radii,
                image,
                rendering,
            } => {
                if let Some(data) = images.get(image) {
                    backend.draw_image(*image, data, *rect, *clip, radii, *rendering);
                }
            }
            _ => {}
        }
    }

    /// Rasterize `items[start..=end]` (in `space`) into a cached layer
    /// covering `extent ∩ viewport` (grown to [`LAYER_GRID`]) and draw it.
    #[allow(clippy::too_many_arguments)]
    fn draw_fallback<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        items: &[DisplayItem],
        start: usize,
        end: usize,
        extent: Rect,
        space: &Space,
        scale: f32,
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        backend: &mut C,
        fallback: &mut F,
        stats: &mut CompositeStats,
    ) {
        let end_incl = end.min(items.len().saturating_sub(1));
        let Some(range) = items.get(start..=end_incl) else {
            return;
        };
        // Device scale of the current space: CSS scale × any axis-aligned
        // scale already pushed on the backend.
        let current = space.to_root;
        let space_scale = current.a.abs().max(current.d.abs()).max(f32::EPSILON);
        let mut layer_scale = scale * space_scale;
        let Some(bounds) = layer_bounds(&extent, &space.viewport, layer_scale) else {
            return;
        };
        let longest = bounds.width().max(bounds.height()) * layer_scale;
        if longest > MAX_LAYER_EDGE {
            layer_scale *= MAX_LAYER_EDGE / longest;
        }
        if !(layer_scale.is_finite() && layer_scale > 0.0) {
            return;
        }
        let stable_id = match range.first() {
            Some(DisplayItem::PushStackingContext(sc)) => sc.id,
            _ => start as u64,
        };
        let bits = |r: &Rect| {
            [
                r.origin.x.to_bits() as u64,
                r.origin.y.to_bits() as u64,
                r.size.width.to_bits() as u64,
                r.size.height.to_bits() as u64,
            ]
        };
        let b = bits(&bounds);
        let content_hash = hash_items(
            range,
            &[
                layer_scale.to_bits() as u64,
                b[0],
                b[1],
                b[2],
                b[3],
                stable_id,
            ],
        );
        let layer_id = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (stable_id, start).hash(&mut h);
            h.finish()
        };
        let frame = self.cache.frame;
        let reuse = self
            .cache
            .entries
            .get_mut(&layer_id)
            .filter(|e| e.content_hash == content_hash)
            .map(|e| {
                e.last_used = frame;
                e.layer.clone()
            });
        let layer = match reuse {
            Some(l) => {
                stats.layers_reused += 1;
                l
            }
            None => {
                let Some(mut l) =
                    fallback.rasterize(range, images, &Transform2D::IDENTITY, bounds, layer_scale)
                else {
                    return;
                };
                l.content_hash = content_hash;
                stats.layers_rasterized += 1;
                self.cache.entries.insert(
                    layer_id,
                    CachedLayer {
                        content_hash,
                        layer: l.clone(),
                        last_used: frame,
                    },
                );
                l
            }
        };
        backend.draw_layer(layer_id, &layer, bounds, 1.0);
        stats.items_drawn += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use ferrite_gfx::{Color, Size};
    use ferrite_paint::{
        BlendMode, Border, BoxShadow, ConicGradient, GlyphRun, ImageData, ImageKey, ImageRendering,
        LinearGradient, RadialGradient,
    };

    #[derive(Default)]
    struct Recorder {
        caps: Option<Capabilities>,
        log: Vec<String>,
    }

    impl Compositor for Recorder {
        fn capabilities(&self) -> Capabilities {
            self.caps.unwrap_or(Capabilities::ALL)
        }
        fn begin_frame(&mut self, _p: &FrameParams) {}
        fn end_frame(&mut self) {}
        fn fill_rect(&mut self, rect: Rect, _r: &CornerRadii, _c: Color) {
            self.log.push(format!("rect {}", rect.x()));
        }
        fn draw_border(&mut self, _b: &Border) {
            self.log.push("border".into());
        }
        fn draw_linear_gradient(&mut self, _g: &LinearGradient) {}
        fn draw_radial_gradient(&mut self, _g: &RadialGradient) {
            self.log.push("radial".into());
        }
        fn draw_conic_gradient(&mut self, _g: &ConicGradient) {}
        fn draw_box_shadow(&mut self, _s: &BoxShadow) {}
        fn draw_glyphs(&mut self, _r: &GlyphRun) {}
        fn draw_image(
            &mut self,
            _k: ImageKey,
            _i: &Arc<ImageData>,
            _r: Rect,
            _c: Rect,
            _ra: &CornerRadii,
            _re: ImageRendering,
        ) {
        }
        fn push_clip(&mut self, _r: Rect, _ra: &CornerRadii) {
            self.log.push("clip".into());
        }
        fn pop_clip(&mut self) {
            self.log.push("/clip".into());
        }
        fn push_transform(&mut self, _t: &Transform2D) {
            self.log.push("xf".into());
        }
        fn pop_transform(&mut self) {
            self.log.push("/xf".into());
        }
        fn push_group(&mut self, _b: Rect, _o: f32, _bl: BlendMode, _f: &[Filter]) {
            self.log.push("group".into());
        }
        fn pop_group(&mut self) {
            self.log.push("/group".into());
        }
        fn draw_layer(&mut self, _id: u64, _l: &RasterLayer, d: Rect, _o: f32) {
            self.log.push(format!("layer {} {}", d.x(), d.width()));
        }
    }

    struct CountingRaster(u32);
    impl FallbackRasterizer for CountingRaster {
        fn rasterize(
            &mut self,
            _items: &[DisplayItem],
            _images: &std::collections::BTreeMap<ImageKey, Arc<ImageData>>,
            _t: &Transform2D,
            bounds: Rect,
            scale: f32,
        ) -> Option<RasterLayer> {
            self.0 += 1;
            let w = (bounds.width() * scale) as u32;
            let h = (bounds.height() * scale) as u32;
            Some(RasterLayer {
                width: w,
                height: h,
                pixels: Arc::new(vec![0; (w * h * 4) as usize]),
                scale,
                content_hash: 0,
            })
        }
    }

    fn params() -> FrameParams {
        FrameParams {
            viewport: Rect::new(0.0, 0.0, 100.0, 100.0),
            scale: 1.0,
            clear_color: Color::WHITE,
        }
    }

    fn rect(x: f32) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(x, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        }
    }

    #[test]
    fn culls_offscreen_and_draws_visible() {
        let mut dl = DisplayList::new(Size::new(1000.0, 1000.0), Color::WHITE);
        dl.push(rect(0.0));
        dl.push(rect(500.0));
        let mut r = Recorder::default();
        let stats = Driver::new().composite(
            &dl,
            &params(),
            &HashMap::new(),
            &mut r,
            &mut CountingRaster(0),
        );
        assert_eq!(r.log, vec!["rect 0"]);
        assert_eq!(stats.items_culled, 1);
    }

    /// Fuzz regression `compositor_display_list/driver-nonfinite-viewport`:
    /// a NaN viewport must draw nothing instead of culling nothing.
    #[test]
    fn nonfinite_viewport_draws_nothing() {
        let mut dl = DisplayList::new(Size::new(1000.0, 1000.0), Color::WHITE);
        dl.push(rect(0.0));
        dl.push(rect(500.0));
        for viewport in [
            Rect::new(f32::NAN, 0.0, 100.0, 100.0),
            Rect::new(0.0, 0.0, f32::INFINITY, 100.0),
        ] {
            let mut r = Recorder::default();
            let mut raster = CountingRaster(0);
            let p = FrameParams {
                viewport,
                ..params()
            };
            Driver::new().composite(&dl, &p, &HashMap::new(), &mut r, &mut raster);
            assert!(r.log.iter().all(|l| !l.starts_with("rect")), "{:?}", r.log);
            assert_eq!(raster.0, 0);
        }
    }

    #[test]
    fn rotated_context_falls_back_and_is_cached() {
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        dl.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(0.0, 0.0, 20.0, 20.0),
            transform: Transform2D::rotation(0.5),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: vec![],
            id: 7,
            fixed: false,
        }));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStackingContext);
        dl.push(rect(50.0));
        let caps = Capabilities {
            non_axis_aligned_transforms: false,
            ..Capabilities::ALL
        };
        let mut driver = Driver::new();
        let mut raster = CountingRaster(0);
        for _ in 0..3 {
            let mut r = Recorder {
                caps: Some(caps),
                ..Default::default()
            };
            driver.composite(&dl, &params(), &HashMap::new(), &mut r, &mut raster);
            assert!(r.log[0].starts_with("layer"), "{:?}", r.log);
            assert_eq!(r.log[1], "rect 50");
        }
        assert_eq!(raster.0, 1, "layer rasterized once then reused");
    }

    #[test]
    fn scroll_frame_uses_override() {
        let mut dl = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        dl.push(DisplayItem::PushScrollFrame {
            id: ScrollId(1),
            clip: Rect::new(0.0, 0.0, 100.0, 100.0),
            content_size: Size::new(100.0, 1000.0),
            offset: Point::ZERO,
        });
        dl.push(DisplayItem::Rect {
            rect: Rect::new(0.0, 500.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        });
        dl.push(DisplayItem::PopScrollFrame);
        let mut r = Recorder::default();
        Driver::new().composite(
            &dl,
            &params(),
            &HashMap::new(),
            &mut r,
            &mut CountingRaster(0),
        );
        assert_eq!(
            r.log,
            vec!["clip", "xf", "/xf", "/clip"],
            "culled when not scrolled"
        );
        let mut r = Recorder::default();
        let mut offs = HashMap::new();
        offs.insert(ScrollId(1), Point::new(0.0, 450.0));
        Driver::new().composite(&dl, &params(), &offs, &mut r, &mut CountingRaster(0));
        assert_eq!(r.log, vec!["clip", "xf", "rect 0", "/xf", "/clip"]);
    }
}
