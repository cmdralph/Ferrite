//! Line breaking and line contents: CSS Text 3 §5 (soft wrap opportunities,
//! `overflow-wrap` emergency breaks, soft hyphens), white space Phase II
//! (§4.1.2: trimming, hanging, tab stops), CSS 2.1 §9.4.2 (line boxes,
//! empty lines) and §9.5 (line boxes beside floats, moving below them).
//!
//! Floats met in a line ([`place_line_floats`]) go beside it when they fit
//! next to the content before them (up to the next soft wrap opportunity),
//! which breaks the line again in the narrower space, or below it; floats
//! after a forced break belong to the next line. A line box avoids every
//! float over its whole height: a line taller than the probed band is laid
//! out again in the band over its height.
//!
//! Widths are prefix sums over the prepared text plus sparse "extras" (the
//! inline box edges and atomic inline widths, which depend on the
//! containing block width). Tabs are measured sequentially from the line
//! start ([`Cursor`]), each tab once per line.
//!
//! `box-decoration-break: clone` (CSS Fragmentation 3 §5.4): "each box
//! fragment is independently wrapped with the border, padding, and
//! margin", so a box split by a line break has its end edge at the end of
//! the line and its start edge at the start of the next; these "split
//! edges" are sparse prefix sums too ([`Meas::split_edges`]).

use std::ops::Range;
use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{BoxDecorationBreak, Direction, Position, TextAlign, TextOverflow};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{FontMetrics, Rect, ShapedText, SideOffsets};

use super::breaks::Brk;
use super::fragments::{self, LineGeo};
use super::prepare::{is_bidi_control, metrics_for};
use super::{
    F_COLLAPSIBLE, F_HANG, F_NOWRAP, F_OW_ANY, F_OW_BW, IBox, IfcOutput, Item, PreparedIfc, Tab,
    prepared,
};
use crate::box_tree::{BoxId, Outer};
use crate::flow::{BoxOutput, Cb, Layouter, Seq, WidthMode};
use crate::fragment::LineFragment;
use crate::style::{border, lp, margins_zero_auto, non_neg, padding};

/// Tolerance for "fits" comparisons (accumulated float error).
pub(super) const EPS: f32 = 0.01;

/// Horizontal edges (margin + border + padding) of an inline box.
#[derive(Clone, Copy, Debug)]
pub(super) struct Edges {
    /// Width of the inline-start / inline-end edge (the box's direction).
    pub start: f32,
    pub end: f32,
    /// `box-decoration-break: clone`: every piece of the box has both
    /// edges (`start` and `end` are then never zeroed for a piece).
    pub clone: bool,
    /// Width of the physical left / right edge.
    pub left: f32,
    pub right: f32,
    pub bd: SideOffsets,
    pub pd: SideOffsets,
    pub m: SideOffsets,
    /// The inline-start / inline-end edge is on this box piece and has a
    /// non-zero margin, border or padding: it makes its line box non-empty
    /// (CSS 2.1 §9.4.2) even when they add up to no width (a negative
    /// margin cancelling a border, WPT margin-right-114).
    pub start_content: bool,
    pub end_content: bool,
}

impl Edges {
    const ZERO: Edges = Edges {
        start: 0.0,
        end: 0.0,
        clone: false,
        left: 0.0,
        right: 0.0,
        bd: SideOffsets::ZERO,
        pd: SideOffsets::ZERO,
        m: SideOffsets::ZERO,
        start_content: false,
        end_content: false,
    };
}

pub(super) fn ibox_edges(b: &IBox, cb_w: f32) -> Edges {
    let bd = border(&b.style);
    let pd = padding(&b.style, cb_w);
    let m = margins_zero_auto(&b.style, cb_w);
    let left = m.left + bd.left + pd.left;
    let right = m.right + bd.right + pd.right;
    let rtl = b.style.inherited.direction == Direction::Rtl;
    let (start, end) = if rtl { (right, left) } else { (left, right) };
    // CSS Fragmentation 3 §5.4: with `clone` the pieces around a block
    // inside the box (CSS 2.1 §9.2.1.1) are wrapped too.
    let clone = b.style.box_.box_decoration_break == BoxDecorationBreak::Clone;
    let any_left = m.left != 0.0 || bd.left != 0.0 || pd.left != 0.0;
    let any_right = m.right != 0.0 || bd.right != 0.0 || pd.right != 0.0;
    let (any_start, any_end) = if rtl {
        (any_right, any_left)
    } else {
        (any_left, any_right)
    };
    Edges {
        start: if b.first || clone { start } else { 0.0 },
        end: if b.last || clone { end } else { 0.0 },
        clone,
        left,
        right,
        bd,
        pd,
        m,
        start_content: (b.first || clone) && any_start,
        end_content: (b.last || clone) && any_end,
    }
}

/// Buffers of [`Meas`], reused across inline formatting contexts.
#[derive(Default)]
pub(crate) struct MeasBufs {
    edges: Vec<Edges>,
    keys: Vec<u32>,
    ex_cum: Vec<f32>,
    ex: Vec<(u32, f32)>,
    start_pos: Vec<u32>,
    splits: Vec<(u32, f32, f32)>,
    split_keys: Vec<u32>,
    split_cum: Vec<(f32, f32)>,
}

/// Buffers of [`layout`] kept by the [`Layouter`] between inline formatting
/// contexts, so laying out thousands of paragraphs does not allocate them
/// thousands of times (a nested context, inside an atomic inline, uses its
/// own).
#[derive(Default)]
pub(crate) struct LayoutBufs {
    line: Line,
    open: Vec<u32>,
    next_open: Vec<u32>,
    stack: Vec<u32>,
    deferred: Vec<BoxId>,
    placed: Vec<bool>,
    atomics: Vec<Option<BoxOutput>>,
    scratch: fragments::Scratch,
    pub(super) meas0: MeasBufs,
    pub(super) meas1: MeasBufs,
}

/// Measurement of one prepared variant for one layout.
pub(super) struct Meas<'a> {
    pub p: &'a PreparedIfc,
    pub edges: Vec<Edges>,
    /// Sorted keys of the sparse extras: an extra with key `k` is counted in
    /// the width of `[a, b)` when `a < k <= b`.
    keys: Vec<u32>,
    ex_cum: Vec<f32>,
    /// Sorted keys of the split edges of `clone` boxes: a box with content
    /// `[a, b)` adds its (start, end) edges at key `a + 1` and removes them
    /// at key `b`, so the sum over keys `<= p` is what a break at `p`
    /// splits (`a < p < b`). Empty without `clone` boxes.
    split_keys: Vec<u32>,
    split_cum: Vec<(f32, f32)>,
}

