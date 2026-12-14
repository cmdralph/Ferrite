//! CSSOM View §6–§7 geometry of elements and the document: boxes
//! (`getBoundingClientRect`, `getClientRects`), `client*`, `scrollWidth`/
//! `scrollHeight`, `offset*`, `checkVisibility`, `elementFromPoint`,
//! `elementsFromPoint` and `scrollingElement`.
//!
//! Every measurement starts by bringing style and layout up to date
//! ([`Page::flush_layout`], which returns at once when nothing changed)
//! and then reads the [`Index`] of the current layout: one walk of the
//! fragment tree that records, for every element, the pieces of its
//! principal box with everything the members below need, so a loop of
//! reads costs one walk per layout, not one per read. The index follows
//! the fragment tree, whose parents are containing blocks (an absolutely
//! positioned box is a child of its containing block's fragment), so the
//! scroll containers that move a box are the ones in its fragment
//! ancestry, not necessarily its DOM ancestors.
//!
//! Coordinates: the index holds boxes in page (canvas) coordinates at
//! zero scroll offsets. Reading a rectangle subtracts the offsets of the
//! scroll containers around the box and then the root scroll position
//! (except for fixed-position boxes, which the root does not move).
//!
//! Transforms: the 2D `transform` of every box and its ancestors applies
//! to the rectangles of `getBoundingClientRect`/`getClientRects` (their
//! bounding boxes, CSS Transforms 1 §6; non-atomic inline boxes ignore
//! `transform`, as layout does). `matrix3d()` is flattened and
//! `perspective()` ignored, as paint does. `offset*`, `client*` and
//! `scroll*` ignore transforms, as the specification says.
//!
//! Not implemented (the members exist, the behaviour is the
//! approximation named): scrollbars take no space (overlay scrollbars),
//! so `clientWidth` is the padding box; writing modes other than
//! `horizontal-tb` and `direction: rtl` are not taken into account;
//! `position: sticky` offsets are not applied; `content-visibility` is
//! unsupported, so `checkVisibility` never finds hidden contents.

use std::collections::HashMap;
use std::rc::Rc;

use ferrite_css::values::{Position, TransformFunction, Visibility};
use ferrite_dom::{NodeId, QuirksMode, atoms};
use ferrite_gfx::{Point, Rect, SideOffsets, Transform2D};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, Fragment};
use ferrite_script::{AttributeDef, CallArgs, ErrorKind, MethodDef, Realm, Throw, Value};

use super::rect::{new_rect, new_rect_list};
use crate::page::Page;
use crate::script::bindings::webidl::{boolean, dictionary_member, double};
use crate::script::bindings::window::View;
use crate::script::bindings::wrap::{node_value, this_node};
use crate::script::bindings::{define_members, host, with_doc, with_page};

/// No scroll container.
pub(super) const NONE: u32 = u32::MAX;

/// Most fragments one index walk visits.
const MAX_VISITS: usize = 4_000_000;

/// One piece of an element's principal box (several for an inline box
/// broken across lines).
pub(super) struct BoxInfo {
    /// The border box in page coordinates, ignoring transforms and
    /// scrolling.
    layout: Rect,
    /// The bounding box of the transformed border box, in page
    /// coordinates at zero scroll offsets.
    client0: Rect,
    /// The nearest scroll container around the box ([`NONE`]).
    pub(super) container: u32,
    /// Inside a fixed-position box (the root scroll does not move it).
    fixed: bool,
    /// A piece of a non-atomic inline box.
    inline: bool,
    border: SideOffsets,
    /// The padding box size.
    padding: (f32, f32),
    /// The scrolling area's size (at least the padding box).
    scroll: (f32, f32),
    /// The box is a scroll container: its largest scroll offset.
    pub(super) scroll_max: Option<Point>,
    /// The next piece of the same element.
    next: u32,
}

/// A scroll container, with what scrolling it does to the boxes inside.
pub(super) struct ContainerInfo {
    /// `BoxFragment::scroll_id`, the key of `Page::scroll_offsets`.
    pub(super) id: u64,
    /// The scroll container around this one ([`NONE`]).
    pub(super) parent: u32,
    /// The linear part (a, b, c, d) of the transform from the container's
    /// coordinates to the page: scrolling by `o` moves its contents by
    /// `-linear · o` in the page.
    linear: [f32; 4],
    /// The scrollport (padding box), bounding box in page coordinates at
    /// zero offsets of the containers around it.
    port: Rect,
    /// Inside a fixed-position box (the root scroll does not move it).
    fixed: bool,
    pub(super) max: Point,
}

