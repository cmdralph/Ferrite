//! Sticky positioning (CSS Position 3 §3.4): the offset of a sticky frame
//! for the current scroll position, and the range of offsets it can take
//! (for culling and layer sizes of the ranges around it).

use std::collections::HashMap;

use ferrite_gfx::{Point, Rect, Size, Transform2D};
use ferrite_paint::ScrollId;
use ferrite_paint::display_list::StickyFrame;

/// A scroll frame open while walking: its id, the offset it is drawn with
/// (UI override or the list's own) and its clip (in its parent's space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OpenScroll {
    pub id: ScrollId,
    pub offset: Point,
    pub clip: Rect,
}

/// What sticky frames measure against at one point of a walk: the root
/// scroll offset (for frames of the root viewport), the scroll frames open
/// around them, the UI's scroll overrides, and the scroll frames met earlier
/// in the frame (a scroller's content can be split into several ranges).
pub(super) struct StickyEnv<'a> {
    pub root_scroll: Point,
    pub viewport_size: Size,
    pub open: &'a [OpenScroll],
    pub seen: &'a HashMap<ScrollId, OpenScroll>,
    pub overrides: &'a HashMap<ScrollId, Point>,
    /// The root scroll offset, when a fallback range drawn here would hold
    /// fixed stacking contexts the walk pins to the viewport: outside every
    /// stacking context, scroll frame and sticky frame, in a driver that
    /// pins them (`resolve_range` turns them into ones translated by this
    /// offset, as the layer driver does not pin). `None` otherwise. Added
    /// for `background-attachment: fixed`, whose fixed context sits inside
    /// a (possibly rounded) clip.
    pub fixed_scroll: Option<Point>,
}

impl StickyEnv<'_> {
    /// The scrollport `sf` sticks to, at the current scroll position, in the
    /// frame's own space (the contract's rects are at scroll offset zero, so
    /// this is the scrollport moved by the offset). `inner` are scroll
    /// frames opened after `self.open` (inside a range being resolved).
    /// `None` when the scroll container is unknown: the box then stays at
    /// its laid-out position.
    pub fn visible(&self, sf: &StickyFrame, inner: &[OpenScroll]) -> Option<Rect> {
        match sf.scroll {
            None => {
                let port = sf.scrollport.unwrap_or(Rect {
                    origin: Point::ZERO,
                    size: self.viewport_size,
                });
                Some(port.translate(self.root_scroll.x, self.root_scroll.y))
            }
            Some(id) => {
                let frame = inner
                    .iter()
                    .rev()
                    .chain(self.open.iter().rev())
                    .find(|s| s.id == id)
                    .or_else(|| self.seen.get(&id))
                    .copied();
                let offset = match frame {
                    Some(f) => f.offset,
                    None => *self.overrides.get(&id)?,
                };
                let port = sf.scrollport.or(frame.map(|f| f.clip))?;
                Some(port.translate(offset.x, offset.y))
            }
        }
    }

    /// The offset `sf` is drawn with now.
    pub fn offset(&self, sf: &StickyFrame, inner: &[OpenScroll]) -> Point {
        self.visible(sf, inner)
            .map_or(Point::ZERO, |visible| sticky_offset(sf, &visible))
    }
}

/// CSS Position 3 §3.4 for one axis: where a sticky box at `pos` (`size`
/// long) goes for a scrollport spanning `view_min..view_max`, with the
/// start (`top`/`left`) and end (`bottom`/`right`) insets, without leaving
/// `cb_min..cb_max`. Returns the shift.
#[allow(clippy::too_many_arguments)]
fn sticky_axis(
    pos: f32,
    size: f32,
    view_min: f32,
    view_max: f32,
    start: Option<f32>,
    end: Option<f32>,
    cb_min: f32,
    cb_max: f32,
) -> f32 {
    if start.is_none() && end.is_none() {
        return 0.0;
    }
    let size = size.max(0.0);
    // The sticky view rectangle: the scrollport inset by the non-auto
    // insets. When it is smaller than the box, the end inset gives way
    // (possibly becoming negative), so the start edge wins.
    let start_edge = start.map(|s| view_min + s);
    let mut end_edge = end.map(|e| view_max - e);
    if let (Some(s), Some(e)) = (start_edge, end_edge)
        && e - s < size
    {
        end_edge = Some(s + size);
    }
    // Shift inward of each edge the box would cross, insofar as the box
    // stays inside its containing block (a box already past one of the
    // containing block's edges is never moved further that way).
    let mut p = pos;
    if let Some(e) = end_edge {
        p = p.min((e - size).max(cb_min));
    }
    if let Some(s) = start_edge {
        p = p.max(s.min(cb_max - size));
    }
    let shift = p - pos;
    if shift.is_finite() { shift } else { 0.0 }
}

