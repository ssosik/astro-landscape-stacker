//! Stages 8-10: ground frame selection, sky background level matching, and the clipped-mean
//! combine (with optional trail restoration). Ports of the ground-light block of `main`,
//! `level_match`, `_norm_conv`, `nan_median0`, `clipped_mean` and `find_streaks` in
//! `reference/python/milky_way_stack.py`.

use half::f16;
use rayon::prelude::*;

use crate::blur::gaussian;
use crate::filters::{median5, percentile_inplace};
use crate::image::Image;
use crate::label::components;
use crate::morph::{Kernel, dilate, erode};
use crate::plane::{Mask, Plane};
use crate::resize;
use crate::stack::{BitMask, Layer, Stacks};

// ---------------------------------------------------------------- stage 10

/// Result of a clipped mean over a stack.
pub struct Clipped {
    pub image: Image,
    /// Samples averaged per pixel.
    pub count: Plane<f32>,
    /// Per frame: rejected samples brighter than the median (when requested).
    pub rejected: Option<Vec<Mask>>,
}

/// Stacked sky and ground.
pub struct Combined {
    pub sky: Image,
    /// Frames that contributed to each sky pixel (after rejection).
    pub count: Plane<f32>,
    /// Frames that saw sky at each pixel (before rejection): where the frames' own ground cut
    /// in, unlike `count`, which also drops a few frames wherever stars and noise are clipped.
    pub coverage: Plane<f32>,
    pub ground: Image,
}

// ---------------------------------------------------------------- stage 8

/// Ground frame selection: each frame's ground level relative to its own sky.
#[derive(Clone, Debug)]
pub struct GroundSelection {
    /// How much brighter each frame's ground is than the darkest's (0.25 = 25%).
    pub excess: Vec<f64>,
    pub used: Vec<bool>,
}

/// Stage 11: the single ground frame, warped onto the reference (`frame`, with its coverage
/// `cov`), replaces the stacked ground wherever it covers the frame; the stack fills only the
/// thin border it doesn't. Returns the frame's brightness relative to the stacked ground
/// (median over the ground well away from the sky; not adjusted), if measurable.
pub fn apply_ground_frame(
    ground: &mut Image,
    frame: &Image,
    cov: &Plane<f32>,
    sky_ref: &Mask,
) -> Option<f64> {
    let n = cov.len();
    let ok: Vec<bool> = cov.data.iter().map(|&c| c > 0.999).collect();
    let gm = dilate(sky_ref, &Kernel::rect(25, 25)).not();
    let idx: Vec<usize> = (0..n).filter(|&i| gm.data[i] && ok[i]).collect();
    let ratio = (idx.len() > 1000).then(|| {
        let mean3 = |img: &Image, i: usize| (img.data[i] + img.data[n + i] + img.data[2 * n + i]) / 3.0;
        let mut a: Vec<f32> = idx.iter().map(|&i| mean3(frame, i)).collect();
        let mut b: Vec<f32> = idx.iter().map(|&i| mean3(ground, i)).collect();
        np_median(&mut a) as f64 / (np_median(&mut b) as f64).max(1e-9)
    });
    for c in 0..3 {
        let src = frame.plane(c).to_vec();
        for (i, v) in ground.plane_mut(c).iter_mut().enumerate() {
            if ok[i] {
                *v = src[i];
            }
        }
    }
    ratio
}

