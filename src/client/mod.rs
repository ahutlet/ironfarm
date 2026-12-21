//! The client: what runs on every machine that makes data.

pub mod commands;
pub mod config;
pub mod local_ui;
pub mod service;
pub mod sys;
mod worker;

use anyhow::{Context, Result};

/// `ironfarm run`: joins first from IRONFARM_KEY (Docker), then works until stopped.
pub async fn run() -> Result<()> {
    if config::Config::load()?.is_none() {
        if let Ok(key) = std::env::var("IRONFARM_KEY") {
            let server = std::env::var("IRONFARM_SERVER").unwrap_or_else(|_| "https://farm.ironrook.dev".into());
            commands::join(crate::cli::Join { key, server, name: std::env::var("IRONFARM_NAME").ok() }).await?;
        }
    }
    let mut cfg = config::Config::load()?.context("this machine has not joined a farm yet: ironfarm join <key>")?;
    if let Ok(t) = std::env::var("IRONFARM_MAX_THREADS") {
        if let Ok(t) = t.parse::<u32>() {
            cfg.limits.threads = Some(t);
            cfg.save()?;
        }
    }
    tokio::spawn(local_ui::serve());
    worker::Worker::new(cfg)?.run().await
}
