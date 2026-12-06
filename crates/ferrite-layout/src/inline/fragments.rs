//! From a line's logical contents to fragments:
//!
//! 1. [`vertical`]: CSS 2.1 §10.8 / CSS Inline 3 — every inline box's
//!    line-height box (A + D plus half-leading, the strut for the root) and
//!    every atomic inline's margin box is aligned per `vertical-align`
//!    relative to its parent; `top`/`bottom` aligned subtrees are aligned
//!    to the line box afterwards (and may grow it).
//! 2. [`emit`]: UAX #9 L2 reordering of the line's leaves, reordering-induced
//!    box fragmentation with the start/end edges assigned in visual order
//!    (CSS Writing Modes 3 §2.4.5), justification by expanding word
//!    separators (CSS Text 3 §7.2), `text-align`, `text-indent`,
//!    `text-overflow: ellipsis` (CSS Overflow 3 §5.1), and the fragments
//!    (positions relative to the parent fragment, glyphs relative to their
//!    text fragment).

use std::sync::Arc;

use ferrite_css::values::{Direction, VerticalAlign};
use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{Point, Rect, ShapedGlyph, SideOffsets};
use smallvec::SmallVec;

use super::bidi;
use super::line::{Align, EllipsisInfo, Leaf, LeafKind, Line, Meas};
use super::prepare::{is_invisible, is_word_separator, metrics_for, spacing_after};
use super::{F_SEP, Item, PreparedIfc, Seg, TextItem};
use crate::flow::{Cb, Hoisted, Layouter, overflow_of, positioned, relative_offset};
use crate::fragment::{
    BoxFragment, BoxFragmentKind, Fragment, GlyphRunData, InlineEdges, LineFragment,
    PositionedGlyph, TextFragment,
};
use crate::style::{clamp_len, lp, non_neg};

/// `vertical-align` offset of a box relative to its parent's baseline (y
/// down), for everything except `top`/`bottom`. `a`/`d` are the box's
/// ascent/descent above/below its baseline *including* half-leading (the
/// line-height box) or the margin box for atomics.
fn valign_offset(va: &VerticalAlign, a: f32, d: f32, own_lh: f32, parent: &super::IBox) -> f32 {
    let pm = &parent.metrics;
    let pfs = parent.style.font_size();
    match va {
        VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
        // CSS 2.1 leaves the sub/super offsets to the UA; these are
        // Blink's (font-size / 5 + 1 and font-size / 3 + 1).
        VerticalAlign::Sub => pfs / 5.0 + 1.0,
        VerticalAlign::Super => -(pfs / 3.0 + 1.0),
        // Top of the box at the top of the parent's content area.
        VerticalAlign::TextTop => a - pm.ascent,
        // Bottom of the box at the bottom of the parent's content area.
        VerticalAlign::TextBottom => pm.descent - d,
        // Midpoint of the box at the parent's baseline + half its x-height.
        VerticalAlign::Middle => (a - d) / 2.0 - pm.x_height / 2.0,
        // Raise by the length; percentages of the box's own line-height.
        VerticalAlign::Length(v) => -lp(v, own_lh),
    }
}

/// An alignment root: the line (index 0) or a `top`/`bottom` aligned
/// subtree, with its extent relative to its own baseline.
struct Root {
    min: f32,
    max: f32,
    top: bool,
}

