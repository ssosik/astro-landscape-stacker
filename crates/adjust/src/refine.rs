//! Edge-aware region masks for adjustments.
//!
//! A region's mask often has a soft ramp where it meets another region (the stacker's matte
//! along the treeline is ~25 px wide). With two layers far apart in exposure, pixels in the
//! ramp that look like sky take much of the ground's setting and come out brighter or darker
//! than both sides: a halo. Refining the mask with a guided filter (He et al.) steered by the
//! image's log brightness makes each pixel in the ramp follow what it looks like: locally the
//! mask becomes a linear function of brightness, `q = a·I + b`, fitted to the drawn mask.
//! Where the image is flat (a brush stroke in open sky) the fit has nothing to follow and the
//! mask is only feathered by the window. The refinement is weighted by how soft the drawn mask
//! is, `√(4r(1−r))`: full in the middle of a ramp, none where the mask is 0 or 1 (else the fit
//! would turn the sky's own gradient toward the horizon into a faint leak of the other
//! region's settings).
//!
//! The filter is linear in the mask (and maps 1 to 1), so complementary regions (sky and
//! ground = 1 − sky) stay complementary. It runs as the fast guided filter: the statistics at
//! `1/SUB` of the size, the coefficients upsampled and applied to the full-resolution guide.

use crate::detail::blur;

/// Edge threshold (variance of log brightness): below it the mask is only smoothed.
pub const EPS: f32 = 0.02;
/// Floor of the guide's brightness before the log (normalised linear).
const FLOOR: f32 = 1e-3;
/// The window (Gaussian sigma), in full-resolution pixels: wider than the ramps it corrects.
pub const SIGMA: f32 = 16.0;

/// Subsampling of the statistics.
pub const SUB: usize = 4;

/// The guide's statistics at the reduced size, shared by every mask of an image.
pub struct Guide {
    /// Full-resolution size.
    pub w: usize,
    pub h: usize,
    /// Reduced size.
    cw: usize,
    ch: usize,
    i: Vec<f32>,
    mean_i: Vec<f32>,
    var_i: Vec<f32>,
}

impl Guide {
    /// From the full-resolution guide values (`guide_value` per pixel).
    pub fn new(guide: &[f32], w: usize, h: usize) -> Self {
        let (cw, ch, i) = reduce(|k| guide[k], w, h);
        let s = SIGMA / SUB as f32;
        let mean_i = blur(&i, cw, ch, s);
        let ii: Vec<f32> = i.iter().map(|v| v * v).collect();
        let var_i = blur(&ii, cw, ch, s).iter().zip(&mean_i).map(|(m2, m)| (m2 - m * m).max(0.0)).collect();
        Self { w, h, cw, ch, i, mean_i, var_i }
    }

