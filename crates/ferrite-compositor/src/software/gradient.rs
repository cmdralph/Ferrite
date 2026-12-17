//! Gradient evaluation. All three gradient kinds are rasterized per pixel
//! into a premultiplied pattern covering the visible part of the item, which
//! is then used to fill the (rounded) item shape. This gives exact control
//! over the CSS semantics tiny-skia's shaders do not provide:
//!
//! - colors interpolate in premultiplied RGBA space (CSS Images 3 §3.4.2
//!   "Coloring the Gradient Line"),
//! - repeating gradients repeat the stop list with period `last − first`
//!   (CSS Images 3 §3.3), degenerating to the average color when the period
//!   is zero or below the device resolution,
//! - conic gradients (CSS Images 4 §3.3) are measured clockwise from "up",
//! - degenerate radial gradients follow CSS Images 3 §3.2.3.

use ferrite_gfx::{Color, Point};
use ferrite_paint::{ExtendMode, GradientStop};
use tiny_skia::{Pixmap, Transform};

use super::geom::IRect;

/// Premultiplied RGBA in `0.0..=1.0`.
pub(crate) type Premul = [f32; 4];

pub(crate) fn premul(c: Color) -> Premul {
    let c = c.sanitized();
    [c.r * c.a, c.g * c.a, c.b * c.a, c.a]
}

/// A resolved color ramp along the gradient line.
pub(crate) struct Ramp {
    offsets: Vec<f32>,
    colors: Vec<Premul>,
    extend: ExtendMode,
    /// Set when the whole gradient degenerates to one color.
    constant: Option<Premul>,
}

impl Ramp {
    /// Build a ramp from resolved stops. Non-finite offsets inherit the
    /// previous offset and offsets are forced monotonic (CSS Images 3 §3.4.3:
    /// a stop positioned before an earlier one is moved to the earlier one's
    /// position). `None` when there are no stops.
    pub fn new(stops: &[GradientStop], extend: ExtendMode) -> Option<Ramp> {
        let first = stops.first()?;
        let mut offsets = Vec::with_capacity(stops.len());
        let mut colors = Vec::with_capacity(stops.len());
        let mut prev = if first.offset.is_finite() {
            first.offset
        } else {
            0.0
        };
        for s in stops {
            let o = if s.offset.is_finite() { s.offset } else { prev };
            let o = o.max(prev);
            offsets.push(o);
            colors.push(premul(s.color));
            prev = o;
        }
        let mut ramp = Ramp {
            offsets,
            colors,
            extend,
            constant: None,
        };
        if ramp.colors.len() == 1 {
            ramp.constant = ramp.colors.first().copied();
        } else if extend == ExtendMode::Repeat && ramp.period() <= 1e-6 {
            ramp.constant = Some(ramp.average());
        }
        Some(ramp)
    }

    /// How many stops the ramp has (at least one).
    pub fn stop_count(&self) -> usize {
        self.colors.len().max(1)
    }

    fn period(&self) -> f32 {
        match (self.offsets.first(), self.offsets.last()) {
            (Some(a), Some(b)) => b - a,
            _ => 0.0,
        }
    }

    /// Last stop's color (the color of a degenerate clamped gradient).
    pub fn last(&self) -> Premul {
        self.colors.last().copied().unwrap_or([0.0; 4])
    }

    /// The average color of the same stops evenly spaced (CSS Images 3 §3.4:
    /// the color used when a repeating gradient's period is zero).
    pub fn average(&self) -> Premul {
        let n = self.colors.len();
        if n < 2 {
            return self.colors.first().copied().unwrap_or([0.0; 4]);
        }
        let mut acc = [0.0f32; 4];
        for w in self.colors.windows(2) {
            for (c, a) in acc.iter_mut().enumerate() {
                *a += (w[0][c] + w[1][c]) * 0.5;
            }
        }
        let k = 1.0 / (n - 1) as f32;
        acc.map(|v| v * k)
    }

    /// The average color of the gradient over one period, weighting each
    /// pair of adjacent stops by half their distance (CSS Images 3 §3.3 "To
    /// find the average color of a gradient"). Falls back to the evenly
    /// spaced average when the period is zero.
    pub fn weighted_average(&self) -> Premul {
        let total = self.period();
        if total.is_nan() || total <= 1e-6 {
            return self.average();
        }
        let mut acc = [0.0f32; 4];
        for (w, o) in self.colors.windows(2).zip(self.offsets.windows(2)) {
            let weight = (o[1] - o[0]) * 0.5 / total;
            for (c, a) in acc.iter_mut().enumerate() {
                *a += (w[0][c] + w[1][c]) * weight;
            }
        }
        acc
    }

