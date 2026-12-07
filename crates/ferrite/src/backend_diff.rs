//! Pixel comparison of two renders of one display list: the GPUI backend's
//! offscreen capture and the software backend's render, for
//! `ferrite --compare-backends` (ARCHITECTURE.md §5, "Cross-backend check").
//!
//! Besides whole-image statistics, every pixel is attributed to a
//! [`Region`]: the display item painted last (topmost) over it or, for a
//! range the GPUI backend rasterizes as one fallback layer, that whole range.
//! Each region records the compositor path the GPUI backend takes for it
//! (its own primitives or a software fallback layer), so a report points at
//! the code responsible for a difference. Attribution is by bounding box, so
//! it is approximate where items overlap without covering each other
//! (anti-aliased edges are given to the item on top).
//!
//! Everything here is pure (no GPUI), so it is unit-tested with plain images.

use std::fmt::Write as _;

use ferrite_compositor::driver::{
    clip_path_as_rounded_rect, fold_rounded_clip, is_clip_native, is_leaf_native, sticky_offset,
};
use ferrite_compositor::software::Rgba8Image;
use ferrite_compositor::{Capabilities, ListIndex};
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Size, Transform2D};
use ferrite_paint::demo::{CHECKER_IMAGE, GRADIENT_IMAGE, SPOT_IMAGE};
use ferrite_paint::display_list::{ClipPath, FillRule, PathVerb, StickyFrame};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, DisplayItem, DisplayList, ImageKey, ImageRendering,
    ScrollId, StackingContext,
};

/// Per-channel tolerances the statistics count pixels beyond.
pub const TOLERANCES: [u8; 3] = [2, 8, 32];

/// Factor the difference image multiplies channel deltas by.
pub const DIFF_AMPLIFICATION: u32 = 8;

/// How the GPUI backend draws a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PaintPath {
    /// With GPUI primitives (quads, shadows, sprites, paths).
    Native,
    /// Rasterized by the software backend into a layer GPUI draws as an image.
    Fallback,
}

impl PaintPath {
    pub fn label(self) -> &'static str {
        match self {
            PaintPath::Native => "native",
            PaintPath::Fallback => "fallback",
        }
    }
}

/// Part of the page a pixel difference is attributed to.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    /// Index of the display item (the push item for a fallback range).
    pub item: usize,
    pub kind: &'static str,
    /// Human-readable parameters (size, style, stop count, ...).
    pub detail: String,
    pub path: PaintPath,
    /// Clipped paint bounds in page space (CSS px).
    pub bounds: Rect,
}

fn hex(color: Color) -> String {
    let [r, g, b, a] = color.to_rgba8();
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

fn style_name(style: BorderStyle) -> &'static str {
    match style {
        BorderStyle::None => "none",
        BorderStyle::Hidden => "hidden",
        BorderStyle::Solid => "solid",
        BorderStyle::Dotted => "dotted",
        BorderStyle::Dashed => "dashed",
        BorderStyle::Double => "double",
        BorderStyle::Groove => "groove",
        BorderStyle::Ridge => "ridge",
        BorderStyle::Inset => "inset",
        BorderStyle::Outset => "outset",
    }
}

/// Kind and detail label of a leaf item.
fn describe(item: &DisplayItem, list: &DisplayList) -> (&'static str, String) {
    let radius = |r: &ferrite_gfx::CornerRadii| {
        if r.is_zero() {
            String::new()
        } else {
            format!(", radius {}", r.top_left.width)
        }
    };
    match item {
        DisplayItem::Rect { radii, color, .. } => {
            ("Rect", format!("{}{}", hex(*color), radius(radii)))
        }
        DisplayItem::Border(b) => {
            let detail = if b.is_uniform_solid() {
                format!("solid {}px {}", b.top.width, hex(b.top.color))
            } else if b
                .sides()
                .iter()
                .all(|s| s.style == b.top.style && s.width == b.top.width)
            {
                format!(
                    "{} {}px, colors {}",
                    style_name(b.top.style),
                    b.top.width,
                    b.sides()
                        .iter()
                        .map(|s| hex(s.color))
                        .collect::<Vec<_>>()
                        .join("/")
                )
            } else {
                b.sides()
                    .iter()
                    .map(|s| format!("{} {}px {}", style_name(s.style), s.width, hex(s.color)))
                    .collect::<Vec<_>>()
                    .join(" / ")
            };
            ("Border", format!("{detail}{}", radius(&b.radii)))
        }
        DisplayItem::LinearGradient(g) => (
            "LinearGradient",
            format!("{} stops{}", g.stops.len(), radius(&g.radii)),
        ),
        DisplayItem::RadialGradient(g) => (
            "RadialGradient",
            format!("{} stops{}", g.stops.len(), radius(&g.radii)),
        ),
        DisplayItem::ConicGradient(g) => (
            "ConicGradient",
            format!("{} stops{}", g.stops.len(), radius(&g.radii)),
        ),
        DisplayItem::BoxShadow(s) => (
            "BoxShadow",
            format!(
                "{} blur {} spread {} offset ({}, {}) {}{}",
                if s.inset { "inset" } else { "outer" },
                s.blur_radius,
                s.spread,
                s.offset.x,
                s.offset.y,
                hex(s.color),
                radius(&s.radii)
            ),
        ),
        DisplayItem::Text(run) => (
            "Text",
            format!(
                "{} glyphs, {}px, {}{}",
                run.glyphs.len(),
                run.size,
                hex(run.color),
                if run.is_color { ", color glyphs" } else { "" }
            ),
        ),
        DisplayItem::Image {
            image,
            rendering,
            radii,
            ..
        } => {
            let source = list.images.get(image).map_or_else(
                || "missing".to_owned(),
                |d| format!("{}x{}", d.width, d.height),
            );
            (
                "Image",
                format!("{source} source, {rendering:?}{}", radius(radii)),
            )
        }
        DisplayItem::PushClip { .. }
        | DisplayItem::PushClipPath(_)
        | DisplayItem::PushTextClip { .. }
        | DisplayItem::PopClip
        | DisplayItem::PushStackingContext(_)
        | DisplayItem::PopStackingContext
        | DisplayItem::PushScrollFrame { .. }
        | DisplayItem::PopScrollFrame
        | DisplayItem::PushStickyFrame(_)
        | DisplayItem::PopStickyFrame => ("Structure", String::new()),
    }
}

/// Coordinate space while walking the list: current space → page space, and
/// the clip in page space.
#[derive(Clone, Copy)]
struct Space {
    transform: Transform2D,
    clip: Rect,
}

/// No clip.
const UNBOUNDED: Rect = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);

/// The regions of `list` in paint order, for a GPUI backend with `caps`.
/// Structural items are followed the way the compositor driver follows them
/// (stacking-context transforms, scroll-frame offsets, clips, clip paths); a
/// range the driver turns into one fallback layer is one region. The page
/// is seen whole (one viewport the size of the canvas at scroll (0, 0)), so
/// fixed and sticky content is where it was laid out; see [`regions_at`].
pub fn regions(list: &DisplayList, caps: &Capabilities) -> Vec<Region> {
    let page = Rect {
        origin: Point::ZERO,
        size: list.canvas_size,
    };
    regions_at(list, caps, &[page])
}

/// [`regions`] for a page captured one viewport at a time (`viewports`: each
/// capture's visible part of the page, stitched into one page image):
/// top-level fixed contexts (`StackingContext::fixed`) do not move with the
/// scroll, and sticky frames (CSS Position 3 §3.4) move with it, so their
/// regions are repeated once per viewport, at the page position that viewport
/// shows them at (sticky ones clipped to it).
pub fn regions_at(list: &DisplayList, caps: &Capabilities, viewports: &[Rect]) -> Vec<Region> {
    let index = ListIndex::new(&list.items);
    let mut out = Vec::new();
    let root = Space {
        transform: Transform2D::IDENTITY,
        clip: UNBOUNDED,
    };
    let walk = Walk {
        list,
        index: &index,
        caps,
        viewports,
    };
    walk.range(0..list.items.len(), root, None, &mut out);
    out
}

/// What every step of a region walk shares.
struct Walk<'a> {
    list: &'a DisplayList,
    index: &'a ListIndex,
    caps: &'a Capabilities,
    viewports: &'a [Rect],
}

