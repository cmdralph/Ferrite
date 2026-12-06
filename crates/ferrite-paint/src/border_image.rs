//! Border images (CSS Backgrounds 3 §4): the image is sliced into nine
//! regions (`border-image-slice`), drawn into the border image area (the
//! border box grown by `border-image-outset`) with the region widths of
//! `border-image-width`, edges and middle scaled or tiled by
//! `border-image-repeat`. Each piece is emitted as an `Image` item whose
//! destination maps the slice onto the piece and whose clip is the piece,
//! or for gradients as gradient items over the scaled virtual image.
//!
//! When the source is `none` or not (yet) loaded, the border styles paint
//! instead (§4.1). Border images are not clipped by `border-radius`.

use ferrite_css::values::{
    BorderImageOutset, BorderImageRepeat, BorderImageWidth, Gradient, ImageValue,
    NumberOrPercentage,
};
use ferrite_gfx::{CornerRadii, Point, Rect, Size};
use ferrite_layout::fragment::BoxFragment;

use crate::background::image_rendering;
use crate::border::BoxGeom;
use crate::display_list::{DisplayItem, ImageKey};
use crate::paint::Painter;
use crate::util::finite_or;

/// Most tiles one border-image edge or middle may emit.
const MAX_TILES: usize = 2048;

enum Source<'g> {
    Raster { key: ImageKey },
    Gradient(&'g Gradient),
}

/// Tiles along one axis of an edge or the middle (§4.5).
fn tiles(repeat: BorderImageRepeat, start: f32, len: f32, tile: f32) -> Vec<(f32, f32)> {
    if !(len > 0.0 && len.is_finite()) {
        return Vec::new();
    }
    if !(tile > 0.0 && tile.is_finite()) || repeat == BorderImageRepeat::Stretch {
        return vec![(start, len)];
    }
    match repeat {
        BorderImageRepeat::Stretch => vec![(start, len)],
        BorderImageRepeat::Repeat => {
            // Centered: "The image is tiled (repeated) to fill the area",
            // with a tile centered in the area (§4.5).
            let center = start + len / 2.0;
            let first =
                center - tile / 2.0 - ((len / 2.0 - tile / 2.0) / tile).ceil().max(0.0) * tile;
            let mut out = Vec::new();
            let mut x = first;
            while x < start + len && out.len() < MAX_TILES {
                out.push((x, tile));
                x += tile;
            }
            out
        }
        BorderImageRepeat::Round => {
            let n = (len / tile).round().max(1.0);
            let w = len / n;
            (0..(n as usize).min(MAX_TILES))
                .map(|k| (start + k as f32 * w, w))
                .collect()
        }
        BorderImageRepeat::Space => {
            // Whole tiles only; the rest is distributed around them. With
            // no room for one tile, nothing is drawn.
            let n = (len / tile).floor();
            if n < 1.0 {
                return Vec::new();
            }
            let gap = (len - n * tile) / (n + 1.0);
            (0..(n as usize).min(MAX_TILES))
                .map(|k| (start + gap + k as f32 * (tile + gap), tile))
                .collect()
        }
    }
}

