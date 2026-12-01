//! Homography estimation as `cv2.findHomography(src, dst, cv2.RANSAC, thresh)` does it in
//! OpenCV 5.1 (`modules/geometry/src/fundam.cpp`, `ptsetreg.cpp`):
//!
//! 1. RANSAC on 4-point samples (rejecting collinear or orientation-inconsistent samples),
//!    a point being an inlier when its squared reprojection error (computed in `f32`) is at
//!    most `thresh²`; confidence 0.995, at most 2000 iterations, adaptively fewer.
//! 2. A normalised DLT on all inliers of the best model.
//! 3. Levenberg–Marquardt on the reprojection error of those inliers.
//!
//! The final homography depends on the inlier set, not on the random samples, so a seeded
//! generator replaces OpenCV's: results match whenever the inlier sets do.

use crate::linalg::Mat3;

pub type Pt = (f32, f32);

/// Jacobi eigen-decomposition of a symmetric n x n matrix; returns the eigenvector of the
/// smallest eigenvalue.
fn smallest_eigenvector(a: &[f64], n: usize) -> Vec<f64> {
    let mut a = a.to_vec();
    let mut v = vec![0f64; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }
    for _sweep in 0..100 {
        let off: f64 = (0..n)
            .flat_map(|i| (0..n).filter(move |&j| j != i).map(move |j| (i, j)))
            .map(|(i, j)| a[i * n + j].powi(2))
            .sum();
        if off < 1e-30 {
            break;
        }
        for p in 0..n {
            for q in p + 1..n {
                let apq = a[p * n + q];
                if apq.abs() < 1e-300 {
                    continue;
                }
                let theta = (a[q * n + q] - a[p * n + p]) / (2.0 * apq);
                let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                let t = if theta == 0.0 { 1.0 } else { t };
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..n {
                    let (akp, akq) = (a[k * n + p], a[k * n + q]);
                    a[k * n + p] = c * akp - s * akq;
                    a[k * n + q] = s * akp + c * akq;
                }
                for k in 0..n {
                    let (apk, aqk) = (a[p * n + k], a[q * n + k]);
                    a[p * n + k] = c * apk - s * aqk;
                    a[q * n + k] = s * apk + c * aqk;
                }
                for k in 0..n {
                    let (vkp, vkq) = (v[k * n + p], v[k * n + q]);
                    v[k * n + p] = c * vkp - s * vkq;
                    v[k * n + q] = s * vkp + c * vkq;
                }
            }
        }
    }
    let k = (0..n).min_by(|&i, &j| a[i * n + i].total_cmp(&a[j * n + j])).unwrap();
    (0..n).map(|i| v[i * n + k]).collect()
}

