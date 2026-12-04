//! Colour management of outputs. The stack's working colours are linear in its source's
//! primaries: sRGB for raws and DNGs (`raw` converts to sRGB), the input TIFFs' ICC profile
//! otherwise. Edited (display) values are shown with the sRGB tone curve in those primaries;
//! an export converts them to sRGB, Display P3 or the source profile and embeds the profile.
//!
//! Gamuts are given by their colorants: the PCS (D50) XYZ of full red, green and blue, as the
//! columns of a matrix, as in an ICC matrix/TRC profile.

pub use api::ExportSpace;

use crate::icc;

/// The ICC profile connection space illuminant, D50 (as stored, s15Fixed16).
const D50_XYZ: [f64; 3] = [0.9642, 1.0, 0.8249];

/// sRGB (and Display P3) white, D65.
const D65: [f64; 2] = [0.3127, 0.3290];
const P3_PRIMARIES: [[f64; 2]; 3] = [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]];

/// Primaries (x, y) of red, green, blue.
const SRGB_PRIMARIES: [[f64; 2]; 3] = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];

/// 3x3 matrix, rows.
pub type M3 = [[f64; 3]; 3];

/// How to write edited (display) values in an output space.
pub struct Output {
    /// Working linear RGB → the output's linear RGB, if not the identity.
    pub matrix: Option<[[f32; 3]; 3]>,
    /// Linear → encoded.
    pub encode: crate::out::OutSpace,
    /// The profile to embed.
    pub profile: Vec<u8>,
}

impl Output {
    /// Edited values (interleaved RGB, 0..1, sRGB curve in the working primaries) → encoded
    /// values in this output, 0..1.
    pub fn convert(&self, rgb: &mut [f32]) {
        use rayon::prelude::*;
        let srgb_curve = matches!(self.encode, crate::out::OutSpace::Srgb);
        if self.matrix.is_none() && srgb_curve {
            return; // already sRGB-encoded in these primaries
        }
        let decode = |v: f32| icc::srgb_decode(v.clamp(0.0, 1.0) as f64) as f32;
        rgb.par_chunks_mut(3 * 4096).for_each(|chunk| {
            for px in chunk.as_chunks_mut::<3>().0 {
                let lin = [decode(px[0]), decode(px[1]), decode(px[2])];
                let lin = match &self.matrix {
                    Some(m) => {
                        std::array::from_fn(|r| m[r][0] * lin[0] + m[r][1] * lin[1] + m[r][2] * lin[2])
                    }
                    None => lin,
                };
                for c in 0..3 {
                    px[c] = self.encode.encode(lin[c]);
                }
            }
        });
    }

    /// The output for `space`, from a stack whose ICC profile is `source` (`None`: sRGB). The
    /// source profile is used only when it is a matrix profile with a tone curve; otherwise
    /// `Source` gives sRGB.
    pub fn new(space: ExportSpace, source: Option<&[u8]>) -> Self {
        let working = source.and_then(colorants);
        let from = working.unwrap_or_else(srgb);
        let srgb_out = |to: M3, profile: Vec<u8>| {
            let m = conversion(&from, &to);
            let matrix = (!is_identity(&m)).then(|| m.map(|r| r.map(|v| v as f32)));
            Output { matrix, encode: crate::out::OutSpace::Srgb, profile }
        };
        match space {
            ExportSpace::Source => {
                if let Some(p) = source.filter(|_| working.is_some())
                    && let encode @ crate::out::OutSpace::Icc { .. } =
                        crate::out::OutSpace::new(false, Some(p.to_vec()))
                {
                    return Output { matrix: None, encode, profile: p.to_vec() };
                }
                srgb_out(srgb(), profile("sRGB (astro-landscape-stacker)", &srgb()))
            }
            ExportSpace::Srgb => srgb_out(srgb(), profile("sRGB (astro-landscape-stacker)", &srgb())),
            ExportSpace::DisplayP3 => {
                srgb_out(display_p3(), profile("Display P3 (astro-landscape-stacker)", &display_p3()))
            }
        }
    }
}

fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

/// Bradford chromatic adaptation from white `src` to `dst` (XYZ).
fn bradford(src: [f64; 3], dst: [f64; 3]) -> M3 {
    const MA: M3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let (s, d) = (apply(&MA, src), apply(&MA, dst));
    let scale: M3 = std::array::from_fn(|r| std::array::from_fn(|c| if r == c { d[r] / s[r] } else { 0.0 }));
    mul(&invert(&MA).expect("Bradford is invertible"), &mul(&scale, &MA))
}

