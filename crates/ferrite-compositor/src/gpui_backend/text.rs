//! GPUI-backed text services: [`GpuiTextSystem`] implements the engine's
//! [`TextMeasurer`] (font matching, metrics, shaping) and [`GlyphRasterizer`]
//! (glyph bitmaps for the software compositor) on top of GPUI's
//! `PlatformTextSystem` (CoreText on macOS, DirectWrite on Windows,
//! cosmic-text on Linux).
//!
//! # Font ids
//!
//! The adapter wraps the *same* `Arc<dyn PlatformTextSystem>` that the GPUI
//! `App` uses (the binary takes it from `Platform::text_system()` before the
//! platform is handed to `Application::with_platform`). Font ids are therefore
//! mapped by identity: `ferrite_gfx::FontId(gpui_id.0 as u32)`. The ids that
//! layout writes into glyph runs can be passed straight to
//! `Window::paint_glyph`, with no translation table.
//!
//! GPUI's platform text systems index their font tables with the raw id and
//! panic on an id they never issued. Every id this adapter hands out is
//! remembered, and every id that comes back (from layout, from a display
//! list, from a raster request) is checked against that set before it reaches
//! the platform. See [`GpuiTextSystem::gpui_font_id`]. A display list is
//! treated as untrusted input, so an unknown id is dropped and never forwarded.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use ferrite_gfx::text::{MAX_RECIPE_TEXT, METRICS_SIZE, RECIPE_SIZE, sample_glyphs};
use ferrite_gfx::{
    FamilyName, FontAnnouncement, FontDescriptor, FontError, FontId, FontMetrics, FontRecipe,
    FontStretch, FontStyle, FontWeight, GenericFamily, GlyphBitmap, GlyphId, GlyphRasterRequest,
    GlyphRasterizer, ShapedGlyph, ShapedText, TextMeasurer,
};
use gpui::{
    DevicePixels, FontFeatures, FontRun, PlatformTextSystem, RenderGlyphParams,
    SUBPIXEL_VARIANTS_X, SharedString, point, px,
};

/// Highest glyph dilation level GPUI's platform text systems define (macOS
/// uses `level × 0.25` as the font-smoothing luminance).
const MAX_DILATION: u8 = 4;

/// Largest font size (CSS px) the adapter shapes at. Larger requests are
/// clamped. Shaping cost does not depend on size, but platform shapers become
/// numerically unreliable at absurd sizes.
pub const MAX_FONT_SIZE: f32 = 10_000.0;

/// Largest em size in *device* pixels that the adapter rasterizes. Each glyph
/// bitmap is roughly em², so this bounds a single allocation (2048² bytes for
/// a coverage mask, 4× that for a color glyph). Larger glyphs are not
/// rasterized; the GPUI compositor applies the same limit when painting.
pub const MAX_RASTER_EM_PX: f32 = 2048.0;

/// Largest bitmap edge accepted back from the platform rasterizer. Glyph ink
/// can exceed the em box (swashes), so this is larger than the em limit.
const MAX_BITMAP_EDGE: i32 = 8192;

/// Bound on the font-matching caches. Hostile pages can generate an unbounded
/// number of distinct `font-family` lists. When a cache reaches this size it
/// is cleared, which is cheap to rebuild.
const MAX_CACHE_ENTRIES: usize = 4096;

/// Family names longer than this are rejected without asking the platform.
const MAX_FAMILY_NAME_LEN: usize = 256;

/// Largest font file accepted by [`TextMeasurer::register_font_data`].
const MAX_FONT_DATA_LEN: usize = 64 * 1024 * 1024;

/// Font size used to shape when the requested size is zero or invalid. The
/// positions are then scaled to the requested size, which collapses them to
/// zero (platform shapers substitute a default size for 0, CoreText 12pt).
const REFERENCE_SHAPING_SIZE: f32 = 16.0;

/// Concrete families tried, in order, for each CSS generic family
/// (CSS Fonts 4 §2.1.3 "Generic font families"). The first family that the
/// platform resolves is used. The lists follow the defaults of the platform's
/// mainstream browsers.
#[cfg(target_os = "macos")]
fn generic_candidates(generic: GenericFamily) -> &'static [&'static str] {
    match generic {
        GenericFamily::Serif => &["Times", "Times New Roman", "New York", "Georgia"],
        GenericFamily::SansSerif => &["Helvetica", "Helvetica Neue", "Arial"],
        GenericFamily::Monospace => &["Menlo", "Monaco", "Courier New", "Courier"],
        GenericFamily::Cursive => &["Apple Chancery", "Snell Roundhand", "Bradley Hand"],
        GenericFamily::Fantasy => &["Papyrus", "Chalkduster", "Herculanum"],
        GenericFamily::SystemUi => &[".SystemUIFont", "Helvetica Neue"],
        GenericFamily::Math => &["STIX Two Math", "STIXGeneral", "Times"],
        GenericFamily::Emoji => &["Apple Color Emoji"],
    }
}