/// Normalised DLT (OpenCV's `HomographyEstimatorCallback::runKernel`), scaled so h22 = 1.
pub fn dlt(src: &[Pt], dst: &[Pt]) -> Option<Mat3> {
    let n = src.len() as f64;
    let mean = |p: &[Pt]| {
        let (sx, sy) = p.iter().fold((0f64, 0f64), |a, q| (a.0 + q.0 as f64, a.1 + q.1 as f64));
        (sx / n, sy / n)
    };
    let (cm, c_m) = (mean(dst), mean(src));
    let spread = |p: &[Pt], c: (f64, f64)| {
        p.iter().fold((0f64, 0f64), |a, q| (a.0 + (q.0 as f64 - c.0).abs(), a.1 + (q.1 as f64 - c.1).abs()))
    };
    let (sm, s_m) = (spread(dst, cm), spread(src, c_m));
    if sm.0 < f64::EPSILON || sm.1 < f64::EPSILON || s_m.0 < f64::EPSILON || s_m.1 < f64::EPSILON {
        return None;
    }
    let sm = (n / sm.0, n / sm.1);
    let s_m = (n / s_m.0, n / s_m.1);
    let mut ltl = [0f64; 81];
    for (big, small) in src.iter().zip(dst) {
        let x = (small.0 as f64 - cm.0) * sm.0;
        let y = (small.1 as f64 - cm.1) * sm.1;
        let bx = (big.0 as f64 - c_m.0) * s_m.0;
        let by = (big.1 as f64 - c_m.1) * s_m.1;
        let lx = [bx, by, 1.0, 0.0, 0.0, 0.0, -x * bx, -x * by, -x];
        let ly = [0.0, 0.0, 0.0, bx, by, 1.0, -y * bx, -y * by, -y];
        for j in 0..9 {
            for k in j..9 {
                ltl[j * 9 + k] += lx[j] * lx[k] + ly[j] * ly[k];
            }
        }
    }
    for j in 0..9 {
        for k in 0..j {
            ltl[j * 9 + k] = ltl[k * 9 + j];
        }
    }
    let h0 = smallest_eigenvector(&ltl, 9);
    let h0: Mat3 = std::array::from_fn(|i| std::array::from_fn(|j| h0[i * 3 + j]));
    let inv_hnorm = [[1.0 / sm.0, 0.0, cm.0], [0.0, 1.0 / sm.1, cm.1], [0.0, 0.0, 1.0]];
    let hnorm2 = [[s_m.0, 0.0, -c_m.0 * s_m.0], [0.0, s_m.1, -c_m.1 * s_m.1], [0.0, 0.0, 1.0]];
    let h = crate::linalg::mul3(&crate::linalg::mul3(&inv_hnorm, &h0), &hnorm2);
    normalize(&h)
}

fn normalize(h: &Mat3) -> Option<Mat3> {
    let s = h[2][2];
    if s.abs() < f64::EPSILON {
        return None;
    }
    Some(h.map(|r| r.map(|v| v / s)))
}

/// Squared reprojection errors, computed in `f32` as OpenCV's `computeError` does.
pub fn sq_errors(h: &Mat3, src: &[Pt], dst: &[Pt]) -> Vec<f32> {
    let hf: [f32; 9] = std::array::from_fn(|i| h[i / 3][i % 3] as f32);
    src.iter()
        .zip(dst)
        .map(|(m, d)| {
            let ww = 1.0 / (hf[6] * m.0 + hf[7] * m.1 + hf[8]);
            let dx = (hf[0] * m.0 + hf[1] * m.1 + hf[2]) * ww - d.0;
            let dy = (hf[3] * m.0 + hf[4] * m.1 + hf[5]) * ww - d.1;
            dx * dx + dy * dy
        })
        .collect()
}

fn collinear(p: &[Pt]) -> bool {
    // haveCollinearPoints: any 3 of the points on a line
    let n = p.len();
    for j in 0..n {
        for k in 0..j {
            for i in 0..k {
                let (dx1, dy1) = (p[j].0 as f64 - p[i].0 as f64, p[j].1 as f64 - p[i].1 as f64);
                let (dx2, dy2) = (p[k].0 as f64 - p[i].0 as f64, p[k].1 as f64 - p[i].1 as f64);
                if (dx2 * dy1 - dy2 * dx1).abs()
                    <= f32::EPSILON as f64 * (dx1.abs() + dy1.abs() + dx2.abs() + dy2.abs())
                {
                    return true;
                }
            }
        }
    }
    false
}

fn check_subset(src: &[Pt; 4], dst: &[Pt; 4]) -> bool {
    if collinear(src) || collinear(dst) {
        return false;
    }
    let det = |a: Pt, b: Pt, c: Pt| {
        let (a, b, c) = ((a.0 as f64, a.1 as f64), (b.0 as f64, b.1 as f64), (c.0 as f64, c.1 as f64));
        a.0 * (b.1 - c.1) - a.1 * (b.0 - c.0) + (b.0 * c.1 - b.1 * c.0)
    };
    let tt = [[0, 1, 2], [1, 2, 3], [0, 2, 3], [0, 1, 3]];
    let negative = tt
        .iter()
        .filter(|t| det(src[t[0]], src[t[1]], src[t[2]]) * det(dst[t[0]], dst[t[1]], dst[t[2]]) < 0.0)
        .count();
    negative == 0 || negative == 4
}

