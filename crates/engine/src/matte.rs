//! Stage 12: the soft matte (per-pixel sky fraction) from a luminance key on the stacked
//! ground. Port of `soft_matte`, `_local_level` and `_extend` in
//! `reference/python/milky_way_stack.py`; the guards and their reasons are in SKILL.md
//! ("Guards added for batch03b").

use crate::blur::gaussian;
use crate::filters::{median3, median5, percentile_inplace};
use crate::image::Image;
use crate::label::{components, distance_l2_3};
use crate::mask::{large_bright, water};
use crate::morph::{Kernel, dilate, erode};
use crate::plane::{Mask, Plane};
use crate::resize;

/// Normalised smoothing of `gs` over mask `ms` (0/1), continued into unmasked areas at growing
/// scales (3, 9, 27, 81 x `sig`); each coarser scale blends in smoothly (smoothstep of the
/// support) where the finer one runs out, so the continuation has no visible steps.
pub fn extend(gs: &Plane<f32>, ms: &Plane<f32>, sig: f64) -> Plane<f32> {
    let gm = gs.zip_map(ms, |a, b| a * b);
    let num = gaussian(&gm, sig);
    let mut den = gaussian(ms, sig);
    let mut lv = num.zip_map(&den, |n, d| n / d.max(1e-6));
    for k in [3.0, 9.0, 27.0, 81.0] {
        let num2 = gaussian(&gm, sig * k);
        let den2 = gaussian(ms, sig * k);
        let coarse = num2.zip_map(&den2, |n, d| n / d.max(1e-6));
        let t = den.map(|d| {
            let t = (d / 0.1).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        });
        lv = Plane::from_vec(
            lv.width,
            lv.height,
            (0..lv.len()).map(|i| t.data[i] * lv.data[i] + (1.0 - t.data[i]) * coarse.data[i]).collect(),
        );
        den = den.zip_map(&den2, f32::max);
    }
    lv
}

/// Smooth map of `g`'s level, estimated only from pixels in `mask` and extended everywhere,
/// computed at 1/s scale. `sig_px`: smoothing scale in full-resolution px (default about
/// 1/40 of the width).
pub fn local_level(g: &Plane<f32>, mask: &Mask, s: usize, sig_px: Option<f64>) -> Plane<f32> {
    local_level_by(g.width, g.height, |i| g.data[i], mask, s, sig_px)
}

/// `local_level` of a `w x h` plane read through `get(index)` (no full-size copy).
pub fn local_level_by(
    w: usize,
    h: usize,
    get: impl Fn(usize) -> f32 + Sync,
    mask: &Mask,
    s: usize,
    sig_px: Option<f64>,
) -> Plane<f32> {
    let (ws, hs) = (w / s, h / s);
    let gs = resize::area_by(w, h, ws, hs, get);
    let ms = resize::area_by(w, h, ws, hs, |i| if mask.data[i] { 1.0 } else { 0.0 })
        .map(|v| if v > 0.99 { 1.0f32 } else { 0.0 });
    let gs = Plane::from_vec(ws, hs, median5(&gs.data, ws, hs));
    let sig = match sig_px {
        None => ((w / s / 40).max(3)) as f64,
        Some(p) => (p / s as f64).max(1.0),
    };
    resize::linear(&extend(&gs, &ms, sig), w, h)
}

/// Per-channel `local_level` (Python `_fill`).
pub fn fill(img: &Image, valid: &Mask, s: usize, sig_px: Option<f64>) -> Image {
    fill_by(img, valid, s, sig_px, |_, v| v)
}

/// `fill` of `min(img, cap)` per channel, without a capped copy of the image.
pub fn fill_capped(img: &Image, cap: [f32; 3], valid: &Mask, s: usize, sig_px: Option<f64>) -> Image {
    fill_by(img, valid, s, sig_px, |c, v| v.min(cap[c]))
}

