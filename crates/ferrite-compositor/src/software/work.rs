//! A budget on the work the software backend does for one frame (or one
//! fallback layer), so that no display list a renderer can send keeps the
//! thread that composites it busy for long.
//!
//! Work is counted in *units* of 0.1 ns of release-build time on the machine
//! the weights were measured on (an Apple M-series laptop, 2026-12): one
//! pixel of a plain fill is [`FILL`] unit, [`UNITS_PER_MS`] units are one
//! millisecond. The count is a pure function of the list, the frame size and
//! the scale (never of a clock), so the same input always degrades in the
//! same way. The weights are the measured cost of the operation per pixel it
//! touches (the minimum of many runs, on a machine with little else
//! running), rounded up by about a third; `examples/worst_case.rs raw`
//! prints the real time and the count side by side.
//!
//! Two caps follow from one number, `cap`:
//! - past `cap` an *effect* that has to build something first (a clip mask, a
//!   group layer, a filter, a text clip, a gradient) is not built: a clip
//!   becomes the rectangle that bounds it, a group draws its content without
//!   its effect, a gradient its average color. [`Work::effect`] says no;
//! - past `1.25 * cap` nothing more is drawn at all. [`Work::draw`] says no.
//!
//! The first refusal of a frame is reported once to the compat log
//! (`ferrite://compat`), never silently.

use std::sync::atomic::{AtomicBool, Ordering};

use ferrite_gfx::CompatArea;

/// Work units in one millisecond.
pub const UNITS_PER_MS: u64 = 10_000_000;

/// What one fallback layer may spend: 600 ms of the machine the weights
/// come from, a fixed number that does not depend on what other layers cost
/// (so the layer cache keys on content alone). One and a quarter times that
/// is the hard stop. An honest page needs a fraction of it: the costliest
/// single layer of the honest pages of `tests/honest_html.rs` at 2560x1440
/// and scale 2 costs about 190 ms, a third. The frame budget
/// ([`driver::FRAME_BUDGET`](crate::driver::FRAME_BUDGET)) decides how many
/// layers are admitted, not how much each may spend.
pub const LAYER_CAP: u64 = 600 * UNITS_PER_MS;

/// What a frame rendered straight with the software backend (`--screenshot`,
/// reftests) may spend. Nothing on a user's screen waits for it, so it is
/// generous: honest pages stay far below, a hostile one ends in seconds.
pub const FRAME_CAP: u64 = 1_000 * UNITS_PER_MS;

/// One drawing call, whatever it covers: the rasterizer builds a path and a
/// pipeline, finds the edges and the mask. Small fills cost 1.1 to
/// 1.7 microseconds each in layers (rotated ones the most), with the pixels.
pub const CALL: u64 = 20_000;
/// One destination pixel of an image drawn through the rasterizer's bilinear
/// pattern when it is scaled and translated only (rounded corners).
pub const IMAGE_PIXEL: u64 = 40;
/// The same when the image is rotated or skewed.
pub const IMAGE_PIXEL_ROTATED: u64 = 120;
/// One pixel of a plain (solid, unmasked) fill.
pub const FILL: u64 = 2;
/// One pixel of a fill that goes through a clip mask.
pub const MASKED_FILL: u64 = 26;
/// One pixel of an offscreen group: allocating, clearing, compositing back.
pub const GROUP: u64 = 18;
/// One pixel of a group that blends with a mode other than normal, on top of
/// [`GROUP`].
pub const BLEND: u64 = 40;
/// One pixel of a fallback layer, whatever is drawn in it: allocating and
/// clearing it, hashing it, handing it on.
pub const LAYER_BASE: u64 = 5;
/// One pixel of a clip mask copied from its parent.
pub const MASK_COPY: u64 = 2;
/// One pixel of the bounding box of a shape rasterized into a mask.
pub const MASK_SHAPE: u64 = 16;
/// One pixel of a linear gradient (with two stops).
pub const LINEAR: u64 = 150;
/// One pixel of a radial gradient.
pub const GRADIENT: u64 = 280;
/// One pixel of a conic gradient.
pub const CONIC: u64 = 600;
/// More per pixel for each doubling of the number of stops past two (a search).
pub const PER_STOP_LEVEL: u64 = 35;
/// One pixel of a gradient made from a table (see `gradient::Lut`): the
/// position along the line, circle or turn, and a lookup.
pub const TABLE_LINEAR: u64 = 7;
pub const TABLE_RADIAL: u64 = 9;
pub const TABLE_CONIC: u64 = 16;
/// One pixel of a gradient copied to the layer (opaque), or blended over it.
pub const COPY: u64 = 2;
pub const BLEND_ROW: u64 = 10;
/// One pixel under a gradient filled as a pattern (the pattern pixmap, the
/// path fill, the allocation).
pub const PATTERN: u64 = 26;
/// One pixel written from a gradient rasterized at half and at a quarter of
/// the resolution and scaled up bilinearly.
pub const UPSCALE_HALF: u64 = 13;
pub const UPSCALE_QUARTER: u64 = 8;
/// Making a gradient's table (`gradient::Lut`): one entry, and more for each
/// doubling of the stops; and one stop of the ramp itself.
pub const TABLE_ENTRY: u64 = 250;
pub const TABLE_ENTRY_LEVEL: u64 = 35;
pub const STOP: u64 = 250;
/// One pixel of a box shadow's mask and blur at full resolution, and of one
/// blurred at a reduced one (a large blur).
pub const SHADOW_LOW_RES: u64 = 28;
/// One pixel of a box shadow's mask and blur.
pub const SHADOW: u64 = 45;
/// One pixel of a complex border (dashes, dots, double, groove...).
pub const BORDER: u64 = 13;
/// One pixel under a text clip's coverage bitmap (rasterizing, copying).
pub const TEXT_CLIP: u64 = 14;
/// One glyph drawn.
pub const GLYPH: u64 = 3_000;
/// One pixel of a glyph's em square, per glyph.
pub const GLYPH_PX: u64 = 4;
/// The same for a run drawn under a rotation or skew (each glyph blended
/// into a buffer, which is then drawn through a bilinear pattern).
pub const GLYPH_PX_TRANSFORMED: u64 = 14;
/// One path segment of a clip path.
pub const VERB: u64 = 3_500;
/// One pixel of a blur pass (`blur_large` and the box blurs), per filter.
pub const BLUR: u64 = 100;
/// One pixel of a color filter that scales each channel alone (brightness,
/// contrast, invert, opacity), made from a table per alpha.
pub const COLOR_FILTER_MATRIX: u64 = 65;
/// One pixel of a color filter function.
pub const COLOR_FILTER: u64 = 10;
/// One pixel of a scaled image (sampling), and of the source it is
/// resampled from the first time.
pub const IMAGE: u64 = 30;

