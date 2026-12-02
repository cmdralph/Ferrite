//! Text services shared by every inline formatting context of a layout tree:
//! the bounded LRU shaping cache, the font-metrics cache, and the side table
//! of glyph clusters used by text hit testing.
//!
//! # Shaping cache
//!
//! Layout shapes each text item (one style, one bidi level run) through
//! [`TextMeasurer::shape`]. Results are cached across layouts keyed by
//! `(font, size, direction, text)`. The font is the [`FontId`] the measurer
//! resolved from the style's `FontDescriptor`, which is equivalent to keying
//! by descriptor for a given measurer and stays correct when `@font-face`
//! registration changes what a descriptor resolves to. The cache is cleared
//! when a different measurer is used.
//!
//! Eviction is least-recently-used in batches: every hit or insert stamps the
//! entry with a counter; when the cache exceeds [`MAX_ENTRIES`] entries or
//! [`MAX_BYTES`] bytes, the older half (by stamp) is dropped. That is O(1)
//! amortized per insert and keeps whatever the current and recent layouts
//! used.
//!
//! # Direction
//!
//! The measurer's contract is "glyphs in visual left-to-right order". A
//! platform shaper given right-to-left text returns visual order (clusters
//! decreasing); a shaper that does not do bidi (the Ahem test font) returns
//! logical order. [`TextCache::shape`] normalizes right-to-left runs so
//! that glyphs are always in visual order with non-increasing clusters, and
//! left-to-right runs have non-decreasing clusters (UAX #9 L2 for the run).

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use ferrite_gfx::{FontId, FontMetrics, ShapedGlyph, ShapedText, TextMeasurer};

use crate::fragment::TextFragment;
use crate::fxhash::FxHashMap;

/// Bound on cached shaping results.
pub(crate) const MAX_ENTRIES: usize = 100_000;
/// Bound on the approximate memory held by cached shaping results.
pub(crate) const MAX_BYTES: usize = 64 << 20;
/// Bound on cached font metrics (cleared wholesale when exceeded).
const MAX_METRICS: usize = 16_384;

#[derive(Debug)]
struct Entry {
    shaped: Arc<ShapedText>,
    stamp: u64,
    bytes: usize,
}

/// Cluster map of one text fragment for hit testing (see
/// [`TextCache::record_hit_info`]).
#[derive(Debug)]
pub(crate) struct HitInfo {
    frag: Weak<TextFragment>,
    /// Source byte offset of each glyph's cluster, in fragment glyph order
    /// (runs concatenated).
    pub offsets: Box<[u32]>,
    /// Source offset just past the fragment's text.
    pub end: u32,
    /// Glyphs are in right-to-left order (offsets decrease left to right).
    pub rtl: bool,
}

type ShapeKey = (FontId, u32, bool);

/// Shaping and metrics caches kept by a [`crate::LayoutTree`] across layouts.
#[derive(Debug, Default)]
pub(crate) struct TextCache {
    shaped: FxHashMap<ShapeKey, HashMap<Box<str>, Entry>>,
    entries: usize,
    bytes: usize,
    clock: u64,
    metrics: FxHashMap<(FontId, u32), FontMetrics>,
    /// Data address of the measurer the caches were filled with.
    measurer: usize,
    /// Glyph clusters of text fragments whose glyph-to-source mapping is not
    /// the trivial one, keyed by the fragment's address. The `Weak` keeps
    /// the address from being reused while the entry exists.
    hits: FxHashMap<usize, HitInfo>,
    hits_purged_at: usize,
    pub(crate) hits_enabled: bool,
}

fn entry_bytes(text: &str, s: &ShapedText) -> usize {
    text.len() + s.glyphs.len() * std::mem::size_of::<ShapedGlyph>() + 64
}

impl TextCache {
    /// Called at the start of each layout pass with that pass's measurer.
    pub(crate) fn begin(&mut self, measurer: &dyn TextMeasurer) {
        let addr = measurer as *const dyn TextMeasurer as *const () as usize;
        if addr != self.measurer {
            self.shaped.clear();
            self.metrics.clear();
            self.entries = 0;
            self.bytes = 0;
            self.measurer = addr;
        }
        self.hits_enabled = true;
    }

