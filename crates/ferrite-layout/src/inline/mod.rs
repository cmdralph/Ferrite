//! Inline formatting context (CSS 2.1 §9.4.2, §10.6.1, §10.8; CSS Text 3;
//! CSS Inline 3). FIRST VERSION.
//!
//! Interface used by block layout ([`crate::flow`]):
//! - [`layout`]: lay out the inline-level children of a block container
//!   into [`LineFragment`]s, shortening line boxes beside floats through
//!   [`crate::float::FloatContext::available_inline_space`] and placing
//!   floats met in the inline content.
//! - [`intrinsic`]: min-/max-content widths of the inline content.
//! - [`layout_marker`]: an outside list marker fragment.
//!
//! Pipeline: [`prepare`] flattens the inline box tree into one string per
//! IFC (white space collapsed, `text-transform` applied, U+FFFC standing in
//! for atomic inlines) plus a list of [`Item`]s, shapes each text item once
//! through [`TextCache`] (cached by text, font and size across layouts) and
//! computes UAX #14 break opportunities with `unicode-linebreak`. The result
//! is cached per container box. [`layout`] then measures with a prefix-sum
//! array, breaks lines greedily, and builds the fragments: inline box
//! pieces with [`InlineEdges`], text runs with glyphs and source ranges,
//! and atomic inlines, aligned per `vertical-align` with the strut.
//!
//! Not yet implemented (reported to `ferrite://compat`): bidi reordering,
//! `text-align: justify` (laid out as start), hyphenation, `::first-line`.

pub(crate) mod text;

use std::ops::Range;
use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Direction, OverflowWrap, TextAlign, TextWrapMode, VerticalAlign, WhiteSpaceCollapse, WordBreak,
};
use ferrite_dom::NodeId;
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{FontId, FontMetrics, Point, Rect, ShapedText, SideOffsets};
use unicode_linebreak::BreakOpportunity;

pub(crate) use text::TextCache;

use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::{BoxOutput, Cb, Hoisted, IntrinsicSizes, Layouter, Seq, WidthMode, positioned};
use crate::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, GlyphRunData, InlineEdges, LineFragment,
    PositionedGlyph, TextFragment,
};
use crate::style::{border, clamp_len, lp, margins_zero_auto, non_neg, padding};

