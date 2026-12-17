//! CSS filter functions applied to a group's offscreen pixmap
//! (Filter Effects 1 §6 "Filter Functions", defined by the primitive
//! equivalents in §13.1). Per §6 they operate in sRGB, not linearRGB.
//! Lengths are in the group's local space and arrive here pre-scaled to
//! device pixels.

use ferrite_gfx::Point;
use ferrite_paint::Filter;
use tiny_skia::{Pixmap, Transform};

use super::blur::{Edge, blur_extent, blur_large};
use super::geom::IRect;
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

/// What one filter does to pixel regions, in device pixels of its group's
/// layer (the same quantities [`apply_filters`] uses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// Color functions: every output pixel depends only on the same input pixel.
    Same,
    /// `blur()`: the kernel's half-extent.
    Blur(i32),
    /// `drop-shadow()`: the source, plus the blurred source shifted by `(dx, dy)`.
    Shadow { dx: i32, dy: i32, r: i32 },
}

/// Most rectangles a region is tracked as before it is merged into its
/// bounding box (each drop-shadow doubles the count).
const MAX_REGION_RECTS: usize = 8;

fn device_reach(f: &Filter, scale: f32, linear: &Transform) -> Reach {
    match *f {
        Filter::Blur(sigma) => Reach::Blur(blur_extent(device_sigma(sigma, scale))),
        Filter::DropShadow { offset, blur, .. } => {
            let (ox, oy) = shadow_shift(offset, linear);
            // Far beyond any layer (MAX_SURFACE_EDGE), and safe to add.
            let lim = (1 << 24) as f32;
            Reach::Shadow {
                dx: ox.round().clamp(-lim, lim) as i32,
                dy: oy.round().clamp(-lim, lim) as i32,
                r: blur_extent(device_sigma(blur, scale)),
            }
        }
        _ => Reach::Same,
    }
}

fn translate(r: &IRect, dx: i32, dy: i32) -> IRect {
    if r.is_empty() {
        return *r;
    }
    IRect::new(
        r.x0.saturating_add(dx),
        r.y0.saturating_add(dy),
        r.x1.saturating_add(dx),
        r.y1.saturating_add(dy),
    )
}

fn bbox(rects: &[IRect]) -> IRect {
    rects.iter().fold(IRect::EMPTY, |acc, r| acc.union(r))
}

/// Device-pixel extents of a filtered group (see [`group_extent`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GroupExtent {
    /// The layer the group must be rendered into for its visible output to
    /// be exact.
    pub layer: IRect,
    /// The visible output alone (`clip` ∩ where the filters can paint): the
    /// degraded layer used when `layer` exceeds the memory limits.
    pub visible: IRect,
}

