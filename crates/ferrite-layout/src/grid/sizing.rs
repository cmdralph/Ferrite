//! The track sizing algorithm (CSS Grid 2 §12.3–§12.8): initialize track
//! sizes (§12.4), resolve intrinsic track sizes with the distribution of
//! extra space across spanned tracks (§12.5, §12.5.1), maximize tracks
//! (§12.6), expand flexible tracks with "find the size of an fr" (§12.7,
//! §12.7.1) and stretch `auto` tracks (§12.8).
//!
//! The caller supplies the items' intrinsic size contributions (outer
//! sizes) in the axis being sized; gutters count as fixed-size tracks
//! spanned by every item that crosses them (§11.1). Growth limits use
//! `f32::INFINITY` for "infinite"; every size leaving this module is
//! finite.

use crate::style::{MAX_LENGTH, clamp_len, non_neg};

/// A min track sizing function (§7.2.1), percentages already resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MinFn {
    Fixed(f32),
    MinContent,
    MaxContent,
    Auto,
}

/// A max track sizing function (§7.2.1). `fit-content(<limit>)` is a
/// max-content maximum clamped at its argument (with an `auto` minimum).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MaxFn {
    Fixed(f32),
    MinContent,
    MaxContent,
    Auto,
    FitContent(f32),
    Flex(f32),
}

impl MaxFn {
    fn is_intrinsic(self) -> bool {
        matches!(
            self,
            MaxFn::MinContent | MaxFn::MaxContent | MaxFn::Auto | MaxFn::FitContent(_)
        )
    }

    fn is_max_content(self) -> bool {
        matches!(self, MaxFn::MaxContent | MaxFn::Auto | MaxFn::FitContent(_))
    }

    pub(super) fn flex(self) -> Option<f32> {
        match self {
            MaxFn::Flex(f) => Some(f),
            _ => None,
        }
    }

    fn fit_limit(self) -> Option<f32> {
        match self {
            MaxFn::FitContent(l) => Some(l),
            _ => None,
        }
    }
}

/// One grid track during sizing.
#[derive(Clone, Copy, Debug)]
pub(super) struct Track {
    pub min: MinFn,
    pub max: MaxFn,
    pub base: f32,
    /// Growth limit (`f32::INFINITY` while infinite).
    pub limit: f32,
    /// An empty `auto-fit` track (§7.2.3.2): fixed 0, its gutters collapse.
    pub collapsed: bool,
    growable: bool,
    planned: Option<f32>,
}

impl Track {
    pub(super) fn new(min: MinFn, max: MaxFn) -> Self {
        Track {
            min,
            max,
            base: 0.0,
            limit: 0.0,
            collapsed: false,
            growable: false,
            planned: None,
        }
    }

    pub(super) fn collapsed() -> Self {
        Track {
            collapsed: true,
            ..Track::new(MinFn::Fixed(0.0), MaxFn::Fixed(0.0))
        }
    }

    pub(super) fn is_flex(&self) -> bool {
        matches!(self.max, MaxFn::Flex(_))
    }
}

/// The sizing constraint the grid container is sized under (§12.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Constraint {
    /// Ordinary layout (the available space may still be indefinite).
    None,
    MinContent,
    MaxContent,
}

/// An item's intrinsic size contributions in the axis being sized
/// (outer sizes, margins included), and the tracks `[start, end)` it spans.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Contribution {
    pub start: usize,
    pub end: usize,
    pub min_content: f32,
    pub max_content: f32,
    /// Minimum contribution (§6.6, §12.5).
    pub minimum: f32,
}

/// Inputs of the track sizing algorithm besides tracks and items.
#[derive(Clone, Copy, Debug)]
pub(super) struct Params {
    pub gap: f32,
    /// Definite available grid space (the content box size).
    pub available: Option<f32>,
    pub constraint: Constraint,
    /// `justify-content`/`align-content` is `normal` or `stretch` (§12.8).
    pub stretch_auto: bool,
    /// Definite min/max content-box sizes, used when `available` is
    /// indefinite (§12.6, §12.7, §12.8).
    pub min_size: Option<f32>,
    pub max_size: Option<f32>,
}