impl<'a> Meas<'a> {
    /// The measurement of `p` at containing block width `cb_w`, with
    /// buffers taken from `bufs` (see [`Meas::recycle`]).
    pub(super) fn with_bufs(
        p: &'a PreparedIfc,
        cb_w: f32,
        atomic_w: &dyn Fn(usize) -> f32,
        bufs: &mut MeasBufs,
    ) -> Self {
        let mut edges = std::mem::take(&mut bufs.edges);
        edges.clear();
        // The root inline box is the block container itself: its border
        // and padding are not inline edges (it has no Start/End items and
        // no piece in a line's box tree).
        edges.extend(p.boxes.iter().enumerate().map(|(i, b)| {
            if i == 0 {
                Edges::ZERO
            } else {
                ibox_edges(b, cb_w)
            }
        }));
        let n = u32::try_from(p.text.len()).unwrap_or(u32::MAX);
        let ex = &mut bufs.ex;
        ex.clear();
        let start_pos = &mut bufs.start_pos;
        start_pos.clear();
        let splits = &mut bufs.splits;
        splits.clear();
        for (ii, it) in p.items.iter().enumerate() {
            match it {
                Item::Start { ibox, pos } => {
                    start_pos.push(*pos);
                    if let Some(e) = edges.get(*ibox as usize)
                        && e.start != 0.0
                    {
                        ex.push(((*pos + 1).min(n), e.start));
                    }
                }
                Item::End { ibox, pos } => {
                    let sp = start_pos.pop();
                    if let Some(e) = edges.get(*ibox as usize)
                        && let Some(a) = sp
                        && e.clone
                        && *pos > a.saturating_add(1)
                        && (e.start != 0.0 || e.end != 0.0)
                    {
                        splits.push((a + 1, e.start, e.end));
                        splits.push((*pos, -e.start, -e.end));
                    }
                    if let Some(e) = edges.get(*ibox as usize)
                        && e.end != 0.0
                    {
                        // An empty box belongs with its start edge.
                        let k = if sp == Some(*pos) {
                            (*pos + 1).min(n)
                        } else {
                            *pos
                        };
                        ex.push((k, e.end));
                    }
                }
                Item::Atomic { pos, .. } => {
                    let w = atomic_w(ii);
                    if w != 0.0 {
                        ex.push(((*pos + 1).min(n), w));
                    }
                }
                _ => {}
            }
        }
        // Extras with equal keys are always counted together, so their
        // relative order does not matter.
        ex.sort_unstable_by_key(|e| e.0);
        let mut ex_cum = std::mem::take(&mut bufs.ex_cum);
        ex_cum.clear();
        ex_cum.push(0.0f32);
        let mut acc = 0.0f32;
        for e in ex.iter() {
            acc += e.1;
            ex_cum.push(acc);
        }
        let mut keys = std::mem::take(&mut bufs.keys);
        keys.clear();
        keys.extend(ex.iter().map(|e| e.0));
        splits.sort_unstable_by_key(|e| e.0);
        let mut split_keys = std::mem::take(&mut bufs.split_keys);
        split_keys.clear();
        let mut split_cum = std::mem::take(&mut bufs.split_cum);
        split_cum.clear();
        if !splits.is_empty() {
            split_cum.push((0.0, 0.0));
            let (mut s, mut e) = (0.0f32, 0.0f32);
            for &(k, ds, de) in splits.iter() {
                s += ds;
                e += de;
                split_keys.push(k);
                split_cum.push((s, e));
            }
        }
        Self {
            p,
            edges,
            keys,
            ex_cum,
            split_keys,
            split_cum,
        }
    }

    /// Give the buffers back for the next [`Meas::with_bufs`].
    pub(super) fn recycle(self, bufs: &mut MeasBufs) {
        bufs.edges = self.edges;
        bufs.keys = self.keys;
        bufs.ex_cum = self.ex_cum;
        bufs.split_keys = self.split_keys;
        bufs.split_cum = self.split_cum;
    }

    /// The edges `box-decoration-break: clone` repeats at a line break
    /// before text position `p`: (start edges opening the next line, end
    /// edges closing this one) of the boxes the break splits.
    #[inline]
    pub(super) fn split_edges(&self, p: usize) -> (f32, f32) {
        if self.split_keys.is_empty() {
            return (0.0, 0.0);
        }
        let p = u32::try_from(p).unwrap_or(u32::MAX);
        let i = self.split_keys.partition_point(|&k| k <= p);
        let (s, e) = self.split_cum.get(i).copied().unwrap_or((0.0, 0.0));
        // Sums of additions and removals: clamp float residue.
        (s.max(0.0), e.max(0.0))
    }

    #[inline]
    fn extras_upto(&self, x: usize) -> f32 {
        if self.keys.is_empty() {
            return 0.0;
        }
        let x = u32::try_from(x).unwrap_or(u32::MAX);
        let i = self.keys.partition_point(|&k| k <= x);
        self.ex_cum.get(i).copied().unwrap_or(0.0)
    }

    /// Extras (inline box edges) in `(a, b]`: the edges after trimmed or
    /// hanging trailing white space still take room on the line.
    #[inline]
    pub(super) fn extras_between(&self, a: usize, b: usize) -> f32 {
        if b <= a {
            return 0.0;
        }
        self.extras_upto(b) - self.extras_upto(a)
    }

    /// Fit width of a line `[s, pos)` whose content (after Phase II
    /// trimming) is `[s2, fe)`: `cur` measures from `s2`; edges among the
    /// trimmed white space at either end still count, and so do the edges
    /// `clone` boxes split at either end repeat.
    #[inline]
    pub(super) fn fit_width(
        &self,
        cur: &mut Cursor<'_, 'a>,
        s: usize,
        s2: usize,
        fe: usize,
        pos: usize,
    ) -> f32 {
        let w = self.extras_between(s, s2) + cur.width(fe) + self.extras_between(fe, pos);
        if self.split_keys.is_empty() {
            w
        } else {
            w + self.split_edges(s).0 + self.split_edges(pos).1
        }
    }

    /// Width of `[a, b)` ignoring tab stops.
    #[inline]
    pub(super) fn plain(&self, a: usize, b: usize) -> f32 {
        if b <= a {
            return 0.0;
        }
        self.p.cum_at(b) - self.p.cum_at(a) + self.extras_upto(b) - self.extras_upto(a)
    }

    /// Sum of all extras (content without text).
    pub(super) fn total_extras(&self) -> f32 {
        self.ex_cum.last().copied().unwrap_or(0.0)
    }

    pub(super) fn edge(&self, ibox: u32) -> Edges {
        self.edges
            .get(ibox as usize)
            .copied()
            .unwrap_or(Edges::ZERO)
    }
}

/// The position of the next tab stop after pen position `x` (CSS Text 3
/// §4.1.2 rule 2).
pub(super) fn next_tab_stop(x: f32, t: &Tab) -> f32 {
    if t.interval <= 0.0 {
        return x;
    }
    let k = (x / t.interval).floor() + 1.0;
    let mut stop = k * t.interval;
    if stop - x < t.min_gap {
        stop += t.interval;
    }
    if stop.is_finite() { stop } else { x }
}

/// Tab-aware width measurement from a fixed line start; widths for
/// non-decreasing ends cost O(tabs passed) in total.
pub(super) struct Cursor<'m, 'a> {
    m: &'m Meas<'a>,
    a: usize,
    x0: f32,
    ti: usize,
    prev: usize,
    x: f32,
}

