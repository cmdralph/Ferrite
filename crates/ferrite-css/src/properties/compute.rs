//! Cascade value processing (CSS Cascade 5 §4): from an element's
//! applicable declarations to its computed style.
//!
//! 1. Find each property's cascaded value: the last declaration in the
//!    ascending list, with `revert` / `revert-layer` rolling back to an
//!    earlier origin or layer (§7.3.4, §7.3.5).
//! 2. Compute custom properties first (CSS Variables 1 §2), then the
//!    properties others depend on (`writing-mode`/`direction` for logical
//!    properties, `color-scheme`, fonts, `line-height`, `color`), then the
//!    rest.
//! 3. Logical properties share a slot with the physical property they map
//!    to; the later declaration wins (CSS Logical 1 §4).
//! 4. Fixups: border widths, background layers, individual transforms,
//!    blockification (CSS Display 3 §2.7).
//!
//! The style starts as [`ComputedStyle::inherit_from`] the parent (or the
//! initial style), and only groups that actually change are copied with
//! `Arc::make_mut`, so unchanged groups stay pointer-equal to the parent's
//! or the initial ones.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use smallvec::SmallVec;

use ferrite_gfx::{FamilyName, FontStretch, FontWeight, GenericFamily, TextMeasurer};

use super::border_image::{compute_outset, compute_slice, compute_width};
use super::content::{compute_counters, compute_reversed};
use super::custom::{
    CustomDecl, PtrMap, SUBSTITUTION_BUDGET, compute_custom_properties, substitute_in_value,
};
use super::effects::{compute_filters, compute_transform};
use super::font::{
    MEDIUM, MEDIUM_MONOSPACE, RELATIVE_SIZE_RATIO, SpecFontSize, SpecFontWeight, SpecLineHeight,
    bolder, keyword_size, lighter,
};
use super::longhands::{
    L, LG, SizeValue, SpecBgSize, SpecVerticalAlign, Specified, TabSizeValue, to_physical,
};
use super::numeric::{LengthUnit, SpecLength, UnitResolver, clamp_length};
use super::shorthands::Expanded;
use super::{
    ApplicableDeclaration, CompCx, ComputeContext, CssWideKeyword, DeclaredValue, ParserContext,
    PropertyDeclaration, UnparsedValue, lookup,
};
use crate::computed::{ComputedStyle, FontGroup};
use crate::values::*;

// ---------------------------------------------------------------------------
// Relative units
// ---------------------------------------------------------------------------

/// Font metrics used by font-relative units: ex, ch, cap, ic (px per unit)
/// and the `normal` line height.
#[derive(Clone, Copy, Debug)]
struct UnitMetrics {
    ex: f32,
    ch: f32,
    cap: f32,
    ic: f32,
    normal_line_height: f32,
}

thread_local! {
    /// Metrics per (text measurer, font, size): computing them asks the
    /// font backend to resolve a face and shape a glyph.
    static METRICS: std::cell::RefCell<HashMap<(usize, u64, u32), UnitMetrics>> =
        std::cell::RefCell::new(HashMap::new());
}

const METRICS_CACHE_MAX: usize = 1024;

fn descriptor_hash(font: &FontGroup) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    font.family.hash(&mut h);
    font.weight.hash(&mut h);
    font.style.hash(&mut h);
    font.stretch.hash(&mut h);
    h.finish()
}

fn unit_metrics(fonts: &dyn TextMeasurer, font: &FontGroup, size: f32) -> UnitMetrics {
    let key = (
        (fonts as *const dyn TextMeasurer).cast::<()>() as usize,
        descriptor_hash(font),
        size.to_bits(),
    );
    if let Some(m) = METRICS.with(|c| c.borrow().get(&key).copied()) {
        return m;
    }
    let id = fonts.resolve_font(&font.descriptor());
    let fm = fonts.metrics(id, size);
    let pos = |v: f32, fallback: f32| {
        if v.is_finite() && v > 0.0 {
            v
        } else {
            fallback
        }
    };
    let ic = fonts.shape("\u{6C34}", id, size).width;
    let m = UnitMetrics {
        ex: pos(fm.x_height, 0.5 * size),
        ch: pos(fm.zero_advance, 0.5 * size),
        cap: pos(fm.cap_height, pos(fm.ascent, 0.7 * size)),
        ic: pos(ic, size),
        normal_line_height: pos(fm.ascent + fm.descent + fm.line_gap, 1.2 * size),
    };
    METRICS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= METRICS_CACHE_MAX {
            c.clear();
        }
        c.insert(key, m);
    });
    m
}

/// Resolves relative length units for one property computation.
struct Units<'a> {
    em: f32,
    rem: f32,
    viewport: ferrite_gfx::Size,
    vertical: bool,
    /// `lh`, when already known.
    line_height: &'a LineHeight,
    font: &'a FontGroup,
    font_size: f32,
    root_size: f32,
    fonts: &'a dyn TextMeasurer,
    metrics: Cell<Option<UnitMetrics>>,
    root_metrics: Cell<Option<UnitMetrics>>,
    /// Set when a viewport-percentage unit is resolved.
    viewport_used: &'a Cell<bool>,
}

impl Units<'_> {
    fn metrics(&self) -> UnitMetrics {
        if let Some(m) = self.metrics.get() {
            return m;
        }
        let m = unit_metrics(self.fonts, self.font, self.font_size);
        self.metrics.set(Some(m));
        m
    }

    fn root_metrics(&self) -> UnitMetrics {
        if let Some(m) = self.root_metrics.get() {
            return m;
        }
        let m = unit_metrics(self.fonts, &FontGroup::default(), self.root_size);
        self.root_metrics.set(Some(m));
        m
    }
}

impl UnitResolver for Units<'_> {
    fn px_per(&self, unit: LengthUnit) -> f32 {
        let (w, h) = (self.viewport.width / 100.0, self.viewport.height / 100.0);
        if matches!(
            unit,
            LengthUnit::Vw
                | LengthUnit::Vh
                | LengthUnit::Vi
                | LengthUnit::Vb
                | LengthUnit::Vmin
                | LengthUnit::Vmax
        ) {
            self.viewport_used.set(true);
        }
        match unit {
            LengthUnit::Px => 1.0,
            LengthUnit::Em => self.em,
            LengthUnit::Rem => self.rem,
            LengthUnit::Ex => self.metrics().ex,
            LengthUnit::Ch => self.metrics().ch,
            LengthUnit::Cap => self.metrics().cap,
            LengthUnit::Ic => self.metrics().ic,
            LengthUnit::Rex => self.root_metrics().ex,
            LengthUnit::Rch => self.root_metrics().ch,
            LengthUnit::Rcap => self.root_metrics().cap,
            LengthUnit::Ric => self.root_metrics().ic,
            LengthUnit::Lh => self
                .line_height
                .resolve(self.font_size, self.metrics().normal_line_height),
            // The root's line height is not available here; use `normal`
            // for the root font size.
            LengthUnit::Rlh => self.root_metrics().normal_line_height,
            LengthUnit::Vw => w,
            LengthUnit::Vh => h,
            LengthUnit::Vi => {
                if self.vertical {
                    h
                } else {
                    w
                }
            }
            LengthUnit::Vb => {
                if self.vertical {
                    w
                } else {
                    h
                }
            }
            LengthUnit::Vmin => w.min(h),
            LengthUnit::Vmax => w.max(h),
        }
    }
}

// ---------------------------------------------------------------------------
// The computer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct BgLists {
    images: SmallVec<[Option<ImageValue>; 2]>,
    x: SmallVec<[LengthPercentage; 2]>,
    y: SmallVec<[LengthPercentage; 2]>,
    size: SmallVec<[BackgroundSize; 2]>,
    repeat: SmallVec<[(BackgroundRepeatKeyword, BackgroundRepeatKeyword); 2]>,
    attach: SmallVec<[BackgroundAttachment; 2]>,
    origin: SmallVec<[BoxArea; 2]>,
    clip: SmallVec<[BoxArea; 2]>,
}

impl BgLists {
    fn from_layers(layers: &[BackgroundLayer]) -> Self {
        BgLists {
            images: layers.iter().map(|l| l.image.clone()).collect(),
            x: layers.iter().map(|l| l.position.x.clone()).collect(),
            y: layers.iter().map(|l| l.position.y.clone()).collect(),
            size: layers.iter().map(|l| l.size.clone()).collect(),
            repeat: layers.iter().map(|l| (l.repeat_x, l.repeat_y)).collect(),
            attach: layers.iter().map(|l| l.attachment).collect(),
            origin: layers.iter().map(|l| l.origin).collect(),
            clip: layers.iter().map(|l| l.clip).collect(),
        }
    }

    /// The layer at `k`: one layer per image; other lists repeat as needed
    /// (Backgrounds 3 §2.1).
    fn layer(&self, k: usize) -> BackgroundLayer {
        self.layers_from(k, k + 1).pop().unwrap_or_default()
    }

    fn layer_count(&self) -> usize {
        self.images.len().max(1)
    }

    fn layers_from(&self, from: usize, to: usize) -> Vec<BackgroundLayer> {
        fn pick<T>(v: &[T], k: usize) -> Option<usize> {
            if v.is_empty() {
                None
            } else {
                Some(k % v.len())
            }
        }
        let d = BackgroundLayer::default();
        (from..to)
            .map(|k| BackgroundLayer {
                image: self.images.get(k).cloned().flatten(),
                position: PositionValue {
                    x: pick(&self.x, k)
                        .and_then(|i| self.x.get(i).cloned())
                        .unwrap_or(d.position.x.clone()),
                    y: pick(&self.y, k)
                        .and_then(|i| self.y.get(i).cloned())
                        .unwrap_or(d.position.y.clone()),
                },
                size: pick(&self.size, k)
                    .and_then(|i| self.size.get(i).cloned())
                    .unwrap_or_default(),
                repeat_x: pick(&self.repeat, k)
                    .and_then(|i| self.repeat.get(i))
                    .map_or(d.repeat_x, |r| r.0),
                repeat_y: pick(&self.repeat, k)
                    .and_then(|i| self.repeat.get(i))
                    .map_or(d.repeat_y, |r| r.1),
                attachment: pick(&self.attach, k)
                    .and_then(|i| self.attach.get(i).copied())
                    .unwrap_or(d.attachment),
                origin: pick(&self.origin, k)
                    .and_then(|i| self.origin.get(i).copied())
                    .unwrap_or(d.origin),
                clip: pick(&self.clip, k)
                    .and_then(|i| self.clip.get(i).copied())
                    .unwrap_or(d.clip),
            })
            .collect()
    }
}

/// Initial `medium` border/outline width (Backgrounds 3 §3.2).
const MEDIUM_WIDTH: f32 = 3.0;

