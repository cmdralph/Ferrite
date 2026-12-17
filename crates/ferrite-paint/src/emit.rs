//! Low-level display-list emission: balanced push/pop items, the open clip
//! chain, conservative bounds for stacking contexts, and the visible region
//! in the current coordinate space.

use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{CornerRadii, Point, Rect, Size, Transform2D};

use crate::display_list::{
    ClipPath, DisplayItem, Filter, GlyphRun, MAX_ITEMS, MAX_NESTING, ScrollId, StackingContext,
    StickyFrame,
};
use crate::stacking::{ClipId, ClipKind, NO_CLIP, PaintTree};

#[derive(Clone, Copy, Debug)]
enum FrameKind {
    Clip(Rect),
    Scroll {
        clip: Rect,
        offset: Point,
    },
    Context {
        index: usize,
        transform: Transform2D,
        outset: (f32, f32),
    },
    /// A sticky frame: content moves by up to `lo`..`hi` (per axis).
    Sticky {
        lo: Point,
        hi: Point,
    },
    /// A push that was left out (a limit of
    /// [`DisplayList::validate_untrusted`](crate::display_list::DisplayList::validate_untrusted)
    /// would have been exceeded, or the item holds a non-finite number):
    /// its pop emits nothing and what is emitted inside it is left out too.
    Skipped,
}

/// What a list that another process receives may hold
/// ([`DisplayList::validate_untrusted`](crate::display_list::DisplayList::validate_untrusted)).
/// The emitter keeps to them, so that the list of a long page ends where the
/// limit is (reported once to the compat log) and is still accepted, instead
/// of ending the tab.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub items: usize,
    pub nesting: usize,
}

impl Limits {
    pub(crate) const UNTRUSTED: Limits = Limits {
        items: MAX_ITEMS,
        nesting: MAX_NESTING,
    };
}

/// See [`Emitter::fixed_space`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixedSpace {
    /// Only clips are open: page coordinates, and a fixed stacking context
    /// opened here is pinned to the viewport by the compositor (the clips
    /// stay where they are in page space).
    Page,
    /// Inside a pinned, untransformed fixed context (with only clips and
    /// untransformed contexts inside it): viewport coordinates.
    Viewport,
    /// Inside a transformed stacking context.
    Transformed,
    /// Inside a scroll frame, sticky frame or non-fixed group: neither.
    Nested,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    kind: FrameKind,
    /// Union of the paint bounds emitted inside, in the frame's space.
    acc: Rect,
    /// Visible region in the frame's space (for background tiling).
    visible: Rect,
}

/// Extra extent of filter output beyond the content (blur and drop-shadow
/// spill), matching the compositor driver's culling.
pub(crate) fn filter_outset(filters: &[Filter]) -> (f32, f32) {
    let mut ox: f32 = 0.0;
    let mut oy: f32 = 0.0;
    for f in filters {
        match f {
            Filter::Blur(r) => {
                ox += 3.0 * r.max(0.0);
                oy += 3.0 * r.max(0.0);
            }
            Filter::DropShadow { offset, blur, .. } => {
                ox += 3.0 * blur.max(0.0) + offset.x.abs();
                oy += 3.0 * blur.max(0.0) + offset.y.abs();
            }
            _ => {}
        }
    }
    (ox, oy)
}

#[derive(Debug)]
pub(crate) struct Emitter {
    pub items: Vec<DisplayItem>,
    /// Clip-chain nodes currently open, outermost first, with whether each
    /// opened one display item (scroll frames) or two (rounded clip + frame).
    open: Vec<ClipId>,
    /// `open.len()` at each stacking-context push: the chain below a context
    /// was opened outside it and must not be popped inside it.
    bases: Vec<usize>,
    frames: Vec<Frame>,
    root_visible: Rect,
    path: Vec<ClipId>,
    limits: Limits,
    /// Pushes that emitted an item: the pops owed (room is kept for them).
    owed: usize,
    /// Open [`FrameKind::Skipped`] frames: while there is one, nothing is
    /// emitted.
    muted: usize,
    /// The list is full: nothing more is emitted.
    stopped: bool,
    /// What was reported to the compat log (once each).
    reported: Vec<&'static str>,
}

