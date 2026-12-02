//! Shadows (Backgrounds 3 §6, Text Decoration 3 §4), transforms (CSS
//! Transforms 1 §7 and Transforms 2 §6–§7 for 3D functions and the
//! individual `translate`/`rotate`/`scale` properties) and filters
//! (Filter Effects 1 §5).

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::color::{SpecColor, parse_color};
use super::image::parse_url;
use super::input::{Input, MAX_LIST_ITEMS, PResult, ParseError};
use super::numeric::{
    Range, SpecLength, SpecNumber, parse_angle, parse_length, parse_length_percentage,
    parse_number, parse_number_or_percentage,
};
use super::{CompCx, ParseCx};
use crate::values::{ColorValue, FilterFunction, Shadow, TransformFunction};

// ---------------------------------------------------------------------------
// Shadows
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpecShadow {
    pub x: SpecLength,
    pub y: SpecLength,
    pub blur: SpecLength,
    pub spread: SpecLength,
    pub color: Option<SpecColor>,
    pub inset: bool,
}

impl SpecShadow {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> Shadow {
        Shadow {
            offset_x: self.x.compute_px(cx.units),
            offset_y: self.y.compute_px(cx.units),
            blur: self.blur.compute_px(cx.units).max(0.0),
            spread: self.spread.compute_px(cx.units),
            color: self.color.as_ref().map_or(ColorValue::CurrentColor, |c| {
                c.compute(cx.dark, cx.current_color)
            }),
            inset: self.inset,
        }
    }
}

/// `<shadow> = <color>? && [ <length>{2} <length [0,∞]>? <length>? ] &&
/// inset?` (Backgrounds 3 §6.1); for `text-shadow` (`box = false`) no
/// spread and no `inset`.
pub(crate) fn parse_shadow(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    box_shadow: bool,
) -> PResult<SpecShadow> {
    let mut color = None;
    let mut lengths: Option<(SpecLength, SpecLength, SpecLength, SpecLength)> = None;
    let mut inset = false;
    for _ in 0..3 {
        if box_shadow && !inset && i.try_ident("inset") {
            inset = true;
            continue;
        }
        if color.is_none()
            && let Ok(c) = parse_color(i, cx)
        {
            color = Some(c);
            continue;
        }
        if lengths.is_none()
            && let Ok(x) = parse_length(i, cx, Range::All)
        {
            let y = parse_length(i, cx, Range::All)?;
            let blur = parse_length(i, cx, Range::NonNegative).ok();
            let spread = if box_shadow && blur.is_some() {
                parse_length(i, cx, Range::All).ok()
            } else {
                None
            };
            lengths = Some((
                x,
                y,
                blur.unwrap_or(SpecLength::ZERO),
                spread.unwrap_or(SpecLength::ZERO),
            ));
            continue;
        }
        break;
    }
    let (x, y, blur, spread) = lengths.ok_or(ParseError)?;
    Ok(SpecShadow {
        x,
        y,
        blur,
        spread,
        color,
        inset,
    })
}

/// `none | <shadow>#`.
pub(crate) fn parse_shadow_list(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    box_shadow: bool,
) -> PResult<Arc<[SpecShadow]>> {
    if i.try_ident("none") {
        return Ok(Arc::from(Vec::new()));
    }
    Ok(Arc::from(
        i.parse_comma_list(|i| parse_shadow(i, cx, box_shadow))?,
    ))
}

// ---------------------------------------------------------------------------
// Transforms
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecTransform {
    Matrix([f32; 6]),
    Matrix3d(Box<[f32; 16]>),
    Translate(SpecLength, SpecLength, Option<SpecLength>),
    /// Scale factors (percentages already divided by 100).
    Scale(f32, f32, Option<f32>),
    /// Degrees.
    Rotate(SpecNumber),
    /// Axis and degrees.
    Rotate3d(f32, f32, f32, SpecNumber),
    /// Degrees.
    Skew(SpecNumber, SpecNumber),
    /// `None` = `perspective(none)`.
    Perspective(Option<SpecLength>),
}

