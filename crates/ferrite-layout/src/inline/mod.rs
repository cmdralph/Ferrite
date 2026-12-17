//! Inline formatting contexts (CSS 2.1 §9.4.2, §10.6.1, §10.8; CSS Inline 3;
//! CSS Text 3/4; CSS Writing Modes 3 §2; CSS Pseudo 4 §2.2–2.3; CSS Overflow
//! 3 §5.1).
//!
//! Interface used by block layout ([`crate::flow`]):
//! - [`layout`]: lay out the inline-level children of a block container
//!   into [`LineFragment`]s, shortening line boxes beside floats through
//!   [`crate::float::FloatContext::available_inline_space`], moving lines
//!   below floats when nothing fits (CSS 2.1 §9.5) and placing floats met in
//!   the inline content.
//! - [`intrinsic`]: min-/max-content contributions of the inline content
//!   (CSS Sizing 3 §5, used by shrink-to-fit and tables).
//! - [`layout_marker`]: an outside list marker fragment.
//!
//! # Pipeline
//!
//! 1. [`prepare`] (cached per container box, width-independent): one string
//!    per IFC after white space processing Phase I ([`whitespace`]) and
//!    `text-transform` ([`transform`]); inline boxes ([`IBox`]) and
//!    [`Item`]s; bidi levels ([`bidi`]); shaping per text item and bidi
//!    level run through the cross-layout LRU cache ([`text::TextCache`]);
//!    per-byte advances (prefix sums, `letter-spacing` and `word-spacing`
//!    included) and flags; tab stops; soft wrap opportunities ([`breaks`]).
//!    `::first-line` content is prepared a second time with first-line
//!    styles; `::first-letter` becomes a synthetic inline box (around the
//!    letter and its punctuation, by Unicode general category, also when
//!    the punctuation is in an earlier text such as `::before` content);
//!    lowercase letters in `font-variant: small-caps` text become
//!    uppercase letters at 0.7 times the size (synthesized small caps).
//! 2. [`line`]: greedy line breaking with prefix sums (inline box edges and
//!    atomic inline widths as sparse extras), white space Phase II
//!    (trimming, hanging, tab stops), emergency breaks for `overflow-wrap`,
//!    soft hyphens, floats. Each line becomes a list of leaves (text runs of
//!    one bidi level, atomic inlines, tabs, placeholders) and line boxes.
//! 3. [`fragments`]: `vertical-align` with the strut (including the
//!    `top`/`bottom` pass), UAX #9 L1/L2 reordering, reordering-induced box
//!    fragmentation with edges assigned in visual order (Writing Modes 3
//!    §2.4.5), `text-align`/`text-align-last`, justification, `text-indent`,
//!    `text-overflow: ellipsis`, and the fragments. On a first line with
//!    `::first-line` styles the first-line box is an inline box inside the
//!    block's root inline box (aligned by its `vertical-align`, and given a
//!    fragment when it has a background or text decorations).
//!
//! Text hit testing ([`hit_text_offset`]) maps an x position to a source
//! offset through glyph clusters.

pub(crate) mod bidi;
pub(crate) mod breaks;
mod fragments;
mod intrinsic;
mod line;
pub(crate) mod prepare;
pub(crate) mod text;
pub(crate) mod transform;
pub(crate) mod whitespace;

use std::ops::Range;
use std::sync::Arc;

use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_dom::NodeId;
use ferrite_gfx::{FontId, FontMetrics, Rect, ShapedText, SideOffsets};

pub(crate) use intrinsic::intrinsic;
pub(crate) use line::{LayoutBufs, layout};
pub(crate) use prepare::prepared;
pub(crate) use text::TextCache;

use crate::box_tree::{BoxId, BoxKind};
use crate::flow::{Hoisted, Layouter};
use crate::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, GlyphRunData, LineFragment, PositionedGlyph,
    TextFragment,
};
use breaks::Brk;

/// Per-byte flag: a collapsible space (removed at line starts and ends).
pub(crate) const F_COLLAPSIBLE: u8 = 1;
/// Preserved white space that hangs at the end of a line (`pre-wrap`).
pub(crate) const F_HANG: u8 = 2;
/// A word separator (justification opportunity, `word-spacing`).
pub(crate) const F_SEP: u8 = 4;
/// `text-wrap-mode: nowrap`.
pub(crate) const F_NOWRAP: u8 = 8;
/// `overflow-wrap: anywhere` / `word-break: break-word`: emergency breaks
/// that also count for min-content.
pub(crate) const F_OW_ANY: u8 = 16;
/// `overflow-wrap: break-word`: emergency breaks only.
pub(crate) const F_OW_BW: u8 = 32;
/// `word-break: break-all`.
pub(crate) const F_BREAK_ALL: u8 = 64;
/// `word-break: keep-all`.
pub(crate) const F_KEEP_ALL: u8 = 128;

