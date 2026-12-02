//! Absolutely positioned boxes (CSS 2.1 §10.3.7, §10.3.8, §10.6.4, §10.6.5;
//! CSS Position 3 §4–5).
//!
//! Positioned boxes are *hoisted* during layout: each layout result
//! carries the boxes waiting for a containing block together with their
//! static positions, which parents translate as they place children. The
//! first ancestor that is positioned (or the root, for the initial
//! containing block) lays them out with [`Layouter::layout_abspos`] and
//! adds them as children of its fragment. Fixed boxes travel up to the
//! root fragment unless an ancestor has a transform.

use std::sync::Arc;

use ferrite_css::values::Direction;
use ferrite_gfx::{Point, Rect};

use crate::box_tree::{BoxId, BoxKind};
use crate::flow::{Cb, Layouter, WidthMode, positioned};
use crate::fragment::BoxFragment;
use crate::style::{
    border, clamp_len, clamp_min_max, inset, margins, non_neg, padding, pb_h, pb_v,
};

impl Layouter<'_> {
    /// Lay out abspos box `id` against containing block `cb` (its padding
    /// box, in the coordinates of the fragment that will hold it), with
    /// static position `static_pos` in the same coordinates. Returns the
    /// positioned fragment.
    pub(crate) fn layout_abspos(
        &mut self,
        id: BoxId,
        cb: Rect,
        static_pos: Point,
    ) -> Arc<BoxFragment> {
        let b = self.b(id);
        let st = b.style.clone();
        let cbw = non_neg(cb.width());
        let cbh = non_neg(cb.height());
        let rtl = st.inherited.direction == Direction::Rtl;
        let left = inset(&st, 3, cbw);
        let right = inset(&st, 1, cbw);
        let top = inset(&st, 0, cbh);
        let bottom = inset(&st, 2, cbh);
        let m = margins(&st, cbw);
        let bd = border(&st);
        let pd = padding(&st, cbw);
        let pbh = pb_h(&pd, &bd);
        let pbv = pb_v(&pd, &bd);
        let static_x = clamp_len(static_pos.x - cb.x());
        let static_y = clamp_len(static_pos.y - cb.y());
        let cbx = Cb {
            width: cbw,
            height: Some(cbh),
        };
        let replaced = match &b.kind {
            BoxKind::Replaced(r) => Some(crate::replaced::used_size(self, id, r, cbx)),
            _ => None,
        };
        // Probe the specified width through the shared geometry code.
        let g = self.geometry(id, cbx, WidthMode::Fill(cbw));
        let spec_w: Option<f32> = match replaced {
            Some((w, _)) => Some(w),
            None => match &st.box_.width {
                ferrite_css::values::Size::Auto => None,
                _ => Some(g.content_width),
            },
        };
        let shrink = |this: &mut Self, avail: f32| -> f32 {
            let i = this.intrinsic(id);
            non_neg(i.min.max(avail + pbh).min(i.max) - pbh)
        };
        let (mut ml, mut mr) = (m[3], m[1]);
        let (l, w) = match (left, spec_w, right) {
            (Some(l), Some(w), Some(r)) => {
                let rest = cbw - l - r - w - pbh;
                match (ml, mr) {
                    (None, None) => {
                        if rest >= 0.0 {
                            ml = Some(rest / 2.0);
                            mr = Some(rest / 2.0);
                        } else if rtl {
                            mr = Some(0.0);
                            ml = Some(rest);
                        } else {
                            ml = Some(0.0);
                            mr = Some(rest);
                        }
                    }
                    (None, Some(r)) => ml = Some(rest - r),
                    (Some(l2), None) => mr = Some(rest - l2),
                    _ => {}
                }
                if rtl {
                    // Over-constrained in RTL: ignore `left`.
                    let l2 = cbw - r - w - pbh - ml.unwrap_or(0.0) - mr.unwrap_or(0.0);
                    (l2, w)
                } else {
                    (l, w)
                }
            }
            (l0, w0, r0) => {
                let ml0 = ml.unwrap_or(0.0);
                let mr0 = mr.unwrap_or(0.0);
                ml = Some(ml0);
                mr = Some(mr0);
                match (l0, w0, r0) {
                    (None, None, None) => {
                        let l = static_x;
                        let w = shrink(self, cbw - l - ml0 - mr0 - pbh);
                        (l, w)
                    }
                    (None, None, Some(r)) => {
                        let w = shrink(self, cbw - r - ml0 - mr0 - pbh);
                        (cbw - r - ml0 - mr0 - pbh - w, w)
                    }
                    (None, Some(w), None) => (static_x, w),
                    (Some(l), None, None) => (l, shrink(self, cbw - l - ml0 - mr0 - pbh)),
                    (None, Some(w), Some(r)) => (cbw - r - ml0 - mr0 - pbh - w, w),
                    (Some(l), None, Some(r)) => (l, non_neg(cbw - l - r - ml0 - mr0 - pbh)),
                    (Some(l), Some(w), None) => (l, w),
                    (Some(l), Some(w), Some(_)) => (l, w),
                }
            }
        };
        let w = if replaced.is_some() {
            w
        } else {
            let min_w = match &st.box_.min_width {
                ferrite_css::values::Size::Length(lv) => crate::style::lp_opt(lv, Some(cbw))
                    .map(|v| crate::style::to_content(&st, v, pbh)),
                _ => None,
            }
            .unwrap_or(0.0);
            let max_w = match &st.box_.max_width {
                ferrite_css::values::MaxSize::Length(lv) => crate::style::lp_opt(lv, Some(cbw))
                    .map(|v| crate::style::to_content(&st, v, pbh)),
                _ => None,
            };
            clamp_min_max(w, min_w, max_w)
        };
        let bw = w + pbh;
        // Vertical (CSS 2.1 §10.6.4).
        let spec_h: Option<f32> = match replaced {
            Some((_, h)) => Some(h),
            None => g
                .height
                .map(|h| clamp_min_max(h, g.min_height, g.max_height)),
        };
        let (mut mt, mut mb) = (m[0], m[2]);
        let forced_content_h = match (top, spec_h, bottom) {
            (Some(t), None, Some(bo)) => Some(clamp_min_max(
                non_neg(cbh - t - bo - mt.unwrap_or(0.0) - mb.unwrap_or(0.0) - pbv),
                g.min_height,
                g.max_height,
            )),
            (_, Some(h), _) => Some(h),
            _ => None,
        };
        let out = self.layout_independent(
            id,
            cbx,
            WidthMode::Exact(bw),
            forced_content_h.map(|h| h + pbv),
        );
        let bh = out.frag.border_box.height();
        let t = match (top, bottom) {
            (Some(t), Some(bo)) if spec_h.is_some() => {
                let rest = cbh - t - bo - bh;
                match (mt, mb) {
                    (None, None) => {
                        mt = Some(rest / 2.0);
                        mb = Some(rest / 2.0);
                    }
                    (None, Some(x)) => mt = Some(rest - x),
                    (Some(x), None) => mb = Some(rest - x),
                    _ => {}
                }
                t
            }
            (Some(t), _) => t,
            (None, Some(bo)) => cbh - bo - mb.unwrap_or(0.0) - bh - mt.unwrap_or(0.0),
            (None, None) => static_y,
        };
        let origin = Point::new(
            cb.x() + l + ml.unwrap_or(0.0),
            cb.y() + t + mt.unwrap_or(0.0),
        );
        let _ = mr;
        let _ = mb;
        if !out.hoisted.is_empty() {
            // Fixed descendants of an absolutely positioned box: keep them
            // with this box (approximation: they use this box as their
            // containing block instead of the viewport).
            let mut f = (*out.frag).clone();
            let pad = Rect::new(
                f.border.left,
                f.border.top,
                non_neg(f.border_box.width() - f.border.left - f.border.right),
                non_neg(f.border_box.height() - f.border.top - f.border.bottom),
            );
            for h in &out.hoisted {
                let c = self.layout_abspos(h.id, pad, h.static_pos);
                f.children.push(crate::fragment::Fragment::Box(c));
            }
            f.border_box.origin = origin;
            return Arc::new(f);
        }
        positioned(&out.frag, origin)
    }
}