/// Per-pixel robust mean over the frames (`clipped_mean`). Samples further than
/// `kappa * 1.4826 * MAD` from the per-pixel median in any channel are rejected, the MAD being
/// floored by the median MAD of the 128-row strip; the rest are averaged. Where fewer than 3
/// frames have a sample, all are averaged.
pub fn clipped_mean(layers: &[Layer], kappa: f32, want_rejected: bool) -> Clipped {
    const STRIP: usize = 128;
    let n = layers.len();
    let (w, h) = (layers[0].image.width, layers[0].image.height);
    let mut out = [vec![0f32; w * h], vec![0f32; w * h], vec![0f32; w * h]];
    let mut count = vec![0f32; w * h];
    let mut rejected: Vec<Vec<bool>> = if want_rejected { vec![vec![false; w * h]; n] } else { Vec::new() };

    // each strip writes straight into its rows of the outputs; only the (few) rejected
    // indices are gathered
    let [o_r, o_g, o_b] = &mut out;
    let rej_lists: Vec<Vec<Vec<usize>>> = o_r
        .par_chunks_mut(STRIP * w)
        .zip(o_g.par_chunks_mut(STRIP * w))
        .zip(o_b.par_chunks_mut(STRIP * w))
        .zip(count.par_chunks_mut(STRIP * w))
        .enumerate()
        .map(|(si, (((or, og), ob), oc))| {
            let y0 = si * STRIP;
            let np_ = or.len();
            let base = y0 * w;
            // pass 1: median and MAD per pixel and channel
            let mut med = vec![[f32::NAN; 3]; np_];
            let mut mad = vec![[f32::NAN; 3]; np_];
            let mut vals = vec![0f32; n];
            for p in 0..np_ {
                let i = base + p;
                for c in 0..3 {
                    let mut k = 0;
                    for l in layers {
                        if l.weight.at(i) {
                            vals[k] = l.image.plane(c)[i].to_f32();
                            k += 1;
                        }
                    }
                    if k == 0 {
                        continue;
                    }
                    let m = median_f32(&mut vals[..k].to_vec());
                    med[p][c] = m;
                    let mut dev: Vec<f32> = vals[..k].iter().map(|v| (v - m).abs()).collect();
                    mad[p][c] = median_f32(&mut dev) * 1.4826;
                }
            }
            // noise floor: median MAD of the strip per channel
            let floor: [f32; 3] = std::array::from_fn(|c| {
                let mut v: Vec<f32> = mad.iter().map(|m| m[c]).filter(|v| !v.is_nan()).collect();
                let f = np_median(&mut v);
                if f.is_nan() { 1e-5 } else { f }
            });
            // pass 2: reject and average
            let mut rej: Vec<Vec<usize>> = if want_rejected { vec![Vec::new(); n] } else { Vec::new() };
            for p in 0..np_ {
                let i = base + p;
                let nvalid = layers.iter().filter(|l| l.weight.at(i)).count();
                let mut sum = [0f32; 3];
                let mut sw = 0f32;
                for (k, l) in layers.iter().enumerate() {
                    if !l.weight.at(i) {
                        continue;
                    }
                    let x: [f32; 3] = std::array::from_fn(|c| l.image.plane(c)[i].to_f32());
                    let out_of = (0..3).any(|c| {
                        let scale = mad[p][c].max(floor[c].max(1e-5));
                        (x[c] - med[p][c]).abs() / scale > kappa
                    });
                    let keep = !out_of || nvalid < 3;
                    if keep {
                        for c in 0..3 {
                            sum[c] += x[c];
                        }
                        sw += 1.0;
                    } else if want_rejected {
                        let xm = (x[0] + x[1] + x[2]) / 3.0;
                        let mm = (med[p][0] + med[p][1] + med[p][2]) / 3.0;
                        if xm > mm {
                            rej[k].push(i);
                        }
                    }
                }
                oc[p] = sw;
                let d = sw.max(1e-6);
                (or[p], og[p], ob[p]) = (sum[0] / d, sum[1] / d, sum[2] / d);
            }
            rej
        })
        .collect();
    for rej in rej_lists {
        for (k, list) in rej.into_iter().enumerate() {
            for i in list {
                rejected[k][i] = true;
            }
        }
    }
    let [r, g, b] = out;
    let mut data = r;
    data.extend(g);
    data.extend(b);
    Clipped {
        image: Image::from_planar(w, h, 3, data),
        count: Plane::from_vec(w, h, count),
        rejected: want_rejected.then(|| rejected.into_iter().map(|v| Mask::from_vec(w, h, v)).collect()),
    }
}

