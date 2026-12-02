//! GPU-side image caches for one surface: decoded page images (keyed by
//! [`ImageKey`]) and software fallback layers (keyed by layer id and content
//! hash), both converted once to GPUI's straight-alpha BGRA `RenderImage`.
//! Page images get a one-texel clamp border and color-bled transparency
//! ([`clamped_bgra`]) so GPUI's bilinear sampling filters them like CSS.
//! Magnified `image-rendering: pixelated` images are uploaded once more,
//! upscaled by their integer factors with nearest neighbour
//! ([`crate::pixelated`]); one such copy is kept per image.
//!
//! GPUI uploads a `RenderImage` into its sprite atlas the first time it is
//! painted and keeps it there until `Window::drop_image` is called, so this
//! cache owns that lifetime. An image that is replaced or evicted is retired
//! first and dropped from the atlas one composite later: the scene that is
//! still on screen while the next one is built may sample it.

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_paint::{ImageData, ImageKey};
use gpui::{RenderImage, Window};

use super::convert::{MAX_IMAGE_EDGE, clamped_bgra, downsample_rgba, premultiplied_rgba_to_bgra};
use crate::backend::RasterLayer;

/// Composites an entry may go unused before it is evicted.
const MAX_IDLE_FRAMES: u64 = 120;
/// Soft cap on the BGRA bytes held by one surface's caches.
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// A page image uploaded for GPUI. `image` holds `width × height` texels
/// inside a one-texel border that repeats the edge texels (see
/// [`clamped_bgra`]): draw it one texel larger than the destination on every
/// side so that the inner texels cover the destination exactly.
#[derive(Clone)]
pub struct UploadedImage {
    pub image: Arc<RenderImage>,
    /// Texels inside the border (the source size, or the downsampled size for
    /// images over [`MAX_IMAGE_EDGE`]).
    pub width: u32,
    pub height: u32,
}

struct CachedImage {
    /// Keeps the source alive so the pointer comparison below cannot be fooled
    /// by a freed-and-reused allocation.
    source: Arc<ImageData>,
    uploaded: UploadedImage,
    bytes: usize,
    last_used: u64,
}

struct CachedLayer {
    content_hash: u64,
    opacity_bits: u32,
    width: u32,
    height: u32,
    image: Arc<RenderImage>,
    bytes: usize,
    last_used: u64,
}

/// Per-surface image and layer caches. See the module docs.
#[derive(Default)]
pub struct ImageResources {
    images: HashMap<ImageKey, CachedImage>,
    /// Integer-upscaled copies for `pixelated` draws, with their factors.
    pixelated: HashMap<ImageKey, ((u32, u32), CachedImage)>,
    layers: HashMap<u64, CachedLayer>,
    /// Images to drop from the atlas, with the frame they were retired in.
    retired: Vec<(u64, Arc<RenderImage>)>,
    frame: u64,
}