/// The geometry of one layout; see the module documentation.
pub(crate) struct Index {
    layout_count: u64,
    boxes: Vec<BoxInfo>,
    /// Each element's first and last piece in `boxes`.
    nodes: HashMap<NodeId, (u32, u32)>,
    pub(super) containers: Vec<ContainerInfo>,
}

/// What a box passes to its children while the index is built.
#[derive(Clone, Copy)]
struct Ctx {
    /// The transform from the parent's content coordinates to the page
    /// (scroll offsets excluded).
    pm: Transform2D,
    /// The parent's content origin in page coordinates, ignoring
    /// transforms.
    lo: Point,
    container: u32,
    fixed: bool,
    /// The element of the parent box (a box directly inside another box
    /// of the same element, a table's grid box in its wrapper, is not a
    /// separate piece).
    parent_node: Option<NodeId>,
    /// The parent is the root fragment.
    root_child: bool,
}

/// CSS Transforms 1 §6.1: the matrix of `b` in its own coordinates.
/// Identity when it has none, when it is a non-atomic inline box (CSS
/// Transforms 1 §2) or when the result is not finite.
fn box_transform(b: &BoxFragment) -> Transform2D {
    let bx = &b.style.box_;
    if bx.transform.is_empty() || matches!(b.kind, BoxFragmentKind::Inline { .. }) {
        return Transform2D::IDENTITY;
    }
    let (w, h) = (b.border_box.width(), b.border_box.height());
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let ox = finite(bx.transform_origin.0.resolve(w));
    let oy = finite(bx.transform_origin.1.resolve(h));
    let mut m = Transform2D::IDENTITY;
    for f in bx.transform.iter() {
        let fm = match f {
            TransformFunction::Matrix([a, b, c, d, e, f]) => {
                Transform2D::new(*a, *b, *c, *d, *e, *f)
            }
            TransformFunction::Translate(x, y) => {
                Transform2D::translation(x.resolve(w), y.resolve(h))
            }
            TransformFunction::Scale(sx, sy) => Transform2D::scaling(*sx, *sy),
            TransformFunction::Rotate(a) => Transform2D::rotation(*a),
            TransformFunction::Skew(ax, ay) => Transform2D::skew(*ax, *ay),
            TransformFunction::Matrix3d(m3) => {
                Transform2D::new(m3[0], m3[1], m3[4], m3[5], m3[12], m3[13])
            }
            TransformFunction::Perspective(_) => Transform2D::IDENTITY,
        };
        // Later functions apply first.
        m = fm.then(&m);
    }
    let full = Transform2D::translation(-ox, -oy)
        .then(&m)
        .then(&Transform2D::translation(ox, oy));
    if [full.a, full.b, full.c, full.d, full.e, full.f]
        .iter()
        .all(|v| v.is_finite())
    {
        full
    } else {
        Transform2D::IDENTITY
    }
}

/// Keep rectangle coordinates finite (an overflowing transform).
fn finite_rect(r: Rect) -> Rect {
    if r.is_finite() { r } else { Rect::ZERO }
}

impl Index {
    fn empty(layout_count: u64) -> Self {
        Self {
            layout_count,
            boxes: Vec::new(),
            nodes: HashMap::new(),
            containers: Vec::new(),
        }
    }

    /// Walk the fragment tree of `page`'s current layout.
    fn build(page: &Page, layout_count: u64) -> Self {
        let mut index = Self::empty(layout_count);
        let Some(root) = page.layout_tree().fragments().root.as_ref() else {
            return index;
        };
        let mut stack: Vec<(&Fragment, Ctx)> = Vec::new();
        let start = Ctx {
            pm: Transform2D::IDENTITY,
            lo: Point::ZERO,
            container: NONE,
            fixed: false,
            parent_node: None,
            root_child: false,
        };
        index.visit_box(root, &start, true, &mut stack);
        let mut visits = 0usize;
        while let Some((fragment, ctx)) = stack.pop() {
            visits += 1;
            if visits > MAX_VISITS {
                break;
            }
            match fragment {
                Fragment::Box(b) => index.visit_box(b, &ctx, false, &mut stack),
                Fragment::Line(line) => {
                    let o = line.rect.origin;
                    let inner = Ctx {
                        pm: Transform2D::translation(o.x, o.y).then(&ctx.pm),
                        lo: Point::new(ctx.lo.x + o.x, ctx.lo.y + o.y),
                        parent_node: None,
                        root_child: false,
                        ..ctx
                    };
                    for c in line.children.iter().rev() {
                        stack.push((c, inner));
                    }
                }
                Fragment::Text(_) => {}
            }
        }
        index
    }

