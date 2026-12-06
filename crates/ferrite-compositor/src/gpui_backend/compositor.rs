//! [`GpuiCompositor`]: the [`Compositor`] backend that paints display items
//! with GPUI primitives during an element's paint phase.
//!
//! Coordinate spaces: the driver speaks CSS px in the current display-list
//! space. The compositor keeps the accumulated transform from that space to
//! window space (GPUI logical px), starting from
//! `window = element_origin + (page − viewport_origin) × zoom`.
//! GPUI applies the device scale factor itself.
//!
//! Clips: GPUI only offers `Window::with_content_mask(mask, closure)`, which
//! intersects with the enclosing mask for the duration of the closure.
//! Content masks are axis-aligned rectangles and intersection is
//! associative, so the compositor keeps the stack of *effective* clip
//! rectangles itself (each already intersected with its parent) and wraps
//! each primitive in a single, non-nested `with_content_mask`. That avoids
//! recursion (and so any depth limit) for deeply nested clips in hostile
//! content, and it is exactly equivalent to nesting.

use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, Filter, GlyphRun,
    GradientStop, ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
};
use gpui::{
    Background, ContentMask, Corners, Edges, PathBuilder, Window, fill, linear_color_stop,
    linear_gradient, point, px, quad, transparent_black,
};

use super::convert::{
    AxisTransform, bounds, corners, gradient_mapping, hsla, outer_shadow_masks, rect_from_bounds,
    snap_rect_to_device, spread_shadow_radii,
};
use super::images::ImageResources;
use super::text::{GpuiTextSystem, MAX_RASTER_EM_PX};
use crate::backend::{Capabilities, Compositor, FrameParams, RasterLayer};

/// What the GPUI backend draws natively (ARCHITECTURE.md §5, "GPUI-native vs.
/// software-fallback split"). Everything reported `false` is rasterized by the
/// software backend into a layer and drawn with [`Compositor::draw_layer`].
pub const GPUI_CAPABILITIES: Capabilities = Capabilities {
    // Content masks are rectangles.
    rounded_clips: false,
    // Rotation/skew would need per-primitive transforms GPUI does not offer
    // for quads, shadows and glyphs.
    non_axis_aligned_transforms: false,
    // Folded into geometry (see `GpuiCompositor::push_transform`).
    scale_transforms: true,
    // GPUI has no offscreen groups.
    group_opacity: false,
    blend_modes: false,
    filters: false,
    // GPUI backgrounds carry exactly two stops.
    multi_stop_linear_gradients: false,
    radial_gradients: false,
    conic_gradients: false,
    // Non-solid styles. Uniform solid borders are native.
    complex_borders: false,
    // GPUI quads have one radius per corner.
    elliptical_radii: false,
    // One color: a bordered quad with per-side widths (radii included).
    // Several colors, square corners: quads for the straight parts and
    // triangles where two colors meet (`paint_border_sides`).
    per_side_solid_borders: true,
    // GPUI samples sprites bilinearly; pixelated images are uploaded
    // upscaled by their integer factors with nearest neighbour, which is
    // CSS Images 3 §5.2's algorithm (see `crate::pixelated`).
    pixelated_images: true,
    // Content masks are rectangles. Rectangle and rounded-rectangle paths
    // become ordinary clips (the driver maps them); others fall back.
    path_clips: false,
    // Content masks cannot follow glyph shapes: text-clipped ranges
    // (`background-clip: text`) are rasterized by the software backend.
    text_clips: false,
};

/// Paints display items into a GPUI window. Created for one composite (one
/// `Driver::composite` call) inside an element's paint phase.
pub struct GpuiCompositor<'a> {
    window: &'a mut Window,
    text: &'a GpuiTextSystem,
    resources: &'a mut ImageResources,
    /// Element bounds in window space (logical px).
    element: Rect,
    /// CSS px → logical px (page zoom).
    zoom: f32,
    /// Accumulated transforms, current space → window space. Never empty
    /// while a frame is open.
    transforms: Vec<Transform2D>,
    /// Effective clips in window space; `None` means nothing is visible.
    clips: Vec<Option<Rect>>,
    /// Group opacities that reached us despite `group_opacity: false`
    /// (contract violation); folded into colors.
    opacities: Vec<f32>,
    /// Device pixels per logical pixel (for glyph size limits).
    device_scale: f32,
    /// One-time warnings, so a hostile list cannot flood the log.
    warned: Warned,
}

