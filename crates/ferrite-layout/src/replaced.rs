//! Replaced elements: used sizes (CSS 2.1 §10.3.2, §10.4, §10.6.2; CSS
//! Images 3 §4.3 default sizing with `aspect-ratio`, CSS Sizing 4 §5) and
//! `object-fit`/`object-position` (CSS Images 3 §5.5–5.6).

use std::sync::Arc;

use ferrite_css::values::{ObjectFit, Size};
use ferrite_dom::atoms;
use ferrite_gfx::{Point, Rect};

use crate::box_tree::{BoxId, Outer, Replaced};
use crate::flow::{BoxOutput, Cb, IntrinsicSizes, Layouter, WidthMode, relative_offset};
use crate::fragment::{BoxFragment, BoxFragmentKind, ReplacedContent};
use crate::style::{
    border, clamp_len, lp, lp_opt, margins_zero_auto, non_neg, padding, pb_h, pb_v, to_content,
};

/// The preferred aspect ratio (width / height): `aspect-ratio` wins unless
/// it is `auto && <ratio>` and the element has a natural ratio.
fn ratio(style: &ferrite_css::ComputedStyle, r: &Replaced) -> Option<f32> {
    let from_prop = style
        .box_
        .aspect_ratio
        .and_then(|(w, h)| (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some(w / h));
    match (from_prop, r.natural_ratio) {
        (Some(p), Some(n)) => Some(if style.box_.aspect_ratio_auto { n } else { p }),
        (Some(p), None) => Some(p),
        (None, n) => n.filter(|v| v.is_finite() && *v > 0.0),
    }
}

/// Used content-box size of a replaced element in containing block `cb`.
pub(crate) fn used_size(
    layouter: &mut Layouter<'_>,
    id: BoxId,
    r: &Replaced,
    cb: Cb,
) -> (f32, f32) {
    let st = layouter.b(id).style.clone();
    let bd = border(&st);
    let pd = padding(&st, cb.width);
    let pbh = pb_h(&pd, &bd);
    let pbv = pb_v(&pd, &bd);
    let len_w = |s: &Size| match s {
        Size::Length(l) => lp_opt(l, Some(cb.width)).map(|v| to_content(&st, v, pbh)),
        _ => None,
    };
    let len_h = |s: &Size| match s {
        Size::Length(l) => lp_opt(l, cb.height).map(|v| to_content(&st, v, pbv)),
        _ => None,
    };
    let spec_w = len_w(&st.box_.width);
    let spec_h = len_h(&st.box_.height);
    let ratio = ratio(&st, r);
    let nw = r.natural_width.filter(|v| v.is_finite());
    let nh = r.natural_height.filter(|v| v.is_finite());
    let (w, h) = match (spec_w, spec_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map(|q| w / q).or(nh).unwrap_or(150.0)),
        (None, Some(h)) => (ratio.map(|q| h * q).or(nw).unwrap_or(300.0), h),
        (None, None) => {
            let w = nw
                .or(match (nh, ratio) {
                    (Some(h), Some(q)) => Some(h * q),
                    _ => None,
                })
                .or(ratio.map(|_| cb.width))
                .unwrap_or(300.0);
            let h = nh.or_else(|| ratio.map(|q| w / q)).unwrap_or(150.0);
            (w, h)
        }
    };
    let min_w = len_w(&st.box_.min_width).unwrap_or(0.0);
    let max_w = match &st.box_.max_width {
        ferrite_css::values::MaxSize::Length(l) => {
            lp_opt(l, Some(cb.width)).map(|v| to_content(&st, v, pbh))
        }
        _ => None,
    }
    .unwrap_or(f32::INFINITY)
    .max(min_w);
    let min_h = len_h(&st.box_.min_height).unwrap_or(0.0);
    let max_h = match &st.box_.max_height {
        ferrite_css::values::MaxSize::Length(l) => {
            lp_opt(l, cb.height).map(|v| to_content(&st, v, pbv))
        }
        _ => None,
    }
    .unwrap_or(f32::INFINITY)
    .max(min_h);
    let (w, h) = match (spec_w, spec_h, ratio) {
        (None, None, Some(_)) if w > 0.0 && h > 0.0 => {
            constrain_with_ratio(w, h, min_w, max_w, min_h, max_h)
        }
        // One dimension given, the other from the ratio: `min-*`/`max-*`
        // re-apply the rules with the clamped value as the computed one
        // (CSS 2.1 §10.4, §10.7), so the derived dimension follows.
        (Some(_), None, Some(q)) => {
            let w = w.clamp(min_w, max_w);
            (w, (w / q).clamp(min_h, max_h))
        }
        (None, Some(_), Some(q)) => {
            let h = h.clamp(min_h, max_h);
            ((h * q).clamp(min_w, max_w), h)
        }
        _ => (w.clamp(min_w, max_w), h.clamp(min_h, max_h)),
    };
    (non_neg(w), non_neg(h))
}

