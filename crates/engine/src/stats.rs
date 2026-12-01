//! Difference statistics between two images, used by parity checks against the Python
//! reference outputs.

use crate::Image;

/// Absolute-difference statistics, in units of full scale (1.0 = white).
#[derive(Clone, Debug, PartialEq)]
pub struct DiffStats {
    pub median: f32,
    pub p99: f32,
    pub max: f32,
    pub mean: f32,
    /// Share of samples whose difference exceeds `threshold`.
    pub frac_over: f64,
    pub threshold: f32,
}

/// Compare two images of the same shape, sample by sample, optionally per channel.
pub fn diff_stats(a: &Image, b: &Image, channel: Option<usize>, threshold: f32) -> DiffStats {
    assert_eq!((a.width, a.height, a.channels), (b.width, b.height, b.channels), "image shapes differ");
    let (sa, sb) = match channel {
        Some(c) => (a.plane(c), b.plane(c)),
        None => (&a.data[..], &b.data[..]),
    };
    let mut d: Vec<f32> = sa.iter().zip(sb).map(|(x, y)| (x - y).abs()).collect();
    let n = d.len();
    let mean = (d.iter().map(|&v| v as f64).sum::<f64>() / n as f64) as f32;
    let over = d.iter().filter(|&&v| v > threshold).count();
    let max = d.iter().copied().fold(0.0, f32::max);
    let median = select(&mut d, n / 2);
    let p99 = select(&mut d, ((n as f64 * 0.99) as usize).min(n - 1));
    DiffStats { median, p99, max, mean, frac_over: over as f64 / n as f64, threshold }
}

fn select(v: &mut [f32], k: usize) -> f32 {
    *v.select_nth_unstable_by(k, f32::total_cmp).1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_of_offset_image() {
        let a = Image::from_planar(10, 10, 1, vec![0.5; 100]);
        let mut b = a.clone();
        b.data[0] = 0.0;
        for v in &mut b.data[1..] {
            *v += 0.01;
        }
        let s = diff_stats(&a, &b, None, 0.1);
        assert!((s.median - 0.01).abs() < 1e-6);
        assert_eq!(s.max, 0.5);
        assert_eq!(s.frac_over, 0.01);
    }
}