impl Walk<'_> {
    /// Walk `range` starting in `base`. `view` is the viewport the walk
    /// places scroll-dependent content for; `None` at the top level, where
    /// fixed contexts and sticky frames are expanded once per viewport.
    fn range(
        &self,
        range: std::ops::Range<usize>,
        base: Space,
        view: Option<Rect>,
        out: &mut Vec<Region>,
    ) {
        let (list, caps) = (self.list, self.caps);
        let items = &list.items;
        let pops = self.index.pops();
        let end_of_range = range.end.min(items.len());
        let mut stack = vec![base];
        // Per open push: whether it is a stacking context or scroll frame
        // (fixed contexts are only honoured outside of these, as in the
        // driver), and the scroll frame it opened (sticky frames measure
        // against it).
        let mut contexts: Vec<bool> = Vec::new();
        let mut scrolls: Vec<OpenScroll> = Vec::new();
        let mut i = range.start;
        while i < end_of_range {
            let space = *stack.last().unwrap_or(&base);
            let to_page = |r: &Rect| {
                let mapped = space.transform.outer_rect(r);
                mapped
                    .is_finite()
                    .then(|| mapped.intersection(&space.clip))
                    .flatten()
            };
            let end = pops.get(i).copied().unwrap_or(items.len()).min(items.len());
            let mut fallback_range = |kind: &'static str, detail: String, extent: &Rect| {
                if let Some(bounds) = to_page(extent) {
                    out.push(Region {
                        item: i,
                        kind,
                        detail,
                        path: PaintPath::Fallback,
                        bounds,
                    });
                }
                end
            };
            match &items[i] {
                DisplayItem::PushStackingContext(sc)
                    if sc.fixed && !contexts.contains(&true) && view.is_none() =>
                {
                    for vp in self.viewports {
                        let fixed = Space {
                            transform: Transform2D::translation(vp.x(), vp.y()),
                            ..space
                        };
                        // The viewport's own space does not scroll.
                        let still = Rect {
                            origin: Point::ZERO,
                            size: vp.size,
                        };
                        self.range(i..end.saturating_add(1), fixed, Some(still), out);
                    }
                    i = end;
                }
                DisplayItem::PushStickyFrame(sf) if sf.scroll.is_none() && view.is_none() => {
                    // Sticky to the root viewport: placed for each capture.
                    for vp in self.viewports {
                        let shift = root_sticky_offset(sf, vp);
                        let Some(clip) = space.clip.intersection(vp) else {
                            continue;
                        };
                        let stuck = Space {
                            transform: Transform2D::translation(shift.x, shift.y)
                                .then(&space.transform),
                            clip,
                        };
                        self.range(i + 1..end, stuck, Some(*vp), out);
                    }
                    i = end;
                }
                DisplayItem::PushTextClip { runs, bounds } => {
                    if caps.text_clips {
                        // Regions are attributed by the clip's bounds.
                        let clip = to_page(bounds).unwrap_or(Rect::ZERO);
                        open(
                            &mut stack,
                            &mut contexts,
                            &mut scrolls,
                            Space { clip, ..space },
                            false,
                            None,
                        );
                    } else {
                        i = fallback_range(
                            "TextClip",
                            format!("background-clip: text, {} glyph runs", runs.len()),
                            bounds,
                        );
                    }
                }
                item @ (DisplayItem::PushClip { .. } | DisplayItem::PushClipPath(_)) => {
                    let clip = match item {
                        DisplayItem::PushClip { rect, radii } => Some((*rect, *radii)),
                        DisplayItem::PushClipPath(path) => clip_path_as_rounded_rect(path),
                        _ => None,
                    };
                    let range_end = end.min(items.len().saturating_sub(1));
                    match clip {
                        // A rounded clip around one image or fill is drawn
                        // as that item with rounded corners (see
                        // `fold_rounded_clip`).
                        Some((rect, radii)) => {
                            let folded = (!is_clip_native(&radii, caps))
                                .then(|| items.get(i..=range_end))
                                .flatten()
                                .and_then(fold_rounded_clip)
                                .filter(|leaf| is_leaf_native(leaf, caps));
                            if let Some(leaf) = folded {
                                if let Some(bounds) = leaf.paint_bounds().as_ref().and_then(to_page)
                                {
                                    let (kind, detail) = describe(&leaf, list);
                                    out.push(Region {
                                        item: i,
                                        kind,
                                        detail: format!("{detail} (in a rounded clip)"),
                                        path: PaintPath::Native,
                                        bounds,
                                    });
                                }
                                i = end;
                            } else if !is_clip_native(&radii, caps) {
                                i = fallback_range(
                                    "Clip",
                                    format!("rounded clip, radius {}", radii.top_left.width),
                                    &rect,
                                );
                            } else {
                                let clip = to_page(&rect).unwrap_or(Rect::ZERO);
                                open(
                                    &mut stack,
                                    &mut contexts,
                                    &mut scrolls,
                                    Space { clip, ..space },
                                    false,
                                    None,
                                );
                            }
                        }
                        None => {
                            let DisplayItem::PushClipPath(path) = item else {
                                i += 1;
                                continue;
                            };
                            if caps.path_clips {
                                // Regions are attributed by the path's bounds.
                                let clip = to_page(&path.bounds).unwrap_or(Rect::ZERO);
                                open(
                                    &mut stack,
                                    &mut contexts,
                                    &mut scrolls,
                                    Space { clip, ..space },
                                    false,
                                    None,
                                );
                            } else {
                                i = fallback_range(
                                    "ClipPath",
                                    format!(
                                        "clip path, {} segments, {:?}",
                                        path.verbs.len(),
                                        path.fill_rule
                                    ),
                                    &path.bounds,
                                );
                            }
                        }
                    }
                }
                DisplayItem::PushStackingContext(sc) => {
                    if !self.index.is_stacking_context_native(i, sc, caps) {
                        let mut why = Vec::new();
                        if !sc.transform.is_axis_aligned() {
                            why.push("rotation/skew".to_owned());
                        }
                        if sc.opacity < 1.0 {
                            why.push(format!("opacity {}", sc.opacity));
                        }
                        if sc.blend_mode != ferrite_paint::BlendMode::Normal {
                            why.push(format!("blend {:?}", sc.blend_mode));
                        }
                        if !sc.filters.is_empty() {
                            why.push(format!("{} filters", sc.filters.len()));
                        }
                        if sc.isolate {
                            why.push("isolated, with blend modes inside".to_owned());
                        }
                        i = fallback_range(
                            "StackingContext",
                            format!("id {:#x}: {}", sc.id, why.join(", ")),
                            &self.index.stacking_context_extent(i, sc),
                        );
                    } else {
                        let s = Space {
                            transform: sc.transform.then(&space.transform),
                            ..space
                        };
                        open(&mut stack, &mut contexts, &mut scrolls, s, true, None);
                    }
                }
                DisplayItem::PushScrollFrame {
                    id, clip, offset, ..
                } => {
                    let s = Space {
                        transform: Transform2D::translation(-offset.x, -offset.y)
                            .then(&space.transform),
                        clip: to_page(clip).unwrap_or(Rect::ZERO),
                    };
                    open(
                        &mut stack,
                        &mut contexts,
                        &mut scrolls,
                        s,
                        true,
                        Some((*id, *offset, *clip)),
                    );
                }
                DisplayItem::PushStickyFrame(sf) => {
                    // Within the viewport being placed, or a nested
                    // scroller at the list's own offset.
                    let shift = match sf.scroll {
                        None => view.map_or(Point::ZERO, |vp| root_sticky_offset(sf, &vp)),
                        Some(id) => scrolls
                            .iter()
                            .rev()
                            .flatten()
                            .find(|(open, _, _)| *open == id)
                            .map_or(Point::ZERO, |&(_, offset, clip)| {
                                let port = sf.scrollport.unwrap_or(clip);
                                sticky_offset(sf, &port.translate(offset.x, offset.y))
                            }),
                    };
                    let s = Space {
                        transform: Transform2D::translation(shift.x, shift.y)
                            .then(&space.transform),
                        ..space
                    };
                    open(&mut stack, &mut contexts, &mut scrolls, s, true, None);
                }
                DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame => {
                    if stack.len() > 1 {
                        stack.pop();
                        contexts.pop();
                        scrolls.pop();
                    }
                }
                leaf => {
                    if let Some(bounds) = leaf.paint_bounds().as_ref().and_then(to_page)
                        && !bounds.is_empty()
                    {
                        let (kind, detail) = describe(leaf, list);
                        out.push(Region {
                            item: i,
                            kind,
                            detail,
                            path: if is_leaf_native(leaf, caps) {
                                PaintPath::Native
                            } else {
                                PaintPath::Fallback
                            },
                            bounds,
                        });
                    }
                }
            }
            i += 1;
        }
    }
}

/// An open scroll frame: its id, offset and clip.
type OpenScroll = Option<(ScrollId, Point, Rect)>;

/// Enter a push: its space, whether it is a stacking context or scroll
/// frame, and the scroll frame it opens.
fn open(
    stack: &mut Vec<Space>,
    contexts: &mut Vec<bool>,
    scrolls: &mut Vec<OpenScroll>,
    space: Space,
    context: bool,
    scroll: OpenScroll,
) {
    stack.push(space);
    contexts.push(context);
    scrolls.push(scroll);
}

/// The offset of a sticky frame of the root viewport while `viewport` (in
/// page space) is shown, as the compositor driver computes it.
fn root_sticky_offset(sf: &StickyFrame, viewport: &Rect) -> Point {
    let port = sf.scrollport.unwrap_or(Rect {
        origin: Point::ZERO,
        size: viewport.size,
    });
    sticky_offset(sf, &port.translate(viewport.x(), viewport.y()))
}

/// Largest per-channel difference between two straight-alpha pixels. Two
/// fully transparent pixels are equal whatever their color channels hold.
pub fn pixel_delta(a: &[u8; 4], b: &[u8; 4]) -> u8 {
    if a[3] == 0 && b[3] == 0 {
        return 0;
    }
    (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
}

/// Difference counts for a set of pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub pixels: u64,
    /// Pixels whose delta exceeds each of [`TOLERANCES`].
    pub over: [u64; 3],
    pub max_delta: u8,
}

impl Tally {
    fn add(&mut self, delta: u8) {
        self.pixels += 1;
        for (count, tolerance) in self.over.iter_mut().zip(TOLERANCES) {
            if delta > tolerance {
                *count += 1;
            }
        }
        self.max_delta = self.max_delta.max(delta);
    }

