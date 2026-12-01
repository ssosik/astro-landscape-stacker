//! Stage 5: ground registration on the horizon silhouette. Port of `ground_prep`,
//! `horizon_band`, `ecc_align`, `robust_ecc` and `ground_homographies`.
//!
//! On a star tracker the ground drifts between frames. Each frame's ground is aligned to the
//! reference frame by ECC on a band around the skyline (where silhouettes carry the signal),
//! coarse to fine: affine at 1/16 and 1/8 scale, homography at 1/4 and 1/2. Several starting
//! guesses are tried; among fits scoring within 0.01 of the best, the one closest to where a
//! steadily drifting tracker should put the frame wins.

use std::collections::BTreeMap;

use rayon::prelude::*;

use crate::blur::gaussian;
use crate::ecc::{Criteria, Motion, find_transform_ecc};
use crate::filters::median5;
use crate::image::Image;
use crate::linalg::{IDENTITY, Mat3, apply, inv3, mul3, scale_h};
use crate::mask::grey;
use crate::morph::{Kernel, dilate, erode};
use crate::plane::{Mask, Plane};
use crate::resize;

const SCALE_SETS: [&[usize]; 2] = [&[8, 4, 2], &[16, 8, 4, 2]];

/// All scales any ECC run uses.
pub const SCALES: [usize; 4] = [16, 8, 4, 2];

/// The reference frame's horizon band at every scale.
pub struct Bands(BTreeMap<usize, Mask>);

impl Bands {
    pub fn new(sky_ref: &Mask) -> Self {
        Self(SCALES.par_iter().map(|&s| (s, horizon_band(sky_ref, s))).collect())
    }
}

/// One frame's ground alignment to the reference.
#[derive(Clone, Debug)]
pub struct GroundFit {
    /// Reference coordinates → this frame's coordinates.
    pub h: Mat3,
    /// ECC score; NaN for the reference and for frames where every fit failed.
    pub cc: f64,
    /// Displacement of the point (w/2, 3h/4), px.
    pub shift: f64,
}

/// A frame's `ground_prep` at every scale in [`SCALES`].
pub struct Pyramid(BTreeMap<usize, Plane<f32>>);

impl Pyramid {
    fn at(&self, s: usize) -> &Plane<f32> {
        &self.0[&s]
    }

    pub fn new(img: &Image) -> Self {
        let g = grey(img);
        Self(SCALES.par_iter().map(|&s| (s, ground_prep(&g, s))).collect())
    }
}

/// Stage 11: align a single ground frame (an untracked exposure with a sharp horizon) to the
/// reference. The starting guesses come from the end of the sequence nearest the frame (a
/// tracker drifts steadily, so a frame shot before or after the batch is offset like the end
/// frames): no shift, that end frame's fit, and one more step of its drift. `near` is the
/// index of that end frame (or the reference when the frame was shot mid-sequence).
pub fn align_ground_frame(
    pyramids: &[Pyramid],
    reference: usize,
    frame: &Pyramid,
    sky_ref: &Mask,
    fits: &[GroundFit],
    near: usize,
) -> (Mat3, f64) {
    let n = pyramids.len();
    let bands = Bands::new(sky_ref);
    let gnear = fits[near].h;
    let mut inits = vec![gnear, IDENTITY];
    let mut predict = gnear;
    let step: isize = if near == n - 1 { 1 } else { -1 };
    let prev = near as isize - step;
    if near != reference && (0..n as isize).contains(&prev) {
        // extrapolate the drift one more frame
        let gp = fits[prev as usize].h;
        predict = mul3(&mul3(&gnear, &inv3(&gp).unwrap_or(IDENTITY)), &gnear);
        inits.insert(1, predict);
    }
    robust_ecc(
        &pyramids[reference],
        frame,
        &bands,
        (sky_ref.width, sky_ref.height),
        &inits,
        Some(&predict),
        0.01,
    )
}

