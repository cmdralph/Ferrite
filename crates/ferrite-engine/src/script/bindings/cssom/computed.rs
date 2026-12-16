//! `window.getComputedStyle()` (CSSOM §2.3 "getComputedStyle", §9 "resolved
//! values"): a live, read-only declaration whose every read first brings
//! style (and, for properties whose resolved value is a used value, layout)
//! up to date.
//!
//! Used values of `width`, `height`, `margin-*`, `padding-*` and the insets
//! come from the layout tree: one index of the principal boxes of the last
//! layout ([`BoxIndex`]) answers every read until the next layout.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use ferrite_css::computed::PseudoElement;
use ferrite_css::cssom::{
    UsedGridAxis, UsedValues, needs_layout, resolved_property_names, resolved_value,
};
use ferrite_css::values::{
    BoxSizing, Display, DisplayInside, LengthPercentageOrAuto, Position, Size as StyleSize,
};
use ferrite_css::{ComputedStyle, Device};
use ferrite_dom::NodeId;
use ferrite_gfx::{Point, Rect, SideOffsets, Size};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, Fragment, FragmentTree};
use ferrite_layout::grid::GridAxisTracks;
use ferrite_script::{CallArgs, ErrorKind, Realm, Throw, Value};

use super::declaration;
use crate::page::Page;
use crate::script::bindings::webidl::{nullable_dom_string, require_args};
use crate::script::bindings::window::this_window;
use crate::script::bindings::wrap::node_of;
use crate::script::bindings::{host, with_page};

/// What `getComputedStyle(element, pseudoElt)` computes the style of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// The element itself.
    Element,
    /// One of its pseudo-elements.
    Pseudo(PseudoElement),
    /// A pseudo-element selector that is invalid or has no style (CSSOM
    /// §2.3 step 2.2: the declarations are empty).
    Nothing,
}

/// CSSOM §2.3 "getComputedStyle" step 2: a `pseudoElt` that starts with a
/// colon names a pseudo-element, one that does not (or is empty) leaves
/// the element itself as the target. Single-colon `:before`, `:after`,
/// `:first-line` and `:first-letter` are the legacy spellings.
pub(super) fn parse_pseudo(pseudo: Option<&str>) -> Target {
    let Some(text) = pseudo.filter(|p| p.starts_with(':')) else {
        return Target::Element;
    };
    let (double, name) = match text.strip_prefix("::") {
        Some(name) => (true, name),
        None => (false, &text[1..]),
    };
    let name = name.to_ascii_lowercase();
    let pseudo = match name.as_str() {
        "before" => PseudoElement::Before,
        "after" => PseudoElement::After,
        "first-line" => PseudoElement::FirstLine,
        "first-letter" => PseudoElement::FirstLetter,
        "marker" if double => PseudoElement::Marker,
        "placeholder" if double => PseudoElement::Placeholder,
        "selection" if double => PseudoElement::Selection,
        _ => return Target::Nothing,
    };
    Target::Pseudo(pseudo)
}

/// `getComputedStyle(elt, pseudoElt = null)` (CSSOM §2.3): a new live
/// read-only declaration.
pub(super) fn get_computed_style(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "getComputedStyle")?;
    let Some(element) = node_of(realm, args.arg(0)) else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.",
        ));
    };
    let pseudo = nullable_dom_string(realm, args.arg(1))?;
    if with_page(realm, |p| p.doc.element(element).is_none())? {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.",
        ));
    }
    let target = parse_pseudo(pseudo.as_deref());
    Ok(Value::Object(declaration::new_computed(
        realm, element, target,
    )?))
}