    /// Number of cached shaping results (tests and statistics).
    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.entries
    }

    /// Shape `text` in `font` at `size`; `rtl` selects right-to-left
    /// visual order (see the module docs). `shaped_count` is incremented
    /// on a cache miss.
    pub(crate) fn shape(
        &mut self,
        measurer: &dyn TextMeasurer,
        text: &str,
        font: FontId,
        size: f32,
        rtl: bool,
        shaped_count: &mut u32,
    ) -> Arc<ShapedText> {
        self.clock += 1;
        let k = (font, size.to_bits(), rtl);
        if let Some(e) = self.shaped.get_mut(&k).and_then(|m| m.get_mut(text)) {
            e.stamp = self.clock;
            return e.shaped.clone();
        }
        *shaped_count = shaped_count.saturating_add(1);
        let s = Arc::new(normalize(measurer.shape(text, font, size), text, rtl));
        let bytes = entry_bytes(text, &s);
        if self.entries >= MAX_ENTRIES || self.bytes + bytes > MAX_BYTES {
            self.evict_older_half();
        }
        self.entries += 1;
        self.bytes += bytes;
        self.shaped.entry(k).or_default().insert(
            Box::from(text),
            Entry {
                shaped: s.clone(),
                stamp: self.clock,
                bytes,
            },
        );
        s
    }

    /// Drop the least recently used half of the shaping cache.
    fn evict_older_half(&mut self) {
        let mut stamps: Vec<u64> = self
            .shaped
            .values()
            .flat_map(|m| m.values().map(|e| e.stamp))
            .collect();
        if stamps.is_empty() {
            return;
        }
        let mid = stamps.len() / 2;
        let (_, &mut threshold, _) = stamps.select_nth_unstable(mid);
        let mut entries = 0;
        let mut bytes = 0;
        for m in self.shaped.values_mut() {
            m.retain(|_, e| {
                let keep = e.stamp > threshold;
                if keep {
                    entries += 1;
                    bytes += e.bytes;
                }
                keep
            });
        }
        self.shaped.retain(|_, m| !m.is_empty());
        self.entries = entries;
        self.bytes = bytes;
    }

    /// Metrics of `font` at `size`, with non-finite values zeroed.
    pub(crate) fn metrics(
        &mut self,
        measurer: &dyn TextMeasurer,
        font: FontId,
        size: f32,
    ) -> FontMetrics {
        if self.metrics.len() >= MAX_METRICS {
            self.metrics.clear();
        }
        *self
            .metrics
            .entry((font, size.to_bits()))
            .or_insert_with(|| {
                let mut m = measurer.metrics(font, size);
                for v in [
                    &mut m.ascent,
                    &mut m.descent,
                    &mut m.line_gap,
                    &mut m.x_height,
                    &mut m.cap_height,
                    &mut m.underline_offset,
                    &mut m.underline_thickness,
                    &mut m.zero_advance,
                ] {
                    if !v.is_finite() {
                        *v = 0.0;
                    }
                    *v = v.clamp(-1.0e6, 1.0e6);
                }
                m
            })
    }

    /// Remember the glyph-to-source map of a text fragment whose mapping is
    /// not trivial (see `inline::fragments`).
    pub(crate) fn record_hit_info(
        &mut self,
        frag: &Arc<TextFragment>,
        offsets: Box<[u32]>,
        end: u32,
        rtl: bool,
    ) {
        if !self.hits_enabled {
            return;
        }
        let key = hit_key(frag);
        self.hits.insert(
            key,
            HitInfo {
                frag: Arc::downgrade(frag),
                offsets,
                end,
                rtl,
            },
        );
        // Purge entries of dropped fragments when the table doubled.
        if self.hits.len() > 2 * self.hits_purged_at + 4096 {
            self.hits.retain(|_, h| h.frag.strong_count() > 0);
            self.hits_purged_at = self.hits.len();
        }
    }

    /// The cluster map of `frag`, if one was recorded.
    pub(crate) fn hit_info(&self, frag: &Arc<TextFragment>) -> Option<&HitInfo> {
        let h = self.hits.get(&hit_key(frag))?;
        let live = h.frag.upgrade()?;
        Arc::ptr_eq(&live, frag).then_some(h)
    }
}

/// Side-table key of a text fragment: its address without the low bits
/// (allocations are at least 16-byte aligned), so that FxHash spreads keys
/// over the low bucket bits.
#[inline]
fn hit_key(frag: &Arc<TextFragment>) -> usize {
    (Arc::as_ptr(frag) as usize) >> 4
}

