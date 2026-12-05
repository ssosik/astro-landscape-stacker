//! Stage 13: split the scene into a sky layer and a ground layer that each hold only their
//! subject, so editing one can't put halos, outlines or blotches on the other. Port of
//! `decompose_layers` and `_skyline_strip_fix` in `reference/python/milky_way_stack.py`.
//!
//! `alpha * sky + (1 - alpha) * ground` reproduces the stacked image closely.
#![allow(clippy::needless_range_loop)]

// index arithmetic over parallel planes, as in the NumPy

use crate::blur::gaussian;
use crate::filters::{median_inplace, median5};
use crate::image::Image;
use crate::label::distance_l2_3;
use crate::matte::{fill, fill_capped, local_level_by};
use crate::morph::{Kernel, erode};
use crate::plane::{Mask, Plane};
use crate::resize;

/// `alpha * sky + (1 - alpha) * ground`.
pub fn composite(sky: &Image, ground: &Image, alpha: &Plane<f32>) -> Image {
    let n = alpha.len();
    Image::from_planar(
        sky.width,
        sky.height,
        3,
        (0..3 * n)
            .map(|j| {
                let a = alpha.data[j % n];
                sky.data[j] * a + ground.data[j] * (1.0 - a)
            })
            .collect(),
    )
}

/// The sky and ground layers (Python `decompose_layers`). The stacked sky is consumed: the sky
/// layer is built in its buffer. `count` is the frames that saw sky at each pixel (coverage,
/// before rejection): the clipped mean's kept count drops a frame or two all over the sky and
/// by more around bright stars, which made the strip fix below carve dark rings around them.
pub fn decompose_layers(
    sky_img: Image,
    ground_img: &Image,
    count: &Plane<f32>,
    alpha: &Plane<f32>,
    log: &mut dyn FnMut(String),
) -> (Image, Image) {
    let (w, h) = (sky_img.width, sky_img.height);
    let n = w * h;
    let near_px = 0.08;

    // --- sky layer: stacked sky where known; elsewhere a continuation of the local sky level
    // (from the ground stack in gaps the sky stack never saw), blended in over a few px
    let known = count.map(|c| c > 0.0);
    let mut src = sky_img.clone();
    for c in 0..3 {
        let g = ground_img.plane(c);
        let sp = src.plane_mut(c);
        for i in 0..n {
            if !known.data[i] {
                sp[i] = g[i];
            }
        }
    }
    let open_sky = alpha.map(|a| a > 0.98);
    log("  sky layer: filling behind the ground".into());
    let sky_fill = fill(&src, &open_sky, 4, Some(48.0));
    drop(src);
    let wk = gaussian(&erode(&known, &Kernel::rect(5, 5)).to_f32(), 1.5);
    // in place, in the stacked sky's buffer
    let mut s = sky_img;
    for (j, v) in s.data.iter_mut().enumerate() {
        *v = sky_fill.data[j] + wk.data[j % n] * (*v - sky_fill.data[j]);
    }
    drop(sky_fill);
    log("  sky layer: evening out the strip above the skyline".into());
    skyline_strip_fix(&mut s, ground_img, count, alpha, 3.0);
    log("  ground layer: tree colour".into());

    // --- ground layer: the ground stack inside solid ground; elsewhere the local tree colour
    let core = erode(&alpha.map(|a| a < 0.02), &Kernel::rect(5, 5));
    let dist = distance_l2_3(&alpha.map(|a| a < 0.5));
    let near = dist.map(|d| d as f64 <= near_px * h as f64);
    let mut reference = core.and(&near);
    if reference.count() < 1000 {
        reference = core.clone();
    }
    let ref_idx: Vec<usize> = (0..n).filter(|&i| reference.data[i]).collect();
    let cap: [f32; 3] = std::array::from_fn(|c| {
        if ref_idx.is_empty() {
            f32::INFINITY
        } else {
            let p = ground_img.plane(c);
            let mut v: Vec<f32> = ref_idx.iter().map(|&i| p[i]).collect();
            3.0 * median_inplace(&mut v)
        }
    });
    let mut ground_fill = fill_capped(ground_img, cap, &core, 4, Some(48.0));
    // the tree colour in partly transparent pixels, solved from I = a S + (1 - a) F with the
    // ground stack's own sky level
    log("  ground layer: the ground stack's own sky level".into());
    let sky_g = fill(ground_img, &open_sky, 4, Some(48.0));
    log("  ground layer: solving the partly transparent pixels".into());
    // the raw solve, computed where it is used rather than stored for the whole frame
    let f_raw = |j: usize| {
        let a = alpha.data[j % n];
        ((ground_img.data[j] - a * sky_g.data[j]) / (1.0 - a).max(0.15)).max(0.0)
    };
    // the ground layer is built in place, in the ground fill's buffer (each pixel reads its own
    // fill values before writing them)
    for i in 0..n {
        let a = alpha.data[i];
        let fr = [f_raw(i), f_raw(n + i), f_raw(2 * n + i)];
        let lum_f = (fr[0] + fr[1] + fr[2]) / 3.0;
        let lum_fill =
            ((ground_fill.data[i] + ground_fill.data[n + i] + ground_fill.data[2 * n + i]) / 3.0).max(1e-6);
        let ratio = (lum_f / lum_fill).min(1.25);
        let t = (a / 0.05).clamp(0.0, 1.0);
        let wf = ((0.85 - a) / 0.25).clamp(0.0, 1.0);
        for c in 0..3 {
            let j = c * n + i;
            // keep the solved brightness, never brighter than the nearby trees; hue from the
            // local tree colour; fade from the raw solve over a = 0..0.05
            let f = (ground_fill.data[j] * ratio).min(cap[c]);
            let f = fr[c] + t * (f - fr[c]);
            ground_fill.data[j] += wf * (f - ground_fill.data[j]);
        }
    }
    (s, ground_fill)
}

