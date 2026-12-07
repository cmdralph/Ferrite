//! Backgrounds (CSS Backgrounds 3 §2–3): background color, layered
//! background images and gradients with `background-size`, `-position`,
//! `-repeat`, `-origin`, `-clip` and `-attachment`, and the canvas
//! background (§2.11).
//!
//! `background-attachment: fixed` (§2.5: "fixed with regard to the
//! viewport") is emitted as the painting area's clip (page coordinates,
//! scrolling with the box) around a pass-through *fixed* stacking context
//! holding the tiles in viewport coordinates, which the compositor pins to
//! the viewport like `position: fixed` content.

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    BackgroundAttachment, BackgroundLayer, BackgroundRepeatKeyword, BackgroundSize, BoxArea,
    ImageRenderingValue, ImageValue,
};
use ferrite_dom::NodeId;
use ferrite_gfx::{CornerRadii, Point, Rect, Size, Transform2D};
use ferrite_layout::fragment::BoxFragment;

use crate::border::{BoxGeom, fill};
use std::sync::Arc;

use crate::display_list::{
    BlendMode, DisplayItem, ImageData, ImageKey, ImageRendering, StackingContext,
};
use crate::emit::FixedSpace;
use crate::gradient::{GradientNote, GradientPaint, paint_gradient};
use crate::paint::Painter;
use crate::util::finite_or;

/// Most tiles one background layer may emit (reported when exceeded).
pub(crate) const MAX_TILES: u64 = 4096;
/// Tiles are emitted only within the visible region grown by this much in
/// every direction (at least; larger viewports grow it further).
pub(crate) const TILE_MARGIN: f32 = 2048.0;

impl BoxGeom {
    /// A `<box>` area of the box and its corner radii (§2.7).
    pub(crate) fn area(&self, a: BoxArea) -> (Rect, CornerRadii) {
        match a {
            BoxArea::BorderBox => (self.border_box, self.radii),
            BoxArea::PaddingBox => (self.padding_box, self.inner),
            BoxArea::ContentBox => (self.content_box, self.content_radii),
            // `background-clip: text` (Backgrounds 4 §2.1): the border box,
            // further clipped to the text (`crate::text_clip`).
            BoxArea::Text => (self.border_box, self.radii),
        }
    }
}

pub(crate) fn image_rendering(v: ImageRenderingValue) -> ImageRendering {
    match v {
        ImageRenderingValue::Auto => ImageRendering::Auto,
        ImageRenderingValue::Smooth | ImageRenderingValue::HighQuality => ImageRendering::Smooth,
        ImageRenderingValue::CrispEdges | ImageRenderingValue::Pixelated => {
            ImageRendering::Pixelated
        }
    }
}