/// See the macOS variant.
#[cfg(target_os = "windows")]
fn generic_candidates(generic: GenericFamily) -> &'static [&'static str] {
    match generic {
        GenericFamily::Serif => &["Times New Roman", "Georgia", "Cambria"],
        GenericFamily::SansSerif => &["Arial", "Segoe UI", "Verdana"],
        GenericFamily::Monospace => &["Consolas", "Cascadia Mono", "Courier New"],
        GenericFamily::Cursive => &["Comic Sans MS", "Segoe Script"],
        GenericFamily::Fantasy => &["Impact", "Gabriola"],
        GenericFamily::SystemUi => &["Segoe UI", ".SystemUIFont"],
        GenericFamily::Math => &["Cambria Math", "Times New Roman"],
        GenericFamily::Emoji => &["Segoe UI Emoji"],
    }
}

/// See the macOS variant.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn generic_candidates(generic: GenericFamily) -> &'static [&'static str] {
    match generic {
        GenericFamily::Serif => &[
            "DejaVu Serif",
            "Noto Serif",
            "Liberation Serif",
            "FreeSerif",
        ],
        GenericFamily::SansSerif => &[
            "DejaVu Sans",
            "Noto Sans",
            "Liberation Sans",
            "Cantarell",
            "Ubuntu",
        ],
        GenericFamily::Monospace => &[
            "DejaVu Sans Mono",
            "Noto Sans Mono",
            "Liberation Mono",
            "Ubuntu Mono",
        ],
        GenericFamily::Cursive => &["Comic Neue", "URW Chancery L", "Z003"],
        GenericFamily::Fantasy => &["Impact", "Cantarell"],
        GenericFamily::SystemUi => &[".SystemUIFont", "Cantarell", "Ubuntu", "Noto Sans"],
        GenericFamily::Math => &["Noto Sans Math", "DejaVu Serif"],
        GenericFamily::Emoji => &["Noto Color Emoji"],
    }
}

/// Generic families tried, in order, after every family in a descriptor
/// failed to resolve. CSS leaves the initial `font-family` to the UA
/// (CSS Fonts 4 §3.1). Browsers default to serif, and the system UI and
/// sans-serif families are the last resort.
const LAST_RESORT: [GenericFamily; 3] = [
    GenericFamily::Serif,
    GenericFamily::SystemUi,
    GenericFamily::SansSerif,
];

/// Cache key for one concrete family lookup.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FaceKey {
    family: String,
    weight: u16,
    style: FontStyle,
}

/// Unscaled metrics of one face, in font units, plus the derived `ch` advance.
#[derive(Clone, Copy, Debug)]
struct FaceMetrics {
    units_per_em: u32,
    ascent: f32,
    descent: f32,
    line_gap: f32,
    underline_position: f32,
    underline_thickness: f32,
    cap_height: f32,
    x_height: f32,
    /// Advance of U+0030 DIGIT ZERO in font units, if the face has it.
    zero_advance: Option<f32>,
}

/// How the platform first issued a face, so that [`TextMeasurer::announce`]
/// can name it for another process. See [`GpuiTextSystem::announce`].
#[derive(Clone, Debug)]
enum Origin {
    /// `resolve_face` asked for this concrete family, weight and style.
    Face {
        family: String,
        weight: u16,
        style: FontStyle,
    },
    /// The face came as a fallback while shaping text in `base`.
    Fallback(FallbackOrigin),
}

/// The text that led to a fallback face: `window` is a piece of the shaped
/// text (whole clusters, at most [`MAX_RECIPE_TEXT`] bytes) around the first
/// cluster the face shaped, which is `focus` within the window.
#[derive(Clone, Debug)]
struct FallbackOrigin {
    base: FontId,
    window: String,
    focus: Range<usize>,
}

/// A cluster before the first one a fallback face shaped, as context, may be
/// at most this many bytes.
const MAX_CONTEXT_BYTES: usize = 16;

#[derive(Default)]
struct State {
    /// Descriptor → resolved face.
    descriptors: HashMap<FontDescriptor, FontId>,
    /// Concrete family lookups, including failures, so that missing families
    /// are not re-queried (platform family lookups are slow).
    faces: HashMap<FaceKey, Option<FontId>>,
    /// Every font id the platform issued to us (font matching and shaping
    /// fallback), with metrics once they have been read.
    known: HashMap<u32, Option<FaceMetrics>>,
    /// How each known face was first issued (faces without an entry cannot
    /// be announced).
    origins: HashMap<u32, Origin>,
}

/// [`TextMeasurer`] and [`GlyphRasterizer`] backed by GPUI's platform text
/// system. Cheap to share: wrap it in an `Arc` and hand clones to engine
/// threads and to the GPUI compositor. See the module docs for the font id
/// contract.
pub struct GpuiTextSystem {
    platform: Arc<dyn PlatformTextSystem>,
    state: RwLock<State>,
}

impl std::fmt::Debug for GpuiTextSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let known = self.read().known.len();
        f.debug_struct("GpuiTextSystem")
            .field("known_fonts", &known)
            .finish_non_exhaustive()
    }
}

/// Map a GPUI font id to ours (identity, see the module docs). Returns `None`
/// for an id that does not fit in 32 bits, which no platform issues in
/// practice. Such a face is treated as unresolvable instead of being truncated
/// into a different face's id.
fn to_gfx_id(id: gpui::FontId) -> Option<FontId> {
    let narrowed = u32::try_from(id.0).ok();
    debug_assert!(
        narrowed.is_some(),
        "GPUI font id {} does not fit in ferrite_gfx::FontId",
        id.0
    );
    narrowed.map(FontId)
}