/// Vertical alignment of one line (CSS 2.1 §10.8.1). Sets every line box's
/// and atomic leaf's baseline shift relative to the root baseline; returns
/// the line box's top and bottom relative to the root baseline.
pub(super) fn vertical(l: &mut Layouter<'_>, p: &PreparedIfc, line: &mut Line) -> (f32, f32) {
    let Some(root) = p.boxes.first() else {
        return (0.0, 0.0);
    };
    // The strut: the block container's root inline box (for a first line
    // with `::first-line` styles, the block's own, not the first-line box).
    let outer = p.outer_root.as_ref();
    let strut = outer.unwrap_or(root);
    let half = (strut.line_height - (strut.metrics.ascent + strut.metrics.descent)) / 2.0;
    let mut roots: SmallVec<[Root; 4]> = smallvec::smallvec![Root {
        min: -(strut.metrics.ascent + half),
        max: strut.metrics.descent + half,
        top: true,
    }];
    let extend = |roots: &mut SmallVec<[Root; 4]>, r: u32, lo: f32, hi: f32| {
        if let Some(x) = roots.get_mut(r as usize) {
            x.min = x.min.min(lo);
            x.max = x.max.max(hi);
        }
    };
    // The `::first-line` box (line box 0 of a first-line variant) is an
    // inline box in the block's root inline box: its line-height box takes
    // part in the line box, aligned per its `vertical-align`.
    if let (Some(outer), Some(lb0)) = (outer, line.boxes.first_mut()) {
        let (a, d, lh) = (root.metrics.ascent, root.metrics.descent, root.line_height);
        let half = (lh - (a + d)) / 2.0;
        let va = &root.style.box_.vertical_align;
        if matches!(va, VerticalAlign::Top | VerticalAlign::Bottom) {
            lb0.aroot = u32::try_from(roots.len()).unwrap_or(0);
            lb0.shift = 0.0;
            roots.push(Root {
                min: -(a + half),
                max: d + half,
                top: matches!(va, VerticalAlign::Top),
            });
        } else {
            let off = clamp_len(valign_offset(va, a + half, d + half, lh, outer));
            lb0.aroot = 0;
            lb0.shift = off;
            extend(&mut roots, 0, off - a - half, off + d + half);
        }
    }
    for lb in 1..line.boxes.len() {
        let (ibox, parent) = (line.boxes[lb].ibox, line.boxes[lb].parent as usize);
        let Some(b) = p.boxes.get(ibox as usize) else {
            continue;
        };
        let pbox = line
            .boxes
            .get(parent)
            .and_then(|x| p.boxes.get(x.ibox as usize))
            .unwrap_or(root);
        let (pshift, proot) = line
            .boxes
            .get(parent)
            .map_or((0.0, 0), |x| (x.shift, x.aroot));
        let (a, d, lh) = (b.metrics.ascent, b.metrics.descent, b.line_height);
        let half = (lh - (a + d)) / 2.0;
        let va = &b.style.box_.vertical_align;
        if matches!(va, VerticalAlign::Top | VerticalAlign::Bottom) {
            let r = u32::try_from(roots.len()).unwrap_or(0);
            roots.push(Root {
                min: -(a + half),
                max: d + half,
                top: matches!(va, VerticalAlign::Top),
            });
            line.boxes[lb].aroot = r;
            line.boxes[lb].shift = 0.0;
        } else {
            let off = valign_offset(va, a + half, d + half, lh, pbox);
            let shift = clamp_len(pshift + off);
            line.boxes[lb].aroot = proot;
            line.boxes[lb].shift = shift;
            extend(&mut roots, proot, shift - a - half, shift + d + half);
        }
    }
    for i in 0..line.leaves.len() {
        let LeafKind::Atomic { out } = &line.leaves[i].kind else {
            continue;
        };
        let h = out.frag.border_box.height() + out.margin.top + out.margin.bottom;
        // An atomic inline without a baseline (no in-flow line box, or a
        // scroll container) aligns its bottom margin edge (CSS 2.1 §10.8.1).
        // For scroll containers this follows CSS Align 3 §9.1 and current
        // browsers rather than CSS 2.2's "the higher of the bottom margin
        // edge and the last line box's baseline", which WPT
        // CSS2/visudet/inline-block-baseline-003..006 still assert: those
        // tests are expected to fail.
        let bl = match out.last_baseline {
            Some(b) => b + out.margin.top,
            None => h,
        };
        let style = out.frag.style.clone();
        let parent = line.leaves[i].lbox as usize;
        let pbox = line
            .boxes
            .get(parent)
            .and_then(|x| p.boxes.get(x.ibox as usize))
            .unwrap_or(root);
        let (pshift, proot) = line
            .boxes
            .get(parent)
            .map_or((0.0, 0), |x| (x.shift, x.aroot));
        let va = &style.box_.vertical_align;
        if matches!(va, VerticalAlign::Top | VerticalAlign::Bottom) {
            let r = u32::try_from(roots.len()).unwrap_or(0);
            roots.push(Root {
                min: -bl,
                max: h - bl,
                top: matches!(va, VerticalAlign::Top),
            });
            line.leaves[i].aroot = r;
            line.leaves[i].shift = 0.0;
        } else {
            let own_lh = if matches!(va, VerticalAlign::Length(_)) {
                metrics_for(l, &style).2
            } else {
                0.0
            };
            let off = valign_offset(va, bl, h - bl, own_lh, pbox);
            let shift = clamp_len(pshift + off);
            line.leaves[i].aroot = proot;
            line.leaves[i].shift = shift;
            extend(&mut roots, proot, shift - bl, shift + h - bl);
        }
    }
    // `top` / `bottom` subtrees (CSS 2.1 §10.8.1): aligned to the line box,
    // which grows when they are taller.
    let (mut top, mut bottom) = (roots[0].min, roots[0].max);
    for r in roots.iter().skip(1) {
        let h = r.max - r.min;
        if r.top {
            bottom = bottom.max(top + h);
        } else {
            top = top.min(bottom - h);
        }
    }
    let base: SmallVec<[f32; 4]> = roots
        .iter()
        .enumerate()
        .map(|(i, r)| {
            if i == 0 {
                0.0
            } else if r.top {
                top - r.min
            } else {
                bottom - r.max
            }
        })
        .collect();
    for b in line.boxes.iter_mut() {
        b.shift += base.get(b.aroot as usize).copied().unwrap_or(0.0);
    }
    for lf in line.leaves.iter_mut() {
        if matches!(lf.kind, LeafKind::Atomic { .. }) {
            lf.shift += base.get(lf.aroot as usize).copied().unwrap_or(0.0);
        }
    }
    (clamp_len(top), clamp_len(bottom))
}

/// Geometry and settings of one line.
pub(super) struct LineGeo<'a> {
    pub avail: f32,
    pub indent: f32,
    /// Line box left edge relative to the content box.
    pub line_x: f32,
    /// Line box top relative to the IFC top.
    pub line_y: f32,
    pub align: Align,
    pub rtl_base: bool,
    /// BFC coordinates of the content box left edge and IFC top.
    pub content_x: f32,
    pub base_y: f32,
    pub ellipsis: Option<&'a EllipsisInfo>,
    /// Line box top / bottom relative to the root baseline.
    pub vt: f32,
    pub vb: f32,
    /// Containing block width (percentages of relative offsets).
    pub cb_w: f32,
    /// BFC x of the inline-start content edge of the block container: the
    /// static position of a block-level hypothetical box (its left margin
    /// edge, or its right one in a right-to-left container,
    /// `crate::positioned` conventions).
    pub block_start_x: f32,
}

const NONE: u32 = u32::MAX;

/// A node of the visual fragment tree of a line: a piece of an inline box
/// or a leaf. Children are linked (`first_child` / `next`) in visual order.
#[derive(Clone, Copy)]
struct Node {
    lbox: u32,
    leaf: u32,
    parent: u32,
    first_child: u32,
    last_child: u32,
    next: u32,
    left_edge: bool,
    right_edge: bool,
    x: f32,
    w: f32,
}

/// A glyph of a text leaf: the shaped glyph, its x from the leaf's left
/// edge, and the byte offset (in the prepared text) of its cluster.
type LeafGlyph = (ShapedGlyph, f32, u32);

/// Buffers reused across the lines of one layout (no per-line
/// allocations besides the fragments themselves).
#[derive(Default)]
pub(super) struct Scratch {
    order: Vec<usize>,
    levels: Vec<u8>,
    counts: Vec<u32>,
    nodes: Vec<Node>,
    roots: Vec<u32>,
    first: Vec<u32>,
    last: Vec<u32>,
    abs: Vec<Point>,
    built: Vec<Option<Fragment>>,
    chain: Vec<u32>,
    stack: Vec<(u32, u32)>,
    glyphs: Vec<LeafGlyph>,
    offs: Vec<u32>,
}

fn attach(nodes: &mut [Node], roots: &mut Vec<u32>, parent: u32, ni: u32) {
    match nodes.get_mut(parent as usize) {
        Some(pn) => {
            let last = pn.last_child;
            if last == NONE {
                pn.first_child = ni;
            }
            pn.last_child = ni;
            if let Some(prev) = nodes.get_mut(last as usize) {
                prev.next = ni;
            }
        }
        None => roots.push(ni),
    }
}

