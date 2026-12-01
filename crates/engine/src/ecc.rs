//! Enhanced Correlation Coefficient image alignment: a port of OpenCV 5.1's
//! `cv::findTransformECC` (`modules/video/src/ecc.cpp`) for the affine and homography motion
//! models, with an input mask and `gaussFiltSize = 5`, as the Python prototype calls it.
//!
//! Semantics kept from OpenCV, because they change the result:
//! - The mask belongs to the *input* image. It is blurred (5x5), scaled by 0.5 / 0.95 and
//!   rounded, which erodes it slightly; the input's gradients are zeroed outside it once, and
//!   the mask is re-warped into template coordinates on every iteration.
//! - The warped input is made zero-mean only inside the mask; outside it keeps its raw values,
//!   which still enter the Jacobian projections where a warped gradient reaches past the mask.
//! - The returned map includes the update computed in the last iteration; the returned score is
//!   the correlation measured before that update.
//! - The map is stored in `f32` and updated in `f32`.
//!
//! Instead of materialising the Jacobian (8 image-sized blocks), each iteration gathers every
//! sum it needs in one parallel pass, using that the projection of `x - mean * mask` onto the
//! Jacobian is `J'x - mean * J'mask`.

use rayon::prelude::*;

use crate::blur::{gaussian5, gradients};
use crate::linalg::{Mat3, invert};
use crate::plane::{Mask, Plane};
use crate::warp::{bilinear, map_point, nearest_index};

const MAXP: usize = 8;

#[derive(Clone)]
struct Acc {
    n: f64,
    si: f64,
    sii: f64,
    st: f64,
    stt: f64,
    sit: f64,
    /// upper triangle of J'J, row-major
    hess: [f64; MAXP * MAXP],
    ji: [f64; MAXP],
    jm: [f64; MAXP],
    jt: [f64; MAXP],
}

impl Acc {
    fn add(mut self, o: Self) -> Self {
        self.n += o.n;
        self.si += o.si;
        self.sii += o.sii;
        self.st += o.st;
        self.stt += o.stt;
        self.sit += o.sit;
        for (a, b) in self.hess.iter_mut().zip(o.hess) {
            *a += b;
        }
        for k in 0..MAXP {
            self.ji[k] += o.ji[k];
            self.jm[k] += o.jm[k];
            self.jt[k] += o.jt[k];
        }
        self
    }

    fn zero() -> Self {
        Self {
            n: 0.0,
            si: 0.0,
            sii: 0.0,
            st: 0.0,
            stt: 0.0,
            sit: 0.0,
            hess: [0.0; MAXP * MAXP],
            ji: [0.0; MAXP],
            jm: [0.0; MAXP],
            jt: [0.0; MAXP],
        }
    }
}

/// Termination: at most `max_iter` iterations, or when the score changes by less than `eps`.
#[derive(Clone, Copy, Debug)]
pub struct Criteria {
    pub max_iter: usize,
    pub eps: f64,
}

