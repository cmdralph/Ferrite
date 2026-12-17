//! [`SoftwareCompositor`]: the tiny-skia implementation of [`Compositor`].
//!
//! State per frame:
//! - a transform stack of *frame-device* transforms (local CSS px → device
//!   px of the output pixmap): `base = scale · translate(−viewport.origin)`,
//!   and every `push_transform(t)` post-multiplies `t` (applied first),
//! - a [`Surface`]: the root layer plus one offscreen layer per open
//!   compositing group, each with its own clip stack,
//! - a group stack recording what each `push_group` turned into.

use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, GlyphRasterizer, Point, Rect};
use ferrite_paint::display_list::ClipPath;
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, Filter, GlyphRun, ImageData, ImageKey,
    ImageRendering, LinearGradient, RadialGradient,
};
use tiny_skia::{
    FillRule, FilterQuality, Mask, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapPaint,
    PixmapRef, Shader, SpreadMode, Transform,
};

use crate::backend::{Capabilities, Compositor, FrameParams, RasterLayer};

use super::border::{
    BAND_RULE, BorderGeometry, SIDES, SidePaint, dash_outline, dot_outline, side_paint,
};
use super::filter::{apply_filters, group_extent};
use super::geom::{
    IRect, MAX_CLIP_PATH_VERBS, Snap, clip_path_to_ts, device_bounds, is_axis_aligned, is_usable,
    map_point, rrect_path, safe_device_path, snap_rect, snap_stroke, to_ts, uniform_scale,
    used_radii,
};
use super::gradient::{self, Geometry, Ramp, premul, to_u8};
use super::image_cache::ImageCache;
use super::target::{ClipShape, Layer, blend_coverage, blend_rgba, mul255};
use super::text::{CachedGlyph, GlyphCache, quantize_glyph_x, quantize_y};
use super::work::{self, Work};
use super::{MAX_SURFACE_EDGE, MAX_SURFACE_PIXELS};

/// Deepest nesting of offscreen groups; deeper groups render without their
/// effect (logged).
pub const MAX_GROUP_DEPTH: usize = 64;
/// Memory for all open group layers together.
const GROUP_MEMORY_BUDGET: usize = 512 * 1024 * 1024;
/// A filtered group's layer may be this many times larger than its visible
/// output (filter reach around the clip) before it is filtered over the
/// visible part only...
const MAX_FILTER_LAYER_RATIO: u64 = 16;
/// ...unless it is at most this many pixels anyway.
const MIN_FILTER_BUDGET_PIXELS: u64 = 1 << 20;
/// Memory for all materialized clip masks together.
const MASK_MEMORY_BUDGET: usize = 128 * 1024 * 1024;
/// Memory for the coverage bitmaps of all open text clips together; a text
/// clip beyond it clips everything (hostile nesting only: a full 4K frame
/// needs 8 MiB).
const COVERAGE_MEMORY_BUDGET: usize = 64 * 1024 * 1024;

/// Frame geometry: output size and the base device transform.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameSetup {
    pub width: u32,
    pub height: u32,
    /// Device px per CSS px actually used (after size caps).
    pub scale: f32,
    pub base: Transform,
    pub clear: Color,
}

/// Sanitize a device scale factor.
fn sanitize_scale(s: f32) -> f32 {
    if s.is_finite() && s > 0.0 {
        s.clamp(1.0 / 64.0, 64.0)
    } else {
        1.0
    }
}

/// Pixel length for a device extent (tolerating float noise like 110.00001).
fn device_len(v: f32) -> u32 {
    if v.is_finite() && v > 0.0 {
        ((v - 1e-3).ceil().max(1.0)).min(u32::MAX as f32) as u32
    } else {
        1
    }
}

/// Fit a `w × h` CSS px surface at `scale` within the surface caps by
/// reducing the scale uniformly. Returns `(scale, width, height)`.
pub(crate) fn fit_surface(w: f32, h: f32, scale: f32) -> (f32, u32, u32) {
    let mut s = scale;
    let (mut dw, mut dh) = (device_len(w * s), device_len(h * s));
    let over = |dw: u32, dh: u32| {
        dw > MAX_SURFACE_EDGE
            || dh > MAX_SURFACE_EDGE
            || u64::from(dw) * u64::from(dh) > MAX_SURFACE_PIXELS
    };
    if over(dw, dh) {
        let f = (MAX_SURFACE_EDGE as f32 / dw as f32)
            .min(MAX_SURFACE_EDGE as f32 / dh as f32)
            .min(((MAX_SURFACE_PIXELS as f64) / (f64::from(dw) * f64::from(dh))).sqrt() as f32);
        s *= f;
        dw = device_len(w * s).min(MAX_SURFACE_EDGE);
        dh = device_len(h * s).min(MAX_SURFACE_EDGE);
        while u64::from(dw) * u64::from(dh) > MAX_SURFACE_PIXELS {
            dw = (dw - dw / 64).max(1);
            dh = (dh - dh / 64).max(1);
        }
        tracing::warn!(
            requested_scale = scale,
            used_scale = s,
            "surface exceeds size limits; rendering at reduced scale"
        );
    }
    (s, dw, dh)
}

impl FrameSetup {
    pub fn for_params(p: &FrameParams) -> Self {
        let scale = sanitize_scale(p.scale);
        let vp = if p.viewport.is_finite() {
            p.viewport
        } else {
            Rect::ZERO
        };
        let (s, width, height) = fit_surface(vp.width().max(0.0), vp.height().max(0.0), scale);
        Self {
            width,
            height,
            scale: s,
            base: Transform::from_row(s, 0.0, 0.0, s, -vp.x() * s, -vp.y() * s),
            clear: p.clear_color,
        }
    }
}

/// Root layer + group layers, with clip-mask bookkeeping.
pub(crate) struct Surface {
    /// The frame's output; `None` before the first frame and after
    /// [`SoftwareCompositor::take_pixmap`] (drawing is then a no-op).
    pub root: Option<Layer>,
    pub stack: Vec<Layer>,
    mask_bytes: usize,
    /// > 0 while inside a group that is invisible (opacity 0, clipped out).
    pub discard_depth: usize,
    /// What the frame may still spend (see [`work`]).
    pub work: Work,
}

impl Surface {
    fn new(root: Option<Layer>, work: Work) -> Self {
        Self {
            root,
            stack: Vec::new(),
            mask_bytes: 0,
            discard_depth: 0,
            work,
        }
    }

    pub fn top(&self) -> Option<&Layer> {
        self.stack.last().or(self.root.as_ref())
    }

    pub fn top_mut(&mut self) -> Option<&mut Layer> {
        match self.stack.last_mut() {
            Some(l) => Some(l),
            None => self.root.as_mut(),
        }
    }

    /// Frame-device coordinates of the top layer's pixel (0,0).
    pub fn origin(&self) -> (i32, i32) {
        self.top().map_or((0, 0), |l| l.origin)
    }

    pub fn clip_bounds(&self) -> IRect {
        self.top().map_or(IRect::EMPTY, Layer::clip_bounds)
    }

    fn evict_masks(&mut self) {
        let n = self.stack.len();
        let mut freed = self.root.as_mut().map_or(0, |r| r.evict_masks(n == 0));
        for (i, l) in self.stack.iter_mut().enumerate() {
            freed += l.evict_masks(i + 1 == n);
        }
        self.mask_bytes = self.mask_bytes.saturating_sub(freed);
    }

    /// Decide how drawing into `draw` (top-layer pixels) is clipped:
    /// `None` = invisible, `Some(false)` = unclipped, `Some(true)` = through
    /// the top clip mask (materialized here).
    fn prepare(&mut self, draw: &IRect) -> Option<bool> {
        if self.discard_depth > 0 || draw.is_empty() {
            return None;
        }
        let top = self.top()?;
        if !top.needs_mask(draw)? {
            return Some(false);
        }
        if top.top_mask().is_none() {
            let need = top.extent().area() as usize;
            let units = top.mask_cost();
            // Past the budget the shapes still to apply become the
            // rectangles that bound them: no path is rasterized, and a
            // clip of nothing but rectangles needs no mask at all.
            if !self.work.effect(units, "clip masks") {
                self.top_mut()?.degrade_unmasked_clips();
                let top = self.top()?;
                if !top.needs_mask(draw)? {
                    return Some(false);
                }
                let copy = top.extent().area().saturating_mul(work::MASK_COPY);
                if !self.work.draw(copy, "clip masks") {
                    return None;
                }
            }
            if self.mask_bytes + need > MASK_MEMORY_BUDGET {
                self.evict_masks();
            }
            let added = self.top_mut()?.ensure_top_mask()?;
            self.mask_bytes += added;
        }
        Some(true)
    }

    /// Run `f` on the top layer's pixmap with the clip mask that drawing into
    /// `bounds` needs. Returns `None` when nothing would be visible.
    pub fn draw<R>(
        &mut self,
        bounds: IRect,
        f: impl FnOnce(&mut Pixmap, Option<&Mask>) -> R,
    ) -> Option<R> {
        let use_mask = self.prepare(&bounds)?;
        let area = bounds.intersect(&self.clip_bounds()).area();
        let units = area
            .saturating_mul(if use_mask {
                work::MASKED_FILL
            } else {
                work::FILL
            })
            .saturating_add(work::CALL);
        if !self.work.draw(units, "drawing") {
            return None;
        }
        let layer = self.top_mut()?;
        let mask = if use_mask {
            Some(layer.clips.last()?.mask.as_ref()?)
        } else {
            None
        };
        Some(f(&mut layer.pixmap, mask))
    }

