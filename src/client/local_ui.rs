//! The machine's own status page at http://localhost:7979, reachable only from
//! this computer (bound to 127.0.0.1). It shows `state.json` and lets the
//! owner pause, resume and change limits, by writing `config.json` exactly as
//! the commands do.

use super::config::{self, Config, Status, log};
use axum::{Json, Router, http::StatusCode, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value, json};

pub const PORT: u16 = 7979;

pub async fn serve() {
    let app = Router::new()
        .route("/", get(|| async { crate::server::web::page(include_str!("../../web/client.html")) }))
        .route("/farm.css", get(|| async { crate::server::web::versioned("text/css; charset=utf-8", crate::server::web::CSS) }))
        .route("/farm.js", get(|| async { crate::server::web::versioned("text/javascript; charset=utf-8", crate::server::web::FARM_JS) }))
        .route("/logo.png", get(|| async { ([("content-type", "image/png")], include_bytes!("../../web/logo.png").as_slice()) }))
        .route("/favicon.png", get(|| async { ([("content-type", "image/png")], include_bytes!("../../web/favicon.png").as_slice()) }))
        .route("/fonts/montserrat.woff2", get(|| async { ([("content-type", "font/woff2")], include_bytes!("../../web/fonts/montserrat-latin.woff2").as_slice()) }))
        .route("/api/local/status", get(status))
        .route("/api/local/pause", post(pause))
        .route("/api/local/resume", post(resume))
        .route("/api/local/limits", post(limits));
    match tokio::net::TcpListener::bind(("127.0.0.1", PORT)).await {
        Ok(l) => { let _ = axum::serve(l, app).await; }
        Err(e) => log(&format!("Status page not available (port {PORT}: {e})")),
    }
}

async fn status() -> Json<Value> {
    let cfg = Config::load().ok().flatten().unwrap_or_default();
    Json(json!({ "status": Status::load(), "limits": cfg.limits, "paused_until": cfg.paused_until,
                 "name": cfg.name, "server": cfg.server, "log": tail_log(12) }))
}

fn tail_log(n: usize) -> Vec<String> {
    let t = std::fs::read_to_string(config::log_path()).unwrap_or_default();
    let v: Vec<String> = t.lines().map(String::from).collect();
    v[v.len().saturating_sub(n)..].iter().rev().cloned().collect()
}

#[derive(Deserialize)]
struct PauseReq { seconds: Option<i64>, until_tomorrow: Option<bool> }

async fn pause(Json(p): Json<PauseReq>) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = Config::load().ok().flatten().ok_or((StatusCode::CONFLICT, "not joined".into()))?;
    let now = crate::server::db::now();
    let until = if let Some(s) = p.seconds {
        now + s.max(60)
    } else if p.until_tomorrow == Some(true) {
        // Until 08:00 tomorrow: the usual "not today".
        use chrono::TimeZone;
        let d = chrono::Local::now().date_naive().succ_opt().and_then(|d| d.and_hms_opt(8, 0, 0)).unwrap();
        chrono::Local.from_local_datetime(&d).single().map(|t| t.timestamp()).unwrap_or(now + 86400)
    } else {
        i64::MAX
    };
    cfg.paused_until = Some(until);
    cfg.save().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log(&format!("Paused here from the status page{}", if until == i64::MAX { String::new() } else { format!(" until {}", super::worker::fmt_time(until)) }));
    Ok(Json(json!({ "paused_until": until })))
}

async fn resume() -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = Config::load().ok().flatten().ok_or((StatusCode::CONFLICT, "not joined".into()))?;
    cfg.paused_until = None;
    cfg.save().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log("Resumed here from the status page");
    Ok(Json(json!({ "paused_until": null })))
}

#[derive(Deserialize)]
struct LimitsReq { threads: Option<u32>, hours: Option<String>, on_battery: Option<String> }

async fn limits(Json(l): Json<LimitsReq>) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = Config::load().ok().flatten().ok_or((StatusCode::CONFLICT, "not joined".into()))?;
    let total = super::sys::threads_total();
    if let Some(t) = l.threads {
        if t == 0 || t > total { return Err((StatusCode::BAD_REQUEST, format!("threads 1 to {total}"))); }
        cfg.limits.threads = Some(t);
    }
    if let Some(h) = l.hours {
        if config::parse_hours(&h).is_none() { return Err((StatusCode::BAD_REQUEST, "hours: any or HH:MM-HH:MM".into())); }
        cfg.limits.hours = h;
    }
    if let Some(b) = l.on_battery {
        if b != "pause" && b != "run" { return Err((StatusCode::BAD_REQUEST, "on_battery: pause or run".into())); }
        cfg.limits.on_battery = b;
    }
    cfg.save().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log("Limits changed here from the status page");
    Ok(Json(json!({ "limits": cfg.limits })))
}
