//! Stars, handled on their own (M4). With `separate`, the stack's star layer (made once by
//! `engine::starless`) is taken out before the adjustment layers, so sky edits (background,
//! colour, contrast) act on the starless image, and added back, processed, in linear light
//! before the stretch. With every setting at its default the result is the image unchanged.
//!
//! - **Reduce** shrinks stars: it blends each star-layer pixel from the star layer `S` (0) to a
//!   fully reduced layer `E` (1), `S − w · (S − E)` with `w = 1 − (1 − reduce)²` (eased). `E` (`reduced_layer`, made once per
//!   stack at full size) narrows every star while keeping its peak — each pixel scaled by
//!   `(y / peak)^3`, `y` its brightness and `peak` the brightest within a few pixels, so a
//!   Gaussian star's width shrinks by half whatever its brightness — then fades what is left of
//!   its halo (`x · (x / (x + 0.05))²`, normalised). The blend is linear, so the preview (made
//!   from both layers reduced in size) and the export (full size) agree. Without `E` (still
//!   loading), the halo fade alone stands in (`(x / (x + 0.05))^(4·reduce)`).
//! - **Brightness** in stops; **saturation** about each star pixel's luminance.

use serde::{Deserialize, Serialize};

/// What the image shows (for checking the split; not saved by the server).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StarView {
    #[default]
    All,
    Starless,
    Stars,
}

/// The star settings (`Project::stars`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Stars {
    /// Take the stars out before the layers and add them back after.
    pub separate: bool,
    /// 0..1: shrink stars (dim halos fade more than cores).
    pub reduce: f32,
    /// Stops.
    pub brightness: f32,
    /// −1 (white) .. +1.
    pub saturation: f32,
    pub view: StarView,
}

impl Stars {
    /// A star layer pixel (normalised linear), processed; `e`: the fully reduced layer's pixel,
    /// when it is at hand (else the halo fade stands in for Reduce).
    #[inline]
    pub fn process(&self, s: [f32; 3], e: Option<[f32; 3]>) -> [f32; 3] {
        let gain = 2f32.powf(self.brightness);
        let mut s = s;
        if self.reduce > 0.0 {
            match e {
                Some(e) => {
                    // eased: halfway along the slider is three quarters of the way, since a star
                    // half-way blended still shows its full width, faintly
                    let w = 1.0 - (1.0 - self.reduce.min(1.0)).powi(2);
                    s = std::array::from_fn(|c| (s[c] - w * (s[c] - e[c])).max(0.0))
                }
                None => {
                    let g = 4.0 * self.reduce;
                    s = s.map(|x| if x > 0.0 { x * (x / (x + 0.05)).powf(g) } else { 0.0 });
                }
            }
        }
        if self.saturation != 0.0 {
            let y = 0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2];
            let f = (1.0 + self.saturation).max(0.0);
            s = s.map(|v| (y + (v - y) * f).max(0.0));
        }
        s.map(|v| v * gain)
    }
}

/// The largest value within `r` pixels down each column.
fn max_filter(p: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0.0; p.len()];
    for y in 0..h {
        let (a, b) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            out[y * w + x] = (a..b).map(|yy| p[yy * w + x]).fold(f32::MIN, f32::max);
        }
    }
    out
}

/// The largest value within `r` pixels along each row.
fn max_filter_rows(p: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0.0; p.len()];
    for y in 0..h {
        let row = &p[y * w..(y + 1) * w];
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r + 1).min(w));
            out[y * w + x] = row[a..b].iter().copied().fold(f32::MIN, f32::max);
        }
    }
    out
}

/// How far (pixels) to look for a star's peak: the size of a large star, by the image's width
/// (4 at 7000 pixels).
pub fn peak_radius(width: usize) -> usize {
    (width / 1750).clamp(2, 8)
}