    /// Like [`draw`](Self::draw) for a fill that writes `direct` pixels of
    /// `bounds` itself, with full coverage: only the rest is charged as a
    /// fill through the mask.
    pub fn draw_split<R>(
        &mut self,
        bounds: IRect,
        direct: u64,
        f: impl FnOnce(&mut Pixmap, Option<&Mask>) -> R,
    ) -> Option<R> {
        let use_mask = self.prepare(&bounds)?;
        let area = bounds.intersect(&self.clip_bounds()).area();
        let rest = area.saturating_sub(direct);
        let units = rest
            .saturating_mul(if use_mask {
                work::MASKED_FILL
            } else {
                work::FILL
            })
            .saturating_add(direct.saturating_mul(work::FILL))
            .saturating_add(work::CALL);
        if !self.work.draw(units, "drawing") {
            return None;
        }
        let layer = self.top_mut()?;
        let mask = if use_mask {
            Some(layer.clips.last()?.mask.as_ref()?)
        } else {
            None
        };
        Some(f(&mut layer.pixmap, mask))
    }

    /// Fill a path given in top-layer pixel coordinates.
    pub fn fill_device(&mut self, path: Path, paint: &Paint, rule: FillRule) {
        if self.discard_depth > 0 {
            return;
        }
        let visible = self.clip_bounds();
        if visible.is_empty() {
            return;
        }
        let Some(path) = safe_device_path(path, &visible) else {
            return;
        };
        let Some(b) = IRect::from_ts_rect(&path.bounds()) else {
            return;
        };
        self.draw(b.inflate(1), |pm, mask| {
            pm.fill_path(&path, paint, rule, Transform::identity(), mask)
        });
    }

    /// Composite a premultiplied pixmap whose pixel (0,0) lands at top-layer
    /// pixel `at`.
    pub fn composite(&mut self, src: &Pixmap, at: (i32, i32), paint: &PixmapPaint) {
        let rect = IRect::new(
            at.0,
            at.1,
            at.0.saturating_add(i32::try_from(src.width()).unwrap_or(i32::MAX)),
            at.1.saturating_add(i32::try_from(src.height()).unwrap_or(i32::MAX)),
        );
        // A large layer over the page (a group, a shadow): blended row by
        // row (the same arithmetic as the glyph and image blends), not
        // through the rasterizer's pipeline, which costs several times as
        // much. Smaller ones keep the rasterizer's own rounding.
        if paint.blend_mode == tiny_skia::BlendMode::SourceOver
            && paint.quality == FilterQuality::Nearest
            && rect.area() >= DIRECT_MIN_PIXELS
        {
            let opacity = (paint.opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
            self.draw(rect, |pm, mask| {
                blend_rgba(
                    pm,
                    &rect,
                    src.data(),
                    src.width() as usize,
                    at,
                    opacity,
                    mask,
                )
            });
            return;
        }
        self.draw(rect, |pm, mask| {
            pm.draw_pixmap(
                rect.x0,
                rect.y0,
                src.as_ref(),
                paint,
                Transform::identity(),
                mask,
            )
        });
    }

    fn release_layer(&mut self, layer: &Layer) {
        self.mask_bytes = self.mask_bytes.saturating_sub(layer.mask_bytes());
    }
}

/// What a `push_group` turned into.
enum GroupEntry {
    /// An offscreen layer was pushed onto the surface.
    Layer(GroupEffect),
    /// Children render straight into the parent (no visible effect, or the
    /// effect could not be honoured within limits).
    Passthrough,
    /// Children are invisible; drawing is suppressed until the pop.
    Discard,
}

struct GroupEffect {
    opacity: f32,
    /// `Normal` composites with tiny-skia's source-over; every other mode
    /// goes through [`super::blend::composite`].
    blend: BlendMode,
    filters: Vec<Filter>,
    /// Device px per local unit, for filter lengths.
    filter_scale: f32,
    /// Linear part of the local → device transform (drop-shadow offsets).
    linear: Transform,
    bytes: usize,
}

fn filter_is_finite(f: &Filter) -> bool {
    match *f {
        Filter::Blur(v)
        | Filter::Brightness(v)
        | Filter::Contrast(v)
        | Filter::Grayscale(v)
        | Filter::HueRotate(v)
        | Filter::Invert(v)
        | Filter::Opacity(v)
        | Filter::Saturate(v)
        | Filter::Sepia(v) => v.is_finite(),
        Filter::DropShadow { offset, blur, .. } => {
            offset.x.is_finite() && offset.y.is_finite() && blur.is_finite()
        }
    }
}

/// Largest single buffer a transformed glyph run is composited into.
const MAX_RUN_BUFFER_PIXELS: u64 = 1 << 24;

/// A glyph's baseline origin in layer pixels, if finite and near the clip.
fn glyph_device_origin(
    ts: &Transform,
    g: &ferrite_paint::Glyph,
    cull: &IRect,
) -> Option<(f32, f32)> {
    if !(g.origin.x.is_finite() && g.origin.y.is_finite()) {
        return None;
    }
    let (dx, dy) = map_point(ts, g.origin.x, g.origin.y);
    let inside = dx.is_finite()
        && dy.is_finite()
        && dx >= cull.x0 as f32
        && dx <= cull.x1 as f32
        && dy >= cull.y0 as f32
        && dy <= cull.y1 as f32;
    inside.then_some((dx, dy))
}

/// `b` snapped to device pixels under `ts` the way GPUI snaps a bordered
/// quad: the border box's edges to the nearest device pixel, each painted
/// width to whole device pixels (at least one). Unchanged when `ts` rotates
/// or skews.
fn snap_border(b: &Border, ts: &Transform) -> Border {
    if !is_axis_aligned(ts) {
        return *b;
    }
    let side = |s: &ferrite_paint::BorderSide, scale: f32| ferrite_paint::BorderSide {
        width: if s.style.is_visible() {
            snap_stroke(s.width, scale)
        } else {
            s.width
        },
        ..*s
    };
    Border {
        rect: snap_rect(&b.rect, ts, Snap::Nearest),
        radii: b.radii,
        top: side(&b.top, ts.sy),
        right: side(&b.right, ts.sx),
        bottom: side(&b.bottom, ts.sy),
        left: side(&b.left, ts.sx),
    }
}

fn solid_paint(c: Color) -> Option<Paint<'static>> {
    let c = c.sanitized();
    if c.a <= 0.0 {
        return None;
    }
    let color = tiny_skia::Color::from_rgba(c.r, c.g, c.b, c.a)?;
    Some(Paint {
        shader: Shader::SolidColor(color),
        anti_alias: true,
        ..Paint::default()
    })
}

/// Clip a device path to `pm`'s extent and fill it there.
fn fill_into(pm: &mut Pixmap, path: Path, paint: &Paint, rule: FillRule, mask: Option<&Mask>) {
    let extent = IRect::from_size(pm.width(), pm.height());
    if let Some(p) = safe_device_path(path, &extent) {
        pm.fill_path(&p, paint, rule, Transform::identity(), mask);
    }
}

fn mask_path(mask: &mut Mask, path: Path, rule: FillRule) {
    let extent = IRect::from_size(mask.width(), mask.height());
    if let Some(p) = safe_device_path(path, &extent) {
        mask.fill_path(&p, rule, true, Transform::identity());
    }
}

fn intersect_mask(mask: &mut Mask, path: Path, rule: FillRule) {
    let extent = IRect::from_size(mask.width(), mask.height());
    match safe_device_path(path, &extent) {
        Some(p) => mask.intersect_path(&p, rule, true, Transform::identity()),
        None => mask.clear(),
    }
}

/// What a gradient costs in [`work`] units at each resolution it may be
/// rasterized at: see [`GradientCost::at`].
struct GradientCost {
    /// Pixels of the area the gradient covers (clip ∩ shape).
    pixels: u64,
    /// Of those, pixels written straight to the layer rather than through
    /// the rasterizer (no mask, away from the edges and corners).
    direct: u64,
    /// Work per pixel of generating the gradient pixel by pixel, and from a
    /// table.
    exact: u64,
    table: u64,
    /// Work to make the ramp and, for a table, the table.
    ramp: u64,
    lut: u64,
    /// Work per direct pixel written (opaque copy or blend).
    write: u64,
    /// Whether the gradient is constant along rows or columns.
    axis: bool,
    area: IRect,
}

impl GradientCost {
    fn new(geom: &Geometry, ramp: &Ramp, axis: bool, area: &IRect, interior: &IRect) -> Self {
        let stops = u64::from(ramp.stop_count().max(2).ilog2() - 1);
        let (exact, table) = match geom {
            Geometry::Linear { .. } => (work::LINEAR, work::TABLE_LINEAR),
            Geometry::Radial { .. } => (work::GRADIENT, work::TABLE_RADIAL),
            Geometry::Conic { .. } => (work::CONIC, work::TABLE_CONIC),
        };
        Self {
            pixels: area.area(),
            direct: interior.area(),
            exact: exact + work::PER_STOP_LEVEL * stops,
            table,
            ramp: (ramp.stop_count() as u64).saturating_mul(work::STOP),
            lut: gradient::TABLE_ENTRIES
                .saturating_mul(work::TABLE_ENTRY + work::TABLE_ENTRY_LEVEL * stops),
            write: if ramp.is_opaque() {
                work::COPY
            } else {
                work::BLEND_ROW
            },
            axis,
            area: *area,
        }
    }

