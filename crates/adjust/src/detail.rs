//! Noise reduction, sharpening and local contrast (M4), per layer.
//!
//! These look at a pixel's neighbours, so a render first computes `Fields` for its block: the
//! input's brightness in log space, a fine blur of it, a large-scale base, and a blurred copy
//! of the colour. Radii are in full-resolution image pixels, divided by the block's scale
//! (image pixels per block pixel), so the proxy, a zoomed tile and the export agree up to
//! their resolution. Blurs are three box passes (≈ Gaussian, cost independent of the radius),
//! clamped at the block's edges, so renderers pad their blocks by `MARGIN`.
//!
//! The large-scale base is the fast guided filter (He & Sun 2015): the guided filter's
//! coefficients are computed once over the whole image at a coarse size (`Coarse`, from the
//! proxy) and applied to each pixel's own value at any resolution, so the base keeps sharp
//! edges, its radius (Milky Way dust lanes, ~100 px) costs no margin, and the preview, tiles
//! and export share it.
//!
//! Per pixel, with `l` the log brightness of the input, `d = l − blur_fine(l)` and
//! `D = l − guided_large(l)` (an edge-preserving base, so strong edges get no halo), the layer
//! scales the pixel's colour by
//! `exp(clarity·D + sharpen·d − denoise·w·d − soften·s)`, `w = exp(−(d/0.15)²)` (only small
//! differences, grain, are smoothed; stars and edges are kept), `s = l − blur_soft(l)`, and
//! moves its colour (each channel minus the brightness) toward the blurred colour by
//! `color_denoise`, and toward the colour blurred at the soften scale by `soften`. Soften is
//! a plain blur (`SOFT`, 4 px): it fuzzes everything in its region, edges too.

use serde::{Deserialize, Serialize};

pub const COLOR: f32 = 2.5;

const EPS: f32 = 1e-4;

/// Blur scales in full-resolution image pixels (Gaussian sigma).
pub const FINE: f32 = 1.0;
/// The guided filter's edge threshold (variance, log brightness²): structure varying less than
/// about ±0.3 (the Milky Way, glow) is smoothed into the base, so local contrast boosts it;
/// strong edges (trees against the sky, about ±2) stay in the base, so they get no halo.
pub const GUIDE_EPS: f32 = 0.1;
pub const LARGE: f32 = 100.0;
/// The soften blur, image pixels (Gaussian sigma).
pub const SOFT: f32 = 4.0;
/// The padding a renderer needs around a block, in image pixels (3 sigma of the largest
/// block-local blur; the large scale comes from `Coarse`).
pub const MARGIN: f32 = 3.0 * SOFT;

/// The large-scale base over the whole image: guided-filter coefficients on a coarse grid
/// (the base at a pixel of log brightness `l` is `a·l + b`).
pub struct Coarse {
    w: usize,
    h: usize,
    a: Vec<f32>,
    b: Vec<f32>,
}

impl Coarse {
    /// The base at image position `(u, v)` (0..1, pixel centres) for log brightness `l`.
    #[inline]
    pub fn base(&self, u: f32, v: f32, l: f32) -> f32 {
        let x = (u * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (v * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |p: &[f32]| {
            let top = p[y0 * self.w + x0] * (1.0 - fx) + p[y0 * self.w + x1] * fx;
            let bot = p[y1 * self.w + x0] * (1.0 - fx) + p[y1 * self.w + x1] * fx;
            top * (1.0 - fy) + bot * fy
        };
        at(&self.a) * l + at(&self.b)
    }

    /// From the whole image at a coarse size (`w x h` normalised linear RGB), `scale` image
    /// pixels per coarse pixel.
    pub fn new(norm: &[f32], w: usize, h: usize, scale: f32) -> Self {
        let (_, l) = log_bright(norm);
        let (a, b) = guided_coefs(&l, w, h, LARGE / scale, GUIDE_EPS);
        Self { w, h, a, b }
    }
}

/// A layer's detail settings; all 0 = none.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Detail {
    /// 0..1: smooth fine brightness noise.
    pub denoise: f32,
    /// 0..1: smooth colour noise.
    pub color_denoise: f32,
    /// −1..2: fine-scale sharpening; below 0 softening (−1: the fine detail blurred away).
    pub sharpen: f32,
    /// −1..3: large-scale local contrast (above 1: a strongly processed look).
    pub clarity: f32,
    /// 0..1: soften, toward a blur of `SOFT` (brightness and colour).
    pub soften: f32,
}

impl Detail {
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }
}

