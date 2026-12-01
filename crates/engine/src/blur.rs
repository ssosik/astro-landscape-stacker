//! Gaussian blur with `cv2.GaussianBlur(src, (0, 0), sigma)` semantics for float images:
//! kernel size `round(8 sigma + 1) | 1`, kernel weights normalised in double precision,
//! `BORDER_REFLECT_101` (repeated when the kernel is wider than the image).

use rayon::prelude::*;

use crate::plane::Plane;

/// Kernels longer than this are applied with FFTs instead of direct sums.
const FFT_MIN_TAPS: usize = 129;

/// Correlate every row (`vertical == false`) or column of a `w x h` buffer with `k`.
fn filter_lines(src: &[f32], w: usize, h: usize, k: &[f32], vertical: bool) -> Vec<f32> {
    if k.len() >= FFT_MIN_TAPS {
        return filter_lines_fft(src, w, h, k, vertical);
    }
    let r = (k.len() / 2) as isize;
    let mut out = vec![0f32; w * h];
    if !vertical {
        // per row: padded copy, then accumulate tap by tap (vectorises over x)
        out.par_chunks_mut(w).enumerate().for_each(|(y, o)| {
            let row = &src[y * w..(y + 1) * w];
            let pad: Vec<f32> = (-r..w as isize + r).map(|p| row[reflect101(p, w)]).collect();
            for (i, &kv) in k.iter().enumerate() {
                for (o, v) in o.iter_mut().zip(&pad[i..i + w]) {
                    *o += kv * v;
                }
            }
        });
    } else {
        // per output row: accumulate source rows
        out.par_chunks_mut(w).enumerate().for_each(|(y, o)| {
            for (i, &kv) in k.iter().enumerate() {
                let sy = reflect101(y as isize + i as isize - r, h);
                for (o, v) in o.iter_mut().zip(&src[sy * w..(sy + 1) * w]) {
                    *o += kv * v;
                }
            }
        });
    }
    out
}

fn filter_lines_fft(src: &[f32], w: usize, h: usize, k: &[f32], vertical: bool) -> Vec<f32> {
    use rustfft::FftPlanner;
    use rustfft::num_complex::Complex;
    let (len, count) = if vertical { (h, w) } else { (w, h) };
    let r = k.len() / 2;
    let padded = len + 2 * r;
    let n = crate::phasecorr::optimal_dft_size(padded + k.len() - 1);
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    // spectrum of the reversed kernel (correlation = convolution with the reversed kernel)
    let mut kf = vec![Complex::new(0.0, 0.0); n];
    for (i, &v) in k.iter().rev().enumerate() {
        kf[i] = Complex::new(v as f64, 0.0);
    }
    fwd.process(&mut kf);
    let scale = 1.0 / n as f64;
    let lines: Vec<Vec<f32>> = (0..count)
        .into_par_iter()
        .map_init(
            || vec![Complex::new(0.0, 0.0); n],
            |buf, line| {
                let at = |p: usize| if vertical { src[p * w + line] } else { src[line * w + p] };
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = if i < padded {
                        Complex::new(at(reflect101(i as isize - r as isize, len)) as f64, 0.0)
                    } else {
                        Complex::new(0.0, 0.0)
                    };
                }
                fwd.process(buf);
                for (b, kv) in buf.iter_mut().zip(&kf) {
                    *b *= kv;
                }
                inv.process(buf);
                // full convolution index i + 2r is the correlation centred at padded i + r
                (0..len).map(|i| (buf[i + 2 * r].re * scale) as f32).collect()
            },
        )
        .collect();
    let mut out = vec![0f32; w * h];
    for (line, vals) in lines.into_iter().enumerate() {
        for (p, v) in vals.into_iter().enumerate() {
            if vertical {
                out[p * w + line] = v;
            } else {
                out[line * w + p] = v;
            }
        }
    }
    out
}

/// Separable Gaussian blur.
pub fn gaussian(src: &Plane<f32>, sigma: f64) -> Plane<f32> {
    separable(src, &gaussian_kernel(sigma), &gaussian_kernel(sigma))
}

/// OpenCV `getGaussianKernel(n, sigma)` for sigma > 0.
pub fn gaussian_kernel(sigma: f64) -> Vec<f32> {
    let n = (((sigma * 4.0 * 2.0 + 1.0).round_ties_even() as i64) | 1) as usize;
    let scale2 = -0.5 / (sigma * sigma);
    let c: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - (n - 1) as f64 * 0.5;
            (scale2 * x * x).exp()
        })
        .collect();
    let s = 1.0 / c.iter().sum::<f64>();
    c.iter().map(|v| (v * s) as f32).collect()
}

/// `cv2.GaussianBlur(src, (5, 5), 0)`: OpenCV's fixed 5-tap kernel `[1, 4, 6, 4, 1] / 16`.
pub fn gaussian5(src: &Plane<f32>) -> Plane<f32> {
    const K: [f32; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];
    separable(src, &K, &K)
}

