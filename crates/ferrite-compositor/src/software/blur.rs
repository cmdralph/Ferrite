//! Separable Gaussian blur on 8-bit planes (A8 masks and premultiplied RGBA).
//!
//! For σ ≥ 2 this is the three-box-blur approximation from Filter Effects 1
//! §9.14 (feGaussianBlur) ("let d = floor(s · 3·√(2π)/4 + 0.5) … if d is odd, use
//! three box-blurs of size d … if d is even, two box-blurs of size d … and one
//! of size d+1"), which is within ~3 % of a true Gaussian. Smaller σ use an
//! exact (fixed-point) Gaussian kernel, where box blurs are too coarse.
//! Everything is integer arithmetic, so results are bit-identical everywhere.

/// How samples outside the plane are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    /// Transparent black outside (Filter Effects `edgeMode="none"`).
    Zero,
    /// Replicate the nearest edge sample (`edgeMode="duplicate"`).
    Clamp,
}

/// Below this σ (device px) a blur is visually a no-op.
pub(crate) const MIN_SIGMA: f32 = 0.2;

/// Kernel half-extent in pixels for σ (3σ covers 99.7 % of the Gaussian).
pub(crate) fn blur_extent(sigma: f32) -> i32 {
    if !(sigma.is_finite() && sigma >= MIN_SIGMA) {
        return 0;
    }
    (3.0 * sigma).ceil().min(1_000_000.0) as i32 + 1
}

/// Blur a `w × h` single-channel plane in place.
pub(crate) fn blur_a8(data: &mut [u8], w: usize, h: usize, sigma_x: f32, sigma_y: f32, edge: Edge) {
    blur_plane(data, w, h, 1, sigma_x, sigma_y, edge);
}

/// Blur a `w × h` premultiplied RGBA8 image in place (all four channels).
pub(crate) fn blur_rgba(
    data: &mut [u8],
    w: usize,
    h: usize,
    sigma_x: f32,
    sigma_y: f32,
    edge: Edge,
) {
    blur_plane(data, w, h, 4, sigma_x, sigma_y, edge);
}

/// Above this σ (device px) [`blur_large`] blurs a downsampled copy.
pub(crate) const DOWNSAMPLE_SIGMA: f32 = 8.0;

