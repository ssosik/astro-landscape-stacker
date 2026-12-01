//! Inverse-mapped warps with OpenCV `warpAffine` / `warpPerspective` semantics
//! (`WARP_INVERSE_MAP`, `BORDER_CONSTANT` 0): `dst(x, y) = src(M (x, y))`, where `M` maps
//! destination pixels to source coordinates. Bilinear taps that fall outside the source read
//! 0. OpenCV 5 interpolates bilinearly at full float precision (no 1/32 px quantisation).

use rayon::prelude::*;

use crate::linalg::Mat3;
use crate::plane::{Mask, Plane};

/// Bilinear sample with constant-0 border.
#[inline]
pub fn bilinear(src: &Plane<f32>, sx: f64, sy: f64) -> f32 {
    let x0 = sx.floor();
    let y0 = sy.floor();
    let fx = (sx - x0) as f32;
    let fy = (sy - y0) as f32;
    let (x0, y0) = (x0 as i64, y0 as i64);
    let (w, h) = (src.width as i64, src.height as i64);
    if x0 < -1 || y0 < -1 || x0 >= w || y0 >= h {
        return 0.0;
    }
    let at = |x: i64, y: i64| -> f32 {
        if x < 0 || y < 0 || x >= w || y >= h { 0.0 } else { src.data[(y * w + x) as usize] }
    };
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1, y0) * fx;
    let bot = at(x0, y0 + 1) * (1.0 - fx) + at(x0 + 1, y0 + 1) * fx;
    top * (1.0 - fy) + bot * fy
}

// ---------------------------------------------------------------- Lanczos-4 (8x8)
//
// OpenCV's INTER_LANCZOS4 (remap and warpPerspective) quantises source positions to 1/32 px:
// `X = cvRound(x * 32)`, integer part `X >> 5`, fraction index `X & 31`, and weights from a
// table of `interpolateLanczos4(k / 32)` (rows times columns, in f32).

/// `interpolateLanczos4(x)` from `modules/imgproc/src/imgwarp.cpp`.
fn lanczos4_coeffs(x: f32) -> [f32; 8] {
    const S45: f64 = std::f64::consts::FRAC_1_SQRT_2;
    const CS: [[f64; 2]; 8] = [
        [1.0, 0.0],
        [-S45, -S45],
        [0.0, 1.0],
        [S45, -S45],
        [-1.0, 0.0],
        [S45, S45],
        [0.0, -1.0],
        [-S45, S45],
    ];
    let mut c = [0f32; 8];
    if x < f32::EPSILON {
        c[3] = 1.0;
        return c;
    }
    let y0 = -(x as f64 + 3.0) * std::f64::consts::PI * 0.25;
    let (s0, c0) = (y0.sin(), y0.cos());
    let mut sum = 0f32;
    for (i, v) in c.iter_mut().enumerate() {
        let y = -(x as f64 + 3.0 - i as f64) * std::f64::consts::PI * 0.25;
        *v = ((CS[i][0] * s0 + CS[i][1] * c0) / (y * y)) as f32;
        sum += *v;
    }
    let inv = 1.0 / sum;
    c.map(|v| v * inv)
}

/// Lanczos-4 sample of a plane at fixed-point position (`X`, `Y` in 1/32 px), constant-0
/// border, with OpenCV's summation (`remapLanczos4`).
#[inline]
#[allow(clippy::needless_range_loop)] // mirrors OpenCV's indexed 8x8 loops
pub fn lanczos4_fixed(src: &Plane<f32>, fx: i64, fy: i64) -> f32 {
    let tab = lanczos4_table();
    let ((ix, ax), (iy, ay)) = (split32(fx), split32(fy));
    let (sx, sy) = (ix - 3, iy - 3);
    let (w, h) = (src.width as i64, src.height as i64);
    let (wx, wy) = (&tab[ax], &tab[ay]);
    if sx >= 0 && sy >= 0 && sx + 8 <= w && sy + 8 <= h {
        let mut sum = 0f32;
        for r in 0..8 {
            let row = &src.data[((sy + r as i64) * w + sx) as usize..][..8];
            let wr = wy[r];
            let k: [f32; 8] = std::array::from_fn(|c| wr * wx[c]);
            sum += row[0] * k[0]
                + row[1] * k[1]
                + row[2] * k[2]
                + row[3] * k[3]
                + row[4] * k[4]
                + row[5] * k[5]
                + row[6] * k[6]
                + row[7] * k[7];
        }
        return sum;
    }
    if sx >= w || sx + 8 <= 0 || sy >= h || sy + 8 <= 0 {
        return 0.0;
    }
    let mut sum = 0f32;
    for r in 0..8 {
        let yy = sy + r as i64;
        if yy < 0 || yy >= h {
            continue;
        }
        for c in 0..8 {
            let xx = sx + c as i64;
            if xx >= 0 && xx < w {
                sum += src.data[(yy * w + xx) as usize] * (wy[r] * wx[c]);
            }
        }
    }
    sum
}

