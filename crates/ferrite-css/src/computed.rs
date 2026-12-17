//! `ComputedStyle`: the computed values of every supported property for one
//! element or pseudo-element. This is the contract between the style system
//! and layout/paint.
//!
//! Properties are grouped into `Arc`-shared structs, split into inherited and
//! reset (non-inherited) groups, in the manner of Gecko's style structs.
//! Inheriting is a handful of `Arc` clones. Sibling elements with identical
//! styles share groups. Mutation during the cascade goes through
//! `Arc::make_mut`.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use ferrite_gfx::{Color, FamilyName, FontStretch, FontStyle, FontWeight, GenericFamily};

use crate::values::*;

/// `quotes` pairs (open, close) per nesting level.
pub type Quotes = Arc<[(Arc<str>, Arc<str>)]>;

/// `grid-template-areas`: rows of cell names (`None` = `.`).
pub type GridTemplateAreas = Arc<[Vec<Option<Arc<str>>>]>;

/// Pseudo-elements that generate boxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    Placeholder,
    Selection,
}

// ---------------------------------------------------------------------------
// Inherited groups
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontVariantCaps {
    #[default]
    Normal,
    SmallCaps,
}

/// Font properties (inherited).
#[derive(Clone, Debug, PartialEq)]
pub struct FontGroup {
    pub family: Arc<[FamilyName]>,
    /// Computed `font-size` in px.
    pub size: f32,
    pub weight: FontWeight,
    pub style: FontStyle,
    pub stretch: FontStretch,
    pub variant_caps: FontVariantCaps,
    pub line_height: LineHeight,
    /// When the size came from an absolute-size keyword (possibly scaled
    /// by `em`/`%`/`larger`/`smaller` since): the keyword (0 = xx-small …
    /// 7 = xxx-large) and the factor. Lets a change of family to
    /// `monospace` recompute the size against the 13px monospace default
    /// (CSS Fonts 4 §2.5, as browsers do).
    pub(crate) keyword_size: Option<(u8, f32)>,
}

impl Default for FontGroup {
    fn default() -> Self {
        Self {
            family: Arc::from(vec![FamilyName::Generic(GenericFamily::Serif)]),
            size: 16.0,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
            stretch: FontStretch::NORMAL,
            variant_caps: FontVariantCaps::Normal,
            line_height: LineHeight::Normal,
            keyword_size: Some((3, 1.0)),
        }
    }
}

impl FontGroup {
    pub fn descriptor(&self) -> ferrite_gfx::FontDescriptor {
        ferrite_gfx::FontDescriptor {
            families: self.family.to_vec(),
            weight: self.weight,
            style: self.style,
            stretch: self.stretch,
        }
    }
}

/// Inherited text, visibility, list, table and UI properties.
#[derive(Clone, Debug, PartialEq)]
pub struct InheritedGroup {
    /// Computed `color` (always absolute).
    pub color: Color,
    pub white_space_collapse: WhiteSpaceCollapse,
    pub text_wrap_mode: TextWrapMode,
    pub text_align: TextAlign,
    pub text_align_last: TextAlign,
    pub text_indent: LengthPercentage,
    pub text_transform: TextTransform,
    /// `None` = `normal`; otherwise px. Percentages (CSS Text 4 §8.2:
    /// relative to the used font-size) are resolved against this element's
    /// font size when computed, so an inherited percentage keeps the
    /// ancestor's px value.
    pub letter_spacing: Option<f32>,
    /// Extra word spacing (`normal` = 0). Percentages are of the used
    /// font-size (CSS Text 4 §8.1), not of the space width.
    pub word_spacing: LengthPercentage,
    pub tab_size: f32,
    pub direction: Direction,
    pub writing_mode: WritingMode,
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub text_shadow: Arc<[Shadow]>,
    pub visibility: Visibility,
    pub cursor: Cursor,
    pub pointer_events: PointerEvents,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    pub list_style_image: Option<ImageValue>,
    /// `quotes`: `None` = `auto`.
    pub quotes: Option<Quotes>,
    pub border_collapse: BorderCollapse,
    /// `border-spacing` (horizontal, vertical) px.
    pub border_spacing: (f32, f32),
    pub caption_side: CaptionSide,
    pub empty_cells: EmptyCells,
    pub image_rendering: ImageRenderingValue,
    /// `-webkit-text-fill-color`-free world: caret color resolves to `color` when `None`.
    pub caret_color: Option<ColorValue>,
    pub accent_color: Option<ColorValue>,
    /// `color-scheme` (CSS Color Adjust 1).
    pub color_scheme: ColorScheme,
    /// `tab-size` given as a `<length>` (px); `tab_size` (a number of
    /// spaces) applies when this is `None`.
    pub tab_size_length: Option<f32>,
    // --- Milestone 3 paint properties (CSS Text Decoration 4) ---
    /// `text-underline-offset` (§2.4): `None` = `auto`. Percentages stay
    /// percentages (of 1em of the decorating box) when inherited.
    pub text_underline_offset: Option<LengthPercentage>,
    /// `text-underline-position` (§2.6).
    pub text_underline_position: TextUnderlinePosition,
    /// `text-decoration-skip-ink` (§2.5).
    pub text_decoration_skip_ink: TextDecorationSkipInk,
}