/// Blur a `w × h` plane of `channels` (1 or 4, premultiplied) by a large
/// σ on a downsampled copy: average k×k blocks, blur that with the σ that
/// makes the three steps add up to σ (box downsample variance (k²−1)/12,
/// bilinear upsample about k²/6, so σ′² ≈ σ²/k² − 1/4 at low resolution),
/// and upsample bilinearly. Blocks are chosen so that σ′ ≈ 6, where the
/// box-blur approximation is still within a few percent of a Gaussian; the
/// result is a smooth image whose error is a few units at most, at a cost
/// independent of σ (Filter Effects 1 §9.14 allows approximations of the
/// Gaussian; browsers downsample large blurs the same way). Smaller σ use
/// the full-resolution blur.
pub(crate) fn blur_large(
    data: &mut [u8],
    w: usize,
    h: usize,
    channels: usize,
    sigma: f32,
    edge: Edge,
) {
    let full = |data: &mut [u8], w: usize, h: usize, sigma: f32| match channels {
        1 => blur_a8(data, w, h, sigma, sigma, edge),
        _ => blur_rgba(data, w, h, sigma, sigma, edge),
    };
    if !(sigma.is_finite() && sigma > DOWNSAMPLE_SIGMA) {
        full(data, w, h, sigma);
        return;
    }
    if w == 0 || h == 0 || !(channels == 1 || channels == 4) {
        return;
    }
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(channels)) else {
        return;
    };
    let Some(data) = data.get_mut(..len) else {
        return;
    };
    let k = ((sigma / 6.0).floor() as usize).clamp(2, 64);
    let (lw, lh) = (w.div_ceil(k), h.div_ceil(k));
    // Downsample: block averages (outside pixels count as transparent for
    // `Edge::Zero`; for `Edge::Clamp` partial blocks average what they hold).
    let mut low = vec![0u8; lw * lh * channels];
    let mut sums = vec![0u32; lw * channels];
    let mut counts = vec![0u32; lw];
    for by in 0..lh {
        sums.fill(0);
        counts.fill(0);
        for y in by * k..((by + 1) * k).min(h) {
            let row = &data[y * w * channels..(y + 1) * w * channels];
            for (x, px) in row.chunks_exact(channels).enumerate() {
                let bx = x / k;
                counts[bx] += 1;
                for (c, &v) in px.iter().enumerate() {
                    sums[bx * channels + c] += u32::from(v);
                }
            }
        }
        for bx in 0..lw {
            let n = match edge {
                Edge::Zero => (k * k) as u32,
                Edge::Clamp => counts[bx].max(1),
            };
            for c in 0..channels {
                low[(by * lw + bx) * channels + c] =
                    ((sums[bx * channels + c] + n / 2) / n).min(255) as u8;
            }
        }
    }
    let kf = k as f32;
    let low_sigma = ((sigma / kf).powi(2) - 0.25).max(0.25).sqrt();
    full(&mut low, lw, lh, low_sigma);
    // Upsample bilinearly (8-bit fixed-point weights), sampling the low
    // texel grid at (x + 0.5) / k − 0.5.
    let coords = |n: usize, ln: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                let f = ((i as f32 + 0.5) / kf - 0.5).max(0.0);
                let i0 = (f.floor() as usize).min(ln - 1);
                let i1 = (i0 + 1).min(ln - 1);
                let t = ((f - i0 as f32).clamp(0.0, 1.0) * 256.0).round() as u32;
                (i0, i1, t)
            })
            .collect()
    };
    let xs = coords(w, lw);
    let ys = coords(h, lh);
    for (y, &(y0, y1, ty)) in ys.iter().enumerate() {
        let row = &mut data[y * w * channels..(y + 1) * w * channels];
        for (x, &(x0, x1, tx)) in xs.iter().enumerate() {
            for c in 0..channels {
                let at = |yy: usize, xx: usize| u32::from(low[(yy * lw + xx) * channels + c]);
                let top = at(y0, x0) * (256 - tx) + at(y0, x1) * tx;
                let bottom = at(y1, x0) * (256 - tx) + at(y1, x1) * tx;
                let v = (top * (256 - ty) + bottom * ty + (1 << 15)) >> 16;
                row[x * channels + c] = v.min(255) as u8;
            }
        }
    }
}

fn blur_plane(
    data: &mut [u8],
    w: usize,
    h: usize,
    channels: usize,
    sigma_x: f32,
    sigma_y: f32,
    edge: Edge,
) {
    if w == 0 || h == 0 || !(channels == 1 || channels == 4) {
        return;
    }
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(channels)) else {
        return;
    };
    let Some(data) = data.get_mut(..len) else {
        return;
    };
    if let Some(passes) = Passes::for_sigma(sigma_x) {
        match channels {
            1 => horizontal::<1>(data, w, &passes, edge),
            _ => horizontal::<4>(data, w, &passes, edge),
        }
    }
    if let Some(passes) = Passes::for_sigma(sigma_y) {
        vertical(data, w * channels, h, &passes, edge);
    }
}

