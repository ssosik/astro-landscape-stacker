//! ICC tone curves, ported from the Python prototype's `icc_trc`: enough to linearise the
//! TIFFs DxO PhotoLab and the Python stacker write (the red channel's `curv` or `para` TRC).

/// An encoded → linear transfer curve.
#[derive(Clone, Debug, PartialEq)]
pub enum Trc {
    Identity,
    Gamma(f64),
    /// Sampled curve, evenly spaced over [0, 1].
    Table(Vec<f64>),
    /// ICC parametric curve type 0–4 with parameters g, a, b, c, d, e, f.
    Parametric(u16, [f64; 7]),
    Srgb,
}

impl Trc {
    pub fn eval(&self, x: f64) -> f64 {
        match self {
            Trc::Identity => x,
            Trc::Gamma(g) => x.max(0.0).powf(*g),
            Trc::Srgb => srgb_decode(x),
            Trc::Table(t) => interp(t, x),
            Trc::Parametric(ft, [g, a, b, c, d, e, f]) => {
                let pw = |x: f64| (a * x + b).max(0.0).powf(*g);
                match ft {
                    0 => x.max(0.0).powf(*g),
                    1 => {
                        if x >= -b / a {
                            pw(x)
                        } else {
                            0.0
                        }
                    }
                    2 => {
                        if x >= -b / a {
                            pw(x) + c
                        } else {
                            *c
                        }
                    }
                    3 => {
                        if x >= *d {
                            pw(x)
                        } else {
                            c * x
                        }
                    }
                    _ => {
                        if x >= *d {
                            pw(x) + e
                        } else {
                            c * x + f
                        }
                    }
                }
            }
        }
    }

    /// Lookup table from integer code value (0..n) to linear light.
    pub fn lut(&self, n: usize) -> Vec<f32> {
        let max = (n - 1) as f64;
        (0..n).map(|i| self.eval(i as f64 / max) as f32).collect()
    }
}

/// The profile's description (`desc`, v2 text or v4 `mluc`).
pub fn description(icc: &[u8]) -> Option<String> {
    let t = tag(icc, b"desc")?;
    let be32 =
        |o: usize| -> Option<usize> { Some(u32::from_be_bytes(t.get(o..o + 4)?.try_into().ok()?) as usize) };
    let s = match t.get(..4)? {
        b"desc" => {
            let n = be32(8)?;
            String::from_utf8_lossy(t.get(12..12 + n)?).trim_end_matches('\0').to_string()
        }
        b"mluc" => {
            let (len, off) = (be32(20)?, be32(24)?);
            let units: Vec<u16> =
                t.get(off..off + len)?.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b)).collect();
            String::from_utf16_lossy(&units)
        }
        _ => return None,
    };
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn interp(t: &[f64], x: f64) -> f64 {
    if t.len() < 2 {
        return t.first().copied().unwrap_or(x);
    }
    let pos = x.clamp(0.0, 1.0) * (t.len() - 1) as f64;
    let i = (pos.floor() as usize).min(t.len() - 2);
    let frac = pos - i as f64;
    t[i] + (t[i + 1] - t[i]) * frac
}

/// Red (or grey) tone curve of an ICC RGB profile, if it has a supported one.
pub fn red_trc(icc: &[u8]) -> Option<Trc> {
    let be32 =
        |b: &[u8], o: usize| -> Option<u32> { Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let be16 =
        |b: &[u8], o: usize| -> Option<u16> { Some(u16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?)) };
    let tag = |sig: &[u8; 4]| tag(icc, sig);
    let t = tag(b"rTRC").or_else(|| tag(b"kTRC"))?;
    match t.get(..4)? {
        b"curv" => {
            let cnt = be32(t, 8)? as usize;
            match cnt {
                0 => Some(Trc::Identity),
                1 => Some(Trc::Gamma(be16(t, 12)? as f64 / 256.0)),
                _ => {
                    let tbl = (0..cnt)
                        .map(|i| be16(t, 12 + 2 * i).map(|v| v as f64 / 65535.0))
                        .collect::<Option<Vec<_>>>()?;
                    Some(Trc::Table(tbl))
                }
            }
        }
        b"para" => {
            let ft = be16(t, 8)?;
            let npar = match ft {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => return None,
            };
            let mut p = [0f64; 7];
            for (i, v) in p.iter_mut().take(npar).enumerate() {
                *v = be32(t, 12 + 4 * i)? as i32 as f64 / 65536.0;
            }
            Some(Trc::Parametric(ft, p))
        }
        _ => None,
    }
}

pub fn srgb_decode(x: f64) -> f64 {
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

pub fn srgb_encode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// The data of tag `sig` of an ICC profile.
pub fn tag<'a>(icc: &'a [u8], sig: &[u8; 4]) -> Option<&'a [u8]> {
    let be32 = |o: usize| -> Option<u32> { Some(u32::from_be_bytes(icc.get(o..o + 4)?.try_into().ok()?)) };
    let n = be32(128)? as usize;
    (0..n).find_map(|k| {
        let o = 132 + 12 * k;
        if icc.get(o..o + 4)? != sig {
            return None;
        }
        let off = be32(o + 4)? as usize;
        let size = be32(o + 8)? as usize;
        icc.get(off..off.checked_add(size)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_inverse() {
        for v in [0.0f32, 0.001, 0.01, 0.18, 0.5, 1.0] {
            assert!((srgb_decode(srgb_encode(v) as f64) as f32 - v).abs() < 1e-6);
        }
    }

    #[test]
    fn gamma_curve() {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&((2.2f64 * 256.0) as u16).to_be_bytes());
        let trc = red_trc(&profile_with(&t)).unwrap();
        assert!((trc.eval(0.5) - 0.5f64.powf(563.0 / 256.0)).abs() < 1e-12);
    }

    /// Minimal profile with a single rTRC tag.
    fn profile_with(trc: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p.extend_from_slice(&1u32.to_be_bytes());
        let off = 128 + 4 + 12;
        p.extend_from_slice(b"rTRC");
        p.extend_from_slice(&(off as u32).to_be_bytes());
        p.extend_from_slice(&(trc.len() as u32).to_be_bytes());
        p.extend_from_slice(trc);
        p
    }

    #[test]
    fn srgb_parametric_matches_srgb() {
        // ICC type 3 encoding of the sRGB curve
        let params: [f64; 5] = [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045];
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&3u16.to_be_bytes());
        t.extend_from_slice(&[0, 0]);
        for p in params {
            t.extend_from_slice(&((p * 65536.0).round() as i32).to_be_bytes());
        }
        let trc = red_trc(&profile_with(&t)).unwrap();
        for x in [0.0, 0.02, 0.2, 0.5, 0.9, 1.0] {
            assert!((trc.eval(x) - srgb_decode(x)).abs() < 1e-4, "x={x}");
        }
    }
}