/// Build the visual tree from leaves in visual order: consecutive leaves
/// share box pieces; an inline box whose leaves are not contiguous after
/// reordering is split into several pieces.
fn build_tree(line: &Line, sc: &mut Scratch) {
    let Scratch {
        order,
        nodes,
        roots,
        chain,
        stack,
        ..
    } = sc;
    nodes.clear();
    roots.clear();
    stack.clear();
    let node = |lbox: u32, leaf: u32, parent: u32, w: f32| Node {
        lbox,
        leaf,
        parent,
        first_child: NONE,
        last_child: NONE,
        next: NONE,
        left_edge: false,
        right_edge: false,
        x: 0.0,
        w,
    };
    for &li in order.iter() {
        let Some(lf) = line.leaves.get(li) else {
            continue;
        };
        chain.clear();
        let mut b = lf.lbox;
        let mut guard = 0;
        while b != 0 && guard < 100_000 {
            chain.push(b);
            b = line.boxes.get(b as usize).map_or(0, |x| x.parent);
            guard += 1;
        }
        chain.reverse();
        let mut k = 0;
        while k < stack.len() && k < chain.len() && stack[k].0 == chain[k] {
            k += 1;
        }
        stack.truncate(k);
        for &cb in chain.iter().skip(k) {
            let ni = u32::try_from(nodes.len()).unwrap_or(NONE);
            let parent = stack.last().map_or(NONE, |s| s.1);
            nodes.push(node(cb, NONE, parent, 0.0));
            attach(nodes, roots, parent, ni);
            stack.push((cb, ni));
        }
        let ni = u32::try_from(nodes.len()).unwrap_or(NONE);
        let parent = stack.last().map_or(NONE, |s| s.1);
        nodes.push(node(
            NONE,
            u32::try_from(li).unwrap_or(NONE),
            parent,
            lf.width,
        ));
        attach(nodes, roots, parent, ni);
    }
}

/// Assign edges in visual order (Writing Modes 3 §2.4.5), compute widths
/// bottom-up and x positions top-down starting at `offset`. Returns the
/// total width.
fn measure_and_place(line: &Line, m: &Meas<'_>, sc: &mut Scratch, offset: f32) -> f32 {
    let p = m.p;
    let Scratch {
        nodes,
        roots,
        first,
        last,
        ..
    } = sc;
    // Pieces of each line box, in visual (creation) order.
    first.clear();
    first.resize(line.boxes.len(), NONE);
    last.clear();
    last.resize(line.boxes.len(), NONE);
    for (i, n) in nodes.iter_mut().enumerate() {
        n.left_edge = false;
        n.right_edge = false;
        if n.lbox != NONE {
            let i = u32::try_from(i).unwrap_or(NONE);
            let lb = n.lbox as usize;
            if first.get(lb) == Some(&NONE)
                && let Some(f) = first.get_mut(lb)
            {
                *f = i;
            }
            if let Some(x) = last.get_mut(lb) {
                *x = i;
            }
        }
    }
    for (lb, b) in line.boxes.iter().enumerate().skip(1) {
        let rtl = p
            .boxes
            .get(b.ibox as usize)
            .is_some_and(|x| x.style.inherited.direction == Direction::Rtl);
        let (f, la) = (first[lb], last[lb]);
        let (start_node, end_node) = if rtl { (la, f) } else { (f, la) };
        if b.start
            && let Some(n) = nodes.get_mut(start_node as usize)
        {
            if rtl {
                n.right_edge = true;
            } else {
                n.left_edge = true;
            }
        }
        if b.end
            && let Some(n) = nodes.get_mut(end_node as usize)
        {
            if rtl {
                n.left_edge = true;
            } else {
                n.right_edge = true;
            }
        }
    }
    let edge_w = |n: &Node| -> (f32, f32) {
        if n.lbox == NONE {
            return (0.0, 0.0);
        }
        let ib = line.boxes.get(n.lbox as usize).map_or(0, |b| b.ibox);
        let e = m.edge(ib);
        (
            if n.left_edge { e.left } else { 0.0 },
            if n.right_edge { e.right } else { 0.0 },
        )
    };
    // Widths: children are created after their parents.
    for i in (0..nodes.len()).rev() {
        if nodes[i].lbox != NONE {
            let (lw, rw) = edge_w(&nodes[i]);
            let mut inner = 0.0;
            let mut c = nodes[i].first_child;
            while let Some(n) = nodes.get(c as usize) {
                inner += n.w;
                c = n.next;
            }
            nodes[i].w = lw + inner + rw;
        }
    }
    let mut x = offset;
    for &r in roots.iter() {
        if let Some(n) = nodes.get_mut(r as usize) {
            n.x = x;
            x += n.w;
        }
    }
    for i in 0..nodes.len() {
        let (lw, _) = edge_w(&nodes[i]);
        let mut cx = nodes[i].x + lw;
        let mut c = nodes[i].first_child;
        while let Some(n) = nodes.get_mut(c as usize) {
            n.x = cx;
            cx += n.w;
            c = n.next;
        }
    }
    x - offset
}

/// Number of justification opportunities (word separators before the fit
/// end) in a text leaf.
fn separators(p: &PreparedIfc, lf: &Leaf, fit_end: usize) -> u32 {
    let LeafKind::Text { range, .. } = &lf.kind else {
        return 0;
    };
    let (a, b) = (range.start as usize, (range.end as usize).min(fit_end));
    (a..b).filter(|&i| p.flag(i) & F_SEP != 0).count() as u32
}

#[inline]
fn char_at(text: &str, at: usize) -> char {
    match text.as_bytes().get(at) {
        Some(&b) if b < 0x80 => b as char,
        _ => text.get(at..).and_then(|s| s.chars().next()).unwrap_or(' '),
    }
}

/// Receives the glyphs of a text leaf: the shaped glyph, its x from the
/// leaf's left edge and its cluster offset in the prepared text.
trait GlyphSink {
    fn glyph(&mut self, g: &ShapedGlyph, x: f32, off: u32);

    /// Glyphs of consecutive one-glyph clusters starting at byte `off`,
    /// placed from pen position `pen` by their advances. Returns the pen
    /// position after them.
    fn ascii_run(&mut self, glyphs: &[ShapedGlyph], mut pen: f32, off: u32) -> f32 {
        for (k, g) in glyphs.iter().enumerate() {
            self.glyph(g, pen, off.wrapping_add(k as u32));
            pen += g.advance;
        }
        pen
    }
}