    fn visit_box<'a>(
        &mut self,
        b: &'a BoxFragment,
        ctx: &Ctx,
        is_root: bool,
        stack: &mut Vec<(&'a Fragment, Ctx)>,
    ) {
        let (w, h) = (b.border_box.width(), b.border_box.height());
        let origin = b.border_box.origin;
        let lo = Point::new(ctx.lo.x + origin.x, ctx.lo.y + origin.y);
        let m = box_transform(b)
            .then(&Transform2D::translation(origin.x, origin.y))
            .then(&ctx.pm);
        let fixed = ctx.fixed || (ctx.root_child && b.style.position() == Position::Fixed);
        let border = b.border;
        let padding = (
            (w - border.left - border.right).max(0.0),
            (h - border.top - border.bottom).max(0.0),
        );
        let overflow = b.scrollable_overflow;
        let pb = b.padding_box();
        let own = !matches!(
            b.kind,
            BoxFragmentKind::CollapsedBorders(_) | BoxFragmentKind::Marker
        );
        if let Some(node) = b.node
            && b.pseudo.is_none()
            && own
            && ctx.parent_node != Some(node)
        {
            let scroll_max = b.scroll_id.map(|_| {
                Point::new(
                    (overflow.max_x() - pb.max_x()).max(0.0),
                    (overflow.max_y() - pb.max_y()).max(0.0),
                )
            });
            let piece = u32::try_from(self.boxes.len()).unwrap_or(NONE);
            self.boxes.push(BoxInfo {
                layout: finite_rect(Rect::new(lo.x, lo.y, w, h)),
                client0: finite_rect(m.outer_rect(&Rect::new(0.0, 0.0, w, h))),
                container: ctx.container,
                fixed,
                inline: matches!(b.kind, BoxFragmentKind::Inline { .. }),
                border,
                padding,
                scroll: (
                    (overflow.max_x() - border.left).max(padding.0),
                    (overflow.max_y() - border.top).max(padding.1),
                ),
                scroll_max,
                next: NONE,
            });
            match self.nodes.get_mut(&node) {
                Some((_, last)) => {
                    if let Some(prev) = self.boxes.get_mut(*last as usize) {
                        prev.next = piece;
                    }
                    *last = piece;
                }
                None => {
                    self.nodes.insert(node, (piece, piece));
                }
            }
        }
        let mut container = ctx.container;
        if let Some(id) = b.scroll_id {
            container = u32::try_from(self.containers.len()).unwrap_or(NONE);
            self.containers.push(ContainerInfo {
                id,
                parent: ctx.container,
                linear: [m.a, m.b, m.c, m.d],
                port: finite_rect(m.outer_rect(&pb)),
                fixed,
                max: Point::new(
                    (overflow.max_x() - pb.max_x()).max(0.0),
                    (overflow.max_y() - pb.max_y()).max(0.0),
                ),
            });
        }
        let child = Ctx {
            pm: m,
            lo,
            container,
            fixed,
            parent_node: if b.pseudo.is_none() { b.node } else { None },
            root_child: is_root && ferrite_layout::hit::root_pins_fixed(b),
        };
        for c in b.children.iter().rev() {
            stack.push((c, child));
        }
    }

    /// The pieces of `node`'s principal box, in tree order.
    fn pieces(&self, node: NodeId) -> impl Iterator<Item = &BoxInfo> {
        let mut next = self.nodes.get(&node).map_or(NONE, |&(first, _)| first);
        std::iter::from_fn(move || {
            let piece = self.boxes.get(next as usize)?;
            next = piece.next;
            Some(piece)
        })
    }

    pub(super) fn first(&self, node: NodeId) -> Option<&BoxInfo> {
        self.pieces(node).next()
    }

    /// Where scrolling container `c` itself (by its offset in `offsets`)
    /// moved the boxes inside it, in page coordinates.
    pub(super) fn container_shift(
        &self,
        c: &ContainerInfo,
        offsets: &HashMap<u64, Point>,
    ) -> (f64, f64) {
        match offsets.get(&c.id) {
            Some(o) => self.shift_by(c, f64::from(o.x), f64::from(o.y)),
            None => (0.0, 0.0),
        }
    }