/// The sticky-position offset (CSS Position 3 §3.4 "Sticky positioning") of
/// `sf` while its scroll container shows `visible` (the scrollport at the
/// current scroll offset, in the frame's space): the box is shifted inward
/// of every edge of the sticky view rectangle (the scrollport inset by the
/// non-auto insets) that it would otherwise cross, as far as it can while
/// its border box stays inside its containing block. When the sticky view
/// rectangle is smaller than the box, `top` wins over `bottom` and `left`
/// over `right` (horizontal-tb, left-to-right start edges). Non-finite
/// geometry yields no offset.
pub fn sticky_offset(sf: &StickyFrame, visible: &Rect) -> Point {
    let (r, c) = (&sf.sticky_rect, &sf.containing_rect);
    if !(r.is_finite() && c.is_finite() && visible.is_finite()) {
        return Point::ZERO;
    }
    let [top, right, bottom, left] = sf.insets.map(|v| v.filter(|v| v.is_finite()));
    Point::new(
        sticky_axis(
            r.min_x(),
            r.width(),
            visible.min_x(),
            visible.max_x(),
            left,
            right,
            c.min_x(),
            c.max_x(),
        ),
        sticky_axis(
            r.min_y(),
            r.height(),
            visible.min_y(),
            visible.max_y(),
            top,
            bottom,
            c.min_y(),
            c.max_y(),
        ),
    )
}

/// A box of translation vectors (`min..=max`, containing zero): how far
/// sticky frames inside a range may move its content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shift {
    pub min: Point,
    pub max: Point,
}

impl Shift {
    pub const ZERO: Shift = Shift {
        min: Point::ZERO,
        max: Point::ZERO,
    };

    /// Every offset [`sticky_offset`] can give `sf`, whatever the scroll
    /// position: `top`/`left` only push the box down/right until it meets
    /// its containing block's far edge, `bottom`/`right` only push it
    /// up/left until it meets the near edge. `None` for non-finite geometry.
    pub fn of_sticky(sf: &StickyFrame) -> Option<Shift> {
        let (r, c) = (&sf.sticky_rect, &sf.containing_rect);
        if !(r.is_finite() && c.is_finite()) {
            return None;
        }
        let [top, right, bottom, left] = sf.insets.map(|v| v.is_some_and(f32::is_finite));
        let pick = |on: bool, v: f32| if on { v } else { 0.0 };
        let shift = Shift {
            min: Point::new(
                pick(right, (c.min_x() - r.min_x()).min(0.0)),
                pick(bottom, (c.min_y() - r.min_y()).min(0.0)),
            ),
            max: Point::new(
                pick(left, (c.max_x() - r.max_x()).max(0.0)),
                pick(top, (c.max_y() - r.max_y()).max(0.0)),
            ),
        };
        shift.is_finite().then_some(shift)
    }

    pub fn is_finite(&self) -> bool {
        self.min.x.is_finite()
            && self.min.y.is_finite()
            && self.max.x.is_finite()
            && self.max.y.is_finite()
    }

    /// Both shifts, one after the other (nested sticky frames).
    pub fn plus(self, o: Shift) -> Shift {
        Shift {
            min: Point::new(self.min.x + o.min.x, self.min.y + o.min.y),
            max: Point::new(self.max.x + o.max.x, self.max.y + o.max.y),
        }
    }

    /// Either shift (sibling sticky frames).
    pub fn either(self, o: Shift) -> Shift {
        Shift {
            min: Point::new(self.min.x.min(o.min.x), self.min.y.min(o.min.y)),
            max: Point::new(self.max.x.max(o.max.x), self.max.y.max(o.max.y)),
        }
    }

    /// The shift as seen from the parent of a context with `transform`
    /// (through its linear part: translations do not change vectors).
    pub fn through(self, transform: &Transform2D) -> Shift {
        let linear = Transform2D {
            e: 0.0,
            f: 0.0,
            ..*transform
        };
        let r = linear.outer_rect(&Rect::from_points(self.min, self.max));
        Shift {
            min: Point::new(r.min_x(), r.min_y()),
            max: Point::new(r.max_x(), r.max_y()),
        }
    }