/// §3.9 `background-size`, including the `round` adjustment.
pub(crate) fn tile_size(
    size: &BackgroundSize,
    area: Size,
    intrinsic: Option<(f32, f32)>,
    rx: BackgroundRepeatKeyword,
    ry: BackgroundRepeatKeyword,
) -> Size {
    let aw = finite_or(area.width, 0.0).max(0.0);
    let ah = finite_or(area.height, 0.0).max(0.0);
    let intrinsic = intrinsic.filter(|&(w, h)| w > 0.0 && h > 0.0);
    let ratio = intrinsic.map(|(w, h)| w / h);
    let explicit = |w: Option<f32>, h: Option<f32>| -> Size {
        match (w, h) {
            (Some(w), Some(h)) => Size::new(w, h),
            // "An auto value for one dimension is resolved by using the
            // image's intrinsic ratio and the size of the other dimension,
            // or failing that, using the image's intrinsic size, or failing
            // that, treating it as 100%."
            (Some(w), None) => Size::new(
                w,
                ratio
                    .map(|r| w / r)
                    .or(intrinsic.map(|i| i.1))
                    .unwrap_or(ah),
            ),
            (None, Some(h)) => Size::new(
                ratio
                    .map(|r| h * r)
                    .or(intrinsic.map(|i| i.0))
                    .unwrap_or(aw),
                h,
            ),
            (None, None) => intrinsic.map_or(Size::new(aw, ah), |(w, h)| Size::new(w, h)),
        }
    };
    let res = |l: &Option<ferrite_css::values::LengthPercentage>, basis: f32| {
        l.as_ref()
            .map(|l| finite_or(l.resolve(basis), 0.0).max(0.0))
    };
    let (mut s, auto_w, auto_h) = match size {
        BackgroundSize::Cover | BackgroundSize::Contain => {
            let s = match intrinsic {
                Some((iw, ih)) => {
                    let k = if matches!(size, BackgroundSize::Cover) {
                        (aw / iw).max(ah / ih)
                    } else {
                        (aw / iw).min(ah / ih)
                    };
                    Size::new(iw * k, ih * k)
                }
                None => Size::new(aw, ah),
            };
            (s, false, false)
        }
        BackgroundSize::Auto => (explicit(None, None), true, true),
        BackgroundSize::Explicit(w, h) => {
            (explicit(res(w, aw), res(h, ah)), w.is_none(), h.is_none())
        }
    };
    let (w0, h0) = (s.width, s.height);
    let round = BackgroundRepeatKeyword::Round;
    if rx == round && s.width > 0.0 && aw > 0.0 {
        s.width = aw / (aw / s.width).round().max(1.0);
    }
    if ry == round && s.height > 0.0 && ah > 0.0 {
        s.height = ah / (ah / s.height).round().max(1.0);
    }
    // "If background-repeat is round for one dimension only and if
    // background-size is auto for the other dimension, then there is a
    // third step: that other dimension is scaled so that the original
    // aspect ratio is restored."
    if rx == round && ry != round && auto_h && w0 > 0.0 {
        s.height = h0 * s.width / w0;
    } else if ry == round && rx != round && auto_w && h0 > 0.0 {
        s.width = w0 * s.height / h0;
    }
    s
}

/// Tile placement along one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Axis {
    pub start: f32,
    pub step: f32,
    pub count: u64,
}

/// §3.4 `background-repeat` for one axis: tiles covering `lo..hi` (the
/// painting area) for a tile of `size` positioned at `pos` within the
/// positioning area `area_lo..area_lo + area_len`.
pub(crate) fn axis(
    repeat: BackgroundRepeatKeyword,
    lo: f32,
    hi: f32,
    area_lo: f32,
    area_len: f32,
    pos: f32,
    size: f32,
) -> Axis {
    let single = Axis {
        start: pos,
        step: size,
        count: 1,
    };
    let cover = |origin: f32, step: f32| -> Axis {
        if !(step.is_finite() && step > 0.0) {
            return single;
        }
        let k0 = ((lo - origin) / step).floor();
        let start = origin + k0 * step;
        let n = ((hi - start) / step).ceil().max(0.0);
        Axis {
            start,
            step,
            count: if n.is_finite() { n as u64 } else { 0 },
        }
    };
    match repeat {
        BackgroundRepeatKeyword::NoRepeat => single,
        BackgroundRepeatKeyword::Repeat | BackgroundRepeatKeyword::Round => cover(pos, size),
        BackgroundRepeatKeyword::Space => {
            // "The image is repeated as often as will fit within the
            // background positioning area without being clipped and then
            // the images are spaced out to fill the area." With room for
            // fewer than two, a single image is placed at its position.
            let n = (area_len / size).floor();
            if n >= 2.0 && n.is_finite() {
                let gap = (area_len - n * size) / (n - 1.0);
                cover(area_lo, size + gap)
            } else {
                single
            }
        }
    }
}

/// Restrict an axis to tiles intersecting `lo..hi`.
fn window(a: Axis, size: f32, lo: f32, hi: f32) -> Axis {
    if a.count == 0 {
        return a;
    }
    if a.count == 1 {
        let hit = a.start < hi && a.start + size > lo;
        return Axis {
            count: u64::from(hit),
            ..a
        };
    }
    // Tile i spans start + i*step .. + size; it intersects lo..hi when
    // i > (lo - size - start) / step and i < (hi - start) / step.
    let i0 = (((lo - size - a.start) / a.step).floor() + 1.0).max(0.0);
    let i1 = ((hi - a.start) / a.step)
        .ceil()
        .min(a.count as f32)
        .max(0.0);
    let (i0, i1) = (i0 as u64, i1 as u64);
    Axis {
        start: a.start + i0 as f32 * a.step,
        step: a.step,
        count: i1.saturating_sub(i0),
    }
}

