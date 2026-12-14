//! Flex items: margins, flex factors, flex base size and hypothetical main
//! size (CSS Flexbox 1 §9.2 step 3), min/max main sizes and the automatic
//! minimum size (§4.5), and the sizes a column item is measured at.

use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    Align, DisplayInside, LengthPercentageOrAuto, MaxSize, Position, Size, Visibility,
};
use ferrite_gfx::SideOffsets;

use super::algo::Ctx;
use super::intrinsic::item_content_sizes;
use super::layout_item;
use crate::box_tree::{BoxId, BoxKind, LayoutBox};
use crate::flow::{BoxOutput, Layouter, WidthMode, inner_display};
use crate::fragment::{BoxFragment, Fragment};
use crate::style::{
    self, border, clamp_len, clamp_min_max, lp_opt, margins, non_neg, padding, pb_h, pb_v,
    to_content,
};

/// Largest flex factor honoured (larger values behave the same and would
/// overflow the sums in §9.7).
const MAX_FLEX_FACTOR: f32 = 1.0e7;

/// Content sizes this large are the "infinite" max-content widths of
/// tables with percentage columns (clamped to `style::MAX_LENGTH`).
const INFINITE_CONTENT: f32 = style::MAX_LENGTH * 0.5;

fn factor(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, MAX_FLEX_FACTOR)
    } else {
        0.0
    }
}

