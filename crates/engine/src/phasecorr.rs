//! `cv2.phaseCorrelate(a, b)` (OpenCV 5.1 `modules/imgproc/src/phasecorr.cpp`), without a
//! window: zero-pad to the optimal DFT size, cross-power spectrum `A conj(B) / |A conj(B)|`,
//! inverse DFT, shift zero lag to the centre, 5x5 weighted centroid around the highest peak.
//! Returns the shift (dx, dy) such that `b` is `a` moved by (dx, dy).

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

use crate::plane::Plane;

fn fft2(data: &mut [Complex<f64>], w: usize, h: usize, inverse: bool) {
    let mut planner = FftPlanner::new();
    let (fw, fh) = if inverse {
        (planner.plan_fft_inverse(w), planner.plan_fft_inverse(h))
    } else {
        (planner.plan_fft_forward(w), planner.plan_fft_forward(h))
    };
    for row in data.chunks_exact_mut(w) {
        fw.process(row);
    }
    let mut col = vec![Complex::new(0.0, 0.0); h];
    for x in 0..w {
        for y in 0..h {
            col[y] = data[y * w + x];
        }
        fh.process(&mut col);
        for y in 0..h {
            data[y * w + x] = col[y];
        }
    }
}

/// Smallest size >= n whose only prime factors are 2, 3 and 5 (`cv::getOptimalDFTSize`).
pub fn optimal_dft_size(n: usize) -> usize {
    let mut m = n.max(1);
    loop {
        let mut k = m;
        for p in [2, 3, 5] {
            while k.is_multiple_of(p) {
                k /= p;
            }
        }
        if k == 1 {
            return m;
        }
        m += 1;
    }
}

pub fn phase_correlate(a: &Plane<f32>, b: &Plane<f32>) -> (f64, f64) {
    assert!(a.same_shape(b));
    let (w, h) = (optimal_dft_size(a.width), optimal_dft_size(a.height));
    let pad = |p: &Plane<f32>| -> Vec<Complex<f64>> {
        let mut v = vec![Complex::new(0.0, 0.0); w * h];
        for y in 0..p.height {
            for (x, &s) in p.row(y).iter().enumerate() {
                v[y * w + x] = Complex::new(s as f64, 0.0);
            }
        }
        v
    };
    let (mut fa, mut fb) = (pad(a), pad(b));
    fft2(&mut fa, w, h, false);
    fft2(&mut fb, w, h, false);
    let eps = f32::EPSILON as f64;
    let mut c: Vec<Complex<f64>> = fa
        .iter()
        .zip(&fb)
        .map(|(x, y)| {
            let p = x * y.conj();
            let m = p.norm();
            p * (m / (m * m + eps))
        })
        .collect();
    fft2(&mut c, w, h, true);
    // shift zero lag to the centre
    let mut s = vec![0f64; w * h];
    for y in 0..h {
        for x in 0..w {
            s[((y + h / 2) % h) * w + (x + w / 2) % w] = c[y * w + x].re;
        }
    }
    let (mut px, mut py, mut best) = (0usize, 0usize, f64::NEG_INFINITY);
    for (i, &v) in s.iter().enumerate() {
        if v > best {
            best = v;
            (px, py) = (i % w, i / w);
        }
    }
    let (mut cx, mut cy, mut sum) = (0.0, 0.0, 0.0);
    for y in py.saturating_sub(2)..=(py + 2).min(h - 1) {
        for x in px.saturating_sub(2)..=(px + 2).min(w - 1) {
            let v = s[y * w + x];
            cx += x as f64 * v;
            cy += y as f64 * v;
            sum += v;
        }
    }
    sum += f64::EPSILON;
    (w as f64 / 2.0 - cx / sum, h as f64 / 2.0 - cy / sum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blur::gaussian;

    #[test]
    fn optimal_sizes() {
        assert_eq!(optimal_dft_size(1168), 1200);
        assert_eq!(optimal_dft_size(1752), 1800);
        assert_eq!(optimal_dft_size(64), 64);
        assert_eq!(optimal_dft_size(7), 8);
    }

    #[test]
    fn recovers_integer_and_subpixel_shift() {
        let (w, h) = (96, 64);
        let spots = |dx: f64, dy: f64| {
            let mut p = Plane::filled(w, h, 0f32);
            for k in 0..25 {
                let x = ((k * 37) % 80 + 8) as f64 + dx;
                let y = ((k * 23) % 48 + 8) as f64 + dy;
                p.set(x.round() as usize, y.round() as usize, 1.0 + k as f32 * 0.1);
            }
            gaussian(&p, 1.5)
        };
        let (dx, dy) = phase_correlate(&spots(0.0, 0.0), &spots(5.0, -3.0));
        assert!((dx - 5.0).abs() < 0.3 && (dy + 3.0).abs() < 0.3, "({dx}, {dy})");
    }
}