    /// Where scrolling `c` by `(ox, oy)` moves the boxes inside it.
    pub(super) fn shift_by(&self, c: &ContainerInfo, ox: f64, oy: f64) -> (f64, f64) {
        let [a, b, cc, d] = c.linear.map(f64::from);
        (-(a * ox + cc * oy), -(b * ox + d * oy))
    }

    /// Where scrolling the containers around a box (starting at
    /// `container`) moved it, in page coordinates.
    fn scroll_shift(&self, mut container: u32, offsets: &HashMap<u64, Point>) -> (f64, f64) {
        let (mut dx, mut dy) = (0.0f64, 0.0f64);
        while let Some(c) = self.containers.get(container as usize) {
            let (x, y) = self.container_shift(c, offsets);
            dx += x;
            dy += y;
            container = c.parent;
        }
        (dx, dy)
    }

    /// `piece` as a `[x, y, width, height]` rectangle of the viewport.
    /// `shift` remembers the shift of the last container asked about, so
    /// that the pieces of one element (all in one container) walk the
    /// containers around it once.
    fn viewport_rect(
        &self,
        piece: &BoxInfo,
        offsets: &HashMap<u64, Point>,
        view: &View,
        shift: &mut Option<(u32, (f64, f64))>,
    ) -> [f64; 4] {
        let (dx, dy) = match *shift {
            Some((container, s)) if container == piece.container => s,
            _ => {
                let s = self.scroll_shift(piece.container, offsets);
                *shift = Some((piece.container, s));
                s
            }
        };
        let r = piece.client0;
        let (rx, ry) = if piece.fixed {
            (0.0, 0.0)
        } else {
            (view.scroll_x, view.scroll_y)
        };
        [
            f64::from(r.x()) + dx - rx,
            f64::from(r.y()) + dy - ry,
            f64::from(r.width()),
            f64::from(r.height()),
        ]
    }

    /// The scrollport of container `c` as a `[x, y, width, height]`
    /// rectangle of the viewport, given where scrolling the containers
    /// around it moved it (`outer`, see [`Index::scroll_shift`]).
    pub(super) fn port_rect(&self, c: &ContainerInfo, outer: (f64, f64), view: &View) -> [f64; 4] {
        let (rx, ry) = if c.fixed {
            (0.0, 0.0)
        } else {
            (view.scroll_x, view.scroll_y)
        };
        [
            f64::from(c.port.x()) + outer.0 - rx,
            f64::from(c.port.y()) + outer.1 - ry,
            f64::from(c.port.width()),
            f64::from(c.port.height()),
        ]
    }

    /// The rectangles of `node`'s boxes in the viewport.
    pub(super) fn client_rects(
        &self,
        node: NodeId,
        offsets: &HashMap<u64, Point>,
        view: &View,
    ) -> Vec<[f64; 4]> {
        let mut shift = None;
        self.pieces(node)
            .map(|p| self.viewport_rect(p, offsets, view, &mut shift))
            .collect()
    }

    /// CSSOM View §6 `getBoundingClientRect()` steps 2–3: the smallest
    /// rectangle including the first rectangle and every other one that
    /// is not empty; all zero without boxes.
    pub(super) fn bounding_rect(
        &self,
        node: NodeId,
        offsets: &HashMap<u64, Point>,
        view: &View,
    ) -> [f64; 4] {
        let rects = self.client_rects(node, offsets, view);
        let Some((first, rest)) = rects.split_first() else {
            return [0.0; 4];
        };
        let (mut left, mut top) = (first[0], first[1]);
        let (mut right, mut bottom) = (first[0] + first[2], first[1] + first[3]);
        for r in rest.iter().filter(|r| r[2] != 0.0 || r[3] != 0.0) {
            left = left.min(r[0]);
            top = top.min(r[1]);
            right = right.max(r[0] + r[2]);
            bottom = bottom.max(r[1] + r[3]);
        }
        [left, top, right - left, bottom - top]
    }

    /// The bounding box of `node`'s boxes ignoring transforms and
    /// scrolling (page coordinates).
    fn layout_bounds(&self, node: NodeId) -> Option<Rect> {
        let mut pieces = self.pieces(node);
        let first = pieces.next()?;
        Some(pieces.fold(first.layout, |acc, p| acc.union(&p.layout)))
    }

