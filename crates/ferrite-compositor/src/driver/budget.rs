//! The frame budget: what the fallback layers of one frame may cost, how a
//! layer is predicted from the content of its range, and the simple forms
//! (opacity folded into colors) a range is drawn in when it does not fit.
//!
//! The budget exists against hostile lists only. An honest page never comes
//! near it (`tests/honest_html.rs` measures what real pages need at the
//! largest window a user has, 2560x1440 at scale 2, and the budget leaves
//! more than three times that), so nothing an honest page shows is ever
//! simplified. Past it nothing disappears either: opacity stays (it is
//! multiplied into colors, images and layers), clips become square,
//! filters are left out, gradients get coarser and images are sampled
//! cheaply.

use ferrite_gfx::{Color, Rect};
use ferrite_paint::{BlendMode, DisplayItem, GradientStop};

use super::{
    CompositeStats, FRAME_BUDGET, FRAME_LAYER_PIXELS, clip_path_as_rounded_rect, context_extent,
    needs_group, needs_rounded,
};
use crate::software::work::{self, LAYER_CAP};

/// Items one frame may look at on behalf of its fallback layers, however
/// many layers are asked for: resolving a range, hashing it for the cache
/// and predicting it each look at every item of it. A list that nests clips
/// two thousand deep around five million items would otherwise look at
/// ten billion (measured: 328 s). The longest honest page paints 1.2 million
/// items (`examples/long_pages.rs`); this is six times that, about half a
/// second of the machine the weights come from.
const SCAN_PER_FRAME: u64 = 8 << 20;

/// Layers that fade one image (an image under an opacity the backend cannot
/// apply to it) a frame may make beyond the budget, and the device pixels
/// they may hold together: what keeps opacity on images when the budget is
/// spent, without room for a list of a million tiny ones.
const FADE_LAYERS: u32 = 64;
const FADE_PIXELS: u64 = 2 << 20;

/// What one frame's fallback layers may still cost: [`FRAME_BUDGET`] work
/// units and [`FRAME_LAYER_PIXELS`] pixels.
pub(super) struct Meter {
    pub left: u64,
    pub pixels_left: u64,
    /// The first simplification of the frame was reported to the compat log.
    reported: bool,
    /// Items the prediction may still look at.
    pub scan_left: u64,
    pub fade_layers: u32,
    pub fade_pixels: u64,
}

impl Meter {
    pub fn new() -> Self {
        Self {
            left: FRAME_BUDGET,
            pixels_left: FRAME_LAYER_PIXELS,
            reported: false,
            scan_left: SCAN_PER_FRAME,
            fade_layers: FADE_LAYERS,
            fade_pixels: FADE_PIXELS,
        }
    }

    /// Take `items` from what the frame may still look at, before looking;
    /// `false` (and nothing taken) when that is more than is left: the range
    /// is then not looked at, and is drawn in its simple form.
    pub fn scan(&mut self, items: usize) -> bool {
        match self.scan_left.checked_sub(items as u64) {
            Some(left) => {
                self.scan_left = left;
                true
            }
            None => false,
        }
    }

    /// Like [`scan`](Self::scan), for what was found while looking: the
    /// looks behind it are done, so a refusal takes what was left.
    pub fn found(&mut self, looks: u64) -> bool {
        match self.scan_left.checked_sub(looks) {
            Some(left) => {
                self.scan_left = left;
                true
            }
            None => {
                self.scan_left = 0;
                false
            }
        }
    }

    /// Whether a layer predicted to cost `units` and hold `pixels` fits: it
    /// must fit what is left of the frame, and one layer may not cost more
    /// than [`LAYER_CAP`] (what it would do past that is left out anyway,
    /// so the range is split instead, outermost clip or group first).
    pub fn allows(&self, units: u64, pixels: u64) -> bool {
        units <= self.left.min(LAYER_CAP) && pixels <= self.pixels_left
    }

    pub fn charge(&mut self, units: u64, pixels: u64) {
        self.left = self.left.saturating_sub(units);
        self.pixels_left = self.pixels_left.saturating_sub(pixels);
    }

    /// A range is drawn in a simpler form: count it, and report the first
    /// of the frame (what the compat log shows says what was simplified).
    pub fn degraded(&mut self, stats: &mut CompositeStats, what: &str) {
        stats.degraded = stats.degraded.saturating_add(1);
        if !self.reported {
            self.reported = true;
            ferrite_gfx::compat::report(
                ferrite_gfx::CompatArea::Paint,
                "paint budget exceeded (simplified)",
                &format!(
                    "{what}: the page's clips, effects and gradients cost more than a frame may; the rest is drawn without them"
                ),
            );
        }
    }
}

