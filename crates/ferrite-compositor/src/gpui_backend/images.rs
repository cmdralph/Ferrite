//! GPU-side image caches for one surface: decoded page images (keyed by
//! [`ImageKey`]) and software fallback layers (keyed by layer id and content
//! hash), both converted once to GPUI's straight-alpha BGRA `RenderImage`.
//! Page images get a one-texel clamp border and color-bled transparency
//! ([`clamped_bgra`]) so GPUI's bilinear sampling filters them like CSS.
//! Magnified `image-rendering: pixelated` images are uploaded once more,
//! upscaled by their integer factors with nearest neighbour
//! ([`crate::pixelated`]), cached per image and factors.
//!
//! GPUI uploads a `RenderImage` into its sprite atlas the first time it is
//! painted and keeps it there until `Window::drop_image` is called, so this
//! cache owns that lifetime. An image that is replaced or evicted is retired
//! first and dropped from the atlas one composite later: the scene that is
//! still on screen while the next one is built may sample it.
//!
//! **Off-thread conversion.** Converting a large image (RGBA → clamped
//! BGRA, plus any downsampling or pixelated upscaling) takes milliseconds,
//! which a frame cannot afford. With [`ImageResources::with_async_uploads`]
//! each frame converts at most [`SYNC_TEXELS_PER_FRAME`] texels of new
//! images on the UI thread (icons and thumbnails appear at once); larger
//! images become [`UploadJob`]s that the owner runs on a worker thread
//! ([`ImageResources::take_upload_jobs`]; the GPUI element uses GPUI's
//! background executor and refreshes the window when one finishes). Until
//! its conversion is done an image draws as the previous upload for its key
//! (when its pixels changed) or not at all, like an image still loading.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ferrite_paint::{ImageData, ImageKey};
use gpui::{RenderImage, Window};

use super::convert::{MAX_IMAGE_EDGE, clamped_bgra, downsample_rgba, premultiplied_rgba_to_bgra};
use crate::backend::RasterLayer;

/// Composites an entry may go unused before it is evicted.
const MAX_IDLE_FRAMES: u64 = 120;
/// Soft cap on the BGRA bytes held by one surface's caches.
const MAX_BYTES: usize = 256 * 1024 * 1024;
/// With asynchronous uploads, the texels of new images converted on the UI
/// thread per frame (about 0.1 ms); larger or later ones go to a worker.
pub const SYNC_TEXELS_PER_FRAME: u64 = 128 * 128;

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

/// Which upload of a page image: the image itself, or its nearest-neighbour
/// upscale by `(kx, ky)` for `image-rendering: pixelated`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum UploadId {
    Image(ImageKey),
    Pixelated(ImageKey, u32, u32),
}

impl UploadId {
    /// Texels the conversion produces (its cost).
    fn texels(&self, data: &ImageData) -> u64 {
        let (kx, ky) = match *self {
            UploadId::Image(_) => (1, 1),
            UploadId::Pixelated(_, kx, ky) => (kx, ky),
        };
        u64::from(data.width) * u64::from(kx) * u64::from(data.height) * u64::from(ky)
    }

    /// Whether converting `data` fails at once (a malformed record, or an
    /// upscale beyond [`MAX_IMAGE_EDGE`]): never worth a worker.
    fn fails_fast(&self, data: &ImageData) -> bool {
        let well_formed = (data.width as usize)
            .checked_mul(data.height as usize)
            .and_then(|n| n.checked_mul(4))
            == Some(data.rgba.len())
            && data.width > 0
            && data.height > 0;
        let fits = match *self {
            UploadId::Image(_) => true,
            UploadId::Pixelated(_, kx, ky) => {
                data.width
                    .checked_mul(kx)
                    .is_some_and(|w| w <= MAX_IMAGE_EDGE)
                    && data
                        .height
                        .checked_mul(ky)
                        .is_some_and(|h| h <= MAX_IMAGE_EDGE)
            }
        };
        !(well_formed && fits)
    }

    /// Convert `data` for this upload. `None` when it cannot be uploaded.
    fn convert(&self, data: &ImageData) -> Option<(UploadedImage, usize)> {
        match *self {
            UploadId::Image(_) => convert_image(data),
            UploadId::Pixelated(_, kx, ky) => convert_pixelated(data, kx, ky),
        }
    }
}