    /// Work units to rasterize the gradient at `1/level` of the resolution
    /// (1: full). Constant along rows or columns: one color per row or
    /// column. A table form and the exact form apply by area (see
    /// [`gradient::table_form`]), and the full-resolution gradient written
    /// directly to the layer skips the pattern pixmap and its fill.
    fn at(&self, level: u32) -> u64 {
        if self.axis {
            return self.pixels.saturating_mul(work::FILL * 2);
        }
        let coarse = IRect::new(
            0,
            0,
            self.area.width().div_ceil(level) as i32,
            self.area.height().div_ceil(level) as i32,
        );
        let tabled = gradient::table_form(&coarse);
        let per_pixel = if tabled { self.table } else { self.exact };
        let made = coarse
            .area()
            .saturating_mul(per_pixel)
            .saturating_add(self.ramp)
            .saturating_add(if tabled { self.lut } else { 0 });
        // Scaling a coarse gradient up costs for every pixel written.
        let up = match level {
            1 => 0,
            2 => work::UPSCALE_HALF,
            _ => work::UPSCALE_QUARTER,
        };
        // Direct pixels are written, the rest go through the pattern fill.
        let rim = self.pixels - self.direct.min(self.pixels);
        made.saturating_add(self.pixels.saturating_mul(up))
            .saturating_add(self.direct.saturating_mul(self.write))
            .saturating_add(rim.saturating_mul(work::PATTERN))
    }
}

/// What a split fill writes (see [`draw_split`]).
enum Fill<'a> {
    /// One premultiplied color, with the paint that draws it at the edges.
    Solid([u8; 4], &'a Paint<'static>),
    /// A gradient.
    Gradient(&'a gradient::Painter<'a>),
}

/// Fills at least this many pixels of full coverage are written straight to
/// the layer ([`draw_split`]); smaller ones go through the rasterizer whole,
/// as they always did.
const DIRECT_MIN_PIXELS: u64 = 1 << 16;

/// Longest edge of the nearest-neighbour copy an image is drawn from when
/// the work for its mip levels is not there (device pixels).
const MAX_SAMPLED_EDGE: u32 = 4096;

/// Fill the shape `dev` (whose pixels in `interior` all have full coverage
/// and are not clipped, whatever the clip's mask says) with `fill`: the
/// interior is written to `pm` straight (source-over), and the rest of
/// `area` (the edges and corners of the shape, and where the clip's mask
/// is not full) region by region through the rasterizer.
fn draw_split(
    pm: &mut Pixmap,
    mask: Option<&Mask>,
    fill: &Fill<'_>,
    interior: &IRect,
    area: &IRect,
    dev: &Path,
) {
    let width = pm.width() as usize;
    let interior = interior.intersect(&IRect::from_size(pm.width(), pm.height()));
    if !interior.is_empty() {
        let n = interior.width() as usize;
        let opaque = match fill {
            Fill::Solid(c, _) => c[3] == 255,
            Fill::Gradient(p) => p.is_opaque(),
        };
        let mut scratch = vec![[0u8; 4]; if opaque { 0 } else { n }];
        let data = pm.data_mut();
        for y in interior.y0..interior.y1 {
            let start = (y as usize * width + interior.x0 as usize) * 4;
            let Some(row) = data.get_mut(start..start + n * 4) else {
                continue;
            };
            let row = row.as_chunks_mut::<4>().0;
            match fill {
                Fill::Solid(c, _) if opaque => row.fill(*c),
                Fill::Gradient(p) if opaque => {
                    p.fill_row(y, interior.x0, row);
                }
                Fill::Solid(c, _) => scratch.fill(*c),
                Fill::Gradient(p) => p.fill_row(y, interior.x0, &mut scratch),
            }
            if opaque {
                continue;
            }
            for (d, s) in row.iter_mut().zip(&scratch) {
                let inv = 255 - u32::from(s[3]);
                for ch in 0..4 {
                    d[ch] = (u32::from(s[ch]) + mul255(u32::from(d[ch]), inv)).min(255) as u8;
                }
            }
        }
    }
    let regions = [
        IRect::new(area.x0, area.y0, area.x1, interior.y0.max(area.y0)),
        IRect::new(area.x0, interior.y1.min(area.y1), area.x1, area.y1),
        IRect::new(area.x0, interior.y0, interior.x0, interior.y1),
        IRect::new(interior.x1, interior.y0, area.x1, interior.y1),
    ];
    for region in regions {
        fill_region(pm, mask, fill, &region.intersect(area), dev);
    }
}

/// Fill `dev` over `region` of `pm` with `fill`: a copy of the region is
/// filled (through the part of `mask` over it) and written back, so only the
/// region is touched, and its cost follows its size.
fn fill_region(pm: &mut Pixmap, mask: Option<&Mask>, fill: &Fill<'_>, region: &IRect, dev: &Path) {
    if region.is_empty() {
        return;
    }
    let (w, h) = (region.width(), region.height());
    let Some(rect) = tiny_skia::IntRect::from_xywh(region.x0, region.y0, w, h) else {
        return;
    };
    let Some(mut scratch) = pm.clone_rect(rect) else {
        return;
    };
    let sub = match mask {
        Some(m) => match sub_mask(m, region) {
            Some(sub) => Some(sub),
            None => return,
        },
        None => None,
    };
    let to_region = Transform::from_translate(-(region.x0 as f32), -(region.y0 as f32));
    match fill {
        Fill::Solid(_, paint) => {
            scratch.fill_path(dev, paint, FillRule::Winding, to_region, sub.as_ref());
        }
        Fill::Gradient(painter) => {
            let Some(mut pattern) = Pixmap::new(w, h) else {
                return;
            };
            for (i, row) in pattern
                .data_mut()
                .chunks_exact_mut(w as usize * 4)
                .enumerate()
            {
                painter.fill_row(region.y0 + i as i32, region.x0, row.as_chunks_mut::<4>().0);
            }
            let paint = Paint {
                shader: Pattern::new(
                    pattern.as_ref(),
                    SpreadMode::Pad,
                    FilterQuality::Nearest,
                    1.0,
                    Transform::from_translate(region.x0 as f32, region.y0 as f32),
                ),
                anti_alias: true,
                ..Paint::default()
            };
            scratch.fill_path(dev, &paint, FillRule::Winding, to_region, sub.as_ref());
        }
    }
    let width = pm.width() as usize;
    let data = pm.data_mut();
    for (i, src) in scratch.data().chunks_exact(w as usize * 4).enumerate() {
        let start = ((region.y0 as usize + i) * width + region.x0 as usize) * 4;
        if let Some(dst) = data.get_mut(start..start + src.len()) {
            dst.copy_from_slice(src);
        }
    }
}

/// The part of `mask` over `region` (inside the mask) as a mask of its own.
fn sub_mask(mask: &Mask, region: &IRect) -> Option<Mask> {
    let (w, h) = (region.width() as usize, region.height() as usize);
    let stride = mask.width() as usize;
    let mut data = Vec::with_capacity(w * h);
    for y in region.y0..region.y1 {
        let start = y as usize * stride + region.x0 as usize;
        data.extend_from_slice(mask.data().get(start..start + w)?);
    }
    Mask::from_vec(data, tiny_skia::IntSize::from_wh(w as u32, h as u32)?)
}

/// Whether a linear gradient from `start` to `end` under `ts` is constant
/// along the rows or the columns of the layer (what [`gradient::rasterize`]
/// computes once per row or column).
fn linear_along_axis(ts: &Transform, start: Point, end: Point) -> bool {
    let Some(inv) = ts.invert() else { return false };
    let dx = f64::from(end.x) - f64::from(start.x);
    let dy = f64::from(end.y) - f64::from(start.y);
    let (a, b, c, d) = (
        f64::from(inv.sx),
        f64::from(inv.ky),
        f64::from(inv.kx),
        f64::from(inv.sy),
    );
    ((dx == 0.0 || a == 0.0) && (dy == 0.0 || b == 0.0))
        || ((dx == 0.0 || c == 0.0) && (dy == 0.0 || d == 0.0))
}

/// The device pixels inside the rounded rectangle `rect` that no corner arc
/// and no (anti-aliased) edge reaches: their coverage is full. Empty unless
/// `ts` maps axis-aligned.
fn rounded_interior(rect: &Rect, radii: &CornerRadii, ts: &Transform) -> IRect {
    if !is_axis_aligned(ts) {
        return IRect::EMPTY;
    }
    let (ax, ay) = map_point(ts, rect.min_x(), rect.min_y());
    let (bx, by) = map_point(ts, rect.max_x(), rect.max_y());
    let corners = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    let rx = corners.iter().fold(0.0f32, |m, c| m.max(c.width)) * ts.sx.abs();
    let ry = corners.iter().fold(0.0f32, |m, c| m.max(c.height)) * ts.sy.abs();
    // Two more pixels than the arcs and the anti-aliased edges need.
    let margin = 2.0;
    let (x0, x1) = (ax.min(bx) + rx + margin, ax.max(bx) - rx - margin);
    let (y0, y1) = (ay.min(by) + ry + margin, ay.max(by) - ry - margin);
    if !(x0.is_finite() && x1.is_finite() && y0.is_finite() && y1.is_finite()) {
        return IRect::EMPTY;
    }
    let lim = 1.0e8;
    IRect::new(
        x0.ceil().clamp(-lim, lim) as i32,
        y0.ceil().clamp(-lim, lim) as i32,
        x1.floor().clamp(-lim, lim) as i32,
        y1.floor().clamp(-lim, lim) as i32,
    )
}

