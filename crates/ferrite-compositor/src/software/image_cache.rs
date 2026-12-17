//! Decoded-image cache: straight-alpha RGBA8 from the display list's image
//! table → premultiplied tiny-skia pixmaps, cached per [`ImageKey`] (and
//! invalidated when the key is rebound to different data). Minified smooth
//! draws use box-filtered mip levels so downscaled images do not alias;
//! magnified `image-rendering: pixelated` draws use a nearest-neighbour
//! integer upscale ([`crate::pixelated`]), kept per image for the last few
//! factors it was drawn with (an image shown at two sizes does not
//! re-upscale every frame).

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_paint::{ImageData, ImageKey};
use tiny_skia::Pixmap;

use super::target::mul255;

/// Largest image edge kept at full resolution.
const MAX_IMAGE_EDGE: u64 = 16384;
/// Largest image kept at full resolution, in pixels (oversized images are
/// box-downsampled by an integer factor on upload).
const MAX_IMAGE_PIXELS: u64 = 1 << 25;
/// Cache budget in pixmap bytes.
const IMAGE_CACHE_BUDGET: usize = 256 * 1024 * 1024;
/// Entries unused for this many frames are dropped.
const MAX_IDLE_FRAMES: u64 = 120;
const MAX_MIP_LEVELS: usize = 16;
/// Integer-upscaled copies kept per image (most recently used).
const MAX_PIXELATED_VARIANTS: usize = 4;

struct CachedImage {
    source: Arc<ImageData>,
    /// Level 0 is full resolution (or the upload-downsampled base), each
    /// further level halves both dimensions.
    levels: Vec<Pixmap>,
    /// Integer-upscaled copies of level 0 for `pixelated`, with their
    /// factors, least recently used first.
    pixelated: Vec<((u32, u32), Pixmap)>,
    last_used: u64,
}

impl CachedImage {
    fn bytes(&self) -> usize {
        self.levels.iter().map(|p| p.data().len()).sum::<usize>()
            + self
                .pixelated
                .iter()
                .map(|(_, p)| p.data().len())
                .sum::<usize>()
    }
}

#[derive(Default)]
pub(crate) struct ImageCache {
    entries: HashMap<ImageKey, CachedImage>,
    frame: u64,
}

