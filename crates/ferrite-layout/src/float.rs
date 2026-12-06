//! Float placement and exclusions (CSS 2.1 §9.5, §9.5.1 rules 1–9, §9.5.2).
//!
//! One [`FloatContext`] exists per block formatting context. Coordinates
//! are the BFC root's border-box coordinates. The inline layout asks
//! [`FloatContext::available_inline_space`] how wide a line box at a given
//! block position may be; block layout asks [`FloatContext::clear_position`]
//! for clearance and [`FloatContext::place`] to position a float.

use ferrite_css::values::{Clear, Direction};

use crate::box_tree::BoxId;
use crate::fragment::Fragment;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatSide {
    Left,
    Right,
}

/// A placed float's margin box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlacedFloat {
    pub side: FloatSide,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

#[derive(Debug, Default)]
pub(crate) struct FloatContext {
    floats: Vec<PlacedFloat>,
    /// `prefix_max[i]` = max bottom of `floats[..=i]`. Floats are placed with
    /// non-decreasing tops (rule 5), so a scan from the end can stop at the
    /// first index whose prefix max is above the query: queries cost
    /// O(active floats), not O(all floats).
    prefix_max: Vec<f32>,
    /// Lowest bottom edge of any float (fast path for "no floats here").
    max_bottom: f32,
    /// Rule 5: a float's top may not be above an earlier float's top.
    last_top: f32,
    /// Fragments of the placed floats, in BFC-root border-box coordinates
    /// (`None` once taken). The block container each belongs to takes it
    /// as a child once its position is final (`flow::Seq::take_floats_of`);
    /// the BFC root takes the rest.
    pub fragments: Vec<Option<FloatFragment>>,
}

/// A placed float's fragment waiting for the block container that holds
/// it.
#[derive(Clone, Debug)]
pub(crate) struct FloatFragment {
    pub frag: Fragment,
    /// The block container it belongs to: its parent box, the block
    /// container of the inline content it sits in, or (when it was not
    /// settled when that box finished) an ancestor.
    pub owner: BoxId,
    /// Tree order among the owner's children: it goes before the owner's
    /// in-flow child with this index ([`AT_END`]: after them all;
    /// [`AT_AFTER_CURRENT`]: after the child being laid out).
    pub at: usize,
}

/// See [`FloatFragment::at`].
pub(crate) const AT_END: usize = usize::MAX;
/// See [`FloatFragment::at`].
pub(crate) const AT_AFTER_CURRENT: usize = usize::MAX - 1;

