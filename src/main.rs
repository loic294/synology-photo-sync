use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    pub hash: String,
}

mod api;
mod engine;
mod files;
mod handover;
mod index;
mod network;
mod progress;
mod store;
#[cfg(test)]
mod tests;
mod thumbnail;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use store::*;
use tracing::{info, warn};

fn uid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().with_context(|| format!("Missing {k}"))
}

fn install_tls_provider() -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider already set"))
}

#[tokio::main]
async fn main() -> Result<()> {
    install_tls_provider()?;
    let data = PathBuf::from(std::env::var("TWINSYNC_DATA")?);
    ensure!(data.is_absolute(), "Data directory must be absolute");
    unsafe {
        libc::umask(0o077);
    }
    std::fs::create_dir_all(data.join("logs"))?;
    let log = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("sync")
        .max_log_files(7)
        .build(data.join("logs"))?;
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log)
        .init();
    let app = App::open(data)?;
    let port = app.config()?.port;
    let tls = network::tls(&app).await?;
    std::fs::write(app.data.join("port"), port.to_string())?;
    handover::start(app.clone());
    engine::start(app.clone());
    network::start(app.clone());
    info!(port, "Starting TwinSync");
    let peer = axum_server::bind_rustls(std::net::SocketAddr::from(([0, 0, 0, 0], port)), tls)
        .serve(
            api::router(app.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        );
    if let Some(path) = std::env::var_os("TWINSYNC_UI_SOCKET") {
        tokio::select! {
            result=peer=>result?,
            result=api::serve_desktop(app,path.into())=>result?,
        }
    } else {
        peer.await?;
    }
    Ok(())
}