/// The tiny-skia software backend. See the [module docs](super).
pub struct SoftwareCompositor {
    surface: Surface,
    transforms: Vec<Transform>,
    groups: Vec<GroupEntry>,
    group_bytes: usize,
    glyphs: GlyphCache,
    images: ImageCache,
    frame: FrameSetup,
    /// What each frame may spend, in [`work`] units.
    work_cap: u64,
}

impl SoftwareCompositor {
    /// A compositor that rasterizes text through `glyphs`.
    pub fn new(glyphs: Arc<dyn GlyphRasterizer>) -> Self {
        Self {
            surface: Surface::new(None, Work::new(work::FRAME_CAP)),
            transforms: vec![Transform::identity()],
            groups: Vec::new(),
            group_bytes: 0,
            glyphs: GlyphCache::new(glyphs),
            images: ImageCache::default(),
            work_cap: work::FRAME_CAP,
            frame: FrameSetup {
                width: 1,
                height: 1,
                scale: 1.0,
                base: Transform::identity(),
                clear: Color::TRANSPARENT,
            },
        }
    }

    /// The rendered frame (premultiplied RGBA8, device pixels); `None` before
    /// the first frame or after [`take_pixmap`](Self::take_pixmap).
    pub fn pixmap(&self) -> Option<&Pixmap> {
        self.surface.root.as_ref().map(|l| &l.pixmap)
    }

    /// Take the rendered frame (the next `begin_frame` allocates a new one).
    pub fn take_pixmap(&mut self) -> Option<Pixmap> {
        self.surface.stack.clear();
        self.surface.root.take().map(|l| l.pixmap)
    }

    /// Device pixels per CSS px of the current frame (lower than requested
    /// when the frame had to be shrunk to fit the surface limits).
    pub fn device_scale(&self) -> f32 {
        self.frame.scale
    }

    /// Output size in device pixels.
    pub fn device_size(&self) -> (u32, u32) {
        (self.frame.width, self.frame.height)
    }

    /// Drop cached glyph bitmaps and uploaded images.
    pub fn clear_caches(&mut self) {
        self.glyphs.clear();
        self.images.clear();
    }

    /// What each following frame may spend, in [`work`] units (see the
    /// module's docs: [`work::LAYER_CAP`], [`work::FRAME_CAP`]). The default
    /// is [`work::FRAME_CAP`].
    pub fn set_work_cap(&mut self, cap: u64) {
        self.work_cap = cap;
    }

    /// What the current (or last) frame spent, in [`work`] units. A pure
    /// function of what was drawn, never of a clock.
    pub fn work_spent(&self) -> u64 {
        self.surface.work.spent()
    }

    /// Whether the current (or last) frame left anything out or drew it in a
    /// simpler way because it ran into its work cap.
    pub fn work_refused(&self) -> bool {
        self.surface.work.refused()
    }

    /// Whether the current (or last) frame lost content (not just
    /// simplified it) because it ran into the hard stop of its work cap.
    pub fn work_dropped(&self) -> bool {
        self.surface.work.dropped()
    }

    /// Start a frame with explicit geometry (used by the fallback rasterizer).
    pub(crate) fn begin_frame_with(&mut self, setup: FrameSetup) {
        self.frame = setup;
        let (w, h) = (setup.width.max(1), setup.height.max(1));
        // Reuse the previous frame's allocation when the size is unchanged.
        let pm = match self.surface.root.take() {
            Some(l) if l.pixmap.width() == w && l.pixmap.height() == h => Some(l.pixmap),
            _ => Pixmap::new(w, h),
        };
        let root = pm.map(|mut pm| {
            let c = setup.clear.sanitized();
            match tiny_skia::Color::from_rgba(c.r, c.g, c.b, c.a) {
                Some(color) => pm.fill(color),
                None => pm.fill(tiny_skia::Color::TRANSPARENT),
            }
            Layer::new(pm, (0, 0))
        });
        self.surface = Surface::new(root, Work::new(self.work_cap));
        self.transforms.clear();
        self.transforms.push(setup.base);
        self.groups.clear();
        self.group_bytes = 0;
    }

    fn current(&self) -> Transform {
        self.transforms.last().copied().unwrap_or(self.frame.base)
    }

    /// Local → top-layer pixel transform.
    fn layer_ts(&self) -> Transform {
        let (ox, oy) = self.surface.origin();
        self.current().post_translate(-(ox as f32), -(oy as f32))
    }

    /// The usable local → layer transform, or `None` when drawing is
    /// suppressed (discarded group, singular or non-finite transform).
    fn draw_ts(&self) -> Option<Transform> {
        if self.surface.discard_depth > 0 || self.surface.work.stopped() {
            return None;
        }
        let ts = self.layer_ts();
        is_usable(&ts).then_some(ts)
    }

    fn fill_local(&mut self, path: Path, paint: &Paint, rule: FillRule, ts: Transform) {
        if let Some(dev) = path.transform(ts) {
            self.surface.fill_device(dev, paint, rule);
        }
    }

    /// The pixels of `area` (a fill of `rect` rounded by `radii` under `ts`,
    /// clipped) that are covered fully and not clipped, if there are enough
    /// of them to write straight to the layer ([`draw_split`]); else empty.
    fn direct_interior(
        &self,
        rect: &Rect,
        radii: &CornerRadii,
        ts: &Transform,
        area: &IRect,
    ) -> IRect {
        let Some(top) = self.surface.top() else {
            return IRect::EMPTY;
        };
        let interior = rounded_interior(rect, radii, ts)
            .intersect(area)
            .intersect(&top.full_rect());
        if interior.area() >= DIRECT_MIN_PIXELS {
            interior
        } else {
            IRect::EMPTY
        }
    }

    /// Fill `rect` (rounded by `radii`) with a gradient.
    fn fill_gradient(
        &mut self,
        rect: Rect,
        radii: &CornerRadii,
        ramp: Option<Ramp>,
        geom: Geometry,
    ) {
        let Some(ts) = self.draw_ts() else { return };
        let Some(ramp) = ramp else { return };
        let rect = snap_rect(&rect, &ts, Snap::Nearest);
        let Some(dev) = rrect_path(&rect, radii).and_then(|p| p.transform(ts)) else {
            return;
        };
        let clip = self.surface.clip_bounds();
        let Some(dev) = safe_device_path(dev, &clip) else {
            return;
        };
        let Some(shape) = IRect::from_ts_rect(&dev.bounds()) else {
            return;
        };
        let shape = shape.inflate(1);
        let area = shape.intersect(&clip);
        if area.is_empty() {
            return;
        }
        let Some(inv) = ts.invert() else { return };
        let axis =
            matches!(geom, Geometry::Linear { start, end } if linear_along_axis(&ts, start, end));
        let interior = if self
            .surface
            .top()
            .is_some_and(|l| l.needs_mask(&shape) == Some(false))
        {
            rounded_interior(&rect, radii, &ts).intersect(&area)
        } else {
            IRect::EMPTY
        };
        // The work budget (see [`work`]): the gradient is rasterized at full
        // resolution when that fits, else at half and then a quarter of it
        // (each pixel of the coarse one stands for 2x2 or 4x4 pixels,
        // scaled up smoothly), and past that it is its average color.
        let cost = GradientCost::new(&geom, &ramp, axis, &area, &interior);
        let level = [1u32, 2, 4]
            .into_iter()
            .find(|&f| self.surface.work.fits(cost.at(f)));
        let Some(level) = level else {
            self.surface.work.effect(cost.at(4), "gradient");
            let avg = ramp.weighted_average();
            let alpha = avg[3];
            if alpha > 0.0
                && let Some(paint) = solid_paint(Color::new(
                    avg[0] / alpha,
                    avg[1] / alpha,
                    avg[2] / alpha,
                    alpha,
                ))
            {
                self.surface.draw(shape, |pm, mask| {
                    pm.fill_path(&dev, &paint, FillRule::Winding, Transform::identity(), mask)
                });
            }
            return;
        };
        self.surface.work.effect(cost.at(level), "gradient");
        if level > 1 {
            self.surface.work.note("gradient at reduced resolution");
        }
        let painter =
            gradient::Painter::coarse(&area, &inv, uniform_scale(&ts), &ramp, &geom, level);
        // Unclipped by a mask and with an interior no edge reaches: the
        // interior's pixels are written straight to the layer, and only the
        // edges (and corners) go through the rasterizer.
        if !interior.is_empty() {
            self.surface.draw_split(shape, interior.area(), |pm, mask| {
                draw_split(pm, mask, &Fill::Gradient(&painter), &interior, &area, &dev);
            });
            return;
        }
        let Some(pattern) = painter.to_pixmap() else {
            return;
        };
        let paint = Paint {
            shader: Pattern::new(
                pattern.as_ref(),
                SpreadMode::Pad,
                FilterQuality::Nearest,
                1.0,
                Transform::from_translate(area.x0 as f32, area.y0 as f32),
            ),
            anti_alias: true,
            ..Paint::default()
        };
        // The fill covers the whole shape, not just `area`: the clip test
        // must see the shape's extent, or a shape overflowing a rectangular
        // clip would be drawn unclipped (with the pattern's padded edges)
        // wherever it leaves the clip.
        self.surface.draw(shape, |pm, mask| {
            pm.fill_path(&dev, &paint, FillRule::Winding, Transform::identity(), mask)
        });
    }

