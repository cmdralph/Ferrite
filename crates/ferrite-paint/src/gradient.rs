//! Gradient images (CSS Images 3 §3, CSS Images 4 §3): gradient-line and
//! ending-shape geometry, color-stop resolution and fixup, color hints, and
//! the mapping of repeating gradients onto display items whose stop offsets
//! lie in `0..=1`.

use ferrite_css::values::{
    Gradient, GradientItem, LengthPercentage, LinearDirection, PositionValue, RadialShape,
    RadialSize,
};
use ferrite_gfx::{Color, CornerRadii, Point, Rect};

use crate::display_list::{
    ConicGradient, DisplayItem, ExtendMode, GradientStop, LinearGradient, RadialGradient,
};
use crate::util::{finite_or, lerp_color, premul, unpremul};

/// Most stops a repeating conic gradient is expanded into.
const MAX_EXPANDED_STOPS: usize = 2048;
/// Samples used to approximate one color hint's non-linear transition.
const HINT_SAMPLES: usize = 9;

/// How a gradient paints one tile.
#[derive(Debug, PartialEq)]
pub(crate) enum GradientPaint {
    Item(DisplayItem),
    /// Degenerate gradient that renders as one color (CSS Images 3 §3.4.3
    /// average color of a zero-length repeating gradient, collapsed ending
    /// shapes).
    Solid(Color),
    Nothing,
}

/// Something the caller should log to `ferrite://compat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GradientNote {
    None,
    TooManyRepeats,
}

type Stops = Vec<(f32, Color)>;

enum Entry {
    Stop { color: Color, pos: Option<f32> },
    Hint(f32),
}

/// Resolve `<color-stop-list>` positions to fractions of the gradient line
/// (`len` px long) and apply the color stop fixup of CSS Images 4 §3.5.3;
/// color hints become extra stops. `angular`: conic stops are already
/// fractions of a turn.
pub(crate) fn resolve_stops(
    items: &[GradientItem],
    len: f32,
    current: Color,
    angular: bool,
) -> Stops {
    let frac = |lp: &LengthPercentage| -> f32 {
        let v = if angular {
            lp.resolve(1.0)
        } else if len > 0.0 {
            lp.resolve(len) / len
        } else {
            match lp {
                LengthPercentage::Percent(p) => p / 100.0,
                _ => 0.0,
            }
        };
        finite_or(v, 0.0).clamp(-1.0e6, 1.0e6)
    };
    let mut entries: Vec<Entry> = Vec::with_capacity(items.len());
    for it in items {
        match it {
            GradientItem::Stop { color, position } => entries.push(Entry::Stop {
                color: color.resolve(current).sanitized(),
                pos: position.as_ref().map(frac),
            }),
            GradientItem::Hint(h) => {
                // A hint must sit between two color stops.
                if matches!(entries.last(), Some(Entry::Stop { .. })) {
                    entries.push(Entry::Hint(frac(h)));
                }
            }
        }
    }
    while matches!(entries.last(), Some(Entry::Hint(_))) {
        entries.pop();
    }
    let stop_count = entries
        .iter()
        .filter(|e| matches!(e, Entry::Stop { .. }))
        .count();
    if stop_count == 0 {
        return Vec::new();
    }
    // 1. Default positions of the first and last stops.
    if let Some(Entry::Stop { pos, .. }) = entries.first_mut()
        && pos.is_none()
    {
        *pos = Some(0.0);
    }
    if let Some(Entry::Stop { pos, .. }) = entries
        .iter_mut()
        .rev()
        .find(|e| matches!(e, Entry::Stop { .. }))
        && pos.is_none()
    {
        *pos = Some(1.0);
    }
    // 2. Positions never decrease.
    let mut max = f32::NEG_INFINITY;
    for e in &mut entries {
        let p = match e {
            Entry::Stop { pos: Some(p), .. } | Entry::Hint(p) => p,
            Entry::Stop { pos: None, .. } => continue,
        };
        if *p < max {
            *p = max;
        } else {
            max = *p;
        }
    }
    // 3. Space runs of unpositioned stops evenly between their neighbours.
    let stop_idx: Vec<usize> = (0..entries.len())
        .filter(|&i| matches!(entries[i], Entry::Stop { .. }))
        .collect();
    let pos_of = |e: &Entry| match e {
        Entry::Stop { pos, .. } => *pos,
        Entry::Hint(p) => Some(*p),
    };
    let mut k = 0;
    while k < stop_idx.len() {
        if pos_of(&entries[stop_idx[k]]).is_some() {
            k += 1;
            continue;
        }
        let start = k;
        while k < stop_idx.len() && pos_of(&entries[stop_idx[k]]).is_none() {
            k += 1;
        }
        // start > 0 and k < len because the first and last are positioned.
        let before = start
            .checked_sub(1)
            .and_then(|i| pos_of(&entries[stop_idx[i]]))
            .unwrap_or(0.0);
        let after = stop_idx
            .get(k)
            .and_then(|&i| pos_of(&entries[i]))
            .unwrap_or(before);
        let n = (k - start + 1) as f32;
        for (j, s) in (start..k).enumerate() {
            if let Some(Entry::Stop { pos, .. }) = entries.get_mut(stop_idx[s]) {
                *pos = Some(before + (after - before) * (j as f32 + 1.0) / n);
            }
        }
    }
    // Expand hints (CSS Images 4 §3.5.2: the transition from C1 at P1 to
    // C2 at P2 follows t^(ln 0.5 / ln H) where H is the hint's fraction).
    let mut out: Stops = Vec::with_capacity(entries.len());
    let mut pending_hint: Option<f32> = None;
    for e in &entries {
        match e {
            Entry::Hint(h) => pending_hint = Some(*h),
            Entry::Stop { color, pos } => {
                let p = pos.unwrap_or(0.0);
                if let (Some(h), Some(&(p1, c1))) = (pending_hint.take(), out.last()) {
                    expand_hint(&mut out, p1, c1, p, *color, h);
                }
                out.push((p, *color));
            }
        }
    }
    out
}

