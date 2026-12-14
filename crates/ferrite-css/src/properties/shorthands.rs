//! Shorthand properties: their longhands and grammars. Each parser returns
//! the longhand values it sets; `None` means "reset to the initial value"
//! (CSS Cascade 5 §1.2: a shorthand sets every longhand, omitted ones to
//! their initial values).

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::ParseCx;
use super::border_image::parse_border_image_shorthand;
use super::color::parse_color;
use super::font::{parse_font_shorthand, parse_font_variant};
use super::grid::{
    AlignProp, SpecGridTemplate, SpecTrackItem, SpecTrackSize, areas_from_strings,
    parse_align_safe, parse_grid_line, parse_grid_template, parse_track_size, parse_track_sizes,
};
use super::image::{SpecImage, parse_image, parse_position};
use super::input::{Input, PResult, ParseError};
use super::longhands::{
    BOXES, L, LINE_STYLES, SpecBgSize, Specified, parse_bg_size, parse_line_width, parse_longhand,
    parse_repeat_style,
};
use super::numeric::{
    Range, SpecLength, SpecNumber, parse_integer, parse_length, parse_length_percentage,
    parse_number,
};
use crate::computed::FontVariantCaps;
use crate::syntax::{BlockKind, ComponentValue, Token};
use crate::values::*;

/// One longhand set by a shorthand (`None` = initial value).
pub(crate) type Expanded = Vec<(L, Option<Specified>)>;

macro_rules! shorthands {
    ($($v:ident $name:literal [$($l:ident),* $(,)?];)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum Sh { $($v,)* }
        pub(crate) const SHORTHANDS: &[(Sh, &str, &[L])] = &[$((Sh::$v, $name, &[$(L::$l),*]),)*];
    };
}

shorthands! {
    Margin "margin" [MarginTop, MarginRight, MarginBottom, MarginLeft];
    Padding "padding" [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
    Inset "inset" [Top, Right, Bottom, Left];
    MarginBlock "margin-block" [MarginBlockStart, MarginBlockEnd];
    MarginInline "margin-inline" [MarginInlineStart, MarginInlineEnd];
    PaddingBlock "padding-block" [PaddingBlockStart, PaddingBlockEnd];
    PaddingInline "padding-inline" [PaddingInlineStart, PaddingInlineEnd];
    InsetBlock "inset-block" [InsetBlockStart, InsetBlockEnd];
    InsetInline "inset-inline" [InsetInlineStart, InsetInlineEnd];
    BorderWidth "border-width" [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth];
    BorderStyle "border-style" [BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle];
    BorderColor "border-color" [BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor];
    BorderTop "border-top" [BorderTopWidth, BorderTopStyle, BorderTopColor];
    BorderRight "border-right" [BorderRightWidth, BorderRightStyle, BorderRightColor];
    BorderBottom "border-bottom" [BorderBottomWidth, BorderBottomStyle, BorderBottomColor];
    BorderLeft "border-left" [BorderLeftWidth, BorderLeftStyle, BorderLeftColor];
    Border "border" [
        BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth,
        BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle,
        BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor,
        BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat,
    ];
    BorderBlockStart "border-block-start" [BorderBlockStartWidth, BorderBlockStartStyle, BorderBlockStartColor];
    BorderBlockEnd "border-block-end" [BorderBlockEndWidth, BorderBlockEndStyle, BorderBlockEndColor];
    BorderInlineStart "border-inline-start" [BorderInlineStartWidth, BorderInlineStartStyle, BorderInlineStartColor];
    BorderInlineEnd "border-inline-end" [BorderInlineEndWidth, BorderInlineEndStyle, BorderInlineEndColor];
    BorderBlock "border-block" [
        BorderBlockStartWidth, BorderBlockStartStyle, BorderBlockStartColor,
        BorderBlockEndWidth, BorderBlockEndStyle, BorderBlockEndColor,
    ];
    BorderInline "border-inline" [
        BorderInlineStartWidth, BorderInlineStartStyle, BorderInlineStartColor,
        BorderInlineEndWidth, BorderInlineEndStyle, BorderInlineEndColor,
    ];
    BorderBlockWidth "border-block-width" [BorderBlockStartWidth, BorderBlockEndWidth];
    BorderBlockStyle "border-block-style" [BorderBlockStartStyle, BorderBlockEndStyle];
    BorderBlockColor "border-block-color" [BorderBlockStartColor, BorderBlockEndColor];
    BorderInlineWidth "border-inline-width" [BorderInlineStartWidth, BorderInlineEndWidth];
    BorderInlineStyle "border-inline-style" [BorderInlineStartStyle, BorderInlineEndStyle];
    BorderInlineColor "border-inline-color" [BorderInlineStartColor, BorderInlineEndColor];
    BorderRadius "border-radius" [BorderTopLeftRadius, BorderTopRightRadius, BorderBottomRightRadius, BorderBottomLeftRadius];
    BorderImage "border-image" [BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat];
    Outline "outline" [OutlineColor, OutlineStyle, OutlineWidth];
    Background "background" [
        BackgroundImage, BackgroundPositionX, BackgroundPositionY, BackgroundSize, BackgroundRepeat,
        BackgroundAttachment, BackgroundOrigin, BackgroundClip, BackgroundColor,
    ];
    BackgroundPosition "background-position" [BackgroundPositionX, BackgroundPositionY];
    Font "font" [
        FontStyle, FontVariantCaps, FontWeight, FontStretch, FontSize, LineHeight, FontFamily,
        FontVariantLigatures, FontVariantNumeric, FontVariantEastAsian, FontVariantPosition,
        FontVariantAlternates, FontVariantEmoji, FontFeatureSettings, FontVariationSettings, FontKerning,
        FontOpticalSizing, FontSizeAdjust, FontLanguageOverride, FontPalette,
    ];
    FontVariant "font-variant" [
        FontVariantCaps, FontVariantLigatures, FontVariantNumeric, FontVariantEastAsian,
        FontVariantPosition, FontVariantAlternates, FontVariantEmoji,
    ];
    FontSynthesis "font-synthesis" [FontSynthesisWeight, FontSynthesisStyle, FontSynthesisSmallCaps, FontSynthesisPosition];
    ListStyle "list-style" [ListStylePosition, ListStyleImage, ListStyleType];
    Overflow "overflow" [OverflowX, OverflowY];
    TextDecoration "text-decoration" [TextDecorationLine, TextDecorationThickness, TextDecorationStyle, TextDecorationColor];
    TextEmphasis "text-emphasis" [TextEmphasisStyle, TextEmphasisColor];
    WebkitTextStroke "-webkit-text-stroke" [WebkitTextStrokeWidth, WebkitTextStrokeColor];
    Flex "flex" [FlexGrow, FlexShrink, FlexBasis];
    FlexFlow "flex-flow" [FlexDirection, FlexWrap];
    Gap "gap" [RowGap, ColumnGap];
    PlaceContent "place-content" [AlignContent, JustifyContent];
    PlaceItems "place-items" [AlignItems, JustifyItems];
    PlaceSelf "place-self" [AlignSelf, JustifySelf];
    GridTemplate "grid-template" [GridTemplateRows, GridTemplateColumns, GridTemplateAreas];
    Grid "grid" [
        GridTemplateRows, GridTemplateColumns, GridTemplateAreas, GridAutoRows, GridAutoColumns, GridAutoFlow,
    ];
    GridRow "grid-row" [GridRowStart, GridRowEnd];
    GridColumn "grid-column" [GridColumnStart, GridColumnEnd];
    GridArea "grid-area" [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    WhiteSpace "white-space" [WhiteSpaceCollapse, TextWrapMode, WhiteSpaceTrim];
    TextWrap "text-wrap" [TextWrapMode, TextWrapStyle];
    Columns "columns" [ColumnWidth, ColumnCount];
    ColumnRule "column-rule" [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor];
    Transition "transition" [TransitionProperty, TransitionDuration, TransitionTimingFunction, TransitionDelay, TransitionBehavior];
    Animation "animation" [
        AnimationName, AnimationDuration, AnimationTimingFunction, AnimationDelay, AnimationIterationCount,
        AnimationDirection, AnimationFillMode, AnimationPlayState,
    ];
    Mask "mask" [
        MaskImage, MaskPosition, MaskSize, MaskRepeat, MaskOrigin, MaskClip, MaskComposite, MaskMode,
        MaskBorderSource, MaskBorderSlice, MaskBorderWidth, MaskBorderOutset, MaskBorderRepeat, MaskBorderMode,
    ];
    MaskBorder "mask-border" [MaskBorderSource, MaskBorderSlice, MaskBorderWidth, MaskBorderOutset, MaskBorderRepeat, MaskBorderMode];
    ScrollMargin "scroll-margin" [ScrollMarginTop, ScrollMarginRight, ScrollMarginBottom, ScrollMarginLeft];
    ScrollPadding "scroll-padding" [ScrollPaddingTop, ScrollPaddingRight, ScrollPaddingBottom, ScrollPaddingLeft];
    OverscrollBehavior "overscroll-behavior" [OverscrollBehaviorX, OverscrollBehaviorY];
    ContainIntrinsicSize "contain-intrinsic-size" [ContainIntrinsicWidth, ContainIntrinsicHeight];
    Container "container" [ContainerName, ContainerType];
    PageBreakBefore "page-break-before" [BreakBefore];
    PageBreakAfter "page-break-after" [BreakAfter];
    PageBreakInside "page-break-inside" [BreakInside];
    WebkitBoxOrient "-webkit-box-orient" [FlexDirection];
    WebkitBoxAlign "-webkit-box-align" [AlignItems];
    WebkitBoxPack "-webkit-box-pack" [JustifyContent];
    WebkitBoxFlex "-webkit-box-flex" [FlexGrow];
    WebkitBoxOrdinalGroup "-webkit-box-ordinal-group" [Order];
}

impl Sh {
    pub(crate) fn name(self) -> &'static str {
        SHORTHANDS
            .iter()
            .find(|(s, _, _)| *s == self)
            .map_or("", |(_, n, _)| n)
    }

    pub(crate) fn longhands(self) -> &'static [L] {
        SHORTHANDS
            .iter()
            .find(|(s, _, _)| *s == self)
            .map_or(&[], |(_, _, l)| l)
    }

    /// Whether quirky lengths are allowed (CSS Values 4 Appendix C lists
    /// `margin`, `padding`, `border-width` and `background-position`).
    pub(crate) fn quirky_length(self) -> bool {
        matches!(
            self,
            Sh::Margin | Sh::Padding | Sh::BorderWidth | Sh::BackgroundPosition
        )
    }

    /// Whether quirky colors are allowed (CSS Color 4 Appendix B lists
    /// `border-color`).
    pub(crate) fn quirky_color(self) -> bool {
        matches!(self, Sh::BorderColor)
    }
}

