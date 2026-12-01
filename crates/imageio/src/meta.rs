//! Frame metadata for the upload screen: exposure, aperture, ISO, focal length, capture time,
//! camera and lens. Camera raws and DNGs through rawler; TIFF exports from their EXIF directory.
//! Fields a file lacks are None (the float TIFFs made by rawpy, for example, carry no EXIF).

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    /// Exposure time in seconds (EXIF ExposureTime: on Sony bulb exposures this is the real
    /// duration, while the maker note says 30 s).
    pub exposure_s: Option<f64>,
    pub aperture: Option<f64>,
    pub iso: Option<u32>,
    pub focal_mm: Option<f64>,
    /// Capture time, `YYYY-MM-DDTHH:MM:SS[.fff][±HH:MM]` (local time as the camera recorded it).
    pub taken: Option<String>,
}

/// EXIF `YYYY:MM:DD HH:MM:SS` plus sub-seconds and offset, as ISO 8601.
pub fn iso_time(dt: &str, subsec: Option<&str>, offset: Option<&str>) -> Option<String> {
    let dt = dt.trim_matches(char::from(0)).trim();
    let (date, time) = dt.split_once(' ')?;
    if date.len() != 10 || time.len() < 8 {
        return None;
    }
    let mut s = format!("{}T{}", date.replace(':', "-"), &time[..8]);
    if let Some(ss) = subsec.map(|v| v.trim_matches(char::from(0)).trim()).filter(|v| !v.is_empty()) {
        s.push('.');
        s.push_str(ss);
    }
    if let Some(o) = offset.map(|v| v.trim_matches(char::from(0)).trim()).filter(|v| v.len() == 6) {
        s.push_str(o);
    }
    Some(s)
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim_matches(char::from(0)).trim().to_string()).filter(|s| !s.is_empty())
}

/// Metadata of a frame file.
pub fn read_meta(path: &Path) -> Result<FrameMeta> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "tif" || ext == "tiff" { read_tiff_meta(path) } else { read_raw_meta(path) }
}

fn read_raw_meta(path: &Path) -> Result<FrameMeta> {
    let src =
        rawler::rawsource::RawSource::new(path).with_context(|| format!("opening {}", path.display()))?;
    let dec = rawler::get_decoder(&src).with_context(|| format!("reading {}", path.display()))?;
    let md = dec
        .raw_metadata(&src, &rawler::decoders::RawDecodeParams::default())
        .with_context(|| format!("reading the metadata of {}", path.display()))?;
    let e = &md.exif;
    let rat = |r: &Option<rawler::formats::tiff::Rational>| {
        r.as_ref().filter(|r| r.d != 0).map(|r| r.n as f64 / r.d as f64)
    };
    let lens = non_empty(e.lens_model.clone()).or_else(|| md.lens.as_ref().map(|l| l.lens_model.clone()));
    Ok(FrameMeta {
        make: non_empty(Some(md.make.clone())),
        model: non_empty(Some(md.model.clone())),
        lens: non_empty(lens),
        exposure_s: rat(&e.exposure_time),
        aperture: rat(&e.fnumber),
        iso: e.iso_speed_ratings.map(u32::from).or(e.iso_speed).or(e.recommended_exposure_index),
        focal_mm: rat(&e.focal_length),
        taken: e
            .date_time_original
            .as_deref()
            .and_then(|d| iso_time(d, e.sub_sec_time_original.as_deref(), e.offset_time_original.as_deref())),
    })
}

fn read_tiff_meta(path: &Path) -> Result<FrameMeta> {
    use tiff::decoder::Decoder;
    use tiff::decoder::ifd::Value;
    use tiff::tags::{IfdPointer, Tag};
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(std::io::BufReader::new(file))?;
    let text = |v: Option<Value>| v.and_then(|v| v.into_string().ok());
    let num = |v: Option<Value>| -> Option<f64> {
        match v? {
            Value::Rational(n, d) if d != 0 => Some(n as f64 / d as f64),
            Value::SRational(n, d) if d != 0 => Some(n as f64 / d as f64),
            Value::Short(s) => Some(s as f64),
            Value::Unsigned(u) => Some(u as f64),
            Value::Double(f) => Some(f),
            Value::Float(f) => Some(f as f64),
            Value::List(l) => l.into_iter().next().and_then(|v| match v {
                Value::Rational(n, d) if d != 0 => Some(n as f64 / d as f64),
                Value::Short(s) => Some(s as f64),
                Value::Unsigned(u) => Some(u as f64),
                _ => None,
            }),
            _ => None,
        }
    };
    let mut m = FrameMeta {
        make: non_empty(text(dec.find_tag(Tag::Make)?)),
        model: non_empty(text(dec.find_tag(Tag::Model)?)),
        ..Default::default()
    };
    let exif = dec.find_tag_unsigned::<u64>(Tag::ExifDirectory)?;
    if let Some(ptr) = exif {
        let dir = dec.read_directory(IfdPointer(ptr))?;
        let mut t = dec.read_directory_tags(&dir);
        let mut get = |code: u16| t.find_tag(Tag::Unknown(code)).ok().flatten();
        m.exposure_s = num(get(0x829A));
        m.aperture = num(get(0x829D));
        m.iso = num(get(0x8827)).map(|v| v as u32);
        m.focal_mm = num(get(0x920A));
        m.lens = non_empty(text(get(0xA434)));
        let (dt, ss, off) = (text(get(0x9003)), text(get(0x9291)), text(get(0x9011)));
        m.taken = dt.as_deref().and_then(|d| iso_time(d, ss.as_deref(), off.as_deref()));
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_times() {
        assert_eq!(iso_time("2026:09:11 22:14:03", None, None).as_deref(), Some("2026-09-11T22:14:03"));
        assert_eq!(
            iso_time("2026:09:11 22:14:03\0", Some("12"), Some("-04:00")).as_deref(),
            Some("2026-09-11T22:14:03.12-04:00")
        );
        assert_eq!(iso_time("garbage", None, None), None);
    }

    #[test]
    fn float_tiff_without_exif() {
        let p = std::env::temp_dir().join(format!("meta-test-{}.tif", std::process::id()));
        crate::write_tiff_f32(&p, &engine::Image::new(4, 3, 3)).unwrap();
        let m = read_meta(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(m, FrameMeta::default());
    }
}