/// A `var()`-containing value after substitution and parsing: `None` when
/// invalid at computed-value time, `Err` when it became a CSS-wide keyword.
type ShorthandResult = Option<Result<Expanded, CssWideKeyword>>;

/// A substituted and parsed `var()` value. It depends only on the unparsed
/// value, the element's custom properties and quirks mode, so elements
/// that share a custom property map (inheritance shares the `Arc`) share
/// the result. Entries hold both `Arc`s, so their addresses stay unique
/// while cached.
struct VarCacheEntry {
    /// Weak references keep the allocations (so the addresses in the key
    /// stay unique) without keeping custom property maps alive.
    unparsed: std::sync::Weak<UnparsedValue>,
    custom: std::sync::Weak<crate::computed::CustomProperties>,
    result: ShorthandResult,
}

thread_local! {
    static VAR_CACHE: std::cell::RefCell<PtrMap<(usize, usize, bool), VarCacheEntry>> =
        std::cell::RefCell::new(PtrMap::default());
}

const VAR_CACHE_MAX: usize = 2048;

struct Computer<'a> {
    style: ComputedStyle,
    parent: &'a ComputedStyle,
    has_parent: bool,
    ctx: &'a ComputeContext<'a>,
    font_size_declared: bool,
    border_width: [f32; 4],
    outline_width: f32,
    bg: Option<BgLists>,
    budget: Cell<usize>,
    /// A viewport-percentage length was resolved (the style depends on
    /// the viewport size).
    viewport_used: Cell<bool>,
}

macro_rules! set {
    ($s:expr, $g:ident, [$($f:tt)+], $v:expr) => {{
        let v = $v;
        if $s.$g.$($f)+ != v {
            Arc::make_mut(&mut $s.$g).$($f)+ = v;
        }
    }};
}

macro_rules! cp {
    ($dst:expr, $src:expr, $g:ident, [$($f:tt)+]) => {{
        if $dst.$g.$($f)+ != $src.$g.$($f)+ {
            Arc::make_mut(&mut $dst.$g).$($f)+ = $src.$g.$($f)+.clone();
        }
    }};
}

fn is_monospace(family: &[FamilyName]) -> bool {
    matches!(family, [FamilyName::Generic(GenericFamily::Monospace)])
}

fn medium_for(family: &[FamilyName]) -> f32 {
    if is_monospace(family) {
        MEDIUM_MONOSPACE
    } else {
        MEDIUM
    }
}

/// Snap a border width (CSS Values 4 §6.1.1 "snap as a border width"):
/// widths between 0 and 1 device pixel become 1 device pixel, larger ones
/// are floored to whole device pixels.
fn snap_border_width(w: f32, dpr: f32) -> f32 {
    let dpr = if dpr.is_finite() && dpr > 0.0 {
        dpr
    } else {
        1.0
    };
    let d = w * dpr;
    if d <= 0.0 || !d.is_finite() {
        0.0
    } else if d < 1.0 {
        1.0 / dpr
    } else {
        d.floor() / dpr
    }
}

impl<'a> Computer<'a> {
    fn dark(&self) -> bool {
        self.style
            .inherited
            .color_scheme
            .used_dark(self.ctx.prefers_dark)
    }

    fn rem(&self, for_font_size: bool) -> f32 {
        if self.ctx.is_root {
            if for_font_size {
                MEDIUM
            } else {
                self.style.font.size
            }
        } else {
            self.ctx.root_font_size
        }
    }

