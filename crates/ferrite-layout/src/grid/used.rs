//! The used track lists of a grid container (CSS Grid 2 §7.2.6 "Resolved
//! Value of a Track Listing"), kept for `getComputedStyle()`.
//!
//! Every run of the grid layout algorithm records the tracks it made in
//! the container's [`super::ItemCache`], next to the cached layouts it
//! belongs to. A container can be laid out several times with different
//! inputs (measuring, then the final layout), so each record is keyed by
//! the content-box size of the layout it came from, and a reader asks for
//! the record of the content box of the fragment it found.

use std::sync::Arc;

use super::AxisLayout;

/// Records kept per container: one for every layout that can stay cached
/// for the box. A cache hit runs no grid layout and so records nothing; a
/// record evicted before its layout would leave `grid_tracks` without
/// tracks for a fragment that is still reused. A flex item keeps
/// [`crate::flex::LAYOUT_CACHE_SIZE`] layouts, and its in-flow and
/// independent layouts are cached besides.
const RECORDS: usize = crate::flex::LAYOUT_CACHE_SIZE + 2;

/// Content boxes this close (px) are the same box.
const SAME_SIZE: f32 = 0.01;

/// The used track list of one axis of a grid container.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridAxisTracks {
    /// The used size of every track in grid order, the implicit ones
    /// included; collapsed `auto-fit` tracks are `0`.
    pub sizes: Vec<f32>,
    /// How many of `sizes` are implicit tracks before the explicit grid.
    pub leading_implicit: usize,
    /// The number of repetitions the template's `auto-fill` / `auto-fit`
    /// `repeat()` made, if it has one.
    pub auto_repeats: Option<usize>,
    /// For a subgridded axis (§9): the names the subgrid's own
    /// `<line-name-list>` gives each of its lines, `count + 1` lists.
    pub subgrid_lines: Option<Vec<Vec<Arc<str>>>>,
}

/// The used track lists of a grid container.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridTracks {
    pub columns: GridAxisTracks,
    pub rows: GridAxisTracks,
}

/// The used track list of one axis from its laid-out `layout`;
/// `leading_implicit` is the explicit index of the first track (≤ 0).
///
/// `has_tracks` says whether the axis has any track in the grid: an
/// explicit one, a subgridded one, or an implicit one an item made. A grid
/// without items has the tracks of its explicit grid only (§8.5 step 3
/// widens the grid for items), so an empty axis of an empty grid has none
/// and its resolved value is `none` (§7.2.6), however many tracks the
/// layout made to have something to size.
pub(super) fn axis_tracks(
    layout: &AxisLayout,
    leading_implicit: i32,
    auto_repeats: Option<usize>,
    subgrid_lines: Option<Vec<Vec<Arc<str>>>>,
    has_tracks: bool,
) -> GridAxisTracks {
    if !has_tracks {
        return GridAxisTracks::default();
    }
    GridAxisTracks {
        sizes: layout.size.clone(),
        leading_implicit: usize::try_from(leading_implicit.saturating_neg()).unwrap_or(0),
        auto_repeats,
        subgrid_lines,
    }
}

/// The names of `lines` lines from a flat (name, line) list.
pub(super) fn group_by_line(names: &[(Arc<str>, i32)], lines: usize) -> Vec<Vec<Arc<str>>> {
    let mut out = vec![Vec::new(); lines];
    for (name, line) in names {
        if let Some(l) = usize::try_from(*line).ok().and_then(|i| out.get_mut(i)) {
            l.push(name.clone());
        }
    }
    out
}

/// What a container recorded for its layouts.
#[derive(Clone, Debug, Default)]
pub(super) struct Records {
    entries: Vec<((f32, f32), Arc<GridTracks>)>,
}

impl Records {
    /// Record the tracks of the layout whose content box is `content`.
    pub(super) fn record(&mut self, content: (f32, f32), tracks: GridTracks) {
        self.entries.retain(|(c, _)| !same(*c, content));
        if self.entries.len() >= RECORDS {
            self.entries.remove(0);
        }
        self.entries.push((content, Arc::new(tracks)));
    }

    /// The tracks of the layout whose content box is `content`.
    pub(super) fn get(&self, content: (f32, f32)) -> Option<Arc<GridTracks>> {
        self.entries
            .iter()
            .rev()
            .find(|(c, _)| same(*c, content))
            .map(|(_, t)| t.clone())
    }
}

fn same(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < SAME_SIZE && (a.1 - b.1).abs() < SAME_SIZE
}
