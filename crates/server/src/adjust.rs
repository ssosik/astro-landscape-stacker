//! Adjustment layers (milestone M4) and the preview proxy: a reduced copy of the stack in
//! linear light (`stack/proxy.bin`) and of each region's mask as adjustments use it
//! (`regions/<rid>/refined-proxy.u8`), so the browser can render adjustments live with the same
//! code as the export (`adjust` crate).
//!
//! Adjustments use edge-aware masks (`adjust::refine`): `regions/<rid>/refined.u8`, made from
//! the drawn mask (`mask.u8`) and the stack, rewritten when either is newer. Overlays and
//! editing keep the drawn mask.
//!
//! When zoomed in past the proxy, the viewer asks for adjusted tiles (`…/adjusted/{level}/…`),
//! rendered here from `stack/linear.f16` (the full stack, 16-byte header `ALF1`, width,
//! height, then f16 linear RGB) and the refined masks, reading only the rows and columns a
//! tile covers.
//!
//! `proxy.bin` is a little-endian u32 header length, the header (`api::ProxyInfo` as JSON),
//! then `width * height * 3` little-endian f16 linear values, interleaved RGB.

use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use api::{AdjustLayer, ProxyInfo, proxy_size};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use engine::Image;

use crate::AppState;
use crate::api::{ApiError, ApiResult, conflict, internal, not_found};

/// Serialises exports (each holds the whole output in memory).
static EXPORTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serialises writing files created on first request (proxy, linear stack, raw masks).
static GENERATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The saved edits a render applies.
pub struct Edits {
    pub layers: Vec<api::AdjustLayer>,
    pub tone: api::Tone,
    pub stars: api::Stars,
}

/// The full-resolution image with the saved adjustment layers, straightened and cropped:
/// `export.jpg` or `export.tif` (16-bit), as a download named after the project. Display
/// values, as the viewer shows them.
#[derive(serde::Deserialize)]
struct ExportQuery {
    #[serde(default)]
    space: api::ExportSpace,
}

#[derive(serde::Deserialize)]
struct TileQuery {
    /// Render only this layer (solo).
    only: Option<String>,
    /// The client's key for the layers (cache busting only).
    h: Option<String>,
}

/// A tile of the result pyramid's grid with the saved adjustment layers applied (JPEG).
async fn adjusted_tile(
    State(s): State<AppState>,
    Path((id, level, tile)): Path<(String, usize, String)>,
    axum::extract::Query(q): axum::extract::Query<TileQuery>,
) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Err(conflict("no finished stack"));
    }
    let (c, r) = tile
        .strip_suffix(".jpg")
        .and_then(|t| t.split_once('_'))
        .and_then(|(c, r)| Some((c.parse::<usize>().ok()?, r.parse::<usize>().ok()?)))
        .ok_or_else(|| not_found("no such tile"))?;
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let regions = crate::regions::regions_dir(&s.store, &id).map_err(internal)?;
    let layers: Vec<api::AdjustLayer> =
        p.adjust.into_iter().filter(|l| l.enabled && q.only.as_ref().is_none_or(|o| *o == l.id)).collect();
    let edits = Edits { layers, tone: p.tone, stars: p.stars };
    let jpg = tokio::task::spawn_blocking(move || render_tile(&stack, &regions, &edits, level, c, r))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .ok_or_else(|| not_found("no such tile"))?;
    let cache = if q.h.is_some() { "public, max-age=31536000, immutable" } else { "no-cache" };
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, cache)], jpg).into_response())
}

/// The detail settings' large-scale base (`adjust::Coarse`), from the proxy and its star
/// layer when stars are separated, as the browser's preview computes it; cached per stack and
/// star separation until the proxy is rewritten.
fn coarse(stack: &FsPath, separate: bool, full_width: usize) -> Result<Arc<adjust::Coarse>> {
    type Entry = (std::path::PathBuf, bool, std::time::SystemTime, Arc<adjust::Coarse>);
    static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    let path = ensure_proxy(stack)?;
    let mtime = std::fs::metadata(&path)?.modified()?;
    let found = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|e| e.0 == path && e.1 == separate && e.2 == mtime)
        .map(|e| e.3.clone());
    if let Some(c) = found {
        return Ok(c);
    }
    let (info, rgb) = read_proxy(stack)?;
    let stars = if separate {
        let sp = ensure_stars(stack)?.with_file_name("stars-proxy.f16");
        Some(read_linear_block(&sp, 0, 0, info.width, info.height)?.1)
    } else {
        None
    };
    let scale = full_width as f32 / info.width as f32;
    let c = Arc::new(adjust::coarse_fields(
        &rgb,
        stars.as_deref(),
        &info.stretch,
        info.width,
        info.height,
        scale,
    ));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|e| !(e.0 == path && e.1 == separate));
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((path, separate, mtime, c.clone()));
    Ok(c)
}

/// The stack's colours: the source profile's name, when the working colours are its.
async fn color(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<api::ColorInfo>> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Ok(Json(api::ColorInfo::default()));
    }
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let profile = tokio::task::spawn_blocking(move || stack_profile(&stack))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let source = profile
        .filter(|p| imageio::color::colorants(p).is_some() && imageio::icc::red_trc(p).is_some())
        .map(|p| imageio::icc::description(&p).unwrap_or_else(|| "source profile".to_string()));
    Ok(Json(api::ColorInfo { source }))
}