#[derive(Default)]
struct Warned {
    unsupported: bool,
    unknown_font: bool,
    huge_glyph: bool,
}

impl<'a> GpuiCompositor<'a> {
    /// `element` is the element's bounds in window space and `zoom` the CSS
    /// px → logical px factor.
    pub fn new(
        window: &'a mut Window,
        text: &'a GpuiTextSystem,
        resources: &'a mut ImageResources,
        element: Rect,
        zoom: f32,
    ) -> Self {
        let device_scale = window.scale_factor();
        Self {
            window,
            text,
            resources,
            element,
            zoom: if zoom.is_finite() && zoom > 0.0 {
                zoom
            } else {
                1.0
            },
            transforms: vec![Transform2D::IDENTITY],
            clips: vec![Some(element)],
            opacities: Vec::new(),
            device_scale: if device_scale.is_finite() && device_scale > 0.0 {
                device_scale
            } else {
                1.0
            },
            warned: Warned::default(),
        }
    }

    fn transform(&self) -> AxisTransform {
        AxisTransform::from_transform(self.transforms.last().unwrap_or(&Transform2D::IDENTITY))
    }

    fn clip(&self) -> Option<Rect> {
        self.clips.last().copied().flatten()
    }

    fn opacity(&self) -> f32 {
        self.opacities.iter().product()
    }

    fn warn_unsupported(&mut self, what: &str) {
        if !self.warned.unsupported {
            self.warned.unsupported = true;
            tracing::warn!(
                what,
                "GPUI compositor received an item outside its capabilities; drawing an approximation"
            );
        }
    }

    /// Run `paint` with the current clip as content mask, unless nothing of
    /// `extent` (window space) is visible.
    fn paint_clipped(&mut self, extent: Option<Rect>, paint: impl FnOnce(&mut Window)) {
        let Some(clip) = self.clip() else {
            return;
        };
        if let Some(extent) = extent
            && !extent.intersects(&clip)
        {
            return;
        }
        self.window.with_content_mask(
            Some(ContentMask {
                bounds: bounds(clip),
            }),
            paint,
        );
    }

    /// Fill `rect` (window space) with a background.
    fn paint_background(
        &mut self,
        rect: Rect,
        corner_radii: Corners<gpui::Pixels>,
        bg: Background,
    ) {
        if rect.is_empty() || !rect.is_finite() {
            return;
        }
        self.paint_clipped(Some(rect), |window| {
            window.paint_quad(fill(bounds(rect), bg).corner_radii(corner_radii));
        });
    }

    /// Solid fill used by degraded paths: the unweighted average of the stops
    /// (an approximation of CSS Images 3 §3.3's average gradient color).
    fn fill_average(&mut self, rect: &Rect, radii: &CornerRadii, stops: &[GradientStop]) {
        if stops.is_empty() {
            return;
        }
        let n = stops.len() as f32;
        let sum = stops.iter().fold([0.0f32; 4], |acc, s| {
            let c = s.color.sanitized();
            [acc[0] + c.r, acc[1] + c.g, acc[2] + c.b, acc[3] + c.a]
        });
        let avg = Color::new(sum[0] / n, sum[1] / n, sum[2] / n, sum[3] / n);
        self.fill_rect(*rect, radii, avg);
    }

