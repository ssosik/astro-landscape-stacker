//! TIFF read and write. Reading is a port of the Python prototype's `load_tiff`: integer
//! samples are decoded to linear light through the embedded ICC profile's tone curve (or the
//! sRGB curve if there is no profile); float samples are taken as linear.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;

use anyhow::{Context, Result, bail};
use engine::Image;
use tiff::decoder::{Decoder, DecodingResult, Limits};
use tiff::encoder::{TiffEncoder, colortype};
use tiff::tags::Tag;

use crate::icc::{self, Trc};

/// Encoding of a 16-bit output TIFF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding16 {
    /// Linear code values (like rawpy `gamma=(1, 1)`). No profile is embedded, so readers
    /// will assume sRGB; use for comparisons, not for viewing.
    Linear,
    /// The sRGB tone curve, for viewing.
    Srgb,
}

/// A TIFF decoded to linear float, with what was used to linearise it.
pub struct LoadedTiff {
    pub image: Image,
    pub icc: Option<Vec<u8>>,
    /// How integer samples were turned into linear light.
    pub transfer: Transfer,
}

/// How to interpret integer samples of an untagged or tagged TIFF.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ReadAs {
    /// Use the ICC profile's tone curve, or sRGB without one (what the Python stacker does).
    #[default]
    Profile,
    /// Integer samples are linear code values (e.g. rawpy / LibRaw `gamma=(1, 1)` output).
    Linear,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Transfer {
    /// Float samples, taken as linear.
    LinearFloat,
    /// Integer samples decoded through the embedded profile's tone curve.
    IccCurve,
    /// Integer samples with no usable profile, decoded as sRGB.
    SrgbAssumed,
    /// Integer samples taken as linear (the caller asked for it).
    LinearAssumed,
}

fn deinterleave<T: Copy + Sync>(
    w: usize,
    h: usize,
    channels: usize,
    keep: usize,
    src: &[T],
    f: impl Fn(T) -> f32 + Sync,
) -> Image {
    if channels == keep {
        let img = Image::from_interleaved(w, h, channels, src, f);
        return if keep == 1 { grey_to_rgb(img) } else { img };
    }
    // drop trailing (alpha) samples
    let stripped: Vec<T> = src.chunks_exact(channels).flat_map(|px| px[..keep].iter().copied()).collect();
    let img = Image::from_interleaved(w, h, keep, &stripped, f);
    if keep == 1 { grey_to_rgb(img) } else { img }
}

fn grey_to_rgb(img: Image) -> Image {
    let mut data = Vec::with_capacity(img.data.len() * 3);
    for _ in 0..3 {
        data.extend_from_slice(&img.data);
    }
    Image::from_planar(img.width, img.height, 3, data)
}

fn quantize16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
}

/// The ICC profile of a TIFF, without reading its pixels.
pub fn read_icc(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec =
        Decoder::new(BufReader::new(file)).with_context(|| format!("reading TIFF {}", path.display()))?;
    Ok(dec.find_tag(Tag::IccProfile)?.map(|v| v.into_u8_vec()).transpose()?)
}

/// Read a greyscale (or RGB, averaged) TIFF as a mask: set where the value is above half
/// of the maximum.
pub fn read_mask(path: &Path) -> Result<engine::Mask> {
    let t = read_tiff(path, ReadAs::Linear)?;
    let img = t.image;
    let max = img.data.iter().copied().fold(0f32, f32::max);
    let n = img.pixels();
    let data = (0..n)
        .map(|i| {
            let v = (0..img.channels).map(|c| img.data[c * n + i]).sum::<f32>() / img.channels as f32;
            max > 0.0 && v > 0.5 * max
        })
        .collect();
    Ok(engine::Mask::from_vec(img.width, img.height, data))
}