fn number_list<const N: usize>(
    args: &[crate::syntax::ComponentValue],
    cx: &ParseCx<'_>,
) -> PResult<[f32; N]> {
    Input::parse_nested(args, |a| {
        let mut out = [0.0f32; N];
        for (k, slot) in out.iter_mut().enumerate() {
            if k > 0 {
                a.expect_comma()?;
            }
            *slot = parse_number(a, cx, Range::All)?
                .constant()
                .ok_or(ParseError)?;
        }
        Ok(out)
    })
}

fn scale_value(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<f32> {
    parse_number_or_percentage(i, cx, Range::All)?
        .constant(1.0)
        .ok_or(ParseError)
}

/// One `<transform-function>` (Transforms 1 §7.1, Transforms 2 §7).
fn parse_transform_function(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecTransform> {
    let (name, args) = i.expect_function()?;
    let name = name.to_ascii_lowercase();
    let lp = |a: &mut Input<'_>| parse_length_percentage(a, cx, Range::All);
    let angle = |a: &mut Input<'_>| parse_angle(a, cx, true);
    let r = match name.as_str() {
        "matrix" => SpecTransform::Matrix(number_list::<6>(args, cx)?),
        "matrix3d" => SpecTransform::Matrix3d(Box::new(number_list::<16>(args, cx)?)),
        "translate" => Input::parse_nested(args, |a| {
            let x = lp(a)?;
            let y = if a.try_comma() {
                lp(a)?
            } else {
                SpecLength::ZERO
            };
            Ok(SpecTransform::Translate(x, y, None))
        })?,
        "translatex" => {
            SpecTransform::Translate(Input::parse_nested(args, lp)?, SpecLength::ZERO, None)
        }
        "translatey" => {
            SpecTransform::Translate(SpecLength::ZERO, Input::parse_nested(args, lp)?, None)
        }
        "translatez" => SpecTransform::Translate(
            SpecLength::ZERO,
            SpecLength::ZERO,
            Some(Input::parse_nested(args, |a| {
                parse_length(a, cx, Range::All)
            })?),
        ),
        "translate3d" => Input::parse_nested(args, |a| {
            let x = lp(a)?;
            a.expect_comma()?;
            let y = lp(a)?;
            a.expect_comma()?;
            let z = parse_length(a, cx, Range::All)?;
            Ok(SpecTransform::Translate(x, y, Some(z)))
        })?,
        "scale" => Input::parse_nested(args, |a| {
            let x = scale_value(a, cx)?;
            let y = if a.try_comma() {
                scale_value(a, cx)?
            } else {
                x
            };
            Ok(SpecTransform::Scale(x, y, None))
        })?,
        "scalex" => SpecTransform::Scale(
            Input::parse_nested(args, |a| scale_value(a, cx))?,
            1.0,
            None,
        ),
        "scaley" => SpecTransform::Scale(
            1.0,
            Input::parse_nested(args, |a| scale_value(a, cx))?,
            None,
        ),
        "scalez" => SpecTransform::Scale(
            1.0,
            1.0,
            Some(Input::parse_nested(args, |a| scale_value(a, cx))?),
        ),
        "scale3d" => Input::parse_nested(args, |a| {
            let x = scale_value(a, cx)?;
            a.expect_comma()?;
            let y = scale_value(a, cx)?;
            a.expect_comma()?;
            let z = scale_value(a, cx)?;
            Ok(SpecTransform::Scale(x, y, Some(z)))
        })?,
        "rotate" | "rotatez" => SpecTransform::Rotate(Input::parse_nested(args, angle)?),
        "rotatex" => SpecTransform::Rotate3d(1.0, 0.0, 0.0, Input::parse_nested(args, angle)?),
        "rotatey" => SpecTransform::Rotate3d(0.0, 1.0, 0.0, Input::parse_nested(args, angle)?),
        "rotate3d" => Input::parse_nested(args, |a| {
            let mut v = [0.0f32; 3];
            for slot in &mut v {
                *slot = parse_number(a, cx, Range::All)?
                    .constant()
                    .ok_or(ParseError)?;
                a.expect_comma()?;
            }
            let ang = angle(a)?;
            Ok(SpecTransform::Rotate3d(v[0], v[1], v[2], ang))
        })?,
        "skew" => Input::parse_nested(args, |a| {
            let x = angle(a)?;
            let y = if a.try_comma() {
                angle(a)?
            } else {
                SpecNumber::Value(0.0)
            };
            Ok(SpecTransform::Skew(x, y))
        })?,
        "skewx" => SpecTransform::Skew(Input::parse_nested(args, angle)?, SpecNumber::Value(0.0)),
        "skewy" => SpecTransform::Skew(SpecNumber::Value(0.0), Input::parse_nested(args, angle)?),
        "perspective" => Input::parse_nested(args, |a| {
            if a.try_ident("none") {
                return Ok(SpecTransform::Perspective(None));
            }
            Ok(SpecTransform::Perspective(Some(parse_length(
                a,
                cx,
                Range::NonNegative,
            )?)))
        })?,
        _ => return Err(ParseError),
    };
    Ok(r)
}

/// `transform: none | <transform-list>`.
pub(crate) fn parse_transform(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<Arc<[SpecTransform]>> {
    if i.try_ident("none") {
        return Ok(Arc::from(Vec::new()));
    }
    let mut list = Vec::new();
    while i.peek_function_name().is_some() {
        list.push(parse_transform_function(i, cx)?);
        if list.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if list.is_empty() {
        return Err(ParseError);
    }
    if list.iter().any(is_3d) {
        report(
            CompatArea::Css,
            "3D transform functions",
            "rendered flattened",
        );
    }
    Ok(Arc::from(list))
}

fn is_3d(t: &SpecTransform) -> bool {
    match t {
        SpecTransform::Matrix3d(_)
        | SpecTransform::Rotate3d(..)
        | SpecTransform::Perspective(_) => true,
        SpecTransform::Translate(_, _, z) => z.is_some(),
        SpecTransform::Scale(_, _, z) => z.is_some(),
        _ => false,
    }
}

fn mat3d_identity() -> [f32; 16] {
    let mut m = [0.0; 16];
    m[0] = 1.0;
    m[5] = 1.0;
    m[10] = 1.0;
    m[15] = 1.0;
    m
}

/// `rotate3d()` matrix (Transforms 2 §12), column-major like `matrix3d()`.
fn rotate3d_matrix(x: f32, y: f32, z: f32, deg: f32) -> [f32; 16] {
    let len = (x * x + y * y + z * z).sqrt();
    if len == 0.0 || !len.is_finite() {
        return mat3d_identity();
    }
    let (x, y, z) = (x / len, y / len, z / len);
    let a = deg.to_radians();
    let sc = (a / 2.0).sin() * (a / 2.0).cos();
    let sq = (a / 2.0).sin().powi(2);
    let mut m = mat3d_identity();
    m[0] = 1.0 - 2.0 * (y * y + z * z) * sq;
    m[1] = 2.0 * (x * y * sq + z * sc);
    m[2] = 2.0 * (x * z * sq - y * sc);
    m[4] = 2.0 * (x * y * sq - z * sc);
    m[5] = 1.0 - 2.0 * (x * x + z * z) * sq;
    m[6] = 2.0 * (y * z * sq + x * sc);
    m[8] = 2.0 * (x * z * sq + y * sc);
    m[9] = 2.0 * (y * z * sq - x * sc);
    m[10] = 1.0 - 2.0 * (x * x + y * y) * sq;
    m
}

/// Computed transform list: angles in radians, lengths in px (percentages
/// kept), 3D functions as `Matrix3d`/`Perspective`.
pub(crate) fn compute_transform(
    list: &[SpecTransform],
    cx: &CompCx<'_>,
    out: &mut Vec<TransformFunction>,
) {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    for t in list {
        match t {
            SpecTransform::Matrix(m) => out.push(TransformFunction::Matrix(m.map(finite))),
            SpecTransform::Matrix3d(m) => {
                out.push(TransformFunction::Matrix3d(Box::new(m.map(finite))))
            }
            SpecTransform::Translate(x, y, z) => {
                out.push(TransformFunction::Translate(
                    x.compute(cx.units),
                    y.compute(cx.units),
                ));
                if let Some(z) = z {
                    let mut m = mat3d_identity();
                    m[14] = z.compute_px(cx.units);
                    out.push(TransformFunction::Matrix3d(Box::new(m)));
                }
            }
            SpecTransform::Scale(x, y, z) => {
                out.push(TransformFunction::Scale(finite(*x), finite(*y)));
                if let Some(z) = z {
                    let mut m = mat3d_identity();
                    m[10] = finite(*z);
                    out.push(TransformFunction::Matrix3d(Box::new(m)));
                }
            }
            SpecTransform::Rotate(a) => out.push(TransformFunction::Rotate(finite(
                a.compute(cx.units).to_radians(),
            ))),
            SpecTransform::Rotate3d(x, y, z, a) => {
                let deg = a.compute(cx.units);
                if *x == 0.0 && *y == 0.0 && *z > 0.0 {
                    out.push(TransformFunction::Rotate(finite(deg.to_radians())));
                } else {
                    out.push(TransformFunction::Matrix3d(Box::new(
                        rotate3d_matrix(*x, *y, *z, deg).map(finite),
                    )));
                }
            }
            SpecTransform::Skew(a, b) => out.push(TransformFunction::Skew(
                finite(a.compute(cx.units).to_radians()),
                finite(b.compute(cx.units).to_radians()),
            )),
            SpecTransform::Perspective(d) => out.push(TransformFunction::Perspective(
                d.as_ref().map_or(f32::INFINITY, |d| d.compute_px(cx.units)),
            )),
        }
    }
}

/// `translate: none | <length-percentage> [ <length-percentage> <length>? ]?`
/// (Transforms 2 §6.1).
pub(crate) fn parse_translate(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<Option<SpecTransform>> {
    if i.try_ident("none") {
        return Ok(None);
    }
    let x = parse_length_percentage(i, cx, Range::All)?;
    let (y, z) = match parse_length_percentage(i, cx, Range::All) {
        Ok(y) => (y, parse_length(i, cx, Range::All).ok()),
        Err(_) => (SpecLength::ZERO, None),
    };
    if z.is_some() {
        report(
            CompatArea::Css,
            "3D transform functions",
            "translate with z",
        );
    }
    Ok(Some(SpecTransform::Translate(x, y, z)))
}

/// `rotate: none | <angle> | [ x | y | z | <number>{3} ] && <angle>`
/// (Transforms 2 §6.2).
pub(crate) fn parse_rotate(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Option<SpecTransform>> {
    if i.try_ident("none") {
        return Ok(None);
    }
    let axis_first = |i: &mut Input<'_>| -> PResult<Option<[f32; 3]>> {
        if let Some(a) = i.try_keyword(&[
            ("x", [1.0, 0.0, 0.0]),
            ("y", [0.0, 1.0, 0.0]),
            ("z", [0.0, 0.0, 1.0]),
        ]) {
            return Ok(Some(a));
        }
        i.try_parse(|i| {
            let mut v = [0.0f32; 3];
            for slot in &mut v {
                *slot = parse_number(i, cx, Range::All)?
                    .constant()
                    .ok_or(ParseError)?;
            }
            Ok(Some(v))
        })
        .or(Ok(None))
    };
    let mut axis = axis_first(i)?;
    let angle = parse_angle(i, cx, false)?;
    if axis.is_none() {
        axis = axis_first(i)?;
    }
    Ok(Some(match axis {
        None | Some([0.0, 0.0, _]) => SpecTransform::Rotate(angle),
        Some([x, y, z]) => {
            report(
                CompatArea::Css,
                "3D transform functions",
                "rotate with an axis",
            );
            SpecTransform::Rotate3d(x, y, z, angle)
        }
    }))
}

/// `scale: none | [ <number> | <percentage> ]{1,3}` (Transforms 2 §6.3).
pub(crate) fn parse_scale(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Option<SpecTransform>> {
    if i.try_ident("none") {
        return Ok(None);
    }
    let x = scale_value(i, cx)?;
    let y = scale_value(i, cx).ok();
    let z = if y.is_some() {
        scale_value(i, cx).ok()
    } else {
        None
    };
    if z.is_some() {
        report(CompatArea::Css, "3D transform functions", "scale with z");
    }
    Ok(Some(SpecTransform::Scale(x, y.unwrap_or(x), z)))
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecFilter {
    Blur(SpecLength),
    Brightness(f32),
    Contrast(f32),
    DropShadow(SpecShadow),
    Grayscale(f32),
    /// Degrees.
    HueRotate(SpecNumber),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    Url(Arc<str>),
}

impl SpecFilter {
    fn compute(&self, cx: &CompCx<'_>) -> FilterFunction {
        match self {
            SpecFilter::Blur(l) => FilterFunction::Blur(l.compute_px(cx.units).max(0.0)),
            SpecFilter::Brightness(v) => FilterFunction::Brightness(*v),
            SpecFilter::Contrast(v) => FilterFunction::Contrast(*v),
            SpecFilter::DropShadow(s) => FilterFunction::DropShadow(s.compute(cx)),
            SpecFilter::Grayscale(v) => FilterFunction::Grayscale(v.min(1.0)),
            SpecFilter::HueRotate(a) => FilterFunction::HueRotate(a.compute(cx.units).to_radians()),
            SpecFilter::Invert(v) => FilterFunction::Invert(v.min(1.0)),
            SpecFilter::Opacity(v) => FilterFunction::Opacity(v.min(1.0)),
            SpecFilter::Saturate(v) => FilterFunction::Saturate(*v),
            SpecFilter::Sepia(v) => FilterFunction::Sepia(v.min(1.0)),
            SpecFilter::Url(u) => FilterFunction::Url(Arc::clone(u)),
        }
    }
}

pub(crate) fn compute_filters(list: &[SpecFilter], cx: &CompCx<'_>) -> Arc<[FilterFunction]> {
    list.iter().map(|f| f.compute(cx)).collect()
}

/// `filter: none | <filter-value-list>` (Filter Effects 1 §5).
pub(crate) fn parse_filter(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Arc<[SpecFilter]>> {
    if i.try_ident("none") {
        return Ok(Arc::from(Vec::new()));
    }
    let mut list = Vec::new();
    loop {
        if let Ok(u) = parse_url(i, cx) {
            list.push(SpecFilter::Url(u));
        } else if i.peek_function_name().is_some() {
            list.push(parse_filter_function(i, cx)?);
        } else {
            break;
        }
        if list.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if list.is_empty() {
        return Err(ParseError);
    }
    if list.iter().any(|f| matches!(f, SpecFilter::Url(_))) {
        report(CompatArea::Css, "filter: url()", "SVG filter references");
    }
    Ok(Arc::from(list))
}

fn parse_filter_function(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecFilter> {
    let (name, args) = i.expect_function()?;
    let name = name.to_ascii_lowercase();
    // `<number [0,∞]> | <percentage [0,∞]>`, defaulting to `default` when
    // omitted.
    let amount = |default: f32| -> PResult<f32> {
        Input::parse_nested(args, |a| {
            if a.is_exhausted() {
                return Ok(default);
            }
            parse_number_or_percentage(a, cx, Range::NonNegative)?
                .constant(1.0)
                .ok_or(ParseError)
        })
    };
    Ok(match name.as_str() {
        "blur" => SpecFilter::Blur(Input::parse_nested(args, |a| {
            if a.is_exhausted() {
                Ok(SpecLength::ZERO)
            } else {
                parse_length(a, cx, Range::NonNegative)
            }
        })?),
        "brightness" => SpecFilter::Brightness(amount(1.0)?),
        "contrast" => SpecFilter::Contrast(amount(1.0)?),
        "grayscale" => SpecFilter::Grayscale(amount(1.0)?),
        "invert" => SpecFilter::Invert(amount(1.0)?),
        "opacity" => SpecFilter::Opacity(amount(1.0)?),
        "saturate" => SpecFilter::Saturate(amount(1.0)?),
        "sepia" => SpecFilter::Sepia(amount(1.0)?),
        "hue-rotate" => SpecFilter::HueRotate(Input::parse_nested(args, |a| {
            if a.is_exhausted() {
                Ok(SpecNumber::Value(0.0))
            } else {
                parse_angle(a, cx, true)
            }
        })?),
        "drop-shadow" => {
            SpecFilter::DropShadow(Input::parse_nested(args, |a| parse_shadow(a, cx, false))?)
        }
        _ => return Err(ParseError),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn with<T>(s: &str, f: impl FnOnce(&mut Input<'_>, &ParseCx<'_>) -> PResult<T>) -> Option<T> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = f(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(r)
    }

    #[test]
    fn shadows() {
        // Backgrounds 3 §6.1 examples.
        let s = with(
            "64px 64px 12px 40px rgba(0,0,0,0.4), 12px 12px 0px 8px rgba(0,0,0,0.4) inset",
            |i, cx| parse_shadow_list(i, cx, true),
        )
        .unwrap();
        assert_eq!(s.len(), 2);
        assert!(s[1].inset);
        assert_eq!(s[0].spread, SpecLength::px(40.0));
        assert!(with("inset red 1px 2px", |i, cx| parse_shadow(i, cx, true)).is_some());
        assert!(
            with("1px 2px 3px 4px", |i, cx| parse_shadow(i, cx, false)).is_none(),
            "no spread in text-shadow"
        );
        assert!(
            with("1px 2px -3px", |i, cx| parse_shadow(i, cx, true)).is_none(),
            "negative blur"
        );
        assert!(with("1px", |i, cx| parse_shadow(i, cx, true)).is_none());
    }

    #[test]
    fn transforms() {
        let t = with(
            "translate(10px, 50%) rotate(45deg) scale(2) skewX(0)",
            parse_transform,
        )
        .unwrap();
        assert_eq!(t.len(), 4);
        assert!(with("rotate(45)", parse_transform).is_none());
        assert!(
            with("rotate(0)", parse_transform).is_some(),
            "unitless zero angle"
        );
        assert!(with("matrix(1, 0, 0, 1, 10, 20)", parse_transform).is_some());
        assert!(with("matrix(1, 0, 0, 1, 10)", parse_transform).is_none());
        assert!(
            with(
                "translate3d(1px, 2px, 3px) rotateY(10deg) perspective(100px)",
                parse_transform
            )
            .is_some()
        );
        assert!(with("none", parse_transform).unwrap().is_empty());
        assert!(with("rotate(45deg),", parse_transform).is_none());
        assert!(with("y 45deg", parse_rotate).is_some());
        assert!(with("45deg 1 1 0", parse_rotate).is_some());
        assert!(with("150% 2", parse_scale).is_some());
    }

    #[test]
    fn filters() {
        let f = with(
            "blur(2px) brightness(150%) drop-shadow(1px 1px red) hue-rotate(90deg) grayscale()",
            parse_filter,
        )
        .unwrap();
        assert_eq!(f.len(), 5);
        assert_eq!(f[1], SpecFilter::Brightness(1.5));
        assert!(with("blur(-1px)", parse_filter).is_none());
        assert!(with("brightness(-1)", parse_filter).is_none());
        assert!(with("url(#f) blur(1px)", parse_filter).is_some());
    }
}