/// Horizontal passes, one row at a time. Each row is copied into a buffer
/// padded (per the edge mode) by more than the kernel reach, so the inner
/// loops need no edge handling.
fn horizontal<const CH: usize>(data: &mut [u8], w: usize, passes: &Passes, edge: Edge) {
    let ch = CH;
    let pad = passes.reach() + 1;
    let stride = w * ch;
    let mut line = vec![0u32; stride];
    let mut out = vec![0u32; stride];
    let mut padded = vec![0u32; (w + 2 * pad) * ch];
    for row in data.chunks_exact_mut(stride) {
        for (l, &v) in line.iter_mut().zip(row.iter()) {
            *l = u32::from(v);
        }
        for step in passes.steps() {
            // Left padding, the line, right padding.
            let (left, rest) = padded.split_at_mut(pad * ch);
            let (mid, right) = rest.split_at_mut(stride);
            mid.copy_from_slice(&line);
            for (i, v) in left.iter_mut().enumerate() {
                *v = match edge {
                    Edge::Zero => 0,
                    Edge::Clamp => line[i % ch],
                };
            }
            for (i, v) in right.iter_mut().enumerate() {
                *v = match edge {
                    Edge::Zero => 0,
                    Edge::Clamp => line[stride - ch + i % ch],
                };
            }
            match step {
                Step::Box(lo, hi) => {
                    let n = (hi - lo + 1) as u32;
                    let div = Div::new(n);
                    let mut sums = [0u32; 4];
                    // Window offsets are within ±(pad − 1), so every index
                    // below stays inside `padded`.
                    for j in lo..=hi {
                        let base = (pad as i64 + j) as usize * ch;
                        for c in 0..ch {
                            sums[c] += padded[base + c];
                        }
                    }
                    let add0 = (pad as i64 + hi + 1) as usize;
                    let sub0 = (pad as i64 + lo) as usize;
                    for i in 0..w {
                        let o = i * ch;
                        let add = (add0 + i) * ch;
                        let sub = (sub0 + i) * ch;
                        for c in 0..ch {
                            out[o + c] = div.div(sums[c] + n / 2);
                            sums[c] = sums[c]
                                .wrapping_add(padded[add + c])
                                .wrapping_sub(padded[sub + c]);
                        }
                    }
                }
                Step::Kernel(k) => {
                    let r = k.len() / 2;
                    for i in 0..w {
                        for c in 0..ch {
                            let mut acc = 0u32;
                            for (t, &wt) in k.iter().enumerate() {
                                acc += wt * padded[(pad + i + t - r) * ch + c];
                            }
                            out[i * ch + c] = (acc + 32768) >> 16;
                        }
                    }
                }
            }
            std::mem::swap(&mut line, &mut out);
        }
        for (d, &v) in row.iter_mut().zip(line.iter()) {
            *d = v.min(255) as u8;
        }
    }
}

/// Vertical passes over whole rows (cache friendly): running column sums
/// for box passes, row accumulation for the kernel.
fn vertical(data: &mut [u8], stride: usize, h: usize, passes: &Passes, edge: Edge) {
    let mut tmp = vec![0u8; data.len()];
    let mut acc = vec![0u32; stride];
    let mut in_data = true;
    for step in passes.steps() {
        let (src, dst): (&[u8], &mut [u8]) = if in_data {
            (&*data, &mut tmp[..])
        } else {
            (&tmp[..], &mut *data)
        };
        let row = |j: i64| -> Option<&[u8]> {
            let j = match edge {
                Edge::Zero if j < 0 || j >= h as i64 => return None,
                Edge::Zero => j,
                Edge::Clamp => j.clamp(0, h as i64 - 1),
            } as usize;
            src.get(j * stride..(j + 1) * stride)
        };
        match step {
            Step::Box(lo, hi) => {
                let n = (hi - lo + 1) as u32;
                let div = Div::new(n);
                acc.fill(0);
                for j in lo..=hi {
                    if let Some(r) = row(j) {
                        for (a, &v) in acc.iter_mut().zip(r) {
                            *a += u32::from(v);
                        }
                    }
                }
                for (y, out) in dst.chunks_exact_mut(stride).enumerate() {
                    for (o, &a) in out.iter_mut().zip(acc.iter()) {
                        *o = div.div(a + n / 2).min(255) as u8;
                    }
                    let y = y as i64;
                    if let Some(r) = row(y + hi + 1) {
                        for (a, &v) in acc.iter_mut().zip(r) {
                            *a = a.wrapping_add(u32::from(v));
                        }
                    }
                    if let Some(r) = row(y + lo) {
                        for (a, &v) in acc.iter_mut().zip(r) {
                            *a = a.wrapping_sub(u32::from(v));
                        }
                    }
                }
            }
            Step::Kernel(k) => {
                let r = (k.len() / 2) as i64;
                for (y, out) in dst.chunks_exact_mut(stride).enumerate() {
                    acc.fill(0);
                    for (t, &wt) in k.iter().enumerate() {
                        if let Some(src_row) = row(y as i64 + t as i64 - r) {
                            for (a, &v) in acc.iter_mut().zip(src_row) {
                                *a += wt * u32::from(v);
                            }
                        }
                    }
                    for (o, &a) in out.iter_mut().zip(acc.iter()) {
                        *o = ((a + 32768) >> 16).min(255) as u8;
                    }
                }
            }
        }
        in_data = !in_data;
    }
    if !in_data {
        data.copy_from_slice(&tmp);
    }
}

