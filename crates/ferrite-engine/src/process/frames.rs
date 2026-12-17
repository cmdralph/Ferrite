//! Frames across the process boundary: which fonts and images the browser
//! already has, and how it checks what a renderer sends.
//!
//! A frame is a display list, and a display list refers to fonts and images
//! by ids that only mean something inside the process that made them:
//!
//! - **Fonts.** Both processes have their own text system, and both number
//!   their fonts from about 0, so an id taken over unchanged would be valid
//!   and name another face. The renderer announces each face once
//!   ([`FrameMessage::Font`]: a recipe that finds the face again, and what it
//!   must look like, see [`ferrite_gfx::find_announced`]). The browser finds
//!   the face in its own text system and keeps a table from the renderer's
//!   id to its own; [`FrameDecoder`] rewrites every font id of a frame
//!   through it. A run whose font has no verified entry is dropped and
//!   reported to the compat log: the page shows without that text, and the
//!   renderer is not ended for a font the browser could not find (web fonts
//!   have no recipe, for one).
//! - **Images.** Pixels cross once ([`FrameMessage::Image`]) and are named by
//!   a number after that. The encoder identifies an image by its `Arc`, not by
//!   its [`ImageKey`] (a hash of the URL: after a reload the same key can
//!   carry other pixels), and keeps a `Weak`, which also keeps the address
//!   from being reused by another image while the entry exists. The decoder
//!   hands out the same `Arc<ImageData>` in every frame that uses an image,
//!   because the GPUI backend recognises an upload by its pointer.
//!
//! Everything [`FrameDecoder`] reads is hostile: counts, sizes and ids are
//! checked against [`FrameLimits`] before they cost anything, and the display
//! list itself goes through [`DisplayList::validate_untrusted`]. The caller
//! should decode inside [`ferrite_gfx::CompatLog::scope`], so that what is
//! dropped shows on `ferrite://compat`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Weak};

use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::text::{MAX_RECIPE_FAMILY_NAME, MAX_RECIPE_TEXT, MAX_SAMPLE_GLYPHS};
use ferrite_gfx::{
    FamilyName, FontAnnouncement, FontId, FontRecipe, ImageData, ImageKey, Point, Rect,
    TextMeasurer, find_announced,
};
use ferrite_paint::{DisplayItem, DisplayList, ValidationError};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::messages::Frame;

/// Fonts one renderer may announce.
pub(crate) const MAX_FONTS: usize = 4096;
/// Bytes of pixels the browser holds for one renderer.
pub(crate) const MAX_IMAGE_BYTES: u64 = 2 << 30;
/// Bytes of images that the encoder keeps known to the browser although the
/// current frame does not use them, while the engine still holds them.
pub(crate) const RETAINED_IMAGE_BYTES: usize = 64 << 20;
/// A frame with more damage rectangles than this is taken to damage
/// everything.
const MAX_DAMAGE_RECTS: usize = 4096;
/// How many fonts deep a recipe may build on other fonts' recipes.
const MAX_RECIPE_DEPTH: usize = 8;

/// One step of getting a frame across, in the order it must be handled.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum FrameMessage {
    /// A face the browser lacks. `font` is the renderer's id; a fallback
    /// recipe names its base by the renderer's id too, and the base is
    /// always announced first.
    Font(FontAnnouncement),
    /// Pixels, to be named `id` from now on.
    Image {
        id: u64,
        width: u32,
        height: u32,
        rgba: Pixels,
    },
    /// The renderer no longer refers to this image.
    ReleaseImage(u64),
    Frame(WireFrame),
}

/// Image pixels as one byte string. When the renderer encodes, the pixels
/// are borrowed from the image through its `Arc`: they are copied once, into
/// the message buffer. A decoded message always holds them owned.
pub(crate) enum Pixels {
    Shared(Arc<ImageData>),
    Owned(Vec<u8>),
}

impl Pixels {
    fn bytes(&self) -> &[u8] {
        match self {
            Pixels::Shared(image) => &image.rgba,
            Pixels::Owned(bytes) => bytes,
        }
    }
}

impl fmt::Debug for Pixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pixels({} bytes)", self.bytes().len())
    }
}

impl Serialize for Pixels {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ferrite_gfx::image::bytes::serialize(self.bytes(), serializer)
    }
}

impl<'de> Deserialize<'de> for Pixels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ferrite_gfx::image::bytes::deserialize(deserializer).map(Pixels::Owned)
    }
}

/// A frame as it crosses: the display list without pixels (its image table
/// does not serialize), which image each key means, damage, epoch and scroll.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WireFrame {
    #[serde(with = "shared_list")]
    list: Arc<DisplayList>,
    /// `(key in the list, image id)`.
    images: Vec<(ImageKey, u64)>,
    damage: Option<Vec<Rect>>,
    epoch: u64,
    scroll: Point,
}

/// A shared display list goes over the wire without being copied first.
mod shared_list {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        list: &Arc<DisplayList>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        list.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<DisplayList>, D::Error> {
        DisplayList::deserialize(deserializer).map(Arc::new)
    }
}

/// An image the encoder has sent and the browser may still hold.
struct SentImage {
    id: u64,
    /// Alive while the engine (or a queued frame) holds the image. Also pins
    /// the allocation, so the address that identifies the entry is never
    /// reused for another image while the entry exists.
    weak: Weak<ImageData>,
    bytes: usize,
    /// The `encode` call that last used the image.
    used: u64,
}

/// The renderer's side: turns frames into the messages that bring them across
/// (see the module docs). Lives on the writer thread, where the bytes are
/// written, because a queued frame can be replaced by a newer one before it
/// is sent: what the browser has is only what was encoded.
pub(crate) struct FrameEncoder {
    text: Arc<dyn TextMeasurer>,
    /// Fonts seen in a frame: `true` when the browser was sent a recipe,
    /// `false` when there is none (runs in it are dropped by the browser).
    fonts: HashMap<FontId, bool>,
    announced: usize,
    /// Sent images by the address of their `ImageData`.
    images: HashMap<usize, SentImage>,
    /// Bytes of all entries of `images`.
    held: usize,
    /// Of the `held` bytes, how many the current frame does not use may stay.
    retain: usize,
    next_image: u64,
    calls: u64,
}

impl FrameEncoder {
    pub fn new(text: Arc<dyn TextMeasurer>) -> Self {
        Self {
            text,
            fonts: HashMap::new(),
            announced: 0,
            images: HashMap::new(),
            held: 0,
            retain: RETAINED_IMAGE_BYTES,
            next_image: 0,
            calls: 0,
        }
    }

