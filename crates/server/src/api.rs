//! HTTP API. JSON everywhere except frame uploads (raw bytes) and output downloads.
//!
//! | Method | Path | |
//! |---|---|---|
//! | GET, POST | `/api/projects` | list; create `{"name": …}` |
//! | GET, DELETE | `/api/projects/{id}` | |
//! | PUT | `/api/projects/{id}/settings` | stack settings (`store::Settings`) |
//! | GET | `/api/projects/{id}/frames` | uploaded frames and partial uploads |
//! | PUT | `/api/projects/{id}/frames/{name}?offset=N&complete=true` | resumable upload chunk |
//! | DELETE | `/api/projects/{id}/frames/{name}` | |
//! | POST | `/api/projects/{id}/frames/check` | check the frames against each other (`checks.rs`) |
//! | POST | `/api/projects/{id}/stack` | queue a stack |
//! | GET | `/api/projects/{id}/events` | WebSocket: log history, then live `jobs::Event`s |
//! | GET | `/api/projects/{id}/outputs`, `…/outputs/{file}` | results of the last stack |
//! | GET | `/api/projects/{id}/tiles/{layer}/info.json` | tile pyramid (`imageio::tiles::PyramidInfo`) |
//! | GET | `/api/projects/{id}/tiles/{layer}/{level}/{col}_{row}.jpg` | a tile (`.png` for matte, skycount) |
//!
//! Regions (`regions.rs`): `…/regions` (GET list, POST create), `…/regions/{rid}` (PATCH,
//! DELETE), `…/regions/{rid}/mask.png`, `…/regions/{rid}/tiles/{level}/{col}_{row}.png?as=`.
//!
//! Tile layers: result, sky, ground, matte, skycount. With `?v=<anything>` (the UI passes the
//! stack's finish time) tiles are cached by the browser indefinitely.

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::AppState;
use crate::jobs::Event;
use crate::store::{Settings, valid_frame_name};

/// An error with an HTTP status, rendered as `{"error": …}`.
pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    complete: bool,
}

#[derive(Deserialize)]
struct NewProject {
    name: String,
}

#[derive(Deserialize)]
pub(crate) struct Version {
    pub v: Option<String>,
}

/// Cancel the project's queued or running stack; the last finished stack stays.
async fn cancel_stack(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<api::Project>> {
    s.store.get(&id).map_err(not_found)?;
    Ok(Json(s.jobs.cancel(&s.store, &id).map_err(conflict)?))
}

pub(crate) fn conflict(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::CONFLICT, e.to_string())
}

async fn create_project(
    State(s): State<AppState>,
    Json(b): Json<NewProject>,
) -> ApiResult<impl IntoResponse> {
    if b.name.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "a project needs a name".into()));
    }
    Ok((StatusCode::CREATED, Json(s.store.create(&b.name).map_err(internal)?)))
}

async fn delete_frame(
    State(s): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !valid_frame_name(&name) {
        return Err(not_found(format!("no frame {name}")));
    }
    if p.busy() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    if p.source.is_some() {
        return Err(conflict(
            "this project's frames are in a folder of yours; untick \"Stack this frame\" to leave one out",
        ));
    }
    let dir = s.store.frames_dir(&id).map_err(internal)?;
    let mut found = false;
    for f in [dir.join(&name), dir.join(format!("{name}.part"))] {
        if tokio::fs::remove_file(&f).await.is_ok() {
            found = true;
        }
    }
    if !found {
        return Err(not_found(format!("no frame {name}")));
    }
    s.store
        .update(&id, |p| {
            p.frame_meta.remove(&name);
            Ok(())
        })
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_project(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    if p.busy() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    s.store.delete(&id).map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn events(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    Ok(ws.on_upgrade(move |socket| stream_events(s, id, socket)))
}

async fn get_output(
    State(s): State<AppState>,
    Path((id, file)): Path<(String, String)>,
) -> ApiResult<Response> {
    s.store.get(&id).map_err(not_found)?;
    let ok = file.starts_with("stack")
        && file.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !ok {
        return Err(not_found(format!("no output {file}")));
    }
    let path = s.store.stack_dir(&id).map_err(internal)?.join(&file);
    let f = tokio::fs::File::open(&path).await.map_err(|_| not_found(format!("no output {file}")))?;
    let len = f.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("jpg") => "image/jpeg",
        Some("png") => "image/png",
        Some("tif") => "image/tiff",
        Some("jsonl") => "application/x-ndjson",
        _ => "application/octet-stream",
    };
    let body = Body::from_stream(tokio_util_stream(f));
    Ok(([(header::CONTENT_TYPE, mime.to_string()), (header::CONTENT_LENGTH, len.to_string())], body)
        .into_response())
}

async fn get_project(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store.get(&id).map_err(not_found)?))
}

