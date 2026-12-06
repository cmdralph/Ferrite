//! `border-image` and its longhands (CSS Backgrounds 3 §4), shared with
//! `mask-border` (CSS Masking 1 §8), whose values are parsed but not
//! stored.

use super::ParseCx;
use super::image::{SpecImage, parse_image};
use super::input::{Input, PResult, ParseError};
use super::numeric::{
    NumberOrPercent, Range, SpecLength, SpecNumber, UnitResolver, parse_length,
    parse_length_percentage, parse_number, parse_number_or_percentage,
};
use crate::values::{BorderImageOutset, BorderImageRepeat, BorderImageWidth, NumberOrPercentage};

/// A specified `border-image-width` side.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecBiWidth {
    Number(SpecNumber),
    Length(SpecLength),
    Auto,
}

/// A specified `border-image-outset` side.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecBiOutset {
    Number(SpecNumber),
    Length(SpecLength),
}

/// The longhands a `border-image` shorthand sets (`None` = initial).
#[derive(Clone, Debug, Default)]
pub(crate) struct BorderImageParts {
    pub source: Option<Option<SpecImage>>,
    pub slice: Option<([NumberOrPercent; 4], bool)>,
    pub width: Option<[SpecBiWidth; 4]>,
    pub outset: Option<[SpecBiOutset; 4]>,
    pub repeat: Option<(BorderImageRepeat, BorderImageRepeat)>,
}

/// Expand 1–4 values to `[top, right, bottom, left]`.
fn four<T: Clone>(v: &[T]) -> Option<[T; 4]> {
    let a = v.first()?.clone();
    let b = v.get(1).cloned().unwrap_or_else(|| a.clone());
    let c = v.get(2).cloned().unwrap_or_else(|| a.clone());
    let d = v.get(3).cloned().unwrap_or_else(|| b.clone());
    Some([a, b, c, d])
}

/// `border-image-slice: [ <number [0,∞]> | <percentage [0,∞]> ]{1,4} &&
/// fill?` (§4.3).
pub(crate) fn parse_border_image_slice(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<([NumberOrPercent; 4], bool)> {
    let mut fill = i.try_ident("fill");
    let mut v = Vec::with_capacity(4);
    while v.len() < 4 {
        match parse_number_or_percentage(i, cx, Range::NonNegative) {
            Ok(n) => v.push(n),
            Err(_) => break,
        }
    }
    let values = four(&v).ok_or(ParseError)?;
    if !fill {
        fill = i.try_ident("fill");
    }
    Ok((values, fill))
}

/// `border-image-width: [ <length-percentage [0,∞]> | <number [0,∞]> |
/// auto ]{1,4}` (§4.4).
pub(crate) fn parse_border_image_width(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<[SpecBiWidth; 4]> {
    let mut v = Vec::with_capacity(4);
    while v.len() < 4 {
        if i.try_ident("auto") {
            v.push(SpecBiWidth::Auto);
        } else if let Ok(n) = parse_number(i, cx, Range::NonNegative) {
            v.push(SpecBiWidth::Number(n));
        } else if let Ok(l) = parse_length_percentage(i, cx, Range::NonNegative) {
            v.push(SpecBiWidth::Length(l));
        } else {
            break;
        }
    }
    four(&v).ok_or(ParseError)
}

/// `border-image-outset: [ <length [0,∞]> | <number [0,∞]> ]{1,4}` (§4.6).
pub(crate) fn parse_border_image_outset(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<[SpecBiOutset; 4]> {
    let mut v = Vec::with_capacity(4);
    while v.len() < 4 {
        if let Ok(n) = parse_number(i, cx, Range::NonNegative) {
            v.push(SpecBiOutset::Number(n));
        } else if let Ok(l) = parse_length(i, cx, Range::NonNegative) {
            v.push(SpecBiOutset::Length(l));
        } else {
            break;
        }
    }
    four(&v).ok_or(ParseError)
}

const REPEATS: &[(&str, BorderImageRepeat)] = &[
    ("stretch", BorderImageRepeat::Stretch),
    ("repeat", BorderImageRepeat::Repeat),
    ("round", BorderImageRepeat::Round),
    ("space", BorderImageRepeat::Space),
];

/// `border-image-repeat: [ stretch | repeat | round | space ]{1,2}`
/// (§4.5): one value applies to both axes.
pub(crate) fn parse_border_image_repeat(
    i: &mut Input<'_>,
) -> PResult<(BorderImageRepeat, BorderImageRepeat)> {
    let h = i.try_keyword(REPEATS).ok_or(ParseError)?;
    let v = i.try_keyword(REPEATS).unwrap_or(h);
    Ok((h, v))
}

/// `border-image: <'border-image-source'> || <'border-image-slice'> [ /
/// <'border-image-width'> | / <'border-image-width'>? /
/// <'border-image-outset'> ]? || <'border-image-repeat'>` (§4.7).
pub(crate) fn parse_border_image_shorthand(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<BorderImageParts> {
    let mut parts = BorderImageParts::default();
    let mut any = false;
    for _ in 0..3 {
        if parts.source.is_none() {
            if i.try_ident("none") {
                parts.source = Some(None);
                any = true;
                continue;
            }
            if let Ok(img) = i.try_parse(|i| parse_image(i, cx)) {
                parts.source = Some(Some(img));
                any = true;
                continue;
            }
        }
        if parts.slice.is_none()
            && let Ok(s) = i.try_parse(|i| parse_border_image_slice(i, cx))
        {
            parts.slice = Some(s);
            any = true;
            if i.try_delim('/') {
                let w = i.try_parse(|i| parse_border_image_width(i, cx)).ok();
                let has_w = w.is_some();
                parts.width = w;
                if i.try_delim('/') {
                    parts.outset = Some(parse_border_image_outset(i, cx)?);
                } else if !has_w {
                    return Err(ParseError);
                }
            }
            continue;
        }
        if parts.repeat.is_none()
            && let Ok(r) = i.try_parse(parse_border_image_repeat)
        {
            parts.repeat = Some(r);
            any = true;
            continue;
        }
        break;
    }
    if any { Ok(parts) } else { Err(ParseError) }
}

pub(crate) fn compute_slice(
    v: &[NumberOrPercent; 4],
    r: &dyn UnitResolver,
) -> [NumberOrPercentage; 4] {
    v.clone().map(|n| match n {
        NumberOrPercent::Number(n) => NumberOrPercentage::Number(n.compute(r).max(0.0)),
        NumberOrPercent::Percent(p) => NumberOrPercentage::Percent(p.compute(r).max(0.0)),
    })
}

pub(crate) fn compute_width(v: &[SpecBiWidth; 4], r: &dyn UnitResolver) -> [BorderImageWidth; 4] {
    v.clone().map(|w| match w {
        SpecBiWidth::Number(n) => BorderImageWidth::Number(n.compute(r).max(0.0)),
        SpecBiWidth::Length(l) => BorderImageWidth::Length(l.compute(r)),
        SpecBiWidth::Auto => BorderImageWidth::Auto,
    })
}

pub(crate) fn compute_outset(
    v: &[SpecBiOutset; 4],
    r: &dyn UnitResolver,
) -> [BorderImageOutset; 4] {
    v.clone().map(|o| match o {
        SpecBiOutset::Number(n) => BorderImageOutset::Number(n.compute(r).max(0.0)),
        SpecBiOutset::Length(l) => BorderImageOutset::Px(l.compute_px(r).max(0.0)),
    })
}
