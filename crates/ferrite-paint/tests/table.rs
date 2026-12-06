//! Table painting at the display-list level: part backgrounds painted
//! per cell (CSS Tables 3 §5.3.2) and collapsed borders drawn once from
//! layout's pieces (CSS 2.1 §17.6.2), after every background.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use ferrite_css::values::*;
use ferrite_gfx::{Color, Rect};
use ferrite_layout::fragment::*;
use ferrite_paint::DisplayItem;

fn internal(d: DisplayInternal) -> St {
    St::block().display(Display::Internal(d))
}

fn table_style() -> St {
    St::block().display(Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Table,
        list_item: false,
    })
}

fn rects(list: &ferrite_paint::DisplayList) -> Vec<(Rect, u32)> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, color, .. } => {
                let [r, g, b, _] = color.to_rgba8();
                Some((
                    *rect,
                    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
                ))
            }
            _ => None,
        })
        .collect()
}

/// A 2-cell row with 10px border-spacing: the row's background fills the
/// cells only, never the gap between them or around them.
#[test]
fn row_background_is_painted_in_its_cells_only() {
    let cell = internal(DisplayInternal::TableCell);
    let row = internal(DisplayInternal::TableRow).bg(GREEN);
    let cells = vec![
        block(4, Rect::new(0.0, 0.0, 30.0, 20.0), &cell, vec![]),
        block(5, Rect::new(40.0, 0.0, 30.0, 20.0), &cell, vec![]),
    ];
    let rowf = block(3, Rect::new(10.0, 10.0, 70.0, 20.0), &row, cells);
    let table = block(
        2,
        Rect::new(0.0, 0.0, 90.0, 40.0),
        &table_style(),
        vec![rowf],
    );
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    assert_eq!(
        rects(&list),
        vec![
            (Rect::new(10.0, 10.0, 30.0, 20.0), GREEN),
            (Rect::new(50.0, 10.0, 30.0, 20.0), GREEN),
        ]
    );
}

/// A positioned cell still shows its row's background (painted with the
/// table), its own background comes with its stacking context, later.
#[test]
fn positioned_cells_get_their_row_background() {
    let cell = internal(DisplayInternal::TableCell);
    let positioned = internal(DisplayInternal::TableCell)
        .position(Position::Relative)
        .bg(BLACK);
    let row = internal(DisplayInternal::TableRow).bg(GREEN);
    let cells = vec![
        block(4, Rect::new(0.0, 0.0, 30.0, 20.0), &cell, vec![]),
        block(5, Rect::new(30.0, 0.0, 30.0, 20.0), &positioned, vec![]),
    ];
    let rowf = block(3, Rect::new(0.0, 0.0, 60.0, 20.0), &row, cells);
    let table = block(
        2,
        Rect::new(0.0, 0.0, 60.0, 20.0),
        &table_style(),
        vec![rowf],
    );
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    assert_eq!(
        rects(&list),
        vec![
            (Rect::new(0.0, 0.0, 30.0, 20.0), GREEN),
            (Rect::new(30.0, 0.0, 30.0, 20.0), GREEN),
            (Rect::new(30.0, 0.0, 30.0, 20.0), BLACK),
        ]
    );
}

/// Columns paint in the cells that start in them, below the row group and
/// row backgrounds, and a cell's own background is on top.
#[test]
fn part_backgrounds_layer_per_cell() {
    let cell = internal(DisplayInternal::TableCell);
    let col = internal(DisplayInternal::TableColumn).bg(BLUE);
    let row = internal(DisplayInternal::TableRow).bg(YELLOW);
    let group = internal(DisplayInternal::TableRowGroup).bg(RED);
    let own = internal(DisplayInternal::TableCell).bg(BLACK);
    let cols = vec![
        block(10, Rect::new(0.0, 0.0, 30.0, 20.0), &col, vec![]),
        block(
            11,
            Rect::new(30.0, 0.0, 30.0, 20.0),
            &St::block().display(Display::Internal(DisplayInternal::TableColumn)),
            vec![],
        ),
    ];
    let cells = vec![
        block(4, Rect::new(0.0, 0.0, 30.0, 20.0), &cell, vec![]),
        block(5, Rect::new(30.0, 0.0, 30.0, 20.0), &own, vec![]),
    ];
    let rowf = block(3, Rect::new(0.0, 0.0, 60.0, 20.0), &row, cells);
    let groupf = block(6, Rect::new(0.0, 0.0, 60.0, 20.0), &group, vec![rowf]);
    let mut kids = cols;
    kids.push(groupf);
    let table = block(2, Rect::new(0.0, 0.0, 60.0, 20.0), &table_style(), kids);
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    let colors: Vec<u32> = rects(&list).into_iter().map(|r| r.1).collect();
    // Cell 4: column (blue), group (red), row (yellow); cell 5: group, row,
    // its own black.
    assert_eq!(colors, vec![BLUE, RED, YELLOW, RED, YELLOW, BLACK]);
}