/// Central-difference derivatives `cv2.filter2D(src, -1, [-0.5, 0, 0.5])` along x and along
/// y (reflect-101 borders).
pub fn gradients(src: &Plane<f32>) -> (Plane<f32>, Plane<f32>) {
    const D: [f32; 3] = [-0.5, 0.0, 0.5];
    const ONE: [f32; 1] = [1.0];
    (separable(src, &D, &ONE), separable(src, &ONE, &D))
}

/// OpenCV `borderInterpolate(p, len, BORDER_REFLECT_101)`.
#[inline]
pub fn reflect101(mut p: isize, len: usize) -> usize {
    let len = len as isize;
    if len == 1 {
        return 0;
    }
    while p < 0 || p >= len {
        if p < 0 {
            p = -p;
        } else {
            p = 2 * len - p - 2;
        }
    }
    p as usize
}

/// Separable correlation with odd-length kernels `kx` (along rows) and `ky` (along columns),
/// anchored at their centres, with reflect-101 borders. Long kernels (the very wide blurs of
/// the matte and level matching) go through FFTs: the same result up to rounding.
pub fn separable(src: &Plane<f32>, kx: &[f32], ky: &[f32]) -> Plane<f32> {
    let (w, h) = (src.width, src.height);
    let tmp = filter_lines(&src.data, w, h, kx, false);
    let data = filter_lines(&tmp, w, h, ky, true);
    Plane::from_vec(w, h, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_stays_constant_even_with_huge_kernel() {
        let src = Plane::filled(13, 7, 2.5f32);
        let b = gaussian(&src, 40.0);
        assert!(b.data.iter().all(|v| (v - 2.5).abs() < 1e-4));
    }

    #[test]
    fn fft_path_matches_direct_sums() {
        // a 161-tap kernel takes the FFT path; compare with a direct reflect-101 correlation
        let (w, h) = (53, 37);
        let src = Plane::from_vec(w, h, (0..w * h).map(|i| ((i * 7919) % 101) as f32 / 100.0).collect());
        let k = gaussian_kernel(20.0);
        assert!(k.len() >= FFT_MIN_TAPS);
        let fast = gaussian(&src, 20.0);
        let r = (k.len() / 2) as isize;
        for &(x, y) in &[(0usize, 0usize), (26, 18), (52, 36), (3, 30)] {
            let mut v = 0f64;
            for (i, &ki) in k.iter().enumerate() {
                for (j, &kj) in k.iter().enumerate() {
                    let sx = reflect101(x as isize + j as isize - r, w);
                    let sy = reflect101(y as isize + i as isize - r, h);
                    v += ki as f64 * kj as f64 * src.get(sx, sy) as f64;
                }
            }
            assert!((fast.get(x, y) as f64 - v).abs() < 1e-5, "({x},{y}): {} vs {v}", fast.get(x, y));
        }
    }

    #[test]
    fn gaussian5_impulse() {
        let mut src = Plane::filled(9, 1, 0f32);
        src.set(4, 0, 1.0);
        // matches cv2.GaussianBlur(row, (5, 5), 0) on a single-row image
        let b = gaussian5(&src);
        assert_eq!(b.data, vec![0.0, 0.0, 0.0625, 0.25, 0.375, 0.25, 0.0625, 0.0, 0.0]);
    }

    #[test]
    fn gradient_of_ramp_and_reflected_edges() {
        // value = 10 x + y
        let src = Plane::from_vec(4, 3, (0..12).map(|i| (10 * (i % 4) + i / 4) as f32).collect());
        let (gx, gy) = gradients(&src);
        // interior: exact slopes; edges: reflect-101 makes the central difference 0
        assert_eq!(gx.row(1), &[0.0, 10.0, 10.0, 0.0]);
        assert_eq!(gy.data[4..8], [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(gy.row(0), &[0.0; 4]);
    }

    #[test]
    fn impulse_spreads_symmetrically() {
        let mut src = Plane::filled(21, 21, 0f32);
        src.set(10, 10, 1.0);
        let b = gaussian(&src, 2.0);
        assert!((b.get(8, 10) - b.get(12, 10)).abs() < 1e-7);
        assert!((b.get(10, 8) - b.get(10, 12)).abs() < 1e-7);
        assert!((b.data.iter().sum::<f32>() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn kernel_size_and_sum() {
        let k = gaussian_kernel(3.0);
        assert_eq!(k.len(), 25);
        assert!((k.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert_eq!(gaussian_kernel(1.2).len(), 11); // round(10.6) = 11
    }

    #[test]
    fn reflect101_repeats() {
        let v: Vec<usize> = (-5..9).map(|p| reflect101(p, 4)).collect();
        assert_eq!(v, vec![1, 2, 3, 2, 1, 0, 1, 2, 3, 2, 1, 0, 1, 2]);
    }
}
