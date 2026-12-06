//! Intrinsic inline sizes of an inline formatting context (CSS Sizing 3
//! §5.1, CSS Text 3 §5 and §7.1):
//!
//! - min-content: the widest piece between soft wrap opportunities (every
//!   opportunity taken). `overflow-wrap: anywhere` (and `word-break:
//!   break-word`) adds an opportunity between clusters for this purpose;
//!   `overflow-wrap: break-word` does not (CSS Text 3 §5.5).
//! - max-content: the widest line between forced breaks.
//! - `text-indent` adds to the first line (percentages resolve to 0 here);
//!   hanging and trimmed white space does not count; atomic inlines
//!   contribute their own min/max-content contributions; floats sit beside
//!   each other at max-content.

use super::line::{
    Cursor, LayoutBufs, Meas, hyphen_width, indents_first_line, skip_leading, trim_end,
};
use super::{F_NOWRAP, F_OW_ANY, Item, PreparedIfc, prepared};
use crate::box_tree::BoxId;
use crate::flow::{IntrinsicSizes, Layouter};
use crate::style::{clamp_len, non_neg};

/// Min-/max-content widths of the inline content of `id`.
pub(crate) fn intrinsic(l: &mut Layouter<'_>, id: BoxId) -> IntrinsicSizes {
    let p = prepared(l, id);
    let mut amin = Vec::new();
    let mut amax = Vec::new();
    if p.items.iter().any(|it| matches!(it, Item::Atomic { .. })) {
        amin.resize(p.items.len(), 0.0f32);
        amax.resize(p.items.len(), 0.0f32);
    }
    let mut float_min = 0.0f32;
    let mut float_max = 0.0f32;
    for (ii, it) in p.items.iter().enumerate() {
        match it {
            Item::Atomic { id: a, .. } => {
                let c = l.contribution(*a);
                if let (Some(lo), Some(hi)) = (amin.get_mut(ii), amax.get_mut(ii)) {
                    *lo = c.min;
                    *hi = c.max;
                }
            }
            Item::Float { id: f, .. } => {
                let c = l.contribution(*f);
                float_min = float_min.max(c.min);
                float_max += c.max;
            }
            _ => {}
        }
    }
    let indent = match &l.b(id).style.inherited.text_indent {
        _ if !indents_first_line(l, id) => 0.0,
        ferrite_css::values::LengthPercentage::Px(v) => clamp_len(*v),
        ferrite_css::values::LengthPercentage::Calc(c) => clamp_len(c.eval(0.0)),
        ferrite_css::values::LengthPercentage::Percent(_) => 0.0,
    };
    let mut bufs = l.inline_bufs.take().unwrap_or_default();
    let (mut min, mut max) = measure(&p, &amin, &amax, indent, &mut bufs);
    if let Some(p1) = &p.first_line {
        let (a, b) = measure(p1, &amin, &amax, indent, &mut bufs);
        min = min.max(a);
        max = max.max(b);
    }
    l.inline_bufs = Some(bufs);
    IntrinsicSizes {
        min: non_neg(min.max(float_min)),
        max: non_neg(max.max(min) + float_max),
    }
}

fn measure(
    p: &PreparedIfc,
    amin: &[f32],
    amax: &[f32],
    indent: f32,
    bufs: &mut LayoutBufs,
) -> (f32, f32) {
    let wmin = |i: usize| amin.get(i).copied().unwrap_or(0.0);
    let wmax = |i: usize| amax.get(i).copied().unwrap_or(0.0);
    let mmin = Meas::with_bufs(p, 0.0, &wmin, &mut bufs.meas0);
    let mmax = Meas::with_bufs(p, 0.0, &wmax, &mut bufs.meas1);
    let n = p.text.len();
    let mut min = 0.0f32;
    let mut max = 0.0f32;
    let mut seg_start = 0usize;
    let mut line_start = 0usize;
    let mut first_seg = true;
    let mut first_line = true;
    for b in &p.breaks {
        let pos = (b.pos as usize).min(n);
        let s2 = skip_leading(p, seg_start, pos);
        let fe = trim_end(p, s2, pos, true).max(s2);
        let ind = if first_seg { indent } else { 0.0 };
        let any = (s2..fe).any(|i| p.flag(i) & (F_OW_ANY | F_NOWRAP) == F_OW_ANY);
        if any {
            // Every cluster boundary is an opportunity.
            let mut a = s2;
            let mut first = true;
            let sub = p.text.get(s2..fe).unwrap_or("");
            for (i, c) in sub.char_indices().skip(1) {
                let at = s2 + i;
                let own = p.cum_at(at + c.len_utf8()) - p.cum_at(at);
                if own == 0.0 {
                    continue;
                }
                let w = mmin.plain(a, at) + if first { ind } else { 0.0 };
                min = min.max(w);
                first = false;
                a = at;
            }
            let w = mmin.plain(a, fe) + if first { ind } else { 0.0 };
            min = min.max(w);
        } else {
            let mut w =
                mmin.fit_width(&mut Cursor::new(&mmin, s2, ind), seg_start, s2, fe, pos) + ind;
            if b.hyphen() {
                w += hyphen_width(p, pos);
            }
            min = min.max(w);
        }
        first_seg = false;
        seg_start = pos;
        if b.mandatory() || pos >= n {
            let s2 = skip_leading(p, line_start, pos);
            let fe = trim_end(p, s2, pos, true).max(s2);
            let ind = if first_line { indent } else { 0.0 };
            let w = mmax.fit_width(&mut Cursor::new(&mmax, s2, ind), line_start, s2, fe, pos) + ind;
            max = max.max(w);
            line_start = pos;
            first_line = false;
        }
    }
    // Content without any text (only inline boxes with edges).
    if n == 0 {
        max = max.max(mmax.total_extras());
        min = min.max(mmin.total_extras());
    }
    mmin.recycle(&mut bufs.meas0);
    mmax.recycle(&mut bufs.meas1);
    (min, max)
}