/// What is inside the items of `range`, in looks at an item (see
/// [`SCAN_PER_FRAME`]): hashing reads every glyph, gradient stop and path
/// verb (measured: 3 ns a glyph, 4 ns a stop, against 60 ns an item).
pub(super) fn inner_looks(range: &[DisplayItem]) -> u64 {
    let parts: u64 = range
        .iter()
        .map(|item| match item {
            DisplayItem::Text(run) => run.glyphs.len() as u64,
            DisplayItem::PushTextClip { runs, .. } => {
                runs.iter().map(|r| 16 + r.glyphs.len() as u64).sum()
            }
            DisplayItem::LinearGradient(g) => g.stops.len() as u64,
            DisplayItem::RadialGradient(g) => g.stops.len() as u64,
            DisplayItem::ConicGradient(g) => g.stops.len() as u64,
            DisplayItem::PushClipPath(path) => 2 * path.verbs.len() as u64,
            DisplayItem::PushStackingContext(sc) => 2 * sc.filters.len() as u64,
            _ => 0,
        })
        .fold(0, u64::saturating_add);
    parts / PARTS_PER_LOOK
}

/// Glyphs, stops and verbs that cost as much to hash as one item.
const PARTS_PER_LOOK: u64 = 16;

/// Work units per pixel of rasterizing the leaf `item` in a fallback layer
/// (the backend cannot draw it itself).
pub(super) fn leaf_weight(item: &DisplayItem) -> u64 {
    match item {
        // The least a gradient costs: at a quarter of the resolution, which
        // the backend falls back to before it draws one color.
        DisplayItem::LinearGradient(_) => work::gradient_floor(work::TABLE_LINEAR),
        DisplayItem::RadialGradient(_) => work::gradient_floor(work::TABLE_RADIAL),
        DisplayItem::ConicGradient(_) => work::gradient_floor(work::TABLE_CONIC),
        DisplayItem::Border(_) => work::BORDER,
        DisplayItem::BoxShadow(_) => work::SHADOW,
        DisplayItem::Image { .. } => work::IMAGE,
        _ => work::FILL * 3,
    }
}