    fn draw_border_impl(&mut self, b: &Border) {
        let Some(ts) = self.draw_ts() else { return };
        let snapped = snap_border(b, &ts);
        let b = &snapped;
        let Some(g) = BorderGeometry::new(b) else {
            return;
        };
        let sides = [&b.top, &b.right, &b.bottom, &b.left];
        // Fast path: every side that has width is solid in one color → one
        // ring fill, no seams.
        let mut uniform: Option<Color> = None;
        let mut simple = true;
        for (side, s) in SIDES.iter().zip(sides) {
            if g.width_of(*side) <= 0.0 {
                continue;
            }
            if s.style != ferrite_paint::BorderStyle::Solid {
                simple = false;
                break;
            }
            match uniform {
                None => uniform = Some(s.color),
                Some(c) if c == s.color => {}
                Some(_) => {
                    simple = false;
                    break;
                }
            }
        }
        if simple {
            if let (Some(c), Some(ring)) = (uniform, g.band(0.0, 1.0))
                && let Some(paint) = solid_paint(c)
            {
                self.fill_local(ring, &paint, BAND_RULE, ts);
            }
            return;
        }

        let clip = self.surface.clip_bounds();
        let Some(dev) = device_bounds(&ts, &g.rect) else {
            return;
        };
        let area = dev.inflate(1).intersect(&clip);
        if area.is_empty() {
            return;
        }
        // The work budget: past it the border is one solid ring in the color
        // of its first side.
        if !self
            .surface
            .work
            .effect(area.area().saturating_mul(work::BORDER), "border")
        {
            let first = SIDES
                .iter()
                .zip(sides)
                .find(|(side, s)| g.width_of(**side) > 0.0 && s.style.is_visible());
            if let Some((_, s)) = first
                && let (Some(ring), Some(paint)) = (g.band(0.0, 1.0), solid_paint(s.color))
            {
                self.fill_local(ring, &paint, BAND_RULE, ts);
            }
            return;
        }
        let (Some(mut scratch), Some(mut mask)) = (
            Pixmap::new(area.width(), area.height()),
            Mask::new(area.width(), area.height()),
        ) else {
            return;
        };
        let sts = ts.post_translate(-(area.x0 as f32), -(area.y0 as f32));
        let scale = uniform_scale(&ts).max(1e-6);
        let bleed = 2.0 / scale;
        let ring_dev = g.band(0.0, 1.0).and_then(|p| p.transform(sts));
        for (side, s) in SIDES.iter().zip(sides) {
            let w = g.width_of(*side);
            if w <= 0.0 || !s.style.is_visible() {
                continue;
            }
            let Some(region) = g.side_region(*side, bleed).and_then(|p| p.transform(sts)) else {
                continue;
            };
            mask.clear();
            mask_path(&mut mask, region, FillRule::Winding);
            let plus = |c: Color| {
                solid_paint(c).map(|mut p| {
                    p.blend_mode = tiny_skia::BlendMode::Plus;
                    p
                })
            };
            let bands = |scratch: &mut Pixmap, mask: &Mask, bands: &[(f32, f32, Color)]| {
                for &(f0, f1, c) in bands {
                    if let (Some(paint), Some(path)) =
                        (plus(c), g.band(f0, f1).and_then(|p| p.transform(sts)))
                    {
                        fill_into(scratch, path, &paint, BAND_RULE, Some(mask));
                    }
                }
            };
            let marks = match side_paint(*side, s, w) {
                SidePaint::Bands(list) => {
                    bands(&mut scratch, &mask, &list);
                    continue;
                }
                SidePaint::Dots => Some(dot_outline(&g.center_line(*side, scale), w)),
                SidePaint::Dashes => dash_outline(&g.center_line(*side, scale), w, scale),
            };
            match marks {
                // Too short for a dash pattern: paint the side solid.
                None => bands(&mut scratch, &mask, &[(0.0, 1.0, s.color)]),
                Some(None) => {}
                Some(Some(marks)) => {
                    // Marks follow the center line at the side's own width;
                    // keep them inside the ring where it narrows at corners.
                    if let Some(ring) = ring_dev.clone() {
                        intersect_mask(&mut mask, ring, BAND_RULE);
                    }
                    if let (Some(paint), Some(path)) = (plus(s.color), marks.transform(sts)) {
                        fill_into(&mut scratch, path, &paint, FillRule::Winding, Some(&mask));
                    }
                }
            }
        }
        self.surface
            .composite(&scratch, (area.x0, area.y0), &PixmapPaint::default());
    }

    fn draw_glyphs_impl(&mut self, run: &GlyphRun) {
        let Some(ts) = self.draw_ts() else { return };
        if !(run.size.is_finite() && run.size > 0.0) {
            return;
        }
        let color = to_u8(premul(run.color));
        if !run.is_color && color[3] == 0 {
            return;
        }
        let clip = self.surface.clip_bounds();
        if clip.is_empty() {
            return;
        }
        let axis = is_axis_aligned(&ts)
            && ts.sx > 0.0
            && ts.sy > 0.0
            && (ts.sx - ts.sy).abs() <= 1e-4 * ts.sx;
        let scale = if axis { ts.sx } else { uniform_scale(&ts) };
        let em = run.size * scale;
        if !(em.is_finite() && em > 0.0) {
            return;
        }
        let per_pixel = if axis {
            work::GLYPH_PX
        } else {
            work::GLYPH_PX_TRANSFORMED
        };
        let units = (run.glyphs.len() as u64).saturating_mul(
            work::GLYPH
                + per_pixel * (f64::from(em) * f64::from(em)).min(clip.area() as f64) as u64,
        );
        if !self.surface.work.draw(units, "text") {
            return;
        }
        let margin = (em * 2.0).min(1e6) as i32 + 4;
        let cull = clip.inflate(margin);
        // Color glyphs are bitmaps; only monochrome glyphs are dilated.
        let dilation = if run.is_color {
            0
        } else {
            self.glyphs.dilation_for_color(run.color)
        };
        if !axis {
            self.draw_transformed_run(run, &ts, scale, color, &cull, dilation);
            return;
        }
        for g in &run.glyphs {
            let Some((dx, dy)) = glyph_device_origin(&ts, g, &cull) else {
                continue;
            };
            {
                let (xi, variant) = quantize_glyph_x(dx, run.is_color);
                let yi = quantize_y(dy);
                let Some(bm) = self.glyphs.get(
                    run.font,
                    g.id,
                    run.size,
                    scale,
                    variant,
                    run.is_color,
                    dilation,
                ) else {
                    continue;
                };
                let x0 = xi.saturating_add(bm.left);
                let y0 = yi.saturating_add(bm.top);
                let rect = IRect::new(
                    x0,
                    y0,
                    x0.saturating_add(bm.width as i32),
                    y0.saturating_add(bm.height as i32),
                );
                let w = bm.width as usize;
                self.surface.draw(rect, |pm, mask| {
                    if bm.is_color {
                        blend_rgba(pm, &rect, &bm.data, w, (x0, y0), 255, mask);
                    } else {
                        blend_coverage(pm, &rect, &bm.data, w, (x0, y0), color, mask);
                    }
                });
            }
        }
    }

    /// Rotated / skewed / mirrored text: rasterize the glyphs at the
    /// isotropic device scale into one unrotated buffer ("glyph space" =
    /// local × scale), then draw that buffer through the transform. One
    /// buffer per run means adjacent glyphs tile without anti-aliasing seams.
    fn draw_transformed_run(
        &mut self,
        run: &GlyphRun,
        ts: &Transform,
        scale: f32,
        color: [u8; 4],
        cull: &IRect,
        dilation: u8,
    ) {
        let mut batch: Vec<(Arc<CachedGlyph>, i32, i32)> = Vec::new();
        let mut union = IRect::EMPTY;
        for g in &run.glyphs {
            if glyph_device_origin(ts, g, cull).is_none() {
                continue;
            }
            let (gx, gy) = (g.origin.x * scale, g.origin.y * scale);
            if !(gx.abs() < 1e8 && gy.abs() < 1e8) {
                continue;
            }
            let (xi, variant) = quantize_glyph_x(gx, run.is_color);
            let yi = quantize_y(gy);
            let Some(bm) = self.glyphs.get(
                run.font,
                g.id,
                run.size,
                scale,
                variant,
                run.is_color,
                dilation,
            ) else {
                continue;
            };
            let x0 = xi.saturating_add(bm.left);
            let y0 = yi.saturating_add(bm.top);
            let r = IRect::new(
                x0,
                y0,
                x0.saturating_add(bm.width as i32),
                y0.saturating_add(bm.height as i32),
            );
            let grown = union.union(&r);
            if !batch.is_empty() && grown.area() > MAX_RUN_BUFFER_PIXELS {
                self.flush_run_batch(&batch, union, ts, scale, color);
                batch.clear();
                union = r;
            } else {
                union = grown;
            }
            batch.push((bm, x0, y0));
        }
        self.flush_run_batch(&batch, union, ts, scale, color);
    }