async fn get_tile(
    State(s): State<AppState>,
    Path((id, layer, level, tile)): Path<(String, String, u32, String)>,
    Query(q): Query<Version>,
) -> ApiResult<Response> {
    let dir = tile_layer_dir(&s, &id, &layer)?;
    let (stem, ext) = tile.rsplit_once('.').ok_or_else(|| not_found("no such tile"))?;
    let ok = matches!(ext, "jpg" | "png")
        && stem.split_once('_').is_some_and(|(c, r)| {
            !c.is_empty() && !r.is_empty() && c.chars().chain(r.chars()).all(|ch| ch.is_ascii_digit())
        });
    if !ok {
        return Err(not_found("no such tile"));
    }
    let bytes = tokio::fs::read(dir.join(level.to_string()).join(&tile))
        .await
        .map_err(|_| not_found("no such tile"))?;
    let mime = if ext == "jpg" { "image/jpeg" } else { "image/png" };
    let cache = if q.v.is_some() { "public, max-age=31536000, immutable" } else { "no-cache" };
    Ok(([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)], bytes).into_response())
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn list_frames(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    Ok(Json(s.store.frames(&id).map_err(internal)?))
}

async fn list_outputs(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    let dir = s.store.stack_dir(&id).map_err(internal)?;
    let mut v: Vec<serde_json::Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("stack") {
                v.push(json!({ "name": name, "size": e.metadata().map(|m| m.len()).unwrap_or(0) }));
            }
        }
    }
    v.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(Json(v))
}

async fn list_projects(State(s): State<AppState>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store.list().map_err(internal)?))
}

/// What this server can do with the computer's own files (the desktop app: local folders).
async fn local_info(State(s): State<AppState>) -> Json<api::LocalInfo> {
    Json(api::LocalInfo { folders: s.cfg.pick_folder.is_some() })
}

pub(crate) fn not_found(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, e.to_string())
}

/// Show the computer's folder picker; the folder chosen, or `None` if cancelled.
async fn pick_folder(State(s): State<AppState>) -> ApiResult<Json<api::FolderPath>> {
    let Some(picker) = s.cfg.pick_folder.clone() else {
        return Err(not_found("this server can't open local folders"));
    };
    let path = tokio::task::spawn_blocking(move || (picker.0)()).await.map_err(internal)?;
    Ok(Json(api::FolderPath { path: path.map(|p| p.to_string_lossy().into_owned()) }))
}

async fn put_settings(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(settings): Json<Settings>,
) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    let (p, ()) = s
        .store
        .update(&id, |p| {
            if p.busy() {
                anyhow::bail!("a stack of this project is queued or running");
            }
            p.settings = settings;
            Ok(())
        })
        .map_err(conflict)?;
    Ok(Json(p))
}

/// Read the project's frames from a local folder, in place (`path`), or from uploads again
/// (`None`). The folder's frames' metadata is read for the frame list; nothing in the folder is
/// written or deleted.
async fn put_source(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<api::FolderPath>,
) -> ApiResult<Json<api::Project>> {
    if s.cfg.pick_folder.is_none() {
        return Err(not_found("this server can't open local folders"));
    }
    let p = s.store.get(&id).map_err(not_found)?;
    if p.busy() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    let dir = match &req.path {
        Some(path) => {
            let dir = std::path::PathBuf::from(path);
            if !dir.is_absolute() || !dir.is_dir() {
                return Err(ApiError(StatusCode::BAD_REQUEST, format!("not a folder: {path}")));
            }
            Some(dir)
        }
        None => None,
    };
    // the folder's frames' metadata (exposure, ISO, time) for the frame list
    let meta = match dir.clone() {
        Some(dir) => tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            let mut m = std::collections::BTreeMap::new();
            for e in std::fs::read_dir(&dir)?.filter_map(|e| e.ok()) {
                let name = e.file_name().to_string_lossy().into_owned();
                if valid_frame_name(&name) && e.path().is_file() {
                    m.insert(name, imageio::meta::read_meta(&e.path()).unwrap_or_default());
                }
            }
            Ok(m)
        })
        .await
        .map_err(internal)?
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("can't read the folder: {e}")))?,
        None => Default::default(),
    };
    let (p, ()) = s
        .store
        .update(&id, |p| {
            p.source = dir.as_ref().map(|d| d.to_string_lossy().into_owned());
            p.frame_meta = meta.clone();
            p.raws_delete_after = None;
            p.raws_deleted_at = None;
            Ok(())
        })
        .map_err(internal)?;
    Ok(Json(p))
}

