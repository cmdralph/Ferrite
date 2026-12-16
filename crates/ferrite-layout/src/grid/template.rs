//! The explicit grid of one axis (CSS Grid 2 §7): track lists with
//! `repeat()` (including `auto-fill`/`auto-fit`, §7.2.3), named lines
//! (§7.2.2), the lines implicitly named by `grid-template-areas` (§7.3.2),
//! the implicit track sizes of `grid-auto-rows`/`-columns` (§7.6), and the
//! resolution of line-based placement values to line numbers (§8.3).
//!
//! Line numbers here are *explicit* line indices: line 0 is the start edge
//! of the explicit grid and line `count` its end edge; implicit lines are
//! negative or greater than `count`. Every index is clamped to
//! `[-MAX_LINE, MAX_LINE]` (§5.4 "Limiting Large Grids").

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_css::values::{
    GridLine, GridTemplate, LengthPercentage, RepeatCount, TrackBreadth, TrackListItem, TrackSize,
};

use crate::style::{clamp_len, lp_opt, non_neg};

/// Largest magnitude of a line index (Grid 2 §5.4 suggests at least
/// [-10000, 10000], which is what Gecko uses).
pub(super) const MAX_LINE: i32 = 10_000;

/// Upper bound on the number of explicit tracks in one axis.
const MAX_EXPLICIT_TRACKS: usize = MAX_LINE as usize;

/// The size of the grid container's content box in one axis, for the
/// number of `auto-fill`/`auto-fit` repetitions (§7.2.3.2).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RepeatSpace {
    /// Definite content-box size.
    pub size: Option<f32>,
    /// Definite content-box maximum size.
    pub max: Option<f32>,
    /// Definite content-box minimum size.
    pub min: Option<f32>,
    /// Gutter size between tracks.
    pub gap: f32,
}

/// One axis of the explicit grid.
#[derive(Clone, Debug, Default)]
pub(super) struct AxisTemplate {
    /// Explicit track sizes (after `repeat()` expansion). Tracks created by
    /// `grid-template-areas` beyond the track list are not stored here:
    /// they take `grid-auto-*` sizes (§7.3).
    tracks: Vec<TrackSize>,
    /// Number of explicit tracks (`max(track list, template areas)`).
    count: i32,
    /// Line name → sorted explicit line indices.
    names: HashMap<Arc<str>, Vec<i32>>,
    /// `grid-auto-rows`/`-columns`.
    auto: Arc<[TrackSize]>,
    /// Repetitions of the `auto-fill` / `auto-fit` `repeat()` of the
    /// track list, if it has one (§7.2.3.2).
    auto_reps: Option<usize>,
    /// The `auto-fit` repetition's explicit track range (its empty tracks
    /// collapse after placement, §7.2.3.2).
    pub auto_fit: Option<(i32, i32)>,
    /// Named areas of `grid-template-areas` (name, start line, end line),
    /// for the implicit names subgrids inherit (§9).
    areas: Vec<(Arc<str>, i32, i32)>,
}

/// A placement value resolved for one edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edge {
    Auto,
    Line(i32),
    Span(u32),
}

