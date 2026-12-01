//! Image filters on single planes (`width * height` `f32`, row-major).

use rayon::prelude::*;

/// Median of a slice as NumPy computes it (mean of the two middle values for even lengths).
/// Reorders `v`.
pub fn median_inplace(v: &mut [f32]) -> f32 {
    let n = v.len();
    assert!(n > 0, "median of empty slice");
    let (lo, &mut m, _) = v.select_nth_unstable_by(n / 2, f32::total_cmp);
    if n % 2 == 1 {
        return m;
    }
    let below = lo.iter().copied().fold(f32::MIN, f32::max);
    ((below as f64 + m as f64) / 2.0) as f32
}

/// 3x3 median filter with replicated borders.
pub fn median3(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    assert_eq!(src.len(), w * h);
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        let (r0, r1, r2) = (&src[ym * w..ym * w + w], &src[y * w..y * w + w], &src[yp * w..yp * w + w]);
        for x in 0..w {
            let (xm, xp) = (x.saturating_sub(1), (x + 1).min(w - 1));
            let mut v = [r0[xm], r0[x], r0[xp], r1[xm], r1[x], r1[xp], r2[xm], r2[x], r2[xp]];
            row[x] = median9(&mut v);
        }
    });
    out
}

/// Median of the 3x3 neighbourhood of (x, y), replicating edge pixels (OpenCV's `medianBlur`
/// with ksize 3 uses `BORDER_REPLICATE`).
#[inline]
pub fn median3_at(src: &[f32], w: usize, h: usize, x: usize, y: usize) -> f32 {
    let xs = [x.saturating_sub(1), x, (x + 1).min(w - 1)];
    let ys = [y.saturating_sub(1), y, (y + 1).min(h - 1)];
    let mut v = [0f32; 9];
    let mut i = 0;
    for yy in ys {
        let row = &src[yy * w..(yy + 1) * w];
        for xx in xs {
            v[i] = row[xx];
            i += 1;
        }
    }
    median9(&mut v)
}

/// 5x5 median filter with replicated borders (`cv2.medianBlur(float32, 5)`).
pub fn median5(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    assert_eq!(src.len(), w * h);
    let xi: Vec<[usize; 5]> =
        (0..w).map(|x| std::array::from_fn(|k| (x + k).saturating_sub(2).min(w - 1))).collect();
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let rows: [&[f32]; 5] = std::array::from_fn(|k| {
            let sy = (y + k).saturating_sub(2).min(h - 1);
            &src[sy * w..(sy + 1) * w]
        });
        let mut v = [0f32; 25];
        for (x, o) in row.iter_mut().enumerate() {
            let xs = &xi[x];
            for (k, r) in rows.iter().enumerate() {
                for (j, &sx) in xs.iter().enumerate() {
                    v[k * 5 + j] = r[sx];
                }
            }
            *o = *v.select_nth_unstable_by(12, f32::total_cmp).1;
        }
    });
    out
}

/// Median of 9 values (the classic 19-exchange network, Paeth / Devillard), NaN-free input.
#[inline]
fn median9(p: &mut [f32; 9]) -> f32 {
    #[inline(always)]
    fn s(p: &mut [f32; 9], a: usize, b: usize) {
        if p[a] > p[b] {
            p.swap(a, b);
        }
    }
    s(p, 1, 2);
    s(p, 4, 5);
    s(p, 7, 8);
    s(p, 0, 1);
    s(p, 3, 4);
    s(p, 6, 7);
    s(p, 1, 2);
    s(p, 4, 5);
    s(p, 7, 8);
    s(p, 0, 3);
    s(p, 5, 8);
    s(p, 4, 7);
    s(p, 3, 6);
    s(p, 1, 4);
    s(p, 2, 5);
    s(p, 4, 7);
    s(p, 4, 2);
    s(p, 6, 4);
    s(p, 4, 2);
    p[4]
}