/// How a `background-attachment: fixed` layer is painted.
enum Fixed {
    /// Pinned to the viewport ([`Painter::paint_fixed_layer`]).
    Pin,
    /// In place, positioned against this rectangle.
    At(Rect),
    /// As `scroll` (CSS Transforms 1 §2).
    AsScroll,
}

enum LayerImage<'g> {
    Raster { key: ImageKey, w: u32, h: u32 },
    Gradient(&'g ferrite_css::values::Gradient),
}

impl Painter<'_, '_> {
    /// Background color and image layers of a box.
    pub(crate) fn paint_background(&mut self, b: &BoxFragment, g: &BoxGeom) {
        let style = &*b.style;
        let bg = &style.background;
        let color = style.background_color().sanitized();
        if !color.is_transparent() {
            // §2.10: the color is clipped like the bottom-most layer.
            let clip = bg.layers.last().map_or(BoxArea::BorderBox, |l| l.clip);
            let (area, radii) = g.area(clip);
            self.clipped_to(b, g, clip, |p| p.em.leaf(fill(area, radii, color)));
        }
        for layer in bg.layers.iter().rev() {
            if layer.image.is_none() {
                continue;
            }
            let (area, radii) = g.area(layer.clip);
            let positioning = match layer.attachment {
                BackgroundAttachment::Fixed => match self.fixed_mode(false) {
                    Fixed::Pin => {
                        // `background-clip: text` clips the pinned tiles
                        // like any other layer (Backgrounds 4 §2.1).
                        let node = b.node;
                        self.clipped_to(b, g, layer.clip, |p| {
                            p.paint_fixed_layer(node, layer, style, area, radii);
                        });
                        continue;
                    }
                    Fixed::At(p) => p,
                    Fixed::AsScroll => self.scroll_positioning(b, g, layer),
                },
                BackgroundAttachment::Local if b.scroll_id.is_some() => {
                    self.rep.report(
                        "background-attachment: local",
                        "painted as `scroll` on scroll containers",
                    );
                    g.area(layer.origin).0
                }
                _ => self.scroll_positioning(b, g, layer),
            };
            self.clipped_to(b, g, layer.clip, |p| {
                p.paint_layer(layer, style, area, radii, positioning);
            });
        }
    }

    /// The positioning area of a `scroll` layer: its `background-origin`
    /// box (§2.8).
    fn scroll_positioning(&self, b: &BoxFragment, g: &BoxGeom, layer: &BackgroundLayer) -> Rect {
        let own = g.area(layer.origin).0;
        // `box-decoration-break: slice` (CSS Fragmentation 3 §5.4): a piece
        // of an inline box split across lines positions its images as part
        // of the unbroken box, its pieces laid end to end.
        let addr = std::ptr::from_ref::<BoxFragment>(b) as usize;
        match self.tree.inline_slices.get(&addr) {
            Some(&(offset, total)) => Rect::new(
                own.x() - offset,
                own.y(),
                own.width() + (total - b.border_box.width()).max(0.0),
                own.height(),
            ),
            None => own,
        }
    }

    /// How a `fixed` layer is painted at the current point of the list
    /// (`canvas`: the root's layers, propagated to the canvas).
    fn fixed_mode(&mut self, canvas: bool) -> Fixed {
        let icb = self.env.icb;
        match self.em.fixed_space() {
            FixedSpace::Page if icb.is_finite() && !icb.is_empty() => Fixed::Pin,
            // Inside pinned fixed content, coordinates are the viewport's;
            // §2.8: the positioning area is the initial containing block.
            FixedSpace::Viewport => Fixed::At(Rect {
                origin: Point::ZERO,
                size: icb.size,
            }),
            // CSS Transforms 1 §2: for elements affected by a transform
            // (other than a background propagated to the canvas), "a value
            // of fixed for the background-attachment property is treated as
            // if it had a value of scroll".
            FixedSpace::Transformed if !canvas => Fixed::AsScroll,
            _ => {
                self.rep.report(
                    "background-attachment: fixed",
                    "inside a scroll container, sticky box, compositing group or transformed root: positioned against the initial containing block, scrolls with the page",
                );
                Fixed::At(icb)
            }
        }
    }

