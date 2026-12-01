//! Stage 4: automatic sky mask of the reference frame. Port of `auto_sky_mask`,
//! `refine_branches`, `_large_bright` and `_water` in `reference/python/milky_way_stack.py`.
//!
//! Outline:
//! 1. Coarse sky at 1/4 scale: Otsu threshold on log brightness (stars median-filtered out),
//!    opened, kept where connected to the top edge; small dark specks inside filled.
//! 2. Edge refined at full resolution inside a 15 px band, again kept where top-connected.
//! 3. Branches: pixels much darker than the local sky background, near the ground, become
//!    ground; gaps in the canopy that are as bright as the local sky become sky, unless they
//!    belong to water or another large bright area.

use crate::blur::gaussian;
use crate::filters::{median5, otsu_u8, percentile_inplace};
use crate::image::Image;
use crate::label::{components, distance_l2_3};
use crate::morph::{Kernel, dilate, erode, open};
use crate::plane::{Mask, Plane};
use crate::resize;

/// Tunables of `refine_branches`, with the Python defaults.
#[derive(Clone, Debug)]
pub struct BranchParams {
    /// Darker than this fraction of the local sky = branch.
    pub ratio: f32,
    /// Branches only within this fraction of the image height above the ground.
    pub reach: f64,
    /// Canopy gaps at least this fraction of the local sky are sky.
    pub hole_ratio: f32,
    /// Largest canopy gap, as a fraction of the image area.
    pub hole_max_area: f64,
    /// Canopy gaps within this fraction of the image height of open sky.
    pub hole_reach: f64,
}

impl Default for BranchParams {
    fn default() -> Self {
        Self { ratio: 0.75, reach: 0.25, hole_ratio: 0.82, hole_max_area: 0.003, hole_reach: 0.05 }
    }
}

/// The final mask (`true` = sky) and intermediate results for diagnostics and parity checks.
pub struct SkyMask {
    pub sky: Mask,
    /// Top-connected sky after the full-resolution edge refinement, before branches.
    pub coarse: Mask,
    /// Branch pixels removed from the sky (before the final 3x3 dilation).
    pub dark: Mask,
    /// Canopy gaps added to the sky.
    pub holes: Mask,
    /// Otsu level on the 8-bit log image, and the linear threshold derived from it.
    pub otsu: u8,
    pub threshold: f64,
}

pub fn auto_sky_mask(img: &Image) -> SkyMask {
    auto_sky_mask_with(img, &BranchParams::default())
}

pub fn auto_sky_mask_with(img: &Image, params: &BranchParams) -> SkyMask {
    let (w, h) = (img.width, img.height);
    let s = 4;
    let (ws, hs) = (w / s, h / s);
    let g_full = grey(img);

    let g = resize::area(&g_full, ws, hs).map(|v| v.max(1e-5).ln());
    let g = median5p(&g);
    let mut tmp = g.data.clone();
    let lo = percentile_inplace(&mut tmp, 0.5);
    let hi = percentile_inplace(&mut tmp, 99.5);
    drop(tmp);
    let (lo32, hi32) = (lo as f32, hi as f32);
    let g8: Vec<u8> =
        g.data.iter().map(|&v| ((v - lo32) / (hi32 - lo32) * 255.0).clamp(0.0, 255.0) as u8).collect();
    let t = otsu_u8(&g8);
    let bright = Mask::from_vec(ws, hs, g8.iter().map(|&v| v > t).collect());
    let bright = open(&bright, &Kernel::rect(3, 3));
    let mut sky = components(&bright, 4).touching_top();

    // fill small dark specks inside the sky (bright stars' dark rings, noise), keep real gaps
    let inv = components(&sky.not(), 4);
    let mut fill = vec![false; inv.n];
    for (i, st) in inv.stats.iter().enumerate().skip(1) {
        fill[i] = st.area < 40 && st.top + st.height < hs;
    }
    sky = sky.or(&inv.select(&fill));

    // refine the edge at full resolution: per-pixel threshold inside a band around it
    let sky_full = resize::nearest(&sky, w, h);
    let k15 = Kernel::rect(15, 15);
    let band = dilate(&sky_full, &k15).and_not(&erode(&sky_full, &k15));
    let gf = median5p(&g_full);
    let thr = (lo + (hi - lo) * (t as f64 / 255.0)).exp();
    let refined = Mask::from_vec(
        w,
        h,
        (0..w * h).map(|i| if band.data[i] { gf.data[i] as f64 > thr } else { sky_full.data[i] }).collect(),
    );
    let coarse = components(&refined, 4).touching_top();

    let (sky, dark, holes) = refine_branches(&g_full, &gf, &coarse, params);
    SkyMask { sky, coarse, dark, holes, otsu: t, threshold: thr }
}