    /// A solid border with square corners whose sides differ in color: each
    /// side is a mitred trapezoid whose color transition runs from the outer
    /// to the inner corner, which satisfies CSS Backgrounds 3 §4.4 "Color and
    /// Style Transitions" (the transition point is a monotonic function of
    /// the ratio of the adjoining border widths), and matches the software
    /// backend's side regions.
    ///
    /// The straight part of every side is a quad. A corner square goes to the
    /// horizontal side as part of its quad when its two sides share a color
    /// (or one of them has no width); only corners where two colors meet are
    /// split into two triangles (paths). Tables, whose cell borders usually
    /// differ only in width, therefore cost a handful of quads per border.
    fn paint_border_sides(&mut self, outer: Rect, widths: [f32; 4], colors: [Color; 4]) {
        let [t, r, b, l] = widths;
        let (x0, y0, x1, y1) = (outer.min_x(), outer.min_y(), outer.max_x(), outer.max_y());
        let ix0 = (x0 + l).min(x1);
        let ix1 = (x1 - r).max(ix0);
        let iy0 = (y0 + t).min(y1);
        let iy1 = (y1 - b).max(iy0);
        let opacity = self.opacity();
        let [ct, cr, cb, cl] = colors.map(|c| (!c.is_transparent()).then(|| hsla(c, opacity)));
        // A corner needs a diagonal when both of its sides have width and
        // their colors differ. When the vertical side's color is opaque, the
        // horizontal side's quad covers the whole corner square and only the
        // vertical side's triangle is drawn over it: the anti-aliased
        // diagonal then blends the two colors (as the software backend's
        // coverage-summing side masks do) instead of letting the background
        // show through between two anti-aliased triangles.
        let split = |w0: f32, c0: Color, w1: f32, c1: Color| w0 > 0.0 && w1 > 0.0 && c0 != c1;
        let under = |horizontal: Color, vertical: Color| {
            !horizontal.is_transparent() && vertical.sanitized().a * opacity >= 1.0
        };
        let corner_spec = [
            (
                split(t, colors[0], l, colors[3]),
                under(colors[0], colors[3]),
            ),
            (
                split(t, colors[0], r, colors[1]),
                under(colors[0], colors[1]),
            ),
            (
                split(b, colors[2], r, colors[1]),
                under(colors[2], colors[1]),
            ),
            (
                split(b, colors[2], l, colors[3]),
                under(colors[2], colors[3]),
            ),
        ];
        let [tl, tr, br, bl] = corner_spec;
        // The horizontal quad stops at the inner corner only where the
        // corner is split into two triangles.
        let inset = |(split, under): (bool, bool)| split && !under;
        let pick = |c: (bool, bool), inner: f32, outer: f32| if inset(c) { inner } else { outer };
        let quads = [
            (ct, [pick(tl, ix0, x0), y0, pick(tr, ix1, x1), iy0]),
            (cb, [pick(bl, ix0, x0), iy1, pick(br, ix1, x1), y1]),
            (cl, [x0, iy0, ix0, iy1]),
            (cr, [ix1, iy0, x1, iy1]),
        ];
        for (color, [qx0, qy0, qx1, qy1]) in quads {
            let Some(color) = color else { continue };
            if qx1 <= qx0 || qy1 <= qy0 {
                continue;
            }
            let rect = Rect::from_points(Point::new(qx0, qy0), Point::new(qx1, qy1));
            self.paint_clipped(Some(rect), |window| {
                window.paint_quad(fill(bounds(rect), color));
            });
        }
        // Corner triangles: (corner, horizontal side color, vertical side
        // color, outer corner, corner point on the horizontal side, on the
        // vertical side, inner corner).
        let corner_parts = [
            (tl, ct, cl, (x0, y0), (ix0, y0), (x0, iy0), (ix0, iy0)),
            (tr, ct, cr, (x1, y0), (ix1, y0), (x1, iy0), (ix1, iy0)),
            (br, cb, cr, (x1, y1), (ix1, y1), (x1, iy1), (ix1, iy1)),
            (bl, cb, cl, (x0, y1), (ix0, y1), (x0, iy1), (ix0, iy1)),
        ];
        for ((split, under), horizontal, vertical, corner, h, v, inner) in corner_parts {
            if !split {
                continue;
            }
            let horizontal = if under { None } else { horizontal };
            for (color, mid) in [(horizontal, h), (vertical, v)] {
                let Some(color) = color else { continue };
                let mut builder = PathBuilder::fill();
                builder.move_to(point(px(corner.0), px(corner.1)));
                builder.line_to(point(px(mid.0), px(mid.1)));
                builder.line_to(point(px(inner.0), px(inner.1)));
                builder.close();
                let Ok(path) = builder.build() else {
                    continue;
                };
                self.paint_clipped(Some(outer), |window| window.paint_path(path, color));
            }
        }
    }
}

