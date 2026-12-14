//! Absolutely positioned boxes (CSS 2.1 §10.3.7, §10.3.8, §10.4, §10.6.4,
//! §10.6.5, §10.7; CSS Position 3 §2–5).
//!
//! Positioned boxes are *hoisted* during layout: each layout result
//! carries the boxes waiting for a containing block together with their
//! static positions, which parents translate as they place children. The
//! first ancestor that establishes the containing block (a positioned
//! ancestor for `absolute`, a transformed/filtered/contained one for both,
//! the root for the initial containing block) lays them out with
//! [`Layouter::layout_abspos_in`] and adds them as children of its
//! fragment. A relatively positioned *inline* ancestor is the containing
//! block too (CSS 2.1 §10.1 item 4); its block container lays those boxes
//! out against the inline's fragments (`flow::Layouter::finish`).
//!
//! Static positions: a hoisted box's `static_pos` is the top-left corner
//! of its hypothetical margin box, except when the static-position
//! containing block is right-to-left (see [`Layouter::static_end_edge`]):
//! then its `x` is the hypothetical box's *right* margin edge, as §10.3.7
//! sets `right` (not `left`) to the static position.

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Direction, Display, DisplayInside, DisplayOutside, MaxSize, Position, Size,
};
use ferrite_gfx::{Point, Rect, SideOffsets};

use crate::box_tree::{BoxId, BoxKind};
use crate::flow::{Cb, Hoisted, Layouter, WidthMode, inner_display, positioned_with_margin};
use crate::fragment::{BoxFragment, Fragment};
use crate::style::{
    border, clamp_len, clamp_min_max, inset, lp_opt, margins, non_neg, padding, pb_h, pb_v,
    to_content,
};

/// Does a box with this style establish the containing block of its
/// `position: fixed` descendants (and so of all positioned descendants)?
/// CSS Transforms 1 §3 (any `transform`), Filter Effects 1 §5 (`filter`
/// other than `none`, except on the root), CSS Contain 2 §3.2/§3.4
/// (`contain: layout` / `paint`).
pub(crate) fn establishes_fixed_cb(style: &ComputedStyle, is_root: bool) -> bool {
    let b = &style.box_;
    !b.transform.is_empty()
        || (!b.filter.is_empty() && !is_root)
        || b.contain_layout
        || b.contain_paint
}

/// Does a block-level or atomic box with this style establish the
/// containing block of its `position: absolute` descendants (CSS 2.1
/// §10.1 item 4, CSS Position 3 §2.1)?
pub(crate) fn establishes_abspos_cb(style: &ComputedStyle, is_root: bool) -> bool {
    style.position() != Position::Static || establishes_fixed_cb(style, is_root)
}

/// The horizontal constraint of CSS 2.1 §10.3.7: `left + margin-left +
/// border/padding + width + margin-right + right = containing block width`.
struct HInput {
    cbw: f32,
    left: Option<f32>,
    right: Option<f32>,
    ml: Option<f32>,
    mr: Option<f32>,
    /// Horizontal border + padding.
    pb: f32,
    /// Static position, relative to the containing block's left edge.
    static_x: f32,
    /// `static_x` is the hypothetical box's right margin edge (the
    /// static-position containing block is right-to-left).
    static_end: bool,
    /// The containing block's `direction` is `rtl`.
    cb_rtl: bool,
}

/// A solution of the horizontal constraint.
#[derive(Clone, Copy, Debug)]
struct HSolved {
    /// Border-box left edge relative to the containing block.
    x: f32,
    /// Content width.
    w: f32,
    /// The used `margin-left` and `margin-right`, `auto` solved.
    ml: f32,
    mr: f32,
}