    fn merge(&mut self, other: &Tally) {
        self.pixels += other.pixels;
        for (a, b) in self.over.iter_mut().zip(other.over) {
            *a += b;
        }
        self.max_delta = self.max_delta.max(other.max_delta);
    }

    /// Fraction (0..=1) of the pixels over tolerance `TOLERANCES[i]`.
    pub fn share(&self, i: usize) -> f64 {
        match self.over.get(i) {
            Some(&n) if self.pixels > 0 => n as f64 / self.pixels as f64,
            _ => 0.0,
        }
    }
}

/// Comparison statistics. See the module docs for attribution.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub width: u32,
    pub height: u32,
    pub total: Tally,
    /// Pixels no region covers (the canvas background).
    pub canvas: Tally,
    /// One tally per region, in the order the regions were given.
    pub regions: Vec<Tally>,
}

/// Limits a comparison must stay within. Shares are fractions (0..=1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thresholds {
    /// Of all pixels, the share allowed to differ by more than 32.
    pub max_share_over_32: f64,
    /// Of all pixels, the share allowed to differ by more than 8.
    pub max_share_over_8: f64,
    /// Of any one non-text region's pixels, the share allowed to differ by
    /// more than 32. Catches a broken item that is small next to the page.
    pub max_region_share_over_32: f64,
    /// The same for text regions. Both backends rasterize glyphs with the
    /// platform text system, at the same sub-pixel positions and with the
    /// same font-smoothing dilation for the text color (on macOS GPUI
    /// thickens light glyphs; the software backend requests the same level
    /// through `GlyphRasterizer::dilation_for_color`), so text is held to
    /// the same limit as everything else.
    pub max_text_region_share_over_32: f64,
    /// Regions with fewer pixels are exempt from the per-region limits (a
    /// few edge pixels of a tiny item are all anti-aliasing).
    pub min_region_pixels: u64,
}

impl Thresholds {
    /// The per-region limit for `region`.
    pub fn region_limit(&self, region: &Region) -> f64 {
        if region.kind == "Text" {
            self.max_text_region_share_over_32
        } else {
            self.max_region_share_over_32
        }
    }
}

/// The documented `--compare-backends` thresholds (see `stats.txt`). The
/// demo plus [`append_compositor_checks`] measures, on macOS at scale factor
/// 2 (800x600 window): 0.002% of pixels over 32, 0.02% over 8, worst
/// non-text region 0.08% (corner diagonals and rounded-corner coverage),
/// worst text region 0%. The limits leave 25x or more headroom on the
/// whole-image shares for other machines and font versions, and are tight
/// enough that, for example, images losing their clamped edges, text without
/// dilation (11% of a light text run) or a missing item fail the comparison.
pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    max_share_over_32: 0.0005,
    max_share_over_8: 0.005,
    max_region_share_over_32: 0.02,
    max_text_region_share_over_32: 0.02,
    min_region_pixels: 400,
};

/// The fixed badge of [`append_compositor_checks`], in viewport CSS px, for
/// a page `width` CSS px wide.
fn fixed_badge(width: f32) -> Rect {
    Rect::new((width - 152.0).max(0.0), 12.0, 136.0, 40.0)
}

/// Where every viewport capture of a page with [`append_compositor_checks`]
/// must show the fixed badge's green dot (viewport CSS px), and its color:
/// a capture that does not shows fixed content moving with the scroll.
pub fn fixed_badge_probe(width: f32) -> (Point, Color) {
    let badge = fixed_badge(width);
    (
        Point::new(badge.x() + 20.0, badge.y() + 20.0),
        rgb(0x46a758),
    )
}

/// Height (CSS px) of the strip [`append_compositor_checks`] adds.
pub const CHECKS_HEIGHT: f32 = 400.0;

/// The sticky footer of [`append_compositor_checks`] (`bottom: 8px`), in
/// viewport CSS px, for a viewport `height` CSS px tall.
fn sticky_footer(height: f32) -> Rect {
    Rect::new(16.0, (height - 8.0 - 28.0).max(0.0), 200.0, 28.0)
}

/// Where every viewport capture (`height` CSS px tall) of a page with
/// [`append_compositor_checks`] must show the sticky footer (viewport CSS
/// px), and its color: the footer is laid out at the page's bottom with
/// `bottom: 8px` (CSS Position 3 §3.4), so it sits 8px above the bottom of
/// every viewport.
pub fn sticky_footer_probe(height: f32) -> (Point, Color) {
    let footer = sticky_footer(height);
    (
        Point::new(footer.x() + 100.0, footer.y() + 14.0),
        rgb(0x0090ff),
    )
}

fn rgb(hex: u32) -> Color {
    Color::from_rgba8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255)
}

fn solid_side(width: f32, color: Color) -> BorderSide {
    BorderSide {
        width,
        color,
        style: BorderStyle::Solid,
    }
}