impl GlyphSink for Vec<LeafGlyph> {
    #[inline]
    fn glyph(&mut self, g: &ShapedGlyph, x: f32, off: u32) {
        self.push((*g, x, off));
    }
}

/// Builds the glyph runs of a text fragment directly, and the cluster
/// offsets (for hit testing).
struct RunSink<'a> {
    runs: Vec<GlyphRunData>,
    offs: &'a mut Vec<u32>,
    size: f32,
    cap: usize,
}

impl GlyphSink for RunSink<'_> {
    #[inline]
    fn glyph(&mut self, g: &ShapedGlyph, x: f32, off: u32) {
        push_glyph(&mut self.runs, g, x, self.size, self.cap);
        self.offs.push(off);
    }

    fn ascii_run(&mut self, glyphs: &[ShapedGlyph], mut pen: f32, off: u32) -> f32 {
        let mut i = 0;
        while let Some(g0) = glyphs.get(i) {
            // A stretch of glyphs from one face (font fallback splits runs).
            let n = glyphs
                .get(i..)
                .unwrap_or(&[])
                .iter()
                .position(|g| g.font != g0.font || g.is_color != g0.is_color)
                .unwrap_or(glyphs.len() - i);
            let part = glyphs.get(i..i + n).unwrap_or(&[]);
            // First glyph through the general path (it opens a run when
            // the face changes), the rest appended in bulk.
            push_glyph(&mut self.runs, g0, pen, self.size, self.cap);
            pen += g0.advance;
            if let Some(r) = self.runs.last_mut() {
                r.glyphs.extend(part.iter().skip(1).map(|g| {
                    let pg = PositionedGlyph {
                        id: g.id,
                        x: pen,
                        y: g.y,
                    };
                    pen += g.advance;
                    pg
                }));
            }
            let start = off.wrapping_add(i as u32);
            self.offs
                .extend((0..n).map(|k| start.wrapping_add(k as u32)));
            i += n.max(1);
        }
        pen
    }
}

/// Summary of [`text_glyphs`].
struct GlyphStats {
    width: f32,
    count: usize,
    /// Some visible cluster has more or fewer than one glyph.
    multi: bool,
}

/// Glyphs of a text leaf (visual order) into `sink`, positioned from 0.
#[allow(clippy::too_many_arguments)]
fn text_glyphs<S: GlyphSink>(
    p: &PreparedIfc,
    t: &TextItem,
    seg: &Seg,
    a: usize,
    b: usize,
    justify: f32,
    fit_end: usize,
    hyphen: bool,
    out: &mut S,
) -> GlyphStats {
    let glyphs = &seg.shaped.glyphs;
    let ra = u32::try_from(a.saturating_sub(seg.start as usize)).unwrap_or(0);
    let rb = u32::try_from(b.saturating_sub(seg.start as usize)).unwrap_or(0);
    let rtl = seg.level % 2 == 1;
    let (lo, hi) = if rtl {
        (
            glyphs.partition_point(|g| g.cluster >= rb),
            glyphs.partition_point(|g| g.cluster >= ra),
        )
    } else {
        (
            glyphs.partition_point(|g| g.cluster < ra),
            glyphs.partition_point(|g| g.cluster < rb),
        )
    };
    let slice = glyphs.get(lo..hi.max(lo)).unwrap_or(&[]);
    let mut st = GlyphStats {
        width: 0.0,
        count: 0,
        multi: false,
    };
    let mut pen = 0.0f32;
    let hy = if hyphen { t.hyphen.as_ref() } else { None };
    let push_hyphen = |out: &mut S, pen: &mut f32, st: &mut GlyphStats| {
        if let Some(h) = hy {
            for g in &h.glyphs {
                out.glyph(g, *pen + g.x, u32::try_from(b).unwrap_or(0));
                st.count += 1;
            }
            *pen += h.width + t.letter_spacing;
        }
    };
    if rtl {
        push_hyphen(out, &mut pen, &mut st);
    }
    let spacing = t.letter_spacing != 0.0 || t.word_spacing != (0.0, 0.0) || justify != 0.0;
    let base = seg.start as usize;
    let text = p.text.as_bytes();
    // Fast path (most Latin text): left-to-right ASCII without spacing and
    // exactly one glyph per character, in order.
    if !spacing
        && !rtl
        && slice.len() == b.saturating_sub(a)
        && text.get(a..b).is_some_and(|s| s.is_ascii())
        && slice
            .iter()
            .enumerate()
            .all(|(k, g)| g.cluster as usize == ra as usize + k)
    {
        pen = out.ascii_run(slice, pen, u32::try_from(a).unwrap_or(0));
        st.count += slice.len();
        push_hyphen(out, &mut pen, &mut st);
        st.width = pen;
        return st;
    }
    let mut i = 0;
    while i < slice.len() {
        let g0 = &slice[i];
        let cl = g0.cluster;
        let at = base + cl as usize;
        let at32 = u32::try_from(at).unwrap_or(0);
        // Fast path: a one-glyph ASCII cluster without spacing.
        if !spacing
            && text.get(at).is_some_and(|&c| c < 0x80)
            && slice.get(i + 1).is_none_or(|n| n.cluster != cl)
        {
            out.glyph(g0, pen, at32);
            pen += g0.advance;
            st.count += 1;
            i += 1;
            continue;
        }
        let c = char_at(&p.text, at);
        let mut j = i;
        let mut adv = 0.0;
        while j < slice.len() && slice[j].cluster == cl {
            adv += slice[j].advance;
            j += 1;
        }
        if !c.is_ascii() && is_invisible(c) {
            i = j;
            continue;
        }
        if j - i != 1 {
            st.multi = true;
        }
        let mut gx = pen;
        for g in &slice[i..j] {
            out.glyph(g, gx, at32);
            gx += g.advance;
        }
        st.count += j - i;
        pen += adv;
        if spacing {
            pen += spacing_after(c, adv, t);
            if justify != 0.0 && at < fit_end && is_word_separator(c) {
                pen += justify;
            }
        }
        i = j;
    }
    if !rtl {
        push_hyphen(out, &mut pen, &mut st);
    }
    st.width = pen;
    st
}