fn val(l: L, v: Specified) -> (L, Option<Specified>) {
    (l, Some(v))
}

/// `[top, right, bottom, left]` from 1–4 values (CSS 2.1 §8.3 box model
/// shorthands).
fn four<T: Clone>(vals: &[T]) -> PResult<[T; 4]> {
    Ok(match vals {
        [a] => [a.clone(), a.clone(), a.clone(), a.clone()],
        [a, b] => [a.clone(), b.clone(), a.clone(), b.clone()],
        [a, b, c] => [a.clone(), b.clone(), c.clone(), b.clone()],
        [a, b, c, d] => [a.clone(), b.clone(), c.clone(), d.clone()],
        _ => return Err(ParseError),
    })
}

/// Parse up to `max` values with the longhand grammar of `l`.
fn repeat_longhand(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    l: L,
    max: usize,
) -> PResult<Vec<Specified>> {
    let mut out = Vec::new();
    while out.len() < max && !i.is_exhausted() {
        let v = i.try_parse(|i| {
            // Parse a single value: feed the longhand parser one value at a
            // time by limiting the input to the next component.
            let start = i.position();
            let rest = i.rest();
            let mut probe = Input::new(rest);
            probe.skip_whitespace();
            let skip = probe.position();
            let one = rest.get(skip..skip + 1).ok_or(ParseError)?;
            let mut single = Input::new(one);
            let v = parse_longhand(l, &mut single, cx)?;
            i.reset(start + skip + 1);
            Ok(v)
        });
        match v {
            Ok(v) => out.push(v),
            Err(_) => break,
        }
    }
    if out.is_empty() {
        Err(ParseError)
    } else {
        Ok(out)
    }
}

fn sides(i: &mut Input<'_>, cx: &ParseCx<'_>, ls: &[L]) -> PResult<Expanded> {
    let first = *ls.first().ok_or(ParseError)?;
    let vals = repeat_longhand(i, cx, first, ls.len())?;
    i.expect_exhausted()?;
    if ls.len() == 4 {
        let v = four(&vals)?;
        Ok(ls.iter().zip(v).map(|(l, v)| val(*l, v)).collect())
    } else {
        // Two-value logical shorthands: start [end].
        let a = vals.first().cloned().ok_or(ParseError)?;
        let b = vals.get(1).cloned().unwrap_or_else(|| a.clone());
        Ok(vec![val(ls[0], a), val(ls[1], b)])
    }
}

