//! Grid items with a preferred aspect ratio (CSS Sizing 4 §5, CSS Box
//! Sizing 4 `aspect-ratio`): a definite size in one axis (a length, a
//! percentage of a definite grid area, or stretch alignment) transfers
//! through the ratio to the other axis, both for the item's layout and for
//! its column contribution (Grid 2 §12.1 step 1: rows with a fixed max
//! track sizing function count as definite there).
//!
//! The ratio applies to the content box for replaced elements (natural
//! ratio) and to the box `box-sizing` names otherwise.

use ferrite_css::values::{BoxSizing, MaxSize, Size};

use super::sizing::{MaxFn, Track};
use super::{Item, SelfAlign};
use crate::box_tree::BoxKind;
use crate::flow::Layouter;
use crate::style::{
    border, clamp_min_max, lp_opt, margins, non_neg, padding, pb_h, pb_v, to_content,
};

/// The item's preferred aspect ratio (width / height), if any.
pub(super) fn item_ratio(l: &Layouter<'_>, it: &Item) -> Option<f32> {
    let st = &it.style;
    let from_prop = st
        .box_
        .aspect_ratio
        .and_then(|(w, h)| (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some(w / h));
    let natural = match &l.b(it.id).kind {
        BoxKind::Replaced(r) => r.natural_ratio.filter(|v| v.is_finite() && *v > 0.0),
        _ => None,
    };
    match (from_prop, natural) {
        (Some(p), Some(n)) => Some(if st.box_.aspect_ratio_auto { n } else { p }),
        (p, n) => p.or(n),
    }
}

/// Conversions between border-box sizes and the box the ratio applies to.
struct Boxes {
    pbh: f32,
    pbv: f32,
    content: bool,
}

impl Boxes {
    fn border_to_ratio(&self, v: f32, horizontal: bool) -> f32 {
        let pb = if horizontal { self.pbh } else { self.pbv };
        if self.content { non_neg(v - pb) } else { v }
    }

    fn ratio_to_border(&self, v: f32, horizontal: bool) -> f32 {
        let pb = if horizontal { self.pbh } else { self.pbv };
        if self.content { v + pb } else { v.max(pb) }
    }
}

fn boxes(it: &Item, aw: f32) -> Boxes {
    let st = &it.style;
    let bd = border(st);
    let pd = padding(st, aw);
    Boxes {
        pbh: pb_h(&pd, &bd),
        pbv: pb_v(&pd, &bd),
        content: it.replaced || st.box_.box_sizing == BoxSizing::ContentBox,
    }
}

/// Border-box min/max clamp of one axis from fixed or percentage lengths.
fn clamp_axis(it: &Item, v: f32, horizontal: bool, basis: Option<f32>, pb: f32) -> f32 {
    let st = &it.style;
    let (min, max) = if horizontal {
        (&st.box_.min_width, &st.box_.max_width)
    } else {
        (&st.box_.min_height, &st.box_.max_height)
    };
    let min = match min {
        Size::Length(lv) => lp_opt(lv, basis).map_or(0.0, |x| to_content(st, x, pb)),
        _ => 0.0,
    };
    let max = match max {
        MaxSize::Length(lv) => lp_opt(lv, basis).map(|x| to_content(st, x, pb)),
        _ => None,
    };
    clamp_min_max(non_neg(v - pb), min, max) + pb
}

/// A definite border-box height of the item in a grid area of height `ah`
/// (when known): its `height`, or the stretched area height.
fn definite_height(it: &Item, aw: f32, ah: Option<f32>, pbv: f32) -> Option<f32> {
    let st = &it.style;
    match &st.box_.height {
        Size::Length(lv) => lp_opt(lv, ah).map(|v| to_content(st, v, pbv) + pbv),
        Size::Auto if it.align == SelfAlign::Stretch => {
            let m = margins(st, aw);
            match (m[0], m[2], ah) {
                (Some(t), Some(b), Some(a)) => Some(non_neg(a - t - b)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Border-box (width, height) of an item with a preferred aspect ratio in
/// an area of width `aw` (and height `ah` when known), when the ratio
/// determines one of them; `None` to lay the item out normally.
pub(super) fn ratio_sizes(
    l: &mut Layouter<'_>,
    it: &Item,
    aw: f32,
    ah: Option<f32>,
) -> Option<(f32, f32)> {
    let ratio = item_ratio(l, it)?;
    let st = &it.style;
    let b = boxes(it, aw);
    let m = margins(st, aw);
    let mh = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
    let w_def = match &st.box_.width {
        Size::Length(lv) => lp_opt(lv, Some(aw)).map(|v| to_content(st, v, b.pbh) + b.pbh),
        Size::Auto if it.justify == SelfAlign::Stretch && m[1].is_some() && m[3].is_some() => {
            Some(non_neg(aw - mh))
        }
        _ => None,
    };
    let h_def = definite_height(it, aw, ah, b.pbv);
    let from_w = |w: f32| {
        let h = b.ratio_to_border(b.border_to_ratio(w, true) / ratio, false);
        clamp_axis(it, h, false, ah, b.pbv)
    };
    let from_h = |h: f32| {
        let w = b.ratio_to_border(b.border_to_ratio(h, false) * ratio, true);
        clamp_axis(it, w, true, Some(aw), b.pbh)
    };
    match (w_def, h_def) {
        // Stretched or sized in both axes: a replaced element is sized to
        // fill (Box Alignment 3 §6.1); other boxes lay out normally.
        (Some(w), Some(h)) => it.replaced.then_some((
            clamp_axis(it, w, true, Some(aw), b.pbh),
            clamp_axis(it, h, false, ah, b.pbv),
        )),
        (Some(w), None) => {
            let w = clamp_axis(it, w, true, Some(aw), b.pbh);
            Some((w, from_w(w)))
        }
        (None, Some(h)) => {
            let h = clamp_axis(it, h, false, ah, b.pbv);
            Some((from_h(h), h))
        }
        (None, None) if !it.replaced => {
            // Fit-content width, height through the ratio.
            let i = l.intrinsic(it.id);
            let w = i.max.min(i.min.max(non_neg(aw - mh)));
            let w = clamp_axis(it, w, true, Some(aw), b.pbh);
            Some((w, from_w(w)))
        }
        (None, None) => None,
    }
}

/// The border-box width an item's definite height transfers through its
/// ratio, for its column contributions (§12.1 step 1): `rows` are the
/// tracks it spans and `gap` the row gutter; rows with a fixed max track
/// sizing function are definite.
pub(super) fn transferred_width(
    l: &Layouter<'_>,
    it: &Item,
    rows: &[Track],
    gap: f32,
) -> Option<f32> {
    if !matches!(it.style.box_.width, Size::Auto) {
        return None;
    }
    let ratio = item_ratio(l, it)?;
    let mut sum = 0.0f32;
    let mut definite = !rows.is_empty();
    for t in rows {
        match t.max {
            MaxFn::Fixed(v) => sum += v,
            _ => definite = false,
        }
    }
    let ah = definite.then(|| sum + gap * rows.len().saturating_sub(1) as f32);
    let b = boxes(it, 0.0);
    let h = definite_height(it, 0.0, ah, b.pbv)?;
    let w = b.ratio_to_border(b.border_to_ratio(h, false) * ratio, true);
    Some(clamp_axis(it, w, true, None, b.pbh))
}
