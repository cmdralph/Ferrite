//! Tables (CSS 2.1 §17, CSS Tables 3 editor's draft where 2.1 is
//! undefined, HTML §15.3.8 / §4.9.12 for the HTML table model).
//!
//! Interface used by the rest of the crate:
//! - box generation ([`build`]): `Builder::build_table_children` and
//!   `Builder::misparented_table_part` generate the anonymous table
//!   objects of CSS 2.1 §17.2.1;
//! - block layout calls [`layout_table`] for a [`BoxKind::Table`] box
//!   (an independent formatting context) and [`intrinsic`] for its
//!   min/max-content widths.
//!
//! [`BoxKind::Table`]: crate::box_tree::BoxKind::Table
//!
//! # Algorithm
//!
//! 1. [`grid`]: rows in visual order (first header group first, first
//!    footer group last), columns from `col`/`colgroup` boxes and cells,
//!    cell slots with HTML's `colspan`/`rowspan`/`span` rules.
//! 2. [`collapse`] (`border-collapse: collapse`): conflict resolution per
//!    edge segment (CSS 2.1 §17.6.2.1).
//! 3. [`columns`]: cell and column measures (CSS Tables 3 §3.8: outer
//!    min/max-content, percentage contributions, spanning cells by
//!    increasing span), then the table width (§3.9.1: `GRIDMIN`,
//!    `GRIDMAX` with percentage columns, `CAPMIN`, `min-`/`max-width`) and
//!    the width distribution (§3.9.3 sizing guesses and excess rules), or
//!    fixed table layout (CSS 2.1 §17.5.2.1) when `table-layout: fixed`
//!    and `width` is not `auto`.
//! 4. [`layout`]: cells are laid out at their column widths; row heights
//!    come from row and cell `height`s and cell content with baseline
//!    alignment (CSS Tables 3 §3.10.2: baseline cells first, then the
//!    rest); row-spanning cells grow their rows by increasing span; a
//!    table `height` is a minimum whose extra goes to auto-height rows
//!    (§3.10.5); cells are stretched to their rows and their content moved
//!    per `vertical-align` (`top`, `middle`, `bottom`, everything else
//!    `baseline`, CSS 2.1 §17.5.4) within the space their content leaves
//!    (a cell's own `height` is not content). Empty cells take no part in
//!    baseline alignment; a row without baseline-aligned content has its
//!    baseline at the bottom of a cell's content box (§17.5.3). A table's
//!    `min-height`/`max-height` clamp its `height`. Cells with a definite
//!    height (or in a table with one) get a second layout at their final
//!    height so that percentage heights inside them resolve (§3.10.6).
//!
//! # Fragments (CONTRACT for paint, see `crate::fragment`)
//!
//! ```text
//! wrapper (only with captions)  node = table, style: anonymous flow-root
//! │                               carrying position/float/z-index/
//! │                               transform/opacity/filter/margins
//! ├─ table grid box             node = table, display: table, border/padding
//! │  ├─ collapsed borders       BoxFragmentKind::CollapsedBorders (collapsing
//! │  │                          model only, anonymous)
//! │  ├─ column group            display: table-column-group
//! │  │  └─ column               display: table-column
//! │  ├─ column                  (not in a group)
//! │  ├─ row group               display: table-*-group (visual order)
//! │  │  └─ row                  display: table-row
//! │  │     └─ cell              display: table-cell (its border box)
//! │  └─ row                     (not in a group)
//! ├─ caption …                  (caption-side: top, above the grid box)
//! └─ caption …                  (caption-side: bottom)
//! ```
//!
//! The grid box comes first so that captions paint (and are hit) above it.
//! A table filling its containing block (the root) resolves its auto
//! margins itself; in block formatting contexts `crate::flow` places it.
//!
//! - Every row, row group, column and column group gets a fragment whose
//!   border box is the area of its tracks (CSS 2.1 §17.5.1): a column
//!   spans from the top of the first row to the bottom of the last, a row
//!   from the start of the first column to the end of the last, a group
//!   the union of its tracks. Their styles never carry borders (separated
//!   model: they have none; collapsing model: the table draws the resolved
//!   borders), nor overflow clipping (`overflow` does not apply to them),
//!   and columns carry no outline. Paint uses these boxes to position the
//!   parts' backgrounds and paints them inside the cells only (CSS Tables
//!   3 §5.3.2; `ferrite-paint`'s `table` module).
//! - Cells spanning several rows are children of the row they start in and
//!   extend below it.
//! - Columns and column groups are not hit-test targets (`crate::hit`).
//! - `empty-cells: hide` (separated model): an empty cell's fragment has
//!   no children and a style without borders; paint additionally checks
//!   `empty-cells` and skips its background.
//! - Collapsed borders (CSS 2.1 §17.6.2, [`collapse`]): the table grid
//!   box's style has no borders (CSS Tables 3: a collapsing table does not
//!   paint its own borders), its `border` field is half of the widest
//!   outer resolved borders and its padding is zero. Each cell is laid out
//!   with half of its resolved borders (`border` field) and its border box
//!   ends at its grid lines; its style carries no borders. The grid box's
//!   first child is an anonymous fragment of kind
//!   `BoxFragmentKind::CollapsedBorders` covering the grid box: the pieces
//!   of every resolved border segment, centred on the grid lines, joints
//!   owned by the winning border, runs merged
//!   ([`crate::fragment::CollapsedBorders`]); paint draws each once after
//!   all backgrounds. Tables over `collapse::MAX_SLOTS` slots fall back to
//!   cells painting their own borders (full widths, extending half a
//!   border past their grid lines; reported).
//! - With captions, the outer fragment is the wrapper; `border_boxes`
//!   reports only the outer box of an element whose inner box has the
//!   same node (the grid inside the wrapper).
//!
//! Hostile input: grids are capped at 16384 columns, `colspan`/`rowspan`
//! follow HTML's clamps, collapsed-border resolution is bounded
//! (`collapse::MAX_SLOTS`), and no step is worse than O(cells × span).
//!
//! `visibility: collapse` (CSS 2.1 §17.5.5, CSS Tables 3 §5.4): the table
//! is laid out as if every track were visible, then collapsed rows and
//! columns are removed (they take no space; border conflicts are resolved
//! as if they were not there). A cell spanning collapsed tracks keeps its
//! full layout, moved left/up by the collapsed tracks before its visible
//! ones, and is clipped to its remaining box (`overflow: clip` on its
//! fragment style). Not supported: tables are laid out horizontally only
//! (`writing-mode` is ignored).

pub(crate) mod build;
mod collapse;
mod columns;
pub(crate) mod grid;
mod layout;

pub(crate) use layout::{
    PlacedCell, captions_outer_height, intrinsic, intrinsic_content, layout_table,
};
