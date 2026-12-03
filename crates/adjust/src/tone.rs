//! The stretch: normalised linear light (after the layers) → display values 0..1.
//!
//! `x = (n − black) / (white − black)`, clamped to 0..1, then a curve:
//! - **Asinh**: `asinh(k x) / asinh(k)`, `k` the stretch factor (8 by default: what the
//!   viewer tiles use, so the default stretch changes nothing);
//! - **GHS**, the Generalized Hyperbolic Stretch (Cranfield and Payne): a base curve `B` with
//!   stretch `D` and local intensity `b`, centred on the symmetry point `SP`, extended linearly
//!   below the shadow protection `LP` and above the highlight protection `HP`, normalised to
//!   map 0 → 0 and 1 → 1. As in Siril, the user's stretch factor is `ln(D + 1)`.
//!
//! `keep_color` (0..1) blends from stretching each channel to stretching the luminance and
//! keeping the colour ratios (scaled back when a channel would clip), so stretching doesn't wash
//! colours out. (`preserve_color`, the old switch, is `keep_color` 1.)
//!
//! `saturation` then boosts (or mutes) the colour of the display values, in the mid-tones: it
//! fades out in the dark background (where it would only colour the noise) and in the
//! highlights, and spares the stars when they are separated, so the Milky Way and airglow gain
//! colour without blotchy shadows or rainbow stars.

use serde::{Deserialize, Serialize};

const SAT_HIGHLIGHTS: (f32, f32) = (0.7, 1.0);

/// Where the colour boost works, in display luminance: in from the noise floor, out toward
/// white.
const SAT_SHADOWS: (f32, f32) = (0.02, 0.12);

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Curve {
    #[default]
    Asinh,
    Ghs,
}

/// GHS parameters.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ghs {
    /// Stretch factor, `ln(D + 1)`: 0 is no stretch.
    pub d: f32,
    /// Local intensity: how tightly the added contrast concentrates around `sp` (−5..15;
    /// −1 logarithmic, 0 exponential).
    pub b: f32,
    /// Symmetry point: the level that gets the most contrast (0..1).
    pub sp: f32,
    /// Shadow protection: linear below this (0..sp).
    pub lp: f32,
    /// Highlight protection: linear above this (sp..1).
    pub hp: f32,
}

impl Default for Ghs {
    fn default() -> Self {
        Self { d: 0.0, b: 0.0, sp: 0.0, lp: 0.0, hp: 1.0 }
    }
}

/// The stretch settings (`Project::tone`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Tone {
    /// Black and white points on the normalised scale (1 = the reference white).
    pub black: f32,
    pub white: f32,
    pub curve: Curve,
    /// Asinh stretch factor `k`.
    pub factor: f32,
    pub ghs: Ghs,
    /// Legacy switch: the same as `keep_color` 1 (dropped when saved).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub preserve_color: bool,
    /// 0 (stretch each channel) .. 1 (stretch the luminance, keep the colour ratios).
    pub keep_color: f32,
    /// Colour in the display values' mid-tones: −1 (grey) .. 0 (none) .. 2.
    pub saturation: f32,
}

impl Tone {
    /// How much colour the stretch keeps (0..1).
    pub fn keep(&self) -> f32 {
        if self.preserve_color { 1.0 } else { self.keep_color.clamp(0.0, 1.0) }
    }
}

impl Default for Tone {
    fn default() -> Self {
        Self {
            black: 0.0,
            white: 1.0,
            curve: Curve::Asinh,
            factor: 8.0,
            ghs: Ghs::default(),
            preserve_color: false,
            keep_color: 0.0,
            saturation: 0.0,
        }
    }
}

/// A tone curve ready for a pixel loop: the curve as a table over 0..1.
pub struct ToneLut {
    table: Vec<f32>,
    black: f32,
    inv_range: f32,
    keep: f32,
    saturation: f32,
}

impl ToneLut {
    const N: usize = 4096;