/// Stage 10: clipped means of both stacks. Where no frame saw sky, the sky falls back to the
/// reference frame. With `keep_streaks`, trails rejected by the clipping are lightened back in.
pub fn combine(
    stacks: &Stacks,
    reference: usize,
    kappa: f32,
    keep_streaks: Option<f64>,
    log: &mut dyn FnMut(String),
) -> Combined {
    let s = clipped_mean(&stacks.sky, kappa, keep_streaks.is_some());
    let g = clipped_mean(&stacks.ground, kappa, false);
    let mut sky = s.image;
    let reference_sky = &stacks.sky[reference].image;
    for c in 0..3 {
        let refp = reference_sky.plane(c);
        for (i, v) in sky.plane_mut(c).iter_mut().enumerate() {
            if s.count.data[i] <= 0.0 {
                *v = refp[i].to_f32();
            }
        }
    }
    if let (Some(min_len), Some(rejected)) = (keep_streaks, s.rejected) {
        log("Restoring satellite / plane / meteor trails (--keep-streaks)...".into());
        let mut total = 0;
        for (k, rej) in rejected.iter().enumerate() {
            let tr = find_streaks(rej, min_len, 10.0).and(&stacks.sky[k].weight.to_mask());
            let npx = tr.count();
            if npx > 0 {
                let layer = &stacks.sky[k].image;
                for c in 0..3 {
                    let src = layer.plane(c);
                    let dst = sky.plane_mut(c);
                    for (i, &t) in tr.data.iter().enumerate() {
                        if t {
                            dst[i] = dst[i].max(src[i].to_f32());
                        }
                    }
                }
                total += 1;
                log(format!("  frame {k}: trail pixels {npx}"));
            }
        }
        log(format!("  trails restored from {total} frame(s)"));
    }
    let (w, h) = (sky.width, sky.height);
    let mut coverage = vec![0f32; w * h];
    coverage.par_iter_mut().enumerate().for_each(|(i, v)| {
        *v = stacks.sky.iter().filter(|l| l.weight.at(i)).count() as f32;
    });
    Combined { sky, count: s.count, coverage: Plane::from_vec(w, h, coverage), ground: g.image }
}

/// Long, thin groups of rejected-bright pixels (satellite, plane and meteor trails): closed
/// (3x3), 8-connected groups with a bounding-box diagonal of at least `min_len` and an
/// average width (area / length) of at most `max_width`, grown by 2 px.
pub fn find_streaks(cand: &Mask, min_len: f64, max_width: f64) -> Mask {
    let k3 = Kernel::rect(3, 3);
    let m = erode(&dilate(cand, &k3), &k3);
    let cc = components(&m, 8);
    let keep: Vec<bool> = cc
        .stats
        .iter()
        .enumerate()
        .map(|(j, st)| {
            let len = (st.width as f64).hypot(st.height as f64);
            j != 0 && len >= min_len && st.area as f64 / len <= max_width
        })
        .collect();
    let out = cc.select(&keep);
    if keep.iter().any(|&k| k) { dilate(&out, &Kernel::rect(5, 5)) } else { out }
}

