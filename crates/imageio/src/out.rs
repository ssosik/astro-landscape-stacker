//! Stage 14: encoding and saving results. Port of `OutSpace`, `save_tiff`, `preview` and the
//! PNG writes in `reference/python/milky_way_stack.py`.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result};
use engine::{Image, Plane};
use tiff::encoder::{Compression, DeflateLevel, TiffEncoder, colortype};
use tiff::tags::Tag;

use crate::icc;

/// How results are encoded: linear, sRGB, or the input TIFFs' own ICC tone curve (with the
/// profile embedded, so editors read the colours exactly as the exports).
pub enum OutSpace {
    Linear,
    Srgb,
    /// Encoded code value → linear, made monotonic; inverted by interpolation.
    Icc {
        profile: Vec<u8>,
        lut: Vec<f64>,
    },
}

impl OutSpace {
    /// Linear [0, 1] → encoded [0, 1].
    pub fn encode(&self, v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0);
        match self {
            OutSpace::Linear => v,
            OutSpace::Srgb => icc::srgb_encode(v),
            OutSpace::Icc { lut, .. } => {
                // np.interp(v, lut, codes): the first point where lut reaches v
                let x = v as f64;
                let n = lut.len();
                if x <= lut[0] {
                    return 0.0;
                }
                if x >= lut[n - 1] {
                    return 1.0;
                }
                let j = lut.partition_point(|&l| l <= x); // lut[j-1] <= x < lut[j]
                let (a, b) = (lut[j - 1], lut[j]);
                let t = if b > a { (x - a) / (b - a) } else { 0.0 };
                (((j - 1) as f64 + t) / (n - 1) as f64) as f32
            }
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            OutSpace::Linear => "linear",
            OutSpace::Srgb => "sRGB",
            OutSpace::Icc { .. } => "input ICC profile",
        }
    }

    pub fn new(linear: bool, icc_profile: Option<Vec<u8>>) -> Self {
        if linear {
            return OutSpace::Linear;
        }
        match icc_profile.and_then(|p| icc::red_trc(&p).map(|t| (p, t))) {
            Some((profile, trc)) => {
                let mut lut: Vec<f64> = (0..65536).map(|i| trc.eval(i as f64 / 65535.0)).collect();
                for i in 1..lut.len() {
                    lut[i] = lut[i].max(lut[i - 1]);
                }
                OutSpace::Icc { profile, lut }
            }
            None => OutSpace::Srgb,
        }
    }
}

/// The display stretch of the previews and viewer tiles: per channel, subtract 0.9 x the 5th
/// percentile (the sky background), scale so the 99.8th percentile maps to 1, arcsinh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    pub bg: [f32; 3],
    pub top: f32,
}

impl Stretch {
    /// Linear value of channel `c` → display value in 0..1.
    #[inline]
    pub fn apply(&self, v: f32, c: usize) -> f32 {
        let x = (v - self.bg[c] * 0.9).max(0.0);
        (((x / self.top) * 8.0).asinh() / 8f32.asinh()).clamp(0.0, 1.0)
    }

    /// Measured on `img` downsampled to `width` px wide (what the preview shows).
    pub fn measure(img: &Image, width: usize) -> (Self, [Plane<f32>; 3]) {
        let (w, h) = (img.width, img.height);
        let (pw, ph) = (width, (width as f64 * h as f64 / w as f64) as usize);
        let small: [Plane<f32>; 3] =
            std::array::from_fn(|c| engine::resize::area_by(w, h, pw, ph, |i| img.plane(c)[i]));
        let bg: [f32; 3] = std::array::from_fn(|c| {
            let mut v = small[c].data.clone();
            engine::filters::percentile_inplace(&mut v, 5.0) as f32
        });
        let mut all: Vec<f32> =
            (0..3).flat_map(|c| small[c].data.iter().map(move |&s| (s - bg[c] * 0.9).max(0.0))).collect();
        let top = engine::filters::percentile_inplace(&mut all, 99.8) as f32;
        (Self { bg, top }, small)
    }
}

/// Width and height of a PNG, from its header.
pub fn png_size(path: &Path) -> Result<(usize, usize)> {
    let file =
        std::io::BufReader::new(File::open(path).with_context(|| format!("opening {}", path.display()))?);
    let info = png::Decoder::new(file).read_info()?.info().clone();
    Ok((info.width as usize, info.height as usize))
}

/// Read a greyscale PNG (8 or 16 bit) as values in [0, 1].
pub fn read_png_gray(path: &Path) -> Result<Plane<f32>> {
    let file =
        std::io::BufReader::new(File::open(path).with_context(|| format!("opening {}", path.display()))?);
    let mut reader = png::Decoder::new(file).read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size().context("PNG too large")?];
    let info = reader.next_frame(&mut buf)?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = info.color_type.samples();
    let vals: Vec<f32> = match info.bit_depth {
        png::BitDepth::Sixteen => buf
            .as_chunks::<2>()
            .0
            .iter()
            .step_by(ch)
            .map(|b| u16::from_be_bytes(*b) as f32 / 65535.0)
            .collect(),
        _ => buf.iter().step_by(ch).map(|&b| b as f32 / 255.0).collect(),
    };
    Ok(Plane::from_vec(w, h, vals[..w * h].to_vec()))
}

/// JPEG of interleaved 8-bit RGB.
pub fn save_jpeg(path: &Path, w: usize, h: usize, data: &[u8], quality: u8) -> Result<()> {
    save_jpeg_icc(path, w, h, data, quality, None)
}