/// Clip leaf glyphs to the window `[lo, hi)` (whole clusters only) and
/// re-base them at 0. Returns the new width.
fn clip_glyphs(glyphs: &mut Vec<LeafGlyph>, width: f32, lo: f32, hi: f32) -> f32 {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut keep = vec![false; glyphs.len()];
    let mut i = 0;
    while i < glyphs.len() {
        let off = glyphs[i].2;
        let mut j = i;
        while j < glyphs.len() && glyphs[j].2 == off {
            j += 1;
        }
        let x0 = glyphs[i].1;
        let x1 = glyphs.get(j).map_or(width, |n| n.1).max(x0);
        if x0 >= lo - 0.01 && x1 <= hi + 0.01 {
            for k in keep.iter_mut().take(j).skip(i) {
                *k = true;
            }
            min_x = min_x.min(x0);
            max_x = max_x.max(x1);
        }
        i = j;
    }
    let mut k = 0;
    glyphs.retain(|_| {
        let r = keep.get(k) == Some(&true);
        k += 1;
        r
    });
    if glyphs.is_empty() {
        return 0.0;
    }
    for g in glyphs.iter_mut() {
        g.1 -= min_x;
    }
    non_neg(max_x - min_x)
}

/// Position the line's contents and build its fragment.
pub(super) fn emit(
    l: &mut Layouter<'_>,
    m: &Meas<'_>,
    line: &mut Line,
    geo: &LineGeo<'_>,
    hoisted: &mut Vec<Hoisted>,
    sc: &mut Scratch,
) -> LineFragment {
    let p = m.p;
    let fit_end = line.fit_end;
    // UAX #9 L2.
    sc.order.clear();
    if p.levels.is_empty() {
        sc.order.extend(0..line.leaves.len());
    } else {
        sc.levels.clear();
        sc.levels.extend(line.leaves.iter().map(|lf| lf.level));
        bidi::visual_order(&sc.levels, &mut sc.order);
    }
    // Alignment area: text-indent is a margin at the line's start edge.
    let area_start = if geo.rtl_base { 0.0 } else { geo.indent };
    let area_w = geo.avail - geo.indent;
    let mut content_w = line.width - line.hang;
    let mut align = geo.align;
    if let Align::Justify { rtl } = align {
        let free = area_w - content_w;
        sc.counts.clear();
        sc.counts
            .extend(line.leaves.iter().map(|lf| separators(p, lf, fit_end)));
        let total: u32 = sc.counts.iter().sum();
        if total > 0 && free > 0.0 {
            let extra = free / total as f32;
            for (lf, c) in line.leaves.iter_mut().zip(&sc.counts) {
                if *c > 0 {
                    lf.justify = extra;
                    lf.width += extra * *c as f32;
                }
            }
            content_w += free;
        } else if total == 0 && free > 0.0 && !line.leaves.is_empty() {
            // No word separators: inter-character justification (CJK,
            // `text-justify: auto`) is not implemented; the line stays
            // start-aligned.
            compat::report(
                CompatArea::Layout,
                "text-align: justify without word separators",
                "inter-character justification is not implemented",
            );
        }
        align = if rtl { Align::Right } else { Align::Left };
    }
    let free = area_w - content_w;
    let mut offset = area_start
        + if free < 0.0 {
            // Overflowing content is start-aligned (CSS Text 3 §6.1).
            if geo.rtl_base { free } else { 0.0 }
        } else {
            match align {
                Align::Left | Align::Justify { .. } => 0.0,
                Align::Right => free,
                Align::Center => free / 2.0,
            }
        };
    if geo.rtl_base {
        // Hanging white space is at the visual left in right-to-left lines.
        offset -= line.hang;
    }
    build_tree(line, sc);
    let total = measure_and_place(line, m, sc, offset);
    // text-overflow: ellipsis (CSS Overflow 3 §5.1).
    if let Some(ell) = geo.ellipsis
        && (offset < -0.01 || offset + total > geo.avail + 0.01)
    {
        apply_ellipsis(p, line, sc, ell, geo);
        build_tree(line, sc);
        // The truncated line is start-aligned: from the left edge (after the
        // indent), or ending at the right edge for right-to-left lines.
        let w = measure_and_place(line, m, sc, area_start);
        if geo.rtl_base {
            measure_and_place(line, m, sc, area_w - w);
        }
    }
    let baseline = -geo.vt;
    let line_h = non_neg(geo.vb - geo.vt);
    // Absolute (line-relative) border-box origin of each node.
    sc.abs.clear();
    for n in &sc.nodes {
        let pt = if n.lbox != NONE {
            let lb = line.boxes.get(n.lbox as usize);
            let ib = lb.map_or(0, |b| b.ibox);
            let e = m.edge(ib);
            let b = p.boxes.get(ib as usize);
            let a = b.map_or(0.0, |b| b.metrics.ascent);
            let shift = lb.map_or(0.0, |b| b.shift);
            Point::new(
                n.x + if n.left_edge { e.m.left } else { 0.0 },
                baseline + shift - a - e.pd.top - e.bd.top,
            )
        } else {
            let lf = line.leaves.get(n.leaf as usize);
            match lf.map(|x| &x.kind) {
                Some(LeafKind::Atomic { out }) => {
                    let h = out.frag.border_box.height() + out.margin.top + out.margin.bottom;
                    let bl = out.last_baseline.map_or(h, |b| b + out.margin.top);
                    let shift = lf.map_or(0.0, |x| x.shift);
                    Point::new(
                        n.x + out.margin.left,
                        baseline + shift - bl + out.margin.top,
                    )
                }
                Some(LeafKind::Ellipsis) => {
                    let a = geo.ellipsis.map_or(0.0, |e| e.metrics.ascent);
                    Point::new(n.x, baseline - a)
                }
                Some(k) => {
                    let lb = lf.map_or(0, |x| x.lbox);
                    let shift = line.boxes.get(lb as usize).map_or(0.0, |b| b.shift);
                    let a = match k {
                        LeafKind::Text { item, .. } | LeafKind::Tab { item, .. } => {
                            match p.items.get(*item as usize) {
                                Some(Item::Text(t)) => t.metrics.ascent,
                                _ => 0.0,
                            }
                        }
                        _ => 0.0,
                    };
                    Point::new(n.x, baseline + shift - a)
                }
                None => Point::new(n.x, baseline),
            }
        };
        sc.abs.push(pt);
    }
    // The `::first-line` box around the contents, when it paints.
    let wrap = p
        .boxes
        .first()
        .filter(|root| {
            root.pseudo == Some(PseudoElement::FirstLine) && first_line_paints(&root.style)
        })
        .map(|root| {
            let shift = line.boxes.first().map_or(0.0, |b| b.shift);
            (root, first_line_rect(root, sc, baseline, shift))
        });
    let root_abs = wrap.map_or(Point::ZERO, |(_, r)| r.origin);
    // Fragments bottom-up (children are created after their parents).
    sc.built.clear();
    sc.built.resize(sc.nodes.len(), None);
    for i in (0..sc.nodes.len()).rev() {
        let n = sc.nodes[i];
        let parent_abs = match n.parent {
            NONE => root_abs,
            pi => sc.abs.get(pi as usize).copied().unwrap_or(Point::ZERO),
        };
        let me = sc.abs[i];
        let rel = Point::new(me.x - parent_abs.x, me.y - parent_abs.y);
        let frag = if n.lbox != NONE {
            let mut count = 0;
            let mut c = n.first_child;
            while let Some(cn) = sc.nodes.get(c as usize) {
                count += 1;
                c = cn.next;
            }
            let mut children = Vec::with_capacity(count);
            let mut c = n.first_child;
            while let Some(cn) = sc.nodes.get(c as usize) {
                if let Some(f) = sc.built.get_mut(c as usize).and_then(Option::take) {
                    children.push(f);
                }
                c = cn.next;
            }
            box_fragment(m, line, &n, rel, children, geo)
        } else {
            leaf_fragment(
                l,
                p,
                line,
                &n,
                rel,
                me,
                geo,
                hoisted,
                (&mut sc.glyphs, &mut sc.offs),
                line_h,
            )
        };
        if let Some(slot) = sc.built.get_mut(i) {
            *slot = frag;
        }
    }
    let mut children: Vec<Fragment> = Vec::with_capacity(sc.roots.len());
    children.extend(
        sc.roots
            .iter()
            .filter_map(|&r| sc.built.get_mut(r as usize).and_then(Option::take)),
    );
    if let Some((root, r)) = wrap {
        children = vec![first_line_box(root, r, children)];
    }
    LineFragment {
        rect: Rect::new(geo.line_x, geo.line_y, geo.avail, line_h),
        baseline,
        children,
    }
}