fn mask_rows(m: &Mask, r0: usize, r1: usize) -> Mask {
    Mask::from_vec(m.width, r1 - r0, m.data[r0 * m.width..r1 * m.width].to_vec())
}

/// Even out the strip just above the skyline that only some frames saw (Python
/// `_skyline_strip_fix`). With a tracker the ground moves between star-aligned frames, so the
/// sky right above the ridge comes from a shrinking subset of frames, which see the glow at a
/// different height above their own horizon: steps copying the ridge. The ground stack saw that
/// sky with all its frames, so where the frame count drops, the sky's smooth background is moved
/// to match the ground stack's, carrying the (sky - ground) offset over from nearby fully
/// covered sky; stars and fine detail stay from the sky stack. `count` must be the frames'
/// coverage, not the count left after rejection (see `decompose_layers`).
pub fn skyline_strip_fix(s: &mut Image, ground: &Image, count: &Plane<f32>, alpha: &Plane<f32>, sig_px: f64) {
    let (w, h) = (s.width, s.height);
    let full = count.data.iter().copied().fold(f32::MIN, f32::max);
    if full < 2.0 {
        return;
    }
    let open_sky = alpha.map(|a| a > 0.98);
    let good =
        Mask::from_vec(w, h, (0..w * h).map(|i| open_sky.data[i] && count.data[i] >= full - 0.5).collect());
    let low = open_sky.and_not(&good);
    if low.count() < 100 || good.count() < 1000 {
        return;
    }
    // only the strip's neighbourhood matters: work on its bounding rows
    let low_rows: Vec<usize> = (0..h).filter(|&y| low.row(y).iter().any(|&b| b)).collect();
    let pad = 200;
    let r0 = low_rows[0].saturating_sub(pad);
    let r1 = (low_rows[low_rows.len() - 1] + pad + 1).min(h);
    let (ok, gd) = (mask_rows(&open_sky, r0, r1), mask_rows(&good, r0, r1));
    let hh = r1 - r0;
    let reach = 40.0f32;
    let dist_in = distance_l2_3(&ok.not()); // px from open sky
    let near: Vec<bool> = dist_in.data.iter().map(|&d| d <= reach).collect();
    drop(dist_in);
    let wl0 = Plane::from_vec(
        w,
        hh,
        (0..w * hh).map(|i| if !gd.data[i] && near[i] { 1f32 } else { 0.0 }).collect(),
    );
    let wl: Vec<f32> = gaussian(&wl0, sig_px)
        .data
        .iter()
        .zip(&near)
        .map(|(&v, &n)| (v * 2.0).clamp(0.0, 1.0) * if n { 1.0 } else { 0.0 })
        .collect();
    drop(wl0);
    // Every step is per channel, so the channels go one at a time (the same arithmetic as all
    // three together, with a third of the temporaries), reading the strip's rows in place.
    let (n0, n1) = (r0 * w, r1 * w);
    for c in 0..3 {
        let g_ = &ground.plane(c)[n0..n1];
        // (S - G) in open sky only, filled elsewhere; stars removed with a median at half size
        let mut diff: Vec<f32> = s.plane(c)[n0..n1].iter().zip(g_).map(|(a, b)| a - b).collect();
        let filled = local_level_by(w, hh, |i| diff[i], &ok, 2, Some(8.0));
        for (i, d) in diff.iter_mut().enumerate() {
            if !ok.data[i] {
                *d = filled.data[i];
            }
        }
        drop(filled);
        let d2 = resize::area_by(w, hh, w / 2, hh / 2, |i| diff[i]);
        let d2 = Plane::from_vec(d2.width, d2.height, median5(&d2.data, d2.width, d2.height));
        let diff = resize::linear(&d2, w, hh);
        drop(d2);
        // the offset locally (from open sky, carried into the edge) and what it should be
        // (carried from the fully covered sky, at a larger scale)
        let lp = local_level_by(w, hh, |i| diff.data[i], &ok, 2, Some(2.0 * sig_px));
        let target = local_level_by(w, hh, |i| diff.data[i], &gd, 2, Some(24.0));
        drop(diff);
        for (i, v) in s.plane_mut(c)[n0..n1].iter_mut().enumerate() {
            *v = (*v + wl[i] * (target.data[i] - lp.data[i])).max(0.0);
        }
    }
}