/// CSS 2.1 §10.4 table for replaced elements with an intrinsic ratio and
/// both `width` and `height` auto.
fn constrain_with_ratio(
    w: f32,
    h: f32,
    min_w: f32,
    max_w: f32,
    min_h: f32,
    max_h: f32,
) -> (f32, f32) {
    let over_w = w > max_w;
    let under_w = w < min_w;
    let over_h = h > max_h;
    let under_h = h < min_h;
    match (over_w, under_w, over_h, under_h) {
        (true, _, true, _) => {
            if max_w / w <= max_h / h {
                (max_w, min_h.max(max_w * h / w))
            } else {
                (min_w.max(max_h * w / h), max_h)
            }
        }
        (_, true, _, true) => {
            if min_w / w <= min_h / h {
                (max_w.min(min_h * w / h), min_h)
            } else {
                (min_w, max_h.min(min_w * h / w))
            }
        }
        (_, true, true, _) => (min_w, max_h),
        (true, _, _, true) => (max_w, min_h),
        (true, _, _, _) => (max_w, min_h.max(max_w * h / w)),
        (_, true, _, _) => (min_w, max_h.min(min_w * h / w)),
        (_, _, true, _) => (min_w.max(max_h * w / h), max_h),
        (_, _, _, true) => (max_w.min(min_h * w / h), min_h),
        _ => (w, h),
    }
}

/// Border-box intrinsic widths: a percentage width makes the min-content
/// contribution compressible (CSS Sizing 3 §5.2.2).
pub(crate) fn intrinsic_width(
    layouter: &mut Layouter<'_>,
    id: BoxId,
    r: &Replaced,
) -> IntrinsicSizes {
    let st = layouter.b(id).style.clone();
    let pbh = pb_h(&padding(&st, 0.0), &border(&st));
    if [&st.box_.height, &st.box_.min_height]
        .iter()
        .any(|s| matches!(s, Size::Length(l) if l.has_percentage()))
        || matches!(&st.box_.max_height, ferrite_css::values::MaxSize::Length(l) if l.has_percentage())
    {
        layouter.note_height_dependence();
    }
    // A percentage height still resolves against a definite containing
    // block height, which the intrinsic size then follows through the
    // ratio (WPT normal-flow/intrinsic-size-with-anonymous-block).
    let (w, _) = used_size(
        layouter,
        id,
        r,
        Cb {
            width: 0.0,
            height: definite_cb_height(layouter, id),
        },
    );
    let pct = matches!(&st.box_.width, Size::Length(l) if l.has_percentage())
        || matches!(&st.box_.max_width, ferrite_css::values::MaxSize::Length(l) if l.has_percentage());
    let (w, _) = if pct {
        // Percentages resolve against an indefinite size: use the natural size.
        (r.natural_width.unwrap_or(w), 0.0)
    } else {
        (w, 0.0)
    };
    IntrinsicSizes {
        min: if pct { pbh } else { w + pbh },
        max: w + pbh,
    }
}