/// Total size of the tracks with the gutters between non-collapsed tracks.
pub(super) fn grid_size(tracks: &[Track], gap: f32) -> f32 {
    let mut n = 0usize;
    let mut sum = 0.0f32;
    for t in tracks {
        sum += t.base;
        if !t.collapsed {
            n += 1;
        }
    }
    clamp_len(sum + gap * n.saturating_sub(1) as f32)
}

/// Sum of the sizes of tracks `[s, e)` with the gutters between them.
fn span_size(tracks: &[Track], s: usize, e: usize, gap: f32, f: impl Fn(&Track) -> f32) -> f32 {
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for t in tracks.get(s..e).unwrap_or(&[]) {
        sum += f(t);
        if !t.collapsed {
            n += 1;
        }
    }
    sum + gap * n.saturating_sub(1) as f32
}

/// Run the track sizing algorithm (§12.3) on `tracks`.
pub(super) fn size_tracks(tracks: &mut [Track], items: &[Contribution], p: &Params) {
    let gap = non_neg(p.gap);
    // §12.4 Initialize track sizes.
    for t in tracks.iter_mut() {
        t.base = match t.min {
            MinFn::Fixed(v) => non_neg(v),
            _ => 0.0,
        };
        t.limit = match t.max {
            MaxFn::Fixed(v) => non_neg(v),
            _ => f32::INFINITY,
        };
        if t.limit < t.base {
            t.limit = t.base;
        }
        t.growable = false;
        t.planned = None;
    }
    resolve_intrinsic(tracks, items, gap, p.constraint);
    maximize(tracks, gap, p);
    expand_flexible(tracks, items, gap, p);
    stretch_auto(tracks, gap, p);
    for t in tracks.iter_mut() {
        t.base = non_neg(t.base);
        t.limit = if t.limit.is_finite() {
            non_neg(t.limit)
        } else {
            t.base
        };
    }
}

/// Which size a distribution increases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Affected {
    Base,
    Limit,
}

/// What kind of contribution is being accommodated (selects the tracks
/// that grow beyond their limits, §12.5.1 step 2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Minimum,
    MinContent,
    MaxContent,
}

/// §12.5 Resolve intrinsic track sizes.
fn resolve_intrinsic(tracks: &mut [Track], items: &[Contribution], gap: f32, c: Constraint) {
    let n = tracks.len();
    let valid = |it: &&Contribution| it.start < it.end && it.end <= n;
    let crosses_flex = |tracks: &[Track], it: &Contribution| {
        tracks
            .get(it.start..it.end)
            .is_some_and(|ts| ts.iter().any(Track::is_flex))
    };
    // Steps 2 and 3: items not crossing flexible tracks, by span. (Span-1
    // items go through the same distribution, which reduces to step 2.)
    let mut by_span: Vec<&Contribution> = items
        .iter()
        .filter(valid)
        .filter(|it| !crosses_flex(tracks, it))
        .collect();
    by_span.sort_by_key(|it| it.end - it.start);
    let mut i = 0;
    while i < by_span.len() {
        let span = by_span[i].end - by_span[i].start;
        let mut j = i;
        while j < by_span.len() && by_span[j].end - by_span[j].start == span {
            j += 1;
        }
        accommodate(tracks, &by_span[i..j], gap, c, false);
        i = j;
    }
    // Step 4: items crossing flexible tracks, all together, growing only
    // the flexible tracks.
    let flex_items: Vec<&Contribution> = items
        .iter()
        .filter(valid)
        .filter(|it| crosses_flex(tracks, it))
        .collect();
    if !flex_items.is_empty() {
        accommodate(tracks, &flex_items, gap, c, true);
    }
    // Step 5.
    for t in tracks.iter_mut() {
        if !t.limit.is_finite() {
            t.limit = t.base;
        }
    }
}