impl FloatContext {
    pub(crate) fn new() -> Self {
        Self {
            floats: Vec::new(),
            prefix_max: Vec::new(),
            max_bottom: f32::NEG_INFINITY,
            last_top: f32::NEG_INFINITY,
            fragments: Vec::new(),
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.floats.len()
    }

    /// Lowest float bottom edge (`-inf` without floats).
    pub(crate) fn max_bottom(&self) -> f32 {
        self.max_bottom
    }

    /// Lowest (largest y) top outer edge of the floats placed so far
    /// (`-inf` without floats): a float placed later is not above it
    /// (CSS 2.1 §9.5.1 rule 5).
    pub(crate) fn last_top(&self) -> f32 {
        self.last_top
    }

    /// True if no float can intrude at or below `y`.
    pub(crate) fn clear_below(&self, y: f32) -> bool {
        self.max_bottom <= y
    }

    /// The horizontal band `[left, right]` available between `left_limit`
    /// and `right_limit` for content occupying `[y, y + height)` (the
    /// exclusion API used by line layout, CSS 2.1 §9.5: line boxes next to
    /// a float are shortened). A zero `height` probes a single position.
    pub(crate) fn available_inline_space(
        &self,
        y: f32,
        height: f32,
        left_limit: f32,
        right_limit: f32,
    ) -> (f32, f32) {
        if self.max_bottom <= y {
            return (left_limit, right_limit);
        }
        let h = height.max(0.0);
        let mut left = left_limit;
        let mut right = right_limit;
        for f in self.active(y) {
            if !overlaps(f, y, h) {
                continue;
            }
            match f.side {
                FloatSide::Left => left = left.max(f.right),
                FloatSide::Right => right = right.min(f.left),
            }
        }
        (left, right)
    }

    /// The right edge of the left floats and the left edge of the right
    /// floats that overlap `[y, y + height)` (`None` where there are none),
    /// wherever they are horizontally.
    /// With `skip_empty`, floats whose margin box has no width are left
    /// out.
    pub(crate) fn edges(
        &self,
        y: f32,
        height: f32,
        skip_empty: bool,
    ) -> (Option<f32>, Option<f32>) {
        if self.max_bottom <= y {
            return (None, None);
        }
        let h = height.max(0.0);
        let (mut left, mut right): (Option<f32>, Option<f32>) = (None, None);
        for f in self.active(y) {
            if !overlaps(f, y, h) || (skip_empty && f.right <= f.left) {
                continue;
            }
            match f.side {
                FloatSide::Left => left = Some(left.map_or(f.right, |l| l.max(f.right))),
                FloatSide::Right => right = Some(right.map_or(f.left, |r| r.min(f.left))),
            }
        }
        (left, right)
    }

    /// Smallest float bottom edge below `y` among floats overlapping
    /// `[y, y + height)`; where to retry when content does not fit.
    pub(crate) fn next_bottom(&self, y: f32, height: f32) -> Option<f32> {
        let h = height.max(0.0);
        self.active(y)
            .filter(|f| overlaps(f, y, h) && f.bottom > y)
            .map(|f| f.bottom)
            .fold(None, |acc: Option<f32>, b| {
                Some(acc.map_or(b, |a| a.min(b)))
            })
    }

    /// Bottom outer edge of the floats that `clear` clears (CSS 2.1 §9.5.2),
    /// or `None` when there are none.
    pub(crate) fn clear_position(&self, clear: Clear, direction: Direction) -> Option<f32> {
        let (l, r) = clear_sides(clear, direction);
        if !l && !r {
            return None;
        }
        self.floats
            .iter()
            .filter(|f| (l && f.side == FloatSide::Left) || (r && f.side == FloatSide::Right))
            .map(|f| f.bottom)
            .fold(None, |acc: Option<f32>, b| {
                Some(acc.map_or(b, |a| a.max(b)))
            })
    }

    /// Place a float with margin box `width` × `height` (CSS 2.1 §9.5.1).
    /// `min_y` encodes rules 4 and 6 (not above the containing block's top
    /// or the current line box), the caller's `clear` rule 10 of §9.5.2.
    /// Returns the margin box's top-left corner.
    pub(crate) fn place(
        &mut self,
        side: FloatSide,
        width: f32,
        height: f32,
        min_y: f32,
        left_limit: f32,
        right_limit: f32,
    ) -> (f32, f32) {
        // Rule 5: not above the top of any earlier float.
        let mut y = min_y.max(self.last_top);
        // Negative margins can make the margin box narrower than nothing:
        // it is placed (and fits) with that negative width, but excludes
        // nothing (WPT floats/negative-margin-float-positioning).
        let w = if width.is_finite() { width } else { 0.0 };
        let h = height.max(0.0);
        // Rules 2, 3, 7, 8, 9: the highest position where it fits beside
        // the floats already there. Floats outside the containing block
        // count too (rules 3 and 7 speak of any float to its side); a float
        // with no float on its own side may stick out of the containing
        // block when it is wider than it.
        let mut guard = self.floats.len() + 2;
        let (x, y) = loop {
            let (lf, rf) = self.edges(y, h, false);
            let (x, fits) = match side {
                FloatSide::Left => {
                    let x = lf.map_or(left_limit, |l| l.max(left_limit));
                    // Rule 3: not past a right float's left edge.
                    let mut fits = rf.is_none_or(|r| x + w <= r + 0.001);
                    // Rule 7: with a left float to its left, not past the
                    // containing block's right edge.
                    if lf.is_some() {
                        fits &= x + w <= right_limit + 0.001;
                    }
                    (x, fits)
                }
                FloatSide::Right => {
                    let r = rf.map_or(right_limit, |r| r.min(right_limit));
                    let x = r - w;
                    let mut fits = lf.is_none_or(|l| x >= l - 0.001);
                    if rf.is_some() {
                        fits &= x >= left_limit - 0.001;
                    }
                    (x, fits)
                }
            };
            if fits || guard == 0 {
                break (x, y);
            }
            guard -= 1;
            match self.next_bottom(y, h) {
                Some(b) if b > y => y = b,
                _ => break (x, y),
            }
        };
        let pf = match side {
            FloatSide::Left => PlacedFloat {
                side,
                left: x,
                right: x + w.max(0.0),
                top: y,
                bottom: y + h,
            },
            FloatSide::Right => PlacedFloat {
                side,
                left: x + w - w.max(0.0),
                right: x + w,
                top: y,
                bottom: y + h,
            },
        };
        self.floats.push(pf);
        let pm = self
            .prefix_max
            .last()
            .copied()
            .unwrap_or(f32::NEG_INFINITY)
            .max(pf.bottom);
        self.prefix_max.push(pm);
        self.max_bottom = self.max_bottom.max(pf.bottom);
        self.last_top = self.last_top.max(y);
        (x, y)
    }
}

impl FloatContext {
    /// Forget the last `n` placed floats (not their fragments), so they
    /// can be placed again (adjoining floats, `flow::Seq`).
    pub(crate) fn remove_last(&mut self, n: usize) {
        let keep = self.floats.len().saturating_sub(n);
        self.floats.truncate(keep);
        self.prefix_max.truncate(keep);
        self.max_bottom = self.prefix_max.last().copied().unwrap_or(f32::NEG_INFINITY);
        self.last_top = self
            .floats
            .iter()
            .map(|f| f.top)
            .fold(f32::NEG_INFINITY, f32::max);
    }

