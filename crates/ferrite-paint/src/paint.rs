//! Phase 2 of display-list construction: walk the [`PaintTree`] in CSS 2.1
//! Appendix E order and emit display items.

use std::collections::BTreeMap;
use std::sync::Arc;

use ferrite_css::values::Visibility;
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::{ImageData, ImageKey, Rect};
use ferrite_layout::ImageResources;
use ferrite_layout::fragment::BoxFragment;

use crate::border::{BoxGeom, border_item, box_shadows, outline_item};
use crate::display_list::{DisplayItem, StackingContext};
use crate::effects::{context_params, masked_out};
use crate::emit::Emitter;
use crate::stacking::{Item, NodeIdx, PaintTree, Part};
use crate::util::Reporter;

/// Read-only inputs of phase 2.
pub(crate) struct Env<'a> {
    pub images: &'a BTreeMap<ImageKey, Arc<ImageData>>,
    pub resources: &'a ImageResources,
    pub doc: Option<&'a Document>,
    /// The whole canvas (painting area of the root background).
    pub canvas_rect: Rect,
    /// The visible region in page coordinates.
    pub viewport: Rect,
    /// The initial containing block (page coordinates; its size is the
    /// viewport's): the positioning area of `background-attachment: fixed`
    /// layers (CSS Backgrounds 3 §2.8). Added for fixed backgrounds.
    pub icb: Rect,
    /// Element whose background was propagated to the canvas.
    pub canvas_node: Option<NodeId>,
    pub canvas_style: Option<&'a ferrite_css::ComputedStyle>,
}

/// What [`Painter::emit_node`] opened around a node, to close in reverse.
#[derive(Clone, Copy, Debug)]
enum Opened {
    Base,
    Sticky,
    Clip,
    Context,
}

pub(crate) struct Painter<'a, 'f> {
    pub env: &'a Env<'a>,
    pub tree: &'a PaintTree<'f>,
    pub em: Emitter,
    pub rep: &'a mut Reporter,
    /// The display list's image table.
    pub images: BTreeMap<ImageKey, Arc<ImageData>>,
    pub scratch: Vec<DisplayItem>,
    /// Counter for ids of text-shadow blur groups.
    pub effect_ids: u64,
    /// Pre-repeated background tiles made this build: (source, nx, ny) to
    /// the derived image key.
    pub composed: std::collections::HashMap<(ImageKey, u32, u32), ImageKey>,
    /// The glyph runs of the last box with a `background-clip: text` layer
    /// (`crate::text_clip`).
    pub text_clip: Option<crate::text_clip::TextClipCache>,
}

impl Painter<'_, '_> {
    pub(crate) fn is_visible(style: &ferrite_css::ComputedStyle) -> bool {
        style.inherited.visibility == Visibility::Visible
    }

    /// Copy an image into the list's table; `false` when it is not decoded.
    pub(crate) fn use_image(&mut self, key: ImageKey) -> bool {
        if self.images.contains_key(&key) {
            return true;
        }
        match self.env.images.get(&key) {
            Some(data) => {
                self.images.insert(key, Arc::clone(data));
                true
            }
            None => false,
        }
    }

    /// Emit the outer or inset box shadows of a box.
    fn shadows(&mut self, b: &BoxFragment, g: &BoxGeom, inset: bool) {
        let mut items = std::mem::take(&mut self.scratch);
        items.clear();
        box_shadows(b, g, inset, &mut items);
        for it in items.drain(..) {
            self.em.leaf(it);
        }
        self.scratch = items;
    }