    /// Whether `node`'s box is inside a fixed-position box.
    pub(super) fn is_fixed(&self, node: NodeId) -> bool {
        self.first(node).is_some_and(|b| b.fixed)
    }

    /// Whether `node` is a scroll container (it has a scrolling box).
    pub(super) fn is_scroll_container(&self, node: NodeId) -> bool {
        self.first(node).is_some_and(|b| b.scroll_max.is_some())
    }
}

// ----------------------------------------------------------------------
// Running a measurement
// ----------------------------------------------------------------------

/// Run `f` on the page, the geometry index of its up-to-date layout and
/// the window's [`View`]. Pending style and layout changes are applied
/// first (and cost nothing when there are none); the index is rebuilt
/// only after a layout. Stale scroll offsets (of containers that no
/// longer exist, or beyond what the content allows) are fixed when it is
/// rebuilt, so a container's scroll position survives relayout as long
/// as the container exists.
pub(super) fn measure<R>(
    realm: &mut dyn Realm,
    f: impl FnOnce(&mut Page, &Index, &View) -> R,
) -> Result<R, Throw> {
    let host = host(realm)?;
    let view = host.bindings.window.view.get();
    with_page(realm, |page| {
        page.flush_layout();
        let count = page.layout_count();
        let cached = host
            .bindings
            .geometry
            .index
            .borrow()
            .as_ref()
            .filter(|i| i.layout_count == count)
            .cloned();
        let index = match cached {
            Some(index) => index,
            None => {
                let index = Rc::new(Index::build(page, count));
                reconcile_offsets(page, &index);
                *host.bindings.geometry.index.borrow_mut() = Some(index.clone());
                index
            }
        };
        f(page, &index, &view)
    })
}

/// Drop the scroll offsets of elements that are no longer scroll
/// containers and clamp the others to their new range.
fn reconcile_offsets(page: &mut Page, index: &Index) {
    if page.scroll_offsets.is_empty() {
        return;
    }
    let max: HashMap<u64, Point> = index.containers.iter().map(|c| (c.id, c.max)).collect();
    let before = page.scroll_offsets.len();
    let mut changed = false;
    page.scroll_offsets.retain(|id, offset| match max.get(id) {
        Some(m) => {
            let clamped = Point::new(offset.x.clamp(0.0, m.x), offset.y.clamp(0.0, m.y));
            changed |= clamped != *offset;
            *offset = clamped;
            true
        }
        None => false,
    });
    if changed || page.scroll_offsets.len() != before {
        page.invalidate_paint();
    }
}

/// The element `this` is (TypeError "Illegal invocation" for any other
/// object).
pub(super) fn this_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    let node = this_node(realm, args)?;
    if with_doc(realm, |doc| doc.is_element(node))? {
        Ok(node)
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// The scrolling "viewport" elements of `page`'s document: the root
/// element, or in quirks mode the body element (CSSOM View §7: they
/// report the viewport's size and scroll position).
pub(super) fn is_viewport_element(page: &Page, node: NodeId) -> bool {
    if page.doc.quirks_mode() == QuirksMode::Quirks {
        page.doc.body() == Some(node)
    } else {
        page.doc.document_element() == Some(node)
    }
}

/// Round half up, as the integer attributes do (CSSOM View: values are
/// rounded as the layout does).
fn round_long(v: f64) -> f64 {
    (v + 0.5).floor()
}

// ----------------------------------------------------------------------
// Installation
// ----------------------------------------------------------------------

const ELEMENT_METHODS: &[MethodDef] = &[
    MethodDef {
        name: "getClientRects",
        length: 0,
        f: get_client_rects,
    },
    MethodDef {
        name: "getBoundingClientRect",
        length: 0,
        f: get_bounding_client_rect,
    },
    MethodDef {
        name: "checkVisibility",
        length: 0,
        f: check_visibility,
    },
];

const ELEMENT_ATTRIBUTES: &[AttributeDef] = &[
    AttributeDef {
        name: "scrollWidth",
        get: scroll_width,
        set: None,
    },
    AttributeDef {
        name: "scrollHeight",
        get: scroll_height,
        set: None,
    },
    AttributeDef {
        name: "clientTop",
        get: client_top,
        set: None,
    },
    AttributeDef {
        name: "clientLeft",
        get: client_left,
        set: None,
    },
    AttributeDef {
        name: "clientWidth",
        get: client_width,
        set: None,
    },
    AttributeDef {
        name: "clientHeight",
        get: client_height,
        set: None,
    },
];

const HTML_ELEMENT_ATTRIBUTES: &[AttributeDef] = &[
    AttributeDef {
        name: "offsetParent",
        get: offset_parent,
        set: None,
    },
    AttributeDef {
        name: "offsetTop",
        get: offset_top,
        set: None,
    },
    AttributeDef {
        name: "offsetLeft",
        get: offset_left,
        set: None,
    },
    AttributeDef {
        name: "offsetWidth",
        get: offset_width,
        set: None,
    },
    AttributeDef {
        name: "offsetHeight",
        get: offset_height,
        set: None,
    },
];

const DOCUMENT_METHODS: &[MethodDef] = &[
    MethodDef {
        name: "elementFromPoint",
        length: 2,
        f: element_from_point,
    },
    MethodDef {
        name: "elementsFromPoint",
        length: 2,
        f: elements_from_point,
    },
];

const DOCUMENT_ATTRIBUTES: &[AttributeDef] = &[AttributeDef {
    name: "scrollingElement",
    get: scrolling_element,
    set: None,
}];

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_members(realm, "Element", ELEMENT_METHODS, ELEMENT_ATTRIBUTES)?;
    define_members(realm, "HTMLElement", &[], HTML_ELEMENT_ATTRIBUTES)?;
    define_members(realm, "Document", DOCUMENT_METHODS, DOCUMENT_ATTRIBUTES)
}