/// Append compositor paths the demo does not exercise, below its content
/// (the canvas grows by [`CHECKS_HEIGHT`]), for `--compare-backends`:
/// - solid borders with per-side widths and colors (one color with radii,
///   several colors with square corners, a collapsed-table grid whose cell
///   borders meet in two colors), which the GPUI backend draws natively;
/// - `image-rendering: pixelated` at integer and fractional magnifications
///   and minified (CSS Images 3 §5.2);
/// - a rounded clip around a single image (folded into a rounded image);
/// - clip paths (CSS Masking 1 §5): a triangle (a fallback layer on GPUI),
///   a circle around an image (a rounded image) and a rectangle (an
///   ordinary clip);
/// - an isolated stacking context with a `multiply` child over a colored
///   backdrop (CSS Compositing 1 §3.4: the child must not darken the
///   backdrop; a fallback layer on GPUI);
/// - a fixed-position badge (`StackingContext::fixed`) in the viewport's
///   top-right corner, which must stay put in every scrolled capture;
/// - a sticky footer (`PushStickyFrame`, `bottom: 8px`) laid out at the
///   page's bottom, which every capture must show 8px above its bottom.
///
/// Everything sits on whole CSS px, so both backends see the same edges.
pub fn append_compositor_checks(list: &mut DisplayList) {
    let width = list.canvas_size.width;
    let top = list.canvas_size.height.ceil();
    let white = rgb(0xffffff);
    let ink = rgb(0x1d2b44);
    let mut y = top + 16.0;
    let col = |i: f32| 32.0 + i * 184.0;
    let rect = |list: &mut DisplayList, r: Rect, radius: f32, color: Color| {
        list.push(DisplayItem::Rect {
            rect: r,
            radii: CornerRadii::uniform(radius),
            color,
        });
    };
    let border = |list: &mut DisplayList, r: Rect, radius: f32, sides: [BorderSide; 4]| {
        let [top, right, bottom, left] = sides;
        list.push(DisplayItem::Border(Border {
            rect: r,
            radii: CornerRadii::uniform(radius),
            top,
            right,
            bottom,
            left,
        }));
    };
    let none = BorderSide::default();

    // Borders.
    let a = Rect::new(col(0.0), y, 160.0, 80.0);
    rect(list, a, 12.0, white);
    let purple = rgb(0x8e4ec6);
    border(
        list,
        a,
        12.0,
        [
            solid_side(2.0, purple),
            solid_side(6.0, purple),
            solid_side(10.0, purple),
            none,
        ],
    );
    let b = Rect::new(col(1.0), y, 160.0, 80.0);
    rect(list, b, 0.0, white);
    border(
        list,
        b,
        0.0,
        [
            solid_side(1.0, rgb(0xe5484d)),
            solid_side(3.0, rgb(0x46a758)),
            solid_side(5.0, rgb(0x0090ff)),
            solid_side(2.0, rgb(0xf76b15)),
        ],
    );
    // A collapsed table: every cell owns its bottom and right border, in
    // two grays, plus the table's top and left edge.
    let grid = Rect::new(col(2.0), y, 160.0, 80.0);
    rect(list, grid, 0.0, white);
    let (cols, rows) = (4, 4);
    let (cw, ch) = (grid.width() / cols as f32, grid.height() / rows as f32);
    for r in 0..rows {
        for c in 0..cols {
            let cell = Rect::new(grid.x() + c as f32 * cw, grid.y() + r as f32 * ch, cw, ch);
            if (r + c) % 3 == 0 {
                rect(list, cell, 0.0, rgb(0xeaecf0));
            }
            border(
                list,
                cell,
                0.0,
                [
                    if r == 0 {
                        solid_side(1.0, rgb(0xa2a9b1))
                    } else {
                        none
                    },
                    solid_side(1.0, rgb(0xc8ccd1)),
                    solid_side(1.0, rgb(0xa2a9b1)),
                    if c == 0 {
                        solid_side(1.0, rgb(0xc8ccd1))
                    } else {
                        none
                    },
                ],
            );
        }
    }
    let d = Rect::new(col(3.0), y, 160.0, 80.0);
    rect(list, d, 8.0, rgb(0xfff7e0));
    border(
        list,
        d,
        8.0,
        [none, none, solid_side(4.0, rgb(0xffc53d)), none],
    );
    y += 80.0 + 24.0;

    // Images.
    let image = |list: &mut DisplayList, r: Rect, key, rendering| {
        if list.images.contains_key(&key) {
            list.push(DisplayItem::Image {
                rect: r,
                clip: r,
                radii: CornerRadii::ZERO,
                image: key,
                rendering,
            });
        }
    };
    image(
        list,
        Rect::new(col(0.0), y, 64.0, 64.0),
        CHECKER_IMAGE,
        ImageRendering::Pixelated,
    );
    image(
        list,
        Rect::new(col(0.0) + 80.0, y, 75.0, 45.0),
        CHECKER_IMAGE,
        ImageRendering::Pixelated,
    );
    image(
        list,
        Rect::new(col(1.0), y, 160.0, 96.0),
        GRADIENT_IMAGE,
        ImageRendering::Pixelated,
    );
    image(
        list,
        Rect::new(col(2.0), y, 96.0, 96.0),
        SPOT_IMAGE,
        ImageRendering::Pixelated,
    );
    image(
        list,
        Rect::new(col(2.0) + 112.0, y, 12.0, 12.0),
        GRADIENT_IMAGE,
        ImageRendering::Pixelated,
    );
    image(
        list,
        Rect::new(col(3.0), y, 64.0, 64.0),
        CHECKER_IMAGE,
        ImageRendering::Auto,
    );
    // A rounded clip around one image (an avatar), which the GPUI backend
    // draws as a rounded image instead of a fallback layer.
    let avatar = Rect::new(col(3.0) + 80.0, y, 64.0, 64.0);
    list.push(DisplayItem::PushClip {
        rect: avatar,
        radii: CornerRadii::uniform(32.0),
    });
    image(list, avatar, GRADIENT_IMAGE, ImageRendering::Auto);
    list.push(DisplayItem::PopClip);
    y += 96.0 + 24.0;

    // Clip paths.
    let path_clip = |verbs: Vec<PathVerb>| {
        let mut min = Point::new(f32::INFINITY, f32::INFINITY);
        let mut max = Point::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
        for v in &verbs {
            let points: &[Point] = match v {
                PathVerb::MoveTo(a) | PathVerb::LineTo(a) => std::slice::from_ref(a),
                PathVerb::CubicTo(a, b, c) => &[*a, *b, *c],
                PathVerb::QuadTo(a, b) => &[*a, *b],
                PathVerb::Close => &[],
            };
            for q in points {
                min = Point::new(min.x.min(q.x), min.y.min(q.y));
                max = Point::new(max.x.max(q.x), max.y.max(q.y));
            }
        }
        DisplayItem::PushClipPath(ClipPath {
            verbs,
            fill_rule: FillRule::NonZero,
            bounds: Rect::from_points(min, max),
        })
    };
    let p = Point::new;
    // `polygon(50% 0, 100% 100%, 0 100%)` over two fills.
    let (tx, ty) = (col(0.0), y);
    list.push(path_clip(vec![
        PathVerb::MoveTo(p(tx + 80.0, ty)),
        PathVerb::LineTo(p(tx + 160.0, ty + 64.0)),
        PathVerb::LineTo(p(tx, ty + 64.0)),
        PathVerb::Close,
    ]));
    rect(list, Rect::new(tx, ty, 160.0, 64.0), 0.0, rgb(0x8e4ec6));
    rect(
        list,
        Rect::new(tx, ty + 32.0, 160.0, 32.0),
        0.0,
        rgb(0xffc53d),
    );
    list.push(DisplayItem::PopClip);
    // `circle(32px)` around an image: a rounded image on GPUI.
    let (cx, cy, r) = (col(1.0) + 32.0, y + 32.0, 32.0);
    let k = r * 0.552_284_8;
    list.push(path_clip(vec![
        PathVerb::MoveTo(p(cx + r, cy)),
        PathVerb::CubicTo(p(cx + r, cy + k), p(cx + k, cy + r), p(cx, cy + r)),
        PathVerb::CubicTo(p(cx - k, cy + r), p(cx - r, cy + k), p(cx - r, cy)),
        PathVerb::CubicTo(p(cx - r, cy - k), p(cx - k, cy - r), p(cx, cy - r)),
        PathVerb::CubicTo(p(cx + k, cy - r), p(cx + r, cy - k), p(cx + r, cy)),
        PathVerb::Close,
    ]));
    image(
        list,
        Rect::new(cx - r, cy - r, 2.0 * r, 2.0 * r),
        SPOT_IMAGE,
        ImageRendering::Auto,
    );
    list.push(DisplayItem::PopClip);
    // `inset(8px 16px)` around a larger fill and text-like bars.
    let (ix, iy) = (col(1.0) + 80.0, y);
    list.push(path_clip(vec![
        PathVerb::MoveTo(p(ix + 16.0, iy + 8.0)),
        PathVerb::LineTo(p(ix + 64.0, iy + 8.0)),
        PathVerb::LineTo(p(ix + 64.0, iy + 56.0)),
        PathVerb::LineTo(p(ix + 16.0, iy + 56.0)),
        PathVerb::Close,
    ]));
    rect(list, Rect::new(ix, iy, 80.0, 64.0), 0.0, rgb(0x46a758));
    rect(list, Rect::new(ix, iy + 24.0, 80.0, 8.0), 0.0, white);
    list.push(DisplayItem::PopClip);

    // Isolation: a `multiply` child in an isolated context over a blue
    // backdrop blends with the context's white square, not the backdrop.
    let backdrop = Rect::new(col(2.0), y, 160.0, 64.0);
    rect(list, backdrop, 0.0, rgb(0x0090ff));
    let iso = Rect::new(col(2.0) + 16.0, y + 8.0, 128.0, 48.0);
    list.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: iso,
        transform: Transform2D::IDENTITY,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: Vec::new(),
        id: 0x150_1a7e,
        fixed: false,
        isolate: true,
    }));
    rect(list, Rect::new(iso.x(), iso.y(), 64.0, 48.0), 0.0, white);
    list.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: iso,
        transform: Transform2D::IDENTITY,
        opacity: 1.0,
        blend_mode: BlendMode::Multiply,
        filters: Vec::new(),
        id: 0x150_b1e0,
        fixed: false,
        isolate: false,
    }));
    rect(list, iso, 12.0, rgb(0xe5484d));
    list.push(DisplayItem::PopStackingContext);
    list.push(DisplayItem::PopStackingContext);

    // The fixed badge, painted last (on top), at the viewport's top right.
    let badge = fixed_badge(width);
    list.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: badge,
        transform: Transform2D::IDENTITY,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: Vec::new(),
        id: 0xf1_0ed,
        fixed: true,
        isolate: false,
    }));
    rect(list, badge, 8.0, ink);
    border(list, badge, 8.0, [solid_side(2.0, rgb(0xffc53d)); 4]);
    rect(
        list,
        Rect::new(badge.x() + 12.0, badge.y() + 12.0, 16.0, 16.0),
        8.0,
        rgb(0x46a758),
    );
    list.push(DisplayItem::PopStackingContext);

    // The sticky footer, laid out at the page's bottom (`bottom: 8px`, its
    // containing block the whole page), on top of everything.
    let bottom = top + CHECKS_HEIGHT;
    let footer = Rect::new(16.0, bottom - 8.0 - 28.0, 200.0, 28.0);
    list.push(DisplayItem::PushStickyFrame(StickyFrame {
        id: 0x571c_4a11,
        scroll: None,
        scrollport: None,
        sticky_rect: footer,
        containing_rect: Rect::new(0.0, 0.0, width, bottom),
        insets: [None, None, Some(8.0), None],
    }));
    rect(list, footer, 6.0, rgb(0x0090ff));
    border(list, footer, 6.0, [solid_side(2.0, ink); 4]);
    list.push(DisplayItem::PopStickyFrame);

    list.canvas_size = Size::new(width, bottom);
}

/// The Milestone 3 showcase page (`showcase.html`): a sticky header over a
/// flex navigation bar, grid cards and named areas, wrapping flex items,
/// `clip-path` basic shapes, `border-image` with gradient sources and an
/// isolated group with `mix-blend-mode`. `--compare-backends` lays it out
/// with the engine and appends it below the demo ([`append_page`]), so the
/// default comparison covers what the engine paints for these features.
pub const SHOWCASE_HTML: &str = include_str!("showcase.html");

