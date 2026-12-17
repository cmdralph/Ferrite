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

use std::cell::RefCell;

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

    /// Whether every color of the ramp is opaque (and so every pixel).
    pub fn is_opaque(&self) -> bool {
        self.colors.iter().all(|c| c[3] >= 254.5 / 255.0)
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
#[cfg_attr(test, derive(Debug))]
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
/// pixel (0,0) is `area`'s top-left pixel. `scale` is the device-pixel size
/// of one local unit (for the resolution-dependent degenerate rule).
#[cfg(test)]
pub(crate) fn rasterize(
    area: &IRect,
    inv: &Transform,
    scale: f32,
    ramp: &Ramp,
    geom: &Geometry,
) -> Option<Pixmap> {
    Painter::new(area, inv, scale, ramp, geom).to_pixmap()
}

/// Gradients over fewer pixels than this are evaluated exactly per pixel;
/// larger ones use a [`Lut`]. Building the table costs about as much as
/// evaluating this many pixels, and the exact path is what the goldens and
/// small boxes keep.
pub(crate) const LUT_MIN_PIXELS: u64 = 1 << 16;

/// Whether a gradient over `area` is rasterized from a table (see [`Lut`])
/// and not evaluated pixel by pixel.
pub(crate) fn table_form(area: &IRect) -> bool {
    area.area() >= LUT_MIN_PIXELS
}

/// Entries of a [`Lut`] (per period for repeating gradients): a gradient
/// line of up to a few thousand pixels changes by well under a pixel per
/// entry, and a color by a fraction of a step.
const LUT_BITS: u32 = 14;
const LUT_N: usize = 1 << LUT_BITS;
/// Entries a table is made of.
pub(crate) const TABLE_ENTRIES: u64 = LUT_N as u64 + 1;

/// A precomputed color table indexed by the position `t` along the gradient,
/// quantized to `LUT_N` steps of the visible part of the ramp (of one period
/// when it repeats). Looking a pixel up differs from evaluating it exactly
/// by at most the color change over half a step (under one step of a
/// channel for ramps of up to 64 stops of full range) and by half a step in
/// where a hard stop falls, which is a fraction of a pixel.
struct Lut {
    table: Box<[[u8; 4]; LUT_N + 1]>,
    /// Index = `t * scale + bias` (`t` is the gradient position).
    repeat: bool,
}

impl Lut {
    /// A table over `[lo, hi]` of a clamped ramp (both ends exact: the first
    /// and the last entry are the ramp's colors at `lo` and `hi`).
    fn clamped(ramp: &Ramp, lo: f64, hi: f64) -> Option<Lut> {
        let mut table = vec![[0u8; 4]; LUT_N + 1].into_boxed_slice();
        for (i, e) in table.iter_mut().enumerate() {
            let t = lo + (hi - lo) * (i as f64 / LUT_N as f64);
            *e = to_u8(ramp.eval(t as f32));
        }
        Some(Lut {
            table: table.try_into().ok()?,
            repeat: false,
        })
    }

    /// A table over one period of a repeating ramp, sampled at the middle of
    /// each step.
    fn repeating(ramp: &Ramp) -> Option<Lut> {
        let first = f64::from(ramp.offsets.first().copied().unwrap_or(0.0));
        let period = f64::from(ramp.period());
        let mut table = vec![[0u8; 4]; LUT_N + 1].into_boxed_slice();
        for (i, e) in table.iter_mut().take(LUT_N).enumerate() {
            let t = first + period * ((i as f64 + 0.5) / LUT_N as f64);
            *e = to_u8(ramp.eval(t as f32));
        }
        table[LUT_N] = table[0];
        Some(Lut {
            table: table.try_into().ok()?,
            repeat: true,
        })
    }

    /// The color for the table position `x` (`0..=LUT_N` along the ramp).
    #[inline(always)]
    fn at(&self, x: f32) -> [u8; 4] {
        if self.repeat {
            // Floor, then wrap by masking (two's complement wraps
            // negatives); NaN and infinities saturate to some entry.
            self.table[(x.floor() as i32 & (LUT_N as i32 - 1)) as usize]
        } else {
            // `max` and `min` return the other operand for NaN: entry 0.
            self.table[((x.max(0.0).min(LUT_N as f32) + 0.5) as usize).min(LUT_N)]
        }
    }
}

/// Where a gradient's pixels come from.
enum Source {
    /// One color.
    Constant([u8; 4]),
    /// One color per row (index `y - area.y0`).
    Rows(Vec<[u8; 4]>),
    /// One color per column (index `x - area.x0`).
    Columns(Vec<[u8; 4]>),
    /// Every pixel evaluated exactly.
    Exact,
    /// Table lookups.
    Lookup(Lut, Table),
    /// The gradient rasterized at a fraction of the resolution, scaled up
    /// bilinearly.
    Coarse(Coarse),
}

/// A gradient rasterized at `1/level` of the resolution and scaled up
/// bilinearly (the coarse pixel `(i, j)` is centered where the area's pixel
/// `((i + .5) * level - .5, (j + .5) * level - .5)` is). Rows are scaled up
/// horizontally once and kept for the `level` rows between two coarse rows.
struct Coarse {
    level: usize,
    width: usize,
    height: usize,
    /// The coarse pixels, each as the four channels of a `u32`.
    pixels: Vec<u32>,
    /// Per column of the area: the coarse pixel to its left and the weight
    /// (of 256) of the one to its right.
    taps: Vec<(u32, u16)>,
    /// The last two coarse rows scaled up to the width of the area.
    rows: RefCell<[(i64, Vec<u32>); 2]>,
}

/// `a + (b - a) * w / 256` per channel, rounded (`w` in `0..=256`): two
/// channels at a time in 16-bit lanes of a `u32`.
#[inline(always)]
fn lerp(a: u32, b: u32, w: u32) -> u32 {
    const LANES: u32 = 0x00FF_00FF;
    const HALF: u32 = 0x0080_0080;
    let mix = |a: u32, b: u32| ((a * (256 - w) + b * w + HALF) >> 8) & LANES;
    let even = mix(a & LANES, b & LANES);
    let odd = mix((a >> 8) & LANES, (b >> 8) & LANES);
    even | (odd << 8)
}

impl Coarse {
    /// The tap of position `at` (in area pixels) along an axis with `n`
    /// coarse pixels: the coarse pixel to its left and the weight of the next.
    fn tap(at: usize, level: usize, n: usize) -> (u32, u16) {
        // Coarse coordinate of the pixel's center, in 1/256 of a coarse pixel.
        let c = ((2 * at + 1) * 256) as i64 / (2 * level as i64) - 128;
        if c <= 0 {
            return (0, 0);
        }
        let (i, w) = ((c >> 8) as usize, (c & 255) as u16);
        if i + 1 >= n {
            (n.saturating_sub(1) as u32, 0)
        } else {
            (i as u32, w)
        }
    }

    /// The coarse row `j` scaled up horizontally, in the cache.
    fn row(&self, j: usize, keep: i64) -> usize {
        let mut rows = self.rows.borrow_mut();
        if let Some(slot) = rows.iter().position(|(k, _)| *k == j as i64) {
            return slot;
        }
        // Replace the slot that is not `keep`.
        let slot = usize::from(rows[0].0 == keep);
        let src = &self.pixels[j * self.width..(j + 1) * self.width];
        let dst = &mut rows[slot].1;
        dst.clear();
        dst.extend(self.taps.iter().map(|&(i, w)| {
            let (a, b) = (src[i as usize], src[(i as usize + 1).min(self.width - 1)]);
            lerp(a, b, u32::from(w))
        }));
        rows[slot].0 = j as i64;
        slot
    }

    fn fill_row(&self, y: usize, x0: usize, out: &mut [[u8; 4]]) {
        let (j0, wy) = Self::tap(y, self.level, self.height);
        let j0 = j0 as usize;
        let j1 = (j0 + 1).min(self.height.saturating_sub(1));
        let a = self.row(j0, -1);
        // Between two coarse rows: the next one too (never replacing the first).
        let b = (wy != 0).then(|| self.row(j1, j0 as i64));
        let rows = self.rows.borrow();
        let from = |slot: usize| rows[slot].1.get(x0..).unwrap_or(&[]);
        let top = from(a);
        match b {
            None => {
                for (o, t) in out.iter_mut().zip(top) {
                    *o = t.to_ne_bytes();
                }
            }
            Some(b) => {
                let w = u32::from(wy);
                for ((o, t), b) in out.iter_mut().zip(top).zip(from(b)) {
                    *o = lerp(*t, *b, w).to_ne_bytes();
                }
            }
        }
    }
}

/// `t` as an evaluator over local coordinates.
#[derive(Clone, Copy)]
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

/// How table positions follow from pixels: `x = scale * t + bias`, with `t`
/// the gradient position; `top` is the table position past which a clamped
/// ramp stays at its last color.
struct Table {
    scale: f64,
    bias: f64,
}

/// Rasterizes a gradient over an area of layer pixels, a row at a time.
pub(crate) struct Painter<'a> {
    area: IRect,
    ramp: &'a Ramp,
    /// Layer pixel → local space, as `local = (a, c) · (x, y) + e` for x and
    /// `(b, d) · (x, y) + f` for y.
    m: [f64; 6],
    source: Source,
    /// Every pixel is opaque.
    opaque: bool,
    ev: Option<Eval>,
}