impl ImageCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn end_frame(&mut self) {
        let frame = self.frame;
        self.entries
            .retain(|_, e| frame.saturating_sub(e.last_used) <= MAX_IDLE_FRAMES);
        self.frame = self.frame.wrapping_add(1);
    }

    fn total_bytes(&self) -> usize {
        self.entries.values().map(CachedImage::bytes).sum()
    }

    /// Evict least-recently-used entries (never `keep`) until `extra` more
    /// bytes fit in the budget.
    fn make_room(&mut self, extra: usize, keep: ImageKey) {
        let mut total = self.total_bytes();
        if total + extra <= IMAGE_CACHE_BUDGET {
            return;
        }
        let mut order: Vec<(u64, ImageKey, usize)> = self
            .entries
            .iter()
            .filter(|(k, _)| **k != keep)
            .map(|(k, e)| (e.last_used, *k, e.bytes()))
            .collect();
        order.sort_unstable();
        for (_, k, b) in order {
            if total + extra <= IMAGE_CACHE_BUDGET {
                break;
            }
            self.entries.remove(&k);
            total = total.saturating_sub(b);
        }
    }

    /// Ensure `key` holds the current upload of `image`.
    fn ensure(&mut self, key: ImageKey, image: &Arc<ImageData>) -> Option<()> {
        let stale = self
            .entries
            .get(&key)
            .is_none_or(|e| !Arc::ptr_eq(&e.source, image));
        if stale {
            let base = upload(image)?;
            self.make_room(base.data().len(), key);
            self.entries.insert(
                key,
                CachedImage {
                    source: Arc::clone(image),
                    levels: vec![base],
                    pixelated: Vec::new(),
                    last_used: self.frame,
                },
            );
        }
        Some(())
    }

    /// The pixmap to sample for a `pixelated` draw of `image` magnified by
    /// the integer factors `(kx, ky)`: the base level upscaled with nearest
    /// neighbour (CSS Images 3 §5.2). Falls back to the base level when the
    /// copy would be too large.
    pub fn get_pixelated(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        kx: u32,
        ky: u32,
    ) -> Option<&Pixmap> {
        self.ensure(key, image)?;
        let frame = self.frame;
        let have = self
            .entries
            .get(&key)
            .is_some_and(|e| e.pixelated.iter().any(|(k, _)| *k == (kx, ky)));
        if !have {
            let upscaled = {
                let base = self.entries.get(&key)?.levels.first()?;
                crate::pixelated::upscale_nearest(base.data(), base.width(), base.height(), kx, ky)
                    .and_then(|data| {
                        let size = tiny_skia::IntSize::from_wh(
                            base.width().checked_mul(kx)?,
                            base.height().checked_mul(ky)?,
                        )?;
                        Pixmap::from_vec(data, size)
                    })
            };
            match &upscaled {
                Some(pm) => self.make_room(pm.data().len(), key),
                None => ferrite_gfx::compat::report(
                    ferrite_gfx::CompatArea::Image,
                    "image-rendering: pixelated (drawn smooth)",
                    &format!("{}x{} image magnified {kx}x{ky}", image.width, image.height),
                ),
            }
            let e = self.entries.get_mut(&key)?;
            if let Some(pm) = upscaled {
                if e.pixelated.len() >= MAX_PIXELATED_VARIANTS {
                    e.pixelated.remove(0);
                }
                e.pixelated.push(((kx, ky), pm));
            }
        }
        let e = self.entries.get_mut(&key)?;
        e.last_used = frame;
        // Most recently used last.
        if let Some(i) = e.pixelated.iter().position(|(k, _)| *k == (kx, ky)) {
            let variant = e.pixelated.remove(i);
            e.pixelated.push(variant);
        }
        match e.pixelated.last() {
            Some((k, pm)) if *k == (kx, ky) => Some(pm),
            _ => e.levels.first(),
        }
    }

    /// The mip level [`get`](Self::get) builds for `ratio`.
    fn level_for(ratio: f32, mipmap: bool) -> usize {
        if mipmap && ratio.is_finite() && ratio > 0.0 && ratio < 0.5 {
            ((1.0 / ratio).log2().floor() as usize).min(MAX_MIP_LEVELS)
        } else {
            0
        }
    }

    /// How many pixels [`get`](Self::get) would still have to read to build
    /// the pixmap for `ratio`: the source's, when it is not uploaded yet,
    /// and each mip level's parent. Zero when everything is there. The
    /// work of drawing an image is this, charged when it is built, not
    /// every time the image is drawn.
    pub fn build_pixels(
        &self,
        key: ImageKey,
        image: &Arc<ImageData>,
        ratio: f32,
        mipmap: bool,
    ) -> u64 {
        let cached = self
            .entries
            .get(&key)
            .filter(|e| Arc::ptr_eq(&e.source, image));
        let (mut w, mut h) = (u64::from(image.width), u64::from(image.height));
        let mut pixels = if cached.is_none() { w * h } else { 0 };
        let have = cached.map_or(0, |e| e.levels.len());
        for level in 1..=Self::level_for(ratio, mipmap) {
            if w <= 1 && h <= 1 {
                break;
            }
            // Level `level` is made from level `level - 1`.
            if level >= have {
                pixels += w * h;
            }
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        pixels
    }

    /// How many pixels [`get_pixelated`](Self::get_pixelated) would still
    /// have to write for the factors `(kx, ky)`.
    pub fn build_pixels_pixelated(
        &self,
        key: ImageKey,
        image: &Arc<ImageData>,
        kx: u32,
        ky: u32,
    ) -> u64 {
        let cached = self
            .entries
            .get(&key)
            .filter(|e| Arc::ptr_eq(&e.source, image));
        let (w, h) = (u64::from(image.width), u64::from(image.height));
        let upload = if cached.is_none() { w * h } else { 0 };
        if cached.is_some_and(|e| e.pixelated.iter().any(|(k, _)| *k == (kx, ky))) {
            return upload;
        }
        upload + w * h * u64::from(kx) * u64::from(ky)
    }

    /// The pixmap to sample for drawing `image` with a device/source scale
    /// ratio of `ratio` (≤ 1 minifies). `mipmap` selects a box-filtered level
    /// whose remaining ratio is in `(0.5, 1]`.
    pub fn get(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        ratio: f32,
        mipmap: bool,
    ) -> Option<&Pixmap> {
        let frame = self.frame;
        self.ensure(key, image)?;
        let want = Self::level_for(ratio, mipmap);
        // Build missing levels.
        let have = self.entries.get(&key).map_or(0, |e| e.levels.len());
        if want >= have {
            let mut extra = Vec::new();
            {
                let e = self.entries.get(&key)?;
                let mut prev = e.levels.last()?;
                for _ in have..=want {
                    if prev.width() == 1 && prev.height() == 1 {
                        break;
                    }
                    let Some(next) = halve(prev) else { break };
                    extra.push(next);
                    prev = extra.last()?;
                }
            }
            let bytes: usize = extra.iter().map(|p| p.data().len()).sum();
            self.make_room(bytes, key);
            if let Some(e) = self.entries.get_mut(&key) {
                e.levels.extend(extra);
            }
        }
        let e = self.entries.get_mut(&key)?;
        e.last_used = frame;
        let idx = want.min(e.levels.len().saturating_sub(1));
        e.levels.get(idx)
    }
}