struct CachedImage {
    /// Keeps the source alive so the pointer comparison below cannot be fooled
    /// by a freed-and-reused allocation.
    source: Arc<ImageData>,
    /// `None`: the image cannot be uploaded (malformed or too large).
    uploaded: Option<UploadedImage>,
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

/// A finished conversion, waiting to be installed by the UI thread.
struct Converted {
    id: UploadId,
    source: Arc<ImageData>,
    result: Option<(UploadedImage, usize)>,
}

type Mailbox = Arc<Mutex<Vec<Converted>>>;

/// A page-image conversion to run off the UI thread: call [`run`](Self::run)
/// on any thread, then let the surface paint again (the result is picked up
/// by the next composite).
pub struct UploadJob {
    id: UploadId,
    source: Arc<ImageData>,
    mailbox: Mailbox,
}

impl UploadJob {
    /// Texels the job converts.
    pub fn texels(&self) -> u64 {
        self.id.texels(&self.source)
    }

    /// Convert the image and post the result to its surface.
    pub fn run(self) {
        let started = std::time::Instant::now();
        let result = self.id.convert(&self.source);
        tracing::debug!(
            texels = self.texels(),
            micros = started.elapsed().as_micros() as u64,
            "converted an image off the UI thread"
        );
        let converted = Converted {
            id: self.id,
            source: self.source,
            result,
        };
        // A poisoned mailbox only means another job panicked mid-push; the
        // vector itself is still sound.
        match self.mailbox.lock() {
            Ok(mut done) => done.push(converted),
            Err(poisoned) => poisoned.into_inner().push(converted),
        }
    }
}

/// Off-thread conversion state.
#[derive(Default)]
struct AsyncUploads {
    /// Jobs not yet handed out by [`ImageResources::take_upload_jobs`].
    queued: Vec<UploadJob>,
    /// Conversions in flight, with the source each one converts.
    pending: HashMap<UploadId, Arc<ImageData>>,
    mailbox: Mailbox,
}

/// Per-surface image and layer caches. See the module docs.
#[derive(Default)]
pub struct ImageResources {
    /// Page images and their pixelated upscales.
    images: HashMap<UploadId, CachedImage>,
    layers: HashMap<u64, CachedLayer>,
    /// Images to drop from the atlas, with the frame they were retired in.
    retired: Vec<(u64, Arc<RenderImage>)>,
    frame: u64,
    /// `Some` when large conversions run off the UI thread.
    uploads: Option<AsyncUploads>,
    /// Texels still to convert on the UI thread this frame.
    sync_budget: u64,
    /// Texels converted on the UI thread this frame, and in the last
    /// finished frame (frame-time diagnostics).
    sync_texels: u64,
    last_sync_texels: u64,
}

fn render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// A page image as GPUI texels (downsampled if it exceeds
/// [`MAX_IMAGE_EDGE`]), and the bytes it holds.
fn convert_image(data: &ImageData) -> Option<(UploadedImage, usize)> {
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
    Some((uploaded, bytes))
}

/// A page image upscaled by `(kx, ky)` with nearest neighbour, as GPUI
/// texels.
fn convert_pixelated(data: &ImageData, kx: u32, ky: u32) -> Option<(UploadedImage, usize)> {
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
    Some((uploaded, bytes))
}

impl ImageResources {
    /// Caches that convert large new images off the UI thread (see the
    /// module docs): the owner must run [`take_upload_jobs`](Self::take_upload_jobs)
    /// after each composite.
    pub fn with_async_uploads() -> Self {
        Self {
            uploads: Some(AsyncUploads::default()),
            sync_budget: SYNC_TEXELS_PER_FRAME,
            ..Self::default()
        }
    }