/// Bring style up to date and find the computed style of `target`.
/// `None` when the element is not connected, has no style, or `target` is
/// [`Target::Nothing`]: the declaration is then empty.
fn style_of(page: &mut Page, element: NodeId, target: Target) -> Option<Arc<ComputedStyle>> {
    if target == Target::Nothing || !page.doc.is_connected(element) {
        return None;
    }
    page.update_style();
    match target {
        Target::Element => page.styles().get(element).cloned(),
        Target::Pseudo(pseudo) => page.styles().pseudo(element, pseudo).cloned(),
        Target::Nothing => None,
    }
}

/// Whether the box of `target` is a flex or grid item: in-flow child of a
/// flex or grid container (a pseudo-element's container is its element).
fn is_flex_or_grid_item(
    page: &Page,
    element: NodeId,
    target: Target,
    style: &ComputedStyle,
) -> bool {
    if style.position().is_absolutely_positioned() {
        return false;
    }
    let container = match target {
        Target::Pseudo(_) => Some(element),
        _ => page.doc.parent_element(element),
    };
    container
        .and_then(|c| page.styles().get(c))
        .is_some_and(|c| {
            matches!(
                c.display(),
                Display::Normal {
                    inside: DisplayInside::Flex | DisplayInside::Grid,
                    ..
                }
            )
        })
}

/// The resolved value of `property` (CSSOM §9): `""` when the declaration
/// is empty or the property is unknown or not kept by the style system.
pub(super) fn value(
    realm: &mut dyn Realm,
    element: NodeId,
    target: Target,
    property: &str,
) -> Result<String, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.cssom;
    with_page(realm, |page| {
        let lowered;
        let name = if property.starts_with("--") {
            property
        } else {
            lowered = property.to_ascii_lowercase();
            &lowered
        };
        let Some(style) = style_of(page, element, target) else {
            return String::new();
        };
        let wants_layout = needs_layout(name);
        let used = if wants_layout && style.display() != Display::None {
            // An element without a box has no used values.
            page.update_layout();
            state.used_values(page, element, target, &style)
        } else {
            UsedValues::default()
        };
        let used = UsedValues {
            flex_or_grid_item: matches!(
                name,
                "min-width" | "min-height" | "min-inline-size" | "min-block-size"
            ) && is_flex_or_grid_item(page, element, target, &style),
            ..used
        };
        resolved_value(&style, name, &used).unwrap_or_default()
    })
}

/// `length` of a computed declaration: the longhands with a resolved
/// value, or none when the declaration is empty.
pub(super) fn length(
    realm: &mut dyn Realm,
    element: NodeId,
    target: Target,
) -> Result<usize, Throw> {
    with_page(realm, |page| {
        if style_of(page, element, target).is_some() {
            resolved_property_names().len()
        } else {
            0
        }
    })
}

/// `item(index)` of a computed declaration.
pub(super) fn item(
    realm: &mut dyn Realm,
    element: NodeId,
    target: Target,
    index: usize,
) -> Result<Option<String>, Throw> {
    with_page(realm, |page| {
        style_of(page, element, target)?;
        resolved_property_names()
            .get(index)
            .map(|name| (*name).to_owned())
    })
}

// ----------------------------------------------------------------------
// Used values from the layout tree
// ----------------------------------------------------------------------

/// A principal box of the last layout, in page coordinates.
struct BoxInfo {
    border_box: Rect,
    border: SideOffsets,
    padding: SideOffsets,
    margin: SideOffsets,
    /// The table box inside the wrapper box of a table with captions (both
    /// fragments belong to the table element): `width`, `height`, border and
    /// padding are the table box's, margins and insets the wrapper's
    /// (CSS Tables 3 §3: the properties apply to the table grid box).
    table_box: Option<(Rect, SideOffsets, SideOffsets)>,
    /// The padding box of the containing block of absolutely positioned
    /// boxes.
    container: Rect,
    /// The content-box width and (when definite) height of the containing
    /// block: the basis of percentages of a relatively positioned box's
    /// insets.
    rel_width: f32,
    rel_height: Option<f32>,
    /// An inline box piece: `width`, `height`, margins and padding do not
    /// give used values.
    inline: bool,
}