/// Channel mean, `img.mean(axis=2)` in float32.
pub fn grey(img: &Image) -> Plane<f32> {
    assert_eq!(img.channels, 3);
    let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
    let data = (0..img.pixels()).map(|i| (r[i] + g[i] + b[i]) / 3.0).collect();
    Plane::from_vec(img.width, img.height, data)
}

/// Port of `_large_bright`: pixels of `bright` in a large bright area (a lake, a lit
/// foreground), even when broken into pieces: pieces within `merge_px` of each other are
/// grouped, and groups holding more than `max_area` bright pixels are returned.
pub fn large_bright(bright: &Mask, max_area: f64, merge_px: usize) -> Mask {
    let (w, h) = (bright.width, bright.height);
    let s = 4;
    let bs = resize::area_mask(bright, w / s, h / s);
    let r = (merge_px / s).max(1);
    let merged = dilate(&bs, &Kernel::ellipse(2 * r + 1, 2 * r + 1));
    let cc = components(&merged, 8);
    if cc.n < 2 {
        return Mask::filled(w, h, false);
    }
    let mut sizes = vec![0f64; cc.n];
    for (&l, &b) in cc.labels.data.iter().zip(&bs.data) {
        if b {
            sizes[l as usize] += 1.0;
        }
    }
    let big: Vec<bool> =
        sizes.iter().enumerate().map(|(i, &sz)| i != 0 && sz * (s * s) as f64 > max_area).collect();
    let labf = resize::nearest(&cc.labels, w, h);
    labf.zip_map(bright, |l, b| big[l as usize] && b)
}

fn median5p(p: &Plane<f32>) -> Plane<f32> {
    Plane::from_vec(p.width, p.height, median5(&p.data, p.width, p.height))
}

/// Port of `refine_branches`. `g` is the channel mean, `gf` its 5x5 median. Returns
/// (sky, dark, holes).
pub fn refine_branches(g: &Plane<f32>, gf: &Plane<f32>, sky: &Mask, p: &BranchParams) -> (Mask, Mask, Mask) {
    let (w, h) = (sky.width, sky.height);
    let s = 8;
    let (ws, hs) = (w / s, h / s);
    let gs = resize::area(g, ws, hs);
    let ms = resize::area(&sky.to_f32(), ws, hs).map(|v| if v > 0.99 { 1.0f32 } else { 0.0 });
    let gs = median5p(&gs);
    let sig = ((w / s / 40).max(3)) as f64;
    let gm = gs.zip_map(&ms, |a, b| a * b);
    let num = gaussian(&gm, sig);
    let mut den = gaussian(&ms, sig);
    let mut bg = num.zip_map(&den, |n, d| n / d.max(1e-4));
    // extend into the ground by repeated wider blurs where the estimate is unsupported
    for k in [3.0, 9.0, 27.0] {
        let num2 = gaussian(&gm, sig * k);
        let den2 = gaussian(&ms, sig * k);
        bg = Plane::from_vec(
            ws,
            hs,
            (0..ws * hs)
                .map(|i| if den.data[i] < 0.05 { num2.data[i] / den2.data[i].max(1e-6) } else { bg.data[i] })
                .collect(),
        );
        den = den.zip_map(&den2, f32::max);
    }
    let bg = resize::linear(&bg, w, h);

    let ratio_bg = bg.map(|b| p.ratio * b);
    let mut dark = gf.zip_map(&ratio_bg, |v, rb| v < rb);
    // only near the ground (trees reach up from it); dust lanes high in the Milky Way stay sky
    let ground = sky.not();
    let r = (p.reach * h as f64) as usize;
    let ks = 2 * (r / s) + 1;
    let near = dilate(&resize::nearest(&ground, ws, hs), &Kernel::ellipse(ks, ks));
    dark = dark.and(&resize::nearest(&near, w, h));
    // drop isolated specks (noise, dark-nebula pixels)
    let cc = components(&dark, 8);
    let keep: Vec<bool> = cc.stats.iter().enumerate().map(|(i, st)| i != 0 && st.area >= 40).collect();
    let dark = cc.select(&keep);

    // sky seen through gaps in the canopy: enclosed by branches, so not connected to the top,
    // but as bright as the local sky. Kept small and close to the open sky, so a lake or a lit
    // foreground below the skyline stays ground.
    let sky_now = sky.and_not(&dark);
    let hole_bg = bg.map(|b| p.hole_ratio * b);
    let bright = gf.zip_map(&hole_bg, |v, hb| v > hb).and_not(&sky_now);
    let bright = open(&bright, &Kernel::rect(2, 2));
    let cc = components(&bright, 8);
    let mut holes = Mask::filled(w, h, false);
    if cc.n > 1 {
        let dist = distance_l2_3(&sky_now.not());
        let mut mind = vec![f32::INFINITY; cc.n];
        for (&l, &d) in cc.labels.data.iter().zip(&dist.data) {
            if l != 0 && d < mind[l as usize] {
                mind[l as usize] = d;
            }
        }
        let max_area = p.hole_max_area * (h * w) as f64;
        let ok: Vec<bool> = (0..cc.n)
            .map(|i| {
                let a = cc.stats[i].area as f64;
                i != 0 && a >= 4.0 && a <= max_area && (mind[i] as f64) <= p.hole_reach * h as f64
            })
            .collect();
        let min_dist = (0.004 * h as f64).max(20.0);
        let water =
            large_bright(&bright, max_area, 24).or(&water(gf, &bg, &sky_now, max_area, 0.4, min_dist));
        holes = cc.select(&ok).and_not(&water);
    }
    let dark_grown = dilate(&dark, &Kernel::rect(3, 3)); // catch the soft edges of twigs
    (sky.or(&holes).and_not(&dark_grown), dark, holes)
}