/// `stack/linear.f16`, written from `stack.tif` if the stack predates it.
pub fn ensure_linear(stack: &FsPath) -> Result<std::path::PathBuf> {
    // one writer: concurrent first requests would race on the temporary file
    let _g = GENERATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = stack.join("linear.f16");
    if !path.is_file() {
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        write_linear(stack, &img)?;
    }
    Ok(path)
}

/// A region's raw mask (`mask.u8`, `width * height` bytes), written from `mask.png` if missing.
fn ensure_mask_u8(rd: &FsPath) -> Result<std::path::PathBuf> {
    // one writer: concurrent first requests would race on the temporary file
    let _g = GENERATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = rd.join("mask.u8");
    if !path.is_file() {
        let m = imageio::out::read_png_gray(&rd.join("mask.png"))?;
        let bytes: Vec<u8> = m.data.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
        let tmp = rd.join(".mask.u8.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, &path)?;
    }
    Ok(path)
}

/// The proxy of a stack, written from `stack.tif` if the stack predates it.
pub fn ensure_proxy(stack: &FsPath) -> Result<std::path::PathBuf> {
    // one writer: concurrent first requests would race on the temporary file
    let _g = GENERATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = stack.join("proxy.bin");
    if !path.is_file() {
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        let (stretch, _) = imageio::out::Stretch::measure(&img, 2400);
        write_proxy(stack, &img, &stretch)?;
    }
    Ok(path)
}

/// A region's mask as adjustments use it: edge-aware (`adjust::refine`), `refined.u8` at full
/// resolution and `refined-proxy.u8` at the proxy's size, rewritten when the mask or the stack
/// is newer.
fn ensure_refined(stack: &FsPath, rd: &FsPath) -> Result<std::path::PathBuf> {
    static REFINE: Mutex<()> = Mutex::new(());
    let raw = ensure_mask_u8(rd)?;
    let linear = ensure_linear(stack)?;
    let _g = REFINE.lock().unwrap_or_else(|e| e.into_inner());
    let path = rd.join("refined.u8");
    let mtime = |p: &FsPath| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let fresh = match (mtime(&path), mtime(&rd.join("refined-proxy.u8"))) {
        (Some(a), Some(b)) => {
            let t = a.min(b);
            mtime(&raw).is_some_and(|m| t >= m) && mtime(&linear).is_some_and(|m| t >= m)
        }
        _ => false,
    };
    if !fresh {
        let g = guide(stack)?;
        let (values, guide) = (&g.0, &g.1);
        let mask = std::fs::read(&raw)?;
        anyhow::ensure!(mask.len() == guide.w * guide.h, "mask size");
        let refined = guide.refine(values, &mask);
        let tmp = rd.join(".refined-proxy.u8.tmp");
        std::fs::write(&tmp, mask_proxy(guide.w, guide.h, &refined))?;
        std::fs::rename(&tmp, rd.join("refined-proxy.u8"))?;
        let tmp = rd.join(".refined.u8.tmp");
        std::fs::write(&tmp, refined)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// The star layer of a stack, written from `stack.tif` and its matte if the stack predates it.
pub fn ensure_stars(stack: &FsPath) -> Result<std::path::PathBuf> {
    // the reduced layer needs the proxy's stretch: made first, outside the lock
    ensure_proxy(stack)?;
    let _g = GENERATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = stack.join("stars.f16");
    if path.is_file() && stack.join("stars-proxy.f16").is_file() && !stack.join("stars-reduced.f16").is_file()
    {
        // a stack from before the reduced layer: made from its star layer
        let (w, h) = linear_size(&path)?;
        let (_, rgb) = read_linear_block(&path, 0, 0, w, h)?;
        let mut stars = Image::new(w, h, 3);
        for c in 0..3 {
            for (i, v) in stars.plane_mut(c).iter_mut().enumerate() {
                *v = rgb[i * 3 + c];
            }
        }
        write_reduced(stack, &stars)?;
    }
    if !path.is_file() || !stack.join("stars-proxy.f16").is_file() {
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        let matte =
            imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the matte")?;
        write_stars(stack, &img, &matte)?;
    }
    Ok(path)
}

async fn export(
    State(s): State<AppState>,
    Path((id, file)): Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<ExportQuery>,
) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Err(conflict("no finished stack"));
    }
    let tiff = match file.as_str() {
        "export.jpg" => false,
        "export.tif" => true,
        _ => return Err(not_found("export.jpg or export.tif")),
    };
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let regions = crate::regions::regions_dir(&s.store, &id).map_err(internal)?;
    let layers: Vec<api::AdjustLayer> = p.adjust.into_iter().filter(|l| l.enabled).collect();
    let edits = Edits { layers, tone: p.tone, stars: p.stars };
    let framing = p.framing;
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let _g = EXPORTING.lock().unwrap_or_else(|e| e.into_inner());
        let (w, h, out) = render_full(&stack, &regions, &edits)?;
        let (w, h, mut out) = if framing.is_identity() { (w, h, out) } else { frame(w, h, &out, &framing) };
        let space = imageio::color::Output::new(q.space, stack_profile(&stack)?.as_deref());
        space.convert(&mut out);
        let tmp = tempfile::Builder::new().prefix(".export").tempfile_in(&stack)?;
        if tiff {
            let data: Vec<u16> = out.iter().map(|&v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect();
            drop(out);
            imageio::out::save_tiff16_rgb_icc(tmp.path(), w, h, &data, Some(&space.profile))?;
        } else {
            let data: Vec<u8> = out.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            drop(out);
            imageio::out::save_jpeg_icc(tmp.path(), w, h, &data, 95, Some(&space.profile))?;
        }
        Ok(std::fs::read(tmp.path())?)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let stem: String = p
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let (mime, ext) = if tiff { ("image/tiff", "tif") } else { ("image/jpeg", "jpg") };
    let disposition = format!("attachment; filename=\"{stem}-edit.{ext}\"");
    Ok(([(header::CONTENT_TYPE, mime.to_string()), (header::CONTENT_DISPOSITION, disposition)], bytes)
        .into_response())
}

/// Straighten and crop `rgb` (`w x h`, interleaved display values): the output rectangle of the
/// straightened canvas, sampled bicubically (Catmull-Rom) from the stack, or copied when the
/// image isn't turned.
pub fn frame(w: usize, h: usize, rgb: &[f32], f: &api::Framing) -> (usize, usize, Vec<f32>) {
    use rayon::prelude::*;
    let (x0, y0, ow, oh) = f.output_rect(w, h);
    let mut out = vec![0f32; ow * oh * 3];
    if f.angle == 0.0 {
        out.par_chunks_mut(ow * 3).enumerate().for_each(|(j, row)| {
            let k = ((y0 + j) * w + x0) * 3;
            row.copy_from_slice(&rgb[k..k + ow * 3]);
        });
        return (ow, oh, out);
    }
    let weights = |t: f32| {
        // Catmull-Rom for the 4 taps around t in 0..1
        let (t2, t3) = (t * t, t * t * t);
        [
            0.5 * (-t3 + 2.0 * t2 - t),
            0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
            0.5 * (-3.0 * t3 + 4.0 * t2 + t),
            0.5 * (t3 - t2),
        ]
    };
    out.par_chunks_mut(ow * 3).enumerate().for_each(|(j, row)| {
        for i in 0..ow {
            // the pixel's centre on the canvas, to the stack's pixel grid
            let p = [(x0 + i) as f32 + 0.5, (y0 + j) as f32 + 0.5];
            let s = adjust::framing::to_source(w, h, f.angle, p);
            let (sx, sy) = (s[0] - 0.5, s[1] - 0.5);
            let (fx, fy) = (sx.floor(), sy.floor());
            let (wx, wy) = (weights(sx - fx), weights(sy - fy));
            let mut acc = [0f32; 3];
            for (b, wyb) in wy.iter().enumerate() {
                let y = (fy as isize - 1 + b as isize).clamp(0, h as isize - 1) as usize;
                for (a, wxa) in wx.iter().enumerate() {
                    let x = (fx as isize - 1 + a as isize).clamp(0, w as isize - 1) as usize;
                    let k = (y * w + x) * 3;
                    let wt = wxa * wyb;
                    acc[0] += wt * rgb[k];
                    acc[1] += wt * rgb[k + 1];
                    acc[2] += wt * rgb[k + 2];
                }
            }
            row[i * 3..i * 3 + 3].copy_from_slice(&acc.map(|v| v.clamp(0.0, 1.0)));
        }
    });
    (ow, oh, out)
}

/// The image's guide for edge-aware masks (`adjust::refine`): log normalised brightness at full
/// resolution, and its statistics; the last stack's is kept.
fn guide(stack: &FsPath) -> Result<Arc<(Vec<f32>, adjust::refine::Guide)>> {
    type Entry = (std::path::PathBuf, std::time::SystemTime, Arc<(Vec<f32>, adjust::refine::Guide)>);
    static CACHE: Mutex<Option<Entry>> = Mutex::new(None);
    let linear = ensure_linear(stack)?;
    let mtime = std::fs::metadata(&linear)?.modified()?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, t, g)) = cache.as_ref()
        && *p == linear
        && *t == mtime
    {
        return Ok(g.clone());
    }
    *cache = None; // free the old one first
    let (w, h) = linear_size(&linear)?;
    let st = read_proxy_info(stack)?.stretch;
    let off = st.bg.map(|b| b * 0.9);
    let inv = 1.0 / st.top.max(1e-12);
    let mut values = Vec::with_capacity(w * h);
    for y0 in (0..h).step_by(256) {
        let (_, rgb) = read_linear_block(&linear, 0, y0, w, (y0 + 256).min(h))?;
        values.extend(
            rgb.as_chunks::<3>()
                .0
                .iter()
                .map(|c| adjust::refine::guide_value([0, 1, 2].map(|k| (c[k] - off[k]).max(0.0) * inv))),
        );
    }
    let g = adjust::refine::Guide::new(&values, w, h);
    let entry = Arc::new((values, g));
    *cache = Some((linear, mtime, entry.clone()));
    Ok(entry)
}