/// What a box's children resolve their containing block against.
#[derive(Clone, Copy)]
struct Basis {
    /// The containing block of absolutely positioned children.
    container: Rect,
    rel_width: f32,
    rel_height: Option<f32>,
    /// The element and pseudo-element of the parent box.
    owner: Option<(NodeId, Option<PseudoElement>)>,
}

/// The first box each element and pseudo-element generated in the layout
/// numbered `layout`.
#[derive(Default)]
pub(super) struct BoxIndex {
    layout: Option<(u64, Size)>,
    boxes: HashMap<(NodeId, Option<PseudoElement>), BoxInfo>,
}

impl BoxIndex {
    /// Index the fragments of `tree` (one pass, no recursion).
    fn build(&mut self, tree: &FragmentTree) {
        self.boxes.clear();
        let Some(root) = &tree.root else {
            return;
        };
        let icb = tree.initial_containing_block;
        // A fragment, the page position of its parent's border box and the
        // basis its parent gives it.
        let mut stack: Vec<(&Fragment, Point, Basis)> = Vec::new();
        let root_basis = Basis {
            container: icb,
            rel_width: icb.width(),
            rel_height: Some(icb.height()),
            owner: None,
        };
        self.record(root, root.border_box, &root_basis);
        push_children(root, root.border_box, &root_basis, Some(icb), &mut stack);
        while let Some((fragment, origin, basis)) = stack.pop() {
            match fragment {
                Fragment::Box(b) => {
                    let abs = b.border_box.translate(origin.x, origin.y);
                    self.record(b, abs, &basis);
                    push_children(b, abs, &basis, None, &mut stack);
                }
                Fragment::Line(line) => {
                    let abs = line.rect.translate(origin.x, origin.y);
                    for child in line.children.iter().rev() {
                        stack.push((child, abs.origin, basis));
                    }
                }
                Fragment::Text(_) => {}
            }
        }
    }

    fn record(&mut self, b: &BoxFragment, abs: Rect, basis: &Basis) {
        let Some(node) = b.node else {
            return;
        };
        let key = (node, b.pseudo);
        match self.boxes.entry(key) {
            Entry::Vacant(e) => {
                e.insert(BoxInfo {
                    border_box: abs,
                    border: b.border,
                    padding: b.padding,
                    margin: b.margin,
                    table_box: None,
                    container: basis.container,
                    rel_width: basis.rel_width,
                    rel_height: basis.rel_height,
                    inline: matches!(b.kind, BoxFragmentKind::Inline { .. }),
                });
            }
            // A box directly inside a box of the same element is the
            // table box in its wrapper (the collapsed-borders overlay and
            // markers are no boxes of their own).
            Entry::Occupied(mut e) => {
                if basis.owner == Some(key)
                    && e.get().table_box.is_none()
                    && !matches!(
                        b.kind,
                        BoxFragmentKind::CollapsedBorders(_) | BoxFragmentKind::Marker
                    )
                {
                    e.get_mut().table_box = Some((abs, b.border, b.padding));
                }
            }
        }
    }
}

/// Does the root element establish the containing block of its absolutely
/// positioned descendants, instead of the initial containing block (CSS
/// Position 3 §2.1)?
fn root_establishes_containing_block(style: &ComputedStyle) -> bool {
    let b = &style.box_;
    b.position != Position::Static || !b.transform.is_empty() || b.contain_layout || b.contain_paint
}