fn sanitize_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(0.0, MAX_FONT_SIZE)
    } else {
        0.0
    }
}

fn gpui_weight(weight: ferrite_gfx::FontWeight) -> gpui::FontWeight {
    gpui::FontWeight(f32::from(weight.0.clamp(1, 1000)))
}

fn gpui_style(style: FontStyle) -> gpui::FontStyle {
    match style {
        FontStyle::Normal => gpui::FontStyle::Normal,
        FontStyle::Italic => gpui::FontStyle::Italic,
        FontStyle::Oblique => gpui::FontStyle::Oblique,
    }
}

/// Reject names a platform font lookup should never see.
fn plausible_family_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_FAMILY_NAME_LEN
        && !name.chars().any(|c| c.is_control())
}

/// Where a fallback `font` first showed up in `text` shaped in `base`: the
/// first cluster that `font` shaped, with the cluster before it when that is
/// short, and as many whole clusters after it as fit in
/// [`MAX_RECIPE_TEXT`] bytes. `starts` are all cluster starts of the shaped
/// text, sorted. `None` when that first cluster alone is longer than the
/// limit.
fn fallback_origin(
    text: &str,
    base: FontId,
    starts: &[usize],
    glyphs: &[ShapedGlyph],
    font: FontId,
) -> Option<FallbackOrigin> {
    let first = glyphs
        .iter()
        .filter(|g| g.font == font)
        .map(|g| g.cluster as usize)
        .filter(|c| starts.binary_search(c).is_ok())
        .min()?;
    let i = starts.binary_search(&first).ok()?;
    let end = starts.get(i + 1).copied().unwrap_or(text.len());
    if end - first > MAX_RECIPE_TEXT {
        return None;
    }
    let from = match i.checked_sub(1).and_then(|p| starts.get(p)) {
        Some(&before) if first - before <= MAX_CONTEXT_BYTES && end - before <= MAX_RECIPE_TEXT => {
            before
        }
        _ => first,
    };
    let mut to = end;
    let mut next = i + 1;
    while next < starts.len() {
        let cluster_end = starts.get(next + 1).copied().unwrap_or(text.len());
        if cluster_end - from > MAX_RECIPE_TEXT {
            break;
        }
        to = cluster_end;
        next += 1;
    }
    Some(FallbackOrigin {
        base,
        window: text.get(from..to)?.to_owned(),
        focus: first - from..end - from,
    })
}

/// Straight-alpha BGRA (GPUI's color glyph format) → premultiplied RGBA
/// (the [`GlyphBitmap`] contract), in place.
fn bgra_straight_to_rgba_premultiplied(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        let premul = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        px[0] = premul(r);
        px[1] = premul(g);
        px[2] = premul(b);
        px[3] = a;
    }
}

impl GpuiTextSystem {
    /// Wrap the platform text system. Pass the instance the GPUI `App` uses
    /// (`Platform::text_system()`) so that font ids agree with the window's.
    pub fn new(platform: Arc<dyn PlatformTextSystem>) -> Self {
        Self {
            platform,
            state: RwLock::new(State::default()),
        }
    }

    /// The wrapped platform text system.
    pub fn platform(&self) -> &Arc<dyn PlatformTextSystem> {
        &self.platform
    }

    /// Returns the GPUI font id for `font` if (and only if) the platform
    /// issued it to this adapter. Use this before passing any font id that
    /// came from a display list to GPUI, since GPUI panics on ids it never
    /// issued.
    pub fn gpui_font_id(&self, font: FontId) -> Option<gpui::FontId> {
        self.read()
            .known
            .contains_key(&font.0)
            .then_some(gpui::FontId(font.0 as usize))
    }