/// The input's neighbourhood information for a block.
pub struct Fields {
    /// Log brightness, and its fine and large blurs.
    pub l: Vec<f32>,
    pub l_fine: Vec<f32>,
    pub l_large: Vec<f32>,
    /// Colour (channel − brightness), as it is and blurred, interleaved.
    pub chroma: Vec<f32>,
    pub chroma_blur: Vec<f32>,
    /// Log brightness and colour blurred at the soften scale.
    pub l_soft: Vec<f32>,
    pub chroma_soft: Vec<f32>,
}

/// Apply a layer's detail settings to pixel `k` of the block (current colour `c`).
#[inline]
pub fn apply(d: &Detail, f: &Fields, k: usize, c: [f32; 3]) -> [f32; 3] {
    let fine = f.l[k] - f.l_fine[k];
    let large = f.l[k] - f.l_large[k];
    let w = (-(fine / 0.15).powi(2)).exp();
    let soften = if f.l_soft.is_empty() { 0.0 } else { d.soften.clamp(0.0, 1.0) };
    let soft = if soften > 0.0 { f.l[k] - f.l_soft[k] } else { 0.0 };
    let e = d.clarity * large + d.sharpen * fine - d.denoise.clamp(0.0, 1.0) * w * fine - soften * soft;
    let gain = e.clamp(-4.0, 4.0).exp();
    let mut c = c.map(|v| v * gain);
    if soften > 0.0 {
        // the colour too, scaled to the pixel's current brightness
        let y = bright(&c);
        let y0 = (f.l[k].exp() - EPS).max(EPS);
        let s = soften * (y / y0).min(16.0);
        for ch in 0..3 {
            c[ch] = (c[ch] + s * (f.chroma_soft[k * 3 + ch] - f.chroma[k * 3 + ch])).max(0.0);
        }
    }
    if d.color_denoise > 0.0 {
        // the colour difference to remove, scaled to the pixel's current brightness
        let y = bright(&c);
        let y0 = (f.l[k].exp() - EPS).max(EPS);
        let s = d.color_denoise.clamp(0.0, 1.0) * (y / y0).min(16.0);
        for ch in 0..3 {
            c[ch] = (c[ch] + s * (f.chroma_blur[k * 3 + ch] - f.chroma[k * 3 + ch])).max(0.0);
        }
    }
    c
}