fn lanczos4_table() -> &'static [[f32; 8]; 32] {
    static TAB: std::sync::OnceLock<[[f32; 8]; 32]> = std::sync::OnceLock::new();
    TAB.get_or_init(|| std::array::from_fn(|i| lanczos4_coeffs(i as f32 * (1.0 / 32.0))))
}

/// Source coordinates of destination pixel (x, y) under `m` (affine if its last row is
/// `0 0 1`).
#[inline]
pub fn map_point(m: &Mat3, x: f64, y: f64) -> (f64, f64) {
    let w = m[2][0] * x + m[2][1] * y + m[2][2];
    let w = if w != 0.0 { 1.0 / w } else { 0.0 };
    ((m[0][0] * x + m[0][1] * y + m[0][2]) * w, (m[1][0] * x + m[1][1] * y + m[1][2]) * w)
}

/// Nearest-neighbour source pixel (column, row) of destination (x, y), rounded as OpenCV
/// does: ties to even in `warpAffine`, half up in `warpPerspective`. May lie outside.
#[inline]
pub fn nearest_coord(m: &Mat3, x: f64, y: f64, perspective: bool) -> (f64, f64) {
    let (sx, sy) = map_point(m, x, y);
    if perspective {
        ((sx + 0.5).floor(), (sy + 0.5).floor())
    } else {
        (sx.round_ties_even(), sy.round_ties_even())
    }
}

/// Nearest-neighbour index with OpenCV's rounding: ties to even in `warpAffine`, half up in
/// `warpPerspective`. None when outside the source.
#[inline]
pub fn nearest_index(m: &Mat3, w: usize, h: usize, x: f64, y: f64, perspective: bool) -> Option<usize> {
    let (sx, sy) = map_point(m, x, y);
    let (ix, iy) = if perspective {
        ((sx + 0.5).floor(), (sy + 0.5).floor())
    } else {
        (sx.round_ties_even(), sy.round_ties_even())
    };
    if ix < 0.0 || iy < 0.0 || ix >= w as f64 || iy >= h as f64 {
        return None;
    }
    Some(iy as usize * w + ix as usize)
}

/// `cv2.remap(src, mx, my, INTER_LANCZOS4, BORDER_CONSTANT, 0)` with `f32` maps produced
/// per pixel by `map` (destination (x, y) → source coordinates).
pub fn remap_lanczos4(
    src: &Plane<f32>,
    dw: usize,
    dh: usize,
    map: &(dyn Fn(usize, usize) -> (f32, f32) + Sync),
) -> Plane<f32> {
    let mut data = vec![0f32; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (mx, my) = map(x, y);
            let fx = (mx * 32.0).round_ties_even() as i64;
            let fy = (my * 32.0).round_ties_even() as i64;
            *o = lanczos4_fixed(src, fx, fy);
        }
    });
    Plane::from_vec(dw, dh, data)
}

/// Split a fixed-point (1/32 px) coordinate into OpenCV's integer cell and fraction index.
#[inline]
fn split32(v: i64) -> (i64, usize) {
    (v >> 5, (v & 31) as usize)
}

/// Bilinear warp of `src` into a `dw x dh` destination.
pub fn warp_linear(src: &Plane<f32>, m: &Mat3, dw: usize, dh: usize) -> Plane<f32> {
    let mut data = vec![0f32; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (sx, sy) = map_point(m, x as f64, y as f64);
            *o = bilinear(src, sx, sy);
        }
    });
    Plane::from_vec(dw, dh, data)
}

/// Nearest-neighbour warp of a mask into a `dw x dh` destination (outside = clear), rounding
/// as `warpPerspective` (`perspective`) or `warpAffine` does.
pub fn warp_mask(src: &Mask, m: &Mat3, dw: usize, dh: usize, perspective: bool) -> Mask {
    let mut data = vec![false; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = nearest_index(m, src.width, src.height, x as f64, y as f64, perspective)
                .is_some_and(|i| src.data[i]);
        }
    });
    Mask::from_vec(dw, dh, data)
}

/// `cv2.warpPerspective(mask, m, (dw, dh), INTER_NEAREST, BORDER_REPLICATE)` (forward map,
/// no `WARP_INVERSE_MAP`): `dst(x) = src(inv(m) x)`, with coordinates outside the source
/// clamped to its edge.
pub fn warp_mask_forward_replicate(src: &Mask, m: &Mat3, dw: usize, dh: usize) -> Mask {
    let inv = crate::linalg::inv3(m).unwrap_or(crate::linalg::IDENTITY);
    let (w, h) = (src.width as f64, src.height as f64);
    let mut data = vec![false; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (ix, iy) = nearest_coord(&inv, x as f64, y as f64, true);
            let ix = ix.clamp(0.0, w - 1.0) as usize;
            let iy = iy.clamp(0.0, h - 1.0) as usize;
            *o = src.data[iy * src.width + ix];
        }
    });
    Mask::from_vec(dw, dh, data)
}