impl Emitter {
    pub(crate) fn new(visible: Rect, capacity: usize) -> Emitter {
        Self::with_limits(visible, capacity, Limits::UNTRUSTED)
    }

    pub(crate) fn with_limits(visible: Rect, capacity: usize, limits: Limits) -> Emitter {
        Emitter {
            items: Vec::with_capacity(capacity.min(limits.items)),
            open: Vec::new(),
            bases: Vec::new(),
            frames: Vec::new(),
            root_visible: visible,
            path: Vec::new(),
            limits,
            owed: 0,
            muted: 0,
            stopped: false,
            reported: Vec::new(),
        }
    }

    /// The list reached its limit: whatever is emitted from here is left
    /// out, so the painter may stop walking.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Say once (per kind of limit) that something is left out of the list.
    fn report(&mut self, limit: &'static str) {
        if self.reported.contains(&limit) {
            return;
        }
        self.reported.push(limit);
        compat::report(
            CompatArea::Paint,
            "display list limit (content left out)",
            &format!(
                "{limit}: the page has more than a display list sent to the UI may hold ({} items, {} levels of nesting); what does not fit is not painted",
                self.limits.items, self.limits.nesting
            ),
        );
    }

    fn stop(&mut self, limit: &'static str) {
        self.stopped = true;
        self.report(limit);
    }

    /// Whether `item` (a push) is left out, with its content: the list is
    /// full or stopped, or inside something left out, or the item breaks a
    /// limit of its own. A push and its pop must both fit.
    fn skips(&mut self, item: &DisplayItem) -> bool {
        if self.stopped || self.muted > 0 {
            return true;
        }
        if let Some(what) = item.too_long() {
            self.report(what);
            return true;
        }
        if !item.is_finite() {
            self.report("non-finite numbers");
            return true;
        }
        if self.owed >= self.limits.nesting {
            self.report("nesting depth");
            return true;
        }
        if self.items.len() + self.owed + 2 > self.limits.items {
            self.stop("items");
            return true;
        }
        false
    }

    /// Emit the push `item` and open its frame, or open a skipped one.
    fn open_frame(&mut self, item: DisplayItem, kind: FrameKind, visible: Rect) {
        if self.skips(&item) {
            self.muted += 1;
            self.push_frame(FrameKind::Skipped, visible);
            return;
        }
        self.items.push(item);
        self.owed += 1;
        self.push_frame(kind, visible);
    }

    /// Emit the pop `item` of the innermost frame (nothing for a skipped
    /// one) and close the frame.
    fn close_frame(&mut self, item: DisplayItem) {
        if matches!(self.frames.last().map(|f| f.kind), Some(FrameKind::Skipped)) {
            self.frames.pop();
            self.muted = self.muted.saturating_sub(1);
            return;
        }
        self.items.push(item);
        self.owed = self.owed.saturating_sub(1);
        self.pop_frame();
    }

    /// No structural item is open (a fixed context may be emitted here).
    pub(crate) fn at_top_level(&self) -> bool {
        self.frames.is_empty()
    }

    /// How content emitted here relates to the viewport, for content that
    /// is fixed with regard to it (`background-attachment: fixed`, CSS
    /// Backgrounds 3 §2.5). Added for fixed backgrounds (background.rs).
    pub(crate) fn fixed_space(&self) -> FixedSpace {
        let mut space = FixedSpace::Page;
        for f in &self.frames {
            match f.kind {
                FrameKind::Clip(_) | FrameKind::Skipped => {}
                FrameKind::Context {
                    index, transform, ..
                } => {
                    if !transform.is_identity() {
                        return FixedSpace::Transformed;
                    }
                    // The compositor pins a fixed context only outside every
                    // other context, scroll frame and sticky frame; an
                    // untransformed context inside it keeps its space.
                    if space == FixedSpace::Page {
                        let fixed = matches!(self.items.get(index),
                            Some(DisplayItem::PushStackingContext(sc)) if sc.fixed);
                        space = if fixed {
                            FixedSpace::Viewport
                        } else {
                            FixedSpace::Nested
                        };
                    }
                }
                FrameKind::Scroll { .. } | FrameKind::Sticky { .. } => space = FixedSpace::Nested,
            }
        }
        space
    }