/// The height of the containing block of `id` when it is definite from
/// styles alone: the nearest non-anonymous ancestor's fixed `height`, or
/// a percentage one that resolves against a definite height in turn
/// (anonymous block boxes are skipped for percentages, CSS 2.1 §9.2.1.1;
/// CSS 2.1 §10.5), or its stretched height as a flex item (crate::flex).
/// An absolutely positioned box has none known here: its containing block
/// is its nearest positioned ancestor (CSS 2.1 §10.1), not its parent.
pub(crate) fn definite_cb_height(layouter: &Layouter<'_>, id: BoxId) -> Option<f32> {
    /// Nested percentage heights followed.
    const MAX_PERCENT_CHAIN: u32 = 16;
    fn resolve(layouter: &Layouter<'_>, id: BoxId, chain: u32) -> Option<f32> {
        if matches!(layouter.b(id).outer, Outer::Abspos) {
            return None;
        }
        let mut p = layouter.b(id).parent;
        for _ in 0..64 {
            let pid = p?;
            let pb = layouter.b(pid);
            if pb.node.is_none() && pb.pseudo.is_none() {
                p = pb.parent;
                continue;
            }
            let st = &pb.style;
            let pbv = pb_v(&padding(st, 0.0), &border(st));
            return match &st.box_.height {
                Size::Length(l) if !l.has_percentage() => Some(to_content(st, l.resolve(0.0), pbv)),
                Size::Length(l) if chain < MAX_PERCENT_CHAIN => {
                    let basis = resolve(layouter, pid, chain + 1);
                    crate::style::lp_opt(l, basis).map(|v| to_content(st, v, pbv))
                }
                // Added for the Milestone 3 integration round (flex §9.8,
                // WPT css-flexbox/aspect-ratio-intrinsic-size-001).
                _ => crate::flex::stretched_item_height(layouter, pid),
            };
        }
        None
    }
    resolve(layouter, id, 0)
}

/// Lay out a replaced element as an independent box.
pub(crate) fn layout_replaced(
    layouter: &mut Layouter<'_>,
    id: BoxId,
    r: &Replaced,
    cb: Cb,
    mode: WidthMode,
    forced_height: Option<f32>,
) -> BoxOutput {
    let b = layouter.b(id);
    let st = b.style.clone();
    let bd = border(&st);
    let pd = padding(&st, cb.width);
    let pbh = pb_h(&pd, &bd);
    let pbv = pb_v(&pd, &bd);
    let (mut w, mut h) = used_size(layouter, id, r, cb);
    if let WidthMode::Exact(bw) = mode {
        w = non_neg(bw - pbh);
    }
    if let Some(f) = forced_height {
        h = non_neg(f - pbv);
    }
    let content = match &r.content {
        ReplacedContent::Image { key, .. } => {
            let content_box = Rect::new(bd.left + pd.left, bd.top + pd.top, w, h);
            ReplacedContent::Image {
                key: *key,
                dest: object_fit_dest(&st, content_box, r.natural_width, r.natural_height),
            }
        }
        other => other.clone(),
    };
    let (node, pseudo) = (b.node, b.pseudo);
    let baseline = match (&r.content, node, pseudo) {
        (ReplacedContent::FormControl, Some(n), None) => {
            one_line_widget(layouter.doc, n).map(|centre| {
                let (_, m, line_height, _) = layouter.font_info(&st);
                text_line_baseline(bd.top + pd.top, h, line_height, &m, centre)
            })
        }
        _ => None,
    };
    let border_box = Rect::new(0.0, 0.0, w + pbh, h + pbv);
    let frag = BoxFragment {
        node,
        pseudo,
        style: st.clone(),
        kind: BoxFragmentKind::Replaced(content),
        border_box,
        border: bd,
        padding: pd,
        margin: margins_zero_auto(&st, cb.width),
        children: Vec::new(),
        scrollable_overflow: Rect::new(
            bd.left,
            bd.top,
            w + pd.left + pd.right,
            h + pd.top + pd.bottom,
        ),
        baseline,
        scroll_id: None,
    };
    BoxOutput {
        frag: Arc::new(frag),
        margin: margins_zero_auto(&st, cb.width),
        hoisted: Vec::new(),
        rel: relative_offset(&st, cb),
        last_baseline: baseline,
    }
}