/// The limited min-/max-content contribution (§12.5 step 2, "auto
/// minimums"): the contribution limited by the spanned tracks' fixed max
/// track sizing functions (when they are all fixed), floored by the
/// minimum contribution.
fn limited(tracks: &[Track], it: &Contribution, v: f32, gap: f32) -> f32 {
    let ts = tracks.get(it.start..it.end).unwrap_or(&[]);
    let mut sum = 0.0f32;
    for t in ts {
        match t.max {
            MaxFn::Fixed(x) | MaxFn::FitContent(x) => sum += x,
            _ => return v,
        }
    }
    let n = ts.iter().filter(|t| !t.collapsed).count();
    let cap = sum + gap * n.saturating_sub(1) as f32;
    v.min(cap).max(it.minimum)
}

/// §12.5 step 3 (and step 4 with `flex`) for one group of items.
fn accommodate(tracks: &mut [Track], items: &[&Contribution], gap: f32, c: Constraint, flex: bool) {
    let constrained = c != Constraint::None;
    let only_flex = |t: &Track| !flex || t.is_flex();
    // 1. Intrinsic minimums.
    let sizes: Vec<f32> = items
        .iter()
        .map(|it| {
            if constrained {
                limited(tracks, it, it.min_content, gap)
            } else {
                it.minimum
            }
        })
        .collect();
    distribute(
        tracks,
        items,
        &sizes,
        gap,
        &|t: &Track| only_flex(t) && !matches!(t.min, MinFn::Fixed(_)),
        Affected::Base,
        Kind::Minimum,
        flex,
    );
    // 2. Content-based minimums.
    let sizes: Vec<f32> = items.iter().map(|it| it.min_content).collect();
    distribute(
        tracks,
        items,
        &sizes,
        gap,
        &|t: &Track| only_flex(t) && matches!(t.min, MinFn::MinContent | MinFn::MaxContent),
        Affected::Base,
        Kind::MinContent,
        flex,
    );
    // 3. Max-content minimums.
    if c == Constraint::MaxContent {
        let sizes: Vec<f32> = items
            .iter()
            .map(|it| limited(tracks, it, it.max_content, gap))
            .collect();
        distribute(
            tracks,
            items,
            &sizes,
            gap,
            &|t: &Track| only_flex(t) && matches!(t.min, MinFn::Auto | MinFn::MaxContent),
            Affected::Base,
            Kind::MaxContent,
            flex,
        );
    }
    let sizes: Vec<f32> = items.iter().map(|it| it.max_content).collect();
    distribute(
        tracks,
        items,
        &sizes,
        gap,
        &|t: &Track| only_flex(t) && t.min == MinFn::MaxContent,
        Affected::Base,
        Kind::MaxContent,
        flex,
    );
    // 4.
    for t in tracks.iter_mut() {
        if t.limit < t.base {
            t.limit = t.base;
        }
    }
    if flex {
        // Flexible tracks have flexible max track sizing functions: the
        // growth-limit steps do not apply to them.
        return;
    }
    // 5. Intrinsic maximums.
    let was_infinite: Vec<bool> = tracks.iter().map(|t| !t.limit.is_finite()).collect();
    let sizes: Vec<f32> = items.iter().map(|it| it.min_content).collect();
    distribute(
        tracks,
        items,
        &sizes,
        gap,
        &|t: &Track| t.max.is_intrinsic(),
        Affected::Limit,
        Kind::MinContent,
        false,
    );
    for (t, inf) in tracks.iter_mut().zip(was_infinite) {
        t.growable = inf && t.limit.is_finite();
    }
    // 6. Max-content maximums.
    let sizes: Vec<f32> = items.iter().map(|it| it.max_content).collect();
    distribute(
        tracks,
        items,
        &sizes,
        gap,
        &|t: &Track| t.max.is_max_content(),
        Affected::Limit,
        Kind::MaxContent,
        false,
    );
    for t in tracks.iter_mut() {
        t.growable = false;
        if t.limit < t.base {
            t.limit = t.base;
        }
    }
}

