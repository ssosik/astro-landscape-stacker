//! Automatic regions of a stacked image (milestone M3): a horizon band above the skyline, trees
//! standing against the sky, and water found by its reflection. All return soft masks in
//! [0, 1] at full resolution.

use rayon::prelude::*;

use crate::blur::{gaussian, separable};
use crate::image::Image;
use crate::label::components;
use crate::morph::{Kernel, dilate, erode, open};
use crate::plane::{Mask, Plane};
use crate::resize::{area, area_by, linear};

/// How far from water each measure may be before it counts against a pixel: its colour
/// against the mirrored point's (sum of chromaticity differences), its texture (mean
/// horizontal gradient of the log luminance at half resolution: leaves and grass are
/// textured, water is smooth), and its log luminance against the mirrored point's (after the
/// reflection's typical darkening). Measured on batch03b: water scores below about 1.7,
/// foliage, rocks and bushes from 2.5 up.
const COLOUR_SCALE: f32 = 0.05;
const GROW_SCORE: f32 = 3.0;
const LUMINANCE_SCALE: f32 = 0.6;

/// The width the water mask is worked out at (at least 2 image pixels per mask pixel).
const MASK_WIDTH: usize = 900;

/// Below this mirror score there is no reliable reflection.
pub const MIN_WATER_SCORE: f32 = 0.2;
/// Score below which a pixel mirrors (a seed of water), and the looser score for pixels joined
/// to water found that way.
const MIRROR_SCORE: f32 = 2.2;
/// Texture below which a pixel is smooth enough to be rippled water next to water.
const SMOOTH_TEXTURE: f32 = 0.005;
const TEXTURE_SCALE: f32 = 0.015;

/// The working width of the water search.
const WORK_WIDTH: usize = 450;

/// Water found by [`water`].
pub struct Water {
    pub mask: Plane<f32>,
    /// How well the image mirrors about the waterline (normalised anti-correlation of
    /// vertical gradients; a still lake scores 0.3 to 0.6).
    pub score: f32,
    /// The waterline in full-resolution pixels: `y = y0 + tilt * (x - width / 2)`.
    pub y0: f64,
    pub tilt: f64,
}

/// Box (mean) filter of odd width `n` (reflect-101 borders).
fn boxf(p: &Plane<f32>, n: usize) -> Plane<f32> {
    let k = vec![1.0 / n as f32; n];
    separable(p, &k, &k)
}

/// Set the unset areas that don't touch the border.
fn fill_holes(m: &Mask) -> Mask {
    let (w, h) = (m.width, m.height);
    let cc = components(&m.not(), 4);
    let mut outside = vec![false; cc.n];
    for (i, &lab) in cc.labels.data.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        if lab != 0 && (x == 0 || y == 0 || x == w - 1 || y == h - 1) {
            outside[lab as usize] = true;
        }
    }
    Mask::from_vec(
        w,
        h,
        cc.labels.data.iter().zip(&m.data).map(|(&lab, &s)| s || !outside[lab as usize]).collect(),
    )
}

/// The sky part near the horizon, fading out with height: full strength at the horizon line
/// and zero at `height_frac` of the image height above it, times the sky matte. The horizon
/// line is a smooth curve fitted to the skyline that ignores what sticks up above it (trees,
/// peaks), so the band is the twilight glow, not a halo around the trees.
pub fn horizon_band(matte: &Plane<f32>, height_frac: f32) -> Plane<f32> {
    let (w, h) = (matte.width, matte.height);
    let line = horizon_line(matte);
    let span = (height_frac * h as f32).max(1.0);
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let t = ((line[x] - y as f32) / span).clamp(0.0, 1.0);
            let ramp = 1.0 - t * t * (3.0 - 2.0 * t); // smoothstep down
            *o = ramp * matte.data[y * w + x];
        }
    });
    Plane::from_vec(w, h, out)
}