    /// Unit resolver for the element's own properties.
    fn with_units<R>(&self, f: impl FnOnce(&Units<'_>) -> R) -> R {
        let u = Units {
            em: self.style.font.size,
            rem: self.rem(false),
            viewport: self.ctx.viewport,
            vertical: self.style.inherited.writing_mode != WritingMode::HorizontalTb,
            line_height: &self.style.font.line_height,
            font: &self.style.font,
            font_size: self.style.font.size,
            root_size: self.rem(false),
            fonts: self.ctx.fonts,
            metrics: Cell::new(None),
            root_metrics: Cell::new(None),
            viewport_used: &self.viewport_used,
        };
        f(&u)
    }

    /// Unit resolver for the element's font with a given `lh` basis.
    fn with_units_lh<R>(&self, lh: &LineHeight, f: impl FnOnce(&Units<'_>) -> R) -> R {
        let u = Units {
            em: self.style.font.size,
            rem: self.rem(false),
            viewport: self.ctx.viewport,
            vertical: self.style.inherited.writing_mode != WritingMode::HorizontalTb,
            line_height: lh,
            font: &self.style.font,
            font_size: self.style.font.size,
            root_size: self.rem(false),
            fonts: self.ctx.fonts,
            metrics: Cell::new(None),
            root_metrics: Cell::new(None),
            viewport_used: &self.viewport_used,
        };
        f(&u)
    }

    /// Unit resolver for `font-size` and `line-height`-like properties
    /// that resolve against the parent's font.
    fn with_parent_units<R>(&self, f: impl FnOnce(&Units<'_>) -> R) -> R {
        let p = &self.parent.font;
        let u = Units {
            em: p.size,
            rem: self.rem(true),
            viewport: self.ctx.viewport,
            vertical: self.style.inherited.writing_mode != WritingMode::HorizontalTb,
            line_height: &p.line_height,
            font: p,
            font_size: p.size,
            root_size: self.rem(true),
            fonts: self.ctx.fonts,
            metrics: Cell::new(None),
            root_metrics: Cell::new(None),
            viewport_used: &self.viewport_used,
        };
        f(&u)
    }

    fn with_cx<R>(&self, f: impl FnOnce(&CompCx<'_>) -> R) -> R {
        let dark = self.dark();
        let current = self.style.inherited.color;
        let dpr = self.ctx.device_pixel_ratio;
        self.with_units(|u| {
            f(&CompCx {
                units: u,
                dark,
                current_color: current,
                dpr: if dpr.is_finite() && dpr > 0.0 {
                    dpr
                } else {
                    1.0
                },
            })
        })
    }

    fn bg(&mut self) -> &mut BgLists {
        let layers = Arc::clone(&self.style.background.layers);
        self.bg.get_or_insert_with(|| BgLists::from_layers(&layers))
    }

    // ---- font size -------------------------------------------------------

    fn compute_font_size(&self, spec: &SpecFontSize) -> (f32, Option<(u8, f32)>) {
        let parent = &self.parent.font;
        let medium = medium_for(&self.style.font.family);
        let pkw = parent.keyword_size;
        let scaled = |ratio: f32| -> (f32, Option<(u8, f32)>) {
            match pkw {
                Some((k, f)) => (keyword_size(k, medium) * f * ratio, Some((k, f * ratio))),
                None => (parent.size * ratio, None),
            }
        };
        let (size, kw) = match spec {
            SpecFontSize::Keyword(k) => (keyword_size(*k, medium), Some((*k, 1.0))),
            SpecFontSize::Larger => match pkw {
                Some((k, f)) if f == 1.0 && k < 7 => {
                    (keyword_size(k + 1, medium), Some((k + 1, 1.0)))
                }
                _ => scaled(RELATIVE_SIZE_RATIO),
            },
            SpecFontSize::Smaller => match pkw {
                Some((k, f)) if f == 1.0 && k > 0 => {
                    (keyword_size(k - 1, medium), Some((k - 1, 1.0)))
                }
                _ => scaled(1.0 / RELATIVE_SIZE_RATIO),
            },
            SpecFontSize::Length(SpecLength::Percent(p)) => scaled(p / 100.0),
            SpecFontSize::Length(SpecLength::Length(v, LengthUnit::Em)) => scaled(*v),
            SpecFontSize::Length(l) => {
                let px = self.with_parent_units(|u| l.compute_px_with_basis(u, parent.size));
                (px, None)
            }
        };
        let size = if size.is_finite() {
            clamp_length(size).max(0.0)
        } else {
            0.0
        };
        (size, kw)
    }

    fn set_font_size(&mut self, size: f32, kw: Option<(u8, f32)>) {
        set!(self.style, font, [size], size);
        set!(self.style, font, [keyword_size], kw);
    }

    // ---- applying values ---------------------------------------------------

    fn color_value(&self, c: &super::color::SpecColor) -> ColorValue {
        c.compute(self.dark(), self.style.inherited.color)
    }

    fn length(&self, l: &SpecLength) -> LengthPercentage {
        self.with_units(|u| l.compute(u))
    }

    fn px(&self, l: &SpecLength) -> f32 {
        self.with_units(|u| l.compute_px(u))
    }

    fn number(&self, n: &super::numeric::SpecNumber) -> f32 {
        self.with_units(|u| n.compute(u))
    }

    /// An `<integer>` property's computed value: an integer literal keeps
    /// its exact value (an `f32` holds none above 2^24), a `calc()` is
    /// rounded and clamped to the `i32` range.
    fn integer(&self, n: &super::numeric::SpecNumber) -> i32 {
        match n {
            super::numeric::SpecNumber::Int(v) => *v,
            _ => to_i32(self.number(n)),
        }
    }

    fn size(&self, s: &SizeValue) -> Size {
        match s {
            SizeValue::Auto | SizeValue::None => Size::Auto,
            SizeValue::Length(l) => Size::Length(self.length(l)),
            SizeValue::MinContent => Size::MinContent,
            SizeValue::MaxContent | SizeValue::Content => Size::MaxContent,
            SizeValue::FitContent(l) => Size::FitContent(l.as_ref().map(|l| self.length(l))),
            SizeValue::Stretch => Size::Stretch,
        }
    }

    fn max_size(&self, s: &SizeValue) -> MaxSize {
        match s {
            SizeValue::Auto | SizeValue::None => MaxSize::None,
            SizeValue::Length(l) => MaxSize::Length(self.length(l)),
            SizeValue::MinContent => MaxSize::MinContent,
            SizeValue::MaxContent | SizeValue::Content => MaxSize::MaxContent,
            SizeValue::FitContent(l) => MaxSize::FitContent(l.as_ref().map(|l| self.length(l))),
            SizeValue::Stretch => MaxSize::Stretch,
        }
    }

    fn lp_or_auto(&self, v: &Option<SpecLength>) -> LengthPercentageOrAuto {
        match v {
            None => LengthPercentageOrAuto::Auto,
            Some(l) => LengthPercentageOrAuto::Length(self.length(l)),
        }
    }

    /// Resolve `match-parent` against the parent's alignment and direction
    /// (CSS Text 3 §7.1).
    fn match_parent(&self, parent_value: TextAlign) -> TextAlign {
        let rtl = self.parent.inherited.direction == Direction::Rtl;
        match parent_value {
            TextAlign::Start => {
                if rtl {
                    TextAlign::Right
                } else {
                    TextAlign::Left
                }
            }
            TextAlign::End => {
                if rtl {
                    TextAlign::Left
                } else {
                    TextAlign::Right
                }
            }
            TextAlign::MatchParent => TextAlign::Start,
            other => other,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply_value(&mut self, l: L, v: &Specified) {
        use Specified as S;
        match (l, v) {
            (L::Color, S::Color(c)) => {
                let parent_color = self.parent.inherited.color;
                let dark = self.dark();
                let c = c.compute(dark, parent_color).resolve(parent_color);
                set!(self.style, inherited, [color], c);
            }
            (L::FontFamily, S::FontFamily(f)) => {
                if *self.style.font.family != **f {
                    Arc::make_mut(&mut self.style.font).family = Arc::clone(f);
                }
            }
            (L::FontSize, S::FontSize(spec)) => {
                self.font_size_declared = true;
                let (size, kw) = self.compute_font_size(spec);
                self.set_font_size(size, kw);
            }
            (L::FontWeight, S::FontWeight(w)) => {
                let pw = f32::from(self.parent.font.weight.0);
                let v = match w {
                    SpecFontWeight::Absolute(n) => self.with_parent_units(|u| n.compute(u)),
                    SpecFontWeight::Bolder => bolder(pw),
                    SpecFontWeight::Lighter => lighter(pw),
                };
                let v = if v.is_nan() {
                    400.0
                } else {
                    v.clamp(1.0, 1000.0)
                };
                set!(self.style, font, [weight], FontWeight(v.round() as u16));
            }
            (L::FontStyle, S::FontStyle(s)) => set!(self.style, font, [style], *s),
            (L::FontStretch, S::FontStretch(p)) => {
                let v = (p * 10.0).round().clamp(0.0, f32::from(u16::MAX)) as u16;
                set!(self.style, font, [stretch], FontStretch(v));
            }
            (L::FontVariantCaps, S::FontVariantCaps(c)) => {
                set!(self.style, font, [variant_caps], *c)
            }
            (L::LineHeight, S::LineHeight(lh)) => {
                let fs = self.style.font.size;
                let v = match lh {
                    SpecLineHeight::Normal => LineHeight::Normal,
                    SpecLineHeight::Number(n) => LineHeight::Number(self.number(n).max(0.0)),
                    SpecLineHeight::Length(l) => {
                        // Percentages refer to the element's font size;
                        // `lh` to the parent's line height.
                        let px = self.with_units_lh(&self.parent.font.line_height, |u| {
                            l.compute_px_with_basis(u, fs)
                        });
                        LineHeight::Px(px.max(0.0))
                    }
                };
                set!(self.style, font, [line_height], v);
            }
            (L::WhiteSpaceCollapse, S::WhiteSpaceCollapse(v)) => {
                set!(self.style, inherited, [white_space_collapse], *v)
            }
            (L::TextWrapMode, S::TextWrapMode(v)) => {
                set!(self.style, inherited, [text_wrap_mode], *v)
            }
            (L::TextAlign, S::TextAlign(a)) => {
                let v = if *a == TextAlign::MatchParent {
                    self.match_parent(self.parent.inherited.text_align)
                } else {
                    *a
                };
                set!(self.style, inherited, [text_align], v);
            }
            (L::TextAlign, S::TextAlignCenterOrInherit) => {
                let v = match self.parent.inherited.text_align {
                    TextAlign::Start => TextAlign::Center,
                    other => other,
                };
                set!(self.style, inherited, [text_align], v);
            }
            (L::TextAlignLast, S::TextAlign(a)) => {
                let v = if *a == TextAlign::MatchParent {
                    match self.parent.inherited.text_align_last {
                        TextAlign::Auto => TextAlign::Auto,
                        other => self.match_parent(other),
                    }
                } else {
                    *a
                };
                set!(self.style, inherited, [text_align_last], v);
            }
            (L::TextIndent, S::Length(len)) => {
                let v = self.length(len);
                set!(self.style, inherited, [text_indent], v);
            }
            (L::TextTransform, S::TextTransform(t)) => {
                set!(self.style, inherited, [text_transform], *t)
            }
            (L::LetterSpacing, S::LengthOrNormal(v)) => {
                let fs = self.style.font.size;
                let v = v
                    .as_ref()
                    .map(|l| self.with_units(|u| l.compute_px_with_basis(u, fs)));
                set!(self.style, inherited, [letter_spacing], v);
            }
            (L::WordSpacing, S::LengthOrNormal(v)) => {
                let v = v
                    .as_ref()
                    .map_or(LengthPercentage::ZERO, |l| self.length(l));
                set!(self.style, inherited, [word_spacing], v);
            }
            (L::TabSize, S::TabSize(t)) => match t {
                TabSizeValue::Spaces(n) => {
                    let v = self.number(n).max(0.0);
                    set!(self.style, inherited, [tab_size], v);
                    set!(self.style, inherited, [tab_size_length], None);
                }
                TabSizeValue::Length(l) => {
                    let v = self.px(l).max(0.0);
                    set!(self.style, inherited, [tab_size_length], Some(v));
                }
            },
            (L::Direction, S::Direction(d)) => set!(self.style, inherited, [direction], *d),
            (L::WritingMode, S::WritingMode(w)) => set!(self.style, inherited, [writing_mode], *w),
            (L::WordBreak, S::WordBreak(w)) => set!(self.style, inherited, [word_break], *w),
            (L::OverflowWrap, S::OverflowWrap(w)) => {
                set!(self.style, inherited, [overflow_wrap], *w)
            }
            (L::TextShadow, S::Shadows(list)) => {
                let v: Arc<[Shadow]> =
                    self.with_cx(|cx| list.iter().map(|s| s.compute(cx)).collect());
                set!(self.style, inherited, [text_shadow], v);
            }
            (L::Visibility, S::Visibility(v)) => set!(self.style, inherited, [visibility], *v),
            (L::Cursor, S::Cursor(c)) => set!(self.style, inherited, [cursor], c.clone()),
            (L::PointerEvents, S::PointerEvents(p)) => {
                set!(self.style, inherited, [pointer_events], *p)
            }
            (L::ListStyleType, S::ListStyleType(t)) => {
                set!(self.style, inherited, [list_style_type], t.clone())
            }
            (L::ListStylePosition, S::ListStylePosition(p)) => {
                set!(self.style, inherited, [list_style_position], *p)
            }
            (L::ListStyleImage, S::Image(img)) => {
                let v = img.as_ref().and_then(|i| self.with_cx(|cx| i.compute(cx)));
                set!(self.style, inherited, [list_style_image], v);
            }
            (L::Quotes, S::Quotes(q)) => set!(self.style, inherited, [quotes], q.clone()),
            (L::BorderCollapse, S::BorderCollapse(b)) => {
                set!(self.style, inherited, [border_collapse], *b)
            }
            (L::BorderSpacing, S::BorderSpacing(h, v)) => {
                let val = (self.px(h).max(0.0), self.px(v).max(0.0));
                set!(self.style, inherited, [border_spacing], val);
            }
            (L::CaptionSide, S::CaptionSide(c)) => set!(self.style, inherited, [caption_side], *c),
            (L::EmptyCells, S::EmptyCells(e)) => set!(self.style, inherited, [empty_cells], *e),
            (L::ImageRendering, S::ImageRendering(r)) => {
                set!(self.style, inherited, [image_rendering], *r)
            }
            (L::CaretColor, S::AutoColor(c)) => {
                let v = c.as_ref().map(|c| self.color_value(c));
                set!(self.style, inherited, [caret_color], v);
            }
            (L::AccentColor, S::AutoColor(c)) => {
                let v = c.as_ref().map(|c| self.color_value(c));
                set!(self.style, inherited, [accent_color], v);
            }
            (L::ColorScheme, S::ColorScheme(cs)) => {
                set!(self.style, inherited, [color_scheme], *cs)
            }
            // --- box ---
            (L::Display, S::Display(d)) => {
                set!(self.style, box_, [display], *d);
                set!(self.style, box_, [original_display], *d);
            }
            (L::Position, S::Position(p)) => set!(self.style, box_, [position], *p),
            (L::Float, S::Float(f)) => set!(self.style, box_, [float], *f),
            (L::Clear, S::Clear(c)) => set!(self.style, box_, [clear], *c),
            (L::Top | L::Right | L::Bottom | L::Left, S::LengthOrAuto(v)) => {
                let k = match l {
                    L::Top => 0,
                    L::Right => 1,
                    L::Bottom => 2,
                    _ => 3,
                };
                let v = self.lp_or_auto(v);
                set!(self.style, box_, [inset[k]], v);
            }
            (L::ZIndex, S::IntegerOrAuto(v)) => {
                let z = match v {
                    None => ZIndex::Auto,
                    Some(n) => ZIndex::Integer(self.integer(n)),
                };
                set!(self.style, box_, [z_index], z);
            }
            (L::Width, S::Size(s)) => {
                let v = self.size(s);
                set!(self.style, box_, [width], v);
            }
            (L::Height, S::Size(s)) => {
                let v = self.size(s);
                set!(self.style, box_, [height], v);
            }
            (L::MinWidth, S::Size(s)) => {
                let v = self.size(s);
                set!(self.style, box_, [min_width], v);
            }
            (L::MinHeight, S::Size(s)) => {
                let v = self.size(s);
                set!(self.style, box_, [min_height], v);
            }
            (L::MaxWidth, S::Size(s)) => {
                let v = self.max_size(s);
                set!(self.style, box_, [max_width], v);
            }
            (L::MaxHeight, S::Size(s)) => {
                let v = self.max_size(s);
                set!(self.style, box_, [max_height], v);
            }
            (L::BoxSizing, S::BoxSizing(b)) => set!(self.style, box_, [box_sizing], *b),
            (L::AspectRatio, S::AspectRatio(auto, ratio)) => {
                set!(self.style, box_, [aspect_ratio], *ratio);
                set!(self.style, box_, [aspect_ratio_auto], *auto);
            }
            (L::OverflowX, S::Overflow(o)) => set!(self.style, box_, [overflow_x], *o),
            (L::OverflowY, S::Overflow(o)) => set!(self.style, box_, [overflow_y], *o),
            (L::VerticalAlign, S::VerticalAlign(v)) => {
                let v = match v {
                    SpecVerticalAlign::Keyword(k) => k.clone(),
                    SpecVerticalAlign::Length(l) => VerticalAlign::Length(self.length(l)),
                };
                set!(self.style, box_, [vertical_align], v);
            }
            (L::Opacity, S::NumberOrPercent(n)) => {
                let v = self.with_units(|u| n.compute(u, 1.0));
                let v = if v.is_nan() { 1.0 } else { v.clamp(0.0, 1.0) };
                set!(self.style, box_, [opacity], v);
            }
            (L::Transform, S::Transform(list)) => {
                let mut out = Vec::with_capacity(list.len());
                self.with_cx(|cx| compute_transform(list, cx, &mut out));
                let v: Arc<[TransformFunction]> = Arc::from(out);
                set!(self.style, box_, [transform], v);
            }
            (L::TransformOrigin, S::Pair(x, y)) => {
                let v = (self.length(x), self.length(y));
                set!(self.style, box_, [transform_origin], v);
            }
            (L::Translate | L::Rotate | L::Scale, S::IndividualTransform(t)) => {
                let k = match l {
                    L::Translate => 0,
                    L::Rotate => 1,
                    _ => 2,
                };
                let mut out = Vec::new();
                if let Some(t) = t {
                    self.with_cx(|cx| compute_transform(std::slice::from_ref(t), cx, &mut out));
                }
                let v: Arc<[TransformFunction]> = Arc::from(out);
                set!(self.style, box_, [individual_transforms[k]], v);
            }
            (L::MixBlendMode, S::BlendMode(b)) => set!(self.style, box_, [mix_blend_mode], *b),
            (L::Isolation, S::Isolation(b)) => set!(self.style, box_, [isolation_isolate], *b),
            (L::Filter, S::Filters(f)) => {
                let v = self.with_cx(|cx| compute_filters(f, cx));
                set!(self.style, box_, [filter], v);
            }
            (L::ObjectFit, S::ObjectFit(o)) => set!(self.style, box_, [object_fit], *o),
            (L::ObjectPosition, S::Pair(x, y)) => {
                let v = PositionValue {
                    x: self.length(x),
                    y: self.length(y),
                };
                set!(self.style, box_, [object_position], v);
            }
            (L::UserSelect, S::UserSelect(u)) => set!(self.style, box_, [user_select], *u),
            (L::Contain, S::Contain(paint, layout)) => {
                set!(self.style, box_, [contain_paint], *paint);
                set!(self.style, box_, [contain_layout], *layout);
            }
            (L::Appearance, S::Appearance(a)) => set!(self.style, box_, [appearance], *a),
            (L::MaskImage, S::Images(list)) => {
                let v: Arc<[ImageValue]> = self.with_cx(|cx| {
                    list.iter()
                        .filter_map(|i| i.as_ref().and_then(|i| i.compute(cx)))
                        .collect()
                });
                set!(self.style, box_, [mask_image], v);
            }
            // --- content & tables ---
            (L::TableLayout, S::TableLayout(t)) => set!(self.style, content, [table_layout], *t),
            (L::Content, S::Content(c)) => {
                let v = self.with_cx(|cx| c.compute(cx));
                set!(self.style, content, [content], v);
            }
            (L::CounterReset | L::CounterIncrement | L::CounterSet, S::Counters(list)) => {
                let default = if l == L::CounterIncrement { 1 } else { 0 };
                let v = self.with_cx(|cx| compute_counters(list, default, cx));
                match l {
                    L::CounterReset => {
                        set!(self.style, content, [counter_reset], v);
                        let r = compute_reversed(list);
                        set!(self.style, content, [counter_reset_reversed], r);
                    }
                    L::CounterIncrement => set!(self.style, content, [counter_increment], v),
                    _ => set!(self.style, content, [counter_set], v),
                }
            }
            // --- borders & outline ---
            (L::OutlineWidth, S::LineWidth(w)) => {
                self.outline_width = snap_border_width(self.px(w), self.ctx.device_pixel_ratio);
            }
            (L::OutlineStyle, S::OutlineStyle(s)) => set!(self.style, border, [outline_style], *s),
            (L::OutlineColor, S::Color(c)) => {
                let v = self.color_value(c);
                set!(self.style, border, [outline_color], v);
            }
            (L::OutlineOffset, S::Length(len)) => {
                let v = self.px(len);
                set!(self.style, border, [outline_offset], v);
            }
            (
                L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth,
                S::LineWidth(w),
            ) => {
                if let Some(k) = side_index(l) {
                    self.border_width[k] =
                        snap_border_width(self.px(w), self.ctx.device_pixel_ratio);
                }
            }
            (
                L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle,
                S::LineStyle(s),
            ) => {
                if let Some(k) = side_index(l) {
                    set!(self.style, border, [sides[k].style], *s);
                }
            }
            (
                L::BorderTopColor | L::BorderRightColor | L::BorderBottomColor | L::BorderLeftColor,
                S::Color(c),
            ) => {
                if let Some(k) = side_index(l) {
                    let v = self.color_value(c);
                    set!(self.style, border, [sides[k].color], v);
                }
            }
            (
                L::BorderTopLeftRadius
                | L::BorderTopRightRadius
                | L::BorderBottomRightRadius
                | L::BorderBottomLeftRadius,
                S::Radius(h, v),
            ) => {
                if let Some(k) = corner_index(l) {
                    let r = CornerRadius {
                        horizontal: self.length(h),
                        vertical: self.length(v),
                    };
                    set!(self.style, border, [radii[k]], r);
                }
            }
            (L::BoxShadow, S::Shadows(list)) => {
                let v: Arc<[Shadow]> =
                    self.with_cx(|cx| list.iter().map(|s| s.compute(cx)).collect());
                set!(self.style, border, [box_shadow], v);
            }
            // --- backgrounds ---
            (L::BackgroundColor, S::Color(c)) => {
                let v = self.color_value(c);
                set!(self.style, background, [color], v);
            }
            (L::BackgroundImage, S::Images(list)) => {
                let v: SmallVec<[Option<ImageValue>; 2]> = self.with_cx(|cx| {
                    list.iter()
                        .map(|i| i.as_ref().and_then(|i| i.compute(cx)))
                        .collect()
                });
                self.bg().images = v;
            }
            (L::BackgroundPositionX | L::BackgroundPositionY, S::LengthList(list)) => {
                let v: SmallVec<[LengthPercentage; 2]> =
                    list.iter().map(|l| self.length(l)).collect();
                if l == L::BackgroundPositionX {
                    self.bg().x = v;
                } else {
                    self.bg().y = v;
                }
            }
            (L::BackgroundSize, S::BgSizes(list)) => {
                let v: SmallVec<[BackgroundSize; 2]> = list
                    .iter()
                    .map(|s| match s {
                        SpecBgSize::Cover => BackgroundSize::Cover,
                        SpecBgSize::Contain => BackgroundSize::Contain,
                        SpecBgSize::Explicit(None, None) => BackgroundSize::Auto,
                        SpecBgSize::Explicit(w, h) => BackgroundSize::Explicit(
                            w.as_ref().map(|l| self.length(l)),
                            h.as_ref().map(|l| self.length(l)),
                        ),
                    })
                    .collect();
                self.bg().size = v;
            }
            (L::BackgroundRepeat, S::Repeats(list)) => {
                self.bg().repeat = SmallVec::from_slice(list)
            }
            (L::BackgroundAttachment, S::Attachments(list)) => {
                self.bg().attach = SmallVec::from_slice(list)
            }
            (L::BackgroundOrigin, S::Boxes(list)) => self.bg().origin = SmallVec::from_slice(list),
            (L::BackgroundClip, S::Boxes(list)) => self.bg().clip = SmallVec::from_slice(list),
            // --- text decoration etc. ---
            (L::TextDecorationLine, S::DecorationLine(d)) => {
                set!(self.style, text_reset, [text_decoration_line], *d)
            }
            (L::TextDecorationStyle, S::TextDecorationStyle(s)) => {
                set!(self.style, text_reset, [text_decoration_style], *s)
            }
            (L::TextDecorationColor, S::Color(c)) => {
                let v = self.color_value(c);
                set!(self.style, text_reset, [text_decoration_color], v);
            }
            (L::TextDecorationThickness, S::DecorationThickness(t)) => {
                let v = t.as_ref().map(|l| self.length(l));
                set!(self.style, text_reset, [text_decoration_thickness], v);
            }
            (L::UnicodeBidi, S::UnicodeBidi(u)) => set!(self.style, text_reset, [unicode_bidi], *u),
            (L::TextOverflow, S::TextOverflow(t)) => {
                set!(self.style, text_reset, [text_overflow], *t)
            }
            // --- flex & grid ---
            (L::FlexDirection, S::FlexDirection(d)) => {
                set!(self.style, flex_grid, [flex_direction], *d)
            }
            (L::FlexWrap, S::FlexWrap(w)) => set!(self.style, flex_grid, [flex_wrap], *w),
            (L::FlexGrow, S::Number(n)) => {
                let v = self.number(n).max(0.0);
                set!(self.style, flex_grid, [flex_grow], v);
            }
            (L::FlexShrink, S::Number(n)) => {
                let v = self.number(n).max(0.0);
                set!(self.style, flex_grid, [flex_shrink], v);
            }
            (L::FlexBasis, S::Size(s)) => {
                let v = self.size(s);
                set!(self.style, flex_grid, [flex_basis], v);
                let content = matches!(s, SizeValue::Content);
                set!(self.style, flex_grid, [flex_basis_content], content);
            }
            (L::Order, S::Integer(n)) => {
                let v = self.integer(n);
                set!(self.style, flex_grid, [order], v);
            }
            (L::JustifyContent, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [justify_content], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [justify_content_safe], safe);
            }
            (L::AlignContent, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [align_content], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [align_content_safe], safe);
            }
            (L::AlignItems, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [align_items], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [align_items_safe], safe);
            }
            (L::AlignSelf, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [align_self], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [align_self_safe], safe);
            }
            (L::JustifyItems, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [justify_items], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [justify_items_safe], safe);
            }
            (L::JustifySelf, S::Align(a) | S::SafeAlign(a)) => {
                set!(self.style, flex_grid, [justify_self], *a);
                let safe = matches!(v, S::SafeAlign(_));
                set!(self.style, flex_grid, [justify_self_safe], safe);
            }
            (L::RowGap | L::ColumnGap, S::LengthOrNormal(g)) => {
                let v = g
                    .as_ref()
                    .map_or(Gap::Normal, |l| Gap::Length(self.length(l)));
                if l == L::RowGap {
                    set!(self.style, flex_grid, [row_gap], v);
                } else {
                    set!(self.style, flex_grid, [column_gap], v);
                }
            }
            (L::GridTemplateRows | L::GridTemplateColumns, S::GridTemplate(t)) => {
                let v = self.with_cx(|cx| t.compute(cx));
                if l == L::GridTemplateRows {
                    set!(self.style, flex_grid, [grid_template_rows], v);
                } else {
                    set!(self.style, flex_grid, [grid_template_columns], v);
                }
            }
            (L::GridTemplateAreas, S::GridAreas(a)) => {
                set!(self.style, flex_grid, [grid_template_areas], a.clone())
            }
            (L::GridAutoRows | L::GridAutoColumns, S::TrackSizes(t)) => {
                let v: Arc<[TrackSize]> =
                    self.with_cx(|cx| t.iter().map(|s| s.compute(cx)).collect());
                if l == L::GridAutoRows {
                    set!(self.style, flex_grid, [grid_auto_rows], v);
                } else {
                    set!(self.style, flex_grid, [grid_auto_columns], v);
                }
            }
            (L::GridAutoFlow, S::GridAutoFlow(f)) => {
                set!(self.style, flex_grid, [grid_auto_flow], *f)
            }
            (L::GridRowStart, S::GridLine(g)) => {
                set!(self.style, flex_grid, [grid_row_start], g.clone())
            }
            (L::GridRowEnd, S::GridLine(g)) => {
                set!(self.style, flex_grid, [grid_row_end], g.clone())
            }
            (L::GridColumnStart, S::GridLine(g)) => {
                set!(self.style, flex_grid, [grid_column_start], g.clone())
            }
            (L::GridColumnEnd, S::GridLine(g)) => {
                set!(self.style, flex_grid, [grid_column_end], g.clone())
            }
            // --- spacing ---
            (
                L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft,
                S::LengthOrAuto(v),
            ) => {
                if let Some(k) = side_index(l) {
                    let v = self.lp_or_auto(v);
                    set!(self.style, spacing, [margin[k]], v);
                }
            }
            (
                L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft,
                S::Length(len),
            ) => {
                if let Some(k) = side_index(l) {
                    let v = self.length(len);
                    set!(self.style, spacing, [padding[k]], v);
                }
            }
            // --- Milestone 3 paint properties ---
            (L::Clip, S::ClipRect(v)) => {
                let c = v.as_ref().map(|[t, r, b, l]| {
                    let px = |s: &Option<SpecLength>| s.as_ref().map(|l| self.px(l));
                    ClipRect {
                        top: px(t),
                        right: px(r),
                        bottom: px(b),
                        left: px(l),
                    }
                });
                set!(self.style, box_, [clip], c);
            }
            (L::ClipPath, S::ClipPath(c)) => {
                let v = self.with_cx(|cx| c.compute(cx));
                set!(self.style, box_, [clip_path], v);
            }
            (L::BoxDecorationBreak, S::BoxDecorationBreak(b)) => {
                set!(self.style, box_, [box_decoration_break], *b)
            }
            (L::BorderImageSource, S::Image(img)) => {
                let v = img.as_ref().and_then(|i| self.with_cx(|cx| i.compute(cx)));
                set!(self.style, border, [border_image.source], v);
            }
            (L::BorderImageSlice, S::BorderImageSlice(v, fill)) => {
                let s = self.with_units(|u| compute_slice(v, u));
                set!(self.style, border, [border_image.slice], s);
                set!(self.style, border, [border_image.fill], *fill);
            }
            (L::BorderImageWidth, S::BorderImageWidth(w)) => {
                let v = self.with_units(|u| compute_width(w, u));
                set!(self.style, border, [border_image.width], v);
            }
            (L::BorderImageOutset, S::BorderImageOutset(o)) => {
                let v = self.with_units(|u| compute_outset(o, u));
                set!(self.style, border, [border_image.outset], v);
            }
            (L::BorderImageRepeat, S::BorderImageRepeat(h, v)) => {
                set!(self.style, border, [border_image.repeat], (*h, *v))
            }
            (L::TextUnderlineOffset, S::LengthOrAuto(v)) => {
                let v = v.as_ref().map(|l| self.length(l));
                set!(self.style, inherited, [text_underline_offset], v);
            }
            (L::TextUnderlinePosition, S::UnderlinePosition(p)) => {
                set!(self.style, inherited, [text_underline_position], *p)
            }
            (L::TextDecorationSkipInk, S::SkipInk(k)) => {
                set!(self.style, inherited, [text_decoration_skip_ink], *k)
            }
            // Parse-only properties and value shapes that do not apply.
            _ => {}
        }
    }

    /// `initial` (from == initial style) or `inherit` (from == parent)
    /// for one longhand.
    #[allow(clippy::too_many_lines)]
    fn copy_from(&mut self, l: L, from_parent: bool) {
        let src: &ComputedStyle = if from_parent && self.has_parent {
            self.parent
        } else {
            ComputedStyle::initial_ref()
        };
        let dst = &mut self.style;
        match l {
            L::Color => cp!(dst, src, inherited, [color]),
            L::FontFamily => cp!(dst, src, font, [family]),
            L::FontSize => {
                self.font_size_declared = true;
                if from_parent && self.has_parent {
                    let (s, k) = (src.font.size, src.font.keyword_size);
                    self.set_font_size(s, k);
                } else {
                    let medium = medium_for(&self.style.font.family);
                    self.set_font_size(keyword_size(3, medium), Some((3, 1.0)));
                }
            }
            L::FontWeight => cp!(dst, src, font, [weight]),
            L::FontStyle => cp!(dst, src, font, [style]),
            L::FontStretch => cp!(dst, src, font, [stretch]),
            L::FontVariantCaps => cp!(dst, src, font, [variant_caps]),
            L::LineHeight => cp!(dst, src, font, [line_height]),
            L::WhiteSpaceCollapse => cp!(dst, src, inherited, [white_space_collapse]),
            L::TextWrapMode => cp!(dst, src, inherited, [text_wrap_mode]),
            L::TextAlign => cp!(dst, src, inherited, [text_align]),
            L::TextAlignLast => cp!(dst, src, inherited, [text_align_last]),
            L::TextIndent => cp!(dst, src, inherited, [text_indent]),
            L::TextTransform => cp!(dst, src, inherited, [text_transform]),
            L::LetterSpacing => cp!(dst, src, inherited, [letter_spacing]),
            L::WordSpacing => cp!(dst, src, inherited, [word_spacing]),
            L::TabSize => {
                cp!(dst, src, inherited, [tab_size]);
                cp!(dst, src, inherited, [tab_size_length]);
            }
            L::Direction => cp!(dst, src, inherited, [direction]),
            L::WritingMode => cp!(dst, src, inherited, [writing_mode]),
            L::WordBreak => cp!(dst, src, inherited, [word_break]),
            L::OverflowWrap => cp!(dst, src, inherited, [overflow_wrap]),
            L::TextShadow => cp!(dst, src, inherited, [text_shadow]),
            L::Visibility => cp!(dst, src, inherited, [visibility]),
            L::Cursor => cp!(dst, src, inherited, [cursor]),
            L::PointerEvents => cp!(dst, src, inherited, [pointer_events]),
            L::ListStyleType => cp!(dst, src, inherited, [list_style_type]),
            L::ListStylePosition => cp!(dst, src, inherited, [list_style_position]),
            L::ListStyleImage => cp!(dst, src, inherited, [list_style_image]),
            L::Quotes => cp!(dst, src, inherited, [quotes]),
            L::BorderCollapse => cp!(dst, src, inherited, [border_collapse]),
            L::BorderSpacing => cp!(dst, src, inherited, [border_spacing]),
            L::CaptionSide => cp!(dst, src, inherited, [caption_side]),
            L::EmptyCells => cp!(dst, src, inherited, [empty_cells]),
            L::ImageRendering => cp!(dst, src, inherited, [image_rendering]),
            L::CaretColor => cp!(dst, src, inherited, [caret_color]),
            L::AccentColor => cp!(dst, src, inherited, [accent_color]),
            L::ColorScheme => cp!(dst, src, inherited, [color_scheme]),
            L::Display => {
                cp!(dst, src, box_, [display]);
                cp!(dst, src, box_, [original_display]);
            }
            L::Position => cp!(dst, src, box_, [position]),
            L::Float => cp!(dst, src, box_, [float]),
            L::Clear => cp!(dst, src, box_, [clear]),
            L::Top => cp!(dst, src, box_, [inset[0]]),
            L::Right => cp!(dst, src, box_, [inset[1]]),
            L::Bottom => cp!(dst, src, box_, [inset[2]]),
            L::Left => cp!(dst, src, box_, [inset[3]]),
            L::ZIndex => cp!(dst, src, box_, [z_index]),
            L::Width => cp!(dst, src, box_, [width]),
            L::Height => cp!(dst, src, box_, [height]),
            L::MinWidth => cp!(dst, src, box_, [min_width]),
            L::MinHeight => cp!(dst, src, box_, [min_height]),
            L::MaxWidth => cp!(dst, src, box_, [max_width]),
            L::MaxHeight => cp!(dst, src, box_, [max_height]),
            L::BoxSizing => cp!(dst, src, box_, [box_sizing]),
            L::AspectRatio => {
                cp!(dst, src, box_, [aspect_ratio]);
                cp!(dst, src, box_, [aspect_ratio_auto]);
            }
            L::OverflowX => cp!(dst, src, box_, [overflow_x]),
            L::OverflowY => cp!(dst, src, box_, [overflow_y]),
            L::VerticalAlign => cp!(dst, src, box_, [vertical_align]),
            L::Opacity => cp!(dst, src, box_, [opacity]),
            L::Transform => {
                // `transform` holds the composed individual transforms too
                // (they are composed again in `finish`); inherit only the
                // parent's `transform` property.
                if src.box_.transform.len() != src.box_.transform_property().len() {
                    let v: Arc<[TransformFunction]> = Arc::from(src.box_.transform_property());
                    set!(dst, box_, [transform], v);
                } else {
                    cp!(dst, src, box_, [transform]);
                }
            }
            L::TransformOrigin => cp!(dst, src, box_, [transform_origin]),
            L::Translate => cp!(dst, src, box_, [individual_transforms[0]]),
            L::Rotate => cp!(dst, src, box_, [individual_transforms[1]]),
            L::Scale => cp!(dst, src, box_, [individual_transforms[2]]),
            L::MixBlendMode => cp!(dst, src, box_, [mix_blend_mode]),
            L::Isolation => cp!(dst, src, box_, [isolation_isolate]),
            L::Filter => cp!(dst, src, box_, [filter]),
            L::ObjectFit => cp!(dst, src, box_, [object_fit]),
            L::ObjectPosition => cp!(dst, src, box_, [object_position]),
            L::UserSelect => cp!(dst, src, box_, [user_select]),
            L::Contain => {
                cp!(dst, src, box_, [contain_paint]);
                cp!(dst, src, box_, [contain_layout]);
            }
            L::Appearance => cp!(dst, src, box_, [appearance]),
            L::MaskImage => cp!(dst, src, box_, [mask_image]),
            L::TableLayout => cp!(dst, src, content, [table_layout]),
            L::Content => cp!(dst, src, content, [content]),
            L::CounterReset => {
                cp!(dst, src, content, [counter_reset]);
                cp!(dst, src, content, [counter_reset_reversed]);
            }
            L::CounterIncrement => cp!(dst, src, content, [counter_increment]),
            L::CounterSet => cp!(dst, src, content, [counter_set]),
            L::OutlineWidth => {
                self.outline_width = if from_parent && self.has_parent {
                    src.border.outline_width_computed
                } else {
                    MEDIUM_WIDTH
                };
            }
            L::OutlineStyle => cp!(dst, src, border, [outline_style]),
            L::OutlineColor => cp!(dst, src, border, [outline_color]),
            L::OutlineOffset => cp!(dst, src, border, [outline_offset]),
            L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth => {
                if let Some(k) = side_index(l) {
                    self.border_width[k] = if from_parent && self.has_parent {
                        src.border.computed_widths.get(k).copied().unwrap_or(0.0)
                    } else {
                        MEDIUM_WIDTH
                    };
                }
            }
            L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle => {
                if let Some(k) = side_index(l) {
                    cp!(dst, src, border, [sides[k].style]);
                }
            }
            L::BorderTopColor | L::BorderRightColor | L::BorderBottomColor | L::BorderLeftColor => {
                if let Some(k) = side_index(l) {
                    cp!(dst, src, border, [sides[k].color]);
                }
            }
            L::BorderTopLeftRadius
            | L::BorderTopRightRadius
            | L::BorderBottomRightRadius
            | L::BorderBottomLeftRadius => {
                if let Some(k) = corner_index(l) {
                    cp!(dst, src, border, [radii[k]]);
                }
            }
            L::BoxShadow => cp!(dst, src, border, [box_shadow]),
            L::BackgroundColor => cp!(dst, src, background, [color]),
            L::BackgroundImage
            | L::BackgroundPositionX
            | L::BackgroundPositionY
            | L::BackgroundSize
            | L::BackgroundRepeat
            | L::BackgroundAttachment
            | L::BackgroundOrigin
            | L::BackgroundClip => {
                let from = BgLists::from_layers(&src.background.layers);
                let bg = self.bg();
                match l {
                    L::BackgroundImage => bg.images = from.images,
                    L::BackgroundPositionX => bg.x = from.x,
                    L::BackgroundPositionY => bg.y = from.y,
                    L::BackgroundSize => bg.size = from.size,
                    L::BackgroundRepeat => bg.repeat = from.repeat,
                    L::BackgroundAttachment => bg.attach = from.attach,
                    L::BackgroundOrigin => bg.origin = from.origin,
                    _ => bg.clip = from.clip,
                }
            }
            L::TextDecorationLine => cp!(dst, src, text_reset, [text_decoration_line]),
            L::TextDecorationStyle => cp!(dst, src, text_reset, [text_decoration_style]),
            L::TextDecorationColor => cp!(dst, src, text_reset, [text_decoration_color]),
            L::TextDecorationThickness => cp!(dst, src, text_reset, [text_decoration_thickness]),
            L::UnicodeBidi => cp!(dst, src, text_reset, [unicode_bidi]),
            L::TextOverflow => cp!(dst, src, text_reset, [text_overflow]),
            L::FlexDirection => cp!(dst, src, flex_grid, [flex_direction]),
            L::FlexWrap => cp!(dst, src, flex_grid, [flex_wrap]),
            L::FlexGrow => cp!(dst, src, flex_grid, [flex_grow]),
            L::FlexShrink => cp!(dst, src, flex_grid, [flex_shrink]),
            L::FlexBasis => {
                cp!(dst, src, flex_grid, [flex_basis]);
                cp!(dst, src, flex_grid, [flex_basis_content]);
            }
            L::Order => cp!(dst, src, flex_grid, [order]),
            L::JustifyContent => {
                cp!(dst, src, flex_grid, [justify_content]);
                cp!(dst, src, flex_grid, [justify_content_safe]);
            }
            L::AlignContent => {
                cp!(dst, src, flex_grid, [align_content]);
                cp!(dst, src, flex_grid, [align_content_safe]);
            }
            L::AlignItems => {
                cp!(dst, src, flex_grid, [align_items]);
                cp!(dst, src, flex_grid, [align_items_safe]);
            }
            L::AlignSelf => {
                cp!(dst, src, flex_grid, [align_self]);
                cp!(dst, src, flex_grid, [align_self_safe]);
                cp!(dst, src, flex_grid, [align_self_auto]);
            }
            L::JustifyItems => {
                cp!(dst, src, flex_grid, [justify_items]);
                cp!(dst, src, flex_grid, [justify_items_safe]);
            }
            L::JustifySelf => {
                cp!(dst, src, flex_grid, [justify_self]);
                cp!(dst, src, flex_grid, [justify_self_safe]);
                cp!(dst, src, flex_grid, [justify_self_auto]);
            }
            L::RowGap => cp!(dst, src, flex_grid, [row_gap]),
            L::ColumnGap => cp!(dst, src, flex_grid, [column_gap]),
            L::GridTemplateRows => cp!(dst, src, flex_grid, [grid_template_rows]),
            L::GridTemplateColumns => cp!(dst, src, flex_grid, [grid_template_columns]),
            L::GridTemplateAreas => cp!(dst, src, flex_grid, [grid_template_areas]),
            L::GridAutoRows => cp!(dst, src, flex_grid, [grid_auto_rows]),
            L::GridAutoColumns => cp!(dst, src, flex_grid, [grid_auto_columns]),
            L::GridAutoFlow => cp!(dst, src, flex_grid, [grid_auto_flow]),
            L::GridRowStart => cp!(dst, src, flex_grid, [grid_row_start]),
            L::GridRowEnd => cp!(dst, src, flex_grid, [grid_row_end]),
            L::GridColumnStart => cp!(dst, src, flex_grid, [grid_column_start]),
            L::GridColumnEnd => cp!(dst, src, flex_grid, [grid_column_end]),
            L::MarginTop => cp!(dst, src, spacing, [margin[0]]),
            L::MarginRight => cp!(dst, src, spacing, [margin[1]]),
            L::MarginBottom => cp!(dst, src, spacing, [margin[2]]),
            L::MarginLeft => cp!(dst, src, spacing, [margin[3]]),
            L::PaddingTop => cp!(dst, src, spacing, [padding[0]]),
            L::PaddingRight => cp!(dst, src, spacing, [padding[1]]),
            L::PaddingBottom => cp!(dst, src, spacing, [padding[2]]),
            L::PaddingLeft => cp!(dst, src, spacing, [padding[3]]),
            // --- Milestone 3 paint properties ---
            L::Clip => cp!(dst, src, box_, [clip]),
            L::ClipPath => cp!(dst, src, box_, [clip_path]),
            L::BoxDecorationBreak => cp!(dst, src, box_, [box_decoration_break]),
            L::BorderImageSource => cp!(dst, src, border, [border_image.source]),
            L::BorderImageSlice => {
                cp!(dst, src, border, [border_image.slice]);
                cp!(dst, src, border, [border_image.fill]);
            }
            L::BorderImageWidth => cp!(dst, src, border, [border_image.width]),
            L::BorderImageOutset => cp!(dst, src, border, [border_image.outset]),
            L::BorderImageRepeat => cp!(dst, src, border, [border_image.repeat]),
            L::TextUnderlineOffset => cp!(dst, src, inherited, [text_underline_offset]),
            L::TextUnderlinePosition => cp!(dst, src, inherited, [text_underline_position]),
            L::TextDecorationSkipInk => cp!(dst, src, inherited, [text_decoration_skip_ink]),
            // Parse-only properties have nothing to copy.
            _ => {}
        }
    }

    fn apply_keyword(&mut self, l: L, kw: CssWideKeyword) {
        match kw {
            CssWideKeyword::Initial => {
                // Inherited properties start from the parent's value.
                if l.inherited() || self.needs_explicit_reset(l) {
                    self.copy_from(l, false);
                }
            }
            CssWideKeyword::Inherit => {
                if !l.inherited() || l == L::FontSize {
                    self.style.inherits_reset |= self.has_parent && !l.inherited();
                    self.copy_from(l, true);
                }
            }
            // `unset` (and `revert` with nothing to roll back to): the
            // style already holds the inherited or initial value.
            CssWideKeyword::Unset | CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
                if l == L::FontSize {
                    self.font_size_declared = true;
                }
            }
        }
    }