/// Exact `x / n` by multiplication: with `m = ⌊2³²/n⌋ + 1`,
/// `⌊x·m / 2³²⌋ = ⌊x/n⌋` for all `x < 2³²/n` (the error term `x/2³²` stays
/// below `1/n`). Box sums are at most `256·n` with `n < 4096`, well inside
/// that range.
#[derive(Clone, Copy)]
struct Div {
    m: u64,
}

impl Div {
    fn new(n: u32) -> Self {
        Self {
            m: (1u64 << 32) / u64::from(n.max(1)) + 1,
        }
    }

    #[inline]
    fn div(self, x: u32) -> u32 {
        ((u64::from(x) * self.m) >> 32) as u32
    }
}

/// One blur pass.
enum Step<'a> {
    Box(i64, i64),
    Kernel(&'a [u32]),
}

enum Passes {
    /// Fixed-point Gaussian weights (sum = 1 << 16), centered.
    Kernel(Vec<u32>),
    /// Box windows `[lo, hi]` relative to the output pixel, applied in order.
    Boxes([(i64, i64); 3]),
}

impl Passes {
    fn for_sigma(sigma: f32) -> Option<Passes> {
        if !(sigma.is_finite() && sigma >= MIN_SIGMA) {
            return None;
        }
        // Bounded so box windows stay below 4096 px (see `Div`).
        let s = f64::from(sigma.min(1000.0));
        if s < 2.0 {
            let r = (3.0 * s).ceil() as usize;
            let mut f = Vec::with_capacity(2 * r + 1);
            for i in 0..=(2 * r) {
                let d = i as f64 - r as f64;
                f.push((-(d * d) / (2.0 * s * s)).exp());
            }
            let total: f64 = f.iter().sum();
            let mut k: Vec<u32> = f
                .iter()
                .map(|v| (v / total * 65536.0).round() as u32)
                .collect();
            let others: u32 = k
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != r)
                .map(|(_, v)| *v)
                .sum();
            if let Some(center) = k.get_mut(r) {
                *center = 65536u32.saturating_sub(others);
            }
            return Some(Passes::Kernel(k));
        }
        let d = (s * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor() as i64;
        let d = d.max(1);
        Some(if d % 2 == 1 {
            let h = (d - 1) / 2;
            Passes::Boxes([(-h, h); 3])
        } else {
            let h = d / 2;
            Passes::Boxes([(-h, h - 1), (-h + 1, h), (-h, h)])
        })
    }