pub fn read_tiff(path: &Path, read_as: ReadAs) -> Result<LoadedTiff> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(file))
        .with_context(|| format!("reading TIFF {}", path.display()))?
        .with_limits(Limits::unlimited());
    let (w, h) = dec.dimensions()?;
    let (w, h) = (w as usize, h as usize);
    let channels = match dec.colortype()? {
        tiff::ColorType::Gray(_) => 1,
        tiff::ColorType::GrayA(_) => 2,
        tiff::ColorType::RGB(_) => 3,
        tiff::ColorType::RGBA(_) => 4,
        other => bail!("{}: unsupported TIFF colour type {other:?}", path.display()),
    };
    let icc = dec.find_tag(Tag::IccProfile)?.map(|v| v.into_u8_vec()).transpose()?;
    let orientation = dec.find_tag_unsigned::<u16>(Tag::Orientation)?.unwrap_or(1);
    let data = dec.read_image().with_context(|| format!("decoding pixels of {}", path.display()))?;

    // keep RGB (or grey, expanded to RGB) and drop alpha, as load_tiff does
    let keep = if channels >= 3 { 3 } else { 1 };
    let (curve, transfer) = match (read_as, &icc) {
        (ReadAs::Linear, _) => (Trc::Identity, Transfer::LinearAssumed),
        (ReadAs::Profile, Some(p)) => match icc::red_trc(p) {
            Some(t) => (t, Transfer::IccCurve),
            None => (Trc::Srgb, Transfer::SrgbAssumed),
        },
        (ReadAs::Profile, None) => (Trc::Srgb, Transfer::SrgbAssumed),
    };

    let image = match data {
        DecodingResult::U8(v) => {
            let lut = curve.lut(u8::MAX as usize + 1);
            deinterleave(w, h, channels, keep, &v, |s| lut[s as usize])
        }
        DecodingResult::U16(v) => {
            let lut = curve.lut(u16::MAX as usize + 1);
            deinterleave(w, h, channels, keep, &v, |s| lut[s as usize])
        }
        DecodingResult::F16(v) => {
            return Ok(LoadedTiff {
                image: deinterleave(w, h, channels, keep, &v, |s| s.to_f32()).oriented(orientation),
                icc,
                transfer: Transfer::LinearFloat,
            });
        }
        DecodingResult::F32(v) => {
            return Ok(LoadedTiff {
                image: deinterleave(w, h, channels, keep, &v, |s| s).oriented(orientation),
                icc,
                transfer: Transfer::LinearFloat,
            });
        }
        DecodingResult::F64(v) => {
            return Ok(LoadedTiff {
                image: deinterleave(w, h, channels, keep, &v, |s| s as f32).oriented(orientation),
                icc,
                transfer: Transfer::LinearFloat,
            });
        }
        _ => bail!("{}: unsupported TIFF sample format", path.display()),
    };
    Ok(LoadedTiff { image: image.oriented(orientation), icc, transfer })
}

/// Write an 8-bit greyscale TIFF.
pub fn write_gray8(path: &Path, width: usize, height: usize, data: &[u8]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(file))?;
    enc.write_image::<colortype::Gray8>(width as u32, height as u32, data)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write a mask as an 8-bit greyscale TIFF (255 = set).
pub fn write_mask(path: &Path, m: &engine::Mask) -> Result<()> {
    let data: Vec<u8> = m.data.iter().map(|&b| if b { 255 } else { 0 }).collect();
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(file))?;
    enc.write_image::<colortype::Gray8>(m.width as u32, m.height as u32, &data)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write an RGB image as a 32-bit float TIFF (linear).
pub fn write_tiff_f32(path: &Path, img: &Image) -> Result<()> {
    if img.channels != 3 {
        bail!("write_tiff_f32 expects 3 channels, got {}", img.channels);
    }
    let samples = img.to_interleaved(|v| v);
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(file))?;
    enc.write_image::<colortype::RGB32Float>(img.width as u32, img.height as u32, &samples)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write an RGB image as a 16-bit TIFF, optionally embedding an ICC profile.
pub fn write_tiff16(path: &Path, img: &Image, encoding: Encoding16, icc: Option<&[u8]>) -> Result<()> {
    if img.channels != 3 {
        bail!("write_tiff16 expects 3 channels, got {}", img.channels);
    }
    let samples = match encoding {
        Encoding16::Linear => img.to_interleaved(quantize16),
        Encoding16::Srgb => img.to_interleaved(|v| quantize16(icc::srgb_encode(v))),
    };
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(file))?;
    let mut im = enc.new_image::<colortype::RGB16>(img.width as u32, img.height as u32)?;
    if let Some(p) = icc {
        im.encoder().write_tag(Tag::IccProfile, p)?;
    }
    im.write_data(&samples).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_round_trip_is_exact() {
        let p = tmp("f32.tif");
        let img = gradient();
        write_tiff_f32(&p, &img).unwrap();
        let back = read_tiff(&p, ReadAs::Profile).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(back.transfer, Transfer::LinearFloat);
        assert_eq!(back.image, img);
    }

    fn gradient() -> Image {
        let (w, h) = (17, 5);
        let data = (0..w * h * 3).map(|i| (i % 97) as f32 / 96.0).collect();
        Image::from_planar(w, h, 3, data)
    }

    #[test]
    fn linear16_round_trip() {
        let p = tmp("lin16.tif");
        let img = gradient();
        write_tiff16(&p, &img, Encoding16::Linear, None).unwrap();
        let back = read_tiff(&p, ReadAs::Linear).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(back.transfer, Transfer::LinearAssumed);
        let d = engine::stats::diff_stats(&img, &back.image, None, 0.0);
        assert!(d.max <= 0.5 / 65535.0 + 1e-7, "max {}", d.max);
    }

    #[test]
    fn srgb16_round_trip_decodes_curve() {
        let p = tmp("srgb16.tif");
        let img = gradient();
        write_tiff16(&p, &img, Encoding16::Srgb, None).unwrap();
        let back = read_tiff(&p, ReadAs::Profile).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(back.transfer, Transfer::SrgbAssumed);
        let d = engine::stats::diff_stats(&img, &back.image, None, 0.0);
        assert!(d.max < 1e-4, "max {}", d.max);
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("imageio-test-{}-{name}", std::process::id()))
    }
}
