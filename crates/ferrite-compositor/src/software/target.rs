//! Render targets: the root surface and offscreen group layers, each with
//! its own clip stack.
//!
//! A clip entry stores the shape it added (in the layer's pixel space) and the
//! cumulative clip bounds. Pixel-aligned rectangular clips never need a mask
//! when the drawing lies inside them (the rect fast path); every other clip
//! materializes a cumulative coverage [`Mask`] lazily, the first time
//! something is drawn across its edge. Masks are evicted under memory
//! pressure and rebuilt from the stored shapes on demand, so deep clip
//! nesting cannot allocate unbounded memory.

use tiny_skia::{FillRule, Mask, Path, Pixmap};

use super::geom::IRect;
use super::work;

/// A clip shape in layer pixel coordinates.
pub(crate) enum ClipShape {
    /// Pixel-aligned rectangle: coverage is exactly 0 or 255.
    Rect(IRect),
    /// Anything else (rounded, rotated, fractional, `clip-path` shapes):
    /// anti-aliased path filled with its fill rule. The rectangle is where
    /// the path's coverage is known to be full (the inside of a rounded
    /// rectangle that no corner or edge reaches), empty when unknown: the
    /// mask need not be touched there.
    Path(Path, FillRule, IRect),
    /// A coverage bitmap over `rect` (row-major, `rect.width()` bytes per
    /// row); everything outside `rect` is clipped (glyph shapes,
    /// `background-clip: text`).
    Coverage { rect: IRect, coverage: Vec<u8> },
    /// Clips everything (degenerate / non-finite clip geometry).
    Nothing,
}

pub(crate) struct ClipEntry {
    pub shape: ClipShape,
    /// Cumulative clip bounds before this shape (the layer's extent for the
    /// first one).
    pub outer: IRect,
    /// Cumulative clip bounds in layer pixels (already ∩ layer extent).
    pub bounds: IRect,
    /// The cumulative clip is exactly `bounds` (every shape so far is a
    /// pixel-aligned rect), so no mask is needed for drawing inside `bounds`.
    pub exact: bool,
    /// Layer pixels where the cumulative clip is known to cover fully (a
    /// coverage of 255 in its mask, if it has one): the intersection of the
    /// rectangles and the known-full interiors of the shapes so far; empty
    /// when a shape has no such interior.
    pub full: IRect,
    /// Lazily built cumulative coverage mask (layer-sized).
    pub mask: Option<Mask>,
}

/// One render target.
pub(crate) struct Layer {
    pub pixmap: Pixmap,
    /// Frame-device coordinates of this layer's pixel (0, 0).
    pub origin: (i32, i32),
    pub clips: Vec<ClipEntry>,
}

impl Layer {
    pub fn new(pixmap: Pixmap, origin: (i32, i32)) -> Self {
        Self {
            pixmap,
            origin,
            clips: Vec::new(),
        }
    }

    pub fn extent(&self) -> IRect {
        IRect::from_size(self.pixmap.width(), self.pixmap.height())
    }

    /// Current cumulative clip bounds in layer pixels.
    pub fn clip_bounds(&self) -> IRect {
        self.clips
            .last()
            .map_or_else(|| self.extent(), |c| c.bounds)
    }

    /// The layer pixels the current clip is known to cover fully.
    pub fn full_rect(&self) -> IRect {
        self.clips.last().map_or_else(|| self.extent(), |c| c.full)
    }

    /// Bytes held by materialized masks of this layer.
    pub fn mask_bytes(&self) -> usize {
        self.clips
            .iter()
            .filter_map(|c| c.mask.as_ref())
            .map(|m| m.data().len())
            .sum()
    }

    /// Bytes held by text-clip coverage bitmaps of this layer.
    pub fn coverage_bytes(&self) -> usize {
        self.clips
            .iter()
            .map(|c| match &c.shape {
                ClipShape::Coverage { coverage, .. } => coverage.len(),
                _ => 0,
            })
            .sum()
    }

