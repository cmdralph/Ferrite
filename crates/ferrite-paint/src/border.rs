//! Borders, corner radii, box shadows and outlines (CSS Backgrounds 3 §3–7,
//! CSS UI 4 §4).

use ferrite_css::ComputedStyle;
use ferrite_css::values::{CornerRadius, LineStyle, OutlineStyle};
use ferrite_gfx::{Color, CornerRadii, Point, Rect, SideOffsets, Size};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind};

use crate::display_list::{Border, BorderSide, BorderStyle, BoxShadow, DisplayItem};
use crate::stacking::is_rtl;
use crate::util::{finite_or, rect_at, sanitize_sides, sides_add};

/// Geometry of one box fragment in absolute coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BoxGeom {
    pub border_box: Rect,
    pub padding_box: Rect,
    pub content_box: Rect,
    /// Outer (border-edge) radii, normalized (CSS Backgrounds 3 §5.5).
    pub radii: CornerRadii,
    /// Padding-edge radii (§5.2).
    pub inner: CornerRadii,
    /// Content-edge radii.
    pub content_radii: CornerRadii,
    pub widths: SideOffsets,
}

impl BoxGeom {
    pub(crate) fn new(b: &BoxFragment, origin: Point) -> BoxGeom {
        let border_box = rect_at(origin, b.border_box.size);
        let widths = sanitize_sides(&b.border);
        let padding = sanitize_sides(&b.padding);
        let padding_box = border_box.inset(&widths);
        let content_box = padding_box.inset(&padding);
        let radii = resolve_radii(&b.style, &b.kind, border_box.size);
        let inner = inner_radii(&radii, &widths);
        let content_radii = inner_radii(&radii, &sides_add(&widths, &padding));
        BoxGeom {
            border_box,
            padding_box,
            content_box,
            radii,
            inner,
            content_radii,
            widths,
        }
    }
}

fn corner(c: &CornerRadius, size: Size) -> Size {
    let h = finite_or(c.horizontal.resolve(size.width), 0.0).max(0.0);
    let v = finite_or(c.vertical.resolve(size.height), 0.0).max(0.0);
    // §5.1: "If either length is zero, the corner is square, not rounded."
    if h <= 0.0 || v <= 0.0 {
        Size::ZERO
    } else {
        Size::new(h, v)
    }
}

/// Used border radii of a box (CSS Backgrounds 3 §5.1, overlap scaling per
/// §5.5). Inline-box pieces drop the radii of the edges they do not draw
/// (`box-decoration-break: slice`, CSS Fragmentation 3 §5.4).
pub(crate) fn resolve_radii(
    style: &ComputedStyle,
    kind: &BoxFragmentKind,
    size: Size,
) -> CornerRadii {
    let r = &style.border.radii;
    // Fast path: most boxes have square corners.
    if r.iter()
        .all(|c| c.horizontal.is_zero() || c.vertical.is_zero())
    {
        return CornerRadii::ZERO;
    }
    let mut radii = CornerRadii {
        top_left: corner(&r[0], size),
        top_right: corner(&r[1], size),
        bottom_right: corner(&r[2], size),
        bottom_left: corner(&r[3], size),
    };
    if radii.is_zero() {
        return CornerRadii::ZERO;
    }
    if let BoxFragmentKind::Inline { edges } = kind {
        let (left_edge, right_edge) = if is_rtl(style) {
            (edges.end, edges.start)
        } else {
            (edges.start, edges.end)
        };
        if !left_edge {
            radii.top_left = Size::ZERO;
            radii.bottom_left = Size::ZERO;
        }
        if !right_edge {
            radii.top_right = Size::ZERO;
            radii.bottom_right = Size::ZERO;
        }
    }
    radii.normalized_for(size)
}

/// Radii of an edge inset by `sides` from the border edge (§5.2).
pub(crate) fn inner_radii(radii: &CornerRadii, sides: &SideOffsets) -> CornerRadii {
    if radii.is_zero() {
        CornerRadii::ZERO
    } else {
        radii.shrink(sides)
    }
}

/// Radii of an edge pushed outward by `d` (spread, outline offset): corners
/// that are rounded grow by `d`, square corners stay square.
pub(crate) fn outset_radii(radii: &CornerRadii, d: f32) -> CornerRadii {
    let grow = |s: Size| {
        if s.width <= 0.0 || s.height <= 0.0 {
            Size::ZERO
        } else {
            Size::new((s.width + d).max(0.0), (s.height + d).max(0.0))
        }
    };
    CornerRadii {
        top_left: grow(radii.top_left),
        top_right: grow(radii.top_right),
        bottom_right: grow(radii.bottom_right),
        bottom_left: grow(radii.bottom_left),
    }
}