fn carrier(segments: Vec<CollapsedBorderSegment>, w: f32, h: f32) -> Fragment {
    Fragment::Box(Arc::new(BoxFragment {
        node: None,
        pseudo: None,
        style: St::block().arc(),
        kind: BoxFragmentKind::CollapsedBorders(Arc::new(CollapsedBorders { segments })),
        border_box: Rect::new(0.0, 0.0, w, h),
        border: ferrite_gfx::SideOffsets::ZERO,
        padding: ferrite_gfx::SideOffsets::ZERO,
        margin: ferrite_gfx::SideOffsets::ZERO,
        children: vec![],
        scrollable_overflow: Rect::new(0.0, 0.0, w, h),
        baseline: None,
        scroll_id: None,
    }))
}

/// Collapsed borders come after every background (including the last
/// cell's), each piece once: solid ones as fills, others as one-sided
/// borders.
#[test]
fn collapsed_borders_paint_after_backgrounds() {
    let half_red = Color::new(1.0, 0.0, 0.0, 0.5);
    let segs = vec![
        CollapsedBorderSegment {
            rect: Rect::new(-2.0, -2.0, 64.0, 4.0),
            horizontal: true,
            style: LineStyle::Solid,
            color: half_red,
        },
        CollapsedBorderSegment {
            rect: Rect::new(28.0, 2.0, 4.0, 16.0),
            horizontal: false,
            style: LineStyle::Dashed,
            color: Color::BLACK,
        },
    ];
    let cell = internal(DisplayInternal::TableCell).bg(GREEN);
    let cells = vec![
        block(4, Rect::new(0.0, 0.0, 30.0, 20.0), &cell, vec![]),
        block(5, Rect::new(30.0, 0.0, 30.0, 20.0), &cell, vec![]),
    ];
    let rowf = block(
        3,
        Rect::new(0.0, 0.0, 60.0, 20.0),
        &internal(DisplayInternal::TableRow),
        cells,
    );
    let table = block(
        2,
        Rect::new(10.0, 10.0, 60.0, 20.0),
        &table_style(),
        vec![carrier(segs, 60.0, 20.0), rowf],
    );
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    let kinds: Vec<String> = list
        .items
        .iter()
        .map(|i| match i {
            DisplayItem::Rect { rect, color, .. } => {
                format!("rect {} {} a{}", rect.x(), rect.y(), color.a)
            }
            DisplayItem::Border(b) => format!(
                "border {} {} {:?} {}",
                b.rect.x(),
                b.rect.y(),
                b.left.style,
                b.left.width
            ),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            "rect 10 10 a1".to_string(),
            "rect 40 10 a1".to_string(),
            "rect 8 8 a0.5".to_string(),
            "border 38 12 Dashed 4".to_string(),
        ]
    );
}

/// A hidden table paints no collapsed borders; hostile pieces are dropped.
#[test]
fn collapsed_borders_respect_visibility_and_bad_geometry() {
    let segs = vec![
        CollapsedBorderSegment {
            rect: Rect::new(f32::NAN, 0.0, 10.0, 2.0),
            horizontal: true,
            style: LineStyle::Solid,
            color: Color::BLACK,
        },
        CollapsedBorderSegment {
            rect: Rect::new(0.0, 0.0, f32::INFINITY, 2.0),
            horizontal: true,
            style: LineStyle::Double,
            color: Color::BLACK,
        },
    ];
    let table = block(
        2,
        Rect::new(0.0, 0.0, 60.0, 20.0),
        &table_style(),
        vec![carrier(segs.clone(), 60.0, 20.0)],
    );
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    assert!(
        list.items
            .iter()
            .all(|i| !matches!(i, DisplayItem::Rect { .. } | DisplayItem::Border(_)))
    );

    let hidden = table_style().visibility(Visibility::Hidden);
    let ok = vec![CollapsedBorderSegment {
        rect: Rect::new(0.0, 0.0, 10.0, 2.0),
        horizontal: true,
        style: LineStyle::Solid,
        color: Color::BLACK,
    }];
    let carrier_hidden = Fragment::Box(Arc::new(BoxFragment {
        style: hidden.arc(),
        ..match carrier(ok, 60.0, 20.0) {
            Fragment::Box(b) => (*b).clone(),
            _ => unreachable!(),
        }
    }));
    let table = block(
        2,
        Rect::new(0.0, 0.0, 60.0, 20.0),
        &hidden,
        vec![carrier_hidden],
    );
    let root = block(
        1,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &St::block(),
        vec![table],
    );
    let list = build(&tree(root, 200.0, 100.0));
    assert!(rects(&list).is_empty());
}