/// The affected size of a track (an infinite growth limit counts as the
/// base size).
fn affected_size(t: &Track, a: Affected) -> f32 {
    match a {
        Affected::Base => t.base,
        Affected::Limit => {
            if t.limit.is_finite() {
                t.limit
            } else {
                t.base
            }
        }
    }
}

/// How far the affected size may grow in "distribute space up to limits"
/// (§12.5.1 step 2.2).
fn grow_limit(t: &Track, a: Affected) -> f32 {
    match a {
        Affected::Base => {
            let l = t.limit;
            match t.max.fit_limit() {
                Some(f) => l.min(f.max(t.base)),
                None => l,
            }
        }
        Affected::Limit => {
            if t.limit.is_finite() && !t.growable {
                t.limit
            } else if let Some(f) = t.max.fit_limit() {
                f.max(affected_size(t, a))
            } else {
                f32::INFINITY
            }
        }
    }
}

/// Give `space` to `inc` equally, freezing each entry when
/// `current + inc` reaches its limit. Returns the space left over.
fn water_fill(inc: &mut [f32], current: &[f32], limits: &[f32], mut space: f32) -> f32 {
    let n = inc.len();
    if n == 0 || space <= 0.0 {
        return space.max(0.0);
    }
    let rooms: Vec<f32> = (0..n)
        .map(|i| (limits[i] - (current[i] + inc[i])).max(0.0))
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| rooms[a].total_cmp(&rooms[b]));
    let mut left = n;
    for i in order {
        let share = space / left as f32;
        let r = rooms[i];
        let take = if r <= share { r } else { share };
        inc[i] += take;
        space -= take;
        left -= 1;
    }
    space.max(0.0)
}

/// §12.5.1 Distributing extra space across spanned tracks.
#[allow(clippy::too_many_arguments)]
fn distribute(
    tracks: &mut [Track],
    items: &[&Contribution],
    sizes: &[f32],
    gap: f32,
    pred: &dyn Fn(&Track) -> bool,
    a: Affected,
    kind: Kind,
    flex: bool,
) {
    for t in tracks.iter_mut() {
        t.planned = None;
    }
    let mut any = false;
    let mut affected: Vec<usize> = Vec::new();
    let mut inc: Vec<f32> = Vec::new();
    let mut current: Vec<f32> = Vec::new();
    let mut limits: Vec<f32> = Vec::new();
    for (it, &size) in items.iter().zip(sizes) {
        affected.clear();
        affected.extend((it.start..it.end).filter(|&i| tracks.get(i).is_some_and(pred)));
        if affected.is_empty() {
            continue;
        }
        any = true;
        let used = span_size(tracks, it.start, it.end, gap, |t| affected_size(t, a));
        let mut space = non_neg(clamp_len(size) - used);
        inc.clear();
        inc.resize(affected.len(), 0.0);
        if space > 0.0 {
            current.clear();
            current.extend(affected.iter().map(|&i| affected_size(&tracks[i], a)));
            if flex {
                // §12.5 step 4: by flex factor ratios, without limits.
                let factors: Vec<f32> = affected
                    .iter()
                    .map(|&i| tracks[i].max.flex().unwrap_or(0.0).max(0.0))
                    .collect();
                let sum: f32 = factors.iter().sum();
                let n = affected.len() as f32;
                for (k, f) in factors.iter().enumerate() {
                    inc[k] = if sum >= 1.0 {
                        space * f / sum
                    } else {
                        space * f + space * (1.0 - sum) / n
                    };
                }
            } else {
                limits.clear();
                limits.extend(affected.iter().map(|&i| grow_limit(&tracks[i], a)));
                space = water_fill(&mut inc, &current, &limits, space);
                if space > 0.0 {
                    // Distribute space beyond limits.
                    let beyond: Vec<usize> = match (a, kind) {
                        (Affected::Base, Kind::MaxContent) => (0..affected.len())
                            .filter(|&k| tracks[affected[k]].max.is_max_content())
                            .collect(),
                        (Affected::Base, _) => (0..affected.len())
                            .filter(|&k| tracks[affected[k]].max.is_intrinsic())
                            .collect(),
                        (Affected::Limit, _) => (0..affected.len()).collect(),
                    };
                    let set: Vec<usize> = if beyond.is_empty() {
                        (0..affected.len()).collect()
                    } else {
                        beyond
                    };
                    // fit-content() maximums stop at their argument.
                    let mut sub_inc: Vec<f32> = set.iter().map(|&k| inc[k]).collect();
                    let sub_cur: Vec<f32> = set.iter().map(|&k| current[k]).collect();
                    let sub_lim: Vec<f32> = set
                        .iter()
                        .map(|&k| {
                            tracks[affected[k]]
                                .max
                                .fit_limit()
                                .map_or(f32::INFINITY, |f| f.max(current[k] + inc[k]))
                        })
                        .collect();
                    let left = water_fill(&mut sub_inc, &sub_cur, &sub_lim, space);
                    if left > 0.0 && a == Affected::Base {
                        let share = left / sub_inc.len().max(1) as f32;
                        for v in &mut sub_inc {
                            *v += share;
                        }
                    }
                    for (j, &k) in set.iter().enumerate() {
                        inc[k] = sub_inc[j];
                    }
                }
            }
        }
        for (k, &i) in affected.iter().enumerate() {
            let t = &mut tracks[i];
            let v = clamp_len(inc[k]);
            t.planned = Some(t.planned.map_or(v, |p| p.max(v)));
        }
    }
    if !any {
        return;
    }
    for t in tracks.iter_mut() {
        if let Some(p) = t.planned.take() {
            match a {
                Affected::Base => t.base = clamp_len(t.base + p),
                Affected::Limit => {
                    t.limit = if t.limit.is_finite() {
                        clamp_len(t.limit + p)
                    } else {
                        clamp_len(t.base + p)
                    }
                }
            }
        }
    }
}