    /// Push a clip shape (layer pixel space).
    pub fn push_clip(&mut self, shape: ClipShape) {
        let prev_bounds = self.clip_bounds();
        let prev_exact = self.clips.last().is_none_or(|c| c.exact);
        let prev_full = self.full_rect();
        let full = match &shape {
            ClipShape::Rect(r) => prev_full.intersect(r),
            ClipShape::Path(_, _, interior) => prev_full.intersect(interior),
            ClipShape::Coverage { .. } | ClipShape::Nothing => IRect::EMPTY,
        };
        let (bounds, exact) = match &shape {
            ClipShape::Rect(r) => (prev_bounds.intersect(r), prev_exact),
            ClipShape::Path(p, _, _) => {
                let b = IRect::from_ts_rect(&p.bounds()).unwrap_or(IRect::EMPTY);
                (prev_bounds.intersect(&b), false)
            }
            ClipShape::Coverage { rect, .. } => (prev_bounds.intersect(rect), false),
            ClipShape::Nothing => (IRect::EMPTY, true),
        };
        self.clips.push(ClipEntry {
            shape,
            outer: prev_bounds,
            bounds,
            exact,
            full,
            mask: None,
        });
    }

    /// Pop a clip; returns the bytes of the mask it released. Extra pops are
    /// ignored.
    pub fn pop_clip(&mut self) -> usize {
        self.clips
            .pop()
            .and_then(|c| c.mask)
            .map_or(0, |m| m.data().len())
    }

    /// Whether drawing into `draw` needs the top clip's mask. `None` when the
    /// drawing is entirely clipped out.
    pub fn needs_mask(&self, draw: &IRect) -> Option<bool> {
        let clip = self.clip_bounds();
        if draw.intersect(&clip).is_empty() {
            return None;
        }
        match self.clips.last() {
            None => Some(false),
            // Inside what the clip is known to cover fully (the interior
            // of a rounded rectangle, a rectangle), the mask holds 255
            // everywhere: drawing through it changes nothing, and nothing
            // needs to build it.
            Some(top) => Some(!((top.exact && clip.contains(draw)) || top.full.contains(draw))),
        }
    }

    /// Drop every materialized mask except the top one; returns freed bytes.
    pub fn evict_masks(&mut self, keep_top: bool) -> usize {
        let n = self.clips.len();
        let mut freed = 0;
        for (i, c) in self.clips.iter_mut().enumerate() {
            if keep_top && i + 1 == n {
                continue;
            }
            if let Some(m) = c.mask.take() {
                freed += m.data().len();
            }
        }
        freed
    }

    /// Materialize the top clip's cumulative mask if missing. Returns the
    /// bytes newly allocated, or `None` if no mask could be built.
    pub fn ensure_top_mask(&mut self) -> Option<usize> {
        let n = self.clips.len();
        let top = n.checked_sub(1)?;
        if self.clips.get(top)?.mask.is_some() {
            return Some(0);
        }
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        // Start from the nearest materialized ancestor (or full coverage).
        let start = self.clips[..top].iter().rposition(|c| c.mask.is_some());
        let mut mask = match start.and_then(|i| self.clips.get(i)?.mask.clone()) {
            Some(m) => m,
            None => {
                let mut m = Mask::new(w, h)?;
                m.data_mut().fill(255);
                m
            }
        };
        let from = start.map_or(0, |i| i + 1);
        for entry in self.clips.get(from..=top)? {
            apply_shape(&mut mask, &entry.shape, &entry.outer, &entry.bounds);
        }
        let bytes = mask.data().len();
        if let Some(t) = self.clips.get_mut(top) {
            t.mask = Some(mask);
        }
        Some(bytes)
    }

    /// The work, in [`work`] units, of materializing the top clip's mask:
    /// copying (or filling) the layer-sized mask once, and what the shapes
    /// not yet applied cost over their bounds.
    pub fn mask_cost(&self) -> u64 {
        let Some(top) = self.clips.len().checked_sub(1) else {
            return 0;
        };
        let from = self.clips[..top]
            .iter()
            .rposition(|c| c.mask.is_some())
            .map_or(0, |i| i + 1);
        let layer = self.extent().area();
        let mut units = layer.saturating_mul(work::MASK_COPY);
        for e in self.clips.get(from..=top).unwrap_or_default() {
            let pixels = match &e.shape {
                // The strips around the interior only.
                ClipShape::Path(path, _, interior) => {
                    let whole = IRect::from_ts_rect(&path.bounds())
                        .map_or(e.bounds, |b| b.intersect(&self.extent()));
                    whole
                        .area()
                        .saturating_sub(interior.intersect(&whole).area())
                }
                // Applied pixel by pixel over the whole mask.
                ClipShape::Coverage { .. } => layer,
                ClipShape::Rect(_) | ClipShape::Nothing => 0,
            };
            units = units.saturating_add(pixels.saturating_mul(work::MASK_SHAPE));
        }
        units
    }