/// The preferred aspect ratio (width / height) of an item (CSS Sizing 4
/// §2.1): `aspect-ratio` unless it is `auto && <ratio>` on an element with
/// a natural ratio.
pub(super) fn item_ratio(b: &LayoutBox) -> Option<f32> {
    let st = &b.style;
    let from_prop = st
        .box_
        .aspect_ratio
        .and_then(|(w, h)| (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some(w / h));
    let natural = match &b.kind {
        BoxKind::Replaced(r) => r.natural_ratio.filter(|v| v.is_finite() && *v > 0.0),
        _ => None,
    };
    match (from_prop, natural) {
        (Some(p), Some(n)) => Some(if st.box_.aspect_ratio_auto { n } else { p }),
        (Some(p), None) => Some(p),
        (None, n) => n,
    }
}

/// Does the item's aspect ratio apply to its border box (CSS Sizing 4
/// §2.1: an `aspect-ratio` ratio applies to the `box-sizing` box; a
/// natural ratio to the content box)?
pub(super) fn ratio_on_border_box(b: &LayoutBox) -> bool {
    let st = &b.style;
    let natural = matches!(&b.kind, BoxKind::Replaced(r) if r.natural_ratio.is_some());
    st.box_.aspect_ratio.is_some()
        && !(st.box_.aspect_ratio_auto && natural)
        && st.box_.box_sizing == ferrite_css::values::BoxSizing::BorderBox
}

/// One flex item and its layout state. Main/cross sizes are content-box
/// sizes unless named `*_bw` (border box) or `outer` (margin box).
pub(super) struct FlexItem {
    pub id: BoxId,
    pub style: Arc<ComputedStyle>,
    pub replaced: bool,
    pub ratio: Option<f32>,
    /// The ratio relates border-box sizes (else content-box sizes).
    pub ratio_bb: bool,
    /// Physical margins (top, right, bottom, left); `None` is `auto`.
    pub margin: [Option<f32>; 4],
    /// Used margins after auto margins are resolved (§8.1).
    pub used_margin: [f32; 4],
    pub border: SideOffsets,
    pub padding: SideOffsets,
    pub main_pb: f32,
    pub cross_pb: f32,
    pub grow: f32,
    pub shrink: f32,
    pub base: f32,
    pub hypo: f32,
    pub min_main: f32,
    pub max_main: Option<f32>,
    /// Target main size while resolving flexible lengths, then the used
    /// main size (§9.7).
    pub target: f32,
    pub frozen: bool,
    pub violation: f32,
    /// Definite cross size from the cross-size property, clamped.
    pub def_cross: Option<f32>,
    pub min_cross: f32,
    pub max_cross: Option<f32>,
    /// The cross-size property is `auto` (a stretch candidate, §8.3).
    pub cross_auto: bool,
    /// Resolved `align-self` (`auto` replaced by the container's
    /// `align-items`).
    pub align: Align,
    /// `align-self` (or the container's `align-items`) has the `safe`
    /// overflow position.
    pub align_safe: bool,
    /// `visibility: collapse` (§4.4).
    pub collapsed: bool,
    /// Cross size of the line a collapsed item sat in on the first pass.
    pub strut: Option<f32>,
    /// Border-box width a column item is measured at.
    measure_cross: Option<f32>,
    /// Content height of a column item measured at `measure_cross`.
    measured_main: Option<f32>,
    /// Measuring width and laid-out border-box height of a column item
    /// with an indefinite height (its natural height).
    pub natural_bw: Option<(f32, f32)>,
    /// The flex basis was definite (§9.8: the post-flexing main size is
    /// then definite).
    pub basis_definite: bool,
    /// Hypothetical cross size (border box, §9.4 step 7).
    pub hypo_cross: f32,
    /// Used cross size (border box).
    pub cross_bw: f32,
    /// Stretched to its line (§9.4 step 11).
    pub stretched: bool,
    /// Latest layout of the item.
    pub out: Option<BoxOutput>,
    /// First / last baselines relative to the border-box top (row
    /// containers), from `out`.
    pub baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    /// Border-box origin relative to the container's border box.
    pub x: f32,
    pub y: f32,
}

impl FlexItem {
    pub(super) fn new(l: &mut Layouter<'_>, id: BoxId, ctx: &Ctx) -> Self {
        let b = l.b(id);
        let st = b.style.clone();
        let replaced = matches!(b.kind, BoxKind::Replaced(_));
        let ratio = item_ratio(b);
        // §4.2: percentage margins and paddings resolve against the
        // container's inline size.
        let m = margins(&st, ctx.inner_w);
        let bd = border(&st);
        let pd = padding(&st, ctx.inner_w);
        let pbh = pb_h(&pd, &bd);
        let pbv = pb_v(&pd, &bd);
        let (main_pb, cross_pb) = if ctx.row { (pbh, pbv) } else { (pbv, pbh) };
        let fg = &st.flex_grid;
        let (align, align_safe) = match fg.align_self {
            Align::Auto => (ctx.align_items, ctx.align_items_safe),
            a => (a, fg.align_self_safe),
        };
        let collapsed = st.inherited.visibility == Visibility::Collapse;
        let mut it = FlexItem {
            id,
            replaced,
            ratio,
            ratio_bb: ratio_on_border_box(b),
            margin: m,
            used_margin: [
                m[0].unwrap_or(0.0),
                m[1].unwrap_or(0.0),
                m[2].unwrap_or(0.0),
                m[3].unwrap_or(0.0),
            ],
            border: bd,
            padding: pd,
            main_pb,
            cross_pb,
            grow: factor(fg.flex_grow),
            shrink: factor(fg.flex_shrink),
            base: 0.0,
            hypo: 0.0,
            min_main: 0.0,
            max_main: None,
            target: 0.0,
            frozen: false,
            violation: 0.0,
            def_cross: None,
            min_cross: 0.0,
            max_cross: None,
            cross_auto: false,
            align,
            align_safe,
            collapsed,
            strut: None,
            measure_cross: None,
            measured_main: None,
            natural_bw: None,
            basis_definite: false,
            hypo_cross: 0.0,
            cross_bw: 0.0,
            stretched: false,
            out: None,
            baseline: None,
            last_baseline: None,
            x: 0.0,
            y: 0.0,
            style: st,
        };
        it.setup_cross(l, ctx);
        it.setup_main(l, ctx);
        it
    }

    // ------------------------------------------------------------------
    // Axis helpers
    // ------------------------------------------------------------------

    /// Sum of the main-axis margins (auto as 0).
    pub(super) fn main_margins(&self, ctx: &Ctx) -> f32 {
        if ctx.row {
            self.margin[1].unwrap_or(0.0) + self.margin[3].unwrap_or(0.0)
        } else {
            self.margin[0].unwrap_or(0.0) + self.margin[2].unwrap_or(0.0)
        }
    }

    /// Sum of the cross-axis margins (auto as 0).
    pub(super) fn cross_margins(&self, ctx: &Ctx) -> f32 {
        if ctx.row {
            self.margin[0].unwrap_or(0.0) + self.margin[2].unwrap_or(0.0)
        } else {
            self.margin[1].unwrap_or(0.0) + self.margin[3].unwrap_or(0.0)
        }
    }

    /// Either cross-axis margin is `auto`.
    pub(super) fn cross_auto_margin(&self, ctx: &Ctx) -> bool {
        if ctx.row {
            self.margin[0].is_none() || self.margin[2].is_none()
        } else {
            self.margin[1].is_none() || self.margin[3].is_none()
        }
    }

    /// Outer hypothetical main size.
    pub(super) fn outer_hypo(&self, ctx: &Ctx) -> f32 {
        if self.collapsed && self.strut.is_some() {
            return 0.0;
        }
        self.hypo + self.main_pb + self.main_margins(ctx)
    }

    /// Outer used main size.
    pub(super) fn outer_target(&self, ctx: &Ctx) -> f32 {
        if self.collapsed && self.strut.is_some() {
            return 0.0;
        }
        self.target + self.main_pb + self.main_margins(ctx)
    }

    /// Would `align-self` stretch this item (§8.3: `stretch`, or `normal`,
    /// with an `auto` cross size and no `auto` cross margin)?
    pub(super) fn stretch_candidate(&self, ctx: &Ctx) -> bool {
        matches!(self.align, Align::Stretch | Align::Normal | Align::Auto)
            && self.cross_auto
            && !self.cross_auto_margin(ctx)
    }

    /// Clamp a content-box cross size by the min/max cross sizes.
    pub(super) fn clamp_cross(&self, v: f32) -> f32 {
        clamp_min_max(v, self.min_cross, self.max_cross)
    }

    /// Transfer a content-box cross size to the main axis through the
    /// aspect ratio.
    fn cross_to_main(&self, ctx: &Ctx, cross: f32) -> Option<f32> {
        let r = self.ratio?;
        let (c, pb) = if self.ratio_bb {
            (cross + self.cross_pb, self.main_pb)
        } else {
            (cross, 0.0)
        };
        Some(non_neg(if ctx.row { c * r } else { c / r } - pb))
    }

    /// Transfer a content-box main size to the cross axis.
    pub(super) fn main_to_cross(&self, ctx: &Ctx, main: f32) -> Option<f32> {
        let r = self.ratio?;
        let (m, pb) = if self.ratio_bb {
            (main + self.main_pb, self.cross_pb)
        } else {
            (main, 0.0)
        };
        Some(non_neg(if ctx.row { m / r } else { m * r } - pb))
    }

    // ------------------------------------------------------------------
    // Size properties
    // ------------------------------------------------------------------

    /// A `width`-like value as a definite content-box width.
    fn width_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &Size) -> Option<f32> {
        let st = self.style.clone();
        let st = &*st;
        let pbh = pb_h(&self.padding, &self.border);
        let margins_h = self.margin[1].unwrap_or(0.0) + self.margin[3].unwrap_or(0.0);
        match s {
            Size::Auto => None,
            Size::Length(lv) => lp_opt(lv, Some(ctx.inner_w)).map(|v| to_content(st, v, pbh)),
            Size::MinContent => Some(self.content_widths(l).0),
            Size::MaxContent => Some(self.content_widths(l).1),
            Size::FitContent(limit) => {
                let (min, max) = self.content_widths(l);
                // CSS Sizing 3 §3.2: the argument replaces the available
                // space (of the margin box).
                let avail = match limit {
                    Some(lv) => lp_opt(lv, Some(ctx.inner_w)),
                    None => None,
                }
                .unwrap_or(ctx.inner_w)
                    - margins_h
                    - pbh;
                Some(non_neg(max.min(avail.max(min))))
            }
            Size::Stretch => Some(non_neg(ctx.inner_w - margins_h - pbh)),
        }
    }

    /// A `height`-like value as a definite content-box height. Intrinsic
    /// keywords measure the content (column items only).
    fn height_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &Size) -> Option<f32> {
        let st = self.style.clone();
        let st = &*st;
        let pbv = pb_v(&self.padding, &self.border);
        let margins_v = self.margin[0].unwrap_or(0.0) + self.margin[2].unwrap_or(0.0);
        match s {
            Size::Auto => None,
            Size::Length(lv) => lp_opt(lv, ctx.def_h).map(|v| to_content(st, v, pbv)),
            Size::MinContent | Size::MaxContent | Size::FitContent(_) if !ctx.row => {
                Some(self.measured_main(l, ctx))
            }
            Size::Stretch => ctx.def_h.map(|h| non_neg(h - margins_v - pbv)),
            _ => None,
        }
    }

    fn max_width_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &MaxSize) -> Option<f32> {
        let size = match s {
            MaxSize::None | MaxSize::FitContent(_) => return None,
            MaxSize::Length(lv) => Size::Length(lv.clone()),
            MaxSize::MinContent => Size::MinContent,
            MaxSize::MaxContent => Size::MaxContent,
            MaxSize::Stretch => Size::Stretch,
        };
        self.width_value(l, ctx, &size)
    }

    fn max_height_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &MaxSize) -> Option<f32> {
        let size = match s {
            MaxSize::None | MaxSize::FitContent(_) => return None,
            MaxSize::Length(lv) => Size::Length(lv.clone()),
            MaxSize::MinContent => Size::MinContent,
            MaxSize::MaxContent => Size::MaxContent,
            MaxSize::Stretch => Size::Stretch,
        };
        self.height_value(l, ctx, &size)
    }

    fn main_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &Size) -> Option<f32> {
        if ctx.row {
            self.width_value(l, ctx, s)
        } else {
            self.height_value(l, ctx, s)
        }
    }

    fn cross_value(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, s: &Size) -> Option<f32> {
        if ctx.row {
            self.height_value(l, ctx, s)
        } else {
            self.width_value(l, ctx, s)
        }
    }

    /// Content-box min-/max-content widths of the item's contents.
    fn content_widths(&mut self, l: &mut Layouter<'_>) -> (f32, f32) {
        if self.replaced {
            let i = l.intrinsic(self.id);
            let pbh = pb_h(&self.padding, &self.border);
            return (non_neg(i.min - pbh), non_neg(i.max - pbh));
        }
        let c = item_content_sizes(l, self.id);
        (c.min, c.max)
    }

    // ------------------------------------------------------------------
    // Setup
    // ------------------------------------------------------------------

    fn setup_cross(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) {
        let st = self.style.clone();
        let (prop, min_prop, max_prop) = if ctx.row {
            (&st.box_.height, &st.box_.min_height, &st.box_.max_height)
        } else {
            (&st.box_.width, &st.box_.min_width, &st.box_.max_width)
        };
        self.cross_auto = matches!(prop, Size::Auto);
        self.min_cross = match min_prop {
            Size::Auto => 0.0,
            s => self.cross_value(l, ctx, s).unwrap_or(0.0),
        };
        self.max_cross = if ctx.row {
            self.max_height_value(l, ctx, max_prop)
        } else {
            self.max_width_value(l, ctx, max_prop)
        };
        self.def_cross = self.cross_value(l, ctx, prop).map(|v| self.clamp_cross(v));
    }

    fn setup_main(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) {
        let st = self.style.clone();
        let (prop, min_prop, max_prop) = if ctx.row {
            (&st.box_.width, &st.box_.min_width, &st.box_.max_width)
        } else {
            (&st.box_.height, &st.box_.min_height, &st.box_.max_height)
        };
        self.max_main = if ctx.row {
            self.max_width_value(l, ctx, max_prop)
        } else {
            self.max_height_value(l, ctx, max_prop)
        };
        // §9.2 step 3: the flex base size.
        let basis = match &st.flex_grid.flex_basis {
            // `auto`: the main size property; `content` if that is `auto`.
            Size::Auto => self.main_value(l, ctx, prop),
            // `content` (stored as `max-content`).
            Size::MaxContent => None,
            // Percentages of an indefinite container size behave as
            // `content` (§7.2.3).
            s => self.main_value(l, ctx, s),
        };
        // A table's `height`, and so a definite flex basis, sizes its grid
        // box (CSS 2.1 §17.4); the flex item is the wrapper box, captions
        // included (WPT table-as-item-inflexible-in-column-2,
        // table-as-item-stretch-cross-size-3). Layout takes the captions
        // back off the final main size (crate::table).
        let basis = match basis {
            Some(v) if !ctx.row && matches!(l.b(self.id).kind, BoxKind::Table) => {
                let bw = self.measure_cross_bw(l, ctx);
                Some(v + crate::table::captions_outer_height(l, self.id, bw))
            }
            b => b,
        };
        self.basis_definite = basis.is_some();
        let base = match basis {
            // Case A: a definite flex basis.
            Some(v) => v,
            None => match self
                .ratio_cross(ctx)
                .and_then(|c| self.cross_to_main(ctx, c))
            {
                // Case B: an aspect ratio and a definite cross size.
                Some(v) => v,
                // Cases C–E: size the item as max-content.
                None => self.max_content_main(l, ctx),
            },
        };
        self.base = non_neg(base);
        self.min_main = match min_prop {
            Size::Auto => self.auto_min_main(l, ctx, prop),
            s => self.main_value(l, ctx, s).unwrap_or(0.0),
        };
        if ctx.row
            && matches!(l.b(self.id).kind, BoxKind::Table)
            && matches!(st.box_.width, Size::Auto)
        {
            // A table is never narrower than its min-content width (CSS
            // Tables 3 §3.9.3), whatever its min-width says. (Its specified
            // width, which table layout also treats as a minimum, does not
            // count here: WPT table-as-item-specified-width.)
            let i = l.intrinsic(self.id);
            self.min_main = self.min_main.max(non_neg(i.min - self.main_pb));
        }
        self.hypo = clamp_min_max(self.base, self.min_main, self.max_main);
        self.target = self.hypo;
    }

    /// A definite cross size usable to transfer a size through the aspect
    /// ratio (§9.2 step 3 case B, §9.8): the cross-size property, or the
    /// stretched size in a single-line container with a definite cross
    /// size.
    fn ratio_cross(&self, ctx: &Ctx) -> Option<f32> {
        self.ratio?;
        if let Some(c) = self.def_cross {
            return Some(c);
        }
        if self.stretch_candidate(ctx) && !ctx.wrap {
            let inner = ctx.def_cross()?;
            return Some(
                self.clamp_cross(non_neg(inner - self.cross_margins(ctx) - self.cross_pb)),
            );
        }
        None
    }

    /// The max-content main size (content box).
    fn max_content_main(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) -> f32 {
        if self.replaced {
            self.replaced_content_main(l, ctx)
        } else if ctx.row {
            let (min, max) = self.content_widths(l);
            if max >= INFINITE_CONTENT {
                // A table with percentage columns has an "infinite"
                // max-content width (CSS Tables 3 §3.9.2; capped at the
                // largest length); like browsers, size it into the
                // available space instead.
                let avail = ctx.inner_w - self.main_margins(ctx) - self.main_pb;
                return non_neg(min.max(avail));
            }
            max
        } else {
            self.measured_main(l, ctx)
        }
    }

    /// The min-content main size (content box).
    fn min_content_main(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) -> f32 {
        if self.replaced {
            self.replaced_content_main(l, ctx)
        } else if ctx.row {
            self.content_widths(l).0
        } else {
            self.measured_main(l, ctx)
        }
    }

    /// The natural size of a replaced item in the main axis (CSS Sizing 3
    /// §5.1; without natural dimensions the default object size 300×150,
    /// CSS Images 3 §4.3, contained in the aspect ratio), clamped by its
    /// min/max cross sizes transferred through the aspect ratio. Its own
    /// min/max main sizes apply later, to the hypothetical main size.
    fn replaced_content_main(&self, l: &Layouter<'_>, ctx: &Ctx) -> f32 {
        let (nw, nh) = match &l.b(self.id).kind {
            BoxKind::Replaced(r) => (
                r.natural_width.filter(|v| v.is_finite()),
                r.natural_height.filter(|v| v.is_finite()),
            ),
            _ => (None, None),
        };
        let (w, h) = match (nw, nh, self.ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            (Some(w), None, None) => (w, 150.0),
            (None, Some(h), None) => (300.0, h),
            (None, None, Some(r)) => {
                if r >= 2.0 {
                    (300.0, 300.0 / r)
                } else {
                    (150.0 * r, 150.0)
                }
            }
            (None, None, None) => (300.0, 150.0),
        };
        let mut main = if ctx.row { w } else { h };
        // With a definite cross size (specified, or stretched in a
        // single-line container with a definite cross size, §9.8), the
        // intrinsic sizes come through the aspect ratio (CSS Sizing 4 §5.1).
        if let Some(t) = self
            .ratio_cross(ctx)
            .and_then(|c| self.cross_to_main(ctx, c))
        {
            main = t;
        }
        if self.ratio.is_some() {
            if let Some(mx) = self.max_cross.and_then(|c| self.cross_to_main(ctx, c)) {
                main = main.min(mx);
            }
            if let Some(mn) = self.cross_to_main(ctx, self.min_cross) {
                main = main.max(mn);
            }
        }
        non_neg(main)
    }

    /// The automatic minimum size (§4.5): the content-based minimum size
    /// for items that are not scroll containers, 0 otherwise.
    fn auto_min_main(&mut self, l: &mut Layouter<'_>, ctx: &Ctx, prop: &Size) -> f32 {
        let (ox, oy) = l.used_overflow(l.b(self.id));
        if style::is_scroll_container(ox, oy) {
            return 0.0;
        }
        // Specified size suggestion: a definite preferred main size.
        let specified = match prop {
            Size::Length(_) => self.main_value(l, ctx, prop),
            _ => None,
        };
        // Transferred size suggestion: a definite cross size through the
        // aspect ratio, clamped by the min/max cross sizes.
        let transferred = self
            .def_cross
            .filter(|_| self.ratio.is_some())
            .and_then(|c| self.cross_to_main(ctx, c));
        // Content size suggestion: the min-content main size, clamped by
        // the min/max cross sizes transferred through the aspect ratio.
        let mut content = self.min_content_main(l, ctx);
        if self.ratio.is_some() {
            if let Some(mx) = self.max_cross.and_then(|c| self.cross_to_main(ctx, c)) {
                content = content.min(mx);
            }
            if let Some(mn) = self.cross_to_main(ctx, self.min_cross) {
                content = content.max(mn);
            }
        }
        let mut s = content;
        if let Some(t) = transferred {
            s = if self.replaced { s.min(t) } else { s.max(t) };
        }
        if let Some(sp) = specified {
            s = s.min(sp);
        }
        if let Some(mx) = self.max_main {
            s = s.min(mx);
        }
        non_neg(s)
    }

    // ------------------------------------------------------------------
    // Column measurement
    // ------------------------------------------------------------------

    /// The border-box width a column item is measured (and, unless
    /// stretched later, laid out) at: its definite width, its stretched
    /// width in a single-line container, or fit-content.
    pub(super) fn measure_cross_bw(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) -> f32 {
        if let Some(v) = self.measure_cross {
            return v;
        }
        let pb = self.cross_pb;
        let v = if let Some(c) = self.def_cross {
            c + pb
        } else if self.stretch_candidate(ctx) && !ctx.wrap {
            self.clamp_cross(non_neg(ctx.inner_w - self.cross_margins(ctx) - pb)) + pb
        } else if self.replaced {
            let w = match &l.b(self.id).kind {
                BoxKind::Replaced(r) => crate::replaced::used_size(l, self.id, r, ctx.cb()).0,
                _ => 0.0,
            };
            self.clamp_cross(w) + pb
        } else {
            let specified_main = match &self.style.box_.height {
                Size::Length(lv) => lp_opt(lv, ctx.def_h)
                    .map(|v| to_content(&self.style, v, pb_v(&self.padding, &self.border))),
                _ => None,
            };
            match (self.ratio, specified_main) {
                (Some(r), Some(h)) => self.clamp_cross(non_neg(h * r)) + pb,
                _ => {
                    let g = l.geometry(self.id, ctx.cb(), WidthMode::Shrink(ctx.inner_w));
                    g.content_width + pb
                }
            }
        };
        let v = non_neg(v);
        self.measure_cross = Some(v);
        v
    }

    /// The content height of a column item at its measuring width
    /// (its max-content block size, ignoring its own height properties).
    pub(super) fn measured_main(&mut self, l: &mut Layouter<'_>, ctx: &Ctx) -> f32 {
        if let Some(v) = self.measured_main {
            return v;
        }
        let bw = self.measure_cross_bw(l, ctx);
        let w = non_neg(bw - self.cross_pb);
        let v = if self.replaced {
            match self.ratio {
                Some(r) => non_neg(w / r),
                None => match &l.b(self.id).kind {
                    BoxKind::Replaced(r) => crate::replaced::used_size(l, self.id, r, ctx.cb()).1,
                    _ => 0.0,
                },
            }
        } else {
            // The content height is measured with an indefinite height, so
            // percentage heights (the item's and its contents') behave as
            // `auto` (CSS Sizing 3 §5.2.1, cyclic percentages).
            let cb = crate::flow::Cb {
                width: ctx.inner_w,
                height: None,
            };
            let out = layout_item(l, self.id, cb, WidthMode::Exact(bw), None);
            if ctx.def_h.is_none() {
                self.natural_bw = Some((bw, out.frag.border_box.height()));
            }
            let b = l.b(self.id);
            let flex_container = matches!(b.kind, BoxKind::Block { .. })
                && inner_display(&b.style) == Some(DisplayInside::Flex);
            let content = match content_block_size(&out.frag, &self.style) {
                // A flex container's content height comes from its own
                // algorithm with an indefinite height (its items flex to
                // fill a definite one).
                Some(c) if flex_container => {
                    super::algo::content_height(l, self.id, cb, bw).unwrap_or(c)
                }
                Some(c) => c,
                None => out.frag.border_box.height() - self.main_pb,
            };
            match self.ratio {
                Some(r) if matches!(self.style.box_.height, Size::Auto) => {
                    non_neg(content.max(w / r))
                }
                _ => non_neg(content),
            }
        };
        let v = clamp_len(v);
        self.measured_main = Some(v);
        v
    }
}