    /// The messages that bring `frame` across, in order: fonts and images the
    /// browser lacks, then the frame; releases of images that are gone.
    /// Frames that are never encoded cost nothing: only what is encoded is
    /// remembered as sent.
    pub fn encode(&mut self, frame: &Frame, out: &mut Vec<FrameMessage>) {
        self.calls += 1;
        let list = &frame.display_list;

        // Fonts, in the order the frame meets them.
        let mut last = None;
        let mut unseen = Vec::new();
        list.for_each_font(|font| {
            if last != Some(font) {
                last = Some(font);
                if !self.fonts.contains_key(&font) {
                    unseen.push(font);
                }
            }
        });
        for font in unseen {
            self.announce(font, 0, out);
        }

        // Images.
        let mut images = Vec::with_capacity(list.images.len());
        for (&key, image) in &list.images {
            let address = Arc::as_ptr(image) as usize;
            if let Some(sent) = self.images.get_mut(&address) {
                sent.used = self.calls;
                images.push((key, sent.id));
                continue;
            }
            let bytes = image.rgba.len();
            if (self.held + bytes) as u64 > MAX_IMAGE_BYTES {
                report(
                    CompatArea::Image,
                    "images over the limit for one tab",
                    "an image was left out of the frame",
                );
                continue;
            }
            let id = self.next_image;
            self.next_image += 1;
            out.push(FrameMessage::Image {
                id,
                width: image.width,
                height: image.height,
                rgba: Pixels::Shared(Arc::clone(image)),
            });
            self.images.insert(
                address,
                SentImage {
                    id,
                    weak: Arc::downgrade(image),
                    bytes,
                    used: self.calls,
                },
            );
            self.held += bytes;
            images.push((key, id));
        }

        out.push(FrameMessage::Frame(WireFrame {
            list: Arc::clone(list),
            images,
            damage: frame.damage.clone(),
            epoch: frame.epoch,
            scroll: frame.scroll,
        }));

        self.release_unused(out);
    }

    /// Announce `font` (after the font its recipe builds on). Returns whether
    /// the browser has a recipe for it.
    fn announce(&mut self, font: FontId, depth: usize, out: &mut Vec<FrameMessage>) -> bool {
        if let Some(&sent) = self.fonts.get(&font) {
            return sent;
        }
        let sent = self.try_announce(font, depth, out);
        self.fonts.insert(font, sent);
        sent
    }

    fn try_announce(&mut self, font: FontId, depth: usize, out: &mut Vec<FrameMessage>) -> bool {
        if self.announced >= MAX_FONTS || depth > MAX_RECIPE_DEPTH {
            return false;
        }
        let Some(announcement) = self.text.announce(font) else {
            return false;
        };
        if announcement.font != font || !within_recipe_limits(&announcement, MAX_RECIPE_TEXT) {
            return false;
        }
        if let FontRecipe::Fallback { base, .. } = announcement.recipe
            && !self.announce(base, depth + 1, out)
        {
            return false;
        }
        self.announced += 1;
        out.push(FrameMessage::Font(announcement));
        true
    }

    /// Release the images the engine let go of, and, when the ones the
    /// current frame does not use but the engine still holds exceed the
    /// budget, the least recently used of them.
    fn release_unused(&mut self, out: &mut Vec<FrameMessage>) {
        let calls = self.calls;
        let mut idle = 0usize;
        self.images.retain(|_, sent| {
            if sent.used != calls && sent.weak.strong_count() == 0 {
                out.push(FrameMessage::ReleaseImage(sent.id));
                self.held -= sent.bytes;
                false
            } else {
                if sent.used != calls {
                    idle += sent.bytes;
                }
                true
            }
        });
        if idle <= self.retain {
            return;
        }
        let mut oldest: Vec<(u64, usize, usize)> = self
            .images
            .iter()
            .filter(|(_, sent)| sent.used != calls)
            .map(|(&address, sent)| (sent.used, sent.bytes, address))
            .collect();
        oldest.sort_unstable();
        for (_, bytes, address) in oldest {
            if idle <= self.retain {
                break;
            }
            if let Some(sent) = self.images.remove(&address) {
                out.push(FrameMessage::ReleaseImage(sent.id));
            }
            idle -= bytes;
            self.held -= bytes;
        }
    }
}

/// Whether the recipe and sample of `a` are within what [`FrameDecoder`]
/// accepts.
fn within_recipe_limits(a: &FontAnnouncement, max_text: usize) -> bool {
    a.sample.len() <= MAX_SAMPLE_GLYPHS
        && match &a.recipe {
            FontRecipe::Descriptor(desc) => match desc.families.as_slice() {
                [FamilyName::Named(name)] => name.len() <= MAX_RECIPE_FAMILY_NAME,
                [FamilyName::Generic(_)] => true,
                _ => false,
            },
            FontRecipe::Fallback { text, .. } => !text.is_empty() && text.len() <= max_text,
        }
}

/// What the browser accepts from one renderer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameLimits {
    pub max_fonts: usize,
    /// Bytes of UTF-8 in a fallback recipe.
    pub max_recipe_text: usize,
    /// Bytes of pixels held at once.
    pub max_image_bytes: u64,
}

impl Default for FrameLimits {
    fn default() -> Self {
        Self {
            max_fonts: MAX_FONTS,
            max_recipe_text: MAX_RECIPE_TEXT,
            max_image_bytes: MAX_IMAGE_BYTES,
        }
    }
}

/// A renderer sent something that no honest renderer sends. The browser ends
/// it.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FrameError {
    #[error("font {0} announced twice")]
    DuplicateFont(u32),
    #[error("more than {0} fonts announced")]
    TooManyFonts(usize),
    #[error("the recipe of font {0} is over the limits")]
    BadRecipe(u32),
    #[error("the recipe of font {0} builds on font {1}, which is not announced")]
    UnknownBase(u32, u32),
    #[error("image {0} announced twice")]
    DuplicateImage(u64),
    #[error("image {0} is not announced")]
    UnknownImage(u64),
    #[error("image {id}: {len} bytes of pixels do not fill {width}x{height}")]
    BadImage {
        id: u64,
        width: u32,
        height: u32,
        len: usize,
    },
    #[error("more than {0} bytes of images")]
    TooMuchImageData(u64),
    #[error("image key {0:?} appears twice in one frame")]
    DuplicateImageKey(ImageKey),
    #[error("scroll or damage is not finite")]
    NonFinite,
    #[error("invalid display list: {0}")]
    Invalid(#[from] ValidationError),
}

