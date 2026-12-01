//! Inverse-mapped warps with OpenCV `warpAffine` / `warpPerspective` semantics
//! (`WARP_INVERSE_MAP`, `BORDER_CONSTANT` 0): `dst(x, y) = src(M (x, y))`, where `M` maps
//! destination pixels to source coordinates. Bilinear taps that fall outside the source read
//! 0. OpenCV 5 interpolates bilinearly at full float precision (no 1/32 px quantisation).

use rayon::prelude::*;

use crate::linalg::Mat3;
use crate::plane::{Mask, Plane};

/// Source coordinates of destination pixel (x, y) under `m` (affine if its last row is
/// `0 0 1`).
#[inline]
pub fn map_point(m: &Mat3, x: f64, y: f64) -> (f64, f64) {
    let w = m[2][0] * x + m[2][1] * y + m[2][2];
    let w = if w != 0.0 { 1.0 / w } else { 0.0 };
    ((m[0][0] * x + m[0][1] * y + m[0][2]) * w, (m[1][0] * x + m[1][1] * y + m[1][2]) * w)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp() -> Plane<f32> {
        Plane::from_vec(8, 4, (0..32).map(|i| (i % 8) as f32 * 10.0).collect())
    }

    fn shift(dx: f64) -> Mat3 {
        [[1.0, 0.0, dx], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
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
}