    /// Visible region in the current coordinate space.
    pub(crate) fn visible(&self) -> Rect {
        self.frames.last().map_or(self.root_visible, |f| f.visible)
    }

    fn union_bounds(&mut self, r: Rect) {
        if r.is_empty() || !r.is_finite() {
            return;
        }
        if let Some(top) = self.frames.last_mut() {
            top.acc = top.acc.union(&r);
        }
    }

    /// Emit a leaf item (dropped when it paints nothing or is non-finite,
    /// when it breaks a limit of its own, or when the list is full).
    pub(crate) fn leaf(&mut self, item: DisplayItem) {
        if self.stopped || self.muted > 0 {
            return;
        }
        let Some(b) = item.paint_bounds() else {
            return;
        };
        if !b.is_finite() || b.is_empty() {
            return;
        }
        if let Some(what) = item.too_long() {
            self.report(what);
            return;
        }
        if !item.is_finite() {
            self.report("non-finite numbers");
            return;
        }
        // Room is kept for the pops of what is open.
        if self.items.len() + self.owed + 1 > self.limits.items {
            self.stop("items");
            return;
        }
        self.union_bounds(b);
        self.items.push(item);
    }

    fn push_frame(&mut self, kind: FrameKind, visible: Rect) {
        self.frames.push(Frame {
            kind,
            acc: Rect::ZERO,
            visible,
        });
    }

    /// Pop the innermost frame and fold its bounds into the parent.
    fn pop_frame(&mut self) -> Option<Frame> {
        let f = self.frames.pop()?;
        let out = match f.kind {
            FrameKind::Clip(rect) => f.acc.intersection(&rect),
            FrameKind::Scroll { clip, offset } => {
                f.acc.translate(-offset.x, -offset.y).intersection(&clip)
            }
            FrameKind::Context {
                index,
                transform,
                outset,
            } => {
                if let Some(DisplayItem::PushStackingContext(sc)) = self.items.get_mut(index) {
                    sc.bounds = f.acc;
                }
                if f.acc.is_empty() {
                    None
                } else {
                    Some(transform.outer_rect(&f.acc.inflate(outset.0, outset.1)))
                }
            }
            FrameKind::Sticky { lo, hi } => {
                if f.acc.is_empty() {
                    None
                } else {
                    Some(Rect::from_points(
                        Point::new(f.acc.min_x() + lo.x, f.acc.min_y() + lo.y),
                        Point::new(f.acc.max_x() + hi.x, f.acc.max_y() + hi.y),
                    ))
                }
            }
            FrameKind::Skipped => None,
        };
        if let Some(r) = out {
            self.union_bounds(r);
        }
        Some(f)
    }

    pub(crate) fn push_clip(&mut self, rect: Rect, radii: CornerRadii) {
        let visible = self.visible();
        self.open_frame(
            DisplayItem::PushClip { rect, radii },
            FrameKind::Clip(rect),
            visible,
        );
    }

    pub(crate) fn pop_clip(&mut self) {
        self.close_frame(DisplayItem::PopClip);
    }

    /// Clip to a path until the matching [`Emitter::pop_clip`].
    pub(crate) fn push_clip_path(&mut self, path: ClipPath) {
        let visible = self.visible();
        let bounds = path.bounds;
        self.open_frame(
            DisplayItem::PushClipPath(path),
            FrameKind::Clip(bounds),
            visible,
        );
    }

    /// Clip to the glyph shapes of `runs` (`background-clip: text`) until
    /// the matching [`Emitter::pop_clip`]; `bounds` is their union.
    pub(crate) fn push_text_clip(&mut self, runs: Vec<GlyphRun>, bounds: Rect) {
        let visible = self.visible();
        self.open_frame(
            DisplayItem::PushTextClip { runs, bounds },
            FrameKind::Clip(bounds),
            visible,
        );
    }