fn expand_hint(out: &mut Stops, p1: f32, c1: Color, p2: f32, c2: Color, h: f32) {
    let span = p2 - p1;
    if span <= 0.0 {
        return;
    }
    let frac = ((h - p1) / span).clamp(0.0, 1.0);
    if frac <= 0.0 {
        out.push((p1, c2));
    } else if frac >= 1.0 {
        out.push((p2, c1));
    } else if (frac - 0.5).abs() > 1e-3 {
        let exp = 0.5f32.ln() / frac.ln();
        for s in 1..=HINT_SAMPLES {
            let t = s as f32 / (HINT_SAMPLES as f32 + 1.0);
            out.push((p1 + t * span, lerp_color(c1, c2, t.powf(exp))));
        }
    }
}

/// Color of a piecewise-linear stop list at `pos` (clamped outside).
fn color_at(stops: &[(f32, Color)], pos: f32) -> Color {
    let Some(&(first_p, first_c)) = stops.first() else {
        return Color::TRANSPARENT;
    };
    if pos <= first_p {
        return first_c;
    }
    for w in stops.windows(2) {
        let ((p0, c0), (p1, c1)) = (w[0], w[1]);
        if pos <= p1 {
            let span = p1 - p0;
            return if span > 0.0 {
                lerp_color(c0, c1, (pos - p0) / span)
            } else {
                c1
            };
        }
    }
    stops.last().map_or(first_c, |s| s.1)
}

/// The stops restricted to `lo..=hi`, with interpolated end stops.
fn clip_range(stops: &[(f32, Color)], lo: f32, hi: f32) -> Stops {
    let mut out = Vec::with_capacity(stops.len() + 2);
    if stops.first().is_some_and(|s| s.0 < lo) {
        out.push((lo, color_at(stops, lo)));
    }
    out.extend(stops.iter().copied().filter(|s| s.0 >= lo && s.0 <= hi));
    if stops.last().is_some_and(|s| s.0 > hi) {
        out.push((hi, color_at_right(stops, hi)));
    }
    out
}

