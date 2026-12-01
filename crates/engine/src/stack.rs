//! Stage 7: warp every frame into a sky stack (aligned on the stars) and a ground stack
//! (aligned on the horizon), each with a per-frame weight mask. Port of the "Warping sky and
//! ground" loop of `main` in `reference/python/milky_way_stack.py`.
//!
//! - Sky: Lanczos-4 `remap` through the frame's sky warp; weight = the frame's own sky
//!   (eroded by `edge` px so its ground never leaks in), remapped bilinearly, > 0.999.
//! - Ground: Lanczos-4 `warpPerspective` through the ground homography; weight = coverage
//!   (a warped plane of ones), > 0.999.
//! - The reference frame goes in unwarped (sky weight: its own eroded sky; ground weight: 1).
//! - Stacks are stored as `f16`, as in the Python (half the memory of `f32`).

use half::f16;
use rayon::prelude::*;

use crate::image::Image;
use crate::linalg::Mat3;
use crate::morph::{Kernel, erode};
use crate::plane::{Mask, Plane};
use crate::stars::SkyWarp;
use crate::warp::{bilinear, remap_lanczos4, warp_linear, warp_perspective_lanczos4};

/// A mask packed 64 pixels to a word (the stack weights: 1 bit instead of 1 byte per pixel).
#[derive(Clone, Debug, PartialEq)]
pub struct BitMask {
    pub width: usize,
    pub height: usize,
    words: Vec<u64>,
}

impl BitMask {
    #[inline]
    pub fn at(&self, i: usize) -> bool {
        (self.words[i / 64] >> (i % 64)) & 1 == 1
    }

    pub fn bytes(&self) -> usize {
        self.words.len() * 8
    }

    pub fn count(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn filled(width: usize, height: usize, v: bool) -> Self {
        let n = width * height;
        let mut words = vec![if v { u64::MAX } else { 0 }; n.div_ceil(64)];
        if v && !n.is_multiple_of(64) {
            *words.last_mut().unwrap() = (1u64 << (n % 64)) - 1;
        }
        Self { width, height, words }
    }

    pub fn get(&self, x: usize, y: usize) -> bool {
        self.at(y * self.width + x)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.width * self.height
    }

    pub fn to_f32(&self) -> Plane<f32> {
        Plane::from_vec(
            self.width,
            self.height,
            (0..self.len()).map(|i| if self.at(i) { 1.0 } else { 0.0 }).collect(),
        )
    }

    pub fn to_mask(&self) -> Mask {
        Mask::from_vec(self.width, self.height, (0..self.len()).map(|i| self.at(i)).collect())
    }
}

impl From<&Mask> for BitMask {
    fn from(m: &Mask) -> Self {
        let mut words = vec![0u64; m.len().div_ceil(64)];
        for (i, &b) in m.data.iter().enumerate() {
            if b {
                words[i / 64] |= 1 << (i % 64);
            }
        }
        Self { width: m.width, height: m.height, words }
    }
}

/// A planar RGB image stored as `f16`.
#[derive(Clone, Debug, PartialEq)]
pub struct HalfImage {
    pub width: usize,
    pub height: usize,
    pub data: HalfStore,
}

impl HalfImage {
    pub fn from_image(img: &Image) -> Self {
        Self {
            width: img.width,
            height: img.height,
            data: img.data.iter().map(|&v| f16::from_f32(v)).collect::<Vec<f16>>().into(),
        }
    }

    pub fn from_planes(width: usize, height: usize, planes: [Plane<f32>; 3]) -> Self {
        let mut data = Vec::with_capacity(width * height * 3);
        for p in &planes {
            data.extend(p.data.iter().map(|&v| f16::from_f32(v)));
        }
        Self { width, height, data: data.into() }
    }

    pub fn plane(&self, c: usize) -> &[f16] {
        let n = self.width * self.height;
        &self.data[c * n..(c + 1) * n]
    }

    pub fn plane_mut(&mut self, c: usize) -> &mut [f16] {
        let n = self.width * self.height;
        &mut self.data[c * n..(c + 1) * n]
    }

    pub fn to_image(&self) -> Image {
        Image::from_planar(self.width, self.height, 3, self.data.iter().map(|v| v.to_f32()).collect())
    }