/// Solve §10.3.7 (or §10.3.8 for replaced boxes, whose `width` is always
/// known) for the given `width` (`None` = `auto`); `shrink` computes the
/// shrink-to-fit content width for an available content width.
fn solve_h(i: &HInput, width: Option<f32>, shrink: &mut dyn FnMut(f32) -> f32) -> HSolved {
    let (cbw, pb) = (i.cbw, i.pb);
    if let (Some(l), Some(w), Some(r)) = (i.left, width, i.right) {
        // None of the three is `auto`.
        let rest = cbw - l - r - w - pb;
        let (ml, mr, l) = match (i.ml, i.mr) {
            (None, None) => {
                if rest >= 0.0 {
                    (rest / 2.0, rest / 2.0, l)
                } else if i.cb_rtl {
                    // margin-right is 0; solve for margin-left.
                    (rest, 0.0, l)
                } else {
                    // margin-left is 0; solve for margin-right.
                    (0.0, rest, l)
                }
            }
            (None, Some(mr)) => (rest - mr, mr, l),
            (Some(ml), None) => (ml, rest - ml, l),
            // Over-constrained: ignore `left` (rtl) or `right` (ltr).
            (Some(ml), Some(mr)) if i.cb_rtl => (ml, mr, cbw - r - mr - pb - w - ml),
            (Some(ml), Some(mr)) => (ml, mr, l),
        };
        return HSolved {
            x: clamp_len(l + ml),
            w: non_neg(w),
            ml: clamp_len(ml),
            mr: clamp_len(mr),
        };
    }
    // Otherwise `auto` margins are 0.
    let ml = i.ml.unwrap_or(0.0);
    let mr = i.mr.unwrap_or(0.0);
    let (mut left, mut right) = (i.left, i.right);
    if left.is_none() && right.is_none() {
        // The static position: `left` (ltr) or `right` (rtl).
        if i.static_end {
            right = Some(cbw - i.static_x);
        } else {
            left = Some(i.static_x);
        }
    }
    let (l, w) = match (left, width, right) {
        // Rule 1: shrink-to-fit with `left` = 0 for the available width,
        // then solve for `left`.
        (None, None, Some(r)) => {
            let w = shrink(cbw - r - ml - mr - pb);
            (cbw - r - mr - pb - w - ml, w)
        }
        // Rule 3: shrink-to-fit, then solve for `right`.
        (Some(l), None, None) => (l, shrink(cbw - l - ml - mr - pb)),
        // Rule 4 (and rule 2 in rtl): solve for `left`.
        (None, Some(w), Some(r)) => (cbw - r - mr - pb - w - ml, w),
        // Rule 6 (and rule 2 in ltr): solve for `right`.
        (Some(l), Some(w), _) => (l, w),
        // Rule 5: solve for `width`.
        (Some(l), None, Some(r)) => (l, non_neg(cbw - l - r - ml - mr - pb)),
        // Unreachable: the static position set `left` or `right`.
        (None, w, None) => (0.0, w.unwrap_or_else(|| shrink(cbw - ml - mr - pb))),
    };
    HSolved {
        x: clamp_len(l + ml),
        w: non_neg(w),
        ml: clamp_len(ml),
        mr: clamp_len(mr),
    }
}

/// The vertical constraint of CSS 2.1 §10.6.4 / §10.6.5.
struct VInput {
    cbh: f32,
    top: Option<f32>,
    bottom: Option<f32>,
    mt: Option<f32>,
    mb: Option<f32>,
    pb: f32,
    /// Static position (hypothetical box's top margin edge) relative to
    /// the containing block's top edge.
    static_y: f32,
}

/// Border-box top relative to the containing block, and the used top and
/// bottom margins (`auto` solved), for a used content height `h`.
/// `height_given`: `height` is not `auto` (or became a length by the
/// min/max re-application of §10.7).
fn place_v(i: &VInput, h: f32, height_given: bool) -> (f32, f32, f32) {
    if let (Some(t), Some(b), true) = (i.top, i.bottom, height_given) {
        // None of the three is `auto`.
        let rest = i.cbh - t - b - h - i.pb;
        let (mt, mb) = match (i.mt, i.mb) {
            (None, None) => (rest / 2.0, rest / 2.0),
            (None, Some(mb)) => (rest - mb, mb),
            (Some(mt), None) => (mt, rest - mt),
            // Over-constrained: `bottom` is ignored and the margins stand.
            (Some(mt), Some(mb)) => (mt, mb),
        };
        return (clamp_len(t + mt), clamp_len(mt), clamp_len(mb));
    }
    let mt = i.mt.unwrap_or(0.0);
    let mb = i.mb.unwrap_or(0.0);
    let y = clamp_len(match (i.top, i.bottom) {
        (Some(t), _) => t + mt,
        (None, Some(b)) => i.cbh - b - mb - i.pb - h,
        (None, None) => i.static_y + mt,
    });
    (y, clamp_len(mt), clamp_len(mb))
}