    /// Reset properties whose value lives in pending state rather than in
    /// the style (they need an explicit initial even though the style
    /// started from initial values).
    fn needs_explicit_reset(&self, l: L) -> bool {
        matches!(
            l,
            L::OutlineWidth
                | L::BorderTopWidth
                | L::BorderRightWidth
                | L::BorderBottomWidth
                | L::BorderLeftWidth
        ) || (self.bg.is_some()
            && matches!(
                l,
                L::BackgroundImage
                    | L::BackgroundPositionX
                    | L::BackgroundPositionY
                    | L::BackgroundSize
                    | L::BackgroundRepeat
                    | L::BackgroundAttachment
                    | L::BackgroundOrigin
                    | L::BackgroundClip
            ))
    }

    /// Re-parse a `var()`-containing value after substitution. `None`:
    /// invalid at computed-value time.
    fn substituted(
        &mut self,
        l: L,
        u: &Arc<UnparsedValue>,
    ) -> Option<Result<Specified, CssWideKeyword>> {
        fn pick(r: &ShorthandResult, l: L) -> Option<Result<Specified, CssWideKeyword>> {
            match r.as_ref()? {
                Err(kw) => Some(Err(*kw)),
                Ok(expanded) => match expanded.iter().find(|(k, _)| *k == l)? {
                    (_, Some(v)) => Some(Ok(v.clone())),
                    (_, None) => Some(Err(CssWideKeyword::Initial)),
                },
            }
        }
        let key = (
            Arc::as_ptr(u) as usize,
            Arc::as_ptr(&self.style.custom) as usize,
            self.ctx.quirks,
        );
        let hit = VAR_CACHE.with(|c| {
            c.borrow().get(&key).and_then(|e| {
                (std::ptr::eq(e.unparsed.as_ptr(), Arc::as_ptr(u))
                    && std::ptr::eq(e.custom.as_ptr(), Arc::as_ptr(&self.style.custom)))
                .then(|| pick(&e.result, l))
            })
        });
        if let Some(r) = hit {
            return r;
        }
        let result: ShorthandResult = (|| {
            let tokens = substitute_in_value(&u.tokens, &self.style.custom, &self.budget).ok()?;
            if let Some(kw) = CssWideKeyword::from_values(&tokens) {
                return Some(Err(kw));
            }
            let pctx = ParserContext {
                base_url: u.base_url.clone(),
                quirks: self.ctx.quirks,
                ..ParserContext::default()
            };
            match u.from_shorthand {
                None => {
                    let cx = super::ParseCx::for_longhand(&pctx, l);
                    let mut i = super::input::Input::new(&tokens);
                    let v = super::longhands::parse_longhand(l, &mut i, &cx).ok()?;
                    Some(Ok(vec![(l, Some(v))]))
                }
                Some(sh) => super::parse_value(lookup(sh)?, &tokens, &pctx).map(Ok),
            }
        })();
        let picked = pick(&result, l);
        VAR_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= VAR_CACHE_MAX {
                c.clear();
            }
            c.insert(
                key,
                VarCacheEntry {
                    unparsed: Arc::downgrade(u),
                    custom: Arc::downgrade(&self.style.custom),
                    result,
                },
            );
        });
        picked
    }

    /// Apply a declared value to longhand `l`. `declared` is the longhand
    /// the declaration was for: a logical property's value is parsed with
    /// its own grammar and applied to the physical property it maps to.
    fn apply_declared(&mut self, l: L, declared: L, value: &DeclaredValue) {
        match value {
            DeclaredValue::Value(v) => self.apply_value(l, &v.value),
            DeclaredValue::CssWide(kw) => self.apply_declared_keyword(l, declared, *kw),
            DeclaredValue::WithVariables(u) => match self.substituted(declared, u) {
                Some(Ok(v)) => self.apply_value(l, &v),
                Some(Err(kw)) => self.apply_declared_keyword(l, declared, kw),
                // Invalid at computed-value time: behaves as `unset`.
                None => self.apply_keyword(l, CssWideKeyword::Unset),
            },
        }
    }

    /// A CSS-wide keyword on `declared`, applied to `l`. `inherit` on a
    /// logical property takes the parent's value of that logical property,
    /// which is the parent's physical property for the parent's writing
    /// mode and direction (CSS Logical 1 §4).
    fn apply_declared_keyword(&mut self, l: L, declared: L, kw: CssWideKeyword) {
        if kw == CssWideKeyword::Inherit && self.has_parent && declared.flags() & LG != 0 {
            let pi = &self.parent.inherited;
            let src = to_physical(declared, pi.writing_mode, pi.direction);
            if src != l && self.copy_cross(l, src) {
                self.style.inherits_reset |= !l.inherited();
                return;
            }
        }
        self.apply_keyword(l, kw);
    }

    /// Copy the parent's value of physical longhand `src` into `dst` (both
    /// in the same logical group). False if the pair is not handled.
    fn copy_cross(&mut self, dst: L, src: L) -> bool {
        let p = self.parent;
        let inset_index = |l: L| match l {
            L::Top => Some(0),
            L::Right => Some(1),
            L::Bottom => Some(2),
            L::Left => Some(3),
            _ => None,
        };
        match (
            side_index(dst),
            side_index(src),
            corner_index(dst),
            corner_index(src),
        ) {
            (Some(d), Some(s), _, _) => match (dst, src) {
                (L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft, _) => {
                    let v = p.spacing.margin[s].clone();
                    set!(self.style, spacing, [margin[d]], v);
                }
                (L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft, _) => {
                    let v = p.spacing.padding[s].clone();
                    set!(self.style, spacing, [padding[d]], v);
                }
                (
                    L::BorderTopWidth
                    | L::BorderRightWidth
                    | L::BorderBottomWidth
                    | L::BorderLeftWidth,
                    _,
                ) => {
                    self.border_width[d] = p.border.computed_widths[s];
                }
                (
                    L::BorderTopStyle
                    | L::BorderRightStyle
                    | L::BorderBottomStyle
                    | L::BorderLeftStyle,
                    _,
                ) => {
                    let v = p.border.sides[s].style;
                    set!(self.style, border, [sides[d].style], v);
                }
                _ => {
                    let v = p.border.sides[s].color;
                    set!(self.style, border, [sides[d].color], v);
                }
            },
            (_, _, Some(d), Some(s)) => {
                let v = p.border.radii[s].clone();
                set!(self.style, border, [radii[d]], v);
            }
            _ => match (inset_index(dst), inset_index(src)) {
                (Some(d), Some(s)) => {
                    let v = p.box_.inset[s].clone();
                    set!(self.style, box_, [inset[d]], v);
                }
                _ => return false,
            },
        }
        true
    }

    // ---- fixups ----------------------------------------------------------

    fn finish(&mut self, parent_is_flex_or_grid: bool) {
        // Used border and outline widths: zero when the style is none/hidden;
        // the computed widths are kept apart for `inherit`
        // (Backgrounds 3 §3.3, UI 4 §5.2).
        for k in 0..4 {
            let style = self
                .style
                .border
                .sides
                .get(k)
                .map_or(LineStyle::None, |s| s.style);
            let w = if matches!(style, LineStyle::None | LineStyle::Hidden) {
                0.0
            } else {
                self.border_width[k]
            };
            set!(self.style, border, [sides[k].width], w);
            set!(
                self.style,
                border,
                [computed_widths[k]],
                self.border_width[k]
            );
        }
        let ow = if self.style.border.outline_style == OutlineStyle::None {
            0.0
        } else {
            self.outline_width
        };
        set!(self.style, border, [outline_width], ow);
        set!(
            self.style,
            border,
            [outline_width_computed],
            self.outline_width
        );

        if let Some(bg) = self.bg.take() {
            let n = bg.layer_count();
            let current = &self.style.background.layers;
            // Most elements have one layer equal to the current one
            // (`background: none`, `background: #fff`): compare before
            // allocating.
            let same =
                current.len() == n && (n > 1 || current.first().is_some_and(|l| *l == bg.layer(0)));
            let layers = if same && n > 1 {
                let all = bg.layers_from(0, n);
                if **current == *all { None } else { Some(all) }
            } else if same {
                None
            } else {
                Some(bg.layers_from(0, n))
            };
            if let Some(layers) = layers {
                Arc::make_mut(&mut self.style.background).layers = Arc::from(layers);
            }
        }

        // Individual transforms apply before `transform`, in the order
        // translate, rotate, scale (Transforms 2 §6.4): composed into
        // `transform` (`BoxGroup::transform_property` recovers the
        // property's own functions).
        if self
            .style
            .box_
            .individual_transforms
            .iter()
            .any(|t| !t.is_empty())
        {
            let b = &self.style.box_;
            let mut list: Vec<TransformFunction> = Vec::new();
            for t in &b.individual_transforms {
                list.extend(t.iter().cloned());
            }
            list.extend(b.transform.iter().cloned());
            let v: Arc<[TransformFunction]> = Arc::from(list);
            set!(self.style, box_, [transform], v);
        }

        // Overflow (Overflow 3 §3.1): visible/clip pair with a scrolling
        // value.
        let (ox, oy) = (self.style.box_.overflow_x, self.style.box_.overflow_y);
        let fix = |a: Overflow, other: Overflow| -> Overflow {
            if matches!(other, Overflow::Visible | Overflow::Clip) {
                return a;
            }
            match a {
                Overflow::Visible => Overflow::Auto,
                Overflow::Clip => Overflow::Hidden,
                other => other,
            }
        };
        set!(self.style, box_, [overflow_x], fix(ox, oy));
        set!(self.style, box_, [overflow_y], fix(oy, ox));

        // Display fixups (CSS 2.1 §9.7, Display 3 §2.7).
        let position = self.style.box_.position;
        let abspos = position.is_absolutely_positioned();
        if abspos {
            set!(self.style, box_, [float], Float::None);
        }
        let display = self.style.box_.display;
        let floating = self.style.box_.float != Float::None;
        let blockified = if display.is_none() {
            display
        } else if self.ctx.is_root {
            if display == Display::Contents {
                Display::BLOCK
            } else {
                display.blockified()
            }
        } else if abspos || floating || parent_is_flex_or_grid {
            display.blockified()
        } else {
            display
        };
        set!(self.style, box_, [display], blockified);

        // `align-self`/`justify-self: auto` behave as the parent's
        // `align-items`/`justify-items` (Box Alignment 3 §6.1, §6.2).
        // Resolved here when that is not `normal`; a remaining `auto`
        // behaves as `normal`, and keeping it lets the group stay shared.
        if self.has_parent {
            let items = self.parent.flex_grid.align_items;
            if self.style.flex_grid.align_self == Align::Auto && items != Align::Normal {
                set!(self.style, flex_grid, [align_self], items);
                let safe = self.parent.flex_grid.align_items_safe;
                set!(self.style, flex_grid, [align_self_safe], safe);
                set!(self.style, flex_grid, [align_self_auto], true);
            }
            let items = self.parent.flex_grid.justify_items;
            if self.style.flex_grid.justify_self == Align::Auto && items != Align::Normal {
                set!(self.style, flex_grid, [justify_self], items);
                let safe = self.parent.flex_grid.justify_items_safe;
                set!(self.style, flex_grid, [justify_self_safe], safe);
                set!(self.style, flex_grid, [justify_self_auto], true);
            }
        }
    }
}