/// ECC homography ref → img on the horizon band, in full-resolution coordinates.
pub fn ecc_align(
    reference: &Pyramid,
    img: &Pyramid,
    bands: &Bands,
    h0: &Mat3,
    scales: &[usize],
) -> Result<(Mat3, f64), crate::ecc::EccError> {
    let mut h = scale_h(h0, 1.0, scales[0] as f64);
    let mut cc = 0.0;
    for (k, &s) in scales.iter().enumerate() {
        if k > 0 {
            h = scale_h(&h, scales[k - 1] as f64, s as f64);
        }
        let crit = Criteria { max_iter: if s > 2 { 100 } else { 40 }, eps: 1e-6 };
        let band = &bands.0[&s];
        if s >= 8 {
            // coarse levels: affine only (shift, rotation, scale), which can't run off into the
            // wild perspective solutions a homography finds on weak silhouettes
            let a: Mat3 = [
                [h[0][0] / h[2][2], h[0][1] / h[2][2], h[0][2] / h[2][2]],
                [h[1][0] / h[2][2], h[1][1] / h[2][2], h[1][2] / h[2][2]],
                [0.0, 0.0, 1.0],
            ];
            let r = find_transform_ecc(reference.at(s), img.at(s), &a, Motion::Affine, crit, Some(band))?;
            h = r.map;
            cc = r.rho;
        } else {
            let r = find_transform_ecc(reference.at(s), img.at(s), &h, Motion::Homography, crit, Some(band))?;
            h = r.map;
            cc = r.rho;
        }
    }
    Ok((scale_h(&h, *scales.last().unwrap() as f64, 1.0), cc))
}

/// Align every frame's ground to frame `reference`, walking outwards from it in both
/// directions so each frame starts from its neighbour's fit (and a linear-drift prediction).
/// `log` receives one line per frame, as the Python prints.
pub fn ground_homographies(
    pyramids: &[Pyramid],
    reference: usize,
    sky_ref: &Mask,
    log: &mut dyn FnMut(String),
) -> Vec<GroundFit> {
    let (w, h) = (sky_ref.width, sky_ref.height);
    let bands = Bands::new(sky_ref);
    let n = pyramids.len();
    let mut gs: BTreeMap<usize, Mat3> = BTreeMap::from([(reference, IDENTITY)]);
    let mut fits: BTreeMap<usize, GroundFit> =
        BTreeMap::from([(reference, GroundFit { h: IDENTITY, cc: f64::NAN, shift: 0.0 })]);
    let (cx, cy) = (w as f64 / 2.0, h as f64 * 0.75);
    for direction in [1isize, -1] {
        let mut i = reference as isize;
        while (0..n as isize).contains(&(i + direction)) {
            let j = (i + direction) as usize;
            let gi = gs[&(i as usize)];
            let mut inits = vec![gi];
            let k = i - direction;
            let mut predict = gi;
            // a tracker drifts steadily: predict j from the last step (k is in `gs` only once
            // it has been aligned, as in Python's `k in Gs`)
            if k >= 0
                && k != i
                && let Some(gk) = gs.get(&(k as usize))
            {
                predict = mul3(&mul3(&gi, &inv3(gk).unwrap_or(IDENTITY)), &gi);
                inits.push(predict);
            }
            let (mut gj, cc) =
                robust_ecc(&pyramids[reference], &pyramids[j], &bands, (w, h), &inits, Some(&predict), 0.01);
            if cc.is_nan() {
                gj = gi;
            }
            let (px, py) = apply(&gj, cx, cy);
            let shift = (px - cx).hypot(py - cy);
            log(format!("  ground {j:2}: shift {shift:5.1}px  (ecc {cc:.3})"));
            gs.insert(j, gj);
            fits.insert(j, GroundFit { h: gj, cc, shift });
            i = j as isize;
        }
    }
    fits.into_values().collect()
}

/// Log brightness at 1/s scale, stars removed (5x5 median), lightly smoothed.
pub fn ground_prep(grey_full: &Plane<f32>, s: usize) -> Plane<f32> {
    let (w, h) = (grey_full.width, grey_full.height);
    let g = resize::area(grey_full, w / s, h / s).map(|v| v.max(1e-5).ln());
    let g = Plane::from_vec(g.width, g.height, median5(&g.data, g.width, g.height));
    gaussian(&g, 1.0)
}

/// Pixels near the sky/ground boundary at 1/s scale. Sized by the short side; shallow on the
/// ground side (a lake's reflection below a thin treeline stays still on a tracker while the
/// ground moves, and would pull the fit away from the silhouette); image borders excluded.
pub fn horizon_band(sky: &Mask, s: usize) -> Mask {
    let (h, w) = (sky.height, sky.width);
    let m = resize::nearest(sky, w / s, h / s);
    let short = h.min(w) as f64;
    let r = 3usize.max((0.06 * short / s as f64) as usize);
    let rg = 3usize.max((0.02 * short / s as f64) as usize);
    let k = Kernel::ellipse(2 * r + 1, 2 * r + 1);
    let kg = Kernel::ellipse(2 * rg + 1, 2 * rg + 1);
    let mut band = dilate(&m, &kg).and_not(&erode(&m, &k));
    let edge = 2usize.max((0.01 * w as f64 / s as f64) as usize);
    let (bw, bh) = (band.width, band.height);
    for y in 0..bh {
        for x in 0..bw {
            if y < edge || y >= bh.saturating_sub(edge) || x < edge || x >= bw.saturating_sub(edge) {
                band.set(x, y, false);
            }
        }
    }
    band
}