/// Moves every item of `items` by `(dx, dy)` in page space, so a display
/// list built for a page at the origin can be drawn further down another
/// page. Geometry in page space moves (rects, glyph origins, gradient
/// lines and centers, clip paths, scroll frame clips, sticky frame rects);
/// a stacking context's transform is conjugated with the translation (its
/// children and bounds move, so the transform must map moved points to
/// moved points). Content of top-level fixed-position contexts
/// (`StackingContext::fixed`) is placed against the viewport, not the
/// page, and stays where it is.
pub fn translate_items(items: &mut [DisplayItem], dx: f32, dy: f32) {
    let d = Transform2D::translation(dx, dy);
    let back = Transform2D::translation(-dx, -dy);
    let p = |q: &mut Point| *q = Point::new(q.x + dx, q.y + dy);
    // Stacking-context depth, and the depth at which a fixed context
    // started (its content is not moved).
    let mut depth = 0usize;
    let mut fixed_at: Option<usize> = None;
    for item in items {
        let moving = fixed_at.is_none();
        match item {
            DisplayItem::PushStackingContext(sc) => {
                if depth == 0 && sc.fixed && fixed_at.is_none() {
                    fixed_at = Some(depth);
                } else if moving {
                    sc.bounds = sc.bounds.translate(dx, dy);
                    sc.transform = back.then(&sc.transform).then(&d);
                }
                depth += 1;
                continue;
            }
            DisplayItem::PopStackingContext => {
                depth = depth.saturating_sub(1);
                if fixed_at == Some(depth) {
                    fixed_at = None;
                }
                continue;
            }
            _ if !moving => continue,
            DisplayItem::Rect { rect, .. } => *rect = rect.translate(dx, dy),
            DisplayItem::Border(b) => b.rect = b.rect.translate(dx, dy),
            DisplayItem::LinearGradient(g) => {
                g.rect = g.rect.translate(dx, dy);
                p(&mut g.start);
                p(&mut g.end);
            }
            DisplayItem::RadialGradient(g) => {
                g.rect = g.rect.translate(dx, dy);
                p(&mut g.center);
            }
            DisplayItem::ConicGradient(g) => {
                g.rect = g.rect.translate(dx, dy);
                p(&mut g.center);
            }
            DisplayItem::BoxShadow(s) => s.rect = s.rect.translate(dx, dy),
            DisplayItem::Text(run) => {
                run.bounds = run.bounds.translate(dx, dy);
                for g in &mut run.glyphs {
                    p(&mut g.origin);
                }
            }
            DisplayItem::Image { rect, clip, .. } => {
                *rect = rect.translate(dx, dy);
                *clip = clip.translate(dx, dy);
            }
            DisplayItem::PushClip { rect, .. } => *rect = rect.translate(dx, dy),
            DisplayItem::PushClipPath(c) => {
                c.bounds = c.bounds.translate(dx, dy);
                for v in &mut c.verbs {
                    match v {
                        PathVerb::MoveTo(a) | PathVerb::LineTo(a) => p(a),
                        PathVerb::QuadTo(a, b) => {
                            p(a);
                            p(b);
                        }
                        PathVerb::CubicTo(a, b, c) => {
                            p(a);
                            p(b);
                            p(c);
                        }
                        PathVerb::Close => {}
                    }
                }
            }
            DisplayItem::PushTextClip { runs, bounds } => {
                *bounds = bounds.translate(dx, dy);
                for run in runs {
                    run.bounds = run.bounds.translate(dx, dy);
                    for g in &mut run.glyphs {
                        p(&mut g.origin);
                    }
                }
            }
            DisplayItem::PushScrollFrame { clip, .. } => *clip = clip.translate(dx, dy),
            DisplayItem::PushStickyFrame(sf) => {
                sf.sticky_rect = sf.sticky_rect.translate(dx, dy);
                sf.containing_rect = sf.containing_rect.translate(dx, dy);
                if let Some(port) = &mut sf.scrollport {
                    *port = port.translate(dx, dy);
                }
            }
            DisplayItem::PopClip | DisplayItem::PopScrollFrame | DisplayItem::PopStickyFrame => {}
        }
    }
}

/// Appends `page` (a display list laid out for a page at the origin) below
/// `list`'s content: its canvas color fills the new strip, its items move
/// down by the old canvas height (rounded up to a whole CSS px, so edges
/// stay on the pixel grid; see [`translate_items`]), its images join the
/// image table, and the canvas grows by `page`'s height. Scroll frame and
/// stacking context ids are offset so they cannot collide with `list`'s.
pub fn append_page(list: &mut DisplayList, page: &DisplayList) {
    let top = list.canvas_size.height.ceil();
    let width = list.canvas_size.width.max(page.canvas_size.width);
    let height = page.canvas_size.height.ceil();
    if !(top.is_finite() && height.is_finite() && height > 0.0) {
        return;
    }
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, top, width, height),
        radii: CornerRadii::ZERO,
        color: page.canvas_color,
    });
    let mut items = page.items.clone();
    translate_items(&mut items, 0.0, top);
    // Ids and image keys only need to be distinct within a list: move the
    // page's into a range the demo and the checks do not use.
    const ID_OFFSET: u64 = 1 << 40;
    let scroll = |id: &mut ScrollId| *id = ScrollId(id.0.wrapping_add(ID_OFFSET));
    for item in &mut items {
        match item {
            DisplayItem::PushStackingContext(sc) => sc.id = sc.id.wrapping_add(ID_OFFSET),
            DisplayItem::PushScrollFrame { id, .. } => scroll(id),
            DisplayItem::PushStickyFrame(sf) => {
                sf.id = sf.id.wrapping_add(ID_OFFSET);
                if let Some(id) = &mut sf.scroll {
                    scroll(id);
                }
            }
            DisplayItem::Image { image, .. } => *image = ImageKey(image.0.wrapping_add(ID_OFFSET)),
            _ => {}
        }
    }
    list.items.extend(items);
    for (key, image) in &page.images {
        list.images
            .insert(ImageKey(key.0.wrapping_add(ID_OFFSET)), image.clone());
    }
    list.canvas_size = Size::new(width, top + height);
}

/// Device-pixel span `[lo, hi)` of `lo..hi` CSS px at `scale`, grown by one
/// pixel for anti-aliased edges and clamped to `0..=limit`.
fn device_span(lo: f32, hi: f32, scale: f32, limit: u32) -> (usize, usize) {
    let clamp = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, limit as f32) as usize
        } else {
            0
        }
    };
    (
        clamp((lo * scale).floor() - 1.0),
        clamp((hi * scale).ceil() + 1.0),
    )
}

/// Which region owns each pixel (`u32::MAX`: none). `None` when the image is
/// too large to index.
fn owner_map(regions: &[Region], width: u32, height: u32, scale: f32) -> Option<Vec<u32>> {
    let w = width as usize;
    let len = w.checked_mul(height as usize)?;
    let mut owner = vec![u32::MAX; len];
    for (index, region) in regions.iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            break;
        };
        let b = &region.bounds;
        let (x0, x1) = device_span(b.min_x(), b.max_x(), scale, width);
        let (y0, y1) = device_span(b.min_y(), b.max_y(), scale, height);
        if x0 >= x1 {
            continue;
        }
        for y in y0..y1 {
            if let Some(row) = owner.get_mut(y * w + x0..y * w + x1) {
                row.fill(index);
            }
        }
    }
    Some(owner)
}

/// Compare `gpui` with `software` (straight RGBA, same size, page space at
/// `scale` device px per CSS px). `None` when the sizes differ.
pub fn compare(
    gpui: &Rgba8Image,
    software: &Rgba8Image,
    regions: &[Region],
    scale: f32,
) -> Option<Report> {
    let valid = |i: &Rgba8Image| {
        (i.width as usize)
            .checked_mul(i.height as usize)
            .and_then(|n| n.checked_mul(4))
            == Some(i.data.len())
    };
    if gpui.width != software.width
        || gpui.height != software.height
        || !valid(gpui)
        || !valid(software)
    {
        return None;
    }
    let owner = owner_map(regions, gpui.width, gpui.height, scale)?;
    let mut report = Report {
        width: gpui.width,
        height: gpui.height,
        total: Tally::default(),
        canvas: Tally::default(),
        regions: vec![Tally::default(); regions.len()],
    };
    let pixels = gpui
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(software.data.as_chunks::<4>().0);
    for ((a, b), &own) in pixels.zip(&owner) {
        let delta = pixel_delta(a, b);
        report.total.add(delta);
        match report.regions.get_mut(own as usize) {
            Some(tally) => tally.add(delta),
            None => report.canvas.add(delta),
        }
    }
    Some(report)
}

/// The amplified difference of two same-sized images: a faint gray copy of
/// `base` where they agree, shading to red as the largest channel delta ×
/// [`DIFF_AMPLIFICATION`] approaches 255 (so a delta of 32 or more is pure
/// red). `None` when the sizes differ.
pub fn diff_image(gpui: &Rgba8Image, base: &Rgba8Image) -> Option<Rgba8Image> {
    if gpui.width != base.width || gpui.height != base.height || gpui.data.len() != base.data.len()
    {
        return None;
    }
    let mut out = Rgba8Image::new(base.width, base.height);
    if out.data.len() != base.data.len() {
        return None;
    }
    let pixels = gpui
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(base.data.as_chunks::<4>().0)
        .zip(out.data.as_chunks_mut::<4>().0.iter_mut());
    for ((a, b), dst) in pixels {
        let delta = u32::from(pixel_delta(a, b));
        // Rec. 709 luma of the base, composited on white, faded to 20%.
        let alpha = u32::from(b[3]);
        let luma =
            (2126 * u32::from(b[0]) + 7152 * u32::from(b[1]) + 722 * u32::from(b[2])) / 10_000;
        let on_white = (luma * alpha + 255 * (255 - alpha)) / 255;
        let faint = 255 - (255 - on_white) / 5;
        let t = (delta * DIFF_AMPLIFICATION).min(255);
        let mix = |from: u32, to: u32| ((from * (255 - t) + to * t) / 255) as u8;
        *dst = [mix(faint, 255), mix(faint, 0), mix(faint, 0), 255];
    }
    Some(out)
}

/// Stack tiles vertically: each `(row, tile)` is copied with its first row at
/// `row`, later tiles overwriting earlier ones where they overlap. `None`
/// when a tile is not `width` wide or the result would be too large.
pub fn stitch(width: u32, tiles: &[(u32, &Rgba8Image)]) -> Option<Rgba8Image> {
    let mut height = 0u32;
    for (row, tile) in tiles {
        if tile.width != width {
            return None;
        }
        height = height.max(row.checked_add(tile.height)?);
    }
    let mut out = Rgba8Image::new(width, height);
    let stride = (width as usize).checked_mul(4)?;
    if out.data.len() != stride.checked_mul(height as usize)? {
        return None;
    }
    for (row, tile) in tiles {
        let start = (*row as usize).checked_mul(stride)?;
        let src = tile.data.get(..stride.checked_mul(tile.height as usize)?)?;
        out.data
            .get_mut(start..start.checked_add(src.len())?)?
            .copy_from_slice(src);
    }
    Some(out)
}

