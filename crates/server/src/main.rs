//! astro-landscape-stacker web server (see lib.rs). Configuration from the environment: ASTRO_DATA
//! (default ./data), ASTRO_ADDR (default 0.0.0.0:8080), ASTRO_UI_DIR (the built UI; default
//! crates/ui/dist when it exists, for development from the repository), ASTRO_RC_ASTRO (RC
//! Astro's `rc-astro` command, to offer its tools: only for a server you alone use, as RC
//! Astro's licence allows).

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let data_dir = PathBuf::from(std::env::var("ASTRO_DATA").unwrap_or_else(|_| "./data".into()));
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    let addr: SocketAddr = std::env::var("ASTRO_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .context("ASTRO_ADDR must be host:port")?;

    let mut cfg = server::Config::new(data_dir.clone());
    cfg.ui_dir = std::env::var_os("ASTRO_UI_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from("crates/ui/dist")).filter(|d| d.join("index.html").is_file()));
    cfg.rc_astro = std::env::var_os("ASTRO_RC_ASTRO").map(PathBuf::from);
    match &cfg.ui_dir {
        Some(d) => tracing::info!("serving the UI from {}", d.display()),
        None => tracing::warn!("no UI build found (set ASTRO_UI_DIR, or run `trunk build` in crates/ui)"),
    }
    let state = server::start(cfg)?;
    let app = server::app(state);
    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("binding {addr}"))?;
    tracing::info!("astro-landscape-stacker listening on http://{addr}, data in {}", data_dir.display());
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