impl Painter<'_, '_> {
    /// Paint the border image of a box. Returns `false` when there is
    /// none (or it cannot be displayed): the border styles paint instead.
    pub(crate) fn paint_border_image(&mut self, b: &BoxFragment, g: &BoxGeom) -> bool {
        let style = &*b.style;
        let bi = &style.border.border_image;
        let Some(source) = &bi.source else {
            return false;
        };
        // Border images do not apply to internal table elements in the
        // collapsing border model (§4).
        if style.inherited.border_collapse == ferrite_css::values::BorderCollapse::Collapse
            && matches!(style.display(), ferrite_css::values::Display::Internal(_))
        {
            return false;
        }
        let (src, natural) = match source {
            ImageValue::Url(u) => {
                let Some(li) = self.env.resources.by_url.get(u) else {
                    return false;
                };
                if li.width == 0 || li.height == 0 || !self.use_image(li.key) {
                    return false;
                }
                (
                    Source::Raster { key: li.key },
                    Size::new(li.width as f32, li.height as f32),
                )
            }
            ImageValue::Gradient(gr) => (Source::Gradient(gr), Size::ZERO),
        };
        // Widths are the computed border widths (layout's used widths are
        // the same except for split inline pieces).
        let bw = |k: usize| {
            style
                .border
                .sides
                .get(k)
                .map_or(0.0, |s| finite_or(s.width, 0.0).max(0.0))
        };
        let border = [bw(0), bw(1), bw(2), bw(3)];
        // §4.6: the border image area is the border box grown by the outset.
        let out = |k: usize| -> f32 {
            let v = match bi.outset.get(k) {
                Some(BorderImageOutset::Number(n)) => n * border[k],
                Some(BorderImageOutset::Px(p)) => *p,
                None => 0.0,
            };
            finite_or(v, 0.0).clamp(0.0, 1.0e5)
        };
        let bb = g.border_box;
        let area = Rect::new(
            bb.x() - out(3),
            bb.y() - out(0),
            bb.width() + out(1) + out(3),
            bb.height() + out(0) + out(2),
        );
        if area.is_empty() || !area.is_finite() {
            return true;
        }
        // Gradients have no natural size: the image is the area's size.
        let img = if natural.width > 0.0 && natural.height > 0.0 {
            natural
        } else {
            area.size
        };
        // §4.3 slices, in image coordinates, clamped to the image.
        let slice = |k: usize| -> f32 {
            let along = if k.is_multiple_of(2) {
                img.height
            } else {
                img.width
            };
            let v = match bi.slice.get(k) {
                Some(NumberOrPercentage::Number(n)) => *n,
                Some(NumberOrPercentage::Percent(p)) => p / 100.0 * along,
                None => 0.0,
            };
            finite_or(v, 0.0).clamp(0.0, along)
        };
        let s = [slice(0), slice(1), slice(2), slice(3)];
        // §4.4 widths of the regions, then the proportional reduction.
        let width = |k: usize| -> f32 {
            let along = if k.is_multiple_of(2) {
                area.height()
            } else {
                area.width()
            };
            let v = match bi.width.get(k) {
                Some(BorderImageWidth::Number(n)) => n * border[k],
                Some(BorderImageWidth::Length(l)) => l.resolve(along),
                // `auto`: the natural size of the slice (or the border width
                // for images without one).
                Some(BorderImageWidth::Auto) | None => {
                    if natural.width > 0.0 {
                        s[k]
                    } else {
                        border[k]
                    }
                }
            };
            finite_or(v, 0.0).max(0.0)
        };
        let mut w = [width(0), width(1), width(2), width(3)];
        let fv = if w[0] + w[2] > 0.0 {
            area.height() / (w[0] + w[2])
        } else {
            f32::INFINITY
        };
        let fh = if w[1] + w[3] > 0.0 {
            area.width() / (w[1] + w[3])
        } else {
            f32::INFINITY
        };
        let f = fv.min(fh);
        if f < 1.0 {
            for v in &mut w {
                *v *= f;
            }
        }
        let (top, right, bottom, left) = (w[0], w[1], w[2], w[3]);
        let (x0, y0) = (area.x(), area.y());
        let (x1, y1) = (area.max_x() - right, area.max_y() - bottom);
        let (x2, y2) = (area.max_x(), area.max_y());
        // Image regions (x, y, w, h) in image coordinates; the middle and
        // edges are empty when opposite slices meet (§4.3).
        let mid_w = (img.width - s[1] - s[3]).max(0.0);
        let mid_h = (img.height - s[0] - s[2]).max(0.0);
        let rendering = image_rendering(style.inherited.image_rendering);
        let current = style.color();
        let mut draw = |p: &mut Self, sx: f32, sy: f32, sw: f32, sh: f32, dest: Rect| {
            if sw <= 0.0 || sh <= 0.0 || dest.is_empty() || !dest.is_finite() {
                return;
            }
            // The whole image placed so that the slice lands on `dest`.
            let kx = dest.width() / sw;
            let ky = dest.height() / sh;
            let full = Rect::new(
                dest.x() - sx * kx,
                dest.y() - sy * ky,
                img.width * kx,
                img.height * ky,
            );
            if !full.is_finite() {
                return;
            }
            match &src {
                Source::Raster { key } => p.em.leaf(DisplayItem::Image {
                    rect: full,
                    clip: dest,
                    radii: CornerRadii::ZERO,
                    image: *key,
                    rendering,
                }),
                Source::Gradient(gr) => p.gradient_tile(gr, full, dest, CornerRadii::ZERO, current),
            }
        };
        // Corners: scaled to fit.
        draw(
            self,
            0.0,
            0.0,
            s[3],
            s[0],
            Rect::from_points(Point::new(x0, y0), Point::new(x0 + left, y0 + top)),
        );
        draw(
            self,
            img.width - s[1],
            0.0,
            s[1],
            s[0],
            Rect::from_points(Point::new(x1, y0), Point::new(x2, y0 + top)),
        );
        draw(
            self,
            img.width - s[1],
            img.height - s[2],
            s[1],
            s[2],
            Rect::from_points(Point::new(x1, y1), Point::new(x2, y2)),
        );
        draw(
            self,
            0.0,
            img.height - s[2],
            s[3],
            s[2],
            Rect::from_points(Point::new(x0, y1), Point::new(x0 + left, y2)),
        );
        let (rh, rv) = bi.repeat;
        let inner_w = (x1 - (x0 + left)).max(0.0);
        let inner_h = (y1 - (y0 + top)).max(0.0);
        // Edges: scaled to the edge's thickness, then tiled along it.
        let scale = |thick: f32, slice_thick: f32| {
            if slice_thick > 0.0 {
                thick / slice_thick
            } else {
                0.0
            }
        };
        let k_top = scale(top, s[0]);
        let k_bottom = scale(bottom, s[2]);
        let k_left = scale(left, s[3]);
        let k_right = scale(right, s[1]);
        if mid_w > 0.0 {
            for (x, tw) in tiles(rh, x0 + left, inner_w, mid_w * k_top) {
                let dest = Rect::new(x, y0, tw, top);
                self.draw_clipped(
                    &mut draw,
                    (s[3], 0.0, mid_w, s[0]),
                    dest,
                    x0 + left,
                    inner_w,
                    true,
                );
            }
            for (x, tw) in tiles(rh, x0 + left, inner_w, mid_w * k_bottom) {
                let dest = Rect::new(x, y1, tw, bottom);
                self.draw_clipped(
                    &mut draw,
                    (s[3], img.height - s[2], mid_w, s[2]),
                    dest,
                    x0 + left,
                    inner_w,
                    true,
                );
            }
        }
        if mid_h > 0.0 {
            for (y, th) in tiles(rv, y0 + top, inner_h, mid_h * k_left) {
                let dest = Rect::new(x0, y, left, th);
                self.draw_clipped(
                    &mut draw,
                    (0.0, s[0], s[3], mid_h),
                    dest,
                    y0 + top,
                    inner_h,
                    false,
                );
            }
            for (y, th) in tiles(rv, y0 + top, inner_h, mid_h * k_right) {
                let dest = Rect::new(x1, y, right, th);
                self.draw_clipped(
                    &mut draw,
                    (img.width - s[1], s[0], s[1], mid_h),
                    dest,
                    y0 + top,
                    inner_h,
                    false,
                );
            }
        }
        // Middle (`fill`): scaled like the top (or bottom) edge across and
        // the left (or right) edge down (§4.3).
        if bi.fill && mid_w > 0.0 && mid_h > 0.0 && inner_w > 0.0 && inner_h > 0.0 {
            let kx = [k_top, k_bottom]
                .into_iter()
                .find(|k| *k > 0.0 && k.is_finite());
            let ky = [k_left, k_right]
                .into_iter()
                .find(|k| *k > 0.0 && k.is_finite());
            let tw = kx.map_or(inner_w, |k| mid_w * k);
            let th = ky.map_or(inner_h, |k| mid_h * k);
            let cols = tiles(rh, x0 + left, inner_w, tw);
            let rows = tiles(rv, y0 + top, inner_h, th);
            if cols.len().saturating_mul(rows.len()) <= MAX_TILES {
                let inner = Rect::new(x0 + left, y0 + top, inner_w, inner_h);
                for &(y, h) in &rows {
                    for &(x, cw) in &cols {
                        let dest = Rect::new(x, y, cw, h);
                        // Partial tiles are cut at the middle area's edges.
                        if let Some(vis) = dest.intersection(&inner) {
                            self.draw_part(&mut draw, (s[3], s[0], mid_w, mid_h), dest, vis);
                        }
                    }
                }
            } else {
                self.rep.report(
                    "border-image: too many tiles",
                    "the middle part is not drawn",
                );
            }
        }
        true
    }

