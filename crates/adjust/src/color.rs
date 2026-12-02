//! Tone curve, colour by hue band and green-cast removal (M4), per layer.
//!
//! The curve and the hue bands work on a gamma-encoded scale, `e = n^(1/2.2)` of the normalised
//! linear value (1 = the reference white), where a photographer's curve has room in the
//! shadows; results go back to linear light.
//!
//! - **Tone curve**: up to 8 points (x, y) in 0..1, a monotone cubic through them (Fritsch–
//!   Carlson: no overshoot), applied to the brightness (the largest channel) with the colour
//!   ratios kept; above 1 the curve continues as a shift.
//! - **Hue bands** (red, orange, yellow, green, aqua, blue, purple, magenta at 0, 30, 60, 120,
//!   180, 240, 270, 300°): each pixel belongs to the two bands around its hue, weighted
//!   linearly; per band a hue shift (±30°), a saturation change (−1..1: ×0..×2) and a
//!   luminance change (±1 stop at full saturation; greys unaffected).
//! - **SCNR** (average neutral): green capped at the mean of red and blue, by an amount.

use serde::{Deserialize, Serialize};

pub const BAND_NAMES: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

/// The bands' centres, in degrees.
pub const BANDS: [f32; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 240.0, 270.0, 300.0];

const GAMMA: f32 = 2.2;

/// A curve ready for a pixel loop: a table over 0..1 of the encoded scale.
pub struct CurveLut(Vec<f32>);

impl CurveLut {
    const N: usize = 1024;

    /// Apply to a normalised linear pixel: the curve on its brightness, colour ratios kept.
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let v = c[0].max(c[1]).max(c[2]);
        if v <= 0.0 {
            return c;
        }
        let e = v.powf(1.0 / GAMMA);
        let nv = self.at(e).max(0.0).powf(GAMMA);
        c.map(|x| x * nv / v)
    }

    /// The curve at `e` on the encoded scale (for drawing it).
    #[inline]
    pub fn at(&self, e: f32) -> f32 {
        if e >= 1.0 {
            return self.0[Self::N] + (e - 1.0);
        }
        let p = e.max(0.0) * Self::N as f32;
        let i = p as usize;
        let f = p - i as f32;
        self.0[i] + (self.0[i + 1] - self.0[i]) * f
    }

    /// `None` for no curve (fewer than 2 points, or the identity).
    pub fn new(c: &ToneCurve) -> Option<Self> {
        let n = (c.n as usize).min(8);
        if n < 2 {
            return None;
        }
        let mut p: Vec<[f32; 2]> =
            c.pts[..n].iter().map(|q| [q[0].clamp(0.0, 1.0), q[1].clamp(0.0, 1.0)]).collect();
        p.sort_by(|a, b| a[0].total_cmp(&b[0]));
        p.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-4);
        if p.len() < 2 || p.iter().all(|q| (q[0] - q[1]).abs() < 1e-6) {
            return None;
        }
        let f = monotone(&p);
        Some(Self((0..=Self::N).map(|i| f(i as f32 / Self::N as f32).clamp(0.0, 1.0)).collect()))
    }
}

/// Per hue band: [hue shift, saturation, luminance], each −1..1.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Hsl {
    pub bands: [[f32; 3]; 8],
}

impl Hsl {
    pub fn is_identity(&self) -> bool {
        self.bands.iter().flatten().all(|v| *v == 0.0)
    }
}

/// A tone curve: `n` points (0 or 1: no curve).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ToneCurve {
    pub n: u8,
    pub pts: [[f32; 2]; 8],
}

/// Apply hue-band changes to a normalised linear pixel.
#[inline]
pub fn apply_hsl(hsl: &Hsl, c: [f32; 3]) -> [f32; 3] {
    if hsl.is_identity() {
        return c;
    }
    let e = c.map(|x| x.max(0.0).powf(1.0 / GAMMA));
    let (mx, mn) = (e[0].max(e[1]).max(e[2]), e[0].min(e[1]).min(e[2]));
    if mx <= 0.0 || mx - mn <= 1e-6 {
        return c; // grey: no hue
    }
    let (h, s, v) = hsv(e, mx, mn);
    let mut d = [0f32; 3];
    for (b, w) in band_weights(h) {
        for k in 0..3 {
            d[k] += w * hsl.bands[b][k];
        }
    }
    let h2 = (h + 30.0 * d[0]).rem_euclid(360.0);
    let s2 = (s * (1.0 + d[1])).clamp(0.0, 1.0);
    let v2 = v * 2f32.powf(d[2] * s);
    rgb(h2, s2, v2).map(|x| x.max(0.0).powf(GAMMA))
}

/// The weights of the two bands around hue `h` (degrees, 0..360): `(band, weight)` pairs.
fn band_weights(h: f32) -> [(usize, f32); 2] {
    for i in 0..8 {
        let (a, b) = (BANDS[i], if i == 7 { 360.0 } else { BANDS[i + 1] });
        if h >= a && h < b {
            let t = (h - a) / (b - a);
            return [(i, 1.0 - t), ((i + 1) % 8, t)];
        }
    }
    [(0, 1.0), (1, 0.0)]
}