/// What the layer for `range` is predicted to cost in work units, from what
/// is in it: the layer's own pixels, and for each item inside the part of
/// the layer it can touch, its pixels times what the software backend
/// spends on them (clip masks, groups and filters of the structure, glyphs,
/// fills, images, gradients, shadows). `bounds` is the layer in the space
/// of the range and `scale` its device scale; `pixels` the layer's device
/// pixels.
///
/// Items outside what is visible are not counted (a clip, context or scroll
/// frame that cannot show is skipped whole), so a long page inside a
/// rounded container costs what its visible part costs. The scan stops as
/// soon as the sum passes `limit` (the answer is then only known to be
/// above it), and `scan` bounds how many items all predictions of a frame
/// look at together; when it is spent the answer is `u64::MAX`.
pub(super) fn predict_range(
    range: &[DisplayItem],
    bounds: &Rect,
    scale: f32,
    pixels: u64,
    limit: u64,
    scan: &mut u64,
) -> u64 {
    let mut units = pixels.saturating_mul(work::LAYER_BASE);
    // The visible region in the current space, per open push.
    let mut vis: Vec<Rect> = vec![*bounds];
    let s2 = f64::from(scale) * f64::from(scale);
    // Device pixels of `r` inside `v`, at most those of the layer.
    let area = |r: &Rect, v: &Rect| -> u64 {
        let Some(i) = r.intersection(v) else { return 0 };
        let px = f64::from(i.width()) * f64::from(i.height()) * s2;
        if px.is_finite() {
            px.ceil().min(pixels as f64) as u64
        } else {
            pixels
        }
    };
    let mut i = 0usize;
    while let Some(item) = range.get(i) {
        if units > limit {
            return units;
        }
        if *scan == 0 {
            return u64::MAX;
        }
        *scan -= 1;
        let v = vis.last().copied().unwrap_or(*bounds);
        // Where the content of this push goes on when it is visible, and
        // what the push itself costs.
        let (inner, cost): (Option<Rect>, u64) = match item {
            DisplayItem::PushClip { rect, radii } => match rect.intersection(&v) {
                None => (None, 0),
                Some(visible) => {
                    let cost = if needs_rounded(radii) {
                        clip_cost(rect, radii, scale, pixels)
                    } else {
                        0
                    };
                    (Some(visible), cost)
                }
            },
            DisplayItem::PushClipPath(path) => match path.bounds.intersection(&v) {
                None => (None, 0),
                Some(visible) => {
                    let rounded = clip_path_as_rounded_rect(path);
                    let cost = match rounded {
                        Some((_, radii)) if !needs_rounded(&radii) => 0,
                        Some((r, radii)) => clip_cost(&r, &radii, scale, pixels),
                        None => (path.verbs.len() as u64)
                            .saturating_mul(work::VERB)
                            .saturating_add(pixels.saturating_mul(work::MASK_COPY))
                            .saturating_add(
                                area(&path.bounds, &v).saturating_mul(work::MASK_SHAPE),
                            ),
                    };
                    (Some(visible), cost)
                }
            },
            DisplayItem::PushTextClip { runs, bounds: b } => match b.intersection(&v) {
                None => (None, 0),
                Some(visible) => {
                    let glyphs: u64 = runs.iter().map(|r| r.glyphs.len() as u64).sum();
                    let cost = area(b, &v)
                        .saturating_mul(work::TEXT_CLIP + work::MASK_COPY + work::MASK_SHAPE)
                        .saturating_add(glyphs.saturating_mul(work::GLYPH));
                    (Some(visible), cost)
                }
            },
            DisplayItem::PushStackingContext(sc) => {
                let extent = context_extent(sc, None);
                if sc.opacity <= 0.0 || extent.intersection(&v).is_none() {
                    (None, 0)
                } else {
                    let cost = if needs_group(sc, true) {
                        let filters: u64 = sc.filters.iter().map(work::filter_per_pixel).sum();
                        let blend = if sc.blend_mode == BlendMode::Normal {
                            0
                        } else {
                            work::BLEND
                        };
                        area(&extent, &v).saturating_mul(work::GROUP + blend + filters)
                    } else {
                        0
                    };
                    let inner = sc.transform.inverse().map_or(v, |inv| inv.outer_rect(&v));
                    (Some(inner), cost)
                }
            }
            DisplayItem::PushScrollFrame { clip, offset, .. } => match clip.intersection(&v) {
                None => (None, 0),
                Some(visible) => (Some(visible.translate(offset.x, offset.y)), 0),
            },
            DisplayItem::PushStickyFrame(_) => (Some(v), 0),
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame
            | DisplayItem::PopStickyFrame => {
                if vis.len() > 1 {
                    vis.pop();
                }
                i += 1;
                continue;
            }
            DisplayItem::Text(run) => {
                let cost = if run.bounds.intersection(&v).is_some() {
                    let em = f64::from(run.size) * f64::from(scale);
                    let per_glyph = work::GLYPH + (work::GLYPH_PX as f64 * em * em) as u64;
                    (run.glyphs.len() as u64)
                        .saturating_mul(per_glyph)
                        .saturating_add(work::CALL)
                } else {
                    0
                };
                units = units.saturating_add(cost);
                i += 1;
                continue;
            }
            leaf => {
                let cost = match leaf.paint_bounds() {
                    Some(b) => area(&b, &v)
                        .saturating_mul(leaf_weight(leaf))
                        .saturating_add(work::CALL),
                    None => 0,
                };
                units = units.saturating_add(cost);
                i += 1;
                continue;
            }
        };
        units = units.saturating_add(cost);
        match inner {
            Some(inner) => {
                vis.push(inner);
                i += 1;
            }
            None => {
                // Not visible: everything up to the matching pop is skipped.
                let mut depth = 1usize;
                i += 1;
                while let Some(skipped) = range.get(i) {
                    match skipped {
                        DisplayItem::PushClip { .. }
                        | DisplayItem::PushClipPath(_)
                        | DisplayItem::PushTextClip { .. }
                        | DisplayItem::PushStackingContext(_)
                        | DisplayItem::PushScrollFrame { .. }
                        | DisplayItem::PushStickyFrame(_) => depth += 1,
                        DisplayItem::PopClip
                        | DisplayItem::PopStackingContext
                        | DisplayItem::PopScrollFrame
                        | DisplayItem::PopStickyFrame => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if *scan == 0 {
                        return u64::MAX;
                    }
                    *scan -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
        }
    }
    units
}

/// What a rounded clip costs in a layer: the mask copied once, and the
/// strips around the interior that no corner or edge leaves at full
/// coverage rasterized into it (see `target::Layer::mask_cost`).
fn clip_cost(rect: &Rect, radii: &ferrite_gfx::CornerRadii, scale: f32, pixels: u64) -> u64 {
    let s = f64::from(scale);
    let (w, h) = (f64::from(rect.width()) * s, f64::from(rect.height()) * s);
    let corners = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    let rx = corners.iter().fold(0.0f32, |m, c| m.max(c.width));
    let ry = corners.iter().fold(0.0f32, |m, c| m.max(c.height));
    let inner =
        (w - 2.0 * f64::from(rx) * s - 4.0).max(0.0) * (h - 2.0 * f64::from(ry) * s - 4.0).max(0.0);
    let strips = (w * h - inner).max(0.0);
    let strips = if strips.is_finite() {
        strips.min(pixels as f64) as u64
    } else {
        pixels
    };
    pixels
        .saturating_mul(work::MASK_COPY)
        .saturating_add(strips.saturating_mul(work::MASK_SHAPE))
}

fn fade_color(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

/// `item` with its colors' alpha multiplied by `a`: what opacity does to a
/// single thing that does not overlap itself. `None` for what holds no
/// color to multiply (an image, or color glyphs: an emoji ignores the
/// color of its run).
pub(super) fn fade_item(item: &DisplayItem, a: f32) -> Option<DisplayItem> {
    let stops = |stops: &[GradientStop]| -> Vec<GradientStop> {
        stops
            .iter()
            .map(|s| GradientStop {
                color: fade_color(s.color, a),
                ..*s
            })
            .collect()
    };
    Some(match item {
        DisplayItem::Rect { rect, radii, color } => DisplayItem::Rect {
            rect: *rect,
            radii: *radii,
            color: fade_color(*color, a),
        },
        DisplayItem::Text(run) if !run.is_color => {
            let mut run = run.clone();
            run.color = fade_color(run.color, a);
            DisplayItem::Text(run)
        }
        DisplayItem::LinearGradient(g) => {
            let mut g = g.clone();
            g.stops = stops(&g.stops);
            DisplayItem::LinearGradient(g)
        }
        DisplayItem::RadialGradient(g) => {
            let mut g = g.clone();
            g.stops = stops(&g.stops);
            DisplayItem::RadialGradient(g)
        }
        DisplayItem::ConicGradient(g) => {
            let mut g = g.clone();
            g.stops = stops(&g.stops);
            DisplayItem::ConicGradient(g)
        }
        DisplayItem::Border(b) => {
            let mut b = *b;
            for side in [&mut b.top, &mut b.right, &mut b.bottom, &mut b.left] {
                side.color = fade_color(side.color, a);
            }
            DisplayItem::Border(b)
        }
        DisplayItem::BoxShadow(s) => DisplayItem::BoxShadow(ferrite_paint::BoxShadow {
            color: fade_color(s.color, a),
            ..*s
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use ferrite_gfx::CornerRadii;

    use super::*;

    fn fill(i: usize) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new((i % 100) as f32, 0.0, 4.0, 4.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
        }
    }

    #[test]
    fn what_a_frame_may_look_at_is_taken_once_and_refused_when_gone() {
        let mut meter = Meter::new();
        meter.scan_left = 10;
        assert!(meter.scan(6));
        assert!(!meter.scan(5), "more than is left");
        assert_eq!(meter.scan_left, 4, "nothing was looked at");
        assert!(meter.scan(1));
        assert!(!meter.found(5), "more than is left");
        assert_eq!(meter.scan_left, 0, "the looks are done");
        assert!(!meter.scan(1));
        assert!(meter.scan(0));
    }

    #[test]
    fn what_is_inside_the_items_counts_as_looks() {
        let text = DisplayItem::Text(ferrite_paint::GlyphRun {
            font: ferrite_gfx::FontId(0),
            size: 16.0,
            color: Color::BLACK,
            is_color: false,
            glyphs: vec![
                ferrite_paint::Glyph {
                    id: ferrite_gfx::GlyphId(1),
                    origin: ferrite_gfx::Point::new(0.0, 0.0),
                };
                1_600
            ],
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
        });
        assert_eq!(inner_looks(&[fill(0), text.clone()]), 100);
        // Opacity is not the alpha of color glyphs.
        assert!(fade_item(&text, 0.5).is_some());
        let DisplayItem::Text(mut emoji) = text else {
            return;
        };
        emoji.is_color = true;
        assert!(fade_item(&DisplayItem::Text(emoji), 0.5).is_none());
    }

    #[test]
    fn prediction_stops_looking_when_the_scan_is_spent() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut range: Vec<DisplayItem> = (0..1000).map(fill).collect();
        let mut scan = 100;
        let units = predict_range(&range, &bounds, 1.0, 10_000, u64::MAX, &mut scan);
        assert_eq!(units, u64::MAX);
        assert_eq!(scan, 0);
        // The same for the items of a subtree that is skipped as not visible.
        range.clear();
        range.push(DisplayItem::PushClip {
            rect: Rect::new(500.0, 500.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
        });
        range.extend((0..1000).map(fill));
        range.push(DisplayItem::PopClip);
        let mut scan = 100;
        assert_eq!(
            predict_range(&range, &bounds, 1.0, 10_000, u64::MAX, &mut scan),
            u64::MAX
        );
        // With enough, it adds up and is cheap for what is outside.
        let mut scan = 10_000;
        let units = predict_range(&range, &bounds, 1.0, 10_000, u64::MAX, &mut scan);
        assert!(units < u64::MAX && scan < 10_000 - 1000, "{units} {scan}");
    }
}
