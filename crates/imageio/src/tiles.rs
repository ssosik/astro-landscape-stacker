//! Tile pyramids for the zoomable viewer. Level 0 is full resolution; each further level halves
//! the size (area-averaged in linear light) until the image fits in one tile. Tiles are
//! `TILE` px square (smaller at the right and bottom edges), stored as
//! `<dir>/<level>/<column>_<row>.<ext>` with `<dir>/info.json` describing the pyramid.
//!
//! Colour layers are shown with the preview's display stretch (`out::Stretch`) and stored as
//! JPEG; single-channel layers (the matte, the sky frame count) are stored as greyscale PNG.

use std::path::Path;

use anyhow::{Context, Result};
pub use api::{Level, MaskView, PyramidInfo};
use engine::{Image, Plane};
use rayon::prelude::*;

use crate::out::Stretch;

pub const TILE: usize = 512;

/// How a layer's samples become 8-bit tiles.
pub enum Render<'a> {
    /// Three channels through the display stretch (JPEG).
    Rgb(&'a Stretch),
    /// One channel, `v * scale` clamped to 0..1 (PNG).
    Grey(f32),
}

fn guide_info(path: &Path) -> std::path::PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".json");
    p.into()
}

fn levels(w: usize, h: usize) -> Vec<Level> {
    let mut v = Vec::new();
    let (mut lw, mut lh) = (w, h);
    loop {
        v.push(Level { width: lw, height: lh, columns: lw.div_ceil(TILE), rows: lh.div_ceil(TILE) });
        if lw.max(lh) <= TILE {
            return v;
        }
        (lw, lh) = ((lw / 2).max(1), (lh / 2).max(1));
    }
}

/// A region's mask tile (8-bit grey PNG) as an overlay tile: a grey+alpha PNG, white, whose
/// alpha is the region (`Inside`), everything else (`Outside`), or the region's boundary
/// (`Edge`: pixels on either side of the 50% line, so about 2 px wide at the tile's level).
pub fn overlay_tile(mask_png: &[u8], view: MaskView) -> Result<Vec<u8>> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(mask_png)).read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size().context("PNG too large")?];
    let info = reader.next_frame(&mut buf)?;
    anyhow::ensure!(
        info.color_type == png::ColorType::Grayscale && info.bit_depth == png::BitDepth::Eight,
        "mask tiles are 8-bit grey"
    );
    let (w, h) = (info.width as usize, info.height as usize);
    let m = &buf[..w * h];
    let alpha: Vec<u8> = match view {
        MaskView::Inside => m.to_vec(),
        MaskView::Outside => m.iter().map(|&v| 255 - v).collect(),
        MaskView::Edge => {
            let inside = |x: usize, y: usize| m[y * w + x] >= 128;
            (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let c = inside(x, y);
                    // neighbours outside the tile count as equal to the pixel: no false edges
                    let differs = (x > 0 && inside(x - 1, y) != c)
                        || (x + 1 < w && inside(x + 1, y) != c)
                        || (y > 0 && inside(x, y - 1) != c)
                        || (y + 1 < h && inside(x, y + 1) != c);
                    if differs { 255 } else { 0 }
                })
                .collect()
        }
    };
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::GrayscaleAlpha);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let data: Vec<u8> = alpha.iter().flat_map(|&a| [255, a]).collect();
        enc.write_header()?.write_image_data(&data)?;
    }
    Ok(out)
}

/// The guide's size, and its rows `y0..y1` (clipped): `(width, height, rows)`.
pub fn read_guide_rows(path: &Path, y0: usize, y1: usize) -> Result<(usize, usize, Vec<u8>)> {
    use std::io::{Read, Seek, SeekFrom};
    let info: serde_json::Value = serde_json::from_slice(&std::fs::read(guide_info(path))?)?;
    let (w, h) = (
        info["width"].as_u64().context("guide width")? as usize,
        info["height"].as_u64().context("guide height")? as usize,
    );
    let (y0, y1) = (y0.min(h), y1.min(h));
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start((y0 * w * 3) as u64))?;
    let mut rows = vec![0u8; (y1 - y0) * w * 3];
    f.read_exact(&mut rows)?;
    Ok((w, h, rows))
}

/// Pyramid of one plane, `v * scale` as grey.
pub fn write_grey(dir: &Path, p: &Plane<f32>, scale: f32) -> Result<PyramidInfo> {
    write_pyramid(dir, &[&p.data], p.width, p.height, Render::Grey(scale))
}