/// Like [`color_at`] but, at a position shared by several stops, takes the
/// color *before* the jump (the clipped range ends there).
fn color_at_right(stops: &[(f32, Color)], pos: f32) -> Color {
    for w in stops.windows(2) {
        let ((p0, c0), (p1, c1)) = (w[0], w[1]);
        if pos >= p0 && pos <= p1 {
            let span = p1 - p0;
            return if span > 0.0 {
                lerp_color(c0, c1, (pos - p0) / span)
            } else {
                c0
            };
        }
    }
    color_at(stops, pos)
}

/// Average color over the stop range (premultiplied, CSS Images 3 §3.4.3).
fn average(stops: &[(f32, Color)]) -> Color {
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return Color::TRANSPARENT;
    };
    let total = last.0 - first.0;
    if total <= 0.0 {
        // Equal weights.
        let mut acc = [0.0f32; 4];
        for s in stops {
            let p = premul(s.1);
            for i in 0..4 {
                acc[i] += p[i];
            }
        }
        let n = stops.len() as f32;
        return unpremul(acc.map(|v| v / n));
    }
    let mut acc = [0.0f32; 4];
    for w in stops.windows(2) {
        let len = w[1].0 - w[0].0;
        let (a, b) = (premul(w[0].1), premul(w[1].1));
        for i in 0..4 {
            acc[i] += len * (a[i] + b[i]) / 2.0;
        }
    }
    unpremul(acc.map(|v| v / total))
}

fn to_stops(stops: &[(f32, Color)], map: impl Fn(f32) -> f32) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|&(p, color)| GradientStop {
            offset: finite_or(map(p), 0.0).clamp(0.0, 1.0),
            color,
        })
        .collect()
}

fn all_same_color(stops: &[(f32, Color)]) -> Option<Color> {
    let first = stops.first()?.1;
    stops.iter().all(|s| s.1 == first).then_some(first)
}

/// Resolve a `<position>` against a box (percentages of the box size).
pub(crate) fn resolve_point(p: &PositionValue, tile: Rect) -> Point {
    Point::new(
        tile.x() + finite_or(p.x.resolve(tile.width()), 0.0),
        tile.y() + finite_or(p.y.resolve(tile.height()), 0.0),
    )
}

/// Paint gradient `g` with gradient box `tile`; the item covers `rect`
/// rounded by `radii`.
pub(crate) fn paint_gradient(
    g: &Gradient,
    tile: Rect,
    rect: Rect,
    radii: CornerRadii,
    current: Color,
) -> (GradientPaint, GradientNote) {
    if !tile.is_finite() || tile.is_empty() || !rect.is_finite() || rect.is_empty() {
        return (GradientPaint::Nothing, GradientNote::None);
    }
    match g {
        Gradient::Linear {
            direction,
            items,
            repeating,
        } => (
            linear(direction, items, *repeating, tile, rect, radii, current),
            GradientNote::None,
        ),
        Gradient::Radial {
            shape,
            size,
            position,
            items,
            repeating,
        } => (
            radial(
                *shape, size, position, items, *repeating, tile, rect, radii, current,
            ),
            GradientNote::None,
        ),
        Gradient::Conic {
            from_angle,
            position,
            items,
            repeating,
        } => conic(
            *from_angle,
            position,
            items,
            *repeating,
            tile,
            rect,
            radii,
            current,
        ),
    }
}

