//! Backend-independent display-list walker.
//!
//! Responsibilities:
//! - viewport culling of items and whole structural ranges,
//! - mapping scroll frames to clip + translate (with UI-side scroll overrides so
//!   scrolling never waits for the engine),
//! - deciding, per item / per structural range, whether the backend can draw it
//!   natively or whether it must be rasterized by the software backend into a
//!   cached [`RasterLayer`] (the "GPUI-native vs software-fallback split"),
//! - caching those layers across frames, keyed by content hash, so unchanged
//!   fallback content is never re-rasterized.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use ferrite_gfx::{CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::{
    BorderStyle, DisplayItem, DisplayList, ExtendMode, Filter, ImageData, ImageKey, ScrollId,
    StackingContext,
};

use crate::backend::{Capabilities, Compositor, FallbackRasterizer, FrameParams, RasterLayer};

/// Largest fallback layer edge in device pixels; bigger layers are rasterized
/// at a reduced scale (blurrier but bounded memory).
pub const MAX_LAYER_EDGE: f32 = 4096.0;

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
#[derive(Default)]
pub struct Driver {
    pub cache: LayerCache,
}

/// What a structural push turned into, so the matching pop can undo it.
enum Opened {
    Nothing,
    Clip,
    Transform,
    TransformAndGroup,
    Group,
    /// Scroll frame: clip + translate.
    Scroll,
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

/// Per-leaf-item native support check.
fn leaf_supported(item: &DisplayItem, caps: &Capabilities) -> bool {
    let radii_ok = |r: &CornerRadii| caps.elliptical_radii || r.is_circular();
    match item {
        DisplayItem::Rect { radii, .. } => radii_ok(radii),
        DisplayItem::Border(b) => {
            radii_ok(&b.radii)
                && (caps.complex_borders
                    || b.is_uniform_solid()
                    || b.sides()
                        .iter()
                        .all(|s| !s.style.is_visible() || s.width <= 0.0))
        }
        DisplayItem::LinearGradient(g) => {
            radii_ok(&g.radii)
                && (caps.multi_stop_linear_gradients
                    || (g.stops.len() <= 2 && g.extend == ExtendMode::Clamp))
        }
        DisplayItem::RadialGradient(g) => caps.radial_gradients && radii_ok(&g.radii),
        DisplayItem::ConicGradient(g) => caps.conic_gradients && radii_ok(&g.radii),
        DisplayItem::BoxShadow(s) => radii_ok(&s.radii),
        DisplayItem::Image { radii, .. } => radii_ok(radii),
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
/// by filter spill, mapped through its transform. This is the extent the
/// driver culls with and rasterizes fallback layers for.
pub fn stacking_context_extent(sc: &StackingContext) -> Rect {
    let (ox, oy) = filter_outset(&sc.filters);
    sc.transform.outer_rect(&sc.bounds.inflate(ox, oy))
}

/// Extra paint extent added by filters (blur / drop-shadow spill).
fn filter_outset(filters: &[Filter]) -> (f32, f32) {
    let mut ox: f32 = 0.0;
    let mut oy: f32 = 0.0;
    for f in filters {
        match f {
            Filter::Blur(r) => {
                ox += 3.0 * r.max(0.0);
                oy += 3.0 * r.max(0.0);
            }
            Filter::DropShadow { offset, blur, .. } => {
                ox += 3.0 * blur.max(0.0) + offset.x.abs();
                oy += 3.0 * blur.max(0.0) + offset.y.abs();
            }
            _ => {}
        }
    }
    (ox, oy)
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

impl Driver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Composite `list` onto `backend`. `scroll_offsets` overrides the scroll
    /// position of scroll frames (UI-driven smooth scrolling).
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
        let caps = backend.capabilities();
        let pops = match_pops(items);
        let mut stats = CompositeStats::default();

        backend.begin_frame(params);

        // Accumulated transform from current space to root (page) space, and
        // the stack of what each open push did on the backend.
        let mut transforms: Vec<Transform2D> = vec![Transform2D::IDENTITY];
        let mut opened: Vec<Opened> = Vec::new();
        // Same clamp as the software backend: hostile or degenerate scales
        // must not blow up fallback-layer sizes or rasterization time.
        let scale = if params.scale.is_finite() && params.scale > 0.0 {
            params.scale.clamp(1.0 / 64.0, 64.0)
        } else {
            1.0
        };
        // A non-finite viewport shows nothing (and must not cull nothing).
        if !params.viewport.is_finite() || params.viewport.is_empty() {
            backend.end_frame();
            return stats;
        }

        let mut i = 0usize;
        while i < items.len() {
            let current = *transforms.last().unwrap_or(&Transform2D::IDENTITY);
            // Viewport expressed in the current space (for culling & layer bounds).
            let local_viewport = current
                .inverse()
                .map(|inv| inv.outer_rect(&params.viewport))
                .unwrap_or(params.viewport);
            let item = &items[i];
            match item {
                DisplayItem::PushClip { rect, radii } => {
                    let end = pops[i];
                    if rect.intersection(&local_viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if needs_rounded(radii) && !caps.rounded_clips {
                        self.draw_fallback(
                            items,
                            i,
                            end,
                            *rect,
                            &local_viewport,
                            current,
                            scale,
                            images,
                            backend,
                            fallback,
                            &mut stats,
                        );
                        i = end.saturating_add(1);
                        continue;
                    }
                    backend.push_clip(*rect, radii);
                    opened.push(Opened::Clip);
                }
                DisplayItem::PushStackingContext(sc) => {
                    let end = pops[i];
                    let extent = stacking_context_extent(sc);
                    if sc.opacity <= 0.0 || extent.intersection(&local_viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    if !stacking_supported(sc, &caps) {
                        self.draw_fallback(
                            items,
                            i,
                            end,
                            extent,
                            &local_viewport,
                            current,
                            scale,
                            images,
                            backend,
                            fallback,
                            &mut stats,
                        );
                        i = end.saturating_add(1);
                        continue;
                    }
                    let has_transform = !sc.transform.is_identity();
                    let has_group = sc.opacity < 1.0
                        || sc.blend_mode != ferrite_paint::BlendMode::Normal
                        || !sc.filters.is_empty();
                    if has_transform {
                        backend.push_transform(&sc.transform);
                        transforms.push(sc.transform.then(&current));
                    }
                    if has_group {
                        backend.push_group(sc.bounds, sc.opacity, sc.blend_mode, &sc.filters);
                    }
                    opened.push(match (has_transform, has_group) {
                        (true, true) => Opened::TransformAndGroup,
                        (true, false) => Opened::Transform,
                        (false, true) => Opened::Group,
                        (false, false) => Opened::Nothing,
                    });
                }
                DisplayItem::PushScrollFrame {
                    id, clip, offset, ..
                } => {
                    let end = pops[i];
                    if clip.intersection(&local_viewport).is_none() {
                        stats.items_culled += 1;
                        i = end.saturating_add(1);
                        continue;
                    }
                    let off = scroll_offsets.get(id).copied().unwrap_or(*offset);
                    let t = Transform2D::translation(-off.x, -off.y);
                    backend.push_clip(*clip, &CornerRadii::ZERO);
                    backend.push_transform(&t);
                    transforms.push(t.then(&current));
                    opened.push(Opened::Scroll);
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame => match opened.pop() {
                    Some(Opened::Clip) => backend.pop_clip(),
                    Some(Opened::Transform) => {
                        backend.pop_transform();
                        transforms.pop();
                    }
                    Some(Opened::TransformAndGroup) => {
                        backend.pop_group();
                        backend.pop_transform();
                        transforms.pop();
                    }
                    Some(Opened::Group) => backend.pop_group(),
                    Some(Opened::Scroll) => {
                        backend.pop_transform();
                        backend.pop_clip();
                        transforms.pop();
                    }
                    Some(Opened::Nothing) | None => {}
                },
                leaf => {
                    let Some(bounds) = leaf.paint_bounds() else {
                        i += 1;
                        continue;
                    };
                    if !bounds.is_finite() || bounds.intersection(&local_viewport).is_none() {
                        stats.items_culled += 1;
                        i += 1;
                        continue;
                    }
                    if leaf_supported(leaf, &caps) {
                        Self::draw_leaf(leaf, images, backend);
                        stats.items_drawn += 1;
                    } else {
                        self.draw_fallback(
                            items,
                            i,
                            i,
                            bounds,
                            &local_viewport,
                            current,
                            scale,
                            images,
                            backend,
                            fallback,
                            &mut stats,
                        );
                    }
                }
            }
            i += 1;
        }

        // Close anything left open by an unbalanced list.
        while let Some(o) = opened.pop() {
            match o {
                Opened::Clip => backend.pop_clip(),
                Opened::Transform => backend.pop_transform(),
                Opened::TransformAndGroup => {
                    backend.pop_group();
                    backend.pop_transform();
                }
                Opened::Group => backend.pop_group(),
                Opened::Scroll => {
                    backend.pop_transform();
                    backend.pop_clip();
                }
                Opened::Nothing => {}
            }
        }

        backend.end_frame();
        self.cache.end_frame();
        stats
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

    /// Rasterize `items[start..=end]` (in the current space) into a cached
    /// layer covering `extent ∩ viewport` and draw it.
    #[allow(clippy::too_many_arguments)]
    fn draw_fallback<C: Compositor + ?Sized, F: FallbackRasterizer + ?Sized>(
        &mut self,
        items: &[DisplayItem],
        start: usize,
        end: usize,
        extent: Rect,
        local_viewport: &Rect,
        current: Transform2D,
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
        let Some(bounds) = extent.intersection(local_viewport).map(|b| b.round_out()) else {
            return;
        };
        // Device scale of the current space: CSS scale × any axis-aligned
        // scale already pushed on the backend.
        let space_scale = current.a.abs().max(current.d.abs()).max(f32::EPSILON);
        let mut layer_scale = scale * space_scale;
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
