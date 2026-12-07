//! Low-level display-list emission: balanced push/pop items, the open clip
//! chain, conservative bounds for stacking contexts, and the visible region
//! in the current coordinate space.

use ferrite_gfx::{CornerRadii, Point, Rect, Size, Transform2D};

use crate::display_list::{
    ClipPath, DisplayItem, Filter, GlyphRun, ScrollId, StackingContext, StickyFrame,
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
}

impl Emitter {
    pub(crate) fn new(visible: Rect, capacity: usize) -> Emitter {
        Emitter {
            items: Vec::with_capacity(capacity),
            open: Vec::new(),
            bases: Vec::new(),
            frames: Vec::new(),
            root_visible: visible,
            path: Vec::new(),
        }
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
                FrameKind::Clip(_) => {}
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

    /// Emit a leaf item (dropped when it paints nothing or is non-finite).
    pub(crate) fn leaf(&mut self, item: DisplayItem) {
        let Some(b) = item.paint_bounds() else {
            return;
        };
        if !b.is_finite() || b.is_empty() {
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
        };
        if let Some(r) = out {
            self.union_bounds(r);
        }
        Some(f)
    }

    pub(crate) fn push_clip(&mut self, rect: Rect, radii: CornerRadii) {
        let visible = self.visible();
        self.items.push(DisplayItem::PushClip { rect, radii });
        self.push_frame(FrameKind::Clip(rect), visible);
    }

    pub(crate) fn pop_clip(&mut self) {
        self.items.push(DisplayItem::PopClip);
        self.pop_frame();
    }

    /// Clip to a path until the matching [`Emitter::pop_clip`].
    pub(crate) fn push_clip_path(&mut self, path: ClipPath) {
        let visible = self.visible();
        let bounds = path.bounds;
        self.items.push(DisplayItem::PushClipPath(path));
        self.push_frame(FrameKind::Clip(bounds), visible);
    }

    /// Clip to the glyph shapes of `runs` (`background-clip: text`) until
    /// the matching [`Emitter::pop_clip`]; `bounds` is their union.
    pub(crate) fn push_text_clip(&mut self, runs: Vec<GlyphRun>, bounds: Rect) {
        let visible = self.visible();
        self.items.push(DisplayItem::PushTextClip { runs, bounds });
        self.push_frame(FrameKind::Clip(bounds), visible);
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
        self.items.push(DisplayItem::PushStickyFrame(sf));
        self.push_frame(FrameKind::Sticky { lo, hi }, visible);
    }

    pub(crate) fn pop_sticky(&mut self) {
        self.items.push(DisplayItem::PopStickyFrame);
        self.pop_frame();
    }

    fn push_scroll(&mut self, id: ScrollId, clip: Rect, content_size: Size, offset: Point) {
        let visible = self.visible().translate(offset.x, offset.y);
        self.items.push(DisplayItem::PushScrollFrame {
            id,
            clip,
            content_size,
            offset,
        });
        self.push_frame(FrameKind::Scroll { clip, offset }, visible);
    }

    fn pop_scroll(&mut self) {
        self.items.push(DisplayItem::PopScrollFrame);
        self.pop_frame();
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
        self.items.push(DisplayItem::PushStackingContext(sc));
        self.push_frame(kind, visible);
    }

    pub(crate) fn pop_context(&mut self) {
        self.items.push(DisplayItem::PopStackingContext);
        self.pop_frame();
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
            }
        }
        self.items
    }
}