/// Push the children of `b` (whose border box is at `abs` and which its
/// parent gives `basis`), in reverse so they pop in tree order. `icb` is
/// given for the root element: its absolutely positioned children are laid
/// out against the initial containing block unless it is positioned.
fn push_children<'a>(
    b: &'a BoxFragment,
    abs: Rect,
    basis: &Basis,
    icb: Option<Rect>,
    stack: &mut Vec<(&'a Fragment, Point, Basis)>,
) {
    let (border, padding) = (b.border, b.padding);
    let padding_box = Rect::new(
        abs.x() + border.left,
        abs.y() + border.top,
        (abs.width() - border.left - border.right).max(0.0),
        (abs.height() - border.top - border.bottom).max(0.0),
    );
    let content_width = (padding_box.width() - padding.left - padding.right).max(0.0);
    let content_height = (padding_box.height() - padding.top - padding.bottom).max(0.0);
    // Percentages of a block's children refer to its content box; a height
    // is definite when `height` is a length (or a percentage of a definite
    // height), and anonymous boxes are transparent to percentages (CSS 2.1
    // §10.5, §9.2.1.1). An absolutely positioned box's percentages always
    // resolve, and opposite insets fix its height too (CSS Positioned
    // Layout 3 §4). An inline box's children keep their block container's.
    let (rel_width, rel_height) = if matches!(b.kind, BoxFragmentKind::Inline { .. }) {
        (basis.rel_width, basis.rel_height)
    } else if b.node.is_none() && b.pseudo.is_none() {
        (content_width, basis.rel_height)
    } else {
        let style = &b.style.box_;
        let abspos = matches!(style.position, Position::Absolute | Position::Fixed);
        let [top, _, bottom, _] = &style.inset;
        let definite = match &style.height {
            StyleSize::Length(lv) => abspos || lv.resolve_opt(basis.rel_height).is_some(),
            StyleSize::Auto => {
                abspos
                    && !matches!(top, LengthPercentageOrAuto::Auto)
                    && !matches!(bottom, LengthPercentageOrAuto::Auto)
            }
            // Fills a containing block of definite height.
            StyleSize::Stretch => abspos || basis.rel_height.is_some(),
            _ => false,
        };
        (content_width, definite.then_some(content_height))
    };
    let container = match icb {
        Some(icb) if !root_establishes_containing_block(&b.style) => icb,
        _ => padding_box,
    };
    let child = Basis {
        container,
        rel_width,
        rel_height,
        owner: b.node.map(|n| (n, b.pseudo)),
    };
    for c in b.children.iter().rev() {
        stack.push((c, abs.origin, child));
    }
}

impl super::CssomState {
    /// The used values of `target` of `element` in the current layout
    /// (CSSOM §9: "resolved value" of `width`, `height`, `margin-*`,
    /// `padding-*` and the insets when the element has a box).
    pub(super) fn used_values(
        &self,
        page: &Page,
        element: NodeId,
        target: Target,
        style: &ComputedStyle,
    ) -> UsedValues {
        let pseudo = match target {
            Target::Element => None,
            Target::Pseudo(p) => Some(p),
            Target::Nothing => return UsedValues::default(),
        };
        let key = (page.layout_count(), page.device().viewport);
        let mut index = self.boxes.borrow_mut();
        if index.layout != Some(key) {
            index.build(page.layout_tree().fragments());
            index.layout = Some(key);
        }
        let Some(info) = index.boxes.get(&(element, pseudo)) else {
            return UsedValues::default();
        };
        let mut used = used_from_box(info, style, page.device());
        if pseudo.is_none() && is_grid_container(style) {
            // Grid 2 §7.2.6: the used track lists of the container's latest
            // layout, found by its content box.
            let (bb, border, padding) =
                info.table_box
                    .unwrap_or((info.border_box, info.border, info.padding));
            let content = Size::new(
                bb.width() - border.left - border.right - padding.left - padding.right,
                bb.height() - border.top - border.bottom - padding.top - padding.bottom,
            );
            if let Some(tracks) = page.layout_tree().grid_tracks(element, content) {
                used.grid_template_columns = Some(used_axis(&tracks.columns));
                used.grid_template_rows = Some(used_axis(&tracks.rows));
            }
        }
        used
    }
}