    /// Number of cached page images (and pixelated copies) and layers.
    pub fn len(&self) -> usize {
        self.images.len() + self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// BGRA bytes currently held.
    pub fn bytes(&self) -> usize {
        self.images.values().map(|e| e.bytes).sum::<usize>()
            + self.layers.values().map(|e| e.bytes).sum::<usize>()
    }

    /// Conversions queued or running off the UI thread. The surface does
    /// not show those images yet.
    pub fn pending_uploads(&self) -> usize {
        self.uploads.as_ref().map_or(0, |u| u.pending.len())
    }

    /// Texels of page images converted on the UI thread during the last
    /// composite.
    pub fn last_frame_sync_texels(&self) -> u64 {
        self.last_sync_texels
    }

    /// The conversions queued since the last call, to run off the UI thread
    /// (each [`UploadJob::run`] posts its result back to these caches).
    pub fn take_upload_jobs(&mut self) -> Vec<UploadJob> {
        self.uploads
            .as_mut()
            .map(|u| std::mem::take(&mut u.queued))
            .unwrap_or_default()
    }

    /// Start of a composite: install finished conversions.
    pub fn begin_frame(&mut self) {
        let Some(uploads) = self.uploads.as_mut() else {
            return;
        };
        let done = match uploads.mailbox.lock() {
            Ok(mut done) => std::mem::take(&mut *done),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        let frame = self.frame;
        for converted in done {
            // Only the conversion of the source the key has now counts; an
            // image replaced while its old pixels converted is converted
            // again.
            let current = uploads
                .pending
                .get(&converted.id)
                .is_some_and(|s| Arc::ptr_eq(s, &converted.source));
            if !current {
                continue;
            }
            uploads.pending.remove(&converted.id);
            let (uploaded, bytes) = match converted.result {
                Some((u, b)) => (Some(u), b),
                None => (None, 0),
            };
            let entry = CachedImage {
                source: converted.source,
                uploaded,
                bytes,
                last_used: frame,
            };
            if let Some(old) = self.images.insert(converted.id, entry)
                && let Some(u) = old.uploaded
            {
                self.retired.push((frame, u.image));
            }
        }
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
        self.upload(UploadId::Pixelated(key, kx, ky), data)
    }

    /// The GPUI image for a page image, converting (and, if it exceeds
    /// [`MAX_IMAGE_EDGE`], downsampling) it on first use.
    pub fn image(&mut self, key: ImageKey, data: &Arc<ImageData>) -> Option<UploadedImage> {
        self.upload(UploadId::Image(key), data)
    }

    fn upload(&mut self, id: UploadId, data: &Arc<ImageData>) -> Option<UploadedImage> {
        let frame = self.frame;
        if let Some(entry) = self.images.get_mut(&id) {
            entry.last_used = frame;
            if Arc::ptr_eq(&entry.source, data) {
                return entry.uploaded.clone();
            }
        }
        // New pixels for this upload (or a first use).
        let texels = id.texels(data);
        let fails_fast = id.fails_fast(data);
        let sync = self.uploads.is_none() || fails_fast || texels <= self.sync_budget;
        if sync {
            if !fails_fast {
                self.sync_budget = self.sync_budget.saturating_sub(texels);
                self.sync_texels = self.sync_texels.saturating_add(texels);
            }
            let (uploaded, bytes) = match id.convert(data) {
                Some((u, b)) => (Some(u), b),
                None => (None, 0),
            };
            let entry = CachedImage {
                source: data.clone(),
                uploaded: uploaded.clone(),
                bytes,
                last_used: frame,
            };
            if let Some(old) = self.images.insert(id, entry)
                && let Some(u) = old.uploaded
            {
                // Same key, different pixels: the old upload is stale.
                self.retired.push((frame, u.image));
            }
            if let Some(uploads) = self.uploads.as_mut() {
                uploads.pending.remove(&id);
            }
            return uploaded;
        }
        let uploads = self.uploads.as_mut()?;
        let in_flight = uploads
            .pending
            .get(&id)
            .is_some_and(|s| Arc::ptr_eq(s, data));
        if !in_flight {
            uploads.pending.insert(id, data.clone());
            uploads.queued.push(UploadJob {
                id,
                source: data.clone(),
                mailbox: uploads.mailbox.clone(),
            });
        }
        // Until it is ready: the previous pixels for this key, if any.
        self.images.get(&id).and_then(|e| e.uploaded.clone())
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
        self.retire_idle_and_excess();
        self.frame += 1;
        self.last_sync_texels = std::mem::take(&mut self.sync_texels);
        if self.uploads.is_some() {
            self.sync_budget = SYNC_TEXELS_PER_FRAME;
        }
    }

    /// Retire entries idle for [`MAX_IDLE_FRAMES`], then the least recently
    /// used ones while over [`MAX_BYTES`].
    fn retire_idle_and_excess(&mut self) {
        let frame = self.frame;
        let idle = |last_used: u64| frame.saturating_sub(last_used) > MAX_IDLE_FRAMES;
        let mut retire = Vec::new();
        self.images.retain(|_, e| {
            let stale = idle(e.last_used);
            if stale && let Some(u) = &e.uploaded {
                retire.push(u.image.clone());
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
            enum Entry {
                Image(UploadId),
                Layer(u64),
            }
            let mut by_age: Vec<(u64, Entry, usize)> = self
                .images
                .iter()
                .map(|(k, e)| (e.last_used, Entry::Image(*k), e.bytes))
                .chain(
                    self.layers
                        .iter()
                        .map(|(k, e)| (e.last_used, Entry::Layer(*k), e.bytes)),
                )
                .collect();
            by_age.sort_unstable_by_key(|(last_used, _, _)| *last_used);
            for (last_used, entry, bytes) in by_age {
                if total <= MAX_BYTES || last_used == frame {
                    break;
                }
                let removed = match entry {
                    Entry::Image(id) => self.images.remove(&id).and_then(|e| e.uploaded),
                    Entry::Layer(id) => self.layers.remove(&id).map(|e| UploadedImage {
                        image: e.image,
                        width: e.width,
                        height: e.height,
                    }),
                };
                if let Some(u) = removed {
                    retire.push(u.image);
                }
                total = total.saturating_sub(bytes);
            }
        }
        self.retired
            .extend(retire.into_iter().map(|image| (frame, image)));
    }

    /// Drop every cached image from the window's atlas (call when the surface
    /// goes away while its window stays open, e.g. when a tab closes).
    pub fn release(&mut self, window: &mut Window) {
        let images = self
            .images
            .drain()
            .filter_map(|(_, e)| e.uploaded.map(|u| u.image))
            .chain(self.layers.drain().map(|(_, e)| e.image))
            .chain(self.retired.drain(..).map(|(_, image)| image))
            .collect::<Vec<_>>();
        if let Some(uploads) = self.uploads.as_mut() {
            // Results still in flight are discarded when they arrive.
            uploads.pending.clear();
            uploads.queued.clear();
        }
        for image in images {
            if let Err(err) = window.drop_image(image) {
                tracing::debug!("failed to drop image from the atlas: {err:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32) -> Arc<ImageData> {
        Arc::new(ImageData {
            width: w,
            height: h,
            rgba: vec![200; (w * h * 4) as usize],
        })
    }

    /// Small images convert on the UI thread; a large one is a job, drawn
    /// once its result arrives (as the previous pixels until then).
    #[test]
    fn large_images_convert_off_the_ui_thread() {
        let mut r = ImageResources::with_async_uploads();
        let icon = image(16, 16);
        assert!(r.image(ImageKey(1), &icon).is_some());
        let photo = image(600, 400);
        assert!(r.image(ImageKey(2), &photo).is_none());
        // Asking again in the same or a later frame queues nothing new.
        assert!(r.image(ImageKey(2), &photo).is_none());
        let jobs = r.take_upload_jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].texels(), 240_000);
        assert_eq!(r.pending_uploads(), 1);
        r.begin_frame();
        assert!(r.image(ImageKey(2), &photo).is_none(), "not done yet");
        let worker = std::thread::spawn(move || jobs.into_iter().for_each(UploadJob::run));
        assert!(worker.join().is_ok());
        r.begin_frame();
        assert_eq!(r.pending_uploads(), 0);
        let uploaded = r.image(ImageKey(2), &photo);
        assert_eq!(uploaded.map(|u| (u.width, u.height)), Some((600, 400)));
        assert!(r.take_upload_jobs().is_empty());
        // New pixels for the key: the old upload stands in until they are
        // converted; a result for pixels replaced meanwhile is dropped.
        let photo2 = image(600, 400);
        assert!(r.image(ImageKey(2), &photo2).is_some(), "previous pixels");
        let stale = r.take_upload_jobs();
        let photo3 = image(600, 400);
        assert!(r.image(ImageKey(2), &photo3).is_some());
        let fresh = r.take_upload_jobs();
        stale.into_iter().for_each(UploadJob::run);
        r.begin_frame();
        assert_eq!(r.pending_uploads(), 1, "the stale result was dropped");
        fresh.into_iter().for_each(UploadJob::run);
        r.begin_frame();
        assert_eq!(r.pending_uploads(), 0);
    }

    /// The per-frame budget spills many medium images to workers.
    #[test]
    fn the_sync_budget_is_per_frame() {
        let mut r = ImageResources::with_async_uploads();
        let thumbs: Vec<_> = (0..8).map(|_| image(64, 64)).collect();
        let shown = thumbs
            .iter()
            .enumerate()
            .filter(|(i, t)| r.image(ImageKey(*i as u64), t).is_some())
            .count();
        assert_eq!(shown as u64, SYNC_TEXELS_PER_FRAME / (64 * 64));
        assert_eq!(r.take_upload_jobs().len(), 8 - shown);
        // Without async uploads everything converts at once.
        let mut sync = ImageResources::default();
        assert!(sync.image(ImageKey(9), &image(600, 400)).is_some());
        assert!(sync.take_upload_jobs().is_empty());
        // Malformed images are remembered as such.
        let bad = Arc::new(ImageData {
            width: 4,
            height: 4,
            rgba: vec![0; 3],
        });
        assert!(r.image(ImageKey(10), &bad).is_none());
        assert!(r.image(ImageKey(10), &bad).is_none());
        assert!(r.take_upload_jobs().is_empty());
    }
}