// ----------------------------------------------------------------------
// Element: boxes
// ----------------------------------------------------------------------

/// `getClientRects()`: a rectangle for each box of the element (CSSOM
/// View §6); none for an element with no box (`display: none`, not in
/// the document).
fn get_client_rects(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let rects = measure(realm, |page, index, view| {
        index.client_rects(node, &page.scroll_offsets, view)
    })?;
    Ok(Value::Object(new_rect_list(realm, &rects)?))
}

/// `getBoundingClientRect()`.
fn get_bounding_client_rect(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let rect = measure(realm, |page, index, view| {
        index.bounding_rect(node, &page.scroll_offsets, view)
    })?;
    Ok(Value::Object(new_rect(realm, rect)?))
}

/// `checkVisibility(options)` (CSSOM View §6): false without a box
/// (`display: none` somewhere above, `display: contents`, not in the
/// document); with `checkOpacity`, false when the element or an
/// ancestor has `opacity: 0`; with `checkVisibilityCSS`, false when its
/// `visibility` is not `visible`. `contentVisibilityAuto` has no effect
/// (`content-visibility` is unsupported).
fn check_visibility(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let options = args.arg(0);
    // The members of `CheckVisibilityOptions` in lexicographic order.
    let mut flags = [false; 5];
    for (flag, name) in flags.iter_mut().zip([
        "checkOpacity",
        "checkVisibilityCSS",
        "contentVisibilityAuto",
        "opacityProperty",
        "visibilityProperty",
    ]) {
        *flag = boolean(&dictionary_member(realm, options, name)?);
    }
    let check_opacity = flags[0] || flags[3];
    let check_visibility = flags[1] || flags[4];
    let visible = measure(realm, |page, index, _| {
        if index.first(node).is_none() {
            return false;
        }
        if check_visibility
            && page
                .styles()
                .get(node)
                .is_some_and(|s| s.inherited.visibility != Visibility::Visible)
        {
            return false;
        }
        if check_opacity {
            let mut current = Some(node);
            while let Some(n) = current {
                if page.styles().get(n).is_some_and(|s| s.box_.opacity <= 0.0) {
                    return false;
                }
                current = page.doc.parent_element(n);
            }
        }
        true
    })?;
    Ok(Value::Bool(visible))
}

// ----------------------------------------------------------------------
// Element: client* and scroll sizes
// ----------------------------------------------------------------------

/// `clientTop`: the top border width, 0 without a box or for an inline
/// box (CSSOM View §7).
fn client_top(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    client_edge(realm, args, |b| b.border.top)
}

/// `clientLeft`.
fn client_left(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    client_edge(realm, args, |b| b.border.left)
}

fn client_edge(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    edge: fn(&BoxInfo) -> f32,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = measure(realm, |_, index, _| match index.first(node) {
        Some(b) if !b.inline => round_long(f64::from(edge(b))),
        _ => 0.0,
    })?;
    Ok(Value::Number(v))
}

