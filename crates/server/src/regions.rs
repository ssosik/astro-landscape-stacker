//! Regions of a project's stacked image (milestone M3). Each region is a full-resolution 8-bit
//! mask (255 = inside) in `regions/<rid>/`: `base.png`, where it starts (detected, empty or
//! full), `strokes.json`, the edits on top (brush strokes, fills, gradients, lines), and `mask.png`, the result, with a tile
//! pyramid on the result's grid in `tiles/`. The region list itself is part of `project.json`.
//! Edits can be undone one by one (and redone, from `undone.json`, until the next new edit),
//! and are applied again when a detected region is rebuilt after a new stack; snapping strokes and fills read the guide image `stack/guide.rgb`.
//!
//! The viewer draws a region by tinting a colour through an overlay tile: the mask tile turned
//! into grey+alpha on request (`?as=inside|outside|edge`, `imageio::tiles::overlay_tile`).

use std::path::{Path as FsPath, PathBuf};

use anyhow::{Context, Result, bail};
use api::{
    Edit, JobState, MaskView, Mode, NewRegion, Project, Region, RegionKind, RegionPatch, RegionRef,
    RegionSource, Shape, Stroke,
};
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

/// Serialises edits of region files (strokes, undo, rebuilds after a stack).
static EDITS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Height of the horizon band, as a fraction of the image height.
const HORIZON_BAND: f32 = 0.15;
/// Depth over which trees fade out below the skyline, as a fraction of the image height.
const TREES_RAMP: f32 = 0.03;

/// Regions changed by an edit: (id, edit count, uses).
type Changed = Vec<(String, usize, Vec<String>)>;

/// What an edit, undo or redo did: the regions changed, and the edited region's redo count.
struct Done {
    changed: Changed,
    redo: usize,
}

#[derive(Deserialize)]
struct TileQuery {
    #[serde(default, rename = "as")]
    view: MaskView,
    v: Option<String>,
}