    /// The passes in order. Box windows `[lo, hi]` compute
    /// `round(mean(src[i+lo ..= i+hi]))`; the kernel computes the
    /// fixed-point weighted sum.
    fn steps(&self) -> Vec<Step<'_>> {
        match self {
            Passes::Kernel(k) => vec![Step::Kernel(k)],
            Passes::Boxes(w) => w.iter().map(|&(lo, hi)| Step::Box(lo, hi)).collect(),
        }
    }

    /// Largest |offset| any pass samples.
    fn reach(&self) -> usize {
        match self {
            Passes::Kernel(k) => k.len() / 2,
            Passes::Boxes(w) => w
                .iter()
                .map(|&(lo, hi)| lo.unsigned_abs().max(hi.unsigned_abs()) as usize)
                .max()
                .unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gaussian_step_response(sigma: f32) -> Vec<u8> {
        // A hard edge at x = 50 in a 100-px line.
        let mut v: Vec<u8> = (0..100).map(|x| if x < 50 { 255 } else { 0 }).collect();
        blur_a8(&mut v, 100, 1, sigma, 0.0, Edge::Clamp);
        v
    }

    #[test]
    fn blur_is_monotonic_and_symmetric_around_an_edge() {
        for sigma in [0.8f32, 1.5, 3.0, 7.5] {
            let v = gaussian_step_response(sigma);
            for w in v.windows(2) {
                assert!(w[0] >= w[1], "σ={sigma}: {v:?}");
            }
            // Halfway at the edge (±1 for rounding / box asymmetry).
            let mid = (u32::from(v[49]) + u32::from(v[50])) / 2;
            assert!((120..=135).contains(&mid), "σ={sigma}: mid {mid}");
            assert_eq!(v[0], 255);
            assert_eq!(v[99], 0);
        }
    }

    #[test]
    fn box_approximation_matches_gaussian_within_five_percent() {
        let sigma = 6.0f32;
        let v = gaussian_step_response(sigma);
        for (x, &got) in v.iter().enumerate() {
            let d = (x as f64 + 0.5 - 50.0) / f64::from(sigma);
            // Step response of a Gaussian: 1 - Φ(d).
            let expected = 255.0 * 0.5 * erfc(d / std::f64::consts::SQRT_2);
            assert!(
                (f64::from(got) - expected).abs() <= 0.05 * 255.0,
                "x={x} got={got} expected={expected}"
            );
        }
    }

    fn erfc(x: f64) -> f64 {
        // Abramowitz–Stegun 7.1.26.
        let t = 1.0 / (1.0 + 0.3275911 * x.abs());
        let y = t
            * (0.254829592
                + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
        let e = y * (-x * x).exp();
        if x >= 0.0 { e } else { 2.0 - e }
    }

    #[test]
    fn zero_edge_darkens_borders_clamp_does_not() {
        let mut a = vec![255u8; 20];
        blur_a8(&mut a, 20, 1, 3.0, 0.0, Edge::Zero);
        assert!(a[0] < 200);
        let mut b = vec![255u8; 20];
        blur_a8(&mut b, 20, 1, 3.0, 0.0, Edge::Clamp);
        assert!(b.iter().all(|&v| v == 255));
    }

    #[test]
    fn reciprocal_division_is_exact_for_box_sums() {
        for n in (1u32..4096).step_by(7).chain([1, 2, 3, 4095]) {
            let d = Div::new(n);
            for x in (0..256 * n)
                .step_by((n as usize / 3).max(1))
                .chain([256 * n - 1])
            {
                assert_eq!(d.div(x), x / n, "{x} / {n}");
            }
        }
    }

    #[test]
    fn large_blurs_downsample_and_stay_close_to_the_full_blur() {
        // A bright square blurred with σ = 24: the downsampled blur stays
        // within a few units of the full-resolution one everywhere.
        let n = 200;
        let mut full = vec![0u8; n * n * 4];
        for y in 80..120 {
            for x in 60..140 {
                full[(y * n + x) * 4..(y * n + x) * 4 + 4].copy_from_slice(&[200, 100, 50, 255]);
            }
        }
        let mut fast = full.clone();
        blur_rgba(&mut full, n, n, 24.0, 24.0, Edge::Zero);
        blur_large(&mut fast, n, n, 4, 24.0, Edge::Zero);
        let worst = full
            .iter()
            .zip(&fast)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(worst <= 6, "max difference {worst}");
        // Premultiplication survives (color ≤ alpha).
        for px in fast.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3], "{px:?}");
        }
        // Hostile sizes and σ are harmless.
        let mut tiny = vec![255u8; 4];
        blur_large(&mut tiny, 1, 1, 4, 400.0, Edge::Zero);
        blur_large(&mut tiny, 1, 1, 4, f32::NAN, Edge::Zero);
        blur_large(&mut tiny, 3, 3, 4, 400.0, Edge::Zero);
    }

    #[test]
    fn vertical_and_horizontal_blur_agree() {
        // A single bright pixel blurs into the same profile along both axes
        // (up to the rounding between the horizontal and vertical passes).
        let n = 41;
        let mut img = vec![0u8; n * n];
        img[20 * n + 20] = 255;
        blur_a8(&mut img, n, n, 4.0, 4.0, Edge::Zero);
        for i in 0..n {
            assert!(img[20 * n + i].abs_diff(img[i * n + 20]) <= 1, "{i}");
        }
        // RGBA blurs every channel identically.
        let mut rgba = vec![0u8; n * n * 4];
        for c in 0..4 {
            rgba[(20 * n + 20) * 4 + c] = 255;
        }
        blur_rgba(&mut rgba, n, n, 4.0, 4.0, Edge::Zero);
        for i in 0..n * n {
            assert_eq!(rgba[i * 4], img[i]);
            assert_eq!(rgba[i * 4 + 3], img[i]);
        }
    }
}
