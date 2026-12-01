//! Stage 6: star detection, matching and the sky warp of each frame onto the reference.
//! Port of `detect_stars`, `match`, `translation_guess`, `fit_homography`, `Warp` and the sky
//! block of `main` in `reference/python/milky_way_stack.py`.
//!
//! The sky of each frame maps to the reference by a homography plus a smooth cubic residual
//! field (lens distortion and refraction make the true mapping slightly non-projective).
//! Neighbouring frames are chained first (an initial shift from phase correlation of rendered
//! star maps, then progressively tighter matching), then each frame is refit directly against
//! the reference.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::blur::gaussian;
use crate::filters::{median_inplace, median5};
use crate::homography::{Pt, find_homography_ransac};
use crate::image::Image;
use crate::linalg::{IDENTITY, Mat3, apply, mul3};
use crate::mask::grey;
use crate::morph::{Kernel, erode, max_filter};
use crate::phasecorr::phase_correlate;
use crate::plane::{Mask, Plane};
use crate::resize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Star {
    pub x: f32,
    pub y: f32,
    pub flux: f32,
}

/// Where stars are looked for in a frame: its sky, eroded 30 px from the skyline (61x61), and
/// not within 40 px of the frame edge.
pub fn star_region(sky: &Mask) -> Mask {
    let mut r = erode(sky, &Kernel::rect(61, 61));
    let (w, h) = (r.width, r.height);
    for y in 0..h {
        for x in 0..w {
            if y < 40 || y + 40 >= h || x < 40 || x + 40 >= w {
                r.set(x, y, false);
            }
        }
    }
    r
}

/// The brightest point sources (up to `n_max`) inside `region`: background removed (median
/// at 1/16 scale), smoothed (sigma 1.2), local maxima above 5 robust sigmas, centroided on a
/// 7x7 window. Sorted by decreasing peak height.
pub fn detect_stars(img: &Image, region: &Mask, n_max: usize) -> Vec<Star> {
    let g = grey(img);
    let (w, h) = (g.width, g.height);
    let small = resize::area(&g, w / 16, h / 16);
    let small = Plane::from_vec(small.width, small.height, median5(&small.data, small.width, small.height));
    let bg = resize::linear(&small, w, h);
    let d = gaussian(&g.zip_map(&bg, |a, b| a - b), 1.2);

    let mut sample: Vec<f32> =
        d.data.iter().zip(&region.data).filter(|(_, r)| **r).map(|(v, _)| v.abs()).step_by(7).collect();
    if sample.is_empty() {
        return Vec::new();
    }
    let sig = 1.4826f32 * median_inplace(&mut sample);
    let thr = 5.0 * sig;
    let dil = max_filter(&d, 7, 7);
    let mut peaks: Vec<(usize, f32)> = (0..w * h)
        .into_par_iter()
        .filter(|&i| region.data[i] && d.data[i] > thr && d.data[i] >= dil.data[i])
        .map(|i| (i, d.data[i]))
        .collect();
    // brightest first; ties in index order
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    peaks.truncate(n_max * 2);

    let r = 3usize;
    let mut out = Vec::new();
    for (i, _) in peaks {
        let (x, y) = (i % w, i / w);
        if x < r || y < r || x >= w - r || y >= h - r {
            continue;
        }
        let mut s = 0f32;
        let (mut sx, mut sy) = (0f64, 0f64);
        for dy in -3i32..=3 {
            let row = d.row((y as i32 + dy) as usize);
            for dx in -3i32..=3 {
                let p = row[(x as i32 + dx) as usize].max(0.0);
                s += p;
                sx += p as f64 * dx as f64;
                sy += p as f64 * dy as f64;
            }
        }
        if s <= 0.0 {
            continue;
        }
        out.push(Star {
            x: (x as f64 + sx / s as f64) as f32,
            y: (y as f64 + sy / s as f64) as f32,
            flux: s,
        });
        if out.len() >= n_max {
            break;
        }
    }
    out
}

