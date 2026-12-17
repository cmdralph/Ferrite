//! Blend modes on backends without them (`mix-blend-mode`, CSS
//! Compositing 1 §3.4.1): the fallback layer of a stacking context with a
//! blend mode must hold the backdrop it blends with, not just its own
//! content.
//!
//! "An element that has blending applied, must blend with all the
//! underlying content of the stacking context that that element belongs
//! to" (§3.2), and in CSS that content is everything painted earlier in the
//! nearest isolated group (§3.2: "Everything in CSS that creates a
//! stacking context must be considered an 'isolated' group"; the display
//! list marks the ones that matter with `isolate`, and the driver opens a
//! compositing group for them and for opacity and filters), or the root.
//! A layer rasterized from the context alone blends with transparency,
//! which leaves it unblended (`multiply` over a page shows its own colors).
//!
//! [`backdrop_range`] builds the range such a layer is rasterized from:
//! what the current group painted before the context and overlaps its
//! extent (sticky content where it is stuck this frame, fixed content where
//! the viewport is), the stacking, clip and scroll frames still open
//! around it, the context itself, and pops for those frames, all in the
//! group's space.
//! The layer then holds the blended result over its backdrop and is drawn
//! over the natively painted backdrop, which it covers where that is
//! opaque (exact) and adds to where it is translucent (an approximation
//! only at partly transparent backdrop pixels).

use ferrite_gfx::{Color, CornerRadii, Rect, Transform2D};
use ferrite_paint::{BlendMode, DisplayItem, StackingContext};

use super::sticky::{OpenScroll, StickyEnv};
use super::{Space, Structure, context_extent};

/// A compositing group open in the walk: where its content starts and the
/// space it is drawn in.
#[derive(Clone, Copy)]
pub(super) struct Group {
    /// Index of the group's first content item.
    pub first: usize,
    /// The group's inner space.
    pub space: Space,
    /// Scroll frames open around the group (a prefix of the walk's stack).
    pub scrolls: usize,
    /// The page itself: its backdrop starts with the clear color.
    pub root: bool,
}

/// The translation from `outer` (local) coordinates to `group`'s, when
/// that is all that separates them (scroll frames, sticky frames and
/// translations); `None` for scales, rotations and skews, which keep the
/// context-only layer.
pub(super) fn to_group(outer: &Space, group: &Space) -> Option<Transform2D> {
    let rel = outer.to_root.then(&group.to_root.inverse()?);
    let near = |v: f32, want: f32| (v - want).abs() <= 1e-5;
    let translation = near(rel.a, 1.0) && near(rel.b, 0.0) && near(rel.c, 0.0) && near(rel.d, 1.0);
    (translation && rel.e.is_finite() && rel.f.is_finite())
        .then(|| Transform2D::translation(rel.e, rel.f))
}

/// The pop matching `push`.
fn pop_for(push: &DisplayItem) -> Option<DisplayItem> {
    Some(match push {
        DisplayItem::PushClip { .. }
        | DisplayItem::PushClipPath(_)
        | DisplayItem::PushTextClip { .. } => DisplayItem::PopClip,
        DisplayItem::PushStackingContext(_) => DisplayItem::PopStackingContext,
        DisplayItem::PushScrollFrame { .. } => DisplayItem::PopScrollFrame,
        DisplayItem::PushStickyFrame(_) => DisplayItem::PopStickyFrame,
        _ => return None,
    })
}

/// A frame entered while collecting the backdrop.
struct Level {
    /// Local → group space, at this frame's scroll and sticky offsets.
    to_group: Transform2D,
    /// A frame around the context (closed after it), not one that closes
    /// before it.
    around: bool,
    /// A scroll frame: an entry of the open-scroll stack.
    scroll: bool,
    /// A stacking context, scroll frame or sticky frame (top-level fixed
    /// contexts are only the ones outside of these).
    context: bool,
    /// The pop that closes it.
    close: DisplayItem,
    /// Length of the output before its push: an earlier frame that kept
    /// nothing is dropped whole, so a sticky frame elsewhere on the page
    /// does not change the layer (and force a new raster) as it moves.
    start: usize,
}