impl Default for InheritedGroup {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            white_space_collapse: WhiteSpaceCollapse::Collapse,
            text_wrap_mode: TextWrapMode::Wrap,
            text_align: TextAlign::Start,
            text_align_last: TextAlign::Auto,
            text_indent: LengthPercentage::ZERO,
            text_transform: TextTransform::None,
            letter_spacing: None,
            word_spacing: LengthPercentage::ZERO,
            tab_size: 8.0,
            direction: Direction::Ltr,
            writing_mode: WritingMode::HorizontalTb,
            word_break: WordBreak::Normal,
            overflow_wrap: OverflowWrap::Normal,
            text_shadow: Arc::from(Vec::new()),
            visibility: Visibility::Visible,
            cursor: Cursor::Auto,
            pointer_events: PointerEvents::Auto,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            list_style_image: None,
            quotes: None,
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            caption_side: CaptionSide::Top,
            empty_cells: EmptyCells::Show,
            image_rendering: ImageRenderingValue::Auto,
            caret_color: None,
            accent_color: None,
            color_scheme: ColorScheme::default(),
            tab_size_length: None,
            text_underline_offset: None,
            text_underline_position: TextUnderlinePosition::default(),
            text_decoration_skip_ink: TextDecorationSkipInk::Auto,
        }
    }
}

// ---------------------------------------------------------------------------
// Reset groups
// ---------------------------------------------------------------------------

/// Box model, positioning, sizing, overflow and effects.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxGroup {
    /// Computed `display`, after blockification / root and float/abspos fixups.
    pub display: Display,
    /// `display` as specified before blockification (for the static position of abspos boxes).
    pub original_display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    /// `top`, `right`, `bottom`, `left`.
    pub inset: [LengthPercentageOrAuto; 4],
    pub z_index: ZIndex,
    pub width: Size,
    pub height: Size,
    pub min_width: Size,
    pub min_height: Size,
    pub max_width: MaxSize,
    pub max_height: MaxSize,
    pub box_sizing: BoxSizing,
    pub aspect_ratio: Option<(f32, f32)>,
    /// `aspect-ratio: auto && <ratio>`.
    pub aspect_ratio_auto: bool,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub vertical_align: VerticalAlign,
    pub opacity: f32,
    pub transform: Arc<[TransformFunction]>,
    /// `transform-origin` (x, y); z ignored.
    pub transform_origin: (LengthPercentage, LengthPercentage),
    pub mix_blend_mode: BlendModeValue,
    pub isolation_isolate: bool,
    pub filter: Arc<[FilterFunction]>,
    pub object_fit: ObjectFit,
    pub object_position: PositionValue,
    pub user_select: UserSelect,
    /// `contain: paint` / `layout` bits relevant to stacking & layout boundaries.
    pub contain_paint: bool,
    pub contain_layout: bool,
    /// `appearance` / `-webkit-appearance` (CSS UI 4 §7.1).
    pub appearance: Appearance,
    /// `mask-image` layers that are not `none` (CSS Masking 1 §7.1). Masks
    /// are not rendered yet (compat-logged); a non-empty list tells paint
    /// that the element's painting was meant to be shaped by a mask (icon
    /// fonts' replacements draw `background-color: currentcolor` through an
    /// SVG mask).
    pub mask_image: Arc<[ImageValue]>,
    // --- Milestone 3 paint properties ---
    /// `clip` (CSS 2.1 §11.1.2): `None` = `auto`. Applies only to
    /// absolutely positioned boxes.
    pub clip: Option<ClipRect>,
    /// `clip-path` (CSS Masking 1 §5.1).
    pub clip_path: ClipPathValue,
    /// `box-decoration-break` (CSS Fragmentation 3 §5.4).
    pub box_decoration_break: BoxDecorationBreak,
    /// The individual transform properties `translate`, `rotate` and
    /// `scale` (CSS Transforms 2 §6), each computed to transform functions
    /// (empty = `none`). [`BoxGroup::transform`] already holds them,
    /// composed before the `transform` property's functions; these keep
    /// the separate values for inheritance.
    pub individual_transforms: [Arc<[TransformFunction]>; 3],
}