/// `clientWidth`: the padding box width (no scrollbars take space), the
/// viewport's for the root element (the body in quirks mode).
fn client_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    client_size(realm, args, true)
}

/// `clientHeight`.
fn client_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    client_size(realm, args, false)
}

fn client_size(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    horizontal: bool,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = measure(realm, |page, index, view| {
        let Some(b) = index.first(node) else {
            return 0.0;
        };
        if b.inline {
            return 0.0;
        }
        if is_viewport_element(page, node) {
            return if horizontal { view.width } else { view.height }.trunc();
        }
        round_long(f64::from(if horizontal {
            b.padding.0
        } else {
            b.padding.1
        }))
    })?;
    Ok(Value::Number(v))
}

/// `scrollWidth`: the width of the scrolling area (the padding box
/// extended by the overflow); the viewport's scrolling area for the root
/// element (the body in quirks mode).
fn scroll_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    scroll_size(realm, args, true)
}

/// `scrollHeight`.
fn scroll_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    scroll_size(realm, args, false)
}

fn scroll_size(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    horizontal: bool,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = measure(realm, |page, index, view| {
        let Some(b) = index.first(node) else {
            return 0.0;
        };
        if is_viewport_element(page, node) {
            let content = page.content_size();
            let (c, v) = if horizontal {
                (content.width, view.width)
            } else {
                (content.height, view.height)
            };
            return round_long(f64::from(c).max(v.trunc()));
        }
        if b.inline {
            return 0.0;
        }
        round_long(f64::from(if horizontal { b.scroll.0 } else { b.scroll.1 }))
    })?;
    Ok(Value::Number(v))
}

// ----------------------------------------------------------------------
// HTMLElement: offset*
// ----------------------------------------------------------------------

/// CSSOM View §7 `offsetParent`: null for the root element, the body
/// element, fixed-position elements and elements without a box; else the
/// nearest ancestor with a box that is positioned, or the body element,
/// or (for a static element) a `td`, `th` or `table`.
fn offset_parent_of(page: &Page, index: &Index, node: NodeId) -> Option<NodeId> {
    let doc = &page.doc;
    index.first(node)?;
    if doc.document_element() == Some(node) || doc.body() == Some(node) {
        return None;
    }
    let position = page.styles().get(node)?.position();
    if position == Position::Fixed {
        return None;
    }
    let mut current = doc.parent_element(node);
    while let Some(ancestor) = current {
        if index.first(ancestor).is_some() {
            let positioned = page
                .styles()
                .get(ancestor)
                .is_some_and(|s| s.position() != Position::Static);
            let table_part = position == Position::Static
                && [&atoms::TD, &atoms::TH, &atoms::TABLE]
                    .iter()
                    .any(|name| doc.is_html_element(ancestor, name));
            if positioned || table_part || doc.body() == Some(ancestor) {
                return Some(ancestor);
            }
        }
        current = doc.parent_element(ancestor);
    }
    None
}

fn offset_parent(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let parent = measure(realm, |page, index, _| offset_parent_of(page, index, node))?;
    node_value(realm, parent)
}

/// The top-left corner of `node`'s border box relative to its
/// offsetParent's padding edge (or the page origin without one), and
/// the size of its bounding box; `None` for the body element and
/// elements without a box.
fn offset_box(page: &Page, index: &Index, node: NodeId) -> Option<(f64, f64, f64, f64)> {
    if page.doc.body() == Some(node) {
        return None;
    }
    let bounds = index.layout_bounds(node)?;
    let (mut x, mut y) = (f64::from(bounds.x()), f64::from(bounds.y()));
    if let Some(parent) = offset_parent_of(page, index, node)
        && let Some(p) = index.first(parent)
    {
        x -= f64::from(p.layout.x() + p.border.left);
        y -= f64::from(p.layout.y() + p.border.top);
    }
    Some((x, y, f64::from(bounds.width()), f64::from(bounds.height())))
}

fn offset_value(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    pick: fn((f64, f64, f64, f64)) -> f64,
) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let v = measure(realm, |page, index, _| {
        offset_box(page, index, node).map_or(0.0, pick)
    })?;
    Ok(Value::Number(v))
}

fn offset_top(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    offset_value(realm, args, |(_, y, _, _)| round_long(y))
}