fn percent(share: f64) -> String {
    format!("{:.3}%", share * 100.0)
}

fn tally_row(label: &str, t: &Tally) -> String {
    format!(
        "  {label:<26} {:>10} {:>9} {:>9} {:>9} {:>4}   {} / {} / {}",
        t.pixels,
        t.over[0],
        t.over[1],
        t.over[2],
        t.max_delta,
        percent(t.share(0)),
        percent(t.share(1)),
        percent(t.share(2)),
    )
}

const TALLY_HEADER: &str =
    "                              pixels       >2        >8       >32  max   share >2 / >8 / >32";

impl Report {
    /// Regions that are large enough for the per-region limits, with their
    /// share of pixels over 32 and the limit that applies, worst (relative
    /// to its limit) first.
    fn region_shares(&self, regions: &[Region], t: &Thresholds) -> Vec<(usize, f64, f64)> {
        let mut shares: Vec<(usize, f64, f64)> = self
            .regions
            .iter()
            .zip(regions)
            .enumerate()
            .filter(|(_, (tally, _))| tally.pixels >= t.min_region_pixels)
            .map(|(i, (tally, region))| (i, tally.share(2), t.region_limit(region)))
            .collect();
        let ratio = |&(_, share, limit): &(usize, f64, f64)| {
            if limit > 0.0 {
                share / limit
            } else {
                f64::INFINITY
            }
        };
        shares.sort_by(|a, b| ratio(b).total_cmp(&ratio(a)).then(a.0.cmp(&b.0)));
        shares
    }

    /// Every threshold the comparison exceeds (empty: it passes).
    pub fn failures(&self, regions: &[Region], t: &Thresholds) -> Vec<String> {
        let mut out = Vec::new();
        if self.total.share(2) > t.max_share_over_32 {
            out.push(format!(
                "{} of all pixels differ by more than 32 (limit {})",
                percent(self.total.share(2)),
                percent(t.max_share_over_32)
            ));
        }
        if self.total.share(1) > t.max_share_over_8 {
            out.push(format!(
                "{} of all pixels differ by more than 8 (limit {})",
                percent(self.total.share(1)),
                percent(t.max_share_over_8)
            ));
        }
        for (i, share, limit) in self.region_shares(regions, t) {
            if share <= limit {
                break;
            }
            let label = regions.get(i).map_or_else(String::new, |r| {
                format!("item #{} {} ({})", r.item, r.kind, r.detail)
            });
            out.push(format!(
                "{} of {label}'s pixels differ by more than 32 (limit {})",
                percent(share),
                percent(limit)
            ));
        }
        out
    }