/// The browser's side: rebuilds frames from messages, in the browser's own
/// font ids and with images shared across frames (see the module docs).
pub(crate) struct FrameDecoder {
    text: Arc<dyn TextMeasurer>,
    limits: FrameLimits,
    /// The renderer's id to the browser's face; `None` when the browser could
    /// not find the face (its runs are dropped).
    fonts: HashMap<u32, Option<FontId>>,
    images: HashMap<u64, Arc<ImageData>>,
    image_bytes: u64,
    dropped_runs: u64,
}

impl FrameDecoder {
    pub fn new(text: Arc<dyn TextMeasurer>, limits: FrameLimits) -> Self {
        Self {
            text,
            limits,
            fonts: HashMap::new(),
            images: HashMap::new(),
            image_bytes: 0,
            dropped_runs: 0,
        }
    }

    /// Glyph runs dropped so far because their font could not be found.
    pub fn dropped_runs(&self) -> u64 {
        self.dropped_runs
    }

    /// Handle one message: `Some` for a frame, `None` for a font or image
    /// that a later frame needs. An error means the renderer is not honest.
    pub fn decode(&mut self, message: FrameMessage) -> Result<Option<Frame>, FrameError> {
        match message {
            FrameMessage::Font(announcement) => self.font(announcement).map(|()| None),
            FrameMessage::Image {
                id,
                width,
                height,
                rgba,
            } => self.image(id, width, height, rgba).map(|()| None),
            FrameMessage::ReleaseImage(id) => {
                let image = self
                    .images
                    .remove(&id)
                    .ok_or(FrameError::UnknownImage(id))?;
                self.image_bytes -= image.rgba.len() as u64;
                Ok(None)
            }
            FrameMessage::Frame(frame) => self.frame(frame).map(Some),
        }
    }

    fn font(&mut self, mut a: FontAnnouncement) -> Result<(), FrameError> {
        let wire = a.font.0;
        if self.fonts.contains_key(&wire) {
            return Err(FrameError::DuplicateFont(wire));
        }
        if self.fonts.len() >= self.limits.max_fonts {
            return Err(FrameError::TooManyFonts(self.limits.max_fonts));
        }
        if !within_recipe_limits(&a, self.limits.max_recipe_text) {
            return Err(FrameError::BadRecipe(wire));
        }
        // A recipe in another face needs that face as the browser knows it.
        let base_found = match &mut a.recipe {
            FontRecipe::Fallback { base, .. } => match self.fonts.get(&base.0).copied() {
                None => return Err(FrameError::UnknownBase(wire, base.0)),
                Some(None) => false,
                Some(Some(local)) => {
                    *base = local;
                    true
                }
            },
            FontRecipe::Descriptor(_) => true,
        };
        let local = if base_found {
            find_announced(&*self.text, &a)
        } else {
            None
        };
        if local.is_none() {
            report(
                CompatArea::Font,
                "font of the page not found in the browser",
                &format!("{:?}", a.recipe),
            );
        }
        self.fonts.insert(wire, local);
        Ok(())
    }

    fn image(&mut self, id: u64, width: u32, height: u32, rgba: Pixels) -> Result<(), FrameError> {
        if self.images.contains_key(&id) {
            return Err(FrameError::DuplicateImage(id));
        }
        let pixels = match rgba {
            Pixels::Owned(bytes) => bytes,
            Pixels::Shared(image) => image.rgba.clone(),
        };
        let len = pixels.len();
        if self.image_bytes.saturating_add(len as u64) > self.limits.max_image_bytes {
            return Err(FrameError::TooMuchImageData(self.limits.max_image_bytes));
        }
        let image = ImageData::new(width, height, pixels).ok_or(FrameError::BadImage {
            id,
            width,
            height,
            len,
        })?;
        self.image_bytes += len as u64;
        self.images.insert(id, Arc::new(image));
        Ok(())
    }