impl<'a> Painter<'a> {
    /// Prepare the gradient over `area` (layer pixels). `inv` maps layer
    /// pixel space back to the item's local space. `scale` is the
    /// device-pixel size of one local unit (for the resolution-dependent
    /// degenerate rule).
    pub fn new(area: &IRect, inv: &Transform, scale: f32, ramp: &'a Ramp, geom: &Geometry) -> Self {
        let opaque = ramp.is_opaque();
        let make = |source| Painter {
            area: *area,
            ramp,
            m: [0.0; 6],
            source,
            opaque,
            ev: None,
        };
        if geom.is_degenerate(ramp, scale) {
            return make(Source::Constant(to_u8(ramp.degenerate())));
        }
        if let Some(c) = ramp.constant {
            return make(Source::Constant(to_u8(c)));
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
        let mut painter = Painter {
            area: *area,
            ramp,
            m: [a, b, c, d, e, f],
            source: Source::Constant([0; 4]),
            opaque,
            ev: Some(ev),
        };
        // Linear gradients along a pixel axis (the common `to bottom` / `to
        // right` under scale + translate) repeat each row or each column
        // exactly: t computes to the same value, bit for bit, so one
        // evaluation per row or column gives the same pixels as one per
        // pixel.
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
                painter.source = if along_rows {
                    let x = f64::from(area.x0) + 0.5;
                    Source::Rows(
                        (0..area.height())
                            .map(|i| {
                                let py = f64::from(area.y0) + f64::from(i) + 0.5;
                                to_u8(ramp.eval(t_at(x, py)))
                            })
                            .collect(),
                    )
                } else {
                    let py = f64::from(area.y0) + 0.5;
                    Source::Columns(
                        (0..area.width())
                            .map(|i| {
                                let pxf = f64::from(area.x0) + f64::from(i) + 0.5;
                                to_u8(ramp.eval(t_at(pxf, py)))
                            })
                            .collect(),
                    )
                };
                return painter;
            }
        }
        painter.source = if table_form(area) {
            painter.lookup(&ev).unwrap_or(Source::Exact)
        } else {
            Source::Exact
        };
        painter
    }

    /// Prepare the gradient over `area` rasterized at `1/level` of the
    /// resolution and scaled up bilinearly (`level` is 2 or 4; 1 is
    /// [`Painter::new`]).
    pub fn coarse(
        area: &IRect,
        inv: &Transform,
        scale: f32,
        ramp: &'a Ramp,
        geom: &Geometry,
        level: u32,
    ) -> Self {
        let lv = level.max(1) as usize;
        if lv == 1 || area.is_empty() {
            return Self::new(area, inv, scale, ramp, geom);
        }
        let (cw, ch) = (
            (area.width() as usize).div_ceil(lv),
            (area.height() as usize).div_ceil(lv),
        );
        // Coarse pixel space → local: coarse pixel (i, j), at its center,
        // is where layer pixel (x0 + (i + .5) * lv, y0 + (j + .5) * lv)
        // is.
        let f = f64::from(level);
        let (ox, oy) = (f64::from(area.x0), f64::from(area.y0));
        let (a, b, c, d) = (
            f64::from(inv.sx),
            f64::from(inv.ky),
            f64::from(inv.kx),
            f64::from(inv.sy),
        );
        let coarse_inv = Transform::from_row(
            (a * f) as f32,
            (b * f) as f32,
            (c * f) as f32,
            (d * f) as f32,
            (a * ox + c * oy + f64::from(inv.tx)) as f32,
            (b * ox + d * oy + f64::from(inv.ty)) as f32,
        );
        let coarse_area = IRect::new(0, 0, cw as i32, ch as i32);
        let painter = Self::new(&coarse_area, &coarse_inv, scale, ramp, geom);
        let mut bytes = vec![[0u8; 4]; cw * ch];
        for (j, row) in bytes.chunks_exact_mut(cw).enumerate() {
            painter.fill_row(j as i32, 0, row);
        }
        let pixels = bytes.into_iter().map(u32::from_ne_bytes).collect();
        let taps = (0..area.width() as usize)
            .map(|x| Coarse::tap(x, lv, cw))
            .collect();
        let _ = (ox, oy);
        Painter {
            area: *area,
            ramp,
            m: [0.0; 6],
            source: Source::Coarse(Coarse {
                level: lv,
                width: cw,
                height: ch,
                pixels,
                taps,
                rows: RefCell::new([(-1, Vec::new()), (-1, Vec::new())]),
            }),
            opaque: ramp.is_opaque(),
            ev: None,
        }
    }

    /// Every pixel of the gradient is opaque.
    pub fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// The gradient position `t` at the center of layer pixel (`px`, `py`),
    /// exactly (f64) in the geometry's own terms.
    fn t_at(&self, ev: &Eval, px: f64, py: f64) -> f64 {
        let [a, b, c, d, e, f] = self.m;
        let lx = a * px + c * py + e;
        let ly = b * px + d * py + f;
        match *ev {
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
                ((theta - angle) / std::f64::consts::TAU).rem_euclid(1.0)
            }
        }
    }

    /// The range of `t` over the area (a superset: its bounding corners for
    /// linear, 0 to the farthest corner for radial, one turn for conic).
    fn t_range(&self, ev: &Eval) -> (f64, f64) {
        let (x0, y0) = (f64::from(self.area.x0) + 0.5, f64::from(self.area.y0) + 0.5);
        let (x1, y1) = (f64::from(self.area.x1) - 0.5, f64::from(self.area.y1) - 0.5);
        match ev {
            Eval::Conic { .. } => (0.0, 1.0),
            Eval::Linear { .. } => {
                let ts = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| self.t_at(ev, x, y));
                let lo = ts.iter().fold(f64::INFINITY, |m, t| m.min(*t));
                let hi = ts.iter().fold(f64::NEG_INFINITY, |m, t| m.max(*t));
                (lo, hi)
            }
            Eval::Radial { .. } => {
                let hi = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)]
                    .map(|(x, y)| self.t_at(ev, x, y))
                    .iter()
                    .fold(0.0f64, |m, t| m.max(*t));
                (0.0, hi)
            }
        }
    }

    /// The table source for this gradient, or `None` when it has no table
    /// form (a hard step with all stops at one position).
    fn lookup(&self, ev: &Eval) -> Option<Source> {
        let ramp = self.ramp;
        if ramp.extend == ExtendMode::Repeat {
            let first = f64::from(ramp.offsets.first().copied().unwrap_or(0.0));
            let scale = LUT_N as f64 / f64::from(ramp.period());
            return Some(Source::Lookup(
                Lut::repeating(ramp)?,
                Table {
                    scale,
                    bias: -first * scale,
                },
            ));
        }
        let first = f64::from(ramp.offsets.first().copied().unwrap_or(0.0));
        let last = f64::from(ramp.offsets.last().copied().unwrap_or(0.0));
        let (tmin, tmax) = self.t_range(ev);
        if !(tmin.is_finite() && tmax.is_finite()) {
            return None;
        }
        // Everything is past one end of the ramp.
        if tmax <= first {
            return Some(Source::Constant(to_u8(ramp.eval(first as f32))));
        }
        if tmin >= last {
            return Some(Source::Constant(to_u8(ramp.eval(last as f32))));
        }
        let (lo, hi) = (first.max(tmin), last.min(tmax));
        if (hi - lo).is_nan() || hi - lo <= 1e-9 {
            return None;
        }
        let scale = LUT_N as f64 / (hi - lo);
        Some(Source::Lookup(
            Lut::clamped(ramp, lo, hi)?,
            Table {
                scale,
                bias: -lo * scale,
            },
        ))
    }

    /// The whole area as a premultiplied pixmap.
    pub fn to_pixmap(&self) -> Option<Pixmap> {
        let mut pm = Pixmap::new(self.area.width(), self.area.height())?;
        let w = self.area.width() as usize;
        for (i, row) in pm.data_mut().chunks_exact_mut(w * 4).enumerate() {
            self.fill_row(
                self.area.y0 + i as i32,
                self.area.x0,
                row.as_chunks_mut::<4>().0,
            );
        }
        Some(pm)
    }

    /// Write the pixels of layer row `y` from column `x0` into `out`.
    /// The row and the columns must lie within the area given to
    /// [`Painter::new`].
    pub fn fill_row(&self, y: i32, x0: i32, out: &mut [[u8; 4]]) {
        match &self.source {
            Source::Constant(c) => out.fill(*c),
            Source::Rows(rows) => {
                let c = usize::try_from(y - self.area.y0)
                    .ok()
                    .and_then(|i| rows.get(i))
                    .copied()
                    .unwrap_or([0; 4]);
                out.fill(c);
            }
            Source::Columns(cols) => {
                let from = usize::try_from(x0 - self.area.x0).unwrap_or(0);
                for (px, c) in out.iter_mut().zip(cols.iter().skip(from)) {
                    *px = *c;
                }
            }
            Source::Exact => {
                let Some(ev) = &self.ev else { return };
                let py = f64::from(y) + 0.5;
                for (i, px) in out.iter_mut().enumerate() {
                    let pxf = f64::from(x0) + i as f64 + 0.5;
                    *px = to_u8(self.ramp.eval(self.t_at(ev, pxf, py) as f32));
                }
            }
            Source::Lookup(lut, table) => self.lookup_row(lut, table, y, x0, out),
            Source::Coarse(c) => {
                let (Ok(ry), Ok(rx)) = (
                    usize::try_from(y - self.area.y0),
                    usize::try_from(x0 - self.area.x0),
                ) else {
                    return;
                };
                c.fill_row(ry, rx, out);
            }
        }
    }

    fn lookup_row(&self, lut: &Lut, table: &Table, y: i32, x0: i32, out: &mut [[u8; 4]]) {
        let n = out.len();
        if n == 0 {
            return;
        }
        let [a, b, c, d, e, f] = self.m;
        let py = f64::from(y) + 0.5;
        let pxf = f64::from(x0) + 0.5;
        // Layer → local at the row's first pixel and per pixel.
        let lx0 = a * pxf + c * py + e;
        let ly0 = b * pxf + d * py + f;
        let (k, bias) = (table.scale, table.bias);
        let top = LUT_N as f32;
        // A clamped row that is entirely past an end of the table is one color.
        let flat = |lo: f64, hi: f64| -> Option<[u8; 4]> {
            if lut.repeat {
                return None;
            }
            if lo >= f64::from(top) {
                Some(lut.table[LUT_N])
            } else if hi <= 0.0 {
                Some(lut.table[0])
            } else {
                None
            }
        };
        let Some(ev) = self.ev else {
            out.fill([0; 4]);
            return;
        };
        match ev {
            Eval::Linear {
                sx,
                sy,
                dx,
                dy,
                inv_l2,
            } => {
                let t0 = ((lx0 - sx) * dx + (ly0 - sy) * dy) * inv_l2;
                let step = (a * dx + b * dy) * inv_l2 * k;
                let x_first = t0 * k + bias;
                let x_last = x_first + step * (n - 1) as f64;
                if let Some(color) = flat(x_first.min(x_last), x_first.max(x_last)) {
                    out.fill(color);
                    return;
                }
                let (base, step) = (x_first as f32, step as f32);
                chunked(out, lut, |first, xs| {
                    for (i, x) in xs.iter_mut().enumerate() {
                        *x = base + step * (first + i) as f32;
                    }
                });
            }
            Eval::Radial { cx, cy, irx, iry } => {
                // x = |(u, v)| − bias' with (u, v) scaled by the table scale.
                let u0 = (lx0 - cx) * irx * k;
                let v0 = (ly0 - cy) * iry * k;
                let du = a * irx * k;
                let dv = b * iry * k;
                let end = (n - 1) as f64;
                let len = |i: f64| ((u0 + du * i).powi(2) + (v0 + dv * i).powi(2)).sqrt();
                // The row's nearest and farthest distance to the center.
                let speed = du * du + dv * dv;
                let near_i = if speed > 0.0 {
                    (-(u0 * du + v0 * dv) / speed).clamp(0.0, end)
                } else {
                    0.0
                };
                let near = len(near_i) + bias;
                let far = len(0.0).max(len(end)) + bias;
                if let Some(color) = flat(near, far) {
                    out.fill(color);
                    return;
                }
                let (u0, v0, du, dv, bias) =
                    (u0 as f32, v0 as f32, du as f32, dv as f32, bias as f32);
                chunked(out, lut, |first, xs| {
                    for (i, x) in xs.iter_mut().enumerate() {
                        let i = (first + i) as f32;
                        let u = u0 + du * i;
                        let v = v0 + dv * i;
                        *x = (u * u + v * v).sqrt() + bias;
                    }
                });
            }
            Eval::Conic { cx, cy, angle } => {
                let u0 = (lx0 - cx) as f32;
                let v0 = (ly0 - cy) as f32;
                let du = a as f32;
                let dv = b as f32;
                let (angle, k, bias) = (angle as f32, k as f32, bias as f32);
                chunked(out, lut, |first, xs| {
                    for (i, x) in xs.iter_mut().enumerate() {
                        let i = (first + i) as f32;
                        // Clockwise from "up" in a y-down space.
                        let theta = atan2(u0 + du * i, -(v0 + dv * i));
                        let turns = (theta - angle) * (1.0 / std::f32::consts::TAU);
                        let t = turns - turns.floor();
                        *x = t * k + bias;
                    }
                });
            }
        }
    }
}