    /// The `stats.txt` report: `header` lines, overall statistics, the
    /// threshold verdict, totals by compositor path and item kind, and the
    /// regions with differences, most differing first.
    pub fn to_text(&self, regions: &[Region], t: &Thresholds, header: &[String]) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "Ferrite backend comparison: GPUI capture vs software render"
        );
        for line in header {
            let _ = writeln!(s, "{line}");
        }
        let _ = writeln!(
            s,
            "\nImage: {}x{} device px ({} pixels). Max channel delta: {}.",
            self.width, self.height, self.total.pixels, self.total.max_delta
        );
        let _ = writeln!(s, "Pixels differing by more than a per-channel tolerance:");
        for (i, tolerance) in TOLERANCES.iter().enumerate() {
            let _ = writeln!(
                s,
                "  > {tolerance:<3} {:>10} pixels  {:>9}",
                self.total.over[i],
                percent(self.total.share(i))
            );
        }

        let failures = self.failures(regions, t);
        let worst = |text: bool| {
            self.region_shares(regions, t)
                .into_iter()
                .filter(|&(i, _, _)| regions.get(i).is_some_and(|r| (r.kind == "Text") == text))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, share, _)| {
                    let label = regions
                        .get(i)
                        .map_or_else(String::new, |r| format!("item #{} {}", r.item, r.kind));
                    format!("{} ({label})", percent(share))
                })
                .unwrap_or_else(|| "n/a".to_owned())
        };
        let _ = writeln!(
            s,
            "\nThresholds (exit status 1 when any is exceeded):\n  \
             all pixels differing by > 32:                 at most {:>8}  measured {}\n  \
             all pixels differing by > 8:                  at most {:>8}  measured {}\n  \
             any non-text region, share differing by > 32: at most {:>8}  worst {}\n  \
             any text region, share differing by > 32:     at most {:>8}  worst {}\n  \
             (regions under {} pixels are exempt from the per-region limits)",
            percent(t.max_share_over_32),
            percent(self.total.share(2)),
            percent(t.max_share_over_8),
            percent(self.total.share(1)),
            percent(t.max_region_share_over_32),
            worst(false),
            percent(t.max_text_region_share_over_32),
            worst(true),
            t.min_region_pixels,
        );
        if failures.is_empty() {
            let _ = writeln!(s, "Verdict: PASS");
        } else {
            let _ = writeln!(s, "Verdict: FAIL");
            for f in &failures {
                let _ = writeln!(s, "  - {f}");
            }
        }

        let _ = writeln!(s, "\nBy GPUI compositor path:\n{TALLY_HEADER}");
        for path in [PaintPath::Native, PaintPath::Fallback] {
            let mut sum = Tally::default();
            for (region, tally) in regions.iter().zip(&self.regions) {
                if region.path == path {
                    sum.merge(tally);
                }
            }
            let _ = writeln!(s, "{}", tally_row(path.label(), &sum));
        }
        let _ = writeln!(s, "{}", tally_row("canvas (no item)", &self.canvas));

        let mut kinds: Vec<(String, Tally)> = Vec::new();
        for (region, tally) in regions.iter().zip(&self.regions) {
            let key = format!("{} ({})", region.kind, region.path.label());
            match kinds.iter_mut().find(|(k, _)| *k == key) {
                Some((_, sum)) => sum.merge(tally),
                None => kinds.push((key, *tally)),
            }
        }
        kinds.sort_by(|a, b| a.0.cmp(&b.0));
        let _ = writeln!(s, "\nBy item kind:\n{TALLY_HEADER}");
        for (kind, tally) in &kinds {
            let _ = writeln!(s, "{}", tally_row(kind, tally));
        }

        let mut differing: Vec<usize> = (0..regions.len().min(self.regions.len()))
            .filter(|&i| self.regions[i].over[0] > 0)
            .collect();
        differing.sort_by(|&a, &b| {
            let (ta, tb) = (&self.regions[a], &self.regions[b]);
            tb.over[2]
                .cmp(&ta.over[2])
                .then(tb.over[1].cmp(&ta.over[1]))
                .then(tb.over[0].cmp(&ta.over[0]))
                .then(a.cmp(&b))
        });
        let _ = writeln!(
            s,
            "\nRegions with pixels differing by > 2 ({} of {}), most differing first.\n\
             Pixels are attributed to the topmost item whose bounds (+1 device px) cover them.\n  \
             {:>5} {:<16} {:<8} {:<28} {:>9} {:>8} {:>8} {:>8} {:>4}  detail",
            differing.len(),
            regions.len(),
            "item",
            "kind",
            "path",
            "bounds (CSS px)",
            "pixels",
            ">2",
            ">8",
            ">32",
            "max"
        );
        for i in differing {
            let (r, t) = (&regions[i], &self.regions[i]);
            let b = &r.bounds;
            let bounds = format!(
                "{:.0},{:.0} {:.0}x{:.0}",
                b.x(),
                b.y(),
                b.width(),
                b.height()
            );
            let _ = writeln!(
                s,
                "  {:>5} {:<16} {:<8} {:<28} {:>9} {:>8} {:>8} {:>8} {:>4}  {}",
                format!("#{}", r.item),
                r.kind,
                r.path.label(),
                bounds,
                t.pixels,
                t.over[0],
                t.over[1],
                t.over[2],
                t.max_delta,
                r.detail
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_compositor::gpui_backend::GPUI_CAPABILITIES;
    use ferrite_gfx::{CornerRadii, Size};
    use ferrite_paint::{BlendMode, StackingContext};

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Rgba8Image {
        let mut img = Rgba8Image::new(w, h);
        for p in img.data.as_chunks_mut::<4>().0 {
            *p = px;
        }
        img
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(x, y, w, h),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        }
    }

    #[test]
    fn deltas_ignore_transparent_color_channels() {
        assert_eq!(pixel_delta(&[1, 2, 3, 0], &[200, 0, 0, 0]), 0);
        assert_eq!(pixel_delta(&[10, 20, 30, 255], &[10, 25, 30, 250]), 5);
    }

    #[test]
    fn regions_follow_transforms_and_fallback_ranges() {
        let mut list = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        list.push(rect(0.0, 0.0, 10.0, 10.0));
        list.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            transform: Transform2D::translation(50.0, 0.0),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 1,
            fixed: false,
            isolate: false,
        }));
        list.push(rect(0.0, 0.0, 10.0, 10.0));
        list.push(DisplayItem::PopStackingContext);
        list.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(0.0, 20.0, 10.0, 10.0),
            transform: Transform2D::IDENTITY,
            opacity: 0.5,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 2,
            fixed: false,
            isolate: false,
        }));
        list.push(rect(0.0, 20.0, 10.0, 10.0));
        list.push(rect(0.0, 25.0, 10.0, 10.0));
        list.push(DisplayItem::PopStackingContext);
        list.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 60.0, 5.0, 5.0),
            radii: CornerRadii::ZERO,
        });
        list.push(rect(0.0, 60.0, 10.0, 10.0));
        list.push(DisplayItem::PopClip);
        let r = regions(&list, &GPUI_CAPABILITIES);
        let summary: Vec<(usize, &str, PaintPath, Rect)> = r
            .iter()
            .map(|r| (r.item, r.kind, r.path, r.bounds))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    0,
                    "Rect",
                    PaintPath::Native,
                    Rect::new(0.0, 0.0, 10.0, 10.0)
                ),
                (
                    2,
                    "Rect",
                    PaintPath::Native,
                    Rect::new(50.0, 0.0, 10.0, 10.0)
                ),
                (
                    4,
                    "StackingContext",
                    PaintPath::Fallback,
                    Rect::new(0.0, 20.0, 10.0, 10.0)
                ),
                (9, "Rect", PaintPath::Native, Rect::new(0.0, 60.0, 5.0, 5.0)),
            ]
        );
    }

    #[test]
    fn text_clips_are_fallback_ranges_without_text_clips() {
        // `background-clip: text` (CSS Backgrounds 4 §2.1): the GPUI backend
        // has no glyph-coverage clips, so the whole range is one fallback
        // layer; a backend with them clips natively and attributes the
        // fill inside to itself.
        let mut list = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        list.push(DisplayItem::PushTextClip {
            runs: Vec::new(),
            bounds: Rect::new(10.0, 10.0, 40.0, 20.0),
        });
        list.push(rect(0.0, 0.0, 100.0, 100.0));
        list.push(DisplayItem::PopClip);
        list.push(rect(0.0, 80.0, 10.0, 10.0));
        let summary = |caps: &Capabilities| -> Vec<(usize, &'static str, PaintPath, Rect)> {
            regions(&list, caps)
                .iter()
                .map(|r| (r.item, r.kind, r.path, r.bounds))
                .collect()
        };
        assert_eq!(
            summary(&GPUI_CAPABILITIES),
            vec![
                (
                    0,
                    "TextClip",
                    PaintPath::Fallback,
                    Rect::new(10.0, 10.0, 40.0, 20.0)
                ),
                (
                    3,
                    "Rect",
                    PaintPath::Native,
                    Rect::new(0.0, 80.0, 10.0, 10.0)
                ),
            ]
        );
        assert_eq!(
            summary(&Capabilities::ALL),
            vec![
                (
                    1,
                    "Rect",
                    PaintPath::Native,
                    Rect::new(10.0, 10.0, 40.0, 20.0)
                ),
                (
                    3,
                    "Rect",
                    PaintPath::Native,
                    Rect::new(0.0, 80.0, 10.0, 10.0)
                ),
            ]
        );
    }

    #[test]
    fn fixed_contexts_repeat_per_scroll_position() {
        let mut list = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        list.push(rect(0.0, 500.0, 10.0, 10.0));
        list.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(80.0, 0.0, 10.0, 10.0),
            transform: Transform2D::IDENTITY,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 9,
            fixed: true,
            isolate: false,
        }));
        list.push(rect(80.0, 0.0, 10.0, 10.0));
        list.push(DisplayItem::PopStackingContext);
        let r = regions_at(
            &list,
            &GPUI_CAPABILITIES,
            &[
                Rect::new(0.0, 0.0, 100.0, 100.0),
                Rect::new(0.0, 400.0, 100.0, 100.0),
            ],
        );
        let bounds: Vec<(usize, Rect)> = r.iter().map(|r| (r.item, r.bounds)).collect();
        assert_eq!(
            bounds,
            vec![
                (0, Rect::new(0.0, 500.0, 10.0, 10.0)),
                (2, Rect::new(80.0, 0.0, 10.0, 10.0)),
                (2, Rect::new(80.0, 400.0, 10.0, 10.0)),
            ]
        );
        // Nested in another context, `fixed` is ignored (as in the driver).
        let mut nested = DisplayList::new(Size::new(100.0, 1000.0), Color::WHITE);
        nested.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
            transform: Transform2D::IDENTITY,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 8,
            fixed: false,
            isolate: false,
        }));
        nested.items.extend(list.items[1..].iter().cloned());
        nested.push(DisplayItem::PopStackingContext);
        let r = regions_at(
            &nested,
            &GPUI_CAPABILITIES,
            &[Rect::new(0.0, 400.0, 100.0, 100.0)],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].bounds, Rect::new(80.0, 0.0, 10.0, 10.0));
    }

    #[test]
    fn compositor_checks_are_valid_and_native_on_gpui() {
        let mut list = DisplayList::new(Size::new(800.0, 100.0), Color::WHITE);
        for key in [CHECKER_IMAGE, GRADIENT_IMAGE, SPOT_IMAGE] {
            let image = ferrite_paint::ImageData::new(2, 2, vec![255; 16]).unwrap();
            list.images.insert(key, std::sync::Arc::new(image));
        }
        append_compositor_checks(&mut list);
        assert_eq!(list.validate(), Ok(()));
        assert_eq!(list.canvas_size.height, 100.0 + CHECKS_HEIGHT);
        let r = regions(&list, &GPUI_CAPABILITIES);
        // Everything is native but the triangle clip path and the isolated
        // context with a blend mode inside.
        let fallbacks: Vec<&str> = r
            .iter()
            .filter(|r| r.path == PaintPath::Fallback)
            .map(|r| r.kind)
            .collect();
        assert_eq!(fallbacks, vec!["ClipPath", "StackingContext"], "{r:#?}");
        assert!(
            r.iter()
                .any(|r| r.kind == "Image" && r.detail.contains("Pixelated"))
        );
        assert!(r.iter().any(|r| r.detail.contains("(in a rounded clip)")));
        // The sticky footer sits 8px above the bottom of every viewport.
        let viewports = [
            Rect::new(0.0, 0.0, 800.0, 300.0),
            Rect::new(0.0, 200.0, 800.0, 300.0),
        ];
        let r = regions_at(&list, &GPUI_CAPABILITIES, &viewports);
        let (probe, _) = sticky_footer_probe(300.0);
        for vp in viewports {
            let at = Point::new(probe.x, vp.y() + probe.y);
            assert!(
                r.iter().any(|r| r.kind == "Rect" && r.bounds.contains(at)),
                "no footer at {at:?}: {r:#?}"
            );
        }
    }

    /// The demo and the compositor checks (every item kind: text, images,
    /// gradients, shadows, rotated and fixed contexts, clips, clip paths,
    /// scroll frames, sticky frames), with the Ahem font.
    fn every_item_kind() -> DisplayList {
        use ferrite_gfx::test_font::AhemFont;
        let mut list = ferrite_paint::demo::demo_display_list(&AhemFont, 800.0);
        append_compositor_checks(&mut list);
        list
    }

    fn software_render(list: &DisplayList, y: f32) -> Rgba8Image {
        use ferrite_compositor::FrameParams;
        use ferrite_compositor::software;
        use ferrite_gfx::test_font::AhemFont;
        let params = FrameParams {
            viewport: Rect::new(0.0, y, 800.0, 600.0),
            scale: 1.0,
            clear_color: Color::WHITE,
        };
        software::render(list, &params, std::sync::Arc::new(AhemFont))
    }

    #[test]
    fn translated_items_render_like_the_original_further_down() {
        let list = every_item_kind();
        assert_eq!(list.validate(), Ok(()));
        let dy = 1000.0;
        let mut moved = list.clone();
        translate_items(&mut moved.items, 0.0, dy);
        moved.canvas_size.height += dy;
        assert_eq!(moved.validate(), Ok(()));
        // Every viewport of the original (the last one includes the sticky
        // footer pulled up to the viewport bottom) matches the moved list's
        // viewport `dy` further down, fixed badge included.
        let mut y = 0.0;
        while y < list.canvas_size.height {
            let a = software_render(&list, y);
            let b = software_render(&moved, y + dy);
            assert_eq!(a.width, b.width);
            let differing = a
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b.data.as_chunks::<4>().0)
                .filter(|(p, q)| pixel_delta(p, q) > 0)
                .count();
            assert_eq!(
                differing, 0,
                "viewport at y = {y} differs in {differing} px"
            );
            y += 600.0;
        }
    }

    /// The showcase lays out (offline, Ahem) into what `--compare-backends`
    /// is meant to cover: a sticky header, basic-shape clip paths,
    /// border-image gradients, a blending context outside any isolated
    /// group and one inside an isolated one; appended below the demo it
    /// keeps the list valid.
    #[test]
    fn showcase_page_exercises_the_milestone_3_features() {
        use ferrite_gfx::test_font::AhemFont;
        let showcase = std::thread::Builder::new()
            .stack_size(ferrite_engine::TAB_STACK_SIZE)
            .spawn(|| {
                let mut page = ferrite_engine::HeadlessPage::new(
                    std::sync::Arc::new(AhemFont),
                    None,
                    Size::new(1024.0, 768.0),
                );
                page.load_html(SHOWCASE_HTML, "about:blank");
                (*page.render()).clone()
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(showcase.validate(), Ok(()));
        let count =
            |f: &dyn Fn(&DisplayItem) -> bool| showcase.items.iter().filter(|i| f(i)).count();
        assert_eq!(count(&|i| matches!(i, DisplayItem::PushStickyFrame(_))), 1);
        // Triangle and hexagon (the circle and the rounded inset may be
        // expressed as rounded clips).
        assert!(count(&|i| matches!(i, DisplayItem::PushClipPath(_))) >= 2);
        assert!(count(&|i| matches!(i, DisplayItem::LinearGradient(_))) >= 8);
        let blends = |isolate: bool| {
            count(&|i| {
                matches!(i, DisplayItem::PushStackingContext(sc)
                    if sc.blend_mode == BlendMode::Multiply && sc.isolate == isolate)
            })
        };
        assert_eq!(blends(false), 2);
        assert_eq!(
            count(&|i| matches!(i, DisplayItem::PushStackingContext(sc) if sc.isolate)),
            1
        );
        let mut list = every_item_kind();
        let top = list.canvas_size.height.ceil();
        append_page(&mut list, &showcase);
        append_compositor_checks(&mut list);
        assert_eq!(list.validate(), Ok(()));
        assert!(list.canvas_size.height >= top + showcase.canvas_size.height);
    }

    #[test]
    fn appended_pages_move_below_and_keep_ids_apart() {
        let mut list = DisplayList::new(Size::new(800.0, 99.5), Color::WHITE);
        list.images.insert(
            CHECKER_IMAGE,
            std::sync::Arc::new(ferrite_paint::ImageData::new(1, 1, vec![255; 4]).unwrap()),
        );
        let mut page = DisplayList::new(Size::new(600.0, 50.0), Color::from_hex_rgb(0x123456));
        page.images.insert(
            CHECKER_IMAGE,
            std::sync::Arc::new(ferrite_paint::ImageData::new(1, 1, vec![0; 4]).unwrap()),
        );
        page.push(DisplayItem::PushScrollFrame {
            id: ScrollId(1),
            clip: Rect::new(0.0, 0.0, 10.0, 10.0),
            content_size: Size::new(10.0, 100.0),
            offset: Point::new(0.0, 0.0),
        });
        page.push(DisplayItem::Image {
            rect: Rect::new(0.0, 5.0, 10.0, 10.0),
            clip: Rect::new(0.0, 5.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            image: CHECKER_IMAGE,
            rendering: ImageRendering::Auto,
        });
        page.push(DisplayItem::PopScrollFrame);
        append_page(&mut list, &page);
        assert_eq!(list.validate(), Ok(()));
        assert_eq!(list.canvas_size, Size::new(800.0, 150.0));
        // The page's canvas color fills its strip, starting on a whole px.
        assert!(matches!(
            list.items.first(),
            Some(DisplayItem::Rect { rect, .. }) if *rect == Rect::new(0.0, 100.0, 800.0, 50.0)
        ));
        let Some(DisplayItem::Image { rect, image, .. }) = list.items.get(2) else {
            panic!("{:?}", list.items);
        };
        assert_eq!(*rect, Rect::new(0.0, 105.0, 10.0, 10.0));
        // The page's image did not replace the list's image with the same key.
        assert_ne!(*image, CHECKER_IMAGE);
        assert_eq!(list.images.len(), 2);
        assert_eq!(list.images[&CHECKER_IMAGE].rgba[0], 255);
        // Non-finite heights append nothing.
        let mut bad = DisplayList::new(Size::new(10.0, f32::NAN), Color::WHITE);
        append_page(&mut bad, &page);
        assert!(bad.items.is_empty());
    }

    #[test]
    fn hostile_lists_do_not_break_region_walks() {
        let mut list = DisplayList::new(Size::new(100.0, 100.0), Color::WHITE);
        list.push(DisplayItem::PopClip);
        list.push(rect(f32::NAN, 0.0, 10.0, 10.0));
        list.push(DisplayItem::PushStackingContext(StackingContext {
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            transform: Transform2D::rotation(0.3),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            filters: Vec::new(),
            id: 3,
            fixed: false,
            isolate: false,
        }));
        list.push(rect(0.0, 0.0, 10.0, 10.0));
        let r = regions(&list, &GPUI_CAPABILITIES);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, PaintPath::Fallback);
    }

    #[test]
    fn comparison_attributes_pixels_to_the_topmost_region() {
        let a = solid(20, 10, [255, 255, 255, 255]);
        let mut b = a.clone();
        // Pixel (15, 5) differs by 100, pixel (2, 2) by 5.
        b.data[(5 * 20 + 15) * 4] = 155;
        b.data[(2 * 20 + 2) * 4 + 1] = 250;
        let regions = vec![
            Region {
                item: 0,
                kind: "Rect",
                detail: String::new(),
                path: PaintPath::Native,
                bounds: Rect::new(0.0, 0.0, 20.0, 10.0),
            },
            Region {
                item: 1,
                kind: "Text",
                detail: String::new(),
                path: PaintPath::Native,
                bounds: Rect::new(12.0, 3.0, 4.0, 4.0),
            },
        ];
        let report = compare(&a, &b, &regions, 1.0).unwrap();
        assert_eq!(report.total.pixels, 200);
        assert_eq!(report.total.over, [2, 1, 1]);
        assert_eq!(report.total.max_delta, 100);
        assert_eq!(report.regions[1].over, [1, 1, 1]);
        assert_eq!(report.regions[0].over, [1, 0, 0]);
        // Text bounds + 1 px fringe: 6x6.
        assert_eq!(report.regions[1].pixels, 36);
        assert_eq!(report.canvas.pixels, 0);
        // Only the whole-image limit fails: both regions are too small for
        // the per-region limits.
        let fails = report.failures(&regions, &DEFAULT_THRESHOLDS);
        assert_eq!(fails.len(), 1, "{fails:?}");
        let text = report.to_text(&regions, &DEFAULT_THRESHOLDS, &["header".to_owned()]);
        assert!(text.contains("Verdict: FAIL"), "{text}");
        assert!(text.contains("#1"), "{text}");
        assert!(compare(&a, &solid(19, 10, [0; 4]), &regions, 1.0).is_none());
    }

    #[test]
    fn text_regions_have_their_own_limit() {
        let a = solid(100, 100, [255, 255, 255, 255]);
        let mut b = a.clone();
        // 10% of the left half (rows 0..10, columns 0..50) differs by 100.
        for y in 0..10 {
            for x in 0..50 {
                b.data[(y * 100 + x) * 4] = 155;
            }
        }
        let region = |kind: &'static str, x: f32| Region {
            item: 0,
            kind,
            detail: String::new(),
            path: PaintPath::Native,
            bounds: Rect::new(x, 0.0, 49.0, 100.0),
        };
        // Text allowed 25% of its pixels, everything else 2%.
        let loose = Thresholds {
            max_share_over_32: 1.0,
            max_share_over_8: 1.0,
            max_region_share_over_32: 0.02,
            max_text_region_share_over_32: 0.25,
            ..DEFAULT_THRESHOLDS
        };
        let text = [region("Text", 0.0)];
        let report = compare(&a, &b, &text, 1.0).unwrap();
        assert!(report.failures(&text, &loose).is_empty());
        let rect = [region("Rect", 0.0)];
        let report = compare(&a, &b, &rect, 1.0).unwrap();
        let fails = report.failures(&rect, &loose);
        assert_eq!(fails.len(), 1, "{fails:?}");
        assert!(fails[0].contains("item #0 Rect"), "{fails:?}");
    }

    #[test]
    fn identical_images_pass() {
        let a = solid(30, 30, [10, 20, 30, 255]);
        let report = compare(&a, &a, &[], 2.0).unwrap();
        assert_eq!(report.canvas.pixels, 900);
        assert!(report.failures(&[], &DEFAULT_THRESHOLDS).is_empty());
        assert!(
            report
                .to_text(&[], &DEFAULT_THRESHOLDS, &[])
                .contains("Verdict: PASS")
        );
    }

    #[test]
    fn diff_image_amplifies() {
        let a = solid(2, 1, [0, 0, 0, 255]);
        let mut b = a.clone();
        b.data[0] = 32;
        let d = diff_image(&a, &b).unwrap();
        assert_eq!(d.pixel(0, 0), Some([255, 0, 0, 255]));
        // Agreeing black pixel: faint gray (80% towards white).
        assert_eq!(d.pixel(1, 0), Some([204, 204, 204, 255]));
        assert!(diff_image(&a, &solid(1, 1, [0; 4])).is_none());
    }

    #[test]
    fn stitching_places_tiles_by_row() {
        let top = solid(2, 2, [1, 1, 1, 255]);
        let bottom = solid(2, 2, [2, 2, 2, 255]);
        let s = stitch(2, &[(0, &top), (1, &bottom)]).unwrap();
        assert_eq!((s.width, s.height), (2, 3));
        assert_eq!(s.pixel(0, 0), Some([1, 1, 1, 255]));
        assert_eq!(s.pixel(0, 1), Some([2, 2, 2, 255]));
        assert_eq!(s.pixel(1, 2), Some([2, 2, 2, 255]));
        assert!(stitch(3, &[(0, &top)]).is_none());
        assert!(stitch(2, &[(u32::MAX, &top)]).is_none());
    }

    #[test]
    fn device_mapping() {
        assert_eq!(device_span(1.2, 3.7, 2.0, 100), (1, 9));
        assert_eq!(device_span(f32::NAN, 1e30, 1.0, 10), (0, 10));
    }
}