/// Pairs (src_i, dst_j) whose predicted position `h0(src_i)` lies within `tol` px of a dst
/// star (the nearest one), in src order. Several src stars may pair with one dst star, as with
/// `cKDTree.query(distance_upper_bound=tol)`.
pub fn match_stars(src: &[Star], dst: &[Star], h0: &Mat3, tol: f64) -> (Vec<Pt>, Vec<Pt>) {
    let cell = tol.max(1e-6);
    let key = |x: f64, y: f64| ((x / cell).floor() as i64, (y / cell).floor() as i64);
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (j, s) in dst.iter().enumerate() {
        grid.entry(key(s.x as f64, s.y as f64)).or_default().push(j);
    }
    let mut a = Vec::new();
    let mut b = Vec::new();
    for s in src {
        let (px, py) = apply(h0, s.x as f64, s.y as f64);
        let (kx, ky) = key(px, py);
        let mut best: Option<(f64, usize)> = None;
        for gx in kx - 1..=kx + 1 {
            for gy in ky - 1..=ky + 1 {
                if let Some(list) = grid.get(&(gx, gy)) {
                    for &j in list {
                        let d = (dst[j].x as f64 - px).hypot(dst[j].y as f64 - py);
                        if d < tol && best.is_none_or(|(bd, bj)| d < bd || (d == bd && j < bj)) {
                            best = Some((d, j));
                        }
                    }
                }
            }
        }
        if let Some((_, j)) = best {
            a.push((s.x, s.y));
            b.push((dst[j].x, dst[j].y));
        }
    }
    (a, b)
}

/// Initial shift a → b: phase correlation of star maps rendered at 1/4 scale (each star a
/// `log1p(flux)` spike, blurred with sigma 1.5).
pub fn translation_guess(a: &[Star], b: &[Star], size: (usize, usize)) -> Mat3 {
    let (w, h) = size;
    let s = 4usize;
    let render = |st: &[Star]| {
        let (rw, rh) = (w / s, h / s);
        let mut im = Plane::filled(rw, rh, 0f32);
        for p in st {
            let x = ((p.x / s as f32) as i64).clamp(0, rw as i64 - 1) as usize;
            let y = ((p.y / s as f32) as i64).clamp(0, rh as i64 - 1) as usize;
            im.data[y * rw + x] += p.flux.ln_1p();
        }
        gaussian(&im, 1.5)
    };
    let (dx, dy) = phase_correlate(&render(a), &render(b));
    [[1.0, 0.0, dx * s as f64], [0.0, 1.0, dy * s as f64], [0.0, 0.0, 1.0]]
}

/// Match with tolerance `tols[0]`, fit (RANSAC, threshold max(1.5, tol / 4)), and repeat
/// with each tighter tolerance.
pub fn fit_homography(src: &[Star], dst: &[Star], h0: &Mat3, tols: &[f64]) -> Result<Mat3, String> {
    let mut h = *h0;
    for &tol in tols {
        let (a, b) = match_stars(src, dst, &h, tol);
        if a.len() < 12 {
            return Err(format!("only {} star matches at tol {tol}px", a.len()));
        }
        h = find_homography_ransac(&a, &b, (tol / 4.0).max(1.5))
            .ok_or_else(|| format!("no homography from {} matches at tol {tol}px", a.len()))?;
    }
    Ok(h)
}

/// Reference → frame mapping: homography plus a cubic polynomial residual (Python `Warp`).
#[derive(Clone, Debug)]
pub struct SkyWarp {
    pub h: Mat3,
    pub width: usize,
    pub height: usize,
    pub cx: [f64; 10],
    pub cy: [f64; 10],
}

fn basis(u: f64, v: f64) -> [f64; 10] {
    [1.0, u, v, u * u, u * v, v * v, u * u * u, u * u * v, u * v * v, v * v * v]
}

impl SkyWarp {
    pub fn new(h: Mat3, width: usize, height: usize) -> Self {
        Self { h, width, height, cx: [0.0; 10], cy: [0.0; 10] }
    }

    /// Basis at a star position; computed in `f32` like the Python (float32 star coordinates).
    fn basis_f32(&self, x: f32, y: f32) -> [f64; 10] {
        let u = x / self.width as f32 * 2.0 - 1.0;
        let v = y / self.height as f32 * 2.0 - 1.0;
        [1.0, u, v, u * u, u * v, v * v, u * u * u, u * u * v, u * v * v, v * v * v].map(|b| b as f64)
    }