    /// Display values of a normalised linear pixel.
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        self.apply_with(c, 1.0)
    }

    /// Display values of a normalised linear pixel of which `sky` (0..1) is not star light: the
    /// colour boost is scaled by it.
    #[inline]
    pub fn apply_with(&self, c: [f32; 3], sky: f32) -> [f32; 3] {
        let x = c.map(|v| ((v - self.black) * self.inv_range).max(0.0));
        let per_channel = || x.map(|v| self.curve(v));
        let out = if self.keep <= 0.0 {
            per_channel()
        } else {
            let y = luma(x);
            let kept = if y <= 0.0 {
                [0.0; 3]
            } else {
                let k = self.curve(y) / y;
                let out = x.map(|v| v * k);
                // keep the hue when a channel would clip
                let mx = out[0].max(out[1]).max(out[2]);
                if mx > 1.0 { out.map(|v| v / mx) } else { out }
            };
            if self.keep >= 1.0 {
                kept
            } else {
                let p = per_channel();
                std::array::from_fn(|i| p[i] + (kept[i] - p[i]) * self.keep)
            }
        };
        if self.saturation == 0.0 { out } else { self.saturate(out, sky) }
    }

    /// The curve at `x` (0..1, clamped).
    #[inline]
    pub fn curve(&self, x: f32) -> f32 {
        if x >= 1.0 {
            return self.table[Self::N];
        }
        let p = x.max(0.0) * Self::N as f32;
        let i = p as usize;
        let f = p - i as f32;
        self.table[i] + (self.table[i + 1] - self.table[i]) * f
    }

    pub fn new(t: &Tone) -> Self {
        let f: Box<dyn Fn(f64) -> f64> = match t.curve {
            Curve::Asinh => {
                let k = (t.factor as f64).max(1e-3);
                Box::new(move |x| (k * x).asinh() / k.asinh())
            }
            Curve::Ghs => ghs(&t.ghs),
        };
        let table = (0..=Self::N).map(|i| (f(i as f64 / Self::N as f64) as f32).clamp(0.0, 1.0)).collect();
        let range = (t.white - t.black).max(1e-6);
        Self {
            table,
            black: t.black,
            inv_range: 1.0 / range,
            keep: t.keep(),
            saturation: t.saturation.clamp(-1.0, 2.0),
        }
    }

    /// The colour boost on display values (luminance kept, no channel pushed out of 0..1).
    #[inline]
    fn saturate(&self, d: [f32; 3], sky: f32) -> [f32; 3] {
        let y = luma(d);
        let w = sky.clamp(0.0, 1.0) * smoothstep(SAT_SHADOWS, y) * (1.0 - smoothstep(SAT_HIGHLIGHTS, y));
        let mut f = 1.0 + self.saturation * w;
        if f > 1.0 {
            // as far as the first channel reaching 0 or 1
            for v in d {
                let dv = v - y;
                if dv > 1e-6 {
                    f = f.min((1.0 - y) / dv);
                } else if dv < -1e-6 {
                    f = f.min(y / -dv);
                }
            }
            f = f.max(1.0);
        }
        d.map(|v| (y + (v - y) * f.max(0.0)).clamp(0.0, 1.0))
    }
}