/// Fill `out` with table lookups, `CHUNK` pixels at a time: `positions`
/// computes the table positions of the pixels `first..first + xs.len()` of
/// the row (arithmetic only, so that the compiler can vectorize it), and a
/// second loop looks them up.
#[inline(always)]
fn chunked(out: &mut [[u8; 4]], lut: &Lut, positions: impl Fn(usize, &mut [f32])) {
    const CHUNK: usize = 256;
    let mut xs = [0f32; CHUNK];
    for (n, chunk) in out.chunks_mut(CHUNK).enumerate() {
        let xs = &mut xs[..chunk.len()];
        positions(n * CHUNK, xs);
        for (px, x) in chunk.iter_mut().zip(xs.iter()) {
            *px = lut.at(*x);
        }
    }
}

/// `atan2(y, x)` in radians, `[-π, π]`, with an error under `1e-5`: an
/// 11th-degree polynomial of the smaller over the larger magnitude, then
/// the octant (branch-free, so rows of it vectorize).
#[inline(always)]
fn atan2(y: f32, x: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let (ax, ay) = (x.abs(), y.abs());
    let (hi, lo) = (ax.max(ay), ax.min(ay));
    let q = if hi > 0.0 { lo / hi } else { 0.0 };
    let s = q * q;
    let mut r = q
        * (0.999_977_26
            + s * (-0.332_623_47
                + s * (0.193_543_46
                    + s * (-0.116_432_87 + s * (0.052_653_32 + s * -0.011_721_2)))));
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    r.copysign(y)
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

    #[test]
    fn the_polynomial_atan2_is_accurate() {
        let mut worst = 0.0f64;
        for i in 0..=3600 {
            let a = f64::from(i) / 3600.0 * std::f64::consts::TAU - std::f64::consts::PI;
            for r in [1e-3f64, 1.0, 977.0] {
                let (y, x) = (a.sin() * r, a.cos() * r);
                let got = f64::from(atan2(y as f32, x as f32));
                let want = (y as f32 as f64).atan2(x as f32 as f64);
                // Angles near ±π may be off by a whole turn in sign only.
                let d = (got - want).abs();
                let err = d.min((std::f64::consts::TAU - d).abs());
                worst = worst.max(err);
            }
        }
        assert!(worst < 2e-5, "worst error {worst}");
        assert_eq!(atan2(0.0, 0.0), 0.0);
    }

    fn smooth_ramp(extend: ExtendMode) -> Ramp {
        let colors = [
            (1.0, 0.0, 0.0, 1.0),
            (1.0, 0.8, 0.0, 1.0),
            (0.2, 0.9, 0.1, 0.7),
            (0.0, 0.7, 0.9, 1.0),
            (0.1, 0.1, 0.8, 0.5),
            (0.7, 0.0, 0.8, 1.0),
            (1.0, 1.0, 1.0, 1.0),
            (0.0, 0.0, 0.0, 1.0),
        ];
        let stops: Vec<GradientStop> = colors
            .iter()
            .enumerate()
            .map(|(i, c)| stop(0.1 + 0.7 * i as f32 / 7.0, Color::new(c.0, c.1, c.2, c.3)))
            .collect();
        Ramp::new(&stops, extend).unwrap()
    }

    /// The pixels of `painter` against an exact per-pixel evaluation:
    /// the largest channel difference, and how many pixels differ by more
    /// than one step.
    fn compare_with_exact(painter: &Painter<'_>) -> (u8, usize) {
        let area = painter.area;
        let ev = painter.ev.as_ref().unwrap();
        let mut row = vec![[0u8; 4]; area.width() as usize];
        let (mut worst, mut over) = (0u8, 0usize);
        for y in area.y0..area.y1 {
            painter.fill_row(y, area.x0, &mut row);
            for (i, got) in row.iter().enumerate() {
                let t = painter.t_at(ev, f64::from(area.x0) + i as f64 + 0.5, f64::from(y) + 0.5);
                let want = to_u8(painter.ramp.eval(t as f32));
                let d = got
                    .iter()
                    .zip(&want)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                worst = worst.max(d);
                over += usize::from(d > 1);
            }
        }
        (worst, over)
    }

    #[test]
    fn large_gradients_from_a_table_are_within_a_step_of_the_exact_ones() {
        let area = IRect::new(7, 5, 7 + 521, 5 + 301);
        assert!(table_form(&area));
        // Layer pixels to local space: a scale of one half and an offset.
        let inv = Transform::from_row(0.5, 0.0, 0.0, 0.5, -3.0, 2.0);
        let geoms = [
            Geometry::Linear {
                start: Point::new(20.0, 10.0),
                end: Point::new(230.0, 120.0),
            },
            Geometry::Radial {
                center: Point::new(110.0, 80.0),
                rx: 140.0,
                ry: 90.0,
            },
            Geometry::Conic {
                center: Point::new(130.0, 70.0),
                angle: 0.7,
            },
        ];
        for extend in [ExtendMode::Clamp, ExtendMode::Repeat] {
            let ramp = smooth_ramp(extend);
            for geom in &geoms {
                let painter = Painter::new(&area, &inv, 2.0, &ramp, geom);
                assert!(
                    matches!(painter.source, Source::Lookup(..)),
                    "{geom:?} {extend:?}"
                );
                let (worst, over) = compare_with_exact(&painter);
                match extend {
                    // Continuous: no pixel is more than a step off.
                    ExtendMode::Clamp => {
                        assert!(worst <= 2, "{geom:?}: {worst}");
                        assert_eq!(over, 0, "{geom:?}: {over} pixels more than one step off");
                    }
                    // The seam between periods jumps from the last color to
                    // the first, and which side of it a pixel falls on may
                    // differ: a handful of pixels (4 measured, in 156,821),
                    // not a line of them.
                    ExtendMode::Repeat => {
                        assert!(
                            over <= 16,
                            "{geom:?}: {over} pixels off by more than a step"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hard_stops_move_by_a_fraction_of_a_pixel_in_a_table() {
        let ramp = Ramp::new(
            &[
                stop(0.0, Color::new(1.0, 0.0, 0.0, 1.0)),
                stop(0.5, Color::new(1.0, 0.0, 0.0, 1.0)),
                stop(0.5, Color::new(0.0, 0.0, 1.0, 1.0)),
                stop(1.0, Color::new(0.0, 0.0, 1.0, 1.0)),
            ],
            ExtendMode::Clamp,
        )
        .unwrap();
        let area = IRect::new(0, 0, 640, 200);
        // Slanted, so the table is used (an axis-aligned line is a row or
        // a column of colors).
        let geom = Geometry::Linear {
            start: Point::new(0.0, 0.0),
            end: Point::new(640.0, 90.0),
        };
        let painter = Painter::new(&area, &Transform::identity(), 1.0, &ramp, &geom);
        assert!(matches!(painter.source, Source::Lookup(..)));
        let (_, over) = compare_with_exact(&painter);
        // Only pixels the hard stop falls through may differ (3 measured,
        // in 128,000), not a whole line of the 200 rows.
        assert!(over <= 8, "{over}");
    }

    #[test]
    fn small_gradients_are_evaluated_exactly() {
        let area = IRect::new(0, 0, 200, 200);
        assert!(!table_form(&area));
        let ramp = smooth_ramp(ExtendMode::Clamp);
        let geom = Geometry::Radial {
            center: Point::new(100.0, 100.0),
            rx: 100.0,
            ry: 80.0,
        };
        let painter = Painter::new(&area, &Transform::identity(), 1.0, &ramp, &geom);
        assert!(matches!(painter.source, Source::Exact));
        assert_eq!(compare_with_exact(&painter), (0, 0));
    }
}