fn to_i32(v: f32) -> i32 {
    if v.is_nan() {
        0
    } else {
        v.clamp(i32::MIN as f32, i32::MAX as f32) as i32
    }
}

fn side_index(l: L) -> Option<usize> {
    Some(match l {
        L::MarginTop
        | L::PaddingTop
        | L::BorderTopWidth
        | L::BorderTopStyle
        | L::BorderTopColor => 0,
        L::MarginRight
        | L::PaddingRight
        | L::BorderRightWidth
        | L::BorderRightStyle
        | L::BorderRightColor => 1,
        L::MarginBottom
        | L::PaddingBottom
        | L::BorderBottomWidth
        | L::BorderBottomStyle
        | L::BorderBottomColor => 2,
        L::MarginLeft
        | L::PaddingLeft
        | L::BorderLeftWidth
        | L::BorderLeftStyle
        | L::BorderLeftColor => 3,
        _ => return None,
    })
}

fn corner_index(l: L) -> Option<usize> {
    Some(match l {
        L::BorderTopLeftRadius => 0,
        L::BorderTopRightRadius => 1,
        L::BorderBottomRightRadius => 2,
        L::BorderBottomLeftRadius => 3,
        _ => return None,
    })
}

/// Evaluation phase of a longhand: properties others depend on first.
fn phase(l: L) -> u8 {
    match l {
        L::WritingMode | L::Direction | L::TextOrientation => 0,
        L::ColorScheme | L::FontFamily => 1,
        L::FontSize | L::FontWeight | L::FontStyle | L::FontStretch | L::FontVariantCaps => 2,
        L::LineHeight => 3,
        L::Color => 4,
        _ => 5,
    }
}

