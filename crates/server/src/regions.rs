//! Regions of a project's stacked image (milestone M3). Each region is a full-resolution 8-bit
//! mask, `regions/<rid>/mask.png` (255 = inside), with a tile pyramid on the result's grid in
//! `regions/<rid>/tiles/`. The region list itself is part of `project.json`.
//!
//! The viewer draws a region by tinting a colour through an overlay tile: the mask tile turned
//! into grey+alpha on request (`?as=inside|outside|edge`, `imageio::tiles::overlay_tile`).

use std::path::{Path as FsPath, PathBuf};

use anyhow::{Context, Result, bail};
use api::{JobState, MaskView, NewRegion, Project, Region, RegionKind, RegionPatch, RegionSource};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::{Image, Plane};
use serde::Deserialize;

use crate::AppState;
use crate::api::{ApiError, ApiResult, conflict, internal, not_found};
use crate::store::{Store, now};

/// Height of the horizon band, as a fraction of the image height.
const HORIZON_BAND: f32 = 0.15;

#[derive(Deserialize)]
struct TileQuery {
    #[serde(default, rename = "as")]
    view: MaskView,
    v: Option<String>,
}

/// After a new stack: rebuild the detected regions from its image and matte, and drop drawn
/// regions whose size no longer matches (and detected ones no longer found). Logs through `log`.
pub fn after_stack(
    store: &Store,
    id: &str,
    image: &Image,
    matte: &Plane<f32>,
    log: &mut dyn FnMut(String),
) -> Result<()> {
    let p = store.get(id)?;
    if p.regions.is_empty() {
        return Ok(());
    }
    let (dir, stack) = (regions_dir(store, id)?, store.stack_dir(id)?);
    let mut rebuilt = Vec::new();
    let mut dropped = Vec::new();
    for r in &p.regions {
        if r.auto {
            match mask_for(r.kind, RegionSource::Detect, matte, Some(image), &stack)? {
                Some(mask) => {
                    replace_mask(&dir, &r.id, matte.width, matte.height, &mask)?;
                    log(format!("  region \"{}\" detected again", r.name));
                    rebuilt.push(r.id.clone());
                }
                None => {
                    log(format!("  region \"{}\" dropped: not found in the new stack", r.name));
                    dropped.push(r.id.clone());
                }
            }
        } else {
            let size = imageio::out::png_size(&dir.join(&r.id).join("mask.png")).ok();
            if size != Some((matte.width, matte.height)) {
                log(format!("  region \"{}\" dropped: the image size changed", r.name));
                dropped.push(r.id.clone());
            }
        }
    }
    let t = now();
    store.update(id, |p| {
        p.regions.retain(|r| !dropped.contains(&r.id));
        for r in p.regions.iter_mut().filter(|r| rebuilt.contains(&r.id)) {
            r.version = t;
        }
        Ok(())
    })?;
    for rid in &dropped {
        let _ = std::fs::remove_dir_all(dir.join(rid));
    }
    Ok(())
}

fn bad_request(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.to_string())
}

/// Write a new region's mask and pyramid into `<dir>/<rid>` (built aside, then renamed).
/// Write a new region's mask and pyramid into `<dir>/<rid>` (built aside, then renamed).
/// `Ok(false)`: nothing was found to detect.
fn build(dir: &FsPath, rid: &str, stack: &FsPath, kind: RegionKind, from: RegionSource) -> Result<bool> {
    let matte =
        imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the sky matte")?;
    let Some(mask) = mask_for(kind, from, &matte, None, stack)? else { return Ok(false) };
    replace_mask(dir, rid, matte.width, matte.height, &mask)?;
    Ok(true)
}

async fn create(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<NewRegion>,
) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    let name = valid_name(&req.name)?;
    let color = match req.color {
        Some(c) => valid_color(&c)?,
        None => req.kind.color().to_string(),
    };
    stacked(&p)?;
    if req.from == RegionSource::Detect && !req.kind.detectable() {
        return Err(bad_request(format!("{} regions can't be detected yet", req.kind.label())));
    }
    let rid = uuid::Uuid::new_v4().simple().to_string();
    let (dir, stack) =
        (regions_dir(&s.store, &id).map_err(internal)?, s.store.stack_dir(&id).map_err(internal)?);
    let rid2 = rid.clone();
    let (kind, from) = (req.kind, req.from);
    let found = tokio::task::spawn_blocking(move || build(&dir, &rid2, &stack, kind, from))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if !found {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("no {} found in this image", kind.label().to_lowercase()),
        ));
    }
    let auto = from == RegionSource::Detect;
    let region = Region { id: rid, name, kind, color, version: now(), auto };
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.regions.push(region);
            Ok(())
        })
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(p)))
}

async fn delete(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    let (p, ()) = s
        .store
        .update(&id, |p| {
            let n = p.regions.len();
            p.regions.retain(|r| r.id != rid);
            if p.regions.len() == n {
                bail!("no region {rid}");
            }
            Ok(())
        })
        .map_err(not_found)?;
    let dir = regions_dir(&s.store, &id).map_err(internal)?.join(&rid);
    let _ = tokio::fs::remove_dir_all(dir).await;
    Ok(Json(p))
}

async fn list(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store.get(&id).map_err(not_found)?.regions))
}

async fn mask(State(s): State<AppState>, Path((id, rid)): Path<(String, String)>) -> ApiResult<Response> {
    let dir = region_dir(&s, &id, &rid)?;
    let bytes = tokio::fs::read(dir.join("mask.png")).await.map_err(|_| not_found("no mask"))?;
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-cache")], bytes).into_response())
}