    /// Floats whose bottom edge is below `y` (the only ones that can
    /// affect content at or below `y`), most recent first.
    fn active(&self, y: f32) -> impl Iterator<Item = &PlacedFloat> {
        let n = self.prefix_max.partition_point(|&m| m <= y);
        self.floats
            .get(n..)
            .unwrap_or(&[])
            .iter()
            .rev()
            .filter(move |f| f.bottom > y)
    }

    /// The active floats at block position `y`, relative to (`x0`, `y`):
    /// two in-flow layouts with equal signatures see identical exclusions.
    pub(crate) fn signature(&self, x0: f32, y: f32) -> Vec<(bool, [u32; 4])> {
        if self.max_bottom <= y {
            return Vec::new();
        }
        self.active(y)
            .map(|f| {
                (
                    f.side == FloatSide::Left,
                    [
                        (f.left - x0).to_bits(),
                        (f.right - x0).to_bits(),
                        (f.top - y).to_bits(),
                        (f.bottom - y).to_bits(),
                    ],
                )
            })
            .collect()
    }
}

fn overlaps(f: &PlacedFloat, y: f32, h: f32) -> bool {
    // A zero-height probe at y intersects floats with top <= y < bottom.
    if h <= 0.0 {
        f.top <= y && y < f.bottom
    } else {
        f.top < y + h && y < f.bottom
    }
}

/// Which float sides `clear` clears, with logical values mapped through
/// `direction` (CSS Logical 1 §3).
pub(crate) fn clear_sides(clear: Clear, direction: Direction) -> (bool, bool) {
    let rtl = direction == Direction::Rtl;
    match clear {
        Clear::None => (false, false),
        Clear::Left => (true, false),
        Clear::Right => (false, true),
        Clear::Both => (true, true),
        Clear::InlineStart => (!rtl, rtl),
        Clear::InlineEnd => (rtl, !rtl),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_stack_and_wrap() {
        let mut fc = FloatContext::new();
        assert_eq!(
            fc.place(FloatSide::Left, 50.0, 20.0, 0.0, 0.0, 100.0),
            (0.0, 0.0)
        );
        assert_eq!(
            fc.place(FloatSide::Left, 40.0, 10.0, 0.0, 0.0, 100.0),
            (50.0, 0.0)
        );
        // Does not fit beside: moves below the shorter float.
        assert_eq!(
            fc.place(FloatSide::Left, 30.0, 10.0, 0.0, 0.0, 100.0),
            (50.0, 10.0)
        );
        // Rule 5: not above the previous float's top.
        assert_eq!(
            fc.place(FloatSide::Right, 10.0, 10.0, 0.0, 0.0, 100.0),
            (90.0, 10.0)
        );
        assert_eq!(
            fc.available_inline_space(5.0, 1.0, 0.0, 100.0),
            (90.0, 100.0)
        );
        assert_eq!(
            fc.available_inline_space(15.0, 1.0, 0.0, 100.0),
            (80.0, 90.0)
        );
        assert_eq!(fc.clear_position(Clear::Left, Direction::Ltr), Some(20.0));
    }
}
