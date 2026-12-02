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
use ferrite_gfx::{Point, Rect, ShapedGlyph};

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
    let Some(strut) = p.boxes.first() else {
        return (0.0, 0.0);
    };
    let half = (strut.line_height - (strut.metrics.ascent + strut.metrics.descent)) / 2.0;
    let mut roots = vec![Root {
        min: -(strut.metrics.ascent + half),
        max: strut.metrics.descent + half,
        top: true,
    }];
    let extend = |roots: &mut Vec<Root>, r: u32, lo: f32, hi: f32| {
        if let Some(x) = roots.get_mut(r as usize) {
            x.min = x.min.min(lo);
            x.max = x.max.max(hi);
        }
    };
    for lb in 1..line.boxes.len() {
        let (ibox, parent) = (line.boxes[lb].ibox, line.boxes[lb].parent as usize);
        let Some(b) = p.boxes.get(ibox as usize) else {
            continue;
        };
        let pbox = line
            .boxes
            .get(parent)
            .and_then(|x| p.boxes.get(x.ibox as usize))
            .unwrap_or(strut);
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
            .unwrap_or(strut);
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
    let base: Vec<f32> = roots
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
}

const NONE: u32 = u32::MAX;

/// A node of the visual fragment tree of a line: a piece of an inline box
/// or a leaf.
struct Node {
    lbox: u32,
    leaf: u32,
    parent: u32,
    children: Vec<u32>,
    left_edge: bool,
    right_edge: bool,
    x: f32,
    w: f32,
}

/// Build the visual tree from leaves in visual order: consecutive leaves
/// share box pieces; an inline box whose leaves are not contiguous after
/// reordering is split into several pieces.
fn build_tree(line: &Line, order: &[usize], nodes: &mut Vec<Node>, roots: &mut Vec<u32>) {
    nodes.clear();
    roots.clear();
    let mut stack: Vec<(u32, u32)> = Vec::new();
    let mut chain: Vec<u32> = Vec::new();
    for &li in order {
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
            nodes.push(Node {
                lbox: cb,
                leaf: NONE,
                parent,
                children: Vec::new(),
                left_edge: false,
                right_edge: false,
                x: 0.0,
                w: 0.0,
            });
            match nodes.get_mut(parent as usize) {
                Some(pn) => pn.children.push(ni),
                None => roots.push(ni),
            }
            stack.push((cb, ni));
        }
        let ni = u32::try_from(nodes.len()).unwrap_or(NONE);
        let parent = stack.last().map_or(NONE, |s| s.1);
        nodes.push(Node {
            lbox: NONE,
            leaf: u32::try_from(li).unwrap_or(NONE),
            parent,
            children: Vec::new(),
            left_edge: false,
            right_edge: false,
            x: 0.0,
            w: lf.width,
        });
        match nodes.get_mut(parent as usize) {
            Some(pn) => pn.children.push(ni),
            None => roots.push(ni),
        }
    }
}

