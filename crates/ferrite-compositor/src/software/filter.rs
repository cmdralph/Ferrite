//! CSS filter functions applied to a group's offscreen pixmap
//! (Filter Effects 1 §6 "Filter Functions", defined by the primitive
//! equivalents in §13.1). Per §6 they operate in sRGB, not linearRGB.
//! Lengths are in the group's local space and arrive here pre-scaled to
//! device pixels.

use ferrite_gfx::Point;
use ferrite_paint::Filter;
use tiny_skia::{Pixmap, Transform};

use super::blur::{Edge, blur_a8, blur_extent, blur_rgba};
use super::gradient::premul;
use super::target::mul255;

/// Largest blur standard deviation honoured, in device pixels.
pub(crate) const MAX_FILTER_SIGMA: f32 = 400.0;

/// Sanitized standard deviation in device pixels.
pub(crate) fn device_sigma(sigma: f32, scale: f32) -> f32 {
    let s = sigma * scale;
    if s.is_finite() && s > 0.0 {
        s.min(MAX_FILTER_SIGMA)
    } else {
        0.0
    }
}

/// How far (local units) a filter list can move painted pixels: 3σ for blurs
/// plus the drop-shadow offsets. Matches the driver's `filter_outset`.
pub(crate) fn filter_outset(filters: &[Filter]) -> (f32, f32) {
    let mut ox: f32 = 0.0;
    let mut oy: f32 = 0.0;
    let fin = |v: f32| if v.is_finite() { v } else { 0.0 };
    for f in filters {
        match f {
            Filter::Blur(r) => {
                ox += 3.0 * fin(*r).max(0.0);
                oy += 3.0 * fin(*r).max(0.0);
            }
            Filter::DropShadow { offset, blur, .. } => {
                ox += 3.0 * fin(*blur).max(0.0) + fin(offset.x).abs();
                oy += 3.0 * fin(*blur).max(0.0) + fin(offset.y).abs();
            }
            _ => {}
        }
    }
    (ox.min(1e7), oy.min(1e7))
}

/// A 3×3 color matrix plus offset applied to straight-alpha sRGB.
struct ColorMatrix {
    m: [[f32; 3]; 3],
    offset: [f32; 3],
    /// Multiplier for alpha (the `opacity()` function).
    alpha: f32,
}

impl ColorMatrix {
    fn scale(k: f32, offset: f32) -> Self {
        Self {
            m: [[k, 0.0, 0.0], [0.0, k, 0.0], [0.0, 0.0, k]],
            offset: [offset; 3],
            alpha: 1.0,
        }
    }

    fn matrix(m: [[f32; 3]; 3]) -> Self {
        Self {
            m,
            offset: [0.0; 3],
            alpha: 1.0,
        }
    }
}

fn clamp01(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn nonneg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// The color matrix of a color filter function (§13.1.1–§13.1.8), or `None`
/// for blur / drop-shadow.
fn color_matrix(f: &Filter) -> Option<ColorMatrix> {
    Some(match *f {
        // §13.1.7: feFuncX type="linear" slope=[amount].
        Filter::Brightness(a) => ColorMatrix::scale(nonneg(a), 0.0),
        // §13.1.8: slope=[amount], intercept=−(0.5·[amount]) + 0.5.
        Filter::Contrast(a) => {
            let a = nonneg(a);
            ColorMatrix::scale(a, 0.5 - 0.5 * a)
        }
        // §13.1.1.
        Filter::Grayscale(a) => {
            let k = 1.0 - clamp01(a);
            ColorMatrix::matrix([
                [
                    0.2126 + 0.7874 * k,
                    0.7152 - 0.7152 * k,
                    0.0722 - 0.0722 * k,
                ],
                [
                    0.2126 - 0.2126 * k,
                    0.7152 + 0.2848 * k,
                    0.0722 - 0.0722 * k,
                ],
                [
                    0.2126 - 0.2126 * k,
                    0.7152 - 0.7152 * k,
                    0.0722 + 0.9278 * k,
                ],
            ])
        }
        // §13.1.2.
        Filter::Sepia(a) => {
            let k = 1.0 - clamp01(a);
            ColorMatrix::matrix([
                [0.393 + 0.607 * k, 0.769 - 0.769 * k, 0.189 - 0.189 * k],
                [0.349 - 0.349 * k, 0.686 + 0.314 * k, 0.168 - 0.168 * k],
                [0.272 - 0.272 * k, 0.534 - 0.534 * k, 0.131 + 0.869 * k],
            ])
        }
        // §13.1.3 → feColorMatrix type="saturate" (§9.6).
        Filter::Saturate(s) => {
            let s = nonneg(s);
            ColorMatrix::matrix([
                [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
                [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
                [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
            ])
        }
        // §13.1.4 → feColorMatrix type="hueRotate" (§9.6). Angle in radians.
        Filter::HueRotate(angle) => {
            let angle = if angle.is_finite() { angle } else { 0.0 };
            let (s, c) = super::geom::sin_cos(f64::from(angle));
            let base = [[0.213, 0.715, 0.072]; 3];
            let cm = [
                [0.787, -0.715, -0.072],
                [-0.213, 0.285, -0.072],
                [-0.213, -0.715, 0.928],
            ];
            let sm = [
                [-0.213, -0.715, 0.928],
                [0.143, 0.140, -0.283],
                [-0.787, 0.715, 0.072],
            ];
            let mut m = [[0.0; 3]; 3];
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] = base[i][j] + c * cm[i][j] + s * sm[i][j];
                }
            }
            ColorMatrix::matrix(m)
        }
        // §13.1.5: table [amount, 1 − amount] → amount + c·(1 − 2·amount).
        Filter::Invert(a) => {
            let a = clamp01(a);
            ColorMatrix::scale(1.0 - 2.0 * a, a)
        }
        // §13.1.6: alpha table [0, amount].
        Filter::Opacity(a) => ColorMatrix {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            offset: [0.0; 3],
            alpha: clamp01(a),
        },
        Filter::Blur(_) | Filter::DropShadow { .. } => return None,
    })
}

fn apply_color_matrix(pm: &mut Pixmap, cm: &ColorMatrix) {
    for px in pm.data_mut().as_chunks_mut::<4>().0.iter_mut() {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let af = f32::from(a) / 255.0;
        // Unpremultiply.
        let c = [
            f32::from(px[0]) / 255.0 / af,
            f32::from(px[1]) / 255.0 / af,
            f32::from(px[2]) / 255.0 / af,
        ];
        let na = (af * cm.alpha).clamp(0.0, 1.0);
        let a8 = (na * 255.0).round();
        for ((out, row), offset) in px.iter_mut().zip(&cm.m).zip(cm.offset) {
            let v = row[0] * c[0] + row[1] * c[1] + row[2] * c[2] + offset;
            let v = if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            };
            *out = (v * na * 255.0).round().min(a8) as u8;
        }
        px[3] = a8 as u8;
    }
}