    /// The degenerate color for a gradient whose geometry collapsed.
    pub fn degenerate(&self) -> Premul {
        match self.extend {
            ExtendMode::Clamp => self.last(),
            ExtendMode::Repeat => self.weighted_average(),
        }
    }

    /// Color at gradient-line position `t`.
    pub fn eval(&self, t: f32) -> Premul {
        if let Some(c) = self.constant {
            return c;
        }
        let n = self.colors.len();
        let first = self.offsets.first().copied().unwrap_or(0.0);
        let t = match self.extend {
            ExtendMode::Clamp => {
                if t.is_nan() {
                    return self.last();
                }
                t
            }
            ExtendMode::Repeat => {
                if !t.is_finite() {
                    return self.average();
                }
                let p = self.period();
                first + (t - first).rem_euclid(p)
            }
        };
        let idx = self.offsets.partition_point(|&o| o <= t);
        if idx == 0 {
            return self.colors.first().copied().unwrap_or([0.0; 4]);
        }
        if idx >= n {
            return self.last();
        }
        let (o0, o1) = (self.offsets[idx - 1], self.offsets[idx]);
        let (c0, c1) = (self.colors[idx - 1], self.colors[idx]);
        let span = o1 - o0;
        let u = if span > 0.0 {
            ((t - o0) / span).clamp(0.0, 1.0)
        } else {
            1.0
        };
        [
            c0[0] + (c1[0] - c0[0]) * u,
            c0[1] + (c1[1] - c0[1]) * u,
            c0[2] + (c1[2] - c0[2]) * u,
            c0[3] + (c1[3] - c0[3]) * u,
        ]
    }
}

/// Premultiplied float color → premultiplied RGBA8 (channels never exceed alpha).
pub(crate) fn to_u8(c: Premul) -> [u8; 4] {
    let a = (c[3].clamp(0.0, 1.0) * 255.0).round();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round().min(a) as u8;
    [q(c[0]), q(c[1]), q(c[2]), a as u8]
}

/// Gradient parameterization of a point in the item's local space.
pub(crate) enum Geometry {
    Linear {
        start: Point,
        end: Point,
    },
    Radial {
        center: Point,
        rx: f32,
        ry: f32,
    },
    Conic {
        center: Point,
        /// Start angle, radians clockwise from "up".
        angle: f32,
    },
}

impl Geometry {
    /// `true` when the geometry collapses (zero-length line, zero radius,
    /// non-finite parameters) and the gradient is a single color.
    fn is_degenerate(&self, ramp: &Ramp, scale: f32) -> bool {
        // CSS Images 3 §3.3: a repeating gradient whose period is too small
        // for the output resolution renders as its average color.
        if ramp.extend == ExtendMode::Repeat {
            let unit = match self {
                Geometry::Linear { start, end } => {
                    let dx = f64::from(end.x) - f64::from(start.x);
                    let dy = f64::from(end.y) - f64::from(start.y);
                    Some((dx * dx + dy * dy).sqrt())
                }
                Geometry::Radial { rx, ry, .. } => Some(f64::from(rx.min(*ry))),
                Geometry::Conic { .. } => None,
            };
            if let Some(unit) = unit {
                let device_period = unit * f64::from(ramp.period()) * f64::from(scale);
                if device_period.is_nan() || device_period < 0.5 {
                    return true;
                }
            }
        }
        match self {
            Geometry::Linear { start, end } => {
                let dx = f64::from(end.x) - f64::from(start.x);
                let dy = f64::from(end.y) - f64::from(start.y);
                let l2 = dx * dx + dy * dy;
                !(l2.is_finite() && l2 > 1e-12)
            }
            // CSS Images 3 §3.2.2: a zero-width or zero-height ending shape
            // renders (up to a measure-zero line) as the last color.
            Geometry::Radial { center, rx, ry } => {
                !(center.x.is_finite()
                    && center.y.is_finite()
                    && rx.is_finite()
                    && ry.is_finite()
                    && *rx > 1e-6
                    && *ry > 1e-6)
            }
            Geometry::Conic { center, .. } => !(center.x.is_finite() && center.y.is_finite()),
        }
    }
}