// ---------------------------------------------------------------------------
// Cascade: winners and rollback
// ---------------------------------------------------------------------------

/// Which earlier declarations a `revert`/`revert-layer` may roll back to.
#[derive(Clone, Copy, Debug)]
enum Filter {
    /// `revert`: only origins below this one (Cascade 5 §7.3.4).
    BelowOrigin(super::Origin),
    /// `revert-layer`: not this (origin, importance, layer) (§7.3.5).
    NotLayer(super::Origin, bool, u32),
}

impl Filter {
    fn allows(self, d: &ApplicableDeclaration<'_>) -> bool {
        match self {
            Filter::BelowOrigin(o) => d.origin < o,
            Filter::NotLayer(o, imp, layer) => {
                !(d.origin == o && d.important == imp && d.layer == layer)
            }
        }
    }

    fn for_decl(kw: CssWideKeyword, d: &ApplicableDeclaration<'_>) -> Option<Filter> {
        match kw {
            CssWideKeyword::Revert => Some(Filter::BelowOrigin(d.origin)),
            CssWideKeyword::RevertLayer => Some(Filter::NotLayer(d.origin, d.important, d.layer)),
            _ => None,
        }
    }
}

fn revert_keyword(v: &DeclaredValue) -> Option<CssWideKeyword> {
    match v {
        DeclaredValue::CssWide(k @ (CssWideKeyword::Revert | CssWideKeyword::RevertLayer)) => {
            Some(*k)
        }
        _ => None,
    }
}

