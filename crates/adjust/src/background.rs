//! Sky background: a smooth surface fitted to the sky, per colour channel, subtracted so the
//! background is flat (light pollution, gradients), and optionally grey ("neutral").
//!
//! The fit samples a grid of cells inside the layer's mask, each cell's level being its 25th
//! percentile (stars and other small bright things don't count), and fits a polynomial in the
//! image coordinates (degree 1–4, centred and scaled to −1..1) by least squares, rejecting cells
//! far from the fit (the Milky Way core, a lit cloud) for a few rounds.
//!
//! The correction, per pixel at image position (u, v) in 0..1: `c −= strength · (model(u, v)
//! − target)`, where `target` is the model's mean over the sampled cells (the overall level is
//! kept) or, with `neutral`, the mean of the three channels' targets (the background turns grey).

use serde::{Deserialize, Serialize};

/// Polynomial terms for degree up to 4: `(i, j)` for `x^i y^j` with `i + j <= degree`.
const TERMS: [(u8, u8); 15] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (2, 0),
    (1, 1),
    (0, 2),
    (3, 0),
    (2, 1),
    (1, 2),
    (0, 3),
    (4, 0),
    (3, 1),
    (2, 2),
    (1, 3),
    (0, 4),
];

/// A fitted background (part of a layer's `Params`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Background {
    pub degree: u8,
    /// Coefficients per channel, for `TERMS` (unused terms 0).
    pub coef: [[f32; 15]; 3],
    /// What the model is brought to, per channel (normalised linear).
    pub target: [f32; 3],
    /// 0..1: how much of the gradient to remove.
    pub strength: f32,
    /// Make the background grey (equal channels).
    pub neutral: bool,
}

impl Background {
    /// Correct a pixel at `(u, v)`.
    #[inline]
    pub fn apply(&self, c: [f32; 3], u: f32, v: f32) -> [f32; 3] {
        let grey = (self.target[0] + self.target[1] + self.target[2]) / 3.0;
        std::array::from_fn(|ch| {
            let t = if self.neutral { grey } else { self.target[ch] };
            (c[ch] - self.strength * (self.model(ch, u, v) - t)).max(0.0)
        })
    }

    /// The model of channel `ch` at image position `(u, v)` (0..1).
    #[inline]
    pub fn model(&self, ch: usize, u: f32, v: f32) -> f32 {
        let (x, y) = (2.0 * u - 1.0, 2.0 * v - 1.0);
        let n = n_terms(self.degree);
        let mut s = 0.0;
        for (k, &(i, j)) in TERMS[..n].iter().enumerate() {
            s += self.coef[ch][k] * x.powi(i as i32) * y.powi(j as i32);
        }
        s
    }
}

/// Fit a background to interleaved normalised linear RGB of a `w x h` image, sampling where
/// `mask` (if any, 255 = in) is mostly set. `None` when too few cells are usable.
pub fn fit(rgb: &[f32], w: usize, h: usize, mask: Option<&[u8]>, degree: u8) -> Option<Background> {
    let n = n_terms(degree);
    // a grid of about 48 cells across
    let cell = (w.max(h) / 48).max(4);
    let (cols, rows) = (w.div_ceil(cell), h.div_ceil(cell));
    let mut samples: Vec<(f32, f32, [f32; 3])> = Vec::new();
    let mut vals: [Vec<f32>; 3] = Default::default();
    for r in 0..rows {
        for c in 0..cols {
            let (x0, y0) = (c * cell, r * cell);
            let (x1, y1) = ((x0 + cell).min(w), (y0 + cell).min(h));
            for v in &mut vals {
                v.clear();
            }
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = y * w + x;
                    if mask.is_some_and(|m| m[i] < 204) {
                        continue;
                    }
                    for ch in 0..3 {
                        vals[ch].push(rgb[i * 3 + ch]);
                    }
                }
            }
            let area = (x1 - x0) * (y1 - y0);
            if vals[0].len() * 10 < area * 6 {
                continue; // mostly outside the mask
            }
            let level: [f32; 3] = std::array::from_fn(|ch| {
                let v = &mut vals[ch];
                let k = v.len() / 4;
                *v.select_nth_unstable_by(k, f32::total_cmp).1
            });
            let (u, vv) = (((x0 + x1) as f32 / 2.0) / w as f32, ((y0 + y1) as f32 / 2.0) / h as f32);
            samples.push((u, vv, level));
        }
    }
    if samples.len() < n * 3 {
        return None;
    }
    let basis = |u: f32, v: f32| -> Vec<f64> {
        let (x, y) = (2.0 * u as f64 - 1.0, 2.0 * v as f64 - 1.0);
        TERMS[..n].iter().map(|&(i, j)| x.powi(i as i32) * y.powi(j as i32)).collect()
    };
    let mut keep = vec![true; samples.len()];
    let mut coef = [[0f32; 15]; 3];
    for _round in 0..4 {
        for ch in 0..3 {
            let pts: Vec<(Vec<f64>, f64)> = samples
                .iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|((u, v, l), _)| (basis(*u, *v), l[ch] as f64))
                .collect();
            let sol = least_squares(&pts, n)?;
            for k in 0..n {
                coef[ch][k] = sol[k] as f32;
            }
        }
        // reject cells far from the fit (on the channel sum), robust sigma from the MAD
        let bg = Background { degree, coef, target: [0.0; 3], strength: 1.0, neutral: false };
        let res: Vec<f32> = samples
            .iter()
            .map(|(u, v, l)| (0..3).map(|ch| l[ch] - bg.model(ch, *u, *v)).sum::<f32>())
            .collect();
        let mut kept: Vec<f32> = res.iter().zip(&keep).filter(|(_, k)| **k).map(|(r, _)| r.abs()).collect();
        let mid = kept.len() / 2;
        let mad = *kept.select_nth_unstable_by(mid, f32::total_cmp).1;
        let sigma = (mad * 1.4826).max(1e-6);
        let next: Vec<bool> = res.iter().map(|r| r.abs() <= 2.5 * sigma).collect();
        if next == keep || next.iter().filter(|k| **k).count() < n * 3 {
            break;
        }
        keep = next;
    }
    let bg = Background { degree, coef, target: [0.0; 3], strength: 1.0, neutral: false };
    let kept: Vec<&(f32, f32, [f32; 3])> =
        samples.iter().zip(&keep).filter(|(_, k)| **k).map(|(s, _)| s).collect();
    let target: [f32; 3] = std::array::from_fn(|ch| {
        kept.iter().map(|(u, v, _)| bg.model(ch, *u, *v)).sum::<f32>() / kept.len() as f32
    });
    Some(Background { target, ..bg })
}

