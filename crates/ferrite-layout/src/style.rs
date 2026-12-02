//! Helpers that turn computed values ([`ComputedStyle`]) into used lengths.
//!
//! Every length leaving this module is finite and clamped to
//! [`MAX_LENGTH`] so hostile values (`1e30px`, `calc()` overflow, NaN) can
//! never poison layout arithmetic.

use ferrite_css::ComputedStyle;
use ferrite_css::values::{
    LengthPercentage, LengthPercentageOrAuto, LineStyle, MaxSize, Overflow, Size,
};
use ferrite_gfx::SideOffsets;

/// Largest magnitude of any used length, in CSS px (about 1e7, as browsers
/// clamp layout units).
pub(crate) const MAX_LENGTH: f32 = 1.0e7;

/// Clamp to `[-MAX_LENGTH, MAX_LENGTH]`; NaN becomes 0.
#[inline]
pub(crate) fn clamp_len(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_LENGTH, MAX_LENGTH)
    }
}

/// Clamp to `[0, MAX_LENGTH]`; NaN becomes 0.
#[inline]
pub(crate) fn non_neg(v: f32) -> f32 {
    clamp_len(v).max(0.0)
}

/// Resolve a `<length-percentage>` against `basis`.
#[inline]
pub(crate) fn lp(v: &LengthPercentage, basis: f32) -> f32 {
    clamp_len(v.resolve(clamp_len(basis)))
}

/// Resolve against a possibly indefinite basis.
#[inline]
pub(crate) fn lp_opt(v: &LengthPercentage, basis: Option<f32>) -> Option<f32> {
    v.resolve_opt(basis.map(clamp_len)).map(clamp_len)
}

/// Used border widths (CSS Backgrounds 3 §3.3: 0 when the style is `none`
/// or `hidden`).
pub(crate) fn border(style: &ComputedStyle) -> SideOffsets {
    let w = |i: usize| {
        style
            .border
            .sides
            .get(i)
            .map(|s| {
                if matches!(s.style, LineStyle::None | LineStyle::Hidden) {
                    0.0
                } else {
                    non_neg(s.width)
                }
            })
            .unwrap_or(0.0)
    };
    SideOffsets::new(w(0), w(1), w(2), w(3))
}

/// Used padding; percentages refer to the containing block's width
/// (CSS 2.1 §8.4). Negative values are invalid and clamp to 0.
pub(crate) fn padding(style: &ComputedStyle, cb_width: f32) -> SideOffsets {
    let p = &style.spacing.padding;
    SideOffsets::new(
        non_neg(lp(&p[0], cb_width)),
        non_neg(lp(&p[1], cb_width)),
        non_neg(lp(&p[2], cb_width)),
        non_neg(lp(&p[3], cb_width)),
    )
}

/// Margins with `auto` as `None`; percentages refer to the containing
/// block's width (CSS 2.1 §8.3).
pub(crate) fn margins(style: &ComputedStyle, cb_width: f32) -> [Option<f32>; 4] {
    let m = &style.spacing.margin;
    let r = |v: &LengthPercentageOrAuto| match v {
        LengthPercentageOrAuto::Auto => None,
        LengthPercentageOrAuto::Length(l) => Some(lp(l, cb_width)),
    };
    [r(&m[0]), r(&m[1]), r(&m[2]), r(&m[3])]
}

/// Margins with `auto` treated as 0.
pub(crate) fn margins_zero_auto(style: &ComputedStyle, cb_width: f32) -> SideOffsets {
    let m = margins(style, cb_width);
    SideOffsets::new(
        m[0].unwrap_or(0.0),
        m[1].unwrap_or(0.0),
        m[2].unwrap_or(0.0),
        m[3].unwrap_or(0.0),
    )
}

/// An inset (`top`/`right`/`bottom`/`left`, index 0..4) or `None` for auto.
pub(crate) fn inset(style: &ComputedStyle, i: usize, basis: f32) -> Option<f32> {
    match style.box_.inset.get(i) {
        Some(LengthPercentageOrAuto::Length(l)) => Some(lp(l, basis)),
        _ => None,
    }
}

/// Padding + border on the horizontal axis.
#[inline]
pub(crate) fn pb_h(p: &SideOffsets, b: &SideOffsets) -> f32 {
    p.left + p.right + b.left + b.right
}

/// Padding + border on the vertical axis.
#[inline]
pub(crate) fn pb_v(p: &SideOffsets, b: &SideOffsets) -> f32 {
    p.top + p.bottom + b.top + b.bottom
}

/// A `width`/`height`-like size resolved to a length, when it is one.
/// Keywords (`min-content`, ...) return `None`; the caller handles them.
pub(crate) fn size_length(s: &Size, basis: Option<f32>) -> Option<f32> {
    match s {
        Size::Length(l) => lp_opt(l, basis),
        _ => None,
    }
}

#[allow(dead_code)]
pub(crate) fn max_size_length(s: &MaxSize, basis: Option<f32>) -> Option<f32> {
    match s {
        MaxSize::Length(l) => lp_opt(l, basis),
        _ => None,
    }
}

/// Convert a specified size to a content-box size (CSS Box Sizing 3 §4.1:
/// `box-sizing: border-box` subtracts padding and border, floored at 0).
#[inline]
pub(crate) fn to_content(style: &ComputedStyle, v: f32, pb: f32) -> f32 {
    match style.box_.box_sizing {
        ferrite_css::values::BoxSizing::ContentBox => non_neg(v),
        ferrite_css::values::BoxSizing::BorderBox => non_neg(v - pb),
    }
}

/// Clamp a content size by `min-*`/`max-*` (already converted to content
/// sizes). `max` loses to `min` (CSS 2.1 §10.4 / §10.7).
#[inline]
pub(crate) fn clamp_min_max(v: f32, min: f32, max: Option<f32>) -> f32 {
    let v = match max {
        Some(m) if v > m => m,
        _ => v,
    };
    non_neg(v.max(min))
}

/// Overflow values after the viewport propagation rule (CSS Overflow 3
/// §3.3): propagated boxes use `visible`.
pub(crate) fn is_scroll_container(x: Overflow, y: Overflow) -> bool {
    x.is_scrollable() || y.is_scrollable()
}

/// True if either axis clips (scroll containers and `overflow: clip`).
pub(crate) fn clips(x: Overflow, y: Overflow) -> bool {
    x != Overflow::Visible || y != Overflow::Visible
}

/// Bits of an `f32` for cache keys (NaN-free inputs, so bitwise equality is
/// value equality except for ±0, which is harmless).
#[inline]
pub(crate) fn key(v: f32) -> u32 {
    v.to_bits()
}

#[inline]
pub(crate) fn key_opt(v: Option<f32>) -> u64 {
    match v {
        Some(v) => u64::from(v.to_bits()) | (1 << 32),
        None => 0,
    }
}