/// The fully reduced star layer (`E`, Reduce 1) of a star layer: three planes of `w × h` linear
/// values; `top` normalises them (the stretch's reference white), `radius` from `peak_radius`.
pub fn reduced_layer(planes: [&[f32]; 3], w: usize, h: usize, top: f32, radius: usize) -> [Vec<f32>; 3] {
    let n = w * h;
    // each pixel's brightness (normalised), and the brightest within the radius (a square)
    let t = top.max(1e-12);
    let y: Vec<f32> = (0..n).map(|i| (0..3).map(|c| planes[c][i].max(0.0) / t).fold(0.0, f32::max)).collect();
    let peak = max_filter(&max_filter_rows(&y, w, h, radius), w, h, radius);
    std::array::from_fn(|c| {
        (0..n)
            .map(|i| {
                let v = planes[c][i].max(0.0);
                if v <= 0.0 || peak[i] <= 0.0 {
                    return 0.0;
                }
                // narrower, peak kept: (y / peak)^(k − 1) with k = 4
                let f = (y[i] / peak[i]).clamp(0.0, 1.0).powi(3);
                let x = v * f / t;
                // then the halo's remains fade
                x * (x / (x + 0.05)).powi(2) * t
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pixels above `t` (the star's size).
    fn area(p: &[f32], t: f32) -> usize {
        p.iter().filter(|&&v| v > t).count()
    }

    #[test]
    fn brightness_and_colour() {
        let s = Stars { brightness: 1.0, ..Default::default() };
        assert_eq!(s.process([0.1, 0.2, 0.3], None), [0.2, 0.4, 0.6]);
        let grey = Stars { saturation: -1.0, ..Default::default() }.process([0.4, 0.2, 0.1], None);
        assert!((grey[0] - grey[2]).abs() < 1e-6);
    }

    #[test]
    fn defaults_change_nothing() {
        assert_eq!(Stars::default().process([0.3, 0.2, 0.1], None), [0.3, 0.2, 0.1]);
    }

    #[test]
    fn reduce_blends_towards_the_reduced_layer() {
        let near = |a: [f32; 3], b: f32| a.iter().all(|v| (v - b).abs() < 1e-6);
        let half = Stars { reduce: 0.5, ..Default::default() };
        // eased: halfway along is three quarters of the way
        assert!(near(half.process([1.0; 3], Some([0.2; 3])), 0.4));
        let full = Stars { reduce: 1.0, ..Default::default() };
        assert!(near(full.process([1.0; 3], Some([0.2; 3])), 0.2));
        assert_eq!(Stars::default().process([1.0; 3], Some([0.2; 3])), [1.0; 3]);
    }

    #[test]
    fn reduce_fades_halos_more_than_cores() {
        let s = Stars { reduce: 1.0, ..Default::default() };
        let (core, halo) = (s.process([1.0; 3], None)[0], s.process([0.05; 3], None)[0]);
        assert!(core > 0.8, "core kept: {core}");
        assert!(halo < 0.05 * 0.1, "halo mostly gone: {halo}");
        let half = Stars { reduce: 0.5, ..Default::default() }.process([0.05; 3], None)[0];
        assert!(half > halo && half < 0.05, "half way");
    }

    /// A Gaussian star of width `sigma` and peak `a` on a 41×41 layer.
    fn star(a: f32, sigma: f32) -> Vec<f32> {
        (0..41 * 41)
            .map(|i| {
                let (x, y) = ((i % 41) as f32 - 20.0, (i / 41) as f32 - 20.0);
                a * (-(x * x + y * y) / (2.0 * sigma * sigma)).exp()
            })
            .collect()
    }

    #[test]
    fn the_reduced_layer_narrows_bright_and_faint_stars_alike() {
        for a in [5.0, 0.3] {
            let s = star(a, 3.0);
            let e = reduced_layer([&s, &s, &s], 41, 41, 1.0, 4);
            // the peak stays (less the halo fade), the star gets smaller
            assert!(e[0][20 * 41 + 20] > 0.8 * a * (a / (a + 0.05)).powi(2), "peak of {a}");
            let (before, after) = (area(&s, 0.05 * a), area(&e[0], 0.05 * a));
            assert!(after * 3 < before, "star {a}: {before} → {after} pixels");
        }
    }
}