/// The offscreen layer a group with `filters` needs (Filter Effects 1
/// §13.1.9 `blur()`, §13.1.10 `drop-shadow()`), given its content's device
/// bounds `content` (`None`: unknown) and the visible `clip`.
///
/// Filters run in place on one pixmap, so every intermediate result that a
/// later filter reads must lie inside it. Going backwards from the clip,
/// `R[k]` is where the result of the first `k` filters is read: a blur needs
/// its output region grown by its kernel reach, a drop-shadow needs its
/// output region plus that region shifted back by the offset and grown by
/// the shadow blur. Going forwards from the content, `F[k]` is where that
/// result can be non-transparent. The layer is the bounding box of every
/// `R[k] ∩ F[k]`: a large drop-shadow offset then costs the two areas it
/// connects, not the clip grown by the offset in every direction.
pub(crate) fn group_extent(
    content: Option<IRect>,
    clip: IRect,
    filters: &[Filter],
    scale: f32,
    linear: &Transform,
) -> GroupExtent {
    let ops: Vec<Reach> = filters
        .iter()
        .map(|f| device_reach(f, scale, linear))
        .collect();
    // One filter applied to a region (rect list); `back` runs it in reverse.
    let step = |region: &[IRect], op: Reach, back: bool| -> Vec<IRect> {
        let mut out: Vec<IRect> = match op {
            Reach::Same => region.to_vec(),
            Reach::Blur(r) => region.iter().map(|p| p.inflate(r)).collect(),
            Reach::Shadow { dx, dy, r } => {
                let (dx, dy) = if back { (-dx, -dy) } else { (dx, dy) };
                region
                    .iter()
                    .copied()
                    .chain(region.iter().map(|p| translate(p, dx, dy).inflate(r)))
                    .collect()
            }
        };
        out.retain(|p| !p.is_empty());
        if out.len() > MAX_REGION_RECTS {
            out = vec![bbox(&out)];
        }
        out
    };
    // Backwards from the clip: where each intermediate result is read.
    let mut needed: Vec<Vec<IRect>> = vec![vec![clip]];
    for op in ops.iter().rev() {
        let before = step(needed.last().map_or(&[][..], Vec::as_slice), *op, true);
        needed.push(before);
    }
    needed.reverse();
    // Forwards from the content: where each result can be non-transparent.
    let source = content.unwrap_or_else(|| needed.first().map_or(clip, |r| bbox(r)));
    let mut reach: Vec<Vec<IRect>> = vec![vec![source]];
    for op in &ops {
        let after = step(reach.last().map_or(&[][..], Vec::as_slice), *op, false);
        reach.push(after);
    }
    let mut layer = IRect::EMPTY;
    for (pieces, regions) in needed.iter().zip(&reach) {
        for p in pieces {
            for f in regions {
                layer = layer.union(&p.intersect(f));
            }
        }
    }
    let visible = reach.last().map_or(IRect::EMPTY, |regions| {
        regions
            .iter()
            .fold(IRect::EMPTY, |acc, f| acc.union(&f.intersect(&clip)))
    });
    GroupExtent { layer, visible }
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

/// Pixmaps with at least this many pixels get a table per alpha for a
/// diagonal matrix (a table costs about as much as 64 pixels to make).
const TABLE_MIN_PIXELS: usize = 1 << 16;

impl ColorMatrix {
    /// Each output channel depends on the same input channel alone.
    fn is_diagonal(&self) -> bool {
        (0..3).all(|i| (0..3).all(|j| i == j || self.m[i][j] == 0.0))
    }
}

/// The filtered pixel for the premultiplied `px` (`a` is nonzero).
fn matrix_pixel(cm: &ColorMatrix, px: [u8; 4]) -> [u8; 4] {
    let mut px = px;
    {
        let a = px[3];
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
    px
}

fn apply_color_matrix(pm: &mut Pixmap, cm: &ColorMatrix) {
    let pixels = pm.data_mut().as_chunks_mut::<4>().0;
    if cm.is_diagonal() && pixels.len() >= TABLE_MIN_PIXELS {
        // The output channel is a function of its input channel and the
        // alpha: tables per alpha (made as pixels with that alpha turn up)
        // give exactly the pixels the formula does.
        let mut tables: Vec<Option<Box<[[u8; 4]; 256]>>> = vec![None; 256];
        for px in pixels.iter_mut() {
            let a = usize::from(px[3]);
            if a == 0 {
                continue;
            }
            let table = tables[a].get_or_insert_with(|| {
                let mut t = Box::new([[0u8; 4]; 256]);
                for (c, e) in t.iter_mut().enumerate() {
                    let c = c as u8;
                    *e = matrix_pixel(cm, [c, c, c, a as u8]);
                }
                t
            });
            *px = [
                table[usize::from(px[0])][0],
                table[usize::from(px[1])][1],
                table[usize::from(px[2])][2],
                table[0][3],
            ];
        }
        return;
    }
    for px in pixels.iter_mut() {
        if px[3] != 0 {
            *px = matrix_pixel(cm, *px);
        }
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
                    blur_large(pm.data_mut(), w, h, 4, s, Edge::Zero);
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

/// A drop-shadow offset (local units) in device pixels.
fn shadow_shift(offset: Point, linear: &Transform) -> (f32, f32) {
    if offset.x.is_finite() && offset.y.is_finite() {
        (
            linear.sx * offset.x + linear.kx * offset.y,
            linear.ky * offset.x + linear.sy * offset.y,
        )
    } else {
        (0.0, 0.0)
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
    let (ox, oy) = shadow_shift(offset, linear);
    let dx = ox.round().clamp(-(w as f32), w as f32) as i64;
    let dy = oy.round().clamp(-(h as f32), h as f32) as i64;
    let mut alpha: Vec<u8> = pm.data().as_chunks::<4>().0.iter().map(|p| p[3]).collect();
    if blur_extent(sigma) > 0 {
        blur_large(&mut alpha, w, h, 1, sigma, Edge::Zero);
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
    fn group_extent_follows_drop_shadow_offsets() {
        let id = Transform::identity();
        let clip = IRect::new(0, 0, 100, 100);
        let content = Some(IRect::new(10, 10, 30, 30));
        let shadow = |x: f32, y: f32| Filter::DropShadow {
            offset: Point::new(x, y),
            blur: 0.0,
            color: ferrite_gfx::Color::BLACK,
        };
        // Offset within the clip: content plus its shadow.
        let e = group_extent(content, clip, &[shadow(40.0, 0.0)], 1.0, &id);
        assert_eq!(e.layer, IRect::new(10, 10, 70, 30));
        assert_eq!(e.visible, e.layer);
        // A huge offset moves the shadow out of view: only the content is
        // needed (the old symmetric outset made this 20000 px wide).
        let e = group_extent(content, clip, &[shadow(10_000.0, 0.0)], 1.0, &id);
        assert_eq!(e.layer, IRect::new(10, 10, 30, 30));
        // Content far off-screen whose shadow lands in view: the layer spans
        // the source and the visible shadow.
        let far = Some(IRect::new(-500, 10, -480, 30));
        let e = group_extent(far, clip, &[shadow(500.0, 0.0)], 1.0, &id);
        assert_eq!(e.layer, IRect::new(-500, 10, 20, 30));
        assert_eq!(e.visible, IRect::new(0, 10, 20, 30));
        // A blur before the shadow reads around the shadow's source too.
        let e = group_extent(
            content,
            clip,
            &[Filter::Blur(2.0), shadow(10_000.0, 0.0)],
            1.0,
            &id,
        );
        let r = blur_extent(2.0);
        assert_eq!(e.layer, IRect::new(10, 10, 30, 30).inflate(r));
        // Unknown content: whatever the clip depends on.
        let e = group_extent(None, clip, &[Filter::Blur(1.0)], 1.0, &id);
        assert_eq!(e.layer, clip.inflate(blur_extent(1.0)));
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