/// The width and height in a linear file's header.
fn linear_size(path: &FsPath) -> Result<(usize, usize)> {
    use std::io::Read;
    let mut head = [0u8; 16];
    std::fs::File::open(path)?.read_exact(&mut head)?;
    Ok((
        u32::from_le_bytes(head[4..8].try_into()?) as usize,
        u32::from_le_bytes(head[8..12].try_into()?) as usize,
    ))
}

/// A mask area-averaged to the proxy size.
fn mask_proxy(w: usize, h: usize, mask: &[u8]) -> Vec<u8> {
    let (pw, ph) = proxy_size(w, h);
    let small = engine::resize::area_by(w, h, pw, ph, |i| mask[i] as f32);
    small.data.iter().map(|&v| (v + 0.5).clamp(0.0, 255.0) as u8).collect()
}

async fn proxy(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Err(conflict("no finished stack"));
    }
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let path = tokio::task::spawn_blocking(move || ensure_proxy(&stack))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let bytes = tokio::fs::read(path).await.map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

/// Replace the adjustment layers.
async fn put_adjust(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(layers): Json<Vec<AdjustLayer>>,
) -> ApiResult<impl IntoResponse> {
    let bad = |m: &str| ApiError(axum::http::StatusCode::BAD_REQUEST, m.to_string());
    if layers.len() > 100 {
        return Err(bad("at most 100 layers"));
    }
    for l in &layers {
        let p = &l.params;
        let vals =
            [p.exposure, p.black, p.temperature, p.tint, p.contrast, p.pivot, p.saturation, p.vibrance];
        if l.id.is_empty()
            || l.id.len() > 64
            || vals.iter().any(|v| !v.is_finite() || v.abs() > 100.0)
            || l.tone.as_ref().is_some_and(|t| !valid_tone(t))
            || l.params.curve.n > 8
            || l.params.curve.pts.iter().flatten().any(|v| !(0.0..=1.0).contains(v))
            || l.params.hsl.bands.iter().flatten().any(|v| !(-1.0..=1.0).contains(v))
            || !(0.0..=1.0).contains(&l.params.scnr)
            || !(0.0..=1.0).contains(&l.params.detail.denoise)
            || !(0.0..=1.0).contains(&l.params.detail.color_denoise)
            || !(-1.0..=2.0).contains(&l.params.detail.sharpen)
            || !(-1.0..=3.0).contains(&l.params.detail.clarity)
            || !(0.0..=1.0).contains(&l.params.detail.soften)
            || l.params.background.as_ref().is_some_and(|b| {
                !(1..=4).contains(&b.degree)
                    || !(0.0..=1.0).contains(&b.strength)
                    || b.coef.iter().flatten().chain(&b.target).any(|v| !v.is_finite() || v.abs() > 100.0)
            })
        {
            return Err(bad("layer ids of 1 to 64 characters and finite settings"));
        }
    }
    let (p, ()) = s
        .store
        .update(&id, |p| {
            for l in &layers {
                if let Some(r) = &l.region
                    && !p.regions.iter().any(|x| &x.id == r)
                {
                    anyhow::bail!("no region {r}");
                }
            }
            p.adjust = layers;
            Ok(())
        })
        .map_err(|e| bad(&e.to_string()))?;
    Ok(Json(p))
}