/// ECC from several starting guesses, each from 1/8 and from 1/16 scale. Among the fits that
/// score within `tol` of the best, the one closest to `predict` wins (the ECC score alone can
/// mislead on a weak silhouette). Returns (H, cc); cc is NaN if every fit failed.
pub fn robust_ecc(
    reference: &Pyramid,
    img: &Pyramid,
    bands: &Bands,
    size: (usize, usize),
    inits: &[Mat3],
    predict: Option<&Mat3>,
    tol: f64,
) -> (Mat3, f64) {
    let (w, h) = (size.0 as f64, size.1 as f64);
    let probe = [(w / 2.0, h * 0.75), (w * 0.2, h * 0.75), (w * 0.8, h * 0.75)];
    let jobs: Vec<(&Mat3, &[usize])> =
        inits.iter().flat_map(|h0| SCALE_SETS.iter().map(move |s| (h0, *s))).collect();
    let results: Vec<_> =
        jobs.par_iter().map(|(h0, scales)| ecc_align(reference, img, bands, h0, scales)).collect();
    if std::env::var_os("ASTRO_DEBUG_ECC").is_some() {
        for ((h0, scales), r) in jobs.iter().zip(&results) {
            let (x0, y0) = apply(h0, w / 2.0, h * 0.75);
            match r {
                Ok((hh, cc)) => {
                    let (x, y) = apply(hh, w / 2.0, h * 0.75);
                    eprintln!(
                        "    fit init ({:.2},{:.2}) scales {scales:?}: cc {cc:.6} probe ({:.3},{:.3})",
                        x0 - w / 2.0,
                        y0 - h * 0.75,
                        x - w / 2.0,
                        y - h * 0.75
                    );
                }
                Err(e) => eprintln!(
                    "    fit init ({:.2},{:.2}) scales {scales:?}: {e}",
                    x0 - w / 2.0,
                    y0 - h * 0.75
                ),
            }
        }
    }
    let fits: Vec<(Mat3, f64)> = results.into_iter().filter_map(Result::ok).collect();
    if fits.is_empty() {
        return (inits[0], f64::NAN);
    }
    let top = fits.iter().map(|f| f.1).fold(f64::NEG_INFINITY, f64::max);
    let ok: Vec<&(Mat3, f64)> = fits.iter().filter(|f| f.1 >= top - tol).collect();
    // first maximum / minimum, as Python's max() and min() pick
    let first_best = |key: &dyn Fn(&(Mat3, f64)) -> f64, want_max: bool| -> (Mat3, f64) {
        let mut best = ok[0];
        for f in &ok[1..] {
            let better = if want_max { key(f) > key(best) } else { key(f) < key(best) };
            if better {
                best = f;
            }
        }
        *best
    };
    match predict {
        Some(p) if ok.len() > 1 => {
            let target: Vec<(f64, f64)> = probe.iter().map(|&(x, y)| apply(p, x, y)).collect();
            let dist = |f: &(Mat3, f64)| -> f64 {
                probe
                    .iter()
                    .zip(&target)
                    .map(|(&(x, y), &(tx, ty))| {
                        let (px, py) = apply(&f.0, x, y);
                        (px - tx).abs().max((py - ty).abs())
                    })
                    .fold(0.0, f64::max)
            };
            first_best(&dist, false)
        }
        _ => first_best(&|f| f.1, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_hugs_the_skyline_and_avoids_borders() {
        let (w, h) = (800, 600);
        let sky = Mask::from_vec(w, h, (0..w * h).map(|i| i / w < 300).collect());
        let b = horizon_band(&sky, 4);
        assert_eq!((b.width, b.height), (200, 150));
        // r = int(0.06 * 600 / 4) = 9 above the skyline (inside the sky), rg = max(3, 3) below
        let col: Vec<bool> = (0..150).map(|y| b.get(100, y)).collect();
        let first = col.iter().position(|&v| v).unwrap();
        let last = col.iter().rposition(|&v| v).unwrap();
        assert_eq!((first, last), (75 - 9, 75 + 2));
        // edge = max(2, int(0.01 * 800 / 4)) = 2 columns cleared at each side
        assert!(!b.get(1, 70) && b.get(2, 70) && !b.get(198, 70));
    }
}