/// After a new stack: detect the detected regions again from its image and matte, and apply
/// every region's strokes again (snapping follows the new image); drop drawn regions whose
/// size no longer matches, and detected ones no longer found. Logs through `log`.
pub fn after_stack(
    store: &Store,
    id: &str,
    image: &Image,
    matte: &Plane<f32>,
    log: &mut dyn FnMut(String),
) -> Result<()> {
    let _g = EDITS.lock().unwrap();
    let p = store.get(id)?;
    if p.regions.is_empty() {
        return Ok(());
    }
    let (dir, stack) = (regions_dir(store, id)?, store.stack_dir(id)?);
    let (w, h) = (matte.width, matte.height);
    let mut rebuilt = Vec::new();
    let mut dropped = Vec::new();
    let rids: Vec<String> = p.regions.iter().map(|r| r.id.clone()).collect();
    let order = in_use_order(&uses_graph(&dir, &rids)?, &rids);
    for r in order.iter().filter_map(|id| p.regions.iter().find(|r| &r.id == id)) {
        let rd = dir.join(&r.id);
        let base = if r.auto {
            match mask_for(r.kind, RegionSource::Detect, matte, Some(image), &stack)? {
                Some(m) => m,
                None => {
                    log(format!("  region \"{}\" dropped: not found in the new stack", r.name));
                    dropped.push(r.id.clone());
                    // now, so regions that use it skip it
                    let _ = std::fs::remove_dir_all(&rd);
                    continue;
                }
            }
        } else {
            match read_base(&rd) {
                Ok((bw, bh, m)) if (bw, bh) == (w, h) => m,
                _ => {
                    log(format!("  region \"{}\" dropped: the image size changed", r.name));
                    dropped.push(r.id.clone());
                    // now, so regions that use it skip it
                    let _ = std::fs::remove_dir_all(&rd);
                    continue;
                }
            }
        };
        let strokes = read_edits(&rd)?;
        write_region(&dir, &r.id, w, h, &base, &strokes, &stack)?;
        if r.auto {
            log(format!("  region \"{}\" detected again", r.name));
        }
        rebuilt.push(r.id.clone());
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

/// Apply `edits` to `mask` (`w x h`), reading the guide rows each edit needs.
fn apply_edits(mask: &mut [u8], w: usize, h: usize, edits: &[Edit], stack: &FsPath) -> Result<()> {
    // the project's regions directory, next to the stack directory
    let regions = stack.parent().context("stack directory without a parent")?.join("regions");
    use engine::edits as ed;
    let guide_rows = |y0: usize, y1: usize| -> Result<Vec<u8>> {
        let guide = ensure_guide(stack)?;
        let (gw, gh, rows) = imageio::tiles::read_guide_rows(&guide, y0, y1)?;
        if (gw, gh) != (w, h) {
            bail!("the guide image is {gw}x{gh}, the mask {w}x{h}");
        }
        Ok(rows)
    };
    let mode = |m: Mode| match m {
        Mode::Add => ed::Mode::Add,
        Mode::Subtract => ed::Mode::Subtract,
        Mode::Intersect => ed::Mode::Intersect,
    };
    for e in edits {
        match e {
            Edit::Stroke(s) => {
                let es = ed::Stroke {
                    add: s.add,
                    radius: s.radius,
                    snap: s.snap,
                    tolerance: s.tolerance,
                    sample_start: s.sample_start,
                    points: s.points.clone(),
                };
                let Some((_, y0, _, y1)) = es.bounds(w, h) else { continue };
                if s.snap {
                    let rows = guide_rows(y0, y1)?;
                    ed::apply(mask, w, h, &es, Some(&ed::Guide { width: w, y0, rgb: &rows }));
                } else {
                    ed::apply(mask, w, h, &es, None);
                }
            }
            Edit::Fill(f) => {
                let rows = guide_rows(0, h)?;
                ed::fill(mask, w, h, f.add, f.point, f.tolerance, &ed::Guide { width: w, y0: 0, rgb: &rows });
            }
            Edit::Push(p) => ed::push(mask, w, h, p.amount, p.feather, &p.area),
            Edit::Grow(g) => {
                let rows = guide_rows(0, h)?;
                let p = &g.params;
                let params = ed::GrowParams {
                    sensitivity: p.sensitivity,
                    brightness: p.brightness,
                    colour: p.colour,
                    hue: p.hue,
                    texture: p.texture,
                    feather: p.feather,
                };
                ed::grow(mask, w, h, g.add, g.point, &params, &ed::Guide { width: w, y0: 0, rgb: &rows });
            }
            Edit::Gradient(g) => {
                ed::gradient(mask, w, h, mode(g.mode), g.shape == Shape::Radial, g.from, g.to)
            }
            Edit::Line(l) => ed::line(mask, w, h, mode(l.mode), &l.points, l.above, l.below),
            Edit::Region(r) => {
                // a region since deleted or dropped is skipped
                let Ok((ow, oh, other)) = read_mask8(&regions.join(&r.region).join("mask.png")) else {
                    continue;
                };
                if (ow, oh) == (w, h) {
                    ed::combine_masks(mask, &other, mode(r.mode));
                }
            }
        }
    }
    Ok(())
}

fn bad_request(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.to_string())
}

/// Write a new region into `<dir>/<rid>`. `Ok(false)`: nothing was found to detect.
fn build(dir: &FsPath, rid: &str, stack: &FsPath, kind: RegionKind, from: RegionSource) -> Result<bool> {
    let matte =
        imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the sky matte")?;
    let Some(mask) = mask_for(kind, from, &matte, None, stack)? else { return Ok(false) };
    write_region(dir, rid, matte.width, matte.height, &mask, &[], stack)?;
    Ok(true)
}

fn copy_dir(from: &FsPath, to: &FsPath) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), target)?;
        }
    }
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
    if req.from == RegionSource::Detect && !req.kind.detectable() {
        return Err(bad_request(format!("{} regions can't be detected yet", req.kind.label())));
    }
    let rid = uuid::Uuid::new_v4().simple().to_string();
    let (dir, stack) =
        (regions_dir(&s.store, &id).map_err(internal)?, s.store.stack_dir(&id).map_err(internal)?);
    let rid2 = rid.clone();
    let (kind, from) = (req.kind, req.from);
    let auto = from == RegionSource::Detect;
    // detected trees come out of detected ground (and the other way round)
    let pairs = trees_out_of_ground(&p.regions, &rid, kind, auto);
    let mut rids: Vec<String> = p.regions.iter().map(|r| r.id.clone()).collect();
    rids.push(rid.clone());
    let changed = tokio::task::spawn_blocking(move || -> Result<Option<Changed>> {
        if !build(&dir, &rid2, &stack, kind, from)? {
            return Ok(None);
        }
        let _g = EDITS.lock().unwrap();
        let mut changed = Changed::new();
        for (ground, trees) in pairs {
            let graph = uses_graph(&dir, &rids)?;
            if reaches(&graph, &trees, &ground) {
                continue; // the trees were made from this ground: leave both alone
            }
            let st = Edit::Region(RegionRef { mode: Mode::Subtract, region: trees });
            changed.extend(push_edit(&dir, &rids, &ground, st, &stack)?);
            write_undone(&dir.join(&ground), &[])?;
        }
        Ok(Some(changed))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let Some(changed) = changed else {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("no {} found in this image", kind.label().to_lowercase()),
        ));
    };
    let t = now();
    let region = Region { id: rid, name, kind, color, version: t, auto, edits: 0, uses: Vec::new(), redo: 0 };
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.regions.push(region);
            for (rid, n, uses) in &changed {
                if let Some(r) = p.regions.iter_mut().find(|r| &r.id == rid) {
                    r.edits = *n;
                    r.uses = uses.clone();
                    r.version = t;
                    r.redo = 0;
                }
            }
            Ok(())
        })
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(p)))
}