/// JPEG of interleaved 8-bit RGB, with an ICC profile when given.
pub fn save_jpeg_icc(
    path: &Path,
    w: usize,
    h: usize,
    data: &[u8],
    quality: u8,
    icc: Option<&[u8]>,
) -> Result<()> {
    anyhow::ensure!(w <= 65535 && h <= 65535, "JPEG is limited to 65535 px a side");
    let mut enc = jpeg_encoder::Encoder::new_file(path, quality)?;
    if let Some(p) = icc {
        enc.add_icc_profile(p)?;
    }
    enc.encode(data, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)?;
    Ok(())
}

/// 8-bit greyscale PNG.
pub fn save_png8(path: &Path, w: usize, h: usize, data: &[u8]) -> Result<()> {
    write_png(path, w, h, png::BitDepth::Eight, data, png::Compression::Balanced)
}

/// 8-bit greyscale PNG, compressed for speed (region masks, rewritten on every brush stroke).
pub fn save_png8_fast(path: &Path, w: usize, h: usize, data: &[u8]) -> Result<()> {
    write_png(path, w, h, png::BitDepth::Eight, data, png::Compression::Fast)
}

/// 16-bit greyscale PNG of a [0, 1] plane (the matte: white = sky).
pub fn save_png16(path: &Path, p: &Plane<f32>) -> Result<()> {
    let bytes: Vec<u8> =
        p.data.iter().flat_map(|&v| ((v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_be_bytes()).collect();
    write_png(path, p.width, p.height, png::BitDepth::Sixteen, &bytes, png::Compression::Balanced)
}

/// The stretched JPEG preview (`width` px wide): background subtracted (5th percentile per
/// channel), scaled to the 99.8th percentile, arcsinh stretch.
pub fn save_preview(path: &Path, img: &Image, width: usize) -> Result<()> {
    let (stretch, small) = Stretch::measure(img, width);
    let (pw, ph) = (small[0].width, small[0].height);
    let rgb: Vec<u8> = (0..pw * ph)
        .flat_map(|i| (0..3).map(move |c| (i, c)))
        .map(|(i, c)| (stretch.apply(small[c].data[i], c) * 255.0) as u8)
        .collect();
    let enc =
        jpeg_encoder::Encoder::new_file(path, 90).with_context(|| format!("creating {}", path.display()))?;
    enc.encode(&rgb, pw as u16, ph as u16, jpeg_encoder::ColorType::Rgb)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// 16-bit RGB TIFF, encoded in `space`, zlib-compressed, with the ICC profile when encoding
/// with one.
pub fn save_tiff(path: &Path, img: &Image, space: &OutSpace) -> Result<()> {
    let data = img.to_interleaved(|v| (space.encode(v).clamp(0.0, 1.0) * 65535.0 + 0.5) as u16);
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(file))?
        .with_compression(Compression::Deflate(DeflateLevel::Balanced));
    let mut im = enc.new_image::<colortype::RGB16>(img.width as u32, img.height as u32)?;
    if let OutSpace::Icc { profile, .. } = space {
        im.encoder().write_tag(Tag::IccProfile, &profile[..])?;
    }
    im.write_data(&data).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// 16-bit RGB TIFF of interleaved samples (no colour profile: read as sRGB).
pub fn save_tiff16_rgb(path: &Path, w: usize, h: usize, data: &[u16]) -> Result<()> {
    save_tiff16_rgb_icc(path, w, h, data, None)
}

/// 16-bit RGB TIFF of interleaved samples, with an ICC profile when given.
pub fn save_tiff16_rgb_icc(path: &Path, w: usize, h: usize, data: &[u16], icc: Option<&[u8]>) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc =
        TiffEncoder::new(BufWriter::new(file))?.with_compression(Compression::Deflate(DeflateLevel::Fast));
    let mut im = enc.new_image::<colortype::RGB16>(w as u32, h as u32)?;
    if let Some(p) = icc {
        im.encoder().write_tag(Tag::IccProfile, p)?;
    }
    im.write_data(data).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn write_png(
    path: &Path,
    w: usize,
    h: usize,
    depth: png::BitDepth,
    data: &[u8],
    compression: png::Compression,
) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(depth);
    enc.set_compression(compression);
    enc.write_header()?.write_image_data(data).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icc_encode_inverts_the_curve() {
        // a gamma-2.2 'curv' profile
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&1u32.to_be_bytes());
        t.extend_from_slice(&((2.2f64 * 256.0) as u16).to_be_bytes());
        let mut p = vec![0u8; 128];
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(b"rTRC");
        p.extend_from_slice(&(144u32).to_be_bytes());
        p.extend_from_slice(&(t.len() as u32).to_be_bytes());
        p.extend_from_slice(&t);
        let s = OutSpace::new(false, Some(p));
        assert_eq!(s.name(), "input ICC profile");
        let g = 563.0f64 / 256.0;
        for v in [0.01f32, 0.18, 0.5, 0.9] {
            let e = s.encode(v) as f64;
            assert!((e.powf(g) - v as f64).abs() < 1e-4, "{v} -> {e}");
        }
        assert_eq!(OutSpace::new(false, None).name(), "sRGB");
        assert_eq!(OutSpace::new(true, None).encode(0.25), 0.25);
    }

    #[test]
    fn png16_round_trip() {
        let path = std::env::temp_dir().join(format!("out-test-{}.png", std::process::id()));
        let p = Plane::from_vec(3, 2, vec![0.0, 0.25, 0.5, 0.75, 1.0, 0.1]);
        save_png16(&path, &p).unwrap();
        let back = read_png_gray(&path).unwrap();
        std::fs::remove_file(&path).ok();
        for (a, b) in p.data.iter().zip(&back.data) {
            assert!((a - b).abs() < 1e-5);
        }
    }
}