    /// §2.5: a `fixed` layer "is fixed with regard to the viewport", and
    /// §2.8: positioned against the initial containing block. The
    /// painting area's clip (page coordinates: it scrolls with the box)
    /// holds a pass-through fixed stacking context with the tiles in
    /// viewport coordinates, which the compositor does not move with the
    /// root scroll offset. Tiles are emitted wherever the painting area
    /// can be seen at some scroll position.
    fn paint_fixed_layer(
        &mut self,
        node: Option<NodeId>,
        layer: &BackgroundLayer,
        style: &ComputedStyle,
        area: Rect,
        radii: CornerRadii,
    ) {
        if area.is_empty() || !area.is_finite() || !self.layer_ready(layer) {
            return;
        }
        let view = Rect {
            origin: Point::ZERO,
            size: self.env.icb.size,
        };
        // The root scroll offsets reach from the canvas's top left (never
        // past the origin) to its bottom right less the viewport.
        let canvas = self.env.canvas_rect;
        let lo = Point::new(canvas.min_x().min(0.0), canvas.min_y().min(0.0));
        let hi = Point::new(
            (canvas.max_x() - view.width()).max(lo.x),
            (canvas.max_y() - view.height()).max(lo.y),
        );
        let swept = Rect::from_points(
            Point::new(area.min_x() - hi.x, area.min_y() - hi.y),
            Point::new(area.max_x() - lo.x, area.max_y() - lo.y),
        );
        let Some(reach) = swept.intersection(&view) else {
            return;
        };
        self.effect_ids += 1;
        let id = (0x6u64 << 60)
            | (node.map_or(0, |n| u64::from(n.to_u32())) << 24)
            | (self.effect_ids & 0xFF_FFFF);
        self.em.push_clip(area, radii);
        self.em.push_context(
            StackingContext {
                bounds: Rect::ZERO,
                transform: Transform2D::IDENTITY,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                filters: Vec::new(),
                id,
                fixed: true,
                isolate: false,
            },
            Some(view),
        );
        self.paint_layer(layer, style, reach, CornerRadii::ZERO, view);
        self.em.pop_context();
        self.em.pop_clip();
    }

    /// Whether a layer's image can be painted (a raster image that has not
    /// loaded counts as `none`, §2.2).
    fn layer_ready(&self, layer: &BackgroundLayer) -> bool {
        match &layer.image {
            Some(ImageValue::Url(url)) => self
                .env
                .resources
                .by_url
                .get(url)
                .is_some_and(|li| self.env.images.contains_key(&li.key)),
            Some(ImageValue::Gradient(_)) => true,
            None => false,
        }
    }

    /// The root background images over the whole canvas, positioned
    /// against the root element's box (§2.11.2).
    pub(crate) fn paint_canvas_images(&mut self, root: &BoxFragment, origin: Point) {
        let Some(style) = self.env.canvas_style else {
            return;
        };
        let g = BoxGeom::new(root, origin);
        let area = self.env.canvas_rect;
        for layer in style.background.layers.iter().rev() {
            if layer.image.is_none() {
                continue;
            }
            let positioning = match layer.attachment {
                BackgroundAttachment::Fixed => match self.fixed_mode(true) {
                    Fixed::Pin => {
                        self.paint_fixed_layer(root.node, layer, style, area, CornerRadii::ZERO);
                        continue;
                    }
                    Fixed::At(p) => p,
                    Fixed::AsScroll => g.area(layer.origin).0,
                },
                _ => g.area(layer.origin).0,
            };
            self.paint_layer(layer, style, area, CornerRadii::ZERO, positioning);
        }
    }