/// CSS Images 3 §3.1.1: the gradient line passes through the box center at
/// the gradient angle; its length is `|W sin A| + |H cos A|` so the corners
/// get the 0%/100% colors.
fn linear(
    direction: &LinearDirection,
    items: &[GradientItem],
    repeating: bool,
    tile: Rect,
    rect: Rect,
    radii: CornerRadii,
    current: Color,
) -> GradientPaint {
    let (w, h) = (tile.width(), tile.height());
    let (mut dx, mut dy) = match direction {
        LinearDirection::Angle(a) => {
            let a = finite_or(*a, std::f32::consts::PI);
            (a.sin(), -a.cos())
        }
        // `to <side-or-corner>`: for corners the angle makes the line
        // perpendicular to the diagonal joining the two neighbouring corners.
        LinearDirection::Corner(hx, vy) => (f32::from(*hx) * h, f32::from(*vy) * w),
    };
    let norm = (dx * dx + dy * dy).sqrt();
    if norm > 0.0 && norm.is_finite() {
        dx /= norm;
        dy /= norm;
    } else {
        (dx, dy) = (0.0, 1.0);
    }
    let len = (w * dx).abs() + (h * dy).abs();
    let stops = resolve_stops(items, len, current, false);
    if stops.is_empty() {
        return GradientPaint::Nothing;
    }
    if let Some(c) = all_same_color(&stops) {
        return GradientPaint::Solid(c);
    }
    let c = tile.center();
    let start = Point::new(c.x - dx * len / 2.0, c.y - dy * len / 2.0);
    let at = |t: f32| Point::new(start.x + dx * len * t, start.y + dy * len * t);
    let (f, l) = (stops[0].0, stops[stops.len() - 1].0);
    let span = l - f;
    if repeating && span * len < 1e-3 {
        return GradientPaint::Solid(average(&stops));
    }
    let (s, e, list) = if span * len < 1e-4 {
        // All stops at one point: a hard switch from the first color to the last.
        let p = at(f);
        let first = stops[0].1;
        let last = stops[stops.len() - 1].1;
        (
            Point::new(p.x - dx * 0.005, p.y - dy * 0.005),
            Point::new(p.x + dx * 0.005, p.y + dy * 0.005),
            vec![
                GradientStop {
                    offset: 0.0,
                    color: first,
                },
                GradientStop {
                    offset: 1.0,
                    color: last,
                },
            ],
        )
    } else {
        (at(f), at(l), to_stops(&stops, |p| (p - f) / span))
    };
    GradientPaint::Item(DisplayItem::LinearGradient(LinearGradient {
        rect,
        radii,
        start: s,
        end: e,
        stops: list,
        extend: if repeating {
            ExtendMode::Repeat
        } else {
            ExtendMode::Clamp
        },
    }))
}

