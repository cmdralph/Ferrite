//! Table-specific painting: the backgrounds of table parts (CSS 2.1
//! §17.5.1, CSS Tables 3 §5.3.2) and collapsed borders (CSS 2.1 §17.6.2,
//! CSS Tables 3 §5.3.3.1).
//!
//! Backgrounds: the table paints its own background; then every cell, in
//! tree order, paints the backgrounds of the column group, column, row
//! group and row it starts in, then its own. A part's background color
//! fills the cell's border box; its images are positioned and sized
//! against the part's own box (its border box, which layout sets to the
//! area of its tracks) and painted within that box, clipped to the cell.
//! So border-spacing gaps, empty slots and hidden empty cells show the
//! table's background, never a row's or a column's. (Simplification:
//! `background-origin: border-box` on a part positions against the cell.)
//! A cell starts in the row whose fragment holds it and the column (and
//! column group) containing its inline-start edge. Positioned cells get
//! their parts' backgrounds here too (their own is painted with their
//! stacking context); cells of positioned rows and groups are painted
//! with those.
//!
//! Layout resolves the collapsed borders and places every piece
//! ([`ferrite_layout::fragment::CollapsedBorders`]: each grid edge's
//! winner centred on its grid line, joints owned by the winner of the
//! borders meeting there, runs merged); paint draws each piece once,
//! after all of the table's backgrounds and separated borders (CSS 2.1
//! Appendix E.2 step 2). A solid piece is a fill; any other style is a
//! border item with that one side (the top for horizontal pieces, the left
//! for vertical ones), so dashes, dots, double lines and the 3D styles
//! follow the piece's length.

use std::collections::HashMap;

use ferrite_css::values::{BoxArea, Direction};
use ferrite_gfx::{CornerRadii, Point, Rect};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, CollapsedBorderSegment, Fragment};

use crate::border::{BoxGeom, fill, line_style};
use crate::display_list::{Border, BorderSide, BorderStyle, DisplayItem};
use crate::paint::Painter;
use crate::stacking::{ClipId, Item, Part, TableLayers};
use crate::util::rect_at;

/// Identity of a fragment (its address; fragments are `Arc`-shared and
/// immutable while painting).
fn key(f: &BoxFragment) -> usize {
    f as *const BoxFragment as usize
}

/// Does a table part's style paint any background?
fn has_background(f: &BoxFragment) -> bool {
    let bg = &f.style.background;
    !f.style.background_color().is_transparent() || bg.layers.iter().any(|l| l.image.is_some())
}

/// An empty cell whose background `empty-cells: hide` suppresses (CSS 2.1
/// §17.6.1.1, separated borders): it paints no part backgrounds either.
fn hidden_empty_cell(f: &BoxFragment) -> bool {
    use ferrite_css::values::{BorderCollapse, EmptyCells};
    let inh = &f.style.inherited;
    inh.empty_cells == EmptyCells::Hide
        && inh.border_collapse == BorderCollapse::Separate
        && f.children.is_empty()
}

/// Collapsed-border pieces above this count are not painted (hostile
/// input; layout already bounds the grid, this bounds the display list).
const MAX_PIECES: usize = 1 << 21;

/// The display item of one collapsed-border piece at `origin`, or `None`
/// when it paints nothing.
pub(crate) fn segment_item(seg: &CollapsedBorderSegment, origin: Point) -> Option<DisplayItem> {
    let rect = seg.rect.translate(origin.x, origin.y);
    let color = seg.color.sanitized();
    if !rect.is_finite() || rect.is_empty() || color.is_transparent() {
        return None;
    }
    let style = line_style(seg.style);
    if !style.is_visible() {
        return None;
    }
    if style == BorderStyle::Solid {
        return Some(fill(rect, CornerRadii::ZERO, color));
    }
    let none = BorderSide::default();
    let side = BorderSide {
        width: if seg.horizontal {
            rect.height()
        } else {
            rect.width()
        },
        color,
        style,
    };
    let (top, left) = if seg.horizontal {
        (side, none)
    } else {
        (none, side)
    };
    Some(DisplayItem::Border(Border {
        rect,
        radii: CornerRadii::ZERO,
        top,
        right: none,
        bottom: none,
        left,
    }))
}