impl BoxGroup {
    /// The `transform` property's own functions: [`BoxGroup::transform`]
    /// without the composed individual transforms in front.
    pub fn transform_property(&self) -> &[TransformFunction] {
        let n: usize = self.individual_transforms.iter().map(|t| t.len()).sum();
        self.transform.get(n..).unwrap_or(&[])
    }
}

impl Default for BoxGroup {
    fn default() -> Self {
        Self {
            display: Display::INLINE,
            original_display: Display::INLINE,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            inset: [
                LengthPercentageOrAuto::Auto,
                LengthPercentageOrAuto::Auto,
                LengthPercentageOrAuto::Auto,
                LengthPercentageOrAuto::Auto,
            ],
            z_index: ZIndex::Auto,
            width: Size::Auto,
            height: Size::Auto,
            min_width: Size::Auto,
            min_height: Size::Auto,
            max_width: MaxSize::None,
            max_height: MaxSize::None,
            box_sizing: BoxSizing::ContentBox,
            aspect_ratio: None,
            aspect_ratio_auto: true,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            vertical_align: VerticalAlign::Baseline,
            opacity: 1.0,
            transform: Arc::from(Vec::new()),
            transform_origin: (
                LengthPercentage::Percent(50.0),
                LengthPercentage::Percent(50.0),
            ),
            mix_blend_mode: BlendModeValue::Normal,
            isolation_isolate: false,
            filter: Arc::from(Vec::new()),
            object_fit: ObjectFit::Fill,
            object_position: PositionValue::center(),
            user_select: UserSelect::Auto,
            contain_paint: false,
            contain_layout: false,
            appearance: Appearance::Auto,
            mask_image: Arc::from(Vec::new()),
            clip: None,
            clip_path: ClipPathValue::None,
            box_decoration_break: BoxDecorationBreak::Slice,
            individual_transforms: [
                Arc::from(Vec::new()),
                Arc::from(Vec::new()),
                Arc::from(Vec::new()),
            ],
        }
    }
}

/// Margins and padding: `[top, right, bottom, left]`.
#[derive(Clone, Debug, PartialEq)]
pub struct SpacingGroup {
    pub margin: [LengthPercentageOrAuto; 4],
    pub padding: [LengthPercentage; 4],
}

impl Default for SpacingGroup {
    fn default() -> Self {
        Self {
            margin: [
                LengthPercentageOrAuto::zero(),
                LengthPercentageOrAuto::zero(),
                LengthPercentageOrAuto::zero(),
                LengthPercentageOrAuto::zero(),
            ],
            padding: [
                LengthPercentage::ZERO,
                LengthPercentage::ZERO,
                LengthPercentage::ZERO,
                LengthPercentage::ZERO,
            ],
        }
    }
}

/// Borders, radii, outline and box shadows.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderGroup {
    /// `[top, right, bottom, left]`.
    pub sides: [BorderSide; 4],
    /// `[top-left, top-right, bottom-right, bottom-left]`.
    pub radii: [CornerRadius; 4],
    pub outline_width: f32,
    pub outline_style: OutlineStyle,
    pub outline_color: ColorValue,
    pub outline_offset: f32,
    pub box_shadow: Arc<[Shadow]>,
    /// `border-image-*` (CSS Backgrounds 3 §4).
    pub border_image: BorderImage,
    /// The computed `border-*-width`s (`[top, right, bottom, left]`):
    /// unlike [`BorderSide::width`], which holds the used width (0 when the
    /// side's style is `none` or `hidden`), not zeroed by the style (CSS
    /// Backgrounds 3 §3.3: "the *used* width is 0"). Inherited by
    /// `border-width: inherit`.
    pub computed_widths: [f32; 4],
    /// The computed `outline-width`, likewise not zeroed by `outline-style:
    /// none` (`outline_width` is the used width).
    pub outline_width_computed: f32,
}

