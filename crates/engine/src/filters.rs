//! Image filters on single planes (`width * height` `f32`, row-major).

use rayon::prelude::*;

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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn numpy_median() {
        assert_eq!(median_inplace(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median_inplace(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
    }
}