async fn delete(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    let users: Vec<&str> =
        p.regions.iter().filter(|r| r.uses.contains(&rid)).map(|r| r.name.as_str()).collect();
    if !users.is_empty() {
        return Err(conflict(format!("used by {}: undo the edits that use it first", users.join(", "))));
    }
    let (p, ()) = s
        .store
        .update(&id, |p| {
            let n = p.regions.len();
            p.regions.retain(|r| r.id != rid);
            if p.regions.len() == n {
                bail!("no region {rid}");
            }
            // its adjustment layers go with it
            p.adjust.retain(|l| l.region.as_ref() != Some(&rid));
            Ok(())
        })
        .map_err(not_found)?;
    let dir = regions_dir(&s.store, &id).map_err(internal)?.join(&rid);
    let _ = tokio::fs::remove_dir_all(dir).await;
    Ok(Json(p))
}

/// The regions that use `rid`, directly or not, in the order to rebuild them.
fn dependents(graph: &[(String, Vec<String>)], rid: &str) -> Vec<String> {
    let deps: Vec<String> = graph
        .iter()
        .filter(|(id, _)| id != rid && reaches(graph, id, rid))
        .map(|(id, _)| id.clone())
        .collect();
    in_use_order(graph, &deps)
}

/// A copy of a region: the same starting mask and edits (so its own undo history), as a region of
/// its own that a new stack doesn't detect again, with copies of its adjustment layers, after
/// the original. Named "<name> copy" (then "copy 2", …).
async fn duplicate(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    stacked(&p)?;
    let orig = p
        .regions
        .iter()
        .find(|r| r.id == rid)
        .cloned()
        .ok_or_else(|| not_found(format!("no region {rid}")))?;
    let taken = |n: &str| p.regions.iter().any(|r| r.name == n);
    let base: String = orig.name.chars().take(70).collect();
    let orig_name = base.clone();
    let name = std::iter::once(format!("{base} copy"))
        .chain((2..).map(|k| format!("{base} copy {k}")))
        .find(|n| !taken(n))
        .unwrap_or_default();
    let new = uuid::Uuid::new_v4().simple().to_string();
    let dir = regions_dir(&s.store, &id).map_err(internal)?;
    {
        let (dir, rid, new) = (dir.clone(), rid.clone(), new.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            let _g = EDITS.lock().unwrap();
            let tmp = dir.join(format!(".{new}.tmp"));
            let _ = std::fs::remove_dir_all(&tmp);
            copy_dir(&dir.join(&rid), &tmp)?;
            // nothing to redo in the copy
            let _ = std::fs::remove_file(tmp.join("undone.json"));
            std::fs::rename(&tmp, dir.join(&new))?;
            Ok(())
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
    }
    let region = Region { id: new.clone(), name, auto: false, redo: 0, version: now(), ..orig };
    let (p, ()) = s
        .store
        .update(&id, |p| {
            // after the original and its earlier copies
            let copy_of = format!("{} copy", orig_name);
            let at = p
                .regions
                .iter()
                .rposition(|r| r.id == rid || r.name.starts_with(&copy_of))
                .map_or(p.regions.len(), |i| i + 1);
            p.regions.insert(at, region);
            // its layers too, each after the last of the original's
            let copies: Vec<api::AdjustLayer> = p
                .adjust
                .iter()
                .filter(|l| l.region.as_ref() == Some(&rid))
                .map(|l| api::AdjustLayer {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    region: Some(new.clone()),
                    ..l.clone()
                })
                .collect();
            let after = p
                .adjust
                .iter()
                .rposition(|l| l.region.as_ref() == Some(&rid))
                .map_or(p.adjust.len(), |i| i + 1);
            for (k, l) in copies.into_iter().enumerate() {
                p.adjust.insert(after + k, l);
            }
            Ok(())
        })
        .map_err(internal)?;
    Ok((StatusCode::CREATED, Json(p)))
}

/// Apply an edit (brush stroke, fill, gradient, line) to a region.
async fn edit(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
    Json(st): Json<Edit>,
) -> ApiResult<impl IntoResponse> {
    stacked(&s.store.get(&id).map_err(not_found)?)?;
    region_dir(&s, &id, &rid)?;
    valid_edit(&st)?;
    let rid2 = rid.clone();
    let rids: Vec<String> =
        s.store.get(&id).map_err(not_found)?.regions.iter().map(|r| r.id.clone()).collect();
    let dir = regions_dir(&s.store, &id).map_err(internal)?;
    if let Edit::Region(r) = &st {
        if !rids.contains(&r.region) {
            return Err(bad_request(format!("no region {}", r.region)));
        }
        let _g = EDITS.lock().unwrap();
        let graph = uses_graph(&dir, &rids).map_err(internal)?;
        if r.region == rid || reaches(&graph, &r.region, &rid) {
            return Err(bad_request("a region can't use itself, or a region that uses it"));
        }
    }
    // a push names regions that give up what this one gains
    let into: Vec<String> = match &st {
        Edit::Push(p) => p.into.clone(),
        _ => Vec::new(),
    };
    if let Some(r) = into.iter().find(|r| !rids.contains(r) || **r == rid) {
        return Err(bad_request(format!("can't push into {r}")));
    }
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let (done, gave_up) = tokio::task::spawn_blocking(move || -> Result<(Done, Vec<String>)> {
        let _g = EDITS.lock().unwrap();
        let mut gave_up = Vec::new();
        let mut changed = push_edit(&dir, &rids, &rid, st, &stack)?;
        // a new edit ends what could be redone
        write_undone(&dir.join(&rid), &[])?;
        for other in &into {
            let has = read_edits(&dir.join(other))?
                .iter()
                .any(|e| matches!(e, Edit::Region(r) if r.region == rid && r.mode == Mode::Subtract));
            // a subtract this region already depends on would make a loop: skipped
            if has || reaches(&uses_graph(&dir, &rids)?, &rid, other) {
                continue;
            }
            let sub = Edit::Region(RegionRef { mode: Mode::Subtract, region: rid.clone() });
            changed.extend(push_edit(&dir, &rids, other, sub, &stack)?);
            write_undone(&dir.join(other), &[])?;
            gave_up.push(other.clone());
        }
        Ok((Done { changed, redo: 0 }, gave_up))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let mut p = record(&s, &id, &rid2, &done)?;
    if !gave_up.is_empty() {
        // their new subtract ended what they could redo
        (p, ()) = s
            .store
            .update(&id, |p| {
                p.regions.iter_mut().filter(|r| gave_up.contains(&r.id)).for_each(|r| r.redo = 0);
                Ok(())
            })
            .map_err(not_found)?;
    }
    Ok(Json(p))
}

/// The brush's guide image of a stack, written from `stack.tif` if the stack predates it.
fn ensure_guide(stack: &FsPath) -> Result<PathBuf> {
    let path = stack.join("guide.rgb");
    if !path.is_file() {
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        let (stretch, _) = imageio::out::Stretch::measure(&img, 2400);
        imageio::tiles::write_guide(&path, &img, &stretch)?;
    }
    Ok(path)
}

/// A region name as a file name: path separators and characters Windows refuses replaced.
fn file_safe(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() { "region".to_string() } else { s }
}

/// `rids` ordered so a region comes after the regions it uses.
fn in_use_order(graph: &[(String, Vec<String>)], rids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut left: Vec<String> = rids.to_vec();
    while !left.is_empty() {
        let n = left.len();
        left.retain(|r| {
            let deps = graph.iter().find(|(id, _)| id == r).map(|(_, u)| u.as_slice()).unwrap_or(&[]);
            let ready = deps.iter().all(|d| out.contains(d) || !rids.contains(d));
            if ready {
                out.push(r.clone());
            }
            !ready
        });
        if left.len() == n {
            // a cycle (refused when edits are made, so only from a damaged file): any order
            out.append(&mut left);
        }
    }
    out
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
            RegionKind::Trees => {
                let mut t = engine::regions::trees(matte, TREES_RAMP);
                // the ramp below the skyline can reach the water at a far shore
                let loaded;
                let img = match image {
                    Some(i) => i,
                    None => {
                        loaded = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
                            .context("reading the stacked image")?;
                        &loaded
                    }
                };
                if let Some(water) = engine::regions::water(img, matte) {
                    for (v, wv) in t.data.iter_mut().zip(&water.mask.data) {
                        *v *= 1.0 - wv;
                    }
                }
                if !t.data.iter().any(|&v| v > 0.5) {
                    return Ok(None);
                }
                soft(&t)
            }
            RegionKind::Custom => bail!("{} regions can't be detected yet", kind.label()),
        },
    }))
}

