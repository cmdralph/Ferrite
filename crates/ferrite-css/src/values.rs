//! Computed-value types (CSS Values & Units 4 and the property specs).
//!
//! These are the values *after* cascade and computation (CSS Cascade 5 §4.4):
//! absolute lengths are CSS px, font-relative and viewport units are already
//! resolved, but percentages stay percentages until layout supplies a basis.

use std::sync::Arc;

use ferrite_gfx::Color;

/// A `calc()` / `min()` / `max()` / `clamp()` expression that still contains
/// percentages (CSS Values 4 §10). Pure-length expressions are folded to
/// [`LengthPercentage::Px`] at computed-value time.
#[derive(Clone, Debug, PartialEq)]
pub enum CalcExpr {
    Px(f32),
    /// Percentage, 0–100 scale.
    Percent(f32),
    Sum(Vec<CalcExpr>),
    Product(Box<CalcExpr>, f32),
    Min(Vec<CalcExpr>),
    Max(Vec<CalcExpr>),
    Clamp(Box<CalcExpr>, Box<CalcExpr>, Box<CalcExpr>),
    /// Any other math function of CSS Values 4 §10 whose arguments still
    /// contain percentages (`abs(50% - 10px)`, `round(...)`, products of
    /// two percentage-dependent factors, ...). Angles inside are already
    /// converted so that trigonometric arguments are radians.
    Math(MathFunction, Vec<CalcExpr>),
}

/// `round()` strategies (CSS Values 4 §10.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoundingStrategy {
    Nearest,
    Up,
    Down,
    ToZero,
}

/// Operations of [`CalcExpr::Math`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathFunction {
    /// Product of all arguments.
    Mul,
    /// First argument divided by the second.
    Div,
    Round(RoundingStrategy),
    Mod,
    Rem,
    Abs,
    Sign,
    Hypot,
    Sin,
    Cos,
    Tan,
    /// Inverse trigonometric functions return radians.
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Sqrt,
    /// `log(value)` or `log(value, base)`.
    Log,
    Exp,
}

impl MathFunction {
    /// Evaluate with the arguments evaluated against `basis`.
    fn eval(self, args: &[CalcExpr], basis: f32) -> f32 {
        use crate::properties::numeric::{math_mod, math_rem, math_round, math_sign};
        let arg =
            |i: usize, default: f64| args.get(i).map_or(default, |e| f64::from(e.eval(basis)));
        let a = arg(0, 0.0);
        let b = || arg(1, 1.0);
        let v = match self {
            MathFunction::Mul => args.iter().map(|e| f64::from(e.eval(basis))).product(),
            MathFunction::Div => a / b(),
            MathFunction::Round(s) => math_round(s, a, b()),
            MathFunction::Mod => math_mod(a, b()),
            MathFunction::Rem => math_rem(a, b()),
            MathFunction::Abs => a.abs(),
            MathFunction::Sign => math_sign(a),
            MathFunction::Hypot => args
                .iter()
                .map(|e| f64::from(e.eval(basis)).powi(2))
                .sum::<f64>()
                .sqrt(),
            MathFunction::Sin => a.sin(),
            MathFunction::Cos => a.cos(),
            MathFunction::Tan => a.tan(),
            MathFunction::Asin => a.asin(),
            MathFunction::Acos => a.acos(),
            MathFunction::Atan => a.atan(),
            MathFunction::Atan2 => a.atan2(b()),
            MathFunction::Pow => a.powf(b()),
            MathFunction::Sqrt => a.sqrt(),
            MathFunction::Log => {
                if args.len() > 1 {
                    a.ln() / b().ln()
                } else {
                    a.ln()
                }
            }
            MathFunction::Exp => a.exp(),
        };
        v as f32
    }
}

impl CalcExpr {
    /// Evaluate against a percentage basis (px). Non-finite results become 0.
    pub fn eval(&self, basis: f32) -> f32 {
        let v = match self {
            CalcExpr::Px(v) => *v,
            CalcExpr::Percent(p) => basis * p / 100.0,
            CalcExpr::Sum(items) => items.iter().map(|e| e.eval(basis)).sum(),
            CalcExpr::Product(e, k) => e.eval(basis) * k,
            CalcExpr::Min(items) => items
                .iter()
                .map(|e| e.eval(basis))
                .fold(f32::INFINITY, f32::min),
            CalcExpr::Max(items) => items
                .iter()
                .map(|e| e.eval(basis))
                .fold(f32::NEG_INFINITY, f32::max),
            // clamp(MIN, VAL, MAX) = max(MIN, min(VAL, MAX)) (CSS Values 4 §10.2).
            CalcExpr::Clamp(min, val, max) => {
                let (lo, v, hi) = (min.eval(basis), val.eval(basis), max.eval(basis));
                lo.max(v.min(hi))
            }
            CalcExpr::Math(f, args) => f.eval(args, basis),
        };
        if v.is_finite() { v } else { 0.0 }
    }
}

/// `<length-percentage>` computed value.
#[derive(Clone, Debug, PartialEq)]
pub enum LengthPercentage {
    Px(f32),
    /// 0–100 scale.
    Percent(f32),
    Calc(Arc<CalcExpr>),
}

impl Default for LengthPercentage {
    fn default() -> Self {
        LengthPercentage::Px(0.0)
    }
}

impl LengthPercentage {
    pub const ZERO: LengthPercentage = LengthPercentage::Px(0.0);

