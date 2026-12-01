//! `mix-blend-mode` compositing of a group onto its backdrop
//! (Compositing and Blending 1 §10 "Blending").
//!
//! The blending step `Cs' = (1 − αb)·Cs + αb·B(Cb, Cs)` followed by
//! source-over compositing gives, in premultiplied output:
//!
//! ```text
//! co = αs·(1 − αb)·Cs + αs·αb·B(Cb, Cs) + (1 − αs)·αb·Cb
//! αo = αs + αb·(1 − αs)
//! ```
//!
//! Implemented here rather than with tiny-skia's blend stages because
//! tiny-skia 0.12's `clip_color` tests the wrong channel (non-separable modes
//! skip the negative-channel clip of §10.2 `ClipColor`), and its
//! color-dodge/burn use a platform-dependent approximate reciprocal. Plain
//! f32 arithmetic and `sqrt` keep this bit-identical on every platform.

use ferrite_paint::BlendMode;
use tiny_skia::{Mask, Pixmap};

use super::geom::IRect;

type Rgb = [f32; 3];

/// Separable blend functions (§10.1).
fn separable(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    let multiply = |b: f32, s: f32| b * s;
    let screen = |b: f32, s: f32| b + s - b * s;
    let hard_light = |b: f32, s: f32| {
        if s <= 0.5 {
            multiply(b, 2.0 * s)
        } else {
            screen(b, 2.0 * s - 1.0)
        }
    };
    match mode {
        BlendMode::Multiply => multiply(cb, cs),
        BlendMode::Screen => screen(cb, cs),
        // overlay(Cb, Cs) = HardLight(Cs, Cb).
        BlendMode::Overlay => hard_light(cs, cb),
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb == 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => hard_light(cb, cs),
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        _ => cs,
    }
}

fn lum(c: Rgb) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn clip_color(c: Rgb) -> Rgb {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut out = c;
    for v in &mut out {
        if n < 0.0 && l - n != 0.0 {
            *v = l + (*v - l) * l / (l - n);
        }
        if x > 1.0 && x - l != 0.0 {
            *v = l + (*v - l) * (1.0 - l) / (x - l);
        }
        *v = v.clamp(0.0, 1.0);
    }
    out
}

fn set_lum(c: Rgb, l: f32) -> Rgb {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn sat(c: Rgb) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: Rgb, s: f32) -> Rgb {
    // Indices of min, mid, max.
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&a, &b| c[a].total_cmp(&c[b]));
    let (mn, md, mx) = (idx[0], idx[1], idx[2]);
    let mut out = [0.0f32; 3];
    if c[mx] > c[mn] {
        out[md] = (c[md] - c[mn]) * s / (c[mx] - c[mn]);
        out[mx] = s;
    }
    out
}

/// `B(Cb, Cs)` for any mode (§10.1, §10.2).
fn blend(mode: BlendMode, cb: Rgb, cs: Rgb) -> Rgb {
    match mode {
        BlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        BlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        BlendMode::Color => set_lum(cs, lum(cb)),
        BlendMode::Luminosity => set_lum(cb, lum(cs)),
        BlendMode::Normal => cs,
        _ => [
            separable(mode, cb[0], cs[0]),
            separable(mode, cb[1], cs[1]),
            separable(mode, cb[2], cs[2]),
        ],
    }
}

/// Blend the premultiplied `src` (pixel (0,0) at `at` in `dst`) onto `dst`
/// with `mode`, scaled by `opacity` and the optional `dst`-sized mask.
pub(crate) fn composite(
    dst: &mut Pixmap,
    src: &Pixmap,
    at: (i32, i32),
    opacity: f32,
    mode: BlendMode,
    mask: Option<&Mask>,
) {
    let (dw, dh) = (dst.width(), dst.height());
    let src_rect = IRect::new(
        at.0,
        at.1,
        at.0.saturating_add(i32::try_from(src.width()).unwrap_or(i32::MAX)),
        at.1.saturating_add(i32::try_from(src.height()).unwrap_or(i32::MAX)),
    );
    let area = src_rect.intersect(&IRect::from_size(dw, dh));
    if area.is_empty() {
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let sw = src.width() as usize;
    let dwu = dw as usize;
    let sdata = src.data();
    let mdata = mask.map(|m| m.data());
    let ddata = dst.data_mut();
    for y in area.y0..area.y1 {
        let sy = (y - at.1) as usize;
        for x in area.x0..area.x1 {
            let sx = (x - at.0) as usize;
            let si = (sy * sw + sx) * 4;
            let di = (y as usize * dwu + x as usize) * 4;
            let (Some(s), Some(m)) = (
                sdata.get(si..si + 4),
                mdata.map_or(Some(255u8), |m| {
                    m.get(y as usize * dwu + x as usize).copied()
                }),
            ) else {
                continue;
            };
            let a_s = f32::from(s[3]) / 255.0 * opacity * (f32::from(m) / 255.0);
            if a_s <= 0.0 || s[3] == 0 {
                continue;
            }
            let Some(d) = ddata.get_mut(di..di + 4) else {
                continue;
            };
            let sa = f32::from(s[3]);
            let cs = [
                (f32::from(s[0]) / sa).min(1.0),
                (f32::from(s[1]) / sa).min(1.0),
                (f32::from(s[2]) / sa).min(1.0),
            ];
            let a_b = f32::from(d[3]) / 255.0;
            let cb = if d[3] == 0 {
                [0.0; 3]
            } else {
                let da = f32::from(d[3]);
                [
                    (f32::from(d[0]) / da).min(1.0),
                    (f32::from(d[1]) / da).min(1.0),
                    (f32::from(d[2]) / da).min(1.0),
                ]
            };
            let b = blend(mode, cb, cs);
            let a_o = a_s + a_b * (1.0 - a_s);
            let a8 = (a_o * 255.0).round().clamp(0.0, 255.0);
            for c in 0..3 {
                let co = a_s * (1.0 - a_b) * cs[c] + a_s * a_b * b[c] + (1.0 - a_s) * a_b * cb[c];
                d[c] = (co * 255.0).round().max(0.0).min(a8) as u8;
            }
            d[3] = a8 as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_separable_modes_clip_negative_channels() {
        // SetLum(red, 0.251) pushes G/B below zero; ClipColor pulls them back.
        let c = blend(BlendMode::Color, [0.251; 3], [1.0, 0.0, 0.0]);
        assert!((c[0] - 0.8367).abs() < 1e-3 && c[1].abs() < 1e-6, "{c:?}");
    }

    #[test]
    fn set_sat_handles_gray() {
        assert_eq!(set_sat([0.5, 0.5, 0.5], 1.0), [0.0, 0.0, 0.0]);
        let s = set_sat([0.2, 0.6, 0.4], 0.8);
        assert!((s[1] - 0.8).abs() < 1e-6 && s[0] == 0.0 && (s[2] - 0.4).abs() < 1e-6);
    }
}