/// The colorants (`rXYZ`, `gXYZ`, `bXYZ`) of an ICC RGB matrix profile, if it has them.
pub fn colorants(profile: &[u8]) -> Option<M3> {
    let cols = [b"rXYZ", b"gXYZ", b"bXYZ"].map(|sig| {
        let t = icc::tag(profile, sig)?;
        (t.get(..4)? == b"XYZ ").then_some(())?;
        let v = |i: usize| {
            Some(i32::from_be_bytes(t.get(8 + 4 * i..12 + 4 * i)?.try_into().ok()?) as f64 / 65536.0)
        };
        Some([v(0)?, v(1)?, v(2)?])
    });
    let [Some(r), Some(g), Some(b)] = cols else { return None };
    let m: M3 = std::array::from_fn(|i| [r[i], g[i], b[i]]);
    invert(&m).map(|_| m)
}

/// RGB → XYZ for the primaries and white, adapted to D50 (Bradford).
fn colorants_from(p: [[f64; 2]; 3], white: [f64; 2]) -> M3 {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let cols = p.map(xyz);
    let prim: M3 = std::array::from_fn(|r| std::array::from_fn(|c| cols[c][r]));
    let w = xyz(white);
    let s = apply(&invert(&prim).expect("primaries are independent"), w);
    let m: M3 = std::array::from_fn(|r| std::array::from_fn(|c| prim[r][c] * s[c]));
    mul(&bradford(w, D50_XYZ), &m)
}

/// Linear RGB in gamut `from` → linear RGB in gamut `to`.
pub fn conversion(from: &M3, to: &M3) -> M3 {
    mul(&invert(to).expect("colorants are invertible"), from)
}

/// The colorants of Display P3 (Bradford-adapted to D50).
pub fn display_p3() -> M3 {
    colorants_from(P3_PRIMARIES, D65)
}

fn invert(m: &M3) -> Option<M3> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    Some(inv.map(|r| r.map(|v| v / det)))
}

/// Whether `m` is the identity (to the precision of 16-bit output).
pub fn is_identity(m: &M3) -> bool {
    (0..3).all(|r| (0..3).all(|c| (m[r][c] - if r == c { 1.0 } else { 0.0 }).abs() < 1e-4))
}

fn mul(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

/// An ICC v4 display profile with these colorants and the sRGB tone curve.
pub fn profile(description: &str, colorants: &M3) -> Vec<u8> {
    let s15 = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let xyz = |v: [f64; 3]| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        v.iter().for_each(|&x| t.extend_from_slice(&s15(x)));
        t
    };
    let mluc = |s: &str| {
        let text: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut t = b"mluc\0\0\0\0".to_vec();
        t.extend_from_slice(&1u32.to_be_bytes()); // records
        t.extend_from_slice(&12u32.to_be_bytes()); // record size
        t.extend_from_slice(b"enUS");
        t.extend_from_slice(&(text.len() as u32).to_be_bytes());
        t.extend_from_slice(&28u32.to_be_bytes()); // offset of the text in the tag
        t.extend_from_slice(&text);
        t
    };
    // the sRGB curve, parametric type 3: (a x + b)^g above d, c x below
    let mut trc = b"para\0\0\0\0".to_vec();
    trc.extend_from_slice(&3u16.to_be_bytes());
    trc.extend_from_slice(&[0, 0]);
    for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
        trc.extend_from_slice(&s15(p));
    }
    let mut chad = b"sf32\0\0\0\0".to_vec();
    bradford([D65[0] / D65[1], 1.0, (1.0 - D65[0] - D65[1]) / D65[1]], D50_XYZ)
        .iter()
        .flatten()
        .for_each(|&v| chad.extend_from_slice(&s15(v)));
    let col = |c: usize| xyz([colorants[0][c], colorants[1][c], colorants[2][c]]);
    // (signature, data); the three curves share one copy
    let data: [(&[u8; 4], Vec<u8>); 8] = [
        (b"desc", mluc(description)),
        (b"cprt", mluc("No copyright, use freely")),
        (b"wtpt", xyz(D50_XYZ)),
        (b"chad", chad),
        (b"rXYZ", col(0)),
        (b"gXYZ", col(1)),
        (b"bXYZ", col(2)),
        (b"rTRC", trc),
    ];
    let n_tags = data.len() + 2; // gTRC and bTRC point at rTRC
    let mut body = Vec::new();
    let mut table = Vec::new();
    let start = 128 + 4 + 12 * n_tags;
    let mut trc_at = (0, 0);
    for (sig, d) in &data {
        let off = start + body.len();
        table.push((**sig, off, d.len()));
        if *sig == b"rTRC" {
            trc_at = (off, d.len());
        }
        body.extend_from_slice(d);
        while body.len() % 4 != 0 {
            body.push(0);
        }
    }
    table.push((*b"gTRC", trc_at.0, trc_at.1));
    table.push((*b"bTRC", trc_at.0, trc_at.1));
    let size = start + body.len();
    let mut p = Vec::with_capacity(size);
    p.extend_from_slice(&(size as u32).to_be_bytes());
    p.extend_from_slice(&[0; 4]); // preferred CMM
    p.extend_from_slice(&[4, 0x30, 0, 0]); // version 4.3
    p.extend_from_slice(b"mntrRGB XYZ ");
    for v in [2026u16, 1, 1, 0, 0, 0] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(b"acsp");
    p.extend_from_slice(&[0; 4 + 4 + 4 + 4 + 8 + 4]); // platform, flags, maker, model, attributes, intent
    D50_XYZ.iter().for_each(|&v| p.extend_from_slice(&s15(v)));
    p.extend_from_slice(&[0; 4 + 16 + 28]); // creator, profile ID (none), reserved
    p.extend_from_slice(&(n_tags as u32).to_be_bytes());
    for (sig, off, len) in table {
        p.extend_from_slice(&sig);
        p.extend_from_slice(&(off as u32).to_be_bytes());
        p.extend_from_slice(&(len as u32).to_be_bytes());
    }
    p.extend_from_slice(&body);
    debug_assert_eq!(p.len(), size);
    p
}

