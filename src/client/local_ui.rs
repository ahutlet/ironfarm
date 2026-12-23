//! The machine's own status page at http://localhost:7979, reachable only from
//! this computer (bound to 127.0.0.1). It shows `state.json` and lets the
//! owner pause, resume and change limits, by writing `config.json` exactly as
//! the commands do.

use super::config::{self, Config, Status, log};
use axum::{Json, Router, http::StatusCode, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value, json};

/// 7979, or IRONFARM_UI_PORT.
pub fn port() -> u16 {
    std::env::var("IRONFARM_UI_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(7979)
}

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
        .route("/api/local/limits", post(limits))
        .layer(axum::middleware::from_fn(local_only));
    match tokio::net::TcpListener::bind(("127.0.0.1", port())).await {
        Ok(l) => { let _ = axum::serve(l, app).await; }
        Err(e) => log(&format!("Status page not available (port {}: {e})", port())),
    }
}

/// Answers only requests addressed to this computer by name (localhost,
/// 127.0.0.1, [::1]): a web page elsewhere that points its own domain at
/// 127.0.0.1 ("DNS rebinding") cannot read or change anything here. Changes
/// also need the `X-IronFarm: 1` header, which another site's page cannot add.
async fn local_only(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    let host = req.headers().get(axum::http::header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if is_local_host(host) {
        if req.method() != axum::http::Method::GET && req.headers().get("x-ironfarm").is_none_or(|v| v != "1") {
            return (StatusCode::FORBIDDEN, "missing X-IronFarm header").into_response();
        }
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "IronFarm's status page answers only on this computer: open http://localhost:7979").into_response()
    }
}

fn is_local_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

async fn status() -> Json<Value> {
    let cfg = Config::load().ok().flatten().unwrap_or_default();
    Json(json!({ "status": Status::load(), "limits": cfg.limits, "remote": cfg.limits.remote, "custom_builds": cfg.custom_builds, "paused_until": cfg.paused_until,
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
        if config::parse_hours(&h).is_none() { return Err((StatusCode::BAD_REQUEST, "hours: two different times".into())); }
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

#[cfg(test)]
mod tests {
    #[test]
    fn local_hosts() {
        for h in ["localhost:7979", "127.0.0.1:7979", "[::1]:7979", "localhost", "127.0.0.1:17979"] {
            assert!(super::is_local_host(h), "{h}");
        }
        for h in ["evil.example:7979", "127.0.0.1.evil.example:7979", "", "localhost.evil:7979", "192.168.0.40:7979"] {
            assert!(!super::is_local_host(h), "{h}");
        }
    }
}