    /// Draw one edge tile, cut where it crosses the edge's ends (`repeat`
    /// tiles overhang them).
    #[allow(clippy::too_many_arguments)]
    fn draw_clipped(
        &mut self,
        draw: &mut impl FnMut(&mut Self, f32, f32, f32, f32, Rect),
        slice: (f32, f32, f32, f32),
        dest: Rect,
        start: f32,
        len: f32,
        horizontal: bool,
    ) {
        let lim = if horizontal {
            Rect::new(start, dest.y(), len, dest.height())
        } else {
            Rect::new(dest.x(), start, dest.width(), len)
        };
        if let Some(vis) = dest.intersection(&lim) {
            self.draw_part(draw, slice, dest, vis);
        }
    }

    /// Draw the part `vis` of a tile whose whole destination is `dest`.
    fn draw_part(
        &mut self,
        draw: &mut impl FnMut(&mut Self, f32, f32, f32, f32, Rect),
        (sx, sy, sw, sh): (f32, f32, f32, f32),
        dest: Rect,
        vis: Rect,
    ) {
        if dest.width() <= 0.0 || dest.height() <= 0.0 {
            return;
        }
        // The visible part's slice, proportionally.
        let fx = sw / dest.width();
        let fy = sh / dest.height();
        let vsx = sx + (vis.x() - dest.x()) * fx;
        let vsy = sy + (vis.y() - dest.y()) * fy;
        draw(self, vsx, vsy, vis.width() * fx, vis.height() * fy, vis);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_modes() {
        let r = BorderImageRepeat::Repeat;
        // 100 long, tiles of 30 centered: 50 ± 15, then outward.
        let t = tiles(r, 0.0, 100.0, 30.0);
        assert!(t.iter().any(|&(x, _)| (x - 35.0).abs() < 1e-4), "{t:?}");
        assert!(t.first().is_some_and(|&(x, _)| x <= 0.0));
        assert!(t.last().is_some_and(|&(x, w)| x + w >= 100.0));
        let round = tiles(BorderImageRepeat::Round, 0.0, 100.0, 30.0);
        assert_eq!(round.len(), 3);
        assert!((round[1].0 - 100.0 / 3.0).abs() < 1e-4);
        let space = tiles(BorderImageRepeat::Space, 0.0, 100.0, 30.0);
        assert_eq!(space, vec![(2.5, 30.0), (35.0, 30.0), (67.5, 30.0)]);
        assert!(tiles(BorderImageRepeat::Space, 0.0, 20.0, 30.0).is_empty());
        assert_eq!(
            tiles(BorderImageRepeat::Stretch, 5.0, 10.0, 3.0),
            vec![(5.0, 10.0)]
        );
        assert!(tiles(r, 0.0, f32::NAN, 3.0).is_empty());
    }
}