    /// Replace the shapes the top clip's mask would still have to apply by
    /// the rectangles that bound them (the budget ran out): the mask is then
    /// a copy of its parent's with the outside zeroed, or not needed at all.
    pub fn degrade_unmasked_clips(&mut self) {
        let Some(top) = self.clips.len().checked_sub(1) else {
            return;
        };
        let from = self.clips[..top]
            .iter()
            .rposition(|c| c.mask.is_some())
            .map_or(0, |i| i + 1);
        let exact = from
            .checked_sub(1)
            .and_then(|i| self.clips.get(i))
            .is_none_or(|c| c.exact);
        for e in self.clips.iter_mut().skip(from) {
            if !matches!(e.shape, ClipShape::Nothing) {
                e.shape = ClipShape::Rect(e.bounds);
                e.exact = exact;
            }
        }
    }

    /// The top clip's mask (if materialized).
    pub fn top_mask(&self) -> Option<&Mask> {
        self.clips.last().and_then(|c| c.mask.as_ref())
    }
}

/// Intersect `mask` with a clip shape. `outer` is the cumulative clip
/// bounds before the shape and `bounds` after it: the mask is zero outside
/// `outer` already, and the shape leaves nothing outside `bounds`.
fn apply_shape(mask: &mut Mask, shape: &ClipShape, outer: &IRect, bounds: &IRect) {
    let w = mask.width() as usize;
    let h = mask.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    match shape {
        ClipShape::Nothing => mask.clear(),
        ClipShape::Rect(r) => {
            let r = r.intersect(&IRect::from_size(w as u32, h as u32));
            let data = mask.data_mut();
            if r.is_empty() {
                data.fill(0);
                return;
            }
            let (x0, y0, x1, y1) = (r.x0 as usize, r.y0 as usize, r.x1 as usize, r.y1 as usize);
            for (y, row) in data.chunks_exact_mut(w).enumerate() {
                if y < y0 || y >= y1 {
                    row.fill(0);
                } else {
                    if let Some(s) = row.get_mut(..x0) {
                        s.fill(0);
                    }
                    if let Some(s) = row.get_mut(x1..) {
                        s.fill(0);
                    }
                }
            }
        }
        ClipShape::Path(path, rule, interior) => {
            let extent = IRect::from_size(w as u32, h as u32);
            let bounds = bounds.intersect(&extent);
            // Nothing of the outer clip survives outside the path's bounds.
            zero_ring(mask, &outer.intersect(&extent), &bounds);
            if bounds.is_empty() {
                return;
            }
            // Coverage is only computed where it can be below full: over
            // the path's bounds, or the four strips around `interior`. The
            // area rasterized is cut from the path's own bounds (never from
            // the outer clip), because a rasterizer's anti-aliasing of a
            // curve depends on where it clips it: the coverage is then what
            // `Mask::intersect_path` gives, bit for bit.
            let Some(whole) = IRect::from_ts_rect(&path.bounds()).map(|b| b.intersect(&extent))
            else {
                return;
            };
            let inner = interior.intersect(&whole);
            if inner.is_empty() {
                multiply_path(mask, path, *rule, &whole, &bounds);
                return;
            }
            let strips = [
                IRect::new(whole.x0, whole.y0, whole.x1, inner.y0),
                IRect::new(whole.x0, inner.y1, whole.x1, whole.y1),
                IRect::new(whole.x0, inner.y0, inner.x0, inner.y1),
                IRect::new(inner.x1, inner.y0, whole.x1, inner.y1),
            ];
            for strip in strips {
                if !strip.is_empty() && !strip.intersect(&bounds).is_empty() {
                    multiply_path(mask, path, *rule, &strip, &bounds);
                }
            }
        }
        ClipShape::Coverage { rect, coverage } => {
            let cw = rect.width() as usize;
            let data = mask.data_mut();
            for (y, row) in data.chunks_exact_mut(w).enumerate() {
                let cy = y as i64 - i64::from(rect.y0);
                let line = usize::try_from(cy)
                    .ok()
                    .filter(|&cy| cy < rect.height() as usize)
                    .and_then(|cy| coverage.get(cy * cw..(cy + 1) * cw));
                let Some(line) = line else {
                    row.fill(0);
                    continue;
                };
                for (x, m) in row.iter_mut().enumerate() {
                    let cx = x as i64 - i64::from(rect.x0);
                    let c = usize::try_from(cx)
                        .ok()
                        .and_then(|cx| line.get(cx))
                        .copied()
                        .unwrap_or(0);
                    *m = mul255(u32::from(*m), u32::from(c)) as u8;
                }
            }
        }
    }
}