/// The work of one pixel of the color filter `f` (a blur is [`BLUR`]).
pub fn filter_per_pixel(f: &ferrite_paint::Filter) -> u64 {
    use ferrite_paint::Filter;
    match f {
        Filter::Blur(_) | Filter::DropShadow { .. } => BLUR,
        Filter::Brightness(_) | Filter::Contrast(_) | Filter::Invert(_) | Filter::Opacity(_) => {
            COLOR_FILTER
        }
        _ => COLOR_FILTER_MATRIX,
    }
}

/// The least one pixel of a gradient costs when it is made from a table with
/// `table` work a pixel: the lesser of full resolution written to the layer
/// and a quarter of the resolution scaled up and written (which costs more
/// than full resolution for all but conic gradients).
pub const fn gradient_floor(table: u64) -> u64 {
    let quarter = table / 16 + UPSCALE_QUARTER + COPY;
    let full = table + COPY;
    if quarter < full { quarter } else { full }
}

/// The work of one frame or layer.
#[derive(Debug)]
pub(crate) struct Work {
    spent: u64,
    cap: u64,
    /// The refusal was reported to the compat log.
    reported: bool,
    /// Something was refused.
    refused: bool,
    /// Content was lost: a drawing call was past the hard stop. Set through
    /// `&self` too, because the places that notice (is there anything left
    /// to draw?) only read the work.
    dropped: AtomicBool,
}

impl Work {
    pub fn new(cap: u64) -> Self {
        Self {
            spent: 0,
            cap,
            reported: false,
            refused: false,
            dropped: AtomicBool::new(false),
        }
    }

    pub fn spent(&self) -> u64 {
        self.spent
    }

    /// Whether anything was simplified or dropped.
    pub fn refused(&self) -> bool {
        self.refused
    }

    /// Whether content was lost (not just simplified): a drawing call ran
    /// into the hard stop.
    pub fn dropped(&self) -> bool {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Charge `units` for an effect, if it fits under the cap. When it does
    /// not, nothing is charged, `what` is reported (once per frame) and the
    /// caller does the simple thing.
    pub fn effect(&mut self, units: u64, what: &str) -> bool {
        if self.spent.saturating_add(units) <= self.cap {
            self.spent += units;
            return true;
        }
        self.refuse(what);
        false
    }

    /// Whether `units` of effect fit under the cap. Nothing is charged or
    /// reported.
    pub fn fits(&self, units: u64) -> bool {
        self.spent.saturating_add(units) <= self.cap
    }

    /// Something was drawn in a simpler form than asked for (but within the
    /// cap): the layer is not what a larger cap would give. Reported once
    /// per frame like a refusal.
    pub fn note(&mut self, what: &str) {
        self.refuse(what);
    }

    /// Charge `units` for drawing. Drawing goes on past the cap (the simple
    /// forms of everything else still draw) until one and a quarter times the
    /// cap is spent.
    pub fn draw(&mut self, units: u64, what: &str) -> bool {
        if self.spent.saturating_add(units) <= self.cap.saturating_add(self.cap / 4) {
            self.spent += units;
            return true;
        }
        self.dropped.store(true, Ordering::Relaxed);
        self.refuse(what);
        false
    }

    /// Nothing more can be drawn: even the least drawing call is past the
    /// hard stop. The rest of a list is then skipped at once (a million
    /// items cost a third of a second just to be refused one by one).
    pub fn stopped(&self) -> bool {
        let stopped = self.spent.saturating_add(CALL) > self.cap.saturating_add(self.cap / 4);
        if stopped {
            self.dropped.store(true, Ordering::Relaxed);
        }
        stopped
    }

    fn refuse(&mut self, what: &str) {
        self.refused = true;
        if !self.reported {
            self.reported = true;
            ferrite_gfx::compat::report(
                CompatArea::Paint,
                "paint budget exceeded (simplified)",
                &format!(
                    "{what}: effects and then content past the work budget are drawn in a simpler way or not at all"
                ),
            );
        }
    }
}