/// Every region's full-resolution mask in one ZIP, named after the regions.
async fn masks_zip(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let p = s.store.get(&id).map_err(not_found)?;
    if p.regions.is_empty() {
        return Err(not_found("no regions"));
    }
    let dir = regions_dir(&s.store, &id).map_err(internal)?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for r in &p.regions {
        let bytes = tokio::fs::read(dir.join(&r.id).join("mask.png")).await.map_err(internal)?;
        let stem = file_safe(&r.name);
        let mut name = format!("{stem}-mask.png");
        let mut n = 2;
        while files.iter().any(|(f, _)| f.eq_ignore_ascii_case(&name)) {
            name = format!("{stem} ({n})-mask.png");
            n += 1;
        }
        files.push((name, bytes));
    }
    let zip = tokio::task::spawn_blocking(move || crate::zip::stored(&files))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    // an ASCII file name for the header; the names inside keep their UTF-8
    let project: String = p
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let disposition = format!("attachment; filename=\"{project}-masks.zip\"");
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "no-cache".to_string()),
        ],
        zip,
    )
        .into_response())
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

/// Apply `st` to region `rid`'s current mask and add it to its edits; rebuild the regions that
/// use it. Holds `EDITS`.
fn push_edit(dir: &FsPath, rids: &[String], rid: &str, st: Edit, stack: &FsPath) -> Result<Changed> {
    let rd = dir.join(rid);
    let (w, h, mut mask) = read_mask8(&rd.join("mask.png"))?;
    if !rd.join("base.png").is_file() {
        imageio::out::save_png8_fast(&rd.join("base.png"), w, h, &mask)?;
    }
    apply_edits(&mut mask, w, h, std::slice::from_ref(&st), stack)?;
    let mut edits = read_edits(&rd)?;
    edits.push(st);
    update_mask(&rd, w, h, &mask, &edits)?;
    let mut changed = vec![(rid.to_string(), edits.len(), uses_of(&edits))];
    changed.extend(rebuild_dependents(dir, rids, rid, stack)?);
    Ok(changed)
}