fn render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl ImageResources {
    /// Number of cached page images (and pixelated copies) and layers.
    pub fn len(&self) -> usize {
        self.images.len() + self.pixelated.len() + self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// BGRA bytes currently held.
    pub fn bytes(&self) -> usize {
        self.images.values().map(|e| e.bytes).sum::<usize>()
            + self.pixelated.values().map(|(_, e)| e.bytes).sum::<usize>()
            + self.layers.values().map(|e| e.bytes).sum::<usize>()
    }

    /// The GPUI image for a `pixelated` draw of a page image magnified by the
    /// integer factors `(kx, ky)` (see [`crate::pixelated`]): the image
    /// upscaled with nearest neighbour, with the same clamp border as
    /// [`image`](Self::image). `width`/`height` are the upscaled size.
    pub fn pixelated_image(
        &mut self,
        key: ImageKey,
        data: &Arc<ImageData>,
        kx: u32,
        ky: u32,
    ) -> Option<UploadedImage> {
        let frame = self.frame;
        if let Some((factors, entry)) = self.pixelated.get_mut(&key) {
            if Arc::ptr_eq(&entry.source, data) && *factors == (kx, ky) {
                entry.last_used = frame;
                return Some(entry.uploaded.clone());
            }
            if let Some((_, old)) = self.pixelated.remove(&key) {
                self.retired.push((frame, old.uploaded.image));
            }
        }
        let width = data.width.checked_mul(kx)?;
        let height = data.height.checked_mul(ky)?;
        if width > MAX_IMAGE_EDGE || height > MAX_IMAGE_EDGE {
            return None;
        }
        let rgba = crate::pixelated::upscale_nearest(&data.rgba, data.width, data.height, kx, ky)?;
        let (padded_w, padded_h, bgra) = clamped_bgra(width, height, &rgba)?;
        let bytes = bgra.len();
        let uploaded = UploadedImage {
            image: render_image(padded_w, padded_h, bgra)?,
            width,
            height,
        };
        self.pixelated.insert(
            key,
            (
                (kx, ky),
                CachedImage {
                    source: data.clone(),
                    uploaded: uploaded.clone(),
                    bytes,
                    last_used: frame,
                },
            ),
        );
        Some(uploaded)
    }

    /// The GPUI image for a page image, converting (and, if it exceeds
    /// [`MAX_IMAGE_EDGE`], downsampling) it on first use.
    pub fn image(&mut self, key: ImageKey, data: &Arc<ImageData>) -> Option<UploadedImage> {
        let frame = self.frame;
        if let Some(entry) = self.images.get_mut(&key) {
            if Arc::ptr_eq(&entry.source, data) {
                entry.last_used = frame;
                return Some(entry.uploaded.clone());
            }
            // Same key, different pixels: the old upload is stale.
            if let Some(old) = self.images.remove(&key) {
                self.retired.push((frame, old.uploaded.image));
            }
        }
        let expected = (data.width as usize)
            .checked_mul(data.height as usize)?
            .checked_mul(4)?;
        if data.width == 0 || data.height == 0 || data.rgba.len() != expected {
            return None;
        }
        let longest = data.width.max(data.height);
        let downsampled;
        let (width, height, rgba) = if longest > MAX_IMAGE_EDGE {
            let factor = longest.div_ceil(MAX_IMAGE_EDGE);
            downsampled = downsample_rgba(data.width, data.height, &data.rgba, factor);
            (downsampled.0, downsampled.1, downsampled.2.as_slice())
        } else {
            (data.width, data.height, data.rgba.as_slice())
        };
        let (padded_w, padded_h, bgra) = clamped_bgra(width, height, rgba)?;
        let bytes = bgra.len();
        let uploaded = UploadedImage {
            image: render_image(padded_w, padded_h, bgra)?,
            width,
            height,
        };
        self.images.insert(
            key,
            CachedImage {
                source: data.clone(),
                uploaded: uploaded.clone(),
                bytes,
                last_used: frame,
            },
        );
        Some(uploaded)
    }

    /// The GPUI image for a software fallback layer, re-uploaded only when its
    /// content hash, size or opacity changes.
    pub fn layer(
        &mut self,
        layer_id: u64,
        layer: &RasterLayer,
        opacity: f32,
    ) -> Option<Arc<RenderImage>> {
        let frame = self.frame;
        let opacity_bits = opacity.to_bits();
        if let Some(entry) = self.layers.get_mut(&layer_id) {
            if entry.content_hash == layer.content_hash
                && entry.opacity_bits == opacity_bits
                && entry.width == layer.width
                && entry.height == layer.height
            {
                entry.last_used = frame;
                return Some(entry.image.clone());
            }
            if let Some(old) = self.layers.remove(&layer_id) {
                self.retired.push((frame, old.image));
            }
        }
        let expected = (layer.width as usize)
            .checked_mul(layer.height as usize)?
            .checked_mul(4)?;
        if layer.width == 0
            || layer.height == 0
            || layer.width > MAX_IMAGE_EDGE
            || layer.height > MAX_IMAGE_EDGE
            || layer.pixels.len() != expected
        {
            tracing::debug!(
                width = layer.width,
                height = layer.height,
                len = layer.pixels.len(),
                "ignoring malformed fallback layer"
            );
            return None;
        }
        let bgra = premultiplied_rgba_to_bgra(&layer.pixels, opacity);
        let bytes = bgra.len();
        let image = render_image(layer.width, layer.height, bgra)?;
        self.layers.insert(
            layer_id,
            CachedLayer {
                content_hash: layer.content_hash,
                opacity_bits,
                width: layer.width,
                height: layer.height,
                image: image.clone(),
                bytes,
                last_used: frame,
            },
        );
        Some(image)
    }

    /// End of a composite: drop images retired in an earlier frame from the
    /// atlas, retire idle entries and enforce the memory cap.
    pub fn end_frame(&mut self, window: &mut Window) {
        let frame = self.frame;
        let mut keep = Vec::new();
        for (retired_in, image) in self.retired.drain(..) {
            if retired_in < frame {
                if let Err(err) = window.drop_image(image) {
                    tracing::debug!("failed to drop image from the atlas: {err:#}");
                }
            } else {
                keep.push((retired_in, image));
            }
        }
        self.retired = keep;

        let idle = |last_used: u64| frame.saturating_sub(last_used) > MAX_IDLE_FRAMES;
        let mut retire = Vec::new();
        self.images.retain(|_, e| {
            let stale = idle(e.last_used);
            if stale {
                retire.push(e.uploaded.image.clone());
            }
            !stale
        });
        self.pixelated.retain(|_, (_, e)| {
            let stale = idle(e.last_used);
            if stale {
                retire.push(e.uploaded.image.clone());
            }
            !stale
        });
        self.layers.retain(|_, e| {
            let stale = idle(e.last_used);
            if stale {
                retire.push(e.image.clone());
            }
            !stale
        });

        let mut total = self.bytes();
        if total > MAX_BYTES {
            // Least recently used first; entries used this frame are kept.
            // Kinds: 0 page image, 1 pixelated copy, 2 layer.
            let mut by_age: Vec<(u64, u8, u64, usize)> = self
                .images
                .iter()
                .map(|(k, e)| (e.last_used, 0, k.0, e.bytes))
                .chain(
                    self.pixelated
                        .iter()
                        .map(|(k, (_, e))| (e.last_used, 1, k.0, e.bytes)),
                )
                .chain(
                    self.layers
                        .iter()
                        .map(|(k, e)| (e.last_used, 2, *k, e.bytes)),
                )
                .collect();
            by_age.sort_unstable();
            for (last_used, kind, key, bytes) in by_age {
                if total <= MAX_BYTES || last_used == frame {
                    break;
                }
                let removed = match kind {
                    0 => self.images.remove(&ImageKey(key)).map(|e| e.uploaded.image),
                    1 => self
                        .pixelated
                        .remove(&ImageKey(key))
                        .map(|(_, e)| e.uploaded.image),
                    _ => self.layers.remove(&key).map(|e| e.image),
                };
                if let Some(image) = removed {
                    retire.push(image);
                    total = total.saturating_sub(bytes);
                }
            }
        }
        self.retired
            .extend(retire.into_iter().map(|image| (frame, image)));
        self.frame += 1;
    }

    /// Drop every cached image from the window's atlas (call when the surface
    /// goes away while its window stays open, e.g. when a tab closes).
    pub fn release(&mut self, window: &mut Window) {
        let images = self
            .images
            .drain()
            .map(|(_, e)| e.uploaded.image)
            .chain(self.pixelated.drain().map(|(_, (_, e))| e.uploaded.image))
            .chain(self.layers.drain().map(|(_, e)| e.image))
            .chain(self.retired.drain(..).map(|(_, image)| image))
            .collect::<Vec<_>>();
        for image in images {
            if let Err(err) = window.drop_image(image) {
                tracing::debug!("failed to drop image from the atlas: {err:#}");
            }
        }
    }
}