    /// Resolve against `basis` (px).
    pub fn resolve(&self, basis: f32) -> f32 {
        match self {
            LengthPercentage::Px(v) => *v,
            LengthPercentage::Percent(p) => basis * p / 100.0,
            LengthPercentage::Calc(c) => c.eval(basis),
        }
    }

    /// Resolve when the basis may be indefinite: percentages (and calc with
    /// percentages) resolve to `None` without a basis.
    pub fn resolve_opt(&self, basis: Option<f32>) -> Option<f32> {
        match (self, basis) {
            (LengthPercentage::Px(v), _) => Some(*v),
            (_, Some(b)) => Some(self.resolve(b)),
            (_, None) => None,
        }
    }

    pub fn has_percentage(&self) -> bool {
        !matches!(self, LengthPercentage::Px(_))
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, LengthPercentage::Px(v) | LengthPercentage::Percent(v) if *v == 0.0)
    }
}

/// `width` / `height` / `min-*` / `flex-basis`-style sizes (CSS Sizing 3).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Size {
    #[default]
    Auto,
    Length(LengthPercentage),
    MinContent,
    MaxContent,
    FitContent(Option<LengthPercentage>),
    /// `stretch` (CSS Sizing 4 §3.1; also `-webkit-fill-available` and
    /// `-moz-available`): fill the containing block minus margins.
    Stretch,
}

/// `max-width` / `max-height`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MaxSize {
    #[default]
    None,
    Length(LengthPercentage),
    MinContent,
    MaxContent,
    FitContent(Option<LengthPercentage>),
    /// `stretch` (CSS Sizing 4 §3.1).
    Stretch,
}

/// Margins and insets (`top`/`right`/`bottom`/`left`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LengthPercentageOrAuto {
    #[default]
    Auto,
    Length(LengthPercentage),
}

impl LengthPercentageOrAuto {
    pub fn zero() -> Self {
        LengthPercentageOrAuto::Length(LengthPercentage::ZERO)
    }
    pub fn is_auto(&self) -> bool {
        matches!(self, LengthPercentageOrAuto::Auto)
    }
}

/// `<color>` computed value: `currentcolor` stays symbolic so inheritance works
/// (CSS Color 4 §6.4); everything else is an absolute sRGB color.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ColorValue {
    Rgba(Color),
    #[default]
    CurrentColor,
}

impl ColorValue {
    pub fn resolve(&self, current: Color) -> Color {
        match self {
            ColorValue::Rgba(c) => *c,
            ColorValue::CurrentColor => current,
        }
    }
}

// ---------------------------------------------------------------------------
// Display (CSS Display 3)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplayOutside {
    Block,
    Inline,
    RunIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplayInside {
    Flow,
    FlowRoot,
    Table,
    Flex,
    Grid,
    Ruby,
}

/// Layout-internal display types (CSS Display 3 §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DisplayInternal {
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    TableColumnGroup,
    TableColumn,
    TableCaption,
    RubyBase,
    RubyText,
    RubyBaseContainer,
    RubyTextContainer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Display {
    None,
    Contents,
    Normal {
        outside: DisplayOutside,
        inside: DisplayInside,
        list_item: bool,
    },
    Internal(DisplayInternal),
}

impl Default for Display {
    fn default() -> Self {
        Display::INLINE
    }
}

impl Display {
    pub const INLINE: Display = Display::Normal {
        outside: DisplayOutside::Inline,
        inside: DisplayInside::Flow,
        list_item: false,
    };
    pub const BLOCK: Display = Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Flow,
        list_item: false,
    };
    pub const INLINE_BLOCK: Display = Display::Normal {
        outside: DisplayOutside::Inline,
        inside: DisplayInside::FlowRoot,
        list_item: false,
    };
    pub const LIST_ITEM: Display = Display::Normal {
        outside: DisplayOutside::Block,
        inside: DisplayInside::Flow,
        list_item: true,
    };

    pub fn is_none(&self) -> bool {
        matches!(self, Display::None)
    }

    pub fn is_inline_level(&self) -> bool {
        matches!(
            self,
            Display::Normal {
                outside: DisplayOutside::Inline,
                ..
            }
        )
    }

    /// Blockification (CSS Display 3 §2.7): used for floats, absolutely
    /// positioned boxes, the root, and flex/grid items.
    pub fn blockified(self) -> Display {
        match self {
            Display::Normal {
                outside: DisplayOutside::Inline | DisplayOutside::RunIn,
                inside,
                list_item,
            } => Display::Normal {
                outside: DisplayOutside::Block,
                inside: if inside == DisplayInside::FlowRoot && !list_item {
                    DisplayInside::Flow
                } else {
                    inside
                },
                list_item,
            },
            // Internal table/ruby boxes blockify to block.
            Display::Internal(_) => Display::BLOCK,
            other => other,
        }
    }
}

// ---------------------------------------------------------------------------
// Box / positioning keywords
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