/// Replace the straighten and crop.
async fn put_framing(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(framing): Json<api::Framing>,
) -> ApiResult<impl IntoResponse> {
    if !framing.valid() {
        return Err(ApiError(
            axum::http::StatusCode::BAD_REQUEST,
            format!(
                "an angle within ±{}°, and a crop of 0..1 fractions with left < right, top < bottom",
                adjust::framing::MAX_ANGLE
            ),
        ));
    }
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.framing = framing;
            Ok(())
        })
        .map_err(not_found)?;
    Ok(Json(p))
}

/// Replace the star settings (the view is the browser's own: saved as "all").
async fn put_stars(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(mut stars): Json<api::Stars>,
) -> ApiResult<impl IntoResponse> {
    let ok = (0.0..=1.0).contains(&stars.reduce)
        && (-5.0..=5.0).contains(&stars.brightness)
        && (-1.0..=2.0).contains(&stars.saturation);
    if !ok {
        return Err(ApiError(
            axum::http::StatusCode::BAD_REQUEST,
            "reduce 0..1, brightness −5..5 stops, saturation −1..2".into(),
        ));
    }
    stars.view = api::StarView::All;
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.stars = stars;
            Ok(())
        })
        .map_err(not_found)?;
    Ok(Json(p))
}

/// Replace the stretch.
async fn put_tone(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(tone): Json<api::Tone>,
) -> ApiResult<impl IntoResponse> {
    if !valid_tone(&tone) {
        return Err(ApiError(
            axum::http::StatusCode::BAD_REQUEST,
            "white above black, a positive factor, GHS points within 0..1".into(),
        ));
    }
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.tone = tone;
            Ok(())
        })
        .map_err(not_found)?;
    Ok(Json(p))
}

/// Linear RGB of pixels `x0..x1` x `y0..y1` (interleaved f32): `(width, values)`.
fn read_linear_block(path: &FsPath, x0: usize, y0: usize, x1: usize, y1: usize) -> Result<(usize, Vec<f32>)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head)?;
    anyhow::ensure!(&head[..4] == b"ALF1", "not a linear image");
    let w = u32::from_le_bytes(head[4..8].try_into()?) as usize;
    let bw = x1 - x0;
    let mut buf = vec![0u8; bw * 6];
    let mut out = Vec::with_capacity(bw * (y1 - y0) * 3);
    for y in y0..y1 {
        f.seek(SeekFrom::Start((16 + (y * w + x0) * 6) as u64))?;
        f.read_exact(&mut buf)?;
        out.extend(buf.as_chunks::<2>().0.iter().map(|b| half::f16::from_le_bytes(*b).to_f32()));
    }
    Ok((bw, out))
}

/// Mask bytes of pixels `x0..x1` x `y0..y1` of a raw mask `width` wide.
fn read_mask_block(
    path: &FsPath,
    width: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let mut out = vec![0u8; (x1 - x0) * (y1 - y0)];
    for (k, y) in (y0..y1).enumerate() {
        f.seek(SeekFrom::Start((y * width + x0) as u64))?;
        f.read_exact(&mut out[k * (x1 - x0)..(k + 1) * (x1 - x0)])?;
    }
    Ok(out)
}