/// The items to rasterize for the blending stacking context `items[i]`
/// (whose range ends at `end`, its pop) as a layer in `group`'s space:
/// `extent` is the context's extent in that space, `clear` the frame's
/// clear color, `env` the sticky environment outside the group (with the
/// UI's scroll offsets). `None` when the backdrop cannot be expressed in
/// the group's space (the context sits in a top-level fixed context, which
/// the layer driver would not pin to the viewport).
///
/// Whole earlier subtrees are kept or dropped by their static extent;
/// sticky frames, whose content moves, are entered at their current
/// offset and their content is filtered item by item.
#[allow(clippy::too_many_arguments)]
pub(super) fn backdrop_range(
    items: &[DisplayItem],
    structure: &Structure,
    i: usize,
    end: usize,
    group: &Group,
    extent: &Rect,
    clear: Color,
    env: &StickyEnv<'_>,
) -> Option<Vec<DisplayItem>> {
    let mut out = Vec::new();
    if group.root && !clear.is_transparent() {
        out.push(DisplayItem::Rect {
            rect: *extent,
            radii: CornerRadii::ZERO,
            color: clear,
        });
    }
    let overlaps = |t: &Transform2D, r: &Rect| {
        t.outer_rect(r)
            .intersection(extent)
            .is_some_and(|x| !x.is_empty())
    };
    let mut levels: Vec<Level> = Vec::new();
    // Stacking contexts and scroll frames among `levels` (kept as a count:
    // counting them at every item made a deeply nested list cubic).
    let mut contexts = 0usize;
    // Scroll frames entered (sticky frames inside measure against them).
    let mut inner: Vec<OpenScroll> = Vec::new();
    let mut j = group.first;
    while j < i {
        let Some(item) = items.get(j) else {
            break;
        };
        let here = levels.last().map_or(Transform2D::IDENTITY, |l| l.to_group);
        let Some(close) = pop_for(item) else {
            match item {
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
                    // Closes an entered sticky frame (or whatever is
                    // innermost, as in the walk); frames around the context
                    // close after it, so a pop reaching one is stray.
                    if levels.last().is_some_and(|l| !l.around)
                        && let Some(level) = levels.pop()
                    {
                        if level.scroll {
                            inner.pop();
                        }
                        if level.context {
                            contexts = contexts.saturating_sub(1);
                        }
                        if out.len() > level.start + 1 {
                            out.push(item.clone());
                        } else {
                            out.truncate(level.start);
                        }
                    }
                }
                leaf => {
                    if leaf.paint_bounds().is_some_and(|b| overlaps(&here, &b)) {
                        out.push(leaf.clone());
                    }
                }
            }
            j += 1;
            continue;
        };
        let top_fixed = group.root
            && contexts == 0
            && matches!(item, DisplayItem::PushStackingContext(sc) if sc.fixed);
        let stop = structure.pops.get(j).copied().unwrap_or(items.len());
        let around = stop > i;
        if around && top_fixed {
            return None;
        }
        // A whole subtree painted before the context with a static extent:
        // kept when that can reach the context. Top-level fixed content is
        // placed against the viewport (CSS Position 3 §2.3), which the
        // layer driver does not do: it is moved to where the viewport is.
        let reach = match item {
            DisplayItem::PushStackingContext(sc) => {
                Some(context_extent(sc, structure.info(j).shift))
            }
            DisplayItem::PushClip { rect, .. } => Some(*rect),
            DisplayItem::PushClipPath(path) => Some(path.bounds),
            DisplayItem::PushTextClip { bounds, .. } => Some(*bounds),
            DisplayItem::PushScrollFrame { clip, .. } => Some(*clip),
            _ => None,
        };
        if !around && let Some(reach) = reach {
            let last = stop.min(items.len().saturating_sub(1));
            let pin = Transform2D::translation(env.root_scroll.x, env.root_scroll.y);
            let place = if top_fixed { pin.then(&here) } else { here };
            if overlaps(&place, &reach)
                && let Some(subtree) = items.get(j..=last)
            {
                if top_fixed {
                    out.push(DisplayItem::PushStackingContext(StackingContext {
                        bounds: reach,
                        transform: pin,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        filters: Vec::new(),
                        id: match item {
                            DisplayItem::PushStackingContext(sc) => sc.id,
                            _ => 0,
                        },
                        isolate: false,
                        fixed: false,
                    }));
                }
                out.extend(subtree.iter().cloned());
                if top_fixed {
                    out.push(DisplayItem::PopStackingContext);
                }
            }
            j = last.saturating_add(1).max(j + 1);
            continue;
        }
        // Enter: a frame around the context, or an earlier sticky frame.
        let (local, scroll) = match item {
            DisplayItem::PushStackingContext(sc) => (sc.transform, false),
            DisplayItem::PushScrollFrame {
                id, clip, offset, ..
            } => {
                let off = env.overrides.get(id).copied().unwrap_or(*offset);
                inner.push(OpenScroll {
                    id: *id,
                    offset: off,
                    clip: *clip,
                });
                (Transform2D::translation(-off.x, -off.y), true)
            }
            DisplayItem::PushStickyFrame(sf) => {
                let shift = env.offset(sf, &inner);
                (Transform2D::translation(shift.x, shift.y), false)
            }
            _ => (Transform2D::IDENTITY, false),
        };
        let is_context = !matches!(
            item,
            DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. }
        );
        contexts += usize::from(is_context);
        levels.push(Level {
            to_group: local.then(&here),
            around,
            scroll,
            context: is_context,
            close,
            start: out.len(),
        });
        out.push(item.clone());
        j += 1;
    }
    let last = end.min(items.len().saturating_sub(1));
    out.extend(items.get(i..=last)?.iter().cloned());
    // Close the frames still open, innermost first: the ones around the
    // context (and unclosed earlier ones, which a balanced list lacks).
    out.extend(levels.into_iter().rev().map(|l| l.close));
    Some(out)
}