    /// Paint one painting node: a (pseudo) stacking context, §E.2 steps 1–10.
    ///
    /// A real stacking context is emitted as: the clip chain of its
    /// fragment ancestors, then a sticky frame (`position: sticky`), then
    /// its `clip` rectangle and `clip-path` (outside the group, so they
    /// apply after filters as CSS Masking 1 §1 orders them), then the
    /// stacking context (transform, opacity, filters, blending, isolation)
    /// and its content. With a transform, or for fixed content, the clips
    /// go inside the context instead: they are in the element's local
    /// coordinate space.
    pub(crate) fn emit_node(&mut self, n: NodeIdx) {
        let tree = self.tree;
        let Some(node) = tree.nodes.get(n as usize) else {
            return;
        };
        if self.em.is_stopped() {
            return;
        }
        self.em.set_clip(node.clip, tree);
        // Structural items opened here, innermost last.
        let mut opened: Vec<Opened> = Vec::new();
        if node.real {
            if masked_out(node.frag, self.env.resources, self.rep) {
                return;
            }
            let Some(params) =
                context_params(node.frag, node.origin, node.effects.as_deref(), self.rep)
            else {
                // Not rendered: opacity 0 or a non-invertible transform
                // (CSS Transforms 1 §6).
                return;
            };
            let fixed = node.fixed && self.em.at_top_level();
            // CSS Compositing 1 §3.2: a stacking context with blending
            // children is an isolated group (the root blends with the
            // canvas). Without blending children, `isolation: isolate`
            // changes nothing visible, so no group is forced.
            let isolate = node.blends && !node.root;
            let group = !params.is_passthrough() || fixed || isolate;
            if group || node.sticky.is_some() || node.css_clip.is_some() || node.clip_path.is_some()
            {
                // Clip-chain changes inside must not pop what opens here.
                self.em.enter_base();
                opened.push(Opened::Base);
            }
            if let Some(sf) = &node.sticky {
                self.em.push_sticky(sf.clone());
                opened.push(Opened::Sticky);
            }
            let clips_inside = fixed || !params.transform.is_identity();
            if !clips_inside {
                self.push_node_clips(n, &mut opened);
            }
            if group {
                let viewport = self.env.viewport;
                let fixed_view =
                    fixed.then(|| Rect::new(0.0, 0.0, viewport.width(), viewport.height()));
                self.em.push_context(
                    StackingContext {
                        bounds: Rect::ZERO,
                        transform: params.transform,
                        opacity: params.opacity,
                        blend_mode: params.blend,
                        filters: params.filters,
                        id: node.id,
                        fixed,
                        isolate,
                    },
                    fixed_view,
                );
                opened.push(Opened::Context);
            }
            if clips_inside {
                self.push_node_clips(n, &mut opened);
            }
        }
        // Step 1: the canvas background image.
        if node.root {
            self.paint_canvas_images(node.frag, node.origin);
        }
        // Step 2: the node's own background and borders.
        if let Some(own) = node.own {
            self.paint_item(own);
        }
        // Step 3: negative z-index stacking contexts.
        for &(_, c) in &node.neg {
            self.emit_node(c);
        }
        // Step 4: in-flow block-level descendants' backgrounds and borders.
        for &it in &node.bg {
            self.paint_item(it);
        }
        // Step 5: floats.
        for &f in &node.floats {
            self.emit_node(f);
        }
        // Steps 6–7: inline content, replaced content, atomic inlines.
        for &it in &node.content {
            self.paint_item(it);
        }
        // Step 8: positioned z-index auto/0 descendants, tree order.
        for &c in &node.zero {
            self.emit_node(c);
        }
        // Step 9: positive z-index stacking contexts.
        for &(_, c) in &node.pos {
            self.emit_node(c);
        }
        // Step 10: outlines.
        for &it in &node.outlines {
            self.paint_item(it);
        }
        if !opened.is_empty() {
            self.em.set_clip(node.clip, tree);
        }
        while let Some(o) = opened.pop() {
            match o {
                Opened::Base => self.em.exit_base(),
                Opened::Sticky => self.em.pop_sticky(),
                Opened::Clip => self.em.pop_clip(),
                Opened::Context => self.em.pop_context(),
            }
        }
    }

    /// Open the `clip` rectangle and `clip-path` of a real node.
    fn push_node_clips(&mut self, n: NodeIdx, opened: &mut Vec<Opened>) {
        let Some(node) = self.tree.nodes.get(n as usize) else {
            return;
        };
        if let Some(rect) = node.css_clip {
            self.em.push_clip(rect, ferrite_gfx::CornerRadii::ZERO);
            opened.push(Opened::Clip);
        }
        if let Some(path) = &node.clip_path {
            self.em.push_clip_path(path.clone());
            opened.push(Opened::Clip);
        }
    }