/// Otsu's threshold of an 8-bit image, as `cv2.threshold(..., THRESH_OTSU)` computes it.
/// Pixels `> threshold` are foreground.
pub fn otsu_u8(v: &[u8]) -> u8 {
    let mut hist = [0u64; 256];
    for &p in v {
        hist[p as usize] += 1;
    }
    let scale = 1.0 / v.len() as f64;
    let mu: f64 = hist.iter().enumerate().map(|(i, &c)| i as f64 * c as f64).sum::<f64>() * scale;
    let (mut mu1, mut q1) = (0.0f64, 0.0f64);
    let (mut max_sigma, mut max_val) = (0.0f64, 0u8);
    for (i, &c) in hist.iter().enumerate() {
        let p_i = c as f64 * scale;
        mu1 *= q1;
        q1 += p_i;
        let q2 = 1.0 - q1;
        if q1.min(q2) < f32::EPSILON as f64 || q1.max(q2) > 1.0 - f32::EPSILON as f64 {
            continue;
        }
        mu1 = (mu1 + i as f64 * p_i) / q1;
        let mu2 = (mu - q1 * mu1) / q2;
        let sigma = q1 * q2 * (mu1 - mu2) * (mu1 - mu2);
        if sigma > max_sigma {
            max_sigma = sigma;
            max_val = i as u8;
        }
    }
    max_val
}

/// `np.percentile(v, q)` with the default linear method. Reorders `v`.
pub fn percentile_inplace(v: &mut [f32], q: f64) -> f64 {
    let n = v.len();
    assert!(n > 0, "percentile of empty slice");
    let pos = q / 100.0 * (n - 1) as f64;
    let lo = (pos.floor() as usize).min(n - 1);
    let t = pos - lo as f64;
    let (_, &mut a, rest) = v.select_nth_unstable_by(lo, f32::total_cmp);
    let a = a as f64;
    if lo + 1 >= n || t == 0.0 {
        return a;
    }
    let b = rest.iter().copied().fold(f32::MAX, f32::min) as f64;
    // numpy's _lerp
    let d = b - a;
    if t >= 0.5 { b - d * (1.0 - t) } else { a + d * t }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median3_removes_spike_and_keeps_edges() {
        let (w, h) = (5, 4);
        let mut src = vec![1.0f32; w * h];
        src[w + 2] = 100.0; // single hot pixel
        for v in &mut src[3 * w..] {
            *v = 5.0; // bottom row: an edge that must survive
        }
        let out = median3(&src, w, h);
        assert_eq!(out[w + 2], 1.0);
        assert_eq!(&out[3 * w..], &[5.0; 5]);
        assert_eq!(out[w + 2], median3_at(&src, w, h, 2, 1));
        // corner with replicated border: neighbourhood is 1,1,1,1 (replicated) -> 1
        assert_eq!(median3_at(&src, w, h, 0, 0), 1.0);
    }

    #[test]
    fn median5_matches_brute_force() {
        let (w, h) = (9, 7);
        let src: Vec<f32> = (0..w * h).map(|i| ((i * 37) % 23) as f32).collect();
        let out = median5(&src, w, h);
        for y in 0..h {
            for x in 0..w {
                let mut v = Vec::new();
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        let sx = (x as i32 + dx).clamp(0, w as i32 - 1) as usize;
                        let sy = (y as i32 + dy).clamp(0, h as i32 - 1) as usize;
                        v.push(src[sy * w + sx]);
                    }
                }
                v.sort_by(f32::total_cmp);
                assert_eq!(out[y * w + x], v[12], "({x}, {y})");
            }
        }
    }

    #[test]
    fn median9_matches_sort() {
        // deterministic pseudo-random sets
        let mut seed = 12345u32;
        for _ in 0..2000 {
            let mut v = [0f32; 9];
            for x in &mut v {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *x = (seed >> 24) as f32;
            }
            let mut sorted = v;
            sorted.sort_by(f32::total_cmp);
            assert_eq!(median9(&mut v), sorted[4]);
        }
    }

    #[test]
    fn numpy_median() {
        assert_eq!(median_inplace(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median_inplace(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
    }

    #[test]
    fn numpy_percentile() {
        let v: Vec<f32> = (1..=10).map(|i| i as f32).collect();
        // np.percentile(np.arange(1, 11), [0.5, 50, 99.5]) = 1.045, 5.5, 9.955
        assert!((percentile_inplace(&mut v.clone(), 0.5) - 1.045).abs() < 1e-9);
        assert!((percentile_inplace(&mut v.clone(), 50.0) - 5.5).abs() < 1e-9);
        assert!((percentile_inplace(&mut v.clone(), 99.5) - 9.955).abs() < 1e-9);
        assert_eq!(percentile_inplace(&mut v.clone(), 100.0), 10.0);
    }

    #[test]
    fn otsu_splits_bimodal() {
        let mut v = vec![20u8; 600];
        v.extend(vec![200u8; 400]);
        let t = otsu_u8(&v);
        assert!((20..200).contains(&t), "t = {t}");
        // cv2.threshold returns the lowest level achieving the max: the first class ends at 20
        assert_eq!(t, 20);
    }
}
