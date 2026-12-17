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
//! - offsetting sticky frames (`PushStickyFrame`, CSS Position 3 §3.4) for the
//!   current root and nested scroll offsets ([`sticky_offset`]), so sticky
//!   boxes stick without a new display list,
//! - clip paths (`PushClipPath`, CSS Masking 1 §5): rectangles and rounded
//!   rectangles become ordinary clips ([`clip_path_as_rounded_rect`]), other
//!   paths are clipped natively with `path_clips` or rasterized into a
//!   fallback layer,
//! - text clips (`PushTextClip`, `background-clip: text`, CSS Backgrounds 4
//!   §2.1): clipped natively with `text_clips`, otherwise the whole range is
//!   rasterized into a fallback layer by the software backend (which clips
//!   to glyph coverage),
//! - isolation (`StackingContext::isolate`, CSS Compositing 1 §3.4): an
//!   isolated context with a blend mode inside becomes a compositing group
//!   (or a fallback layer, on backends without blend modes), and on those
//!   backends a context with a blend mode gets a layer that also holds
//!   the backdrop it blends with ([`backdrop`]),
//! - deciding, per item / per structural range, whether the backend can draw it
//!   natively or whether it must be rasterized by the software backend into a
//!   cached [`RasterLayer`] (the "GPUI-native vs software-fallback split"),
//! - caching those layers across frames, keyed by content hash, so unchanged
//!   fallback content is never re-rasterized (layer bounds are snapped to a
//!   coarse grid so that scrolling does not change them every frame). A
//!   fallback range is rasterized with its sticky frames and scroll frames
//!   resolved for the current scroll position (`resolve_range`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use ferrite_gfx::{CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::display_list::ClipPath;
use ferrite_paint::{
    BlendMode, BorderSide, BorderStyle, DisplayItem, DisplayList, ExtendMode, Filter, ImageData,
    ImageKey, ImageRendering, ScrollId, StackingContext,
};

use crate::backend::{Capabilities, Compositor, FallbackRasterizer, FrameParams, RasterLayer};
use crate::software::work::{self, LAYER_CAP, UNITS_PER_MS};

mod backdrop;
mod budget;
mod clip_path;
mod content_hash;
mod sticky;

use backdrop::Group;
use budget::{Meter, fade_item, predict_range};
pub use clip_path::clip_path_as_rounded_rect;
use content_hash::hash_items;
pub use sticky::sticky_offset;
use sticky::{OpenScroll, Shift, StickyEnv};

/// Largest fallback layer edge in device pixels; bigger layers are rasterized
/// at a reduced scale (blurrier but bounded memory).
pub const MAX_LAYER_EDGE: f32 = 8192.0;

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
    /// What the fallback layers this frame cost, in
    /// [`software::work`](crate::software::work) units (reused layers count
    /// what they cost when rasterized): the frame's share of
    /// [`FRAME_BUDGET`].
    pub fallback_work: u64,
    /// Device pixels of the fallback layers this frame, reused or not.
    pub fallback_pixels: u64,
    /// Ranges (clips, stacking contexts, leaves) drawn in a simpler form
    /// than the display list asks for, because the frame's budget was spent
    /// ([`FRAME_BUDGET`], [`FRAME_LAYER_PIXELS`]) or one layer alone would
    /// have exceeded [`LAYER_CAP`].
    pub degraded: u32,
}

/// What the fallback layers of one frame may cost together, in
/// [`software::work`](crate::software::work) units: 1,000 ms on the machine
/// the weights come from. It exists against hostile lists only: an honest
/// page needs a fraction of it (`tests/honest_html.rs` measures real pages
/// at 1280x800, 1512x860, 1920x1080 and 2560x1440 at scale 2; the costliest
/// needs about a seventh), and is never simplified. A layer is admitted when
/// its predicted cost fits what is left (the prediction counts what is in
/// the range, [`budget::predict_range`]), and what it really cost is
/// charged when that is more. A layer found in the cache is charged what it
/// cost when it was made, so a page does not change look as layers come and
/// go. Past the budget the remaining ranges are drawn natively in a simple
/// form ([`CompositeStats::degraded`]): opacity stays, clips become square,
/// filters are left out, gradients are coarser and images sampled cheaply.
/// Together with [`LAYER_CAP`] (one layer's cap, fixed, whatever the other
/// layers cost, so that the cache keys on content alone) a list keeps the
/// thread busy for about this long per frame and not much longer, however
/// it is built.
pub const FRAME_BUDGET: u64 = 1_000 * UNITS_PER_MS;

/// Most device pixels of fallback layers one frame may hold together
/// (reused layers count): 96 Mpx, 384 MiB of RGBA. An honest page at the
/// largest window (2560x1440 at scale 2: 14.7 Mpx for one full-window
/// layer) holds a third of that at most (`tests/honest_html.rs`).
pub const FRAME_LAYER_PIXELS: u64 = 96 << 20;

/// What the cache holds for a layer id and the content hash it was made
/// from.
struct CachedLayer {
    content_hash: u64,
    /// The layer, or `None`: rasterizing it lost content to the hard stop of
    /// [`LAYER_CAP`], and the range is drawn natively in its simple form
    /// instead (remembered, so the attempt is not repeated every frame).
    layer: Option<RasterLayer>,
    last_used: u64,
    /// What it cost, in work units, charged to every frame that shows it.
    work: u64,
}

impl CachedLayer {
    fn bytes(&self) -> usize {
        self.layer.as_ref().map_or(0, |l| l.pixels.len())
    }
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
            max_bytes: 512 * 1024 * 1024,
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
        self.entries.values().map(CachedLayer::bytes).sum()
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
                .map(|(k, e)| (e.last_used, *k, e.bytes()))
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
    /// A stacking context, scroll frame or sticky frame (fixed contexts are
    /// only honoured outside of these).
    context: bool,
    /// A scroll frame: an entry of the walk's open-scroll stack.
    scroll: bool,
    /// A context drawn in its simple form whose opacity is part of the
    /// walk's `fade`.
    faded: bool,
}

/// A coordinate space while walking: the transform to root (page) space and
/// the viewport expressed in this space (for culling and layer bounds).
#[derive(Clone, Copy)]
struct Space {
    to_root: Transform2D,
    viewport: Rect,
    /// The root scroll offset that sticky frames of the root viewport
    /// measure against: the scroll position, or zero inside fixed content
    /// (the viewport's own space, which does not scroll).
    sticky_scroll: Point,
}

impl Space {
    /// The space `transform` (local → `self`) establishes.
    fn child(&self, transform: &Transform2D, root_viewport: &Rect) -> Space {
        let to_root = transform.then(&self.to_root);
        let viewport = to_root
            .inverse()
            .map(|inv| inv.outer_rect(root_viewport))
            .unwrap_or(*root_viewport);
        Space {
            to_root,
            viewport,
            sticky_scroll: self.sticky_scroll,
        }
    }
}

/// What a structural range holds that changes how it is composited.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RangeInfo {
    /// Sticky frames inside may move its content within this box of
    /// offsets (in the range's inner space); `None` when there are none, or
    /// their geometry is not finite.
    shift: Option<Shift>,
    /// A sticky frame is inside.
    sticky: bool,
    /// A stacking context with a blend mode is inside (at any depth).
    blends: bool,
}

impl RangeInfo {
    fn merge(&mut self, o: RangeInfo) {
        self.shift = match (self.shift, o.shift) {
            (Some(a), Some(b)) => Some(a.either(b)),
            (a, b) => a.or(b),
        };
        self.sticky |= o.sticky;
        self.blends |= o.blends;
    }
}

/// The pairing of a list's pushes and pops, plus the [`RangeInfo`] of the
/// (few) ranges that hold sticky frames or blend modes.
struct Structure {
    /// For every push item, the index of its matching pop (`items.len()` if
    /// unclosed); `usize::MAX` elsewhere.
    pops: Vec<usize>,
    info: HashMap<usize, RangeInfo>,
}

impl Structure {
    fn new(items: &[DisplayItem]) -> Self {
        let mut pops = vec![usize::MAX; items.len()];
        let mut info: HashMap<usize, RangeInfo> = HashMap::new();
        // Open pushes, with what their content holds so far.
        let mut stack: Vec<(usize, RangeInfo)> = Vec::new();
        let close = |open: usize,
                     inner: RangeInfo,
                     parent: Option<&mut (usize, RangeInfo)>,
                     info: &mut HashMap<usize, RangeInfo>| {
            if inner != RangeInfo::default() {
                info.insert(open, inner);
            }
            // What the whole range adds to its parent's content.
            let mut out = inner;
            match items.get(open) {
                Some(DisplayItem::PushStackingContext(sc)) => {
                    out.blends |= sc.blend_mode != BlendMode::Normal;
                    out.shift = inner
                        .shift
                        .map(|s| s.through(&sc.transform))
                        .filter(Shift::is_finite);
                }
                Some(DisplayItem::PushStickyFrame(sf)) => {
                    out.sticky = true;
                    out.shift = match Shift::of_sticky(sf) {
                        Some(own) => Some(own.plus(inner.shift.unwrap_or(Shift::ZERO))),
                        None => inner.shift,
                    }
                    .filter(Shift::is_finite);
                }
                _ => {}
            }
            if let Some((_, p)) = parent {
                p.merge(out);
            }
        };
        for (i, item) in items.iter().enumerate() {
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. }
                | DisplayItem::PushStackingContext(_)
                | DisplayItem::PushScrollFrame { .. }
                | DisplayItem::PushStickyFrame(_) => {
                    stack.push((i, RangeInfo::default()));
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
                    if let Some((open, inner)) = stack.pop() {
                        pops[open] = i;
                        close(open, inner, stack.last_mut(), &mut info);
                    }
                }
                _ => {}
            }
        }
        while let Some((open, inner)) = stack.pop() {
            pops[open] = items.len();
            close(open, inner, stack.last_mut(), &mut info);
        }
        Structure { pops, info }
    }

    fn info(&self, i: usize) -> RangeInfo {
        self.info.get(&i).copied().unwrap_or_default()
    }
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
/// `blends`: a blend mode is used inside it, so `isolate` needs a group.
fn stacking_supported(sc: &StackingContext, caps: &Capabilities, blends: bool) -> bool {
    let t = &sc.transform;
    let transform_ok = t.is_translation()
        || (t.is_axis_aligned() && caps.scale_transforms)
        || caps.non_axis_aligned_transforms;
    let opacity_ok = sc.opacity >= 1.0 || caps.group_opacity;
    let blend_ok = sc.blend_mode == BlendMode::Normal || caps.blend_modes;
    let filters_ok = sc.filters.is_empty() || caps.filters;
    // An isolated group only matters to blend modes inside it; a backend
    // that cannot blend has the whole context rasterized (the software
    // backend isolates its fallback layer's content).
    let isolation_ok = !(sc.isolate && blends) || caps.blend_modes;
    transform_ok && opacity_ok && blend_ok && filters_ok && isolation_ok
}