/// `image` as a premultiplied pixmap of `width` x `height` pixels, each
/// taken from the source pixel at its center by nearest neighbour. What it
/// costs follows the pixels written, never the image's size: the way to
/// draw a large image when the work for building its mip levels is not
/// there. `None` when the sizes make no pixmap.
pub(crate) fn sampled(image: &ImageData, width: u32, height: u32) -> Option<Pixmap> {
    let (w, h) = (image.width as usize, image.height as usize);
    if w == 0 || h == 0 || image.rgba.len() != w * h * 4 {
        return None;
    }
    let mut pm = Pixmap::new(width, height)?;
    let (ow, oh) = (width as usize, height as usize);
    let columns: Vec<usize> = (0..ow).map(|x| (x * 2 + 1) * w / (2 * ow)).collect();
    for (y, row) in pm.data_mut().chunks_exact_mut(ow * 4).enumerate() {
        let sy = ((y * 2 + 1) * h / (2 * oh)).min(h - 1);
        let line = image.rgba.get(sy * w * 4..(sy + 1) * w * 4).unwrap_or(&[]);
        for (d, &sx) in row.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            if let Some(s) = line.get(sx.min(w - 1) * 4..sx.min(w - 1) * 4 + 4) {
                let a = u32::from(s[3]);
                d[0] = mul255(u32::from(s[0]), a) as u8;
                d[1] = mul255(u32::from(s[1]), a) as u8;
                d[2] = mul255(u32::from(s[2]), a) as u8;
                d[3] = s[3];
            }
        }
    }
    Some(pm)
}

/// Straight RGBA8 → premultiplied pixmap, box-downsampled by an integer
/// factor when the image exceeds the size caps.
fn upload(image: &ImageData) -> Option<Pixmap> {
    let (w, h) = (u64::from(image.width), u64::from(image.height));
    if w == 0 || h == 0 || image.rgba.len() as u64 != w * h * 4 {
        return None;
    }
    let mut k: u64 = 1;
    k = k
        .max(w.div_ceil(MAX_IMAGE_EDGE))
        .max(h.div_ceil(MAX_IMAGE_EDGE));
    let px = w * h;
    if px > MAX_IMAGE_PIXELS {
        let f = ((px as f64) / (MAX_IMAGE_PIXELS as f64)).sqrt().ceil() as u64;
        k = k.max(f);
    }
    let (ow, oh) = (w.div_ceil(k), h.div_ceil(k));
    let mut pm = Pixmap::new(u32::try_from(ow).ok()?, u32::try_from(oh).ok()?)?;
    let src = &image.rgba;
    let out = pm.data_mut();
    if k == 1 {
        for (d, s) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0.iter())
        {
            let a = u32::from(s[3]);
            d[0] = mul255(u32::from(s[0]), a) as u8;
            d[1] = mul255(u32::from(s[1]), a) as u8;
            d[2] = mul255(u32::from(s[2]), a) as u8;
            d[3] = s[3];
        }
        return Some(pm);
    }
    let (w, h, ow) = (w as usize, h as usize, ow as usize);
    let k = k as usize;
    for (i, d) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (ox, oy) = (i % ow, i / ow);
        let mut acc = [0u64; 4];
        let mut n = 0u64;
        for y in oy * k..((oy + 1) * k).min(h) {
            for x in ox * k..((ox + 1) * k).min(w) {
                let Some(s) = src.get((y * w + x) * 4..(y * w + x) * 4 + 4) else {
                    continue;
                };
                let a = u32::from(s[3]);
                acc[0] += u64::from(mul255(u32::from(s[0]), a));
                acc[1] += u64::from(mul255(u32::from(s[1]), a));
                acc[2] += u64::from(mul255(u32::from(s[2]), a));
                acc[3] += u64::from(s[3]);
                n += 1;
            }
        }
        let n = n.max(1);
        for c in 0..4 {
            d[c] = ((acc[c] + n / 2) / n).min(255) as u8;
        }
    }
    Some(pm)
}