fn offset_left(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    offset_value(realm, args, |(x, _, _, _)| round_long(x))
}

/// `offsetWidth`: the width of the bounding box of the element's boxes,
/// snapped to whole pixels at its position.
fn offset_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    offset_value(realm, args, |(x, _, w, _)| {
        round_long(x + w) - round_long(x)
    })
}

fn offset_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    offset_value(realm, args, |(_, y, _, h)| {
        round_long(y + h) - round_long(y)
    })
}

// ----------------------------------------------------------------------
// Document
// ----------------------------------------------------------------------

/// Whether `this` is the window's document (other documents, made by
/// `createHTMLDocument()`, have no viewport); TypeError when `this` is
/// not a Document at all.
fn this_is_active_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<bool, Throw> {
    let node = this_node(realm, args)?;
    let known = with_doc(realm, |doc| {
        doc.get(node)
            .filter(|_| doc.data(node).node_type() == 9)
            .map(|_| doc.root() == node)
    })?;
    match known {
        Some(active) => Ok(active),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

/// The viewport point `(x, y)` as a page point, if it is inside the
/// viewport (CSSOM View §6 `elementFromPoint` step 2).
fn viewport_point(view: &View, x: f64, y: f64) -> Option<Point> {
    if x < 0.0 || y < 0.0 || x > view.width || y > view.height {
        return None;
    }
    Some(Point::new(
        (x + view.scroll_x) as f32,
        (y + view.scroll_y) as f32,
    ))
}

/// The root scroll position of `view`, for hit testing (boxes fixed to the
/// viewport stay where they are).
fn root_scroll(view: &View) -> Point {
    Point::new(view.scroll_x as f32, view.scroll_y as f32)
}

/// `elementFromPoint(x, y)`: the topmost element at the viewport point,
/// the root element when the point is inside the viewport but over
/// nothing, null outside the viewport. The arguments are `double`s:
/// NaN and infinities are TypeErrors.
fn element_from_point(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let active = this_is_active_document(realm, args)?;
    crate::script::bindings::webidl::require_args(realm, args, 2, "Document.elementFromPoint")?;
    let x = double(realm, args.arg(0))?;
    let y = double(realm, args.arg(1))?;
    if !active {
        return Ok(Value::Null);
    }
    let found = measure(realm, |page, _, view| {
        let point = viewport_point(view, x, y)?;
        let root_scroll = root_scroll(view);
        let hit = page
            .hit_test(point, root_scroll)
            .and_then(|h| page.hit_element(&h));
        hit.or_else(|| page.doc.document_element())
    })?;
    node_value(realm, found)
}

/// `elementsFromPoint(x, y)`: every element at the viewport point,
/// topmost first (each once), ending with the root element.
fn elements_from_point(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let active = this_is_active_document(realm, args)?;
    crate::script::bindings::webidl::require_args(realm, args, 2, "Document.elementsFromPoint")?;
    let x = double(realm, args.arg(0))?;
    let y = double(realm, args.arg(1))?;
    let found = if active {
        measure(realm, |page, _, view| {
            let Some(point) = viewport_point(view, x, y) else {
                return Vec::new();
            };
            let stack =
                page.layout_tree()
                    .hit_test_stack(point, root_scroll(view), &page.scroll_offsets);
            let mut seen = std::collections::HashSet::new();
            let mut elements: Vec<NodeId> = stack
                .iter()
                .filter_map(|h| page.hit_element(h))
                .filter(|&n| seen.insert(n))
                .collect();
            if let Some(root) = page.doc.document_element()
                && seen.insert(root)
            {
                elements.push(root);
            }
            elements
        })?
    } else {
        Vec::new()
    };
    let mut items = Vec::with_capacity(found.len());
    for node in found {
        items.push(node_value(realm, Some(node))?);
    }
    Ok(Value::Object(realm.new_array(items)))
}

/// `scrollingElement` (CSSOM View §6): the root element, or in quirks
/// mode the body element unless it is a scroll container of its own
/// ("potentially scrollable"), else null.
fn scrolling_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let active = this_is_active_document(realm, args)?;
    if !active {
        return Ok(Value::Null);
    }
    let element = measure(realm, |page, index, _| {
        if page.doc.quirks_mode() != QuirksMode::Quirks {
            return page.doc.document_element();
        }
        page.doc.body().filter(|&b| !index.is_scroll_container(b))
    })?;
    node_value(realm, element)
}