/// Whether a border side paints anything.
fn side_paints(side: &BorderSide) -> bool {
    side.style.is_visible() && side.width > 0.0 && side.width.is_finite()
}

impl Compositor for GpuiCompositor<'_> {
    fn capabilities(&self) -> Capabilities {
        GPUI_CAPABILITIES
    }

    fn begin_frame(&mut self, params: &FrameParams) {
        let v = params.viewport.origin;
        let base = Transform2D::translation(-v.x, -v.y)
            .then(&Transform2D::scaling(self.zoom, self.zoom))
            .then(&Transform2D::translation(
                self.element.x(),
                self.element.y(),
            ));
        self.transforms.clear();
        self.transforms.push(base);
        self.clips.clear();
        self.clips.push(Some(self.element));
        self.opacities.clear();
        // Images converted off the UI thread since the last frame.
        self.resources.begin_frame();
        if !params.clear_color.is_transparent() {
            let element = self.element;
            self.paint_background(
                element,
                Corners::default(),
                hsla(params.clear_color, 1.0).into(),
            );
        }
    }

    fn end_frame(&mut self) {
        self.resources.end_frame(self.window);
    }

    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color) {
        if color.is_transparent() || !rect.is_finite() {
            return;
        }
        let t = self.transform();
        let mapped = t.map_rect(&rect);
        let c = corners(radii, rect.size, t.uniform_scale());
        let bg = hsla(color, self.opacity());
        self.paint_background(mapped, c, bg.into());
    }

    fn draw_border(&mut self, border: &Border) {
        if !border.rect.is_finite() {
            return;
        }
        let sides = border.sides();
        if !sides.iter().any(|s| side_paints(s)) {
            return;
        }
        let t = self.transform();
        let outer = t.map_rect(&border.rect);
        if outer.is_empty() {
            return;
        }
        let w = |s: &BorderSide, k: f32| {
            if side_paints(s) {
                s.width * k.abs()
            } else {
                0.0
            }
        };
        let widths = [
            w(&border.top, t.sy),
            w(&border.right, t.sx),
            w(&border.bottom, t.sy),
            w(&border.left, t.sx),
        ];
        let colors = [
            border.top.color,
            border.right.color,
            border.bottom.color,
            border.left.color,
        ];
        let painting: Vec<&BorderSide> = sides.iter().copied().filter(|s| side_paints(s)).collect();
        let one_color = painting.windows(2).all(|p| p[0].color == p[1].color);
        let all_solid = painting.iter().all(|s| s.style == BorderStyle::Solid);
        let has_radii = !border.radii.is_zero();
        let opacity = self.opacity();
        let edges = Edges {
            top: px(widths[0]),
            right: px(widths[1]),
            bottom: px(widths[2]),
            left: px(widths[3]),
        };
        let c = corners(&border.radii, border.rect.size, t.uniform_scale());

        if one_color && all_solid {
            // Uniform solid borders (the native case), and single-color solid
            // borders with per-side widths, which GPUI's quad shader handles
            // including radii.
            let color = painting.first().map_or(Color::TRANSPARENT, |s| s.color);
            let q = quad(
                bounds(outer),
                c,
                transparent_black(),
                edges,
                hsla(color, opacity),
                gpui::BorderStyle::Solid,
            );
            self.paint_clipped(Some(outer), |window| window.paint_quad(q));
            return;
        }
        if all_solid && !has_radii {
            self.paint_border_sides(outer, widths, colors);
            return;
        }
        // Not reachable with `complex_borders: false` (the driver routes these
        // to the software backend). Degrade: one color, dashed if the
        // visible sides are dashed/dotted, otherwise solid.
        self.warn_unsupported("complex border");
        let color = painting.first().map_or(Color::TRANSPARENT, |s| s.color);
        let dashed = painting
            .iter()
            .all(|s| matches!(s.style, BorderStyle::Dashed | BorderStyle::Dotted));
        let q = quad(
            bounds(outer),
            c,
            transparent_black(),
            edges,
            hsla(color, opacity),
            if dashed {
                gpui::BorderStyle::Dashed
            } else {
                gpui::BorderStyle::Solid
            },
        );
        self.paint_clipped(Some(outer), |window| window.paint_quad(q));
    }

    fn draw_linear_gradient(&mut self, g: &LinearGradient) {
        if !g.rect.is_finite() {
            return;
        }
        let (first, last) = match (g.stops.first(), g.stops.last()) {
            (Some(first), Some(last)) => (*first, *last),
            _ => return,
        };
        if g.stops.len() > 2 {
            self.warn_unsupported("multi-stop linear gradient");
        }
        let t = self.transform();
        let rect = t.map_rect(&g.rect);
        let c = corners(&g.radii, g.rect.size, t.uniform_scale());
        let opacity = self.opacity();
        let mapping = (g.stops.len() >= 2)
            .then(|| {
                gradient_mapping(
                    &rect,
                    t.map_point(g.start),
                    t.map_point(g.end),
                    (first.offset, last.offset),
                )
            })
            .flatten();
        let Some(m) = mapping else {
            // One stop, or a zero-length gradient line. With no direction,
            // every point is at or past the last stop, and CSS Images 3
            // §3.4.2 colors the line past the last stop with that stop's color.
            self.paint_background(rect, c, hsla(last.color, opacity).into());
            return;
        };
        // CSS interpolates in premultiplied space (CSS Images 3 §3.4.2
        // "Coloring the Gradient Line"); GPUI mixes straight colors. They
        // agree when one stop is fully transparent once its RGB is taken from
        // the other stop, which covers the common fade-out gradients.
        let (mut c0, mut c1) = (first.color.sanitized(), last.color.sanitized());
        if c0.a <= 0.0 {
            c0 = c1.with_alpha(0.0);
        } else if c1.a <= 0.0 {
            c1 = c0.with_alpha(0.0);
        }
        let bg = linear_gradient(
            m.angle,
            linear_color_stop(hsla(c0, opacity), m.from),
            linear_color_stop(hsla(c1, opacity), m.to),
        );
        self.paint_background(rect, c, bg);
    }

    fn draw_radial_gradient(&mut self, g: &RadialGradient) {
        // Not reachable with `radial_gradients: false`.
        self.warn_unsupported("radial gradient");
        self.fill_average(&g.rect, &g.radii, &g.stops);
    }

    fn draw_conic_gradient(&mut self, g: &ConicGradient) {
        // Not reachable with `conic_gradients: false`.
        self.warn_unsupported("conic gradient");
        self.fill_average(&g.rect, &g.radii, &g.stops);
    }

    fn draw_box_shadow(&mut self, s: &BoxShadow) {
        if s.color.is_transparent()
            || !(s.rect.is_finite()
                && s.offset.x.is_finite()
                && s.offset.y.is_finite()
                && s.blur_radius.is_finite()
                && s.spread.is_finite())
        {
            return;
        }
        let t = self.transform();
        let k = t.uniform_scale();
        let color = hsla(s.color, self.opacity());
        // CSS Backgrounds 3 §6.1.2: Gaussian with σ = blur / 2. GPUI's shadow
        // shader takes σ directly.
        let sigma = (s.blur_radius.max(0.0) / 2.0) * k;
        if s.inset {
            // Inset: clipped to the padding box (`s.rect`, inner radii). GPUI
            // offsets and shrinks the hole by the spread and clips to the
            // element shape itself.
            let padding_box = t.map_rect(&s.rect);
            let c = corners(&s.radii, s.rect.size, k);
            let shadow = gpui::BoxShadow {
                color,
                offset: point(px(s.offset.x * t.sx), px(s.offset.y * t.sy)),
                blur_radius: px(sigma),
                spread_radius: px(s.spread * k),
                inset: true,
            };
            self.paint_clipped(Some(padding_box), |window| {
                window.paint_inset_shadows(bounds(padding_box), c, &[shadow]);
            });
            return;
        }
        // Outer: the shadow shape is the border box offset and outset by the
        // spread, with radii grown by CSS Backgrounds 3 §6.1.1's rule. GPUI's
        // own spread does not adjust radii, so it is applied here.
        let shape_local = s
            .rect
            .translate(s.offset.x, s.offset.y)
            .inflate(s.spread, s.spread);
        if shape_local.is_empty() {
            return;
        }
        let shape_radii = spread_shadow_radii(&s.radii, s.spread);
        let shape = t.map_rect(&shape_local);
        let shape_corners = corners(&shape_radii, shape_local.size, k);
        // The blur's visible tail ends ~3σ out (GPUI draws exactly that far).
        let extent = shape.inflate(3.0 * sigma, 3.0 * sigma);
        let border_box = t.map_rect(&s.rect);
        let box_corners = corners(&s.radii, s.rect.size, k);
        let masks = outer_shadow_masks(
            &border_box,
            &extent,
            [
                f32::from(box_corners.top_left),
                f32::from(box_corners.top_right),
                f32::from(box_corners.bottom_right),
                f32::from(box_corners.bottom_left),
            ],
        );
        let shadow = gpui::BoxShadow {
            color,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(sigma),
            spread_radius: px(0.0),
            inset: false,
        };
        let Some(clip) = self.clip() else {
            return;
        };
        let device_scale = self.device_scale;
        for mask in masks {
            let Some(mask) = snap_rect_to_device(&mask, device_scale).intersection(&clip) else {
                continue;
            };
            let shadow = shadow.clone();
            self.window.with_content_mask(
                Some(ContentMask {
                    bounds: bounds(mask),
                }),
                |window| window.paint_drop_shadows(bounds(shape), shape_corners, &[shadow]),
            );
        }
    }

    fn draw_glyphs(&mut self, run: &GlyphRun) {
        if run.glyphs.is_empty() || run.color.is_transparent() && !run.is_color {
            return;
        }
        let Some(font_id) = self.text.gpui_font_id(run.font) else {
            if !self.warned.unknown_font {
                self.warned.unknown_font = true;
                tracing::warn!(
                    font = run.font.0,
                    "glyph run uses a font id the text system never issued; skipped"
                );
            }
            return;
        };
        let t = self.transform();
        let size = run.size * t.sy.abs();
        if !(size.is_finite() && size > 0.0) {
            return;
        }
        if size * self.device_scale > MAX_RASTER_EM_PX {
            if !self.warned.huge_glyph {
                self.warned.huge_glyph = true;
                tracing::warn!(
                    size,
                    "glyph run exceeds the rasterization size limit; skipped"
                );
            }
            return;
        }
        let extent = run.bounds.is_finite().then(|| t.map_rect(&run.bounds));
        let color = hsla(run.color, self.opacity());
        let font_size = px(size);
        let is_color = run.is_color;
        let glyphs = &run.glyphs;
        // One GPUI layer per run, as GPUI paints its own text lines: the
        // run's glyphs share one draw order, found with a single query of the
        // scene's bounds tree. Inserting every glyph into the tree on its own
        // was three quarters of a text-heavy frame's CPU time (Wikipedia,
        // scrolling). Glyphs of one run in one color may overlap in any
        // order, and the layer is ordered above everything painted before it
        // that it overlaps, and below everything painted after.
        // GPUI rasterizes a glyph into its atlas the first time it is
        // painted; slow runs are that work (frame-time diagnostics).
        let started = std::time::Instant::now();
        self.paint_clipped(extent, |window| {
            window.paint_layer(|window| {
                for g in glyphs {
                    if !(g.origin.x.is_finite() && g.origin.y.is_finite()) {
                        continue;
                    }
                    let p = t.map_point(g.origin);
                    let origin = point(px(p.x), px(p.y));
                    let glyph = gpui::GlyphId(g.id.0);
                    let painted = if is_color {
                        window.paint_emoji(origin, font_id, glyph, font_size)
                    } else {
                        window.paint_glyph(origin, font_id, glyph, font_size, color)
                    };
                    if let Err(err) = painted {
                        tracing::trace!(glyph = glyph.0, "glyph not painted: {err:#}");
                    }
                }
            });
        });
        let elapsed = started.elapsed();
        if elapsed.as_micros() >= 500 {
            tracing::debug!(
                glyphs = glyphs.len(),
                size = f32::from(font_size),
                micros = elapsed.as_micros() as u64,
                "slow glyph run (glyph rasterization)"
            );
        }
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
        if !(rect.is_finite() && clip.is_finite()) || rect.is_empty() {
            return;
        }
        let t = self.transform();
        let dest = t.map_rect(&rect);
        let clip_rect = t.map_rect(&clip);
        let Some(shown) = dest.intersection(&clip_rect) else {
            return;
        };
        let c = corners(radii, clip.size, t.uniform_scale());
        // CSS Images 3 §5.2 `pixelated`: GPUI only samples bilinearly, so
        // the nearest-neighbour step is done on upload (an integer upscale
        // for the device size), and GPUI's bilinear sampling scales the rest
        // of the way, as the spec describes. At 1x it is the smooth image.
        let (kx, ky) = if rendering == ImageRendering::Pixelated {
            crate::pixelated::factors(
                image.width,
                image.height,
                dest.width() * self.device_scale,
                dest.height() * self.device_scale,
            )
        } else {
            (1, 1)
        };
        let uploaded = if kx > 1 || ky > 1 {
            self.resources
                .pixelated_image(key, image, kx, ky)
                .or_else(|| {
                    ferrite_gfx::compat::report(
                        ferrite_gfx::CompatArea::Image,
                        "image-rendering: pixelated (drawn smooth)",
                        &format!("{}x{} image magnified {kx}x{ky}", image.width, image.height),
                    );
                    self.resources.image(key, image)
                })
        } else {
            self.resources.image(key, image)
        };
        let Some(uploaded) = uploaded else {
            return;
        };
        // The upload carries a one-texel clamp border (`clamped_bgra`): its
        // full extent is `dest` grown by one texel on every side, which puts
        // the image's own texels exactly on `dest`.
        let texel_w = dest.width() / uploaded.width.max(1) as f32;
        let texel_h = dest.height() / uploaded.height.max(1) as f32;
        let padded = dest.inflate(texel_w, texel_h);
        let rounded = c != Corners::default();
        // GPUI draws the part of an image inside its first bounds argument,
        // choosing the matching sub-tile in whole texels, and rounds the
        // corners of that part. Whole-texel sub-tiles misplace clipped content
        // by up to half a texel, so unless a rounded clip needs the corners
        // (GPUI masks are rectangles), the sprite is the whole destination
        // and the clip is applied as a content mask.
        let sprite = if rounded && !approx_eq(&shown, &dest) {
            shown
        } else {
            dest
        };
        let Some(painted) = self.clip().and_then(|clip| clip.intersection(&shown)) else {
            return;
        };
        let image = uploaded.image;
        // GPUI copies an image into its sprite atlas the first time it is
        // painted; slow paints are that copy (frame-time diagnostics).
        let started = std::time::Instant::now();
        self.window.with_content_mask(
            Some(ContentMask {
                bounds: bounds(painted),
            }),
            |window| {
                if let Err(err) =
                    window.paint_image(bounds(sprite), bounds(padded), c, image, 0, false)
                {
                    tracing::debug!("image not painted: {err:#}");
                }
            },
        );
        let elapsed = started.elapsed();
        if elapsed.as_micros() >= 500 {
            tracing::debug!(
                texels = u64::from(uploaded.width) * u64::from(uploaded.height),
                micros = elapsed.as_micros() as u64,
                "slow image paint (atlas upload)"
            );
        }
    }

    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii) {
        if !radii.is_zero() {
            // Not reachable with `rounded_clips: false`.
            self.warn_unsupported("rounded clip");
        }
        let mapped = rect.is_finite().then(|| self.transform().map_rect(&rect));
        let next = match (self.clip(), mapped) {
            (Some(current), Some(mapped)) => current.intersection(&mapped),
            _ => None,
        };
        self.clips.push(next);
    }

    fn pop_clip(&mut self) {
        // The base clip (element bounds) is never popped.
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    fn push_transform(&mut self, transform: &Transform2D) {
        if !transform.is_axis_aligned() {
            // Not reachable with `non_axis_aligned_transforms: false`.
            self.warn_unsupported("rotation/skew transform");
        }
        let current = *self.transforms.last().unwrap_or(&Transform2D::IDENTITY);
        self.transforms.push(transform.then(&current));
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    /// The frame's base transform without the scroll offset, computed
    /// directly (not by cancelling the offset), so fixed content keeps
    /// exactly the same window coordinates at every scroll position.
    fn push_viewport_transform(&mut self, _scroll: Point) {
        self.transforms
            .push(
                Transform2D::scaling(self.zoom, self.zoom).then(&Transform2D::translation(
                    self.element.x(),
                    self.element.y(),
                )),
            );
    }

    fn push_group(&mut self, _bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]) {
        // Not reachable: the driver only opens groups the backend supports and
        // GPUI supports none. Degrade by folding opacity into colors (exact
        // for groups that contain a single item).
        if blend != BlendMode::Normal || !filters.is_empty() || opacity < 1.0 {
            self.warn_unsupported("compositing group");
        }
        self.opacities.push(if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        });
    }

    fn pop_group(&mut self) {
        self.opacities.pop();
    }

    fn draw_layer(&mut self, layer_id: u64, layer: &RasterLayer, dest: Rect, opacity: f32) {
        if !dest.is_finite() || dest.is_empty() {
            return;
        }
        let opacity = opacity * self.opacity();
        if opacity <= 0.0 {
            return;
        }
        let mapped = self.transform().map_rect(&dest);
        let Some(render_image) = self.resources.layer(layer_id, layer, opacity) else {
            return;
        };
        self.paint_clipped(Some(mapped), |window| {
            if let Err(err) = window.paint_image(
                bounds(mapped),
                bounds(mapped),
                Corners::default(),
                render_image,
                0,
                false,
            ) {
                tracing::debug!("fallback layer not painted: {err:#}");
            }
        });
    }
}

