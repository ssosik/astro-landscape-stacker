//! Raw and DNG decoding to linear sRGB-primaries float, matching what the Python prototype
//! gets from LibRaw (`rawpy.postprocess(gamma=(1, 1), no_auto_bright=True, output_bps=16,
//! use_camera_wb=True)`):
//!
//! 1. subtract the black level and scale each channel by its as-shot white-balance multiplier
//!    (normalised so the smallest is 1) and by 1 / (white - black), then clip to [0, 1];
//! 2. convert camera RGB to linear sRGB with dcraw's matrix: the D65 `ColorMatrix` (XYZ →
//!    camera) times sRGB → XYZ, rows normalised to sum to 1, inverted; then clip to [0, 1];
//! 3. turn upright from the orientation tag.
//!
//! Only demosaiced (LinearRaw) data is supported for now: DxO PhotoLab's "denoising and optical
//! corrections only" DNG exports. Bayer raws (ARW etc.) need a demosaic, planned for milestone
//! M5 (see PLAN.md).

use std::path::Path;

use anyhow::{Context, Result, bail};
use engine::Image;
use rawler::RawImage;
use rawler::imgop::xyz::Illuminant;
use rawler::rawimage::RawPhotometricInterpretation;

/// Linear sRGB (D65) → XYZ, as in dcraw / LibRaw (`xyz_rgb`).
const SRGB_TO_XYZ: [[f64; 3]; 3] =
    [[0.412453, 0.357580, 0.180423], [0.212671, 0.715160, 0.072169], [0.019334, 0.119193, 0.950227]];

/// Facts about a decoded frame that later stages and logs need.
#[derive(Clone, Debug)]
pub struct RawInfo {
    pub make: String,
    pub model: String,
    /// As-shot white balance multipliers (R, G, B), normalised to a minimum of 1.
    pub wb: [f32; 3],
    /// Camera RGB → linear sRGB matrix that was applied.
    pub cam_to_srgb: [[f32; 3]; 3],
    /// EXIF/TIFF orientation (1–8) that was applied to turn the image upright.
    pub orientation: u16,
}

pub fn decode_raw(path: &Path) -> Result<(Image, RawInfo)> {
    let raw = rawler::decode_file(path).with_context(|| format!("decoding {}", path.display()))?;
    develop(&raw).with_context(|| format!("developing {}", path.display()))
}

fn develop(raw: &RawImage) -> Result<(Image, RawInfo)> {
    match &raw.photometric {
        RawPhotometricInterpretation::LinearRaw if raw.cpp == 3 => {}
        RawPhotometricInterpretation::Cfa(_) => bail!(
            "{} {}: Bayer raw files need demosaicing, which is not implemented yet (milestone M5). \
             Export the frames from DxO PhotoLab as DNG with 'denoising and optical corrections \
             only' and stack those.",
            raw.make,
            raw.model
        ),
        other => bail!("unsupported raw layout: {other:?} with {} components per pixel", raw.cpp),
    }

    let xyz_to_cam = pick_color_matrix(raw)?;
    let m = camera_to_srgb(xyz_to_cam)?;
    let wb = normalized_wb(raw.wb_coeffs)?;

    let black = raw.blacklevel.as_vec();
    let white = raw.whitelevel.as_vec();
    let mut scale = [0f32; 3];
    let mut offset = [0f32; 3];
    for c in 0..3 {
        let (b, w) = (black[c % black.len()], white[c % white.len()]);
        if w <= b {
            bail!("white level {w} is not above black level {b}");
        }
        scale[c] = wb[c] / (w - b);
        offset[c] = b;
    }

    let mf: [[f32; 3]; 3] = m.map(|row| row.map(|v| v as f32));
    // read samples in place (a converted f32 copy of the raw data would be another
    // 4 bytes per sample)
    let sample = |i: usize| -> f32 {
        match &raw.data {
            rawler::RawImageData::Integer(v) => v[i] as f32,
            rawler::RawImageData::Float(v) => v[i],
        }
    };
    let (w, h) = (raw.width, raw.height);
    let mut img = Image::new(w, h, 3);
    {
        use rayon::prelude::*;
        let n = w * h;
        let (r, rest) = img.data.split_at_mut(n);
        let (g, b) = rest.split_at_mut(n);
        r.par_chunks_mut(w).zip(g.par_chunks_mut(w)).zip(b.par_chunks_mut(w)).enumerate().for_each(
            |(y, ((r, g), b))| {
                let base = y * w * 3;
                for x in 0..w {
                    let mut cam = [0f32; 3];
                    for c in 0..3 {
                        cam[c] = ((sample(base + x * 3 + c) - offset[c]) * scale[c]).clamp(0.0, 1.0);
                    }
                    let out = mf.map(|m| (m[0] * cam[0] + m[1] * cam[1] + m[2] * cam[2]).clamp(0.0, 1.0));
                    (r[x], g[x], b[x]) = (out[0], out[1], out[2]);
                }
            },
        );
    }

    let orientation = orientation_code(&raw.orientation);
    let info = RawInfo { make: raw.make.clone(), model: raw.model.clone(), wb, cam_to_srgb: mf, orientation };
    Ok((img.oriented(orientation), info))
}