/// How a widget that shows one line of text centres that line in its
/// content box, or `None` for other controls.
///
/// HTML §15.5.6 renders a text entry widget (an `input` in the Text,
/// Search, Telephone, URL, Email or Password state, which also covers
/// missing and unknown types), §15.5.7 the domain-specific widgets (date
/// and time, Number) and §15.5.11 a file upload control as `inline-block`
/// boxes, and §15.5.16 renders a `select` without `multiple` and with a
/// display size of 1 as an "inline-block one-line drop-down box". As
/// inline-blocks their baseline is that line's (CSS 2.1 §10.8.1), not the
/// bottom margin edge of a replaced element. The UA sheet (§15.3.10)
/// centres their content with `align-content: unsafe center` (inputs) and
/// `align-content: center` (selects); `Some(true)` means the line stays
/// centred when it overflows, `Some(false)` that it then starts at the
/// top. Textareas and list boxes are scroll containers and keep the
/// replaced-element baseline, as in current browsers.
fn one_line_widget(doc: &ferrite_dom::Document, node: ferrite_dom::NodeId) -> Option<bool> {
    let el = doc.element(node)?;
    if el.is_html(&atoms::INPUT) {
        let ty = el.get_attr(&atoms::TYPE).unwrap_or("").trim();
        let other = [
            "hidden", "checkbox", "radio", "range", "color", "image", "submit", "reset", "button",
        ];
        return (!other.iter().any(|o| ty.eq_ignore_ascii_case(o))).then_some(true);
    }
    // HTML §4.10.7: the display size is the `size` attribute when it
    // parses as a non-negative integer, else 4 with `multiple` and 1
    // without; browsers treat `size=0` as absent.
    let size = el
        .get_attr(&atoms::SIZE)
        .and_then(parse_non_negative_integer)
        .filter(|s| *s > 0);
    let drop_down = el.get_attr(&atoms::MULTIPLE).is_none() && size.is_none_or(|s| s == 1);
    (el.is_html(&atoms::SELECT) && drop_down).then_some(false)
}

/// HTML §2.3.4.1 rules for parsing non-negative integers (leading ASCII
/// white space, an optional `+`, then digits; trailing garbage is
/// ignored).
fn parse_non_negative_integer(s: &str) -> Option<u64> {
    let s = s.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
    let s = s.strip_prefix('+').unwrap_or(s);
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.get(..end)?.parse().ok()
}

/// Baseline, from the border-box top, of one line box of `line_height`
/// with font metrics `m`, centred in a content box `content_h` tall that
/// starts `top` below the border-box top (CSS Align 3 §5.1 `align-content:
/// center` on a block container). Its baseline lies a half-leading plus
/// the ascent below the line box's top (CSS 2.1 §10.8.1). An overflowing
/// line starts at the top unless `unsafe_centre` (CSS Align 3 §4.4).
fn text_line_baseline(
    top: f32,
    content_h: f32,
    line_height: f32,
    m: &ferrite_gfx::FontMetrics,
    unsafe_centre: bool,
) -> f32 {
    let free = content_h - line_height;
    let offset = (if unsafe_centre { free } else { free.max(0.0) }) / 2.0;
    let half_leading = (line_height - (m.ascent + m.descent)) / 2.0;
    clamp_len(top + offset + half_leading + m.ascent)
}

/// `object-fit` / `object-position` (CSS Images 3 §5.5, §5.6): the image's
/// destination rectangle relative to the border box.
pub(crate) fn object_fit_dest(
    style: &ferrite_css::ComputedStyle,
    content: Rect,
    nw: Option<f32>,
    nh: Option<f32>,
) -> Rect {
    let (cw, ch) = (content.width(), content.height());
    let (nw, nh) = match (nw, nh) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
        _ => return content,
    };
    let contain = || {
        let s = (cw / nw).min(ch / nh);
        (nw * s, nh * s)
    };
    let (dw, dh) = match style.box_.object_fit {
        ObjectFit::Fill => return content,
        ObjectFit::Contain => contain(),
        ObjectFit::Cover => {
            let s = (cw / nw).max(ch / nh);
            (nw * s, nh * s)
        }
        ObjectFit::None => (nw, nh),
        ObjectFit::ScaleDown => {
            let (a, b) = contain();
            if a < nw { (a, b) } else { (nw, nh) }
        }
    };
    let pos = &style.box_.object_position;
    let ox = lp(&pos.x, cw - dw);
    let oy = lp(&pos.y, ch - dh);
    Rect {
        origin: Point::new(content.x() + ox, content.y() + oy),
        size: ferrite_gfx::Size::new(non_neg(dw), non_neg(dh)),
    }
}