/// Bring every star-aligned frame's smooth sky background to a common, robust target (the
/// per-pixel median of the frames at 1/4 scale), so glow fixed to the ground and atmosphere
/// does not leave contour bands along the skyline. Each frame's difference to the target is
/// clipped, median filtered, blurred at `scale_px` (extended with wider blurs), made zero-mean
/// over the frames, and added to the frame's sky. Logs one line per corrected frame.
pub fn level_match(sky: &mut [Layer], reference: usize, scale_px: f64, log: &mut dyn FnMut(String)) {
    let s = 4;
    let n = sky.len();
    let (w, h) = (sky[0].image.width, sky[0].image.height);
    let (ws, hs) = (w / s, h / s);
    let np_ = ws * hs;

    // per frame: weighted 1/4-scale average and where it is fully supported
    // one frame at a time (each resize is parallel inside): every frame in flight holds four
    // full-size f32 planes
    let down: Vec<([Plane<f32>; 3], Vec<bool>)> = sky
        .iter()
        .map(|l| {
            let wt = l.weight.to_f32();
            let den = resize::area(&wt, ws, hs);
            let f = std::array::from_fn(|c| {
                let p = Plane::from_vec(
                    w,
                    h,
                    l.image.plane(c).iter().zip(&wt.data).map(|(v, k)| v.to_f32() * k).collect(),
                );
                resize::area(&p, ws, hs).zip_map(&den, |a, d| a / d.max(1e-6))
            });
            (f, den.data.iter().map(|&d| d > 0.999).collect())
        })
        .collect();

    // target: median of the frames that see sky, or the reference where fewer than 3 do
    let mut target = [vec![0f32; np_], vec![0f32; np_], vec![0f32; np_]];
    let mut tv = vec![false; np_];
    {
        let rows: Vec<_> = (0..np_)
            .into_par_iter()
            .map(|i| {
                let idx: Vec<usize> = (0..n).filter(|&k| down[k].1[i]).collect();
                if idx.len() >= 3 {
                    let t: [f32; 3] = std::array::from_fn(|c| {
                        let mut v: Vec<f32> = idx.iter().map(|&k| down[k].0[c].data[i]).collect();
                        median_f32(&mut v)
                    });
                    (t, true)
                } else if down[reference].1[i] {
                    (std::array::from_fn(|c| down[reference].0[c].data[i]), true)
                } else {
                    ([0.0; 3], false)
                }
            })
            .collect();
        for (i, (t, ok)) in rows.into_iter().enumerate() {
            for c in 0..3 {
                target[c][i] = t[c];
            }
            tv[i] = ok;
        }
    }

    let sig = scale_px / s as f64;
    let corrections: Vec<Option<[Plane<f32>; 3]>> = (0..n)
        .into_par_iter()
        .map(|k| {
            let both: Vec<bool> = down[k].1.iter().zip(&tv).map(|(a, b)| *a && *b).collect();
            if both.iter().filter(|&&b| b).count() < 100 {
                return None;
            }
            let bothf = Plane::from_vec(ws, hs, both.iter().map(|&b| if b { 1f32 } else { 0.0 }).collect());
            let diff: [Plane<f32>; 3] = std::array::from_fn(|c| {
                let mut d: Vec<f32> =
                    (0..np_).map(|i| (target[c][i] - down[k].0[c].data[i]) * bothf.data[i]).collect();
                let mut a: Vec<f32> =
                    d.iter().zip(&both).filter(|(_, b)| **b).map(|(v, _)| v.abs()).collect();
                let mad = np_median(&mut a) * 1.4826 + 1e-6;
                // stars and planes must not leak into the field
                for v in &mut d {
                    *v = v.clamp(-5.0 * mad, 5.0 * mad);
                }
                Plane::from_vec(ws, hs, median5(&d, ws, hs))
            });
            let (mut dd, mut den) = norm_conv(&diff, &bothf, sig);
            for kk in [4.0, 16.0, 64.0] {
                // extend into regions the frame shares little with the target
                let (d2, den2) = norm_conv(&diff, &bothf, sig * kk);
                for c in 0..3 {
                    for i in 0..np_ {
                        if den.data[i] < 0.2 {
                            dd[c].data[i] = d2[c].data[i];
                        }
                    }
                }
                den = den.zip_map(&den2, f32::max);
            }
            Some(dd)
        })
        .collect();

    // zero-mean corrections: frames consistent with each other, the background stays the
    // average of the frames
    let mut corrections = corrections;
    let have: Vec<usize> = (0..n).filter(|&k| corrections[k].is_some()).collect();
    if have.len() >= 2 {
        let mut wsum = vec![0f32; np_];
        let mut dsum = [vec![0f32; np_], vec![0f32; np_], vec![0f32; np_]];
        for &k in &have {
            let d = corrections[k].as_ref().unwrap();
            for i in 0..np_ {
                if down[k].1[i] {
                    wsum[i] += 1.0;
                    for c in 0..3 {
                        dsum[c][i] += d[c].data[i];
                    }
                }
            }
        }
        for &k in &have {
            let d = corrections[k].as_mut().unwrap();
            for c in 0..3 {
                for i in 0..np_ {
                    d[c].data[i] -= dsum[c][i] / wsum[i].max(1.0);
                }
            }
        }
    }

    for &k in &have {
        let d = corrections[k].as_ref().unwrap();
        let l = &mut sky[k];
        for (c, dc) in d.iter().enumerate() {
            let full = resize::linear(dc, w, h);
            let wt = &l.weight;
            l.image.plane_mut(c).par_iter_mut().zip(&full.data).enumerate().for_each(|(i, (v, dv))| {
                if wt.at(i) {
                    *v = f16::from_f32(v.to_f32() + dv);
                }
            });
        }
        let mut m: Vec<f32> = (0..np_)
            .filter(|&i| down[k].1[i] && tv[i])
            .map(|i| (0..3).map(|c| d[c].data[i].abs()).fold(f32::MIN, f32::max))
            .collect();
        let rng = if m.is_empty() { 0.0 } else { percentile_inplace(&mut m, 99.0) };
        log(format!("  frame {k}: background differs by up to {:.2} (x1e-3) from the median", rng * 1000.0));
    }
}

// ---------------------------------------------------------------- medians over frames