    /// True when `font` was issued by the platform (see [`Self::gpui_font_id`]).
    pub fn is_known_font(&self, font: FontId) -> bool {
        self.gpui_font_id(font).is_some()
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Record the fallback faces that shaping `text` in `base` issued for the
    /// first time (`fresh`), with the smallest piece of text that led to
    /// each. `glyphs` are the shaped glyphs. Runs once per new face, never
    /// for text that needs only faces seen before.
    fn note_fallbacks(&self, text: &str, base: FontId, glyphs: &[ShapedGlyph], fresh: &[FontId]) {
        // Cluster starts, from all glyphs: runs are in visual order, so
        // neighbours in the glyph list are not neighbours in the text.
        let mut starts: Vec<usize> = glyphs
            .iter()
            .map(|g| g.cluster as usize)
            .filter(|&c| c < text.len() && text.is_char_boundary(c))
            .collect();
        starts.sort_unstable();
        starts.dedup();
        let mut state = self.write();
        for &font in fresh {
            // Another thread may have been first.
            if let Entry::Vacant(known) = state.known.entry(font.0) {
                known.insert(None);
                if let Some(origin) = fallback_origin(text, base, &starts, glyphs, font) {
                    state.origins.insert(font.0, Origin::Fallback(origin));
                }
            }
        }
    }

    /// Resolve one concrete family at the descriptor's weight and style.
    fn resolve_face(&self, family: &str, desc: &FontDescriptor) -> Option<FontId> {
        if !plausible_family_name(family) {
            return None;
        }
        let key = FaceKey {
            family: family.to_owned(),
            weight: desc.weight.0,
            style: desc.style,
        };
        if let Some(cached) = self.read().faces.get(&key) {
            return *cached;
        }
        let font = gpui::Font {
            family: SharedString::from(family.to_owned()),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: gpui_weight(desc.weight),
            style: gpui_style(desc.style),
        };
        let resolved = match self.platform.font_id(&font) {
            Ok(id) => to_gfx_id(id),
            Err(err) => {
                tracing::trace!(family, "font family not available: {err:#}");
                None
            }
        };
        let mut guard = self.write();
        let state = &mut *guard;
        if state.faces.len() >= MAX_CACHE_ENTRIES {
            state.faces.clear();
        }
        if let Some(id) = resolved
            && let Entry::Vacant(known) = state.known.entry(id.0)
        {
            known.insert(None);
            state.origins.insert(
                id.0,
                Origin::Face {
                    family: key.family.clone(),
                    weight: key.weight,
                    style: key.style,
                },
            );
        }
        state.faces.insert(key, resolved);
        resolved
    }

    fn resolve_generic(&self, generic: GenericFamily, desc: &FontDescriptor) -> Option<FontId> {
        generic_candidates(generic)
            .iter()
            .find_map(|family| self.resolve_face(family, desc))
    }

    fn resolve_uncached(&self, desc: &FontDescriptor) -> Option<FontId> {
        // CSS Fonts 4 §5.1 "Font family matching": try each family in
        // `font-family` order; within a family the platform picks the
        // closest weight/style (CSS Fonts 4 §5.2 font style matching).
        let listed = desc.families.iter().find_map(|family| match family {
            FamilyName::Named(name) => self.resolve_face(name, desc),
            FamilyName::Generic(generic) => self.resolve_generic(*generic, desc),
        });
        listed.or_else(|| {
            LAST_RESORT
                .iter()
                .find_map(|generic| self.resolve_generic(*generic, desc))
        })
    }

    /// The face used when the requested one is unknown: the UA default.
    fn default_font(&self) -> Option<FontId> {
        let id = self.resolve_font(&FontDescriptor::default());
        self.is_known_font(id).then_some(id)
    }

    /// Unscaled metrics of a known face, read from the platform once.
    fn face_metrics(&self, font: FontId) -> Option<FaceMetrics> {
        match self.read().known.get(&font.0) {
            Some(Some(metrics)) => return Some(*metrics),
            Some(None) => {}
            None => return None,
        }
        let gpui_id = gpui::FontId(font.0 as usize);
        let m = self.platform.font_metrics(gpui_id);
        let zero_advance = self
            .platform
            .glyph_for_char(gpui_id, '0')
            .and_then(|glyph| self.platform.advance(gpui_id, glyph).ok())
            .map(|advance| advance.width)
            .filter(|w| w.is_finite() && *w >= 0.0);
        let metrics = FaceMetrics {
            units_per_em: m.units_per_em,
            ascent: m.ascent,
            descent: m.descent,
            line_gap: m.line_gap,
            underline_position: m.underline_position,
            underline_thickness: m.underline_thickness,
            cap_height: m.cap_height,
            x_height: m.x_height,
            zero_advance,
        };
        self.write().known.insert(font.0, Some(metrics));
        Some(metrics)
    }
}

impl TextMeasurer for GpuiTextSystem {
    fn resolve_font(&self, desc: &FontDescriptor) -> FontId {
        if let Some(id) = self.read().descriptors.get(desc) {
            return *id;
        }
        let resolved = self.resolve_uncached(desc);
        let Some(id) = resolved else {
            // Nothing on this system resolves, not even the last-resort
            // families. Return an id that is never issued; metrics() and
            // shape() treat it as an empty face.
            tracing::warn!(?desc, "no font face could be resolved");
            return FontId(u32::MAX);
        };
        let mut state = self.write();
        if state.descriptors.len() >= MAX_CACHE_ENTRIES {
            state.descriptors.clear();
        }
        state.descriptors.insert(desc.clone(), id);
        id
    }

    fn metrics(&self, font: FontId, size: f32) -> FontMetrics {
        let size = sanitize_size(size);
        let Some(m) = self.face_metrics(font).or_else(|| {
            self.default_font()
                .and_then(|fallback| self.face_metrics(fallback))
        }) else {
            return FontMetrics::default();
        };
        if m.units_per_em == 0 {
            return FontMetrics::default();
        }
        let k = size / m.units_per_em as f32;
        let scaled = |v: f32| if v.is_finite() { v * k } else { 0.0 };
        // CSS Values 4 §6.1.1: when the x-height or the "0" advance cannot be
        // determined, assume 0.5em. When the cap height cannot be determined,
        // use the ascent.
        let x_height = if m.x_height > 0.0 {
            scaled(m.x_height)
        } else {
            0.5 * size
        };
        let ascent = scaled(m.ascent).max(0.0);
        let cap_height = if m.cap_height > 0.0 {
            scaled(m.cap_height)
        } else {
            ascent
        };
        FontMetrics {
            ascent,
            // Platforms report the descent as a negative (y-up) value.
            descent: scaled(m.descent).abs(),
            line_gap: scaled(m.line_gap).max(0.0),
            x_height,
            cap_height,
            // The font's underline position is y-up (negative below the
            // baseline); ours is the distance below the baseline.
            underline_offset: -scaled(m.underline_position),
            underline_thickness: scaled(m.underline_thickness).max(0.0),
            zero_advance: m.zero_advance.map_or(0.5 * size, scaled),
            units_per_em: m.units_per_em,
        }
    }