/// The brush's guide: the image through the display stretch as raw 8-bit RGB rows
/// (`<path>`, interleaved, `width * height * 3` bytes), so a stroke can read just the rows it
/// touches. The size is in `<path>.json`.
pub fn write_guide(path: &Path, img: &Image, stretch: &Stretch) -> Result<()> {
    use std::io::Write;
    let (w, h) = (img.width, img.height);
    let tmp = path.with_extension("tmp");
    let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    let planes = [img.plane(0), img.plane(1), img.plane(2)];
    let mut row = vec![0u8; w * 3];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                row[x * 3 + c] = (stretch.apply(planes[c][y * w + x], c) * 255.0 + 0.5) as u8;
            }
        }
        f.write_all(&row)?;
    }
    f.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    std::fs::write(guide_info(path), serde_json::to_vec(&serde_json::json!({"width": w, "height": h}))?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Write the pyramid of `planes` (1 or 3 linear planes of one size) into `dir`.
pub fn write_pyramid(
    dir: &Path,
    planes: &[&[f32]],
    width: usize,
    height: usize,
    render: Render,
) -> Result<PyramidInfo> {
    let lv = levels(width, height);
    let format = if matches!(render, Render::Rgb(_)) { "jpg" } else { "png" };
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // the current level's planes: borrowed at level 0, owned (downsampled) after
    let mut owned: Vec<Plane<f32>> = Vec::new();
    for (k, l) in lv.iter().enumerate() {
        if k > 0 {
            let src: Vec<Plane<f32>> = if k == 1 {
                planes
                    .iter()
                    .map(|p| engine::resize::area_by(width, height, l.width, l.height, |i| p[i]))
                    .collect()
            } else {
                owned.iter().map(|p| engine::resize::area(p, l.width, l.height)).collect()
            };
            owned = src;
        }
        let cur: Vec<&[f32]> =
            if k == 0 { planes.to_vec() } else { owned.iter().map(|p| &p.data[..]).collect() };
        let level_dir = dir.join(k.to_string());
        std::fs::create_dir_all(&level_dir)?;
        let tiles: Vec<(usize, usize)> =
            (0..l.rows).flat_map(|r| (0..l.columns).map(move |c| (c, r))).collect();
        tiles.par_iter().try_for_each(|&(c, r)| -> Result<()> {
            let (x0, y0) = (c * TILE, r * TILE);
            let (tw, th) = ((l.width - x0).min(TILE), (l.height - y0).min(TILE));
            let path = level_dir.join(format!("{c}_{r}.{format}"));
            match &render {
                Render::Rgb(st) => {
                    let mut rgb = Vec::with_capacity(tw * th * 3);
                    for y in y0..y0 + th {
                        for x in x0..x0 + tw {
                            let i = y * l.width + x;
                            for (ch, p) in cur.iter().enumerate() {
                                rgb.push((st.apply(p[i], ch) * 255.0) as u8);
                            }
                        }
                    }
                    jpeg_encoder::Encoder::new_file(&path, 88)?.encode(
                        &rgb,
                        tw as u16,
                        th as u16,
                        jpeg_encoder::ColorType::Rgb,
                    )?;
                }
                Render::Grey(scale) => {
                    let mut g = Vec::with_capacity(tw * th);
                    for y in y0..y0 + th {
                        for x in x0..x0 + tw {
                            g.push(((cur[0][y * l.width + x] * scale).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        }
                    }
                    crate::out::save_png8(&path, tw, th, &g)?;
                }
            }
            Ok(())
        })?;
    }
    let info = PyramidInfo { width, height, tile: TILE, format: format.into(), levels: lv };
    std::fs::write(dir.join("info.json"), serde_json::to_vec_pretty(&info)?)?;
    Ok(info)
}

/// Pyramid of a 3-channel image through the display stretch.
pub fn write_rgb(dir: &Path, img: &Image, stretch: &Stretch) -> Result<PyramidInfo> {
    let planes = [img.plane(0), img.plane(1), img.plane(2)];
    write_pyramid(dir, &planes, img.width, img.height, Render::Rgb(stretch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_sizes() {
        let l = levels(7008, 4672);
        assert_eq!(l[0], Level { width: 7008, height: 4672, columns: 14, rows: 10 });
        assert_eq!(l.last().unwrap().width.max(l.last().unwrap().height), 438);
        assert_eq!(l.len(), 5);
        assert_eq!(levels(300, 200).len(), 1);
    }

    #[test]
    fn overlay_tiles() {
        let t = tempfile::tempdir().unwrap();
        // left half inside
        let g: Vec<u8> = (0..8 * 4).map(|i| if i % 8 < 4 { 255 } else { 0 }).collect();
        let path = t.path().join("m.png");
        crate::out::save_png8(&path, 8, 4, &g).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let alpha = |view| {
            let png = overlay_tile(&bytes, view).unwrap();
            let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
            let mut buf = vec![0u8; r.output_buffer_size().unwrap()];
            let info = r.next_frame(&mut buf).unwrap();
            assert_eq!(info.color_type, png::ColorType::GrayscaleAlpha);
            buf.chunks(2).map(|p| p[1]).collect::<Vec<u8>>()
        };
        assert_eq!(alpha(MaskView::Inside), g);
        assert_eq!(alpha(MaskView::Outside), g.iter().map(|v| 255 - v).collect::<Vec<_>>());
        let edge = alpha(MaskView::Edge);
        for y in 0..4 {
            let row: Vec<u8> = edge[y * 8..y * 8 + 8].to_vec();
            assert_eq!(row, [0, 0, 0, 255, 255, 0, 0, 0]);
        }
    }

    #[test]
    fn writes_tiles_and_info() {
        let t = tempfile::tempdir().unwrap();
        let p = Plane::from_vec(1100, 600, (0..660_000).map(|i| (i % 1100) as f32 / 1100.0).collect());
        let info = write_grey(t.path(), &p, 1.0).unwrap();
        // 1100x600 -> 550x300 (still wider than a tile) -> 275x150
        assert_eq!(info.levels.len(), 3);
        assert_eq!((info.levels[0].columns, info.levels[0].rows), (3, 2));
        assert_eq!((info.levels[1].columns, info.levels[1].rows), (2, 1));
        assert!(t.path().join("0/2_1.png").is_file());
        assert!(t.path().join("1/1_0.png").is_file());
        assert!(t.path().join("2/0_0.png").is_file());
        let back: PyramidInfo =
            serde_json::from_slice(&std::fs::read(t.path().join("info.json")).unwrap()).unwrap();
        assert_eq!(back, info);
        // the right edge tile is narrower: 1100 - 2 * 512 = 76 px
        let edge = crate::out::read_png_gray(&t.path().join("0/2_0.png")).unwrap();
        assert_eq!((edge.width, edge.height), (76, 512));
    }
}