    /// One background image layer over the painting area `area` (rounded
    /// by `radii`), positioned within `positioning`.
    fn paint_layer(
        &mut self,
        layer: &BackgroundLayer,
        style: &ComputedStyle,
        area: Rect,
        radii: CornerRadii,
        positioning: Rect,
    ) {
        let Some(image) = &layer.image else {
            return;
        };
        if area.is_empty() || !area.is_finite() || !positioning.is_finite() {
            return;
        }
        let img = match image {
            ImageValue::Url(url) => {
                // Not (yet) loaded: the layer counts as `none` (§2.2).
                let Some(li) = self.env.resources.by_url.get(url) else {
                    return;
                };
                if !self.use_image(li.key) {
                    return;
                }
                LayerImage::Raster {
                    key: li.key,
                    w: li.width,
                    h: li.height,
                }
            }
            ImageValue::Gradient(g) => LayerImage::Gradient(g),
        };
        let intrinsic = match img {
            LayerImage::Raster { w, h, .. } if w > 0 && h > 0 => Some((w as f32, h as f32)),
            _ => None,
        };
        let tile = tile_size(
            &layer.size,
            positioning.size,
            intrinsic,
            layer.repeat_x,
            layer.repeat_y,
        );
        if !(tile.width > 0.0
            && tile.height > 0.0
            && tile.width.is_finite()
            && tile.height.is_finite())
        {
            return;
        }
        // §3.6: percentages refer to (area size - image size).
        let px = positioning.x()
            + finite_or(
                layer.position.x.resolve(positioning.width() - tile.width),
                0.0,
            );
        let py = positioning.y()
            + finite_or(
                layer.position.y.resolve(positioning.height() - tile.height),
                0.0,
            );
        // Tiny repeated raster tiles (1×1 pixels stretched over a page)
        // would need thousands of items: tile a pre-repeated image instead
        // (same pixels, same grid).
        let (img, tile) = match img {
            LayerImage::Raster { key, w, h } => {
                match self.repeated_tile(key, (w, h), tile, area, layer.repeat_x, layer.repeat_y) {
                    Some((k, nx, ny)) => (
                        LayerImage::Raster {
                            key: k,
                            w: w.saturating_mul(nx),
                            h: h.saturating_mul(ny),
                        },
                        Size::new(tile.width * nx as f32, tile.height * ny as f32),
                    ),
                    None => (img, tile),
                }
            }
            other => (other, tile),
        };
        let ax = axis(
            layer.repeat_x,
            area.min_x(),
            area.max_x(),
            positioning.x(),
            positioning.width(),
            px,
            tile.width,
        );
        let ay = axis(
            layer.repeat_y,
            area.min_y(),
            area.max_y(),
            positioning.y(),
            positioning.height(),
            py,
            tile.height,
        );
        let visible = self.em.visible();
        let usable = visible.is_finite() && !visible.is_empty();
        let margin = TILE_MARGIN.max(2.0 * visible.width().max(visible.height()));
        let limit = |win: Rect| -> (Axis, Axis) {
            (
                window(ax, tile.width, win.min_x(), win.max_x()),
                window(ay, tile.height, win.min_y(), win.max_y()),
            )
        };
        let wide = if usable {
            area.intersection(&visible.inflate(margin, margin))
        } else {
            Some(area)
        };
        let Some(wide) = wide else {
            return;
        };
        let (mut wx, mut wy) = limit(wide);
        if wx.count.saturating_mul(wy.count) > MAX_TILES && usable {
            // Retry with the visible region only.
            if let Some(narrow) = area.intersection(&visible) {
                (wx, wy) = limit(narrow);
            }
        }
        if wx.count == 0 || wy.count == 0 {
            return;
        }
        if wx.count.saturating_mul(wy.count) > MAX_TILES {
            self.rep.report(
                "background-repeat: too many tiles",
                "tiny repeated background tiles are capped; part of the area stays unpainted",
            );
            wx.count = wx.count.min(MAX_TILES);
            wy.count = wy.count.min((MAX_TILES / wx.count.max(1)).max(1));
        }
        let single = wx.count == 1 && wy.count == 1;
        let rendering = image_rendering(style.inherited.image_rendering);
        let current = style.color();
        match img {
            LayerImage::Raster { key, .. } => {
                for iy in 0..wy.count {
                    for ix in 0..wx.count {
                        let r = Rect::new(
                            wx.start + ix as f32 * wx.step,
                            wy.start + iy as f32 * wy.step,
                            tile.width,
                            tile.height,
                        );
                        if !r.intersects(&area) {
                            continue;
                        }
                        self.em.leaf(DisplayItem::Image {
                            rect: r,
                            clip: area,
                            radii,
                            image: key,
                            rendering,
                        });
                    }
                }
            }
            LayerImage::Gradient(gr) => {
                let first = Rect::new(wx.start, wy.start, tile.width, tile.height);
                let covers = single
                    && first.min_x() <= area.min_x()
                    && first.min_y() <= area.min_y()
                    && first.max_x() >= area.max_x()
                    && first.max_y() >= area.max_y();
                if covers {
                    self.gradient_tile(gr, first, area, radii, current);
                    return;
                }
                let clip = !radii.is_zero();
                if clip {
                    self.em.push_clip(area, radii);
                }
                for iy in 0..wy.count {
                    for ix in 0..wx.count {
                        let r = Rect::new(
                            wx.start + ix as f32 * wx.step,
                            wy.start + iy as f32 * wy.step,
                            tile.width,
                            tile.height,
                        );
                        if let Some(visible_part) = r.intersection(&area) {
                            self.gradient_tile(gr, r, visible_part, CornerRadii::ZERO, current);
                        }
                    }
                }
                if clip {
                    self.em.pop_clip();
                }
            }
        }
    }