/// The content height of a laid-out block container whose height
/// properties are not all `auto`/`none` (its layout height then is not its
/// content height): the bottom of its in-flow and floating children, from
/// the top of its content box. `None` when the fragment's height already is
/// the content height.
fn content_block_size(f: &BoxFragment, st: &ComputedStyle) -> Option<f32> {
    let auto = matches!(st.box_.height, Size::Auto)
        && matches!(st.box_.min_height, Size::Auto)
        && matches!(st.box_.max_height, MaxSize::None);
    if auto || matches!(f.kind, crate::fragment::BoxFragmentKind::Replaced(_)) {
        return None;
    }
    let top = f.border.top + f.padding.top;
    let mut bottom = top;
    for c in &f.children {
        match c {
            Fragment::Box(b) => {
                if b.style.box_.position.is_absolutely_positioned()
                    || b.style.box_.position == Position::Fixed
                {
                    continue;
                }
                // An `auto` margin is free space, not content: it counts
                // as 0 (the fragment holds its used value).
                let margin = match b.style.spacing.margin[2] {
                    LengthPercentageOrAuto::Auto => 0.0,
                    LengthPercentageOrAuto::Length(_) => b.margin.bottom,
                };
                bottom = bottom.max(b.border_box.max_y() + margin);
            }
            Fragment::Line(ln) => bottom = bottom.max(ln.rect.max_y()),
            Fragment::Text(t) => bottom = bottom.max(t.rect.max_y()),
        }
    }
    Some(non_neg(bottom - top))
}