impl<'m, 'a> Cursor<'m, 'a> {
    pub(super) fn new(m: &'m Meas<'a>, a: usize, x0: f32) -> Self {
        let ti = m.p.tabs.partition_point(|t| (t.pos as usize) < a);
        Self {
            m,
            a,
            x0,
            ti,
            prev: a,
            x: x0,
        }
    }

    /// Width of `[a, b)` with tabs expanded.
    pub(super) fn width(&mut self, b: usize) -> f32 {
        if b < self.prev {
            let mut c = Cursor::new(self.m, self.a, self.x0);
            return c.width(b);
        }
        while let Some(t) = self.m.p.tabs.get(self.ti)
            && (t.pos as usize) < b
        {
            self.x += self.m.plain(self.prev, t.pos as usize);
            self.x = next_tab_stop(self.x, t);
            self.prev = t.pos as usize + 1;
            self.ti += 1;
        }
        self.x + self.m.plain(self.prev, b) - self.x0
    }
}

fn char_before(text: &str, pos: usize) -> Option<char> {
    text.get(..pos).and_then(|s| s.chars().next_back())
}

/// The bidi formatting character starting at byte `i`, if any (their UTF-8
/// lead bytes are 0xD8 and 0xE2).
#[inline]
fn bidi_control_at(p: &PreparedIfc, i: usize) -> Option<char> {
    match p.text.as_bytes().get(i) {
        Some(0xD8 | 0xE2) => p
            .text
            .get(i..)
            .and_then(|s| s.chars().next())
            .filter(|&c| is_bidi_control(c)),
        _ => None,
    }
}

/// Skip collapsible spaces at the start of a line (Phase II rule 1), and
/// bidi formatting characters among them (transparent to white space
/// processing, CSS Text 3 §4.1.1).
pub(super) fn skip_leading(p: &PreparedIfc, mut s: usize, e: usize) -> usize {
    let mut i = s;
    while i < e {
        if p.flag(i) & F_COLLAPSIBLE != 0 {
            i += 1;
            s = i;
        } else if let Some(c) = bidi_control_at(p, i) {
            i += c.len_utf8();
        } else {
            break;
        }
    }
    s
}

/// Trim the end of a line: forced-break characters and collapsible spaces
/// (Phase II rule 3), plus hanging white space when `hang` (rule 4); bidi
/// formatting characters among or after them are trimmed with them.
pub(super) fn trim_end(p: &PreparedIfc, s: usize, mut e: usize, hang: bool) -> usize {
    let mut x = e;
    while x > s {
        let Some(c) = char_before(&p.text, x) else {
            break;
        };
        let at = x - c.len_utf8();
        let f = p.flag(at);
        if c == '\n' || f & F_COLLAPSIBLE != 0 || (hang && f & F_HANG != 0) {
            x = at;
            e = at;
        } else if !c.is_ascii() && is_bidi_control(c) {
            x = at;
        } else {
            break;
        }
    }
    e
}

/// Width of the hyphen shown when breaking at a soft hyphen before `pos`.
pub(super) fn hyphen_width(p: &PreparedIfc, pos: usize) -> f32 {
    let at = pos.saturating_sub('\u{00AD}'.len_utf8());
    p.text_item_at(at)
        .and_then(|(_, t)| t.hyphen.as_ref().map(|h| h.width + t.letter_spacing))
        .unwrap_or(0.0)
}

/// Result of [`find_break`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Found {
    pub end: usize,
    pub hyphen: bool,
    /// Nothing up to the first opportunity fits.
    pub overflow: bool,
    pub forced: bool,
}

/// Find the end of the line starting at `s` (greedy, CSS Text 3 §5).
pub(super) fn find_break(m: &Meas<'_>, s: usize, avail: f32, indent: f32, x0: f32) -> Found {
    let p = m.p;
    let n = p.text.len();
    let s2 = skip_leading(p, s, n);
    let mut cur = Cursor::new(m, s2, x0 + indent);
    let bi = p.breaks.partition_point(|b| (b.pos as usize) <= s);
    let mut last_ok: Option<Brk> = None;
    for &b in p.breaks.get(bi..).unwrap_or(&[]) {
        let pos = b.pos as usize;
        let fe = trim_end(p, s2, pos, true).max(s2);
        let mut w = m.fit_width(&mut cur, s, s2, fe, pos) + indent;
        if b.hyphen() {
            w += hyphen_width(p, pos);
        }
        if w > avail + EPS {
            if let Some(ok) = last_ok {
                return Found {
                    end: ok.pos as usize,
                    hyphen: ok.hyphen(),
                    overflow: false,
                    forced: false,
                };
            }
            let fe0 = trim_end(p, s2, pos, true).max(s2);
            if let Some(e) = emergency(m, s2, fe0, avail - indent, x0 + indent) {
                return Found {
                    end: e,
                    hyphen: false,
                    overflow: true,
                    forced: false,
                };
            }
            return Found {
                end: pos,
                hyphen: b.hyphen(),
                overflow: true,
                forced: b.mandatory(),
            };
        }
        if b.mandatory() {
            return Found {
                end: pos,
                hyphen: false,
                overflow: false,
                forced: true,
            };
        }
        last_ok = Some(b);
    }
    Found {
        end: n,
        hyphen: false,
        overflow: false,
        forced: false,
    }
}

/// An emergency break inside `[s, e)` (`overflow-wrap: anywhere |
/// break-word`, CSS Text 3 §5.5): the longest prefix that fits, at least
/// one cluster. Clusters (zero-advance continuations) are not split.
fn emergency(m: &Meas<'_>, s: usize, e: usize, avail: f32, x0: f32) -> Option<usize> {
    let p = m.p;
    // overflow-wrap only applies where wrapping is allowed at all.
    if p.flag(s) & (F_OW_ANY | F_OW_BW) == 0 || p.flag(s) & F_NOWRAP != 0 {
        return None;
    }
    let sub = p.text.get(s..e)?;
    let mut cur = Cursor::new(m, s, x0);
    let mut first: Option<usize> = None;
    let mut best: Option<usize> = None;
    for (i, c) in sub.char_indices().skip(1) {
        let at = s + i;
        let own = p.cum_at(at + c.len_utf8()) - p.cum_at(at);
        if own == 0.0 && c != '\u{200B}' && c != '\t' {
            // A cluster continuation or combining mark.
            continue;
        }
        if first.is_none() {
            first = Some(at);
        }
        if cur.width(at) > avail + EPS {
            break;
        }
        best = Some(at);
    }
    best.or(first).filter(|&b| b > s && b < e)
}

/// One run of a line: text of one item, segment and bidi level, an atomic
/// inline, a tab, an abspos placeholder or an empty-box placeholder.
pub(super) enum LeafKind {
    Text {
        item: u32,
        seg: u32,
        range: Range<u32>,
        hyphen: bool,
    },
    Atomic {
        out: Box<BoxOutput>,
    },
    Tab {
        item: u32,
        pos: u32,
    },
    Empty,
    Abspos {
        id: BoxId,
        fixed: bool,
        block: bool,
        /// Content precedes it on the line (CSS 2.1 §9.4.2: text, preserved
        /// white space, atomic inlines, inline box edges with non-zero
        /// margins, borders or padding), so a block-level hypothetical box
        /// would start below the line.
        after_content: bool,
    },
    Ellipsis,
}