    /// Open a sticky frame (CSS Position 3 §3.4). Its content can move
    /// anywhere that keeps the sticky box inside its containing block, so
    /// bounds and the visible region account for that range.
    pub(crate) fn push_sticky(&mut self, sf: StickyFrame) {
        let (c, r) = (sf.containing_rect, sf.sticky_rect);
        let lo = Point::new(
            (c.min_x() - r.min_x()).min(0.0),
            (c.min_y() - r.min_y()).min(0.0),
        );
        let hi = Point::new(
            (c.max_x() - r.max_x()).max(0.0),
            (c.max_y() - r.max_y()).max(0.0),
        );
        let v = self.visible();
        let visible = if v.is_finite() {
            Rect::from_points(
                Point::new(v.min_x() - hi.x, v.min_y() - hi.y),
                Point::new(v.max_x() - lo.x, v.max_y() - lo.y),
            )
        } else {
            v
        };
        self.open_frame(
            DisplayItem::PushStickyFrame(sf),
            FrameKind::Sticky { lo, hi },
            visible,
        );
    }

    pub(crate) fn pop_sticky(&mut self) {
        self.close_frame(DisplayItem::PopStickyFrame);
    }

    fn push_scroll(&mut self, id: ScrollId, clip: Rect, content_size: Size, offset: Point) {
        let visible = self.visible().translate(offset.x, offset.y);
        self.open_frame(
            DisplayItem::PushScrollFrame {
                id,
                clip,
                content_size,
                offset,
            },
            FrameKind::Scroll { clip, offset },
            visible,
        );
    }

    fn pop_scroll(&mut self) {
        self.close_frame(DisplayItem::PopScrollFrame);
    }

    /// Open a stacking context; `bounds` is filled in when it is popped.
    /// `fixed_viewport` is the visible region for fixed content.
    pub(crate) fn push_context(&mut self, sc: StackingContext, fixed_viewport: Option<Rect>) {
        let visible = match fixed_viewport {
            Some(v) => v,
            None => sc
                .transform
                .inverse()
                .map_or(self.visible(), |inv| inv.outer_rect(&self.visible())),
        };
        let index = self.items.len();
        let kind = FrameKind::Context {
            index,
            transform: sc.transform,
            outset: filter_outset(&sc.filters),
        };
        self.open_frame(DisplayItem::PushStackingContext(sc), kind, visible);
    }

    pub(crate) fn pop_context(&mut self) {
        self.close_frame(DisplayItem::PopStackingContext);
    }

    /// Enter a stacking context whose clip chain is the currently open one.
    pub(crate) fn enter_base(&mut self) {
        self.bases.push(self.open.len());
    }

    pub(crate) fn exit_base(&mut self) {
        self.bases.pop();
    }

    fn base(&self) -> usize {
        self.bases.last().copied().unwrap_or(0)
    }

    /// Make `target` the open clip chain, popping and pushing the
    /// difference (never below the current stacking context's base).
    pub(crate) fn set_clip(&mut self, target: ClipId, tree: &PaintTree<'_>) {
        if self.open.last().copied().unwrap_or(NO_CLIP) == target
            && (target != NO_CLIP || self.open.len() == self.base())
        {
            return;
        }
        // Path root → target.
        let mut path = std::mem::take(&mut self.path);
        path.clear();
        let mut cur = target;
        while let Some(node) = tree.clip(cur) {
            path.push(cur);
            cur = node.parent;
        }
        path.reverse();
        let base = self.base();
        let mut common = 0;
        while common < self.open.len() && common < path.len() && self.open[common] == path[common] {
            common += 1;
        }
        let common = common.max(base);
        while self.open.len() > common {
            if let Some(id) = self.open.pop() {
                match tree.clip(id).map(|c| c.kind) {
                    Some(ClipKind::Scroll { .. }) => self.pop_scroll(),
                    _ => self.pop_clip(),
                }
            }
        }
        for &id in path.iter().skip(common) {
            let Some(node) = tree.clip(id) else { break };
            match node.kind {
                ClipKind::Rect { rect, radii } => self.push_clip(rect, radii),
                ClipKind::Scroll {
                    id: sid,
                    clip,
                    content_size,
                    offset,
                } => self.push_scroll(sid, clip, content_size, offset),
            }
            self.open.push(id);
        }
        self.path = path;
    }