    /// Fit the residual to matched pairs with 3 rounds of outlier rejection
    /// (`e < max(3 * 1.4826 * median(e), 0.5)`). Returns (rms of kept pairs, kept count).
    pub fn fit_residual(&mut self, src: &[Pt], dst: &[Pt]) -> (f64, usize) {
        let n = src.len();
        let b: Vec<[f64; 10]> = src.iter().map(|p| self.basis_f32(p.0, p.1)).collect();
        let r: Vec<(f64, f64)> = src
            .iter()
            .zip(dst)
            .map(|(s, d)| {
                let (px, py) = apply(&self.h, s.0 as f64, s.1 as f64);
                (d.0 as f64 - px, d.1 as f64 - py)
            })
            .collect();
        let mut keep = vec![true; n];
        let mut e = vec![0f64; n];
        for _ in 0..3 {
            self.cx = lstsq(&b, &r.iter().map(|v| v.0).collect::<Vec<_>>(), &keep);
            self.cy = lstsq(&b, &r.iter().map(|v| v.1).collect::<Vec<_>>(), &keep);
            for i in 0..n {
                let fx: f64 = b[i].iter().zip(&self.cx).map(|(a, c)| a * c).sum();
                let fy: f64 = b[i].iter().zip(&self.cy).map(|(a, c)| a * c).sum();
                e[i] = (r[i].0 - fx).hypot(r[i].1 - fy);
            }
            let mut kept: Vec<f32> =
                e.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| *v as f32).collect();
            let med = if kept.is_empty() { 0.0 } else { median_inplace(&mut kept) as f64 };
            let lim = (3.0 * med * 1.4826).max(0.5);
            for i in 0..n {
                keep[i] = e[i] < lim;
            }
        }
        let kept: Vec<f64> = e.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| v * v).collect();
        let rms =
            if kept.is_empty() { f64::NAN } else { (kept.iter().sum::<f64>() / kept.len() as f64).sqrt() };
        (rms, kept.len())
    }

    /// Frame coordinates of reference pixel (x, y).
    pub fn map(&self, x: f64, y: f64) -> (f64, f64) {
        let (px, py) = apply(&self.h, x, y);
        let b = basis(x / self.width as f64 * 2.0 - 1.0, y / self.height as f64 * 2.0 - 1.0);
        let fx: f64 = b.iter().zip(&self.cx).map(|(a, c)| a * c).sum();
        let fy: f64 = b.iter().zip(&self.cy).map(|(a, c)| a * c).sum();
        (px + fx, py + fy)
    }
}

/// Least squares `B c = y` over the rows with `keep`, via the normal equations.
fn lstsq(b: &[[f64; 10]], y: &[f64], keep: &[bool]) -> [f64; 10] {
    let mut ata = [0f64; 100];
    let mut aty = [0f64; 10];
    for ((row, &v), &k) in b.iter().zip(y).zip(keep) {
        if !k {
            continue;
        }
        for i in 0..10 {
            aty[i] += row[i] * v;
            for j in 0..10 {
                ata[i * 10 + j] += row[i] * row[j];
            }
        }
    }
    match crate::linalg::invert(&ata, 10) {
        Some(inv) => std::array::from_fn(|i| (0..10).map(|j| inv[i * 10 + j] * aty[j]).sum()),
        None => [0.0; 10],
    }
}

/// One frame's sky alignment to the reference.
#[derive(Clone, Debug)]
pub struct SkyFit {
    pub warp: SkyWarp,
    /// Stars kept by the residual fit, and their rms residual (px).
    pub n_stars: usize,
    pub rms: f64,
    /// Displacement of the frame centre (px).
    pub shift: f64,
}

/// Stars per frame and each frame's sky fit (None for the reference).
pub struct SkyAlignment {
    pub stars: Vec<Vec<Star>>,
    pub fits: Vec<Option<SkyFit>>,
}