    fn flush_run_batch(
        &mut self,
        batch: &[(Arc<CachedGlyph>, i32, i32)],
        union: IRect,
        ts: &Transform,
        scale: f32,
        color: [u8; 4],
    ) {
        if batch.is_empty() || union.is_empty() {
            return;
        }
        let Some(mut buf) = Pixmap::new(union.width(), union.height()) else {
            return;
        };
        for (bm, x0, y0) in batch {
            let origin = (x0 - union.x0, y0 - union.y0);
            let rect = IRect::new(
                origin.0,
                origin.1,
                origin.0.saturating_add(bm.width as i32),
                origin.1.saturating_add(bm.height as i32),
            );
            let w = bm.width as usize;
            if bm.is_color {
                blend_rgba(&mut buf, &rect, &bm.data, w, origin, 255, None);
            } else {
                blend_coverage(&mut buf, &rect, &bm.data, w, origin, color, None);
            }
        }
        let t = ts
            .pre_scale(1.0 / scale, 1.0 / scale)
            .pre_translate(union.x0 as f32, union.y0 as f32);
        let Some(r) =
            tiny_skia::Rect::from_xywh(0.0, 0.0, union.width() as f32, union.height() as f32)
        else {
            return;
        };
        let Some(dev) = PathBuilder::from_rect(r).transform(t) else {
            return;
        };
        let paint = Paint {
            shader: Pattern::new(
                buf.as_ref(),
                SpreadMode::Pad,
                FilterQuality::Bilinear,
                1.0,
                t,
            ),
            anti_alias: true,
            ..Paint::default()
        };
        self.surface.fill_device(dev, &paint, FillRule::Winding);
    }

    fn push_clip_impl(&mut self, rect: Rect, radii: &CornerRadii) {
        let ts = self.layer_ts();
        let shape = if !rect.is_finite() || rect.is_empty() || !is_usable(&ts) {
            ClipShape::Nothing
        } else {
            let radii = used_radii(radii, rect.size);
            let mut shape = None;
            if radii.is_zero() && is_axis_aligned(&ts) {
                // Rectangular clips cover whole device pixels, as GPUI's
                // content masks do: a fractional clip edge shows the pixel
                // it cuts through, unblended.
                let covered = snap_rect(&rect, &ts, Snap::Cover);
                let (ax, ay) = map_point(&ts, covered.min_x(), covered.min_y());
                let (bx, by) = map_point(&ts, covered.max_x(), covered.max_y());
                let (x0, x1) = (ax.min(bx), ax.max(bx));
                let (y0, y1) = (ay.min(by), ay.max(by));
                shape = IRect::round_out(x0.round(), y0.round(), x1.round(), y1.round())
                    .map(ClipShape::Rect);
            }
            match shape {
                Some(s) => s,
                None => {
                    let extent = self.surface.top().map_or(IRect::EMPTY, Layer::extent);
                    match rrect_path(&rect, &radii)
                        .and_then(|p| p.transform(ts))
                        .and_then(|p| safe_device_path(p, &extent))
                    {
                        Some(p) => ClipShape::Path(
                            p,
                            FillRule::Winding,
                            rounded_interior(&rect, &radii, &ts),
                        ),
                        None => ClipShape::Nothing,
                    }
                }
            }
        };
        if let Some(top) = self.surface.top_mut() {
            top.push_clip(shape);
        }
    }

    /// `clip-path` (CSS Masking 1 §5): the region the path encloses under
    /// its fill rule, anti-aliased, intersected with the clips already open.
    fn push_clip_path_impl(&mut self, path: &ClipPath) {
        let ts = self.layer_ts();
        let rule = match path.fill_rule {
            ferrite_paint::display_list::FillRule::NonZero => FillRule::Winding,
            ferrite_paint::display_list::FillRule::EvenOdd => FillRule::EvenOdd,
        };
        let units = (path.verbs.len() as u64).saturating_mul(work::VERB);
        if !self.surface.work.effect(units, "clip-path") {
            self.push_clip_impl(path.bounds, &CornerRadii::ZERO);
            return;
        }
        let shape = if path.verbs.len() > MAX_CLIP_PATH_VERBS {
            ferrite_gfx::compat::report(
                ferrite_gfx::CompatArea::Paint,
                "clip-path (clipped to its bounds)",
                &format!("path with {} segments", path.verbs.len()),
            );
            self.push_clip_impl(path.bounds, &CornerRadii::ZERO);
            return;
        } else if !is_usable(&ts) {
            ClipShape::Nothing
        } else {
            let extent = self.surface.top().map_or(IRect::EMPTY, Layer::extent);
            match clip_path_to_ts(path)
                .and_then(|p| p.transform(ts))
                .and_then(|p| safe_device_path(p, &extent))
            {
                Some(p) => ClipShape::Path(p, rule, IRect::EMPTY),
                None => ClipShape::Nothing,
            }
        };
        if let Some(top) = self.surface.top_mut() {
            top.push_clip(shape);
        }
    }

    /// `background-clip: text` (CSS Backgrounds 4 §2.1): intersect the clip
    /// with the glyph coverage of `runs`, rasterized exactly as
    /// [`draw_glyphs_impl`](Self::draw_glyphs_impl) draws them (opaque, so
    /// their colors do not matter) into a scratch layer over the visible
    /// part of `bounds`, whose alpha becomes a coverage clip.
    fn push_text_clip_impl(&mut self, runs: &[GlyphRun], bounds: Rect) {
        let shape = self
            .text_coverage(runs, bounds)
            .unwrap_or(ClipShape::Nothing);
        if let Some(top) = self.surface.top_mut() {
            top.push_clip(shape);
        }
    }

    fn text_coverage(&mut self, runs: &[GlyphRun], bounds: Rect) -> Option<ClipShape> {
        let ts = self.draw_ts()?;
        if !bounds.is_finite() || bounds.is_empty() {
            return None;
        }
        // Device extent (top-layer pixels) of what can show: the glyphs'
        // bounds within the current clip.
        let extent = device_bounds(&ts, &bounds)?
            .inflate(1)
            .intersect(&self.surface.clip_bounds());
        if extent.is_empty() {
            return None;
        }
        let held: usize = (self.surface.root.iter())
            .chain(&self.surface.stack)
            .map(Layer::coverage_bytes)
            .sum();
        if held.saturating_add(extent.area() as usize) > COVERAGE_MEMORY_BUDGET {
            return None;
        }
        // Past the work budget the clip is the rectangle around the glyphs.
        if !self.surface.work.effect(
            extent.area().saturating_mul(work::TEXT_CLIP),
            "background-clip: text",
        ) {
            return Some(ClipShape::Rect(extent));
        }
        let pm = Pixmap::new(extent.width(), extent.height())?;
        let parent = self.surface.origin();
        let origin = (
            parent.0.saturating_add(extent.x0),
            parent.1.saturating_add(extent.y0),
        );
        self.surface.stack.push(Layer::new(pm, origin));
        for run in runs {
            let opaque = GlyphRun {
                color: Color::BLACK,
                ..run.clone()
            };
            self.draw_glyphs_impl(&opaque);
        }
        let scratch = self.surface.stack.pop()?;
        let coverage: Vec<u8> = scratch
            .pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .collect();
        Some(ClipShape::Coverage {
            rect: extent,
            coverage,
        })
    }

    fn pop_clip_impl(&mut self) {
        let freed = self.surface.top_mut().map_or(0, Layer::pop_clip);
        self.surface.mask_bytes = self.surface.mask_bytes.saturating_sub(freed);
    }

    fn push_group_impl(
        &mut self,
        bounds: Rect,
        opacity: f32,
        blend: BlendMode,
        filters: &[Filter],
    ) {
        if self.surface.discard_depth > 0 {
            self.surface.discard_depth += 1;
            self.groups.push(GroupEntry::Discard);
            return;
        }
        let opacity = if opacity.is_nan() {
            1.0
        } else {
            opacity.clamp(0.0, 1.0)
        };
        if opacity <= 0.0 {
            self.surface.discard_depth += 1;
            self.groups.push(GroupEntry::Discard);
            return;
        }
        // A group without opacity, blend mode or filters still gets its own
        // layer: it is an isolated group (CSS Compositing 1 §3.4,
        // `isolation: isolate`), so blend modes inside it mix with its own
        // content only, never with what lies behind it. The driver opens
        // such groups only when something inside blends.
        let mut filters: Vec<Filter> = filters.iter().copied().filter(filter_is_finite).collect();
        if self.surface.stack.len() >= MAX_GROUP_DEPTH {
            tracing::warn!(
                "compositing groups nested deeper than {MAX_GROUP_DEPTH}; effect dropped"
            );
            self.groups.push(GroupEntry::Passthrough);
            return;
        }
        let ts = self.layer_ts();
        if !is_usable(&ts) {
            self.surface.discard_depth += 1;
            self.groups.push(GroupEntry::Discard);
            return;
        }
        let scale = uniform_scale(&ts);
        let linear = Transform::from_row(ts.sx, ts.ky, ts.kx, ts.sy, 0.0, 0.0);
        let clip = self.surface.clip_bounds();
        // The content's device bounds (+1 px for anti-aliasing), then the
        // layer its filters need to produce the visible output exactly.
        let content = if bounds.is_finite() {
            device_bounds(&ts, &bounds).map(|b| b.inflate(1))
        } else {
            None
        };
        let needs = group_extent(content, clip, &filters, scale, &linear);
        let mut extent = needs.layer;
        if extent.is_empty() {
            self.surface.discard_depth += 1;
            self.groups.push(GroupEntry::Discard);
            return;
        }
        let fits = |e: &IRect, used: usize| {
            e.width() <= MAX_SURFACE_EDGE
                && e.height() <= MAX_SURFACE_EDGE
                && e.area() <= MAX_SURFACE_PIXELS
                && used + e.area() as usize * 4 <= GROUP_MEMORY_BUDGET
        };
        // Work budget: a filter's cost grows with the layer, so a layer far
        // larger than what is visible (a huge blur seen through a small
        // clip) is filtered over the visible part only.
        let excessive = extent.area() > MIN_FILTER_BUDGET_PIXELS
            && extent.area() > needs.visible.area().saturating_mul(MAX_FILTER_LAYER_RATIO);
        if excessive || !fits(&extent, self.group_bytes) {
            // Degrade: filter only the visible output (edges near the clip
            // lose what lies outside it).
            ferrite_gfx::compat::report(
                ferrite_gfx::CompatArea::Paint,
                "filter (approximated at the clip edge)",
                &format!(
                    "group layer {}x{} px for {}x{} px visible",
                    extent.width(),
                    extent.height(),
                    needs.visible.width(),
                    needs.visible.height()
                ),
            );
            extent = needs.visible;
            if extent.is_empty() || !fits(&extent, self.group_bytes) {
                tracing::warn!("compositing group exceeds memory limits; effect dropped");
                self.groups.push(GroupEntry::Passthrough);
                return;
            }
        }
        // The work budget: the layer, and what each filter does to it. Past
        // it the filters go first, then the group itself.
        let layer_units = extent.area().saturating_mul(
            work::GROUP
                + if blend == BlendMode::Normal {
                    0
                } else {
                    work::BLEND
                },
        );
        let filter_units = filters
            .iter()
            .map(work::filter_per_pixel)
            .fold(0u64, u64::saturating_add)
            .saturating_mul(extent.area());
        if !self
            .surface
            .work
            .effect(layer_units.saturating_add(filter_units), "group")
        {
            if filters.is_empty() || !self.surface.work.effect(layer_units, "group") {
                self.groups.push(GroupEntry::Passthrough);
                return;
            }
            filters.clear();
        }
        let Some(pm) = Pixmap::new(extent.width(), extent.height()) else {
            self.groups.push(GroupEntry::Passthrough);
            return;
        };
        let bytes = pm.data().len();
        let parent = self.surface.origin();
        let origin = (
            parent.0.saturating_add(extent.x0),
            parent.1.saturating_add(extent.y0),
        );
        self.surface.stack.push(Layer::new(pm, origin));
        self.group_bytes += bytes;
        self.groups.push(GroupEntry::Layer(GroupEffect {
            opacity,
            blend,
            filters,
            filter_scale: scale,
            linear,
            bytes,
        }));
    }