impl AxisTemplate {
    /// Build an axis from `grid-template-rows`/`-columns`, the number of
    /// tracks `grid-template-areas` defines in this axis with the names of
    /// its areas (name, start line, end line), and `grid-auto-*`.
    pub(super) fn new(
        template: &GridTemplate,
        area_tracks: usize,
        areas: &[(Arc<str>, i32, i32)],
        auto: &Arc<[TrackSize]>,
        space: RepeatSpace,
    ) -> Self {
        let mut t = AxisTemplate {
            auto: if auto.is_empty() {
                Arc::from(vec![TrackSize::Breadth(TrackBreadth::Auto)])
            } else {
                auto.clone()
            },
            ..AxisTemplate::default()
        };
        let mut line_names: Vec<Vec<Arc<str>>> = vec![Vec::new()];
        if let GridTemplate::Tracks(items) = template {
            let reps = auto_repetitions(items, space);
            t.auto_reps = items
                .iter()
                .any(|it| {
                    matches!(
                        it,
                        TrackListItem::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, _)
                    )
                })
                .then_some(reps);
            expand(items, reps, &mut t.tracks, &mut line_names, &mut t.auto_fit);
        }
        t.count = i32::try_from(t.tracks.len().max(area_tracks.min(MAX_EXPLICIT_TRACKS)))
            .unwrap_or(MAX_LINE)
            .min(MAX_LINE);
        for (line, names) in line_names.into_iter().enumerate() {
            let line = i32::try_from(line).unwrap_or(MAX_LINE);
            for n in names {
                t.names.entry(n).or_default().push(line);
            }
        }
        // §7.3.2: every named area implicitly names its edge lines
        // `<name>-start` and `<name>-end`.
        for (name, s, e) in areas {
            for (suffix, line) in [("-start", *s), ("-end", *e)] {
                let n: Arc<str> = Arc::from(format!("{name}{suffix}"));
                t.names.entry(n).or_default().push(line);
            }
        }
        for v in t.names.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        t.areas = areas.to_vec();
        t
    }

    /// The axis of a subgrid spanning `count` parent tracks (§9): its
    /// explicit grid is exactly those tracks, with the line names inherited
    /// from the parent. Its track sizes come from the parent.
    pub(super) fn subgrid(count: usize, names: &[(Arc<str>, i32)]) -> Self {
        let mut t = AxisTemplate {
            auto: Arc::from(vec![TrackSize::Breadth(TrackBreadth::Auto)]),
            count: i32::try_from(count.min(MAX_EXPLICIT_TRACKS)).unwrap_or(MAX_LINE),
            ..AxisTemplate::default()
        };
        for (n, line) in names {
            t.names.entry(n.clone()).or_default().push(*line);
        }
        for v in t.names.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        t
    }

    /// The line names a subgrid spanning explicit lines `from ..= from +
    /// count` inherits (§9): the names of those lines, and the implicit
    /// `-start`/`-end` names of the named areas it overlaps, clamped to
    /// its first and last lines. Lines are renumbered from 0.
    pub(super) fn names_in(&self, from: i32, count: usize) -> Vec<(Arc<str>, i32)> {
        let n = i32::try_from(count).unwrap_or(MAX_LINE);
        let to = from.saturating_add(n);
        let mut out = Vec::new();
        for (name, lines) in &self.names {
            for &l in lines {
                if l >= from && l <= to {
                    out.push((name.clone(), l - from));
                }
            }
        }
        for (name, s, e) in &self.areas {
            if *s < to && *e > from {
                out.push((Arc::from(format!("{name}-start")), (*s).max(from) - from));
                out.push((Arc::from(format!("{name}-end")), (*e).min(to) - from));
            }
        }
        out
    }

    /// Repetitions of the track list's auto repeat, if it has one.
    pub(super) fn auto_repeats(&self) -> Option<usize> {
        self.auto_reps
    }

    /// Number of explicit tracks.
    pub(super) fn count(&self) -> i32 {
        self.count
    }

    /// The sizing function of the track at explicit index `i` (implicit
    /// tracks use the `grid-auto-*` pattern, §7.6: forwards after the
    /// explicit grid, backwards before it).
    pub(super) fn track(&self, i: i32) -> &TrackSize {
        if let Ok(u) = usize::try_from(i)
            && let Some(t) = self.tracks.get(u)
        {
            return t;
        }
        let n = self.auto.len().max(1) as i64;
        let first_auto = self.tracks.len() as i64;
        let idx = if i >= 0 {
            (i64::from(i) - first_auto).rem_euclid(n)
        } else {
            n - 1 - ((-i64::from(i) - 1).rem_euclid(n))
        };
        let idx = usize::try_from(idx).unwrap_or(0);
        self.auto.get(idx).unwrap_or(&AUTO_TRACK)
    }

    /// Lines named `name`, sorted.
    fn named(&self, name: &str) -> &[i32] {
        self.names.get(name).map_or(&[], |v| v.as_slice())
    }

    /// The `n`th line (1-based; negative counts from the end) named `name`,
    /// with every implicit line assumed to carry the name when there are
    /// not enough (§8.3 `<integer> && <custom-ident>`).
    fn nth_named(&self, name: &str, n: i32) -> i32 {
        let lines = self.named(name);
        let count = i32::try_from(lines.len()).unwrap_or(MAX_LINE);
        if n > 0 {
            if n <= count {
                lines[(n - 1) as usize]
            } else {
                self.count.saturating_add(n - count)
            }
        } else {
            let k = n.saturating_neg();
            if k <= count {
                lines[(count - k) as usize]
            } else {
                0i32.saturating_sub(k - count)
            }
        }
    }

    /// Resolve one edge of a placement (§8.3). `start` selects the
    /// `-start`/`-end` area suffix for a bare `<custom-ident>`.
    pub(super) fn edge(&self, v: &GridLine, start: bool) -> (Edge, Option<Arc<str>>) {
        match v {
            GridLine::Auto => (Edge::Auto, None),
            GridLine::Span(n, name) => (Edge::Span((*n).max(1)), name.clone()),
            GridLine::Line(n, None) => {
                let line = if *n > 0 {
                    n - 1
                } else if *n < 0 {
                    self.count.saturating_add(1).saturating_add(*n)
                } else {
                    // `0` is invalid; the parser rejects it.
                    return (Edge::Auto, None);
                };
                (Edge::Line(clamp_line(line)), None)
            }
            GridLine::Line(0, Some(name)) => {
                // A bare <custom-ident>: the named area's edge if a line
                // `<ident>-start`/`-end` exists, else the first line named
                // <ident> (§8.3).
                let suffixed = format!("{name}{}", if start { "-start" } else { "-end" });
                if let Some(&l) = self.named(&suffixed).first() {
                    return (Edge::Line(clamp_line(l)), None);
                }
                (Edge::Line(clamp_line(self.nth_named(name, 1))), None)
            }
            GridLine::Line(n, Some(name)) => {
                (Edge::Line(clamp_line(self.nth_named(name, *n))), None)
            }
        }
    }

    /// The line `n` lines away from `from` (forwards or backwards), counting
    /// only lines named `name` when given; implicit lines on the search side
    /// all carry the name when there are not enough (§8.3 `span`).
    pub(super) fn span_from(&self, from: i32, n: u32, name: Option<&str>, forward: bool) -> i32 {
        let n = i32::try_from(n.max(1)).unwrap_or(MAX_LINE);
        let Some(name) = name else {
            return clamp_line(if forward {
                from.saturating_add(n)
            } else {
                from.saturating_sub(n)
            });
        };
        let lines = self.named(name);
        if forward {
            let after: Vec<i32> = lines.iter().copied().filter(|&l| l > from).collect();
            let found = i32::try_from(after.len()).unwrap_or(MAX_LINE);
            if n <= found {
                return clamp_line(after[(n - 1) as usize]);
            }
            clamp_line(from.max(self.count).saturating_add(n - found))
        } else {
            let before: Vec<i32> = lines.iter().copied().filter(|&l| l < from).collect();
            let found = i32::try_from(before.len()).unwrap_or(MAX_LINE);
            if n <= found {
                return clamp_line(before[before.len() - n as usize]);
            }
            clamp_line(from.min(0).saturating_sub(n - found))
        }
    }
}

