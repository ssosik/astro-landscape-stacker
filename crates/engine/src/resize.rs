//! Resampling with OpenCV `cv2.resize` semantics (`INTER_AREA`, `INTER_LINEAR`,
//! `INTER_NEAREST`), so masks and maps derived at reduced scale match the Python prototype.

use rayon::prelude::*;

use crate::plane::{Mask, Plane};

/// `INTER_AREA` (box/area average) to `dw x dh`. Intended for downscaling.
pub fn area(src: &Plane<f32>, dw: usize, dh: usize) -> Plane<f32> {
    area_by(src.width, src.height, dw, dh, |i| src.data[i])
}

/// `INTER_AREA` of a `sw x sh` source read through `get(index)`, so a slice, a mask or a
/// transformed view can be downsampled without first being copied into a full-size plane.
pub fn area_by(sw: usize, sh: usize, dw: usize, dh: usize, get: impl Fn(usize) -> f32 + Sync) -> Plane<f32> {
    let xt = area_tab(sw, dw);
    let yt = area_tab(sh, dh);
    // horizontal pass on every source row
    let mut tmp = vec![0f32; sh * dw];
    tmp.par_chunks_mut(dw).enumerate().for_each(|(y, out)| {
        let base = y * sw;
        for (o, taps) in out.iter_mut().zip(&xt) {
            *o = taps.iter().map(|&(sx, w)| get(base + sx) * w).sum();
        }
    });
    let mut data = vec![0f32; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(dy, out)| {
        for &(sy, w) in &yt[dy] {
            let r = &tmp[sy * dw..(sy + 1) * dw];
            for (o, v) in out.iter_mut().zip(r) {
                *o += v * w;
            }
        }
    });
    Plane::from_vec(dw, dh, data)
}

/// `INTER_AREA` of a 0/1 mask stored as `uint8`. Returns the 0/1 result. OpenCV rounds
/// half up on its integer-factor fast path, and half to even (`saturate_cast`) otherwise.
pub fn area_mask(src: &Mask, dw: usize, dh: usize) -> Mask {
    let integer = src.width.is_multiple_of(dw) && src.height.is_multiple_of(dh);
    let avg = area_by(src.width, src.height, dw, dh, |i| if src.data[i] { 1.0 } else { 0.0 });
    if integer { avg.map(|v| v >= 0.5) } else { avg.map(|v| v.round_ties_even() >= 1.0) }
}

/// OpenCV `computeResizeAreaTab`: for each destination index, the source indices and
/// weights of the source interval it covers.
fn area_tab(ssize: usize, dsize: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = 1.0 / (dsize as f64 / ssize as f64);
    (0..dsize)
        .map(|dx| {
            let fsx1 = dx as f64 * scale;
            let fsx2 = fsx1 + scale;
            let cell = scale.min(ssize as f64 - fsx1);
            let mut sx1 = fsx1.ceil() as i64;
            let sx2 = (fsx2.floor() as i64).min(ssize as i64 - 1);
            sx1 = sx1.min(sx2);
            let mut v = Vec::new();
            if sx1 as f64 - fsx1 > 1e-3 {
                v.push(((sx1 - 1) as usize, ((sx1 as f64 - fsx1) / cell) as f32));
            }
            for sx in sx1..sx2 {
                v.push((sx as usize, (1.0 / cell) as f32));
            }
            if fsx2 - sx2 as f64 > 1e-3 {
                v.push((sx2 as usize, ((fsx2 - sx2 as f64).min(1.0).min(cell) / cell) as f32));
            }
            v
        })
        .collect()
}