    fn pop_group_impl(&mut self) {
        match self.groups.pop() {
            None | Some(GroupEntry::Passthrough) => {}
            Some(GroupEntry::Discard) => {
                self.surface.discard_depth = self.surface.discard_depth.saturating_sub(1);
            }
            Some(GroupEntry::Layer(effect)) => {
                let Some(mut layer) = self.surface.stack.pop() else {
                    return;
                };
                self.surface.release_layer(&layer);
                self.group_bytes = self.group_bytes.saturating_sub(effect.bytes);
                if !effect.filters.is_empty() {
                    apply_filters(
                        &mut layer.pixmap,
                        &effect.filters,
                        effect.filter_scale,
                        &effect.linear,
                    );
                }
                let parent = self.surface.origin();
                let at = (
                    layer.origin.0.saturating_sub(parent.0),
                    layer.origin.1.saturating_sub(parent.1),
                );
                if effect.blend == BlendMode::Normal {
                    let paint = PixmapPaint {
                        opacity: effect.opacity,
                        blend_mode: tiny_skia::BlendMode::SourceOver,
                        quality: FilterQuality::Nearest,
                    };
                    self.surface.composite(&layer.pixmap, at, &paint);
                } else {
                    let rect = IRect::new(
                        at.0,
                        at.1,
                        at.0.saturating_add(layer.pixmap.width() as i32),
                        at.1.saturating_add(layer.pixmap.height() as i32),
                    );
                    let src = &layer.pixmap;
                    self.surface.draw(rect, |pm, mask| {
                        super::blend::composite(pm, src, at, effect.opacity, effect.blend, mask)
                    });
                }
            }
        }
    }

    fn draw_image_impl(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        rect: Rect,
        clip: Rect,
        radii: &CornerRadii,
        rendering: ImageRendering,
    ) {
        let Some(ts) = self.draw_ts() else { return };
        if !rect.is_finite() || !clip.is_finite() || rect.is_empty() {
            return;
        }
        // GPUI draws an image as a sprite snapped to device pixels, clipped
        // by a content mask covering whole pixels; rounded corners belong to
        // the (snapped) sprite.
        let rounded_clip = snap_rect(&clip, &ts, Snap::Nearest);
        let rect = snap_rect(&rect, &ts, Snap::Nearest);
        let clip = snap_rect(&clip, &ts, Snap::Cover);
        let Some(region) = rect.intersection(&clip) else {
            return;
        };
        if image.width == 0 || image.height == 0 {
            return;
        }
        // Device length of the destination along each axis, and device
        // pixels per source pixel (for mip selection).
        let col = |x: f32, y: f32| (x * x + y * y).sqrt();
        let device_w = rect.width() * col(ts.sx, ts.ky);
        let device_h = rect.height() * col(ts.kx, ts.sy);
        let ratio = (device_w / image.width as f32).min(device_h / image.height as f32);
        // CSS Images 3 §5.2 `pixelated`: nearest-neighbour to the closest
        // integer multiple, then smooth the rest of the way. At 1× on both
        // axes (minified or barely magnified) that is the smooth path.
        let (kx, ky) = if rendering == ImageRendering::Pixelated {
            crate::pixelated::factors(image.width, image.height, device_w, device_h)
        } else {
            (1, 1)
        };
        let rounded = !used_radii(radii, rounded_clip.size).is_zero();
        if rounded {
            self.push_clip_impl(rounded_clip, radii);
        }
        // What building the pixmap to sample costs (uploading the source,
        // its mip levels, the pixelated copy) is charged when it is built
        // and never again while the cache holds it. When the work for it
        // is not there, the image is not left out: it is sampled by
        // nearest neighbour into a copy the size of its destination, whose
        // cost follows the destination (`image_cache::sampled`).
        let smooth = kx <= 1 && ky <= 1;
        let build = if smooth {
            self.images.build_pixels(key, image, ratio, true)
        } else {
            self.images.build_pixels_pixelated(key, image, kx, ky)
        };
        let affordable = build == 0
            || self
                .surface
                .work
                .effect(build.saturating_mul(work::IMAGE), "image");
        let cheap = if affordable {
            None
        } else {
            let edge = |device: f32, source: u32| {
                (device.max(1.0).min(MAX_SAMPLED_EDGE as f32).ceil() as u32).min(source.max(1))
            };
            let (sw, sh) = (edge(device_w, image.width), edge(device_h, image.height));
            if self.surface.work.draw(
                u64::from(sw)
                    .saturating_mul(u64::from(sh))
                    .saturating_mul(work::IMAGE),
                "image",
            ) {
                super::image_cache::sampled(image, sw, sh)
            } else {
                None
            }
        };
        let source = if !affordable {
            cheap.as_ref()
        } else if smooth {
            self.images.get(key, image, ratio, true)
        } else {
            self.images.get_pixelated(key, image, kx, ky)
        };
        if let Some(pm) = source {
            // Fast path: scale + translate onto whole device pixels (the
            // destination and clip were snapped above), no rounded corners.
            if !rounded && is_axis_aligned(&ts) && ts.sx > 0.0 && ts.sy > 0.0 {
                let (dx0, dy0) = map_point(&ts, rect.min_x(), rect.min_y());
                let (dx1, dy1) = map_point(&ts, rect.max_x(), rect.max_y());
                let (ax0, ay0) = map_point(&ts, region.min_x(), region.min_y());
                let (ax1, ay1) = map_point(&ts, region.max_x(), region.max_y());
                let whole = |v: f32| v.is_finite() && (v - v.round()).abs() < 1.0 / 64.0;
                if [ax0, ay0, ax1, ay1].into_iter().all(whole) {
                    let area = IRect::round_out(ax0.round(), ay0.round(), ax1.round(), ay1.round())
                        .unwrap_or(IRect::EMPTY)
                        .intersect(&self.surface.clip_bounds());
                    let src = pm.as_ref();
                    let drawn = area.is_empty()
                        || self
                            .surface
                            .draw(area, |dst, mask| {
                                super::resample::draw_image(
                                    dst,
                                    mask,
                                    src,
                                    (dx0, dy0, dx1, dy1),
                                    area,
                                )
                            })
                            .unwrap_or(true);
                    if drawn {
                        return;
                    }
                }
            }
            let (pw, ph) = (pm.width() as f32, pm.height() as f32);
            let t = ts
                .pre_translate(rect.x(), rect.y())
                .pre_scale(rect.width() / pw, rect.height() / ph);
            let paint = Paint {
                shader: Pattern::new(
                    pm.as_ref(),
                    SpreadMode::Pad,
                    FilterQuality::Bilinear,
                    1.0,
                    t,
                ),
                anti_alias: true,
                ..Paint::default()
            };
            if let Some(r) =
                tiny_skia::Rect::from_xywh(region.x(), region.y(), region.width(), region.height())
                && let Some(dev) = PathBuilder::from_rect(r).transform(ts)
            {
                // What the pattern costs per destination pixel (the bilinear
                // reads, and more of them for a rotated image).
                let covered = IRect::from_ts_rect(&dev.bounds())
                    .map_or(0, |b| b.intersect(&self.surface.clip_bounds()).area());
                let per_pixel = if is_axis_aligned(&ts) {
                    work::IMAGE_PIXEL
                } else {
                    work::IMAGE_PIXEL_ROTATED
                };
                if self
                    .surface
                    .work
                    .effect(covered.saturating_mul(per_pixel), "image")
                {
                    self.surface.fill_device(dev, &paint, FillRule::Winding);
                }
            }
        }
        if rounded {
            self.pop_clip_impl();
        }
    }