/// Port of `_water`: a lake (or other large bright area) below the skyline, found at `frac`
/// of the local sky level; groups well below the skyline (> `min_dist` px) that are large are
/// water, and so is every moderately bright patch connected to them.
pub fn water(
    level: &Plane<f32>,
    bg: &Plane<f32>,
    sky: &Mask,
    max_area: f64,
    frac: f32,
    min_dist: f64,
) -> Mask {
    let weak = level.zip_map(&bg.map(|b| frac * b), |v, fb| v > fb).and_not(sky);
    let dist = distance_l2_3(&sky.not());
    let far = weak.zip_map(&dist, |a, d| a && d as f64 > min_dist);
    let seed = large_bright(&far, max_area, 24);
    if !seed.any() {
        return seed;
    }
    let cc = components(&weak, 8);
    let mut keep = vec![false; cc.n];
    for (&l, &s) in cc.labels.data.iter().zip(&seed.data) {
        if s && l != 0 {
            keep[l as usize] = true;
        }
    }
    cc.select(&keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sky_tree_gap_and_not_lake() {
        let (img, truth) = scene();
        let m = auto_sky_mask(&img);
        let wrong = m.sky.zip_map(&truth, |a, b| a != b).count();
        // allow a thin disagreement along edges (rounding of the refined boundary)
        assert!(wrong < truth.len() / 100, "wrong {wrong} of {}", truth.len());
        let (w, _) = (img.width, img.height);
        assert!(m.sky.get(100, 120), "canopy gap is sky");
        assert!(!m.sky.get(100, 160), "crown is ground");
        assert!(!m.sky.get(350, 270), "lake is ground");
        assert!(m.sky.get(w - 5, 5), "open sky");
    }

    /// A synthetic nightscape: bright sky with a gradient and stars above a dark, hilly
    /// ground, a tree with a gap in its canopy, and a lake reflecting the sky.
    fn scene() -> (Image, Mask) {
        let (w, h) = (480, 320);
        let mut img = Image::new(w, h, 3);
        let mut truth = Mask::filled(w, h, false);
        let horizon = |x: usize| 200 + ((x as f32 / 40.0).sin() * 12.0) as usize;
        let mut seed = 99u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 * 0.002;
                let sky = y < horizon(x);
                // tree trunk and crown, with a gap
                let in_crown = (x as f32 - 100.0).powi(2) / 900.0 + (y as f32 - 150.0).powi(2) / 1600.0 < 1.0;
                // within hole_reach (5% of the height) of the open sky above the crown
                let in_gap = (x as f32 - 100.0).powi(2) + (y as f32 - 120.0).powi(2) < 25.0;
                let trunk = (97..103).contains(&x) && y >= 150;
                let is_sky = sky && !((in_crown && !in_gap) || trunk);
                let lake = !sky && (240..300).contains(&y) && (250..450).contains(&x);
                let v = if is_sky {
                    0.10 + 0.05 * (1.0 - y as f32 / h as f32)
                } else if lake {
                    0.06
                } else {
                    0.01
                };
                for c in 0..3 {
                    img.plane_mut(c)[y * w + x] = v + noise;
                }
                truth.set(x, y, is_sky);
            }
        }
        // stars
        for k in 0..60 {
            let (x, y) = ((k * 97) % w, (k * 53) % 180);
            for c in 0..3 {
                img.plane_mut(c)[y * w + x] = 0.8;
            }
        }
        (img, truth)
    }
}