static AUTO_TRACK: TrackSize = TrackSize::Breadth(TrackBreadth::Auto);

pub(super) fn clamp_line(l: i32) -> i32 {
    l.clamp(-MAX_LINE, MAX_LINE)
}

/// Expand a track list into tracks and per-line names. `reps` is the
/// number of `auto-fill`/`auto-fit` repetitions.
fn expand(
    items: &[TrackListItem],
    reps: usize,
    tracks: &mut Vec<TrackSize>,
    names: &mut Vec<Vec<Arc<str>>>,
    auto_fit: &mut Option<(i32, i32)>,
) {
    fn push_items(
        items: &[TrackListItem],
        tracks: &mut Vec<TrackSize>,
        names: &mut Vec<Vec<Arc<str>>>,
    ) {
        for it in items {
            match it {
                TrackListItem::LineNames(n) => {
                    if let Some(last) = names.last_mut() {
                        last.extend(n.iter().cloned());
                    }
                }
                TrackListItem::Track(t) => {
                    if tracks.len() >= MAX_EXPLICIT_TRACKS {
                        return;
                    }
                    tracks.push(t.clone());
                    names.push(Vec::new());
                }
                // Nested repeat() is invalid (§7.2.3.1).
                TrackListItem::Repeat(..) => {}
            }
        }
    }
    for it in items {
        match it {
            TrackListItem::Repeat(RepeatCount::Count(n), inner) => {
                for _ in 0..*n {
                    if tracks.len() >= MAX_EXPLICIT_TRACKS {
                        break;
                    }
                    push_items(inner, tracks, names);
                }
            }
            TrackListItem::Repeat(kind, inner) => {
                let start = tracks.len();
                for _ in 0..reps {
                    if tracks.len() >= MAX_EXPLICIT_TRACKS {
                        break;
                    }
                    push_items(inner, tracks, names);
                }
                if *kind == RepeatCount::AutoFit {
                    *auto_fit = Some((
                        i32::try_from(start).unwrap_or(MAX_LINE),
                        i32::try_from(tracks.len()).unwrap_or(MAX_LINE),
                    ));
                }
            }
            other => push_items(std::slice::from_ref(other), tracks, names),
        }
    }
}