/// Starting from the `revert`/`revert-layer` declaration at `idx`, find
/// the declaration the cascade rolls back to among those for which
/// `matches` holds. `None`: nothing to roll back to (behaves as `unset`).
fn rollback(
    decls: &[ApplicableDeclaration<'_>],
    idx: usize,
    matches: &dyn Fn(&PropertyDeclaration) -> Option<Option<CssWideKeyword>>,
) -> Option<usize> {
    let first = decls.get(idx)?;
    let mut filters: Vec<Filter> = Vec::new();
    let kw = matches(first.decl).flatten()?;
    filters.push(Filter::for_decl(kw, first)?);
    let mut j = idx;
    while j > 0 {
        j -= 1;
        let Some(d) = decls.get(j) else { break };
        let Some(rk) = matches(d.decl) else { continue };
        if !filters.iter().all(|f| f.allows(d)) {
            continue;
        }
        match rk.and_then(|k| Filter::for_decl(k, d)) {
            Some(f) => {
                if filters.len() > 64 {
                    return None;
                }
                filters.push(f);
            }
            None => return Some(j),
        }
    }
    None
}

/// The seen-set of longhands (bit per `L`).
#[derive(Default)]
struct Seen([u64; 8]);

impl Seen {
    fn insert(&mut self, l: L) -> bool {
        let i = l as usize;
        let (w, b) = (i / 64, i % 64);
        match self.0.get_mut(w) {
            Some(word) => {
                let fresh = *word & (1 << b) == 0;
                *word |= 1 << b;
                fresh
            }
            None => false,
        }
    }
}

pub(crate) fn compute_style(
    decls: &[ApplicableDeclaration<'_>],
    parent: Option<&ComputedStyle>,
    parent_is_flex_or_grid: bool,
    ctx: &ComputeContext<'_>,
) -> ComputedStyle {
    compute_style_tracked(decls, parent, parent_is_flex_or_grid, ctx).0
}

/// [`compute_style`], also telling whether the computed values depend on
/// the viewport size (a viewport-percentage length was resolved, CSS
/// Values 4 §6.1.2): only such styles change when the viewport is resized
/// and no media query changes result.
pub(crate) fn compute_style_tracked(
    decls: &[ApplicableDeclaration<'_>],
    parent: Option<&ComputedStyle>,
    parent_is_flex_or_grid: bool,
    ctx: &ComputeContext<'_>,
) -> (ComputedStyle, bool) {
    let initial = ComputedStyle::initial_ref();
    let style = match parent {
        Some(p) => ComputedStyle::inherit_from(p),
        None => ComputedStyle::initial(),
    };
    let mut c = Computer {
        style,
        parent: parent.unwrap_or(initial),
        has_parent: parent.is_some(),
        ctx,
        font_size_declared: false,
        border_width: [MEDIUM_WIDTH; 4],
        outline_width: MEDIUM_WIDTH,
        bg: None,
        budget: Cell::new(SUBSTITUTION_BUDGET),
        viewport_used: Cell::new(false),
    };

    // 1. Cascaded value per property: the last declaration wins. The few
    // properties others depend on (phases 0-4) are kept apart, sorted by
    // phase, so the common properties are visited once.
    let mut seen = Seen::default();
    let mut early: SmallVec<[(u8, L, usize); 8]> = SmallVec::new();
    let mut winners: SmallVec<[(L, usize); 64]> = SmallVec::new();
    let mut has_logical = false;
    let mut custom_seen: HashMap<&str, ()> = HashMap::new();
    let mut customs: Vec<usize> = Vec::new();
    for (idx, ad) in decls.iter().enumerate().rev() {
        match ad.decl {
            PropertyDeclaration::Longhand { id, .. } => {
                if let Some(l) = L::from_index(id.0)
                    && seen.insert(l)
                {
                    let ph = phase(l);
                    if ph < 5 {
                        let at = early.iter().position(|e| e.0 > ph).unwrap_or(early.len());
                        early.insert(at, (ph, l, idx));
                    } else {
                        has_logical |= l.flags() & LG != 0;
                        winners.push((l, idx));
                    }
                }
            }
            PropertyDeclaration::Custom { name, .. } => {
                if custom_seen.insert(name, ()).is_none() {
                    customs.push(idx);
                }
            }
        }
    }

    // 2. Custom properties.
    if !customs.is_empty() {
        let mut list: Vec<(Arc<str>, CustomDecl)> = Vec::with_capacity(customs.len());
        for &idx in customs.iter().rev() {
            let Some(PropertyDeclaration::Custom { name, .. }) = decls.get(idx).map(|d| d.decl)
            else {
                continue;
            };
            let resolved = resolve_custom(decls, idx, name);
            list.push((Arc::clone(name), resolved));
        }
        let parent_custom = Arc::clone(&c.style.custom);
        if let Some(map) = compute_custom_properties(&list, &parent_custom, &c.budget) {
            c.style.custom = Arc::new(map);
        }
    }

    // 3. Early properties: writing-mode and direction (phase 0), then
    // color-scheme and font-family, the other font properties,
    // line-height and color.
    let mut monospace_checked = false;
    for &(ph, l, idx) in &early {
        if ph > 2 && !monospace_checked {
            c.monospace_fixup();
            monospace_checked = true;
        }
        c.apply_winner(decls, l, idx, None);
    }
    if !monospace_checked {
        c.monospace_fixup();
    }

    // 4. Logical properties map onto their physical slots now that
    // writing-mode and direction are known; the later declaration wins.
    let mapping = if has_logical {
        let wm = c.style.inherited.writing_mode;
        let dir = c.style.inherited.direction;
        let mut merged: SmallVec<[(L, usize); 64]> = SmallVec::new();
        for &(l, idx) in &winners {
            let p = to_physical(l, wm, dir);
            if let Some(slot) = merged.iter_mut().find(|(q, _)| *q == p) {
                if idx > slot.1 {
                    slot.1 = idx;
                }
            } else {
                merged.push((p, idx));
            }
        }
        winners = merged;
        Some((wm, dir))
    } else {
        None
    };

    // 5. Everything else.
    for &(l, idx) in &winners {
        c.apply_winner(decls, l, idx, mapping);
    }

    c.finish(parent_is_flex_or_grid);
    let viewport = c.viewport_used.get();
    (c.style, viewport)
}

impl Computer<'_> {
    /// When `font-size` was not declared, a keyword-derived inherited size
    /// follows a change of family to or from the 13px monospace default.
    fn monospace_fixup(&mut self) {
        if self.font_size_declared {
            return;
        }
        let fam_mono = is_monospace(&self.style.font.family);
        if fam_mono != is_monospace(&self.parent.font.family)
            && let Some((k, f)) = self.parent.font.keyword_size
        {
            let size = keyword_size(k, medium_for(&self.style.font.family)) * f;
            self.set_font_size(size, Some((k, f)));
        }
    }

    fn apply_winner(
        &mut self,
        decls: &[ApplicableDeclaration<'_>],
        l: L,
        idx: usize,
        mapping: Option<(WritingMode, Direction)>,
    ) {
        let Some(PropertyDeclaration::Longhand { id, value }) = decls.get(idx).map(|d| d.decl)
        else {
            return;
        };
        if revert_keyword(value).is_none() {
            self.apply_declared(l, L::from_index(id.0).unwrap_or(l), value);
            return;
        }
        let same_property = |d: &PropertyDeclaration| -> Option<Option<CssWideKeyword>> {
            let PropertyDeclaration::Longhand { id, value } = d else {
                return None;
            };
            let dl = L::from_index(id.0)?;
            let dl = match mapping {
                Some((wm, dir)) => to_physical(dl, wm, dir),
                None => dl,
            };
            (dl == l).then(|| revert_keyword(value))
        };
        match rollback(decls, idx, &same_property) {
            Some(j) => {
                if let Some(PropertyDeclaration::Longhand { id, value }) =
                    decls.get(j).map(|d| d.decl)
                {
                    self.apply_declared(l, L::from_index(id.0).unwrap_or(l), value);
                }
            }
            None => self.apply_keyword(l, CssWideKeyword::Unset),
        }
    }
}

/// A custom property's cascaded value, with `revert`/`revert-layer`
/// rolled back.
fn resolve_custom(decls: &[ApplicableDeclaration<'_>], idx: usize, name: &Arc<str>) -> CustomDecl {
    let custom_kw = |d: &PropertyDeclaration| -> Option<Option<CssWideKeyword>> {
        match d {
            PropertyDeclaration::Custom {
                name: n, keyword, ..
            } if n == name => Some(match keyword {
                Some(k @ (CssWideKeyword::Revert | CssWideKeyword::RevertLayer)) => Some(*k),
                _ => None,
            }),
            _ => None,
        }
    };
    let mut j = idx;
    if decls
        .get(idx)
        .and_then(|d| custom_kw(d.decl))
        .flatten()
        .is_some()
    {
        match rollback(decls, idx, &custom_kw) {
            Some(k) => j = k,
            None => return CustomDecl::Inherit,
        }
    }
    match decls.get(j).map(|d| d.decl) {
        Some(PropertyDeclaration::Custom { value: Some(v), .. }) => {
            CustomDecl::Tokens(Arc::clone(v))
        }
        Some(PropertyDeclaration::Custom {
            keyword: Some(CssWideKeyword::Initial),
            ..
        }) => CustomDecl::Initial,
        _ => CustomDecl::Inherit,
    }
}