/// Set `outer \ inner` (`inner` inside `outer`) to zero.
fn zero_ring(mask: &mut Mask, outer: &IRect, inner: &IRect) {
    let w = mask.width() as usize;
    if outer.is_empty() {
        return;
    }
    let data = mask.data_mut();
    let rows = outer.y0.max(0) as usize..(outer.y1.max(0) as usize).min(data.len() / w.max(1));
    for y in rows {
        let Some(row) = data.get_mut(y * w..(y + 1) * w) else {
            continue;
        };
        let (ox0, ox1) = (outer.x0.max(0) as usize, (outer.x1.max(0) as usize).min(w));
        if inner.is_empty() || (y as i32) < inner.y0 || (y as i32) >= inner.y1 {
            if let Some(s) = row.get_mut(ox0..ox1) {
                s.fill(0);
            }
        } else {
            let (ix0, ix1) = (inner.x0.max(0) as usize, (inner.x1.max(0) as usize).min(w));
            if let Some(s) = row.get_mut(ox0..ix0.max(ox0)) {
                s.fill(0);
            }
            if let Some(s) = row.get_mut(ix1.max(ox0)..ox1) {
                s.fill(0);
            }
        }
    }
}

/// Multiply the mask inside `apply` by the coverage of `path`, which is
/// rasterized over `area` (inside the mask) only: what
/// `Mask::intersect_path` does, so that its cost follows `area` and not the
/// mask.
fn multiply_path(mask: &mut Mask, path: &Path, rule: FillRule, area: &IRect, apply: &IRect) {
    let (aw, ah) = (area.width(), area.height());
    let Some(mut cover) = Mask::new(aw, ah) else {
        zero_rect(mask, &area.intersect(apply));
        return;
    };
    cover.fill_path(
        path,
        rule,
        true,
        tiny_skia::Transform::from_translate(-(area.x0 as f32), -(area.y0 as f32)),
    );
    let w = mask.width() as usize;
    let data = mask.data_mut();
    let cdata = cover.data();
    let part = area.intersect(apply);
    if part.is_empty() {
        return;
    }
    let (skip, len) = ((part.x0 - area.x0) as usize, part.width() as usize);
    for (cy, crow) in cdata.chunks_exact(aw as usize).enumerate() {
        let y = area.y0 + cy as i32;
        if y < part.y0 || y >= part.y1 {
            continue;
        }
        let start = y as usize * w + part.x0 as usize;
        let (Some(row), Some(crow)) =
            (data.get_mut(start..start + len), crow.get(skip..skip + len))
        else {
            continue;
        };
        for (m, &c) in row.iter_mut().zip(crow) {
            *m = mul255(u32::from(*m), u32::from(c)) as u8;
        }
    }
}

fn zero_rect(mask: &mut Mask, area: &IRect) {
    let w = mask.width() as usize;
    let data = mask.data_mut();
    for y in area.y0.max(0)..area.y1 {
        let start = y as usize * w + area.x0.max(0) as usize;
        let end = y as usize * w + (area.x1.max(0) as usize).min(w);
        if let Some(s) = data.get_mut(start..end) {
            s.fill(0);
        }
    }
}

/// Pixel rect covered by a `w × h` source placed at `origin`.
fn source_rect(origin: (i32, i32), w: usize, h: usize) -> IRect {
    let w = i32::try_from(w).unwrap_or(i32::MAX);
    let h = i32::try_from(h).unwrap_or(i32::MAX);
    IRect::new(
        origin.0,
        origin.1,
        origin.0.saturating_add(w),
        origin.1.saturating_add(h),
    )
}