/// §12.6 Maximize tracks.
fn maximize(tracks: &mut [Track], gap: f32, p: &Params) {
    let used = grid_size(tracks, gap);
    let free = match p.constraint {
        Constraint::MaxContent => f32::INFINITY,
        Constraint::MinContent => 0.0,
        // Indefinite space (an auto-height grid's rows): the tracks grow
        // to their limits; the container's max size does not limit them
        // (it clamps the container, whose content then overflows), as in
        // Gecko, Blink and WebKit
        // (css/css-grid/layout-algorithm/grid-track-ignores-max-size-*).
        Constraint::None => match p.available {
            Some(a) => a - used,
            None => f32::INFINITY,
        },
    };
    if free.is_nan() || free <= 0.0 {
        return;
    }
    if free.is_infinite() {
        for t in tracks.iter_mut() {
            if t.limit.is_finite() && t.limit > t.base {
                t.base = t.limit;
            }
        }
        return;
    }
    let current: Vec<f32> = tracks.iter().map(|t| t.base).collect();
    let limits: Vec<f32> = tracks.iter().map(|t| t.limit).collect();
    let mut inc = vec![0.0; tracks.len()];
    water_fill(&mut inc, &current, &limits, free);
    for (t, i) in tracks.iter_mut().zip(inc) {
        t.base = clamp_len(t.base + i);
    }
}

/// §12.7.1 Find the size of an fr over `tracks[s..e]` for `space`.
fn find_fr(tracks: &[Track], s: usize, e: usize, space: f32, gap: f32) -> f32 {
    let ts = tracks.get(s..e).unwrap_or(&[]);
    let n_gaps = ts.iter().filter(|t| !t.collapsed).count().saturating_sub(1);
    let space = space - gap * n_gaps as f32;
    let mut inflexible = vec![false; ts.len()];
    for _ in 0..=ts.len() {
        let mut leftover = space;
        let mut flex_sum = 0.0f32;
        for (t, &inf) in ts.iter().zip(&inflexible) {
            match t.max.flex() {
                Some(f) if !inf => flex_sum += f.max(0.0),
                _ => leftover -= t.base,
            }
        }
        let hyp = leftover / flex_sum.max(1.0);
        let mut changed = false;
        for (t, inf) in ts.iter().zip(inflexible.iter_mut()) {
            if let Some(f) = t.max.flex()
                && !*inf
                && hyp * f.max(0.0) < t.base
            {
                *inf = true;
                changed = true;
            }
        }
        if !changed {
            return clamp_len(hyp);
        }
    }
    0.0
}