/// The proxy's pixels (linear RGB, interleaved) with its header.
fn read_proxy(stack: &FsPath) -> Result<(ProxyInfo, Vec<f32>)> {
    let bytes = std::fs::read(ensure_proxy(stack)?)?;
    let n = u32::from_le_bytes(bytes[..4].try_into()?) as usize;
    let info: ProxyInfo = serde_json::from_slice(&bytes[4..4 + n])?;
    let px = &bytes[4 + n..];
    anyhow::ensure!(px.len() == info.width * info.height * 6, "proxy size");
    Ok((info, px.as_chunks::<2>().0.iter().map(|b| half::f16::from_le_bytes(*b).to_f32()).collect()))
}

/// The header of a proxy file (without making it: for code holding `GENERATE`).
fn read_proxy_header(path: &FsPath) -> Result<ProxyInfo> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut n = [0u8; 4];
    f.read_exact(&mut n)?;
    let mut head = vec![0u8; u32::from_le_bytes(n) as usize];
    f.read_exact(&mut head)?;
    Ok(serde_json::from_slice(&head)?)
}

/// The proxy's header (its stretch is the one every preview uses).
fn read_proxy_info(stack: &FsPath) -> Result<ProxyInfo> {
    read_proxy_header(&ensure_proxy(stack)?)
}