impl Painter<'_, '_> {
    /// CSS 2.1 §E.2 step 2 for a table: the backgrounds (see the module
    /// docs), then the separated borders in tree order, then the collapsed
    /// borders.
    pub(crate) fn paint_table_layers(&mut self, layers: &TableLayers<'_>) {
        if let Some(table) = layers.table {
            self.paint_part(table, Part::Background);
        }
        let part_bg = |it: &Item<'_>| matches!(it, Item::Box { frag, .. } if has_background(frag));
        if layers.rows.iter().any(part_bg)
            || layers.groups.iter().any(part_bg)
            || layers.columns.iter().any(part_bg)
        {
            self.paint_cells_with_parts(layers);
        } else {
            for &cell in &layers.cells {
                self.paint_part(cell, Part::Background);
            }
        }
        if let Some(table) = layers.table {
            self.paint_part(table, Part::Border);
        }
        for &it in &layers.cells {
            self.paint_part(it, Part::Border);
        }
        for &it in &layers.collapsed {
            if let Item::CollapsedBorders { frag, origin, clip } = it {
                self.em.set_clip(clip, self.tree);
                self.paint_collapsed_borders(frag, origin);
            }
        }
    }

    /// Cell backgrounds when some row, group or column has one: every cell
    /// of the table's rows in tree order (positioned cells included; their
    /// own background is painted with their stacking context) paints its
    /// parts' backgrounds, then its own.
    fn paint_cells_with_parts(&mut self, layers: &TableLayers<'_>) {
        let rtl = matches!(layers.table, Some(Item::Box { frag, .. })
            if frag.style.inherited.direction == Direction::Rtl);
        // A row's group, by fragment identity.
        let mut group_of: HashMap<usize, usize> = HashMap::new();
        for (i, it) in layers.groups.iter().enumerate() {
            if let Item::Box { frag, .. } = it {
                for c in &frag.children {
                    if let Fragment::Box(b) = c {
                        group_of.insert(key(b), i);
                    }
                }
            }
        }
        // The cells painted in the table's layers (not hidden, not
        // positioned), by identity.
        let own: HashMap<usize, Item<'_>> = layers
            .cells
            .iter()
            .filter_map(|&it| match it {
                Item::Box { frag, .. } => Some((key(frag), it)),
                _ => None,
            })
            .collect();
        // Columns and column groups (tree order: a group before its
        // columns) with a background, and their absolute x ranges.
        let cols: Vec<(f32, f32, Item<'_>)> = layers
            .columns
            .iter()
            .filter_map(|&it| match it {
                Item::Box { frag, origin, .. } if has_background(frag) => {
                    Some((origin.x, origin.x + frag.border_box.width(), it))
                }
                _ => None,
            })
            .collect();
        const EPS: f32 = 0.01;
        let mut painted = 0usize;
        let mut parts: Vec<Item<'_>> = Vec::new();
        for &row in &layers.rows {
            let Item::Box {
                frag: rf,
                origin: ro,
                clip,
                ..
            } = row
            else {
                continue;
            };
            let group = group_of.get(&key(rf)).and_then(|&gi| layers.groups.get(gi));
            for c in &rf.children {
                let Fragment::Box(cell) = c else { continue };
                let own_item = own.get(&key(cell)).copied();
                if own_item.is_none() && hidden_empty_cell(cell) {
                    continue;
                }
                let cell_rect = rect_at(ro + cell.border_box.origin, cell.border_box.size);
                if !cell_rect.is_finite() {
                    continue;
                }
                parts.clear();
                let sx = if rtl {
                    cell_rect.max_x()
                } else {
                    cell_rect.min_x()
                };
                for &(x0, x1, it) in &cols {
                    let inside = if rtl {
                        sx > x0 + EPS && sx <= x1 + EPS
                    } else {
                        sx >= x0 - EPS && sx < x1 - EPS
                    };
                    if inside {
                        parts.push(it);
                    }
                }
                if let Some(&g) = group {
                    parts.push(g);
                }
                parts.push(row);
                for &part in &parts {
                    self.paint_part_in_cell(part, clip, cell_rect);
                }
                if let Some(it) = own_item {
                    self.paint_part(it, Part::Background);
                    painted += 1;
                }
            }
        }
        if painted < layers.cells.len() {
            // Cells not reached through a row of the table's layers.
            let reached: std::collections::HashSet<usize> = layers
                .rows
                .iter()
                .filter_map(|it| match it {
                    Item::Box { frag, .. } => Some(frag),
                    _ => None,
                })
                .flat_map(|rf| rf.children.iter())
                .filter_map(|c| match c {
                    Fragment::Box(b) => Some(key(b)),
                    _ => None,
                })
                .collect();
            for &cell in &layers.cells {
                if let Item::Box { frag, .. } = cell
                    && !reached.contains(&key(frag))
                {
                    self.paint_part(cell, Part::Background);
                }
            }
        }
    }

    /// The background of table part `part` within a cell (border box
    /// `cell_rect`, clip chain `clip`), see the module docs.
    fn paint_part_in_cell(&mut self, part: Item<'_>, clip: ClipId, cell_rect: Rect) {
        let Item::Box { frag, origin, .. } = part else {
            return;
        };
        if !Self::is_visible(&frag.style) || !has_background(frag) || cell_rect.is_empty() {
            return;
        }
        self.em.set_clip(clip, self.tree);
        let part_rect = rect_at(origin, frag.border_box.size);
        if !part_rect.is_finite() || !cell_rect.is_finite() {
            return;
        }
        let bg = &frag.style.background;
        if bg.layers.iter().all(|l| l.image.is_none()) {
            // Color only: the painting area is the cell (`border-box`), or
            // the part's box within it.
            let color = frag.style.background_color().sanitized();
            let clip_area = bg.layers.last().map_or(BoxArea::BorderBox, |l| l.clip);
            let area = match clip_area {
                BoxArea::BorderBox => Some(cell_rect),
                _ => cell_rect.intersection(&part_rect),
            };
            if let Some(area) = area {
                self.em.leaf(fill(area, CornerRadii::ZERO, color));
            }
            return;
        }
        // Painting area `border-box`: the cell; positioning area (`padding-box`,
        // `content-box`): the part's box (parts have no border or padding).
        let g = BoxGeom {
            border_box: cell_rect,
            padding_box: part_rect,
            content_box: part_rect,
            radii: CornerRadii::ZERO,
            inner: CornerRadii::ZERO,
            content_radii: CornerRadii::ZERO,
            widths: ferrite_gfx::SideOffsets::ZERO,
        };
        self.em.push_clip(cell_rect, CornerRadii::ZERO);
        self.paint_background(frag, &g);
        self.em.pop_clip();
    }

    /// Paint the collapsed borders carried by `frag` (a
    /// `BoxFragmentKind::CollapsedBorders` fragment) at `origin`.
    pub(crate) fn paint_collapsed_borders(&mut self, frag: &BoxFragment, origin: Point) {
        let BoxFragmentKind::CollapsedBorders(borders) = &frag.kind else {
            return;
        };
        if !Self::is_visible(&frag.style) {
            return;
        }
        if borders.segments.len() > MAX_PIECES {
            self.rep.report(
                "border-collapse: too many border pieces",
                "the table's collapsed borders are not painted",
            );
            return;
        }
        for seg in &borders.segments {
            if let Some(item) = segment_item(seg, origin) {
                self.em.leaf(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_css::values::LineStyle;
    use ferrite_gfx::{Color, Rect};

    fn seg(style: LineStyle, horizontal: bool) -> CollapsedBorderSegment {
        CollapsedBorderSegment {
            rect: Rect::new(10.0, 20.0, 30.0, 4.0),
            horizontal,
            style,
            color: Color::BLACK,
        }
    }

    #[test]
    fn solid_pieces_are_fills_and_others_one_sided_borders() {
        let o = Point::new(1.0, 2.0);
        match segment_item(&seg(LineStyle::Solid, true), o) {
            Some(DisplayItem::Rect { rect, .. }) => {
                assert_eq!(rect, Rect::new(11.0, 22.0, 30.0, 4.0));
            }
            other => panic!("{other:?}"),
        }
        match segment_item(&seg(LineStyle::Dashed, true), o) {
            Some(DisplayItem::Border(b)) => {
                assert_eq!(b.top.width, 4.0);
                assert_eq!(b.top.style, BorderStyle::Dashed);
                assert!(!b.left.style.is_visible() && !b.bottom.style.is_visible());
            }
            other => panic!("{other:?}"),
        }
        match segment_item(&seg(LineStyle::Double, false), o) {
            Some(DisplayItem::Border(b)) => {
                assert_eq!(b.left.width, 30.0);
                assert_eq!(b.left.style, BorderStyle::Double);
                assert!(!b.top.style.is_visible());
            }
            other => panic!("{other:?}"),
        }
        let mut t = seg(LineStyle::Solid, true);
        t.color = Color::TRANSPARENT;
        assert!(segment_item(&t, o).is_none());
        let mut nan = seg(LineStyle::Solid, true);
        nan.rect = Rect::new(f32::NAN, 0.0, 1.0, 1.0);
        assert!(segment_item(&nan, o).is_none());
    }
}