/// §12.7 Expand flexible tracks.
fn expand_flexible(tracks: &mut [Track], items: &[Contribution], gap: f32, p: &Params) {
    if !tracks.iter().any(Track::is_flex) || p.constraint == Constraint::MinContent {
        return;
    }
    let n = tracks.len();
    let fr = match (p.constraint, p.available) {
        (Constraint::None, Some(a)) => {
            if a - grid_size(tracks, gap) <= 0.0 {
                return;
            }
            find_fr(tracks, 0, n, a, gap)
        }
        _ => {
            let mut fr = 0.0f32;
            for t in tracks.iter() {
                if let Some(f) = t.max.flex() {
                    fr = fr.max(if f > 1.0 { t.base / f } else { t.base });
                }
            }
            for it in items {
                if it.start < it.end
                    && it.end <= n
                    && tracks[it.start..it.end].iter().any(Track::is_flex)
                {
                    fr = fr.max(find_fr(tracks, it.start, it.end, it.max_content, gap));
                }
            }
            if p.constraint == Constraint::None {
                // Respect the container's min/max size (§12.7).
                let size_with = |fr: f32| {
                    let mut sum = 0.0f32;
                    let mut cnt = 0usize;
                    for t in tracks.iter() {
                        sum += match t.max.flex() {
                            Some(f) => t.base.max(fr * f),
                            None => t.base,
                        };
                        if !t.collapsed {
                            cnt += 1;
                        }
                    }
                    sum + gap * cnt.saturating_sub(1) as f32
                };
                if let Some(m) = p.min_size
                    && size_with(fr) < m
                {
                    fr = find_fr(tracks, 0, n, m, gap);
                } else if let Some(m) = p.max_size
                    && size_with(fr) > m
                {
                    fr = find_fr(tracks, 0, n, m, gap);
                }
            }
            fr
        }
    };
    if !fr.is_finite() {
        return;
    }
    for t in tracks.iter_mut() {
        if let Some(f) = t.max.flex() {
            let v = clamp_len(fr * f.max(0.0));
            if v > t.base {
                t.base = v.min(MAX_LENGTH);
            }
        }
    }
}