/// The horizon line, per column: a quadratic fitted to the skyline (first ground row of each
/// column) by reweighted least squares that drops columns well above the fit.
pub fn horizon_line(matte: &Plane<f32>) -> Vec<f32> {
    let (w, h) = (matte.width, matte.height);
    let top: Vec<f64> = (0..w)
        .into_par_iter()
        .map(|x| (0..h).find(|&y| matte.data[y * w + x] < 0.5).unwrap_or(h) as f64)
        .collect();
    let u = |x: usize| (x as f64 - w as f64 / 2.0) / w as f64;
    let pts: Vec<(f64, f64)> = (0..w).filter(|&x| top[x] < h as f64).map(|x| (u(x), top[x])).collect();
    if pts.len() < 3 {
        return vec![h as f32; w];
    }
    let tau = 0.02 * h as f64;
    let mut coef = [h as f64, 0.0, 0.0];
    let mut wts = vec![1.0f64; pts.len()];
    for _ in 0..12 {
        // weighted normal equations for y = a + b u + c u^2
        let mut ata = [[0f64; 3]; 3];
        let mut atb = [0f64; 3];
        for (&(x, y), &wt) in pts.iter().zip(&wts) {
            let row = [1.0, x, x * x];
            for i in 0..3 {
                atb[i] += wt * row[i] * y;
                for j in 0..3 {
                    ata[i][j] += wt * row[i] * row[j];
                }
            }
        }
        let Some(inv) = crate::linalg::inv3(&ata) else { break };
        coef = std::array::from_fn(|i| (0..3).map(|j| inv[i][j] * atb[j]).sum());
        let fit = |x: f64| coef[0] + coef[1] * x + coef[2] * x * x;
        for (wt, &(x, y)) in wts.iter_mut().zip(&pts) {
            let r = y - fit(x); // < 0: above the line
            *wt = if r >= -tau { 1.0 } else { (-(r / tau).powi(2)).exp().max(1e-4) };
        }
    }
    (0..w).map(|x| (coef[0] + coef[1] * u(x) + coef[2] * u(x) * u(x)) as f32).collect()
}