/// Is the box of an element with `style` a grid container?
fn is_grid_container(style: &ComputedStyle) -> bool {
    matches!(
        style.display(),
        Display::Normal {
            inside: DisplayInside::Grid,
            ..
        }
    )
}

fn used_axis(axis: &GridAxisTracks) -> UsedGridAxis {
    UsedGridAxis {
        sizes: axis.sizes.clone(),
        leading_implicit: axis.leading_implicit,
        auto_repeats: axis.auto_repeats,
        subgrid_lines: axis.subgrid_lines.clone(),
    }
}

/// The used values of one box.
fn used_from_box(info: &BoxInfo, style: &ComputedStyle, device: &Device) -> UsedValues {
    let mut used = UsedValues::default();
    let (bb, border, padding) =
        info.table_box
            .unwrap_or((info.border_box, info.border, info.padding));
    let margin = info.margin;
    if !info.inline {
        used.border_box_width = Some(bb.width());
        used.border_box_height = Some(bb.height());
        let (width, height) = if style.box_.box_sizing == BoxSizing::BorderBox {
            (bb.width(), bb.height())
        } else {
            (
                bb.width() - border.left - border.right - padding.left - padding.right,
                bb.height() - border.top - border.bottom - padding.top - padding.bottom,
            )
        };
        used.width = Some(width.max(0.0));
        used.height = Some(height.max(0.0));
        used.margin = [margin.top, margin.right, margin.bottom, margin.left].map(Some);
        used.padding = [padding.top, padding.right, padding.bottom, padding.left].map(Some);
    }
    used.inset = match style.box_.position {
        Position::Static => [None; 4],
        Position::Relative | Position::Sticky => relative_insets(info, style),
        Position::Absolute | Position::Fixed => absolute_insets(info, style, device),
    };
    used
}

/// CSS Positioned Layout 3 §3.4: a relatively positioned box's used insets
/// are its specified ones, opposite insets cancelling (the start side wins
/// when both are given; left-to-right assumed).
fn relative_insets(info: &BoxInfo, style: &ComputedStyle) -> [Option<f32>; 4] {
    let inset = &style.box_.inset;
    // The containing block's content box; a percentage of an indefinite
    // height is `auto` (CSS 2.1 §9.4.3).
    let basis = (info.rel_height, Some(info.rel_width));
    let resolve = |lp: &LengthPercentageOrAuto, basis: Option<f32>| match lp {
        LengthPercentageOrAuto::Auto => None,
        LengthPercentageOrAuto::Length(l) => l.resolve_opt(basis),
    };
    let axis =
        |start: &LengthPercentageOrAuto, end: &LengthPercentageOrAuto, basis: Option<f32>| {
            let start_used = match (resolve(start, basis), resolve(end, basis)) {
                (Some(s), _) => s,
                (None, Some(e)) => -e,
                (None, None) => 0.0,
            };
            (start_used, -start_used)
        };
    let (top, bottom) = axis(&inset[0], &inset[2], basis.0);
    let (left, right) = axis(&inset[3], &inset[1], basis.1);
    [Some(top), Some(right), Some(bottom), Some(left)]
}

/// The used insets of an absolutely positioned box: its margin box's
/// distance from the sides of its containing block's padding box. Fixed
/// boxes are placed against the initial containing block (the viewport).
fn absolute_insets(info: &BoxInfo, style: &ComputedStyle, device: &Device) -> [Option<f32>; 4] {
    let container = if style.box_.position == Position::Fixed {
        Rect::new(0.0, 0.0, device.viewport.width, device.viewport.height)
    } else {
        info.container
    };
    let (bb, m) = (info.border_box, info.margin);
    [
        Some(bb.y() - m.top - container.y()),
        Some(container.max_x() - (bb.max_x() + m.right)),
        Some(container.max_y() - (bb.max_y() + m.bottom)),
        Some(bb.x() - m.left - container.x()),
    ]
}