/// §12.8 Stretch `auto` tracks.
fn stretch_auto(tracks: &mut [Track], gap: f32, p: &Params) {
    if !p.stretch_auto || p.constraint != Constraint::None {
        return;
    }
    let Some(space) = p.available.or(p.min_size) else {
        return;
    };
    let free = space - grid_size(tracks, gap);
    if free.is_nan() || free <= 0.0 {
        return;
    }
    let count = tracks
        .iter()
        .filter(|t| t.max == MaxFn::Auto && !t.collapsed)
        .count();
    if count == 0 {
        return;
    }
    let share = free / count as f32;
    for t in tracks.iter_mut() {
        if t.max == MaxFn::Auto && !t.collapsed {
            t.base = clamp_len(t.base + share);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(available: Option<f32>) -> Params {
        Params {
            gap: 0.0,
            available,
            constraint: Constraint::None,
            stretch_auto: true,
            min_size: None,
            max_size: None,
        }
    }

    fn item(start: usize, end: usize, min: f32, max: f32) -> Contribution {
        Contribution {
            start,
            end,
            min_content: min,
            max_content: max,
            minimum: min,
        }
    }

    fn bases(t: &[Track]) -> Vec<f32> {
        t.iter().map(|t| t.base).collect()
    }

    #[test]
    fn fixed_auto_and_fr() {
        let mut t = vec![
            Track::new(MinFn::Fixed(100.0), MaxFn::Fixed(100.0)),
            Track::new(MinFn::Auto, MaxFn::Auto),
            Track::new(MinFn::Auto, MaxFn::Flex(1.0)),
            Track::new(MinFn::Auto, MaxFn::Flex(2.0)),
        ];
        let items = [item(1, 2, 20.0, 50.0)];
        size_tracks(&mut t, &items, &params(Some(400.0)));
        // 400 - 100 - 50 = 250 for 3fr.
        assert_eq!(bases(&t), vec![100.0, 50.0, 250.0 / 3.0, 500.0 / 3.0]);
    }

    #[test]
    fn auto_tracks_stretch_and_minmax_maximize() {
        let mut t = vec![
            Track::new(MinFn::Auto, MaxFn::Auto),
            Track::new(MinFn::Fixed(10.0), MaxFn::Fixed(30.0)),
        ];
        size_tracks(&mut t, &[item(0, 1, 10.0, 20.0)], &params(Some(100.0)));
        assert_eq!(bases(&t), vec![70.0, 30.0]);
    }

    #[test]
    fn spanning_item_grows_tracks_equally() {
        let mut t = vec![
            Track::new(MinFn::Auto, MaxFn::Auto),
            Track::new(MinFn::Auto, MaxFn::Auto),
        ];
        let p = Params {
            gap: 10.0,
            stretch_auto: false,
            ..params(Some(1000.0))
        };
        size_tracks(&mut t, &[item(0, 2, 110.0, 210.0)], &p);
        assert_eq!(bases(&t), vec![100.0, 100.0]);
    }

    #[test]
    fn flexible_tracks_respect_min_content_and_indefinite_space() {
        // minmax(auto, 1fr) twice, one item wider than its share.
        let mut t = vec![
            Track::new(MinFn::Auto, MaxFn::Flex(1.0)),
            Track::new(MinFn::Auto, MaxFn::Flex(1.0)),
        ];
        let items = [item(0, 1, 150.0, 150.0), item(1, 2, 10.0, 20.0)];
        size_tracks(&mut t, &items, &params(Some(200.0)));
        assert_eq!(bases(&t), vec![150.0, 50.0]);
        // Indefinite space: the fr size is the largest max-content share.
        let mut t = vec![
            Track::new(MinFn::Auto, MaxFn::Flex(1.0)),
            Track::new(MinFn::Auto, MaxFn::Flex(2.0)),
        ];
        let items = [item(0, 1, 10.0, 30.0), item(1, 2, 10.0, 40.0)];
        size_tracks(&mut t, &items, &params(None));
        assert_eq!(bases(&t), vec![30.0, 60.0]);
    }

    #[test]
    fn fit_content_clamps_growth() {
        let mut t = vec![Track::new(MinFn::Auto, MaxFn::FitContent(50.0))];
        let p = Params {
            stretch_auto: false,
            ..params(Some(500.0))
        };
        size_tracks(&mut t, &[item(0, 1, 20.0, 80.0)], &p);
        assert_eq!(bases(&t), vec![50.0]);
        let mut t = vec![Track::new(MinFn::Auto, MaxFn::FitContent(50.0))];
        size_tracks(&mut t, &[item(0, 1, 70.0, 80.0)], &p);
        assert_eq!(bases(&t), vec![70.0], "the minimum wins over the limit");
    }

    #[test]
    fn hostile_values_stay_finite() {
        let mut t = vec![
            Track::new(MinFn::Auto, MaxFn::Flex(f32::MAX)),
            Track::new(MinFn::Fixed(1e30), MaxFn::Flex(0.0)),
        ];
        let items = [item(0, 2, f32::MAX, f32::INFINITY)];
        size_tracks(&mut t, &items, &params(Some(1e30)));
        assert!(t.iter().all(|t| t.base.is_finite() && t.limit.is_finite()));
    }
}