/// Whether `from` reaches `to` through uses.
fn reaches(graph: &[(String, Vec<String>)], from: &str, to: &str) -> bool {
    let mut stack = vec![from.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(r) = stack.pop() {
        if r == to {
            return true;
        }
        if seen.insert(r.clone())
            && let Some((_, u)) = graph.iter().find(|(id, _)| *id == r)
        {
            stack.extend(u.iter().cloned());
        }
    }
    false
}

/// A region's starting mask: `base.png`, or for regions from before strokes, `mask.png`.
fn read_base(rd: &FsPath) -> Result<(usize, usize, Vec<u8>)> {
    let path = if rd.join("base.png").is_file() { rd.join("base.png") } else { rd.join("mask.png") };
    read_mask8(&path)
}

/// A region's edits (`strokes.json`; brush strokes from before other edits have no `op`).
fn read_edits(rd: &FsPath) -> Result<Vec<Edit>> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Edit(Edit),
        Stroke(Stroke),
    }
    match std::fs::read(rd.join("strokes.json")) {
        Ok(b) => Ok(serde_json::from_slice::<Vec<Stored>>(&b)?
            .into_iter()
            .map(|e| match e {
                Stored::Edit(e) => e,
                Stored::Stroke(s) => Edit::Stroke(s),
            })
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn read_mask8(path: &FsPath) -> Result<(usize, usize, Vec<u8>)> {
    let p = imageio::out::read_png_gray(path)?;
    Ok((p.width, p.height, p.data.iter().map(|&v| to_u8(v)).collect()))
}

/// A region's undone edits (`undone.json`), the last undone at the end.
fn read_undone(rd: &FsPath) -> Result<Vec<Edit>> {
    match std::fs::read(rd.join("undone.json")) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Rebuild a region from its base and edits; returns its edit count and uses.
fn rebuild(dir: &FsPath, rid: &str, stack: &FsPath) -> Result<(usize, Vec<String>)> {
    let rd = dir.join(rid);
    let edits = read_edits(&rd)?;
    let (w, h, mut mask) = read_base(&rd)?;
    apply_edits(&mut mask, w, h, &edits, stack)?;
    update_mask(&rd, w, h, &mask, &edits)?;
    Ok((edits.len(), uses_of(&edits)))
}

/// After `rid` changed: rebuild the regions that use it. Returns their (id, edits, uses).
fn rebuild_dependents(dir: &FsPath, rids: &[String], rid: &str, stack: &FsPath) -> Result<Changed> {
    let graph = uses_graph(dir, rids)?;
    dependents(&graph, rid).into_iter().map(|d| rebuild(dir, &d, stack).map(|(n, u)| (d, n, u))).collect()
}

/// Record new edit counts, uses and mask versions of changed regions, and the redo count of
/// the edited region `rid`.
fn record(s: &AppState, id: &str, rid: &str, done: &Done) -> ApiResult<Project> {
    let t = now();
    let (p, ()) = s
        .store
        .update(id, |p| {
            for (rid, n, uses) in &done.changed {
                if let Some(r) = p.regions.iter_mut().find(|r| &r.id == rid) {
                    r.edits = *n;
                    r.uses = uses.clone();
                    r.version = t;
                }
            }
            if let Some(r) = p.regions.iter_mut().find(|r| r.id == rid) {
                r.redo = done.redo;
            }
            Ok(())
        })
        .map_err(not_found)?;
    Ok(p)
}

/// Apply a region's last undone edit again.
async fn redo(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    stacked(&s.store.get(&id).map_err(not_found)?)?;
    let rd = region_dir(&s, &id, &rid)?;
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let rids: Vec<String> =
        s.store.get(&id).map_err(not_found)?.regions.iter().map(|r| r.id.clone()).collect();
    let dir = regions_dir(&s.store, &id).map_err(internal)?;
    let rid2 = rid.clone();
    let done = tokio::task::spawn_blocking(move || -> Result<Result<Done, ApiError>> {
        let _g = EDITS.lock().unwrap();
        let mut undone = read_undone(&rd)?;
        let Some(st) = undone.pop() else { return Ok(Err(conflict("nothing to redo"))) };
        // a combine whose other region has since gone, or now uses this one, can't come back
        if let Edit::Region(r) = &st {
            if !rids.contains(&r.region) {
                return Ok(Err(conflict("the region this edit combined with was removed")));
            }
            if reaches(&uses_graph(&dir, &rids)?, &r.region, &rid) {
                return Ok(Err(conflict("the region this edit combined with now uses this one")));
            }
        }
        let changed = push_edit(&dir, &rids, &rid, st, &stack)?;
        write_undone(&rd, &undone)?;
        Ok(Ok(Done { changed, redo: undone.len() }))
    })
    .await
    .map_err(internal)?
    .map_err(internal)??;
    Ok(Json(record(&s, &id, &rid2, &done)?))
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
        .route("/api/projects/{id}/regions/{rid}/edits", axum::routing::post(edit))
        .route("/api/projects/{id}/regions/{rid}/undo", axum::routing::post(undo))
        .route("/api/projects/{id}/regions/{rid}/redo", axum::routing::post(redo))
        .route("/api/projects/{id}/regions/{rid}/duplicate", axum::routing::post(duplicate))
        .route("/api/projects/{id}/regions.zip", get(masks_zip))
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

/// The (ground, trees) pairs a new region joins: a detected Trees region is subtracted from
/// every detected Ground region, and a detected Ground region subtracts every detected Trees
/// region, so trees against the sky get their own layer instead of the ground's. As ordinary
/// combine edits: undo brings the trees back into the ground.
fn trees_out_of_ground(regions: &[Region], new: &str, kind: RegionKind, auto: bool) -> Vec<(String, String)> {
    if !auto {
        return Vec::new();
    }
    let detected =
        |k: RegionKind| regions.iter().filter(move |r| r.auto && r.kind == k).map(|r| r.id.clone());
    match kind {
        RegionKind::Trees => detected(RegionKind::Ground).map(|g| (g, new.to_string())).collect(),
        RegionKind::Ground => detected(RegionKind::Trees).map(|t| (new.to_string(), t)).collect(),
        _ => Vec::new(),
    }
}

/// Take back a region's last stroke: its starting mask with the other strokes applied again.
/// The edit is kept for a redo.
async fn undo(
    State(s): State<AppState>,
    Path((id, rid)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    stacked(&s.store.get(&id).map_err(not_found)?)?;
    let rd = region_dir(&s, &id, &rid)?;
    let stack = s.store.stack_dir(&id).map_err(internal)?;
    let rids: Vec<String> =
        s.store.get(&id).map_err(not_found)?.regions.iter().map(|r| r.id.clone()).collect();
    let dir = regions_dir(&s.store, &id).map_err(internal)?;
    let rid2 = rid.clone();
    let done = tokio::task::spawn_blocking(move || -> Result<Option<Done>> {
        let _g = EDITS.lock().unwrap();
        let mut edits = read_edits(&rd)?;
        let Some(last) = edits.pop() else { return Ok(None) };
        let (w, h, mut mask) = read_base(&rd)?;
        apply_edits(&mut mask, w, h, &edits, &stack)?;
        update_mask(&rd, w, h, &mask, &edits)?;
        let mut undone = read_undone(&rd)?;
        undone.push(last);
        write_undone(&rd, &undone)?;
        let mut changed = vec![(rid.clone(), edits.len(), uses_of(&edits))];
        changed.extend(rebuild_dependents(&dir, &rids, &rid, &stack)?);
        Ok(Some(Done { changed, redo: undone.len() }))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?
    .ok_or_else(|| conflict("nothing to undo"))?;
    Ok(Json(record(&s, &id, &rid2, &done)?))
}

/// Replace a region's mask, pyramid and strokes in place (each file written aside, then renamed).
fn update_mask(rd: &FsPath, w: usize, h: usize, mask: &[u8], strokes: &[Edit]) -> Result<()> {
    let tmp = rd.join(".mask.tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    write_mask(&tmp, w, h, mask)?;
    std::fs::write(tmp.join("strokes.json"), serde_json::to_vec(strokes)?)?;
    let old = rd.join(".tiles.old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(rd.join("tiles"), &old)?;
    std::fs::rename(tmp.join("tiles"), rd.join("tiles"))?;
    std::fs::rename(tmp.join("mask.png"), rd.join("mask.png"))?;
    std::fs::rename(tmp.join("proxy.u8"), rd.join("proxy.u8"))?;
    std::fs::rename(tmp.join("mask.u8"), rd.join("mask.u8"))?;
    std::fs::rename(tmp.join("strokes.json"), rd.join("strokes.json"))?;
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Each region's uses, read from its edits.
fn uses_graph(dir: &FsPath, rids: &[String]) -> Result<Vec<(String, Vec<String>)>> {
    rids.iter().map(|r| Ok((r.clone(), uses_of(&read_edits(&dir.join(r))?)))).collect()
}

/// The regions an edit list refers to.
fn uses_of(edits: &[Edit]) -> Vec<String> {
    let mut v: Vec<String> = edits
        .iter()
        .filter_map(|e| match e {
            Edit::Region(r) => Some(r.region.clone()),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

fn valid_color(c: &str) -> ApiResult<String> {
    let ok = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit());
    if ok { Ok(c.to_ascii_lowercase()) } else { Err(bad_request(format!("not a #rrggbb colour: {c}"))) }
}

/// Reject edits with nonsense or extreme values.
fn valid_edit(e: &Edit) -> ApiResult<()> {
    let finite = |p: &[f32; 2]| p[0].is_finite() && p[1].is_finite() && p[0].abs() < 1e6 && p[1].abs() < 1e6;
    let tol = |t: f32| (0.005..=1.0).contains(&t);
    let ok = match e {
        Edit::Stroke(s) => {
            !s.points.is_empty()
                && s.points.len() <= 20_000
                && s.points.iter().all(finite)
                && (0.5..=4000.0).contains(&s.radius)
                && tol(s.tolerance)
        }
        Edit::Fill(f) => finite(&f.point) && tol(f.tolerance),
        Edit::Push(p) => {
            p.amount.is_finite()
                && p.amount != 0.0
                && p.amount.abs() <= 500.0
                && (0.0..=200.0).contains(&p.feather)
                && (p.area.is_empty() || (3..=20_000).contains(&p.area.len()))
                && p.area.iter().all(finite)
                && p.into.len() <= 16
                && p.into.iter().all(|r| !r.is_empty() && r.len() <= 64)
        }
        Edit::Grow(g) => {
            let p = &g.params;
            finite(&g.point)
                && [p.sensitivity, p.brightness, p.colour, p.hue, p.texture]
                    .iter()
                    .all(|v| (0.0..=1.0).contains(v))
                && (0.0..=200.0).contains(&p.feather)
        }
        Edit::Gradient(g) => finite(&g.from) && finite(&g.to) && g.from != g.to,
        Edit::Region(r) => !r.region.is_empty() && r.region.len() <= 64,
        Edit::Line(l) => {
            (1..=1000).contains(&l.points.len())
                && l.points.iter().all(finite)
                && (0.0..=1e5).contains(&l.above)
                && (0.0..=1e5).contains(&l.below)
        }
    };
    if ok { Ok(()) } else { Err(bad_request("edit values out of range")) }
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
    crate::adjust::write_mask_proxy(dir, width, height, mask)?;
    std::fs::write(dir.join("mask.u8"), mask)?;
    imageio::out::save_png8_fast(&dir.join("mask.png"), width, height, mask)?;
    let plane = Plane::from_vec(width, height, mask.iter().map(|&v| v as f32 / 255.0).collect());
    imageio::tiles::write_grey(&dir.join("tiles"), &plane, 1.0)?;
    Ok(())
}

/// `<dir>/<rid>` from a starting mask and strokes (built aside, then renamed).
fn write_region(
    dir: &FsPath,
    rid: &str,
    w: usize,
    h: usize,
    base: &[u8],
    strokes: &[Edit],
    stack: &FsPath,
) -> Result<()> {
    let tmp = dir.join(format!(".{rid}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    imageio::out::save_png8_fast(&tmp.join("base.png"), w, h, base)?;
    std::fs::write(tmp.join("strokes.json"), serde_json::to_vec(strokes)?)?;
    let mut mask = base.to_vec();
    apply_edits(&mut mask, w, h, strokes, stack)?;
    write_mask(&tmp, w, h, &mask)?;
    // what can be redone survives a rebuild after a new stack
    let _ = std::fs::copy(dir.join(rid).join("undone.json"), tmp.join("undone.json"));
    let _ = std::fs::remove_dir_all(dir.join(rid));
    std::fs::rename(&tmp, dir.join(rid))?;
    Ok(())
}

fn write_undone(rd: &FsPath, undone: &[Edit]) -> Result<()> {
    if undone.is_empty() {
        match std::fs::remove_file(rd.join("undone.json")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Ok(()),
        }
    }
    let tmp = rd.join(".undone.tmp");
    std::fs::write(&tmp, serde_json::to_vec(undone)?)?;
    std::fs::rename(tmp, rd.join("undone.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_strokes_saved_before_other_edits() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("strokes.json"),
            r#"[{"add":true,"radius":5,"snap":false,"tolerance":0.1,"points":[[1,2]]},
               {"op":"fill","add":false,"point":[3,4]}]"#,
        )
        .unwrap();
        let e = read_edits(d.path()).unwrap();
        assert!(matches!(&e[0], Edit::Stroke(s) if s.add && s.radius == 5.0));
        assert!(matches!(&e[1], Edit::Fill(f) if !f.add && f.tolerance == 0.1));
        assert!(read_edits(&d.path().join("none")).unwrap().is_empty());
    }

    #[test]
    fn use_order_and_dependents() {
        // ground uses sky and water; band uses ground
        let g = |id: &str, u: &[&str]| (id.to_string(), u.iter().map(|s| s.to_string()).collect());
        let graph =
            vec![g("band", &["ground"]), g("ground", &["sky", "water"]), g("sky", &[]), g("water", &[])];
        let ids: Vec<String> = graph.iter().map(|(id, _)| id.clone()).collect();
        let order = in_use_order(&graph, &ids);
        let pos = |id: &str| order.iter().position(|r| r == id).unwrap();
        assert!(pos("sky") < pos("ground") && pos("water") < pos("ground") && pos("ground") < pos("band"));
        assert_eq!(dependents(&graph, "water"), ["ground", "band"]);
        assert!(dependents(&graph, "band").is_empty());
        assert!(reaches(&graph, "band", "sky") && !reaches(&graph, "sky", "band"));
    }
}