/// Ending-shape radii per CSS Images 3 §3.2.1.
fn ending_shape(shape: RadialShape, size: &RadialSize, c: Point, tile: Rect) -> (f32, f32) {
    let (w, h) = (tile.width(), tile.height());
    let (cx, cy) = (c.x - tile.x(), c.y - tile.y());
    let (lx, rx, ty, by) = (cx.abs(), (w - cx).abs(), cy.abs(), (h - cy).abs());
    let (near_x, far_x) = (lx.min(rx), lx.max(rx));
    let (near_y, far_y) = (ty.min(by), ty.max(by));
    let corners = [(cx, cy), (w - cx, cy), (cx, h - cy), (w - cx, h - cy)];
    let dist = |(x, y): (f32, f32)| (x * x + y * y).sqrt();
    let closest = corners
        .iter()
        .copied()
        .min_by(|a, b| dist(*a).total_cmp(&dist(*b)))
        .unwrap_or((0.0, 0.0));
    let farthest = corners
        .iter()
        .copied()
        .max_by(|a, b| dist(*a).total_cmp(&dist(*b)))
        .unwrap_or((0.0, 0.0));
    // An ellipse through corner (x, y) with the aspect ratio sx : sy.
    let through = |(x, y): (f32, f32), sx: f32, sy: f32| -> (f32, f32) {
        if sx <= 0.0 || sy <= 0.0 {
            return (0.0, 0.0);
        }
        let k = sx / sy;
        let r = (x * x + (y * k) * (y * k)).sqrt();
        (r, r / k)
    };
    match (shape, size) {
        (RadialShape::Circle, RadialSize::ClosestSide) => {
            let r = near_x.min(near_y);
            (r, r)
        }
        (RadialShape::Circle, RadialSize::FarthestSide) => {
            let r = far_x.max(far_y);
            (r, r)
        }
        (RadialShape::Circle, RadialSize::ClosestCorner) => {
            let r = dist(closest);
            (r, r)
        }
        (RadialShape::Circle, RadialSize::FarthestCorner) => {
            let r = dist(farthest);
            (r, r)
        }
        (RadialShape::Circle, RadialSize::Explicit(r, _)) => {
            let r = r.resolve(w).max(0.0);
            (r, r)
        }
        (RadialShape::Ellipse, RadialSize::ClosestSide) => (near_x, near_y),
        (RadialShape::Ellipse, RadialSize::FarthestSide) => (far_x, far_y),
        (RadialShape::Ellipse, RadialSize::ClosestCorner) => through(closest, near_x, near_y),
        (RadialShape::Ellipse, RadialSize::FarthestCorner) => through(farthest, far_x, far_y),
        (RadialShape::Ellipse, RadialSize::Explicit(a, b)) => {
            (a.resolve(w).max(0.0), b.resolve(h).max(0.0))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn radial(
    shape: RadialShape,
    size: &RadialSize,
    position: &PositionValue,
    items: &[GradientItem],
    repeating: bool,
    tile: Rect,
    rect: Rect,
    radii: CornerRadii,
    current: Color,
) -> GradientPaint {
    let center = resolve_point(position, tile);
    let (mut rx, mut ry) = ending_shape(shape, size, center, tile);
    rx = finite_or(rx, 0.0);
    ry = finite_or(ry, 0.0);
    let stops = resolve_stops(items, rx, current, false);
    if stops.is_empty() {
        return GradientPaint::Nothing;
    }
    if let Some(c) = all_same_color(&stops) {
        return GradientPaint::Solid(c);
    }
    // §3.2.2 degenerate ending shapes.
    const SMALL: f32 = 0.01;
    const LARGE: f32 = 1.0e6;
    if rx <= 0.0 && ry <= 0.0 {
        return GradientPaint::Solid(if repeating {
            average(&stops)
        } else {
            stops[stops.len() - 1].1
        });
    } else if rx <= 0.0 {
        (rx, ry) = (SMALL, LARGE);
    } else if ry <= 0.0 {
        (rx, ry) = (LARGE, SMALL);
    }
    let (f, l) = (stops[0].0, stops[stops.len() - 1].0);
    let (list, scale, extend) = if repeating {
        let p = l - f;
        if p * rx < 1e-3 {
            return GradientPaint::Solid(average(&stops));
        }
        // Shift a whole number of periods so the first stop is >= 0.
        let shift = if f < 0.0 { (-f / p).ceil() * p } else { 0.0 };
        let shifted: Stops = stops.iter().map(|&(q, c)| (q + shift, c)).collect();
        let scale = (l + shift).max(1.0);
        (shifted, scale, ExtendMode::Repeat)
    } else {
        let clipped = clip_range(&stops, 0.0, f32::INFINITY);
        let last = clipped.last().map_or(0.0, |s| s.0);
        if last <= 0.0 {
            return GradientPaint::Solid(stops[stops.len() - 1].1);
        }
        (clipped, last.max(1.0), ExtendMode::Clamp)
    };
    GradientPaint::Item(DisplayItem::RadialGradient(RadialGradient {
        rect,
        radii,
        center,
        radius_x: rx * scale,
        radius_y: ry * scale,
        stops: to_stops(&list, |p| p / scale),
        extend,
    }))
}

#[allow(clippy::too_many_arguments)]
fn conic(
    from_angle: f32,
    position: &PositionValue,
    items: &[GradientItem],
    repeating: bool,
    tile: Rect,
    rect: Rect,
    radii: CornerRadii,
    current: Color,
) -> (GradientPaint, GradientNote) {
    let center = resolve_point(position, tile);
    let stops = resolve_stops(items, 1.0, current, true);
    if stops.is_empty() {
        return (GradientPaint::Nothing, GradientNote::None);
    }
    if let Some(c) = all_same_color(&stops) {
        return (GradientPaint::Solid(c), GradientNote::None);
    }
    let note = GradientNote::None;
    let list = if repeating {
        let (f, l) = (stops[0].0, stops[stops.len() - 1].0);
        let p = l - f;
        if p < 1e-5 {
            return (GradientPaint::Solid(average(&stops)), note);
        }
        let k0 = ((0.0 - f) / p).floor();
        let k1 = ((1.0 - f) / p).ceil();
        let periods = (k1 - k0).max(1.0);
        if periods * stops.len() as f32 > MAX_EXPANDED_STOPS as f32 {
            return (
                GradientPaint::Solid(average(&stops)),
                GradientNote::TooManyRepeats,
            );
        }
        let mut expanded: Stops = Vec::with_capacity(periods as usize * stops.len());
        let mut k = k0;
        while k < k1 {
            let off = k * p;
            expanded.extend(stops.iter().map(|&(q, c)| (q + off, c)));
            k += 1.0;
        }
        clip_range(&expanded, 0.0, 1.0)
    } else {
        clip_range(&stops, 0.0, 1.0)
    };
    if list.is_empty() {
        return (GradientPaint::Nothing, note);
    }
    (
        GradientPaint::Item(DisplayItem::ConicGradient(ConicGradient {
            rect,
            radii,
            center,
            angle: finite_or(from_angle, 0.0),
            stops: to_stops(&list, |p| p),
            extend: ExtendMode::Clamp,
        })),
        note,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_css::values::ColorValue;

    fn stop(c: Color, pos: Option<f32>) -> GradientItem {
        GradientItem::Stop {
            color: ColorValue::Rgba(c),
            position: pos.map(LengthPercentage::Percent),
        }
    }

    const RED: Color = Color::new(1.0, 0.0, 0.0, 1.0);
    const BLUE: Color = Color::new(0.0, 0.0, 1.0, 1.0);
    const LIME: Color = Color::new(0.0, 1.0, 0.0, 1.0);

    #[test]
    fn fixup_defaults_monotonic_and_spacing() {
        // red, lime 80%, blue 20% (clamped to 80%), red → 0, .8, .8, 1
        let s = resolve_stops(
            &[
                stop(RED, None),
                stop(LIME, Some(80.0)),
                stop(BLUE, Some(20.0)),
                stop(RED, None),
            ],
            100.0,
            Color::BLACK,
            false,
        );
        let p: Vec<f32> = s.iter().map(|x| x.0).collect();
        assert_eq!(p, vec![0.0, 0.8, 0.8, 1.0]);
        // red, lime, blue, red 90% → 0, .3, .6, .9
        let s = resolve_stops(
            &[
                stop(RED, None),
                stop(LIME, None),
                stop(BLUE, None),
                stop(RED, Some(90.0)),
            ],
            100.0,
            Color::BLACK,
            false,
        );
        let p: Vec<f32> = s.iter().map(|x| (x.0 * 1000.0).round() / 1000.0).collect();
        assert_eq!(p, vec![0.0, 0.3, 0.6, 0.9]);
    }

    #[test]
    fn hint_expands_to_samples() {
        let s = resolve_stops(
            &[
                stop(RED, Some(0.0)),
                GradientItem::Hint(LengthPercentage::Percent(20.0)),
                stop(BLUE, Some(100.0)),
            ],
            100.0,
            Color::BLACK,
            false,
        );
        assert_eq!(s.len(), 2 + HINT_SAMPLES);
        // At the hint position the color is the 50% mix.
        let mid = color_at(&s, 0.2);
        assert!((mid.r - 0.5).abs() < 0.08, "{mid:?}");
    }

    #[test]
    fn linear_corner_geometry() {
        // `to right` over 200x100: line from left middle to right middle.
        let g = Gradient::Linear {
            direction: LinearDirection::Corner(1, 0),
            items: vec![stop(RED, None), stop(BLUE, None)],
            repeating: false,
        };
        let tile = Rect::new(0.0, 0.0, 200.0, 100.0);
        let (p, _) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        let GradientPaint::Item(DisplayItem::LinearGradient(lg)) = p else {
            panic!("expected a linear gradient, got {p:?}");
        };
        assert!((lg.start.x - 0.0).abs() < 1e-3 && (lg.start.y - 50.0).abs() < 1e-3);
        assert!((lg.end.x - 200.0).abs() < 1e-3 && (lg.end.y - 50.0).abs() < 1e-3);
    }

    #[test]
    fn repeating_linear_maps_period_to_unit_range() {
        let g = Gradient::Linear {
            direction: LinearDirection::Angle(std::f32::consts::PI),
            items: vec![stop(RED, Some(10.0)), stop(BLUE, Some(30.0))],
            repeating: true,
        };
        let tile = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (p, _) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        let GradientPaint::Item(DisplayItem::LinearGradient(lg)) = p else {
            panic!("expected a linear gradient, got {p:?}");
        };
        assert_eq!(lg.extend, ExtendMode::Repeat);
        assert!((lg.start.y - 10.0).abs() < 1e-3 && (lg.end.y - 30.0).abs() < 1e-3);
        assert_eq!(lg.stops[0].offset, 0.0);
        assert_eq!(lg.stops[1].offset, 1.0);
    }

    #[test]
    fn radial_farthest_corner_circle() {
        let g = Gradient::Radial {
            shape: RadialShape::Circle,
            size: RadialSize::FarthestCorner,
            position: PositionValue::center(),
            items: vec![stop(RED, None), stop(BLUE, None)],
            repeating: false,
        };
        let tile = Rect::new(0.0, 0.0, 60.0, 80.0);
        let (p, _) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        let GradientPaint::Item(DisplayItem::RadialGradient(rg)) = p else {
            panic!("expected a radial gradient, got {p:?}");
        };
        assert!((rg.radius_x - 50.0).abs() < 1e-3 && (rg.radius_y - 50.0).abs() < 1e-3);
    }

    #[test]
    fn radial_stops_beyond_ending_shape_scale_the_radius() {
        let g = Gradient::Radial {
            shape: RadialShape::Ellipse,
            size: RadialSize::ClosestSide,
            position: PositionValue::center(),
            items: vec![stop(RED, None), stop(BLUE, Some(200.0))],
            repeating: false,
        };
        let tile = Rect::new(0.0, 0.0, 100.0, 50.0);
        let (p, _) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        let GradientPaint::Item(DisplayItem::RadialGradient(rg)) = p else {
            panic!("expected a radial gradient, got {p:?}");
        };
        assert!((rg.radius_x - 100.0).abs() < 1e-3 && (rg.radius_y - 50.0).abs() < 1e-3);
        assert_eq!(rg.stops.last().map(|s| s.offset), Some(1.0));
    }

    #[test]
    fn zero_period_repeating_is_average() {
        let g = Gradient::Linear {
            direction: LinearDirection::Angle(0.0),
            items: vec![stop(RED, Some(50.0)), stop(BLUE, Some(50.0))],
            repeating: true,
        };
        let tile = Rect::new(0.0, 0.0, 10.0, 10.0);
        let (p, _) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        assert!(matches!(p, GradientPaint::Solid(c) if (c.r - 0.5).abs() < 1e-3));
    }

    #[test]
    fn repeating_conic_expands() {
        let g = Gradient::Conic {
            from_angle: 0.0,
            position: PositionValue::center(),
            items: vec![stop(RED, Some(0.0)), stop(BLUE, Some(25.0))],
            repeating: true,
        };
        let tile = Rect::new(0.0, 0.0, 10.0, 10.0);
        let (p, note) = paint_gradient(&g, tile, tile, CornerRadii::ZERO, Color::BLACK);
        assert_eq!(note, GradientNote::None);
        let GradientPaint::Item(DisplayItem::ConicGradient(cg)) = p else {
            panic!("expected a conic gradient, got {p:?}");
        };
        assert_eq!(cg.stops.len(), 8);
        assert!(cg.stops.iter().all(|s| (0.0..=1.0).contains(&s.offset)));
    }
}