    /// The refined mask (0..255) of `mask` (0..255, full resolution), applying the
    /// coefficients to the full-resolution `guide`.
    pub fn refine(&self, guide: &[f32], mask: &[u8]) -> Vec<u8> {
        let (w, h, cw, ch) = (self.w, self.h, self.cw, self.ch);
        let (_, _, p) = reduce(|k| mask[k] as f32 / 255.0, w, h);
        if p.iter().all(|&v| v == p[0]) {
            return mask.to_vec(); // uniform: nothing to refine
        }
        let s = SIGMA / SUB as f32;
        let mean_p = blur(&p, cw, ch, s);
        let ip: Vec<f32> = self.i.iter().zip(&p).map(|(i, p)| i * p).collect();
        let mean_ip = blur(&ip, cw, ch, s);
        let a: Vec<f32> =
            (0..cw * ch).map(|k| (mean_ip[k] - self.mean_i[k] * mean_p[k]) / (self.var_i[k] + EPS)).collect();
        let b: Vec<f32> = (0..cw * ch).map(|k| mean_p[k] - a[k] * self.mean_i[k]).collect();
        let (ma, mb) = (blur(&a, cw, ch, s), blur(&b, cw, ch, s));
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            // the reduced grid's cell centres sit at (c + 0.5)·SUB − 0.5
            let fy = ((y as f32 + 0.5) / SUB as f32 - 0.5).clamp(0.0, (ch - 1) as f32);
            let (y0, ty) = (fy as usize, fy.fract());
            let y1 = (y0 + 1).min(ch - 1);
            for x in 0..w {
                let fx = ((x as f32 + 0.5) / SUB as f32 - 0.5).clamp(0.0, (cw - 1) as f32);
                let (x0, tx) = (fx as usize, fx.fract());
                let x1 = (x0 + 1).min(cw - 1);
                let at = |v: &[f32]| {
                    let top = v[y0 * cw + x0] * (1.0 - tx) + v[y0 * cw + x1] * tx;
                    let bot = v[y1 * cw + x0] * (1.0 - tx) + v[y1 * cw + x1] * tx;
                    top * (1.0 - ty) + bot * ty
                };
                let k = y * w + x;
                let r = mask[k] as f32 / 255.0;
                let wgt = (4.0 * r * (1.0 - r)).sqrt();
                if wgt == 0.0 {
                    out[k] = mask[k];
                    continue;
                }
                let q = (at(&ma) * guide[k] + at(&mb)).clamp(0.0, 1.0);
                out[k] = ((r + wgt * (q - r)) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
        out
    }
}

/// The guide for a pixel: log of its normalised brightness.
#[inline]
pub fn guide_value(c: [f32; 3]) -> f32 {
    ((0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).max(0.0) + FLOOR).ln()
}

/// Area-average a full-resolution plane by `SUB` (partial cells at the edges average what they
/// cover).
fn reduce(v: impl Fn(usize) -> f32, w: usize, h: usize) -> (usize, usize, Vec<f32>) {
    let (cw, ch) = (w.div_ceil(SUB), h.div_ceil(SUB));
    let mut sum = vec![0f32; cw * ch];
    let mut n = vec![0u32; cw * ch];
    for y in 0..h {
        let row = (y / SUB) * cw;
        for x in 0..w {
            sum[row + x / SUB] += v(y * w + x);
            n[row + x / SUB] += 1;
        }
    }
    (cw, ch, sum.iter().zip(&n).map(|(s, n)| s / *n as f32).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complementary_masks_stay_complementary() {
        let (w, h) = (160, 200);
        let (guide, mask, _) = scene(w, h);
        let inv: Vec<u8> = mask.iter().map(|v| 255 - v).collect();
        let g = Guide::new(&guide, w, h);
        let (a, b) = (g.refine(&guide, &mask), g.refine(&guide, &inv));
        let worst = a.iter().zip(&b).map(|(a, b)| (*a as i32 + *b as i32 - 255).abs()).max().unwrap();
        assert!(worst <= 40, "sum off by {worst}");
        let mean = a.iter().zip(&b).map(|(a, b)| (*a as i32 + *b as i32 - 255).abs()).sum::<i32>() as f32
            / a.len() as f32;
        assert!(mean < 1.0, "mean {mean}");
    }

    /// Bright sky above a dark, jagged treeline; the drawn sky mask ramps over 24 rows centred
    /// on the treeline's mean height.
    fn scene(w: usize, h: usize) -> (Vec<f32>, Vec<u8>, Vec<usize>) {
        let line: Vec<usize> = (0..w).map(|x| 100 + ((x as f32 / 7.0).sin() * 8.0) as usize).collect();
        let mut guide = vec![0f32; w * h];
        let mut mask = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let sky = y < line[x];
                guide[y * w + x] = guide_value(if sky { [0.2; 3] } else { [0.01; 3] });
                let t = ((112.0 - y as f32) / 24.0).clamp(0.0, 1.0); // ramp rows 88..112
                mask[y * w + x] = (t * 255.0 + 0.5) as u8;
            }
        }
        (guide, mask, line)
    }

    #[test]
    fn solid_parts_of_a_mask_are_kept() {
        // sky brightening toward a treeline: the fit must not leak into fully-drawn sky
        let (w, h) = (120, 200);
        let mut guide = vec![0f32; w * h];
        let mut mask = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = if y < 100 { 0.05 + 0.002 * y as f32 } else { 0.01 };
                guide[y * w + x] = guide_value([v; 3]);
                mask[y * w + x] = (((110.0 - y as f32) / 20.0).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        let q = Guide::new(&guide, w, h).refine(&guide, &mask);
        for y in 0..90 {
            assert_eq!(q[y * w + 60], 255, "row {y}");
        }
    }

    #[test]
    fn the_ramp_follows_the_treeline() {
        let (w, h) = (160, 200);
        let (guide, mask, line) = scene(w, h);
        let g = Guide::new(&guide, w, h);
        let q = g.refine(&guide, &mask);
        let mut before = 0f32;
        let mut after = 0f32;
        let mut n = 0;
        for x in 20..w - 20 {
            for y in 90..110 {
                // what the pixel is: 1 for sky, 0 for trees
                let truth = if y < line[x] { 1.0 } else { 0.0 };
                before += (mask[y * w + x] as f32 / 255.0 - truth).abs();
                after += (q[y * w + x] as f32 / 255.0 - truth).abs();
                n += 1;
            }
        }
        let (before, after) = (before / n as f32, after / n as f32);
        assert!(after < 0.5 * before, "mean error in the ramp {after} vs {before}");
        // far from the edge the mask is unchanged
        assert!(q[20 * w + 80] > 250 && q[180 * w + 80] < 5);
    }

    #[test]
    fn uniform_masks_are_kept() {
        let (w, h) = (40, 30);
        let guide = vec![0.5f32; w * h];
        let g = Guide::new(&guide, w, h);
        assert_eq!(g.refine(&guide, &vec![255; w * h]), vec![255; w * h]);
        assert_eq!(g.refine(&guide, &vec![0; w * h]), vec![0; w * h]);
    }
}
