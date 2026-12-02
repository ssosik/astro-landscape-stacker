//! Regions of a project's stacked image (milestone M3). Each region is a full-resolution 8-bit
//! mask, `regions/<rid>/mask.png` (255 = inside), with a tile pyramid on the result's grid in
//! `regions/<rid>/tiles/`. The region list itself is part of `project.json`.
//!
//! The viewer draws a region by tinting a colour through an overlay tile: the mask tile turned
//! into grey+alpha on request (`?as=inside|outside|edge`, `imageio::tiles::overlay_tile`).

use std::path::{Path as FsPath, PathBuf};

use anyhow::{Context, Result, bail};
use api::{JobState, MaskView, NewRegion, Project, Region, RegionPatch, RegionSource};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::Plane;
use serde::Deserialize;

use crate::AppState;
use crate::api::{ApiError, ApiResult, conflict, internal, not_found};
use crate::store::{Store, now};

#[derive(Deserialize)]
struct TileQuery {
    #[serde(default, rename = "as")]
    view: MaskView,
    v: Option<String>,
}

fn bad_request(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.to_string())
}

/// Write a new region's mask and pyramid into `<dir>/<rid>` (built aside, then renamed).
fn build(dir: &FsPath, rid: &str, stack: &FsPath, from: RegionSource) -> Result<()> {
    let matte =
        imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the sky matte")?;
    let mask: Vec<u8> = match from {
        RegionSource::Empty => vec![0; matte.data.len()],
        RegionSource::Full => vec![255; matte.data.len()],
        RegionSource::Sky => matte.data.iter().map(|&v| to_u8(v)).collect(),
        RegionSource::Ground => matte.data.iter().map(|&v| to_u8(1.0 - v)).collect(),
    };
    let tmp = dir.join(format!(".{rid}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    write_mask(&tmp, matte.width, matte.height, &mask)?;
    std::fs::rename(&tmp, dir.join(rid))?;
    Ok(())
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
    let rid = uuid::Uuid::new_v4().simple().to_string();
    let (dir, stack) =
        (regions_dir(&s.store, &id).map_err(internal)?, s.store.stack_dir(&id).map_err(internal)?);
    let rid2 = rid.clone();
    tokio::task::spawn_blocking(move || build(&dir, &rid2, &stack, req.from))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let region = Region { id: rid, name, kind: req.kind, color, version: now() };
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