/// Does a `::first-line` style paint anything of its own (a background or
/// text decorations)?
fn first_line_paints(style: &ComputedStyle) -> bool {
    style.background_color().a > 0.0
        || style.background.layers.iter().any(|l| l.image.is_some())
        || !style.text_reset.text_decoration_line.is_none()
}

/// The rectangle (line relative) of the `::first-line` box around the
/// line's contents: from the left edge of the first piece to the right
/// edge of the last, with the content area of the first-line font around
/// the line's baseline.
fn first_line_rect(root: &super::IBox, sc: &Scratch, baseline: f32, shift: f32) -> Rect {
    let (mut x0, mut x1) = (f32::INFINITY, f32::NEG_INFINITY);
    for &r in &sc.roots {
        if let Some(n) = sc.nodes.get(r as usize) {
            x0 = x0.min(n.x);
            x1 = x1.max(n.x + n.w);
        }
    }
    if !x0.is_finite() || !x1.is_finite() {
        (x0, x1) = (0.0, 0.0);
    }
    let m = &root.metrics;
    Rect::new(
        x0,
        baseline + shift - m.ascent,
        non_neg(x1 - x0),
        m.ascent + m.descent,
    )
}

/// The `::first-line` box fragment (CSS Pseudo 4 §2.1: it acts like an
/// inline box around the first line's content, so its background and text
/// decorations paint) with `children` already relative to `rect`.
/// Anonymous (no node), so queries for the block's own boxes and hit
/// testing are unaffected.
fn first_line_box(root: &super::IBox, rect: Rect, children: Vec<Fragment>) -> Fragment {
    let ov = overflow_of(
        rect.width(),
        rect.height(),
        &SideOffsets::ZERO,
        &children,
        false,
    );
    Fragment::Box(Arc::new(BoxFragment {
        node: None,
        pseudo: Some(PseudoElement::FirstLine),
        style: root.style.clone(),
        kind: BoxFragmentKind::Inline {
            edges: InlineEdges {
                start: true,
                end: true,
            },
        },
        border_box: rect,
        border: SideOffsets::ZERO,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children,
        scrollable_overflow: ov,
        baseline: Some(root.metrics.ascent),
        scroll_id: None,
    }))
}

fn box_fragment(
    m: &Meas<'_>,
    line: &Line,
    n: &Node,
    rel: Point,
    children: Vec<Fragment>,
    geo: &LineGeo<'_>,
) -> Option<Fragment> {
    let lb = line.boxes.get(n.lbox as usize)?;
    let b = m.p.boxes.get(lb.ibox as usize)?;
    let e = m.edge(lb.ibox);
    let mut border = e.bd;
    let mut padding = e.pd;
    let mut margin = e.m;
    if !n.left_edge {
        border.left = 0.0;
        padding.left = 0.0;
        margin.left = 0.0;
    }
    if !n.right_edge {
        border.right = 0.0;
        padding.right = 0.0;
        margin.right = 0.0;
    }
    let w = non_neg(n.w - margin.left - margin.right);
    let h = b.metrics.ascent + b.metrics.descent + e.pd.top + e.pd.bottom + e.bd.top + e.bd.bottom;
    let rtl = b.style.inherited.direction == Direction::Rtl;
    let edges = if rtl {
        InlineEdges {
            start: n.right_edge,
            end: n.left_edge,
        }
    } else {
        InlineEdges {
            start: n.left_edge,
            end: n.right_edge,
        }
    };
    let roff = relative_offset(
        &b.style,
        Cb {
            width: geo.cb_w,
            height: None,
        },
    );
    let rect = Rect::new(rel.x + roff.x, rel.y + roff.y, w, h);
    let ov = overflow_of(w, h, &border, &children, false);
    Some(Fragment::Box(Arc::new(BoxFragment {
        node: b.node,
        pseudo: b.pseudo,
        style: b.style.clone(),
        kind: BoxFragmentKind::Inline { edges },
        border_box: rect,
        border,
        padding,
        margin,
        children,
        scrollable_overflow: ov,
        baseline: Some(b.metrics.ascent + e.pd.top + e.bd.top),
        scroll_id: None,
    })))
}