/// Median of `v` as `nan_median0` computes it (mean of the two middle values, in `f32`).
/// Reorders `v`. NaN for an empty slice.
fn median_f32(v: &mut [f32]) -> f32 {
    let k = v.len();
    if k == 0 {
        return f32::NAN;
    }
    v.sort_unstable_by(f32::total_cmp);
    0.5 * (v[(k - 1) / 2] + v[k / 2])
}

// ---------------------------------------------------------------- stage 9

/// Normalised convolution: Gaussian blur of `val` counting only pixels where `wt` > 0.
fn norm_conv(val: &[Plane<f32>; 3], wt: &Plane<f32>, sigma: f64) -> ([Plane<f32>; 3], Plane<f32>) {
    let den = gaussian(wt, sigma);
    let out = std::array::from_fn(|c| {
        let num = gaussian(&val[c].zip_map(wt, |v, w| v * w), sigma);
        num.zip_map(&den, |a, d| a / d.max(1e-6))
    });
    (out, den)
}

/// `np.median` / `np.nanmedian` of a slice (NaNs removed by the caller), in `f32`.
fn np_median(v: &mut [f32]) -> f32 {
    if v.is_empty() { f32::NAN } else { crate::filters::median_inplace(v) }
}

/// Headlamps and car lights only add light to the ground, so keep the frames whose ground is
/// within `tol` of the darkest (relative to each frame's own sky, so twilight and moonlight,
/// which change ground and sky together, cancel); at least 3 frames are kept. The ground
/// weights of the other frames are cleared.
pub fn select_ground_frames(stacks: &mut Stacks, sky_ref: &Mask, tol: f64) -> GroundSelection {
    let n = stacks.len();
    let (w, h) = (sky_ref.width, sky_ref.height);
    let gmask = dilate(sky_ref, &Kernel::rect(25, 25)).not();
    let sub: Vec<usize> = (0..h).step_by(4).flat_map(|y| (0..w).step_by(4).map(move |x| y * w + x)).collect();
    let gm: Vec<usize> = sub
        .iter()
        .copied()
        .filter(|&i| gmask.data[i] && stacks.ground.iter().all(|l| l.weight.at(i)))
        .collect();
    let sm: Vec<usize> = sub.iter().copied().filter(|&i| stacks.sky.iter().all(|l| l.weight.at(i))).collect();

    let mut levels: Vec<[f64; 3]> = stacks
        .ground
        .par_iter()
        .map(|l| {
            std::array::from_fn(|c| {
                let p = l.image.plane(c);
                gm.iter().map(|&i| p[i].to_f32() as f64).sum::<f64>() / gm.len() as f64
            })
        })
        .collect();
    if sm.len() > 1000 {
        let sky_lv: Vec<[f64; 3]> = stacks
            .sky
            .par_iter()
            .map(|l| {
                std::array::from_fn(|c| {
                    let p = l.image.plane(c);
                    let mut v: Vec<f32> = sm.iter().map(|&i| p[i].to_f32()).collect();
                    np_median(&mut v) as f64
                })
            })
            .collect();
        for (lv, s) in levels.iter_mut().zip(&sky_lv) {
            for c in 0..3 {
                lv[c] /= s[c].max(1e-6);
            }
        }
    }
    let min: [f64; 3] = std::array::from_fn(|c| levels.iter().map(|l| l[c]).fold(f64::INFINITY, f64::min));
    let excess: Vec<f64> = levels
        .iter()
        .map(|l| (0..3).map(|c| l[c] / min[c]).fold(f64::NEG_INFINITY, f64::max) - 1.0)
        .collect();
    let mut used: Vec<bool> = excess.iter().map(|&e| e <= tol).collect();
    let need = 3.min(n);
    if used.iter().filter(|&&u| u).count() < need {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| excess[a].total_cmp(&excess[b]));
        for &i in &order[..need] {
            used[i] = true;
        }
    }
    for (l, &u) in stacks.ground.iter_mut().zip(&used) {
        if !u {
            l.weight = BitMask::filled(w, h, false);
        }
    }
    GroundSelection { excess, used }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::HalfImage;

    #[test]
    fn clipped_mean_rejects_an_outlier_frame() {
        let (w, h) = (8, 4);
        let mut layers: Vec<Layer> =
            (0..5).map(|k| layer(w, h, [0.1 + 0.001 * k as f32, 0.2, 0.3], true)).collect();
        // one frame has a plane passing through pixel (3, 2)
        let i = 2 * w + 3;
        for c in 0..3 {
            layers[4].image.plane_mut(c)[i] = f16::from_f32(0.9);
        }
        let r = clipped_mean(&layers, 3.0, true);
        assert_eq!(r.count.data[i], 4.0);
        assert!((r.image.plane(1)[i] - 0.2).abs() < 1e-3);
        assert!(r.rejected.as_ref().unwrap()[4].get(3, 2));
        // elsewhere all five frames are averaged
        assert_eq!(r.count.data[0], 5.0);
    }

    #[test]
    fn coverage_counts_frames_before_rejection() {
        let (w, h) = (8, 4);
        let mut sky: Vec<Layer> =
            (0..5).map(|k| layer(w, h, [0.1 + 0.001 * k as f32, 0.2, 0.3], true)).collect();
        let i = 2 * w + 3;
        for c in 0..3 {
            sky[4].image.plane_mut(c)[i] = f16::from_f32(0.9);
        }
        let ground = (0..5).map(|_| layer(w, h, [0.1; 3], true)).collect();
        let c = combine(&Stacks { sky, ground }, 0, 3.0, None, &mut |_| {});
        // a star or plane rejected in one frame lowers the kept count, not the coverage
        assert_eq!(c.count.data[i], 4.0);
        assert_eq!(c.coverage.data[i], 5.0);
    }

    #[test]
    fn fewer_than_three_samples_are_all_kept() {
        let layers =
            vec![layer(4, 4, [0.1; 3], true), layer(4, 4, [0.9; 3], true), layer(4, 4, [0.5; 3], false)];
        let r = clipped_mean(&layers, 3.0, false);
        assert_eq!(r.count.data[5], 2.0);
        assert!((r.image.plane(0)[5] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn ground_selection_drops_a_lit_frame() {
        let (w, h) = (200, 160);
        let sky_ref = Mask::from_vec(w, h, (0..w * h).map(|i| i / w < 60).collect());
        let mk = |ground: f32| {
            let mut img = HalfImage::from_planes(w, h, [0.0f32; 3].map(|_| Plane::filled(w, h, 0.1)));
            for c in 0..3 {
                for (i, v) in img.plane_mut(c).iter_mut().enumerate() {
                    if i / w >= 60 {
                        *v = f16::from_f32(ground);
                    }
                }
            }
            img
        };
        let grounds = [0.010, 0.011, 0.020, 0.0105];
        let mut stacks = Stacks {
            sky: grounds.iter().map(|&g| Layer { image: mk(g), weight: BitMask::from(&sky_ref) }).collect(),
            ground: grounds
                .iter()
                .map(|&g| Layer { image: mk(g), weight: BitMask::filled(w, h, true) })
                .collect(),
        };
        let sel = select_ground_frames(&mut stacks, &sky_ref, 0.2);
        assert_eq!(sel.used, vec![true, true, false, true]);
        assert!((sel.excess[2] - 1.0).abs() < 0.01, "{:?}", sel.excess);
        assert_eq!(stacks.ground[2].weight.count(), 0);
    }

    fn layer(w: usize, h: usize, v: [f32; 3], weight: bool) -> Layer {
        let planes = v.map(|c| Plane::filled(w, h, c));
        Layer { image: HalfImage::from_planes(w, h, planes), weight: BitMask::filled(w, h, weight) }
    }

    #[test]
    fn medians_like_numpy() {
        assert_eq!(median_f32(&mut [3.0, 1.0, 2.0, 10.0]), 2.5);
        assert_eq!(median_f32(&mut [5.0]), 5.0);
        assert!(median_f32(&mut []).is_nan());
    }

    #[test]
    fn streaks_long_and_thin_only() {
        let (w, h) = (300, 100);
        let mut m = Mask::filled(w, h, false);
        for x in 10..260 {
            m.set(x, 50 + x / 50, true); // a long diagonal-ish trail
        }
        for y in 10..20 {
            for x in 10..20 {
                m.set(x, y, true); // a compact blob
            }
        }
        let s = find_streaks(&m, 150.0, 10.0);
        assert!(s.get(100, 52) && s.get(100, 54), "trail kept and grown");
        assert!(!s.get(15, 15), "blob dropped");
    }
}
