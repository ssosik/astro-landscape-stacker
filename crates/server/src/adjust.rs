//! Adjustment layers (milestone M4) and the preview proxy: a reduced copy of the stack in
//! linear light (`stack/proxy.bin`) and of each region's mask (`regions/<rid>/proxy.u8`), so the
//! browser can render adjustments live with the same code as the export (`adjust` crate).
//!
//! `proxy.bin` is a little-endian u32 header length, the header (`api::ProxyInfo` as JSON),
//! then `width * height * 3` little-endian f16 linear values, interleaved RGB.

use std::path::Path as FsPath;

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

/// The proxy of a stack, written from `stack.tif` if the stack predates it.
pub fn ensure_proxy(stack: &FsPath) -> Result<std::path::PathBuf> {
    let path = stack.join("proxy.bin");
    if !path.is_file() {
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        let (stretch, _) = imageio::out::Stretch::measure(&img, 2400);
        write_proxy(stack, &img, &stretch)?;
    }
    Ok(path)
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
        if l.id.is_empty() || l.id.len() > 64 || vals.iter().any(|v| !v.is_finite() || v.abs() > 100.0) {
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
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let path = rd.join("proxy.u8");
        if !path.is_file() {
            let m = imageio::out::read_png_gray(&rd.join("mask.png"))?;
            let bytes: Vec<u8> = m.data.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            write_mask_proxy(&rd, m.width, m.height, &bytes)?;
        }
        Ok(std::fs::read(path)?)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/adjust", put(put_adjust))
        .route("/api/projects/{id}/proxy", get(proxy))
        .route("/api/projects/{id}/regions/{rid}/proxy", get(region_proxy))
}

/// `<dir>/proxy.u8`: a mask area-averaged to the proxy size.
pub fn write_mask_proxy(dir: &FsPath, w: usize, h: usize, mask: &[u8]) -> Result<()> {
    let (pw, ph) = proxy_size(w, h);
    let small = engine::resize::area_by(w, h, pw, ph, |i| mask[i] as f32);
    let bytes: Vec<u8> = small.data.iter().map(|&v| (v + 0.5).clamp(0.0, 255.0) as u8).collect();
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