    /// For a small raster tile repeated over a large area: an image of the
    /// tile repeated `nx` × `ny` times (added to the list's image table
    /// under a key derived from the source's), so the layer needs far
    /// fewer items. Only along axes that tile edge to edge (`repeat`,
    /// `round`); `None` when not worth it or not possible.
    fn repeated_tile(
        &mut self,
        key: ImageKey,
        (w, h): (u32, u32),
        tile: Size,
        area: Rect,
        rx: BackgroundRepeatKeyword,
        ry: BackgroundRepeatKeyword,
    ) -> Option<(ImageKey, u32, u32)> {
        /// Composed tiles aim at this many CSS px per axis...
        const TARGET: f32 = 64.0;
        /// ...within this many image pixels per axis.
        const MAX_PIXELS: u32 = 256;
        let edge_to_edge = |r: BackgroundRepeatKeyword| {
            matches!(
                r,
                BackgroundRepeatKeyword::Repeat | BackgroundRepeatKeyword::Round
            )
        };
        if w == 0 || h == 0 {
            return None;
        }
        let tiles = (area.width() / tile.width).max(1.0) * (area.height() / tile.height).max(1.0);
        if !(tiles.is_finite() && tiles > 256.0) {
            return None;
        }
        let factor = |repeat: BackgroundRepeatKeyword, size: f32, px: u32| -> u32 {
            if !edge_to_edge(repeat) || size >= TARGET {
                return 1;
            }
            let want = (TARGET / size).ceil();
            let want = if want.is_finite() { want as u32 } else { 1 };
            want.clamp(1, (MAX_PIXELS / px).max(1))
        };
        let nx = factor(rx, tile.width, w);
        let ny = factor(ry, tile.height, h);
        if nx.saturating_mul(ny) < 4 {
            return None;
        }
        if let Some(&k) = self.composed.get(&(key, nx, ny)) {
            return Some((k, nx, ny));
        }
        let src = Arc::clone(self.env.images.get(&key)?);
        if src.width != w || src.height != h {
            return None;
        }
        // FNV-1a over the source key and the factors.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key
            .0
            .to_le_bytes()
            .iter()
            .chain(&nx.to_le_bytes())
            .chain(&ny.to_le_bytes())
            .chain(b"repeated-tile")
        {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let derived = ImageKey(hash);
        if self.env.images.contains_key(&derived) {
            return None;
        }
        let (cw, ch) = (w.checked_mul(nx)?, h.checked_mul(ny)?);
        let row_bytes = usize::try_from(w).ok()?.checked_mul(4)?;
        let mut rgba = Vec::with_capacity(
            usize::try_from(cw)
                .ok()?
                .checked_mul(usize::try_from(ch).ok()?)?
                .checked_mul(4)?,
        );
        for _ in 0..ny {
            for row in src.rgba.chunks_exact(row_bytes) {
                for _ in 0..nx {
                    rgba.extend_from_slice(row);
                }
            }
        }
        let data = ImageData::new(cw, ch, rgba)?;
        self.images.insert(derived, Arc::new(data));
        self.composed.insert((key, nx, ny), derived);
        Some((derived, nx, ny))
    }

    pub(crate) fn gradient_tile(
        &mut self,
        g: &ferrite_css::values::Gradient,
        tile: Rect,
        rect: Rect,
        radii: CornerRadii,
        current: ferrite_gfx::Color,
    ) {
        let (paint, note) = paint_gradient(g, tile, rect, radii, current);
        if note == GradientNote::TooManyRepeats {
            self.rep.report(
                "repeating-conic-gradient: too many repetitions",
                "painted as its average color",
            );
        }
        match paint {
            GradientPaint::Item(item) => self.em.leaf(item),
            GradientPaint::Solid(c) => {
                if !c.is_transparent() {
                    self.em.leaf(fill(rect, radii, c));
                }
            }
            GradientPaint::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_css::values::LengthPercentage;

    const R: BackgroundRepeatKeyword = BackgroundRepeatKeyword::Repeat;

    #[test]
    fn size_keywords() {
        let area = Size::new(200.0, 100.0);
        let img = Some((50.0, 50.0));
        assert_eq!(
            tile_size(&BackgroundSize::Cover, area, img, R, R),
            Size::new(200.0, 200.0)
        );
        assert_eq!(
            tile_size(&BackgroundSize::Contain, area, img, R, R),
            Size::new(100.0, 100.0)
        );
        assert_eq!(
            tile_size(&BackgroundSize::Auto, area, img, R, R),
            Size::new(50.0, 50.0)
        );
        // Gradients have no intrinsic size: auto is the positioning area.
        assert_eq!(tile_size(&BackgroundSize::Auto, area, None, R, R), area);
        // One auto dimension keeps the ratio.
        let w = BackgroundSize::Explicit(Some(LengthPercentage::Px(20.0)), None);
        assert_eq!(
            tile_size(&w, area, Some((40.0, 10.0)), R, R),
            Size::new(20.0, 5.0)
        );
    }

    #[test]
    fn round_adjusts_tile() {
        let round = BackgroundRepeatKeyword::Round;
        // 100 / 30 = 3.33 → 3 tiles of 33.33; height auto keeps the ratio.
        let s = tile_size(
            &BackgroundSize::Auto,
            Size::new(100.0, 100.0),
            Some((30.0, 30.0)),
            round,
            BackgroundRepeatKeyword::NoRepeat,
        );
        assert!((s.width - 100.0 / 3.0).abs() < 1e-3 && (s.height - 100.0 / 3.0).abs() < 1e-3);
    }

    #[test]
    fn axis_repeat_and_space() {
        let a = axis(R, 0.0, 100.0, 0.0, 100.0, 10.0, 30.0);
        assert_eq!(a.start, -20.0);
        assert_eq!(a.count, 4);
        let s = axis(
            BackgroundRepeatKeyword::Space,
            0.0,
            100.0,
            0.0,
            100.0,
            0.0,
            30.0,
        );
        // 3 tiles fit; gap (100 - 90) / 2 = 5.
        assert_eq!(s.start, 0.0);
        assert_eq!(s.step, 35.0);
        assert_eq!(s.count, 3);
        let w = window(a, 30.0, 50.0, 60.0);
        assert_eq!((w.start, w.count), (40.0, 1));
    }
}
