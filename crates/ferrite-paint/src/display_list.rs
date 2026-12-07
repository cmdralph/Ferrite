//! The display list: a flat, GPUI-independent, serializable sequence of paint
//! commands produced by the engine and consumed by a compositor backend.
//!
//! Structure is expressed with balanced push/pop items (clips, stacking
//! contexts, scroll frames). A flat list is cheap to build, cheap to diff
//! (see [`DisplayList::diff_bounds`]) and can cross a process boundary as
//! plain data once tabs move out of process.
//!
//! All coordinates are CSS px in the coordinate space established by the
//! enclosing stacking contexts / scroll frames (the root space is the page
//! canvas: (0,0) is the top-left of the initial containing block).

use std::collections::BTreeMap;
use std::sync::Arc;

use ferrite_gfx::{Color, CornerRadii, FontId, GlyphId, Point, Rect, SideOffsets, Transform2D};
use serde::{Deserialize, Serialize};

pub use ferrite_gfx::image::{ImageData, ImageKey};

/// Identifies a scroll frame across frames so the compositor can keep cached
/// scroll layers and apply scroll offsets without a new display list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScrollId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BorderStyle {
    #[default]
    None,
    Hidden,
    Solid,
    Dotted,
    Dashed,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    pub fn is_visible(self) -> bool {
        !matches!(self, BorderStyle::None | BorderStyle::Hidden)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BorderSide {
    pub width: f32,
    pub color: Color,
    pub style: BorderStyle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Border {
    /// Border box.
    pub rect: Rect,
    pub radii: CornerRadii,
    pub top: BorderSide,
    pub right: BorderSide,
    pub bottom: BorderSide,
    pub left: BorderSide,
}

impl Border {
    pub fn widths(&self) -> SideOffsets {
        SideOffsets::new(
            self.top.width,
            self.right.width,
            self.bottom.width,
            self.left.width,
        )
    }

    pub fn sides(&self) -> [&BorderSide; 4] {
        [&self.top, &self.right, &self.bottom, &self.left]
    }

    /// All four sides solid, same width and same color.
    pub fn is_uniform_solid(&self) -> bool {
        let t = &self.top;
        self.sides()
            .iter()
            .all(|s| s.style == BorderStyle::Solid && s.width == t.width && s.color == t.color)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradientStop {
    /// Position along the gradient line in `0.0..=1.0` (already resolved & monotonic).
    pub offset: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtendMode {
    #[default]
    Clamp,
    Repeat,
}

/// Linear gradient over `rect`; `start`/`end` are absolute points of the gradient line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinearGradient {
    pub rect: Rect,
    pub radii: CornerRadii,
    pub start: Point,
    pub end: Point,
    pub stops: Vec<GradientStop>,
    pub extend: ExtendMode,
}

/// Elliptical radial gradient (CSS Images 3 §3.2) over `rect`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadialGradient {
    pub rect: Rect,
    pub radii: CornerRadii,
    pub center: Point,
    /// Ending-shape radii (horizontal, vertical).
    pub radius_x: f32,
    pub radius_y: f32,
    pub stops: Vec<GradientStop>,
    pub extend: ExtendMode,
}

/// Conic gradient (CSS Images 4 §3.3) over `rect`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConicGradient {
    pub rect: Rect,
    pub radii: CornerRadii,
    pub center: Point,
    /// Start angle in radians, clockwise from "up".
    pub angle: f32,
    pub stops: Vec<GradientStop>,
    pub extend: ExtendMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoxShadow {
    /// Outer shadows: the element's border box (the shadow is painted only
    /// *outside* it). Inset shadows: the element's padding box (the shadow is
    /// painted only *inside* it). CSS Backgrounds 3 §7.1.
    pub rect: Rect,
    /// Radii of `rect` (outer: border radii; inset: inner/padding radii).
    pub radii: CornerRadii,
    pub offset: Point,
    pub blur_radius: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Glyph {
    pub id: GlyphId,
    /// Baseline origin of the glyph, absolute in the current coordinate space.
    pub origin: Point,
}

/// A run of glyphs sharing one face, size and color.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlyphRun {
    pub font: FontId,
    /// Font size in CSS px.
    pub size: f32,
    pub color: Color,
    pub glyphs: Vec<Glyph>,
    /// Ink-ish bounds used for culling and damage (line box slice of this run).
    pub bounds: Rect,
    /// Color (emoji) glyphs: drawn as images, not tinted.
    pub is_color: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageRendering {
    #[default]
    Auto,
    Smooth,
    Pixelated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Filter {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    DropShadow {
        offset: Point,
        blur: f32,
        color: Color,
    },
}

/// Parameters of a stacking context / compositing group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackingContext {
    /// Bounds of the content in the context's *local* space (for culling and layers).
    pub bounds: Rect,
    /// Maps local space into the parent space. Identity when not transformed.
    pub transform: Transform2D,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub filters: Vec<Filter>,
    /// Stable identity for layer caching (e.g. derived from the DOM node id).
    pub id: u64,
    /// `isolation: isolate` (CSS Compositing 1 §3.4.1): the context is
    /// composited as a group even when it is otherwise pass-through, so
    /// blend modes inside it do not reach content behind it.
    #[serde(default)]
    pub isolate: bool,
    /// Fixed-position content (CSS Position 3 §2.3): positioned against the
    /// viewport, so the compositor does not move it with the root scroll
    /// offset. Only meaningful on a top-level context (nested inside other
    /// stacking contexts, scroll frames or sticky frames it is ignored).
    /// Clips may be open around it: they stay where they are in page
    /// space, which is how `background-attachment: fixed` (CSS Backgrounds
    /// 3 §2.5) clips viewport-fixed tiles to a painting area that scrolls.
    #[serde(default)]
    pub fixed: bool,
}

impl StackingContext {
    /// True when painting the children directly would be equivalent to the group.
    pub fn is_passthrough(&self) -> bool {
        !self.isolate
            && self.opacity >= 1.0
            && self.blend_mode == BlendMode::Normal
            && self.filters.is_empty()
            && self.transform.is_identity()
    }
}

/// Fill rule of a clip path (SVG 2 `fill-rule`, CSS Masking 1 §5.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// One path segment, in the coordinate space of the item that uses it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum PathVerb {
    MoveTo(Point),
    LineTo(Point),
    QuadTo(Point, Point),
    CubicTo(Point, Point, Point),
    Close,
}

/// A clip region bounded by a path: `clip-path` basic shapes and `path()`
/// (CSS Masking 1 §5, CSS Shapes 1 §3), already resolved against the
/// reference box.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipPath {
    pub verbs: Vec<PathVerb>,
    pub fill_rule: FillRule,
    /// Conservative bounds of the path (for culling and layer sizing).
    pub bounds: Rect,
}

/// `position: sticky` (CSS Position 3 §3.4). The compositor offsets the
/// frame's content each frame from the current scroll position, so sticky
/// boxes stay put while scrolling without a new display list.
///
/// All rects are in the coordinate space of the `PushStickyFrame` item at
/// a scroll offset of zero for the scroll container named by `scroll`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickyFrame {
    /// Stable identity (e.g. derived from the DOM node id).
    pub id: u64,
    /// The nearest ancestor scroll container whose scroll offset drives
    /// the frame; `None` for the root viewport.
    pub scroll: Option<ScrollId>,
    /// The scrollport the insets are measured from: the scroll container's
    /// padding box; `None` for the root viewport (`FrameParams::viewport`
    /// at the origin).
    pub scrollport: Option<Rect>,
    /// The sticky box's border box at its laid-out (relative) position.
    pub sticky_rect: Rect,
    /// The containing block's content box: the sticky box never leaves it.
    pub containing_rect: Rect,
    /// `top`, `right`, `bottom`, `left` insets; `None` for `auto`.
    pub insets: [Option<f32>; 4],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DisplayItem {
    /// Solid fill of a (possibly rounded) rectangle.
    Rect {
        rect: Rect,
        radii: CornerRadii,
        color: Color,
    },
    Border(Border),
    LinearGradient(LinearGradient),
    RadialGradient(RadialGradient),
    ConicGradient(ConicGradient),
    BoxShadow(BoxShadow),
    Text(GlyphRun),
    Image {
        /// Destination rectangle (the image is scaled to fill it).
        rect: Rect,
        /// Clip applied to the destination (e.g. content box for object-fit, rounded corners).
        clip: Rect,
        radii: CornerRadii,
        image: ImageKey,
        rendering: ImageRendering,
    },
    /// Intersect the clip with `rect` (rounded by `radii`) until the matching `PopClip`.
    PushClip {
        rect: Rect,
        radii: CornerRadii,
    },
    /// Intersect the clip with a path until the matching `PopClip`.
    PushClipPath(ClipPath),
    /// Intersect the clip with the glyph coverage of `runs` (their
    /// anti-aliased glyph shapes, as [`DisplayItem::Text`] would draw them,
    /// ignoring their colors) until the matching `PopClip`:
    /// `background-clip: text` (CSS Backgrounds 4 §2.1). `bounds` is the
    /// union of the runs' bounds (culling and layer sizing); nothing outside
    /// it is visible.
    PushTextClip {
        runs: Vec<GlyphRun>,
        bounds: Rect,
    },
    PopClip,
    PushStackingContext(StackingContext),
    PopStackingContext,
    /// Clip to `clip` and translate children by `-offset`; children use the
    /// scrolled content space. `content_size` is the scrollable overflow size.
    PushScrollFrame {
        id: ScrollId,
        clip: Rect,
        content_size: ferrite_gfx::Size,
        offset: Point,
    },
    PopScrollFrame,
    /// Offset the content by the sticky-position offset for the current
    /// scroll position until the matching `PopStickyFrame`.
    PushStickyFrame(StickyFrame),
    PopStickyFrame,
}

impl DisplayItem {
    /// Conservative bounds of what this item paints, in its own coordinate space.
    /// `None` for structural items.
    pub fn paint_bounds(&self) -> Option<Rect> {
        Some(match self {
            DisplayItem::Rect { rect, .. } => *rect,
            DisplayItem::Border(b) => b.rect,
            DisplayItem::LinearGradient(g) => g.rect,
            DisplayItem::RadialGradient(g) => g.rect,
            DisplayItem::ConicGradient(g) => g.rect,
            DisplayItem::BoxShadow(s) => {
                if s.inset {
                    s.rect
                } else {
                    let grow = s.blur_radius.max(0.0) + s.spread.max(0.0);
                    s.rect.translate(s.offset.x, s.offset.y).inflate(grow, grow)
                }
            }
            DisplayItem::Text(run) => run.bounds,
            DisplayItem::Image { rect, clip, .. } => rect.intersection(clip).unwrap_or(Rect::ZERO),
            DisplayItem::PushClip { .. }
            | DisplayItem::PushClipPath(_)
            | DisplayItem::PushTextClip { .. }
            | DisplayItem::PopClip
            | DisplayItem::PushStackingContext(_)
            | DisplayItem::PopStackingContext
            | DisplayItem::PushScrollFrame { .. }
            | DisplayItem::PopScrollFrame
            | DisplayItem::PushStickyFrame(_)
            | DisplayItem::PopStickyFrame => return None,
        })
    }
}

/// A complete frame's worth of paint commands for one document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayList {
    pub items: Vec<DisplayItem>,
    /// Size of the page canvas (scrollable overflow of the root).
    pub canvas_size: ferrite_gfx::Size,
    /// Background color of the canvas (CSS 2.1 §14.2 root background propagation).
    pub canvas_color: Color,
    /// Decoded images referenced by `Image` items. Shared, cheap to clone.
    #[serde(skip)]
    pub images: BTreeMap<ImageKey, Arc<ImageData>>,
}

/// Errors from [`DisplayList::validate`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("unbalanced {0} at item {1}")]
    Unbalanced(&'static str, usize),
    #[error("{0} push(es) never popped")]
    Unclosed(usize),
    #[error("image key {0:?} at item {1} missing from the image table")]
    MissingImage(ImageKey, usize),
    #[error("non-finite geometry at item {0}")]
    NonFinite(usize),
}

impl DisplayList {
    pub fn new(canvas_size: ferrite_gfx::Size, canvas_color: Color) -> Self {
        Self {
            items: Vec::new(),
            canvas_size,
            canvas_color,
            images: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
    }

    /// Check push/pop balance, image references and geometry. Compositors must
    /// still be robust to invalid lists; this is for tests and debug asserts.
    pub fn validate(&self) -> Result<(), ValidationError> {
        #[derive(PartialEq)]
        enum Open {
            Clip,
            Stacking,
            Scroll,
            Sticky,
        }
        let mut stack = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if let Some(b) = item.paint_bounds()
                && !b.is_finite()
            {
                return Err(ValidationError::NonFinite(i));
            }
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. } => stack.push(Open::Clip),
                DisplayItem::PushStickyFrame(_) => stack.push(Open::Sticky),
                DisplayItem::PopStickyFrame => {
                    if stack.pop() != Some(Open::Sticky) {
                        return Err(ValidationError::Unbalanced("PopStickyFrame", i));
                    }
                }
                DisplayItem::PushStackingContext(_) => stack.push(Open::Stacking),
                DisplayItem::PushScrollFrame { .. } => stack.push(Open::Scroll),
                DisplayItem::PopClip => {
                    if stack.pop() != Some(Open::Clip) {
                        return Err(ValidationError::Unbalanced("PopClip", i));
                    }
                }
                DisplayItem::PopStackingContext => {
                    if stack.pop() != Some(Open::Stacking) {
                        return Err(ValidationError::Unbalanced("PopStackingContext", i));
                    }
                }
                DisplayItem::PopScrollFrame => {
                    if stack.pop() != Some(Open::Scroll) {
                        return Err(ValidationError::Unbalanced("PopScrollFrame", i));
                    }
                }
                DisplayItem::Image { image, .. } if !self.images.contains_key(image) => {
                    return Err(ValidationError::MissingImage(*image, i));
                }
                _ => {}
            }
        }
        if stack.is_empty() {
            Ok(())
        } else {
            Err(ValidationError::Unclosed(stack.len()))
        }
    }

    /// Conservative damage between two lists: the union of root-space bounds
    /// of items that differ. Returns `None` when the lists are identical.
    /// (Item-level diffing; per-layer diffing lives in the compositor.)
    pub fn diff_bounds(&self, other: &DisplayList) -> Option<Rect> {
        if self.canvas_color != other.canvas_color || self.canvas_size != other.canvas_size {
            let r = Rect {
                origin: Point::ZERO,
                size: self.canvas_size,
            };
            return Some(r.union(&Rect {
                origin: Point::ZERO,
                size: other.canvas_size,
            }));
        }
        // Any structural difference means coordinate spaces may differ, so we
        // only do item-wise comparison while structure matches; on the first
        // structural mismatch, damage everything.
        let full = || {
            Some(Rect {
                origin: Point::ZERO,
                size: self.canvas_size,
            })
        };
        if self.items.len() != other.items.len() {
            return full();
        }
        let mut damage: Option<Rect> = None;
        let mut depth_structural = 0usize;
        for (a, b) in self.items.iter().zip(&other.items) {
            if a == b {
                if matches!(
                    a,
                    DisplayItem::PushStackingContext(_) | DisplayItem::PushScrollFrame { .. }
                ) {
                    depth_structural += 1;
                } else if matches!(
                    a,
                    DisplayItem::PopStackingContext | DisplayItem::PopScrollFrame
                ) {
                    depth_structural = depth_structural.saturating_sub(1);
                }
                continue;
            }
            match (a.paint_bounds(), b.paint_bounds()) {
                (Some(ra), Some(rb)) if depth_structural == 0 => {
                    let u = ra.union(&rb);
                    damage = Some(damage.map_or(u, |d| d.union(&u)));
                }
                _ => return full(),
            }
        }
        damage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_item(x: f32, c: Color) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(x, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            color: c,
        }
    }

    #[test]
    fn validate_balance() {
        let mut dl = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
        dl.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 50.0, 50.0),
            radii: CornerRadii::ZERO,
        });
        dl.push(rect_item(0.0, Color::BLACK));
        assert_eq!(dl.validate(), Err(ValidationError::Unclosed(1)));
        dl.push(DisplayItem::PopClip);
        assert_eq!(dl.validate(), Ok(()));
        dl.push(DisplayItem::PopClip);
        assert!(matches!(
            dl.validate(),
            Err(ValidationError::Unbalanced("PopClip", 3))
        ));
    }

    #[test]
    fn diff_detects_changed_item() {
        let mut a = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
        a.push(rect_item(0.0, Color::BLACK));
        a.push(rect_item(20.0, Color::BLACK));
        let mut b = a.clone();
        assert_eq!(a.diff_bounds(&b), None);
        b.items[1] = rect_item(30.0, Color::BLACK);
        assert_eq!(a.diff_bounds(&b), Some(Rect::new(20.0, 0.0, 20.0, 10.0)));
    }
}