    fn frame(&mut self, wire: WireFrame) -> Result<Frame, FrameError> {
        let WireFrame {
            list,
            images,
            damage,
            epoch,
            scroll,
        } = wire;
        let finite = |r: &Rect| r.is_finite();
        if !(scroll.x.is_finite() && scroll.y.is_finite())
            || damage.as_ref().is_some_and(|d| !d.iter().all(finite))
        {
            return Err(FrameError::NonFinite);
        }
        // Too much damage to merge or paint piecewise: everything.
        let damage = damage.filter(|d| d.len() <= MAX_DAMAGE_RECTS);

        let mut list = Arc::try_unwrap(list).unwrap_or_else(|shared| (*shared).clone());

        // Fonts: the browser's ids; runs it has no face for go.
        let fonts = &self.fonts;
        let mut dropped = 0u64;
        let mut last: Option<(FontId, Option<FontId>)> = None;
        list.retain_map_fonts(|font| {
            let local = match last {
                Some((seen, local)) if seen == font => local,
                _ => {
                    let local = fonts.get(&font.0).copied().flatten();
                    last = Some((font, local));
                    local
                }
            };
            dropped += u64::from(local.is_none());
            local
        });
        if dropped > 0 {
            self.dropped_runs = self.dropped_runs.saturating_add(dropped);
            report(
                CompatArea::Font,
                "text dropped: its font was not found in the browser",
                &format!("{dropped} glyph runs in one frame"),
            );
        }

        // Images: the shared pixels, by the keys the list uses.
        let DisplayList {
            items,
            images: table,
            ..
        } = &mut list;
        for (key, id) in images {
            let image = self.images.get(&id).ok_or(FrameError::UnknownImage(id))?;
            if table.insert(key, Arc::clone(image)).is_some() {
                return Err(FrameError::DuplicateImageKey(key));
            }
        }
        // An image the renderer did not send is not drawn.
        items.retain(|item| match item {
            DisplayItem::Image { image, .. } => table.contains_key(image),
            _ => true,
        });

        list.validate_untrusted()?;
        Ok(Frame {
            display_list: Arc::new(list),
            damage,
            epoch,
            scroll,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ferrite_gfx::test_font::AhemFont;
    use ferrite_gfx::text::{METRICS_SIZE, sample_glyphs};
    use ferrite_gfx::{Color, CornerRadii, FontDescriptor, FontMetrics, GlyphId, ShapedText, Size};
    use ferrite_paint::display_list::MAX_NESTING;
    use ferrite_paint::{Glyph, GlyphRun};

    use super::*;

    /// A text system with two faces: `base` (the answer to every
    /// descriptor) and `other`, which Han characters fall back to. Ids are
    /// the caller's choice, so two of them number the same faces differently,
    /// as two real text systems do.
    struct Faces {
        base: u32,
        other: u32,
    }

    impl TextMeasurer for Faces {
        fn resolve_font(&self, _desc: &FontDescriptor) -> FontId {
            FontId(self.base)
        }

        fn metrics(&self, font: FontId, size: f32) -> FontMetrics {
            let mut m = AhemFont.metrics(font, size);
            if font.0 == self.other {
                m.ascent *= 1.25;
            }
            m
        }

        fn shape(&self, text: &str, font: FontId, size: f32) -> ShapedText {
            let mut shaped = AhemFont.shape(text, font, size);
            for (glyph, c) in shaped.glyphs.iter_mut().zip(text.chars()) {
                if c as u32 >= 0x4E00 {
                    glyph.font = FontId(self.other);
                    glyph.id = GlyphId(c as u32 + 1);
                }
            }
            shaped
        }

        fn announce(&self, font: FontId) -> Option<FontAnnouncement> {
            let recipe = if font.0 == self.base {
                FontRecipe::Descriptor(FontDescriptor::default())
            } else if font.0 == self.other {
                FontRecipe::Fallback {
                    base: FontId(self.base),
                    text: "\u{6f22}".into(),
                }
            } else {
                return None;
            };
            Some(FontAnnouncement {
                font,
                metrics: self.metrics(font, METRICS_SIZE),
                sample: sample_glyphs(self, &recipe, font),
                recipe,
            })
        }
    }

    const RENDERER: Faces = Faces { base: 3, other: 4 };
    const BROWSER: Faces = Faces {
        base: 100,
        other: 205,
    };

    fn encoder() -> FrameEncoder {
        FrameEncoder::new(Arc::new(RENDERER))
    }

    fn decoder() -> FrameDecoder {
        FrameDecoder::new(Arc::new(BROWSER), FrameLimits::default())
    }

    fn run(font: u32, text: &str) -> GlyphRun {
        GlyphRun {
            font: FontId(font),
            size: 16.0,
            color: Color::BLACK,
            glyphs: text
                .chars()
                .enumerate()
                .map(|(i, c)| Glyph {
                    id: GlyphId(c as u32),
                    origin: Point::new(i as f32 * 16.0, 16.0),
                })
                .collect(),
            bounds: Rect::new(0.0, 0.0, 16.0 * text.chars().count() as f32, 20.0),
            is_color: false,
        }
    }

    fn image_item(key: u64) -> DisplayItem {
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            clip: Rect::new(0.0, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            image: ImageKey(key),
            rendering: ferrite_paint::display_list::ImageRendering::Auto,
        }
    }

    fn pixels(width: u32, height: u32, value: u8) -> Arc<ImageData> {
        let rgba = vec![value; width as usize * height as usize * 4];
        Arc::new(ImageData::new(width, height, rgba).expect("a consistent image"))
    }

    fn frame(items: Vec<DisplayItem>, images: &[(u64, &Arc<ImageData>)], epoch: u64) -> Frame {
        let mut list = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        list.items = items;
        for (key, image) in images {
            list.images.insert(ImageKey(*key), Arc::clone(image));
        }
        Frame {
            display_list: Arc::new(list),
            damage: None,
            epoch,
            scroll: Point::ZERO,
        }
    }

    /// What the pipe does to messages: they go through the real format.
    fn ship(messages: Vec<FrameMessage>) -> Vec<FrameMessage> {
        messages
            .iter()
            .map(|m| {
                let bytes = ferrite_ipc::to_bytes(m).expect("encodes");
                ferrite_ipc::from_bytes(&bytes).expect("decodes")
            })
            .collect()
    }

    fn encode(enc: &mut FrameEncoder, frame: &Frame) -> Vec<FrameMessage> {
        let mut out = Vec::new();
        enc.encode(frame, &mut out);
        ship(out)
    }

    /// Feed all messages; the frames that come out.
    fn decode(dec: &mut FrameDecoder, messages: Vec<FrameMessage>) -> Vec<Frame> {
        let mut frames = Vec::new();
        for message in messages {
            if let Some(f) = dec.decode(message).expect("an honest renderer") {
                frames.push(f);
            }
        }
        frames
    }

    fn kinds(messages: &[FrameMessage]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|m| match m {
                FrameMessage::Font(_) => "font",
                FrameMessage::Image { .. } => "image",
                FrameMessage::ReleaseImage(_) => "release",
                FrameMessage::Frame(_) => "frame",
            })
            .collect()
    }

    fn fonts_of(frame: &Frame) -> Vec<u32> {
        let mut fonts = Vec::new();
        frame.display_list.for_each_font(|f| fonts.push(f.0));
        fonts
    }

    #[test]
    fn fonts_are_renumbered_and_announced_once() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let items = vec![
            DisplayItem::Text(run(3, "Hello")),
            DisplayItem::Text(run(4, "\u{6f22}\u{5b57}")),
            DisplayItem::Text(run(3, "again")),
        ];
        let first = encode(&mut enc, &frame(items.clone(), &[], 1));
        // The base is announced before the fallback that builds on it.
        assert_eq!(kinds(&first), ["font", "font", "frame"]);
        let FrameMessage::Font(base) = &first[0] else {
            panic!("no font first")
        };
        assert_eq!(base.font, FontId(3));
        let frames = decode(&mut dec, first);
        assert_eq!(fonts_of(&frames[0]), [100, 205, 100]);
        // Glyphs are the renderer's, only the font ids are the browser's.
        assert_eq!(frames[0].display_list.items.len(), 3);

        let second = encode(&mut enc, &frame(items, &[], 2));
        assert_eq!(kinds(&second), ["frame"], "fonts are announced once");
        assert_eq!(fonts_of(&decode(&mut dec, second)[0]), [100, 205, 100]);
        assert_eq!(dec.dropped_runs(), 0);
    }

    #[test]
    fn a_fallback_whose_base_is_not_used_still_brings_the_base() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let first = encode(
            &mut enc,
            &frame(vec![DisplayItem::Text(run(4, "\u{6f22}"))], &[], 1),
        );
        assert_eq!(kinds(&first), ["font", "font", "frame"]);
        assert_eq!(fonts_of(&decode(&mut dec, first)[0]), [205]);
    }