    fn shape(&self, text: &str, font: FontId, size: f32) -> ShapedText {
        if text.is_empty() {
            return ShapedText::default();
        }
        // The face shaped in: the requested one, else the default.
        let Some(base) = self
            .is_known_font(font)
            .then_some(font)
            .or_else(|| self.default_font())
        else {
            return ShapedText::default();
        };
        let gpui_id = gpui::FontId(base.0 as usize);
        let size = sanitize_size(size);
        let (shape_size, k) = if size > 0.0 {
            (size, 1.0)
        } else {
            (REFERENCE_SHAPING_SIZE, 0.0)
        };
        let layout = self.platform.layout_line(
            text,
            px(shape_size),
            &[FontRun {
                len: text.len(),
                font_id: gpui_id,
            }],
        );

        // Faces the platform issues for the first time (fallbacks): almost
        // never. One read lock and a lookup per run is all the others cost.
        let mut fresh: Vec<FontId> = Vec::new();
        {
            let state = self.read();
            for run in &layout.runs {
                if let Some(run_font) = to_gfx_id(run.font_id)
                    && run_font != base
                    && !state.known.contains_key(&run_font.0)
                    && !fresh.contains(&run_font)
                {
                    fresh.push(run_font);
                }
            }
        }

        // Flatten the runs (each run is one face; fallback faces get their
        // own runs and ids).
        let mut glyphs: Vec<ShapedGlyph> = Vec::with_capacity(text.len());
        for run in &layout.runs {
            let Some(run_font) = to_gfx_id(run.font_id) else {
                continue;
            };
            for glyph in &run.glyphs {
                let x = f32::from(glyph.position.x);
                let y = f32::from(glyph.position.y);
                glyphs.push(ShapedGlyph {
                    id: GlyphId(glyph.id.0),
                    font: run_font,
                    x: if x.is_finite() { x * k } else { 0.0 },
                    y: if y.is_finite() { y * k } else { 0.0 },
                    advance: 0.0,
                    cluster: u32::try_from(glyph.index.min(text.len())).unwrap_or(u32::MAX),
                    is_color: glyph.is_emoji,
                });
            }
        }
        // Our contract is visual left-to-right order. Platform runs are
        // already visual for single-direction text; sort (stably) only if
        // they are not.
        if glyphs.windows(2).any(|w| w[1].x < w[0].x) {
            glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
        }
        let width = {
            let w = f32::from(layout.width) * k;
            if w.is_finite() { w.max(0.0) } else { 0.0 }
        };
        // Advances from consecutive pen positions (this keeps kerning and
        // shaping adjustments). The last glyph runs to the line width.
        let n = glyphs.len();
        for i in 0..n {
            let next_x = glyphs.get(i + 1).map_or(width, |g| g.x);
            if let Some(g) = glyphs.get_mut(i) {
                let advance = next_x - g.x;
                g.advance = if advance.is_finite() { advance } else { 0.0 };
            }
        }
        if !fresh.is_empty() {
            self.note_fallbacks(text, base, &glyphs, &fresh);
        }
        ShapedText { glyphs, width }
    }

    /// Names a face that came from `resolve_face` by its family, weight and
    /// style, and one that came as a fallback by the text that led to it, in
    /// its base face. Either is checked here: the recipe must lead back to
    /// `font` in this very text system, or the face is not announced
    /// (faces from [`TextMeasurer::register_font_data`] have no recipe at
    /// all; a fallback that depends on more than 64 bytes of context, or on
    /// a cluster longer than that, has none that works).
    fn announce(&self, font: FontId) -> Option<FontAnnouncement> {
        let origin = self.read().origins.get(&font.0).cloned()?;
        let recipe = match origin {
            Origin::Face {
                family,
                weight,
                style,
            } => {
                let desc = FontDescriptor {
                    families: vec![FamilyName::Named(family)],
                    weight: FontWeight(weight),
                    style,
                    stretch: FontStretch::NORMAL,
                };
                if self.resolve_font(&desc) != font {
                    return None;
                }
                FontRecipe::Descriptor(desc)
            }
            Origin::Fallback(origin) => {
                let whole = 0..origin.window.len();
                let focus = origin.focus.clone();
                // The smallest piece first: the cluster itself, then with
                // what follows, then with the cluster before, then all.
                let pieces = [
                    focus.clone(),
                    focus.start..whole.end,
                    whole.start..focus.end,
                    whole,
                ];
                let mut found = None;
                for (i, piece) in pieces.iter().enumerate() {
                    if piece.is_empty() || pieces[..i].contains(piece) {
                        continue;
                    }
                    let Some(text) = origin.window.get(piece.clone()) else {
                        continue;
                    };
                    let shaped = self.shape(text, origin.base, RECIPE_SIZE);
                    if shaped.glyphs.iter().any(|g| g.font == font) {
                        found = Some(text.to_owned());
                        break;
                    }
                }
                FontRecipe::Fallback {
                    base: origin.base,
                    text: found?,
                }
            }
        };
        let sample = sample_glyphs(self, &recipe, font);
        if sample.is_empty() {
            return None;
        }
        Some(FontAnnouncement {
            font,
            metrics: self.metrics(font, METRICS_SIZE),
            sample,
            recipe,
        })
    }