/// Detect stars in every frame (inside each frame's own sky, `sky_masks`), chain neighbour
/// homographies outwards from the reference, then fit each frame directly to the reference.
pub fn sky_alignment(
    frames: &[Image],
    reference: usize,
    sky_masks: &[Mask],
    log: &mut dyn FnMut(String),
) -> Result<SkyAlignment, String> {
    let (w, h) = (frames[0].width, frames[0].height);
    let t = std::time::Instant::now();
    // one frame at a time (each detection is parallel inside): every frame in flight holds
    // several full-size temporaries
    let stars: Vec<Vec<Star>> =
        frames.iter().zip(sky_masks).map(|(f, m)| detect_stars(f, &star_region(m), 2500)).collect();
    let t_detect = t.elapsed().as_secs_f32();
    log(format!(
        "  stars per frame: {}",
        stars.iter().map(|s| s.len().to_string()).collect::<Vec<_>>().join(" ")
    ));

    let n = frames.len();
    let mut hs: Vec<Option<Mat3>> = vec![None; n];
    hs[reference] = Some(IDENTITY);
    for direction in [1isize, -1] {
        let mut i = reference as isize;
        while (0..n as isize).contains(&(i + direction)) {
            let j = (i + direction) as usize;
            let iu = i as usize;
            let h0 = translation_guess(&stars[iu], &stars[j], (w, h));
            let hij = fit_homography(&stars[iu], &stars[j], &h0, &[30.0, 8.0, 3.0])
                .map_err(|e| format!("frames {iu} -> {j}: {e}"))?;
            hs[j] = Some(mul3(&hij, &hs[iu].unwrap()));
            i = j as isize;
        }
    }

    let fits: Vec<Result<Option<SkyFit>, String>> = (0..n)
        .into_par_iter()
        .map(|i| {
            if i == reference {
                return Ok(None);
            }
            let hh = fit_homography(&stars[reference], &stars[i], &hs[i].unwrap(), &[6.0, 2.5])
                .map_err(|e| format!("frame {i}: {e}"))?;
            let mut wp = SkyWarp::new(hh, w, h);
            let (a, b) = match_stars(&stars[reference], &stars[i], &hh, 2.5);
            let (rms, n_stars) = wp.fit_residual(&a, &b);
            let (cx, cy) = apply(&hh, w as f64 / 2.0, h as f64 / 2.0);
            let shift = (cx - w as f64 / 2.0).hypot(cy - h as f64 / 2.0);
            Ok(Some(SkyFit { warp: wp, n_stars, rms, shift }))
        })
        .collect();
    let fits = fits.into_iter().collect::<Result<Vec<_>, _>>()?;
    log(format!(
        "  star detection {t_detect:.1}s, matching and fitting {:.1}s",
        t.elapsed().as_secs_f32() - t_detect
    ));
    for (i, f) in fits.iter().enumerate() {
        if let Some(f) = f {
            log(format!(
                "  sky {i:2}: {} stars, residual {:.2}px, centre shift {:.0}px",
                f.n_stars, f.rms, f.shift
            ));
        }
    }
    Ok(SkyAlignment { stars, fits })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame with Gaussian stars at known positions (moved by `shift`) on a sky gradient.
    fn star_frame(w: usize, h: usize, shift: (f64, f64)) -> (Image, Vec<(f64, f64)>) {
        let mut img = Image::new(w, h, 3);
        let mut pos = Vec::new();
        for k in 0..400usize {
            let x = 60.0 + ((k * 7919) % (w - 120)) as f64 + (k % 10) as f64 * 0.1 + shift.0;
            let y = 60.0 + ((k * 104729) % (h - 120)) as f64 + (k % 7) as f64 * 0.13 + shift.1;
            pos.push((x, y));
        }
        for y in 0..h {
            for x in 0..w {
                let mut v = 0.05 + 0.02 * y as f32 / h as f32;
                for (k, &(sx, sy)) in pos.iter().enumerate() {
                    let d2 = (x as f64 - sx).powi(2) + (y as f64 - sy).powi(2);
                    if d2 < 25.0 {
                        v += (0.3 + (k % 5) as f32 * 0.1) * (-d2 / 2.0).exp() as f32;
                    }
                }
                for c in 0..3 {
                    img.plane_mut(c)[y * w + x] = v;
                }
            }
        }
        (img, pos)
    }

    #[test]
    fn detects_and_centroids_stars() {
        let (img, pos) = star_frame(400, 300, (0.0, 0.0));
        let region = star_region(&Mask::filled(400, 300, true));
        let st = detect_stars(&img, &region, 2500);
        // every detected star is a true star, centroided to well under a pixel
        let mut close = 0;
        for s in &st {
            let d = pos.iter().map(|p| (p.0 - s.x as f64).hypot(p.1 - s.y as f64)).fold(f64::MAX, f64::min);
            if d < 0.3 {
                close += 1;
            }
        }
        assert!(st.len() > 150, "{} stars", st.len());
        assert!(close as f64 > 0.9 * st.len() as f64, "{close} of {}", st.len());
    }

    #[test]
    fn aligns_shifted_frame() {
        let (a, _) = star_frame(400, 300, (0.0, 0.0));
        let (b, _) = star_frame(400, 300, (7.3, -4.6));
        let sky = vec![Mask::filled(400, 300, true); 2];
        let al = sky_alignment(&[a, b], 0, &sky, &mut |_| {}).unwrap();
        let f = al.fits[1].as_ref().unwrap();
        let (x, y) = f.warp.map(200.0, 150.0);
        assert!((x - 207.3).abs() < 0.1 && (y - 145.4).abs() < 0.1, "({x}, {y})");
        assert!(f.rms < 0.1, "rms {}", f.rms);
    }
}