#[allow(clippy::too_many_arguments)]
fn leaf_fragment(
    l: &mut Layouter<'_>,
    p: &PreparedIfc,
    line: &Line,
    n: &Node,
    rel: Point,
    me: Point,
    geo: &LineGeo<'_>,
    hoisted: &mut Vec<Hoisted>,
    (glyphs, offs): (&mut Vec<LeafGlyph>, &mut Vec<u32>),
    line_h: f32,
) -> Option<Fragment> {
    let lf = line.leaves.get(n.leaf as usize)?;
    match &lf.kind {
        LeafKind::Text {
            item,
            seg,
            range,
            hyphen,
        } => {
            let Some(Item::Text(t)) = p.items.get(*item as usize) else {
                return None;
            };
            let sg = p.segs.get(*seg as usize)?;
            let (mut a, mut b) = (range.start as usize, range.end as usize);
            offs.clear();
            let (runs, st) = match lf.clip {
                None => {
                    let mut sink = RunSink {
                        runs: Vec::with_capacity(1),
                        offs,
                        size: t.size,
                        cap: b.saturating_sub(a) + 1,
                    };
                    let st =
                        text_glyphs(p, t, sg, a, b, lf.justify, line.fit_end, *hyphen, &mut sink);
                    (sink.runs, st)
                }
                Some((lo, hi)) => {
                    // Truncated by text-overflow: the text is what is left.
                    glyphs.clear();
                    let mut st =
                        text_glyphs(p, t, sg, a, b, lf.justify, line.fit_end, *hyphen, glyphs);
                    st.width = clip_glyphs(glyphs, st.width, lo, hi);
                    st.multi = true;
                    let kept = glyphs.iter().map(|x| x.2 as usize).filter(|&o| o < b);
                    match (kept.clone().min(), kept.max()) {
                        (Some(lo), Some(hi)) => {
                            let cl = char_at(&p.text, hi);
                            a = lo;
                            b = (hi + cl.len_utf8()).min(b);
                        }
                        _ => b = a,
                    }
                    let mut sink = RunSink {
                        runs: Vec::with_capacity(1),
                        offs,
                        size: t.size,
                        cap: glyphs.len(),
                    };
                    for (g, x, off) in glyphs.iter() {
                        sink.glyph(g, *x, *off);
                    }
                    (sink.runs, st)
                }
            };
            Some(text_fragment(
                l,
                p,
                t,
                sg,
                a..b,
                runs,
                offs,
                &st,
                rel,
                *hyphen || lf.clip.is_some(),
            ))
        }
        LeafKind::Tab { item, pos } => {
            let Some(Item::Text(t)) = p.items.get(*item as usize) else {
                return None;
            };
            let a = *pos as usize;
            let so = p.source_offset(t, *pos);
            Some(Fragment::Text(Arc::new(TextFragment {
                node: t.node,
                style: t.style.clone(),
                rect: Rect::new(
                    rel.x,
                    rel.y,
                    non_neg(lf.width),
                    t.metrics.ascent + t.metrics.descent,
                ),
                baseline: t.metrics.ascent,
                runs: Vec::new(),
                metrics: t.metrics,
                source_range: (!t.generated).then_some(so..so + 1),
                text: Arc::from(p.text.get(a..a + 1).unwrap_or("\t")),
            })))
        }
        LeafKind::Atomic { out } => {
            for h in &out.hoisted {
                hoisted.push(Hoisted {
                    id: h.id,
                    static_pos: Point::new(
                        geo.content_x + geo.line_x + me.x + out.rel.x + h.static_pos.x,
                        geo.base_y + geo.line_y + me.y + out.rel.y + h.static_pos.y,
                    ),
                    fixed: h.fixed,
                });
            }
            Some(Fragment::Box(positioned(
                &out.frag,
                Point::new(rel.x + out.rel.x, rel.y + out.rel.y),
            )))
        }
        LeafKind::Abspos {
            id,
            fixed,
            block,
            after_content,
        } => {
            let (x, y) = if *block {
                // A block-level box would split the inline boxes around it
                // and start below the line holding the content before it
                // (approximated by the whole line), or at its top when
                // nothing precedes it on the line (CSS 2.1 §9.2.1.1,
                // §10.3.7, §10.6.4).
                let y = if *after_content {
                    geo.line_y + line_h
                } else {
                    geo.line_y
                };
                (geo.block_start_x, geo.base_y + y)
            } else {
                (geo.content_x + geo.line_x + n.x, geo.base_y + geo.line_y)
            };
            hoisted.push(Hoisted {
                id: *id,
                static_pos: Point::new(x, y),
                fixed: *fixed,
            });
            None
        }
        LeafKind::Empty => None,
        LeafKind::Ellipsis => {
            let ell = geo.ellipsis?;
            let node = p.boxes.first().and_then(|b| b.node).or_else(|| {
                p.items.iter().find_map(|it| match it {
                    Item::Text(t) => Some(t.node),
                    _ => None,
                })
            })?;
            let mut runs: Vec<GlyphRunData> = Vec::new();
            for g in &ell.shaped.glyphs {
                push_glyph(&mut runs, g, g.x, ell.size, 1);
            }
            Some(Fragment::Text(Arc::new(TextFragment {
                node,
                style: ell.style.clone(),
                rect: Rect::new(
                    rel.x,
                    rel.y,
                    ell.width,
                    ell.metrics.ascent + ell.metrics.descent,
                ),
                baseline: ell.metrics.ascent,
                runs,
                metrics: ell.metrics,
                source_range: None,
                text: Arc::from("\u{2026}"),
            })))
        }
    }
}