/// Apply `filters` in order to the premultiplied `pm`. `scale` converts local
/// lengths to device pixels; `linear` maps local offset vectors to device.
pub(crate) fn apply_filters(pm: &mut Pixmap, filters: &[Filter], scale: f32, linear: &Transform) {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    for f in filters {
        if let Some(cm) = color_matrix(f) {
            apply_color_matrix(pm, &cm);
            continue;
        }
        match *f {
            // §13.1.9: feGaussianBlur stdDeviation=[radius], edgeMode none.
            Filter::Blur(sigma) => {
                let s = device_sigma(sigma, scale);
                if blur_extent(s) > 0 {
                    blur_rgba(pm.data_mut(), w, h, s, s, Edge::Zero);
                }
            }
            // §13.1.10: blur the alpha mask, offset, flood with the color,
            // composite the source over it.
            Filter::DropShadow {
                offset,
                blur,
                color,
            } => drop_shadow(pm, offset, device_sigma(blur, scale), color, linear),
            _ => {}
        }
    }
}

fn drop_shadow(
    pm: &mut Pixmap,
    offset: Point,
    sigma: f32,
    color: ferrite_gfx::Color,
    linear: &Transform,
) {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let c = premul(color);
    let c8 = super::gradient::to_u8(c);
    if c8[3] == 0 {
        return;
    }
    let (ox, oy) = if offset.x.is_finite() && offset.y.is_finite() {
        (
            linear.sx * offset.x + linear.kx * offset.y,
            linear.ky * offset.x + linear.sy * offset.y,
        )
    } else {
        (0.0, 0.0)
    };
    let dx = ox.round().clamp(-(w as f32), w as f32) as i64;
    let dy = oy.round().clamp(-(h as f32), h as f32) as i64;
    let mut alpha: Vec<u8> = pm.data().as_chunks::<4>().0.iter().map(|p| p[3]).collect();
    if blur_extent(sigma) > 0 {
        blur_a8(&mut alpha, w, h, sigma, sigma, Edge::Zero);
    }
    let data = pm.data_mut();
    for y in 0..h {
        let sy = y as i64 - dy;
        for x in 0..w {
            let sx = x as i64 - dx;
            let sa = if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                u32::from(alpha[sy as usize * w + sx as usize])
            } else {
                0
            };
            if sa == 0 {
                continue;
            }
            let Some(px) = data.get_mut((y * w + x) * 4..(y * w + x) * 4 + 4) else {
                continue;
            };
            // result = source over shadow.
            let inv = 255 - u32::from(px[3]);
            for ch in 0..4 {
                let shadow = mul255(u32::from(c8[ch]), sa);
                px[ch] = (u32::from(px[ch]) + mul255(shadow, inv)).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_px(rgba: [u8; 4]) -> Pixmap {
        let mut pm = Pixmap::new(1, 1).unwrap();
        pm.data_mut().copy_from_slice(&rgba);
        pm
    }

    #[test]
    fn invert_and_grayscale() {
        let mut pm = one_px([255, 0, 0, 255]);
        apply_filters(&mut pm, &[Filter::Invert(1.0)], 1.0, &Transform::identity());
        assert_eq!(pm.data(), &[0, 255, 255, 255]);
        let mut pm = one_px([255, 0, 0, 255]);
        apply_filters(
            &mut pm,
            &[Filter::Grayscale(1.0)],
            1.0,
            &Transform::identity(),
        );
        let d = pm.data();
        assert_eq!(d[0], d[1]);
        assert_eq!(d[1], d[2]);
        assert_eq!(d[0], 54); // 0.2126 · 255
    }

    #[test]
    fn opacity_and_brightness() {
        let mut pm = one_px([100, 50, 0, 255]);
        apply_filters(
            &mut pm,
            &[Filter::Brightness(2.0), Filter::Opacity(0.5)],
            1.0,
            &Transform::identity(),
        );
        assert_eq!(pm.data(), &[100, 50, 0, 128]);
    }

    #[test]
    fn hue_rotate_zero_is_identity() {
        let mut pm = one_px([10, 120, 230, 255]);
        apply_filters(
            &mut pm,
            &[Filter::HueRotate(0.0)],
            1.0,
            &Transform::identity(),
        );
        let d = pm.data();
        for (a, b) in d.iter().zip([10u8, 120, 230, 255]) {
            assert!((i32::from(*a) - i32::from(b)).abs() <= 1);
        }
    }
}
