//! Gaussian blur with `cv2.GaussianBlur(src, (0, 0), sigma)` semantics for float images:
//! kernel size `round(8 sigma + 1) | 1`, kernel weights normalised in double precision,
//! `BORDER_REFLECT_101` (repeated when the kernel is wider than the image).

use rayon::prelude::*;

use crate::plane::Plane;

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

/// Separable Gaussian blur.
pub fn gaussian(src: &Plane<f32>, sigma: f64) -> Plane<f32> {
    separable(src, &gaussian_kernel(sigma), &gaussian_kernel(sigma))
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

/// Separable correlation with odd-length kernels `kx` (along rows) and `ky` (along columns),
/// anchored at their centres, with reflect-101 borders.
pub fn separable(src: &Plane<f32>, kx: &[f32], ky: &[f32]) -> Plane<f32> {
    let k = kx;
    let r = (k.len() / 2) as isize;
    let (w, h) = (src.width, src.height);

    // horizontal: per row, padded copy, then accumulate tap by tap (vectorises over x)
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let row = src.row(y);
        let pad: Vec<f32> = (-r..w as isize + r).map(|p| row[reflect101(p, w)]).collect();
        for (i, &kv) in k.iter().enumerate() {
            let seg = &pad[i..i + w];
            for (o, v) in out.iter_mut().zip(seg) {
                *o += kv * v;
            }
        }
    });
    // vertical: per output row, accumulate source rows
    let k = ky;
    let r = (k.len() / 2) as isize;
    let mut data = vec![0f32; w * h];
    data.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        for (i, &kv) in k.iter().enumerate() {
            let sy = reflect101(y as isize + i as isize - r, h);
            let srow = &tmp[sy * w..(sy + 1) * w];
            for (o, v) in out.iter_mut().zip(srow) {
                *o += kv * v;
            }
        }
    });
    Plane::from_vec(w, h, data)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn constant_stays_constant_even_with_huge_kernel() {
        let src = Plane::filled(13, 7, 2.5f32);
        let b = gaussian(&src, 40.0);
        assert!(b.data.iter().all(|v| (v - 2.5).abs() < 1e-4));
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
    fn gaussian5_impulse() {
        let mut src = Plane::filled(9, 1, 0f32);
        src.set(4, 0, 1.0);
        // matches cv2.GaussianBlur(row, (5, 5), 0) on a single-row image
        let b = gaussian5(&src);
        assert_eq!(b.data, vec![0.0, 0.0, 0.0625, 0.25, 0.375, 0.25, 0.0625, 0.0, 0.0]);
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
}