    /// Where content inside `r` can be once shifted.
    pub fn grow(&self, r: &Rect) -> Rect {
        Rect::from_points(
            Point::new(r.min_x() + self.min.x, r.min_y() + self.min.y),
            Point::new(r.max_x() + self.max.x, r.max_y() + self.max.y),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sticky: Rect, containing: Rect, insets: [Option<f32>; 4]) -> StickyFrame {
        StickyFrame {
            id: 1,
            scroll: None,
            scrollport: None,
            sticky_rect: sticky,
            containing_rect: containing,
            insets,
        }
    }

    fn view(y: f32) -> Rect {
        Rect::new(0.0, y, 100.0, 100.0)
    }

    /// `top: 10px`: the box sticks 10px below the scrollport's top edge once
    /// scrolled past, and stops at the bottom of its containing block.
    #[test]
    fn top_inset_sticks_until_the_containing_block_ends() {
        let sf = frame(
            Rect::new(0.0, 50.0, 100.0, 20.0),
            Rect::new(0.0, 0.0, 100.0, 300.0),
            [Some(10.0), None, None, None],
        );
        assert_eq!(sticky_offset(&sf, &view(0.0)), Point::ZERO);
        assert_eq!(sticky_offset(&sf, &view(40.0)), Point::ZERO);
        assert_eq!(sticky_offset(&sf, &view(41.0)), Point::new(0.0, 1.0));
        assert_eq!(sticky_offset(&sf, &view(200.0)), Point::new(0.0, 160.0));
        // The box's bottom meets the containing block's (300): at most 230.
        assert_eq!(sticky_offset(&sf, &view(260.0)), Point::new(0.0, 220.0));
        assert_eq!(sticky_offset(&sf, &view(270.0)), Point::new(0.0, 230.0));
        assert_eq!(sticky_offset(&sf, &view(1000.0)), Point::new(0.0, 230.0));
        // Never moved up by a top inset.
        assert_eq!(sticky_offset(&sf, &view(-100.0)), Point::ZERO);
        let range = Shift::of_sticky(&sf).unwrap_or(Shift::ZERO);
        assert_eq!(range.min, Point::ZERO);
        assert_eq!(range.max, Point::new(0.0, 230.0));
    }

    /// `bottom: 0`: a box below the fold is pulled up to the scrollport's
    /// bottom edge, but not above its containing block's top.
    #[test]
    fn bottom_inset_pulls_the_box_up() {
        let sf = frame(
            Rect::new(0.0, 250.0, 100.0, 20.0),
            Rect::new(0.0, 150.0, 100.0, 300.0),
            [None, None, Some(0.0), None],
        );
        assert_eq!(sticky_offset(&sf, &view(0.0)), Point::new(0.0, -100.0));
        assert_eq!(sticky_offset(&sf, &view(100.0)), Point::new(0.0, -70.0));
        assert_eq!(sticky_offset(&sf, &view(170.0)), Point::ZERO);
        let range = Shift::of_sticky(&sf).unwrap_or(Shift::ZERO);
        assert_eq!(range.min, Point::new(0.0, -100.0));
        assert_eq!(range.max, Point::ZERO);
    }

    /// Spec example: a 200px box in a 100px scrollport with `top: 20px` and
    /// `bottom: 0`: the bottom inset gives way, the top one wins.
    #[test]
    fn top_wins_when_the_view_is_too_small() {
        let sf = frame(
            Rect::new(0.0, 0.0, 100.0, 200.0),
            Rect::new(0.0, 0.0, 100.0, 1000.0),
            [Some(20.0), None, Some(0.0), None],
        );
        assert_eq!(sticky_offset(&sf, &view(100.0)), Point::new(0.0, 120.0));
    }

    #[test]
    fn horizontal_insets_and_hostile_values() {
        let sf = frame(
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Rect::new(0.0, 0.0, 500.0, 20.0),
            [None, None, None, Some(5.0)],
        );
        let visible = Rect::new(100.0, 0.0, 100.0, 100.0);
        assert_eq!(sticky_offset(&sf, &visible), Point::new(105.0, 0.0));
        let nan = frame(
            Rect::new(f32::NAN, 0.0, 20.0, 20.0),
            Rect::new(0.0, 0.0, 500.0, 20.0),
            [Some(0.0); 4],
        );
        assert_eq!(sticky_offset(&nan, &visible), Point::ZERO);
        assert!(Shift::of_sticky(&nan).is_none());
        let inf_inset = frame(
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Rect::new(0.0, 0.0, 500.0, 20.0),
            [Some(f32::INFINITY), None, None, Some(f32::NAN)],
        );
        assert_eq!(sticky_offset(&inf_inset, &visible), Point::ZERO);
        let huge = frame(
            Rect::new(0.0, 0.0, 20.0, 20.0),
            Rect::new(-f32::MAX, -f32::MAX, f32::MAX, f32::MAX),
            [Some(f32::MAX), None, None, None],
        );
        assert!(sticky_offset(&huge, &visible).y.is_finite());
    }
}