    /// Zeroed, mapped from a temp file in `scratch` if given.
    pub fn zeroed(width: usize, height: usize, scratch: Option<&std::path::Path>) -> std::io::Result<Self> {
        Ok(Self { width, height, data: HalfStore::zeroed(width * height * 3, scratch)? })
    }
}

/// Backing store of the stacks' `f16` samples (in memory or memory-mapped).
pub type HalfStore = crate::store::Store<f16>;

/// One frame's contribution to a stack.
pub struct Layer {
    pub image: HalfImage,
    pub weight: BitMask,
}

/// Sky and ground stacks of a batch, one layer per frame.
pub struct Stacks {
    pub sky: Vec<Layer>,
    pub ground: Vec<Layer>,
}

impl Stacks {
    /// Approximate memory held, in bytes.
    pub fn bytes(&self) -> usize {
        self.sky.iter().chain(&self.ground).map(|l| l.image.data.len() * 2 + l.weight.bytes()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.sky.is_empty()
    }

    pub fn len(&self) -> usize {
        self.sky.len()
    }
}

/// A frame warped into both stacks.
pub struct Warped {
    pub sky: Layer,
    pub ground: Layer,
}

/// Warp all frames (consumed one at a time, so each frame's f32 copy is freed as soon as its
/// f16 layers exist). `sky_fits[i]` is None for the reference.
pub fn build_stacks(
    frames: Vec<Image>,
    sky_masks: &[Mask],
    sky_fits: &[Option<SkyWarp>],
    ground: &[Mat3],
    edge: usize,
    scratch: Option<&std::path::Path>,
) -> std::io::Result<Stacks> {
    let mut sky = Vec::with_capacity(frames.len());
    let mut grd = Vec::with_capacity(frames.len());
    for (i, f) in frames.into_iter().enumerate() {
        let wf = warp_frame(&f, &sky_masks[i], sky_fits[i].as_ref(), &ground[i], edge, scratch)?;
        drop(f);
        sky.push(wf.sky);
        grd.push(wf.ground);
    }
    Ok(Stacks { sky, ground: grd })
}

/// Each frame's own sky: the reference sky mask moved by the frame's ground homography
/// (nearest, replicated border), the reference's mask as is.
pub fn frame_sky_masks(sky_ref: &Mask, ground: &[Mat3], reference: usize) -> Vec<Mask> {
    let (w, h) = (sky_ref.width, sky_ref.height);
    ground
        .iter()
        .enumerate()
        .map(|(i, g)| {
            if i == reference {
                sky_ref.clone()
            } else {
                crate::warp::warp_mask_forward_replicate(sky_ref, g, w, h)
            }
        })
        .collect()
}

/// Warp one frame. `sky_mask` is the frame's own sky (the reference mask moved by its ground
/// homography); `sky_warp` is None for the reference frame.
/// The layers are stored in memory, or memory-mapped from temp files in `scratch`.
pub fn warp_frame(
    frame: &Image,
    sky_mask: &Mask,
    sky_warp: Option<&SkyWarp>,
    ground_h: &Mat3,
    edge: usize,
    scratch: Option<&std::path::Path>,
) -> std::io::Result<Warped> {
    let (w, h) = (frame.width, frame.height);
    let own_sky = erode(sky_mask, &Kernel::rect(2 * edge + 1, 2 * edge + 1));
    let n = w * h;
    let Some(wp) = sky_warp else {
        let mut sky = HalfImage::zeroed(w, h, scratch)?;
        let mut ground = HalfImage::zeroed(w, h, scratch)?;
        for ((s, g), &v) in sky.data.iter_mut().zip(ground.data.iter_mut()).zip(&frame.data) {
            *s = f16::from_f32(v);
            *g = *s;
        }
        return Ok(Warped {
            sky: Layer { image: sky, weight: BitMask::from(&own_sky) },
            ground: Layer { image: ground, weight: BitMask::filled(w, h, true) },
        });
    };
    // sky: maps as the Python builds them (f64, stored as f32)
    let map = |x: usize, y: usize| {
        let (mx, my) = wp.map(x as f64, y as f64);
        (mx as f32, my as f32)
    };
    let own = own_sky.to_f32();
    let mut sky_w = vec![false; w * h];
    sky_w.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (mx, my) = map(x, y);
            *o = bilinear(&own, mx as f64, my as f64) > 0.999;
        }
    });
    drop(own);
    let cov = warp_linear(&Plane::filled(w, h, 1f32), ground_h, w, h);
    let ground_w = BitMask::from(&cov.map(|v| v > 0.999));
    drop(cov);

    // one channel at a time, each warped result stored as f16 at once: the transient is one
    // channel's copy and its f32 result, not all six
    let mut sky_img = HalfImage::zeroed(w, h, scratch)?;
    let mut ground_img = HalfImage::zeroed(w, h, scratch)?;
    for c in 0..3 {
        let src = Plane::from_vec(w, h, frame.plane(c).to_vec());
        let store = |dst: &mut [f16], p: Plane<f32>| {
            dst.iter_mut().zip(p.data).for_each(|(d, v)| *d = f16::from_f32(v))
        };
        store(&mut sky_img.data[c * n..(c + 1) * n], remap_lanczos4(&src, w, h, &map));
        store(&mut ground_img.data[c * n..(c + 1) * n], warp_perspective_lanczos4(&src, ground_h, w, h));
    }
    Ok(Warped {
        sky: Layer { image: sky_img, weight: BitMask::from(&Mask::from_vec(w, h, sky_w)) },
        ground: Layer { image: ground_img, weight: ground_w },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg::IDENTITY;

    #[test]
    fn bitmask_round_trip() {
        let m = Mask::from_vec(13, 11, (0..143).map(|i| (i * 7919) % 5 < 2).collect());
        let b = BitMask::from(&m);
        assert_eq!(b.to_mask(), m);
        assert_eq!(b.count(), m.count());
        assert_eq!(BitMask::filled(13, 11, true).count(), 143);
    }

    fn frame(w: usize, h: usize) -> Image {
        let mut img = Image::new(w, h, 3);
        for c in 0..3 {
            for (i, v) in img.plane_mut(c).iter_mut().enumerate() {
                *v = ((i % w) as f32 * 0.37 + (i / w) as f32 * 0.11 + c as f32).sin() * 0.25 + 0.5;
            }
        }
        img
    }

    #[test]
    fn mapped_store_matches_memory() {
        let f = frame(40, 30);
        let sky = Mask::from_vec(40, 30, (0..1200).map(|i| i / 40 < 15).collect());
        let shift = [[1.0, 0.0, 1.3], [0.0, 1.0, -0.4], [0.0, 0.0, 1.0]];
        let wp = SkyWarp::new(shift, 40, 30);
        let dir = tempfile::tempdir().unwrap();
        let mem = warp_frame(&f, &sky, Some(&wp), &shift, 1, None).unwrap();
        let map = warp_frame(&f, &sky, Some(&wp), &shift, 1, Some(dir.path())).unwrap();
        assert!(map.sky.image.data.is_mapped());
        assert_eq!(mem.sky.image, map.sky.image);
        assert_eq!(mem.ground.image, map.ground.image);
        assert_eq!(mem.sky.weight, map.sky.weight);
    }

    #[test]
    fn reference_frame_passes_through() {
        let f = frame(40, 30);
        let sky = Mask::from_vec(40, 30, (0..1200).map(|i| i / 40 < 15).collect());
        let wr = warp_frame(&f, &sky, None, &IDENTITY, 2, None).unwrap();
        assert_eq!(wr.sky.image, HalfImage::from_image(&f));
        // eroded by 2: sky rows 0..13 (the top border doesn't erode)
        assert!(wr.sky.weight.get(5, 12) && !wr.sky.weight.get(5, 13));
        assert_eq!(wr.ground.weight.count(), 1200);
    }

    #[test]
    fn shifted_frame_moves_and_loses_coverage_at_the_edge() {
        let f = frame(40, 30);
        let sky = Mask::filled(40, 30, true);
        // reference pixel (x, y) is at (x + 3, y) in this frame
        let shift = [[1.0, 0.0, 3.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let wp = SkyWarp::new(shift, 40, 30);
        let wr = warp_frame(&f, &sky, Some(&wp), &shift, 0, None).unwrap();
        // whole-pixel shifts copy pixels exactly (Lanczos weight 1 at fraction 0)
        let si = wr.sky.image.to_image();
        assert_eq!(si.plane(1)[10 * 40 + 5], half::f16::from_f32(f.plane(1)[10 * 40 + 8]).to_f32());
        let gi = wr.ground.image.to_image();
        assert_eq!(gi.plane(2)[10 * 40 + 5], si.plane(2)[10 * 40 + 5]);
        // the last 3 columns map outside the frame: no weight there
        assert!(wr.ground.weight.get(36, 10) && !wr.ground.weight.get(37, 10));
        assert!(wr.sky.weight.get(36, 10) && !wr.sky.weight.get(37, 10));
    }
}