/// Gaussian blur of sigma `s` (block pixels) by three box passes per axis, clamped at the edges.
pub fn blur(v: &[f32], w: usize, h: usize, s: f32) -> Vec<f32> {
    if s < 0.3 {
        return v.to_vec();
    }
    // box radius for three passes (sigma² = 3·((2r+1)² − 1)/12)
    let r = ((((4.0 * s * s + 1.0) as f64).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    let mut a = v.to_vec();
    let mut b = vec![0f32; v.len()];
    for _ in 0..3 {
        box_rows(&a, &mut b, w, h, r);
        box_cols(&b, &mut a, w, h, r);
    }
    a
}

fn box_cols(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let mut sums = vec![0f64; w];
    let (mut lo, mut hi) = (0usize, 0usize);
    for y in 0..h {
        let (a, b) = (y.saturating_sub(r), (y + r + 1).min(h));
        while hi < b {
            for x in 0..w {
                sums[x] += src[hi * w + x] as f64;
            }
            hi += 1;
        }
        while lo < a {
            for x in 0..w {
                sums[x] -= src[lo * w + x] as f64;
            }
            lo += 1;
        }
        let n = (hi - lo) as f64;
        for x in 0..w {
            dst[y * w + x] = (sums[x] / n) as f32;
        }
    }
}

fn box_rows(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut dst[y * w..(y + 1) * w];
        let mut sum = 0f64;
        let (mut lo, mut hi) = (0usize, 0usize); // window [lo, hi)
        for (x, o) in out.iter_mut().enumerate() {
            let (a, b) = (x.saturating_sub(r), (x + r + 1).min(w));
            while hi < b {
                sum += row[hi] as f64;
                hi += 1;
            }
            while lo < a {
                sum -= row[lo] as f64;
                lo += 1;
            }
            *o = (sum / (hi - lo) as f64) as f32;
        }
    }
}

#[inline]
fn bright(c: &[f32]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Fields for a `w x h` block of normalised linear RGB (interleaved), `scale` image pixels per
/// block pixel; `at(k)` is pixel `k`'s image position (0..1) for the `coarse` base.
pub fn fields(
    norm: &[f32],
    w: usize,
    h: usize,
    scale: f32,
    coarse: &Coarse,
    at: impl Fn(usize) -> (f32, f32),
) -> Fields {
    let (y, l) = log_bright(norm);
    let l_fine = blur(&l, w, h, FINE / scale);
    let l_large = l
        .iter()
        .enumerate()
        .map(|(k, &v)| {
            let (u, vv) = at(k);
            coarse.base(u, vv, v)
        })
        .collect();
    let chroma: Vec<f32> = norm
        .as_chunks::<3>()
        .0
        .iter()
        .zip(&y)
        .flat_map(|(c, yy)| [c[0] - yy, c[1] - yy, c[2] - yy])
        .collect();
    let mut chroma_blur = vec![0f32; chroma.len()];
    for ch in 0..3 {
        let plane: Vec<f32> = chroma.iter().skip(ch).step_by(3).copied().collect();
        let b = blur(&plane, w, h, COLOR / scale);
        for (i, v) in b.into_iter().enumerate() {
            chroma_blur[i * 3 + ch] = v;
        }
    }
    // the soften blurs (brightness and colour)
    let l_soft = blur(&l, w, h, SOFT / scale);
    let mut chroma_soft = vec![0f32; chroma.len()];
    for ch in 0..3 {
        let plane: Vec<f32> = chroma.iter().skip(ch).step_by(3).copied().collect();
        for (i, v) in blur(&plane, w, h, SOFT / scale).into_iter().enumerate() {
            chroma_soft[i * 3 + ch] = v;
        }
    }
    Fields { l, l_fine, l_large, chroma, chroma_blur, l_soft, chroma_soft }
}

/// He et al.'s guided filter of `v` guided by itself (edge-preserving smoothing), with
/// Gaussian-weighted means of sigma `s`: its averaged coefficients `(a, b)`, the output being
/// `a·v + b`.
fn guided_coefs(v: &[f32], w: usize, h: usize, s: f32, eps: f32) -> (Vec<f32>, Vec<f32>) {
    if s < 0.3 {
        return (vec![1.0; v.len()], vec![0.0; v.len()]);
    }
    let sq: Vec<f32> = v.iter().map(|x| x * x).collect();
    let (m, m2) = (blur(v, w, h, s), blur(&sq, w, h, s));
    let a: Vec<f32> = m
        .iter()
        .zip(&m2)
        .map(|(m, m2)| {
            let var = (m2 - m * m).max(0.0);
            var / (var + eps)
        })
        .collect();
    let b: Vec<f32> = m.iter().zip(&a).map(|(m, a)| m - a * m).collect();
    (blur(&a, w, h, s), blur(&b, w, h, s))
}

fn log_bright(norm: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let y: Vec<f32> = norm.as_chunks::<3>().0.iter().map(|c| bright(c)).collect();
    let l = y.iter().map(|v| (v.max(0.0) + EPS).ln()).collect();
    (y, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grey field with grain, a sharp edge and a bright point.
    fn block(w: usize, h: usize) -> Vec<f32> {
        let mut v = vec![0f32; w * h * 3];
        let mut seed = 9u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.02;
                let base = if x < w / 2 { 0.1 } else { 0.3 };
                let star = if (x, y) == (20, 20) { 1.0 } else { 0.0 };
                for c in 0..3 {
                    v[(y * w + x) * 3 + c] = base + grain + star;
                }
            }
        }
        v
    }

    #[test]
    fn blur_approximates_a_gaussian() {
        let (w, h) = (101, 1);
        let mut v = vec![0f32; w];
        v[50] = 1.0;
        let b = blur(&v, w, h, 5.0);
        let sum: f32 = b.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4, "keeps the total");
        let var: f32 = b.iter().enumerate().map(|(i, x)| x * (i as f32 - 50.0).powi(2)).sum();
        assert!((var.sqrt() - 5.0).abs() < 0.7, "sigma {}", var.sqrt());
    }

    #[test]
    fn colour_noise_goes_brightness_stays() {
        let (w, h) = (60, 60);
        let mut v = vec![0.2f32; w * h * 3];
        let mut seed = 1u32;
        for px in v.as_chunks_mut::<3>().0.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.05;
            px[0] += n;
            px[2] -= n;
        }
        let out = run(Detail { color_denoise: 1.0, ..Default::default() }, &v, w, h, 1.0);
        let spread = |o: &[f32]| {
            o.as_chunks::<3>().0.iter().map(|c| (c[0] - c[2]).abs()).sum::<f32>() / (w * h) as f32
        };
        assert!(spread(&out) < 0.5 * spread(&v));
        let mean = |o: &[f32]| o.as_chunks::<3>().0.iter().map(|c| bright(c)).sum::<f32>() / (w * h) as f32;
        assert!((mean(&out) - mean(&v)).abs() < 0.005);
    }

    #[test]
    fn denoise_smooths_grain_and_keeps_the_star() {
        let (w, h) = (100, 80);
        let v = block(w, h);
        let out = run(Detail { denoise: 1.0, ..Default::default() }, &v, w, h, 1.0);
        assert!(grain(&out, w) < 0.6 * grain(&v, w), "{} vs {}", grain(&out, w), grain(&v, w));
        assert!(out[(20 * w + 20) * 3] > 0.9 * v[(20 * w + 20) * 3], "the star stays bright");
        assert_eq!(run(Detail::default(), &v, w, h, 1.0), v, "no settings, no change");
    }

    fn grain(v: &[f32], w: usize) -> f32 {
        // spread over a flat patch (left half, away from the edge and the star)
        let mut xs = Vec::new();
        for y in 40..60 {
            for x in 5..40 {
                xs.push(v[(y * w + x) * 3]);
            }
        }
        let m = xs.iter().sum::<f32>() / xs.len() as f32;
        (xs.iter().map(|x| (x - m).powi(2)).sum::<f32>() / xs.len() as f32).sqrt()
    }

    #[test]
    fn local_contrast_leaves_no_halo_at_a_strong_edge() {
        // dark ground below bright sky, with gentle structure in the sky
        let (w, h) = (120, 120);
        let v: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let val = if y >= 70 { 0.005 } else { 0.3 + 0.03 * ((x as f32) / 8.0).sin() };
                [val; 3]
            })
            .collect();
        // 4 image pixels per block pixel: the large radius is 25 block pixels
        let out = run(Detail { clarity: 1.0, ..Default::default() }, &v, w, h, 4.0);
        let at = |o: &[f32], x: usize, y: usize| o[(y * w + x) * 3];
        // the sky just above the edge is not brightened much (no halo)
        assert!(at(&out, 60, 66) < at(&v, 60, 66) * 1.08, "{} vs {}", at(&out, 60, 66), at(&v, 60, 66));
        // the sky's own structure gains contrast
        let amp = |o: &[f32]| {
            (0..w).map(|x| at(o, x, 30)).fold(f32::MIN, f32::max)
                - (0..w).map(|x| at(o, x, 30)).fold(f32::MAX, f32::min)
        };
        assert!(amp(&out) > 1.15 * amp(&v), "{} vs {}", amp(&out), amp(&v));
    }

    fn run(d: Detail, v: &[f32], w: usize, h: usize, scale: f32) -> Vec<f32> {
        let coarse = Coarse::new(v, w, h, scale);
        let at = |k: usize| (((k % w) as f32 + 0.5) / w as f32, ((k / w) as f32 + 0.5) / h as f32);
        let f = fields(v, w, h, scale, &coarse, at);
        v.as_chunks::<3>().0.iter().enumerate().flat_map(|(k, c)| apply(&d, &f, k, *c)).collect()
    }

    #[test]
    fn soften_blurs_brightness_and_colour() {
        // a fine checker of two colours: soften pulls both toward their average
        let (w, h) = (40, 40);
        let v: Vec<f32> = (0..w * h)
            .flat_map(
                |i| if ((i % w) / 2 + (i / w) / 2) % 2 == 0 { [0.4f32, 0.1, 0.1] } else { [0.1, 0.1, 0.4] },
            )
            .collect();
        let spread = |s: f32| {
            let out = run(Detail { soften: s, ..Default::default() }, &v, w, h, 1.0);
            let px = |x: usize, y: usize| {
                let i = (y * w + x) * 3;
                [out[i], out[i + 1], out[i + 2]]
            };
            let (a, b) = (px(20, 20), px(22, 20));
            ((a[0] - b[0]).abs(), (a[2] - b[2]).abs())
        };
        let (plain, half, full) = (spread(0.0), spread(0.5), spread(1.0));
        assert!(plain.0 > 0.25, "{plain:?}");
        assert!(half.0 < plain.0 && full.0 < half.0 && full.0 < 0.08, "red: {plain:?} {half:?} {full:?}");
        assert!(full.1 < 0.08, "blue: {full:?}");
    }

    #[test]
    fn negative_sharpen_softens() {
        // a step edge: sharpening raises the contrast next to it, a negative value lowers it,
        // and −1 is the edge blurred at the fine scale
        let (w, h) = (40, 10);
        let v: Vec<f32> = (0..w * h).flat_map(|i| if i % w < 20 { [0.1f32; 3] } else { [0.4; 3] }).collect();
        let step = |s: f32| {
            let out = run(Detail { sharpen: s, ..Default::default() }, &v, w, h, 1.0);
            let at = |x: usize| out[(5 * w + x) * 3];
            at(20) - at(19)
        };
        let (plain, sharp, soft) = (step(0.0), step(1.0), step(-1.0));
        assert!(sharp > plain && soft < plain && soft > 0.0, "{soft} {plain} {sharp}");
    }

    #[test]
    fn sharpen_and_clarity_raise_contrast_at_edges() {
        let (w, h) = (100, 80);
        let v = block(w, h);
        let at = |o: &[f32], x: usize| o[(40 * w + x) * 3];
        let sharp = run(Detail { sharpen: 1.0, ..Default::default() }, &v, w, h, 1.0);
        assert!(grain(&sharp, w) > grain(&v, w), "fine detail up");
        let clear = run(Detail { clarity: 1.0, ..Default::default() }, &v, w, h, 1.0);
        assert!(at(&clear, 48) < at(&v, 48) && at(&clear, 52) > at(&v, 52), "the edge's sides pushed apart");
    }
}