/// Looks at the frames again (a folder edited outside the app): what was added, removed, or
/// modified since the last stack started; the frames' metadata follows.
async fn refresh_frames(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<api::FrameRefresh>> {
    let p = s.store.get(&id).map_err(not_found)?;
    if p.stacking() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    let dir = s.store.frames_src(&id).map_err(internal)?;
    let since = p.stack_job().and_then(|j| j.started_at);
    let known = p.frame_meta.clone();
    let (report, meta) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        let mut report = api::FrameRefresh::default();
        let mut meta = known.clone();
        let mut seen = std::collections::BTreeSet::new();
        for e in std::fs::read_dir(&dir)?.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            if !crate::store::valid_frame_name(&name) || !e.path().is_file() {
                continue;
            }
            seen.insert(name.clone());
            let modified = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64());
            if !known.contains_key(&name) {
                report.added.push(name.clone());
            } else if let (Some(m), Some(t)) = (modified, since)
                && m > t
            {
                report.changed.push(name.clone());
            } else {
                continue;
            }
            meta.insert(name, imageio::meta::read_meta(&e.path()).unwrap_or_default());
        }
        report.removed = known.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        meta.retain(|k, _| seen.contains(k));
        Ok((report, meta))
    })
    .await
    .map_err(internal)?
    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("can't read the frames: {e}")))?;
    s.store
        .update(&id, |p| {
            p.frame_meta = meta;
            Ok(())
        })
        .map_err(internal)?;
    // the frame checks follow (a frame exported again with the same size is only seen here)
    if !(report.added.is_empty() && report.changed.is_empty() && report.removed.is_empty()) {
        crate::checks::start(s.store.clone(), id);
    }
    Ok(Json(report))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/{id}", get(get_project).delete(delete_project))
        .route("/api/projects/{id}/settings", put(put_settings))
        .route("/api/projects/{id}/frames", get(list_frames))
        .route(
            "/api/projects/{id}/frames/{name}",
            put(upload_chunk).delete(delete_frame).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/projects/{id}/stack", post(start_stack))
        .route("/api/projects/{id}/stack/cancel", post(cancel_stack))
        .route("/api/projects/{id}/source", put(put_source))
        .route("/api/projects/{id}/frames/refresh", post(refresh_frames))
        .route("/api/local", get(local_info))
        .route("/api/local/pick", post(pick_folder))
        .route("/api/projects/{id}/events", get(events))
        .route("/api/projects/{id}/outputs", get(list_outputs))
        .route("/api/projects/{id}/outputs/{file}", get(get_output))
        .route("/api/projects/{id}/tiles/{layer}/info.json", get(tile_info))
        .route("/api/projects/{id}/tiles/{layer}/{level}/{tile}", get(get_tile))
}

async fn start_stack(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    s.store.get(&id).map_err(not_found)?;
    let p = s.jobs.enqueue(&s.store, &id).map_err(conflict)?;
    Ok((StatusCode::ACCEPTED, Json(p)))
}

/// Send the job's log so far and its state, then live events until either side closes.
async fn stream_events(s: AppState, id: String, mut socket: WebSocket) {
    // subscribe first, so nothing between the history and the live events is lost
    let mut rx = s.jobs.channel(&id).subscribe();
    let mut history: Vec<String> = Vec::new();
    // a running stack's log is in its own folder until it replaces the last stack
    let stacking = s.store.get(&id).is_ok_and(|p| p.stacking());
    let dir = if stacking { s.store.new_stack_dir(&id) } else { s.store.stack_dir(&id) };
    if let Ok(dir) = dir
        && let Ok(text) = tokio::fs::read_to_string(dir.join("log.jsonl")).await
    {
        history = text.lines().map(str::to_string).collect();
    }
    if let Ok(p) = s.store.get(&id)
        && let Some(j) = &p.job
    {
        history.push(
            serde_json::to_string(&Event::Status { state: j.state, error: j.error.clone() })
                .unwrap_or_default(),
        );
    }
    for line in history {
        if socket.send(Message::Text(line.into())).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(e) => {
                    let Ok(text) = serde_json::to_string(&e) else { continue };
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                _ => {}
            },
        }
    }
}

