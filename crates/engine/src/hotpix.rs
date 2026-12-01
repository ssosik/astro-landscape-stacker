//! Stage 3: hot-pixel repair across frames. Port of `fix_hot_pixels`.
//!
//! A pixel far above its 3x3 neighbourhood in *every* frame is a sensor defect: stars move
//! between frames (and the ground moves on a tracker), so they never qualify. Such pixels are
//! replaced, in each frame and channel, by the 3x3 median of that channel.

use rayon::prelude::*;

use crate::Image;
use crate::filters::{median_inplace, median3, median3_at};

pub struct HotPixels {
    /// Pixel indices (`y * width + x`) that were repaired.
    pub pixels: Vec<usize>,
    /// The robust noise level of the excess map, and the threshold used.
    pub noise: f32,
    pub threshold: f32,
}

/// Find and repair hot pixels in place. `k` is the threshold in robust sigmas (Python: 8.0);
/// the threshold never drops below 0.002 of full scale.
pub fn fix_hot_pixels(frames: &mut [Image], k: f32) -> HotPixels {
    assert!(!frames.is_empty());
    let (w, h) = (frames[0].width, frames[0].height);
    assert!(frames.iter().all(|f| f.width == w && f.height == h && f.channels == 3), "frame shapes differ");

    // excess = min over frames of (grey - median3(grey)), grey = channel mean
    let mut excess: Option<Vec<f32>> = None;
    for f in frames.iter() {
        let (r, g, b) = (f.plane(0), f.plane(1), f.plane(2));
        // NumPy's float32 mean over 3 values: (r + g + b) / 3 in float32
        let grey: Vec<f32> = (0..w * h).into_par_iter().map(|i| (r[i] + g[i] + b[i]) / 3.0).collect();
        let med = median3(&grey, w, h);
        let e: Vec<f32> = grey.par_iter().zip(&med).map(|(a, m)| a - m).collect();
        excess = Some(match excess {
            None => e,
            Some(mut acc) => {
                acc.par_iter_mut().zip(&e).for_each(|(a, v)| *a = a.min(*v));
                acc
            }
        });
    }
    let excess = excess.unwrap();

    // noise = 1.4826 * MAD(excess)
    let mut tmp = excess.clone();
    let center = median_inplace(&mut tmp);
    tmp.par_iter_mut().zip(&excess).for_each(|(t, e)| *t = (e - center).abs());
    let noise = 1.4826 * median_inplace(&mut tmp);
    drop(tmp);
    let threshold = (k * noise).max(0.002);

    let pixels: Vec<usize> =
        excess.par_iter().enumerate().filter(|(_, e)| **e > threshold).map(|(i, _)| i).collect();

    if !pixels.is_empty() {
        frames.par_iter_mut().for_each(|f| {
            for c in 0..3 {
                // medians from the unmodified channel first, then write (neighbouring hot
                // pixels must not see each other's repairs, as in the Python version)
                let src = f.plane(c);
                let meds: Vec<f32> = pixels.iter().map(|&i| median3_at(src, w, h, i % w, i / w)).collect();
                let dst = f.plane_mut(c);
                for (&i, m) in pixels.iter().zip(meds) {
                    dst[i] = m;
                }
            }
        });
    }
    HotPixels { pixels, noise, threshold }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noisy frames with one fixed hot pixel and one "star" that moves between frames.
    fn frames() -> Vec<Image> {
        let (w, h) = (40, 30);
        let mut seed = 7u32;
        (0..4)
            .map(|k| {
                let mut img = Image::new(w, h, 3);
                for v in &mut img.data {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *v = 0.05 + (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.002;
                }
                for c in 0..3 {
                    img.plane_mut(c)[10 * w + 12] = 0.6; // hot pixel, same place every frame
                    img.plane_mut(c)[20 * w + 5 + 3 * k] = 0.9; // star, moves
                }
                img
            })
            .collect()
    }

    #[test]
    fn repairs_fixed_defect_not_moving_star() {
        let mut f = frames();
        let w = f[0].width;
        let r = fix_hot_pixels(&mut f, 8.0);
        assert_eq!(r.pixels, vec![10 * w + 12]);
        for (k, img) in f.iter().enumerate() {
            assert!(img.plane(0)[10 * w + 12] < 0.06, "hot pixel repaired");
            assert_eq!(img.plane(1)[20 * w + 5 + 3 * k], 0.9, "star untouched");
        }
    }
}
