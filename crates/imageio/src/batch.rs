//! Loading a batch for `engine::pipeline::run` and saving its outputs: shared by the
//! `astro-stack stack` command and the server's stacking jobs.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use engine::pipeline::{Output, ShotWhen};
use engine::{Image, Mask, Plane};

use crate::discover::Discovery;
use crate::out::{self, OutSpace};
use crate::{ReadAs, load_image, read_tiff};

/// The files a stack writes: `<stem>.tif` and `<stem>-preview.jpg`, and with the parts also
/// `-sky.tif`, `-ground.tif`, `-mask.png` and `-skycount.png`.
#[derive(Clone, Debug)]
pub struct OutputPaths {
    pub result: PathBuf,
    pub preview: PathBuf,
    pub sky: PathBuf,
    pub ground: PathBuf,
    pub mask: PathBuf,
    pub skycount: PathBuf,
}

impl OutputPaths {
    /// Every path written with or without the parts.
    pub fn all(&self, parts: bool) -> Vec<&Path> {
        let mut v = vec![self.result.as_path(), self.preview.as_path()];
        if parts {
            v.extend([
                self.sky.as_path(),
                self.ground.as_path(),
                self.mask.as_path(),
                self.skycount.as_path(),
            ]);
        }
        v
    }

    /// The paths next to `result` (a `.tif`).
    pub fn new(result: &Path) -> Self {
        let stem = result.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let with = |s: &str| result.with_file_name(format!("{stem}{s}"));
        Self {
            result: result.to_path_buf(),
            preview: with("-preview.jpg"),
            sky: with("-sky.tif"),
            ground: with("-ground.tif"),
            mask: with("-mask.png"),
            skycount: with("-skycount.png"),
        }
    }

    /// Write a pipeline result. `n_frames` scales the sky frame count map.
    pub fn save(&self, o: &Output, space: &OutSpace, parts: bool, n_frames: usize) -> Result<()> {
        out::save_tiff(&self.result, &o.result, space)?;
        out::save_preview(&self.preview, &o.result, 2400)?;
        if parts {
            out::save_tiff(&self.sky, &o.sky, space)?;
            out::save_tiff(&self.ground, &o.ground, space)?;
            out::save_png16(&self.mask, &o.alpha)?;
            let n = n_frames as f32;
            let cnt: Vec<u8> =
                o.count.data.iter().map(|&v| ((v / n).clamp(0.0, 1.0) * 255.0) as u8).collect();
            out::save_png8(&self.skycount, o.count.width, o.count.height, &cnt)?;
        }
        Ok(())
    }
}

/// Decode every discovered frame, a few at a time (each decode holds the raw data and its
/// developed copy until done), each moved into a memory-mapped temp file in `scratch` (if given)
/// as soon as it is decoded. Checks that the frames share one size.
pub fn load_frames(d: &Discovery, scratch: Option<&Path>) -> Result<Vec<Image>> {
    use rayon::prelude::*;
    if d.frames.len() < 2 {
        bail!(
            "need at least 2 frames, found {} (a folder is searched for raws and DNGs; name TIFFs individually)",
            d.frames.len()
        );
    }
    let mut frames: Vec<Image> = Vec::with_capacity(d.frames.len());
    for group in d.frames.chunks(3) {
        let loaded: Vec<Image> = group
            .par_iter()
            .map(|f| Ok(load_image(&f.path, ReadAs::Profile)?.into_scratch(scratch)?))
            .collect::<Result<_>>()?;
        frames.extend(loaded);
    }
    let first = &frames[0];
    for (f, img) in d.frames.iter().zip(&frames) {
        if (img.width, img.height) != (first.width, first.height) {
            bail!(
                "{} is {}x{}, the first frame is {}x{}",
                f.id,
                img.width,
                img.height,
                first.width,
                first.height
            );
        }
    }
    Ok(frames)
}

/// A sky mask image (white = sky), as the Python `load_mask` reads it: the mean of the colour
/// channels, normalised to its maximum, resized (linear) to the frame size if needed, and
/// thresholded at 0.5.
pub fn load_mask(path: &Path, w: usize, h: usize) -> Result<Mask> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let grey: Plane<f32> = if ext == "png" {
        out::read_png_gray(path)?
    } else {
        let t = read_tiff(path, ReadAs::Linear)?;
        let n = t.image.pixels();
        Plane::from_vec(
            t.image.width,
            t.image.height,
            (0..n).map(|i| (t.image.data[i] + t.image.data[n + i] + t.image.data[2 * n + i]) / 3.0).collect(),
        )
    };
    let max = grey.data.iter().copied().fold(0f32, f32::max).max(1e-12);
    let grey = grey.map(|v| v / max);
    let grey = if (grey.width, grey.height) != (w, h) { engine::resize::linear(&grey, w, h) } else { grey };
    Ok(grey.map(|v| v > 0.5))
}

/// The output encoding: linear if asked, else the first export's ICC profile, else sRGB.
pub fn output_space(d: &Discovery, linear: bool) -> OutSpace {
    let first = &d.frames[0].path;
    let is_tiff =
        first.extension().is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    let icc = is_tiff.then(|| read_tiff(first, ReadAs::Profile).ok().and_then(|t| t.icc)).flatten();
    OutSpace::new(linear, icc)
}

/// Index of the frame named `r` (file name or stem).
pub fn reference_index(d: &Discovery, r: &str) -> Result<usize> {
    let key = Path::new(r).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    d.frames
        .iter()
        .position(|f| f.id == key || f.path.file_stem().is_some_and(|s| s.to_string_lossy() == key))
        .ok_or_else(|| anyhow::anyhow!("reference {r} is not among the frames"))
}

/// When a single ground frame was shot relative to the batch, by file name (as the Python
/// compares them).
pub fn shot_when(stem: &str, ids: &[String]) -> ShotWhen {
    if ids.first().is_some_and(|f| stem < f.as_str()) {
        ShotWhen::Before
    } else if ids.last().is_some_and(|l| stem > l.as_str()) {
        ShotWhen::After
    } else {
        ShotWhen::During
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_frame_position_by_name() {
        let ids: Vec<String> = ["A7400615", "A7400620", "A7400625"].map(String::from).to_vec();
        assert_eq!(shot_when("A7400613", &ids), ShotWhen::Before);
        assert_eq!(shot_when("A7400618", &ids), ShotWhen::During);
        assert_eq!(shot_when("A7400630", &ids), ShotWhen::After);
    }

    #[test]
    fn output_paths() {
        let p = OutputPaths::new(Path::new("/x/A1-mwstack.tif"));
        assert_eq!(p.mask, Path::new("/x/A1-mwstack-mask.png"));
        assert_eq!(p.all(false).len(), 2);
        assert_eq!(p.all(true).len(), 6);
    }
}