    #[test]
    fn runs_in_fonts_without_a_recipe_are_dropped_not_fatal() {
        let (mut enc, mut dec) = (encoder(), decoder());
        // Font 77 is not one the renderer can announce (a web font).
        let items = vec![
            DisplayItem::Text(run(3, "kept")),
            DisplayItem::Text(run(77, "gone")),
            DisplayItem::PushTextClip {
                runs: vec![run(77, "gone"), run(3, "kept")],
                bounds: Rect::new(0.0, 0.0, 50.0, 20.0),
            },
            DisplayItem::PopClip,
            DisplayItem::Text(run(u32::MAX, "unresolvable")),
        ];
        let messages = encode(&mut enc, &frame(items, &[], 1));
        assert_eq!(kinds(&messages), ["font", "frame"]);
        let frames = decode(&mut dec, messages);
        let list = &frames[0].display_list;
        assert_eq!(fonts_of(&frames[0]), [100, 100]);
        assert_eq!(list.items.len(), 3, "the text clip stays, balanced");
        assert_eq!(dec.dropped_runs(), 3);
        assert!(list.validate_untrusted().is_ok());
    }

    #[test]
    fn a_font_the_browser_cannot_find_drops_its_runs() {
        let mut dec = FrameDecoder::new(
            Arc::new(Faces {
                base: 100,
                other: 205,
            }),
            FrameLimits::default(),
        );
        let mut enc = encoder();
        let mut messages = encode(
            &mut enc,
            &frame(vec![DisplayItem::Text(run(3, "x"))], &[], 1),
        );
        // This browser's base face looks different: the announcement is not
        // accepted, whatever the id.
        let FrameMessage::Font(a) = &mut messages[0] else {
            panic!("no font")
        };
        a.metrics.ascent += 3.0;
        let frames = decode(&mut dec, messages);
        assert!(frames[0].display_list.items.is_empty());
        assert_eq!(dec.dropped_runs(), 1);
    }

    #[test]
    fn images_cross_once_and_are_resent_when_the_pixels_change() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let a = pixels(2, 2, 7);
        let list = || vec![image_item(1)];

        let first = encode(&mut enc, &frame(list(), &[(1, &a)], 1));
        assert_eq!(kinds(&first), ["image", "frame"]);
        let f1 = decode(&mut dec, first).remove(0);

        let second = encode(&mut enc, &frame(list(), &[(1, &a)], 2));
        assert_eq!(kinds(&second), ["frame"], "the same Arc is not sent again");
        let f2 = decode(&mut dec, second).remove(0);
        assert!(
            Arc::ptr_eq(
                &f1.display_list.images[&ImageKey(1)],
                &f2.display_list.images[&ImageKey(1)]
            ),
            "the decoder hands out one Arc across frames"
        );
        assert_eq!(f1.display_list.images[&ImageKey(1)].rgba, a.rgba);