/// A region's mask (8-bit, 255 = inside) for `kind` from `from`, given the stack's matte and
/// image (read from `stack/stack.tif` when needed and not given). `None`: nothing detected.
pub fn mask_for(
    kind: RegionKind,
    from: RegionSource,
    matte: &Plane<f32>,
    image: Option<&Image>,
    stack: &FsPath,
) -> Result<Option<Vec<u8>>> {
    let soft = |p: &Plane<f32>| p.data.iter().map(|&v| to_u8(v)).collect::<Vec<u8>>();
    Ok(Some(match from {
        RegionSource::Empty => vec![0; matte.data.len()],
        RegionSource::Full => vec![255; matte.data.len()],
        RegionSource::Detect => match kind {
            RegionKind::Sky => soft(matte),
            RegionKind::Ground => matte.data.iter().map(|&v| to_u8(1.0 - v)).collect(),
            RegionKind::Horizon => soft(&engine::regions::horizon_band(matte, HORIZON_BAND)),
            RegionKind::Water => {
                let loaded;
                let img = match image {
                    Some(i) => i,
                    None => {
                        loaded = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
                            .context("reading the stacked image")?;
                        &loaded
                    }
                };
                match engine::regions::water(img, matte) {
                    Some(w) => soft(&w.mask),
                    None => return Ok(None),
                }
            }
            RegionKind::Trees | RegionKind::Custom => bail!("{} regions can't be detected yet", kind.label()),
        },
    }))
}

async fn patch(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
    Json(req): Json<RegionPatch>,
) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    let name = req.name.as_deref().map(valid_name).transpose()?;
    let color = req.color.as_deref().map(valid_color).transpose()?;
    let (p, ()) = s
        .store
        .update(&id, |p| {
            let Some(r) = p.regions.iter_mut().find(|r| r.id == rid) else { bail!("no region {rid}") };
            if let Some(n) = name {
                r.name = n;
            }
            if let Some(c) = color {
                r.color = c;
            }
            Ok(())
        })
        .map_err(not_found)?;
    Ok(Json(p))
}

/// The directory of a region that exists in the project.
fn region_dir(s: &AppState, id: &str, rid: &str) -> ApiResult<PathBuf> {
    let p = s.store.get(id).map_err(not_found)?;
    if !p.regions.iter().any(|r| r.id == rid) {
        return Err(not_found(format!("no region {rid}")));
    }
    Ok(regions_dir(&s.store, id).map_err(internal)?.join(rid))
}

pub fn regions_dir(store: &Store, id: &str) -> Result<PathBuf> {
    Ok(store.dir(id)?.join("regions"))
}

/// Replace `<dir>/<rid>` with a new mask and pyramid (built aside, then renamed).
fn replace_mask(dir: &FsPath, rid: &str, width: usize, height: usize, mask: &[u8]) -> Result<()> {
    let tmp = dir.join(format!(".{rid}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    write_mask(&tmp, width, height, mask)?;
    let _ = std::fs::remove_dir_all(dir.join(rid));
    std::fs::rename(&tmp, dir.join(rid))?;
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/regions", get(list).post(create))
        .route("/api/projects/{id}/regions/{rid}", axum::routing::patch(patch).delete(delete))
        .route("/api/projects/{id}/regions/{rid}/mask.png", get(mask))
        .route("/api/projects/{id}/regions/{rid}/tiles/{level}/{tile}", get(tile))
}

/// Regions are drawn on the finished stack, and not while a new one may rewrite it.
fn stacked(p: &Project) -> ApiResult<()> {
    match &p.job {
        Some(j) if j.state == JobState::Done => Ok(()),
        Some(j) if j.state.active() => Err(conflict("a stack of this project is queued or running")),
        _ => Err(conflict("no finished stack: stack the frames first")),
    }
}

async fn tile(
    State(s): State<AppState>,
    Path((id, rid, level, tile)): Path<(String, String, u32, String)>,
    Query(q): Query<TileQuery>,
) -> ApiResult<Response> {
    let dir = region_dir(&s, &id, &rid)?;
    let ok = tile.strip_suffix(".png").and_then(|t| t.split_once('_')).is_some_and(|(c, r)| {
        !c.is_empty() && !r.is_empty() && c.chars().chain(r.chars()).all(|ch| ch.is_ascii_digit())
    });
    if !ok {
        return Err(not_found("no such tile"));
    }
    let bytes = tokio::fs::read(dir.join("tiles").join(level.to_string()).join(&tile))
        .await
        .map_err(|_| not_found("no such tile"))?;
    let png = tokio::task::spawn_blocking(move || imageio::tiles::overlay_tile(&bytes, q.view))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let cache = if q.v.is_some() { "public, max-age=31536000, immutable" } else { "no-cache" };
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, cache)], png).into_response())
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn valid_color(c: &str) -> ApiResult<String> {
    let ok = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit());
    if ok { Ok(c.to_ascii_lowercase()) } else { Err(bad_request(format!("not a #rrggbb colour: {c}"))) }
}

fn valid_name(n: &str) -> ApiResult<String> {
    let n = n.trim();
    if n.is_empty() || n.chars().count() > 80 {
        return Err(bad_request("a region needs a name of 1 to 80 characters"));
    }
    Ok(n.to_string())
}

/// Write `mask.png` and the tile pyramid `tiles/` of a mask into `dir`.
pub fn write_mask(dir: &FsPath, width: usize, height: usize, mask: &[u8]) -> Result<()> {
    imageio::out::save_png8(&dir.join("mask.png"), width, height, mask)?;
    let plane = Plane::from_vec(width, height, mask.iter().map(|&v| v as f32 / 255.0).collect());
    imageio::tiles::write_grey(&dir.join("tiles"), &plane, 1.0)?;
    Ok(())
}