impl Default for BorderGroup {
    fn default() -> Self {
        Self {
            sides: Default::default(),
            radii: Default::default(),
            outline_width: 0.0,
            outline_style: OutlineStyle::default(),
            outline_color: ColorValue::default(),
            outline_offset: 0.0,
            box_shadow: Arc::from(Vec::new()),
            border_image: BorderImage::default(),
            // `medium` (Backgrounds 3 §3.2).
            computed_widths: [3.0; 4],
            outline_width_computed: 3.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundGroup {
    pub color: ColorValue,
    /// Top-most layer first; always at least one layer.
    pub layers: Arc<[BackgroundLayer]>,
}

impl Default for BackgroundGroup {
    fn default() -> Self {
        Self {
            color: ColorValue::Rgba(Color::TRANSPARENT),
            layers: Arc::from(vec![BackgroundLayer::default()]),
        }
    }
}

/// Non-inherited text properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextResetGroup {
    pub text_decoration_line: TextDecorationLine,
    pub text_decoration_style: TextDecorationStyle,
    pub text_decoration_color: ColorValue,
    /// `None` = `auto`.
    pub text_decoration_thickness: Option<LengthPercentage>,
    pub unicode_bidi: UnicodeBidi,
    pub text_overflow: TextOverflow,
}

/// Flexbox, grid and box-alignment properties.
#[derive(Clone, Debug, PartialEq)]
pub struct FlexGridGroup {
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    /// `auto` = `Size::Auto`; `content` = `Size::MaxContent`.
    pub flex_basis: Size,
    /// `flex_basis` is the keyword `content` and not `max-content`, which
    /// lay out the same but are not the same value.
    pub flex_basis_content: bool,
    pub order: i32,
    pub justify_content: Align,
    pub align_content: Align,
    pub align_items: Align,
    pub align_self: Align,
    pub justify_items: Align,
    pub justify_self: Align,
    pub row_gap: Gap,
    pub column_gap: Gap,
    pub grid_template_rows: GridTemplate,
    pub grid_template_columns: GridTemplate,
    /// `grid-template-areas`: rows of cell names (`None` = `.`).
    pub grid_template_areas: Option<GridTemplateAreas>,
    pub grid_auto_rows: Arc<[TrackSize]>,
    pub grid_auto_columns: Arc<[TrackSize]>,
    pub grid_auto_flow: GridAutoFlow,
    pub grid_row_start: GridLine,
    pub grid_row_end: GridLine,
    pub grid_column_start: GridLine,
    pub grid_column_end: GridLine,
    /// The `safe` overflow position (Box Alignment 3 §4.4) was given with
    /// `justify-content` / `align-content` / `align-items` / `align-self`
    /// (`unsafe` and no keyword are `false`).
    pub justify_content_safe: bool,
    pub align_content_safe: bool,
    pub align_items_safe: bool,
    pub align_self_safe: bool,
    /// The same for `justify-items` / `justify-self` (a `justify-self:
    /// auto` resolved from the parent's `justify-items` takes its flag).
    pub justify_items_safe: bool,
    pub justify_self_safe: bool,
    /// `align-self` / `justify-self` are `auto`, which the style system
    /// replaces by the parent's `align-items` / `justify-items` for layout:
    /// the computed value is still `auto` (Box Alignment 3 §6.1, §6.2), and
    /// that is what `getComputedStyle()` reports.
    pub align_self_auto: bool,
    pub justify_self_auto: bool,
}

impl Default for FlexGridGroup {
    fn default() -> Self {
        let auto_track = Arc::from(vec![TrackSize::Breadth(TrackBreadth::Auto)]);
        Self {
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Size::Auto,
            flex_basis_content: false,
            order: 0,
            justify_content: Align::Normal,
            align_content: Align::Normal,
            align_items: Align::Normal,
            align_self: Align::Auto,
            justify_items: Align::Normal,
            justify_self: Align::Auto,
            row_gap: Gap::Normal,
            column_gap: Gap::Normal,
            grid_template_rows: GridTemplate::None,
            grid_template_columns: GridTemplate::None,
            grid_template_areas: None,
            grid_auto_rows: Arc::clone(&auto_track),
            grid_auto_columns: auto_track,
            grid_auto_flow: GridAutoFlow::default(),
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            justify_content_safe: false,
            align_content_safe: false,
            align_items_safe: false,
            align_self_safe: false,
            justify_items_safe: false,
            justify_self_safe: false,
            align_self_auto: false,
            justify_self_auto: false,
        }
    }
}

/// Generated content, counters and table layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentGroup {
    pub content: Content,
    pub counter_reset: Arc<[CounterChange]>,
    /// The `reversed()` entries of `counter-reset` (also in
    /// `counter_reset`).
    pub counter_reset_reversed: Arc<[ReversedCounterReset]>,
    pub counter_increment: Arc<[CounterChange]>,
    pub counter_set: Arc<[CounterChange]>,
    pub table_layout: TableLayout,
}

/// Custom properties (`--*`), inherited, stored as their token-stream text
/// after `var()` substitution (CSS Variables 1 §3).
pub type CustomProperties = BTreeMap<Arc<str>, Arc<str>>;

/// All computed values for one element / pseudo-element.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    // inherited
    pub font: Arc<FontGroup>,
    pub inherited: Arc<InheritedGroup>,
    pub custom: Arc<CustomProperties>,
    // reset
    pub box_: Arc<BoxGroup>,
    pub spacing: Arc<SpacingGroup>,
    pub border: Arc<BorderGroup>,
    pub background: Arc<BackgroundGroup>,
    pub text_reset: Arc<TextResetGroup>,
    pub flex_grid: Arc<FlexGridGroup>,
    pub content: Arc<ContentGroup>,
    /// Which pseudo-element this style is for (`None` for elements).
    pub pseudo: Option<PseudoElement>,
    /// A non-inherited property took the parent's value through `inherit`
    /// (Cascade 4 §7.3.1), so this style must be recomputed when the
    /// parent's non-inherited values change. Not a computed value.
    pub inherits_reset: bool,
}