impl Position {
    pub fn is_absolutely_positioned(self) -> bool {
        matches!(self, Position::Absolute | Position::Fixed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Float {
    #[default]
    None,
    Left,
    Right,
    InlineStart,
    InlineEnd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Clear {
    #[default]
    None,
    Left,
    Right,
    Both,
    InlineStart,
    InlineEnd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

impl Overflow {
    /// Establishes a scroll container (CSS Overflow 3 §3).
    pub fn is_scrollable(self) -> bool {
        matches!(self, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Visibility {
    #[default]
    Visible,
    Hidden,
    Collapse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ZIndex {
    #[default]
    Auto,
    Integer(i32),
}

/// `vertical-align` (CSS 2.1 §10.8.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
    Length(LengthPercentage),
}

// ---------------------------------------------------------------------------
// Borders, outlines, backgrounds
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineStyle {
    #[default]
    None,
    Hidden,
    Dotted,
    Dashed,
    Solid,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BorderSide {
    /// Used width in px: 0 when the style is none/hidden (CSS Backgrounds 3
    /// §3.3); the computed width is `BorderGroup::computed_widths`.
    pub width: f32,
    pub style: LineStyle,
    pub color: ColorValue,
}

/// One corner's `border-*-radius` (horizontal, vertical).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CornerRadius {
    pub horizontal: LengthPercentage,
    pub vertical: LengthPercentage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutlineStyle {
    #[default]
    None,
    Auto,
    Line(LineStyle),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackgroundRepeatKeyword {
    #[default]
    Repeat,
    Space,
    Round,
    NoRepeat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackgroundAttachment {
    #[default]
    Scroll,
    Fixed,
    Local,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxArea {
    #[default]
    BorderBox,
    PaddingBox,
    ContentBox,
    /// `background-clip: text` only (CSS Backgrounds 4 §2.1): the
    /// background is painted within the border box, clipped to the glyphs
    /// of the element's in-flow and floated text.
    Text,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum BackgroundSize {
    #[default]
    Auto,
    Cover,
    Contain,
    /// Each axis: `None` = auto.
    Explicit(Option<LengthPercentage>, Option<LengthPercentage>),
}

/// One `<color-stop>` / `<color-hint>` of a gradient (CSS Images 3 §3.4).
#[derive(Clone, Debug, PartialEq)]
pub enum GradientItem {
    Stop {
        color: ColorValue,
        position: Option<LengthPercentage>,
    },
    /// Interpolation hint (midpoint).
    Hint(LengthPercentage),
}

#[derive(Clone, Debug, PartialEq)]
pub enum LinearDirection {
    /// Radians, clockwise from "to top".
    Angle(f32),
    /// `to <side-or-corner>`: (horizontal: -1 left, 0 none, 1 right; vertical: -1 top, 0, 1 bottom).
    Corner(i8, i8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    /// Explicit radii (circle uses only the first).
    Explicit(LengthPercentage, LengthPercentage),
}

/// `<position>` (CSS Values 4 §8.3), each axis offset from the start edge.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionValue {
    pub x: LengthPercentage,
    pub y: LengthPercentage,
}

impl Default for PositionValue {
    fn default() -> Self {
        Self {
            x: LengthPercentage::Percent(0.0),
            y: LengthPercentage::Percent(0.0),
        }
    }
}

impl PositionValue {
    pub fn center() -> Self {
        Self {
            x: LengthPercentage::Percent(50.0),
            y: LengthPercentage::Percent(50.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gradient {
    Linear {
        direction: LinearDirection,
        items: Vec<GradientItem>,
        repeating: bool,
    },
    Radial {
        shape: RadialShape,
        size: RadialSize,
        position: PositionValue,
        items: Vec<GradientItem>,
        repeating: bool,
    },
    Conic {
        /// Radians, clockwise from "up".
        from_angle: f32,
        position: PositionValue,
        /// Stop positions here are angles expressed as fractions of a turn (0–1)
        /// in `LengthPercentage::Percent` (0–100) form.
        items: Vec<GradientItem>,
        repeating: bool,
    },
}

/// `<image>` computed value.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageValue {
    /// Absolute URL (resolved against the stylesheet/document base at parse time).
    Url(Arc<str>),
    Gradient(Arc<Gradient>),
}

/// One background layer (CSS Backgrounds 3 §2). Layers are ordered top-most first.
#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundLayer {
    pub image: Option<ImageValue>,
    pub position: PositionValue,
    pub size: BackgroundSize,
    pub repeat_x: BackgroundRepeatKeyword,
    pub repeat_y: BackgroundRepeatKeyword,
    pub attachment: BackgroundAttachment,
    pub origin: BoxArea,
    pub clip: BoxArea,
}

impl Default for BackgroundLayer {
    fn default() -> Self {
        Self {
            image: None,
            position: PositionValue::default(),
            size: BackgroundSize::Auto,
            repeat_x: BackgroundRepeatKeyword::Repeat,
            repeat_y: BackgroundRepeatKeyword::Repeat,
            attachment: BackgroundAttachment::Scroll,
            origin: BoxArea::PaddingBox,
            clip: BoxArea::BorderBox,
        }
    }
}

/// `box-shadow` / `text-shadow` entry (px values; text-shadow ignores spread/inset).
#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorValue,
    pub inset: bool,
}

// ---------------------------------------------------------------------------
// Fonts & text (CSS Fonts 4, CSS Text 3/4, CSS Inline 3)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub enum LineHeight {
    #[default]
    Normal,
    /// Unitless multiplier (inherits as a number).
    Number(f32),
    /// Computed absolute length.
    Px(f32),
}

impl LineHeight {
    /// Used line height for a font size; `normal` uses the font's
    /// ascent + descent + line gap, supplied by the caller.
    pub fn resolve(&self, font_size: f32, normal: f32) -> f32 {
        match self {
            LineHeight::Normal => normal,
            LineHeight::Number(n) => n * font_size,
            LineHeight::Px(px) => *px,
        }
    }
}

/// `white-space-collapse` (CSS Text 4 §3); `white-space` is a shorthand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WhiteSpaceCollapse {
    #[default]
    Collapse,
    Preserve,
    PreserveBreaks,
    BreakSpaces,
}

/// `text-wrap-mode` (CSS Text 4 §6.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextWrapMode {
    #[default]
    Wrap,
    NoWrap,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
    /// `-webkit-match-parent` / `match-parent` resolved at computed time to the parent's.
    /// Never a computed value.
    MatchParent,
    /// `text-align-last: auto` (CSS Text 3 §7.2): the last line uses
    /// `text-align`, except that `justify` becomes `start`. Only
    /// `text_align_last` takes this value.
    Auto,
    /// `-webkit-left` / `-webkit-right` / `-webkit-center` (and `-moz-*`):
    /// the legacy HTML alignment used for `align` attributes and `<center>`
    /// (HTML §15.3.3). Inline content aligns like `left`/`right`/`center`,
    /// and in addition block-level descendants with `auto` margins (that
    /// do not themselves set `text-align`) are aligned to that side
    /// within their containing block.
    WebkitLeft,
    WebkitRight,
    WebkitCenter,
}

impl TextAlign {
    /// The alignment of inline content: the legacy `-webkit-*` values
    /// behave like their plain counterparts.
    pub fn inline_alignment(self) -> TextAlign {
        match self {
            TextAlign::WebkitLeft => TextAlign::Left,
            TextAlign::WebkitRight => TextAlign::Right,
            TextAlign::WebkitCenter => TextAlign::Center,
            other => other,
        }
    }

    /// True for the legacy HTML values that also align block-level
    /// children.
    pub fn is_legacy_html(self) -> bool {
        matches!(
            self,
            TextAlign::WebkitLeft | TextAlign::WebkitRight | TextAlign::WebkitCenter
        )
    }
}

/// `color-scheme` (CSS Color Adjust 1 §2.1). All false = `normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ColorScheme {
    pub light: bool,
    pub dark: bool,
    pub only: bool,
}

impl ColorScheme {
    /// The used color scheme for `light-dark()` and form controls: dark
    /// when the element supports dark and either prefers it or supports
    /// only dark.
    pub fn used_dark(self, prefers_dark: bool) -> bool {
        self.dark && (prefers_dark || !self.light)
    }
}

/// `appearance` (CSS UI 4 §7.1). The `<compat-auto>` keywords
/// (`button`, `checkbox`, `menulist`, ...) compute to `Auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Appearance {
    #[default]
    Auto,
    None,
    Base,
    Textfield,
    MenulistButton,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
    #[default]
    None,
    Capitalize,
    Uppercase,
    Lowercase,
    FullWidth,
}

/// `text-decoration-line` bit set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextDecorationLine(pub u8);

impl TextDecorationLine {
    pub const NONE: Self = Self(0);
    pub const UNDERLINE: Self = Self(1);
    pub const OVERLINE: Self = Self(2);
    pub const LINE_THROUGH: Self = Self(4);
    pub const BLINK: Self = Self(8);

    pub fn contains(self, o: Self) -> bool {
        self.0 & o.0 == o.0 && o.0 != 0
    }
    pub fn is_none(self) -> bool {
        self.0 & 7 == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextDecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnicodeBidi {
    #[default]
    Normal,
    Embed,
    Isolate,
    BidiOverride,
    IsolateOverride,
    Plaintext,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
    BreakWord,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverflowWrap {
    #[default]
    Normal,
    BreakWord,
    Anywhere,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
}

// ---------------------------------------------------------------------------
// Lists & generated content (CSS Lists 3, CSS Generated Content 3)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ListStyleType {
    None,
    #[default]
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    LowerGreek,
    LowerLatin,
    UpperLatin,
    DisclosureOpen,
    DisclosureClosed,
    /// A `<string>` marker.
    String(Arc<str>),
    /// A counter style we don't implement: falls back to decimal (logged to ferrite://compat).
    Other(Arc<str>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListStylePosition {
    #[default]
    Outside,
    Inside,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    String(Arc<str>),
    Attr(Arc<str>),
    Counter(Arc<str>, ListStyleType),
    Counters(Arc<str>, Arc<str>, ListStyleType),
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
    Image(ImageValue),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Content {
    #[default]
    Normal,
    None,
    Items(Vec<ContentItem>),
}

/// `counter-reset` / `counter-increment` / `counter-set` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct CounterChange {
    pub name: Arc<str>,
    pub value: i32,
}

/// A `counter-reset` entry written `reversed(<counter-name>)` (CSS Lists 3
/// §4.1): the counter counts down. The entry is also in `counter_reset`;
/// its value there is the initial value when `has_value`, and otherwise
/// (0) the initial value is computed from the elements in the counter's
/// scope (CSS Lists 3 §4.4.2).
#[derive(Clone, Debug, PartialEq)]
pub struct ReversedCounterReset {
    pub name: Arc<str>,
    pub has_value: bool,
}

// ---------------------------------------------------------------------------
// Flexbox & grid & alignment (CSS Flexbox 1, Grid 1, Box Alignment 3)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

/// Alignment keyword for `justify-content`, `align-content`, `align-items`,
/// `align-self`, `justify-items`, `justify-self` (Box Alignment 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
    /// `normal` (for *-self: `auto` resolves to the parent's *-items at
    /// computed time when that is not `normal`; an `Auto` left in a
    /// computed `align_self`/`justify_self` behaves as `normal`).
    #[default]
    Normal,
    Auto,
    Stretch,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Left,
    Right,
    SelfStart,
    SelfEnd,
    Baseline,
    LastBaseline,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `<track-breadth>` / `minmax()` pieces (CSS Grid 1 §7.2).
#[derive(Clone, Debug, PartialEq)]
pub enum TrackBreadth {
    Length(LengthPercentage),
    Fr(f32),
    MinContent,
    MaxContent,
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    Breadth(TrackBreadth),
    MinMax(TrackBreadth, TrackBreadth),
    FitContent(LengthPercentage),
}

#[derive(Clone, Debug, PartialEq)]
pub enum RepeatCount {
    Count(u32),
    AutoFill,
    AutoFit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackListItem {
    /// `[line-names]` before the next track.
    LineNames(Vec<Arc<str>>),
    Track(TrackSize),
    Repeat(RepeatCount, Vec<TrackListItem>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum GridTemplate {
    #[default]
    None,
    Tracks(Vec<TrackListItem>),
    /// `subgrid <line-name-list>?` (CSS Grid 2 §7.2, §9): the line names
    /// given to the subgrid's lines, one entry per line from its first
    /// line (empty without a `<line-name-list>`). Integer `repeat()`s are
    /// expanded; excess names are ignored by layout.
    Subgrid(Vec<SubgridLineNames>),
}

/// One entry of a subgrid's `<line-name-list>` (CSS Grid 2 §7.2:
/// `[ <line-names> | <name-repeat> ]+`).
#[derive(Clone, Debug, PartialEq)]
pub enum SubgridLineNames {
    /// `[ <custom-ident>* ]`: the names of the next line.
    Names(Vec<Arc<str>>),
    /// `repeat(auto-fill, <line-names>+)` (§7.2.3.2, at most once per
    /// list): repeated enough times for the list to name every line of
    /// the subgrid's span (zero times if the rest already does).
    AutoFill(Vec<Vec<Arc<str>>>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    /// `<integer> [<custom-ident>]` or a bare `<custom-ident>` (line number 0 = unspecified).
    Line(i32, Option<Arc<str>>),
    Span(u32, Option<Arc<str>>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GridAutoFlow {
    pub column: bool,
    pub dense: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Gap {
    /// `normal` (0 for flex/grid; 1em for multicol).
    #[default]
    Normal,
    Length(LengthPercentage),
}

// ---------------------------------------------------------------------------
// Transforms & effects
// ---------------------------------------------------------------------------

/// Computed `<transform-function>` (CSS Transforms 1/2). Angles in radians.
#[derive(Clone, Debug, PartialEq)]
pub enum TransformFunction {
    Matrix([f32; 6]),
    Translate(LengthPercentage, LengthPercentage),
    Scale(f32, f32),
    Rotate(f32),
    Skew(f32, f32),
    /// 3D functions we parse but render flattened (logged to compat).
    Matrix3d(Box<[f32; 16]>),
    Perspective(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendModeValue {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FilterFunction {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    DropShadow(Shadow),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    Url(Arc<str>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageRenderingValue {
    #[default]
    Auto,
    Smooth,
    HighQuality,
    CrispEdges,
    Pixelated,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Cursor {
    #[default]
    Auto,
    Default,
    None,
    Pointer,
    Text,
    VerticalText,
    Move,
    Wait,
    Progress,
    Help,
    Crosshair,
    NotAllowed,
    Grab,
    Grabbing,
    ColResize,
    RowResize,
    EResize,
    NResize,
    NeResize,
    NwResize,
    SResize,
    SeResize,
    SwResize,
    WResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ZoomIn,
    ZoomOut,
    ContextMenu,
    Cell,
    Copy,
    Alias,
    NoDrop,
    AllScroll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerEvents {
    #[default]
    Auto,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UserSelect {
    #[default]
    Auto,
    Text,
    None,
    All,
}

// ---------------------------------------------------------------------------
// Tables (CSS 2.1 §17)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BorderCollapse {
    #[default]
    Separate,
    Collapse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TableLayout {
    #[default]
    Auto,
    Fixed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CaptionSide {
    #[default]
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EmptyCells {
    #[default]
    Show,
    Hide,
}

// ---------------------------------------------------------------------------
// Milestone 3 paint properties: clipping, clip paths, border images, text
// decoration placement, box decoration breaks. (Grouped to ease merging.)
// ---------------------------------------------------------------------------

/// `clip: rect(<top>, <right>, <bottom>, <left>)` (CSS 2.1 §11.1.2, CSS
/// Masking 1 §6.1): offsets in px from the top-left corner of the
/// element's border box. `None` is `auto`, which stays symbolic in the
/// computed value and resolves at used-value time to the matching border
/// edge (the top/left edge for `top`/`left`, the bottom/right edge for
/// `bottom`/`right`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipRect {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
}

impl ClipRect {
    /// The clipping region for a border box of `width` × `height` at the
    /// origin: `(left, top, right, bottom)` (CSS 2.1 §11.1.2).
    pub fn resolve(&self, width: f32, height: f32) -> (f32, f32, f32, f32) {
        (
            self.left.unwrap_or(0.0),
            self.top.unwrap_or(0.0),
            self.right.unwrap_or(width),
            self.bottom.unwrap_or(height),
        )
    }
}

/// `<geometry-box>` (CSS Masking 1 §5.1, CSS Shapes 1 §4): the reference
/// box of a clip path. For boxes with a CSS layout box, `fill-box` behaves
/// as `content-box` and `stroke-box`/`view-box` as `border-box`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GeometryBox {
    #[default]
    BorderBox,
    PaddingBox,
    ContentBox,
    MarginBox,
    FillBox,
    StrokeBox,
    ViewBox,
}

/// SVG 2 `fill-rule` of `polygon()` and `path()` (CSS Shapes 1 §3.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// `<shape-radius>` of `circle()`/`ellipse()` (CSS Shapes 1 §3.1).
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeRadius {
    Length(LengthPercentage),
    ClosestSide,
    FarthestSide,
}

/// One absolute segment of a `path()` (SVG 2 path data, §9.3), in px
/// relative to the reference box's top-left corner. Elliptical arcs are
/// converted to cubic Béziers when computed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCommand {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// A computed `<basic-shape>` (CSS Shapes 1 §3.1). `rect()` and `xywh()`
/// compute to the equivalent `inset()`.
#[derive(Clone, Debug, PartialEq)]
pub enum BasicShape {
    /// Offsets from the reference box edges (`[top, right, bottom,
    /// left]`), rounded by `radii` (`[top-left, top-right, bottom-right,
    /// bottom-left]`, the `border-radius` grammar).
    Inset {
        offsets: [LengthPercentage; 4],
        radii: [CornerRadius; 4],
    },
    Circle {
        radius: ShapeRadius,
        position: PositionValue,
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        position: PositionValue,
    },
    Polygon {
        fill_rule: FillRule,
        points: Arc<[(LengthPercentage, LengthPercentage)]>,
    },
    Path {
        fill_rule: FillRule,
        commands: Arc<[PathCommand]>,
    },
}

/// Computed `clip-path` (CSS Masking 1 §5.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ClipPathValue {
    #[default]
    None,
    /// `url()` reference to an SVG `<clipPath>` (not supported: reported,
    /// and the element is painted unclipped).
    Url(Arc<str>),
    /// `<basic-shape> || <geometry-box>`: a shape in the reference box, or
    /// the reference box itself (with its border radii) when the shape is
    /// omitted.
    Shape {
        shape: Option<Arc<BasicShape>>,
        reference: GeometryBox,
    },
}

/// `border-image-repeat` keywords (CSS Backgrounds 3 §4.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BorderImageRepeat {
    #[default]
    Stretch,
    Repeat,
    Round,
    Space,
}

/// A `<number>` or `<percentage>` (border-image-slice).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NumberOrPercentage {
    Number(f32),
    /// 0–100 scale.
    Percent(f32),
}

/// One side of `border-image-width` (CSS Backgrounds 3 §4.4).
#[derive(Clone, Debug, PartialEq)]
pub enum BorderImageWidth {
    /// Multiple of the computed `border-width`.
    Number(f32),
    /// Length, or percentage of the border image area.
    Length(LengthPercentage),
    /// The natural width/height of the corresponding image slice.
    Auto,
}

/// One side of `border-image-outset` (CSS Backgrounds 3 §4.6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorderImageOutset {
    /// Multiple of the computed `border-width`.
    Number(f32),
    Px(f32),
}

/// The `border-image-*` longhands (CSS Backgrounds 3 §4). Sides are
/// `[top, right, bottom, left]`.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderImage {
    /// `border-image-source` (`None` = `none`: the border styles paint).
    pub source: Option<ImageValue>,
    pub slice: [NumberOrPercentage; 4],
    /// `fill`: the middle part is drawn over the background.
    pub fill: bool,
    pub width: [BorderImageWidth; 4],
    pub outset: [BorderImageOutset; 4],
    /// Horizontal and vertical `border-image-repeat`.
    pub repeat: (BorderImageRepeat, BorderImageRepeat),
}

impl Default for BorderImage {
    fn default() -> Self {
        Self {
            source: None,
            slice: [NumberOrPercentage::Percent(100.0); 4],
            fill: false,
            width: [
                BorderImageWidth::Number(1.0),
                BorderImageWidth::Number(1.0),
                BorderImageWidth::Number(1.0),
                BorderImageWidth::Number(1.0),
            ],
            outset: [BorderImageOutset::Number(0.0); 4],
            repeat: (BorderImageRepeat::Stretch, BorderImageRepeat::Stretch),
        }
    }
}

/// `text-underline-position` (CSS Text Decoration 4 §2.6). The default
/// (all false/`None`) is `auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextUnderlinePosition {
    /// `from-font`: the font's underline position.
    pub from_font: bool,
    /// `under`: below the text's under edge (no descender crossings).
    pub under: bool,
    /// `left`/`right` (vertical writing modes only): `Some(true)` = right.
    pub side: Option<bool>,
}

/// `text-decoration-skip-ink` (CSS Text Decoration 4 §2.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextDecorationSkipInk {
    #[default]
    Auto,
    None,
    All,
}

/// `box-decoration-break` (CSS Fragmentation 3 §5.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxDecorationBreak {
    /// The box is decorated as if unbroken, then sliced at the breaks.
    #[default]
    Slice,
    /// Each fragment is decorated independently (borders, padding,
    /// radii, shadows and backgrounds wrap every fragment).
    Clone,
}

// ---------------------------------------------------------------------------
// Keyword serialization (CSSOM 6.7.2: the keyword a value is written with)
// ---------------------------------------------------------------------------

/// Define `as_css` for a fieldless enum. The `match` is exhaustive, so a new
/// variant fails to compile until it has a keyword.
macro_rules! css_keywords {
    ($($ty:ident { $($v:ident => $s:literal),* $(,)? })*) => {$(
        impl $ty {
            /// The CSS keyword of the value (canonical spelling, lower case).
            pub fn as_css(self) -> &'static str {
                match self { $($ty::$v => $s,)* }
            }
        }
    )*};
}

css_keywords! {
    DisplayOutside { Block => "block", Inline => "inline", RunIn => "run-in" }
    DisplayInside {
        Flow => "flow", FlowRoot => "flow-root", Table => "table", Flex => "flex",
        Grid => "grid", Ruby => "ruby"
    }
    DisplayInternal {
        TableRowGroup => "table-row-group", TableHeaderGroup => "table-header-group",
        TableFooterGroup => "table-footer-group", TableRow => "table-row",
        TableCell => "table-cell", TableColumnGroup => "table-column-group",
        TableColumn => "table-column", TableCaption => "table-caption",
        RubyBase => "ruby-base", RubyText => "ruby-text",
        RubyBaseContainer => "ruby-base-container", RubyTextContainer => "ruby-text-container"
    }
    Position {
        Static => "static", Relative => "relative", Absolute => "absolute",
        Fixed => "fixed", Sticky => "sticky"
    }
    Float {
        None => "none", Left => "left", Right => "right", InlineStart => "inline-start",
        InlineEnd => "inline-end"
    }
    Clear {
        None => "none", Left => "left", Right => "right", Both => "both",
        InlineStart => "inline-start", InlineEnd => "inline-end"
    }
    Overflow {
        Visible => "visible", Hidden => "hidden", Clip => "clip", Scroll => "scroll",
        Auto => "auto"
    }
    Visibility { Visible => "visible", Hidden => "hidden", Collapse => "collapse" }
    BoxSizing { ContentBox => "content-box", BorderBox => "border-box" }
    LineStyle {
        None => "none", Hidden => "hidden", Dotted => "dotted", Dashed => "dashed",
        Solid => "solid", Double => "double", Groove => "groove", Ridge => "ridge",
        Inset => "inset", Outset => "outset"
    }
    BackgroundRepeatKeyword {
        Repeat => "repeat", Space => "space", Round => "round", NoRepeat => "no-repeat"
    }
    BackgroundAttachment { Scroll => "scroll", Fixed => "fixed", Local => "local" }
    BoxArea {
        BorderBox => "border-box", PaddingBox => "padding-box", ContentBox => "content-box",
        Text => "text"
    }
    RadialShape { Circle => "circle", Ellipse => "ellipse" }
    WhiteSpaceCollapse {
        Collapse => "collapse", Preserve => "preserve", PreserveBreaks => "preserve-breaks",
        BreakSpaces => "break-spaces"
    }
    TextWrapMode { Wrap => "wrap", NoWrap => "nowrap" }
    TextAlign {
        Start => "start", End => "end", Left => "left", Right => "right", Center => "center",
        Justify => "justify", MatchParent => "match-parent", Auto => "auto",
        WebkitLeft => "-webkit-left", WebkitRight => "-webkit-right",
        WebkitCenter => "-webkit-center"
    }
    Appearance {
        Auto => "auto", None => "none", Base => "base", Textfield => "textfield",
        MenulistButton => "menulist-button"
    }
    TextTransform {
        None => "none", Capitalize => "capitalize", Uppercase => "uppercase",
        Lowercase => "lowercase", FullWidth => "full-width"
    }
    TextDecorationStyle {
        Solid => "solid", Double => "double", Dotted => "dotted", Dashed => "dashed",
        Wavy => "wavy"
    }
    Direction { Ltr => "ltr", Rtl => "rtl" }
    UnicodeBidi {
        Normal => "normal", Embed => "embed", Isolate => "isolate",
        BidiOverride => "bidi-override", IsolateOverride => "isolate-override",
        Plaintext => "plaintext"
    }
    WritingMode {
        HorizontalTb => "horizontal-tb", VerticalRl => "vertical-rl", VerticalLr => "vertical-lr"
    }
    WordBreak {
        Normal => "normal", BreakAll => "break-all", KeepAll => "keep-all",
        BreakWord => "break-word"
    }
    OverflowWrap { Normal => "normal", BreakWord => "break-word", Anywhere => "anywhere" }
    TextOverflow { Clip => "clip", Ellipsis => "ellipsis" }
    ListStylePosition { Outside => "outside", Inside => "inside" }
    FlexDirection {
        Row => "row", RowReverse => "row-reverse", Column => "column",
        ColumnReverse => "column-reverse"
    }
    FlexWrap { NoWrap => "nowrap", Wrap => "wrap", WrapReverse => "wrap-reverse" }
    Align {
        Normal => "normal", Auto => "auto", Stretch => "stretch", Start => "start",
        End => "end", FlexStart => "flex-start", FlexEnd => "flex-end", Center => "center",
        Left => "left", Right => "right", SelfStart => "self-start", SelfEnd => "self-end",
        Baseline => "baseline", LastBaseline => "last baseline",
        SpaceBetween => "space-between", SpaceAround => "space-around",
        SpaceEvenly => "space-evenly"
    }
    BlendModeValue {
        Normal => "normal", Multiply => "multiply", Screen => "screen", Overlay => "overlay",
        Darken => "darken", Lighten => "lighten", ColorDodge => "color-dodge",
        ColorBurn => "color-burn", HardLight => "hard-light", SoftLight => "soft-light",
        Difference => "difference", Exclusion => "exclusion", Hue => "hue",
        Saturation => "saturation", Color => "color", Luminosity => "luminosity"
    }
    ObjectFit {
        Fill => "fill", Contain => "contain", Cover => "cover", None => "none",
        ScaleDown => "scale-down"
    }
    ImageRenderingValue {
        Auto => "auto", Smooth => "smooth", HighQuality => "high-quality",
        CrispEdges => "crisp-edges", Pixelated => "pixelated"
    }
    PointerEvents { Auto => "auto", None => "none" }
    UserSelect { Auto => "auto", Text => "text", None => "none", All => "all" }
    BorderCollapse { Separate => "separate", Collapse => "collapse" }
    TableLayout { Auto => "auto", Fixed => "fixed" }
    CaptionSide { Top => "top", Bottom => "bottom" }
    EmptyCells { Show => "show", Hide => "hide" }
    GeometryBox {
        BorderBox => "border-box", PaddingBox => "padding-box", ContentBox => "content-box",
        MarginBox => "margin-box", FillBox => "fill-box", StrokeBox => "stroke-box",
        ViewBox => "view-box"
    }
    FillRule { NonZero => "nonzero", EvenOdd => "evenodd" }
    BorderImageRepeat {
        Stretch => "stretch", Repeat => "repeat", Round => "round", Space => "space"
    }
    TextDecorationSkipInk { Auto => "auto", None => "none", All => "all" }
    BoxDecorationBreak { Slice => "slice", Clone => "clone" }
}

impl Cursor {
    /// The CSS keyword of the value.
    pub fn as_css(&self) -> &'static str {
        match self {
            Cursor::Auto => "auto",
            Cursor::Default => "default",
            Cursor::None => "none",
            Cursor::Pointer => "pointer",
            Cursor::Text => "text",
            Cursor::VerticalText => "vertical-text",
            Cursor::Move => "move",
            Cursor::Wait => "wait",
            Cursor::Progress => "progress",
            Cursor::Help => "help",
            Cursor::Crosshair => "crosshair",
            Cursor::NotAllowed => "not-allowed",
            Cursor::Grab => "grab",
            Cursor::Grabbing => "grabbing",
            Cursor::ColResize => "col-resize",
            Cursor::RowResize => "row-resize",
            Cursor::EResize => "e-resize",
            Cursor::NResize => "n-resize",
            Cursor::NeResize => "ne-resize",
            Cursor::NwResize => "nw-resize",
            Cursor::SResize => "s-resize",
            Cursor::SeResize => "se-resize",
            Cursor::SwResize => "sw-resize",
            Cursor::WResize => "w-resize",
            Cursor::EwResize => "ew-resize",
            Cursor::NsResize => "ns-resize",
            Cursor::NeswResize => "nesw-resize",
            Cursor::NwseResize => "nwse-resize",
            Cursor::ZoomIn => "zoom-in",
            Cursor::ZoomOut => "zoom-out",
            Cursor::ContextMenu => "context-menu",
            Cursor::Cell => "cell",
            Cursor::Copy => "copy",
            Cursor::Alias => "alias",
            Cursor::NoDrop => "no-drop",
            Cursor::AllScroll => "all-scroll",
        }
    }
}

impl OutlineStyle {
    /// The CSS keyword of the value.
    pub fn as_css(self) -> &'static str {
        match self {
            OutlineStyle::None => "none",
            OutlineStyle::Auto => "auto",
            OutlineStyle::Line(l) => l.as_css(),
        }
    }
}

impl VerticalAlign {
    /// The keyword of a keyword value; `None` for a length.
    pub fn keyword(&self) -> Option<&'static str> {
        Some(match self {
            VerticalAlign::Baseline => "baseline",
            VerticalAlign::Sub => "sub",
            VerticalAlign::Super => "super",
            VerticalAlign::TextTop => "text-top",
            VerticalAlign::TextBottom => "text-bottom",
            VerticalAlign::Middle => "middle",
            VerticalAlign::Top => "top",
            VerticalAlign::Bottom => "bottom",
            VerticalAlign::Length(_) => return None,
        })
    }
}

impl ListStyleType {
    /// The counter-style name of a predefined style; `None` for strings
    /// and custom counter styles.
    pub fn keyword(&self) -> Option<&'static str> {
        Some(match self {
            ListStyleType::None => "none",
            ListStyleType::Disc => "disc",
            ListStyleType::Circle => "circle",
            ListStyleType::Square => "square",
            ListStyleType::Decimal => "decimal",
            ListStyleType::DecimalLeadingZero => "decimal-leading-zero",
            ListStyleType::LowerRoman => "lower-roman",
            ListStyleType::UpperRoman => "upper-roman",
            ListStyleType::LowerAlpha => "lower-alpha",
            ListStyleType::UpperAlpha => "upper-alpha",
            ListStyleType::LowerGreek => "lower-greek",
            ListStyleType::LowerLatin => "lower-latin",
            ListStyleType::UpperLatin => "upper-latin",
            ListStyleType::DisclosureOpen => "disclosure-open",
            ListStyleType::DisclosureClosed => "disclosure-closed",
            ListStyleType::String(_) | ListStyleType::Other(_) => return None,
        })
    }
}
