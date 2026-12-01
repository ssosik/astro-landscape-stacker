//! Planar linear-light float images.

use rayon::prelude::*;

use crate::store::Store;

/// A linear-light RGB (or single-channel) image stored planar: `channels` planes of
/// `width * height` `f32` values, row-major. 1.0 is the white level of the source.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    /// In memory, or memory-mapped from a scratch file (see `into_scratch`).
    pub data: Store<f32>,
}

impl Image {
    /// Build from interleaved samples (`[r, g, b, r, g, b, ...]`), mapping each with `f`.
    pub fn from_interleaved<T: Copy + Sync>(
        width: usize,
        height: usize,
        channels: usize,
        src: &[T],
        f: impl Fn(T) -> f32 + Sync,
    ) -> Self {
        assert_eq!(src.len(), width * height * channels, "interleaved buffer size");
        let mut img = Self::new(width, height, channels);
        let n = width * height;
        img.data.par_chunks_mut(n).enumerate().for_each(|(c, plane)| {
            for (i, v) in plane.iter_mut().enumerate() {
                *v = f(src[i * channels + c]);
            }
        });
        img
    }

    pub fn from_planar(width: usize, height: usize, channels: usize, data: Vec<f32>) -> Self {
        assert_eq!(data.len(), width * height * channels, "planar buffer size");
        Self { width, height, channels, data: data.into() }
    }

    /// Move the samples into a memory-mapped temp file in `scratch` (no change without one), so
    /// the OS can page them out. The values are unchanged.
    pub fn into_scratch(self, scratch: Option<&std::path::Path>) -> std::io::Result<Self> {
        if scratch.is_none() || self.data.is_mapped() {
            return Ok(self);
        }
        let data = Store::from_slice(&self.data, scratch)?;
        Ok(Self { data, ..self })
    }

    pub fn new(width: usize, height: usize, channels: usize) -> Self {
        Self { width, height, channels, data: vec![0.0; width * height * channels].into() }
    }

    /// Rotate/flip to upright from an EXIF/TIFF orientation value (1–8). Other values are a
    /// no-op.
    pub fn oriented(self, orientation: u16) -> Self {
        if orientation <= 1 || orientation > 8 {
            return self;
        }
        let (w, h) = (self.width, self.height);
        let transposed = orientation >= 5;
        let (nw, nh) = if transposed { (h, w) } else { (w, h) };
        let mut out = Self::new(nw, nh, self.channels);
        // Map each output pixel (x, y) to its source pixel, per the TIFF definition of where
        // the stored 0th row/column belong.
        let src_of = move |x: usize, y: usize| -> (usize, usize) {
            match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (w - 1 - y, x),
                _ => (x, y),
            }
        };
        let n_out = nw * nh;
        for c in 0..self.channels {
            let src = self.plane(c);
            out.data[c * n_out..(c + 1) * n_out].par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
                for (x, v) in row.iter_mut().enumerate() {
                    let (sx, sy) = src_of(x, y);
                    *v = src[sy * w + sx];
                }
            });
        }
        out
    }

    pub fn pixels(&self) -> usize {
        self.width * self.height
    }

    pub fn plane(&self, c: usize) -> &[f32] {
        let n = self.pixels();
        &self.data[c * n..(c + 1) * n]
    }

    pub fn plane_mut(&mut self, c: usize) -> &mut [f32] {
        let n = self.pixels();
        &mut self.data[c * n..(c + 1) * n]
    }

    /// Interleave into `T` samples with `f` (for encoders that want chunky pixels).
    pub fn to_interleaved<T: Copy + Default + Send>(&self, f: impl Fn(f32) -> T + Sync) -> Vec<T> {
        let (n, ch) = (self.pixels(), self.channels);
        let mut out = vec![T::default(); n * ch];
        out.par_chunks_mut(self.width * ch).enumerate().for_each(|(y, row)| {
            for x in 0..self.width {
                for c in 0..ch {
                    row[x * ch + c] = f(self.data[c * n + y * self.width + x]);
                }
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleave_round_trip() {
        let src: Vec<u16> = (0..2 * 3 * 3).collect();
        let img = Image::from_interleaved(2, 3, 3, &src, f32::from);
        assert_eq!(img.plane(1), &[1.0, 4.0, 7.0, 10.0, 13.0, 16.0]);
        assert_eq!(img.to_interleaved(|v| v as u16), src);
    }

    fn numbered(w: usize, h: usize) -> Image {
        Image::from_planar(w, h, 1, (0..w * h).map(|v| v as f32).collect())
    }

    #[test]
    fn orientation_3_and_back() {
        let img = numbered(3, 2);
        assert_eq!(img.clone().oriented(3).data, vec![5.0, 4.0, 3.0, 2.0, 1.0, 0.0]);
        assert_eq!(img.clone().oriented(3).oriented(3), img);
        // 6 then 8 is the identity
        assert_eq!(img.clone().oriented(6).oriented(8), img);
    }

    #[test]
    fn orientation_6_turns_clockwise() {
        // stored 3x2:  0 1 2      upright 2x3:  3 0
        //              3 4 5                    4 1
        //                                       5 2
        let img = numbered(3, 2).oriented(6);
        assert_eq!((img.width, img.height), (2, 3));
        assert_eq!(img.data, vec![3.0, 0.0, 4.0, 1.0, 5.0, 2.0]);
    }

    #[test]
    fn orientation_8_turns_counter_clockwise() {
        let img = numbered(3, 2).oriented(8);
        assert_eq!(img.data, vec![2.0, 5.0, 1.0, 4.0, 0.0, 3.0]);
    }
}