/// SplitMix64: a small, deterministic generator for sampling.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn update_iters(p: f64, ep: f64, model_points: i32, max_iters: usize) -> usize {
    let ep = ep.clamp(0.0, 1.0);
    let num = (1.0 - p).max(f64::MIN_POSITIVE).ln();
    let denom = 1.0 - (1.0 - ep).powi(model_points);
    if denom < f64::MIN_POSITIVE {
        return 0;
    }
    let denom = denom.ln();
    if denom >= 0.0 || -num >= max_iters as f64 * (-denom) {
        max_iters
    } else {
        (num / denom).round() as usize
    }
}

/// Levenberg–Marquardt on the reprojection error, h22 fixed to 1.
fn refine(h: &Mat3, src: &[Pt], dst: &[Pt], max_iter: usize) -> Mat3 {
    let mut p: [f64; 8] = [h[0][0], h[0][1], h[0][2], h[1][0], h[1][1], h[1][2], h[2][0], h[2][1]];
    let cost_jac = |p: &[f64; 8], want_j: bool| -> (f64, [f64; 64], [f64; 8]) {
        let (mut cost, mut jtj, mut jte) = (0.0, [0f64; 64], [0f64; 8]);
        for (m, d) in src.iter().zip(dst) {
            let (mx, my) = (m.0 as f64, m.1 as f64);
            let ww = p[6] * mx + p[7] * my + 1.0;
            let ww = if ww.abs() > f64::EPSILON { 1.0 / ww } else { 0.0 };
            let xi = (p[0] * mx + p[1] * my + p[2]) * ww;
            let yi = (p[3] * mx + p[4] * my + p[5]) * ww;
            let (ex, ey) = (xi - d.0 as f64, yi - d.1 as f64);
            cost += ex * ex + ey * ey;
            if want_j {
                let jx = [mx * ww, my * ww, ww, 0.0, 0.0, 0.0, -mx * ww * xi, -my * ww * xi];
                let jy = [0.0, 0.0, 0.0, mx * ww, my * ww, ww, -mx * ww * yi, -my * ww * yi];
                for a in 0..8 {
                    jte[a] += jx[a] * ex + jy[a] * ey;
                    for b in 0..8 {
                        jtj[a * 8 + b] += jx[a] * jx[b] + jy[a] * jy[b];
                    }
                }
            }
        }
        (cost, jtj, jte)
    };
    let mut lambda = 1e-3;
    let (mut cost, mut jtj, mut jte) = cost_jac(&p, true);
    for _ in 0..max_iter {
        let mut a = jtj;
        for i in 0..8 {
            a[i * 8 + i] *= 1.0 + lambda;
        }
        let Some(inv) = crate::linalg::invert(&a, 8) else { break };
        let step: Vec<f64> = (0..8).map(|r| -(0..8).map(|c| inv[r * 8 + c] * jte[c]).sum::<f64>()).collect();
        let mut trial = p;
        for i in 0..8 {
            trial[i] += step[i];
        }
        let (c2, j2, e2) = cost_jac(&trial, true);
        if c2 < cost {
            let rel = (cost - c2) / cost.max(1e-300);
            (p, cost, jtj, jte) = (trial, c2, j2, e2);
            lambda = (lambda / 10.0).max(1e-12);
            if rel < 1e-12 {
                break;
            }
        } else {
            lambda *= 10.0;
            if lambda > 1e12 {
                break;
            }
        }
    }
    [[p[0], p[1], p[2]], [p[3], p[4], p[5]], [p[6], p[7], 1.0]]
}