/// A region's mask at the proxy size (raw bytes, row-major).
async fn region_proxy(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.regions.iter().any(|r| r.id == rid) {
        return Err(not_found(format!("no region {rid}")));
    }
    let rd = crate::regions::regions_dir(&s.store, &id).map_err(internal)?.join(&rid);
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    // the edge-aware mask, as tiles and the export use it
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        ensure_refined(&stack, &rd)?;
        Ok(std::fs::read(rd.join("refined-proxy.u8"))?)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

/// The whole image with `layers` applied: `(width, height, display values interleaved)`,
/// rendered in parallel bands of rows.
pub fn render_full(stack: &FsPath, regions: &FsPath, edits: &Edits) -> Result<(usize, usize, Vec<f32>)> {
    use rayon::prelude::*;
    let layers = edits.layers.as_slice();
    let linear = ensure_linear(stack)?;
    let stars = if edits.stars.separate { Some(ensure_stars(stack)?) } else { None };
    let reduced_path =
        stars.as_ref().filter(|_| edits.stars.reduce > 0.0).map(|p| p.with_file_name("stars-reduced.f16"));
    let (w, h) = linear_size(&linear)?;
    let stretch = read_proxy_info(stack)?.stretch;
    let masks: Vec<Option<std::path::PathBuf>> = layers
        .iter()
        .map(|l| l.region.as_ref().map(|r| ensure_refined(stack, &regions.join(r))).transpose())
        .collect::<Result<_>>()?;
    // strips of rows, rendered with a margin when a layer looks at neighbours (detail)
    let parts0: Vec<adjust::Layer> =
        layers.iter().map(|l| adjust::Layer { params: l.params, mask: None, tone: None }).collect();
    let needs = adjust::needs_fields(&parts0);
    let pad = if needs { adjust::detail::MARGIN.ceil() as usize } else { 0 };
    let band = 128;
    let coarse = needs.then(|| coarse(stack, edits.stars.separate, w)).transpose()?;
    let mut out = vec![0f32; w * h * 3];
    out.par_chunks_mut(w * band * 3).enumerate().try_for_each(|(b, chunk)| -> Result<()> {
        let (y0, y1) = (b * band, ((b + 1) * band).min(h));
        let (py0, py1) = (y0.saturating_sub(pad), (y1 + pad).min(h));
        let (_, rgb) = read_linear_block(&linear, 0, py0, w, py1)?;
        let bands: Vec<Option<Vec<u8>>> = masks
            .iter()
            .map(|m| m.as_ref().map(|p| read_mask_block(p, w, 0, py0, w, py1)).transpose())
            .collect::<Result<_>>()?;
        let parts: Vec<adjust::Layer> = layers
            .iter()
            .zip(&bands)
            .map(|(l, m)| adjust::Layer { params: l.params, mask: m.as_deref(), tone: l.tone })
            .collect();
        let star = stars.as_ref().map(|p| read_linear_block(p, 0, py0, w, py1)).transpose()?.map(|b| b.1);
        let reduced =
            reduced_path.as_ref().map(|p| read_linear_block(p, 0, py0, w, py1)).transpose()?.map(|b| b.1);
        let fields = coarse.as_ref().map(|c| {
            let sep = star.as_deref().filter(|_| edits.stars.separate);
            adjust::block_fields(&rgb, sep, &stretch, py1 - py0, 1.0, c, &adjust::Grid::image(w, h, py0))
        });
        let look = adjust::Look {
            stretch,
            tone: edits.tone,
            layers: &parts,
            stars: star.as_deref().map(|s| (s, edits.stars)),
            stars_reduced: reduced.as_deref(),
            fields: fields.as_ref(),
        };
        if pad == 0 {
            adjust::render(&look, &rgb, 0, &adjust::Grid::image(w, h, y0), chunk);
        } else {
            let mut padded = vec![0f32; w * (py1 - py0) * 3];
            adjust::render(&look, &rgb, 0, &adjust::Grid::image(w, h, py0), &mut padded);
            let from = (y0 - py0) * w * 3;
            chunk.copy_from_slice(&padded[from..from + chunk.len()]);
        }
        Ok(())
    })?;
    Ok((w, h, out))
}

/// Render one adjusted tile; `None` when the level or tile is outside the pyramid.
fn render_tile(
    stack: &FsPath,
    regions: &FsPath,
    edits: &Edits,
    level: usize,
    c: usize,
    r: usize,
) -> Result<Option<Vec<u8>>> {
    let info: api::PyramidInfo =
        serde_json::from_slice(&std::fs::read(stack.join("tiles/result/info.json")).context("no tiles")?)?;
    let Some(l) = info.levels.get(level) else { return Ok(None) };
    if c >= l.columns || r >= l.rows {
        return Ok(None);
    }
    let t = info.tile;
    let (tx0, ty0) = (c * t, r * t);
    let (out_w, out_h) = ((l.width - tx0).min(t), (l.height - ty0).min(t));
    // full-resolution pixels per level pixel, and the source block of the tile
    let (fx, fy) = (info.width as f64 / l.width as f64, info.height as f64 / l.height as f64);
    // the block rendered: the tile plus a margin for neighbourhood settings (detail)
    let parts0: Vec<adjust::Layer> =
        edits.layers.iter().map(|l| adjust::Layer { params: l.params, mask: None, tone: None }).collect();
    let pad =
        if adjust::needs_fields(&parts0) { (adjust::detail::MARGIN as f64 / fx).ceil() as usize } else { 0 };
    let (lx0, ly0) = (tx0.saturating_sub(pad), ty0.saturating_sub(pad));
    let (tw, th) = ((tx0 + out_w + pad).min(l.width) - lx0, (ty0 + out_h + pad).min(l.height) - ly0);
    let sx = |x: usize| ((x as f64 * fx) as usize).min(info.width);
    let sy = |y: usize| ((y as f64 * fy) as usize).min(info.height);
    let (x0, x1, y0, y1) = (sx(lx0), sx(lx0 + tw), sy(ly0), sy(ly0 + th));
    let layers = edits.layers.as_slice();
    let linear = ensure_linear(stack)?;
    let (sw, src) = read_linear_block(&linear, x0, y0, x1, y1)?;
    let sh = y1 - y0;
    let star_src = if edits.stars.separate {
        Some(read_linear_block(&ensure_stars(stack)?, x0, y0, x1, y1)?.1)
    } else {
        None
    };
    // the fully reduced layer, averaged the same way (the blend is linear, so this matches the
    // export at any scale)
    let reduced_src = if edits.stars.separate && edits.stars.reduce > 0.0 {
        Some(read_linear_block(&ensure_stars(stack)?.with_file_name("stars-reduced.f16"), x0, y0, x1, y1)?.1)
    } else {
        None
    };
    // area-average the block down to the tile: each level pixel averages the full-resolution
    // pixels it covers (block-local ranges)
    let range = |lo: usize, i: usize, map: &dyn Fn(usize) -> usize, origin: usize, len: usize| {
        let a = (map(lo + i) - origin).min(len - 1);
        let b = (map(lo + i + 1) - origin).clamp(a + 1, len);
        (a, b)
    };
    let mut rgb = vec![0f32; tw * th * 3];
    let mut star_rgb = star_src.as_ref().map(|_| vec![0f32; tw * th * 3]);
    let mut reduced_rgb = reduced_src.as_ref().map(|_| vec![0f32; tw * th * 3]);
    let mut boxes = Vec::with_capacity(tw * th);
    for ty in 0..th {
        let (ya, yb) = range(ly0, ty, &sy, y0, sh);
        for tx in 0..tw {
            let (xa, xb) = range(lx0, tx, &sx, x0, sw);
            let mut acc = [0f32; 3];
            for y in ya..yb {
                for x in xa..xb {
                    let i = (y * sw + x) * 3;
                    for k in 0..3 {
                        acc[k] += src[i + k];
                    }
                }
            }
            let n = ((yb - ya) * (xb - xa)) as f32;
            let o = (ty * tw + tx) * 3;
            for k in 0..3 {
                rgb[o + k] = acc[k] / n;
            }
            if let (Some(ss), Some(sr)) = (&star_src, &mut star_rgb) {
                let mut acc = [0f32; 3];
                for y in ya..yb {
                    for x in xa..xb {
                        let i = (y * sw + x) * 3;
                        for k in 0..3 {
                            acc[k] += ss[i + k];
                        }
                    }
                }
                for k in 0..3 {
                    sr[o + k] = acc[k] / n;
                }
            }
            if let (Some(es), Some(er)) = (&reduced_src, &mut reduced_rgb) {
                let mut acc = [0f32; 3];
                for y in ya..yb {
                    for x in xa..xb {
                        let i = (y * sw + x) * 3;
                        for k in 0..3 {
                            acc[k] += es[i + k];
                        }
                    }
                }
                for k in 0..3 {
                    er[o + k] = acc[k] / n;
                }
            }
            boxes.push((xa, xb, ya, yb));
        }
    }
    // the layers' masks over the same block, averaged the same way
    let mut masks: Vec<Option<Vec<u8>>> = Vec::new();
    for layer in layers {
        masks.push(match &layer.region {
            None => None,
            Some(rid) => {
                let rd = regions.join(rid);
                let m = read_mask_block(&ensure_refined(stack, &rd)?, info.width, x0, y0, x1, y1)?;
                Some(
                    boxes
                        .iter()
                        .map(|&(xa, xb, ya, yb)| {
                            let mut s = 0u32;
                            for y in ya..yb {
                                for x in xa..xb {
                                    s += m[y * sw + x] as u32;
                                }
                            }
                            (s as f32 / ((yb - ya) * (xb - xa)) as f32 + 0.5) as u8
                        })
                        .collect(),
                )
            }
        });
    }
    let parts: Vec<adjust::Layer> = layers
        .iter()
        .zip(&masks)
        .map(|(l, m)| adjust::Layer { params: l.params, mask: m.as_deref(), tone: l.tone })
        .collect();
    let info_p = read_proxy_info(stack)?;
    let mut out = vec![0f32; tw * th * 3];
    let grid = adjust::Grid {
        width: tw,
        u0: (lx0 as f32 + 0.5) / l.width as f32,
        v0: (ly0 as f32 + 0.5) / l.height as f32,
        du: 1.0 / l.width as f32,
        dv: 1.0 / l.height as f32,
    };
    let star_layer = star_rgb.as_deref().filter(|_| edits.stars.separate);
    let fields = if adjust::needs_fields(&parts) {
        let c = coarse(stack, edits.stars.separate, info.width)?;
        Some(adjust::block_fields(&rgb, star_layer, &info_p.stretch, th, fx as f32, &c, &grid))
    } else {
        None
    };
    let look = adjust::Look {
        stretch: info_p.stretch,
        tone: edits.tone,
        layers: &parts,
        stars: star_rgb.as_deref().map(|s| (s, edits.stars)),
        stars_reduced: reduced_rgb.as_deref(),
        fields: fields.as_ref(),
    };
    adjust::render(&look, &rgb, 0, &grid, &mut out);
    // the tile out of the padded block
    let (ox, oy) = (tx0 - lx0, ty0 - ly0);
    let bytes: Vec<u8> = (0..out_h)
        .flat_map(|y| {
            let row = (oy + y) * tw + ox;
            out[row * 3..(row + out_w) * 3].iter().map(|&v| (v * 255.0 + 0.5) as u8).collect::<Vec<u8>>()
        })
        .collect();
    let mut jpg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpg, 88).encode(
        &bytes,
        out_w as u16,
        out_h as u16,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(Some(jpg))
}

/// Rewrites everything the edits work from — the result's viewer tiles, the brush's guide, the
/// proxy, the linear image and the star layer — from `img`: after RC Astro's tools ran on the
/// stack, or to go back to the stack as made. `stars`: a star layer to use instead of the
/// app's own (StarXTerminator's).
pub fn rewrite_working(
    stack: &FsPath,
    img: &Image,
    matte: &engine::Plane<f32>,
    stars: Option<&Image>,
) -> Result<()> {
    let _g = GENERATE.lock().unwrap_or_else(|e| e.into_inner());
    let (stretch, _) = imageio::out::Stretch::measure(img, 2400);
    imageio::tiles::write_rgb(&stack.join("tiles").join("result"), img, &stretch)?;
    imageio::tiles::write_guide(&stack.join("guide.rgb"), img, &stretch)?;
    write_proxy(stack, img, &stretch)?;
    write_linear(stack, img)?;
    match stars {
        Some(s) => write_star_layer(stack, s),
        None => write_stars(stack, img, matte),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/adjusted/{level}/{tile}", get(adjusted_tile))
        .route("/api/projects/{id}/export/{file}", get(export))
        .route("/api/projects/{id}/color", get(color))
        .route("/api/projects/{id}/adjust", put(put_adjust))
        .route("/api/projects/{id}/tone", put(put_tone))
        .route("/api/projects/{id}/framing", put(put_framing))
        .route("/api/projects/{id}/stars", put(put_stars))
        .route("/api/projects/{id}/stars-proxy", get(stars_proxy))
        .route("/api/projects/{id}/stars-reduced-proxy", get(stars_reduced_proxy))
        .route("/api/projects/{id}/proxy", get(proxy))
        .route("/api/projects/{id}/regions/{rid}/proxy", get(region_proxy))
}

/// The stack's ICC profile (its source TIFFs'), if it has one.
fn stack_profile(stack: &FsPath) -> Result<Option<Vec<u8>>> {
    imageio::tiff::read_icc(&stack.join("stack.tif"))
}

async fn stars_proxy(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Err(conflict("no finished stack"));
    }
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let path = tokio::task::spawn_blocking(move || {
        ensure_stars(&stack).map(|p| p.with_file_name("stars-proxy.f16"))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let bytes = tokio::fs::read(path).await.map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

/// The star layer at the proxy's size (`ALF1` f16 rows), for the browser's preview.
/// The fully reduced star layer at the proxy's size (the preview's Reduce).
async fn stars_reduced_proxy(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !p.job.as_ref().is_some_and(|j| j.state == api::JobState::Done) {
        return Err(conflict("no finished stack"));
    }
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let path = tokio::task::spawn_blocking(move || {
        ensure_stars(&stack).map(|p| p.with_file_name("stars-reduced-proxy.f16"))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let bytes = tokio::fs::read(path).await.map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

/// White above black, a positive asinh factor, GHS points within 0..1, colour settings in
/// range, all finite.
fn valid_tone(tone: &api::Tone) -> bool {
    let g = &tone.ghs;
    let vals =
        [tone.black, tone.white, tone.factor, g.d, g.b, g.sp, g.lp, g.hp, tone.keep_color, tone.saturation];
    vals.iter().all(|v| v.is_finite() && v.abs() <= 1000.0)
        && tone.white > tone.black
        && tone.factor > 0.0
        && (0.0..=1.0).contains(&g.sp)
        && (0.0..=1.0).contains(&g.lp)
        && (0.0..=1.0).contains(&g.hp)
        && (0.0..=1.0).contains(&tone.keep_color)
        && (-1.0..=2.0).contains(&tone.saturation)
        && tone.sat_about.as_ref().is_none_or(adjust::tone::valid_about)
}

/// An image as f16 linear RGB rows (16-byte header `ALF1`, width, height), written aside, then renamed.
fn write_f16(path: &FsPath, img: &Image) -> Result<()> {
    use std::io::Write;
    let (w, h) = (img.width, img.height);
    let tmp = path.with_extension("tmp");
    let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    f.write_all(b"ALF1")?;
    f.write_all(&(w as u32).to_le_bytes())?;
    f.write_all(&(h as u32).to_le_bytes())?;
    f.write_all(&[0u8; 4])?;
    let planes = [img.plane(0), img.plane(1), img.plane(2)];
    let mut row = vec![0u8; w * 6];
    for y in 0..h {
        for x in 0..w {
            for (c, p) in planes.iter().enumerate() {
                row[x * 6 + c * 2..x * 6 + c * 2 + 2]
                    .copy_from_slice(&half::f16::from_f32(p[y * w + x]).to_le_bytes());
            }
        }
        f.write_all(&row)?;
    }
    f.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// `stack/linear.f16`: the stack as f16 linear RGB rows, for adjusted tiles.
pub fn write_linear(stack: &FsPath, img: &Image) -> Result<()> {
    write_f16(&stack.join("linear.f16"), img)
}

/// `<dir>/proxy.u8`: a mask area-averaged to the proxy size.
pub fn write_mask_proxy(dir: &FsPath, w: usize, h: usize, mask: &[u8]) -> Result<()> {
    let bytes = mask_proxy(w, h, mask);
    let tmp = dir.join(".proxy.u8.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, dir.join("proxy.u8"))?;
    Ok(())
}

/// `<stack>/proxy.bin` from the stacked image and the display stretch of its tiles.
pub fn write_proxy(stack: &FsPath, img: &Image, stretch: &imageio::out::Stretch) -> Result<()> {
    let (w, h) = (img.width, img.height);
    let (pw, ph) = proxy_size(w, h);
    let planes: Vec<engine::Plane<f32>> =
        (0..3).map(|c| engine::resize::area_by(w, h, pw, ph, |i| img.plane(c)[i])).collect();
    let info =
        ProxyInfo { width: pw, height: ph, stretch: adjust::Stretch { bg: stretch.bg, top: stretch.top } };
    let head = serde_json::to_vec(&info)?;
    let mut out = Vec::with_capacity(4 + head.len() + pw * ph * 6);
    out.extend_from_slice(&(head.len() as u32).to_le_bytes());
    out.extend_from_slice(&head);
    for i in 0..pw * ph {
        for p in &planes {
            out.extend_from_slice(&half::f16::from_f32(p.data[i]).to_le_bytes());
        }
    }
    let tmp = stack.join(".proxy.bin.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(tmp, stack.join("proxy.bin"))?;
    Ok(())
}

/// `stack/stars-reduced.f16` and its proxy: the star layer fully reduced (`adjust::stars::
/// reduced_layer`, Reduce 1), made at full size; the proxy is that, reduced in size, so the
/// preview's Reduce matches the export's.
fn write_reduced(stack: &FsPath, stars: &Image) -> Result<()> {
    let (w, h) = (stars.width, stars.height);
    // the proxy is written before the star layer (and this runs under GENERATE: no ensure_proxy)
    let top = read_proxy_header(&stack.join("proxy.bin"))
        .map(|i| i.stretch.top)
        .context("the stretch, for the star layer")?;
    let planes = [stars.plane(0), stars.plane(1), stars.plane(2)];
    let e = adjust::stars::reduced_layer(planes, w, h, top, adjust::stars::peak_radius(w));
    let mut full = Image::new(w, h, 3);
    for (c, p) in e.iter().enumerate() {
        full.plane_mut(c).copy_from_slice(p);
    }
    let (pw, ph) = proxy_size(w, h);
    let mut small = Image::new(pw, ph, 3);
    for c in 0..3 {
        let p = engine::resize::area_by(w, h, pw, ph, |i| full.plane(c)[i]);
        small.plane_mut(c).copy_from_slice(&p.data);
    }
    write_f16(&stack.join("stars-reduced-proxy.f16"), &small)?;
    write_f16(&stack.join("stars-reduced.f16"), &full)
}

fn write_star_layer(stack: &FsPath, stars: &Image) -> Result<()> {
    write_reduced(stack, stars)?;
    let (w, h) = (stars.width, stars.height);
    let (pw, ph) = proxy_size(w, h);
    let mut small = Image::new(pw, ph, 3);
    for c in 0..3 {
        let p = engine::resize::area_by(w, h, pw, ph, |i| stars.plane(c)[i]);
        small.plane_mut(c).copy_from_slice(&p.data);
    }
    write_f16(&stack.join("stars-proxy.f16"), &small)?;
    write_f16(&stack.join("stars.f16"), stars)
}

/// `stack/stars.f16` and `stack/stars-proxy.f16`: the star layer (`engine::starless`) at full
/// resolution and at the proxy's size.
pub fn write_stars(stack: &FsPath, img: &Image, matte: &engine::Plane<f32>) -> Result<()> {
    let stars = engine::starless::star_layer(img, matte, engine::starless::radius_for(img.width));
    write_star_layer(stack, &stars)
}