        // A reload: the same key, other pixels.
        let b = pixels(2, 2, 9);
        let third = encode(&mut enc, &frame(list(), &[(1, &b)], 3));
        assert_eq!(kinds(&third), ["image", "frame"]);
        let f3 = decode(&mut dec, third).remove(0);
        assert_eq!(f3.display_list.images[&ImageKey(1)].rgba, b.rgba);
        assert!(!Arc::ptr_eq(
            &f1.display_list.images[&ImageKey(1)],
            &f3.display_list.images[&ImageKey(1)]
        ));
    }

    #[test]
    fn images_stay_known_while_the_engine_holds_them_and_go_after() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let a = pixels(2, 2, 1);
        let m = encode(&mut enc, &frame(vec![image_item(1)], &[(1, &a)], 1));
        decode(&mut dec, m);

        // The page no longer shows it; the engine's cache still holds it.
        let m = encode(&mut enc, &frame(vec![], &[], 2));
        assert_eq!(kinds(&m), ["frame"]);
        decode(&mut dec, m);
        // It comes back without crossing again.
        let m = encode(&mut enc, &frame(vec![image_item(1)], &[(1, &a)], 3));
        assert_eq!(kinds(&m), ["frame"]);
        decode(&mut dec, m);

        // Now the engine lets go of it.
        let m = encode(&mut enc, &frame(vec![], &[], 4));
        assert_eq!(kinds(&m), ["frame"]);
        decode(&mut dec, m);
        drop(a);
        let m = encode(&mut enc, &frame(vec![], &[], 5));
        assert_eq!(kinds(&m), ["frame", "release"]);
        decode(&mut dec, m);
        assert_eq!(dec.image_bytes, 0);
        // And nothing is released twice.
        let m = encode(&mut enc, &frame(vec![], &[], 6));
        assert_eq!(kinds(&m), ["frame"]);
    }

    #[test]
    fn idle_images_over_the_budget_go_least_recently_used_first() {
        let mut enc = encoder();
        enc.retain = 100; // bytes; an image of 4 pixels is 16
        let held: Vec<_> = (0..10).map(|i| pixels(2, 2, i)).collect();
        let mut dec = decoder();
        // One image per frame, 10 frames: each is sent, the oldest idle ones
        // beyond 100 bytes are released as the budget fills.
        let mut released = Vec::new();
        for (i, image) in held.iter().enumerate() {
            let m = encode(
                &mut enc,
                &frame(vec![image_item(1)], &[(1, image)], i as u64),
            );
            for message in &m {
                if let FrameMessage::ReleaseImage(id) = message {
                    released.push(*id);
                }
            }
            decode(&mut dec, m);
        }
        // Idle images: at most 100 / 16 = 6 stay.
        assert_eq!(released, [0, 1, 2], "oldest first, 6 idle remain");
        assert_eq!(dec.images.len(), 7, "6 idle and the one in use");
        // The current frame's images are always kept, even over the budget.
        enc.retain = 0;
        let m = encode(&mut enc, &frame(vec![image_item(1)], &[(1, &held[9])], 99));
        assert!(kinds(&m).iter().all(|k| *k != "image"));
        assert_eq!(
            m.iter()
                .filter(|m| matches!(m, FrameMessage::ReleaseImage(_)))
                .count(),
            6
        );
        decode(&mut dec, m);
        assert_eq!(dec.images.len(), 1);
        // An image released early comes back, and crosses again.
        let m = encode(&mut enc, &frame(vec![image_item(1)], &[(1, &held[3])], 100));
        assert_eq!(kinds(&m)[0], "image");
        assert_eq!(RETAINED_IMAGE_BYTES, 64 << 20);
    }

    #[test]
    fn a_frame_the_caller_skips_loses_nothing() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let (a, b) = (pixels(2, 2, 1), pixels(2, 2, 2));
        let items = || {
            vec![
                DisplayItem::Text(run(3, "text")),
                image_item(1),
                image_item(2),
            ]
        };
        // Frame 1 is encoded; the writer replaced frame 2 by frame 3 before
        // encoding it, so frame 2 is never encoded.
        let m1 = encode(&mut enc, &frame(items(), &[(1, &a)], 1));
        decode(&mut dec, m1);
        let m3 = encode(&mut enc, &frame(items(), &[(1, &a), (2, &b)], 3));
        assert_eq!(kinds(&m3), ["image", "frame"], "only the new image crosses");
        let f3 = decode(&mut dec, m3).remove(0);
        assert_eq!(f3.epoch, 3);
        assert_eq!(f3.display_list.images.len(), 2);
        assert_eq!(f3.display_list.items.len(), 3);

        // The browser side may also skip showing a decoded frame.
        let m4 = encode(&mut enc, &frame(items(), &[(1, &a), (2, &b)], 4));
        let m5 = encode(&mut enc, &frame(items(), &[(1, &a), (2, &b)], 5));
        let _unshown = decode(&mut dec, m4);
        let f5 = decode(&mut dec, m5).remove(0);
        assert_eq!(f5.display_list.images.len(), 2);
    }

    #[test]
    fn damage_scroll_and_epoch_cross() {
        let (mut enc, mut dec) = (encoder(), decoder());
        let mut f = frame(vec![], &[], 41);
        f.damage = Some(vec![Rect::new(1.0, 2.0, 3.0, 4.0)]);
        f.scroll = Point::new(5.0, 6.0);
        let out = decode(&mut dec, encode(&mut enc, &f));
        assert_eq!(out[0].epoch, 41);
        assert_eq!(out[0].damage, f.damage);
        assert_eq!(out[0].scroll, f.scroll);
        assert_eq!(out[0].display_list.canvas_size, f.display_list.canvas_size);
    }

    #[test]
    fn pixels_cross_as_one_byte_string() {
        let mut enc = encoder();
        let a = pixels(64, 64, 5);
        let m = encode(&mut enc, &frame(vec![image_item(1)], &[(1, &a)], 1));
        let FrameMessage::Image { rgba, .. } = &m[0] else {
            panic!("no image")
        };
        assert!(matches!(rgba, Pixels::Owned(bytes) if bytes.len() == 64 * 64 * 4));
        let bytes = ferrite_ipc::to_bytes(&m[0]).expect("encodes");
        assert!(bytes.len() < 64 * 64 * 4 + 16, "{} bytes", bytes.len());
    }

    // --- hostile renderers ---

    fn announce(font: u32, recipe: FontRecipe) -> FontAnnouncement {
        RENDERER
            .announce(FontId(3))
            .map(|a| FontAnnouncement {
                font: FontId(font),
                recipe,
                ..a
            })
            .expect("announcement")
    }

    fn descriptor() -> FontRecipe {
        FontRecipe::Descriptor(FontDescriptor::default())
    }

    #[test]
    fn duplicate_and_excess_fonts_are_errors() {
        let mut dec = decoder();
        dec.decode(FrameMessage::Font(announce(3, descriptor())))
            .expect("first");
        assert!(matches!(
            dec.decode(FrameMessage::Font(announce(3, descriptor()))),
            Err(FrameError::DuplicateFont(3))
        ));

        let mut dec = FrameDecoder::new(
            Arc::new(BROWSER),
            FrameLimits {
                max_fonts: 2,
                ..FrameLimits::default()
            },
        );
        for id in [10, 11] {
            dec.decode(FrameMessage::Font(announce(id, descriptor())))
                .expect("within the limit");
        }
        assert!(matches!(
            dec.decode(FrameMessage::Font(announce(12, descriptor()))),
            Err(FrameError::TooManyFonts(2))
        ));
    }

    #[test]
    fn recipes_over_the_limits_are_errors() {
        let mut dec = decoder();
        dec.decode(FrameMessage::Font(announce(3, descriptor())))
            .expect("base");
        let fallback = |text: String| FontRecipe::Fallback {
            base: FontId(3),
            text,
        };
        for bad in [
            fallback("x".repeat(65)),
            fallback(String::new()),
            FontRecipe::Descriptor(FontDescriptor {
                families: (0..1000)
                    .map(|i| FamilyName::Named(i.to_string()))
                    .collect(),
                ..FontDescriptor::default()
            }),
            FontRecipe::Descriptor(FontDescriptor {
                families: vec![FamilyName::Named("n".repeat(300))],
                ..FontDescriptor::default()
            }),
            FontRecipe::Descriptor(FontDescriptor {
                families: Vec::new(),
                ..FontDescriptor::default()
            }),
        ] {
            assert!(
                matches!(
                    dec.decode(FrameMessage::Font(announce(9, bad))),
                    Err(FrameError::BadRecipe(9))
                ),
                "recipe accepted"
            );
        }
        let mut long_sample = announce(9, descriptor());
        long_sample.sample = vec![GlyphId(1); MAX_SAMPLE_GLYPHS + 1];
        assert!(matches!(
            dec.decode(FrameMessage::Font(long_sample)),
            Err(FrameError::BadRecipe(9))
        ));
        // A recipe on a font that was never announced.
        assert!(matches!(
            dec.decode(FrameMessage::Font(announce(9, fallback("x".into()))))
                .map(|_| ()),
            Ok(())
        ));
        assert!(matches!(
            dec.decode(FrameMessage::Font(announce(
                10,
                FontRecipe::Fallback {
                    base: FontId(50),
                    text: "x".into()
                }
            ))),
            Err(FrameError::UnknownBase(10, 50))
        ));
    }

    #[test]
    fn hostile_images_are_errors() {
        let mut dec = decoder();
        let image = |id, width, height, len| FrameMessage::Image {
            id,
            width,
            height,
            rgba: Pixels::Owned(vec![0; len]),
        };
        dec.decode(image(1, 2, 2, 16)).expect("honest");
        assert!(matches!(
            dec.decode(image(1, 2, 2, 16)),
            Err(FrameError::DuplicateImage(1))
        ));
        for (w, h, len) in [
            (2, 2, 15),
            (2, 2, 17),
            (0, 2, 0),
            (2, 0, 0),
            (u32::MAX, u32::MAX, 16),
        ] {
            assert!(
                matches!(
                    dec.decode(image(2, w, h, len)),
                    Err(FrameError::BadImage { .. })
                ),
                "{w}x{h} with {len} bytes"
            );
        }
        assert!(matches!(
            dec.decode(FrameMessage::ReleaseImage(77)),
            Err(FrameError::UnknownImage(77))
        ));

        let mut small = FrameDecoder::new(
            Arc::new(BROWSER),
            FrameLimits {
                max_image_bytes: 40,
                ..FrameLimits::default()
            },
        );
        small.decode(image(1, 2, 2, 16)).expect("fits");
        small.decode(image(2, 2, 2, 16)).expect("fits");
        assert!(matches!(
            small.decode(image(3, 2, 2, 16)),
            Err(FrameError::TooMuchImageData(40))
        ));
        // Released pixels free the budget.
        small.decode(FrameMessage::ReleaseImage(1)).expect("known");
        small.decode(image(3, 2, 2, 16)).expect("fits again");
    }

    #[test]
    fn pixels_that_do_not_fill_the_image_fail_to_decode() {
        // The check is also made by `ImageData` itself when it is decoded.
        let image = ImageData::new(2, 2, vec![1; 16]).expect("honest");
        let mut bytes = ferrite_ipc::to_bytes(&image).expect("encodes");
        assert_eq!(
            ferrite_ipc::from_bytes::<ImageData>(&bytes).expect("round trip"),
            image
        );
        // Height 2 -> 3: 16 bytes no longer fill it.
        bytes[1] = 3;
        assert!(ferrite_ipc::from_bytes::<ImageData>(&bytes).is_err());
        // Dimensions that would need gigabytes, with a few bytes of pixels.
        let huge = ferrite_ipc::to_bytes(&(u32::MAX, u32::MAX, serde_bytes_like(&[0u8; 4])))
            .expect("encodes");
        assert!(ferrite_ipc::from_bytes::<ImageData>(&huge).is_err());
    }

    /// A tuple field that serializes as a byte string.
    fn serde_bytes_like(bytes: &[u8]) -> impl Serialize + '_ {
        struct Bytes<'a>(&'a [u8]);
        impl Serialize for Bytes<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_bytes(self.0)
            }
        }
        Bytes(bytes)
    }

    /// The wire form of a frame that an honest encoder would not send.
    fn wire(items: Vec<DisplayItem>, images: Vec<(ImageKey, u64)>) -> WireFrame {
        let mut list = DisplayList::new(Size::new(10.0, 10.0), Color::WHITE);
        list.items = items;
        WireFrame {
            list: Arc::new(list),
            images,
            damage: None,
            epoch: 1,
            scroll: Point::ZERO,
        }
    }

    fn rejects(dec: &mut FrameDecoder, frame: WireFrame) -> bool {
        // Through the format: nothing a renderer cannot send.
        let message = FrameMessage::Frame(frame);
        let bytes = ferrite_ipc::to_bytes(&message).expect("encodes");
        match ferrite_ipc::from_bytes::<FrameMessage>(&bytes) {
            Ok(message) => dec.decode(message).is_err(),
            Err(_) => true,
        }
    }

    #[test]
    fn hostile_frames_are_errors() {
        let mut dec = decoder();
        dec.decode(FrameMessage::Image {
            id: 1,
            width: 1,
            height: 1,
            rgba: Pixels::Owned(vec![0; 4]),
        })
        .expect("image");
        let key = ImageKey(5);
        // Honest to start from.
        let honest = wire(vec![image_item(5)], vec![(key, 1)]);
        assert!(!rejects(&mut dec, honest));

        // An image id that was never sent, or already released.
        assert!(rejects(&mut dec, wire(vec![], vec![(key, 2)])));
        // The same key twice.
        assert!(rejects(&mut dec, wire(vec![], vec![(key, 1), (key, 1)])));
        // Unbalanced lists.
        assert!(rejects(&mut dec, wire(vec![DisplayItem::PopClip], vec![])));
        assert!(rejects(
            &mut dec,
            wire(
                vec![DisplayItem::PushClip {
                    rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                    radii: CornerRadii::ZERO,
                }],
                vec![]
            )
        ));
        // Not a number.
        let nan = DisplayItem::Rect {
            rect: Rect::new(f32::NAN, 0.0, 1.0, 1.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        };
        assert!(rejects(&mut dec, wire(vec![nan], vec![])));
        let mut bad_scroll = wire(vec![], vec![]);
        bad_scroll.scroll = Point::new(f32::INFINITY, 0.0);
        assert!(rejects(&mut dec, bad_scroll));
        let mut bad_damage = wire(vec![], vec![]);
        bad_damage.damage = Some(vec![Rect::new(0.0, f32::NAN, 1.0, 1.0)]);
        assert!(rejects(&mut dec, bad_damage));
        // Nested deeper than any page.
        let mut deep = Vec::new();
        for _ in 0..=MAX_NESTING {
            deep.push(DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                radii: CornerRadii::ZERO,
            });
        }
        deep.extend((0..=MAX_NESTING).map(|_| DisplayItem::PopClip));
        assert!(rejects(&mut dec, wire(deep, vec![])));
        // Too much damage is not an error: it means everything.
        let mut crowded = wire(vec![], vec![]);
        crowded.damage = Some(vec![Rect::new(0.0, 0.0, 1.0, 1.0); MAX_DAMAGE_RECTS + 1]);
        let frame = dec
            .decode(FrameMessage::Frame(crowded))
            .expect("fine")
            .expect("frame");
        assert_eq!(frame.damage, None);
    }

    #[test]
    fn an_image_item_without_pixels_is_not_drawn() {
        let mut dec = decoder();
        let f = dec
            .decode(FrameMessage::Frame(wire(
                vec![image_item(9), DisplayItem::Text(run(1, "x"))],
                vec![],
            )))
            .expect("not an error")
            .expect("frame");
        assert!(f.display_list.items.is_empty());
    }

    #[test]
    fn hostile_input_never_panics() {
        // Every prefix and a few corruptions of honest messages.
        let mut enc = encoder();
        let a = pixels(3, 2, 4);
        let messages = {
            let f = frame(
                vec![DisplayItem::Text(run(3, "ab")), image_item(1)],
                &[(1, &a)],
                1,
            );
            let mut out = Vec::new();
            enc.encode(&f, &mut out);
            out
        };
        for message in &messages {
            let bytes = ferrite_ipc::to_bytes(message).expect("encodes");
            for cut in 0..bytes.len() {
                let _ = ferrite_ipc::from_bytes::<FrameMessage>(&bytes[..cut]);
            }
            for i in 0..bytes.len() {
                for flip in [0x01, 0x80, 0xFF] {
                    let mut corrupt = bytes.clone();
                    corrupt[i] ^= flip;
                    let mut dec = decoder();
                    if let Ok(m) = ferrite_ipc::from_bytes::<FrameMessage>(&corrupt) {
                        let _ = dec.decode(m);
                    }
                }
            }
        }
    }

    /// A renderer that sends honest messages with a few random bytes
    /// changed, dropped or repeated (a fixed seed, so the test is
    /// deterministic): nothing panics, and every frame that comes out is one
    /// the compositors may be given: it passes `validate_untrusted`, and its
    /// fonts are the browser's own.
    #[test]
    fn mutated_message_sequences_never_panic_and_only_good_frames_come_out() {
        let a = pixels(3, 2, 4);
        let items = vec![
            DisplayItem::Text(run(3, "ab")),
            DisplayItem::Text(run(4, "\u{6f22}\u{5b57}x")),
            DisplayItem::PushTextClip {
                runs: vec![run(3, "c"), run(4, "\u{6f22}")],
                bounds: Rect::new(0.0, 0.0, 40.0, 20.0),
            },
            image_item(1),
            DisplayItem::PopClip,
            DisplayItem::Rect {
                rect: Rect::new(1.0, 2.0, 30.0, 40.0),
                radii: CornerRadii::ZERO,
                color: Color::WHITE,
            },
        ];
        let mut enc = encoder();
        let mut out = Vec::new();
        enc.encode(&frame(items, &[(1, &a)], 7), &mut out);
        let honest: Vec<Vec<u8>> = out
            .iter()
            .map(|m| ferrite_ipc::to_bytes(m).expect("encodes"))
            .collect();
        assert!(honest.len() >= 4, "two fonts, an image and the frame");

        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
        };
        let mut frames = 0;
        for _ in 0..4_000 {
            let mut messages = honest.clone();
            for _ in 0..=next(3) {
                let which = next(messages.len());
                match next(5) {
                    0 if !messages[which].is_empty() => {
                        let i = next(messages[which].len());
                        messages[which][i] = [0, 1, 0x7f, 0x80, 0xFF][next(5)];
                    }
                    1 if !messages[which].is_empty() => {
                        let i = next(messages[which].len());
                        messages[which][i] ^= 1 << next(8);
                    }
                    2 if !messages[which].is_empty() => {
                        let i = next(messages[which].len());
                        messages[which].remove(i);
                    }
                    3 => {
                        let copy = messages[which].clone();
                        messages.insert(next(messages.len() + 1), copy);
                    }
                    _ => {
                        messages.remove(which);
                        if messages.is_empty() {
                            messages.push(Vec::new());
                        }
                    }
                }
            }
            let mut dec = decoder();
            for bytes in &messages {
                let Ok(message) = ferrite_ipc::from_bytes::<FrameMessage>(bytes) else {
                    continue;
                };
                if let Ok(Some(frame)) = dec.decode(message) {
                    frames += 1;
                    assert!(frame.display_list.validate_untrusted().is_ok());
                    for font in fonts_of(&frame) {
                        assert!(
                            font == BROWSER.base || font == BROWSER.other,
                            "font {font} is not the browser's"
                        );
                    }
                }
            }
        }
        assert!(frames > 100, "only {frames} mutated sequences gave a frame");
    }

    /// 10,000 items, most of them glyph runs: encode and decode of one
    /// realistic large frame. Run in release for the number that matters:
    /// `cargo test --release -p ferrite-engine --lib large_frame -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, run in release"]
    fn large_frame_timing() {
        let mut items = Vec::new();
        let text = "The quick brown fox jumps over the lazy dog, again";
        for i in 0..10_000u32 {
            match i % 10 {
                0 => items.push(DisplayItem::Rect {
                    rect: Rect::new(0.0, i as f32, 300.0, 18.0),
                    radii: CornerRadii::ZERO,
                    color: Color::from_hex_rgb(0xEEEEEE),
                }),
                5 => items.push(DisplayItem::Text(run(
                    4,
                    "\u{6f22}\u{5b57}\u{6f22}\u{5b57}",
                ))),
                _ => items.push(DisplayItem::Text(run(3, text))),
            }
        }
        let image = pixels(64, 64, 3);
        items.push(image_item(1));
        let f = frame(items, &[(1, &image)], 1);
        let mut best = (f64::MAX, f64::MAX, f64::MAX, 0usize);
        for round in 0..12 {
            let mut enc = encoder();
            let mut out = Vec::new();
            let start = Instant::now();
            enc.encode(&f, &mut out);
            let mut wire = Vec::new();
            for m in &out {
                let mut buf = Vec::new();
                ferrite_ipc::to_writer_buf(m, &mut buf).expect("encodes");
                wire.push(buf);
            }
            let encoded = start.elapsed().as_secs_f64() * 1e3;
            let bytes: usize = wire.iter().map(Vec::len).sum();
            let start = Instant::now();
            let messages: Vec<FrameMessage> = wire
                .iter()
                .map(|buf| ferrite_ipc::from_bytes(buf).expect("decodes"))
                .collect();
            let parsed = start.elapsed().as_secs_f64() * 1e3;
            let mut dec = decoder();
            let start = Instant::now();
            let mut frames = 0;
            for m in messages {
                frames += usize::from(dec.decode(m).expect("honest").is_some());
            }
            let checked = start.elapsed().as_secs_f64() * 1e3;
            assert_eq!(frames, 1);
            // The first rounds warm the allocator and the caches.
            if round > 1 && encoded + parsed + checked < best.0 + best.1 + best.2 {
                best = (encoded, parsed, checked, bytes);
            }
        }
        // Steady state: the same frame again, nothing new to announce.
        let mut enc = encoder();
        let mut out = Vec::new();
        enc.encode(&f, &mut out);
        out.clear();
        let start = Instant::now();
        enc.encode(&f, &mut out);
        let again = start.elapsed().as_secs_f64() * 1e3;
        println!(
            "10,000 items, {} KiB on the wire: encode and serialize {:.2} ms, \
             deserialize {:.2} ms, decode and validate {:.2} ms; \
             a repeat frame encodes in {again:.3} ms (before the writer serializes it)",
            best.3 / 1024,
            best.0,
            best.1,
            best.2
        );
    }
}
