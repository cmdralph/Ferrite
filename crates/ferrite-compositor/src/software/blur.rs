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

fn blur_plane(
    data: &mut [u8],
    w: usize,
    h: usize,
    channels: usize,
    sigma_x: f32,
    sigma_y: f32,
    edge: Edge,
) {
    if w == 0 || h == 0 || data.len() < w * h * channels {
        return;
    }
    let mut line = Vec::new();
    let mut tmp = Vec::new();
    if let Some(passes) = Passes::for_sigma(sigma_x) {
        line.resize(w, 0u32);
        tmp.resize(w, 0u32);
        for y in 0..h {
            for c in 0..channels {
                for (x, v) in line.iter_mut().enumerate() {
                    *v = u32::from(data[(y * w + x) * channels + c]);
                }
                passes.run(&mut line, &mut tmp, edge);
                for (x, v) in line.iter().enumerate() {
                    data[(y * w + x) * channels + c] = (*v).min(255) as u8;
                }
            }
        }
    }
    if let Some(passes) = Passes::for_sigma(sigma_y) {
        line.resize(h, 0u32);
        tmp.resize(h, 0u32);
        for x in 0..w {
            for c in 0..channels {
                for (y, v) in line.iter_mut().enumerate() {
                    *v = u32::from(data[(y * w + x) * channels + c]);
                }
                passes.run(&mut line, &mut tmp, edge);
                for (y, v) in line.iter().enumerate() {
                    data[(y * w + x) * channels + c] = (*v).min(255) as u8;
                }
            }
        }
    }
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
        let s = f64::from(sigma);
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

    fn run(&self, line: &mut [u32], tmp: &mut [u32], edge: Edge) {
        match self {
            Passes::Kernel(k) => {
                convolve(line, tmp, k, edge);
                line.copy_from_slice(tmp);
            }
            Passes::Boxes(windows) => {
                for &(lo, hi) in windows {
                    box_pass(line, tmp, lo, hi, edge);
                    line.copy_from_slice(tmp);
                }
            }
        }
    }
}

#[inline]
fn sample(line: &[u32], j: i64, edge: Edge) -> u32 {
    let n = line.len() as i64;
    match edge {
        Edge::Zero => {
            if j < 0 || j >= n {
                0
            } else {
                line.get(j as usize).copied().unwrap_or(0)
            }
        }
        Edge::Clamp => line
            .get(j.clamp(0, n.saturating_sub(1).max(0)) as usize)
            .copied()
            .unwrap_or(0),
    }
}

fn convolve(src: &[u32], dst: &mut [u32], kernel: &[u32], edge: Edge) {
    let r = (kernel.len() / 2) as i64;
    for (i, out) in dst.iter_mut().enumerate() {
        let mut acc: u64 = 0;
        for (k, &wt) in kernel.iter().enumerate() {
            let j = i as i64 + k as i64 - r;
            acc += u64::from(sample(src, j, edge)) * u64::from(wt);
        }
        *out = ((acc + 32768) >> 16) as u32;
    }
}

/// One box pass: `dst[i] = round(mean(src[i+lo ..= i+hi]))` with a running sum.
fn box_pass(src: &[u32], dst: &mut [u32], lo: i64, hi: i64, edge: Edge) {
    let n = (hi - lo + 1).max(1) as u64;
    let mut sum: u64 = 0;
    for j in lo..=hi {
        sum += u64::from(sample(src, j, edge));
    }
    for (i, out) in dst.iter_mut().enumerate() {
        *out = ((sum + n / 2) / n) as u32;
        let i = i as i64;
        sum += u64::from(sample(src, i + hi + 1, edge));
        sum -= u64::from(sample(src, i + lo, edge));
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
}