/// Make every value finite, then put the glyphs of a run in visual order:
/// non-decreasing clusters for left-to-right runs, non-increasing for
/// right-to-left runs. Positions are recomputed from the advances when the
/// order changes.
fn normalize(mut s: ShapedText, text: &str, rtl: bool) -> ShapedText {
    let len = u32::try_from(text.len()).unwrap_or(u32::MAX);
    for g in &mut s.glyphs {
        if !g.advance.is_finite() {
            g.advance = 0.0;
        }
        g.advance = g.advance.clamp(-1.0e6, 1.0e6);
        if !g.x.is_finite() {
            g.x = 0.0;
        }
        if !g.y.is_finite() {
            g.y = 0.0;
        }
        g.y = g.y.clamp(-1.0e6, 1.0e6);
        // Hostile backends: a cluster outside the text, or not on a char
        // boundary, is moved to the previous boundary.
        let mut c = g.cluster.min(len);
        while c > 0 && !text.is_char_boundary(c as usize) {
            c -= 1;
        }
        g.cluster = c;
    }
    if !s.width.is_finite() {
        s.width = 0.0;
    }
    let n = s.glyphs.len();
    if n < 2 {
        return s;
    }
    let increasing = s.glyphs.windows(2).all(|w| w[0].cluster <= w[1].cluster);
    let decreasing = s.glyphs.windows(2).all(|w| w[0].cluster >= w[1].cluster);
    let ok = if rtl { decreasing } else { increasing };
    if ok {
        return s;
    }
    // Logical order wanted from the cluster values: sort stably by cluster
    // (keeps glyphs of one cluster in shaper order), then reverse cluster
    // groups for right-to-left runs.
    let mut glyphs = std::mem::take(&mut s.glyphs);
    glyphs.sort_by_key(|g| g.cluster);
    if rtl {
        let mut out: Vec<ShapedGlyph> = Vec::with_capacity(n);
        let mut end = glyphs.len();
        while end > 0 {
            let c = glyphs[end - 1].cluster;
            let mut start = end - 1;
            while start > 0 && glyphs[start - 1].cluster == c {
                start -= 1;
            }
            out.extend_from_slice(&glyphs[start..end]);
            end = start;
        }
        glyphs = out;
    }
    let mut x = 0.0;
    for g in &mut glyphs {
        g.x = x;
        x += g.advance;
    }
    s.glyphs = glyphs;
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};

    #[test]
    fn rtl_runs_are_reversed_into_visual_order() {
        let mut c = TextCache::default();
        c.begin(&AhemFont);
        let mut n = 0;
        let s = c.shape(&AhemFont, "abc", AHEM_FONT_ID, 10.0, true, &mut n);
        let clusters: Vec<u32> = s.glyphs.iter().map(|g| g.cluster).collect();
        assert_eq!(clusters, vec![2, 1, 0]);
        let xs: Vec<f32> = s.glyphs.iter().map(|g| g.x).collect();
        assert_eq!(xs, vec![0.0, 10.0, 20.0]);
        let s = c.shape(&AhemFont, "abc", AHEM_FONT_ID, 10.0, false, &mut n);
        assert_eq!(s.glyphs[0].cluster, 0);
        assert_eq!(n, 2);
    }

    #[test]
    fn lru_keeps_recent_entries() {
        let mut c = TextCache::default();
        c.begin(&AhemFont);
        let mut n = 0;
        for i in 0..MAX_ENTRIES {
            c.shape(
                &AhemFont,
                &format!("w{i}"),
                AHEM_FONT_ID,
                10.0,
                false,
                &mut n,
            );
            // Keep touching an old entry: it must survive eviction.
            c.shape(&AhemFont, "keep", AHEM_FONT_ID, 10.0, false, &mut n);
        }
        // One batch eviction happened (half the entries), then two inserts.
        assert!(c.len() <= MAX_ENTRIES / 2 + 3, "{}", c.len());
        let before = n;
        c.shape(&AhemFont, "keep", AHEM_FONT_ID, 10.0, false, &mut n);
        assert_eq!(n, before, "recently used entry was evicted");
        c.shape(&AhemFont, "w0", AHEM_FONT_ID, 10.0, false, &mut n);
        assert_eq!(n, before + 1, "old entry should have been evicted");
    }
}