/// Flex and grid containers place their absolutely positioned children's
/// static positions themselves (CSS Flexbox 1 §4.1, CSS Grid 2 §10.1).
pub(crate) fn is_flex_or_grid(style: &ComputedStyle) -> bool {
    matches!(
        inner_display(style),
        Some(DisplayInside::Flex | DisplayInside::Grid)
    )
}

/// Was the box block-level before being absolutely positioned (its
/// hypothetical box in inline content starts a new line)?
pub(crate) fn is_block_level_hypothetical(b: &crate::box_tree::LayoutBox) -> bool {
    matches!(
        b.style.box_.original_display,
        Display::Normal {
            outside: DisplayOutside::Block,
            ..
        }
    )
}

impl Layouter<'_> {
    /// Is the static position of abspos box `id` its hypothetical box's
    /// right margin edge? True when the static-position containing block
    /// is right-to-left (CSS 2.1 §10.3.7 sets `right` to the static
    /// position) and the producer of the static position reports the
    /// right edge: block layout for block-level children
    /// (`flow::Layouter::layout_block_children`), and inline layout for
    /// inline-level hypothetical boxes (a zero-width point at the pen
    /// position) and block-level ones (the container's start content
    /// edge, `inline::layout`). Static positions of flex/grid/table
    /// children are left edges.
    pub(crate) fn static_end_edge(&self, id: BoxId) -> bool {
        // The static-position containing block: the nearest block
        // container ancestor (through inline boxes).
        let mut q = self.b(id).parent;
        for _ in 0..1100 {
            let Some(qid) = q else { return false };
            let qb = self.b(qid);
            match qb.kind {
                BoxKind::Inline { .. } => q = qb.parent,
                BoxKind::Block { .. } => {
                    return !is_flex_or_grid(&qb.style)
                        && qb.style.inherited.direction == Direction::Rtl;
                }
                _ => return false,
            }
        }
        false
    }

    /// Lay out abspos box `id` against containing block `cb` (its padding
    /// box, in the coordinates of the fragment that will hold it), with
    /// static position `static_pos` (the top-left corner of the
    /// hypothetical margin box) in the same coordinates. Returns the
    /// positioned fragment.
    ///
    /// Fixed-position descendants that need a containing block further
    /// up are laid out against this box instead (an approximation for
    /// callers that do not propagate them; block layout uses
    /// [`Layouter::layout_abspos_in`]).
    pub(crate) fn layout_abspos(
        &mut self,
        id: BoxId,
        cb: Rect,
        static_pos: Point,
    ) -> Arc<BoxFragment> {
        let cb_rtl = self.b(id).style.inherited.direction == Direction::Rtl;
        let (frag, rest) = self.layout_abspos_impl(id, cb, static_pos, cb_rtl, false);
        if rest.is_empty() {
            return frag;
        }
        let mut f = (*frag).clone();
        let o = f.border_box.origin;
        let pad = Rect::new(
            f.border.left,
            f.border.top,
            non_neg(f.border_box.width() - f.border.left - f.border.right),
            non_neg(f.border_box.height() - f.border.top - f.border.bottom),
        );
        for h in rest {
            let c = self.layout_abspos(h.id, pad, h.static_pos.translate(-o.x, -o.y));
            f.children.push(Fragment::Box(c));
        }
        Arc::new(f)
    }

    /// [`Layouter::layout_abspos`] for block layout: `cb_rtl` is the
    /// containing block's `direction`, and the static position follows
    /// the convention of [`Layouter::static_end_edge`]. Returns the
    /// fragment and the fixed-position descendants still waiting for their
    /// containing block, with static positions in `cb`'s coordinates.
    pub(crate) fn layout_abspos_in(
        &mut self,
        id: BoxId,
        cb: Rect,
        static_pos: Point,
        cb_rtl: bool,
    ) -> (Arc<BoxFragment>, Vec<Hoisted>) {
        let end = self.static_end_edge(id);
        self.layout_abspos_impl(id, cb, static_pos, cb_rtl, end)
    }

    fn layout_abspos_impl(
        &mut self,
        id: BoxId,
        cb: Rect,
        static_pos: Point,
        cb_rtl: bool,
        static_end: bool,
    ) -> (Arc<BoxFragment>, Vec<Hoisted>) {
        let b = self.b(id);
        let st = b.style.clone();
        let cbw = non_neg(cb.width());
        let cbh = non_neg(cb.height());
        let m = margins(&st, cbw);
        let bd = border(&st);
        let pd = padding(&st, cbw);
        let pbh = pb_h(&pd, &bd);
        let pbv = pb_v(&pd, &bd);
        let cbx = Cb {
            width: cbw,
            height: Some(cbh),
        };
        let replaced = match &b.kind {
            BoxKind::Replaced(r) => Some(crate::replaced::used_size(self, id, r, cbx)),
            _ => None,
        };
        // Specified sizes through the shared geometry code (keywords,
        // `box-sizing`, percentages of the containing block).
        let g = self.geometry(id, cbx, WidthMode::Fill(cbw));
        // Horizontal: CSS 2.1 §10.3.7 / §10.3.8 with §10.4.
        let hin = HInput {
            cbw,
            left: inset(&st, 3, cbw),
            right: inset(&st, 1, cbw),
            ml: m[3],
            mr: m[1],
            pb: pbh,
            static_x: clamp_len(static_pos.x - cb.x()),
            static_end,
            cb_rtl,
        };
        let shrink = |this: &mut Self, avail: f32| -> f32 {
            // CSS 2.1 §10.3.7: min(max(preferred minimum, available),
            // preferred).
            let i = this.intrinsic(id);
            non_neg(i.min.max(avail + pbh).min(i.max) - pbh)
        };
        let s = match replaced {
            Some((w, _)) => solve_h(&hin, Some(w), &mut |a| shrink(self, a)),
            None => {
                let spec_w = match &st.box_.width {
                    Size::Auto => None,
                    _ => Some(g.content_width),
                };
                let (min_w, max_w) = self.abspos_min_max_width(id, &st, cbw, pbh);
                let mut s = solve_h(&hin, spec_w, &mut |a| shrink(self, a));
                // §10.4: re-apply the rules with `max-width`, then with
                // `min-width`, as the computed width.
                if let Some(mx) = max_w
                    && s.w > mx
                {
                    s = solve_h(&hin, Some(mx), &mut |a| shrink(self, a));
                }
                if s.w < min_w {
                    s = solve_h(&hin, Some(min_w), &mut |a| shrink(self, a));
                }
                s
            }
        };
        let bw = s.w + pbh;
        // Vertical: CSS 2.1 §10.6.4 / §10.6.5 with §10.7.
        let vin = VInput {
            cbh,
            top: inset(&st, 0, cbh),
            bottom: inset(&st, 2, cbh),
            mt: m[0],
            mb: m[2],
            pb: pbv,
            static_y: clamp_len(static_pos.y - cb.y()),
        };
        let (forced, height_given) = match replaced {
            Some((_, h)) => (Some(h), true),
            None => match g.height {
                Some(h) => (Some(clamp_min_max(h, g.min_height, g.max_height)), true),
                None => match (vin.top, vin.bottom) {
                    (Some(t), Some(bo)) => {
                        // Rule 5: solve for the height (auto margins are 0).
                        let tentative =
                            non_neg(cbh - t - bo - m[0].unwrap_or(0.0) - m[2].unwrap_or(0.0) - pbv);
                        let h = clamp_min_max(tentative, g.min_height, g.max_height);
                        (Some(h), (h - tentative).abs() > 0.001)
                    }
                    // Content height (§10.6.7), clamped by the box itself.
                    _ => (None, false),
                },
            },
        };
        let out = self.layout_independent(id, cbx, WidthMode::Exact(bw), forced.map(|h| h + pbv));
        let content_h = non_neg(out.frag.border_box.height() - pbv);
        let (y, mt, mb) = place_v(&vin, content_h, height_given);
        let origin = Point::new(clamp_len(cb.x() + s.x), clamp_len(cb.y() + y));
        let rest: Vec<Hoisted> = out
            .hoisted
            .iter()
            .map(|h| h.shifted(origin.x, origin.y))
            .collect();
        // The fragment holds the margins as laid out with an exact width,
        // where `auto` is 0; store the solved used values.
        let margin = SideOffsets {
            top: mt,
            right: s.mr,
            bottom: mb,
            left: s.ml,
        };
        (positioned_with_margin(&out.frag, origin, margin), rest)
    }

    /// Used `min-width` and `max-width` (content box) of an abspos box.
    fn abspos_min_max_width(
        &mut self,
        id: BoxId,
        st: &ComputedStyle,
        cbw: f32,
        pbh: f32,
    ) -> (f32, Option<f32>) {
        let min_w = match &st.box_.min_width {
            Size::Length(lv) => lp_opt(lv, Some(cbw)).map(|v| to_content(st, v, pbh)),
            Size::MinContent => Some(non_neg(self.intrinsic(id).min - pbh)),
            Size::MaxContent => Some(non_neg(self.intrinsic(id).max - pbh)),
            _ => None,
        }
        .unwrap_or(0.0);
        let max_w = match &st.box_.max_width {
            MaxSize::Length(lv) => lp_opt(lv, Some(cbw)).map(|v| to_content(st, v, pbh)),
            MaxSize::MinContent => Some(non_neg(self.intrinsic(id).min - pbh)),
            MaxSize::MaxContent => Some(non_neg(self.intrinsic(id).max - pbh)),
            _ => None,
        };
        (min_w, max_w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(left: Option<f32>, right: Option<f32>) -> HInput {
        HInput {
            cbw: 200.0,
            left,
            right,
            ml: Some(0.0),
            mr: Some(0.0),
            pb: 0.0,
            static_x: 30.0,
            static_end: false,
            cb_rtl: false,
        }
    }

    #[test]
    fn static_position_left_or_right_edge() {
        let mut shrink = |a: f32| a.min(50.0);
        let s = solve_h(&input(None, None), None, &mut shrink);
        assert_eq!((s.x, s.w), (30.0, 50.0));
        let mut i = input(None, None);
        i.static_end = true;
        // `right` = 200 - 30: the right edge sits at the static position,
        // and the available width for shrink-to-fit is 30.
        let s = solve_h(&i, None, &mut shrink);
        assert_eq!((s.x, s.w), (0.0, 30.0));
        let s = solve_h(&i, Some(10.0), &mut shrink);
        assert_eq!((s.x, s.w), (20.0, 10.0));
    }

    #[test]
    fn over_constrained_ignores_the_end_inset() {
        let mut shrink = |a: f32| a;
        let mut i = input(Some(10.0), Some(10.0));
        let s = solve_h(&i, Some(50.0), &mut shrink);
        assert_eq!(s.x, 10.0);
        i.cb_rtl = true;
        let s = solve_h(&i, Some(50.0), &mut shrink);
        assert_eq!(s.x, 140.0);
        // Auto margins share the space, or the end margin goes negative.
        i.ml = None;
        i.mr = None;
        let s = solve_h(&i, Some(100.0), &mut shrink);
        assert_eq!(s.x, 50.0);
        let s = solve_h(&i, Some(300.0), &mut shrink);
        assert_eq!(s.x, -110.0, "rtl: margin-right 0, margin-left negative");
        i.cb_rtl = false;
        let s = solve_h(&i, Some(300.0), &mut shrink);
        assert_eq!(s.x, 10.0);
    }

    #[test]
    fn vertical_rules() {
        let v = VInput {
            cbh: 100.0,
            top: Some(10.0),
            bottom: Some(10.0),
            mt: None,
            mb: None,
            pb: 0.0,
            static_y: 5.0,
        };
        assert_eq!(
            place_v(&v, 40.0, true),
            (30.0, 20.0, 20.0),
            "auto margins center"
        );
        assert_eq!(place_v(&v, 40.0, false), (10.0, 0.0, 0.0));
        let v = VInput {
            top: None,
            bottom: Some(10.0),
            ..v
        };
        assert_eq!(place_v(&v, 40.0, false), (50.0, 0.0, 0.0));
        let v = VInput { bottom: None, ..v };
        assert_eq!(place_v(&v, 40.0, false), (5.0, 0.0, 0.0));
    }
}