/// An inline box (or the root inline box of the container) in a prepared IFC.
#[derive(Clone, Debug)]
pub(crate) struct IBox {
    pub node: Option<NodeId>,
    pub pseudo: Option<PseudoElement>,
    pub style: Arc<ComputedStyle>,
    pub metrics: FontMetrics,
    pub line_height: f32,
    /// Has the inline-start / inline-end edge (block-in-inline splitting).
    pub first: bool,
    pub last: bool,
    /// Parent inline box (index into `PreparedIfc::boxes`).
    pub parent: u32,
    pub depth: u32,
    pub nowrap: bool,
}

/// A run of text with one style.
#[derive(Clone, Debug)]
pub(crate) struct TextItem {
    pub node: NodeId,
    pub generated: bool,
    /// The source text of the box (char boundaries for hit testing).
    pub src: Arc<str>,
    pub style: Arc<ComputedStyle>,
    pub font: FontId,
    pub size: f32,
    pub metrics: FontMetrics,
    /// Byte range in `PreparedIfc::text`.
    pub range: Range<u32>,
    /// Collapsed-to-source segments in `PreparedIfc::src_maps`, relative to
    /// `map_base` (several items share the map of one text box).
    pub src_map: Range<u32>,
    pub map_base: u32,
    /// Shaped segments (`PreparedIfc::segs`) covering `range`.
    pub segs: Range<u32>,
    /// Transforms kept every character's UTF-8 length.
    pub exact: bool,
    pub letter_spacing: f32,
    /// `word-spacing` as (px, percent of the separator's advance).
    pub word_spacing: (f32, f32),
    /// The hyphen shown at a soft hyphen break (CSS Text 3 §5.4).
    pub hyphen: Option<Arc<ShapedText>>,
}

#[derive(Clone, Debug)]
pub(crate) enum Item {
    Text(TextItem),
    Start { ibox: u32, pos: u32 },
    End { ibox: u32, pos: u32 },
    Atomic { id: BoxId, pos: u32 },
    Float { id: BoxId, pos: u32 },
    Abspos { id: BoxId, pos: u32 },
    Br { pos: u32 },
    Wbr { pos: u32 },
}

impl Item {
    pub(crate) fn pos(&self) -> u32 {
        match self {
            Item::Text(t) => t.range.start,
            Item::Start { pos, .. }
            | Item::End { pos, .. }
            | Item::Atomic { pos, .. }
            | Item::Float { pos, .. }
            | Item::Abspos { pos, .. }
            | Item::Br { pos, .. }
            | Item::Wbr { pos } => *pos,
        }
    }
}

/// A shaped run: part of one text item with one bidi level. Glyphs are in
/// visual order (see [`text`]); clusters are relative to `start`.
#[derive(Clone, Debug)]
pub(crate) struct Seg {
    pub start: u32,
    pub end: u32,
    pub level: u8,
    pub shaped: Arc<ShapedText>,
}

/// A preserved tab (CSS Text 3 §4.1.2 rule 2, §4.2).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tab {
    pub pos: u32,
    /// Distance between tab stops (0: tabs are not rendered).
    pub interval: f32,
    /// A tab advancing less than this (0.5ch) goes to the next stop.
    pub min_gap: f32,
}

/// Width-independent preparation of one inline formatting context.
#[derive(Debug)]
pub(crate) struct PreparedIfc {
    pub text: String,
    pub items: Vec<Item>,
    pub boxes: Vec<IBox>,
    pub segs: Vec<Seg>,
    /// Exclusive prefix sums of per-byte advances: the text width of
    /// `[a, b)` is `cum[b] - cum[a]` (tabs excluded).
    pub cum: Vec<f32>,
    /// Per-byte `F_*` flags.
    pub flags: Vec<u8>,
    /// Sorted soft wrap opportunities.
    pub breaks: Vec<Brk>,
    /// Bidi embedding level per byte; empty when everything is at level 0.
    pub levels: Vec<u8>,
    /// Paragraph start offsets and embedding levels (with `levels`).
    pub paras: Vec<(u32, u8)>,
    /// Paragraph embedding level from the container's `direction`.
    pub base_level: u8,
    pub tabs: Vec<Tab>,
    /// `(start, ibox)` of text items, atomic inlines and forced breaks,
    /// sorted by start.
    pub runs: Vec<(u32, u32)>,
    /// Any content that makes line boxes non-empty (CSS 2.1 §9.4.2).
    pub has_content: bool,
    /// Collapsed-to-source offset segments of all text items.
    pub src_maps: Vec<(u32, u32)>,
    /// The same content prepared with `::first-line` styles.
    pub first_line: Option<Arc<PreparedIfc>>,
    /// In a `::first-line` variant (whose root box, `boxes[0]`, is the
    /// `::first-line` box): the block container's own root inline box,
    /// whose strut is part of the first line too, and in which the
    /// `::first-line` box is aligned (`vertical-align`, CSS 2.1 §5.12.1).
    pub outer_root: Option<IBox>,
    /// An ancestor-or-self block's `::first-line` or `::first-letter` style
    /// applied when this was prepared: the content then depends on the
    /// block tree above it (`crate::incremental` clears it when that
    /// changes).
    pub pseudo_origin: bool,
}

