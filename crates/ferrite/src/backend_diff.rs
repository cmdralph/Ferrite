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

use ferrite_compositor::Capabilities;
use ferrite_compositor::driver::{
    is_clip_native, is_leaf_native, is_stacking_context_native, stacking_context_extent,
};
use ferrite_compositor::software::Rgba8Image;
use ferrite_gfx::{Color, Rect, Transform2D};
use ferrite_paint::{BorderStyle, DisplayItem, DisplayList};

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
        | DisplayItem::PopClip
        | DisplayItem::PushStackingContext(_)
        | DisplayItem::PopStackingContext
        | DisplayItem::PushScrollFrame { .. }
        | DisplayItem::PopScrollFrame => ("Structure", String::new()),
    }
}

/// For every push item, the index of its matching pop (`items.len()` when
/// unclosed). Same pairing as the compositor driver.
fn match_pops(items: &[DisplayItem]) -> Vec<usize> {
    let mut out = vec![items.len(); items.len()];
    let mut stack = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushStackingContext(_)
            | DisplayItem::PushScrollFrame { .. } => stack.push(i),
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame => {
                if let Some(open) = stack.pop() {
                    out[open] = i;
                }
            }
            _ => {}
        }
    }
    out
}

/// Coordinate space while walking the list: current space → page space, and
/// the clip in page space.
#[derive(Clone, Copy)]
struct Space {
    transform: Transform2D,
    clip: Rect,
}

/// The regions of `list` in paint order, for a GPUI backend with `caps`.
/// Structural items are followed the way the compositor driver follows them
/// (stacking-context transforms, scroll-frame offsets, clips); a range the
/// driver turns into one fallback layer is one region.
pub fn regions(list: &DisplayList, caps: &Capabilities) -> Vec<Region> {
    const UNBOUNDED: Rect = Rect::new(-1.0e7, -1.0e7, 2.0e7, 2.0e7);
    let items = &list.items;
    let pops = match_pops(items);
    let mut out = Vec::new();
    let mut stack = vec![Space {
        transform: Transform2D::IDENTITY,
        clip: UNBOUNDED,
    }];
    let mut i = 0;
    while i < items.len() {
        let space = *stack.last().unwrap_or(&Space {
            transform: Transform2D::IDENTITY,
            clip: UNBOUNDED,
        });
        let to_page = |r: &Rect| {
            let mapped = space.transform.outer_rect(r);
            mapped
                .is_finite()
                .then(|| mapped.intersection(&space.clip))
                .flatten()
        };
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
            pops.get(i).copied().unwrap_or(items.len())
        };
        match &items[i] {
            DisplayItem::PushClip { rect, radii } => {
                if !is_clip_native(radii, caps) {
                    i = fallback_range(
                        "Clip",
                        format!("rounded clip, radius {}", radii.top_left.width),
                        rect,
                    );
                } else {
                    let clip = to_page(rect).unwrap_or(Rect::ZERO);
                    stack.push(Space { clip, ..space });
                }
            }
            DisplayItem::PushStackingContext(sc) => {
                if !is_stacking_context_native(sc, caps) {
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
                    i = fallback_range(
                        "StackingContext",
                        format!("id {:#x}: {}", sc.id, why.join(", ")),
                        &stacking_context_extent(sc),
                    );
                } else {
                    stack.push(Space {
                        transform: sc.transform.then(&space.transform),
                        ..space
                    });
                }
            }
            DisplayItem::PushScrollFrame { clip, offset, .. } => {
                let clip = to_page(clip).unwrap_or(Rect::ZERO);
                stack.push(Space {
                    transform: Transform2D::translation(-offset.x, -offset.y)
                        .then(&space.transform),
                    clip,
                });
            }
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame => {
                if stack.len() > 1 {
                    stack.pop();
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
    out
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
    /// The same for text regions, which are looser: on macOS GPUI thickens
    /// glyphs whose color is light (font-smoothing dilation, chosen from
    /// the text color), and the engine's glyph interface cannot request
    /// that yet, so light text rendered by the software backend is thinner.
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

/// The documented `--compare-backends` thresholds (see `stats.txt`). They
/// leave roughly 4-8x headroom over what the demo measures on macOS at
/// scale factor 2 once the known differences are accounted for (see the
/// report's notes), and are tight enough that, for example, images losing
/// their clamped edges or a missing item fail the comparison.
pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    max_share_over_32: 0.0025,
    max_share_over_8: 0.015,
    max_region_share_over_32: 0.02,
    max_text_region_share_over_32: 0.25,
    min_region_pixels: 400,
};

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
        let loose = Thresholds {
            max_share_over_32: 1.0,
            max_share_over_8: 1.0,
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