pub(crate) fn line_style(s: LineStyle) -> BorderStyle {
    match s {
        LineStyle::None => BorderStyle::None,
        LineStyle::Hidden => BorderStyle::Hidden,
        LineStyle::Dotted => BorderStyle::Dotted,
        LineStyle::Dashed => BorderStyle::Dashed,
        LineStyle::Solid => BorderStyle::Solid,
        LineStyle::Double => BorderStyle::Double,
        LineStyle::Groove => BorderStyle::Groove,
        LineStyle::Ridge => BorderStyle::Ridge,
        LineStyle::Inset => BorderStyle::Inset,
        LineStyle::Outset => BorderStyle::Outset,
    }
}

/// The border item of a box (CSS Backgrounds 3 §4), or `None` when no side
/// is visible. Widths are layout's used widths (0 for sides an inline piece
/// does not draw).
pub(crate) fn border_item(b: &BoxFragment, g: &BoxGeom) -> Option<DisplayItem> {
    let style = &*b.style;
    let w = &g.widths;
    let widths = [w.top, w.right, w.bottom, w.left];
    let mut sides = [BorderSide::default(); 4];
    let mut any = false;
    for (i, side) in sides.iter_mut().enumerate() {
        let spec = &style.border.sides[i];
        let st = line_style(spec.style);
        let color = style.border_color(i).sanitized();
        *side = BorderSide {
            width: widths[i],
            color,
            style: st,
        };
        if st.is_visible() && widths[i] > 0.0 && !color.is_transparent() {
            any = true;
        }
    }
    if !any || g.border_box.is_empty() {
        return None;
    }
    Some(DisplayItem::Border(Border {
        rect: g.border_box,
        radii: g.radii,
        top: sides[0],
        right: sides[1],
        bottom: sides[2],
        left: sides[3],
    }))
}

/// Box shadows of one kind in painting order (CSS Backgrounds 3 §7.1: the
/// first shadow is on top, so the list is painted last-to-first). Outer
/// shadows use the border box and radii, inset shadows the padding box and
/// inner radii (the item semantics of [`BoxShadow`]).
pub(crate) fn box_shadows(b: &BoxFragment, g: &BoxGeom, inset: bool, out: &mut Vec<DisplayItem>) {
    let style = &*b.style;
    for s in style.border.box_shadow.iter().rev() {
        if s.inset != inset {
            continue;
        }
        let color = s.color.resolve(style.color()).sanitized();
        if color.is_transparent() {
            continue;
        }
        let (dx, dy, blur, spread) = (s.offset_x, s.offset_y, s.blur, s.spread);
        if !(dx.is_finite() && dy.is_finite() && blur.is_finite() && spread.is_finite()) {
            continue;
        }
        let (rect, radii) = if inset {
            (g.padding_box, g.inner)
        } else {
            (g.border_box, g.radii)
        };
        if rect.is_empty() && !(spread > 0.0 && !inset) {
            continue;
        }
        out.push(DisplayItem::BoxShadow(BoxShadow {
            rect,
            radii,
            offset: Point::new(dx, dy),
            blur_radius: blur.clamp(0.0, 1.0e4),
            spread: spread.clamp(-1.0e5, 1.0e5),
            color,
            inset,
        }));
    }
}

/// The outline of a box (CSS UI 4 §4): `outline-width` wide, outside the
/// border edge pushed out by `outline-offset`, following the border's
/// corner shape. `auto` is drawn as a solid line in the outline color.
pub(crate) fn outline_item(b: &BoxFragment, g: &BoxGeom) -> Option<(DisplayItem, bool)> {
    let style = &*b.style;
    let bs = &style.border;
    let width = finite_or(bs.outline_width, 0.0).clamp(0.0, 1.0e4);
    if width <= 0.0 {
        return None;
    }
    let (st, auto) = match bs.outline_style {
        OutlineStyle::None => return None,
        OutlineStyle::Auto => (BorderStyle::Solid, true),
        OutlineStyle::Line(s) => (line_style(s), false),
    };
    if !st.is_visible() {
        return None;
    }
    let color = bs.outline_color.resolve(style.color()).sanitized();
    if color.is_transparent() {
        return None;
    }
    let offset = finite_or(bs.outline_offset, 0.0).clamp(-1.0e5, 1.0e5);
    let grow = offset + width;
    let rect = g.border_box.inflate(grow, grow);
    if rect.is_empty() {
        return None;
    }
    let radii = outset_radii(&g.radii, grow).normalized_for(rect.size);
    let side = BorderSide {
        width,
        color,
        style: st,
    };
    Some((
        DisplayItem::Border(Border {
            rect,
            radii,
            top: side,
            right: side,
            bottom: side,
            left: side,
        }),
        auto,
    ))
}

/// A solid fill.
pub(crate) fn fill(rect: Rect, radii: CornerRadii, color: Color) -> DisplayItem {
    DisplayItem::Rect { rect, radii, color }
}