impl PreparedIfc {
    /// Empty content with these inline boxes (the root box first).
    pub(crate) fn empty(boxes: Vec<IBox>) -> Self {
        Self {
            text: String::new(),
            items: Vec::new(),
            boxes,
            segs: Vec::new(),
            cum: Vec::new(),
            flags: Vec::new(),
            breaks: Vec::new(),
            levels: Vec::new(),
            paras: Vec::new(),
            base_level: 0,
            tabs: Vec::new(),
            runs: Vec::new(),
            has_content: false,
            src_maps: Vec::new(),
            first_line: None,
            outer_root: None,
            pseudo_origin: false,
        }
    }

    /// The paragraph embedding level at byte `pos`.
    pub(crate) fn para_level(&self, pos: usize) -> u8 {
        if self.paras.is_empty() {
            return self.base_level;
        }
        let i = self.paras.partition_point(|&(s, _)| s as usize <= pos);
        i.checked_sub(1)
            .and_then(|i| self.paras.get(i))
            .map_or(self.base_level, |p| p.1)
    }

    /// The bidi level of byte `pos`.
    #[inline]
    pub(crate) fn level(&self, pos: usize) -> u8 {
        self.levels.get(pos).copied().unwrap_or(self.base_level)
    }

    #[inline]
    pub(crate) fn flag(&self, pos: usize) -> u8 {
        self.flags.get(pos).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn cum_at(&self, pos: usize) -> f32 {
        self.cum.get(pos).copied().unwrap_or(0.0)
    }

    /// The text item covering byte `pos`, by index.
    pub(crate) fn text_item_at(&self, pos: usize) -> Option<(usize, &TextItem)> {
        let pos = u32::try_from(pos).unwrap_or(u32::MAX);
        // Items are sorted by position; find the last text item starting at
        // or before `pos`.
        let mut i = self.items.partition_point(|it| it.pos() <= pos);
        while i > 0 {
            i -= 1;
            if let Some(Item::Text(t)) = self.items.get(i) {
                return (t.range.start <= pos && pos < t.range.end).then_some((i, t));
            }
            if self.items.get(i).is_some_and(|it| it.pos() < pos) {
                return None;
            }
        }
        None
    }

    /// Map a collapsed offset of text item `t` to a source byte offset in
    /// its text node (snapped to a char boundary).
    pub(crate) fn source_offset(&self, t: &TextItem, c: u32) -> usize {
        let map = self
            .src_maps
            .get(t.src_map.start as usize..t.src_map.end as usize)
            .unwrap_or(&[]);
        let rel = c.saturating_sub(t.map_base);
        let idx = map.partition_point(|&(o, _)| o <= rel);
        let mut s = match idx.checked_sub(1).and_then(|i| map.get(i)) {
            Some(&(o, s)) => (s + (rel - o)) as usize,
            None => rel as usize,
        };
        s = s.min(t.src.len());
        while s > 0 && !t.src.is_char_boundary(s) {
            s -= 1;
        }
        s
    }
}

/// Output of [`layout`].
#[derive(Default)]
pub(crate) struct IfcOutput {
    /// Lines relative to the content box origin at `top`.
    pub lines: Vec<LineFragment>,
    /// BFC block position of the content top, when margins were resolved.
    pub top: Option<f32>,
    pub height: f32,
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    /// Hoisted boxes in BFC coordinates.
    pub hoisted: Vec<Hoisted>,
}

/// The source byte offset under `local_x` (relative to the fragment's left
/// edge) in a text fragment, using the glyph clusters recorded at layout
/// (CSS hit testing for selection and carets). Within a cluster of several
/// characters (ligatures) the width is divided evenly.
pub(crate) fn hit_text_offset(
    cache: &TextCache,
    t: &Arc<TextFragment>,
    local_x: f32,
) -> Option<usize> {
    let range = t.source_range.clone()?;
    let xs: Vec<f32> = t
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter().map(|g| g.x))
        .collect();
    let width = t.rect.width();
    let glyph_at = |x: f32| -> Option<(usize, f32, f32)> {
        if xs.is_empty() {
            return None;
        }
        let mut best = 0;
        for (i, gx) in xs.iter().enumerate() {
            if *gx <= x {
                best = i;
            }
        }
        let x0 = xs.get(best).copied().unwrap_or(0.0);
        let x1 = xs
            .iter()
            .skip(best + 1)
            .copied()
            .find(|v| *v > x0)
            .unwrap_or(width.max(x0));
        Some((best, x0, x1))
    };
    let local_x = if local_x.is_finite() { local_x } else { 0.0 };
    match cache.hit_info(t) {
        Some(h) => {
            let Some((gi, x0, x1)) = glyph_at(local_x) else {
                return Some(range.start);
            };
            let o = *h.offsets.get(gi)? as usize;
            // The cluster's extent in the source: up to the next glyph with
            // a different offset (in logical order).
            let next = if h.rtl {
                h.offsets
                    .iter()
                    .take(gi)
                    .rev()
                    .copied()
                    .find(|&v| v as usize > o)
            } else {
                h.offsets
                    .iter()
                    .skip(gi + 1)
                    .copied()
                    .find(|&v| v as usize > o)
            }
            .map_or(h.end as usize, |v| v as usize)
            .max(o);
            let frac = if x1 > x0 {
                ((local_x - x0) / (x1 - x0)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let frac = if h.rtl { 1.0 - frac } else { frac };
            Some(snap_between(o, next, frac))
        }
        None => {
            // Trivial mapping: one glyph per visible character of `text`
            // (soft hyphens and other invisible characters have none), in
            // logical order, 1:1 with the source range.
            let (gi, x0, x1) = match glyph_at(local_x) {
                Some(g) => g,
                None => return Some(range.start),
            };
            let after = x1 > x0 && local_x >= (x0 + x1) / 2.0;
            let ci = gi + usize::from(after);
            let byte = t
                .text
                .char_indices()
                .filter(|&(_, c)| c.is_ascii() || !prepare::is_invisible(c))
                .nth(ci)
                .map_or(t.text.len(), |(b, _)| b);
            Some((range.start + byte).min(range.end.max(range.start)))
        }
    }
}

/// The caret offset `frac` of the way through a cluster spanning source
/// bytes `[a, b)` (an even split by bytes, rounded to the nearer end when
/// the cluster is one character).
fn snap_between(a: usize, b: usize, frac: f32) -> usize {
    if b <= a {
        return a;
    }
    if frac >= 0.5 { b } else { a }
}

/// An outside list marker (CSS Lists 3 §3.1), placed so that its end edge
/// touches the list item's content box start and its baseline matches the
/// item's first line baseline.
pub(crate) fn layout_marker(
    l: &mut Layouter<'_>,
    marker: BoxId,
    first_baseline: Option<f32>,
    content_left: f32,
    content_top: f32,
) -> Option<Fragment> {
    let mb = l.b(marker);
    let BoxKind::Marker(text) = &mb.kind else {
        return None;
    };
    let style = mb.style.clone();
    let (font, m, _, size) = prepare::metrics_for(l, &style);
    let mut count = 0;
    let shaped = l
        .text
        .shape(l.ctx.text, text, font, size, false, &mut count);
    l.stats.text_runs_shaped = l.stats.text_runs_shaped.saturating_add(count);
    let w = shaped.width;
    let h = m.ascent + m.descent;
    let baseline = first_baseline.unwrap_or(content_top + m.ascent);
    let mut runs: Vec<GlyphRunData> = Vec::new();
    for g in &shaped.glyphs {
        let pg = PositionedGlyph {
            id: g.id,
            x: g.x,
            y: g.y,
        };
        match runs.last_mut() {
            Some(r) if r.font == g.font && r.is_color == g.is_color => r.glyphs.push(pg),
            _ => runs.push(GlyphRunData {
                font: g.font,
                size,
                glyphs: vec![pg],
                is_color: g.is_color,
            }),
        }
    }
    let node = mb.node?;
    let tf = TextFragment {
        node,
        style: style.clone(),
        rect: Rect::new(0.0, 0.0, w, h),
        baseline: m.ascent,
        runs,
        metrics: m,
        source_range: None,
        text: text.clone(),
    };
    let rect = Rect::new(content_left - w, baseline - m.ascent, w, h);
    Some(Fragment::Box(Arc::new(BoxFragment {
        node: Some(node),
        pseudo: mb.pseudo,
        style,
        kind: BoxFragmentKind::Marker,
        border_box: rect,
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children: vec![Fragment::Text(Arc::new(tf))],
        scrollable_overflow: Rect::new(0.0, 0.0, w, h),
        baseline: Some(m.ascent),
        scroll_id: None,
    })))
}
