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

fn color_is_finite(c: &Color) -> bool {
    c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a.is_finite()
}

fn point_is_finite(p: &Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

fn size_is_finite(s: &ferrite_gfx::Size) -> bool {
    s.width.is_finite() && s.height.is_finite()
}

fn radii_are_finite(r: &CornerRadii) -> bool {
    [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
        .iter()
        .all(size_is_finite)
}

fn stops_are_finite(stops: &[GradientStop]) -> bool {
    stops
        .iter()
        .all(|s| s.offset.is_finite() && color_is_finite(&s.color))
}

fn run_is_finite(run: &GlyphRun) -> bool {
    run.size.is_finite()
        && color_is_finite(&run.color)
        && run.bounds.is_finite()
        && run.glyphs.iter().all(|g| point_is_finite(&g.origin))
}

fn filter_is_finite(filter: &Filter) -> bool {
    match filter {
        Filter::Blur(v)
        | Filter::Brightness(v)
        | Filter::Contrast(v)
        | Filter::Grayscale(v)
        | Filter::HueRotate(v)
        | Filter::Invert(v)
        | Filter::Opacity(v)
        | Filter::Saturate(v)
        | Filter::Sepia(v) => v.is_finite(),
        Filter::DropShadow {
            offset,
            blur,
            color,
        } => point_is_finite(offset) && blur.is_finite() && color_is_finite(color),
    }
}

fn verb_is_finite(verb: &PathVerb) -> bool {
    match verb {
        PathVerb::MoveTo(a) | PathVerb::LineTo(a) => point_is_finite(a),
        PathVerb::QuadTo(a, b) => point_is_finite(a) && point_is_finite(b),
        PathVerb::CubicTo(a, b, c) => {
            point_is_finite(a) && point_is_finite(b) && point_is_finite(c)
        }
        PathVerb::Close => true,
    }
}

impl DisplayItem {
    /// True if every number the item holds is finite.
    pub(crate) fn is_finite(&self) -> bool {
        match self {
            DisplayItem::Rect { rect, radii, color } => {
                rect.is_finite() && radii_are_finite(radii) && color_is_finite(color)
            }
            DisplayItem::Border(b) => {
                b.rect.is_finite()
                    && radii_are_finite(&b.radii)
                    && b.sides()
                        .iter()
                        .all(|s| s.width.is_finite() && color_is_finite(&s.color))
            }
            DisplayItem::LinearGradient(g) => {
                g.rect.is_finite()
                    && radii_are_finite(&g.radii)
                    && point_is_finite(&g.start)
                    && point_is_finite(&g.end)
                    && stops_are_finite(&g.stops)
            }
            DisplayItem::RadialGradient(g) => {
                g.rect.is_finite()
                    && radii_are_finite(&g.radii)
                    && point_is_finite(&g.center)
                    && g.radius_x.is_finite()
                    && g.radius_y.is_finite()
                    && stops_are_finite(&g.stops)
            }
            DisplayItem::ConicGradient(g) => {
                g.rect.is_finite()
                    && radii_are_finite(&g.radii)
                    && point_is_finite(&g.center)
                    && g.angle.is_finite()
                    && stops_are_finite(&g.stops)
            }
            DisplayItem::BoxShadow(s) => {
                s.rect.is_finite()
                    && radii_are_finite(&s.radii)
                    && point_is_finite(&s.offset)
                    && s.blur_radius.is_finite()
                    && s.spread.is_finite()
                    && color_is_finite(&s.color)
            }
            DisplayItem::Text(run) => run_is_finite(run),
            DisplayItem::Image {
                rect, clip, radii, ..
            } => rect.is_finite() && clip.is_finite() && radii_are_finite(radii),
            DisplayItem::PushClip { rect, radii } => rect.is_finite() && radii_are_finite(radii),
            DisplayItem::PushClipPath(path) => {
                path.bounds.is_finite() && path.verbs.iter().all(verb_is_finite)
            }
            DisplayItem::PushTextClip { runs, bounds } => {
                bounds.is_finite() && runs.iter().all(run_is_finite)
            }
            DisplayItem::PushStackingContext(sc) => {
                let t = &sc.transform;
                sc.bounds.is_finite()
                    && [t.a, t.b, t.c, t.d, t.e, t.f].iter().all(|v| v.is_finite())
                    && sc.opacity.is_finite()
                    && sc.filters.iter().all(filter_is_finite)
            }
            DisplayItem::PushScrollFrame {
                clip,
                content_size,
                offset,
                ..
            } => clip.is_finite() && size_is_finite(content_size) && point_is_finite(offset),
            DisplayItem::PushStickyFrame(sf) => {
                sf.scrollport.is_none_or(|r| r.is_finite())
                    && sf.sticky_rect.is_finite()
                    && sf.containing_rect.is_finite()
                    && sf.insets.iter().flatten().all(|v| v.is_finite())
            }
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame
            | DisplayItem::PopStickyFrame => true,
        }
    }

    /// The name of a list the item holds that is longer than the receiver
    /// of a list from another process accepts.
    pub(crate) fn too_long(&self) -> Option<&'static str> {
        match self {
            DisplayItem::LinearGradient(g) => {
                (g.stops.len() > MAX_STOPS).then_some("gradient stops")
            }
            DisplayItem::RadialGradient(g) => {
                (g.stops.len() > MAX_STOPS).then_some("gradient stops")
            }
            DisplayItem::ConicGradient(g) => {
                (g.stops.len() > MAX_STOPS).then_some("gradient stops")
            }
            DisplayItem::PushClipPath(path) => {
                (path.verbs.len() > MAX_PATH_VERBS).then_some("clip path verbs")
            }
            DisplayItem::PushTextClip { runs, .. } => {
                let glyphs = runs
                    .iter()
                    .fold(0usize, |n, r| n.saturating_add(r.glyphs.len()));
                (runs.len() > MAX_TEXT_CLIP_GLYPHS || glyphs > MAX_TEXT_CLIP_GLYPHS)
                    .then_some("text clip glyphs")
            }
            DisplayItem::PushStackingContext(sc) => {
                (sc.filters.len() > MAX_FILTERS).then_some("filters")
            }
            _ => None,
        }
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
    #[error("items nest deeper than {MAX_NESTING} levels at item {0}")]
    TooDeep(usize),
    #[error("{0} at item {1} is longer than the limit")]
    TooLong(&'static str, usize),
    #[error("{0} items is more than the limit of {MAX_ITEMS}")]
    TooManyItems(usize),
}

/// How deep a display list received from another process may nest clips,
/// stacking contexts, scroll frames and sticky frames
/// ([`DisplayList::validate_untrusted`]).
///
/// The compositor driver keeps its open items on explicit stacks: it uses no
/// stack per level (measured in a debug build, 32,000 levels with every kind
/// of item ran on a 48 KiB stack, through the software compositor and
/// through GPUI's capabilities with the software fallback). What a level
/// costs is time and memory in the compositors, so the limit sits above what
/// the engine itself can emit and not far above: painting nodes nest 128
/// deep, clip chains 256, and the deepest list measured (every effect on
/// every box of a 1,000-level document) is 638 levels deep.
///
pub const MAX_NESTING: usize = 2048;
/// Items one display list received from another process may hold: 5,242,880,
/// more than four times what the longest honest pages measured paint (a
/// 15 MB specification-like document: 1,219,283 items; a table of 100,000
/// rows: 1,100,002; a log of 500,000 lines: 500,000; `examples/long_pages.rs`
/// in `ferrite-compositor` prints them), so that no honest long page ends
/// its tab. The painter stops at the limit and reports it to the compat log
/// (`Emitter` keeps to this and every other limit here, and the list it
/// ends is balanced and accepted), so a page that is longer is cut off, not
/// refused.
///
/// What the limit costs the UI thread: a frame that walks the list through
/// its index (`ferrite_compositor::ListIndex`, kept while the same `Arc`
/// comes back) visits the items near the viewport, about
/// 0.15 ms for the pages above, and the index is built once per list, about
/// 8 ns an item (10 ms for 1.2 million items, about 40 ms at the limit),
/// where `Driver::composite` without the index walks every item, 8 ns each
/// too. The message limit (600 MiB) allows ten million items and more. The
/// 9,135 reftests of the suite (`tests/README.md`) have a median of 5 items,
/// a 99th percentile of 239 and a largest of 288,288 (a stress test with a
/// hundred thousand boxes).
pub const MAX_ITEMS: usize = 5 << 20;
/// Gradient stops one gradient may hold.
pub const MAX_STOPS: usize = 1 << 16;
/// Filters one stacking context may hold (`filter` is capped at 64
/// functions when it is computed).
pub const MAX_FILTERS: usize = 64;
/// Verbs one clip path may hold (the CSS parser caps path commands at
/// 65,536; arcs are expanded into the verbs).
pub const MAX_PATH_VERBS: usize = 1 << 17;
/// Glyphs (and runs) of one text clip (`background-clip: text` stops at
/// 65,536 glyphs).
pub const MAX_TEXT_CLIP_GLYPHS: usize = 1 << 17;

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

    /// Call `f` for the font of every glyph run, text clips included.
    pub fn for_each_font(&self, mut f: impl FnMut(FontId)) {
        for item in &self.items {
            match item {
                DisplayItem::Text(run) => f(run.font),
                DisplayItem::PushTextClip { runs, .. } => runs.iter().for_each(|r| f(r.font)),
                _ => {}
            }
        }
    }

    /// Replace the font of every glyph run (text clips included) with
    /// `f(font)`, and remove the runs for which it returns `None`. A text
    /// clip whose runs all go stays: it then clips everything away, as a
    /// clip without glyphs does, and the list stays balanced.
    pub fn retain_map_fonts(&mut self, mut f: impl FnMut(FontId) -> Option<FontId>) {
        let mut map = |run: &mut GlyphRun| match f(run.font) {
            Some(font) => {
                run.font = font;
                true
            }
            None => false,
        };
        self.items.retain_mut(|item| match item {
            DisplayItem::Text(run) => map(run),
            DisplayItem::PushTextClip { runs, .. } => {
                runs.retain_mut(&mut map);
                true
            }
            _ => true,
        });
    }

    /// [`DisplayList::validate`] for a list that another process sent: it
    /// also bounds the nesting ([`MAX_NESTING`]; the compositors keep their
    /// open clips, contexts and frames on the heap, but each level costs
    /// memory and time), the length of every list an item holds
    /// ([`MAX_STOPS`], [`MAX_FILTERS`], [`MAX_PATH_VERBS`],
    /// [`MAX_TEXT_CLIP_GLYPHS`]), the number of items ([`MAX_ITEMS`]), and
    /// requires every number to be finite.
    /// Fonts and images are not checked here: the receiver maps fonts
    /// ([`DisplayList::retain_map_fonts`]) and fills the image table first.
    pub fn validate_untrusted(&self) -> Result<(), ValidationError> {
        if self.items.len() > MAX_ITEMS {
            return Err(ValidationError::TooManyItems(self.items.len()));
        }
        self.validate()?;
        let finite_list = self.canvas_size.width.is_finite()
            && self.canvas_size.height.is_finite()
            && color_is_finite(&self.canvas_color);
        if !finite_list {
            return Err(ValidationError::NonFinite(self.items.len()));
        }
        let mut depth = 0usize;
        for (i, item) in self.items.iter().enumerate() {
            match item {
                DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. }
                | DisplayItem::PushStackingContext(_)
                | DisplayItem::PushScrollFrame { .. }
                | DisplayItem::PushStickyFrame(_) => {
                    depth += 1;
                    if depth > MAX_NESTING {
                        return Err(ValidationError::TooDeep(i));
                    }
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => depth = depth.saturating_sub(1),
                _ => {}
            }
            if let Some(what) = item.too_long() {
                return Err(ValidationError::TooLong(what, i));
            }
            if !item.is_finite() {
                return Err(ValidationError::NonFinite(i));
            }
        }
        Ok(())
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

    fn text_item(font: u32) -> DisplayItem {
        DisplayItem::Text(GlyphRun {
            font: FontId(font),
            size: 12.0,
            color: Color::BLACK,
            glyphs: vec![Glyph {
                id: GlyphId(1),
                origin: Point::new(0.0, 10.0),
            }],
            bounds: Rect::new(0.0, 0.0, 10.0, 12.0),
            is_color: false,
        })
    }

    fn clip() -> DisplayItem {
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 50.0, 50.0),
            radii: CornerRadii::ZERO,
        }
    }

    #[test]
    fn retain_map_fonts_renumbers_and_drops() {
        let mut dl = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
        let DisplayItem::Text(run) = text_item(1) else {
            unreachable!()
        };
        let other = GlyphRun {
            font: FontId(2),
            ..run.clone()
        };
        dl.push(text_item(1));
        dl.push(text_item(2));
        dl.push(DisplayItem::PushTextClip {
            runs: vec![run.clone(), other.clone(), run],
            bounds: Rect::new(0.0, 0.0, 10.0, 12.0),
        });
        dl.push(DisplayItem::PopClip);
        dl.push(text_item(3));
        let mut asked = Vec::new();
        dl.retain_map_fonts(|f| {
            asked.push(f.0);
            (f.0 != 2).then_some(FontId(f.0 + 100))
        });
        let mut fonts = Vec::new();
        dl.for_each_font(|f| fonts.push(f.0));
        assert_eq!(fonts, [101, 101, 101, 103]);
        assert_eq!(dl.items.len(), 4, "the clip stays, with its mapped runs");
        assert_eq!(dl.validate(), Ok(()));
        // A text clip that loses all its runs stays and stays balanced.
        dl.retain_map_fonts(|_| None);
        assert_eq!(dl.items.len(), 2);
        assert_eq!(dl.validate(), Ok(()));
    }

    #[test]
    fn untrusted_lists_are_bounded_in_depth() {
        let mut dl = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
        for _ in 0..MAX_NESTING {
            dl.push(clip());
        }
        dl.push(rect_item(0.0, Color::BLACK));
        for _ in 0..MAX_NESTING {
            dl.push(DisplayItem::PopClip);
        }
        assert_eq!(dl.validate_untrusted(), Ok(()));
        dl.items.insert(0, clip());
        dl.push(DisplayItem::PopClip);
        assert!(matches!(
            dl.validate_untrusted(),
            Err(ValidationError::TooDeep(_))
        ));
        assert_eq!(dl.validate(), Ok(()), "plain validation does not mind");
    }

    #[test]
    fn untrusted_lists_hold_only_finite_numbers() {
        let nan = f32::NAN;
        let bad_radii = CornerRadii {
            top_left: ferrite_gfx::Size::new(1.0, nan),
            ..CornerRadii::ZERO
        };
        let stop = |offset| GradientStop {
            offset,
            color: Color::BLACK,
        };
        let mut sc = StackingContext {
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            transform: Transform2D::IDENTITY,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: vec![Filter::Blur(1.0)],
            id: 1,
            isolate: false,
            fixed: false,
        };
        let mut transform_nan = sc.clone();
        transform_nan.transform.e = f32::INFINITY;
        let mut opacity_nan = sc.clone();
        opacity_nan.opacity = nan;
        sc.filters = vec![Filter::DropShadow {
            offset: Point::new(0.0, nan),
            blur: 1.0,
            color: Color::BLACK,
        }];
        let run = |glyph_x: f32, size: f32, alpha: f32| GlyphRun {
            font: FontId(0),
            size,
            color: Color::new(0.0, 0.0, 0.0, alpha),
            glyphs: vec![Glyph {
                id: GlyphId(1),
                origin: Point::new(glyph_x, 0.0),
            }],
            bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
            is_color: false,
        };
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        let sticky = |insets: [Option<f32>; 4], port: Option<Rect>| {
            DisplayItem::PushStickyFrame(StickyFrame {
                id: 1,
                scroll: None,
                scrollport: port,
                sticky_rect: r,
                containing_rect: r,
                insets,
            })
        };
        let bad: Vec<(&str, DisplayItem)> = vec![
            (
                "radii",
                DisplayItem::Rect {
                    rect: r,
                    radii: bad_radii,
                    color: Color::BLACK,
                },
            ),
            (
                "color",
                DisplayItem::Rect {
                    rect: r,
                    radii: CornerRadii::ZERO,
                    color: Color::new(0.0, nan, 0.0, 1.0),
                },
            ),
            (
                "border width",
                DisplayItem::Border(Border {
                    rect: r,
                    top: BorderSide {
                        width: f32::INFINITY,
                        ..BorderSide::default()
                    },
                    ..Border::default()
                }),
            ),
            (
                "gradient stop",
                DisplayItem::LinearGradient(LinearGradient {
                    rect: r,
                    radii: CornerRadii::ZERO,
                    start: Point::ZERO,
                    end: Point::new(1.0, 1.0),
                    stops: vec![stop(0.0), stop(nan)],
                    extend: ExtendMode::Clamp,
                }),
            ),
            (
                "radial radius",
                DisplayItem::RadialGradient(RadialGradient {
                    rect: r,
                    radii: CornerRadii::ZERO,
                    center: Point::ZERO,
                    radius_x: f32::INFINITY,
                    radius_y: 1.0,
                    stops: vec![stop(0.0)],
                    extend: ExtendMode::Clamp,
                }),
            ),
            (
                "conic angle",
                DisplayItem::ConicGradient(ConicGradient {
                    rect: r,
                    radii: CornerRadii::ZERO,
                    center: Point::ZERO,
                    angle: nan,
                    stops: vec![stop(0.0)],
                    extend: ExtendMode::Clamp,
                }),
            ),
            (
                "shadow blur",
                DisplayItem::BoxShadow(BoxShadow {
                    rect: r,
                    radii: CornerRadii::ZERO,
                    offset: Point::ZERO,
                    blur_radius: nan,
                    spread: 0.0,
                    color: Color::BLACK,
                    inset: false,
                }),
            ),
            ("glyph origin", DisplayItem::Text(run(nan, 12.0, 1.0))),
            ("font size", DisplayItem::Text(run(0.0, f32::INFINITY, 1.0))),
            ("text color", DisplayItem::Text(run(0.0, 12.0, nan))),
            (
                "image radii",
                DisplayItem::Image {
                    rect: r,
                    clip: r,
                    radii: bad_radii,
                    image: ImageKey(1),
                    rendering: ImageRendering::Auto,
                },
            ),
            (
                "path point",
                DisplayItem::PushClipPath(ClipPath {
                    verbs: vec![
                        PathVerb::MoveTo(Point::ZERO),
                        PathVerb::CubicTo(Point::ZERO, Point::new(nan, 0.0), Point::ZERO),
                    ],
                    fill_rule: FillRule::NonZero,
                    bounds: r,
                }),
            ),
            (
                "text clip glyph",
                DisplayItem::PushTextClip {
                    runs: vec![run(f32::NEG_INFINITY, 12.0, 1.0)],
                    bounds: r,
                },
            ),
            ("context filter", DisplayItem::PushStackingContext(sc)),
            (
                "context transform",
                DisplayItem::PushStackingContext(transform_nan),
            ),
            (
                "context opacity",
                DisplayItem::PushStackingContext(opacity_nan),
            ),
            (
                "scroll offset",
                DisplayItem::PushScrollFrame {
                    id: ScrollId(1),
                    clip: r,
                    content_size: ferrite_gfx::Size::new(10.0, nan),
                    offset: Point::ZERO,
                },
            ),
            ("sticky inset", sticky([None, Some(nan), None, None], None)),
            (
                "sticky scrollport",
                sticky([None; 4], Some(Rect::new(nan, 0.0, 1.0, 1.0))),
            ),
        ];
        for (what, item) in bad {
            let mut dl = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
            let push = matches!(
                item,
                DisplayItem::PushClipPath(_)
                    | DisplayItem::PushTextClip { .. }
                    | DisplayItem::PushStackingContext(_)
                    | DisplayItem::PushScrollFrame { .. }
                    | DisplayItem::PushStickyFrame(_)
            );
            dl.images.insert(
                ImageKey(1),
                Arc::new(ImageData::new(1, 1, vec![0; 4]).expect("pixel")),
            );
            dl.push(item);
            if push {
                dl.push(DisplayItem::PopClip);
                // Balance the right kind of pop.
                let pop = match dl.items[0] {
                    DisplayItem::PushStackingContext(_) => DisplayItem::PopStackingContext,
                    DisplayItem::PushScrollFrame { .. } => DisplayItem::PopScrollFrame,
                    DisplayItem::PushStickyFrame(_) => DisplayItem::PopStickyFrame,
                    _ => DisplayItem::PopClip,
                };
                dl.items[1] = pop;
            }
            assert!(
                matches!(dl.validate_untrusted(), Err(ValidationError::NonFinite(_))),
                "{what}: {:?}",
                dl.validate_untrusted()
            );
        }
        // The canvas too.
        let mut dl = DisplayList::new(ferrite_gfx::Size::new(nan, 1.0), Color::WHITE);
        assert!(dl.validate_untrusted().is_err());
        dl.canvas_size = ferrite_gfx::Size::new(1.0, 1.0);
        dl.canvas_color = Color::new(f32::INFINITY, 0.0, 0.0, 1.0);
        assert!(dl.validate_untrusted().is_err());
    }

    #[test]
    fn untrusted_lists_are_bounded_in_length() {
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        let one_item = |item: DisplayItem, pop: Option<DisplayItem>| {
            let mut dl = DisplayList::new(ferrite_gfx::Size::new(100.0, 100.0), Color::WHITE);
            dl.push(item);
            dl.items.extend(pop);
            dl.validate_untrusted()
        };
        let stops = |n: usize| {
            vec![
                GradientStop {
                    offset: 0.5,
                    color: Color::BLACK
                };
                n
            ]
        };
        let gradient = |n| {
            DisplayItem::LinearGradient(LinearGradient {
                rect: r,
                radii: CornerRadii::ZERO,
                start: Point::ZERO,
                end: Point::new(1.0, 1.0),
                stops: stops(n),
                extend: ExtendMode::Clamp,
            })
        };
        assert_eq!(one_item(gradient(MAX_STOPS), None), Ok(()));
        assert!(matches!(
            one_item(gradient(MAX_STOPS + 1), None),
            Err(ValidationError::TooLong("gradient stops", 0))
        ));
        let many = |n: usize| {
            let mut dl = DisplayList::new(ferrite_gfx::Size::new(10.0, 10.0), Color::WHITE);
            dl.items.resize(
                n,
                DisplayItem::Rect {
                    rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                    radii: CornerRadii::ZERO,
                    color: Color::BLACK,
                },
            );
            dl.validate_untrusted()
        };
        assert_eq!(many(MAX_ITEMS), Ok(()));
        assert_eq!(
            many(MAX_ITEMS + 1),
            Err(ValidationError::TooManyItems(MAX_ITEMS + 1))
        );
        let path = |n: usize| {
            DisplayItem::PushClipPath(ClipPath {
                verbs: vec![PathVerb::LineTo(Point::ZERO); n],
                fill_rule: FillRule::NonZero,
                bounds: r,
            })
        };
        assert_eq!(
            one_item(path(MAX_PATH_VERBS), Some(DisplayItem::PopClip)),
            Ok(())
        );
        assert!(matches!(
            one_item(path(MAX_PATH_VERBS + 1), Some(DisplayItem::PopClip)),
            Err(ValidationError::TooLong("clip path verbs", 0))
        ));
        let context = |filters: usize| {
            DisplayItem::PushStackingContext(StackingContext {
                bounds: r,
                transform: Transform2D::IDENTITY,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                filters: vec![Filter::Blur(1.0); filters],
                id: 1,
                isolate: false,
                fixed: false,
            })
        };
        assert_eq!(
            one_item(context(MAX_FILTERS), Some(DisplayItem::PopStackingContext)),
            Ok(())
        );
        assert!(matches!(
            one_item(
                context(MAX_FILTERS + 1),
                Some(DisplayItem::PopStackingContext)
            ),
            Err(ValidationError::TooLong("filters", 0))
        ));
        let clip_with = |glyphs: usize| {
            let run = GlyphRun {
                font: FontId(0),
                size: 10.0,
                color: Color::BLACK,
                glyphs: vec![
                    Glyph {
                        id: GlyphId(1),
                        origin: Point::ZERO
                    };
                    glyphs
                ],
                bounds: r,
                is_color: false,
            };
            DisplayItem::PushTextClip {
                runs: vec![run],
                bounds: r,
            }
        };
        assert_eq!(
            one_item(clip_with(MAX_TEXT_CLIP_GLYPHS), Some(DisplayItem::PopClip)),
            Ok(())
        );
        assert!(matches!(
            one_item(
                clip_with(MAX_TEXT_CLIP_GLYPHS + 1),
                Some(DisplayItem::PopClip)
            ),
            Err(ValidationError::TooLong("text clip glyphs", 0))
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
