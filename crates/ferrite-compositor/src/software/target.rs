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

/// A clip shape in layer pixel coordinates.
pub(crate) enum ClipShape {
    /// Pixel-aligned rectangle: coverage is exactly 0 or 255.
    Rect(IRect),
    /// Anything else (rounded, rotated, fractional, `clip-path` shapes):
    /// anti-aliased path filled with its fill rule.
    Path(Path, FillRule),
    /// A coverage bitmap over `rect` (row-major, `rect.width()` bytes per
    /// row); everything outside `rect` is clipped (glyph shapes,
    /// `background-clip: text`).
    Coverage { rect: IRect, coverage: Vec<u8> },
    /// Clips everything (degenerate / non-finite clip geometry).
    Nothing,
}

pub(crate) struct ClipEntry {
    pub shape: ClipShape,
    /// Cumulative clip bounds in layer pixels (already ∩ layer extent).
    pub bounds: IRect,
    /// The cumulative clip is exactly `bounds` (every shape so far is a
    /// pixel-aligned rect), so no mask is needed for drawing inside `bounds`.
    pub exact: bool,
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
        let (bounds, exact) = match &shape {
            ClipShape::Rect(r) => (prev_bounds.intersect(r), prev_exact),
            ClipShape::Path(p, _) => {
                let b = IRect::from_ts_rect(&p.bounds()).unwrap_or(IRect::EMPTY);
                (prev_bounds.intersect(&b), false)
            }
            ClipShape::Coverage { rect, .. } => (prev_bounds.intersect(rect), false),
            ClipShape::Nothing => (IRect::EMPTY, true),
        };
        self.clips.push(ClipEntry {
            shape,
            bounds,
            exact,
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
            Some(top) => Some(!(top.exact && clip.contains(draw))),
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
            apply_shape(&mut mask, &entry.shape);
        }
        let bytes = mask.data().len();
        if let Some(t) = self.clips.get_mut(top) {
            t.mask = Some(mask);
        }
        Some(bytes)
    }

    /// The top clip's mask (if materialized).
    pub fn top_mask(&self) -> Option<&Mask> {
        self.clips.last().and_then(|c| c.mask.as_ref())
    }
}

/// Intersect `mask` with a clip shape.
fn apply_shape(mask: &mut Mask, shape: &ClipShape) {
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
        ClipShape::Path(p, rule) => {
            mask.intersect_path(p, *rule, true, tiny_skia::Transform::identity());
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
            if k == 0 {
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