/// Whether a stacking context opens a compositing group: an effect that
/// needs one, or isolation with a blend mode inside (CSS Compositing 1
/// §3.4: without one, an isolated group looks exactly like its content).
fn needs_group(sc: &StackingContext, blends: bool) -> bool {
    sc.opacity < 1.0
        || (sc.isolate && blends)
        || sc.blend_mode != BlendMode::Normal
        || !sc.filters.is_empty()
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
/// Isolation is not considered (it depends on the content); see
/// [`ListIndex::is_stacking_context_native`].
pub fn is_stacking_context_native(sc: &StackingContext, caps: &Capabilities) -> bool {
    stacking_supported(sc, caps, false)
}

/// Whether a clip with `radii` is applied by the backend (`false`: the clipped
/// range becomes one fallback layer).
pub fn is_clip_native(radii: &CornerRadii, caps: &Capabilities) -> bool {
    !needs_rounded(radii) || caps.rounded_clips
}

/// Whether a backend with `caps` clips to `path` itself (with its own
/// path clips, or as an ordinary clip when the path is a rectangle or a
/// rounded rectangle, see [`clip_path_as_rounded_rect`]); `false`: the
/// clipped range becomes one fallback layer, unless it holds a single
/// image or fill ([`fold_rounded_clip`]).
pub fn is_clip_path_native(path: &ClipPath, caps: &Capabilities) -> bool {
    match clip_path_as_rounded_rect(path) {
        Some((_, radii)) => is_clip_native(&radii, caps),
        None => caps.path_clips,
    }
}

/// What a stacking context may paint, in its parent's space: its bounds grown
/// by the reach of its filters ([`filter_reach`]), mapped through its
/// transform. This is the extent the driver culls with and rasterizes
/// fallback layers for (grown further when sticky frames inside can move
/// content, see [`ListIndex::stacking_context_extent`]).
pub fn stacking_context_extent(sc: &StackingContext) -> Rect {
    context_extent(sc, None)
}

/// A stacking context's bounds once sticky frames inside moved its content
/// by up to `shift`.
fn context_bounds(sc: &StackingContext, shift: Option<Shift>) -> Rect {
    match shift {
        Some(s) if !sc.bounds.is_empty() => s.grow(&sc.bounds),
        _ => sc.bounds,
    }
}

/// [`stacking_context_extent`] with the content moved by up to `shift`.
fn context_extent(sc: &StackingContext, shift: Option<Shift>) -> Rect {
    sc.transform
        .outer_rect(&filter_reach(&context_bounds(sc, shift), &sc.filters))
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

/// A rounded clip whose whole content is one image or solid fill, as that
/// single item with the clip's corner radii, when that is exactly
/// equivalent: `range` is `[PushClip, leaf, pop]` (or a `PushClipPath`
/// whose path is a rounded rectangle, such as `clip-path: circle()`), the
/// leaf has square corners and covers the clip rectangle (a fill may extend
/// beyond it; an image must fill it exactly, since its radii round its own
/// destination). Backends without rounded clips then draw it natively
/// instead of rasterizing a fallback layer (avatars, thumbnails, rounded
/// cards).
pub fn fold_rounded_clip(range: &[DisplayItem]) -> Option<DisplayItem> {
    let [push, leaf, pop] = range else {
        return None;
    };
    let (r, radii) = match push {
        DisplayItem::PushClip { rect, radii } => (*rect, *radii),
        // A clip path that is a rounded rectangle is that clip.
        DisplayItem::PushClipPath(path) => clip_path_as_rounded_rect(path)?,
        _ => return None,
    };
    let (r, radii) = (&r, &radii);
    if !matches!(
        pop,
        DisplayItem::PopClip | DisplayItem::PopStackingContext | DisplayItem::PopScrollFrame
    ) || !r.is_finite()
        || r.is_empty()
        || radii.is_zero()
    {
        return None;
    }
    let covers = |outer: &Rect| {
        outer.min_x() <= r.min_x()
            && outer.min_y() <= r.min_y()
            && outer.max_x() >= r.max_x()
            && outer.max_y() >= r.max_y()
    };
    let same = |a: &Rect| {
        const EPS: f32 = 1e-3;
        (a.min_x() - r.min_x()).abs() <= EPS
            && (a.min_y() - r.min_y()).abs() <= EPS
            && (a.max_x() - r.max_x()).abs() <= EPS
            && (a.max_y() - r.max_y()).abs() <= EPS
    };
    match leaf {
        DisplayItem::Rect {
            rect,
            radii: own,
            color,
        } if own.is_zero() && covers(rect) => Some(DisplayItem::Rect {
            rect: *r,
            radii: *radii,
            color: *color,
        }),
        DisplayItem::Image {
            rect,
            clip,
            radii: own,
            image,
            rendering,
        } if own.is_zero() && covers(clip) && same(rect) => Some(DisplayItem::Image {
            rect: *rect,
            clip: *rect,
            radii: *radii,
            image: *image,
            rendering: *rendering,
        }),
        _ => None,
    }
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
/// contexts, whose extent moves with the scroll offset, sticky frames,
/// whose content moves with it, and stray pops) end the open span and
/// belong to none, so the walk always visits them. Stacking contexts with
/// sticky frames inside are culled by their bounds grown by how far those
/// can move.
pub struct ListIndex {
    structure: Structure,
    /// `span id + 1` for items that start a span, 0 elsewhere.
    span_at: Vec<u32>,
    spans: Vec<Span>,
}

impl ListIndex {
    pub fn new(items: &[DisplayItem]) -> Self {
        let structure = Structure::new(items);
        let pops = &structure.pops;
        let mut index = ListIndex {
            span_at: vec![0; items.len()],
            spans: Vec::new(),
            structure: Structure {
                pops: Vec::new(),
                info: HashMap::new(),
            },
        };
        // One open span per nesting level, and whether each nested level is a
        // stacking context or scroll frame.
        let mut levels: Vec<Option<OpenSpan>> = vec![None];
        let mut contexts: Vec<bool> = Vec::new();
        let mut contexts_open = 0usize;
        for (i, item) in items.iter().enumerate() {
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. }
                | DisplayItem::PushStackingContext(_)
                | DisplayItem::PushScrollFrame { .. }
                | DisplayItem::PushStickyFrame(_) => {
                    let end = pops
                        .get(i)
                        .map_or(items.len(), |&p| p.saturating_add(1))
                        .min(items.len());
                    let (extent, is_context) = match item {
                        DisplayItem::PushClip { rect, .. } => (Some(*rect), false),
                        DisplayItem::PushStackingContext(sc) => (
                            (!(sc.fixed && contexts_open == 0))
                                .then(|| context_extent(sc, structure.info(i).shift)),
                            true,
                        ),
                        DisplayItem::PushScrollFrame { clip, .. } => (Some(*clip), true),
                        DisplayItem::PushClipPath(path) => (Some(path.bounds), false),
                        DisplayItem::PushTextClip { bounds, .. } => (Some(*bounds), false),
                        // Sticky content moves with every scroll (CSS
                        // Position 3 §3.4) and its extent is not known
                        // statically; what it holds is culled inside.
                        DisplayItem::PushStickyFrame(_) => (None, true),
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
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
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
        index.structure = structure;
        index
    }

    /// Number of spans (for tests and statistics).
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    /// For every push item, the index of its matching pop (`items.len()`
    /// when unclosed); `usize::MAX` for other items.
    pub fn pops(&self) -> &[usize] {
        &self.structure.pops
    }

    /// The extent the driver culls the stacking context at `index` (the
    /// `PushStackingContext` item `sc`) by and sizes its fallback layer to:
    /// [`stacking_context_extent`], grown by how far sticky frames inside
    /// can move its content.
    pub fn stacking_context_extent(&self, index: usize, sc: &StackingContext) -> Rect {
        context_extent(sc, self.structure.info(index).shift)
    }

    /// Whether the stacking context at `index` (the `PushStackingContext`
    /// item `sc`) is expressed with backend primitives on a backend with
    /// `caps`: [`is_stacking_context_native`], except that an isolated
    /// context with a blend mode inside needs `blend_modes`.
    pub fn is_stacking_context_native(
        &self,
        index: usize,
        sc: &StackingContext,
        caps: &Capabilities,
    ) -> bool {
        stacking_supported(sc, caps, self.structure.info(index).blends)
    }

    /// Add the entry `start..end` with culling extent `extent` to a level's
    /// open span. An entry without a static extent (`None`) ends the open
    /// span and belongs to none, so the walk always visits it.
    fn add_entry(
        &mut self,
        level: &mut Option<OpenSpan>,
        start: usize,
        end: usize,
        extent: Option<Rect>,
    ) {
        let Some(extent) = extent else {
            if let Some(open) = level.take() {
                self.close(open);
            }
            return;
        };
        let span = level.get_or_insert(OpenSpan {
            start,
            end,
            entries: 0,
            bounds: Rect::ZERO,
        });
        span.end = end;
        span.entries += 1;
        // Non-finite and empty extents are always culled: they add nothing.
        if extent.is_finite() && !extent.is_empty() {
            span.bounds = span.bounds.union(&extent);
        }
        if span.entries >= SPAN_ENTRIES
            && let Some(full) = level.take()
        {
            self.close(full);
        }
    }

    fn close(&mut self, span: OpenSpan) {
        if span.entries < 2 || !span.bounds.is_finite() {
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

/// Bounds of the stacking contexts that stand in for resolved sticky
/// frames: they must never cull the content they hold.
const UNBOUNDED: Rect = Rect::new(-1.0e9, -1.0e9, 2.0e9, 2.0e9);

/// `range` as the fallback rasterizer must see it this frame: each sticky
/// frame becomes a pass-through stacking context translated by its current
/// offset (CSS Position 3 §3.4), and each scroll frame the UI overrides gets
/// the override as its offset. The layer driver knows neither the page's
/// scroll position nor the overrides, and the layer cache then keys on the
/// resolved content. Fixed contexts the walk would pin to the viewport
/// (`env.fixed_scroll`; CSS Position 3 §2.3, CSS Backgrounds 3 §2.5) become
/// ones translated by the root scroll offset, for the same reason.
/// Borrowed unchanged when there is nothing to resolve (`sticky`: the range
/// holds a sticky frame).
fn resolve_range<'r>(
    range: &'r [DisplayItem],
    env: &StickyEnv<'_>,
    sticky: bool,
) -> Cow<'r, [DisplayItem]> {
    let overridden = |item: &DisplayItem| {
        matches!(item, DisplayItem::PushScrollFrame { id, offset, .. }
            if env.overrides.get(id).is_some_and(|o| o != offset))
    };
    let pin = env.fixed_scroll.filter(|_| {
        range
            .iter()
            .any(|i| matches!(i, DisplayItem::PushStackingContext(sc) if sc.fixed))
    });
    if !sticky && pin.is_none() && (env.overrides.is_empty() || !range.iter().any(overridden)) {
        return Cow::Borrowed(range);
    }
    let mut out = Vec::with_capacity(range.len());
    // Scroll frames open inside the range, and for each open push whether
    // it is a scroll frame and whether it is a stacking context, scroll
    // frame or sticky frame (pops close whatever is innermost, as in the
    // walk).
    let mut inner: Vec<OpenScroll> = Vec::new();
    let mut kinds: Vec<(bool, bool)> = Vec::new();
    let mut contexts = 0usize;
    for item in range {
        match item {
            DisplayItem::PushScrollFrame {
                id,
                clip,
                content_size,
                offset,
            } => {
                let off = env.overrides.get(id).copied().unwrap_or(*offset);
                inner.push(OpenScroll {
                    id: *id,
                    offset: off,
                    clip: *clip,
                });
                kinds.push((true, true));
                contexts += 1;
                out.push(DisplayItem::PushScrollFrame {
                    id: *id,
                    clip: *clip,
                    content_size: *content_size,
                    offset: off,
                });
            }
            DisplayItem::PushStickyFrame(sf) => {
                let shift = env.offset(sf, &inner);
                kinds.push((false, true));
                contexts += 1;
                out.push(DisplayItem::PushStackingContext(StackingContext {
                    bounds: UNBOUNDED,
                    transform: Transform2D::translation(shift.x, shift.y),
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    filters: Vec::new(),
                    id: sf.id,
                    isolate: false,
                    fixed: false,
                }));
            }
            DisplayItem::PushStackingContext(sc) => {
                let pinned = if sc.fixed && contexts == 0 { pin } else { None };
                kinds.push((false, true));
                contexts += 1;
                out.push(match pinned {
                    Some(scroll) => DisplayItem::PushStackingContext(StackingContext {
                        transform: sc
                            .transform
                            .then(&Transform2D::translation(scroll.x, scroll.y)),
                        fixed: false,
                        ..sc.clone()
                    }),
                    None => item.clone(),
                });
            }
            DisplayItem::PushClip { .. }
            | DisplayItem::PushClipPath(_)
            | DisplayItem::PushTextClip { .. } => {
                kinds.push((false, false));
                out.push(item.clone());
            }
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame
            | DisplayItem::PopStickyFrame => {
                if let Some((scroll, context)) = kinds.pop() {
                    if scroll {
                        inner.pop();
                    }
                    if context {
                        contexts = contexts.saturating_sub(1);
                    }
                }
                out.push(item.clone());
            }
            leaf => out.push(leaf.clone()),
        }
    }
    Cow::Owned(out)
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

/// The geometry of the fallback layer for content with `extent` in `space`:
/// its bounds (CSS px of the space) and the device scale it is rasterized at
/// (reduced when it would be wider than [`MAX_LAYER_EDGE`]).
fn layer_geometry(extent: &Rect, space: &Space, scale: f32) -> Option<(Rect, f32)> {
    let current = space.to_root;
    let space_scale = current.a.abs().max(current.d.abs()).max(f32::EPSILON);
    let mut layer_scale = scale * space_scale;
    let bounds = layer_bounds(extent, &space.viewport, layer_scale)?;
    let longest = bounds.width().max(bounds.height()) * layer_scale;
    if longest > MAX_LAYER_EDGE {
        layer_scale *= MAX_LAYER_EDGE / longest;
    }
    (layer_scale.is_finite() && layer_scale > 0.0).then_some((bounds, layer_scale))
}

/// The nearest thing the backend draws itself to a leaf it cannot: a
/// gradient as its average color, a border in the color of its first side,
/// elliptical corners as circular ones. `None`: nothing.
fn simple_leaf(item: &DisplayItem) -> Option<DisplayItem> {
    let circular = |r: &CornerRadii| {
        if r.is_circular() {
            return *r;
        }
        let one = |s: ferrite_gfx::Size| {
            let v = (s.width + s.height) * 0.5;
            ferrite_gfx::Size::new(v, v)
        };
        CornerRadii {
            top_left: one(r.top_left),
            top_right: one(r.top_right),
            bottom_right: one(r.bottom_right),
            bottom_left: one(r.bottom_left),
        }
    };
    let average = |stops: &[ferrite_paint::GradientStop]| {
        let n = stops.len().max(1) as f32;
        let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for s in stops {
            let c = s.color.sanitized();
            r += c.r * c.a;
            g += c.g * c.a;
            b += c.b * c.a;
            a += c.a;
        }
        let alpha = a / n;
        if a > 0.0 {
            ferrite_gfx::Color::new(r / a, g / a, b / a, alpha)
        } else {
            ferrite_gfx::Color::TRANSPARENT
        }
    };
    match item {
        DisplayItem::Rect { rect, radii, color } => Some(DisplayItem::Rect {
            rect: *rect,
            radii: circular(radii),
            color: *color,
        }),
        DisplayItem::LinearGradient(g) => Some(DisplayItem::Rect {
            rect: g.rect,
            radii: circular(&g.radii),
            color: average(&g.stops),
        }),
        DisplayItem::RadialGradient(g) => Some(DisplayItem::Rect {
            rect: g.rect,
            radii: circular(&g.radii),
            color: average(&g.stops),
        }),
        DisplayItem::ConicGradient(g) => Some(DisplayItem::Rect {
            rect: g.rect,
            radii: circular(&g.radii),
            color: average(&g.stops),
        }),
        DisplayItem::Border(b) => {
            let first = b.sides().into_iter().find(|s| side_paints(s))?;
            let side = |s: &BorderSide| {
                if side_paints(s) {
                    BorderSide {
                        style: BorderStyle::Solid,
                        color: first.color,
                        ..*s
                    }
                } else {
                    *s
                }
            };
            Some(DisplayItem::Border(ferrite_paint::Border {
                rect: b.rect,
                radii: circular(&b.radii),
                top: side(&b.top),
                right: side(&b.right),
                bottom: side(&b.bottom),
                left: side(&b.left),
            }))
        }
        DisplayItem::BoxShadow(s) => Some(DisplayItem::BoxShadow(ferrite_paint::BoxShadow {
            radii: circular(&s.radii),
            ..*s
        })),
        DisplayItem::Image {
            rect,
            clip,
            radii,
            image,
            rendering,
        } => Some(DisplayItem::Image {
            rect: *rect,
            clip: *clip,
            radii: circular(radii),
            image: *image,
            rendering: *rendering,
        }),
        _ => None,
    }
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
            &index.structure,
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
        let structure = Structure::new(items);
        self.walk(
            items,
            images,
            params,
            scroll_offsets,
            backend,
            fallback,
            &structure,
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
        structure: &Structure,
        index: Option<&ListIndex>,
    ) -> CompositeStats {
        let caps = backend.capabilities();
        let mut stats = CompositeStats::default();
        let pops = &structure.pops;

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
        // Drivers of fallback layers do not know the page's scroll position:
        // their parent resolves sticky frames before rasterizing a range
        // (`resolve_range`), so any left here stay where they were laid out.
        let page_scroll = if self.honor_fixed {
            root_viewport.origin
        } else {
            Point::ZERO
        };
        let root = Space {
            to_root: Transform2D::IDENTITY,
            viewport: root_viewport,
            sticky_scroll: page_scroll,
        };
        // The space of top-level fixed contexts: the viewport at (0,0),
        // placed at the scroll position in page space.
        let fixed_space = Space {
            to_root: Transform2D::translation(root_viewport.x(), root_viewport.y()),
            viewport: Rect {
                origin: Point::ZERO,
                size: root_viewport.size,
            },
            sticky_scroll: Point::ZERO,
        };

        // The stack of coordinate spaces, and of what each open push did on
        // the backend.
        let mut spaces: Vec<Space> = vec![root];
        let mut opened: Vec<Opened> = Vec::new();
        // Open stacking contexts, scroll frames and sticky frames.
        let mut contexts_open = 0usize;
        // Open scroll frames, and every scroll frame met so far (sticky
        // frames measure against them).
        let mut scrolls: Vec<OpenScroll> = Vec::new();
        let mut seen: HashMap<ScrollId, OpenScroll> = HashMap::new();
        // Compositing groups open on the backend, the page first: what a
        // blend mode the backend cannot do blends with (see `backdrop`).
        let mut groups: Vec<Group> = vec![Group {
            first: 0,
            space: root,
            scrolls: 0,
            root: true,
        }];

        let mut meter = Meter::new();
        // Past the budget a context the backend cannot draw is drawn
        // without its group: what its opacity does is multiplied into what
        // is drawn inside instead. The product of the opacities of the open
        // contexts drawn that way, and what it was before each.
        let mut fade = 1.0f32;
        let mut fades: Vec<f32> = Vec::new();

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
            let env = StickyEnv {
                root_scroll: space.sticky_scroll,
                viewport_size: root_viewport.size,
                open: &scrolls,
                seen: &seen,
                overrides: scroll_offsets,
                fixed_scroll: (self.honor_fixed && contexts_open == 0)
                    .then_some(root_viewport.origin),
            };
            match &items[i] {
                item @ (DisplayItem::PushClip { .. } | DisplayItem::PushClipPath(_)) => {
                    // A clip path is culled by its bounds (its static extent
                    // in the index), then handled as the rectangle or
                    // rounded rectangle it may be.
                    let clip = match item {
                        DisplayItem::PushClip { rect, radii } => Some((*rect, *radii)),
                        DisplayItem::PushClipPath(path) => {
                            if path.bounds.intersection(&space.viewport).is_none() {
                                stats.items_culled += 1;
                                i = end.saturating_add(1);
                                continue;
                            }
                            clip_path_as_rounded_rect(path)
                        }
                        _ => None,
                    };
                    let Some((rect, mut radii)) = clip else {
                        // Any other path: clipped by the backend, or the
                        // whole range rasterized with the path clip.
                        let DisplayItem::PushClipPath(path) = item else {
                            i += 1;
                            continue;
                        };
                        if caps.path_clips {
                            backend.push_clip_path(path);
                            opened.push(Opened {
                                clip: true,
                                ..Opened::default()
                            });
                        } else {
                            if self.draw_fallback(
                                items,
                                i,
                                end,
                                path.bounds,
                                &space,
                                scale,
                                images,
                                backend,
                                fallback,
                                &env,
                                structure.info(i),
                                &mut stats,
                                &mut meter,
                                Mode::fade(fade),
                            ) {
                                i = end.saturating_add(1);
                                continue;
                            }
                            // Over budget: the path is its bounding box.
                            meter.degraded(&mut stats, "clip-path clipped to its bounds");
                            backend.push_clip(path.bounds, &CornerRadii::ZERO);
                            opened.push(Opened {
                                clip: true,
                                ..Opened::default()
                            });
                        }
                        i += 1;
                        continue;
                    };
                    if rect.intersection(&space.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if needs_rounded(&radii) && !caps.rounded_clips {
                        // A rounded clip around one image or fill is that
                        // item with rounded corners: drawn natively when the
                        // backend supports the radii.
                        let folded = items
                            .get(i..=end.min(items.len().saturating_sub(1)))
                            .and_then(fold_rounded_clip)
                            .filter(|leaf| leaf_supported(leaf, &caps));
                        if let Some(leaf) = folded {
                            self.draw_leaf_faded(
                                items, i, &leaf, rect, &space, scale, images, backend, fallback,
                                &env, &mut stats, &mut meter, fade,
                            );
                            stats.items_drawn += 1;
                            i = end.saturating_add(1);
                            continue;
                        }
                        if self.draw_fallback(
                            items,
                            i,
                            end,
                            rect,
                            &space,
                            scale,
                            images,
                            backend,
                            fallback,
                            &env,
                            structure.info(i),
                            &mut stats,
                            &mut meter,
                            Mode::fade(fade),
                        ) {
                            i = end.saturating_add(1);
                            continue;
                        }
                        // Over budget: square corners, content drawn by the
                        // backend (and the clips inside decide for themselves).
                        meter.degraded(&mut stats, "rounded clip drawn square");
                        radii = CornerRadii::ZERO;
                    }
                    backend.push_clip(rect, &radii);
                    opened.push(Opened {
                        clip: true,
                        ..Opened::default()
                    });
                }
                DisplayItem::PushTextClip { runs, bounds } => {
                    // `background-clip: text`: nothing outside the glyphs'
                    // bounds shows. Clipped by the backend, or the whole
                    // range rasterized with the glyph-coverage clip.
                    if !bounds.is_finite() || bounds.intersection(&space.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if caps.text_clips {
                        backend.push_text_clip(runs, *bounds);
                        opened.push(Opened {
                            clip: true,
                            ..Opened::default()
                        });
                    } else {
                        if self.draw_fallback(
                            items,
                            i,
                            end,
                            *bounds,
                            &space,
                            scale,
                            images,
                            backend,
                            fallback,
                            &env,
                            structure.info(i),
                            &mut stats,
                            &mut meter,
                            Mode::fade(fade),
                        ) {
                            i = end.saturating_add(1);
                            continue;
                        }
                        // Over budget: the rectangle around the glyphs.
                        meter.degraded(&mut stats, "background-clip: text clipped to its bounds");
                        backend.push_clip(*bounds, &CornerRadii::ZERO);
                        opened.push(Opened {
                            clip: true,
                            ..Opened::default()
                        });
                    }
                }
                DisplayItem::PushStackingContext(sc) => {
                    let info = structure.info(i);
                    // CSS Position 3 §2.3: fixed boxes are positioned against
                    // the viewport, so they do not move with the root scroll.
                    let fixed = self.honor_fixed && sc.fixed && contexts_open == 0;
                    let outer = if fixed { fixed_space } else { space };
                    let extent = context_extent(sc, info.shift);
                    if sc.opacity <= 0.0 || extent.intersection(&outer.viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if fixed {
                        backend.push_viewport_transform(root_viewport.origin);
                    }
                    // What the backend cannot draw itself becomes a layer.
                    // Past the budget the context is drawn in a simple
                    // form: its content with the translation of its
                    // transform, no filters, and its opacity multiplied
                    // into the colors, images and layers drawn inside.
                    let mut simple = false;
                    if !stacking_supported(sc, &caps, info.blends) {
                        if plain_opacity(sc) * fade < MIN_OPACITY {
                            // Nothing of it shows (a click catcher at 1%
                            // is not drawn at 100%).
                            if fixed {
                                backend.pop_transform();
                            }
                            stats.items_culled += 1;
                            i = end.saturating_add(1);
                            continue;
                        }
                        // One thing with colors in it: opacity is its alpha.
                        // The usual modal backdrop is this, and needs no
                        // layer at all.
                        if let Some(leaf) = fold_opacity(items, i, end, sc, &caps, fade) {
                            let moved = !sc.transform.is_identity();
                            if moved {
                                backend.push_transform(&sc.transform);
                            }
                            Self::draw_leaf(&leaf, images, backend);
                            if moved {
                                backend.pop_transform();
                            }
                            if fixed {
                                backend.pop_transform();
                            }
                            stats.items_drawn += 1;
                            i = end.saturating_add(1);
                            continue;
                        }
                        // The context itself is drawn here, in its own
                        // space (a fixed one already pinned above).
                        let env = StickyEnv {
                            root_scroll: outer.sticky_scroll,
                            fixed_scroll: None,
                            ..env
                        };
                        let blending =
                            !fixed && sc.blend_mode != BlendMode::Normal && !caps.blend_modes;
                        let backdrop = match groups.last() {
                            Some(group) if blending => self.draw_with_backdrop(
                                items, structure, i, end, extent, &outer, group, params, scale,
                                images, backend, fallback, &env, &mut stats, &mut meter, fade,
                            ),
                            _ => Backdrop::Unavailable,
                        };
                        let drawn = match backdrop {
                            Backdrop::Drawn => true,
                            Backdrop::Declined => false,
                            Backdrop::Unavailable => self.draw_fallback(
                                items,
                                i,
                                end,
                                extent,
                                &outer,
                                scale,
                                images,
                                backend,
                                fallback,
                                &env,
                                info,
                                &mut stats,
                                &mut meter,
                                Mode::fade(fade),
                            ),
                        };
                        if drawn {
                            if fixed {
                                backend.pop_transform();
                            }
                            i = end.saturating_add(1);
                            continue;
                        }
                        meter.degraded(&mut stats, "stacking context drawn without its effects");
                        simple = true;
                    }
                    let transform = if simple {
                        Transform2D::translation(sc.transform.e, sc.transform.f)
                    } else {
                        sc.transform
                    };
                    let mut o = Opened {
                        context: true,
                        ..Opened::default()
                    };
                    if fixed {
                        spaces.push(outer);
                        o.transforms += 1;
                        o.spaces += 1;
                    }
                    if !transform.is_identity() {
                        backend.push_transform(&transform);
                        spaces.push(outer.child(&transform, &root_viewport));
                        o.transforms += 1;
                        o.spaces += 1;
                    }
                    // The group the backend is asked for: the effects of the
                    // context, or, in the simple form, only its opacity, when
                    // the backend can apply that.
                    let opacity = if simple {
                        plain_opacity(sc)
                    } else {
                        sc.opacity
                    };
                    let group = if simple {
                        (caps.group_opacity && opacity < 1.0)
                            .then_some((BlendMode::Normal, &[][..]))
                    } else {
                        needs_group(sc, info.blends).then_some((sc.blend_mode, &sc.filters[..]))
                    };
                    if let Some((blend, filters)) = group {
                        // Bounds of the content wherever its sticky frames
                        // move it, so the group's layer holds all of it.
                        backend.push_group(context_bounds(sc, info.shift), opacity, blend, filters);
                        o.group = true;
                        groups.push(Group {
                            first: i + 1,
                            space: *spaces.last().unwrap_or(&root),
                            scrolls: scrolls.len(),
                            root: false,
                        });
                    } else if simple && opacity < 1.0 {
                        fades.push(fade);
                        fade *= opacity;
                        o.faded = true;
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
                    let frame = OpenScroll {
                        id: *id,
                        offset: off,
                        clip: *clip,
                    };
                    scrolls.push(frame);
                    seen.insert(*id, frame);
                    opened.push(Opened {
                        clip: true,
                        transforms: 1,
                        spaces: 1,
                        context: true,
                        scroll: true,
                        ..Opened::default()
                    });
                    contexts_open += 1;
                }
                DisplayItem::PushStickyFrame(sf) => {
                    // CSS Position 3 §3.4: the content moves with the
                    // scroll position, within its containing block. Never
                    // culled here (its extent moves); its content is.
                    let shift = env.offset(sf, &[]);
                    let mut o = Opened {
                        context: true,
                        ..Opened::default()
                    };
                    if shift != Point::ZERO {
                        let t = Transform2D::translation(shift.x, shift.y);
                        backend.push_transform(&t);
                        spaces.push(space.child(&t, &root_viewport));
                        o.transforms = 1;
                        o.spaces = 1;
                    }
                    opened.push(o);
                    contexts_open += 1;
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
                    if let Some(o) = opened.pop() {
                        if o.group && groups.len() > 1 {
                            groups.pop();
                        }
                        if o.faded {
                            fade = fades.pop().unwrap_or(1.0);
                        }
                        Self::close(o, backend, &mut spaces, &mut contexts_open, &mut scrolls);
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
                        self.draw_leaf_faded(
                            items, i, leaf, bounds, &space, scale, images, backend, fallback, &env,
                            &mut stats, &mut meter, fade,
                        );
                        stats.items_drawn += 1;
                    } else if !self.draw_fallback(
                        items,
                        i,
                        i,
                        bounds,
                        &space,
                        scale,
                        images,
                        backend,
                        fallback,
                        &env,
                        RangeInfo::default(),
                        &mut stats,
                        &mut meter,
                        Mode {
                            fade,
                            leaf: true,
                            allowance: false,
                        },
                    ) {
                        meter.degraded(&mut stats, "gradient, border or shadow drawn simply");
                        if let Some(simple) = simple_leaf(leaf)
                            && leaf_supported(&simple, &caps)
                        {
                            self.draw_leaf_faded(
                                items, i, &simple, bounds, &space, scale, images, backend,
                                fallback, &env, &mut stats, &mut meter, fade,
                            );
                            stats.items_drawn += 1;
                        }
                    }
                }
            }
            i += 1;
        }

        // Close anything left open by an unbalanced list.
        while let Some(o) = opened.pop() {
            Self::close(o, backend, &mut spaces, &mut contexts_open, &mut scrolls);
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
        scrolls: &mut Vec<OpenScroll>,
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
        if o.scroll {
            scrolls.pop();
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

    /// Draw a leaf the backend draws itself under the opacity `fade` of the
    /// contexts drawn in their simple form around it: its colors carry the
    /// opacity. An image has none to carry it: it is drawn as a layer of its
    /// own with the opacity (within the allowance of the frame for these,
    /// [`Meter::fade_layers`]), and whole or left out past that, whichever is nearer.
    #[allow(clippy::too_many_arguments)]
    fn draw_leaf_faded<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        _items: &[DisplayItem],
        index: usize,
        leaf: &DisplayItem,
        bounds: Rect,
        space: &Space,
        scale: f32,
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        backend: &mut C,
        fallback: &mut F,
        _env: &StickyEnv<'_>,
        stats: &mut CompositeStats,
        meter: &mut Meter,
        fade: f32,
    ) {
        if fade >= 1.0 {
            Self::draw_leaf(leaf, images, backend);
            return;
        }
        if let Some(faded) = fade_item(leaf, fade) {
            Self::draw_leaf(&faded, images, backend);
            return;
        }
        let layer_id = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (index, "faded image").hash(&mut h);
            h.finish()
        };
        let shown = self.draw_layer(
            std::slice::from_ref(leaf),
            index as u64,
            layer_id,
            bounds,
            space,
            scale,
            images,
            backend,
            fallback,
            stats,
            meter,
            Mode {
                fade,
                leaf: true,
                allowance: true,
            },
        );
        if !shown {
            // Past the allowance the opacity cannot be applied: the image is
            // drawn whole when it is more than half there and left out when
            // it is less (the nearer of the two, never a faint image at full
            // strength).
            meter.degraded(stats, "image drawn without its opacity");
            if fade >= 0.5 {
                Self::draw_leaf(leaf, images, backend);
            }
        }
    }

    /// Rasterize `items[start..=end]` (in `space`) into a cached layer
    /// covering `extent ∩ viewport` (grown to [`LAYER_GRID`]) and draw it,
    /// if the budget admits it (see [`Driver::draw_layer`]). `env` and
    /// `info` (the range's [`RangeInfo`]) resolve the sticky frames and
    /// scroll frames inside for the current scroll position. `false`: the
    /// layer was not drawn and the range is the caller's to draw in a simple
    /// form.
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
        env: &StickyEnv<'_>,
        info: RangeInfo,
        stats: &mut CompositeStats,
        meter: &mut Meter,
        mode: Mode,
    ) -> bool {
        let end_incl = end.min(items.len().saturating_sub(1));
        let Some(range) = items.get(start..=end_incl) else {
            return true;
        };
        // Resolving, hashing and predicting the range look at every item of
        // it: what a frame may look at is bounded (see `budget`).
        if !meter.scan(range.len()) || !meter.found(budget::inner_looks(range)) {
            return false;
        }
        // Sticky frames and scroll offsets as they are this frame (the
        // fallback rasterizer knows nothing of the page's scroll position).
        let range = resolve_range(range, env, info.sticky);
        let range = range.as_ref();
        let stable_id = match range.first() {
            Some(DisplayItem::PushStackingContext(sc)) => sc.id,
            _ => start as u64,
        };
        let layer_id = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (stable_id, start).hash(&mut h);
            h.finish()
        };
        self.draw_layer(
            range, stable_id, layer_id, extent, space, scale, images, backend, fallback, stats,
            meter, mode,
        )
    }

    /// The layer for the blending stacking context `items[start]` (ending
    /// at `end`, with `extent` in `outer`) on a backend without blend
    /// modes, rasterized with its backdrop: the current `group`'s content
    /// under it ([`backdrop::backdrop_range`]).
    #[allow(clippy::too_many_arguments)]
    fn draw_with_backdrop<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        items: &[DisplayItem],
        structure: &Structure,
        start: usize,
        end: usize,
        extent: Rect,
        outer: &Space,
        group: &Group,
        params: &FrameParams,
        scale: f32,
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        backend: &mut C,
        fallback: &mut F,
        env: &StickyEnv<'_>,
        stats: &mut CompositeStats,
        meter: &mut Meter,
        fade: f32,
    ) -> Backdrop {
        let Some(to_group) = backdrop::to_group(outer, &group.space) else {
            return Backdrop::Unavailable;
        };
        // The group's content up to the context is walked for what lies
        // under it.
        let held = end.saturating_add(1).saturating_sub(group.first);
        if !meter.scan(held / BACKDROP_WALK) {
            return Backdrop::Declined;
        }
        let extent = to_group.outer_rect(&extent);
        // Sticky frames and scroll frames as they are this frame, measured
        // from outside the group (the range reopens the frames in between).
        let env = StickyEnv {
            root_scroll: group.space.sticky_scroll,
            open: env.open.get(..group.scrolls).unwrap_or(env.open),
            // The page's backdrop holds fixed contexts nested in top-level
            // clips (`background-attachment: fixed` tiles, CSS Backgrounds 3
            // §2.5) where the walk pins them: at the root scroll offset.
            fixed_scroll: (self.honor_fixed && group.root).then_some(params.viewport.origin),
            ..*env
        };
        let Some(range) = backdrop::backdrop_range(
            items,
            structure,
            start,
            end,
            group,
            &extent,
            params.clear_color,
            &env,
        ) else {
            return Backdrop::Unavailable;
        };
        // What was found there is copied, resolved and hashed.
        let looks = (range.len() as u64)
            .saturating_add(budget::inner_looks(&range))
            .saturating_mul(BACKDROP_LOOKS);
        if !meter.found(looks) {
            return Backdrop::Declined;
        }
        let range = resolve_range(&range, &env, true);
        let stable_id = match items.get(start) {
            Some(DisplayItem::PushStackingContext(sc)) => sc.id,
            _ => start as u64,
        };
        let layer_id = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (stable_id, start, "backdrop").hash(&mut h);
            h.finish()
        };
        // The layer is in the group's space: undo the translations between.
        let back = Transform2D::translation(-to_group.e, -to_group.f);
        let moved = !back.is_identity();
        if moved {
            backend.push_transform(&back);
        }
        let shown = self.draw_layer(
            range.as_ref(),
            stable_id,
            layer_id,
            extent,
            &group.space,
            scale,
            images,
            backend,
            fallback,
            stats,
            meter,
            Mode::fade(fade),
        );
        if moved {
            backend.pop_transform();
        }
        if shown {
            Backdrop::Drawn
        } else {
            Backdrop::Declined
        }
    }

    /// Rasterize `range` (in `space`, already resolved for this frame) into
    /// the layer `layer_id`, cached across frames, covering `extent ∩
    /// viewport` (grown to [`LAYER_GRID`]), and draw it. `false`: it was
    /// not drawn.
    ///
    /// - A layer is cached by content alone: while the range is the same
    ///   the cached layer is drawn, whatever the frame's budget is at that
    ///   moment and whatever was drawn before it. It is charged what it
    ///   cost when it was made.
    /// - A new layer is admitted when its prediction, from what is in the
    ///   range ([`budget::predict_range`]), fits what is left of the frame
    ///   and of one layer ([`LAYER_CAP`]), and is rasterized under the
    ///   fixed [`LAYER_CAP`] (never under what is left, which would make
    ///   the result depend on its neighbours and the cache useless for
    ///   pages with an animation before a big layer).
    /// - A layer that lost content to the hard stop of its cap is not shown:
    ///   the range is drawn natively in its simple form, and the cache
    ///   remembers it, so that this is not tried again while the content is
    ///   the same.
    #[allow(clippy::too_many_arguments)]
    fn draw_layer<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        range: &[DisplayItem],
        stable_id: u64,
        layer_id: u64,
        extent: Rect,
        space: &Space,
        scale: f32,
        images: &BTreeMap<ImageKey, Arc<ImageData>>,
        backend: &mut C,
        fallback: &mut F,
        stats: &mut CompositeStats,
        meter: &mut Meter,
        mode: Mode,
    ) -> bool {
        // Device scale of the current space: CSS scale × any axis-aligned
        // scale already pushed on the backend.
        let Some((bounds, layer_scale)) = layer_geometry(&extent, space, scale) else {
            return true;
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
        let frame = self.cache.frame;
        let px = |len: f32| (len * layer_scale).ceil().max(1.0) as u64;
        let pixels = px(bounds.width()).saturating_mul(px(bounds.height()));
        let cached = self
            .cache
            .entries
            .get_mut(&layer_id)
            .filter(|e| e.content_hash == content_hash)
            .map(|e| {
                e.last_used = frame;
                (e.layer.clone(), e.work)
            });
        let (layer, charge) = match cached {
            Some((Some(layer), work)) => {
                stats.layers_reused += 1;
                (layer, work)
            }
            Some((None, work)) => {
                // It lost content when it was made. The attempt counts as
                // it did then: the next level of a nest would otherwise
                // make a new one in every frame.
                meter.charge(work, 0);
                stats.fallback_work = stats.fallback_work.saturating_add(work);
                return false;
            }
            None => {
                let predicted = if mode.allowance {
                    // The layer of one faded image: its pixels, within the
                    // allowance of the frame, outside the budget.
                    if meter.fade_layers == 0 || pixels > meter.fade_pixels {
                        return false;
                    }
                    meter.fade_layers -= 1;
                    meter.fade_pixels -= pixels;
                    pixels.saturating_mul(work::IMAGE_PIXEL + work::LAYER_BASE)
                } else {
                    let limit = meter.left.min(LAYER_CAP);
                    let predicted = predict_range(
                        range,
                        &bounds,
                        layer_scale,
                        pixels,
                        limit,
                        &mut meter.scan_left,
                    );
                    // A leaf is rasterized in at most `LAYER_CAP`: the
                    // backend draws gradients coarser and then in one color.
                    let predicted = if mode.leaf {
                        predicted.min(LAYER_CAP)
                    } else {
                        predicted
                    };
                    if !meter.allows(predicted, pixels) {
                        return false;
                    }
                    predicted
                };
                fallback.set_work_cap(LAYER_CAP);
                let rasterized =
                    fallback.rasterize(range, images, &Transform2D::IDENTITY, bounds, layer_scale);
                let spent = fallback.work_done();
                let lost = fallback.work_dropped();
                let charge = predicted.max(spent);
                stats.layers_rasterized += 1;
                let layer = match rasterized {
                    Some(mut l) if !lost => {
                        l.content_hash = content_hash;
                        Some(l)
                    }
                    _ => None,
                };
                self.cache.entries.insert(
                    layer_id,
                    CachedLayer {
                        content_hash,
                        layer: layer.clone(),
                        last_used: frame,
                        work: charge,
                    },
                );
                let Some(layer) = layer else {
                    // What the attempt cost is spent, shown or not.
                    meter.charge(charge, 0);
                    stats.fallback_work = stats.fallback_work.saturating_add(charge);
                    return false;
                };
                (layer, charge)
            }
        };
        // What the layer cost counts against the frame, whether it was
        // rasterized now or earlier: the same page degrades the same way
        // frame after frame.
        let device = u64::from(layer.width) * u64::from(layer.height);
        meter.charge(charge, device);
        stats.fallback_work = stats.fallback_work.saturating_add(charge);
        stats.fallback_pixels = stats.fallback_pixels.saturating_add(device);
        backend.draw_layer(layer_id, &layer, bounds, mode.fade);
        stats.items_drawn += 1;
        true
    }
}

/// How many times more than a plain range the content of a backdrop costs to
/// look at (see [`Meter::found`]).
const BACKDROP_LOOKS: u64 = 3;

/// Items the walk for a backdrop passes in the time of one look at an item:
/// what does not lie under the context is only compared with it.
const BACKDROP_WALK: usize = 4;

/// How a range is shown as a layer.
#[derive(Clone, Copy)]
struct Mode {
    /// The opacity of the contexts drawn in their simple form around it.
    fade: f32,
    /// The range is one leaf (rasterized in at most [`LAYER_CAP`]).
    leaf: bool,
    /// Admitted by the frame's allowance for faded images, outside the
    /// budget.
    allowance: bool,
}

impl Mode {
    fn fade(fade: f32) -> Mode {
        Mode {
            fade,
            leaf: false,
            allowance: false,
        }
    }
}

/// What came of asking for a blending context's layer with its backdrop.
enum Backdrop {
    /// It cannot be built: the caller rasterizes the context alone.
    Unavailable,
    Drawn,
    /// It was not drawn (over budget, or it lost content).
    Declined,
}

/// Opacities below this show nothing (less than half a level of 255).
const MIN_OPACITY: f32 = 1.0 / 512.0;

/// The opacity of a context drawn in its simple form: its own and that of
/// its `opacity()` filters (Filter Effects 1 §8.8: the same multiplication).
fn plain_opacity(sc: &StackingContext) -> f32 {
    sc.filters.iter().fold(sc.opacity, |opacity, f| match f {
        Filter::Opacity(amount) => opacity * amount.clamp(0.0, 1.0),
        _ => opacity,
    })
}

/// The one leaf of the context `items[start]..=items[end]`, with the
/// context's opacity (times `fade`) multiplied into its colors, when that
/// is exactly what the context draws: the leaf has colors (not an image),
/// the context has no filter and no blend mode, the backend has its
/// transform, and it draws the faded leaf itself. A modal's backdrop is this
/// (`opacity: .5` on a black box), and needs no layer.
fn fold_opacity(
    items: &[DisplayItem],
    start: usize,
    end: usize,
    sc: &StackingContext,
    caps: &Capabilities,
    fade: f32,
) -> Option<DisplayItem> {
    let t = &sc.transform;
    let transform_ok = t.is_translation()
        || (t.is_axis_aligned() && caps.scale_transforms)
        || caps.non_axis_aligned_transforms;
    if end != start.checked_add(2)?
        || !matches!(items.get(end), Some(DisplayItem::PopStackingContext))
        || sc.blend_mode != BlendMode::Normal
        || !sc.filters.is_empty()
        || !transform_ok
    {
        return None;
    }
    let faded = fade_item(items.get(start + 1)?, sc.opacity * fade)?;
    leaf_supported(&faded, caps).then_some(faded)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use ferrite_gfx::{Color, Size};
    use ferrite_paint::display_list::{PathVerb, StickyFrame};
    use ferrite_paint::{
        BlendMode, Border, BoxShadow, ConicGradient, GlyphRun, ImageData, ImageKey, ImageRendering,
        LinearGradient, RadialGradient,
    };

    #[derive(Default)]
    struct Recorder {
        caps: Option<Capabilities>,
        log: Vec<String>,
        /// Every transform pushed, in order.
        transforms: Vec<Transform2D>,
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
            re: ImageRendering,
        ) {
            self.log.push(format!("image {re:?}"));
        }
        fn push_clip(&mut self, _r: Rect, ra: &CornerRadii) {
            self.log
                .push(if ra.is_zero() { "clip" } else { "rclip" }.into());
        }
        fn push_clip_path(&mut self, _p: &ClipPath) {
            self.log.push("clippath".into());
        }
        fn pop_clip(&mut self) {
            self.log.push("/clip".into());
        }
        fn push_transform(&mut self, t: &Transform2D) {
            self.transforms.push(*t);
            self.log.push("xf".into());
        }
        fn pop_transform(&mut self) {
            self.log.push("/xf".into());
        }
        fn push_viewport_transform(&mut self, scroll: Point) {
            self.log.push(format!("viewport {} {}", scroll.x, scroll.y));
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
            isolate: false,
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

    fn context(bounds: Rect, fixed: bool, opacity: f32, filters: Vec<Filter>) -> DisplayItem {
        DisplayItem::PushStackingContext(StackingContext {
            bounds,
            transform: Transform2D::IDENTITY,
            opacity,
            blend_mode: BlendMode::Normal,
            filters,
            id: 3,
            fixed,
            isolate: false,
        })
    }

    fn scrolled(y: f32) -> FrameParams {
        FrameParams {
            viewport: Rect::new(0.0, y, 100.0, 100.0),
            ..params()
        }
    }

    fn log(dl: &DisplayList, p: &FrameParams, caps: Capabilities) -> Vec<String> {
        let mut r = Recorder {
            caps: Some(caps),
            ..Default::default()
        };
        Driver::new().composite(dl, p, &HashMap::new(), &mut r, &mut CountingRaster(0));
        r.log
    }

    /// CSS Position 3 §2.3: top-level fixed contexts stay in the viewport
    /// whatever the root scroll; nested ones scroll with their parent.
    #[test]
    fn fixed_contexts_ignore_the_root_scroll() {
        let mut dl = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        dl.push(context(Rect::new(10.0, 0.0, 10.0, 10.0), true, 1.0, vec![]));
        dl.push(rect(10.0));
        dl.push(DisplayItem::PopStackingContext);
        dl.push(rect(30.0));
        let p = scrolled(500.0);
        assert_eq!(
            log(&dl, &p, Capabilities::ALL),
            vec!["viewport 0 500", "rect 10", "/xf"],
            "the in-flow rect at y=0 is scrolled away, the fixed one is not"
        );
        // Inside another context, `fixed` is ignored.
        let mut nested = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        nested.push(context(
            Rect::new(0.0, 0.0, 100.0, 1000.0),
            false,
            1.0,
            vec![],
        ));
        nested.items.extend(dl.items[..3].iter().cloned());
        nested.push(DisplayItem::PopStackingContext);
        assert!(log(&nested, &p, Capabilities::ALL).is_empty());
        // A fixed context that needs a fallback layer is rasterized in
        // viewport space, at its viewport position.
        let mut faded = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        faded.push(context(Rect::new(10.0, 0.0, 10.0, 10.0), true, 0.5, vec![]));
        faded.push(rect(10.0));
        faded.push(rect(10.0));
        faded.push(DisplayItem::PopStackingContext);
        assert_eq!(
            log(&faded, &p, Capabilities::NONE),
            vec!["viewport 0 500", "layer 10 10", "/xf"]
        );
        // Off-screen in viewport space: culled, nothing pushed.
        let mut away = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        away.push(context(
            Rect::new(10.0, 300.0, 10.0, 10.0),
            true,
            1.0,
            vec![],
        ));
        away.push(rect(10.0));
        away.push(DisplayItem::PopStackingContext);
        assert!(log(&away, &scrolled(300.0), Capabilities::ALL).is_empty());
    }

    #[test]
    fn per_side_solid_borders_are_native_when_declared() {
        let side = |width: f32, color: Color, style: BorderStyle| BorderSide {
            width,
            color,
            style,
        };
        let border = |radius: f32, sides: [BorderSide; 4]| {
            DisplayItem::Border(Border {
                rect: Rect::new(0.0, 0.0, 50.0, 50.0),
                radii: CornerRadii::uniform(radius),
                top: sides[0],
                right: sides[1],
                bottom: sides[2],
                left: sides[3],
            })
        };
        let red = Color::from_rgba8(255, 0, 0, 255);
        let none = BorderSide::default();
        let bottom_only = border(0.0, [none, none, side(1.0, red, BorderStyle::Solid), none]);
        let widths = border(
            8.0,
            [
                side(1.0, red, BorderStyle::Solid),
                side(3.0, red, BorderStyle::Solid),
                side(1.0, red, BorderStyle::Solid),
                side(0.0, red, BorderStyle::Solid),
            ],
        );
        let colors = |radius| {
            border(
                radius,
                [
                    side(1.0, red, BorderStyle::Solid),
                    side(1.0, Color::BLACK, BorderStyle::Solid),
                    side(1.0, red, BorderStyle::Solid),
                    side(1.0, Color::BLACK, BorderStyle::Solid),
                ],
            )
        };
        let dashed = border(0.0, [side(2.0, red, BorderStyle::Dashed); 4]);
        let caps = Capabilities {
            per_side_solid_borders: true,
            ..Capabilities::NONE
        };
        assert!(is_leaf_native(&bottom_only, &caps));
        assert!(is_leaf_native(&widths, &caps));
        assert!(is_leaf_native(&colors(0.0), &caps));
        // Several colors meeting at rounded corners, or other styles, are not.
        assert!(!is_leaf_native(&colors(4.0), &caps));
        assert!(!is_leaf_native(&dashed, &caps));
        // Without the capability only uniform solid borders are native.
        assert!(!is_leaf_native(&bottom_only, &Capabilities::NONE));
        let uniform = border(4.0, [side(2.0, red, BorderStyle::Solid); 4]);
        assert!(is_leaf_native(&uniform, &Capabilities::NONE));
        let invisible = border(0.0, [side(2.0, red, BorderStyle::Hidden); 4]);
        assert!(is_leaf_native(&invisible, &Capabilities::NONE));
    }

    #[test]
    fn pixelated_images_fall_back_without_the_capability() {
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        let key = ImageKey(1);
        dl.images.insert(
            key,
            Arc::new(ImageData::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
        );
        for rendering in [ImageRendering::Auto, ImageRendering::Pixelated] {
            dl.push(DisplayItem::Image {
                rect: Rect::new(0.0, 0.0, 40.0, 40.0),
                clip: Rect::new(0.0, 0.0, 40.0, 40.0),
                radii: CornerRadii::ZERO,
                image: key,
                rendering,
            });
        }
        assert_eq!(
            log(&dl, &params(), Capabilities::NONE),
            vec!["image Auto", "layer 0 40"]
        );
        let caps = Capabilities {
            pixelated_images: true,
            ..Capabilities::NONE
        };
        assert_eq!(
            log(&dl, &params(), caps),
            vec!["image Auto", "image Pixelated"]
        );
    }

    #[test]
    fn rounded_clips_around_one_image_or_fill_are_folded() {
        let r = Rect::new(10.0, 10.0, 40.0, 30.0);
        let clip = DisplayItem::PushClip {
            rect: r,
            radii: CornerRadii::uniform(6.0),
        };
        let fill = DisplayItem::Rect {
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        };
        let image = |rect: Rect| DisplayItem::Image {
            rect,
            clip: Rect::new(0.0, 0.0, 100.0, 100.0),
            radii: CornerRadii::ZERO,
            image: ImageKey(1),
            rendering: ImageRendering::Auto,
        };
        assert_eq!(
            fold_rounded_clip(&[clip.clone(), fill.clone(), DisplayItem::PopClip]),
            Some(DisplayItem::Rect {
                rect: r,
                radii: CornerRadii::uniform(6.0),
                color: Color::BLACK,
            })
        );
        assert!(matches!(
            fold_rounded_clip(&[clip.clone(), image(r), DisplayItem::PopClip]),
            Some(DisplayItem::Image { clip, radii, .. }) if clip == r && radii == CornerRadii::uniform(6.0)
        ));
        // An image larger than the clip (object-fit: cover) is not folded.
        let cover = Rect::new(0.0, 0.0, 60.0, 60.0);
        assert!(fold_rounded_clip(&[clip.clone(), image(cover), DisplayItem::PopClip]).is_none());
        // Nor are two items, or a fill that does not cover the clip.
        assert!(
            fold_rounded_clip(&[clip.clone(), fill.clone(), fill, DisplayItem::PopClip]).is_none()
        );
        let small = DisplayItem::Rect {
            rect: Rect::new(20.0, 20.0, 5.0, 5.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        };
        assert!(fold_rounded_clip(&[clip.clone(), small, DisplayItem::PopClip]).is_none());
        // The driver draws the folded item natively.
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        dl.items = vec![clip, image(r), DisplayItem::PopClip];
        dl.images.insert(
            ImageKey(1),
            Arc::new(ImageData::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
        );
        assert_eq!(log(&dl, &params(), Capabilities::NONE), vec!["image Auto"]);
    }

    /// Drop-shadow reach follows the offset: content scrolled out on the
    /// left whose shadow lands in view is still drawn, and the reach is not
    /// grown on the side the offset points away from.
    #[test]
    fn filter_reach_follows_drop_shadow_offsets() {
        let shadow = Filter::DropShadow {
            offset: Point::new(300.0, 0.0),
            blur: 2.0,
            color: Color::BLACK,
        };
        let bounds = Rect::new(-310.0, 0.0, 20.0, 20.0);
        let reach = filter_reach(&bounds, &[shadow]);
        assert_eq!(reach, Rect::new(-310.0, -6.0, 326.0, 32.0));
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        dl.push(context(bounds, false, 1.0, vec![shadow]));
        dl.push(DisplayItem::Rect {
            rect: bounds,
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        });
        dl.push(DisplayItem::PopStackingContext);
        let log = log(&dl, &params(), Capabilities::ALL);
        assert_eq!(log, vec!["group", "/group"], "content culled, group kept");
        // Non-finite filters are ignored, as the software backend drops them.
        assert_eq!(
            filter_reach(&bounds, &[Filter::Blur(f32::INFINITY)]),
            bounds
        );
    }

    /// Fallback layers are sized to the viewport grown to the layer grid, so
    /// scrolling within a grid cell reuses the cached raster.
    #[test]
    fn fallback_layers_survive_small_scrolls() {
        let mut dl = DisplayList::new(Size::new(100.0, 2000.0), Color::WHITE);
        dl.push(context(
            Rect::new(0.0, 0.0, 100.0, 2000.0),
            false,
            0.5,
            vec![],
        ));
        // Two fills: a context holding one is folded into its alpha
        // (`opacity_of_one_fill_is_its_alpha`) and has no layer.
        for _ in 0..2 {
            dl.push(DisplayItem::Rect {
                rect: Rect::new(0.0, 0.0, 100.0, 2000.0),
                radii: CornerRadii::ZERO,
                color: Color::BLACK,
            });
        }
        dl.push(DisplayItem::PopStackingContext);
        let mut driver = Driver::new();
        let mut raster = CountingRaster(0);
        for y in [0.0, 10.0, 50.0, 120.0] {
            let mut r = Recorder {
                caps: Some(Capabilities::NONE),
                ..Default::default()
            };
            driver.composite(&dl, &scrolled(y), &HashMap::new(), &mut r, &mut raster);
            assert_eq!(r.log, vec!["layer 0 100"]);
        }
        assert_eq!(raster.0, 1, "one raster for scrolls within the grid cell");
        let mut r = Recorder {
            caps: Some(Capabilities::NONE),
            ..Default::default()
        };
        driver.composite(&dl, &scrolled(300.0), &HashMap::new(), &mut r, &mut raster);
        assert_eq!(raster.0, 2, "a new cell is a new raster");
    }

    /// The indexed walk skips whole spans of off-screen items and draws
    /// exactly what the plain walk draws.
    #[test]
    fn indexed_walk_matches_the_plain_walk() {
        let mut dl = DisplayList::new(Size::new(100.0, 20_000.0), Color::WHITE);
        for i in 0..2000 {
            let y = i as f32 * 10.0;
            if i % 100 == 0 {
                dl.push(DisplayItem::PushClip {
                    rect: Rect::new(0.0, y, 100.0, 500.0),
                    radii: CornerRadii::ZERO,
                });
            }
            dl.push(DisplayItem::Rect {
                rect: Rect::new(f32::from((i % 7) as u8), y, 10.0, 10.0),
                radii: CornerRadii::ZERO,
                color: Color::BLACK,
            });
            if i % 100 == 99 {
                dl.push(DisplayItem::PopClip);
            }
        }
        // A fixed context and a stray pop, which spans must not swallow.
        dl.push(context(Rect::new(0.0, 0.0, 10.0, 10.0), true, 1.0, vec![]));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStackingContext);
        dl.push(DisplayItem::PopClip);
        let index = ListIndex::new(&dl.items);
        assert!(index.span_count() >= 2000 / 32, "{}", index.span_count());
        let shared = Arc::new(dl);
        let mut indexed = Driver::new();
        for y in [0.0, 5.0, 4995.0, 12_345.0, 19_900.0, 30_000.0] {
            let p = scrolled(y);
            let mut a = Recorder::default();
            let mut b = Recorder::default();
            let sa = Driver::new().composite(
                &shared,
                &p,
                &HashMap::new(),
                &mut a,
                &mut CountingRaster(0),
            );
            let sb = indexed.composite_shared(
                &shared,
                &p,
                &HashMap::new(),
                &mut b,
                &mut CountingRaster(0),
            );
            assert_eq!(a.log, b.log, "scroll {y}");
            assert_eq!(sa, sb, "scroll {y}");
        }
    }
    fn sticky(scroll: Option<ScrollId>, sticky_rect: Rect, containing: Rect) -> DisplayItem {
        DisplayItem::PushStickyFrame(StickyFrame {
            id: 5,
            scroll,
            scrollport: None,
            sticky_rect,
            containing_rect: containing,
            insets: [Some(0.0), None, None, None],
        })
    }

    /// The translations a composite pushed, as (x, y).
    fn shifts(
        dl: &DisplayList,
        p: &FrameParams,
        offsets: &HashMap<ScrollId, Point>,
    ) -> Vec<(f32, f32)> {
        let mut r = Recorder::default();
        Driver::new().composite(dl, p, offsets, &mut r, &mut CountingRaster(0));
        r.transforms.iter().map(|t| (t.e, t.f)).collect()
    }

    /// A `top: 0` header (y 100..120) in a 1000px containing block sticks
    /// to the top of the viewport while the page scrolls past it, then
    /// leaves with the end of its containing block (CSS Position 3 §3.4).
    #[test]
    fn root_sticky_frames_follow_the_scroll_position() {
        let mut dl = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        dl.push(sticky(
            None,
            Rect::new(0.0, 100.0, 100.0, 20.0),
            Rect::new(0.0, 0.0, 100.0, 1000.0),
        ));
        dl.push(DisplayItem::Rect {
            rect: Rect::new(0.0, 100.0, 100.0, 20.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        });
        dl.push(DisplayItem::PopStickyFrame);
        let none = HashMap::new();
        for (y, expected) in [
            (0.0, vec![]),
            (100.0, vec![]),
            (150.0, vec![(0.0, 50.0)]),
            (500.0, vec![(0.0, 400.0)]),
            (980.0, vec![(0.0, 880.0)]),
        ] {
            assert_eq!(shifts(&dl, &scrolled(y), &none), expected, "scroll {y}");
        }
        // Past its containing block it scrolls away with it and is culled.
        let mut r = Recorder::default();
        Driver::new().composite(
            &dl,
            &scrolled(1500.0),
            &none,
            &mut r,
            &mut CountingRaster(0),
        );
        assert_eq!(r.log, vec!["xf", "/xf"], "moved by 880, out of view");
        // Stuck: the rect is drawn although it was laid out off-screen.
        let mut r = Recorder::default();
        Driver::new().composite(&dl, &scrolled(500.0), &none, &mut r, &mut CountingRaster(0));
        assert_eq!(r.log, vec!["xf", "rect 0", "/xf"]);
    }

    /// A sticky frame of a nested scroller measures against that
    /// scroller's offset (UI override or the list's own) and scrollport.
    #[test]
    fn nested_sticky_frames_follow_their_scroller() {
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        dl.push(DisplayItem::PushScrollFrame {
            id: ScrollId(7),
            clip: Rect::new(0.0, 10.0, 100.0, 50.0),
            content_size: Size::new(100.0, 500.0),
            offset: Point::new(0.0, 30.0),
        });
        // Laid out at y 40 (content space) in a 400px containing block.
        dl.push(sticky(
            Some(ScrollId(7)),
            Rect::new(0.0, 40.0, 100.0, 10.0),
            Rect::new(0.0, 10.0, 100.0, 400.0),
        ));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStickyFrame);
        dl.push(DisplayItem::PopScrollFrame);
        let p = params();
        // The list's offset (30): the scrollport top is at 40, no shift.
        assert_eq!(shifts(&dl, &p, &HashMap::new()), vec![(0.0, -30.0)]);
        // Scrolled to 100 by the UI: stuck at the scrollport's top (110).
        let mut offsets = HashMap::new();
        offsets.insert(ScrollId(7), Point::new(0.0, 100.0));
        assert_eq!(shifts(&dl, &p, &offsets), vec![(0.0, -100.0), (0.0, 70.0)]);
        // Scrolled to 395: bounded by the containing block (ends at 410).
        offsets.insert(ScrollId(7), Point::new(0.0, 395.0));
        assert_eq!(shifts(&dl, &p, &offsets), vec![(0.0, -395.0), (0.0, 360.0)]);
        // An explicit scrollport wins over the frame's clip.
        let mut explicit = dl.clone();
        if let DisplayItem::PushStickyFrame(sf) = &mut explicit.items[1] {
            sf.scrollport = Some(Rect::new(0.0, 0.0, 100.0, 50.0));
        }
        offsets.insert(ScrollId(7), Point::new(0.0, 100.0));
        assert_eq!(
            shifts(&explicit, &p, &offsets),
            vec![(0.0, -100.0), (0.0, 60.0)]
        );
        // An unknown scroller leaves the frame where it was laid out.
        let mut orphan = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        orphan.items = dl.items[1..4].to_vec();
        assert_eq!(shifts(&orphan, &p, &HashMap::new()), vec![]);
    }

    /// Fixed content does not scroll, so its sticky frames do not move.
    #[test]
    fn sticky_frames_in_fixed_content_ignore_the_root_scroll() {
        let mut dl = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        dl.push(context(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            true,
            1.0,
            vec![],
        ));
        dl.push(sticky(
            None,
            Rect::new(0.0, 10.0, 100.0, 20.0),
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStickyFrame);
        dl.push(DisplayItem::PopStackingContext);
        assert_eq!(shifts(&dl, &scrolled(800.0), &HashMap::new()), vec![]);
    }

    /// A stacking context around a sticky frame is culled by where the
    /// sticky content can go, not by where it was laid out; the indexed
    /// walk agrees with the plain one at every scroll position.
    #[test]
    fn contexts_around_sticky_frames_are_not_culled_too_early() {
        let mut dl = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        for k in 0..40 {
            dl.push(DisplayItem::Rect {
                rect: Rect::new(0.0, k as f32 * 70.0, 50.0, 10.0),
                radii: CornerRadii::ZERO,
                color: Color::BLACK,
            });
        }
        dl.push(context(
            Rect::new(0.0, 100.0, 100.0, 20.0),
            false,
            1.0,
            vec![Filter::Opacity(1.0)],
        ));
        dl.push(sticky(
            None,
            Rect::new(0.0, 100.0, 100.0, 20.0),
            Rect::new(0.0, 0.0, 100.0, 2000.0),
        ));
        dl.push(DisplayItem::Rect {
            rect: Rect::new(60.0, 100.0, 40.0, 20.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        });
        dl.push(DisplayItem::PopStickyFrame);
        dl.push(DisplayItem::PopStackingContext);
        let index = ListIndex::new(&dl.items);
        if let DisplayItem::PushStackingContext(sc) = &dl.items[40] {
            assert_eq!(
                index.stacking_context_extent(40, sc),
                Rect::new(0.0, 100.0, 100.0, 1900.0)
            );
        }
        let shared = Arc::new(dl);
        let mut indexed = Driver::new();
        // Shifted to 100 + clamp(y - 100, 0, 1880): drawn while that
        // meets the viewport.
        for (y, drawn) in [
            (0.0, false),
            (90.0, true),
            (400.0, true),
            (1500.0, true),
            (1990.0, true),
            (2500.0, false),
        ] {
            let p = scrolled(y);
            let mut a = Recorder::default();
            let mut b = Recorder::default();
            let sa = Driver::new().composite(
                &shared,
                &p,
                &HashMap::new(),
                &mut a,
                &mut CountingRaster(0),
            );
            let sb = indexed.composite_shared(
                &shared,
                &p,
                &HashMap::new(),
                &mut b,
                &mut CountingRaster(0),
            );
            assert_eq!(a.log, b.log, "scroll {y}");
            assert_eq!(sa, sb, "scroll {y}");
            assert_eq!(
                a.log.iter().any(|l| l == "rect 60"),
                drawn,
                "scroll {y}: {:?}",
                a.log
            );
        }
    }

    /// A sticky frame inside a fallback range is rasterized at its current
    /// offset: the layer's content (and cache key) changes with the scroll.
    #[test]
    fn fallback_ranges_resolve_sticky_frames() {
        let mut dl = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        dl.push(context(
            Rect::new(0.0, 0.0, 100.0, 3000.0),
            false,
            0.5,
            vec![],
        ));
        dl.push(sticky(
            None,
            Rect::new(0.0, 0.0, 100.0, 20.0),
            Rect::new(0.0, 0.0, 100.0, 3000.0),
        ));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStickyFrame);
        dl.push(DisplayItem::PopStackingContext);
        struct Capture(Vec<Vec<DisplayItem>>);
        impl FallbackRasterizer for Capture {
            fn rasterize(
                &mut self,
                items: &[DisplayItem],
                _images: &BTreeMap<ImageKey, Arc<ImageData>>,
                _t: &Transform2D,
                _bounds: Rect,
                _scale: f32,
            ) -> Option<RasterLayer> {
                self.0.push(items.to_vec());
                Some(RasterLayer {
                    width: 1,
                    height: 1,
                    pixels: Arc::new(vec![0; 4]),
                    scale: 1.0,
                    content_hash: 0,
                })
            }
        }
        let mut raster = Capture(Vec::new());
        let mut driver = Driver::new();
        for y in [10.0, 20.0, 20.0] {
            let mut r = Recorder {
                caps: Some(Capabilities::NONE),
                ..Default::default()
            };
            driver.composite(&dl, &scrolled(y), &HashMap::new(), &mut r, &mut raster);
        }
        assert_eq!(raster.0.len(), 2, "a new raster per offset, then reused");
        for (items, y) in raster.0.iter().zip([10.0, 20.0]) {
            assert!(
                matches!(&items[1], DisplayItem::PushStackingContext(sc)
                    if sc.transform == Transform2D::translation(0.0, y)),
                "{:?}",
                items[1]
            );
            assert!(
                !items
                    .iter()
                    .any(|i| matches!(i, DisplayItem::PushStickyFrame(_)))
            );
        }
    }

    /// `background-attachment: fixed` (CSS Backgrounds 3 §2.5): a fixed
    /// context inside a top-level clip is pinned, the clip staying in page
    /// space. When a rounded clip needs a fallback layer, the layer driver
    /// (which pins nothing) gets the context translated by the scroll
    /// offset; fixed contexts inside other contexts are left alone.
    #[test]
    fn fixed_contexts_inside_top_level_clips() {
        let mut dl = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        dl.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 500.0, 100.0, 100.0),
            radii: CornerRadii::uniform(8.0),
        });
        dl.push(context(Rect::new(0.0, 0.0, 10.0, 10.0), true, 1.0, vec![]));
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopStackingContext);
        dl.push(DisplayItem::PopClip);
        assert_eq!(
            log(&dl, &scrolled(450.0), Capabilities::ALL),
            vec!["rclip", "viewport 0 450", "rect 0", "/xf", "/clip"]
        );
        struct Capture(Vec<Vec<DisplayItem>>);
        impl FallbackRasterizer for Capture {
            fn rasterize(
                &mut self,
                items: &[DisplayItem],
                _images: &BTreeMap<ImageKey, Arc<ImageData>>,
                _t: &Transform2D,
                _bounds: Rect,
                _scale: f32,
            ) -> Option<RasterLayer> {
                self.0.push(items.to_vec());
                Some(RasterLayer {
                    width: 1,
                    height: 1,
                    pixels: Arc::new(vec![0; 4]),
                    scale: 1.0,
                    content_hash: 0,
                })
            }
        }
        let mut raster = Capture(Vec::new());
        let mut driver = Driver::new();
        for y in [450.0, 460.0] {
            let mut r = Recorder {
                caps: Some(Capabilities::NONE),
                ..Default::default()
            };
            driver.composite(&dl, &scrolled(y), &HashMap::new(), &mut r, &mut raster);
        }
        assert_eq!(raster.0.len(), 2, "{:?}", raster.0);
        for (items, y) in raster.0.iter().zip([450.0, 460.0]) {
            assert!(
                matches!(&items[1], DisplayItem::PushStackingContext(sc)
                    if !sc.fixed && sc.transform == Transform2D::translation(0.0, y)),
                "{:?}",
                items[1]
            );
        }
        // Inside an effect group (itself a fallback without group
        // support), the fixed context is not pinned, so not translated.
        let mut nested = DisplayList::new(Size::new(100.0, 3000.0), Color::WHITE);
        nested.push(context(
            Rect::new(0.0, 450.0, 100.0, 100.0),
            false,
            0.5,
            vec![],
        ));
        nested.items.extend(dl.items.iter().cloned());
        nested.push(DisplayItem::PopStackingContext);
        let mut raster = Capture(Vec::new());
        let mut r = Recorder {
            caps: Some(Capabilities::NONE),
            ..Default::default()
        };
        Driver::new().composite(
            &nested,
            &scrolled(450.0),
            &HashMap::new(),
            &mut r,
            &mut raster,
        );
        assert_eq!(raster.0.len(), 1);
        assert_eq!(raster.0[0], nested.items, "unchanged");
    }

    fn clip_path(verbs: Vec<PathVerb>, bounds: Rect) -> DisplayItem {
        DisplayItem::PushClipPath(ClipPath {
            verbs,
            fill_rule: ferrite_paint::display_list::FillRule::EvenOdd,
            bounds,
        })
    }

    fn triangle() -> DisplayItem {
        clip_path(
            vec![
                PathVerb::MoveTo(Point::new(0.0, 0.0)),
                PathVerb::LineTo(Point::new(40.0, 0.0)),
                PathVerb::LineTo(Point::new(0.0, 40.0)),
                PathVerb::Close,
            ],
            Rect::new(0.0, 0.0, 40.0, 40.0),
        )
    }

    /// Clip paths: native with `path_clips`, a fallback layer without; a
    /// rectangle path is an ordinary clip on every backend, and a circle
    /// around one image is a rounded image.
    #[test]
    fn clip_paths_route_by_shape_and_capability() {
        let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        dl.push(triangle());
        dl.push(rect(0.0));
        dl.push(DisplayItem::PopClip);
        assert_eq!(
            log(&dl, &params(), Capabilities::ALL),
            vec!["clippath", "rect 0", "/clip"]
        );
        assert_eq!(log(&dl, &params(), Capabilities::NONE), vec!["layer 0 40"]);
        // Off-screen by its bounds: culled.
        let mut away = dl.clone();
        if let DisplayItem::PushClipPath(p) = &mut away.items[0] {
            p.bounds = Rect::new(200.0, 0.0, 40.0, 40.0);
        }
        assert!(log(&away, &params(), Capabilities::NONE).is_empty());
        let square = clip_path(
            vec![
                PathVerb::MoveTo(Point::new(5.0, 5.0)),
                PathVerb::LineTo(Point::new(25.0, 5.0)),
                PathVerb::LineTo(Point::new(25.0, 25.0)),
                PathVerb::LineTo(Point::new(5.0, 25.0)),
                PathVerb::Close,
            ],
            Rect::new(5.0, 5.0, 20.0, 20.0),
        );
        dl.items[0] = square;
        for caps in [Capabilities::ALL, Capabilities::NONE] {
            assert_eq!(log(&dl, &params(), caps), vec!["clip", "rect 0", "/clip"]);
        }
        // `circle(20px at 30px 30px)` around an image filling its box.
        let k = 20.0 * 0.552_284_8;
        let (cx, cy, r) = (30.0, 30.0, 20.0);
        let p = Point::new;
        let circle = clip_path(
            vec![
                PathVerb::MoveTo(p(cx + r, cy)),
                PathVerb::CubicTo(p(cx + r, cy + k), p(cx + k, cy + r), p(cx, cy + r)),
                PathVerb::CubicTo(p(cx - k, cy + r), p(cx - r, cy + k), p(cx - r, cy)),
                PathVerb::CubicTo(p(cx - r, cy - k), p(cx - k, cy - r), p(cx, cy - r)),
                PathVerb::CubicTo(p(cx + k, cy - r), p(cx + r, cy - k), p(cx + r, cy)),
                PathVerb::Close,
            ],
            Rect::new(10.0, 10.0, 40.0, 40.0),
        );
        let mut avatar = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        avatar.images.insert(
            ImageKey(1),
            Arc::new(ImageData::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
        );
        avatar.push(circle);
        avatar.push(DisplayItem::Image {
            rect: Rect::new(10.0, 10.0, 40.0, 40.0),
            clip: Rect::new(10.0, 10.0, 40.0, 40.0),
            radii: CornerRadii::ZERO,
            image: ImageKey(1),
            rendering: ImageRendering::Auto,
        });
        avatar.push(DisplayItem::PopClip);
        assert_eq!(
            log(&avatar, &params(), Capabilities::NONE),
            vec!["image Auto"]
        );
        assert_eq!(
            log(&avatar, &params(), Capabilities::ALL),
            vec!["rclip", "image Auto", "/clip"]
        );
    }

    /// `isolation: isolate` opens a group only when something inside
    /// blends, and backends without blend modes rasterize such a context.
    #[test]
    fn isolated_contexts_group_their_blend_modes() {
        let isolated = |blend_inside: BlendMode| {
            let mut dl = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
            dl.push(DisplayItem::PushStackingContext(StackingContext {
                isolate: true,
                ..match context(Rect::new(0.0, 0.0, 50.0, 50.0), false, 1.0, vec![]) {
                    DisplayItem::PushStackingContext(sc) => sc,
                    _ => unreachable!(),
                }
            }));
            dl.push(rect(0.0));
            dl.push(DisplayItem::PushStackingContext(StackingContext {
                bounds: Rect::new(20.0, 0.0, 10.0, 10.0),
                transform: Transform2D::IDENTITY,
                opacity: 1.0,
                blend_mode: blend_inside,
                filters: vec![],
                id: 4,
                fixed: false,
                isolate: false,
            }));
            dl.push(rect(20.0));
            dl.push(DisplayItem::PopStackingContext);
            dl.push(DisplayItem::PopStackingContext);
            dl
        };
        // Nothing blends: no group (it would look the same).
        assert_eq!(
            log(&isolated(BlendMode::Normal), &params(), Capabilities::ALL),
            vec!["rect 0", "rect 20"]
        );
        assert_eq!(
            log(&isolated(BlendMode::Multiply), &params(), Capabilities::ALL),
            vec!["group", "rect 0", "group", "rect 20", "/group", "/group"]
        );
        // Without blend modes the whole isolated context is one layer.
        let caps = Capabilities {
            group_opacity: true,
            ..Capabilities::NONE
        };
        assert_eq!(
            log(&isolated(BlendMode::Multiply), &params(), caps),
            vec!["layer 0 50"]
        );
        let index = ListIndex::new(&isolated(BlendMode::Screen).items);
        if let DisplayItem::PushStackingContext(sc) = &isolated(BlendMode::Screen).items[0] {
            assert!(!index.is_stacking_context_native(0, sc, &caps));
            assert!(index.is_stacking_context_native(0, sc, &Capabilities::ALL));
        }
    }

    /// The structure pass pairs pushes and pops like the walk and records
    /// sticky and blend content only where it occurs.
    #[test]
    fn structure_records_sticky_and_blend_ranges() {
        let items = vec![
            DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 10.0, 10.0),
                radii: CornerRadii::ZERO,
            },
            context(Rect::new(0.0, 0.0, 10.0, 10.0), false, 1.0, vec![]),
            sticky(
                None,
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Rect::new(0.0, 0.0, 10.0, 50.0),
            ),
            rect(0.0),
            DisplayItem::PopStickyFrame,
            DisplayItem::PopStackingContext,
            DisplayItem::PopClip,
            rect(0.0),
            DisplayItem::PopClip,
            sticky(
                None,
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Rect::new(0.0, 0.0, 10.0, 50.0),
            ),
        ];
        let s = Structure::new(&items);
        assert_eq!(s.pops[0], 6);
        assert_eq!(s.pops[1], 5);
        assert_eq!(s.pops[2], 4);
        assert_eq!(s.pops[9], items.len(), "unclosed");
        assert_eq!(s.pops[3], usize::MAX);
        let ctx = s.info(1);
        assert!(ctx.sticky && !ctx.blends);
        assert_eq!(
            ctx.shift,
            Some(Shift {
                min: Point::ZERO,
                max: Point::new(0.0, 40.0)
            })
        );
        assert!(s.info(0).sticky);
        assert_eq!(s.info(3), RangeInfo::default());
        assert_eq!(s.info.len(), 2, "{:?}", s.info);
    }

    // ---- The per-frame budget (counters, never clocks) ----

    /// A raster that allocates nothing and says how much work each layer cost.
    struct Metered {
        layers: u32,
        work_per_layer: u64,
        last: u64,
        /// The cap of the last layer, and every cap seen.
        cap: u64,
        caps: Vec<u64>,
        /// Spend what the cap allows (one and a quarter times it).
        spend_all: bool,
        /// Report content lost to the hard stop of the cap.
        drop_all: bool,
    }

    impl Metered {
        fn new(work_per_layer: u64) -> Self {
            Self {
                layers: 0,
                work_per_layer,
                last: 0,
                cap: u64::MAX,
                caps: Vec::new(),
                spend_all: false,
                drop_all: false,
            }
        }
    }

    impl FallbackRasterizer for Metered {
        fn rasterize(
            &mut self,
            _items: &[DisplayItem],
            _images: &std::collections::BTreeMap<ImageKey, Arc<ImageData>>,
            _t: &Transform2D,
            bounds: Rect,
            scale: f32,
        ) -> Option<RasterLayer> {
            self.layers += 1;
            self.caps.push(self.cap);
            self.last = if self.spend_all {
                self.cap.saturating_add(self.cap / 4)
            } else {
                self.work_per_layer
            };
            Some(RasterLayer {
                width: (bounds.width() * scale) as u32,
                height: (bounds.height() * scale) as u32,
                pixels: Arc::new(Vec::new()),
                scale,
                content_hash: 0,
            })
        }
        fn set_work_cap(&mut self, cap: u64) {
            self.cap = cap;
        }
        fn work_done(&self) -> u64 {
            self.last
        }
        fn work_refused(&self) -> bool {
            self.spend_all
        }
        fn work_dropped(&self) -> bool {
            self.drop_all
        }
    }

    /// What the GPUI backend declares: no rounded or path or text clips, no
    /// group opacity, blend modes or filters, no radial or conic gradients,
    /// no complex borders, no rotation.
    fn gpui_like() -> Capabilities {
        Capabilities {
            rounded_clips: false,
            non_axis_aligned_transforms: false,
            group_opacity: false,
            blend_modes: false,
            filters: false,
            radial_gradients: false,
            conic_gradients: false,
            complex_borders: false,
            path_clips: false,
            text_clips: false,
            ..Capabilities::ALL
        }
    }

    fn big() -> FrameParams {
        FrameParams {
            viewport: Rect::new(0.0, 0.0, 1280.0, 800.0),
            scale: 2.0,
            clear_color: Color::WHITE,
        }
    }

    fn view() -> Rect {
        Rect::new(0.0, 0.0, 1280.0, 800.0)
    }

    fn fill(r: Rect, shade: u8) -> DisplayItem {
        DisplayItem::Rect {
            rect: r,
            radii: CornerRadii::ZERO,
            color: Color::from_rgba8(shade, 90, 160, 255),
        }
    }

    /// Composite `dl` twice (cold, then with the layer cache warm) and
    /// return both frames' stats, the number of layers rasterized, and what
    /// the compat log holds afterwards.
    fn two_frames(
        dl: &DisplayList,
        caps: Capabilities,
        work_per_layer: u64,
    ) -> (
        CompositeStats,
        CompositeStats,
        u32,
        Vec<ferrite_gfx::CompatEntry>,
    ) {
        let log = ferrite_gfx::CompatLog::new();
        let mut driver = Driver::new();
        let mut raster = Metered::new(work_per_layer);
        let (cold, warm) = log.scope(None, || {
            let mut a = Recorder {
                caps: Some(caps),
                ..Default::default()
            };
            let cold = driver.composite(dl, &big(), &HashMap::new(), &mut a, &mut raster);
            let mut b = Recorder {
                caps: Some(caps),
                ..Default::default()
            };
            let warm = driver.composite(dl, &big(), &HashMap::new(), &mut b, &mut raster);
            (cold, warm)
        });
        (cold, warm, raster.layers, log.entries())
    }

    fn budget_entries(entries: &[ferrite_gfx::CompatEntry]) -> usize {
        entries
            .iter()
            .filter(|e| &*e.feature == "paint budget exceeded (simplified)")
            .count()
    }

    /// The frame is bounded, simplified, reported exactly once, and the same
    /// whether or not the layers were already cached.
    fn assert_bounded(dl: &DisplayList, work_per_layer: u64) {
        let (cold, warm, layers, entries) = two_frames(dl, gpui_like(), work_per_layer);
        assert!(cold.fallback_work <= FRAME_BUDGET, "{cold:?}");
        assert!(cold.fallback_pixels <= FRAME_LAYER_PIXELS, "{cold:?}");
        assert!(cold.degraded > 0, "{cold:?}");
        assert_eq!(budget_entries(&entries), 1, "{entries:?}");
        assert_eq!(
            entries.iter().map(|e| e.count).sum::<u64>(),
            2,
            "once a frame"
        );
        assert_eq!(cold.fallback_work, warm.fallback_work);
        assert_eq!(cold.fallback_pixels, warm.fallback_pixels);
        assert_eq!(cold.degraded, warm.degraded);
        assert_eq!(warm.layers_rasterized, 0, "second frame reuses the layers");
        // The frame's budget bounds the layers (a thousand-ms frame holds
        // far more than the 120-ms one did, which allowed eight).
        assert!(layers <= 64, "{layers} layers");
    }

    #[test]
    fn nested_rounded_clips_are_bounded_and_reported_once() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..300u32 {
            dl.push(DisplayItem::PushClip {
                rect: view(),
                radii: CornerRadii::uniform(24.0),
            });
            dl.push(fill(view(), (i % 200) as u8));
        }
        for _ in 0..300 {
            dl.push(DisplayItem::PopClip);
        }
        assert_bounded(&dl, 0);
    }

    #[test]
    fn nested_clip_paths_are_bounded_and_reported_once() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..300u32 {
            dl.push(clip_path(
                vec![
                    PathVerb::MoveTo(Point::new(0.0, 0.0)),
                    PathVerb::LineTo(Point::new(1280.0, 0.0)),
                    PathVerb::LineTo(Point::new(0.0, 800.0)),
                    PathVerb::Close,
                ],
                view(),
            ));
            dl.push(fill(view(), (i % 200) as u8));
        }
        for _ in 0..300 {
            dl.push(DisplayItem::PopClip);
        }
        assert_bounded(&dl, 0);
    }

    #[test]
    fn nested_opacity_groups_are_bounded_and_reported_once() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..300u32 {
            dl.push(context(view(), false, 0.9, vec![]));
            dl.push(fill(view(), (i % 200) as u8));
        }
        for _ in 0..300 {
            dl.push(DisplayItem::PopStackingContext);
        }
        assert_bounded(&dl, 0);
    }

    #[test]
    fn hundreds_of_blurred_boxes_are_bounded_and_reported_once() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..200u32 {
            dl.push(context(view(), false, 1.0, vec![Filter::Blur(60.0)]));
            dl.push(fill(view(), (i % 200) as u8));
            dl.push(DisplayItem::PopStackingContext);
        }
        assert_bounded(&dl, 0);
    }

    #[test]
    fn rotated_siblings_are_bounded_by_pixels_and_reported_once() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..400u32 {
            dl.push(DisplayItem::PushStackingContext(StackingContext {
                bounds: view(),
                transform: Transform2D::rotation(0.01 + i as f32 * 0.001),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                filters: vec![],
                id: u64::from(i),
                fixed: false,
                isolate: false,
            }));
            dl.push(fill(view(), (i % 200) as u8));
            dl.push(DisplayItem::PopStackingContext);
        }
        assert_bounded(&dl, 0);
    }

    #[test]
    fn what_a_layer_really_cost_counts_when_it_is_above_the_estimate() {
        // One rounded clip with two fills is cheap by the estimate; a layer
        // that reports a huge cost (a rasterizer that did more than
        // predicted) uses up the frame, and the next one is simplified.
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..3u32 {
            dl.push(DisplayItem::PushClip {
                rect: Rect::new(0.0, i as f32 * 100.0, 1280.0, 90.0),
                radii: CornerRadii::uniform(10.0),
            });
            dl.push(fill(view(), 1));
            dl.push(fill(view(), 2));
            dl.push(DisplayItem::PopClip);
        }
        let (cold, warm, _, entries) = two_frames(&dl, gpui_like(), FRAME_BUDGET);
        assert!(cold.fallback_work >= FRAME_BUDGET, "{cold:?}");
        assert!(cold.degraded > 0, "{cold:?}");
        assert_eq!(cold.degraded, warm.degraded, "cache state changes nothing");
        assert_eq!(budget_entries(&entries), 1);
    }

    #[test]
    fn honest_pages_are_not_simplified() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        // A card with rounded corners and a shadow-less body, an overlay at
        // 80% opacity, and a rotated badge: a normal page's worth of effects.
        dl.push(DisplayItem::PushClip {
            rect: Rect::new(100.0, 100.0, 600.0, 400.0),
            radii: CornerRadii::uniform(16.0),
        });
        dl.push(fill(Rect::new(100.0, 100.0, 600.0, 200.0), 10));
        dl.push(fill(Rect::new(100.0, 300.0, 600.0, 200.0), 20));
        dl.push(DisplayItem::PopClip);
        dl.push(context(
            Rect::new(0.0, 0.0, 1280.0, 800.0),
            false,
            0.8,
            vec![],
        ));
        dl.push(fill(Rect::new(0.0, 0.0, 1280.0, 800.0), 30));
        dl.push(DisplayItem::PopStackingContext);
        dl.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(900.0, 100.0, 100.0, 40.0),
            transform: Transform2D::rotation(0.3),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: vec![],
            id: 99,
            fixed: false,
            isolate: false,
        }));
        dl.push(fill(Rect::new(900.0, 100.0, 100.0, 40.0), 40));
        dl.push(DisplayItem::PopStackingContext);
        let (cold, warm, layers, entries) = two_frames(&dl, gpui_like(), 0);
        assert_eq!(cold.degraded, 0, "{cold:?}");
        assert_eq!(warm.degraded, 0);
        assert_eq!(budget_entries(&entries), 0, "{entries:?}");
        // The rounded card and the rotated badge are layers; the overlay is
        // one fill with an opacity, which is that fill's alpha and needs
        // none.
        assert_eq!(layers, 2, "the effects are still rasterized");
    }

    #[test]
    fn budget_degrades_outermost_clips_first() {
        // Four hundred nested rounded clips, more than the budget holds: the
        // outer ones are drawn square (natively), the inner ones keep their
        // corners.
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..400u32 {
            dl.push(DisplayItem::PushClip {
                rect: view(),
                radii: CornerRadii::uniform(24.0),
            });
            dl.push(fill(view(), (i % 20) as u8 * 10));
        }
        for _ in 0..400 {
            dl.push(DisplayItem::PopClip);
        }
        let mut driver = Driver::new();
        let mut raster = Metered::new(0);
        let mut rec = Recorder {
            caps: Some(gpui_like()),
            ..Default::default()
        };
        let log = ferrite_gfx::CompatLog::new();
        let stats = log.scope(None, || {
            driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
        });
        assert!(stats.degraded >= 1 && stats.degraded < 400, "{stats:?}");
        let square = rec
            .log
            .iter()
            .take_while(|l| *l == "clip" || l.starts_with("rect"))
            .count();
        assert!(
            square > 0,
            "the outer clips are native and square: {:?}",
            rec.log
        );
        assert_eq!(raster.layers, 1, "the inner ones are one layer");
    }

    #[test]
    fn the_estimate_is_a_pure_function_of_the_list() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for _ in 0..50 {
            dl.push(DisplayItem::PushClip {
                rect: view(),
                radii: CornerRadii::uniform(8.0),
            });
            dl.push(fill(view(), 5));
        }
        for _ in 0..50 {
            dl.push(DisplayItem::PopClip);
        }
        let run = |work| {
            let (cold, _, layers, _) = two_frames(&dl, gpui_like(), work);
            (
                cold.fallback_work,
                cold.fallback_pixels,
                cold.degraded,
                layers,
            )
        };
        assert_eq!(run(0), run(0));
        // Different real work below the estimate changes nothing.
        assert_eq!(run(0), run(1));
    }

    /// Layers that look cheap but spend all they are given (a rasterizer
    /// that ends up doing far more than predicted): the cap each is given is
    /// what is left, so the frame stays within a quarter over its budget.
    /// Every layer is rasterized under the same cap, whatever the frame has
    /// left: the result of a layer then depends on its content alone, and
    /// the cache can key on that. The frame budget decides only whether a
    /// layer is admitted.
    #[test]
    fn every_layer_is_made_under_the_same_cap() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        for i in 0..6u32 {
            dl.push(DisplayItem::PushStackingContext(StackingContext {
                bounds: view(),
                transform: Transform2D::rotation(0.1 + i as f32 * 0.01),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                filters: vec![],
                id: u64::from(i),
                fixed: false,
                isolate: false,
            }));
            dl.push(fill(view(), 9));
            dl.push(DisplayItem::PopStackingContext);
        }
        let mut raster = Metered::new(0);
        raster.spend_all = true;
        let mut driver = Driver::new();
        let mut rec = Recorder {
            caps: Some(gpui_like()),
            ..Default::default()
        };
        let log = ferrite_gfx::CompatLog::new();
        let stats = log.scope(None, || {
            driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
        });
        assert!(raster.caps.len() >= 2, "{:?}", raster.caps);
        assert!(
            raster.caps.iter().all(|c| *c == LAYER_CAP),
            "{:?}",
            raster.caps
        );
        assert!(stats.fallback_work <= FRAME_BUDGET + LAYER_CAP, "{stats:?}");
        assert!(stats.degraded > 0, "{stats:?}");
        // What was not admitted is still on screen, drawn natively.
        assert_eq!(
            rec.log.iter().filter(|l| l.starts_with("rect")).count() as u32,
            stats.degraded,
            "{:?}",
            rec.log
        );
    }

    /// C4: a layer is cached by content alone. Another layer that changes
    /// every frame, drawn before it (a spinner), changes what is left of
    /// the frame and nothing else: the layers after it are not made again,
    /// not even one that ran into its cap or lost content.
    #[test]
    fn an_animated_layer_does_not_remake_the_ones_after_it() {
        let rotated = |id: u64, angle: f32| {
            [
                DisplayItem::PushStackingContext(StackingContext {
                    bounds: view(),
                    transform: Transform2D::rotation(angle),
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    filters: vec![],
                    id,
                    fixed: false,
                    isolate: false,
                }),
                fill(view(), 9),
                DisplayItem::PopStackingContext,
            ]
        };
        for (spend_all, drop_all) in [(false, false), (true, false), (true, true)] {
            let mut driver = Driver::new();
            let mut raster = Metered::new(1_000);
            raster.spend_all = spend_all;
            raster.drop_all = drop_all;
            let mut still = 0;
            let mut shown = Vec::new();
            for frame in 0..4u32 {
                let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
                dl.items.extend(rotated(1, 0.1 + frame as f32 * 0.1));
                dl.items.extend(rotated(2, 0.5));
                let before = raster.layers;
                let mut rec = Recorder {
                    caps: Some(gpui_like()),
                    ..Default::default()
                };
                let log = ferrite_gfx::CompatLog::new();
                let stats = log.scope(None, || {
                    driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
                });
                if frame > 0 {
                    still += raster.layers - before;
                }
                shown.push((stats.degraded, rec.log.len()));
            }
            // Frames 1..4: the spinner is made each time, the other once.
            assert_eq!(
                still, 3,
                "spend_all {spend_all} drop_all {drop_all}: only the spinner is made again ({shown:?})"
            );
            assert!(
                shown.windows(2).all(|w| w[0] == w[1]),
                "the page looks the same every frame: {shown:?}"
            );
        }
    }

    /// A layer that lost content to the hard stop is not shown: its range
    /// is drawn natively and counted, and the attempt is remembered.
    #[test]
    fn a_layer_that_lost_content_is_drawn_natively_and_remembered() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        dl.push(DisplayItem::PushClip {
            rect: view(),
            radii: CornerRadii::uniform(24.0),
        });
        dl.push(fill(view(), 3));
        dl.push(fill(view(), 4));
        dl.push(DisplayItem::PopClip);
        let mut driver = Driver::new();
        let mut raster = Metered::new(1_000);
        raster.drop_all = true;
        for frame in 0..3 {
            let mut rec = Recorder {
                caps: Some(gpui_like()),
                ..Default::default()
            };
            let log = ferrite_gfx::CompatLog::new();
            let stats = log.scope(None, || {
                driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
            });
            assert!(stats.degraded >= 1, "frame {frame}: {stats:?}");
            assert_eq!(
                rec.log.iter().filter(|l| l.starts_with("rect")).count(),
                2,
                "the content is there, with a square clip: {:?}",
                rec.log
            );
            assert!(
                !rec.log.iter().any(|l| l.starts_with("layer")),
                "{:?}",
                rec.log
            );
        }
        assert_eq!(raster.layers, 1, "tried once");
    }

    /// The attempts at a nest are the same in every frame: what a level cost
    /// in the first one is not free for the level inside it in the next.
    #[test]
    fn a_nest_that_lost_content_is_not_tried_level_by_level() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        let levels = 40;
        for _ in 0..levels {
            dl.push(DisplayItem::PushClip {
                rect: view(),
                radii: CornerRadii::uniform(24.0),
            });
        }
        dl.push(fill(view(), 3));
        dl.push(fill(view(), 4));
        for _ in 0..levels {
            dl.push(DisplayItem::PopClip);
        }
        let mut driver = Driver::new();
        let mut raster = Metered::new(FRAME_BUDGET / 2);
        raster.drop_all = true;
        let mut made = Vec::new();
        for _ in 0..4 {
            let mut rec = Recorder {
                caps: Some(gpui_like()),
                ..Default::default()
            };
            let log = ferrite_gfx::CompatLog::new();
            log.scope(None, || {
                driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
            });
            made.push(raster.layers);
        }
        assert!(
            made[0] >= 1 && made.iter().all(|m| *m == made[0]),
            "{made:?}"
        );
    }

    #[test]
    fn opacity_filters_are_opacity_in_the_simple_form() {
        let sc = StackingContext {
            id: 1,
            bounds: view(),
            transform: Transform2D::IDENTITY,
            opacity: 0.5,
            blend_mode: BlendMode::Normal,
            filters: vec![Filter::Opacity(0.5), Filter::Blur(2.0)],
            fixed: false,
            isolate: false,
        };
        assert!((plain_opacity(&sc) - 0.25).abs() < 1e-6);
    }

    /// C2 and C3: past the budget an image under an opacity is still
    /// drawn with it (as a layer of its own) while the allowance for these
    /// lasts, and after that whole or left out, whichever is nearer.
    #[test]
    fn images_under_opacity_past_the_budget() {
        let key = ImageKey(1);
        let build = |opacity: f32| {
            let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
            dl.images.insert(
                key,
                Arc::new(ImageData::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
            );
            // What spends the budget: rotated layers that run into their cap.
            for i in 0..6u32 {
                dl.push(DisplayItem::PushStackingContext(StackingContext {
                    bounds: view(),
                    transform: Transform2D::rotation(0.1 + i as f32 * 0.01),
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    filters: vec![],
                    id: u64::from(i),
                    fixed: false,
                    isolate: false,
                }));
                dl.push(fill(view(), 9));
                dl.push(DisplayItem::PopStackingContext);
            }
            // Contexts with an image and a fill: no fold, no group on a
            // backend without group opacity.
            for i in 0..100u32 {
                let r = Rect::new((i % 10) as f32 * 20.0, (i / 10) as f32 * 20.0, 16.0, 16.0);
                dl.push(context(r, false, opacity, vec![]));
                dl.push(fill(r, 1));
                dl.push(DisplayItem::Image {
                    rect: r,
                    clip: r,
                    radii: CornerRadii::ZERO,
                    image: key,
                    rendering: ImageRendering::Auto,
                });
                dl.push(DisplayItem::PopStackingContext);
            }
            dl
        };
        let run = |opacity: f32| {
            let dl = build(opacity);
            let mut raster = Metered::new(0);
            raster.spend_all = true;
            let mut driver = Driver::new();
            let mut rec = Recorder {
                caps: Some(gpui_like()),
                ..Default::default()
            };
            let log = ferrite_gfx::CompatLog::new();
            let stats = log.scope(None, || {
                driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
            });
            let count = |p: &str| rec.log.iter().filter(|l| l.starts_with(p)).count();
            (stats, count("image"), count("layer"))
        };
        let (stats, images, layers) = run(0.8);
        assert!(stats.degraded > 0, "{stats:?}");
        assert!(
            images > 0 && images < 100,
            "whole past the allowance: {images}"
        );
        assert!(layers >= 60, "the first 64 are layers: {layers}");
        let (_, images, layers) = run(0.3);
        assert_eq!(images, 0, "left out past the allowance, not drawn whole");
        assert!(layers >= 60, "{layers}");
    }

    /// Looking at a range (to resolve, hash and predict it) is bounded per
    /// frame, not per level: a list that nests clips a thousand deep around
    /// many fills is not looked at a thousand times over (measured in
    /// release with 2,000 levels around 5 million fills: 328 s before, 0.3 s
    /// after; `examples/worst_case.rs` `deep_clips_max_items`).
    #[test]
    fn deep_nesting_around_many_items_is_not_looked_at_per_level() {
        let mut dl = DisplayList::new(Size::new(1280.0, 800.0), Color::WHITE);
        let levels = 1_500usize;
        for i in 0..levels {
            dl.push(DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 1280.0 - i as f32 * 0.1, 800.0),
                radii: CornerRadii::uniform(8.0),
            });
        }
        for i in 0..200_000usize {
            dl.push(fill(
                Rect::new((i % 1200) as f32, ((i / 1200) % 780) as f32, 4.0, 4.0),
                (i % 200) as u8,
            ));
        }
        for _ in 0..levels {
            dl.push(DisplayItem::PopClip);
        }
        let mut driver = Driver::new();
        let mut raster = Metered::new(0);
        let mut rec = Recorder {
            caps: Some(gpui_like()),
            ..Default::default()
        };
        let log = ferrite_gfx::CompatLog::new();
        let stats = log.scope(None, || {
            driver.composite(&dl, &big(), &HashMap::new(), &mut rec, &mut raster)
        });
        // 1,500 x 200,000 = 300 million looks without the bound.
        assert!(stats.degraded > 0 && raster.layers <= 2, "{stats:?}");
        assert_eq!(
            rec.log.iter().filter(|l| l.starts_with("rect")).count(),
            200_000,
            "every fill is still drawn"
        );
    }
}
