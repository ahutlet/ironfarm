//! The client: what runs on every machine that makes data.

pub mod commands;
pub mod config;
mod engine;
pub mod local_ui;
mod runs;
pub mod service;
pub mod sys;
pub mod update;
pub mod worker;

use anyhow::{Context, Result};

/// `ironfarm run`: joins first from IRONFARM_KEY (Docker), then works until stopped.
pub async fn run() -> Result<()> {
    // Also when the key given is another than the one it joined with.
    if let Ok(key) = std::env::var("IRONFARM_KEY")
        && !key.trim().is_empty()
        && config::Config::load()?.is_none_or(|c| c.key != key.trim()) {
            let server = std::env::var("IRONFARM_SERVER").unwrap_or_else(|_| "https://farm.ironrook.dev".into());
            commands::join(crate::cli::Join { key, server, name: std::env::var("IRONFARM_NAME").ok(), remote_limits: false }).await?;
        }
    let mut cfg = config::Config::load()?.context("this machine has not joined a farm yet: ironfarm join <key>")?;
    if let Ok(r) = std::env::var("IRONFARM_REMOTE_LIMITS") {
        cfg.limits.remote = matches!(r.trim(), "1" | "allow" | "yes" | "true");
        cfg.save()?;
    }
    // (Not over a change from the farm's owner, where that is allowed.)
    if !(cfg.limits.remote && cfg.limits_id > 0)
        && let Ok(t) = std::env::var("IRONFARM_MAX_THREADS")
        && let Ok(t) = t.parse::<u32>() {
            cfg.limits.threads = Some(t.clamp(1, sys::threads_total()));
            cfg.save()?;
        }
    let worker = worker::Worker::new(cfg)?;
    tokio::spawn(local_ui::serve());
    worker.run().await
}