    fn draw_layer_impl(&mut self, layer: &RasterLayer, dest: Rect, opacity: f32) {
        let Some(ts) = self.draw_ts() else { return };
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if opacity <= 0.0 || layer.width == 0 || layer.height == 0 {
            return;
        }
        if !dest.is_finite() || dest.is_empty() {
            return;
        }
        let expected = (layer.width as usize)
            .checked_mul(layer.height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected != Some(layer.pixels.len()) {
            return;
        }
        let Some(src) = PixmapRef::from_bytes(layer.pixels.as_slice(), layer.width, layer.height)
        else {
            return;
        };
        let t = ts.pre_translate(dest.x(), dest.y()).pre_scale(
            dest.width() / layer.width as f32,
            dest.height() / layer.height as f32,
        );
        let paint = Paint {
            shader: Pattern::new(src, SpreadMode::Pad, FilterQuality::Bilinear, opacity, t),
            anti_alias: true,
            ..Paint::default()
        };
        if let Some(r) = tiny_skia::Rect::from_xywh(dest.x(), dest.y(), dest.width(), dest.height())
            && let Some(dev) = PathBuilder::from_rect(r).transform(ts)
        {
            self.surface.fill_device(dev, &paint, FillRule::Winding);
        }
    }
}

impl Compositor for SoftwareCompositor {
    fn capabilities(&self) -> Capabilities {
        Capabilities::ALL
    }

    fn begin_frame(&mut self, params: &FrameParams) {
        self.begin_frame_with(FrameSetup::for_params(params));
    }

    fn end_frame(&mut self) {
        // Close anything an unbalanced caller left open.
        while !self.groups.is_empty() {
            self.pop_group_impl();
        }
        self.surface.stack.clear();
        if let Some(root) = self.surface.root.as_mut() {
            root.clips.clear();
        }
        self.surface.mask_bytes = 0;
        self.surface.discard_depth = 0;
        self.transforms.truncate(1);
        self.group_bytes = 0;
        self.images.end_frame();
    }

    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color) {
        let Some(ts) = self.draw_ts() else { return };
        let Some(paint) = solid_paint(color) else {
            return;
        };
        let rect = snap_rect(&rect, &ts, Snap::Nearest);
        let Some(path) = rrect_path(&rect, radii) else {
            return;
        };
        // A large fill with a lot of full coverage through a clip mask (a
        // page inside a rounded container): the full part is written
        // straight to the layer.
        let visible = self.surface.clip_bounds();
        if let Some(dev) = path.clone().transform(ts)
            && let Some(dev) = safe_device_path(dev, &visible)
            && let Some(shape) = IRect::from_ts_rect(&dev.bounds()).map(|b| b.inflate(1))
            && let area = shape.intersect(&visible)
            && !area.is_empty()
        {
            let interior = self.direct_interior(&rect, radii, &ts, &area);
            if !interior.is_empty() {
                let c = to_u8(premul(color));
                self.surface.draw_split(shape, interior.area(), |pm, mask| {
                    draw_split(pm, mask, &Fill::Solid(c, &paint), &interior, &area, &dev);
                });
                return;
            }
        }
        self.fill_local(path, &paint, FillRule::Winding, ts);
    }

    fn draw_border(&mut self, border: &Border) {
        self.draw_border_impl(border);
    }

    fn draw_linear_gradient(&mut self, g: &LinearGradient) {
        if self.surface.work.stopped() {
            return;
        }
        let ramp = Ramp::new(&g.stops, g.extend);
        self.fill_gradient(
            g.rect,
            &g.radii,
            ramp,
            Geometry::Linear {
                start: g.start,
                end: g.end,
            },
        );
    }

    fn draw_radial_gradient(&mut self, g: &RadialGradient) {
        if self.surface.work.stopped() {
            return;
        }
        let ramp = Ramp::new(&g.stops, g.extend);
        self.fill_gradient(
            g.rect,
            &g.radii,
            ramp,
            Geometry::Radial {
                center: g.center,
                rx: g.radius_x,
                ry: g.radius_y,
            },
        );
    }

    fn draw_conic_gradient(&mut self, g: &ConicGradient) {
        if self.surface.work.stopped() {
            return;
        }
        let ramp = Ramp::new(&g.stops, g.extend);
        self.fill_gradient(
            g.rect,
            &g.radii,
            ramp,
            Geometry::Conic {
                center: g.center,
                angle: g.angle,
            },
        );
    }

    fn draw_box_shadow(&mut self, shadow: &BoxShadow) {
        let Some(ts) = self.draw_ts() else { return };
        let clip = self.surface.clip_bounds();
        // What the shadow can cover: the box grown by its blur, spread and
        // offset, where the clip lets it show.
        let reach = shadow.blur_radius.max(0.0) * 1.5
            + shadow.spread.abs()
            + shadow.offset.x.abs().max(shadow.offset.y.abs());
        let covered = device_bounds(&ts, &shadow.rect.inflate(reach, reach))
            .map_or(clip, |b| b.intersect(&clip));
        // A large blur is made at a reduced resolution (see `shadow`).
        let sigma = shadow.blur_radius.max(0.0) / 2.0 * uniform_scale(&ts);
        let per_pixel = if sigma > super::shadow::LOW_RES_SIGMA {
            work::SHADOW_LOW_RES
        } else {
            work::SHADOW
        };
        if !self
            .surface
            .work
            .effect(covered.area().saturating_mul(per_pixel), "box-shadow")
        {
            return;
        }
        if let Some((pm, at)) = super::shadow::render(shadow, &ts, &clip) {
            self.surface
                .composite(&pm, (at.x0, at.y0), &PixmapPaint::default());
        }
    }

    fn draw_glyphs(&mut self, run: &GlyphRun) {
        self.draw_glyphs_impl(run);
    }

    fn draw_image(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        rect: Rect,
        clip: Rect,
        radii: &CornerRadii,
        rendering: ImageRendering,
    ) {
        self.draw_image_impl(key, image, rect, clip, radii, rendering);
    }

    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii) {
        self.push_clip_impl(rect, radii);
    }

    fn push_clip_path(&mut self, path: &ClipPath) {
        self.push_clip_path_impl(path);
    }

    fn push_text_clip(&mut self, runs: &[GlyphRun], bounds: Rect) {
        self.push_text_clip_impl(runs, bounds);
    }

    fn pop_clip(&mut self) {
        self.pop_clip_impl();
    }

    fn push_transform(&mut self, transform: &ferrite_gfx::Transform2D) {
        let t = self.current().pre_concat(to_ts(transform));
        self.transforms.push(t);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    /// The frame's base transform without the scroll translation: the device
    /// scale alone (frames started by `begin_frame` map the viewport origin
    /// to device (0,0)).
    fn push_viewport_transform(&mut self, _scroll: ferrite_gfx::Point) {
        let base = self.frame.base;
        self.transforms.push(Transform::from_row(
            base.sx, base.ky, base.kx, base.sy, 0.0, 0.0,
        ));
    }

    fn push_group(&mut self, bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]) {
        self.push_group_impl(bounds, opacity, blend, filters);
    }

    fn pop_group(&mut self) {
        self.pop_group_impl();
    }

    fn draw_layer(&mut self, _layer_id: u64, layer: &RasterLayer, dest: Rect, opacity: f32) {
        self.draw_layer_impl(layer, dest, opacity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
    use ferrite_gfx::{GlyphId, Point};
    use ferrite_paint::Glyph;

    /// Nested text clips over a whole frame hold at most
    /// `COVERAGE_MEMORY_BUDGET` bytes of coverage; one beyond it clips
    /// everything instead of allocating.
    #[test]
    fn text_clip_coverage_memory_is_bounded() {
        let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
        let frame = Rect::new(0.0, 0.0, 4096.0, 2048.0);
        c.begin_frame(&FrameParams {
            viewport: frame,
            scale: 1.0,
            clear_color: Color::WHITE,
        });
        let run = GlyphRun {
            font: AHEM_FONT_ID,
            size: 1024.0,
            color: Color::BLACK,
            glyphs: (0..4)
                .map(|i| Glyph {
                    id: GlyphId(u32::from(b'X')),
                    origin: Point::new(i as f32 * 1024.0, 820.0),
                })
                .collect(),
            bounds: frame,
            is_color: false,
        };
        let held = |c: &SoftwareCompositor| -> usize {
            (c.surface.root.iter())
                .chain(&c.surface.stack)
                .map(Layer::coverage_bytes)
                .sum()
        };
        c.push_text_clip(std::slice::from_ref(&run), frame);
        let one = held(&c);
        assert!(one >= 4096 * 2048, "{one}");
        for _ in 0..16 {
            c.push_text_clip(std::slice::from_ref(&run), frame);
        }
        assert!(held(&c) <= COVERAGE_MEMORY_BUDGET);
        // Past the budget everything is clipped.
        assert!(c.surface.clip_bounds().is_empty());
        for _ in 0..17 {
            c.pop_clip();
        }
        assert_eq!(held(&c), 0);
    }
}
