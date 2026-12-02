//! The star layer of a stack (M4): what small bright features (stars) add to the sky, so the
//! sky can be edited without them and the stars treated on their own.
//!
//! Per channel: a grey-level opening (min filter, then max filter, square, `2r + 1` across)
//! removes bright features smaller than the window while keeping larger structure (the Milky
//! Way, the treeline); a box blur of the same size smooths its blocky result, and the smaller of
//! that and the image is the starless estimate. The star layer is the difference, kept only in
//! the sky (times the soft matte) and only above a noise threshold (3 robust sigmas of the
//! difference over the sky), so the starless sky keeps its grain. `image − stars` is then the
//! starless image, and adding the stars back restores the image exactly.

use rayon::prelude::*;

use crate::blur::separable;
use crate::image::Image;
use crate::morph::max_filter;
use crate::plane::Plane;

/// One channel's star layer. The opening and the smoothing see the clear sky only (matte > 0.95):
/// ground pixels don't lower the min filter or raise the max filter, and the blur averages sky
/// pixels only, so the bright sky beside the treeline (or in canopy gaps) isn't taken for stars.
fn channel(p: &Plane<f32>, matte: &Plane<f32>, k: usize) -> Plane<f32> {
    // clearly sky only: the matte's soft edge (part tree, darker) would pull the min filter
    // down for the clean sky beside it and show the skyline as a line of "stars"
    let sky: Vec<bool> = matte.data.iter().map(|&m| m > 0.95).collect();
    // erosion = −max(−x); ground counts as +∞ there
    let neg = Plane::from_vec(
        p.width,
        p.height,
        p.data.iter().zip(&sky).map(|(&v, &s)| if s { -v } else { f32::NEG_INFINITY }).collect(),
    );
    let eroded = max_filter(&neg, k, k).map(|v| -v);
    // dilation of the eroded sky; ground counts as −∞
    let eroded = Plane::from_vec(
        p.width,
        p.height,
        eroded
            .data
            .iter()
            .zip(&sky)
            .map(|(&v, &s)| if s && v.is_finite() { v } else { f32::NEG_INFINITY })
            .collect(),
    );
    let opened = max_filter(&eroded, k, k);
    // smooth over sky pixels only (normalised box blur)
    let boxk = vec![1.0 / k as f32; k];
    let valid: Vec<f32> =
        opened.data.iter().zip(&sky).map(|(&v, &s)| (s && v.is_finite()) as u8 as f32).collect();
    let weighted = Plane::from_vec(
        p.width,
        p.height,
        opened.data.iter().zip(&valid).map(|(&v, &w)| if w > 0.0 { v } else { 0.0 }).collect(),
    );
    let num = separable(&weighted, &boxk, &boxk);
    let den = separable(&Plane::from_vec(p.width, p.height, valid), &boxk, &boxk);
    let smooth = Plane::from_vec(
        p.width,
        p.height,
        num.data
            .iter()
            .zip(&den.data)
            .zip(&p.data)
            .map(|((&n, &d), &v)| if d > 1e-3 { n / d } else { v })
            .collect(),
    );
    let diff: Vec<f32> =
        p.data.par_iter().zip(&smooth.data).map(|(&v, &s)| (v - s.min(v)).max(0.0)).collect();
    // noise level of the difference over the sky (a sample is enough)
    let step = (diff.len() / 200_000).max(1);
    let mut sample: Vec<f32> =
        (0..diff.len()).step_by(step).filter(|&i| matte.data[i] > 0.9).map(|i| diff[i]).collect();
    let thr = if sample.is_empty() {
        0.0
    } else {
        let mid = sample.len() / 2;
        let med = *sample.select_nth_unstable_by(mid, f32::total_cmp).1;
        let mut dev: Vec<f32> = sample.iter().map(|v| (v - med).abs()).collect();
        let mad = *dev.select_nth_unstable_by(mid, f32::total_cmp).1;
        med + 3.0 * 1.4826 * mad
    };
    let data = diff
        .par_iter()
        .zip(&matte.data)
        .zip(&sky)
        .map(|((&d, &m), &s)| if s && d > thr { d * m.clamp(0.0, 1.0) } else { 0.0 })
        .collect();
    Plane::from_vec(p.width, p.height, data)
}

/// The window half-size for an image `width` px wide: features up to about `2r + 1` px across
/// count as stars.
pub fn radius_for(width: usize) -> usize {
    (width / 1000).clamp(3, 12)
}

/// The star layer of `img` (linear), given its sky matte (1 = sky). Same size, 3 channels.
pub fn star_layer(img: &Image, matte: &Plane<f32>, r: usize) -> Image {
    let (w, h) = (img.width, img.height);
    let k = 2 * r + 1;
    let mut out = Image::new(w, h, 3);
    for c in 0..3 {
        let p = Plane::from_vec(w, h, img.plane(c).to_vec());
        let stars = channel(&p, matte, k);
        out.plane_mut(c).copy_from_slice(&stars.data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_out_structure_and_ground_kept() {
        let (w, h) = (200, 120);
        let mut img = Image::new(w, h, 3);
        let mut seed = 5u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.002;
                // sky gradient + a broad band (the Milky Way) above a ground at y >= 90
                let band = 0.05 * (-((x as f32 - 100.0) / 25.0).powi(2)).exp();
                let v = if y < 90 { 0.1 + 0.0005 * y as f32 + band + noise } else { 0.01 + noise };
                for c in 0..3 {
                    img.plane_mut(c)[y * w + x] = v;
                }
            }
        }
        // stars: 3x3 bright dots in the sky, and one bright speck in the ground
        for &(x, y) in &[(30usize, 20usize), (100, 40), (170, 70)] {
            for dy in 0..3 {
                for dx in 0..3 {
                    for c in 0..3 {
                        img.plane_mut(c)[(y + dy) * w + x + dx] += 0.5;
                    }
                }
            }
        }
        for c in 0..3 {
            img.plane_mut(c)[100 * w + 50] += 0.5;
        }
        let matte = Plane::from_vec(w, h, (0..w * h).map(|i| if i / w < 90 { 1.0 } else { 0.0 }).collect());
        let stars = star_layer(&img, &matte, 3);
        let at = |x: usize, y: usize| stars.plane(1)[y * w + x];
        assert!(at(101, 41) > 0.45, "a star's centre: {}", at(101, 41));
        assert!(at(100, 20) < 0.01, "the Milky Way band stays in the starless image");
        assert_eq!(at(50, 100), 0.0, "nothing taken from the ground");
        assert_eq!(at(60, 60), 0.0, "plain sky, noise kept in the starless image");
        assert_eq!(at(60, 89), 0.0, "the sky right above the ground is not a star");
        // starless = image − stars has no star left
        let starless = img.plane(1)[41 * w + 101] - at(101, 41);
        assert!((starless - img.plane(1)[41 * w + 110]).abs() < 0.02, "{starless}");
    }
}