/// `round(a·b / 255)` exactly, for 8-bit values.
#[inline]
pub(crate) fn mul255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Source-over blend a coverage bitmap tinted with a premultiplied color into
/// `dst` (premultiplied RGBA8). `cov` is `cov_w`-wide with its pixel (0,0) at
/// `cov_origin` in `dst` pixel space; only pixels inside `area` (already
/// clipped to `dst`) are touched. `mask`, when given, is `dst`-sized.
pub(crate) fn blend_coverage(
    dst: &mut Pixmap,
    area: &IRect,
    cov: &[u8],
    cov_w: usize,
    cov_origin: (i32, i32),
    color: [u8; 4],
    mask: Option<&Mask>,
) {
    let dw = dst.width() as usize;
    if cov_w == 0 {
        return;
    }
    let area = area
        .intersect(&IRect::from_size(dst.width(), dst.height()))
        .intersect(&source_rect(cov_origin, cov_w, cov.len() / cov_w));
    if area.is_empty() {
        return;
    }
    let mdata = mask.map(|m| m.data());
    let data = dst.data_mut();
    for y in area.y0..area.y1 {
        let cy = (y - cov_origin.1) as usize;
        let row_start = (y as usize * dw + area.x0 as usize) * 4;
        let row_end = (y as usize * dw + area.x1 as usize) * 4;
        let Some(row) = data.get_mut(row_start..row_end) else {
            continue;
        };
        let cx0 = (area.x0 - cov_origin.0) as usize;
        let Some(cov_row) = cov.get(cy * cov_w + cx0..cy * cov_w + cx0 + area.width() as usize)
        else {
            continue;
        };
        let mrow = mdata.and_then(|m| {
            let s = y as usize * dw + area.x0 as usize;
            m.get(s..s + area.width() as usize)
        });
        for (i, (px, &c)) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(cov_row)
            .enumerate()
        {
            let mut c = u32::from(c);
            if let Some(mr) = mrow {
                c = mul255(c, u32::from(mr.get(i).copied().unwrap_or(0)));
            }
            if c == 0 {
                continue;
            }
            let sa = mul255(u32::from(color[3]), c);
            if sa == 0 {
                continue;
            }
            let inv = 255 - sa;
            for ch in 0..4 {
                let s = mul255(u32::from(color[ch]), c);
                let d = u32::from(px[ch]);
                px[ch] = (s + mul255(d, inv)).min(255) as u8;
            }
        }
    }
}