/// The XYZ → camera matrix for D65 if the file has one (as LibRaw uses), else the first.
fn pick_color_matrix(raw: &RawImage) -> Result<[[f64; 3]; 3]> {
    let flat = raw
        .color_matrix
        .get(&Illuminant::D65)
        .or_else(|| raw.color_matrix.values().next())
        .context("file has no colour matrix")?;
    if flat.len() < 9 {
        bail!("colour matrix has {} entries, expected 9", flat.len());
    }
    Ok(std::array::from_fn(|i| std::array::from_fn(|j| flat[i * 3 + j] as f64)))
}

/// dcraw's `cam_xyz_coeff`: camera → sRGB from an XYZ → camera matrix, so that camera white
/// (1, 1, 1) after white balance maps to sRGB white.
pub fn camera_to_srgb(xyz_to_cam: [[f64; 3]; 3]) -> Result<[[f64; 3]; 3]> {
    let mut srgb_to_cam = mul(xyz_to_cam, SRGB_TO_XYZ);
    for row in &mut srgb_to_cam {
        let s: f64 = row.iter().sum();
        if s.abs() < 1e-9 {
            bail!("degenerate colour matrix");
        }
        row.iter_mut().for_each(|v| *v /= s);
    }
    invert(srgb_to_cam).context("colour matrix is not invertible")
}

fn normalized_wb(coeffs: [f32; 4]) -> Result<[f32; 3]> {
    let wb = [coeffs[0], coeffs[1], coeffs[2]];
    if wb.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        bail!("no usable as-shot white balance in the file: {coeffs:?}");
    }
    let min = wb.iter().copied().fold(f32::MAX, f32::min);
    Ok(wb.map(|v| v / min))
}

fn orientation_code(o: &rawler::Orientation) -> u16 {
    use rawler::Orientation::*;
    match o {
        HorizontalFlip => 2,
        Rotate180 => 3,
        VerticalFlip => 4,
        Transpose => 5,
        Rotate90 => 6,
        Transverse => 7,
        Rotate270 => 8,
        Normal | Unknown => 1,
    }
}

fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn invert(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c = |r: usize, c: usize| {
        let (r1, r2) = ((r + 1) % 3, (r + 2) % 3);
        let (c1, c2) = ((c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = m[0][0] * c(0, 0) + m[0][1] * c(0, 1) + m[0][2] * c(0, 2);
    if det.abs() < 1e-12 {
        return None;
    }
    // inverse = adjugate / det; adjugate is the transposed cofactor matrix
    Some(std::array::from_fn(|i| std::array::from_fn(|j| c(j, i) / det)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invert_round_trip() {
        let m = [[2.0, 1.0, 0.0], [0.5, 3.0, 1.0], [0.0, 1.0, 4.0]];
        let p = mul(m, invert(m).unwrap());
        for (i, row) in p.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12);
            }
        }
    }

    /// The Sony A7 IV D65 matrix from a DxO DNG gives the camera → sRGB matrix that LibRaw
    /// reports for the same file (`rawpy.RawPy.color_matrix`).
    #[test]
    fn matches_libraw_matrix_for_a7iv() {
        let xyz_to_cam = [[0.746, -0.2365, -0.0588], [-0.5687, 1.3442, 0.2474], [-0.0624, 0.1156, 0.6584]];
        let libraw = [[1.6361, -0.4486, -0.1874], [-0.1152, 1.4890, -0.3738], [-0.0047, -0.3236, 1.3283]];
        let m = camera_to_srgb(xyz_to_cam).unwrap();
        for i in 0..3 {
            for j in 0..3 {
                assert!((m[i][j] - libraw[i][j]).abs() < 2e-4, "[{i}][{j}] {} vs {}", m[i][j], libraw[i][j]);
            }
            assert!((m[i].iter().sum::<f64>() - 1.0).abs() < 1e-9, "rows keep white");
        }
    }
}