pub(super) struct Leaf {
    pub kind: LeafKind,
    /// Line box ([`LBox`]) containing the leaf.
    pub lbox: u32,
    pub width: f32,
    pub level: u8,
    /// Justification added after each word separator.
    pub justify: f32,
    /// Keep only glyphs within this window (text-overflow), leaf-relative.
    pub clip: Option<(f32, f32)>,
    /// Baseline shift (atomic inlines; relative to the root baseline).
    pub shift: f32,
    pub aroot: u32,
}

/// Does the line hold an absolutely positioned box inside a relatively
/// positioned inline box (the box's containing block, CSS 2.1 §10.1)?
fn line_holds_abspos_containing_block(p: &PreparedIfc, line: &Line) -> bool {
    line.leaves.iter().any(|lf| {
        let LeafKind::Abspos { .. } = lf.kind else {
            return false;
        };
        let mut lb = lf.lbox as usize;
        let mut guard = 0;
        while lb != 0 && guard < 4096 {
            let Some(b) = line.boxes.get(lb) else {
                return false;
            };
            if p.boxes.get(b.ibox as usize).is_some_and(|ib| {
                matches!(
                    ib.style.box_.position,
                    Position::Relative | Position::Sticky
                )
            }) {
                return true;
            }
            lb = b.parent as usize;
            guard += 1;
        }
        false
    })
}