    fn paint_item(&mut self, item: Item<'_>) {
        // A list that reached its limit takes nothing more (the walk
        // finishes, cheaply, and the structure stays balanced).
        if self.em.is_stopped() {
            return;
        }
        let tree = self.tree;
        match item {
            Item::Box {
                frag,
                origin,
                clip,
                part,
            } => {
                self.em.set_clip(clip, tree);
                self.paint_box(frag, origin, part);
            }
            Item::Replaced { frag, origin, clip } => {
                self.em.set_clip(clip, tree);
                self.paint_replaced(frag, origin);
            }
            Item::Bullet { frag, origin, clip } => {
                self.em.set_clip(clip, tree);
                self.paint_bullet(frag, origin);
            }
            Item::Text {
                frag,
                origin,
                clip,
                deco,
                line_baseline,
            } => {
                self.em.set_clip(clip, tree);
                self.paint_text(frag, origin, deco, line_baseline);
            }
            Item::Outline { frag, origin, clip } => {
                self.em.set_clip(clip, tree);
                self.paint_outline(frag, origin);
            }
            Item::Node(n) => self.emit_node(n),
            Item::Table(t) => self.paint_table(t),
            Item::CollapsedBorders { frag, origin, clip } => {
                self.em.set_clip(clip, tree);
                self.paint_collapsed_borders(frag, origin);
            }
        }
    }

    /// Shadows, background and border of one box (CSS Backgrounds 3: outer
    /// shadows, background color, background images bottom-up, inset
    /// shadows, border).
    fn paint_box(&mut self, b: &BoxFragment, origin: ferrite_gfx::Point, part: Part) {
        let style = &*b.style;
        if !Self::is_visible(style) || !paints_decorations(b) {
            return;
        }
        let g = BoxGeom::new(b, origin);
        if part != Part::Border {
            self.shadows(b, &g, false);
            let propagated =
                b.pseudo.is_none() && b.node.is_some() && b.node == self.env.canvas_node;
            if !propagated {
                self.paint_background(b, &g);
            }
            self.shadows(b, &g, true);
        }
        // CSS Backgrounds 3 §4.1: a displayable border image replaces the
        // border styles.
        if part != Part::Background
            && !self.paint_border_image(b, &g)
            && let Some(border) = border_item(b, &g)
        {
            if b.style.inherited.border_collapse == ferrite_css::values::BorderCollapse::Collapse
                && matches!(
                    b.style.display(),
                    ferrite_css::values::Display::Internal(
                        ferrite_css::values::DisplayInternal::TableCell
                    )
                )
            {
                self.rep.report(
                    "border-collapse: collapse",
                    "cell borders are painted per cell with the widths layout resolved",
                );
            }
            self.em.leaf(border);
        }
    }

    fn paint_outline(&mut self, b: &BoxFragment, origin: ferrite_gfx::Point) {
        if !Self::is_visible(&b.style) {
            return;
        }
        let g = BoxGeom::new(b, origin);
        if let Some((item, auto)) = outline_item(b, &g) {
            if auto {
                self.rep
                    .report("outline-style: auto", "drawn as a solid outline");
            }
            self.em.leaf(item);
        }
    }

    /// CSS 2.1 §E.2 step 2 for tables: backgrounds, then borders
    /// (`crate::table`).
    fn paint_table(&mut self, t: u32) {
        let tree = self.tree;
        let Some(layers) = tree.tables.get(t as usize) else {
            return;
        };
        self.paint_table_layers(layers);
    }

    pub(crate) fn paint_part(&mut self, it: Item<'_>, part: Part) {
        if let Item::Box {
            frag, origin, clip, ..
        } = it
        {
            self.em.set_clip(clip, self.tree);
            self.paint_box(frag, origin, part);
        }
    }
}

/// Cheap pre-check: can this box paint any shadow, background or border?
/// (Most boxes of a large page paint nothing; skip their geometry.)
fn paints_decorations(b: &BoxFragment) -> bool {
    let style = &*b.style;
    let bg = &style.background;
    let border = &b.border;
    !style.border.box_shadow.is_empty()
        || !matches!(bg.color, ferrite_css::values::ColorValue::Rgba(c) if c.a <= 0.0)
        || bg.layers.iter().any(|l| l.image.is_some())
        || border.top > 0.0
        || border.right > 0.0
        || border.bottom > 0.0
        || border.left > 0.0
        || style.border.border_image.source.is_some()
}
