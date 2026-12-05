//! astro-landscape-stacker web server: projects, uploads, stacking jobs, tiles for the viewer and
//! regions (M3). `main.rs` reads the configuration from the environment.

pub mod adjust;
pub mod api;
pub mod checks;
pub mod jobs;
pub mod rcastro;
pub mod regions;
pub mod store;
mod zip;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use axum::Router;
use axum::extract::State;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use serde_json::json;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub store: Arc<store::Store>,
    pub jobs: Arc<jobs::Jobs>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub data_dir: PathBuf,
    /// Most bytes of frames one project may hold.
    pub max_upload_bytes: u64,
    /// How long the raws are kept after a stack finishes, in seconds.
    pub raw_retention_s: f64,
    /// How often the janitor looks for raws to delete.
    pub janitor_every: Duration,
    /// The built browser UI (`trunk build` output); without it, `/` shows a placeholder page.
    pub ui_dir: Option<PathBuf>,
    /// Shows the computer's folder picker (the desktop app). With it, projects can read their
    /// frames from a local folder in place; without it (a server, Docker), only uploads.
    pub pick_folder: Option<FolderPicker>,
    /// RC Astro's command-line tool (`rc-astro`), installed and licensed by the person running
    /// the app, for BlurXTerminator, NoiseXTerminator and StarXTerminator on their own stacks.
    /// Only the desktop app finds it by itself: RC Astro's licence is for one person's use, not
    /// a service processing images for others.
    pub rc_astro: Option<PathBuf>,
}

impl Config {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            max_upload_bytes: 20_000_000_000,
            raw_retention_s: 2.0 * 3600.0,
            janitor_every: Duration::from_secs(60),
            ui_dir: None,
            pick_folder: None,
            rc_astro: None,
        }
    }
}

/// A native folder picker: blocks until the user chooses a folder (`Some`) or cancels.
#[derive(Clone)]
pub struct FolderPicker(pub Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>);

impl std::fmt::Debug for FolderPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FolderPicker")
    }
}

pub fn app(state: AppState) -> Router {
    let ui = state.cfg.ui_dir.clone().filter(|d| d.join("index.html").is_file());
    let router = Router::new()
        .route("/api/health", get(health))
        .merge(api::routes())
        .merge(regions::routes())
        .merge(adjust::routes())
        .merge(rcastro::routes())
        .merge(checks::routes());
    let router = match ui {
        // the UI's files; any other path (e.g. /p/<id>) is the app's own route: index.html
        Some(dir) => router.fallback_service(
            tower_http::services::ServeDir::new(&dir)
                .fallback(tower_http::services::ServeFile::new(dir.join("index.html"))),
        ),
        None => router.route("/", get(index)),
    };
    router
        .with_state(state)
        .layer(axum::middleware::map_response(revalidate_html))
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

async fn health(State(s): State<AppState>) -> impl IntoResponse {
    axum::Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "data_dir": s.cfg.data_dir.display().to_string(),
    }))
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

/// Delete each project's raws once their retention after the last stack has passed.
async fn janitor(s: AppState) {
    // the first sweep one period after start (an interval's first tick is immediate, which
    // raced tests that set up overdue raws by hand)
    let every = s.cfg.janitor_every;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    loop {
        tick.tick().await;
        let st = s.store.clone();
        let res = tokio::task::spawn_blocking(move || sweep(&st)).await;
        match res {
            Ok(Ok(n)) if n > 0 => tracing::info!("deleted the raws of {n} project(s) after their retention"),
            Ok(Err(e)) => tracing::warn!("janitor: {e:#}"),
            _ => {}
        }
    }
}

/// HTML pages without a cache policy (the UI's `index.html`) are checked with the server on
/// every load, so a new build's scripts (whose names carry a hash) are picked up at once
/// rather than after the browser's heuristic expiry.
async fn revalidate_html(mut r: axum::response::Response) -> axum::response::Response {
    use axum::http::header;
    let html = r.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"text/html"));
    if html && !r.headers().contains_key(header::CACHE_CONTROL) {
        r.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache"));
    }
    r
}

/// Open the store, mark jobs a previous run left unfinished as interrupted, and start the job
/// worker and the janitor. Needs a Tokio runtime.
pub fn start(cfg: Config) -> Result<AppState> {
    let store = Arc::new(store::Store::new(&cfg.data_dir)?);
    let n = jobs::mark_interrupted(&store)?;
    if n > 0 {
        tracing::warn!("{n} job(s) were interrupted by the last shutdown");
    }
    checks::mark_interrupted(&store)?;
    let n = rcastro::mark_interrupted(&store)?;
    if n > 0 {
        tracing::warn!("RC Astro's tools were interrupted on {n} project(s) by the last shutdown");
    }
    let jobs = jobs::start(store.clone(), cfg.raw_retention_s);
    let state = AppState { cfg: Arc::new(cfg), store, jobs };
    tokio::spawn(janitor(state.clone()));
    Ok(state)
}

/// One janitor pass; returns how many projects' raws were deleted.
pub fn sweep(store: &store::Store) -> Result<usize> {
    let mut n = 0;
    for p in store.list()? {
        let due = p.raws_delete_after.is_some_and(|t| t <= store::now());
        if due && !p.busy() && p.raws_deleted_at.is_none() {
            store.delete_raws(&p.id)?;
            store.update(&p.id, |p| {
                p.raws_deleted_at = Some(store::now());
                Ok(())
            })?;
            n += 1;
        }
    }
    Ok(n)
}