/// [`line_holds_abspos_containing_block`] for any line of the IFC: an
/// absolutely positioned box inside a relatively positioned inline box.
fn ifc_holds_abspos_containing_block(p: &PreparedIfc) -> bool {
    let mut open: Vec<u32> = Vec::new();
    for it in &p.items {
        match it {
            Item::Start { ibox, .. } => open.push(*ibox),
            Item::End { .. } => {
                open.pop();
            }
            Item::Abspos { .. } => {
                if open.iter().any(|&b| {
                    p.boxes.get(b as usize).is_some_and(|ib| {
                        matches!(
                            ib.style.box_.position,
                            Position::Relative | Position::Sticky
                        )
                    })
                }) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// An inline box present on a line.
pub(super) struct LBox {
    pub ibox: u32,
    /// Parent line box (0 = the root inline box).
    pub parent: u32,
    /// The box's inline-start / inline-end edge is on this line.
    pub start: bool,
    pub end: bool,
    /// Baseline shift relative to its alignment root's baseline, then (after
    /// [`fragments::vertical`]) relative to the root baseline.
    pub shift: f32,
    /// Alignment root: 0 (the line) or the index of a `top`/`bottom`
    /// aligned box.
    pub aroot: u32,
    leaves_at_open: usize,
}

/// A laid-out line before positioning (buffers reused across lines).
#[derive(Default)]
pub(super) struct Line {
    pub leaves: Vec<Leaf>,
    pub boxes: Vec<LBox>,
    pub has_content: bool,
    /// Logical width of the content (edges, atomics, tabs, hyphen), with
    /// hanging white space.
    pub width: f32,
    /// Width of hanging trailing white space (not used for alignment).
    pub hang: f32,
    /// End of the content that counts for fitting and justification.
    pub fit_end: usize,
}

pub(super) struct BuildInput<'b> {
    pub s: usize,
    pub e: usize,
    pub is_last: bool,
    pub forced: bool,
    pub hyphen: bool,
    pub item_idx: usize,
    pub open: &'b [u32],
    pub atomics: &'b [Option<BoxOutput>],
    pub indent: f32,
    pub x0: f32,
    pub avail: f32,
}

/// Build the logical contents of a line `[s, e)`. Returns the line, the
/// next item index and the inline boxes still open at its end.
pub(super) fn build_line(
    l: &Layouter<'_>,
    m: &Meas<'_>,
    inp: &BuildInput<'_>,
    line: &mut Line,
    open: &mut Vec<u32>,
    stack: &mut Vec<u32>,
) -> usize {
    let p = m.p;
    let (s, e, is_last) = (inp.s, inp.e, inp.is_last);
    let s2 = skip_leading(p, s, e);
    let er = trim_end(p, s2, e, false).max(s2);
    let ef = trim_end(p, s2, e, true).max(s2);
    let bidi = !p.levels.is_empty();
    // UAX #9 L1: trailing white space goes to the paragraph level.
    let l1 = if bidi {
        let mut x = er;
        while x > s2 {
            match char_before(&p.text, x) {
                Some(c @ (' ' | '\t' | '\u{3000}' | '\u{2066}'..='\u{2069}')) => x -= c.len_utf8(),
                _ => break,
            }
        }
        x
    } else {
        er
    };
    let para = p.para_level(s2);
    line.leaves.clear();
    line.boxes.clear();
    line.has_content = false;
    line.width = 0.0;
    line.hang = 0.0;
    line.fit_end = ef;
    line.boxes.push(LBox {
        ibox: 0,
        parent: 0,
        start: true,
        end: true,
        shift: 0.0,
        aroot: 0,
        leaves_at_open: 0,
    });
    stack.clear();
    stack.push(0);
    let mut pen = 0.0f32;
    for &ib in inp.open {
        let parent = stack.last().copied().unwrap_or(0);
        // A `clone` box continued from the previous line starts afresh.
        let ed = m.edge(ib);
        if ed.clone {
            pen += ed.start;
            // CSS 2.1 §9.4.2: any non-zero margin, border or padding
            // makes the line non-empty, even when they add up to zero.
            if ed.start_content {
                line.has_content = true;
            }
        }
        line.boxes.push(LBox {
            ibox: ib,
            parent,
            start: ed.clone,
            end: false,
            shift: 0.0,
            aroot: 0,
            leaves_at_open: 0,
        });
        stack.push(u32::try_from(line.boxes.len() - 1).unwrap_or(0));
    }
    open.clear();
    open.extend_from_slice(inp.open);
    let mut ii = inp.item_idx;
    let tab_x = inp.x0 + inp.indent;
    let mut last_level = para;
    while let Some(it) = p.items.get(ii) {
        let ip = it.pos() as usize;
        let top = stack.last().copied().unwrap_or(0);
        match it {
            Item::Text(t) => {
                let (ts, te) = (t.range.start as usize, t.range.end as usize);
                if ts >= e && !(is_last && ts == e && te == e) {
                    break;
                }
                // Content check over the part of the item on this line.
                let (ca, cb) = (ts.max(s2), te.min(e));
                if ca < cb
                    && let Some(sub) = p.text.get(ca..cb)
                    && sub
                        .char_indices()
                        .any(|(i, c)| !(c == ' ' && p.flag(ca + i) & F_COLLAPSIBLE != 0))
                {
                    line.has_content = true;
                }
                let a = ts.max(s2);
                let b = te.min(er);
                let mut x = a;
                while x < b {
                    let Some(c) = p.text.get(x..).and_then(|s| s.chars().next()) else {
                        break;
                    };
                    if c == '\n' {
                        x += 1;
                        continue;
                    }
                    if c == '\t' {
                        let tab = p
                            .tabs
                            .get(p.tabs.partition_point(|t| (t.pos as usize) < x))
                            .filter(|t| t.pos as usize == x)
                            .copied();
                        let w = match tab {
                            Some(t) => {
                                let at = tab_x + pen;
                                next_tab_stop(at, &t) - at
                            }
                            None => 0.0,
                        };
                        line.leaves.push(leaf(
                            LeafKind::Tab {
                                item: u32::try_from(ii).unwrap_or(u32::MAX),
                                pos: u32::try_from(x).unwrap_or(u32::MAX),
                            },
                            top,
                            w,
                            para,
                        ));
                        pen += w;
                        x += 1;
                        continue;
                    }
                    // The shaped segment containing x.
                    let segs = p
                        .segs
                        .get(t.segs.start as usize..t.segs.end as usize)
                        .unwrap_or(&[]);
                    let si = segs.partition_point(|sg| (sg.start as usize) <= x);
                    let Some(sg) = si.checked_sub(1).and_then(|i| segs.get(i)) else {
                        x += c.len_utf8();
                        continue;
                    };
                    if (sg.end as usize) <= x {
                        x += c.len_utf8();
                        continue;
                    }
                    let mut y = (sg.end as usize).min(b);
                    let mut level = sg.level;
                    if bidi {
                        if x >= l1 {
                            level = para;
                        } else if y > l1 {
                            y = l1;
                        }
                    }
                    // Only bidi formatting characters (invisible, and
                    // resolved to the level of the text before them): no
                    // leaf, so they cannot split an inline box into extra
                    // pieces when reordered (UAX #9 X9 removes them).
                    if p.text.as_bytes().get(x).is_some_and(|&b| b >= 0x80)
                        && p.text
                            .get(x..y)
                            .is_some_and(|s| s.chars().all(is_bidi_control))
                    {
                        x = y;
                        continue;
                    }
                    let w = p.cum_at(y) - p.cum_at(x);
                    let seg_idx = t.segs.start as usize + si - 1;
                    line.leaves.push(leaf(
                        LeafKind::Text {
                            item: u32::try_from(ii).unwrap_or(u32::MAX),
                            seg: u32::try_from(seg_idx).unwrap_or(u32::MAX),
                            range: u32::try_from(x).unwrap_or(u32::MAX)
                                ..u32::try_from(y).unwrap_or(u32::MAX),
                            hyphen: false,
                        },
                        top,
                        w,
                        level,
                    ));
                    last_level = level;
                    pen += w;
                    x = y;
                }
                if te <= e {
                    ii += 1;
                } else {
                    break;
                }
            }
            Item::Start { ibox, .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                let b = p.boxes.get(*ibox as usize);
                let ed = m.edge(*ibox);
                if ed.start_content {
                    line.has_content = true;
                }
                pen += ed.start;
                line.boxes.push(LBox {
                    ibox: *ibox,
                    parent: top,
                    start: ed.clone || b.is_some_and(|b| b.first),
                    end: false,
                    shift: 0.0,
                    aroot: 0,
                    leaves_at_open: line.leaves.len(),
                });
                stack.push(u32::try_from(line.boxes.len() - 1).unwrap_or(0));
                open.push(*ibox);
                ii += 1;
            }
            Item::End { ibox, .. } => {
                if ip > e {
                    break;
                }
                let ed = m.edge(*ibox);
                if ed.end_content {
                    line.has_content = true;
                }
                pen += ed.end;
                if stack.len() > 1
                    && let Some(lb) = stack.pop()
                    && let Some(x) = line.boxes.get_mut(lb as usize)
                {
                    x.end = ed.clone || p.boxes.get(*ibox as usize).is_some_and(|b| b.last);
                    if line.leaves.len() == x.leaves_at_open {
                        let lvl = if bidi && ip < p.text.len() {
                            p.level(ip)
                        } else {
                            last_level
                        };
                        line.leaves.push(leaf(LeafKind::Empty, lb, 0.0, lvl));
                    }
                }
                open.pop();
                ii += 1;
            }
            Item::Atomic { .. } => {
                if ip >= e && !(is_last && ip == e) {
                    break;
                }
                if let Some(Some(o)) = inp.atomics.get(ii) {
                    let w = o.frag.border_box.width() + o.margin.left + o.margin.right;
                    let level = p.level(ip);
                    line.leaves.push(leaf(
                        LeafKind::Atomic {
                            out: Box::new(o.clone()),
                        },
                        top,
                        w,
                        level,
                    ));
                    last_level = level;
                    pen += w;
                    line.has_content = true;
                }
                ii += 1;
            }
            Item::Float { .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                ii += 1;
            }
            Item::Abspos { id, .. } => {
                if ip > e || (ip == e && !is_last) {
                    break;
                }
                let ab = l.b(*id);
                let fixed = ab.style.position() == Position::Fixed;
                let block = crate::positioned::is_block_level_hypothetical(ab);
                line.leaves.push(leaf(
                    LeafKind::Abspos {
                        id: *id,
                        fixed,
                        block,
                        after_content: line.has_content,
                    },
                    top,
                    0.0,
                    last_level,
                ));
                ii += 1;
            }
            Item::Br { .. } => {
                if ip >= e {
                    break;
                }
                line.has_content = true;
                ii += 1;
            }
            Item::Wbr { .. } => {
                if ip > e {
                    break;
                }
                ii += 1;
            }
        }
    }
    // Boxes continuing past the line: a `clone` box ends here too (its end
    // edge closes the line); those with nothing on it still show their
    // edges.
    for &lb in stack.iter().skip(1) {
        if let Some(x) = line.boxes.get_mut(lb as usize) {
            let ed = m.edge(x.ibox);
            if ed.clone {
                x.end = true;
                pen += ed.end;
                if ed.end_content {
                    line.has_content = true;
                }
            }
            if line.leaves.len() == x.leaves_at_open && (x.start || x.end) {
                line.leaves.push(leaf(LeafKind::Empty, lb, 0.0, last_level));
            }
        }
    }
    // Soft hyphen: the hyphen goes after the last text run.
    if inp.hyphen
        && let Some(lf) = line
            .leaves
            .iter_mut()
            .rev()
            .find(|lf| matches!(lf.kind, LeafKind::Text { .. }))
        && let LeafKind::Text { hyphen, .. } = &mut lf.kind
    {
        *hyphen = true;
        let w = hyphen_width(p, e);
        lf.width += w;
        pen += w;
    }
    // Hanging trailing white space (conditionally hung before a forced
    // break: it only hangs if it does not fit).
    let hang = if er > ef {
        p.cum_at(er) - p.cum_at(ef)
    } else {
        0.0
    };
    line.width = pen;
    line.hang = if inp.forced && pen + inp.indent <= inp.avail + EPS {
        0.0
    } else {
        hang
    };
    ii
}

fn leaf(kind: LeafKind, lbox: u32, width: f32, level: u8) -> Leaf {
    Leaf {
        kind,
        lbox,
        width,
        level,
        justify: 0.0,
        clip: None,
        shift: 0.0,
        aroot: 0,
    }
}

/// Map a text position between the two variants of a prepared IFC (normal
/// and `::first-line`), which have the same items.
pub(super) fn map_pos(from: &PreparedIfc, to: &PreparedIfc, pos: usize) -> usize {
    if std::ptr::eq(from, to) {
        return pos;
    }
    if let Some((i, t)) = from.text_item_at(pos)
        && let Some(Item::Text(u)) = to.items.get(i)
    {
        let off = pos - t.range.start as usize;
        let (tl, ul) = (
            (t.range.end - t.range.start) as usize,
            (u.range.end - u.range.start) as usize,
        );
        if tl == ul {
            return u.range.start as usize + off;
        }
        // Different lengths (first-line text-transform): map through the
        // source offset.
        // The first position at or after the same source character.
        let so = from.source_offset(t, u32::try_from(pos).unwrap_or(u32::MAX));
        if let Some(sub) = to.text.get(u.range.start as usize..u.range.end as usize) {
            for (k, _) in sub.char_indices() {
                let at = u.range.start as usize + k;
                if to.source_offset(u, u32::try_from(at).unwrap_or(u32::MAX)) >= so {
                    return at;
                }
            }
        }
        return u.range.end as usize;
    }
    let pos32 = u32::try_from(pos).unwrap_or(u32::MAX);
    let k = from.items.partition_point(|it| it.pos() < pos32);
    to.items
        .get(k)
        .map_or(to.text.len(), |it| it.pos() as usize)
        .min(to.text.len())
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
    let p0 = prepared(l, id);
    let p1 = p0.first_line.clone();
    let mut out = IfcOutput::default();
    let mut bufs = l.inline_bufs.take().unwrap_or_default();
    let LayoutBufs {
        line,
        open,
        next_open,
        stack,
        deferred,
        placed,
        atomics,
        scratch,
        meas0: mb0,
        meas1: mb1,
    } = &mut *bufs;
    // Atomic inlines are laid out up front (their size does not depend on
    // their position).
    atomics.clear();
    atomics.resize(p0.items.len(), None);
    for (ii, it) in p0.items.iter().enumerate() {
        if let Item::Atomic { id: a, .. } = it
            && let Some(slot) = atomics.get_mut(ii)
        {
            *slot = Some(l.layout_independent(
                *a,
                Cb {
                    width,
                    height: cb.height,
                },
                WidthMode::Shrink(width),
                None,
            ));
        }
    }
    let atomic_w = |i: usize| {
        atomics.get(i).and_then(|o| o.as_ref()).map_or(0.0, |o| {
            o.frag.border_box.width() + o.margin.left + o.margin.right
        })
    };
    let m0 = Meas::with_bufs(&p0, width, &atomic_w, mb0);
    let m1 = p1
        .as_deref()
        .map(|p| Meas::with_bufs(p, width, &atomic_w, mb1));
    // A list item with an outside marker and no line of its own gets one
    // empty line box (with the strut) for the marker to sit in, as in
    // Blink and Gecko (CSS Lists 3 §3.1 places the marker against the
    // first line box).
    let marker_line = !p0.has_content && l.b(id).marker.is_some();
    // Without content the block's margins collapse through it, unless a
    // positioned inline box keeps a zero-height line for the boxes in it
    // ([`holds_abspos_containing_block`]).
    let holder = !p0.has_content && !marker_line && ifc_holds_abspos_containing_block(&p0);
    let top = if p0.has_content || marker_line || holder {
        Some(seq.resolve())
    } else {
        None
    };
    out.top = top;
    let base_y = top.unwrap_or_else(|| seq.position());
    let cstyle = l.b(id).style.clone();
    let rtl = cstyle.inherited.direction == Direction::Rtl;
    let indent = if indents_first_line(l, id) {
        lp(&cstyle.inherited.text_indent, width)
    } else {
        0.0
    };
    // `start`/`end` follow the container's direction, or each paragraph's
    // with `unicode-bidi: plaintext` (CSS Text 3 §6.1, Writing Modes 3
    // §2.4.1).
    let plaintext = cstyle.text_reset.unicode_bidi == ferrite_css::values::UnicodeBidi::Plaintext;
    let aligns = [
        resolve_align(l, id, &cstyle, false),
        resolve_align(l, id, &cstyle, true),
    ];
    let ellipsis = ellipsis_info(l, id, &cstyle);
    // The static position of block-level abspos boxes: the start edge of
    // the content box (`crate::positioned::Layouter::static_end_edge`).
    let block_start_x = if rtl && !crate::positioned::is_flex_or_grid(&cstyle) {
        content_x + width
    } else {
        content_x
    };
    let n = p0.text.len();
    let mut s = 0usize;
    let mut y = 0.0f32;
    let mut item_idx = 0usize;
    open.clear();
    let mut first_line = true;
    let mut guard = 0usize;
    deferred.clear();
    placed.clear();
    placed.resize(p0.items.len(), false);
    loop {
        if s >= n && item_idx >= p0.items.len() {
            break;
        }
        guard += 1;
        if guard > 2 * (n + p0.items.len()) + 64 {
            break;
        }
        let use1 = first_line && m1.is_some();
        let m = match (&m1, use1) {
            (Some(m1), true) => m1,
            _ => &m0,
        };
        let p = m.p;
        let sc = map_pos(&p0, p, s);
        // Floats at the very start of the line (nothing before them on it)
        // are placed first, so the line flows around them (CSS 2.1 §9.5).
        {
            let mut k = item_idx;
            while let Some(it) = p.items.get(k) {
                if it.pos() as usize > sc
                    || matches!(it, Item::Text(_) | Item::Atomic { .. } | Item::Br { .. })
                {
                    break;
                }
                if let Item::Float { id: f, .. } = it
                    && placed.get(k) == Some(&false)
                {
                    if let Some(slot) = placed.get_mut(k) {
                        *slot = true;
                    }
                    let h = l.layout_float(*f, cb, content_x, width, base_y + y, seq);
                    out.hoisted.extend(h);
                }
                k += 1;
            }
        }
        let line_top = base_y + y;
        let strut_h = p.boxes.first().map_or(0.0, |b| b.line_height);
        let ind = if first_line { indent } else { 0.0 };
        let mut probe_h = strut_h;
        let mut attempt = 0;
        let mut moved = false;
        let result = loop {
            let (left, right) =
                seq.floats
                    .available_inline_space(line_top, probe_h, content_x, content_x + width);
            let avail = non_neg(right - left);
            // Tab stops are measured from the content edge.
            let x0 = if rtl {
                content_x + width - right
            } else {
                left - content_x
            };
            let found = find_break(m, sc, avail, ind, x0);
            let narrowed = left > content_x + EPS || right < content_x + width - EPS;
            if found.overflow && narrowed {
                // Nothing fits beside the floats: move below them.
                if let Some(nb) = seq.floats.next_bottom(line_top, probe_h.max(1.0))
                    && nb > line_top
                {
                    y = nb - base_y;
                    moved = true;
                    break None;
                }
            }
            let e = found.end.max(sc);
            // Items at the end of the line belong to it at the end of the
            // content or a soft wrap opportunity; after a forced break they
            // start the next line (a float or abspos box after `<br>`).
            let items_at_end = !found.forced;
            let is_last = e >= p.text.len() && items_at_end;
            // Floats in this line: beside it when they fit in what the
            // content before them leaves (trailing collapsible white space
            // does not count), else below it (CSS 2.1 §9.5, §9.5.1). Once
            // one goes below, so do the later ones (rule 5: no float above
            // an earlier one). Placing one shortens the line: break it again.
            if place_line_floats(
                l,
                &LineFloats {
                    m,
                    sc,
                    e,
                    items_at_end,
                    item_idx,
                    x0,
                    ind,
                    line_top,
                    probe_h,
                    content_x,
                    width,
                    cb,
                },
                placed,
                deferred,
                seq,
                &mut out.hoisted,
            ) {
                continue;
            }
            let next_item = build_line(
                l,
                m,
                &BuildInput {
                    s: sc,
                    e,
                    is_last,
                    forced: found.forced,
                    hyphen: found.hyphen,
                    item_idx,
                    open,
                    atomics,
                    indent: ind,
                    x0,
                    avail,
                },
                line,
                next_open,
                stack,
            );
            // A line without content is a zero-height line box (CSS 2.1
            // §9.4.2), but positioned inline boxes holding absolutely
            // positioned boxes keep their fragments (§10.1: their padding
            // boxes are those boxes' containing block).
            let holder = !line.has_content && line_holds_abspos_containing_block(p, line);
            let (vt, vb) = if line.has_content || holder {
                fragments::vertical(l, p, line)
            } else {
                (0.0, 0.0)
            };
            let h = non_neg(vb - vt);
            // The line is taller than the probe: it must avoid every float
            // over its whole height (CSS 2.1 §9.5: line boxes next to a
            // float are shortened), so lay it out again in the band left
            // over that height (bounded retries).
            attempt += 1;
            if line.has_content
                && h > probe_h + EPS
                && !seq.floats.clear_below(line_top)
                && attempt < 4
            {
                let (l3, r3) =
                    seq.floats
                        .available_inline_space(line_top, h, content_x, content_x + width);
                if (l3 - left).abs() > EPS || (r3 - right).abs() > EPS {
                    probe_h = h;
                    continue;
                }
            }
            break Some((next_item, e, left, avail, vt, vb, found, holder));
        };
        let Some((next_item, e, left, avail, vt, vb, found, holder)) = result else {
            debug_assert!(moved);
            continue;
        };
        let line_x = left - content_x;
        let e0 = map_pos(p, &p0, e);
        let is_last = e >= p.text.len();
        if line.has_content || holder {
            // The last line of the block and lines ending in a forced break
            // use `text-align-last`.
            let last_line = is_last || found.forced;
            let rtl_base = p.para_level(skip_leading(p, sc, e)) % 2 == 1;
            let (align, align_last) = aligns[usize::from(if plaintext { rtl_base } else { rtl })];
            let geo = LineGeo {
                cb_w: width,
                avail,
                indent: ind,
                line_x,
                line_y: y,
                align: if last_line { align_last } else { align },
                rtl_base,
                content_x,
                base_y,
                ellipsis: ellipsis.as_ref(),
                vt,
                vb,
                block_start_x,
            };
            let mut lf = fragments::emit(l, m, line, &geo, &mut out.hoisted, scratch);
            if holder {
                lf.rect = Rect::new(lf.rect.x(), lf.rect.y(), lf.rect.width(), 0.0);
            } else {
                if out.first_baseline.is_none() {
                    out.first_baseline = Some(y + lf.baseline);
                }
                out.last_baseline = Some(y + lf.baseline);
                y += lf.rect.height();
            }
            out.lines.push(lf);
            first_line = false;
        } else {
            // An empty line: only abspos static positions, at its start
            // edge.
            let inline_x = if rtl {
                content_x + line_x + avail
            } else {
                content_x + line_x
            };
            fragments::emit_empty(line, inline_x, block_start_x, line_top, &mut out.hoisted);
        }
        for f in deferred.drain(..) {
            let h = l.layout_float(f, cb, content_x, width, base_y + y, seq);
            out.hoisted.extend(h);
        }
        item_idx = next_item;
        std::mem::swap(open, next_open);
        if e0 <= s && is_last && item_idx >= p0.items.len() {
            break;
        }
        s = e0.max(s);
        if s >= n && item_idx >= p0.items.len() {
            break;
        }
    }
    if marker_line
        && out.lines.is_empty()
        && let Some(strut) = p0.boxes.first()
    {
        let m = &strut.metrics;
        let baseline = (strut.line_height - (m.ascent + m.descent)) / 2.0 + m.ascent;
        let h = non_neg(strut.line_height);
        // Shortened by floats like any line box (the marker sits beside
        // them).
        let (left, right) =
            seq.floats
                .available_inline_space(base_y + y, h, content_x, content_x + width);
        out.lines.push(LineFragment {
            rect: Rect::new(left - content_x, y, non_neg(right - left), h),
            baseline,
            children: Vec::new(),
        });
        out.first_baseline = Some(y + baseline);
        out.last_baseline = Some(y + baseline);
        y += h;
    }
    out.height = y;
    if let Some(t) = top {
        seq.cursor = t + y;
    }
    m0.recycle(mb0);
    if let Some(m1) = m1 {
        m1.recycle(mb1);
    }
    l.inline_bufs = Some(bufs);
    out
}

/// What [`place_line_floats`] needs to know about the line being laid out.
struct LineFloats<'m, 'a> {
    m: &'m Meas<'a>,
    /// Line start and (break) end in `m.p`.
    sc: usize,
    e: usize,
    /// Items at `e` belong to this line (no forced break at `e`).
    items_at_end: bool,
    item_idx: usize,
    /// Tab origin and `text-indent` of the line.
    x0: f32,
    ind: f32,
    line_top: f32,
    probe_h: f32,
    content_x: f32,
    width: f32,
    cb: Cb,
}

/// Place the floats of the line `[sc, e)` not placed yet (CSS 2.1 §9.5.1):
/// a float goes beside the line when it fits in the space left by the
/// content before it on the line, up to the next soft wrap opportunity
/// (trailing collapsible white space excluded, as it would be trimmed at a
/// break there; as in Blink and Gecko), otherwise below the line
/// (`deferred`); after one goes below the line, all later ones do too
/// (rule 5: a float's top is not above an earlier float's). Returns
/// whether a float was placed beside the line, which shortens it.
fn place_line_floats(
    l: &mut Layouter<'_>,
    lf: &LineFloats<'_, '_>,
    placed: &mut [bool],
    deferred: &mut Vec<BoxId>,
    seq: &mut Seq,
    hoisted: &mut Vec<crate::flow::Hoisted>,
) -> bool {
    let (m, p) = (lf.m, lf.m.p);
    let mut any = false;
    let mut scan = lf.item_idx;
    while let Some(it) = p.items.get(scan) {
        let ip = it.pos() as usize;
        if ip > lf.e || (ip == lf.e && !lf.items_at_end) {
            break;
        }
        if let Item::Float { id: f, .. } = it
            && placed.get(scan) == Some(&false)
        {
            if let Some(slot) = placed.get_mut(scan) {
                *slot = true;
            }
            if !deferred.is_empty() {
                deferred.push(*f);
                scan += 1;
                continue;
            }
            // A float that rule 5 or its clearance would move below the
            // line's top is not beside the line (as in Blink).
            let st = &l.b(*f).style;
            let below = seq.floats.last_top() > lf.line_top + EPS
                || seq
                    .floats
                    .clear_position(st.box_.clear, st.inherited.direction)
                    .is_some_and(|c| c > lf.line_top + EPS);
            if below {
                deferred.push(*f);
                scan += 1;
                continue;
            }
            let o = l.layout_independent(*f, lf.cb, WidthMode::Shrink(lf.width), None);
            let fw = o.frag.border_box.width() + o.margin.left + o.margin.right;
            // The content before it up to where the line could end: the
            // next soft wrap opportunity (a float inside a word or in
            // `nowrap` text cannot be separated from the text around it;
            // WPT float-nowrap-*).
            let stop = p
                .breaks
                .get(p.breaks.partition_point(|b| (b.pos as usize) < ip))
                .map_or(lf.e, |b| (b.pos as usize).min(lf.e))
                .max(ip);
            let used = {
                let s2 = skip_leading(p, lf.sc, stop);
                let fe = trim_end(p, s2, stop, true).max(s2);
                m.fit_width(
                    &mut Cursor::new(m, s2, lf.x0 + lf.ind),
                    lf.sc,
                    s2,
                    fe,
                    stop.max(s2),
                ) + lf.ind
            };
            let (l2, r2) = seq.floats.available_inline_space(
                lf.line_top,
                lf.probe_h,
                lf.content_x,
                lf.content_x + lf.width,
            );
            if used + fw <= non_neg(r2 - l2) + EPS {
                let h = l.layout_float(*f, lf.cb, lf.content_x, lf.width, lf.line_top, seq);
                hoisted.extend(h);
                any = true;
            } else {
                deferred.push(*f);
            }
        }
        scan += 1;
    }
    any
}

/// Does `text-indent` apply to the first line of block container `id`?
/// CSS 2.1 §16.1: only to the first formatted line of an element, so "the
/// first line of an anonymous block box is only affected if it is the
/// first child of its parent element" (CSS Text 3 §8.1 likewise).
pub(super) fn indents_first_line(l: &Layouter<'_>, id: BoxId) -> bool {
    let b = l.b(id);
    if b.node.is_some() || b.pseudo.is_some() {
        return true;
    }
    let Some(parent) = b.parent else {
        return true;
    };
    l.b(parent)
        .children
        .iter()
        .copied()
        .find(|&c| l.b(c).outer != Outer::OutsideMarker)
        == Some(id)
}

/// Resolved physical alignment of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Align {
    Left,
    Right,
    Center,
    /// Justify; falls back to the start side when there are no
    /// justification opportunities.
    Justify {
        rtl: bool,
    },
}

/// `text-align` / `text-align-last` (CSS Text 3 §6.1, §6.3) resolved
/// against the container's direction. `match-parent` uses the parent's
/// `text-align` and direction.
fn resolve_align(l: &Layouter<'_>, id: BoxId, style: &ComputedStyle, rtl: bool) -> (Align, Align) {
    // The legacy HTML values (`-webkit-center` etc.) align inline content
    // like their plain counterparts; block children are aligned by block
    // layout (HTML §15.3.3).
    let phys = |a: TextAlign, rtl: bool| match a.inline_alignment() {
        TextAlign::Left | TextAlign::WebkitLeft => Align::Left,
        TextAlign::Right | TextAlign::WebkitRight => Align::Right,
        TextAlign::Center | TextAlign::WebkitCenter => Align::Center,
        TextAlign::Auto => {
            if rtl {
                Align::Right
            } else {
                Align::Left
            }
        }
        TextAlign::Justify => Align::Justify { rtl },
        TextAlign::Start => {
            if rtl {
                Align::Right
            } else {
                Align::Left
            }
        }
        TextAlign::End => {
            if rtl {
                Align::Left
            } else {
                Align::Right
            }
        }
        TextAlign::MatchParent => {
            if rtl {
                Align::Right
            } else {
                Align::Left
            }
        }
    };
    let resolve = |a: TextAlign| -> Align {
        if a != TextAlign::MatchParent {
            return phys(a, rtl);
        }
        // match-parent: the parent's value, start/end against its direction.
        let mut cur = l.b(id).parent;
        for _ in 0..64 {
            let Some(pid) = cur else { break };
            let ps = &l.b(pid).style;
            let pa = ps.inherited.text_align;
            if pa != TextAlign::MatchParent {
                return phys(pa, ps.inherited.direction == Direction::Rtl);
            }
            cur = l.b(pid).parent;
        }
        phys(TextAlign::Start, rtl)
    };
    let align = resolve(style.inherited.text_align);
    // `text-align-last: auto` (the initial value): like `text-align`,
    // except that `justify` aligns the last line to the start.
    let last = match style.inherited.text_align_last {
        TextAlign::Auto => match align {
            Align::Justify { .. } => phys(TextAlign::Start, rtl),
            a => a,
        },
        a => resolve(a),
    };
    (align, last)
}

/// The ellipsis of `text-overflow: ellipsis` (CSS Overflow 3 §5.1): only
/// for block containers that clip their inline overflow.
pub(super) struct EllipsisInfo {
    pub shaped: Arc<ShapedText>,
    pub width: f32,
    pub style: Arc<ComputedStyle>,
    pub metrics: FontMetrics,
    pub size: f32,
}

fn ellipsis_info(
    l: &mut Layouter<'_>,
    id: BoxId,
    style: &Arc<ComputedStyle>,
) -> Option<EllipsisInfo> {
    if style.text_reset.text_overflow != TextOverflow::Ellipsis {
        return None;
    }
    let b = l.b(id);
    let (ox, _) = l.used_overflow(b);
    if ox == ferrite_css::values::Overflow::Visible {
        return None;
    }
    let (font, metrics, _, size) = metrics_for(l, style);
    let mut cnt = 0;
    let shaped = l
        .text
        .shape(l.ctx.text, "\u{2026}", font, size, false, &mut cnt);
    l.stats.text_runs_shaped = l.stats.text_runs_shaped.saturating_add(cnt);
    if shaped.glyphs.is_empty() {
        compat::report(
            CompatArea::Layout,
            "text-overflow: ellipsis",
            "the font has no ellipsis glyph",
        );
    }
    Some(EllipsisInfo {
        width: shaped.width,
        shaped,
        style: style.clone(),
        metrics,
        size,
    })
}