/// Rasterize the gradient over `area` (layer pixels). `inv` maps layer pixel
/// space back to the item's local space. Returns a premultiplied pixmap whose
/// pixel (0,0) is `area`'s top-left pixel.
/// `scale` is the device-pixel size of one local unit (for the
/// resolution-dependent degenerate rule).
pub(crate) fn rasterize(
    area: &IRect,
    inv: &Transform,
    scale: f32,
    ramp: &Ramp,
    geom: &Geometry,
) -> Option<Pixmap> {
    let mut pm = Pixmap::new(area.width(), area.height())?;
    let w = area.width() as usize;
    if geom.is_degenerate(ramp, scale) {
        let c = to_u8(ramp.degenerate());
        for px in pm.data_mut().as_chunks_mut::<4>().0.iter_mut() {
            px.copy_from_slice(&c);
        }
        return Some(pm);
    }
    // Local = inv · (x + 0.5, y + 0.5), affine in the pixel coordinates.
    let (a, b, c, d, e, f) = (
        f64::from(inv.sx),
        f64::from(inv.ky),
        f64::from(inv.kx),
        f64::from(inv.sy),
        f64::from(inv.tx),
        f64::from(inv.ty),
    );
    // t as an evaluator over local coordinates.
    enum Eval {
        Linear {
            sx: f64,
            sy: f64,
            dx: f64,
            dy: f64,
            inv_l2: f64,
        },
        Radial {
            cx: f64,
            cy: f64,
            irx: f64,
            iry: f64,
        },
        Conic {
            cx: f64,
            cy: f64,
            angle: f64,
        },
    }
    let ev = match geom {
        Geometry::Linear { start, end } => {
            let dx = f64::from(end.x) - f64::from(start.x);
            let dy = f64::from(end.y) - f64::from(start.y);
            Eval::Linear {
                sx: f64::from(start.x),
                sy: f64::from(start.y),
                dx,
                dy,
                inv_l2: 1.0 / (dx * dx + dy * dy),
            }
        }
        Geometry::Radial { center, rx, ry } => Eval::Radial {
            cx: f64::from(center.x),
            cy: f64::from(center.y),
            irx: 1.0 / f64::from(*rx),
            iry: 1.0 / f64::from(*ry),
        },
        Geometry::Conic { center, angle } => Eval::Conic {
            cx: f64::from(center.x),
            cy: f64::from(center.y),
            angle: if angle.is_finite() {
                f64::from(*angle)
            } else {
                0.0
            },
        },
    };
    // Linear gradients along a pixel axis (the common `to bottom` / `to
    // right` under scale + translate) repeat each row or each column
    // exactly: t computes to the same value, bit for bit, so one evaluation
    // per row or column gives the same pixels as one per pixel.
    if let Eval::Linear { dx, dy, .. } = ev {
        let along_rows = (dx == 0.0 || a == 0.0) && (dy == 0.0 || b == 0.0);
        let along_columns = (dx == 0.0 || c == 0.0) && (dy == 0.0 || d == 0.0);
        if along_rows || along_columns {
            let t_at = |pxf: f64, py: f64| -> f32 {
                let Eval::Linear {
                    sx,
                    sy,
                    dx,
                    dy,
                    inv_l2,
                } = ev
                else {
                    return 0.0;
                };
                let lx = a * pxf + c * py + e;
                let ly = b * pxf + d * py + f;
                (((lx - sx) * dx + (ly - sy) * dy) * inv_l2) as f32
            };
            let data = pm.data_mut();
            if along_rows {
                // Constant along each row: one color per row.
                for (row_i, row) in data.chunks_exact_mut(w * 4).enumerate() {
                    let py = f64::from(area.y0) + row_i as f64 + 0.5;
                    let color = to_u8(ramp.eval(t_at(f64::from(area.x0) + 0.5, py)));
                    for px in row.as_chunks_mut::<4>().0.iter_mut() {
                        *px = color;
                    }
                }
            } else {
                // Constant along each column: build the first row, copy it.
                let py = f64::from(area.y0) + 0.5;
                let mut first = vec![0u8; w * 4];
                for (col_i, px) in first.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let pxf = f64::from(area.x0) + col_i as f64 + 0.5;
                    *px = to_u8(ramp.eval(t_at(pxf, py)));
                }
                for row in data.chunks_exact_mut(w * 4) {
                    row.copy_from_slice(&first);
                }
            }
            return Some(pm);
        }
    }
    let tau = std::f64::consts::TAU;
    for (row_i, row) in pm.data_mut().chunks_exact_mut(w * 4).enumerate() {
        let py = f64::from(area.y0) + row_i as f64 + 0.5;
        for (col_i, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let pxf = f64::from(area.x0) + col_i as f64 + 0.5;
            let lx = a * pxf + c * py + e;
            let ly = b * pxf + d * py + f;
            let t = match ev {
                Eval::Linear {
                    sx,
                    sy,
                    dx,
                    dy,
                    inv_l2,
                } => ((lx - sx) * dx + (ly - sy) * dy) * inv_l2,
                Eval::Radial { cx, cy, irx, iry } => {
                    let u = (lx - cx) * irx;
                    let v = (ly - cy) * iry;
                    (u * u + v * v).sqrt()
                }
                Eval::Conic { cx, cy, angle } => {
                    // Clockwise from "up" in a y-down space: atan2(dx, −dy).
                    let theta = (lx - cx).atan2(-(ly - cy));
                    ((theta - angle) / tau).rem_euclid(1.0)
                }
            };
            px.copy_from_slice(&to_u8(ramp.eval(t as f32)));
        }
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(offset: f32, c: Color) -> GradientStop {
        GradientStop { offset, color: c }
    }

    #[test]
    fn premultiplied_interpolation() {
        // Opaque red → transparent blue: halfway is half-transparent *red*
        // (premultiplied), not purple.
        let r = Ramp::new(
            &[
                stop(0.0, Color::new(1.0, 0.0, 0.0, 1.0)),
                stop(1.0, Color::new(0.0, 0.0, 1.0, 0.0)),
            ],
            ExtendMode::Clamp,
        )
        .unwrap();
        let m = r.eval(0.5);
        assert!((m[0] - 0.5).abs() < 1e-6 && m[2].abs() < 1e-6 && (m[3] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn hard_stops_and_clamping() {
        let r = Ramp::new(
            &[
                stop(0.2, Color::BLACK),
                stop(0.5, Color::BLACK),
                stop(0.5, Color::WHITE),
                stop(0.8, Color::WHITE),
            ],
            ExtendMode::Clamp,
        )
        .unwrap();
        assert_eq!(r.eval(-1.0), premul(Color::BLACK));
        assert_eq!(r.eval(0.49), premul(Color::BLACK));
        assert_eq!(r.eval(0.5), premul(Color::WHITE));
        assert_eq!(r.eval(2.0), premul(Color::WHITE));
    }

    #[test]
    fn repeat_uses_stop_period_and_zero_period_averages() {
        let r = Ramp::new(
            &[stop(0.25, Color::BLACK), stop(0.75, Color::WHITE)],
            ExtendMode::Repeat,
        )
        .unwrap();
        let a = r.eval(0.5);
        let b = r.eval(1.0);
        assert!((a[0] - 0.5).abs() < 1e-6 && (b[0] - 0.5).abs() < 1e-6);
        let z = Ramp::new(
            &[stop(0.5, Color::BLACK), stop(0.5, Color::WHITE)],
            ExtendMode::Repeat,
        )
        .unwrap();
        assert!((z.eval(0.1)[0] - 0.5).abs() < 1e-6);
    }
    #[test]
    fn axis_aligned_linear_gradients_match_per_pixel_evaluation() {
        // The row / column fast paths must produce exactly the pixels of a
        // per-pixel evaluation.
        let ramp = Ramp::new(
            &[
                stop(0.0, Color::new(1.0, 0.0, 0.0, 1.0)),
                stop(0.3, Color::new(0.0, 0.5, 1.0, 0.6)),
                stop(1.0, Color::new(0.2, 0.9, 0.1, 1.0)),
            ],
            ExtendMode::Clamp,
        )
        .unwrap();
        let area = IRect::new(3, 2, 40, 27);
        // Layer pixels → local: scale 1/2, offset.
        let inv = Transform::from_row(0.5, 0.0, 0.0, 0.5, -1.25, 3.5);
        for (start, end) in [
            (Point::new(0.0, 0.0), Point::new(0.0, 12.0)),
            (Point::new(2.0, 0.0), Point::new(17.5, 0.0)),
            (Point::new(0.0, 9.0), Point::new(0.0, -3.0)),
        ] {
            let geom = Geometry::Linear { start, end };
            let pm = rasterize(&area, &inv, 2.0, &ramp, &geom).unwrap();
            let (dx, dy) = (
                f64::from(end.x) - f64::from(start.x),
                f64::from(end.y) - f64::from(start.y),
            );
            let inv_l2 = 1.0 / (dx * dx + dy * dy);
            for y in 0..area.height() {
                for x in 0..area.width() {
                    let pxf = f64::from(area.x0) + f64::from(x) + 0.5;
                    let py = f64::from(area.y0) + f64::from(y) + 0.5;
                    let lx = f64::from(inv.sx) * pxf + f64::from(inv.kx) * py + f64::from(inv.tx);
                    let ly = f64::from(inv.ky) * pxf + f64::from(inv.sy) * py + f64::from(inv.ty);
                    let t =
                        ((lx - f64::from(start.x)) * dx + (ly - f64::from(start.y)) * dy) * inv_l2;
                    let expected = to_u8(ramp.eval(t as f32));
                    let i = ((y * area.width() + x) * 4) as usize;
                    assert_eq!(
                        pm.data()[i..i + 4],
                        expected,
                        "({x}, {y}) {start:?}->{end:?}"
                    );
                }
            }
        }
    }
}