fn fill_by(
    img: &Image,
    valid: &Mask,
    s: usize,
    sig_px: Option<f64>,
    f: impl Fn(usize, f32) -> f32 + Sync,
) -> Image {
    use rayon::prelude::*;
    let (w, h) = (img.width, img.height);
    let mut out = Image::new(w, h, 3);
    out.data.par_chunks_mut(w * h).enumerate().for_each(|(c, dst)| {
        let p = img.plane(c);
        dst.copy_from_slice(&local_level_by(w, h, |i| f(c, p[i]), valid, s, sig_px).data);
    });
    out
}

fn percentile_of(values: impl Iterator<Item = f32>, q: f64) -> f64 {
    let mut v: Vec<f32> = values.collect();
    percentile_inplace(&mut v, q)
}

/// Tunables of `soft_matte`, with the Python defaults.
#[derive(Clone, Debug)]
pub struct MatteParams {
    pub full_sky: f32,
    pub edge_px: usize,
    pub hole_reach: f64,
    pub hole_max_area: f64,
    pub reach: f64,
    pub crown_reach: f64,
}

impl Default for MatteParams {
    fn default() -> Self {
        Self {
            full_sky: 1.0,
            edge_px: 6,
            hole_reach: 0.08,
            hole_max_area: 0.003,
            reach: 0.25,
            crown_reach: 0.08,
        }
    }
}