/// The GHS curve on 0..1 (identity when `d` is 0).
fn ghs(p: &Ghs) -> Box<dyn Fn(f64) -> f64> {
    let d = (p.d as f64).exp() - 1.0;
    if d <= 1e-9 {
        return Box::new(|x| x);
    }
    let b = p.b as f64;
    let sp = (p.sp as f64).clamp(0.0, 1.0);
    let lp = (p.lp as f64).clamp(0.0, sp);
    let hp = (p.hp as f64).clamp(sp, 1.0);
    // the base curve for t >= 0 and its slope
    let base = move |t: f64| -> f64 {
        if (b + 1.0).abs() < 1e-9 {
            (d * t).ln_1p()
        } else if b < 0.0 {
            (1.0 - (1.0 - b * d * t).max(0.0).powf((b + 1.0) / b)) / (d * (b + 1.0))
        } else if b == 0.0 {
            1.0 - (-d * t).exp()
        } else {
            1.0 - (1.0 + b * d * t).powf(-1.0 / b)
        }
    };
    let slope = move |t: f64| -> f64 {
        if (b + 1.0).abs() < 1e-9 {
            d / (1.0 + d * t)
        } else if b < 0.0 {
            d * (1.0 - b * d * t).max(0.0).powf(1.0 / b)
        } else if b == 0.0 {
            d * (-d * t).exp()
        } else {
            d * (1.0 + b * d * t).powf(-1.0 / b - 1.0)
        }
    };
    // symmetric about SP
    let g = move |x: f64| if x >= sp { base(x - sp) } else { -base(sp - x) };
    let dg = move |x: f64| if x >= sp { slope(x - sp) } else { slope(sp - x) };
    // linear outside the protected range
    let h = move |x: f64| {
        if x < lp {
            g(lp) + dg(lp) * (x - lp)
        } else if x > hp {
            g(hp) + dg(hp) * (x - hp)
        } else {
            g(x)
        }
    };
    let (h0, h1) = (h(0.0), h(1.0));
    let span = (h1 - h0).max(1e-12);
    Box::new(move |x| (h(x) - h0) / span)
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
fn smoothstep(e: (f32, f32), x: f32) -> f32 {
    let t = ((x - e.0) / (e.1 - e.0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_and_white_points() {
        let l = lut(Tone { black: 0.1, white: 0.6, ..Default::default() });
        assert_eq!(l.apply([0.05, 0.1, 0.6]), [0.0, 0.0, 1.0]);
    }

    #[test]
    fn default_is_asinh_8() {
        let l = lut(Tone::default());
        for k in 0..=100 {
            let n = k as f32 / 100.0;
            let want = ((n * 8.0).asinh() / 8f32.asinh()).clamp(0.0, 1.0);
            assert!((l.curve(n) - want).abs() < 2e-5, "{n}");
        }
        assert_eq!(l.curve(3.0), 1.0, "clips above white");
    }

    #[test]
    fn ghs_ends_shape_and_protection() {
        let t = |g: Ghs| lut(Tone { curve: Curve::Ghs, ghs: g, ..Default::default() });
        // no stretch: identity
        let id = t(Ghs::default());
        assert!((id.curve(0.3) - 0.3).abs() < 1e-4);
        for b in [-1.0, -0.5, 0.0, 2.0] {
            let l = t(Ghs { d: 3.0, b, sp: 0.1, lp: 0.0, hp: 1.0 });
            assert!(l.curve(0.0).abs() < 1e-5 && (l.curve(1.0) - 1.0).abs() < 1e-5, "ends, b = {b}");
            let mut prev = -1.0;
            for k in 0..=100 {
                let v = l.curve(k as f32 / 100.0);
                assert!(v >= prev - 1e-6, "monotonic, b = {b}");
                prev = v;
            }
            assert!(l.curve(0.2) > 0.2, "stretches the faint end, b = {b}");
        }
        // most contrast at SP: the slope there beats the slope away from it
        let l = t(Ghs { d: 4.0, b: 2.0, sp: 0.2, lp: 0.0, hp: 1.0 });
        let slope = |x: f32| (l.curve(x + 0.005) - l.curve(x - 0.005)) / 0.01;
        assert!(slope(0.2) > slope(0.05) && slope(0.2) > slope(0.6));
        // highlight protection: linear above HP
        let l = t(Ghs { d: 4.0, b: 0.0, sp: 0.1, lp: 0.0, hp: 0.5 });
        let (s1, s2) = ((l.curve(0.7) - l.curve(0.6)) / 0.1, (l.curve(0.9) - l.curve(0.8)) / 0.1);
        assert!((s1 - s2).abs() < 1e-3, "straight above HP");
    }

    fn lut(t: Tone) -> ToneLut {
        ToneLut::new(&t)
    }

    #[test]
    fn preserve_color_keeps_ratios() {
        let l = lut(Tone { preserve_color: true, ..Default::default() });
        let out = l.apply([0.4, 0.2, 0.1]);
        assert!((out[0] / out[1] - 2.0).abs() < 1e-3 && (out[1] / out[2] - 2.0).abs() < 1e-3);
        // bright enough for the curve to bend: per channel, red / blue drops from 4 to about 2.6
        let per_channel = lut(Tone::default()).apply([0.4, 0.2, 0.1]);
        assert!(per_channel[0] / per_channel[2] < 3.0, "per channel washes the colour out");
        let clip = l.apply([2.0, 0.5, 0.25]);
        assert!(clip[0] <= 1.0 && (clip[0] / clip[1] - 4.0).abs() < 1e-3, "clipping keeps the hue");
        // the amount: the old switch is 1, halfway is between
        assert_eq!(lut(Tone { keep_color: 1.0, ..Default::default() }).apply([0.4, 0.2, 0.1]), out);
        let half = lut(Tone { keep_color: 0.5, ..Default::default() }).apply([0.4, 0.2, 0.1]);
        let ratio = |c: [f32; 3]| c[0] / c[2];
        assert!(ratio(per_channel) < ratio(half) && ratio(half) < ratio(out));
        // the legacy switch isn't written back
        let json = serde_json::to_string(&Tone { keep_color: 0.5, ..Default::default() }).unwrap();
        assert!(!json.contains("preserve_color"), "{json}");
        let old: Tone = serde_json::from_str(r#"{"preserve_color": true}"#).unwrap();
        assert_eq!(old.keep(), 1.0);
    }

    #[test]
    fn saturation_in_the_mid_tones() {
        let sat = |s: f32| lut(Tone { saturation: s, ..Default::default() });
        let spread = |c: [f32; 3]| c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]);
        // a dim bluish sky pixel (display luminance about 0.3)
        let px = [0.12, 0.15, 0.25];
        let (plain, boosted) = (sat(0.0).apply(px), sat(1.0).apply(px));
        assert!(luma(plain) > 0.15 && luma(plain) < 0.5, "{plain:?}");
        assert!(spread(boosted) > 1.8 * spread(plain), "{plain:?} -> {boosted:?}");
        assert!((luma(boosted) - luma(plain)).abs() < 1e-4, "luminance kept");
        assert!(spread(sat(-1.0).apply(px)) < 1e-5, "−1 is grey");
        // the noise floor and the highlights are left alone
        let dark = [0.0005, 0.0008, 0.0012];
        assert_eq!(sat(1.0).apply(dark), sat(0.0).apply(dark));
        let bright = [3.0, 2.8, 2.5];
        assert_eq!(sat(1.0).apply(bright), sat(0.0).apply(bright));
        // star light is spared
        assert_eq!(sat(1.0).apply_with(px, 0.0), plain);
        // never out of 0..1
        let vivid = sat(2.0).apply([0.2, 0.01, 0.005]);
        assert!(vivid.iter().all(|v| (0.0..=1.0).contains(v)), "{vivid:?}");
    }
}
