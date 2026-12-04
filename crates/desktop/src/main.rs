//! astro-landscape-stacker as a desktop app: the web server (`server` crate) runs inside the app on a
//! fixed port of the loopback interface (`PORT`), and a native window (Tauri: the system's WebKit on
//! macOS) shows the same UI as the Docker image. Projects live in the app's data folder
//! (`~/Library/Application Support/<identifier>` on macOS); downloads (exports, masks) go to
//! the Downloads folder. The server can show the native folder picker, so a project can read
//! its frames from a folder in place instead of uploaded copies.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tauri::webview::DownloadEvent;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

/// The data folder of the app before its rename to astro-landscape-stacker (its identifier then).
const OLD_IDENTIFIER: &str = "app.astrostacker.desktop";

/// The app's port on the loopback interface (only this computer can reach it).
const PORT: u16 = 47_820;

/// The data folder to use: `data`, after moving the old app's folder (next to it, under the
/// old identifier) there when it has none yet, so projects made before the rename carry over.
/// If the move fails, the old folder is used where it is.
fn carry_over(data: PathBuf) -> PathBuf {
    let Some(old) = data.parent().map(|p| p.join(OLD_IDENTIFIER)) else { return data };
    if data.exists() || !old.is_dir() {
        return data;
    }
    match std::fs::rename(&old, &data) {
        Ok(()) => {
            tracing::info!("moved the projects from {} to {}", old.display(), data.display());
            data
        }
        Err(e) => {
            tracing::warn!(
                "couldn't move {} to {}: {e}; using it where it is",
                old.display(),
                data.display()
            );
            old
        }
    }
}

/// A path's file name, for messages.
fn file_name(p: &std::path::Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data = carry_over(app.path().app_data_dir().context("the app's data folder")?);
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
            tracing::info!("astro-landscape-stacker on http://{addr}, data in {}", data.display());
            let url = format!("http://{addr}/").parse().context("the server's address")?;
            // where each download goes, by URL, to say so when it finishes
            let saving: Arc<Mutex<HashMap<String, PathBuf>>> = Default::default();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title("astro-landscape-stacker")
                .inner_size(1500.0, 1000.0)
                .min_inner_size(900.0, 600.0)
                // let the page handle dropped files (frames dropped on the Frames section)
                .disable_drag_drop_handler()
                // exports and masks: into Downloads, under the name the server gives them
                // exports and masks: saved into Downloads (WebKit's own choice of name, numbered
                // when taken); the window has no download bar, so the page is told
                .on_download(move |webview, event| {
                    match event {
                        DownloadEvent::Requested { url, destination } => {
                            let name = file_name(destination);
                            saving
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(url.to_string(), destination.clone());
                            notice(&webview, &format!("Saving {name} to Downloads…"), false);
                        }
                        DownloadEvent::Finished { url, success, .. } => {
                            let dest = saving.lock().unwrap_or_else(|e| e.into_inner()).remove(url.as_str());
                            let name = dest.as_deref().map(file_name).unwrap_or_else(|| "the file".into());
                            if success {
                                notice(&webview, &format!("Saved to Downloads: {name}"), false);
                            } else {
                                notice(&webview, &format!("Saving {name} failed"), true);
                            }
                        }
                        _ => {}
                    }
                    true
                })
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("running astro-landscape-stacker");
}

/// A short notice at the bottom of the window (the page's own `.notice`, made here so it needs
/// nothing from the UI): replaced by the next one, gone after a few seconds.
fn notice<R: tauri::Runtime>(webview: &tauri::Webview<R>, text: &str, error: bool) {
    let js = format!(
        r##"(() => {{
  let n = document.getElementById("app-notice");
  if (!n) {{
    n = document.createElement("div");
    n.id = "app-notice";
    n.style.cssText = "position:fixed;left:50%;bottom:24px;transform:translateX(-50%);z-index:9999;padding:10px 16px;border-radius:8px;font:14px system-ui,sans-serif;box-shadow:0 4px 18px rgba(0,0,0,.45);max-width:80vw";
    document.body.appendChild(n);
  }}
  n.textContent = {text};
  n.style.background = {bg};
  n.style.color = "#fff";
  n.style.display = "block";
  clearTimeout(window.__appNoticeTimer);
  window.__appNoticeTimer = setTimeout(() => {{ n.style.display = "none"; }}, 6000);
}})();"##,
        text = serde_json::to_string(text).unwrap_or_default(),
        bg = if error { "\"#a33\"" } else { "\"#2b5d9b\"" },
    );
    if let Err(e) = webview.eval(&js) {
        tracing::warn!("showing a notice: {e}");
    }
}

/// Start the server on its own runtime and thread, on a free port of 127.0.0.1; returns the
/// address once it is listening.
/// RC Astro's command-line tool, when installed (where its installer puts it, or ASTRO_RC_ASTRO):
/// the app then offers BlurXTerminator, NoiseXTerminator and StarXTerminator, run on the user's
/// own licence.
fn rc_astro() -> Option<PathBuf> {
    let p = std::env::var_os("ASTRO_RC_ASTRO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/Applications/RC-Astro/CLI/rc-astro"));
    p.is_file().then_some(p)
}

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
            cfg.rc_astro = rc_astro();
            let state = server::start(cfg)?;
            // the same port each launch: the window's saved settings (kept by WebKit per address)
            // stay; another one if it is taken (a second copy of the app, say)
            let listener = match tokio::net::TcpListener::bind(("127.0.0.1", PORT)).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("port {PORT} is taken ({e}); using another (settings saved in the window won't carry over)");
                    tokio::net::TcpListener::bind("127.0.0.1:0").await?
                }
            };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_data_folder_carries_over() {
        let root = std::env::temp_dir().join(format!("carry-over-{}", std::process::id()));
        let old = root.join(OLD_IDENTIFIER);
        let new = root.join("app.astrolandscapestacker.desktop");
        std::fs::create_dir_all(old.join("projects/p1")).unwrap();
        // moved once, with its contents
        assert_eq!(carry_over(new.clone()), new);
        assert!(new.join("projects/p1").is_dir() && !old.exists());
        // a new folder that exists is kept as it is (an old one appearing later is left alone)
        std::fs::create_dir_all(old.join("projects/p2")).unwrap();
        assert_eq!(carry_over(new.clone()), new);
        assert!(!new.join("projects/p2").exists() && old.exists());
        // nothing to carry over
        let fresh = root.join("elsewhere/app.astrolandscapestacker.desktop");
        assert_eq!(carry_over(fresh.clone()), fresh);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