/// `<line-width> || <line-style> || <color>`.
fn border_side(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<(Option<SpecLength>, Option<LineStyle>, Option<Specified>)> {
    let mut w = None;
    let mut s = None;
    let mut c = None;
    for _ in 0..3 {
        if w.is_none()
            && let Ok(v) = parse_line_width(i, cx)
        {
            w = Some(v);
            continue;
        }
        if s.is_none()
            && let Some(v) = i.try_keyword(LINE_STYLES)
        {
            s = Some(v);
            continue;
        }
        if c.is_none()
            && let Ok(v) = parse_color(i, cx)
        {
            c = Some(Specified::Color(v));
            continue;
        }
        break;
    }
    if w.is_none() && s.is_none() && c.is_none() {
        return Err(ParseError);
    }
    i.expect_exhausted()?;
    Ok((w, s, c))
}

fn side_values(
    w: Option<SpecLength>,
    s: Option<LineStyle>,
    c: Option<Specified>,
    lw: L,
    ls: L,
    lc: L,
) -> Expanded {
    vec![
        (
            lw,
            Some(Specified::LineWidth(w.unwrap_or(SpecLength::px(3.0)))),
        ),
        (ls, Some(Specified::LineStyle(s.unwrap_or(LineStyle::None)))),
        (
            lc,
            Some(c.unwrap_or(Specified::Color(super::color::SpecColor::CurrentColor))),
        ),
    ]
}

/// Parse the value of shorthand `sh`.
#[allow(clippy::too_many_lines)]
pub(crate) fn parse_shorthand(sh: Sh, i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    let ls = sh.longhands();
    let r = match sh {
        Sh::Margin
        | Sh::Padding
        | Sh::Inset
        | Sh::BorderWidth
        | Sh::BorderStyle
        | Sh::BorderColor => sides(i, cx, ls)?,
        Sh::MarginBlock
        | Sh::MarginInline
        | Sh::PaddingBlock
        | Sh::PaddingInline
        | Sh::InsetBlock
        | Sh::InsetInline
        | Sh::BorderBlockWidth
        | Sh::BorderBlockStyle
        | Sh::BorderBlockColor
        | Sh::BorderInlineWidth
        | Sh::BorderInlineStyle
        | Sh::BorderInlineColor => sides(i, cx, ls)?,
        Sh::BorderTop
        | Sh::BorderRight
        | Sh::BorderBottom
        | Sh::BorderLeft
        | Sh::BorderBlockStart
        | Sh::BorderBlockEnd
        | Sh::BorderInlineStart
        | Sh::BorderInlineEnd => {
            let (w, s, c) = border_side(i, cx)?;
            side_values(w, s, c, ls[0], ls[1], ls[2])
        }
        Sh::Border | Sh::BorderBlock | Sh::BorderInline => {
            let (w, s, c) = border_side(i, cx)?;
            let mut out = Vec::new();
            let n = if sh == Sh::Border { 4 } else { 2 };
            for k in 0..n {
                let (lw, lst, lc) = if sh == Sh::Border {
                    (ls[k], ls[4 + k], ls[8 + k])
                } else {
                    (ls[3 * k], ls[3 * k + 1], ls[3 * k + 2])
                };
                out.extend(side_values(w.clone(), s, c.clone(), lw, lst, lc));
            }
            if sh == Sh::Border {
                // `border` also resets border-image (Backgrounds 3 §4.6).
                for l in &ls[12..] {
                    out.push((*l, None));
                }
            }
            out
        }
        Sh::BorderRadius => {
            let parse_set = |i: &mut Input<'_>| -> PResult<[SpecLength; 4]> {
                let mut v = Vec::new();
                while v.len() < 4 {
                    match parse_length_percentage(i, cx, Range::NonNegative) {
                        Ok(l) => v.push(l),
                        Err(_) => break,
                    }
                }
                four(&v)
            };
            let h = parse_set(i)?;
            let v = if i.try_delim('/') {
                parse_set(i)?
            } else {
                h.clone()
            };
            i.expect_exhausted()?;
            ls.iter()
                .zip(h.into_iter().zip(v))
                .map(|(l, (h, v))| val(*l, Specified::Radius(h, v)))
                .collect()
        }
        Sh::BorderImage => {
            let p = parse_border_image_shorthand(i, cx)?;
            vec![
                (L::BorderImageSource, p.source.map(Specified::Image)),
                (
                    L::BorderImageSlice,
                    p.slice
                        .map(|(v, fill)| Specified::BorderImageSlice(v, fill)),
                ),
                (
                    L::BorderImageWidth,
                    p.width.map(Specified::BorderImageWidth),
                ),
                (
                    L::BorderImageOutset,
                    p.outset.map(Specified::BorderImageOutset),
                ),
                (
                    L::BorderImageRepeat,
                    p.repeat.map(|(h, v)| Specified::BorderImageRepeat(h, v)),
                ),
            ]
        }
        Sh::MaskBorder => {
            parse_border_image_shorthand(i, cx)?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::Outline => {
            let mut c = None;
            let mut s = None;
            let mut w = None;
            for _ in 0..3 {
                if w.is_none()
                    && let Ok(v) = parse_line_width(i, cx)
                {
                    w = Some(v);
                    continue;
                }
                if s.is_none()
                    && let Ok(v) = i.try_parse(|i| {
                        let mut one = Input::new(std::slice::from_ref(i.next().ok_or(ParseError)?));
                        parse_longhand(L::OutlineStyle, &mut one, cx)
                    })
                {
                    s = Some(v);
                    continue;
                }
                if c.is_none()
                    && let Ok(v) = i.try_parse(|i| {
                        if i.try_ident("auto") {
                            return Ok(Specified::Color(super::color::SpecColor::CurrentColor));
                        }
                        parse_color(i, cx).map(Specified::Color)
                    })
                {
                    c = Some(v);
                    continue;
                }
                break;
            }
            if c.is_none() && s.is_none() && w.is_none() {
                return Err(ParseError);
            }
            vec![
                (
                    L::OutlineColor,
                    Some(c.unwrap_or(Specified::Color(super::color::SpecColor::CurrentColor))),
                ),
                (
                    L::OutlineStyle,
                    Some(s.unwrap_or(Specified::OutlineStyle(OutlineStyle::None))),
                ),
                (
                    L::OutlineWidth,
                    Some(Specified::LineWidth(w.unwrap_or(SpecLength::px(3.0)))),
                ),
            ]
        }
        Sh::Background => parse_background(i, cx)?,
        Sh::BackgroundPosition => {
            let list = i.parse_comma_list(|i| parse_position(i, cx, true))?;
            let (xs, ys): (Vec<SpecLength>, Vec<SpecLength>) =
                list.into_iter().map(|p| (p.x, p.y)).unzip();
            vec![
                val(L::BackgroundPositionX, Specified::LengthList(Arc::from(xs))),
                val(L::BackgroundPositionY, Specified::LengthList(Arc::from(ys))),
            ]
        }
        Sh::Font => {
            let f = parse_font_shorthand(i, cx)?;
            let mut out = vec![
                val(L::FontStyle, Specified::FontStyle(f.style)),
                val(
                    L::FontVariantCaps,
                    Specified::FontVariantCaps(if f.small_caps {
                        FontVariantCaps::SmallCaps
                    } else {
                        FontVariantCaps::Normal
                    }),
                ),
                val(L::FontWeight, Specified::FontWeight(f.weight)),
                val(L::FontStretch, Specified::FontStretch(f.stretch)),
                val(L::FontSize, Specified::FontSize(f.size)),
                val(L::LineHeight, Specified::LineHeight(f.line_height)),
                val(L::FontFamily, Specified::FontFamily(f.family)),
            ];
            for l in &ls[7..] {
                out.push((*l, None));
            }
            out
        }
        Sh::FontVariant => {
            let v = parse_font_variant(i)?;
            if v.unsupported {
                report(
                    CompatArea::Font,
                    "font-variant values other than small-caps",
                    "",
                );
            }
            let caps = match v.caps {
                Some(0) => FontVariantCaps::SmallCaps,
                Some(_) => {
                    report(
                        CompatArea::Font,
                        "font-variant-caps",
                        "caps other than small-caps",
                    );
                    FontVariantCaps::Normal
                }
                None => FontVariantCaps::Normal,
            };
            let mut out = vec![val(L::FontVariantCaps, Specified::FontVariantCaps(caps))];
            for l in &ls[1..] {
                out.push((*l, Some(Specified::Unstored)));
            }
            out
        }
        Sh::FontSynthesis => {
            if !i.try_ident("none") {
                let groups: &[&[&str]] = &[&["weight"], &["style"], &["small-caps"], &["position"]];
                super::font::parse_keyword_groups(i, groups)?;
            }
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::ListStyle => parse_list_style(i, cx)?,
        Sh::Overflow => {
            let vals = repeat_longhand(i, cx, L::OverflowX, 2)?;
            let x = vals.first().cloned().ok_or(ParseError)?;
            let y = vals.get(1).cloned().unwrap_or_else(|| x.clone());
            vec![val(L::OverflowX, x), val(L::OverflowY, y)]
        }
        Sh::TextDecoration => parse_text_decoration(i, cx)?,
        Sh::TextEmphasis => {
            let mut any = false;
            for _ in 0..2 {
                if i.try_parse(|i| parse_color(i, cx)).is_ok() {
                    any = true;
                    continue;
                }
                let start = i.position();
                let mut n = 0;
                while i.peek_ident().is_some() && n < 2 {
                    i.next();
                    n += 1;
                }
                if n == 0 && i.try_parse(|i| i.expect_string()).is_err() {
                    i.reset(start);
                    break;
                }
                any = true;
            }
            if !any {
                return Err(ParseError);
            }
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::WebkitTextStroke => {
            let mut any = false;
            for _ in 0..2 {
                if parse_line_width(i, cx).is_ok() || parse_color(i, cx).is_ok() {
                    any = true;
                }
            }
            if !any {
                return Err(ParseError);
            }
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::Flex => parse_flex(i, cx)?,
        Sh::FlexFlow => {
            let mut dir = None;
            let mut wrap = None;
            for _ in 0..2 {
                if dir.is_none()
                    && let Ok(v) = i.try_parse(|i| {
                        let mut one = Input::new(std::slice::from_ref(i.next().ok_or(ParseError)?));
                        parse_longhand(L::FlexDirection, &mut one, cx)
                    })
                {
                    dir = Some(v);
                    continue;
                }
                if wrap.is_none()
                    && let Ok(v) = i.try_parse(|i| {
                        let mut one = Input::new(std::slice::from_ref(i.next().ok_or(ParseError)?));
                        parse_longhand(L::FlexWrap, &mut one, cx)
                    })
                {
                    wrap = Some(v);
                    continue;
                }
                break;
            }
            if dir.is_none() && wrap.is_none() {
                return Err(ParseError);
            }
            vec![(L::FlexDirection, dir), (L::FlexWrap, wrap)]
        }
        Sh::Gap => {
            let vals = repeat_longhand(i, cx, L::RowGap, 2)?;
            let r = vals.first().cloned().ok_or(ParseError)?;
            let c = vals.get(1).cloned().unwrap_or_else(|| r.clone());
            vec![val(L::RowGap, r), val(L::ColumnGap, c)]
        }
        Sh::PlaceContent | Sh::PlaceItems | Sh::PlaceSelf => {
            let (ap, jp) = match sh {
                Sh::PlaceContent => (AlignProp::AlignContent, AlignProp::JustifyContent),
                Sh::PlaceItems => (AlignProp::AlignItems, AlignProp::JustifyItems),
                _ => (AlignProp::AlignSelf, AlignProp::JustifySelf),
            };
            // The `safe` overflow position is kept per longhand (Box
            // Alignment 3 §4.4); a single value sets both.
            let (a, a_safe) = parse_align_safe(i, ap)?;
            let (j, j_safe) = if i.is_exhausted() {
                match (sh, a) {
                    // justify-content does not accept baseline values
                    // (Box Alignment 3 §5.3).
                    (Sh::PlaceContent, Align::Baseline | Align::LastBaseline) => {
                        (Align::Start, false)
                    }
                    _ => (a, a_safe),
                }
            } else {
                parse_align_safe(i, jp)?
            };
            let spec = |v: Align, safe: bool| {
                if safe {
                    Specified::SafeAlign(v)
                } else {
                    Specified::Align(v)
                }
            };
            vec![val(ls[0], spec(a, a_safe)), val(ls[1], spec(j, j_safe))]
        }
        Sh::GridTemplate => parse_grid_template_shorthand(i, cx)?,
        Sh::Grid => parse_grid_shorthand(i, cx)?,
        Sh::GridRow | Sh::GridColumn => {
            let a = parse_grid_line(i, cx)?;
            let b = if i.try_delim('/') {
                parse_grid_line(i, cx)?
            } else {
                omitted_line(&a)
            };
            vec![
                val(ls[0], Specified::GridLine(a)),
                val(ls[1], Specified::GridLine(b)),
            ]
        }
        Sh::GridArea => {
            let mut lines = vec![parse_grid_line(i, cx)?];
            while lines.len() < 4 && i.try_delim('/') {
                lines.push(parse_grid_line(i, cx)?);
            }
            let row_start = lines[0].clone();
            let col_start = lines
                .get(1)
                .cloned()
                .unwrap_or_else(|| omitted_line(&row_start));
            let row_end = lines
                .get(2)
                .cloned()
                .unwrap_or_else(|| omitted_line(&row_start));
            let col_end = lines
                .get(3)
                .cloned()
                .unwrap_or_else(|| omitted_line(&col_start));
            vec![
                val(L::GridRowStart, Specified::GridLine(row_start)),
                val(L::GridColumnStart, Specified::GridLine(col_start)),
                val(L::GridRowEnd, Specified::GridLine(row_end)),
                val(L::GridColumnEnd, Specified::GridLine(col_end)),
            ]
        }
        Sh::WhiteSpace => parse_white_space(i, cx)?,
        Sh::TextWrap => {
            let mut mode = None;
            let mut style = false;
            for _ in 0..2 {
                if mode.is_none()
                    && let Some(m) = i.try_keyword(&[
                        ("wrap", TextWrapMode::Wrap),
                        ("nowrap", TextWrapMode::NoWrap),
                    ])
                {
                    mode = Some(m);
                    continue;
                }
                if !style
                    && let Some(s) = i.peek_ident()
                    && ["auto", "balance", "stable", "pretty"]
                        .iter()
                        .any(|k| s.eq_ignore_ascii_case(k))
                {
                    if !s.eq_ignore_ascii_case("auto") {
                        report(CompatArea::Css, "text-wrap-style", s);
                    }
                    i.next();
                    style = true;
                    continue;
                }
                break;
            }
            if mode.is_none() && !style {
                return Err(ParseError);
            }
            vec![
                (L::TextWrapMode, mode.map(Specified::TextWrapMode)),
                (L::TextWrapStyle, Some(Specified::Unstored)),
            ]
        }
        Sh::Columns => {
            let mut n = 0;
            for _ in 0..2 {
                if i.try_ident("auto")
                    || parse_length(i, cx, Range::NonNegative).is_ok()
                    || parse_integer(i, cx, Some(1)).is_ok()
                {
                    n += 1;
                }
            }
            if n == 0 {
                return Err(ParseError);
            }
            report(CompatArea::Css, "multi-column layout", "columns");
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::ColumnRule => {
            let (_w, _s, _c) = border_side(i, cx)?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::Transition | Sh::Animation => {
            i.parse_comma_list(|i| {
                let mut n = 0;
                while !i.is_exhausted()
                    && !matches!(i.peek(), Some(ComponentValue::Token(Token::Comma)))
                {
                    let ok = super::numeric::parse_time(i, cx, Range::All).is_ok()
                        || parse_number(i, cx, Range::NonNegative).is_ok()
                        || i.peek_function_name().is_some_and(|n| {
                            ["cubic-bezier", "steps", "linear"]
                                .iter()
                                .any(|f| n.eq_ignore_ascii_case(f))
                        }) && i.next().is_some()
                        || i.peek_ident().is_some() && i.next().is_some()
                        || i.try_parse(|i| i.expect_string()).is_ok();
                    if !ok {
                        return Err(ParseError);
                    }
                    n += 1;
                    if n > 16 {
                        return Err(ParseError);
                    }
                }
                if n == 0 { Err(ParseError) } else { Ok(()) }
            })?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::Mask => {
            i.parse_comma_list(|i| {
                let mut n = 0;
                while !i.is_exhausted()
                    && !matches!(i.peek(), Some(ComponentValue::Token(Token::Comma)))
                {
                    let ok = i.try_ident("none")
                        || parse_image(i, cx).is_ok()
                        || parse_position(i, cx, true).is_ok() && {
                            if i.try_delim('/') {
                                parse_bg_size(i, cx).is_ok()
                            } else {
                                true
                            }
                        }
                        || parse_repeat_style(i).is_ok()
                        || i.peek_ident().is_some() && i.next().is_some();
                    if !ok {
                        return Err(ParseError);
                    }
                    n += 1;
                    if n > 16 {
                        return Err(ParseError);
                    }
                }
                if n == 0 { Err(ParseError) } else { Ok(()) }
            })?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::ScrollMargin | Sh::ScrollPadding => {
            let vals = repeat_longhand(i, cx, ls[0], 4)?;
            four(&vals)?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::OverscrollBehavior => {
            let _ = repeat_longhand(i, cx, ls[0], 2)?;
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::ContainIntrinsicSize => {
            // `[ auto? [ none | <length [0,∞]> ] ]{1,2}` (Sizing 4 §6.2).
            let mut groups = 0;
            while groups < 2 {
                let ok = i
                    .try_parse(|i| {
                        let _ = i.try_ident("auto");
                        if i.try_ident("none") {
                            return Ok(());
                        }
                        parse_length(i, cx, Range::NonNegative).map(|_| ())
                    })
                    .is_ok();
                if !ok {
                    break;
                }
                groups += 1;
            }
            if groups == 0 {
                return Err(ParseError);
            }
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::Container => {
            let mut name_end = 0;
            while i.peek_ident().is_some() {
                i.next();
                name_end += 1;
            }
            if name_end == 0 {
                return Err(ParseError);
            }
            if i.try_delim('/') {
                i.expect_ident()?;
                let _ = i.peek_ident().is_some() && i.next().is_some();
            }
            report(CompatArea::Css, "container queries", "container");
            ls.iter().map(|l| (*l, Some(Specified::Unstored))).collect()
        }
        Sh::PageBreakBefore | Sh::PageBreakAfter | Sh::PageBreakInside => {
            let kws: &[&str] = if sh == Sh::PageBreakInside {
                &["auto", "avoid"]
            } else {
                &["auto", "always", "avoid", "left", "right"]
            };
            let s = i.expect_ident()?;
            if !kws.iter().any(|k| s.eq_ignore_ascii_case(k)) {
                return Err(ParseError);
            }
            vec![(ls[0], Some(Specified::Unstored))]
        }
        Sh::WebkitBoxOrient => {
            let v = i.try_keyword(&[
                ("horizontal", FlexDirection::Row),
                ("inline-axis", FlexDirection::Row),
                ("vertical", FlexDirection::Column),
                ("block-axis", FlexDirection::Column),
            ]);
            report(
                CompatArea::Css,
                "-webkit-box-* properties",
                "mapped to flexbox (Compat §3.4.4)",
            );
            vec![val(
                L::FlexDirection,
                Specified::FlexDirection(v.ok_or(ParseError)?),
            )]
        }
        Sh::WebkitBoxAlign | Sh::WebkitBoxPack => {
            let mut table = vec![
                ("start", Align::FlexStart),
                ("end", Align::FlexEnd),
                ("center", Align::Center),
            ];
            if sh == Sh::WebkitBoxAlign {
                table.push(("baseline", Align::Baseline));
                table.push(("stretch", Align::Stretch));
            } else {
                table.push(("justify", Align::SpaceBetween));
            }
            let v = i.try_keyword(&table).ok_or(ParseError)?;
            report(
                CompatArea::Css,
                "-webkit-box-* properties",
                "mapped to flexbox (Compat §3.4.4)",
            );
            vec![val(ls[0], Specified::Align(v))]
        }
        Sh::WebkitBoxFlex => {
            let n = parse_number(i, cx, Range::NonNegative)?;
            vec![val(L::FlexGrow, Specified::Number(n))]
        }
        Sh::WebkitBoxOrdinalGroup => {
            let n = parse_integer(i, cx, Some(0))?;
            vec![val(L::Order, Specified::Integer(n))]
        }
    };
    i.expect_exhausted()?;
    Ok(r)
}

/// The end line used when a `grid-row`/`grid-column`/`grid-area` part is
/// omitted: the start's `<custom-ident>` if it was one, else `auto`
/// (Grid 2 §8.4).
fn omitted_line(start: &GridLine) -> GridLine {
    match start {
        GridLine::Line(0, Some(name)) => GridLine::Line(0, Some(Arc::clone(name))),
        _ => GridLine::Auto,
    }
}

/// `background: <bg-layer>#? , <final-bg-layer>` (Backgrounds 3 §2.11).
fn parse_background(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    let mut images: Vec<Option<SpecImage>> = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut sizes = Vec::new();
    let mut repeats = Vec::new();
    let mut attachments = Vec::new();
    let mut origins = Vec::new();
    let mut clips = Vec::new();
    let mut color = None;
    let layers = i.parse_comma_list(|i| {
        if color.is_some() {
            // The color may only appear in the final layer.
            return Err(ParseError);
        }
        let mut image = None;
        let mut pos = None;
        let mut size = None;
        let mut repeat = None;
        let mut attach = None;
        let mut boxes: Vec<BoxArea> = Vec::new();
        // CSS Backgrounds 4 §2.1: `text` is a `<bg-clip>` only; with one
        // `<visual-box>` beside it, that box sets the origin alone.
        let mut clip_text = false;
        let mut layer_color = None;
        let mut any = false;
        loop {
            if image.is_none() {
                if i.try_ident("none") {
                    image = Some(None);
                    any = true;
                    continue;
                }
                if let Ok(img) = parse_image(i, cx) {
                    image = Some(Some(img));
                    any = true;
                    continue;
                }
            }
            if pos.is_none()
                && let Ok(p) = parse_position(i, cx, true)
            {
                pos = Some(p);
                if i.try_delim('/') {
                    size = Some(parse_bg_size(i, cx)?);
                }
                any = true;
                continue;
            }
            if repeat.is_none()
                && let Ok(r) = parse_repeat_style(i)
            {
                repeat = Some(r);
                any = true;
                continue;
            }
            if attach.is_none()
                && let Some(a) = i.try_keyword(&[
                    ("scroll", BackgroundAttachment::Scroll),
                    ("fixed", BackgroundAttachment::Fixed),
                    ("local", BackgroundAttachment::Local),
                ])
            {
                attach = Some(a);
                any = true;
                continue;
            }
            if boxes.len() < 2
                && let Some(b) = i.try_keyword(BOXES)
            {
                boxes.push(b);
                any = true;
                continue;
            }
            if !clip_text && i.try_ident("text") {
                clip_text = true;
                any = true;
                continue;
            }
            if layer_color.is_none()
                && let Ok(c) = parse_color(i, cx)
            {
                layer_color = Some(c);
                any = true;
                continue;
            }
            break;
        }
        if !any {
            return Err(ParseError);
        }
        images.push(image.unwrap_or(None));
        let p = pos.unwrap_or(super::image::SpecPosition {
            x: SpecLength::Percent(0.0),
            y: SpecLength::Percent(0.0),
        });
        xs.push(p.x);
        ys.push(p.y);
        sizes.push(size.unwrap_or(SpecBgSize::Explicit(None, None)));
        repeats.push(repeat.unwrap_or((
            BackgroundRepeatKeyword::Repeat,
            BackgroundRepeatKeyword::Repeat,
        )));
        attachments.push(attach.unwrap_or(BackgroundAttachment::Scroll));
        let (o, c) = match (boxes.as_slice(), clip_text) {
            ([], false) => (BoxArea::PaddingBox, BoxArea::BorderBox),
            ([], true) => (BoxArea::PaddingBox, BoxArea::Text),
            ([b], false) => (*b, *b),
            ([b], true) => (*b, BoxArea::Text),
            ([a, b, ..], false) => (*a, *b),
            (_, true) => return Err(ParseError),
        };
        origins.push(o);
        clips.push(c);
        color = layer_color;
        Ok(())
    })?;
    let _ = layers;
    Ok(vec![
        val(L::BackgroundImage, Specified::Images(Arc::from(images))),
        val(L::BackgroundPositionX, Specified::LengthList(Arc::from(xs))),
        val(L::BackgroundPositionY, Specified::LengthList(Arc::from(ys))),
        val(L::BackgroundSize, Specified::BgSizes(Arc::from(sizes))),
        val(L::BackgroundRepeat, Specified::Repeats(Arc::from(repeats))),
        val(
            L::BackgroundAttachment,
            Specified::Attachments(Arc::from(attachments)),
        ),
        val(L::BackgroundOrigin, Specified::Boxes(Arc::from(origins))),
        val(L::BackgroundClip, Specified::Boxes(Arc::from(clips))),
        (L::BackgroundColor, color.map(Specified::Color)),
    ])
}

/// `list-style: <'list-style-position'> || <'list-style-image'> ||
/// <'list-style-type'>` with the `none` disambiguation of Lists 3 §3.4.
fn parse_list_style(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    let mut position = None;
    let mut image = None;
    let mut ty = None;
    let mut nones = 0;
    for _ in 0..3 {
        if i.try_ident("none") {
            nones += 1;
            continue;
        }
        if position.is_none()
            && let Some(p) = i.try_keyword(&[
                ("outside", ListStylePosition::Outside),
                ("inside", ListStylePosition::Inside),
            ])
        {
            position = Some(p);
            continue;
        }
        if image.is_none()
            && let Ok(img) = parse_image(i, cx)
        {
            image = Some(img);
            continue;
        }
        if ty.is_none()
            && let Ok(t) = i.try_parse(super::content::parse_list_style_type)
        {
            ty = Some(t);
            continue;
        }
        break;
    }
    if position.is_none() && image.is_none() && ty.is_none() && nones == 0 {
        return Err(ParseError);
    }
    let (image_v, ty_v) = match (nones, image, ty) {
        (0, img, t) => (img, t),
        (1, Some(img), None) => (Some(img), Some(ListStyleType::None)),
        (1, None, Some(t)) => (None, Some(t)),
        (1, None, None) | (2, None, None) => (None, Some(ListStyleType::None)),
        _ => return Err(ParseError),
    };
    Ok(vec![
        (
            L::ListStylePosition,
            position.map(Specified::ListStylePosition),
        ),
        (
            L::ListStyleImage,
            image_v.map(|im| Specified::Image(Some(im))),
        ),
        (L::ListStyleType, ty_v.map(Specified::ListStyleType)),
    ])
}

/// `text-decoration: <'text-decoration-line'> ||
/// <'text-decoration-thickness'> || <'text-decoration-style'> ||
/// <'text-decoration-color'>` (Text Decoration 4 §2.6).
fn parse_text_decoration(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    let mut line: Option<Specified> = None;
    let mut thickness = None;
    let mut style = None;
    let mut color = None;
    for _ in 0..4 {
        if line.is_none() {
            // Line keywords can be several idents; feed them one by one.
            let start = i.position();
            let mut bits = TextDecorationLine::NONE;
            let mut got = false;
            if i.try_ident("none") {
                got = true;
            } else {
                while let Some(k) = i.try_keyword(&[
                    ("underline", TextDecorationLine::UNDERLINE),
                    ("overline", TextDecorationLine::OVERLINE),
                    ("line-through", TextDecorationLine::LINE_THROUGH),
                    ("blink", TextDecorationLine::BLINK),
                ]) {
                    if bits.0 & k.0 != 0 {
                        return Err(ParseError);
                    }
                    bits = TextDecorationLine(bits.0 | k.0);
                    got = true;
                }
            }
            if got {
                line = Some(Specified::DecorationLine(bits));
                continue;
            }
            i.reset(start);
        }
        if style.is_none()
            && let Some(s) = i.try_keyword(&[
                ("solid", TextDecorationStyle::Solid),
                ("double", TextDecorationStyle::Double),
                ("dotted", TextDecorationStyle::Dotted),
                ("dashed", TextDecorationStyle::Dashed),
                ("wavy", TextDecorationStyle::Wavy),
            ])
        {
            style = Some(s);
            continue;
        }
        if thickness.is_none() {
            if i.try_ident("auto") || i.try_ident("from-font") {
                thickness = Some(None);
                continue;
            }
            if let Ok(l) = parse_length_percentage(i, cx, Range::All) {
                thickness = Some(Some(l));
                continue;
            }
        }
        if color.is_none()
            && let Ok(c) = parse_color(i, cx)
        {
            color = Some(c);
            continue;
        }
        break;
    }
    if line.is_none() && thickness.is_none() && style.is_none() && color.is_none() {
        return Err(ParseError);
    }
    Ok(vec![
        (L::TextDecorationLine, line),
        (
            L::TextDecorationThickness,
            thickness.map(Specified::DecorationThickness),
        ),
        (
            L::TextDecorationStyle,
            style.map(Specified::TextDecorationStyle),
        ),
        (L::TextDecorationColor, color.map(Specified::Color)),
    ])
}

/// `flex: none | [ <'flex-grow'> <'flex-shrink'>? || <'flex-basis'> ]`
/// (Flexbox 1 §7.1). Omitted grow/shrink are 1; an omitted basis is 0.
fn parse_flex(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    let size = |v| Specified::Size(v);
    if i.try_ident("none") {
        return Ok(vec![
            val(L::FlexGrow, Specified::Number(SpecNumber::Value(0.0))),
            val(L::FlexShrink, Specified::Number(SpecNumber::Value(0.0))),
            val(L::FlexBasis, size(super::longhands::SizeValue::Auto)),
        ]);
    }
    let mut grow = None;
    let mut shrink = None;
    let mut basis = None;
    for _ in 0..2 {
        if grow.is_none()
            && let Ok(g) = parse_number(i, cx, Range::NonNegative)
        {
            grow = Some(g);
            shrink = parse_number(i, cx, Range::NonNegative).ok();
            continue;
        }
        if basis.is_none()
            && let Ok(b) = i.try_parse(|i| {
                let mut one = Input::new(std::slice::from_ref(i.next().ok_or(ParseError)?));
                parse_longhand(L::FlexBasis, &mut one, cx)
            })
        {
            basis = Some(b);
            continue;
        }
        break;
    }
    if grow.is_none() && basis.is_none() {
        return Err(ParseError);
    }
    Ok(vec![
        val(
            L::FlexGrow,
            Specified::Number(grow.unwrap_or(SpecNumber::Value(1.0))),
        ),
        val(
            L::FlexShrink,
            Specified::Number(shrink.unwrap_or(SpecNumber::Value(1.0))),
        ),
        val(
            L::FlexBasis,
            basis.unwrap_or(size(super::longhands::SizeValue::Length(SpecLength::ZERO))),
        ),
    ])
}

/// `white-space: normal | pre | pre-wrap | pre-line | nowrap |
/// break-spaces | [ <'white-space-collapse'> || <'text-wrap-mode'> ||
/// <'white-space-trim'> ]` (Text 4 §3.3).
fn parse_white_space(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    use TextWrapMode as W;
    use WhiteSpaceCollapse as C;
    // The single keyword stands alone: `break-spaces nowrap` is the
    // two-value form.
    let single = i
        .try_parse(|i| {
            let k = i.try_keyword(&[
                ("normal", (C::Collapse, W::Wrap)),
                ("pre", (C::Preserve, W::NoWrap)),
                ("pre-wrap", (C::Preserve, W::Wrap)),
                ("pre-line", (C::PreserveBreaks, W::Wrap)),
                ("nowrap", (C::Collapse, W::NoWrap)),
                ("break-spaces", (C::BreakSpaces, W::Wrap)),
                ("-webkit-nowrap", (C::Collapse, W::NoWrap)),
            ]);
            i.expect_exhausted()?;
            k.ok_or(ParseError)
        })
        .ok();
    if let Some((c, w)) = single {
        return Ok(vec![
            val(L::WhiteSpaceCollapse, Specified::WhiteSpaceCollapse(c)),
            val(L::TextWrapMode, Specified::TextWrapMode(w)),
            (L::WhiteSpaceTrim, None),
        ]);
    }
    let mut collapse = None;
    let mut mode = None;
    for _ in 0..2 {
        if collapse.is_none()
            && let Ok(v) = i.try_parse(|i| {
                let mut one = Input::new(std::slice::from_ref(i.next().ok_or(ParseError)?));
                parse_longhand(L::WhiteSpaceCollapse, &mut one, cx)
            })
        {
            collapse = Some(v);
            continue;
        }
        if mode.is_none()
            && let Some(m) = i.try_keyword(&[("wrap", W::Wrap), ("nowrap", W::NoWrap)])
        {
            mode = Some(Specified::TextWrapMode(m));
            continue;
        }
        break;
    }
    if collapse.is_none() && mode.is_none() {
        return Err(ParseError);
    }
    Ok(vec![
        (L::WhiteSpaceCollapse, collapse),
        (L::TextWrapMode, mode),
        (L::WhiteSpaceTrim, None),
    ])
}

fn line_names(i: &mut Input<'_>) -> Option<Vec<Arc<str>>> {
    match i.peek() {
        Some(ComponentValue::Block {
            kind: BlockKind::Square,
            contents,
        }) => {
            let names = Input::parse_nested(contents, |a| {
                let mut v = Vec::new();
                while !a.is_exhausted() {
                    v.push(super::grid::parse_custom_ident(a, &["span", "auto"])?);
                }
                Ok(v)
            })
            .ok()?;
            i.next();
            Some(names)
        }
        _ => None,
    }
}

/// `grid-template: none | [ <'grid-template-rows'> /
/// <'grid-template-columns'> ] | [ <line-names>? <string> <track-size>?
/// <line-names>? ]+ [ / <explicit-track-list> ]?` (Grid 2 §7.4).
fn parse_grid_template_shorthand(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    if i.try_ident("none") {
        return Ok(vec![
            val(
                L::GridTemplateRows,
                Specified::GridTemplate(SpecGridTemplate::None),
            ),
            val(
                L::GridTemplateColumns,
                Specified::GridTemplate(SpecGridTemplate::None),
            ),
            val(L::GridTemplateAreas, Specified::GridAreas(None)),
        ]);
    }
    // rows / columns
    if let Ok(r) = i.try_parse(|i| {
        let rows = parse_grid_template(i, cx)?;
        if !i.try_delim('/') {
            return Err(ParseError);
        }
        let cols = parse_grid_template(i, cx)?;
        i.expect_exhausted()?;
        Ok(vec![
            val(L::GridTemplateRows, Specified::GridTemplate(rows)),
            val(L::GridTemplateColumns, Specified::GridTemplate(cols)),
            val(L::GridTemplateAreas, Specified::GridAreas(None)),
        ])
    }) {
        return Ok(r);
    }
    // The areas form.
    let mut strings: Vec<String> = Vec::new();
    let mut rows: Vec<SpecTrackItem> = Vec::new();
    loop {
        if let Some(names) = line_names(i) {
            if let Some(SpecTrackItem::LineNames(prev)) = rows.last_mut() {
                prev.extend(names);
            } else {
                rows.push(SpecTrackItem::LineNames(names));
            }
        }
        let Ok(s) = i.try_parse(|i| i.expect_string().map(str::to_string)) else {
            break;
        };
        strings.push(s);
        let size = i
            .try_parse(|i| parse_track_size(i, cx))
            .unwrap_or(SpecTrackSize::Breadth(super::grid::SpecBreadth::Auto));
        rows.push(SpecTrackItem::Track(size));
        if let Some(names) = line_names(i) {
            rows.push(SpecTrackItem::LineNames(names));
        }
        if strings.len() > 1000 {
            return Err(ParseError);
        }
    }
    if strings.is_empty() {
        return Err(ParseError);
    }
    let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
    let areas = areas_from_strings(&refs)?;
    let cols = if i.try_delim('/') {
        // <explicit-track-list>: no repeat().
        let t = parse_grid_template(i, cx)?;
        if let SpecGridTemplate::Tracks(items) = &t
            && items
                .iter()
                .any(|it| matches!(it, SpecTrackItem::Repeat(..)))
        {
            return Err(ParseError);
        }
        t
    } else {
        SpecGridTemplate::None
    };
    Ok(vec![
        val(
            L::GridTemplateRows,
            Specified::GridTemplate(SpecGridTemplate::Tracks(rows)),
        ),
        val(L::GridTemplateColumns, Specified::GridTemplate(cols)),
        val(L::GridTemplateAreas, Specified::GridAreas(Some(areas))),
    ])
}

/// `grid: <'grid-template'> | <'grid-template-rows'> / [ auto-flow &&
/// dense? ] <'grid-auto-columns'>? | [ auto-flow && dense? ]
/// <'grid-auto-rows'>? / <'grid-template-columns'>` (Grid 2 §7.8).
fn parse_grid_shorthand(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Expanded> {
    if let Ok(mut t) = i.try_parse(|i| {
        let t = parse_grid_template_shorthand(i, cx)?;
        i.expect_exhausted()?;
        Ok(t)
    }) {
        t.push((L::GridAutoRows, None));
        t.push((L::GridAutoColumns, None));
        t.push((L::GridAutoFlow, None));
        return Ok(t);
    }
    let auto_flow = |i: &mut Input<'_>| -> Option<bool> {
        let mut flow = false;
        let mut dense = false;
        for _ in 0..2 {
            if !flow && i.try_ident("auto-flow") {
                flow = true;
            } else if !dense && i.try_ident("dense") {
                dense = true;
            }
        }
        if flow { Some(dense) } else { None }
    };
    let none = || Specified::GridTemplate(SpecGridTemplate::None);
    if let Some(dense) = auto_flow(i) {
        let rows = parse_track_sizes(i, cx).ok();
        if !i.try_delim('/') {
            return Err(ParseError);
        }
        let cols = parse_grid_template(i, cx)?;
        return Ok(vec![
            val(L::GridTemplateRows, none()),
            val(L::GridTemplateColumns, Specified::GridTemplate(cols)),
            val(L::GridTemplateAreas, Specified::GridAreas(None)),
            (
                L::GridAutoRows,
                rows.map(|r| Specified::TrackSizes(Arc::from(r))),
            ),
            (L::GridAutoColumns, None),
            val(
                L::GridAutoFlow,
                Specified::GridAutoFlow(GridAutoFlow {
                    column: false,
                    dense,
                }),
            ),
        ]);
    }
    let rows = parse_grid_template(i, cx)?;
    if !i.try_delim('/') {
        return Err(ParseError);
    }
    let dense = auto_flow(i).ok_or(ParseError)?;
    let cols = parse_track_sizes(i, cx).ok();
    Ok(vec![
        val(L::GridTemplateRows, Specified::GridTemplate(rows)),
        val(L::GridTemplateColumns, none()),
        val(L::GridTemplateAreas, Specified::GridAreas(None)),
        (L::GridAutoRows, None),
        (
            L::GridAutoColumns,
            cols.map(|c| Specified::TrackSizes(Arc::from(c))),
        ),
        val(
            L::GridAutoFlow,
            Specified::GridAutoFlow(GridAutoFlow {
                column: true,
                dense,
            }),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn sh(s: Sh, v: &str) -> Option<Expanded> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let vals = parse_component_values(v);
        let mut i = Input::new(&vals);
        parse_shorthand(s, &mut i, &cx).ok()
    }

    fn get(e: &Expanded, l: L) -> Option<Specified> {
        e.iter().find(|(k, _)| *k == l).and_then(|(_, v)| v.clone())
    }

    #[test]
    fn box_shorthands() {
        let m = sh(Sh::Margin, "1px 2px 3px").unwrap();
        assert_eq!(
            get(&m, L::MarginLeft),
            Some(Specified::LengthOrAuto(Some(SpecLength::px(2.0))))
        );
        assert!(sh(Sh::Margin, "1px 2px 3px 4px 5px").is_none());
        assert!(sh(Sh::Padding, "-1px").is_none());
        let b = sh(Sh::Border, "1px solid red").unwrap();
        assert_eq!(b.len(), 17);
        assert_eq!(
            get(&b, L::BorderLeftStyle),
            Some(Specified::LineStyle(LineStyle::Solid))
        );
        let b = sh(Sh::BorderTop, "thick").unwrap();
        assert_eq!(
            get(&b, L::BorderTopWidth),
            Some(Specified::LineWidth(SpecLength::px(5.0)))
        );
        assert!(sh(Sh::Border, "solid solid").is_none());
        let r = sh(Sh::BorderRadius, "10px 20px / 5px").unwrap();
        assert_eq!(
            get(&r, L::BorderBottomLeftRadius),
            Some(Specified::Radius(SpecLength::px(20.0), SpecLength::px(5.0)))
        );
        let mi = sh(Sh::MarginInline, "auto 3px").unwrap();
        assert_eq!(
            get(&mi, L::MarginInlineStart),
            Some(Specified::LengthOrAuto(None))
        );
    }

    #[test]
    fn background() {
        // Backgrounds 3 §2.11 examples.
        let b = sh(Sh::Background, "url(\"chess.png\") gray 50% repeat fixed").unwrap();
        assert!(get(&b, L::BackgroundColor).is_some());
        let b = sh(Sh::Background, "url(a.png) center / cover no-repeat, linear-gradient(red, blue) padding-box content-box, white").unwrap();
        let Some(Specified::Images(imgs)) = get(&b, L::BackgroundImage) else {
            panic!()
        };
        assert_eq!(imgs.len(), 3);
        let Some(Specified::Boxes(o)) = get(&b, L::BackgroundOrigin) else {
            panic!()
        };
        assert_eq!(o[1], BoxArea::PaddingBox);
        let Some(Specified::Boxes(c)) = get(&b, L::BackgroundClip) else {
            panic!()
        };
        assert_eq!(c[1], BoxArea::ContentBox);
        assert!(
            sh(Sh::Background, "red, url(a.png)").is_none(),
            "color only in the last layer"
        );
        assert!(sh(Sh::Background, "none").is_some());
        assert!(sh(Sh::Background, "#fff").is_some());
        // Backgrounds 4: `text` is a `<bg-clip>`; a lone box sets the origin.
        let t = sh(
            Sh::Background,
            "linear-gradient(red, blue) content-box text",
        )
        .unwrap();
        let (Some(Specified::Boxes(o)), Some(Specified::Boxes(c))) =
            (get(&t, L::BackgroundOrigin), get(&t, L::BackgroundClip))
        else {
            panic!()
        };
        assert_eq!((o[0], c[0]), (BoxArea::ContentBox, BoxArea::Text));
        assert!(sh(Sh::Background, "red padding-box border-box text").is_none());
        let p = sh(Sh::BackgroundPosition, "right 10px bottom, center").unwrap();
        let Some(Specified::LengthList(xs)) = get(&p, L::BackgroundPositionX) else {
            panic!()
        };
        assert_eq!(xs.len(), 2);
    }

    #[test]
    fn misc_shorthands() {
        let f = sh(Sh::Flex, "1").unwrap();
        assert_eq!(
            get(&f, L::FlexBasis),
            Some(Specified::Size(super::super::longhands::SizeValue::Length(
                SpecLength::ZERO
            )))
        );
        let f = sh(Sh::Flex, "auto").unwrap();
        assert_eq!(
            get(&f, L::FlexGrow),
            Some(Specified::Number(SpecNumber::Value(1.0)))
        );
        let f = sh(Sh::Flex, "2 3 10%").unwrap();
        assert_eq!(
            get(&f, L::FlexShrink),
            Some(Specified::Number(SpecNumber::Value(3.0)))
        );
        assert!(sh(Sh::Flex, "0 0").is_some());
        let l = sh(Sh::ListStyle, "none").unwrap();
        assert_eq!(
            get(&l, L::ListStyleType),
            Some(Specified::ListStyleType(ListStyleType::None))
        );
        let l = sh(Sh::ListStyle, "inside square").unwrap();
        assert_eq!(get(&l, L::ListStyleImage), None);
        let t = sh(Sh::TextDecoration, "underline dotted red").unwrap();
        assert_eq!(
            get(&t, L::TextDecorationLine),
            Some(Specified::DecorationLine(TextDecorationLine::UNDERLINE))
        );
        assert!(sh(Sh::TextDecoration, "underline overline 2px").is_some());
        let w = sh(Sh::WhiteSpace, "pre-wrap").unwrap();
        assert_eq!(
            get(&w, L::TextWrapMode),
            Some(Specified::TextWrapMode(TextWrapMode::Wrap))
        );
        let w = sh(Sh::WhiteSpace, "preserve nowrap").unwrap();
        assert_eq!(
            get(&w, L::WhiteSpaceCollapse),
            Some(Specified::WhiteSpaceCollapse(WhiteSpaceCollapse::Preserve))
        );
        let o = sh(Sh::Overflow, "hidden auto").unwrap();
        assert_eq!(
            get(&o, L::OverflowY),
            Some(Specified::Overflow(Overflow::Auto))
        );
        let p = sh(Sh::PlaceItems, "center").unwrap();
        assert_eq!(
            get(&p, L::JustifyItems),
            Some(Specified::Align(Align::Center))
        );
        let p = sh(Sh::PlaceContent, "baseline").unwrap();
        assert_eq!(
            get(&p, L::JustifyContent),
            Some(Specified::Align(Align::Start))
        );
        let o = sh(Sh::Outline, "2px dashed blue").unwrap();
        assert_eq!(
            get(&o, L::OutlineStyle),
            Some(Specified::OutlineStyle(OutlineStyle::Line(
                LineStyle::Dashed
            )))
        );
        assert!(sh(Sh::Transition, "opacity 0.3s ease-in-out, transform 1s").is_some());
        assert!(sh(Sh::Animation, "spin 2s linear infinite").is_some());
    }

    #[test]
    fn grid_shorthands() {
        let g = sh(Sh::GridArea, "a").unwrap();
        assert_eq!(
            get(&g, L::GridColumnEnd),
            Some(Specified::GridLine(GridLine::Line(0, Some(Arc::from("a")))))
        );
        let g = sh(Sh::GridRow, "1 / span 2").unwrap();
        assert_eq!(
            get(&g, L::GridRowEnd),
            Some(Specified::GridLine(GridLine::Span(2, None)))
        );
        let g = sh(Sh::GridRow, "2").unwrap();
        assert_eq!(
            get(&g, L::GridRowEnd),
            Some(Specified::GridLine(GridLine::Auto))
        );
        // Grid 2 §7.4 example.
        let t = sh(
            Sh::GridTemplate,
            "[header-top] \"a a a\" [header-bottom] [main-top] \"b b b\" 1fr [main-bottom] / auto 1fr auto",
        )
        .unwrap();
        assert!(matches!(
            get(&t, L::GridTemplateAreas),
            Some(Specified::GridAreas(Some(_)))
        ));
        assert!(sh(Sh::GridTemplate, "100px 1fr / 50px 1fr auto").is_some());
        assert!(sh(Sh::Grid, "auto-flow / 1fr 1fr 1fr").is_some());
        assert!(sh(Sh::Grid, "auto-flow dense 40px / 1fr").is_some());
        assert!(sh(Sh::Grid, "100px 300px / auto-flow 200px").is_some());
        assert!(sh(Sh::Grid, "\"a b\" \"c d\"").is_some());
    }
}
