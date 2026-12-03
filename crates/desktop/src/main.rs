//! astro-stacker as a desktop app: the web server (`server` crate) runs inside the app on a
//! private port of the loopback interface, and a native window (Tauri: the system's WebKit on
//! macOS) shows the same UI as the Docker image. Projects live in the app's data folder
//! (`~/Library/Application Support/<identifier>` on macOS); downloads (exports, masks) go to
//! the Downloads folder. The server can show the native folder picker, so a project can read
//! its frames from a folder in place instead of uploaded copies.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::mpsc;

use anyhow::{Context, Result};
use tauri::webview::DownloadEvent;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data = app.path().app_data_dir().context("the app's data folder")?;
            std::fs::create_dir_all(&data).with_context(|| format!("creating {}", data.display()))?;
            let ui = ui_dir(app.path().resource_dir().ok());
            // the native folder picker, for frames read in place (called off the main thread)
            let handle = app.handle().clone();
            let picker = server::FolderPicker(std::sync::Arc::new(move || {
                handle
                    .dialog()
                    .file()
                    .set_title("Choose the folder of frames to stack")
                    .blocking_pick_folder()
                    .and_then(|p| p.into_path().ok())
            }));
            let addr = start_server(data.clone(), ui, picker)?;
            tracing::info!("astro-stacker on http://{addr}, data in {}", data.display());
            let url = format!("http://{addr}/").parse().context("the server's address")?;
            let downloads = app.path().download_dir().ok();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title("astro-stacker")
                .inner_size(1500.0, 1000.0)
                .min_inner_size(900.0, 600.0)
                // let the page handle dropped files (frames dropped on the Frames section)
                .disable_drag_drop_handler()
                // exports and masks: into Downloads, under the name the server gives them
                .on_download(move |_, event| {
                    if let DownloadEvent::Requested { destination, .. } = event
                        && let Some(dir) = &downloads
                    {
                        let name = destination.file_name().map(|n| n.to_owned());
                        *destination =
                            unique(dir, name.as_deref().and_then(|n| n.to_str()).unwrap_or("download"));
                    }
                    true
                })
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("running astro-stacker");
}

/// Start the server on its own runtime and thread, on a free port of 127.0.0.1; returns the
/// address once it is listening.
fn start_server(
    data: PathBuf,
    ui: Option<PathBuf>,
    picker: server::FolderPicker,
) -> Result<std::net::SocketAddr> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("server".into()).spawn(move || {
        let run = async move {
            let mut cfg = server::Config::new(data);
            cfg.ui_dir = ui;
            cfg.pick_folder = Some(picker);
            let state = server::start(cfg)?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            tx.send(listener.local_addr()?).ok();
            axum::serve(listener, server::app(state)).await?;
            anyhow::Ok(())
        };
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build();
        match rt {
            Ok(rt) => {
                if let Err(e) = rt.block_on(run) {
                    tracing::error!("the server stopped: {e:#}");
                }
            }
            Err(e) => tracing::error!("no runtime for the server: {e}"),
        }
    })?;
    rx.recv().context("the server did not start")
}

/// The built UI: bundled with the app (`ui/` in its resources), or the repository's
/// `crates/ui/dist` when run from the source tree (`cargo tauri dev`).
fn ui_dir(resources: Option<PathBuf>) -> Option<PathBuf> {
    let bundled = resources.map(|r| r.join("ui"));
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/dist");
    bundled.into_iter().chain([source]).find(|d| d.join("index.html").is_file())
}

/// `dir/name`, or `dir/name (2)` etc. when that exists.
fn unique(dir: &std::path::Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    (2..).map(|k| dir.join(format!("{stem} ({k}){ext}"))).find(|p| !p.exists()).unwrap_or(p)
}