async fn tile_info(
    State(s): State<AppState>,
    Path((id, layer)): Path<(String, String)>,
) -> ApiResult<Response> {
    let dir = tile_layer_dir(&s, &id, &layer)?;
    let bytes =
        tokio::fs::read(dir.join("info.json")).await.map_err(|_| not_found("no tiles yet: stack first"))?;
    Ok(([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-cache")], bytes)
        .into_response())
}

fn tile_layer_dir(s: &AppState, id: &str, layer: &str) -> ApiResult<std::path::PathBuf> {
    s.store.get(id).map_err(not_found)?;
    if !crate::jobs::LAYERS.contains(&layer) {
        return Err(not_found(format!("no layer {layer}")));
    }
    Ok(s.store.stack_dir(id).map_err(internal)?.join("tiles").join(layer))
}

/// A file as a stream of chunks.
fn tokio_util_stream(
    f: tokio::fs::File,
) -> impl futures_util::Stream<Item = std::io::Result<axum::body::Bytes>> + Send + 'static {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(f, |mut f| async move {
        let mut buf = vec![0u8; 1 << 20];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(axum::body::Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    })
}

/// Append a chunk to `<name>.part` at `offset` (0 starts over); with `complete`, the upload is
/// finished and renamed to `<name>`. A client resumes by asking `GET …/frames` for the partial
/// size. A wrong offset is a 409 whose body gives the size the server has.
async fn upload_chunk(
    State(s): State<AppState>,
    Path((id, name)): Path<(String, String)>,
    Query(q): Query<Chunk>,
    body: Body,
) -> ApiResult<impl IntoResponse> {
    let p = s.store.get(&id).map_err(not_found)?;
    if !valid_frame_name(&name) {
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("not a frame file name: {name}")));
    }
    if p.busy() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    if p.source.is_some() {
        return Err(conflict("this project reads its frames from a folder; switch it back to uploads first"));
    }
    let dir = s.store.frames_dir(&id).map_err(internal)?;
    let part = dir.join(format!("{name}.part"));
    let have = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    if q.offset != 0 && q.offset != have {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("offset {} does not match the {have} bytes received", q.offset),
        ));
    }
    let used =
        s.store.frames_bytes(&id).map_err(internal)?.saturating_sub(if q.offset == 0 { have } else { 0 });
    let mut file = if q.offset == 0 {
        tokio::fs::File::create(&part).await
    } else {
        tokio::fs::OpenOptions::new().append(true).open(&part).await
    }
    .map_err(internal)?;
    let mut size = q.offset;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
        size += chunk.len() as u64;
        if used - q.offset + size > s.cfg.max_upload_bytes {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("a project holds at most {} GB of frames", s.cfg.max_upload_bytes / 1_000_000_000),
            ));
        }
        file.write_all(&chunk).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    drop(file);
    let mut meta = None;
    if q.complete {
        let path = dir.join(&name);
        tokio::fs::rename(&part, &path).await.map_err(internal)?;
        // exposure, ISO, capture time for the frame list (unreadable metadata is no error: the
        // stack itself decides whether the file is usable)
        let m =
            tokio::task::spawn_blocking(move || imageio::meta::read_meta(&path)).await.map_err(internal)?;
        let m = m.unwrap_or_else(|e| {
            tracing::warn!("{name}: no metadata: {e:#}");
            Default::default()
        });
        // raws are here again: a new stack can run
        s.store
            .update(&id, |p| {
                p.raws_deleted_at = None;
                p.raws_delete_after = None;
                p.frame_meta.insert(name.clone(), m.clone());
                Ok(())
            })
            .map_err(internal)?;
        meta = Some(m);
    }
    Ok(Json(json!({ "name": name, "size": size, "complete": q.complete, "meta": meta })))
}