/// `cv2.warpPerspective(src, m, (dw, dh), INTER_LANCZOS4 | WARP_INVERSE_MAP, BORDER_CONSTANT)`.
pub fn warp_perspective_lanczos4(src: &Plane<f32>, m: &Mat3, dw: usize, dh: usize) -> Plane<f32> {
    let mut data = vec![0f32; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        let yf = y as f64;
        let (x0, y0, w0) = (m[0][1] * yf + m[0][2], m[1][1] * yf + m[1][2], m[2][1] * yf + m[2][2]);
        for (x, o) in row.iter_mut().enumerate() {
            let xf = x as f64;
            let w = w0 + m[2][0] * xf;
            let w = if w != 0.0 { 32.0 / w } else { 0.0 };
            let clamp = |v: f64| v.clamp(i32::MIN as f64, i32::MAX as f64).round_ties_even() as i64;
            let fx = clamp((x0 + m[0][0] * xf) * w);
            let fy = clamp((y0 + m[1][0] * xf) * w);
            *o = lanczos4_fixed(src, fx, fy);
        }
    });
    Plane::from_vec(dw, dh, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanczos4_matches_opencv() {
        let src = probe_src();
        let shifted = |dx: f32| remap_lanczos4(&src, 24, 16, &|x, y| (x as f32 + dx, y as f32));
        // values from cv2.remap / cv2.warpPerspective (INTER_LANCZOS4) on OpenCV 5.1
        assert!((shifted(0.3).get(10, 8) - 1.1815114).abs() < 2e-6, "{}", shifted(0.3).get(10, 8));
        // positions are quantised to 1/32 px: 0.01 px and the 1/64 px tie round to 0
        assert_eq!(shifted(0.01), src);
        assert_eq!(shifted(1.0 / 64.0), src);
        let m = [[1.0, 0.0, 0.3], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let p = warp_perspective_lanczos4(&src, &m, 24, 16);
        assert!((p.get(10, 8) - 1.1815114).abs() < 2e-6);
        assert!((p.get(23, 8) - 0.8514521).abs() < 2e-6, "edge {}", p.get(23, 8));
    }

    #[test]
    fn matches_opencv_subpixel_and_borders() {
        // values from cv2.warpAffine(..., INTER_LINEAR | WARP_INVERSE_MAP) on OpenCV 5.1
        let d = warp_linear(&ramp(), &shift(0.01), 8, 4);
        let expect = [0.1, 10.1, 20.1, 30.1, 40.1, 50.1, 60.1, 69.3];
        for (a, b) in d.row(1).iter().zip(expect) {
            assert!((a - b).abs() < 1e-4, "{:?}", d.row(1));
        }
        assert_eq!(
            warp_linear(&ramp(), &shift(-0.5), 8, 4).row(1),
            &[0.0, 5.0, 15.0, 25.0, 35.0, 45.0, 55.0, 65.0]
        );
        assert_eq!(
            warp_linear(&ramp(), &shift(6.5), 8, 4).row(1),
            &[65.0, 35.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn nearest_rounding_like_opencv() {
        let mut m = Mask::filled(8, 4, false);
        for y in 0..4 {
            m.set(3, y, true);
        }
        let row = |mm: &Mask| mm.row(1).iter().map(|&b| b as u8).collect::<Vec<_>>();
        // affine, ties to even: 2.5 -> 2, 3.5 -> 4: column 3 is never picked
        assert_eq!(row(&warp_mask(&m, &shift(0.5), 8, 4, false)), vec![0; 8]);
        assert_eq!(row(&warp_mask(&m, &shift(0.49), 8, 4, false)), vec![0, 0, 0, 1, 0, 0, 0, 0]);
        // perspective, half up: 2.5 -> 3
        assert_eq!(row(&warp_mask(&m, &shift(0.5), 8, 4, true)), vec![0, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(row(&warp_mask(&m, &shift(-0.5), 8, 4, true)), vec![0, 0, 0, 1, 0, 0, 0, 0]);
    }

    /// The 24x16 test image of the OpenCV probe: sin(0.7 x) + cos(0.5 y) + 0.1 x.
    fn probe_src() -> Plane<f32> {
        let (w, h) = (24, 16);
        Plane::from_vec(
            w,
            h,
            (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as f32, (i / w) as f32);
                    (x * 0.7).sin() + (y * 0.5).cos() + 0.1 * x
                })
                .collect(),
        )
    }

    fn ramp() -> Plane<f32> {
        Plane::from_vec(8, 4, (0..32).map(|i| (i % 8) as f32 * 10.0).collect())
    }

    fn shift(dx: f64) -> Mat3 {
        [[1.0, 0.0, dx], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    }
}