    fn register_font_data(&self, data: Vec<u8>) -> Result<Vec<String>, FontError> {
        if data.len() > MAX_FONT_DATA_LEN {
            return Err(FontError::InvalidData(format!(
                "font data is {} bytes; the limit is {MAX_FONT_DATA_LEN}",
                data.len()
            )));
        }
        let families = sfnt::family_names(&data).map_err(FontError::InvalidData)?;
        self.platform
            .add_fonts(vec![Cow::Owned(data)])
            .map_err(|err| FontError::InvalidData(format!("{err:#}")))?;
        // A family that was missing may resolve now, and descriptors may now
        // prefer the new face.
        let mut state = self.write();
        state.faces.clear();
        state.descriptors.clear();
        Ok(families)
    }
}

impl GlyphRasterizer for GpuiTextSystem {
    /// The level `Window::paint_glyph` rasterizes glyphs of this color with
    /// (`PlatformTextSystem::glyph_dilation_for_color`), from the same color
    /// conversion the GPUI compositor paints runs with.
    fn dilation_for_color(&self, color: ferrite_gfx::Color) -> u8 {
        self.platform
            .glyph_dilation_for_color(super::convert::hsla(color, 1.0))
            .min(MAX_DILATION)
    }

    fn rasterize(&self, req: &GlyphRasterRequest) -> Option<GlyphBitmap> {
        let font_id = self.gpui_font_id(req.font)?;
        let em = req.size * req.scale;
        if !(req.size.is_finite()
            && req.scale.is_finite()
            && req.size > 0.0
            && req.scale > 0.0
            && em <= MAX_RASTER_EM_PX)
        {
            return None;
        }
        // GPUI quantizes the sub-pixel x offset to SUBPIXEL_VARIANTS_X steps.
        // Rounding can carry into the next whole pixel.
        let steps = f32::from(SUBPIXEL_VARIANTS_X);
        let subpixel = if req.subpixel_x.is_finite() {
            req.subpixel_x.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut variant = (subpixel * steps).round() as u8;
        let mut carry = 0;
        if variant >= SUBPIXEL_VARIANTS_X {
            variant = 0;
            carry = 1;
        }
        let params = RenderGlyphParams {
            font_id,
            glyph_id: gpui::GlyphId(req.glyph.0),
            font_size: px(req.size),
            subpixel_variant: point(variant, 0),
            scale_factor: req.scale,
            is_emoji: req.is_color,
            subpixel_rendering: false,
            // The platform's stroke dilation for light text (macOS font
            // smoothing, levels 0..=4); color glyphs are never dilated, as in
            // `Window::paint_emoji`.
            dilation: if req.is_color {
                0
            } else {
                req.dilation.min(MAX_DILATION)
            },
        };
        let bounds = self.platform.glyph_raster_bounds(&params).ok()?;
        let in_range = |v: DevicePixels| v.0 > 0 && v.0 <= MAX_BITMAP_EDGE;
        if !(in_range(bounds.size.width) && in_range(bounds.size.height)) {
            return None;
        }
        let (size, mut data) = self.platform.rasterize_glyph(&params, bounds).ok()?;
        if !(in_range(size.width) && in_range(size.height)) {
            return None;
        }
        let width = u32::try_from(size.width.0).ok()?;
        let height = u32::try_from(size.height.0).ok()?;
        let pixels = (width as usize).checked_mul(height as usize)?;
        let bytes_per_pixel = if req.is_color { 4 } else { 1 };
        if data.len() != pixels.checked_mul(bytes_per_pixel)? {
            tracing::debug!(
                len = data.len(),
                width,
                height,
                "platform glyph bitmap has an unexpected size"
            );
            return None;
        }
        if req.is_color {
            bgra_straight_to_rgba_premultiplied(&mut data);
        }
        Some(GlyphBitmap {
            left: bounds.origin.x.0.saturating_add(carry),
            top: bounds.origin.y.0,
            width,
            height,
            data,
            is_color: req.is_color,
        })
    }
}

/// Minimal, bounds-checked reader for the family names in an sfnt (TrueType /
/// OpenType) file, used to report what [`TextMeasurer::register_font_data`]
/// installed. Implements just enough of the OpenType spec: the table
/// directory (OpenType §"Organization of an OpenType font": table directory),
/// TrueType collections ("Font collections": TTC header) and the `name` table
/// (OpenType "name — Naming table", name IDs 1 and 16).
mod sfnt {
    fn u16_at(data: &[u8], at: usize) -> Option<u16> {
        let bytes = data.get(at..at.checked_add(2)?)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32_at(data: &[u8], at: usize) -> Option<u32> {
        let bytes = data.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    const TTCF: u32 = u32::from_be_bytes(*b"ttcf");
    const NAME: u32 = u32::from_be_bytes(*b"name");
    /// Collections larger than this are rejected (and never reach the platform).
    const MAX_FACES: u32 = 256;

    /// Family names of every face in `data` (deduplicated, in file order).
    pub(super) fn family_names(data: &[u8]) -> Result<Vec<String>, String> {
        let tag = u32_at(data, 0).ok_or("font data is too short")?;
        let mut offsets = Vec::new();
        if tag == TTCF {
            let count = u32_at(data, 8).ok_or("truncated collection header")?;
            if count == 0 || count > MAX_FACES {
                return Err(format!("collection has {count} faces"));
            }
            for i in 0..count as usize {
                let offset = u32_at(data, 12 + 4 * i).ok_or("truncated collection header")?;
                offsets.push(offset as usize);
            }
        } else {
            offsets.push(0);
        }
        let mut names: Vec<String> = Vec::new();
        for offset in offsets {
            let name = face_family_name(data, offset)?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    fn face_family_name(data: &[u8], face: usize) -> Result<String, String> {
        let version = u32_at(data, face).ok_or("truncated table directory")?;
        // 0x00010000 (TrueType outlines), 'OTTO' (CFF), 'true' (Apple).
        if !matches!(version, 0x0001_0000 | 0x4F54_544F | 0x7472_7565) {
            return Err(format!("unsupported sfnt version {version:#010x}"));
        }
        let num_tables = u16_at(data, face.saturating_add(4)).ok_or("truncated table directory")?;
        let mut name_table = None;
        for i in 0..usize::from(num_tables) {
            let record = face.saturating_add(12 + 16 * i);
            if u32_at(data, record).ok_or("truncated table record")? == NAME {
                let offset =
                    u32_at(data, record.saturating_add(8)).ok_or("truncated table record")?;
                let length =
                    u32_at(data, record.saturating_add(12)).ok_or("truncated table record")?;
                name_table = Some((offset as usize, length as usize));
                break;
            }
        }
        let (offset, length) = name_table.ok_or("font has no name table")?;
        let table = data
            .get(offset..offset.checked_add(length).ok_or("name table overflows")?)
            .ok_or("name table is out of bounds")?;
        parse_family(table).ok_or_else(|| "font has no usable family name".to_owned())
    }

    /// Picks the typographic family (name ID 16) if present, else the family
    /// (name ID 1). Prefers Unicode/Windows strings (UTF-16BE) and falls back
    /// to Macintosh Roman strings, decoded as ASCII only.
    fn parse_family(table: &[u8]) -> Option<String> {
        let count = usize::from(u16_at(table, 2)?);
        let storage = usize::from(u16_at(table, 4)?);
        let mut best: Option<(u8, String)> = None;
        for i in 0..count {
            let rec = 6 + 12 * i;
            let platform = u16_at(table, rec)?;
            let encoding = u16_at(table, rec + 2)?;
            let language = u16_at(table, rec + 4)?;
            let name_id = u16_at(table, rec + 6)?;
            let len = usize::from(u16_at(table, rec + 8)?);
            let off = usize::from(u16_at(table, rec + 10)?);
            if name_id != 1 && name_id != 16 {
                continue;
            }
            let start = storage.checked_add(off)?;
            let Some(bytes) = table.get(start..start.checked_add(len)?) else {
                continue;
            };
            let decoded = match (platform, encoding) {
                (0, _) | (3, 0) | (3, 1) | (3, 10) => {
                    let units: Vec<u16> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                    String::from_utf16(&units).ok()
                }
                (1, 0) if bytes.is_ascii() => std::str::from_utf8(bytes).ok().map(str::to_owned),
                _ => None,
            };
            let Some(name) = decoded.filter(|n| !n.trim().is_empty()) else {
                continue;
            };
            // Rank: typographic family beats family; US English and Unicode
            // records beat others.
            let english = language == 0x0409 || platform == 0;
            let rank = u8::from(name_id == 16) * 2 + u8::from(english);
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, name));
            }
        }
        best.map(|(_, name)| name)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Builds a one-table sfnt whose name table holds `records`
        /// (platform, encoding, language, name id, raw bytes).
        fn font_with_names(records: &[(u16, u16, u16, u16, Vec<u8>)]) -> Vec<u8> {
            let mut name = Vec::new();
            let storage = 6 + 12 * records.len();
            name.extend(0u16.to_be_bytes());
            name.extend((records.len() as u16).to_be_bytes());
            name.extend((storage as u16).to_be_bytes());
            let mut strings: Vec<u8> = Vec::new();
            for (p, e, l, id, bytes) in records {
                name.extend(p.to_be_bytes());
                name.extend(e.to_be_bytes());
                name.extend(l.to_be_bytes());
                name.extend(id.to_be_bytes());
                name.extend((bytes.len() as u16).to_be_bytes());
                name.extend((strings.len() as u16).to_be_bytes());
                strings.extend(bytes);
            }
            name.extend(strings);
            let mut font = Vec::new();
            font.extend(0x0001_0000u32.to_be_bytes());
            font.extend(1u16.to_be_bytes());
            font.extend([0u8; 6]);
            font.extend(NAME.to_be_bytes());
            font.extend(0u32.to_be_bytes());
            font.extend(28u32.to_be_bytes());
            font.extend((name.len() as u32).to_be_bytes());
            font.extend(name);
            font
        }

        fn utf16(s: &str) -> Vec<u8> {
            s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
        }

        #[test]
        fn reads_windows_family_name() {
            let font = font_with_names(&[(3, 1, 0x0409, 1, utf16("Test Sans"))]);
            assert_eq!(family_names(&font), Ok(vec!["Test Sans".to_owned()]));
        }

        #[test]
        fn prefers_typographic_family() {
            let font = font_with_names(&[
                (1, 0, 0, 1, b"Test Sans Bold".to_vec()),
                (3, 1, 0x0409, 16, utf16("Test Sans")),
            ]);
            assert_eq!(family_names(&font), Ok(vec!["Test Sans".to_owned()]));
        }

        #[test]
        fn rejects_garbage_without_panicking() {
            assert!(family_names(&[]).is_err());
            assert!(family_names(b"ttcf\0\0\0\0\xff\xff\xff\xff").is_err());
            assert!(family_names(&[0, 1, 0, 0, 0, 9]).is_err());
            let mut font = font_with_names(&[(3, 1, 0x0409, 1, utf16("X"))]);
            font.truncate(40);
            assert!(family_names(&font).is_err());
            // Every truncation of a valid font must fail cleanly.
            let full = font_with_names(&[(3, 1, 0x0409, 1, utf16("Name"))]);
            for len in 0..full.len() {
                let _ = family_names(&full[..len]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplies_color_glyphs() {
        // B, G, R, A straight → R, G, B, A premultiplied.
        let mut px = [255, 0, 128, 128, 10, 20, 30, 0, 1, 2, 3, 255];
        bgra_straight_to_rgba_premultiplied(&mut px);
        assert_eq!(px, [64, 0, 128, 128, 0, 0, 0, 0, 3, 2, 1, 255]);
    }

    #[test]
    fn family_name_screening() {
        assert!(plausible_family_name("Helvetica Neue"));
        assert!(!plausible_family_name("  "));
        assert!(!plausible_family_name("Bad\0Name"));
        assert!(!plausible_family_name(&"x".repeat(MAX_FAMILY_NAME_LEN + 1)));
    }

    #[test]
    fn size_sanitizing() {
        assert_eq!(sanitize_size(f32::NAN), 0.0);
        assert_eq!(sanitize_size(-3.0), 0.0);
        assert_eq!(sanitize_size(f32::INFINITY), 0.0);
        assert_eq!(sanitize_size(1e9), MAX_FONT_SIZE);
        assert_eq!(sanitize_size(16.0), 16.0);
    }

    fn glyph(cluster: u32, font: u32) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(1),
            font: FontId(font),
            x: 0.0,
            y: 0.0,
            advance: 0.0,
            cluster,
            is_color: false,
        }
    }

    /// The text that led to a fallback face: its cluster, one short cluster
    /// before it as context, and whole clusters after it, at most 64 bytes.
    #[test]
    fn fallback_origins_are_small_windows_of_whole_clusters() {
        let origin = |text: &str, glyphs: &[ShapedGlyph], font| {
            let mut starts: Vec<usize> = glyphs.iter().map(|g| g.cluster as usize).collect();
            starts.sort_unstable();
            starts.dedup();
            fallback_origin(text, FontId(0), &starts, glyphs, FontId(font))
        };
        // "ab漢cd": the Han character is bytes 2..5.
        let text = "ab\u{6f22}cd";
        let glyphs = [
            glyph(0, 0),
            glyph(1, 0),
            glyph(2, 9),
            glyph(5, 0),
            glyph(6, 0),
        ];
        let o = origin(text, &glyphs, 9).expect("an origin");
        assert_eq!(o.window, "b\u{6f22}cd");
        assert_eq!(&o.window[o.focus.clone()], "\u{6f22}");
        assert_eq!(o.base, FontId(0));

        // Runs come in visual order: the first cluster is the lowest.
        let rtl = [glyph(5, 0), glyph(2, 9), glyph(1, 9), glyph(0, 0)];
        let o = origin("ab\u{6f22}cd", &rtl, 9).expect("an origin");
        assert_eq!(&o.window[o.focus.clone()], "b");

        // 100 one-byte clusters: 64 bytes at most, the face's cluster inside.
        let long = "x".repeat(100);
        let all: Vec<ShapedGlyph> = (0..100)
            .map(|i| glyph(i, if i == 10 { 9 } else { 0 }))
            .collect();
        let o = origin(&long, &all, 9).expect("an origin");
        assert_eq!(o.window.len(), MAX_RECIPE_TEXT);
        assert_eq!(o.focus, 1..2);

        // A cluster of more than 64 bytes has no recipe.
        let zalgo = format!("a{}", "x".repeat(70));
        assert!(origin(&zalgo, &[glyph(0, 0), glyph(1, 9)], 9).is_none());
        // Context longer than 16 bytes is left out.
        let wide = format!("{}\u{6f22}", "x".repeat(20));
        let o = origin(&wide, &[glyph(0, 0), glyph(20, 9)], 9).expect("an origin");
        assert_eq!(o.window, "\u{6f22}");
        // A face none of the glyphs belong to has none.
        assert!(origin(text, &glyphs, 5).is_none());
    }

    #[test]
    fn weight_mapping_clamps() {
        assert_eq!(gpui_weight(ferrite_gfx::FontWeight(0)).0, 1.0);
        assert_eq!(gpui_weight(ferrite_gfx::FontWeight(700)).0, 700.0);
        assert_eq!(gpui_weight(ferrite_gfx::FontWeight(5000)).0, 1000.0);
    }
}