#[derive(Clone, Debug)]
pub struct Ecc {
    /// Template (reference) coordinates → input image coordinates.
    pub map: Mat3,
    /// Correlation coefficient of the last iteration.
    pub rho: f64,
    pub iterations: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EccError {
    /// The mask left no pixels, or the correlation became NaN.
    NaN,
    /// `lambda_d <= 0`: "The algorithm stopped before its convergence. The correlation is
    /// going to be minimized. Images may be uncorrelated or non-overlapped".
    Diverged,
}

impl std::error::Error for EccError {}

impl std::fmt::Display for EccError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EccError::NaN => write!(f, "ECC: NaN encountered"),
            EccError::Diverged => write!(f, "ECC: stopped before convergence (images uncorrelated?)"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Affine,
    Homography,
}

impl Motion {
    fn params(self) -> usize {
        match self {
            Motion::Affine => 6,
            Motion::Homography => 8,
        }
    }
}

/// `cv::findTransformECC(template, input, map, motion, criteria, input_mask, 5)`.
#[allow(clippy::needless_range_loop)] // parallel arrays indexed by parameter number
pub fn find_transform_ecc(
    template: &Plane<f32>,
    input: &Plane<f32>,
    init: &Mat3,
    motion: Motion,
    criteria: Criteria,
    input_mask: Option<&Mask>,
) -> Result<Ecc, EccError> {
    let np = motion.params();
    let perspective = motion == Motion::Homography;
    let hs = template.height;

    let tmpl = gaussian5(template);
    let image = gaussian5(input);
    let (mut gx, mut gy) = gradients(&image);
    let pre_mask = match input_mask {
        None => Mask::filled(input.width, input.height, true),
        Some(m) => {
            let blurred = gaussian5(&m.to_f32());
            let k = (0.5f64 / 0.95) as f32;
            let pm = blurred.map(|v| (v * k).round_ties_even() >= 1.0);
            for ((a, b), &keep) in gx.data.iter_mut().zip(gy.data.iter_mut()).zip(&pm.data) {
                if !keep {
                    *a = 0.0;
                    *b = 0.0;
                }
            }
            pm
        }
    };

    // the map, stored and updated in f32 as OpenCV does
    let mut map: [f32; 9] = std::array::from_fn(|i| init[i / 3][i % 3] as f32);
    if motion == Motion::Affine {
        map[6] = 0.0;
        map[7] = 0.0;
        map[8] = 1.0;
    }
    let as_mat3 =
        |m: &[f32; 9]| -> Mat3 { std::array::from_fn(|i| std::array::from_fn(|j| m[i * 3 + j] as f64)) };

    let mut rho = -1.0f64;
    let mut last_rho = -criteria.eps;
    let mut it = 0;
    while it < criteria.max_iter && (rho - last_rho).abs() >= criteria.eps {
        it += 1;
        let m3 = as_mat3(&map);
        // Jacobian coefficients of the homography (OpenCV's h0_..h7_)
        let h = [map[0], map[3], map[6], map[1], map[4], map[7], map[2], map[5]].map(|v| v as f64);

        let acc = (0..hs)
            .into_par_iter()
            .fold(Acc::zero, |mut a, y| {
                let yf = y as f64;
                let trow = tmpl.row(y);
                let mut j = [0f64; MAXP];
                for (x, &t) in trow.iter().enumerate() {
                    let xf = x as f64;
                    let (sx, sy) = map_point(&m3, xf, yf);
                    let inside = nearest_index(&m3, pre_mask.width, pre_mask.height, xf, yf, perspective)
                        .is_some_and(|i| pre_mask.data[i]);
                    let gxv = bilinear(&gx, sx, sy) as f64;
                    let gyv = bilinear(&gy, sx, sy) as f64;
                    if !inside && gxv == 0.0 && gyv == 0.0 {
                        continue; // contributes nothing
                    }
                    let iw = bilinear(&image, sx, sy) as f64;
                    let t = t as f64;
                    match motion {
                        Motion::Affine => {
                            j[..6].copy_from_slice(&[gxv * xf, gyv * xf, gxv * yf, gyv * yf, gxv, gyv]);
                        }
                        Motion::Homography => {
                            let den = xf * h[2] + yf * h[5] + 1.0;
                            let hat_x = -(xf * h[0] + yf * h[3] + h[6]) / den;
                            let hat_y = -(xf * h[1] + yf * h[4] + h[7]) / den;
                            let (g1, g2) = (gxv / den, gyv / den);
                            let tmp = hat_x * g1 + hat_y * g2;
                            j = [g1 * xf, g2 * xf, tmp * xf, g1 * yf, g2 * yf, tmp * yf, g1, g2];
                        }
                    }
                    for p in 0..np {
                        let jp = j[p];
                        if jp != 0.0 {
                            for q in p..np {
                                a.hess[p * MAXP + q] += jp * j[q];
                            }
                            a.ji[p] += jp * iw;
                        }
                    }
                    if inside {
                        a.n += 1.0;
                        a.si += iw;
                        a.sii += iw * iw;
                        a.st += t;
                        a.stt += t * t;
                        a.sit += iw * t;
                        for p in 0..np {
                            a.jm[p] += j[p];
                            a.jt[p] += j[p] * t;
                        }
                    }
                }
                a
            })
            .reduce(Acc::zero, Acc::add);

        let n = acc.n;
        let (mi, mt) = (acc.si / n, acc.st / n);
        let var_i = (acc.sii / n - mi * mi).max(0.0);
        let var_t = (acc.stt / n - mt * mt).max(0.0);
        let img_norm = (n * var_i).sqrt();
        let tmp_norm = (n * var_t).sqrt();
        // sum over the mask of (iw - mi)(t - mt)
        let correlation = acc.sit - mi * acc.st - mt * acc.si + n * mi * mt;

        // The small linear algebra runs in f64. OpenCV stores the Hessian and projections as
        // f32 and inverts by float LU; emulating that does not reproduce its iterations any
        // better on ill-conditioned problems (its SIMD float sums differ too), so the more
        // accurate form is kept. A singular Hessian gives OpenCV a zero inverse, and so a zero
        // update, rather than an error; the same here.
        let mut hess = vec![0f64; np * np];
        for p in 0..np {
            for q in p..np {
                hess[p * np + q] = acc.hess[p * MAXP + q];
                hess[q * np + p] = acc.hess[p * MAXP + q];
            }
        }
        let hinv = invert(&hess, np).unwrap_or_else(|| vec![0f64; np * np]);

        last_rho = rho;
        rho = correlation / (img_norm * tmp_norm);
        if rho.is_nan() {
            return Err(EccError::NaN);
        }
        let ip: Vec<f64> = (0..np).map(|p| acc.ji[p] - mi * acc.jm[p]).collect();
        let tp: Vec<f64> = (0..np).map(|p| acc.jt[p] - mt * acc.jm[p]).collect();
        let matvec = |m: &[f64], v: &[f64]| -> Vec<f64> {
            (0..np).map(|r| (0..np).map(|c| m[r * np + c] * v[c]).sum()).collect()
        };
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
        let iph = matvec(&hinv, &ip);
        let lambda_n = img_norm * img_norm - dot(&ip, &iph);
        let lambda_d = correlation - dot(&tp, &iph);
        if lambda_d <= 0.0 {
            return Err(EccError::Diverged);
        }
        let lambda = lambda_n / lambda_d;
        // projection of (lambda * templateZM - imageWarped)
        let ep: Vec<f64> = (0..np).map(|p| lambda * tp[p] - ip[p]).collect();
        let dp: Vec<f32> = matvec(&hinv, &ep).into_iter().map(|v| v as f32).collect();

        match motion {
            Motion::Affine => {
                map[0] += dp[0];
                map[3] += dp[1];
                map[1] += dp[2];
                map[4] += dp[3];
                map[2] += dp[4];
                map[5] += dp[5];
            }
            Motion::Homography => {
                map[0] += dp[0];
                map[3] += dp[1];
                map[6] += dp[2];
                map[1] += dp[3];
                map[4] += dp[4];
                map[7] += dp[5];
                map[2] += dp[6];
                map[5] += dp[7];
            }
        }
    }
    Ok(Ecc { map: as_mat3(&map), rho, iterations: it })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg::inv3;
    use crate::warp::warp_linear;

    #[test]
    fn affine_matches_opencv() {
        check(
            [[1.01, -0.02, 1.7], [0.015, 0.99, -1.2], [0.0, 0.0, 1.0]],
            Motion::Affine,
            None,
            [[1.0097119, -0.0205795, 1.7720492], [0.0158941, 0.9875907, -1.140958], [0.0, 0.0, 1.0]],
            0.99924538,
        );
    }

    /// input = template warped so that input(M x) = template(x), then aligned from the
    /// identity. ECC itself lands slightly off `truth` here (zero-filled borders, separate
    /// blurs), so the reference is what OpenCV 5.1's `cv2.findTransformECC` returns on the
    /// same inputs.
    fn check(truth: Mat3, motion: Motion, mask: Option<&Mask>, opencv: Mat3, opencv_rho: f64) {
        let t = texture(160, 120);
        let input = warp_linear(&t, &inv3(&truth).unwrap(), 160, 120);
        let identity = crate::linalg::IDENTITY;
        let r = find_transform_ecc(&t, &input, &identity, motion, crit(), mask).unwrap();
        for i in 0..3 {
            for j in 0..3 {
                let tol = if j == 2 { 1e-4 } else { 1e-6 };
                assert!((r.map[i][j] - opencv[i][j]).abs() < tol, "map {:?} vs OpenCV {:?}", r.map, opencv);
            }
        }
        assert!((r.rho - opencv_rho).abs() < 1e-6, "rho {} vs {opencv_rho}", r.rho);
    }

    fn crit() -> Criteria {
        Criteria { max_iter: 100, eps: 1e-7 }
    }

    #[test]
    fn empty_mask_is_an_error() {
        let t = texture(40, 30);
        let none = Mask::filled(40, 30, false);
        let r = find_transform_ecc(&t, &t, &crate::linalg::IDENTITY, Motion::Affine, crit(), Some(&none));
        assert!(r.is_err());
    }

    #[test]
    fn homography_with_mask_matches_opencv() {
        let mut band = Mask::filled(160, 120, false);
        for y in 30..90 {
            for x in 10..150 {
                band.set(x, y, true);
            }
        }
        check(
            [[1.0, 0.01, 1.3], [-0.01, 1.0, 0.8], [2e-5, -1e-5, 1.0]],
            Motion::Homography,
            Some(&band),
            [
                [9.9818230e-01, 1.2075123e-02, 1.2694858e+00],
                [-1.1833308e-02, 9.9876773e-01, 1.0182784e+00],
                [-4.0509763e-06, 1.5662759e-05, 1.0],
            ],
            0.99997729,
        );
    }

    /// Smooth random texture (sum of sinusoids), so ECC has gradients everywhere.
    fn texture(w: usize, h: usize) -> Plane<f32> {
        let data = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                (x * 0.21).sin()
                    + (y * 0.17).cos()
                    + (x * 0.05 + y * 0.09).sin() * 2.0
                    + ((x - y) * 0.13).cos()
            })
            .collect();
        Plane::from_vec(w, h, data)
    }
}