static INITIAL: LazyLock<ComputedStyle> = LazyLock::new(|| ComputedStyle {
    font: Arc::new(FontGroup::default()),
    inherited: Arc::new(InheritedGroup::default()),
    custom: Arc::new(CustomProperties::new()),
    box_: Arc::new(BoxGroup::default()),
    spacing: Arc::new(SpacingGroup::default()),
    border: Arc::new(BorderGroup::default()),
    background: Arc::new(BackgroundGroup::default()),
    text_reset: Arc::new(TextResetGroup::default()),
    flex_grid: Arc::new(FlexGridGroup::default()),
    content: Arc::new(ContentGroup::default()),
    pseudo: None,
    inherits_reset: false,
});

impl Default for ComputedStyle {
    fn default() -> Self {
        Self::initial()
    }
}

impl ComputedStyle {
    /// Initial values of every property (shared groups; cheap).
    pub fn initial() -> Self {
        INITIAL.clone()
    }

    /// The shared initial style, without cloning.
    pub(crate) fn initial_ref() -> &'static ComputedStyle {
        &INITIAL
    }

    /// Start a child's style: inherited groups shared with the parent, reset
    /// groups at their initial values.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        let init = &*INITIAL;
        Self {
            font: Arc::clone(&parent.font),
            inherited: Arc::clone(&parent.inherited),
            custom: Arc::clone(&parent.custom),
            box_: Arc::clone(&init.box_),
            spacing: Arc::clone(&init.spacing),
            border: Arc::clone(&init.border),
            background: Arc::clone(&init.background),
            text_reset: Arc::clone(&init.text_reset),
            flex_grid: Arc::clone(&init.flex_grid),
            content: Arc::clone(&init.content),
            pseudo: None,
            inherits_reset: false,
        }
    }

    /// Style for an anonymous box (CSS 2.1 §9.2.1.1): inherits from `parent`,
    /// with the given display.
    pub fn anonymous(parent: &ComputedStyle, display: Display) -> Self {
        let mut s = Self::inherit_from(parent);
        let b = Arc::make_mut(&mut s.box_);
        b.display = display;
        b.original_display = display;
        s
    }

    // ---- convenience accessors used by layout and paint ----

    #[inline]
    pub fn display(&self) -> Display {
        self.box_.display
    }
    #[inline]
    pub fn position(&self) -> Position {
        self.box_.position
    }
    #[inline]
    pub fn color(&self) -> Color {
        self.inherited.color
    }
    #[inline]
    pub fn font_size(&self) -> f32 {
        self.font.size
    }
    pub fn is_floating(&self) -> bool {
        self.box_.float != Float::None && !self.box_.position.is_absolutely_positioned()
    }
    pub fn is_out_of_flow(&self) -> bool {
        self.is_floating() || self.box_.position.is_absolutely_positioned()
    }
    /// True when this element creates a stacking context (CSS 2.1 §9.9.1 +
    /// modern triggers: opacity, transform (and the individual transform
    /// properties), filter, isolation, mix-blend-mode, position
    /// fixed/sticky, contain: paint, mask-image, clip-path (CSS Masking 1
    /// §5.1)).
    pub fn creates_stacking_context(&self) -> bool {
        let b = &self.box_;
        (b.position != Position::Static && b.z_index != ZIndex::Auto)
            || matches!(b.position, Position::Fixed | Position::Sticky)
            || b.opacity < 1.0
            || !b.transform.is_empty()
            || !b.filter.is_empty()
            || b.isolation_isolate
            || b.mix_blend_mode != BlendModeValue::Normal
            || b.contain_paint
            || !b.mask_image.is_empty()
            || b.clip_path != ClipPathValue::None
    }
    /// The border color of a side with `currentcolor` resolved.
    pub fn border_color(&self, side: usize) -> Color {
        self.border
            .sides
            .get(side)
            .map(|s| s.color.resolve(self.inherited.color))
            .unwrap_or(self.inherited.color)
    }
    pub fn background_color(&self) -> Color {
        self.background.color.resolve(self.inherited.color)
    }

    /// The quotation marks `open-quote`/`close-quote` use at nesting
    /// `depth` (CSS Generated Content 3 §4.1, §4.2): the pair of the
    /// `quotes` list at that depth (its last pair beyond the end), or for
    /// `quotes: auto` the marks of `lang`, the element's content language
    /// ([`crate::matching::element_language`]; see [`crate::quotes`]).
    /// `None` for `quotes: none`.
    pub fn quote_pair(&self, lang: &str, depth: usize) -> Option<(&str, &str)> {
        match &self.inherited.quotes {
            Some(q) => q.get(depth).or_else(|| q.last()).map(|(o, c)| (&**o, &**c)),
            None => {
                let marks = crate::quotes::auto_quotes(lang);
                marks.get(depth.min(1)).map(|&(o, c)| (o, c))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inheritance_shares_groups() {
        let mut parent = ComputedStyle::initial();
        Arc::make_mut(&mut parent.inherited).color = Color::WHITE;
        Arc::make_mut(&mut parent.box_).display = Display::BLOCK;
        let child = ComputedStyle::inherit_from(&parent);
        assert!(Arc::ptr_eq(&child.inherited, &parent.inherited));
        assert_eq!(child.color(), Color::WHITE);
        assert_eq!(child.display(), Display::INLINE, "display is not inherited");
    }

    #[test]
    fn blockify() {
        assert_eq!(Display::INLINE.blockified(), Display::BLOCK);
        assert_eq!(Display::INLINE_BLOCK.blockified(), Display::BLOCK);
        let inline_flex = Display::Normal {
            outside: DisplayOutside::Inline,
            inside: DisplayInside::Flex,
            list_item: false,
        };
        assert_eq!(
            inline_flex.blockified(),
            Display::Normal {
                outside: DisplayOutside::Block,
                inside: DisplayInside::Flex,
                list_item: false
            }
        );
    }

    #[test]
    fn calc_eval() {
        let e = CalcExpr::Clamp(
            Box::new(CalcExpr::Px(10.0)),
            Box::new(CalcExpr::Sum(vec![
                CalcExpr::Percent(50.0),
                CalcExpr::Px(-5.0),
            ])),
            Box::new(CalcExpr::Px(100.0)),
        );
        assert_eq!(e.eval(100.0), 45.0);
        assert_eq!(e.eval(10.0), 10.0);
        assert_eq!(e.eval(1000.0), 100.0);
    }
}