/// `cv2.findHomography(src, dst, cv2.RANSAC, thresh)`. Points are taken as `f32`, as OpenCV
/// converts them. None if no model was found.
pub fn find_homography_ransac(src: &[Pt], dst: &[Pt], thresh: f64) -> Option<Mat3> {
    let n = src.len();
    if n < 4 {
        return None;
    }
    if n == 4 {
        return dlt(src, dst);
    }
    let thr = (thresh * thresh) as f32;
    let max_iters = 2000;
    let mut niters = max_iters;
    let mut rng = Rng(0x00C0_FFEE_D00D_F00D ^ n as u64);
    let mut best: Option<(usize, Vec<bool>)> = None;
    let mut it = 0;
    while it < niters {
        it += 1;
        // a valid 4-point subset (distinct indices, passes checkSubset), up to 1000 attempts
        let mut subset = None;
        for _ in 0..1000 {
            let mut idx = [0usize; 4];
            let mut k = 0;
            while k < 4 {
                let i = rng.below(n);
                if !idx[..k].contains(&i) {
                    idx[k] = i;
                    k += 1;
                }
            }
            let s: [Pt; 4] = idx.map(|i| src[i]);
            let d: [Pt; 4] = idx.map(|i| dst[i]);
            if check_subset(&s, &d) {
                subset = Some((s, d));
                break;
            }
        }
        let Some((s, d)) = subset else { break };
        let Some(h) = dlt(&s, &d) else { continue };
        let err = sq_errors(&h, src, dst);
        let mask: Vec<bool> = err.iter().map(|&e| e <= thr).collect();
        let good = mask.iter().filter(|&&b| b).count();
        if good > best.as_ref().map_or(3, |b| b.0.max(3)) {
            niters = update_iters(0.995, (n - good) as f64 / n as f64, 4, niters);
            best = Some((good, mask));
        }
    }
    let (_, mask) = best?;
    let (si, di): (Vec<Pt>, Vec<Pt>) =
        src.iter().zip(dst).zip(&mask).filter(|(_, m)| **m).map(|((s, d), _)| (*s, *d)).unzip();
    let h = dlt(&si, &di)?;
    normalize(&refine(&h, &si, &di, 10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg::apply;

    fn grid_points(h: &Mat3) -> (Vec<Pt>, Vec<Pt>) {
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for k in 0..200 {
            let x = ((k * 137) % 1000) as f64 + 0.37 * (k % 7) as f64;
            let y = ((k * 211) % 700) as f64 + 0.21 * (k % 5) as f64;
            let (u, v) = apply(h, x, y);
            src.push((x as f32, y as f32));
            dst.push((u as f32, v as f32));
        }
        (src, dst)
    }

    #[test]
    fn dlt_recovers_exact_homography() {
        let h = [[1.01, 0.02, 12.0], [-0.015, 0.99, -7.5], [2e-6, -1e-6, 1.0]];
        let (s, d) = grid_points(&h);
        let e = dlt(&s, &d).unwrap();
        for (i, j) in [(0, 0), (0, 2), (1, 2), (2, 0)] {
            assert!((e[i][j] - h[i][j]).abs() < 1e-5 * h[i][j].abs().max(1e-3), "{e:?}");
        }
    }

    #[test]
    fn ransac_ignores_outliers() {
        let h = [[0.999, 0.01, 30.0], [-0.01, 1.001, 20.0], [1e-6, 0.0, 1.0]];
        let (s, mut d) = grid_points(&h);
        for k in (0..d.len()).step_by(4) {
            d[k].0 += 50.0 + k as f32; // 25% gross outliers
        }
        let e = find_homography_ransac(&s, &d, 2.0).unwrap();
        for &(x, y) in &[(0.0, 0.0), (1000.0, 700.0), (500.0, 350.0)] {
            let (a, b) = (apply(&e, x, y), apply(&h, x, y));
            assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01, "{a:?} vs {b:?}");
        }
    }
}