#[inline]
fn push_glyph(runs: &mut Vec<GlyphRunData>, g: &ShapedGlyph, x: f32, size: f32, cap: usize) {
    let pg = PositionedGlyph {
        id: g.id,
        x,
        y: g.y,
    };
    match runs.last_mut() {
        Some(r) if r.font == g.font && r.is_color == g.is_color => r.glyphs.push(pg),
        _ => {
            let mut glyphs = Vec::with_capacity(cap.max(1));
            glyphs.push(pg);
            runs.push(GlyphRunData {
                font: g.font,
                size,
                glyphs,
                is_color: g.is_color,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn text_fragment(
    l: &mut Layouter<'_>,
    p: &PreparedIfc,
    t: &TextItem,
    sg: &Seg,
    range: std::ops::Range<usize>,
    runs: Vec<GlyphRunData>,
    offs: &[u32],
    st: &GlyphStats,
    rel: Point,
    altered: bool,
) -> Fragment {
    let (a, b) = (range.start, range.end);
    let width = st.width;
    let raw = p.text.get(a..b).unwrap_or("");
    let text: Arc<str> = Arc::from(raw);
    let source_range = if t.generated {
        None
    } else {
        let sa = p.source_offset(t, u32::try_from(a).unwrap_or(0));
        let sb = match raw.chars().next_back() {
            Some(c) => {
                let last = b - c.len_utf8();
                let so = p.source_offset(t, u32::try_from(last).unwrap_or(0));
                let sl = t
                    .src
                    .get(so..)
                    .and_then(|s| s.chars().next())
                    .map_or(0, char::len_utf8);
                (so + sl).min(t.src.len())
            }
            None => sa,
        };
        Some(sa..sb.max(sa))
    };
    let rtl = sg.level % 2 == 1;
    // Trivial glyph-to-source mapping (see `hit_text_offset`): one glyph
    // per visible character (one-glyph clusters, as many glyphs as visible
    // characters), logical order, identity source map. Otherwise the
    // clusters are recorded for hit testing.
    let trivial = !altered
        && !rtl
        && !st.multi
        && t.exact
        && source_range
            .as_ref()
            .is_some_and(|r| r.end - r.start == raw.len())
        && st.count
            == if raw.is_ascii() {
                raw.len()
            } else {
                raw.chars()
                    .filter(|&c| c.is_ascii() || !is_invisible(c))
                    .count()
            };
    let frag = Arc::new(TextFragment {
        node: t.node,
        style: t.style.clone(),
        rect: Rect::new(
            rel.x,
            rel.y,
            non_neg(width),
            t.metrics.ascent + t.metrics.descent,
        ),
        baseline: t.metrics.ascent,
        runs,
        metrics: t.metrics,
        source_range: source_range.clone(),
        text,
    });
    if !trivial && let Some(r) = &source_range {
        let offsets: Box<[u32]> = offs
            .iter()
            .map(|off| u32::try_from(p.source_offset(t, *off)).unwrap_or(0))
            .collect();
        l.text
            .record_hit_info(&frag, offsets, u32::try_from(r.end).unwrap_or(0), rtl);
    }
    Fragment::Text(frag)
}

/// Truncate the visual line at the end edge to fit the ellipsis and append
/// it (CSS Overflow 3 §5.1): characters and atomic inlines that would
/// overlap it are hidden.
fn apply_ellipsis(
    p: &PreparedIfc,
    line: &mut Line,
    sc: &mut Scratch,
    ell: &EllipsisInfo,
    geo: &LineGeo<'_>,
) {
    // Leaf extents from the placed tree.
    let mut ext: Vec<(f32, f32)> = vec![(0.0, 0.0); line.leaves.len()];
    for n in sc.nodes.iter() {
        if n.lbox == NONE
            && let Some(e) = ext.get_mut(n.leaf as usize)
        {
            *e = (n.x, n.x + n.w);
        }
    }
    let (lo, hi) = if geo.rtl_base {
        (ell.width, geo.avail)
    } else {
        (0.0, geo.avail - ell.width)
    };
    let mut kept: Vec<usize> = Vec::with_capacity(sc.order.len() + 1);
    for &li in sc.order.iter() {
        let (x0, x1) = ext.get(li).copied().unwrap_or((0.0, 0.0));
        let Some(lf) = line.leaves.get_mut(li) else {
            continue;
        };
        let inside = x0 >= lo - 0.01 && x1 <= hi + 0.01;
        let outside = x1 <= lo + 0.01 || x0 >= hi - 0.01;
        match &lf.kind {
            _ if inside => kept.push(li),
            LeafKind::Text {
                item,
                seg,
                range,
                hyphen,
            } if !outside => {
                let (Some(Item::Text(t)), Some(sg)) =
                    (p.items.get(*item as usize), p.segs.get(*seg as usize))
                else {
                    continue;
                };
                sc.glyphs.clear();
                let st = text_glyphs(
                    p,
                    t,
                    sg,
                    range.start as usize,
                    range.end as usize,
                    lf.justify,
                    line.fit_end,
                    *hyphen,
                    &mut sc.glyphs,
                );
                let window = (lo - x0, hi - x0);
                lf.width = clip_glyphs(&mut sc.glyphs, st.width, window.0, window.1);
                lf.clip = Some(window);
                kept.push(li);
            }
            LeafKind::Empty | LeafKind::Abspos { .. } => kept.push(li),
            _ => {}
        }
    }
    let ei = line.leaves.len();
    line.leaves.push(Leaf {
        kind: LeafKind::Ellipsis,
        lbox: 0,
        width: ell.width,
        level: 0,
        justify: 0.0,
        clip: None,
        shift: 0.0,
        aroot: 0,
    });
    if geo.rtl_base {
        kept.insert(0, ei);
    } else {
        kept.push(ei);
    }
    sc.order = kept;
}

/// Static positions of abspos boxes on a line without content (CSS 2.1
/// §9.4.2: a zero-height line box at `line_top`): `inline_x` is the line's
/// inline-start edge (an inline-level hypothetical box), `block_start_x`
/// the container's (a block-level one, see [`LineGeo::block_start_x`]).
pub(super) fn emit_empty(
    line: &Line,
    inline_x: f32,
    block_start_x: f32,
    line_top: f32,
    hoisted: &mut Vec<Hoisted>,
) {
    for lf in &line.leaves {
        if let LeafKind::Abspos {
            id, fixed, block, ..
        } = &lf.kind
        {
            let x = if *block { block_start_x } else { inline_x };
            hoisted.push(Hoisted {
                id: *id,
                static_pos: Point::new(x, line_top),
                fixed: *fixed,
            });
        }
    }
}