/// The best mirror line `y = y0 + tilt * (x - w/2)` of the log luminance `l`: the normalised
/// anti-correlation of vertical gradients at equal distances above and below it. Only lines in
/// the ground (below the median skyline) with at least a tenth of the height below them count.
fn mirror_axis(l: &Plane<f32>, m: &Plane<f32>) -> Option<(f32, f64, f64)> {
    let (w, h) = (l.width, l.height);
    let ls = gaussian(l, 1.0);
    let mut gy = vec![0f32; w * h];
    for y in 1..h - 1 {
        for x in 0..w {
            gy[y * w + x] = (ls.data[(y + 1) * w + x] - ls.data[(y - 1) * w + x]) / 2.0;
        }
    }
    let mut tops: Vec<f32> =
        (0..w).map(|x| (0..h).find(|&y| m.data[y * w + x] < 0.5).unwrap_or(h) as f32).collect();
    let start = crate::filters::median_inplace(&mut tops) as usize;
    let span = (h as f64 * 0.25) as isize;
    let need = (h as f64 * 0.1) as isize;
    let cx = w as f64 / 2.0;
    let tilts: Vec<f64> = (-15..=15).map(|k| k as f64 / 100.0).collect();
    let best = tilts
        .par_iter()
        .flat_map_iter(|&t| {
            let gy = &gy;
            (start..h.saturating_sub(4)).filter_map(move |y0| {
                let yw: Vec<isize> =
                    (0..w).map(|x| (y0 as f64 + t * (x as f64 - cx)).round() as isize).collect();
                if yw.iter().max()? + need >= h as isize {
                    return None;
                }
                let (mut num, mut a2, mut b2) = (0f64, 0f64, 0f64);
                for (x, &c) in yw.iter().enumerate() {
                    for d in 2..span {
                        let (ya, yb) = (c - d, c + d);
                        if ya < 0 || yb >= h as isize {
                            break;
                        }
                        let ga = gy[ya as usize * w + x] as f64;
                        let gb = gy[yb as usize * w + x] as f64;
                        num += ga * gb;
                        a2 += ga * ga;
                        b2 += gb * gb;
                    }
                }
                let s = -num / (a2 * b2 + 1e-24).sqrt();
                Some((s as f32, t, y0 as f64))
            })
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    (best.0 >= MIN_WATER_SCORE).then_some(best)
}

/// The far skyline, per column: where the sky ends going down, seen through the gaps of
/// anything standing in front of it. Each column's lowest sky pixel, then a high percentile of
/// those over a window of 3% of the width on each side (a column a tree covers to the bottom
/// takes its neighbours' sky), smoothed. Columns with no sky near them take the fitted
/// [`horizon_line`].
pub fn skyline(matte: &Plane<f32>) -> Vec<f32> {
    let (w, h) = (matte.width, matte.height);
    let low: Vec<Option<f32>> = (0..w)
        .into_par_iter()
        .map(|x| (0..h).rev().find(|&y| matte.data[y * w + x] >= 0.5).map(|y| y as f32))
        .collect();
    let k = ((0.03 * w as f32) as usize).max(1);
    let fit = horizon_line(matte);
    let raw: Vec<f32> = (0..w)
        .into_par_iter()
        .map(|x| {
            let mut seg: Vec<f32> =
                low[x.saturating_sub(k)..(x + k + 1).min(w)].iter().flatten().copied().collect();
            if seg.is_empty() {
                return fit[x];
            }
            let i = ((seg.len() - 1) as f32 * 0.9).round() as usize;
            *seg.select_nth_unstable_by(i, f32::total_cmp).1
        })
        .collect();
    // a box filter of half the window (clamped at the ends)
    let r = (k / 4).max(1);
    (0..w)
        .map(|x| {
            let (a, b) = (x.saturating_sub(r), (x + r + 1).min(w));
            raw[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect()
}

/// Trees standing against the sky: the ground (`1 - matte`) above the skyline, fading out over
/// `ramp_frac` of the image height below it, so the change to the ground below happens inside
/// the dark mass of the trees rather than at their edge against the sky. A tree's soft,
/// wind-blurred edge against the sky then belongs to one region, which can be edited like the
/// sky (silhouettes stay dark) instead of being split between the sky's and the ground's
/// settings (a pale band around every branch).
pub fn trees(matte: &Plane<f32>, ramp_frac: f32) -> Plane<f32> {
    let (w, h) = (matte.width, matte.height);
    let line = skyline(matte);
    let span = (ramp_frac * h as f32).max(1.0);
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let t = ((y as f32 - line[x]) / span).clamp(0.0, 1.0);
            let ramp = 1.0 - t * t * (3.0 - 2.0 * t); // smoothstep down below the skyline
            *o = ramp * (1.0 - matte.data[y * w + x]).clamp(0.0, 1.0);
        }
    });
    Plane::from_vec(w, h, out)
}

/// Water below the skyline, found by its reflection: the waterline is the (slightly tilted)
/// line about which the image mirrors best; water is what mirrors the scene above it, plus the
/// horizontally smooth areas connected to that (rippled water near the far shore). `None` when
/// nothing mirrors well enough.
pub fn water(img: &Image, matte: &Plane<f32>) -> Option<Water> {
    let (w, h) = (img.width, img.height);
    let f = (w / WORK_WIDTH).max(1);
    let (sw, sh) = (w / f, h / f);
    let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
    let lum = area_by(w, h, sw, sh, |i| 0.2126 * r[i] + 0.7152 * g[i] + 0.0722 * b[i]);
    let l = lum.map(|v| v.max(1e-4).ln());
    let m = area(matte, sw, sh);

    let (score, tilt, y0) = mirror_axis(&l, &m)?;
    let y0 = (y0 + 0.5) * f as f64 - 0.5;
    let fm = (w / MASK_WIDTH).max(2);
    let wm = water_mask(img, matte, fm, tilt, y0);
    if !wm.any() {
        return None;
    }
    // soft edge, back to full size, never in the sky
    let soft = gaussian(&wm.to_f32(), 1.0);
    let full = linear(&soft, w, h);
    let mask = full.zip_map(matte, |v, s| (v * (1.0 - s)).clamp(0.0, 1.0));
    Some(Water { mask, score, y0, tilt })
}

/// The water mask, at `fm` image pixels per mask pixel, for the waterline `y = y0 + tilt *
/// (x - width / 2)` (image pixels).
fn water_mask(img: &Image, matte: &Plane<f32>, fm: usize, tilt: f64, y0: f64) -> Mask {
    let (iw, ih) = (img.width, img.height);
    let (w, h) = (iw / fm, ih / fm);
    let (pr, pg, pb) = (img.plane(0), img.plane(1), img.plane(2));
    let rgb: [Plane<f32>; 3] = [pr, pg, pb].map(|p| area_by(iw, ih, w, h, |i| p[i]));
    let m = area(matte, w, h);
    let lum = Plane::from_vec(
        w,
        h,
        (0..w * h)
            .map(|i| 0.2126 * rgb[0].data[i] + 0.7152 * rgb[1].data[i] + 0.0722 * rgb[2].data[i])
            .collect(),
    );
    let ls = gaussian(&lum.map(|v| v.max(1e-4).ln()), 1.0);
    let chrom: Vec<[f32; 3]> = (0..w * h)
        .map(|i| {
            let c = [rgb[0].data[i], rgb[1].data[i], rgb[2].data[i]];
            let s = (c[0] + c[1] + c[2]).max(1e-6);
            c.map(|v| v / s)
        })
        .collect();
    let (cx, y0m) = (w as f64 / 2.0, (y0 + 0.5) / fm as f64 - 0.5);
    let line = |x: usize| y0m + tilt * (x as f64 - cx);

    // against the mirrored point
    let n = w * h;
    let (mut below, mut ldiff, mut cdiff) = (vec![false; n], vec![0f32; n], vec![0f32; n]);
    let mut near = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let yw = line(x);
            let p = 2.0 * yw - y as f64;
            if (y as f64) <= yw || p < 0.0 {
                continue;
            }
            let (p0, fr) = (p.floor() as usize, (p - p.floor()) as f32);
            let (a, b) = (p0.min(h - 1) * w + x, (p0 + 1).min(h - 1) * w + x);
            let i = y * w + x;
            below[i] = true;
            ldiff[i] = ls.data[i] - (ls.data[a] * (1.0 - fr) + ls.data[b] * fr);
            cdiff[i] =
                (0..3).map(|c| (chrom[i][c] - (chrom[a][c] * (1.0 - fr) + chrom[b][c] * fr)).abs()).sum();
            if (y as f64) < yw + h as f64 * 0.15 {
                near.push(ldiff[i]);
            }
        }
    }
    if near.is_empty() {
        return Mask::filled(w, h, false);
    }
    let k = crate::filters::median_inplace(&mut near);

    // texture at half resolution, averaged down to the mask
    let (tw, th) = (iw / 2, ih / 2);
    let lf = gaussian(
        &area_by(iw, ih, tw, th, |i| 0.2126 * pr[i] + 0.7152 * pg[i] + 0.0722 * pb[i])
            .map(|v| v.max(1e-4).ln()),
        1.0,
    );
    let mut gx = vec![0f32; tw * th];
    gx.par_chunks_mut(tw).enumerate().for_each(|(y, row)| {
        for x in 1..tw.saturating_sub(1) {
            row[x] = (lf.data[y * tw + x + 1] - lf.data[y * tw + x - 1]).abs() / 2.0;
        }
    });
    let tex = area(&Plane::from_vec(tw, th, gx), w, h);

    // each measure averaged over the water side of a 5x5 window
    let bf = Plane::from_vec(w, h, below.iter().map(|&b| b as u8 as f32).collect());
    let nb = boxf(&bf, 5);
    let local = |v: &dyn Fn(usize) -> f32| {
        let p = Plane::from_vec(w, h, (0..n).map(|i| if below[i] { v(i) } else { 0.0 }).collect());
        let s = boxf(&p, 5);
        Plane::from_vec(w, h, (0..n).map(|i| s.data[i] / nb.data[i].max(1e-3)).collect())
    };
    let (c5, t5, l5) = (local(&|i| cdiff[i]), local(&|i| tex.data[i]), local(&|i| (ldiff[i] - k).abs()));
    let score: Vec<f32> = (0..n)
        .map(|i| c5.data[i] / COLOUR_SCALE + t5.data[i] / TEXTURE_SCALE + l5.data[i] / LUMINANCE_SCALE)
        .collect();
    let ground = |i: usize| below[i] && m.data[i] < 0.5;
    let pick = |f: &dyn Fn(usize) -> bool| Mask::from_vec(w, h, (0..n).map(|i| ground(i) && f(i)).collect());
    let mirror = pick(&|i| score[i] < MIRROR_SCORE);
    let smooth = pick(&|i| t5.data[i] < SMOOTH_TEXTURE);

    // areas with enough mirroring pixels
    let k3 = Kernel::rect(3, 3);
    let cc = components(&open(&mirror.or(&smooth), &k3), 8);
    let mut seeds = vec![0usize; cc.n];
    for (&lab, &s) in cc.labels.data.iter().zip(&mirror.data) {
        if s && lab != 0 {
            seeds[lab as usize] += 1;
        }
    }
    let min = (0.002 * n as f64) as usize;
    let keep: Vec<bool> = seeds.iter().map(|&c| c > min).collect();
    let water = cc.select(&keep);

    // grown into the looser pixels joined to it (the edges of reflections, ripples)
    let loose = pick(&|i| score[i] < GROW_SCORE || t5.data[i] < 1.6 * SMOOTH_TEXTURE);
    let cc = components(&loose.or(&water), 8);
    let mut joined = vec![false; cc.n];
    for (&lab, &s) in cc.labels.data.iter().zip(&water.data) {
        if s && lab != 0 {
            joined[lab as usize] = true;
        }
    }
    let water = open(&cc.select(&joined), &k3);
    let k7 = Kernel::rect(7, 7);
    fill_holes(&erode(&dilate(&water, &k7), &k7))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_across_the_waterline_is_not_water() {
        // a tree at the left reaching from above the waterline to the bottom: below it, its
        // leaves are as much darker than the part above as the lake's reflection is (so it
        // mirrors in brightness), but green and finely textured where the part above is grey
        let (mut img, mut matte, shore) = scene();
        let (w, h) = (img.width, img.height);
        let mut seed = 11u32;
        for y in 150..h {
            for x in 0..150 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                let px: [f32; 3] = if y < shore {
                    [0.01; 3]
                } else {
                    [0.6f32, 1.4, 0.7].map(|k| 0.006 * k * (1.0 + 0.6 * noise))
                };
                for (c, v) in px.into_iter().enumerate() {
                    img.plane_mut(c)[y * w + x] = v;
                }
                matte.data[y * w + x] = 0.0;
            }
        }
        let wt = water(&img, &matte).expect("a lake");
        let at = |x: usize, y: usize| wt.mask.data[y * w + x];
        assert!(at(450, 420) > 0.9, "the lake");
        for (x, y) in [(40, 400), (80, 480), (60, 360)] {
            assert!(at(x, y) < 0.1, "the tree at ({x}, {y}): {}", at(x, y));
        }
    }

    #[test]
    fn band_fades_above_the_skyline() {
        let (w, h) = (300, 200);
        let matte = Plane::from_vec(w, h, (0..w * h).map(|i| if i / w < 150 { 1.0 } else { 0.0 }).collect());
        let b = horizon_band(&matte, 0.25); // fades over 50 rows
        let at = |y: usize| b.data[y * w + 100];
        assert!((at(149) - 1.0).abs() < 0.01);
        assert!((at(125) - 0.5).abs() < 0.05);
        assert_eq!(at(99), 0.0);
        assert_eq!(at(170), 0.0, "never in the ground");
    }

    #[test]
    fn finds_the_lake() {
        let (img, matte, shore) = scene();
        let wt = water(&img, &matte).expect("a lake");
        assert!((wt.y0 - shore as f64).abs() < 6.0, "waterline {} vs {shore}", wt.y0);
        assert!(wt.tilt.abs() < 0.015, "tilt {}", wt.tilt);
        assert!(wt.score > 0.3, "score {}", wt.score);
        let at = |x: usize, y: usize| wt.mask.data[y * img.width + x];
        assert!(at(450, 420) > 0.9, "middle of the lake");
        assert!(at(100, 500) > 0.9);
        assert!(at(450, 100) == 0.0, "sky");
        assert!(at(450, 590) < 0.1, "bushes");
    }

    #[test]
    fn horizon_line_ignores_a_tree() {
        let (w, h) = (400, 300);
        // skyline at row 200, with a tree reaching row 20 over x 30..90
        let sky = |x: usize, y: usize| if (30..90).contains(&x) { y < 20 } else { y < 200 };
        let matte = Plane::from_vec(w, h, (0..w * h).map(|i| sky(i % w, i / w) as u8 as f32).collect());
        let line = horizon_line(&matte);
        for x in [0, 60, 200, 399] {
            assert!((line[x] - 200.0).abs() < 2.0, "x {x}: {}", line[x]);
        }
    }

    #[test]
    fn no_water_without_a_reflection() {
        let (mut img, matte, _) = scene();
        let w = img.width;
        for c in 0..3 {
            let p = img.plane_mut(c);
            for y in 330..600 {
                for x in 0..w {
                    p[y * w + x] = 0.004 + 0.001 * ((x * 7 + y * 13) % 5) as f32;
                }
            }
        }
        assert!(water(&img, &matte).is_none());
    }

    /// Sky with a gradient over a treeline with bumps, and below it a lake mirroring the
    /// treeline and sky (darkened), then a textured near shore at the bottom.
    fn scene() -> (Image, Plane<f32>, usize) {
        let (w, h) = (900, 600);
        let shore = 330usize; // the waterline
        let tree = |x: usize| 260.0 + 25.0 * ((x as f32 / 37.0).sin() + 0.5 * (x as f32 / 11.0).sin());
        let mut img = Image::new(w, h, 3);
        let mut matte = vec![0f32; w * h];
        let mut seed = 7u32;
        let sky = |y: usize| 0.05 + 0.10 * y as f32 / h as f32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32;
                let v = if (y as f32) < tree(x) {
                    matte[y * w + x] = 1.0;
                    sky(y)
                } else if y < shore {
                    0.004
                } else if y < 540 {
                    // mirror of the point above the waterline, darker
                    let p = 2 * shore - y;
                    let above = if (p as f32) < tree(x) { sky(p) } else { 0.004 };
                    0.6 * above
                } else {
                    // bushes: texture at the scale of leaves (8 px blocks)
                    let hsh =
                        ((x / 8) as u32).wrapping_mul(73856093) ^ ((y / 8) as u32).wrapping_mul(19349663);
                    0.002 + 0.02 * (hsh % 97) as f32 / 97.0
                };
                for c in 0..3 {
                    img.plane_mut(c)[y * w + x] = v * (1.0 + 0.02 * noise);
                }
            }
        }
        (img, Plane::from_vec(w, h, matte), shore)
    }

    #[test]
    fn trees_are_the_ground_above_the_skyline() {
        let (w, h) = (400, 300);
        // skyline at row 200, with a tree over x 30..90 reaching row 20; the sky shows between
        // its branches and under them down to the skyline, except at its trunk (x 55..65)
        let sky = |x: usize, y: usize| {
            if (30..90).contains(&x) {
                y < 20 || (!(55..65).contains(&x) && y < 200 && (y % 20 < 6 || y >= 190))
            } else {
                y < 200
            }
        };
        let matte = Plane::from_vec(w, h, (0..w * h).map(|i| sky(i % w, i / w) as u8 as f32).collect());
        let line = skyline(&matte);
        for x in [0, 60, 200, 399] {
            assert!((line[x] - 199.0).abs() < 2.0, "x {x}: {}", line[x]);
        }
        let t = trees(&matte, 0.1); // fades out over 30 rows below the skyline
        let at = |x: usize, y: usize| t.data[y * w + x];
        assert_eq!(at(60, 100), 1.0, "the trunk well above the skyline");
        assert_eq!(at(40, 30), 1.0, "a branch");
        assert_eq!(at(40, 2), 0.0, "sky between branches");
        assert!((at(200, 214) - 0.5).abs() < 0.06, "half way down the ramp: {}", at(200, 214));
        assert_eq!(at(200, 250), 0.0, "deep in the ground");
        assert_eq!(at(200, 100), 0.0, "sky");
    }
}