/// Per-pixel sky fraction (0..1) for compositing, from a luminance key on the ground-aligned
/// stack: a silhouette against the sky mixes linearly, so with the local sky level (from sky
/// pixels) and the dark tree level (canopy just below the skyline), `a = (g - tree) / (sky -
/// tree)`. The key is used only along the binary skyline (within `edge_px`), in small bright
/// gaps in the canopy, and faintly on tree crowns near the skyline; elsewhere the binary mask
/// decides, so a lake or lit foreground below the skyline stays ground.
pub fn soft_matte(ground_img: &Image, sky: &Mask, p: &MatteParams) -> Plane<f32> {
    let (w, h) = (sky.width, sky.height);
    let (r, gch, b) = (ground_img.plane(0), ground_img.plane(1), ground_img.plane(2));
    let g: Vec<f32> = (0..w * h).map(|i| (r[i] + gch[i] + b[i]) / 3.0).collect();
    let g = Plane::from_vec(w, h, median3(&g, w, h));
    let sky_core = erode(sky, &Kernel::rect(5, 5));
    let bg = local_level(&g, &sky_core, 8, None);
    let dist_from_sky = distance_l2_3(&sky.not());
    let hf = h as f64;
    let canopy = Mask::from_vec(
        w,
        h,
        (0..w * h)
            .map(|i| {
                !sky.data[i] && dist_from_sky.data[i] > 4.0 && (dist_from_sky.data[i] as f64) < 0.03 * hf
            })
            .collect(),
    );
    let canopy_idx: Vec<usize> = (0..w * h).filter(|&i| canopy.data[i]).collect();
    let tree =
        if canopy_idx.is_empty() { 0.0 } else { percentile_of(canopy_idx.iter().map(|&i| g.data[i]), 30.0) };
    let tree32 = tree as f32;
    let mut key: Vec<f32> = (0..w * h)
        .map(|i| ((g.data[i] - tree32) / (p.full_sky * bg.data[i] - tree32).max(1e-6)).clamp(0.0, 1.0))
        .collect();

    // large bright areas below the skyline (a lake, lit ground) are ground, never sky
    let max_area = p.hole_max_area * hf * w as f64;
    let min_dist = (0.008 * hf).max(20.0);
    let bright_far = Mask::from_vec(
        w,
        h,
        (0..w * h).map(|i| key[i] > 0.3 && dist_from_sky.data[i] as f64 > min_dist).collect(),
    );
    let water_m = large_bright(&bright_far, max_area, 24).or(&water(&g, &bg, sky, max_area, 0.4, min_dist));
    let water_m = dilate(&water_m, &Kernel::rect(9, 9)).and_not(sky);

    // colour check: sky mixed into dark needles raises every channel by the same fraction of the
    // way to the sky colour; lit foliage or a warm-lit trunk doesn't
    if !canopy_idx.is_empty() {
        let ac: Vec<Vec<f32>> = (0..3)
            .map(|c| {
                let gc = Plane::from_vec(w, h, median5(ground_img.plane(c), w, h));
                let bc = local_level(&gc, &sky_core, 8, None);
                let pc = percentile_of(canopy_idx.iter().map(|&i| gc.data[i]), 30.0) as f32;
                (0..w * h)
                    .map(|i| {
                        let tc = pc.min(0.9 * bc.data[i]);
                        (gc.data[i] - tc) / (p.full_sky * bc.data[i] - tc).max(1e-6)
                    })
                    .collect()
            })
            .collect();
        for (i, k) in key.iter_mut().enumerate() {
            let (a, b2, c) = (ac[0][i], ac[1][i], ac[2][i]);
            let med = a.max(b2).min(a.min(b2).max(c)); // median of three
            *k = k.min((med + 0.1).clamp(0.0, 1.0));
        }
    }

    // small bright gaps in the canopy near the open sky (or clearly above the skyline)
    let gap =
        Mask::from_vec(w, h, (0..w * h).map(|i| key[i] > 0.5 && !sky.data[i] && !water_m.data[i]).collect());
    let cc = components(&gap, 8);
    let mut holes = Mask::filled(w, h, false);
    if cc.n > 1 {
        let mut mind = vec![f32::INFINITY; cc.n];
        for (&l, &d) in cc.labels.data.iter().zip(&dist_from_sky.data) {
            if l != 0 && d < mind[l as usize] {
                mind[l as usize] = d;
            }
        }
        // the skyline height: median over columns with sky of the lowest sky row
        let lowest: Vec<f32> =
            (0..w).filter_map(|x| (0..h).rev().find(|&y| sky.data[y * w + x]).map(|y| y as f32)).collect();
        let sky_row = (lowest.len() as f64 > 0.2 * w as f64).then(|| {
            let mut v = lowest.clone();
            crate::filters::median_inplace(&mut v) as f64
        });
        let ok: Vec<bool> = (0..cc.n)
            .map(|j| {
                if j == 0 {
                    return false;
                }
                let st = &cc.stats[j];
                let area = st.area as f64;
                let above = sky_row.is_some_and(|row| ((st.top + st.height) as f64) < row - 0.02 * hf);
                area >= 3.0 && area <= max_area && ((mind[j] as f64) <= p.hole_reach * hf || above)
            })
            .collect();
        holes = cc.select(&ok);
    }
    let region = sky.or(&holes);
    let k = Kernel::ellipse(2 * p.edge_px + 1, 2 * p.edge_px + 1);
    let band = dilate(&region, &k).and_not(&erode(&region, &k));
    let mut alpha: Vec<f32> = (0..w * h)
        .map(|i| {
            if band.data[i] {
                key[i]
            } else if region.data[i] {
                1.0
            } else {
                0.0
            }
        })
        .collect();

    // tree crowns near the skyline (and around accepted gaps): sky glow through the needles is
    // partial sky; a faint key (< ~0.1, a hazy distant ridge) fades out instead
    let mut crown = Mask::from_vec(
        w,
        h,
        (0..w * h)
            .map(|i| !sky.data[i] && dist_from_sky.data[i] as f64 <= p.crown_reach * hf && !water_m.data[i])
            .collect(),
    );
    if holes.any() {
        let r = (0.01 * hf).max(20.0) as usize;
        let grown = dilate(&holes, &Kernel::ellipse(2 * r + 1, 2 * r + 1)).and_not(sky).and_not(&water_m);
        crown = crown.or(&grown);
    }
    for i in 0..w * h {
        if crown.data[i] {
            let kc = key[i];
            alpha[i] = alpha[i].max(kc * ((kc - 0.06) / 0.06).clamp(0.0, 1.0));
        }
        if water_m.data[i] {
            alpha[i] = 0.0;
        }
    }
    // open sky well away from any ground stays fully sky (no keying of dark nebulae up there)
    let d_to_ground = distance_l2_3(sky);
    for (a, &d) in alpha.iter_mut().zip(&d_to_ground.data) {
        if d as f64 > p.reach * hf {
            *a = 1.0;
        }
    }
    gaussian(&Plane::from_vec(w, h, alpha), 0.6)
}