/// Source-over blend premultiplied RGBA `src` (`src_w`-wide, pixel (0,0) at
/// `src_origin` in `dst` space) into `dst` within `area`, scaled by `opacity`
/// (0..=255) and the optional `dst`-sized mask.
pub(crate) fn blend_rgba(
    dst: &mut Pixmap,
    area: &IRect,
    src: &[u8],
    src_w: usize,
    src_origin: (i32, i32),
    opacity: u32,
    mask: Option<&Mask>,
) {
    let dw = dst.width() as usize;
    if src_w == 0 || opacity == 0 {
        return;
    }
    let area = area
        .intersect(&IRect::from_size(dst.width(), dst.height()))
        .intersect(&source_rect(src_origin, src_w, src.len() / 4 / src_w));
    if area.is_empty() {
        return;
    }
    let mdata = mask.map(|m| m.data());
    let data = dst.data_mut();
    for y in area.y0..area.y1 {
        let sy = (y - src_origin.1) as usize;
        let row_start = (y as usize * dw + area.x0 as usize) * 4;
        let row_end = (y as usize * dw + area.x1 as usize) * 4;
        let Some(row) = data.get_mut(row_start..row_end) else {
            continue;
        };
        let sx0 = (area.x0 - src_origin.0) as usize;
        let s_start = (sy * src_w + sx0) * 4;
        let Some(src_row) = src.get(s_start..s_start + area.width() as usize * 4) else {
            continue;
        };
        let mrow = mdata.and_then(|m| {
            let s = y as usize * dw + area.x0 as usize;
            m.get(s..s + area.width() as usize)
        });
        for (i, (px, sp)) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_row.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let mut k = opacity;
            if let Some(mr) = mrow {
                k = mul255(k, u32::from(mr.get(i).copied().unwrap_or(0)));
            }
            // Nothing to add (a transparent source), or the source alone
            // (opaque, fully applied): the arithmetic below, short.
            if k == 0 || *sp == [0; 4] {
                continue;
            }
            if k == 255 && sp[3] == 255 {
                *px = *sp;
                continue;
            }
            let sa = mul255(u32::from(sp[3]), k);
            let inv = 255 - sa;
            for ch in 0..4 {
                let s = mul255(u32::from(sp[ch]), k);
                let d = u32::from(px[ch]);
                px[ch] = (s + mul255(d, inv)).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul255_is_exact_rounding() {
        for a in 0..=255u32 {
            for b in [0u32, 1, 127, 128, 254, 255] {
                let exact = ((a * b) as f32 / 255.0).round() as u32;
                assert_eq!(mul255(a, b), exact, "{a} {b}");
            }
        }
    }

    /// The mask a path clip leaves, computed the way `Mask::intersect_path`
    /// does on the whole layer (the reference the bounded version replaced).
    fn reference(mask: &Mask, path: &Path, rule: FillRule) -> Mask {
        let mut m = mask.clone();
        m.intersect_path(path, rule, true, tiny_skia::Transform::identity());
        m
    }

    fn rrect_path_px(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
        let mut pb = tiny_skia::PathBuilder::new();
        let k = 0.552_284_8 * r;
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.close();
        pb.finish().unwrap()
    }

    /// Applying a path clip over its bounds only (and the strips around its
    /// interior) is bit-identical to intersecting the whole mask.
    #[test]
    fn bounded_path_clips_match_the_full_intersection() {
        let (w, h) = (97u32, 83u32);
        let extent = IRect::from_size(w, h);
        for (x, y, pw, ph, r) in [
            (5.3, 7.7, 60.2, 50.9, 12.4),
            (0.0, 0.0, 97.0, 83.0, 20.0),
            (-10.5, 3.25, 140.0, 40.5, 30.0),
            (20.0, 20.0, 30.0, 30.0, 15.0),
            (11.1, 9.9, 70.0, 66.0, 3.0),
        ] {
            let path = rrect_path_px(x, y, pw, ph, r);
            let b = IRect::from_ts_rect(&path.bounds())
                .unwrap()
                .intersect(&extent);
            // The interior as `rounded_interior` computes it.
            let interior = IRect::new(
                (x + r + 2.0).ceil() as i32,
                (y + r + 2.0).ceil() as i32,
                (x + pw - r - 2.0).floor() as i32,
                (y + ph - r - 2.0).floor() as i32,
            );
            for interior in [IRect::EMPTY, interior] {
                let mut base = Mask::new(w, h).unwrap();
                base.data_mut().fill(255);
                // A parent clip with a ragged mask, to see products.
                let parent = rrect_path_px(2.0, 2.0, 90.0, 70.0, 9.0);
                base.intersect_path(
                    &parent,
                    FillRule::Winding,
                    true,
                    tiny_skia::Transform::identity(),
                );
                let outer = IRect::from_ts_rect(&parent.bounds())
                    .unwrap()
                    .intersect(&extent);
                let mut want = reference(&base, &path, FillRule::Winding);
                let mut got = base.clone();
                apply_shape(
                    &mut got,
                    &ClipShape::Path(path.clone(), FillRule::Winding, interior),
                    &outer,
                    &outer.intersect(&b),
                );
                let diff: Vec<(usize, usize, u8, u8)> = want
                    .data()
                    .iter()
                    .zip(got.data())
                    .enumerate()
                    .filter(|(_, (a, b))| a != b)
                    .map(|(i, (a, b))| (i % w as usize, i / w as usize, *a, *b))
                    .take(10)
                    .collect();
                assert!(
                    diff.is_empty(),
                    "{x} {y} {pw} {ph} {r} {interior:?}: {diff:?}"
                );
                let _ = &mut want;
            }
        }
    }

    #[test]
    fn clip_bounds_and_masks() {
        let mut layer = Layer::new(Pixmap::new(20, 20).unwrap(), (0, 0));
        layer.push_clip(ClipShape::Rect(IRect::new(2, 2, 10, 10)));
        assert_eq!(layer.clip_bounds(), IRect::new(2, 2, 10, 10));
        assert_eq!(layer.needs_mask(&IRect::new(3, 3, 5, 5)), Some(false));
        assert_eq!(layer.needs_mask(&IRect::new(0, 0, 5, 5)), Some(true));
        assert_eq!(layer.needs_mask(&IRect::new(12, 12, 15, 15)), None);
        assert!(layer.ensure_top_mask().is_some());
        let m = layer.top_mask().unwrap();
        assert_eq!(m.data()[2 * 20 + 2], 255);
        assert_eq!(m.data()[20 + 1], 0);
        assert!(layer.pop_clip() > 0);
        assert_eq!(layer.pop_clip(), 0, "extra pops are harmless");
    }
}