fn hsv(e: [f32; 3], mx: f32, mn: f32) -> (f32, f32, f32) {
    let d = mx - mn;
    let h = if mx == e[0] {
        60.0 * ((e[1] - e[2]) / d).rem_euclid(6.0)
    } else if mx == e[1] {
        60.0 * ((e[2] - e[0]) / d + 2.0)
    } else {
        60.0 * ((e[0] - e[1]) / d + 4.0)
    };
    (h, d / mx, mx)
}

/// Fritsch–Carlson monotone cubic through points sorted by x (flat beyond the ends).
fn monotone(p: &[[f32; 2]]) -> impl Fn(f32) -> f32 {
    let n = p.len();
    let d: Vec<f32> = (0..n - 1).map(|i| (p[i + 1][1] - p[i][1]) / (p[i + 1][0] - p[i][0])).collect();
    let mut m = vec![0f32; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..n - 1 {
        m[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) / 2.0 };
    }
    for i in 0..n - 1 {
        if d[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let (a, b) = (m[i] / d[i], m[i + 1] / d[i]);
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                m[i] = t * a * d[i];
                m[i + 1] = t * b * d[i];
            }
        }
    }
    let p = p.to_vec();
    move |x: f32| {
        if x <= p[0][0] {
            return p[0][1];
        }
        if x >= p[n - 1][0] {
            return p[n - 1][1];
        }
        let i = (0..n - 1).find(|&i| x <= p[i + 1][0]).unwrap_or(n - 2);
        let h = p[i + 1][0] - p[i][0];
        let t = (x - p[i][0]) / h;
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * p[i][1]
            + (t3 - 2.0 * t2 + t) * h * m[i]
            + (-2.0 * t3 + 3.0 * t2) * p[i + 1][1]
            + (t3 - t2) * h * m[i + 1]
    }
}

fn rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [r + m, g + m, b + m]
}

/// SCNR (average neutral): green capped at the mean of red and blue, by `amount` (0..1).
#[inline]
pub fn scnr(c: [f32; 3], amount: f32) -> [f32; 3] {
    let cap = (c[0] + c[2]) / 2.0;
    if c[1] <= cap {
        return c;
    }
    [c[0], c[1] + (cap - c[1]) * amount.clamp(0.0, 1.0), c[2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(pts: &[[f32; 2]]) -> Option<CurveLut> {
        let mut c = ToneCurve { n: pts.len() as u8, ..Default::default() };
        c.pts[..pts.len()].copy_from_slice(pts);
        CurveLut::new(&c)
    }

    #[test]
    fn curves() {
        assert!(curve(&[]).is_none() && curve(&[[0.0, 0.0], [1.0, 1.0]]).is_none(), "identity");
        // an S curve: darker shadows, brighter highlights, ends fixed, monotone
        let s = curve(&[[0.0, 0.0], [0.25, 0.18], [0.75, 0.82], [1.0, 1.0]]).unwrap();
        assert!(s.at(0.25) < 0.2 && s.at(0.75) > 0.8);
        let mut prev = -1.0;
        for k in 0..=100 {
            let v = s.at(k as f32 / 100.0);
            assert!(v >= prev - 1e-6);
            prev = v;
        }
        // brightness changed, colour ratios kept
        let lift = curve(&[[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]]).unwrap();
        let out = lift.apply([0.2, 0.1, 0.05]);
        assert!(out[0] > 0.2 && (out[0] / out[1] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn green_removal() {
        assert_eq!(scnr([0.2, 0.5, 0.4], 1.0), [0.2, 0.3, 0.4]);
        assert_eq!(scnr([0.2, 0.5, 0.4], 0.5), [0.2, 0.4, 0.4]);
        assert_eq!(scnr([0.3, 0.1, 0.4], 1.0), [0.3, 0.1, 0.4], "no green cast: unchanged");
    }

    #[test]
    fn hue_bands() {
        let mut h = Hsl::default();
        assert_eq!(apply_hsl(&h, [0.3, 0.1, 0.05]), [0.3, 0.1, 0.05], "identity");
        // desaturate blue only: a blue pixel greys, a red one doesn't change
        h.bands[5][1] = -1.0;
        let blue = apply_hsl(&h, [0.05, 0.05, 0.4]); // hue 240°: wholly the blue band
        assert!((blue[0] - blue[2]).abs() < 1e-4, "{blue:?}");
        let red = apply_hsl(&h, [0.4, 0.05, 0.05]);
        assert!((red[0] - 0.4).abs() < 1e-4 && (red[1] - 0.05).abs() < 1e-4);
        // greys never change
        h.bands[0] = [1.0, 1.0, 1.0];
        assert_eq!(apply_hsl(&h, [0.2, 0.2, 0.2]), [0.2, 0.2, 0.2]);
        // red's luminance up: brighter
        let mut l = Hsl::default();
        l.bands[0][2] = 1.0;
        assert!(apply_hsl(&l, [0.4, 0.02, 0.02])[0] > 0.6);
        // a hue shift moves red toward orange (green rises)
        let mut s = Hsl::default();
        s.bands[0][0] = 1.0;
        assert!(apply_hsl(&s, [0.4, 0.02, 0.02])[1] > 0.05);
    }
}