/// `INTER_LINEAR` with half-pixel centres and edge clamping.
pub fn linear(src: &Plane<f32>, dw: usize, dh: usize) -> Plane<f32> {
    let tab = |ssize: usize, dsize: usize| -> Vec<(usize, usize, f32)> {
        let scale = 1.0 / (dsize as f64 / ssize as f64);
        (0..dsize)
            .map(|d| {
                let f = ((d as f64 + 0.5) * scale - 0.5) as f32;
                let mut s = f.floor() as i64;
                let mut fr = f - s as f32;
                if s < 0 {
                    s = 0;
                    fr = 0.0;
                }
                if s >= ssize as i64 - 1 {
                    s = ssize as i64 - 1;
                    fr = 0.0;
                }
                let s = s as usize;
                (s, (s + 1).min(ssize - 1), fr)
            })
            .collect()
    };
    let xt = tab(src.width, dw);
    let yt = tab(src.height, dh);
    let mut data = vec![0f32; dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, out)| {
        let (y0, y1, fy) = yt[y];
        let (r0, r1) = (src.row(y0), src.row(y1));
        for (o, &(x0, x1, fx)) in out.iter_mut().zip(&xt) {
            let a = r0[x0] * (1.0 - fx) + r0[x1] * fx;
            let b = r1[x0] * (1.0 - fx) + r1[x1] * fx;
            *o = a * (1.0 - fy) + b * fy;
        }
    });
    Plane::from_vec(dw, dh, data)
}

/// `INTER_NEAREST` (OpenCV's legacy nearest: `floor(dx * src / dst)`).
pub fn nearest<T: Copy + Send + Sync + Default>(src: &Plane<T>, dw: usize, dh: usize) -> Plane<T> {
    let ifx = 1.0 / (dw as f64 / src.width as f64);
    let ify = 1.0 / (dh as f64 / src.height as f64);
    let xs: Vec<usize> = (0..dw).map(|x| ((x as f64 * ifx).floor() as usize).min(src.width - 1)).collect();
    let mut data = vec![T::default(); dw * dh];
    data.par_chunks_mut(dw).enumerate().for_each(|(y, out)| {
        let sy = ((y as f64 * ify).floor() as usize).min(src.height - 1);
        let row = src.row(sy);
        for (o, &sx) in out.iter_mut().zip(&xs) {
            *o = row[sx];
        }
    });
    Plane::from_vec(dw, dh, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_fractional_factor_conserves_mean() {
        let src = Plane::from_vec(7, 1, (0..7).map(|v| v as f32).collect());
        let d = area(&src, 3, 1);
        // each output covers 7/3 source pixels
        // cv2.resize(np.arange(7.)[None], (3, 1), interpolation=cv2.INTER_AREA)
        let expect = [0.71428573, 3.0, 5.2857146];
        for (a, b) in d.data.iter().zip(expect) {
            assert!((a - b).abs() < 1e-5, "{:?}", d.data);
        }
        let mean_in: f32 = src.data.iter().sum::<f32>() / 7.0;
        let mean_out: f32 = d.data.iter().sum::<f32>() / 3.0;
        assert!((mean_in - mean_out).abs() < 1e-5);
    }

    #[test]
    fn area_integer_factor_is_block_mean() {
        let src = Plane::from_vec(4, 2, vec![1.0, 3.0, 5.0, 7.0, 3.0, 5.0, 7.0, 9.0]);
        let d = area(&src, 2, 1);
        assert_eq!(d.data, vec![3.0, 7.0]);
    }

    #[test]
    fn area_mask_integer_factor_rounds_half_up() {
        // cv2.resize(np.array([[1,1,1,1],[0,0,1,0]], np.uint8), (2, 1), INTER_AREA) == [[1, 1]]
        let m = Mask::from_vec(4, 2, vec![true, true, true, true, false, false, true, false]);
        assert_eq!(area_mask(&m, 2, 1).data, vec![true, true]);
    }

    #[test]
    fn linear_upsample_interpolates_and_clamps() {
        let src = Plane::from_vec(2, 1, vec![0.0, 1.0]);
        let d = linear(&src, 4, 1);
        // centres at -0.25, 0.25, 0.75, 1.25 in source coordinates
        assert_eq!(d.data, vec![0.0, 0.25, 0.75, 1.0]);
    }

    #[test]
    fn nearest_upsample_repeats() {
        let src = Plane::from_vec(2, 1, vec![1u32, 2]);
        assert_eq!(nearest(&src, 4, 2).data, vec![1, 1, 2, 2, 1, 1, 2, 2]);
    }
}