/// An inline box (or the root inline box of the container) in a prepared IFC.
#[derive(Clone, Debug)]
pub(crate) struct IBox {
    pub box_id: Option<BoxId>,
    pub style: Arc<ComputedStyle>,
    pub metrics: FontMetrics,
    pub line_height: f32,
    /// Has the inline-start / inline-end edge (block-in-inline splitting).
    pub first: bool,
    pub last: bool,
    /// Parent inline box (for nested alignment in later versions).
    #[allow(dead_code)]
    pub parent: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct TextItem {
    pub node: NodeId,
    pub generated: bool,
    /// Index of the inline box whose style the text uses.
    pub ibox: u32,
    pub range: Range<u32>,
    #[allow(dead_code)]
    pub font: FontId,
    pub size: f32,
    pub shaped: Arc<ShapedText>,
    /// Glyph pen positions including letter/word spacing.
    pub glyph_x: Option<Arc<[f32]>>,
    /// Collapsed-offset → source-offset segments (relative offsets).
    pub src_map: Range<u32>,
    pub collapsible: bool,
    pub nowrap: bool,
    pub can_break_anywhere: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Item {
    Text(TextItem),
    Start {
        ibox: u32,
        pos: u32,
    },
    End {
        ibox: u32,
        pos: u32,
    },
    Atomic {
        id: BoxId,
        ibox: u32,
        pos: u32,
    },
    Float {
        id: BoxId,
        pos: u32,
    },
    Abspos {
        id: BoxId,
        pos: u32,
    },
    Br {
        #[allow(dead_code)]
        ibox: u32,
        pos: u32,
    },
    Wbr {
        pos: u32,
    },
}

impl Item {
    fn pos(&self) -> u32 {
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

/// Width-independent preparation of one inline formatting context.
#[derive(Debug)]
pub(crate) struct PreparedIfc {
    pub text: String,
    pub items: Vec<Item>,
    pub boxes: Vec<IBox>,
    /// Advance deltas per byte (index `cluster + 1`), text only.
    pub text_adv: Vec<f32>,
    /// Prefix sums of `text_adv`: text-only width of `[a, b)` is
    /// `text_cum[b] - text_cum[a]`.
    pub text_cum: Vec<f32>,
    /// Sorted break opportunities `(position, mandatory)`.
    pub breaks: Vec<(u32, bool)>,
    /// Any content that makes line boxes non-empty (CSS 2.1 §9.4.2).
    pub has_content: bool,
    /// For each byte, the index of the text item covering it (u32::MAX if none).
    pub byte_item: Vec<u32>,
    /// Collapsed-to-source offset segments of all text items.
    pub src_maps: Vec<(u32, u32)>,
}

/// Bound on the text of one IFC (longer content is truncated, reported).
const MAX_IFC_TEXT: usize = 16 << 20;

fn metrics_for(l: &mut Layouter<'_>, style: &ComputedStyle) -> (FontId, FontMetrics, f32) {
    let font = l.font(style);
    let size = non_neg(style.font_size()).min(10_000.0);
    let m = l.text.metrics(l.ctx.text, font, size);
    let normal = m.ascent + m.descent + m.line_gap;
    let lh = non_neg(style.font.line_height.resolve(size, normal));
    (font, m, lh)
}

/// Prepare (or fetch the cached) inline content of container `id`.
pub(crate) fn prepared(l: &mut Layouter<'_>, id: BoxId) -> Arc<PreparedIfc> {
    if let Some(p) = &l.cache(id).ifc {
        return p.clone();
    }
    let p = Arc::new(prepare(l, id));
    l.cache(id).ifc = Some(p.clone());
    p
}

fn prepare(l: &mut Layouter<'_>, id: BoxId) -> PreparedIfc {
    let container = l.b(id);
    let (_, m0, lh0) = metrics_for(l, &container.style);
    let mut p = PreparedIfc {
        text: String::new(),
        items: Vec::new(),
        boxes: vec![IBox {
            box_id: None,
            style: container.style.clone(),
            metrics: m0,
            line_height: lh0,
            first: true,
            last: true,
            parent: 0,
        }],
        text_adv: Vec::new(),
        text_cum: Vec::new(),
        breaks: Vec::new(),
        has_content: false,
        byte_item: Vec::new(),
        src_maps: Vec::new(),
    };
    let mut prev_space = false;
    let mut extra_breaks: Vec<(u32, bool)> = Vec::new();
    let mut truncated = false;
    // Iterative walk: (box, next child index, ibox index).
    let mut stack: Vec<(BoxId, usize, u32)> = vec![(id, 0, 0)];
    while let Some(top) = stack.last_mut() {
        let (bid, idx, ib) = *top;
        let b = l.b(bid);
        let Some(&c) = b.children.get(idx) else {
            stack.pop();
            if stack.is_empty() {
                break;
            }
            let pos = len32(&p.text);
            p.items.push(Item::End { ibox: ib, pos });
            continue;
        };
        top.1 += 1;
        if p.text.len() > MAX_IFC_TEXT {
            if !truncated {
                truncated = true;
                compat::report(
                    CompatArea::Layout,
                    "inline content length limit",
                    "inline formatting contexts are truncated beyond 16 MiB of text",
                );
            }
            continue;
        }
        let cb = l.b(c);
        let pos = len32(&p.text);
        match (&cb.kind, cb.outer) {
            (_, Outer::Float) => p.items.push(Item::Float { id: c, pos }),
            (_, Outer::Abspos) => p.items.push(Item::Abspos { id: c, pos }),
            (BoxKind::Inline { first, last }, _) => {
                let (_, m, lh) = metrics_for(l, &cb.style);
                let nb = u32::try_from(p.boxes.len()).unwrap_or(u32::MAX);
                p.boxes.push(IBox {
                    box_id: Some(c),
                    style: cb.style.clone(),
                    metrics: m,
                    line_height: lh,
                    first: *first,
                    last: *last,
                    parent: ib,
                });
                let edges = border(&cb.style);
                let pd = padding(&cb.style, 0.0);
                let ms = margins_zero_auto(&cb.style, 0.0);
                if edges.left + edges.right + pd.left + pd.right + ms.left.abs() + ms.right.abs()
                    > 0.0
                {
                    p.has_content = true;
                }
                p.items.push(Item::Start { ibox: nb, pos });
                stack.push((c, 0, nb));
            }
            (BoxKind::Text { text, .. } | BoxKind::Marker(text), _) => {
                push_text(l, &mut p, c, text, ib, &mut prev_space);
            }
            (BoxKind::LineBreak, _) => {
                p.has_content = true;
                // A forced break: a newline in the text (UAX #14 class LF
                // gives the mandatory break), excluded from rendering.
                p.items.push(Item::Br { ibox: ib, pos });
                p.text.push('\n');
                prev_space = false;
            }
            (BoxKind::WordBreak, _) => {
                p.items.push(Item::Wbr { pos });
                extra_breaks.push((pos, false));
            }
            _ => {
                // Atomic inline: U+FFFC placeholder (CSS Text 3 §5.1: soft
                // wrap opportunities before and after).
                p.has_content = true;
                p.items.push(Item::Atomic {
                    id: c,
                    ibox: ib,
                    pos,
                });
                p.text.push('\u{fffc}');
                prev_space = false;
            }
        }
    }
    // Per-byte advances and item index.
    let n = p.text.len();
    p.text_adv = vec![0.0; n + 1];
    p.byte_item = vec![u32::MAX; n];
    for (ii, it) in p.items.iter().enumerate() {
        if let Item::Text(t) = it {
            let start = t.range.start as usize;
            let end = (t.range.end as usize).min(n);
            for slot in p.byte_item.get_mut(start..end).into_iter().flatten() {
                *slot = ii as u32;
            }
            let sub = p.text.get(start..end).unwrap_or("");
            for (gi, g) in t.shaped.glyphs.iter().enumerate() {
                let cl = start + g.cluster as usize;
                let adv = match &t.glyph_x {
                    Some(gx) => match (gx.get(gi), gx.get(gi + 1)) {
                        (Some(a), Some(b)) => b - a,
                        _ => g.advance,
                    },
                    None => g.advance,
                };
                let ch = sub.get(g.cluster as usize..).and_then(|s| s.chars().next());
                let adv = if ch == Some('\n') { 0.0 } else { adv };
                if let Some(slot) = p.text_adv.get_mut(cl + 1) {
                    *slot += adv;
                }
            }
        }
    }
    let mut acc = 0.0f32;
    p.text_cum = p
        .text_adv
        .iter()
        .map(|v| {
            acc += v;
            acc
        })
        .collect();
    // Break opportunities (UAX #14 via unicode-linebreak), plus <br>/<wbr>,
    // minus those suppressed by `text-wrap-mode: nowrap`.
    let mut breaks: Vec<(u32, bool)> = Vec::new();
    for (pos, opp) in unicode_linebreak::linebreaks(&p.text) {
        let mandatory = matches!(opp, BreakOpportunity::Mandatory);
        let pos32 = u32::try_from(pos).unwrap_or(u32::MAX);
        if !mandatory && pos < n && nowrap_before(&p, pos) {
            continue;
        }
        breaks.push((pos32, mandatory && pos < n));
    }
    for (pos, m) in extra_breaks {
        if !m && (pos as usize) < n && nowrap_before(&p, pos as usize) {
            continue;
        }
        breaks.push((pos, m));
    }
    breaks.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    breaks.dedup_by(|b, a| {
        if a.0 == b.0 {
            a.1 |= b.1;
            true
        } else {
            false
        }
    });
    // Positions 0 are not breaks.
    breaks.retain(|b| b.0 > 0);
    if breaks.last().is_none_or(|b| (b.0 as usize) < n) && n > 0 {
        breaks.push((len32(&p.text), false));
    }
    p.breaks = breaks;
    p
}

fn len32(s: &str) -> u32 {
    u32::try_from(s.len()).unwrap_or(u32::MAX)
}

fn nowrap_before(p: &PreparedIfc, pos: usize) -> bool {
    if pos == 0 {
        return false;
    }
    let prev = p.byte_item.get(pos - 1).copied().unwrap_or(u32::MAX);
    match p.items.get(prev as usize) {
        Some(Item::Text(t)) => t.nowrap,
        _ => {
            // Atomic placeholder: use the enclosing inline box's style.
            p.items
                .iter()
                .rev()
                .find_map(|it| match it {
                    Item::Atomic { ibox, pos: ap, .. }
                        if (*ap as usize) < pos && (*ap as usize) + 3 >= pos =>
                    {
                        p.boxes
                            .get(*ibox as usize)
                            .map(|b| b.style.inherited.text_wrap_mode == TextWrapMode::NoWrap)
                    }
                    _ => None,
                })
                .unwrap_or(false)
        }
    }
}

fn push_text(
    l: &mut Layouter<'_>,
    p: &mut PreparedIfc,
    c: BoxId,
    src: &str,
    ib: u32,
    prev_space: &mut bool,
) {
    let tb = l.b(c);
    let style = tb.style.clone();
    let generated = match &tb.kind {
        BoxKind::Text { generated, .. } => *generated,
        _ => true,
    };
    let Some(node) = tb.node else {
        return;
    };
    let start = p.text.len();
    let mut map = Vec::new();
    text::collapse_into(src, &style, &mut p.text, prev_space, &mut map);
    let end = p.text.len();
    if end == start {
        return;
    }
    let sub = p.text.get(start..end).unwrap_or("");
    let collapsible = matches!(
        style.inherited.white_space_collapse,
        WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
    );
    if sub.chars().any(|ch| !(ch == ' ' && collapsible)) {
        p.has_content = true;
    }
    let (font, _, _) = metrics_for(l, &style);
    let size = non_neg(style.font_size()).min(10_000.0);
    let mut shaped_count = 0;
    let shaped = l.text.shape(l.ctx.text, sub, font, size, &mut shaped_count);
    l.stats.text_runs_shaped = l.stats.text_runs_shaped.saturating_add(shaped_count);
    let ls = style.inherited.letter_spacing.map(clamp_len).unwrap_or(0.0);
    let ws = lp(&style.inherited.word_spacing, 0.0);
    // Glyph positions with letter/word spacing (only materialized when
    // spacing applies).
    let glyph_x = if ls != 0.0 || ws != 0.0 {
        let mut gx = Vec::with_capacity(shaped.glyphs.len() + 1);
        let mut extra = 0.0;
        let mut last_cluster = u32::MAX;
        for g in &shaped.glyphs {
            if g.cluster != last_cluster && last_cluster != u32::MAX {
                extra += ls;
            }
            gx.push(g.x + extra);
            if sub.get(g.cluster as usize..).and_then(|s| s.chars().next()) == Some(' ') {
                extra += ws;
            }
            last_cluster = g.cluster;
        }
        if !shaped.glyphs.is_empty() {
            extra += ls;
        }
        gx.push(shaped.width + extra);
        Some(Arc::from(gx))
    } else {
        None
    };
    let map_start = u32::try_from(p.src_maps.len()).unwrap_or(u32::MAX);
    p.src_maps.extend_from_slice(&map);
    let map_end = u32::try_from(p.src_maps.len()).unwrap_or(u32::MAX);
    let item = TextItem {
        node,
        generated,
        ibox: ib,
        range: u32::try_from(start).unwrap_or(u32::MAX)..u32::try_from(end).unwrap_or(u32::MAX),
        font,
        size,
        shaped,
        glyph_x,
        src_map: map_start..map_end,
        collapsible,
        nowrap: style.inherited.text_wrap_mode == TextWrapMode::NoWrap,
        can_break_anywhere: matches!(
            style.inherited.overflow_wrap,
            OverflowWrap::Anywhere | OverflowWrap::BreakWord
        ) || matches!(
            style.inherited.word_break,
            WordBreak::BreakAll | WordBreak::BreakWord
        ),
    };
    p.items.push(Item::Text(item));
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

/// Per-layout widths: prefix sums of advances including inline edges and
/// atomic inline margin boxes.
struct Measure {
    cum: Vec<f32>,
}

impl Measure {
    #[inline]
    fn w(&self, a: usize, b: usize) -> f32 {
        let x = self.cum.get(b).copied().unwrap_or(0.0);
        let y = self.cum.get(a).copied().unwrap_or(0.0);
        x - y
    }
}

/// Horizontal edges (margin + border + padding) of an inline box.
fn ibox_edges(b: &IBox, cb_w: f32) -> (f32, f32, SideOffsets, SideOffsets, SideOffsets) {
    let bd = border(&b.style);
    let pd = padding(&b.style, cb_w);
    let m = margins_zero_auto(&b.style, cb_w);
    let start = if b.first {
        m.left + bd.left + pd.left
    } else {
        0.0
    };
    let end = if b.last {
        m.right + bd.right + pd.right
    } else {
        0.0
    };
    (start, end, bd, pd, m)
}

type Edges = (f32, f32, SideOffsets, SideOffsets, SideOffsets);

fn all_edges(p: &PreparedIfc, cb_w: f32) -> Vec<Edges> {
    p.boxes.iter().map(|b| ibox_edges(b, cb_w)).collect()
}

fn build_measure(p: &PreparedIfc, atomic_w: &dyn Fn(usize) -> f32, edges: &[Edges]) -> Measure {
    let n = p.text.len();
    let mut d = p.text_adv.clone();
    for (ii, it) in p.items.iter().enumerate() {
        match it {
            Item::Start { ibox, pos } => {
                if let Some(e) = edges.get(*ibox as usize)
                    && let Some(slot) = d.get_mut((*pos as usize + 1).min(n))
                {
                    *slot += e.0;
                }
            }
            Item::End { ibox, pos } => {
                if let Some(e) = edges.get(*ibox as usize)
                    && let Some(slot) = d.get_mut((*pos as usize).min(n))
                {
                    *slot += e.1;
                }
            }
            Item::Atomic { pos, .. } => {
                if let Some(slot) = d.get_mut(*pos as usize + 1) {
                    *slot += atomic_w(ii);
                }
            }
            _ => {}
        }
    }
    let mut acc = 0.0f32;
    for v in d.iter_mut() {
        acc += *v;
        *v = acc;
    }
    Measure { cum: d }
}

/// Min-/max-content widths of the inline content of `id` (CSS Sizing 3 §5).
pub(crate) fn intrinsic(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let p = prepared(l, id);
    let mut amin = vec![0.0f32; p.items.len()];
    let mut amax = vec![0.0f32; p.items.len()];
    let mut float_min = 0.0f32;
    let mut float_max = 0.0f32;
    for (ii, it) in p.items.iter().enumerate() {
        match it {
            Item::Atomic { id: a, .. } => {
                let c = l.contribution(*a);
                amin[ii] = c.min;
                amax[ii] = c.max;
            }
            Item::Float { id: f, .. } => {
                let c = l.contribution(*f);
                float_min = float_min.max(c.min);
                float_max += c.max;
            }
            _ => {}
        }
    }
    let edges = all_edges(&p, 0.0);
    let mmin = build_measure(&p, &|i| amin.get(i).copied().unwrap_or(0.0), &edges);
    let mmax = build_measure(&p, &|i| amax.get(i).copied().unwrap_or(0.0), &edges);
    let indent = match &l.b(id).style.inherited.text_indent {
        ferrite_css::values::LengthPercentage::Px(v) => clamp_len(*v),
        _ => 0.0,
    };
    let mut min = 0.0f32;
    let mut max = 0.0f32;
    let mut seg_start = 0usize;
    let mut line_start = 0usize;
    let mut first = true;
    for &(pos, mandatory) in &p.breaks {
        let pos = pos as usize;
        let end = trim_trailing(&p, seg_start, pos);
        let ind = if first { indent } else { 0.0 };
        min = min.max(mmin.w(skip_leading(&p, seg_start, pos), end) + ind.max(0.0));
        seg_start = pos;
        if mandatory || pos >= p.text.len() {
            let lend = trim_trailing(&p, line_start, pos);
            max = max.max(mmax.w(skip_leading(&p, line_start, pos), lend) + ind);
            line_start = pos;
            first = false;
        }
    }
    IntrinsicSizes {
        min: non_neg(min.max(float_min)),
        max: non_neg(max.max(min) + float_max),
    }
}

/// Is the byte at `i` a collapsible space?
fn collapsible_space_at(p: &PreparedIfc, i: usize) -> bool {
    if p.text.as_bytes().get(i) != Some(&b' ') {
        return false;
    }
    match p.byte_item.get(i).and_then(|&ii| p.items.get(ii as usize)) {
        Some(Item::Text(t)) => t.collapsible,
        _ => false,
    }
}

/// Trailing spaces hang / are removed at the end of a line (CSS Text 3
/// §4.1.2); also excludes a trailing preserved newline.
fn trim_trailing(p: &PreparedIfc, start: usize, mut end: usize) -> usize {
    let bytes = p.text.as_bytes();
    while end > start {
        match bytes.get(end - 1) {
            Some(b'\n') => end -= 1,
            Some(b' ') => {
                let wraps = match p
                    .byte_item
                    .get(end - 1)
                    .and_then(|&ii| p.items.get(ii as usize))
                {
                    Some(Item::Text(t)) => t.collapsible || !t.nowrap,
                    _ => false,
                };
                if wraps {
                    end -= 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    end
}

fn skip_leading(p: &PreparedIfc, mut start: usize, end: usize) -> usize {
    while start < end && collapsible_space_at(p, start) {
        start += 1;
    }
    start
}

/// A piece of the line being built.
struct Piece {
    kind: PieceKind,
    parent: Option<usize>,
    /// Left edge (border box for boxes, glyph start for text), relative to
    /// the line's left edge before alignment.
    x: f32,
    width: f32,
    /// Baseline shift relative to the root baseline (y down).
    shift: f32,
}

enum PieceKind {
    Text {
        item: usize,
        range: Range<usize>,
    },
    Box {
        ibox: u32,
        start: bool,
        end: bool,
        bd: SideOffsets,
        pd: SideOffsets,
        m: SideOffsets,
    },
    Atomic {
        out: Box<BoxOutput>,
    },
}

/// Lay out the inline content of block container `id`.
pub(crate) fn layout(
    l: &mut Layouter<'_>,
    id: BoxId,
    width: f32,
    content_x: f32,
    cb: Cb,
    seq: &mut Seq,
) -> IfcOutput {
    let p = prepared(l, id);
    let mut out = IfcOutput::default();
    // Atomic inlines are laid out up front (their size does not depend on
    // their position).
    let mut atomics: Vec<Option<BoxOutput>> = vec![None; p.items.len()];
    for (ii, it) in p.items.iter().enumerate() {
        if let Item::Atomic { id: a, .. } = it {
            let o = l.layout_independent(
                *a,
                Cb {
                    width,
                    height: cb.height,
                },
                WidthMode::Shrink(width),
                None,
            );
            atomics[ii] = Some(o);
        }
    }
    let atomic_w = |o: &BoxOutput| o.frag.border_box.width() + o.margin.left + o.margin.right;
    let edges = all_edges(&p, width);
    let meas = build_measure(
        &p,
        &|i| {
            atomics
                .get(i)
                .and_then(|o| o.as_ref())
                .map(atomic_w)
                .unwrap_or(0.0)
        },
        &edges,
    );
    let top = if p.has_content {
        Some(seq.resolve())
    } else {
        None
    };
    out.top = top;
    let base_y = top.unwrap_or_else(|| seq.position());
    let container_style = l.b(id).style.clone();
    let strut = p.boxes.first().cloned();
    let strut_h = strut.as_ref().map(|s| s.line_height).unwrap_or(0.0);
    let indent = lp(&container_style.inherited.text_indent, width);
    let align = container_style.inherited.text_align;
    if align == TextAlign::Justify {
        compat::report(
            CompatArea::Layout,
            "text-align: justify (laid out as start)",
            "justification is not implemented yet",
        );
    }
    if container_style.inherited.direction == Direction::Rtl {
        compat::report(
            CompatArea::Layout,
            "direction: rtl (no bidi reordering)",
            "bidi reordering is not implemented yet",
        );
    }
    let n = p.text.len();
    let mut s = 0usize;
    let mut y = 0.0f32;
    let mut item_idx = 0usize;
    let mut open: Vec<u32> = Vec::new();
    let mut first_line = true;
    let mut guard = 0usize;
    let mut deferred_floats: Vec<BoxId> = Vec::new();
    let mut break_idx = 0usize;
    let mut placed = vec![false; p.items.len()];
    loop {
        if s >= n && item_idx >= p.items.len() {
            break;
        }
        // Floats at the very start of the line (nothing before them on it)
        // are placed first, so the line flows around them (CSS 2.1 §9.5).
        {
            let mut k = item_idx;
            while let Some(it) = p.items.get(k) {
                if it.pos() as usize > s
                    || matches!(it, Item::Text(_) | Item::Atomic { .. } | Item::Br { .. })
                {
                    break;
                }
                if let Item::Float { id: f, .. } = it
                    && !placed[k]
                {
                    placed[k] = true;
                    let h = l.layout_float(*f, cb, content_x, width, base_y + y, seq);
                    out.hoisted.extend(h);
                }
                k += 1;
            }
        }
        guard += 1;
        if guard > n + p.items.len() + 64 {
            break;
        }
        let line_top = base_y + y;
        let (left, right) =
            seq.floats
                .available_inline_space(line_top, strut_h, content_x, content_x + width);
        let avail = non_neg(right - left);
        let ind = if first_line { indent } else { 0.0 };
        // Find the break.
        while break_idx < p.breaks.len() && (p.breaks[break_idx].0 as usize) <= s {
            break_idx += 1;
        }
        let mut e = n;
        let mut overflowed = false;
        let mut last_ok: Option<(usize, usize)> = None;
        let mut bi = break_idx;
        while let Some(&(pos, mandatory)) = p.breaks.get(bi) {
            let pos = pos as usize;
            let end = trim_trailing(&p, s, pos);
            let w = meas.w(skip_leading(&p, s, pos), end) + ind;
            if w > avail + 0.01 {
                if let Some((lp_, _)) = last_ok {
                    e = lp_;
                } else {
                    overflowed = true;
                    e = emergency_break(&p, &meas, s, pos, avail - ind).unwrap_or(pos);
                }
                break;
            }
            last_ok = Some((pos, bi));
            if mandatory {
                e = pos;
                break;
            }
            bi += 1;
            e = pos;
        }
        let narrowed = left > content_x + 0.01 || right < content_x + width - 0.01;
        if overflowed && narrowed {
            // Nothing fits beside the floats: move below them (CSS 2.1 §9.5).
            if let Some(nb) = seq.floats.next_bottom(line_top, strut_h.max(1.0))
                && nb > line_top
            {
                y = nb - base_y;
                continue;
            }
        }
        let is_last = e >= n;
        // Floats in this line: beside it if they fit, else below it.
        let line_w = meas.w(skip_leading(&p, s, e), trim_trailing(&p, s, e)) + ind;
        let mut used = line_w;
        let mut scan = item_idx;
        while let Some(it) = p.items.get(scan) {
            let ip = it.pos() as usize;
            if (ip > e || (ip == e && !is_last))
                && !matches!(it, Item::End { .. } | Item::Wbr { .. })
            {
                break;
            }
            if let Item::Float { id: f, .. } = it
                && !placed.get(scan).copied().unwrap_or(true)
            {
                if let Some(slot) = placed.get_mut(scan) {
                    *slot = true;
                }
                let o = l.layout_independent(*f, cb, WidthMode::Shrink(width), None);
                let fw = o.frag.border_box.width() + o.margin.left + o.margin.right;
                let (l2, r2) = seq.floats.available_inline_space(
                    line_top,
                    strut_h,
                    content_x,
                    content_x + width,
                );
                if used + fw <= non_neg(r2 - l2) + 0.01 {
                    used += fw;
                    let h = l.layout_float(*f, cb, content_x, width, line_top, seq);
                    out.hoisted.extend(h);
                } else {
                    deferred_floats.push(*f);
                }
            }
            scan += 1;
        }
        let (left, right) =
            seq.floats
                .available_inline_space(line_top, strut_h, content_x, content_x + width);
        let avail = non_neg(right - left);
        // Build the line.
        let built = build_line(
            l,
            &p,
            &edges,
            &mut atomics,
            &mut item_idx,
            &mut open,
            s,
            e,
            is_last,
            ind,
        );
        let offset = align_offset(
            align,
            container_style.inherited.direction,
            avail - built.width,
        );
        let line_x = left - content_x;
        for (hid, x, fixed) in built.abspos {
            out.hoisted.push(Hoisted {
                id: hid,
                static_pos: Point::new(content_x + line_x + offset + x, line_top),
                fixed,
            });
        }
        if built.has_content {
            let lf = finish_line(
                l,
                &p,
                built.pieces,
                line_x,
                y,
                avail,
                offset,
                strut.as_ref(),
                &mut out.hoisted,
                content_x,
                base_y,
            );
            if out.first_baseline.is_none() {
                out.first_baseline = Some(y + lf.baseline);
            }
            out.last_baseline = Some(y + lf.baseline);
            y += lf.rect.height();
            out.lines.push(lf);
            first_line = false;
        }
        for f in deferred_floats.drain(..) {
            let h = l.layout_float(f, cb, content_x, width, base_y + y, seq);
            out.hoisted.extend(h);
        }
        if e <= s && is_last {
            // Only zero-width items remained.
            if item_idx >= p.items.len() {
                break;
            }
        }
        s = e.max(s);
        if s >= n && item_idx >= p.items.len() {
            break;
        }
    }
    out.height = y;
    if let Some(t) = top {
        seq.cursor = t + y;
    }
    out
}

/// Break inside an overlong word when `overflow-wrap`/`word-break` allow
/// (CSS Text 3 §5.2, §5.5): the longest prefix that fits, at least one
/// character.
fn emergency_break(
    p: &PreparedIfc,
    meas: &Measure,
    s: usize,
    pos: usize,
    avail: f32,
) -> Option<usize> {
    let allowed = p
        .byte_item
        .get(s)
        .and_then(|&ii| p.items.get(ii as usize))
        .is_some_and(|it| matches!(it, Item::Text(t) if t.can_break_anywhere));
    if !allowed {
        return None;
    }
    let sub = p.text.get(s..pos)?;
    let mut best = None;
    for (i, ch) in sub.char_indices() {
        let end = s + i + ch.len_utf8();
        if meas.w(s, end) > avail && best.is_some() {
            break;
        }
        best = Some(end);
    }
    best.filter(|&b| b < pos)
}

fn align_offset(align: TextAlign, dir: Direction, free: f32) -> f32 {
    let free = free.max(0.0);
    let rtl = dir == Direction::Rtl;
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Right => free,
        TextAlign::Center => free / 2.0,
        TextAlign::End => {
            if rtl {
                0.0
            } else {
                free
            }
        }
        TextAlign::Start | TextAlign::Justify | TextAlign::MatchParent => {
            if rtl {
                free
            } else {
                0.0
            }
        }
    }
}

struct BuiltLine {
    pieces: Vec<Piece>,
    width: f32,
    has_content: bool,
    /// (box, x, fixed)
    abspos: Vec<(BoxId, f32, bool)>,
}

#[allow(clippy::too_many_arguments)]
fn build_line(
    l: &mut Layouter<'_>,
    p: &PreparedIfc,
    edges: &[Edges],
    atomics: &mut [Option<BoxOutput>],
    item_idx: &mut usize,
    open: &mut Vec<u32>,
    s: usize,
    e: usize,
    is_last: bool,
    indent: f32,
) -> BuiltLine {
    let s2 = skip_leading(p, s, e);
    let e2 = trim_trailing(p, s, e).max(s2);
    let mut pieces: Vec<Piece> = Vec::with_capacity(open.len() + 32);
    let mut stack: Vec<usize> = Vec::with_capacity(open.len() + 8);
    let mut pen = indent;
    let mut has_content = false;
    let mut abspos = Vec::new();
    // Re-open inline boxes continuing from the previous line.
    for &ib in open.iter() {
        let b = &p.boxes[ib as usize];
        let (_, _, bd, pd, m) = edges
            .get(ib as usize)
            .copied()
            .unwrap_or_else(|| ibox_edges(b, 0.0));
        pieces.push(Piece {
            kind: PieceKind::Box {
                ibox: ib,
                start: false,
                end: false,
                bd,
                pd,
                m,
            },
            parent: stack.last().copied(),
            x: pen,
            width: 0.0,
            shift: 0.0,
        });
        stack.push(pieces.len() - 1);
    }
    let cb_w = 0.0;
    let _ = cb_w;
    while let Some(it) = p.items.get(*item_idx) {
        let ip = it.pos() as usize;
        match it {
            Item::Text(t) => {
                let (ts, te) = (t.range.start as usize, t.range.end as usize);
                if ts >= e && !(is_last && ts == e && te == e) {
                    break;
                }
                let a = ts.max(s2);
                let b = te.min(e2);
                if b > a {
                    let w = p.text_cum.get(b).copied().unwrap_or(0.0)
                        - p.text_cum.get(a).copied().unwrap_or(0.0);
                    let text = p.text.get(a..b).unwrap_or("");
                    if text
                        .chars()
                        .any(|c| !(c == ' ' && t.collapsible) && c != '\n')
                    {
                        has_content = true;
                    }
                    pieces.push(Piece {
                        kind: PieceKind::Text {
                            item: *item_idx,
                            range: a..b,
                        },
                        parent: stack.last().copied(),
                        x: pen,
                        width: w,
                        shift: 0.0,
                    });
                    pen += w;
                }
                if te <= e {
                    *item_idx += 1;
                } else {
                    break;
                }
            }
            Item::Start { ibox, .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                let b = &p.boxes[*ibox as usize];
                let (sw, _, bd, pd, m) = edges
                    .get(*ibox as usize)
                    .copied()
                    .unwrap_or_else(|| ibox_edges(b, 0.0));
                if b.first && sw > 0.0 {
                    has_content = true;
                }
                let x = pen + if b.first { m.left } else { 0.0 };
                pieces.push(Piece {
                    kind: PieceKind::Box {
                        ibox: *ibox,
                        start: b.first,
                        end: false,
                        bd,
                        pd,
                        m,
                    },
                    parent: stack.last().copied(),
                    x,
                    width: 0.0,
                    shift: 0.0,
                });
                pen += sw;
                stack.push(pieces.len() - 1);
                open.push(*ibox);
                *item_idx += 1;
            }
            Item::End { ibox, .. } => {
                if ip > e {
                    break;
                }
                let b = &p.boxes[*ibox as usize];
                let (_, ew, _, _, m) = edges
                    .get(*ibox as usize)
                    .copied()
                    .unwrap_or_else(|| ibox_edges(b, 0.0));
                if b.last && ew > 0.0 {
                    has_content = true;
                }
                pen += ew;
                if let Some(pi) = stack.pop() {
                    let mr = if b.last { m.right } else { 0.0 };
                    if let Some(pc) = pieces.get_mut(pi) {
                        if let PieceKind::Box { end, .. } = &mut pc.kind {
                            *end = b.last;
                        }
                        pc.width = (pen - mr - pc.x).max(0.0);
                    }
                }
                open.pop();
                *item_idx += 1;
            }
            Item::Atomic { .. } => {
                if ip >= e && !(is_last && ip == e) {
                    break;
                }
                if let Some(o) = atomics.get_mut(*item_idx).and_then(Option::take) {
                    let w = o.frag.border_box.width() + o.margin.left + o.margin.right;
                    pieces.push(Piece {
                        kind: PieceKind::Atomic { out: Box::new(o) },
                        parent: stack.last().copied(),
                        x: pen,
                        width: w,
                        shift: 0.0,
                    });
                    pen += w;
                    has_content = true;
                }
                *item_idx += 1;
            }
            Item::Float { .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                *item_idx += 1;
            }
            Item::Abspos { id, .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                let fixed = l.b(*id).style.position() == ferrite_css::values::Position::Fixed;
                abspos.push((*id, pen, fixed));
                *item_idx += 1;
            }
            Item::Br { .. } => {
                if ip >= e {
                    break;
                }
                has_content = true;
                *item_idx += 1;
            }
            Item::Wbr { .. } => {
                if ip > e {
                    break;
                }
                *item_idx += 1;
            }
        }
    }
    // Close pieces still open at the end of the line (they continue).
    while let Some(pi) = stack.pop() {
        if let Some(pc) = pieces.get_mut(pi) {
            pc.width = (pen - pc.x).max(0.0);
        }
    }
    BuiltLine {
        pieces,
        width: pen,
        has_content,
        abspos,
    }
}

/// Vertical alignment (CSS 2.1 §10.8) and fragment construction for one line.
#[allow(clippy::too_many_arguments)]
fn finish_line(
    l: &mut Layouter<'_>,
    p: &PreparedIfc,
    mut pieces: Vec<Piece>,
    line_x: f32,
    line_y: f32,
    avail: f32,
    offset: f32,
    strut: Option<&IBox>,
    hoisted: &mut Vec<Hoisted>,
    content_x: f32,
    base_y: f32,
) -> LineFragment {
    let (sa, sd, slh) = match strut {
        Some(s) => (s.metrics.ascent, s.metrics.descent, s.line_height),
        None => (0.0, 0.0, 0.0),
    };
    let half = (slh - (sa + sd)) / 2.0;
    let mut top = -(sa + half);
    let mut bottom = sd + half;
    // Parent metrics for a piece: its parent box piece's ibox, or the strut.
    let parent_ibox = |pieces: &[Piece], pi: Option<usize>| -> Option<u32> {
        pi.and_then(|i| match &pieces[i].kind {
            PieceKind::Box { ibox, .. } => Some(*ibox),
            _ => None,
        })
    };
    let mut top_aligned: Vec<(usize, f32, bool)> = Vec::new();
    for i in 0..pieces.len() {
        let parent = pieces[i].parent;
        let parent_shift = parent.map(|pi| pieces[pi].shift).unwrap_or(0.0);
        let pm = parent_ibox(&pieces, parent)
            .and_then(|ib| p.boxes.get(ib as usize))
            .or(strut);
        let (pa, pd_, pfs, pxh) = match pm {
            Some(b) => (
                b.metrics.ascent,
                b.metrics.descent,
                b.style.font_size(),
                b.metrics.x_height,
            ),
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let (valign, a, d, lh, h_box, bl_box) = match &pieces[i].kind {
            PieceKind::Text { .. } => {
                pieces[i].shift = parent_shift;
                continue;
            }
            PieceKind::Box { ibox, .. } => {
                let b = &p.boxes[*ibox as usize];
                (
                    b.style.box_.vertical_align.clone(),
                    b.metrics.ascent,
                    b.metrics.descent,
                    b.line_height,
                    0.0,
                    0.0,
                )
            }
            PieceKind::Atomic { out } => {
                let h = out.frag.border_box.height() + out.margin.top + out.margin.bottom;
                let bl = match out.last_baseline {
                    Some(b) => b + out.margin.top,
                    None => h,
                };
                (
                    out.frag.style.box_.vertical_align.clone(),
                    0.0,
                    0.0,
                    0.0,
                    h,
                    bl,
                )
            }
        };
        let is_atomic = matches!(pieces[i].kind, PieceKind::Atomic { .. });
        let off = match &valign {
            VerticalAlign::Baseline => 0.0,
            VerticalAlign::Sub => pfs * 0.2,
            VerticalAlign::Super => -pfs * 0.34,
            VerticalAlign::TextTop => {
                if is_atomic {
                    bl_box - pa
                } else {
                    a - pa
                }
            }
            VerticalAlign::TextBottom => {
                if is_atomic {
                    pd_ - (h_box - bl_box)
                } else {
                    pd_ - d
                }
            }
            VerticalAlign::Middle => {
                if is_atomic {
                    bl_box - h_box / 2.0 - pxh / 2.0
                } else {
                    -pxh / 2.0 + (a - d) / 2.0
                }
            }
            VerticalAlign::Length(v) => -lp(v, if is_atomic { h_box } else { lh }),
            VerticalAlign::Top | VerticalAlign::Bottom => {
                top_aligned.push((i, 0.0, matches!(valign, VerticalAlign::Top)));
                0.0
            }
        };
        let shift = parent_shift + off;
        pieces[i].shift = shift;
        if matches!(valign, VerticalAlign::Top | VerticalAlign::Bottom) {
            continue;
        }
        let (t, b) = if is_atomic {
            (shift - bl_box, shift + h_box - bl_box)
        } else {
            let half = (lh - (a + d)) / 2.0;
            (shift - a - half, shift + d + half)
        };
        top = top.min(t);
        bottom = bottom.max(b);
    }
    // `top`/`bottom` aligned boxes (approximation: their own extent only).
    for &(i, _, is_top) in &top_aligned {
        let h = match &pieces[i].kind {
            PieceKind::Atomic { out } => {
                out.frag.border_box.height() + out.margin.top + out.margin.bottom
            }
            PieceKind::Box { ibox, .. } => p.boxes[*ibox as usize].line_height,
            _ => 0.0,
        };
        if bottom - top < h {
            if is_top {
                bottom = top + h;
            } else {
                top = bottom - h;
            }
        }
    }
    for &(i, _, is_top) in &top_aligned {
        let (h, bl) = match &pieces[i].kind {
            PieceKind::Atomic { out } => {
                let h = out.frag.border_box.height() + out.margin.top + out.margin.bottom;
                (
                    h,
                    out.last_baseline.map(|b| b + out.margin.top).unwrap_or(h),
                )
            }
            PieceKind::Box { ibox, .. } => {
                let b = &p.boxes[*ibox as usize];
                let half = (b.line_height - (b.metrics.ascent + b.metrics.descent)) / 2.0;
                (b.line_height, b.metrics.ascent + half)
            }
            _ => (0.0, 0.0),
        };
        let shift = if is_top { top + bl } else { bottom - h + bl };
        let delta = shift - pieces[i].shift;
        // Move the piece and its descendants.
        for j in i..pieces.len() {
            let mut a = Some(j);
            while let Some(x) = a {
                if x == i {
                    pieces[j].shift += delta;
                    break;
                }
                a = pieces[x].parent;
            }
        }
    }
    let line_h = non_neg(bottom - top);
    let baseline = -top;
    // Absolute geometry of each piece (relative to the line box).
    struct Geo {
        x: f32,
        y: f32,
    }
    let mut geos: Vec<Geo> = Vec::with_capacity(pieces.len());
    for pc in &pieces {
        let (gx, gy) = match &pc.kind {
            PieceKind::Text { item, .. } => {
                let pm = match p.items.get(*item) {
                    Some(Item::Text(t)) => p.boxes.get(t.ibox as usize).map(|b| b.metrics.ascent),
                    _ => None,
                }
                .unwrap_or(0.0);
                (pc.x + offset, baseline + pc.shift - pm)
            }
            PieceKind::Box { ibox, bd, pd, .. } => {
                let b = &p.boxes[*ibox as usize];
                (
                    offset + pc.x,
                    baseline + pc.shift - b.metrics.ascent - pd.top - bd.top,
                )
            }
            PieceKind::Atomic { out } => {
                let bl = out
                    .last_baseline
                    .map(|b| b + out.margin.top)
                    .unwrap_or(out.frag.border_box.height() + out.margin.top + out.margin.bottom);
                (
                    offset + pc.x + out.margin.left,
                    baseline + pc.shift - bl + out.margin.top,
                )
            }
        };
        geos.push(Geo { x: gx, y: gy });
    }
    // Bottom-up fragment construction (children have larger indices).
    let n = pieces.len();
    let mut kids: Vec<Vec<Fragment>> = (0..n).map(|_| Vec::new()).collect();
    let mut roots: Vec<Fragment> = Vec::with_capacity(n);
    for i in (0..n).rev() {
        let (px, py) = match pieces[i].parent {
            Some(pi) => (geos[pi].x, geos[pi].y),
            None => (0.0, 0.0),
        };
        let rx = geos[i].x - px;
        let ry = geos[i].y - py;
        let children = {
            let mut c = std::mem::take(&mut kids[i]);
            c.reverse();
            c
        };
        let piece_w = pieces[i].width;
        let frag = match &mut pieces[i].kind {
            PieceKind::Text { item, range } => match p.items.get(*item) {
                Some(Item::Text(t)) => text_fragment(p, t, range.clone(), Point::new(rx, ry)),
                _ => continue,
            },
            PieceKind::Box {
                ibox,
                start,
                end,
                bd,
                pd,
                m,
            } => {
                let b = &p.boxes[*ibox as usize];
                let Some(bid) = b.box_id else { continue };
                let lb = l.b(bid);
                let mut border = *bd;
                let mut padding = *pd;
                let mut margin = *m;
                if !*start {
                    border.left = 0.0;
                    padding.left = 0.0;
                    margin.left = 0.0;
                }
                if !*end {
                    border.right = 0.0;
                    padding.right = 0.0;
                    margin.right = 0.0;
                }
                let h =
                    b.metrics.ascent + b.metrics.descent + pd.top + pd.bottom + bd.top + bd.bottom;
                let w = piece_w;
                let rel = crate::flow::relative_offset(
                    &lb.style,
                    Cb {
                        width: avail,
                        height: None,
                    },
                );
                let rect = Rect::new(rx + rel.x, ry + rel.y, w, h);
                let ov = crate::flow::overflow_of(w, h, &border, &children, false);
                Fragment::Box(Arc::new(BoxFragment {
                    node: lb.node,
                    pseudo: lb.pseudo,
                    style: lb.style.clone(),
                    kind: BoxFragmentKind::Inline {
                        edges: InlineEdges {
                            start: *start,
                            end: *end,
                        },
                    },
                    border_box: rect,
                    border,
                    padding,
                    margin,
                    children,
                    scrollable_overflow: ov,
                    baseline: Some(b.metrics.ascent + pd.top + bd.top),
                    scroll_id: None,
                }))
            }
            PieceKind::Atomic { out } => {
                let o = Point::new(rx + out.rel.x, ry + out.rel.y);
                // Hoisted boxes inside the atomic, to BFC coordinates.
                let (ax, ay) = (geos[i].x, geos[i].y);
                for h in &out.hoisted {
                    hoisted.push(Hoisted {
                        id: h.id,
                        static_pos: Point::new(
                            content_x + line_x + ax + h.static_pos.x,
                            base_y + line_y + ay + h.static_pos.y,
                        ),
                        fixed: h.fixed,
                    });
                }
                Fragment::Box(positioned(&out.frag, o))
            }
        };
        match pieces[i].parent {
            Some(pi) => kids[pi].push(frag),
            None => roots.push(frag),
        }
    }
    roots.reverse();
    LineFragment {
        rect: Rect::new(line_x, line_y, avail, line_h),
        baseline,
        children: roots,
    }
}

fn text_fragment(p: &PreparedIfc, t: &TextItem, range: Range<usize>, origin: Point) -> Fragment {
    let base = t.range.start as usize;
    let ra = range.start.saturating_sub(base) as u32;
    let rb = range.end.saturating_sub(base) as u32;
    let sub = p.text.get(base..t.range.end as usize).unwrap_or("");
    let ibox = p.boxes.get(t.ibox as usize);
    let metrics = ibox.map(|b| b.metrics).unwrap_or_default();
    let style = ibox
        .map(|b| b.style.clone())
        .unwrap_or_else(|| Arc::new(ComputedStyle::initial()));
    let mut runs: Vec<GlyphRunData> = Vec::new();
    let mut x0: Option<f32> = None;
    let mut end_x = 0.0f32;
    // Glyphs are in logical order for left-to-right runs, so the line's
    // glyphs are a contiguous range found by binary search (a long text
    // node broken over many lines stays linear).
    let first = t.shaped.glyphs.partition_point(|g| g.cluster < ra);
    for (gi, g) in t.shaped.glyphs.iter().enumerate().skip(first) {
        if g.cluster >= rb {
            break;
        }
        if g.cluster < ra {
            continue;
        }
        let gx = t
            .glyph_x
            .as_ref()
            .and_then(|v| v.get(gi).copied())
            .unwrap_or(g.x);
        let start = *x0.get_or_insert(gx);
        let next = t
            .glyph_x
            .as_ref()
            .and_then(|v| v.get(gi + 1).copied())
            .unwrap_or(gx + g.advance);
        end_x = end_x.max(next - start);
        if sub.get(g.cluster as usize..).and_then(|s| s.chars().next()) == Some('\n') {
            continue;
        }
        let pg = PositionedGlyph {
            id: g.id,
            x: gx - start,
            y: g.y,
        };
        match runs.last_mut() {
            Some(r) if r.font == g.font && r.is_color == g.is_color => r.glyphs.push(pg),
            _ => runs.push(GlyphRunData {
                font: g.font,
                size: t.size,
                glyphs: vec![pg],
                is_color: g.is_color,
            }),
        }
    }
    let raw = p.text.get(range.clone()).unwrap_or("");
    let text: Arc<str> = if raw.contains('\n') {
        Arc::from(raw.replace('\n', ""))
    } else {
        Arc::from(raw)
    };
    let src_map = p
        .src_maps
        .get(t.src_map.start as usize..t.src_map.end as usize)
        .unwrap_or(&[]);
    let source_range = if t.generated {
        None
    } else {
        let map = |c: u32| -> usize {
            let idx = src_map.partition_point(|&(o, _)| o <= c);
            match idx.checked_sub(1).and_then(|i| src_map.get(i)) {
                Some(&(o, s)) => (s + (c - o)) as usize,
                None => c as usize,
            }
        };
        let a = map(ra);
        let b = if rb > ra { map(rb - 1) + 1 } else { a };
        Some(a..b.max(a))
    };
    let h = metrics.ascent + metrics.descent;
    Fragment::Text(Arc::new(TextFragment {
        node: t.node,
        style,
        rect: Rect::new(origin.x, origin.y, non_neg(end_x), h),
        baseline: metrics.ascent,
        runs,
        metrics,
        source_range,
        text,
    }))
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
    let (font, m, _) = metrics_for(l, &style);
    let size = non_neg(style.font_size()).min(10_000.0);
    let mut count = 0;
    let shaped = l.text.shape(l.ctx.text, text, font, size, &mut count);
    l.stats.text_runs_shaped = l.stats.text_runs_shaped.saturating_add(count);
    let w = shaped.width;
    let h = m.ascent + m.descent;
    let baseline = first_baseline.unwrap_or(content_top + m.ascent);
    let glyphs: Vec<PositionedGlyph> = shaped
        .glyphs
        .iter()
        .map(|g| PositionedGlyph {
            id: g.id,
            x: g.x,
            y: g.y,
        })
        .collect();
    let node = mb.node?;
    let tf = TextFragment {
        node,
        style: style.clone(),
        rect: Rect::new(0.0, 0.0, w, h),
        baseline: m.ascent,
        runs: vec![GlyphRunData {
            font,
            size,
            glyphs,
            is_color: false,
        }],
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