/// Assign edges in visual order (Writing Modes 3 §2.4.5), compute widths
/// bottom-up and x positions top-down starting at `offset`. Returns the
/// total width.
fn measure_and_place(
    line: &Line,
    m: &Meas<'_>,
    nodes: &mut [Node],
    roots: &[u32],
    offset: f32,
) -> f32 {
    let p = m.p;
    // Pieces of each line box, in visual (creation) order.
    let mut first: Vec<u32> = vec![NONE; line.boxes.len()];
    let mut last: Vec<u32> = vec![NONE; line.boxes.len()];
    for (i, n) in nodes.iter().enumerate() {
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
            let inner: f32 = nodes[i]
                .children
                .iter()
                .map(|&c| nodes.get(c as usize).map_or(0.0, |n| n.w))
                .sum();
            nodes[i].w = lw + inner + rw;
        }
    }
    let mut x = offset;
    for &r in roots {
        if let Some(n) = nodes.get_mut(r as usize) {
            n.x = x;
            x += n.w;
        }
    }
    for i in 0..nodes.len() {
        let (lw, _) = edge_w(&nodes[i]);
        let mut cx = nodes[i].x + lw;
        let children = std::mem::take(&mut nodes[i].children);
        for &c in &children {
            if let Some(n) = nodes.get_mut(c as usize) {
                n.x = cx;
                cx += n.w;
            }
        }
        nodes[i].children = children;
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

/// Glyphs of a text leaf (visual order), positioned from 0, with the source
/// cluster offset (in the prepared text) of each glyph. Returns the width.
struct LeafGlyphs {
    glyphs: Vec<(ShapedGlyph, f32, u32)>,
    width: f32,
}

#[allow(clippy::too_many_arguments)]
fn text_glyphs(
    p: &PreparedIfc,
    t: &TextItem,
    seg: &Seg,
    a: usize,
    b: usize,
    justify: f32,
    fit_end: usize,
    hyphen: bool,
) -> LeafGlyphs {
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
    let mut out: Vec<(ShapedGlyph, f32, u32)> = Vec::with_capacity(slice.len() + 1);
    let mut pen = 0.0f32;
    let hy = if hyphen { t.hyphen.as_ref() } else { None };
    let push_hyphen = |out: &mut Vec<(ShapedGlyph, f32, u32)>, pen: &mut f32| {
        if let Some(h) = hy {
            for g in &h.glyphs {
                out.push((*g, *pen + g.x, u32::try_from(b).unwrap_or(0)));
            }
            *pen += h.width + t.letter_spacing;
        }
    };
    if rtl {
        push_hyphen(&mut out, &mut pen);
    }
    let mut i = 0;
    while i < slice.len() {
        let cl = slice[i].cluster;
        let mut j = i;
        let mut adv = 0.0;
        while j < slice.len() && slice[j].cluster == cl {
            adv += slice[j].advance;
            j += 1;
        }
        let at = seg.start as usize + cl as usize;
        let c = p
            .text
            .get(at..)
            .and_then(|s| s.chars().next())
            .unwrap_or(' ');
        if is_invisible(c) {
            i = j;
            continue;
        }
        let mut gx = pen;
        for g in &slice[i..j] {
            out.push((*g, gx, u32::try_from(at).unwrap_or(0)));
            gx += g.advance;
        }
        pen += adv + spacing_after(c, adv, t);
        if justify != 0.0 && at < fit_end && is_word_separator(c) {
            pen += justify;
        }
        i = j;
    }
    if !rtl {
        push_hyphen(&mut out, &mut pen);
    }
    LeafGlyphs {
        glyphs: out,
        width: pen,
    }
}

/// Clip leaf glyphs to the window `[lo, hi)` (whole clusters only) and
/// re-base them at 0. Returns the new width.
fn clip_glyphs(g: &mut LeafGlyphs, lo: f32, hi: f32) {
    // Cluster extents in visual order.
    let mut keep = vec![false; g.glyphs.len()];
    let mut i = 0;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    while i < g.glyphs.len() {
        let off = g.glyphs[i].2;
        let mut j = i;
        while j < g.glyphs.len() && g.glyphs[j].2 == off {
            j += 1;
        }
        let x0 = g.glyphs[i].1;
        let x1 = g
            .glyphs
            .get(j)
            .map_or(g.width, |n| n.1)
            .max(x0 + g.glyphs[j - 1].0.advance.max(0.0));
        if x0 >= lo - 0.01 && x1 <= hi + 0.01 {
            for k in keep.iter_mut().take(j).skip(i) {
                *k = true;
            }
            min_x = min_x.min(x0);
            max_x = max_x.max(x1);
        }
        i = j;
    }
    let mut out = Vec::with_capacity(g.glyphs.len());
    for (k, gl) in g.glyphs.drain(..).enumerate() {
        if keep.get(k) == Some(&true) {
            out.push(gl);
        }
    }
    if out.is_empty() {
        g.width = 0.0;
    } else {
        for gl in &mut out {
            gl.1 -= min_x;
        }
        g.width = non_neg(max_x - min_x);
    }
    g.glyphs = out;
}

/// Position the line's contents and build its fragment.
pub(super) fn emit(
    l: &mut Layouter<'_>,
    m: &Meas<'_>,
    line: &mut Line,
    geo: &LineGeo<'_>,
    hoisted: &mut Vec<Hoisted>,
) -> LineFragment {
    let p = m.p;
    let fit_end = line.fit_end;
    // UAX #9 L2.
    let mut order: Vec<usize> = Vec::with_capacity(line.leaves.len());
    if p.levels.is_empty() {
        order.extend(0..line.leaves.len());
    } else {
        let levels: Vec<u8> = line.leaves.iter().map(|lf| lf.level).collect();
        bidi::visual_order(&levels, &mut order);
    }
    // Alignment area: text-indent is a margin at the line's start edge.
    let area_start = if geo.rtl_base { 0.0 } else { geo.indent };
    let area_w = geo.avail - geo.indent;
    let mut content_w = line.width - line.hang;
    let mut align = geo.align;
    if let Align::Justify { rtl } = align {
        let free = area_w - content_w;
        let counts: Vec<u32> = line
            .leaves
            .iter()
            .map(|lf| separators(p, lf, fit_end))
            .collect();
        let total: u32 = counts.iter().sum();
        if total > 0 && free > 0.0 {
            let extra = free / total as f32;
            for (lf, c) in line.leaves.iter_mut().zip(&counts) {
                if *c > 0 {
                    lf.justify = extra;
                    lf.width += extra * *c as f32;
                }
            }
            content_w += free;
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
    let mut nodes: Vec<Node> = Vec::new();
    let mut roots: Vec<u32> = Vec::new();
    build_tree(line, &order, &mut nodes, &mut roots);
    let total = measure_and_place(line, m, &mut nodes, &roots, offset);
    // text-overflow: ellipsis (CSS Overflow 3 §5.1).
    let mut glyph_cache: Vec<Option<LeafGlyphs>> = (0..line.leaves.len()).map(|_| None).collect();
    if let Some(ell) = geo.ellipsis
        && (offset < -0.01 || offset + total > geo.avail + 0.01)
    {
        apply_ellipsis(p, line, &mut nodes, &mut order, ell, geo, &mut glyph_cache);
        build_tree(line, &order, &mut nodes, &mut roots);
        // The truncated line is start-aligned: from the left edge (after the
        // indent), or ending at the right edge for right-to-left lines.
        let w = measure_and_place(line, m, &mut nodes, &roots, area_start);
        if geo.rtl_base {
            measure_and_place(line, m, &mut nodes, &roots, area_w - w);
        }
    }
    let baseline = -geo.vt;
    let line_h = non_neg(geo.vb - geo.vt);
    // Absolute (line-relative) border-box origin of each node.
    let mut abs: Vec<Point> = Vec::with_capacity(nodes.len());
    for n in &nodes {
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
        abs.push(pt);
    }
    // Fragments bottom-up (children are created after their parents).
    let mut built: Vec<Option<Fragment>> = (0..nodes.len()).map(|_| None).collect();
    let mut kids: Vec<Vec<Fragment>> = (0..nodes.len()).map(|_| Vec::new()).collect();
    for i in (0..nodes.len()).rev() {
        let parent_abs = match nodes[i].parent {
            NONE => Point::ZERO,
            pi => abs.get(pi as usize).copied().unwrap_or(Point::ZERO),
        };
        let me = abs[i];
        let rel = Point::new(me.x - parent_abs.x, me.y - parent_abs.y);
        let frag = if nodes[i].lbox != NONE {
            let mut children = std::mem::take(&mut kids[i]);
            children.reverse();
            box_fragment(m, line, &nodes[i], rel, children, geo)
        } else {
            leaf_fragment(
                l,
                p,
                line,
                &nodes[i],
                rel,
                me,
                geo,
                hoisted,
                &mut glyph_cache,
                baseline,
                line_h,
            )
        };
        if let Some(f) = frag {
            match nodes[i].parent {
                NONE => built[i] = Some(f),
                pi => {
                    if let Some(k) = kids.get_mut(pi as usize) {
                        k.push(f);
                    }
                }
            }
        }
    }
    let children: Vec<Fragment> = roots
        .iter()
        .filter_map(|&r| built.get_mut(r as usize).and_then(Option::take))
        .collect();
    LineFragment {
        rect: Rect::new(geo.line_x, geo.line_y, geo.avail, line_h),
        baseline,
        children,
    }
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
    glyph_cache: &mut [Option<LeafGlyphs>],
    _baseline: f32,
    line_h: f32,
) -> Option<Fragment> {
    let li = n.leaf as usize;
    let lf = line.leaves.get(li)?;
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
            let (a, b) = (range.start as usize, range.end as usize);
            let g = match glyph_cache.get_mut(li).and_then(Option::take) {
                Some(g) => g,
                None => text_glyphs(p, t, sg, a, b, lf.justify, line.fit_end, *hyphen),
            };
            Some(text_fragment(
                l,
                p,
                t,
                sg,
                a,
                b,
                g,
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
            pen,
        } => {
            let (x, y) = if *block {
                let y = if *pen > 0.0 {
                    geo.line_y + line_h
                } else {
                    geo.line_y
                };
                (geo.content_x, geo.base_y + y)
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
                push_glyph(&mut runs, g, g.x, ell.size);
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

fn push_glyph(runs: &mut Vec<GlyphRunData>, g: &ShapedGlyph, x: f32, size: f32) {
    let pg = PositionedGlyph {
        id: g.id,
        x,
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

#[allow(clippy::too_many_arguments)]
fn text_fragment(
    l: &mut Layouter<'_>,
    p: &PreparedIfc,
    t: &TextItem,
    sg: &Seg,
    a: usize,
    b: usize,
    g: LeafGlyphs,
    rel: Point,
    altered: bool,
) -> Fragment {
    let mut runs: Vec<GlyphRunData> = Vec::new();
    for (gl, x, _) in &g.glyphs {
        push_glyph(&mut runs, gl, *x, t.size);
    }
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
    // Trivial glyph-to-source mapping: one glyph per character, logical
    // order, identity source map. Otherwise record the clusters for hit
    // testing.
    let trivial = !altered
        && !rtl
        && t.exact
        && g.glyphs.len() == raw.chars().count()
        && g.glyphs
            .iter()
            .zip(raw.char_indices())
            .all(|((_, _, off), (i, _))| *off as usize == a + i)
        && source_range
            .as_ref()
            .is_some_and(|r| r.end - r.start == raw.len());
    let frag = Arc::new(TextFragment {
        node: t.node,
        style: t.style.clone(),
        rect: Rect::new(
            rel.x,
            rel.y,
            non_neg(g.width),
            t.metrics.ascent + t.metrics.descent,
        ),
        baseline: t.metrics.ascent,
        runs,
        metrics: t.metrics,
        source_range: source_range.clone(),
        text,
    });
    if !trivial && let Some(r) = &source_range {
        let offsets: Box<[u32]> = g
            .glyphs
            .iter()
            .map(|(_, _, off)| u32::try_from(p.source_offset(t, *off)).unwrap_or(0))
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
    nodes: &mut [Node],
    order: &mut Vec<usize>,
    ell: &EllipsisInfo,
    geo: &LineGeo<'_>,
    glyph_cache: &mut [Option<LeafGlyphs>],
) {
    // Leaf extents from the placed tree.
    let mut ext: Vec<(f32, f32)> = vec![(0.0, 0.0); line.leaves.len()];
    for n in nodes.iter() {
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
    let mut kept: Vec<usize> = Vec::with_capacity(order.len());
    for &li in order.iter() {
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
                let mut g = text_glyphs(
                    p,
                    t,
                    sg,
                    range.start as usize,
                    range.end as usize,
                    lf.justify,
                    line.fit_end,
                    *hyphen,
                );
                clip_glyphs(&mut g, lo - x0, hi - x0);
                lf.width = g.width;
                lf.clip = Some((lo - x0, hi - x0));
                if let Some(slot) = glyph_cache.get_mut(li) {
                    *slot = Some(g);
                }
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
    *order = kept;
}

/// Static positions of abspos boxes on a line without content (CSS 2.1
/// §9.4.2: a zero-height line box).
pub(super) fn emit_empty(
    line: &Line,
    line_x: f32,
    line_top: f32,
    content_x: f32,
    hoisted: &mut Vec<Hoisted>,
    rtl: bool,
    width: f32,
) {
    for lf in &line.leaves {
        if let LeafKind::Abspos {
            id, fixed, block, ..
        } = &lf.kind
        {
            let x = if *block {
                content_x
            } else if rtl {
                content_x + width
            } else {
                content_x + line_x
            };
            hoisted.push(Hoisted {
                id: *id,
                static_pos: Point::new(x, line_top),
                fixed: *fixed,
            });
        }
    }
}