/// The size a track counts for when computing auto repetitions: its max
/// track sizing function if definite, else its min (§7.2.3.2); intrinsic
/// and flexible functions count as 0.
fn fixed_size(t: &TrackSize, basis: Option<f32>) -> f32 {
    let def = |b: &TrackBreadth| match b {
        TrackBreadth::Length(l) => lp_opt(l, basis),
        _ => None,
    };
    let v = match t {
        TrackSize::Breadth(b) => def(b),
        // A max below the min is ignored (§7.2.1 `minmax()`).
        TrackSize::MinMax(a, b) => match (def(a), def(b)) {
            (Some(lo), Some(hi)) => Some(lo.max(hi)),
            (lo, hi) => hi.or(lo),
        },
        TrackSize::FitContent(l) => fit_arg(l, basis),
    };
    non_neg(v.unwrap_or(0.0))
}

fn fit_arg(l: &LengthPercentage, basis: Option<f32>) -> Option<f32> {
    lp_opt(l, basis)
}

/// Number of repetitions of the `auto-fill`/`auto-fit` `repeat()`
/// (§7.2.3.2); 1 when there is none or the space is indefinite.
fn auto_repetitions(items: &[TrackListItem], space: RepeatSpace) -> usize {
    let Some(inner) = items.iter().find_map(|it| match it {
        TrackListItem::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, inner) => Some(inner),
        _ => None,
    }) else {
        return 1;
    };
    let basis = space.size.or(space.max);
    let mut other_sum = 0.0f32;
    let mut other_count = 0usize;
    for it in items {
        match it {
            TrackListItem::Track(t) => {
                other_sum += fixed_size(t, basis);
                other_count += 1;
            }
            TrackListItem::Repeat(RepeatCount::Count(n), inner) => {
                for t in inner {
                    if let TrackListItem::Track(t) = t {
                        let n = (*n).min(MAX_LINE as u32) as usize;
                        other_sum += fixed_size(t, basis) * n as f32;
                        other_count = other_count.saturating_add(n);
                    }
                }
            }
            _ => {}
        }
    }
    let mut rep_sum = 0.0f32;
    let mut rep_count = 0usize;
    for t in inner {
        if let TrackListItem::Track(t) = t {
            // Floor each repeated track at 1px so the count stays finite.
            rep_sum += fixed_size(t, basis).max(1.0);
            rep_count += 1;
        }
    }
    if rep_count == 0 {
        return 0;
    }
    let gap = non_neg(space.gap);
    let max_reps = (MAX_EXPLICIT_TRACKS.saturating_sub(other_count) / rep_count).max(1);
    // Size of the grid with k repetitions:
    //   other_sum + k * rep_sum + gap * (other_count + k * rep_count - 1).
    let unit = rep_sum + gap * rep_count as f32;
    let fixed = other_sum + gap * (other_count as f32 - 1.0);
    let target = match (space.size, space.max, space.min) {
        (Some(s), _, _) => Some((s, false)),
        (None, Some(m), min) => Some((m.max(min.unwrap_or(0.0)), false)),
        (None, None, Some(m)) => Some((m, true)),
        (None, None, None) => None,
    };
    let Some((avail, at_least)) = target else {
        return 1;
    };
    let room = clamp_len(avail - fixed);
    let k = if at_least {
        (room / unit).ceil()
    } else {
        (room / unit).floor()
    };
    if !k.is_finite() || k < 1.0 {
        return 1;
    }
    (k as usize).clamp(1, max_reps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(v: f32) -> TrackSize {
        TrackSize::Breadth(TrackBreadth::Length(LengthPercentage::Px(v)))
    }

    fn names(n: &[&str]) -> TrackListItem {
        TrackListItem::LineNames(n.iter().map(|s| Arc::from(*s)).collect())
    }

    fn axis(items: Vec<TrackListItem>, space: RepeatSpace) -> AxisTemplate {
        AxisTemplate::new(
            &GridTemplate::Tracks(items),
            0,
            &[],
            &Arc::from(vec![TrackSize::Breadth(TrackBreadth::Auto)]),
            space,
        )
    }

    #[test]
    fn auto_fill_counts_with_gaps() {
        let a = axis(
            vec![TrackListItem::Repeat(
                RepeatCount::AutoFill,
                vec![TrackListItem::Track(px(100.0))],
            )],
            RepeatSpace {
                size: Some(350.0),
                gap: 10.0,
                ..Default::default()
            },
        );
        // 3 * 100 + 2 * 10 = 320 <= 350 < 430.
        assert_eq!(a.count(), 3);
        let min = axis(
            vec![TrackListItem::Repeat(
                RepeatCount::AutoFill,
                vec![TrackListItem::Track(px(100.0))],
            )],
            RepeatSpace {
                min: Some(250.0),
                ..Default::default()
            },
        );
        assert_eq!(min.count(), 3, "smallest count reaching the minimum");
    }

    #[test]
    fn named_lines_and_spans() {
        // [a] 10px [b] repeat(2, [c] 10px [d]) [e]
        let a = axis(
            vec![
                names(&["a"]),
                TrackListItem::Track(px(10.0)),
                names(&["b"]),
                TrackListItem::Repeat(
                    RepeatCount::Count(2),
                    vec![names(&["c"]), TrackListItem::Track(px(10.0)), names(&["d"])],
                ),
                names(&["e"]),
            ],
            RepeatSpace::default(),
        );
        assert_eq!(a.count(), 3);
        assert_eq!(a.named("c"), &[1, 2]);
        assert_eq!(a.named("d"), &[2, 3]);
        assert_eq!(a.named("e"), &[3]);
        assert_eq!(a.nth_named("c", 2), 2);
        assert_eq!(a.nth_named("c", -1), 2);
        // Not enough lines: implicit lines carry every name.
        assert_eq!(a.nth_named("c", 4), 5);
        assert_eq!(a.nth_named("zz", -2), -2);
        assert_eq!(a.span_from(0, 2, Some("d"), true), 3);
        assert_eq!(a.span_from(0, 3, Some("d"), true), 4);
        assert_eq!(a.span_from(3, 1, Some("c"), false), 2);
        assert_eq!(a.span_from(1, 2, Some("a"), false), -1);
        let (e, _) = a.edge(&GridLine::Line(-1, None), true);
        assert_eq!(e, Edge::Line(3));
    }

    #[test]
    fn implicit_tracks_cycle_the_auto_pattern() {
        let a = AxisTemplate::new(
            &GridTemplate::Tracks(vec![TrackListItem::Track(px(5.0))]),
            0,
            &[],
            &Arc::from(vec![px(1.0), px(2.0), px(3.0)]),
            RepeatSpace::default(),
        );
        assert_eq!(a.track(0), &px(5.0));
        assert_eq!(a.track(1), &px(1.0));
        assert_eq!(a.track(3), &px(3.0));
        assert_eq!(a.track(4), &px(1.0));
        assert_eq!(a.track(-1), &px(3.0));
        assert_eq!(a.track(-3), &px(1.0));
        assert_eq!(a.track(-4), &px(3.0));
    }
}