    /// Close everything (end of the list).
    pub(crate) fn finish(mut self, tree: &PaintTree<'_>) -> Vec<DisplayItem> {
        self.bases.clear();
        self.set_clip(NO_CLIP, tree);
        while let Some(f) = self.frames.last().copied() {
            match f.kind {
                FrameKind::Clip(_) => self.pop_clip(),
                FrameKind::Scroll { .. } => self.pop_scroll(),
                FrameKind::Context { .. } => self.pop_context(),
                FrameKind::Sticky { .. } => self.pop_sticky(),
                FrameKind::Skipped => self.close_frame(DisplayItem::PopClip),
            }
        }
        self.items
    }
}

#[cfg(test)]
mod tests {
    use ferrite_gfx::{Color, CompatLog};

    use super::*;
    use crate::display_list::{
        DisplayList, ExtendMode, FillRule, GradientStop, LinearGradient, MAX_FILTERS,
        MAX_PATH_VERBS, MAX_STOPS, MAX_TEXT_CLIP_GLYPHS, PathVerb,
    };
    use ferrite_gfx::GlyphId;

    fn view() -> Rect {
        Rect::new(0.0, 0.0, 100.0, 100.0)
    }

    fn fill(i: usize) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(i as f32 % 50.0, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        }
    }

    fn context(id: u64) -> StackingContext {
        StackingContext {
            bounds: Rect::ZERO,
            transform: Transform2D::IDENTITY,
            opacity: 0.5,
            blend_mode: crate::display_list::BlendMode::Normal,
            filters: vec![],
            id,
            fixed: false,
            isolate: false,
        }
    }

    /// The list `em` emitted, closed the way the painter closes it: every
    /// frame still open is popped.
    fn finished(mut em: Emitter) -> DisplayList {
        while let Some(f) = em.frames.last().copied() {
            match f.kind {
                FrameKind::Clip(_) | FrameKind::Skipped => em.pop_clip(),
                FrameKind::Scroll { .. } => em.pop_scroll(),
                FrameKind::Context { .. } => em.pop_context(),
                FrameKind::Sticky { .. } => em.pop_sticky(),
            }
        }
        let mut list = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
        list.items = em.items;
        list
    }

    fn limited(items: usize, nesting: usize) -> Emitter {
        Emitter::with_limits(view(), 0, Limits { items, nesting })
    }

    fn entries(log: &CompatLog) -> Vec<(String, u64)> {
        log.entries()
            .iter()
            .map(|e| (e.feature.to_string(), e.count))
            .collect()
    }

    #[test]
    fn the_limits_are_those_of_validate_untrusted() {
        assert_eq!(Limits::UNTRUSTED.items, MAX_ITEMS);
        assert_eq!(Limits::UNTRUSTED.nesting, MAX_NESTING);
    }

    #[test]
    fn a_page_longer_than_the_limit_is_cut_and_still_accepted() {
        let log = CompatLog::new();
        let list = log.scope(None, || {
            let mut em = limited(100, 2048);
            em.push_clip(view(), CornerRadii::ZERO);
            em.push_context(context(1), None);
            for i in 0..1000 {
                em.leaf(fill(i));
            }
            // Structure after the limit is left out with its content.
            em.push_clip(view(), CornerRadii::uniform(4.0));
            em.leaf(fill(1));
            em.pop_clip();
            em.pop_context();
            em.pop_clip();
            assert!(em.is_stopped());
            finished(em)
        });
        assert_eq!(list.items.len(), 100, "the list is as long as the limit");
        assert_eq!(list.validate(), Ok(()));
        assert!(matches!(list.items.last(), Some(DisplayItem::PopClip)));
        assert_eq!(
            entries(&log),
            vec![("display list limit (content left out)".to_string(), 1)],
            "reported once"
        );
    }

    #[test]
    fn nesting_beyond_the_limit_is_left_out_and_the_rest_goes_on() {
        let log = CompatLog::new();
        let list = log.scope(None, || {
            let mut em = limited(10_000, 8);
            for _ in 0..20 {
                em.push_clip(view(), CornerRadii::ZERO);
                em.leaf(fill(0));
            }
            for _ in 0..20 {
                em.pop_clip();
            }
            // After the deep part the page goes on at the top level.
            em.leaf(fill(2));
            assert!(!em.is_stopped());
            finished(em)
        });
        let depth = list
            .items
            .iter()
            .scan((0usize, 0usize), |(d, max), i| {
                match i {
                    DisplayItem::PushClip { .. } => *d += 1,
                    DisplayItem::PopClip => *d -= 1,
                    _ => {}
                }
                *max = (*max).max(*d);
                Some(*max)
            })
            .last();
        assert_eq!(depth, Some(8));
        assert_eq!(list.validate(), Ok(()));
        assert!(
            matches!(list.items.last(), Some(DisplayItem::Rect { .. })),
            "the leaf after the deep part is there"
        );
        assert_eq!(entries(&log).len(), 1);
    }

    #[test]
    fn what_breaks_a_limit_of_its_own_is_left_out_and_reported() {
        let log = CompatLog::new();
        let list = log.scope(None, || {
            let mut em = Emitter::new(view(), 0);
            let stop = |o: f32| GradientStop {
                offset: o,
                color: Color::BLACK,
            };
            em.leaf(DisplayItem::LinearGradient(LinearGradient {
                rect: view(),
                radii: CornerRadii::ZERO,
                start: Point::ZERO,
                end: Point::new(10.0, 10.0),
                stops: vec![stop(0.0); MAX_STOPS + 1],
                extend: ExtendMode::Clamp,
            }));
            // A clip path with too many verbs: it and its content.
            em.push_clip_path(ClipPath {
                verbs: vec![PathVerb::MoveTo(Point::ZERO); MAX_PATH_VERBS + 1],
                fill_rule: FillRule::NonZero,
                bounds: view(),
            });
            em.leaf(fill(1));
            em.pop_clip();
            // A text clip with too many glyphs.
            let run = GlyphRun {
                font: ferrite_gfx::FontId(0),
                size: 10.0,
                color: Color::BLACK,
                glyphs: vec![
                    crate::display_list::Glyph {
                        id: GlyphId(1),
                        origin: Point::ZERO,
                    };
                    MAX_TEXT_CLIP_GLYPHS + 1
                ],
                bounds: view(),
                is_color: false,
            };
            em.push_text_clip(vec![run], view());
            em.leaf(fill(2));
            em.pop_clip();
            // A context with too many filters.
            let mut sc = context(2);
            sc.filters = vec![Filter::Blur(1.0); MAX_FILTERS + 1];
            em.push_context(sc, None);
            em.leaf(fill(3));
            em.pop_context();
            // Non-finite numbers, in a leaf and in a push.
            em.leaf(DisplayItem::Rect {
                rect: Rect::new(0.0, 0.0, 10.0, 10.0),
                radii: CornerRadii::ZERO,
                color: Color::new(f32::NAN, 0.0, 0.0, 1.0),
            });
            let mut sc = context(3);
            sc.opacity = f32::NAN;
            em.push_context(sc, None);
            em.leaf(fill(4));
            em.pop_context();
            // And what is fine goes on.
            em.leaf(fill(5));
            finished(em)
        });
        assert_eq!(list.items.len(), 1, "only the last fill: {:?}", list.items);
        assert_eq!(list.validate_untrusted(), Ok(()));
        let reported = entries(&log);
        assert_eq!(reported.len(), 1, "{reported:?}");
        // One report per kind of limit (the non-finite leaf and push are
        // one kind), all under one feature name.
        assert_eq!(reported[0].1, 5, "{reported:?}");
        let details = log.entries()[0].detail.to_string();
        assert!(details.contains("gradient stops"), "{details}");
    }

    #[test]
    fn a_list_as_deep_as_the_limit_is_accepted_by_validate_untrusted() {
        let mut em = Emitter::new(view(), 0);
        for _ in 0..3000 {
            em.push_context(context(1), None);
            em.leaf(fill(0));
        }
        let list = finished(em);
        assert_eq!(list.validate_untrusted(), Ok(()));
        // 2,048 contexts, the leaf of each that fits, and 2,048 pops.
        assert_eq!(list.items.len(), 3 * MAX_NESTING, "{}", list.items.len());
    }
}