/// Least squares by the normal equations (Gaussian elimination with partial pivoting).
fn least_squares(pts: &[(Vec<f64>, f64)], n: usize) -> Option<Vec<f64>> {
    let mut a = vec![vec![0f64; n + 1]; n];
    for (b, y) in pts {
        for i in 0..n {
            for j in 0..n {
                a[i][j] += b[i] * b[j];
            }
            a[i][n] += b[i] * y;
        }
    }
    for col in 0..n {
        let piv = (col..n).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[piv][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, piv);
        for r in 0..n {
            if r != col {
                let f = a[r][col] / a[col][col];
                for k in col..=n {
                    a[r][k] -= f * a[col][k];
                }
            }
        }
    }
    Some((0..n).map(|i| a[i][n] / a[i][i]).collect())
}

fn n_terms(degree: u8) -> usize {
    match degree.clamp(1, 4) {
        1 => 3,
        2 => 6,
        3 => 10,
        _ => 15,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_and_flattens_a_gradient() {
        let (w, h) = (480, 320);
        let rgb = sky(w, h);
        let bg = fit(&rgb, w, h, None, 2).expect("a fit");
        // the model follows the gradient, not the stars or the core
        for (u, v) in [(0.1, 0.1), (0.9, 0.9), (0.7, 0.2)] {
            let want = 0.10 + 0.08 * v + 0.03 * u;
            assert!((bg.model(0, u, v) - want).abs() < 0.01, "red at ({u}, {v}): {}", bg.model(0, u, v));
        }
        // corrected corners match
        let at =
            |u: f32, v: f32| bg.apply([0.10 + 0.08 * v + 0.03 * u, 0.09 + 0.05 * v, 0.12 - 0.02 * v], u, v);
        let (a, b) = (at(0.05, 0.05), at(0.95, 0.95));
        for ch in 0..3 {
            assert!((a[ch] - b[ch]).abs() < 0.01, "flat in channel {ch}: {a:?} vs {b:?}");
        }
        // neutral: the channels end equal
        let n = Background { neutral: true, ..bg }.apply([0.10, 0.09, 0.12], 0.0, 0.0);
        assert!((n[0] - n[1]).abs() < 0.01 && (n[1] - n[2]).abs() < 0.01, "{n:?}");
        // half strength removes half the gradient
        let half = Background { strength: 0.5, ..bg };
        let (a, b) = (half.apply([0.10, 0.0, 0.0], 0.0, 0.0)[0], half.apply([0.18, 0.0, 0.0], 0.0, 1.0)[0]);
        assert!(((b - a) - 0.04).abs() < 0.01, "{}", b - a);
    }

    #[test]
    fn samples_only_inside_the_mask() {
        let (w, h) = (480, 320);
        let mut rgb = sky(w, h);
        // a bright "ground" in the lower third that the mask leaves out
        for y in 2 * h / 3..h {
            for x in 0..w {
                for ch in 0..3 {
                    rgb[(y * w + x) * 3 + ch] = 0.9;
                }
            }
        }
        let mask: Vec<u8> = (0..w * h).map(|i| if i / w < 2 * h / 3 { 255 } else { 0 }).collect();
        let bg = fit(&rgb, w, h, Some(&mask), 1).unwrap();
        assert!((bg.model(1, 0.5, 0.3) - (0.09 + 0.05 * 0.3)).abs() < 0.01);
        assert!(fit(&rgb, w, h, Some(&vec![0; w * h]), 2).is_none(), "nothing to sample");
    }

    /// A sky with a tilted, coloured gradient, stars, and a bright blob (the Milky Way core).
    fn sky(w: usize, h: usize) -> Vec<f32> {
        let mut rgb = vec![0f32; w * h * 3];
        let mut seed = 3u32;
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let base = [0.10 + 0.08 * v + 0.03 * u, 0.09 + 0.05 * v, 0.12 - 0.02 * v];
                let core = 0.08 * (-((u - 0.3).powi(2) + (v - 0.4).powi(2)) / 0.004).exp();
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let star = if seed >> 24 < 3 { 0.8 } else { 0.0 };
                for ch in 0..3 {
                    rgb[(y * w + x) * 3 + ch] = base[ch] + core + star;
                }
            }
        }
        rgb
    }
}