/// 2×2 box downsample of a premultiplied pixmap (odd edges replicate).
fn halve(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let (ow, oh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    let mut pm = Pixmap::new(ow as u32, oh as u32)?;
    let s = src.data();
    let px = |x: usize, y: usize, c: usize| -> u32 {
        let x = x.min(w - 1);
        let y = y.min(h - 1);
        s.get((y * w + x) * 4 + c).copied().map_or(0, u32::from)
    };
    for (i, d) in pm.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (ox, oy) = (i % ow, i / ow);
        for (c, out) in d.iter_mut().enumerate() {
            let sum = px(2 * ox, 2 * oy, c)
                + px(2 * ox + 1, 2 * oy, c)
                + px(2 * ox, 2 * oy + 1, c)
                + px(2 * ox + 1, 2 * oy + 1, c);
            *out = ((sum + 2) / 4) as u8;
        }
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplies_and_rebinds() {
        let mut c = ImageCache::default();
        let a = Arc::new(ImageData::new(1, 1, vec![255, 0, 0, 128]).unwrap());
        let p = c.get(ImageKey(1), &a, 1.0, true).unwrap();
        assert_eq!(p.data(), &[128, 0, 0, 128]);
        let b = Arc::new(ImageData::new(1, 1, vec![0, 255, 0, 255]).unwrap());
        let p = c.get(ImageKey(1), &b, 1.0, true).unwrap();
        assert_eq!(p.data(), &[0, 255, 0, 255]);
    }

    #[test]
    fn pixelated_copies_are_nearest_and_cached_per_factor() {
        let mut c = ImageCache::default();
        let img = Arc::new(ImageData::new(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap());
        let p = c.get_pixelated(ImageKey(1), &img, 3, 2).unwrap();
        assert_eq!((p.width(), p.height()), (6, 2));
        let row: Vec<[u8; 4]> = p.data().as_chunks::<4>().0[..6].to_vec();
        assert_eq!(
            row,
            [[255, 0, 0, 255]; 3]
                .into_iter()
                .chain([[0, 0, 255, 255]; 3])
                .collect::<Vec<_>>()
        );
        let p = c.get_pixelated(ImageKey(1), &img, 2, 2).unwrap();
        assert_eq!(p.width(), 4);
        // Too large to upscale: the base level.
        let p = c.get_pixelated(ImageKey(1), &img, 1 << 20, 1).unwrap();
        assert_eq!(p.width(), 2);
    }

    #[test]
    fn building_is_counted_once() {
        let mut c = ImageCache::default();
        let img = Arc::new(ImageData::new(64, 64, vec![255; 64 * 64 * 4]).unwrap());
        // Upload (64 x 64) and two levels (64 x 64, then 32 x 32 read).
        let want = 64 * 64 + 64 * 64 + 32 * 32;
        assert_eq!(c.build_pixels(ImageKey(1), &img, 0.2, true), want);
        assert_eq!(c.build_pixels(ImageKey(1), &img, 1.0, true), 64 * 64);
        c.get(ImageKey(1), &img, 0.2, true).unwrap();
        assert_eq!(c.build_pixels(ImageKey(1), &img, 0.2, true), 0);
        assert_eq!(c.build_pixels(ImageKey(1), &img, 1.0, true), 0);
        // A deeper level only costs what is missing.
        assert_eq!(c.build_pixels(ImageKey(1), &img, 0.1, true), 16 * 16);
    }

    #[test]
    fn sampling_costs_what_it_writes() {
        let mut data = vec![0u8; 8 * 4 * 4];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = if i % 8 < 4 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
        }
        let img = ImageData::new(8, 4, data).unwrap();
        let pm = sampled(&img, 2, 1).unwrap();
        assert_eq!(pm.data(), &[255, 0, 0, 255, 0, 0, 255, 255]);
        assert!(sampled(&img, 0, 1).is_none());
    }

    #[test]
    fn mip_levels_for_minification() {
        let mut c = ImageCache::default();
        let img = Arc::new(ImageData::new(64, 64, vec![255; 64 * 64 * 4]).unwrap());
        let p = c.get(ImageKey(1), &img, 0.2, true).unwrap();
        assert_eq!(p.width(), 16);
        let p = c.get(ImageKey(1), &img, 0.2, false).unwrap();
        assert_eq!(p.width(), 64);
    }
}