/// The colorants of sRGB (Bradford-adapted to D50).
pub fn srgb() -> M3 {
    colorants_from(SRGB_PRIMARIES, D65)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs() {
        // sRGB working space to sRGB: untouched
        let out = Output::new(ExportSpace::Srgb, None);
        assert!(out.matrix.is_none());
        let mut v = vec![0.2, 0.5, 0.9];
        out.convert(&mut v);
        assert_eq!(v, [0.2, 0.5, 0.9]);
        // to P3: grey stays grey, pure sRGB red is less saturated in P3
        let p3 = Output::new(ExportSpace::DisplayP3, None);
        let mut v = vec![0.5, 0.5, 0.5, 1.0, 0.0, 0.0];
        p3.convert(&mut v);
        assert!((v[0] - 0.5).abs() < 1e-3 && (v[1] - 0.5).abs() < 1e-3 && (v[2] - 0.5).abs() < 1e-3, "{v:?}");
        assert!(v[3] < 0.95 && v[4] > 0.1 && v[5] > 0.05, "{v:?}");
        // a P3 source to sRGB: P3's red is out of sRGB's gamut and clips
        let src = profile("P3", &display_p3());
        let s = Output::new(ExportSpace::Srgb, Some(&src));
        let mut v = vec![1.0, 0.0, 0.0];
        s.convert(&mut v);
        assert!(v[0] > 0.9999 && v[1] == 0.0, "{v:?}");
        // to the source: its own profile, the values kept (same curve)
        let s = Output::new(ExportSpace::Source, Some(&src));
        assert_eq!(s.profile, src);
        let mut v = vec![0.3, 0.6, 0.1];
        s.convert(&mut v);
        assert!(v.iter().zip([0.3, 0.6, 0.1]).all(|(a, b)| (a - b).abs() < 1e-3), "{v:?}");
        // no source profile: Source is sRGB
        assert!(Output::new(ExportSpace::Source, None).matrix.is_none());
    }

    #[test]
    fn profile_round_trip() {
        let p = profile("Display P3 (astro-landscape-stacker)", &display_p3());
        assert_eq!(&p[36..40], b"acsp");
        assert_eq!(u32::from_be_bytes(p[..4].try_into().unwrap()) as usize, p.len());
        let back = colorants(&p).unwrap();
        let want = display_p3();
        assert!((0..3).all(|r| (0..3).all(|c| (back[r][c] - want[r][c]).abs() < 1e-4)));
        // the tone curve read back is sRGB's
        let trc = icc::red_trc(&p).unwrap();
        for x in [0.02, 0.2, 0.7] {
            assert!((trc.eval(x) - icc::srgb_decode(x)).abs() < 1e-4);
        }
    }

    #[test]
    fn srgb_colorants_match_the_standard_profile() {
        // the D50 colorants of the usual sRGB profiles (e.g. lcms2's), to their rounding
        let m = srgb();
        let want = [[0.4361, 0.3851, 0.1431], [0.2225, 0.7169, 0.0606], [0.0139, 0.0971, 0.7141]];
        for r in 0..3 {
            for c in 0..3 {
                assert!((m[r][c] - want[r][c]).abs() < 2e-4, "{m:?}");
            }
        }
        // white maps to the PCS white
        let w = apply(&m, [1.0, 1.0, 1.0]);
        assert!((0..3).all(|i| (w[i] - D50_XYZ[i]).abs() < 1e-3), "{w:?}");
    }
}