/// Whether two window-space rects agree to within a thousandth of a pixel.
fn approx_eq(a: &Rect, b: &Rect) -> bool {
    const EPS: f32 = 1e-3;
    (a.x() - b.x()).abs() <= EPS
        && (a.y() - b.y()).abs() <= EPS
        && (a.width() - b.width()).abs() <= EPS
        && (a.height() - b.height()).abs() <= EPS
}

/// Size helper used by the element: logical px → CSS px viewport size.
pub(super) fn viewport_size(element: &Rect, zoom: f32) -> Size {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    Size::new(element.width() / zoom, element.height() / zoom)
}

/// Element bounds as a [`Rect`] (re-exported for the element module).
pub(super) fn element_rect(b: gpui::Bounds<gpui::Pixels>) -> Rect {
    rect_from_bounds(b)
}

/// Origin of the viewport after clamping a scroll position to the canvas.
pub(super) fn clamp_scroll(scroll: Point, canvas: Size, viewport: Size) -> Point {
    let max_x = (canvas.width - viewport.width).max(0.0);
    let max_y = (canvas.height - viewport.height).max(0.0);
    let clamp = |v: f32, max: f32| {
        if v.is_finite() {
            v.clamp(0.0, if max.is_finite() { max } else { 0.0 })
        } else {
            0.0
        }
    };
    Point::new(clamp(scroll.x, max_x), clamp(scroll.y, max_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_match_the_architecture_table() {
        let caps = GPUI_CAPABILITIES;
        assert!(caps.scale_transforms);
        assert!(!caps.rounded_clips && !caps.non_axis_aligned_transforms);
        assert!(!caps.group_opacity && !caps.blend_modes && !caps.filters);
        assert!(!caps.multi_stop_linear_gradients && !caps.radial_gradients);
        assert!(!caps.conic_gradients && !caps.complex_borders && !caps.elliptical_radii);
        assert!(caps.per_side_solid_borders && caps.pixelated_images);
        assert!(!caps.path_clips && !caps.text_clips);
    }

    #[test]
    fn scroll_clamping() {
        let canvas = Size::new(1000.0, 3000.0);
        let viewport = Size::new(800.0, 600.0);
        assert_eq!(
            clamp_scroll(Point::new(-5.0, 5000.0), canvas, viewport),
            Point::new(0.0, 2400.0)
        );
        assert_eq!(
            clamp_scroll(
                Point::new(f32::NAN, 10.0),
                Size::new(100.0, 100.0),
                viewport
            ),
            Point::new(0.0, 0.0)
        );
    }

    #[test]
    fn viewport_follows_zoom() {
        let r = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert_eq!(viewport_size(&r, 2.0), Size::new(400.0, 300.0));
        assert_eq!(viewport_size(&r, f32::NAN), Size::new(800.0, 600.0));
    }
}
