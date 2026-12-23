//! `/api/admin/...`: what the dashboard and `ironfarm admin` use. Every route
//! needs the admin key.

use super::{ApiError, Shared, bad, db};
use crate::proto::{self, Hello, WantedLimits};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

/// A machine is quiet when it says it works but sent nothing for this long,
/// offline when it has not said hello for this long.
pub const QUIET_SECS: i64 = 30 * 60;
pub const OFFLINE_SECS: i64 = 10 * 60;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/status", get(status))
        .route("/machines", get(machines))
        .route("/machines/{id}/limits", post(machine_limits))
        .route("/machines/{id}/{action}", post(machine_action))
        .route("/runs", get(runs).post(new_run))
        .route("/runs/{name}/{action}", post(run_action))
        .route("/keys", get(keys).post(new_key))
        .route("/keys/{name}/revoke", post(revoke_key))
        .route("/keys/{name}/delete", post(delete_key))
        .route("/files", get(files).post(add_file))
        .route("/github", get(github))
        .route("/backups", get(backups))
        .route("/backups/run", post(backup_now))
        .route("/data", get(data))
        .route("/data/free", post(data_free))
        .route("/data/delete", post(data_delete))
        .route("/files/{sha}/drop", post(drop_file))
        .route("/rate", get(rate))
        .route("/events", get(events))
        .route("/users", get(super::auth::users).post(super::auth::add_user))
        .route("/users/{name}/password", post(super::auth::set_password))
        .route("/users/{name}/remove", post(super::auth::remove_user))
        .merge(super::push::routes())
}

fn admin(app: &super::App, h: &HeaderMap) -> Result<(), ApiError> {
    super::auth::check(app, h).map(|_| ())
}

/// Each machine with its derived status, rate over the last hour and today's positions.
fn machine_list(c: &rusqlite::Connection) -> Result<Vec<Value>, ApiError> {
    let now = db::now();
    let midnight = {
        use chrono::{Local, TimeZone};
        let d = Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
        Local.from_local_datetime(&d).single().map(|t| t.timestamp()).unwrap_or(now - 86400)
    };
    let mut st = c.prepare(
        "SELECT m.id, m.name, k.name, m.hello, m.first_seen, m.last_seen, m.last_upload, m.paused, m.wanted IS NOT NULL,
           (SELECT COALESCE(SUM(positions), 0) FROM uploads u WHERE u.machine_id = m.id AND u.at > ?1),
           (SELECT COALESCE(SUM(positions), 0) FROM uploads u WHERE u.machine_id = m.id AND u.at > ?2)
         FROM machines m JOIN keys k ON k.id = m.key_id WHERE k.revoked IS NULL ORDER BY m.name",
    )?;
    let rows = st.query_map(params![now - 3600, midnight], |r| {
        Ok((
            r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?, r.get::<_, i64>(5)?, r.get::<_, Option<i64>>(6)?, r.get::<_, bool>(7)?,
            r.get::<_, bool>(8)?, r.get::<_, i64>(9)?, r.get::<_, i64>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, name, key, hello, first, last, last_up, paused, changing, hour, today) = row?;
        let h: Hello = serde_json::from_str(&hello).unwrap_or_default();
        let status = if now - last > OFFLINE_SECS {
            "offline"
        } else if paused {
            "paused"
        } else if !h.state.working {
            "idle"
        } else if last_up.map_or(now - first > QUIET_SECS, |t| now - t > QUIET_SECS) {
            "quiet"
        } else {
            "working"
        };
        out.push(json!({
            "id": id, "name": name, "key": key, "status": status, "why_idle": h.state.why_idle, "problem": h.state.problem,
            "os": h.os, "arch": h.arch, "cpu": h.cpu, "threads_total": h.threads_total,
            "threads": h.state.threads, "limits": h.limits, "version": h.version,
            "build": proto::platforms(&h.os, &h.arch, &h.flags).first().cloned(),
            "last_seen": last, "last_upload": last_up, "positions_last_hour": hour, "positions_today": today,
            "paused_by_owner": paused, "limits_changing": changing,
        }));
    }
    Ok(out)
}

async fn status(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let list = machine_list(&c)?;
    let count = |s: &str| list.iter().filter(|m| m["status"] == s).count();
    let hour: i64 = list.iter().map(|m| m["positions_last_hour"].as_i64().unwrap_or(0)).sum();
    let today: i64 = list.iter().map(|m| m["positions_today"].as_i64().unwrap_or(0)).sum();
    let run = db::active_run(&c).map(|r| {
        let (pos, games): (i64, i64) = c
            .query_row("SELECT COALESCE(SUM(positions), 0), COALESCE(SUM(games), 0) FROM sent WHERE run_id = ?1", [r.id], |x| Ok((x.get(0)?, x.get(1)?)))
            .unwrap_or((0, 0));
        let net: Option<String> = c.query_row("SELECT name FROM files WHERE sha256 = ?1", [&r.net_sha], |x| x.get(0)).optional().ok().flatten();
        json!({ "name": r.name, "state": r.state, "positions": pos, "games": games, "nodes": r.nodes, "engine": r.engine_version, "net": net, "options": r.options })
    });
    let disk = disk_usage(&app.cfg.data_dir);
    Ok(Json(json!({
        "positions_last_hour": hour, "positions_today": today,
        "machines": { "total": list.len(), "working": count("working"), "idle": count("idle") + count("paused"),
                      "quiet": count("quiet"), "offline": count("offline") },
        "run": run, "disk": disk, "version": env!("CARGO_PKG_VERSION"),
    })))
}

/// Used and total bytes of the disk holding the data folder (Unix `df`; None elsewhere).
pub fn disk_usage(dir: &std::path::Path) -> Option<Value> {
    let out = std::process::Command::new("df").arg("-Pk").arg(dir).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let f: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
    let total = f.get(1)?.parse::<u64>().ok()? * 1024;
    let used = f.get(2)?.parse::<u64>().ok()? * 1024;
    Some(json!({ "used": used, "total": total }))
}

async fn machines(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    Ok(Json(Value::Array(machine_list(&app.db.lock().unwrap())?)))
}

async fn machine_action(State(app): State<Shared>, h: HeaderMap, Path((id, action)): Path<(i64, String)>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let paused = match action.as_str() { "pause" => true, "resume" => false, _ => return Err(bad("pause or resume")) };
    let c = app.db.lock().unwrap();
    let n = c.execute("UPDATE machines SET paused = ?1 WHERE id = ?2", params![paused, id])?;
    if n == 0 { return Err(ApiError(StatusCode::NOT_FOUND, "no such machine".into())); }
    Ok(Json(json!({ "id": id, "paused": paused })))
}

/// Asks a machine to change its limits: only one whose own settings allow it.
/// It takes them over at its next contact, and checks both again itself.
async fn machine_limits(State(app): State<Shared>, h: HeaderMap, Path(id): Path<i64>, Json(mut w): Json<WantedLimits>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let (name, hello, waiting): (String, String, Option<String>) = c
        .query_row("SELECT name, hello, wanted FROM machines WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "no such machine".into()))?;
    let m: Hello = serde_json::from_str(&hello).unwrap_or_default();
    if !m.limits.remote {
        return Err(bad(format!("{name} does not allow this. On that machine (IronFarm 1.1.2 or newer): ironfarm limit --remote allow")));
    }
    w.check(m.threads_total).map_err(bad)?;
    if (&w.threads, &w.hours, &w.on_battery) == (&None, &None, &None) {
        return Err(bad("nothing to change"));
    }
    // One change may still be on its way: what this one leaves out stays in it.
    let before = waiting.and_then(|x| serde_json::from_str::<WantedLimits>(&x).ok()).unwrap_or_default();
    w = WantedLimits {
        id: db::now().max(before.id + 1).max(m.limits_id + 1),
        threads: w.threads.or(before.threads), hours: w.hours.or(before.hours), on_battery: w.on_battery.or(before.on_battery),
    };
    c.execute("UPDATE machines SET wanted = ?1 WHERE id = ?2", params![serde_json::to_string(&w).unwrap_or_default(), id])?;
    let what: Vec<String> = [w.threads.map(|t| format!("{t} threads")), w.hours.clone().map(|h| format!("hours {h}")), w.on_battery.clone().map(|b| format!("on battery {b}"))]
        .into_iter().flatten().collect();
    db::event(&c, "info", &format!("new limits for {name}: {}", what.join(", ")));
    Ok(Json(json!({ "machine": name, "limits": w })))
}

async fn runs(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare(
        "SELECT r.name, r.state, r.created, r.ended, r.nodes, r.options, r.engine_version, f.name, r.note,
           COALESCE(SUM(s.positions), 0), COALESCE(SUM(s.games), 0), COUNT(s.machine_id), COALESCE(SUM(s.bytes), 0), COALESCE(SUM(s.backed_up), 0)
         FROM runs r JOIN files f ON f.sha256 = r.net_sha LEFT JOIN sent s ON s.run_id = r.id GROUP BY r.id ORDER BY r.id DESC",
    )?;
    let rows = st.query_map([], |r| {
        Ok(json!({
            "name": r.get::<_, String>(0)?, "state": r.get::<_, String>(1)?, "created": r.get::<_, i64>(2)?,
            "ended": r.get::<_, Option<i64>>(3)?, "nodes": r.get::<_, i64>(4)?, "options": r.get::<_, String>(5)?,
            "engine": r.get::<_, String>(6)?, "net": r.get::<_, String>(7)?, "note": r.get::<_, Option<String>>(8)?, "positions": r.get::<_, i64>(9)?,
            "games": r.get::<_, i64>(10)?, "machines": r.get::<_, i64>(11)?, "bytes": r.get::<_, i64>(12)?,
            "backed_up_bytes": r.get::<_, i64>(13)?,
        }))
    })?;
    Ok(Json(Value::Array(rows.collect::<Result<_, _>>()?)))
}

#[derive(Deserialize)]
struct NewRun {
    name: String,
    /// A net on IronRook's `nets` release (e.g. TF16-1024), or an uploaded net's name or checksum.
    net: String,
    /// An IronRook release tag (e.g. v1.2.2), or the version of uploaded builds.
    engine: String,
    /// The bench node count; measured by the farm when left out.
    bench: Option<u64>,
    #[serde(default = "five_thousand")]
    nodes: u32,
    #[serde(default)]
    options: String,
}
fn five_thousand() -> u32 { 5000 }

fn upsert_file(c: &rusqlite::Connection, kind: &str, name: &str, platform: Option<&str>, version: Option<&str>, a: &super::github::Asset) -> rusqlite::Result<usize> {
    c.execute(
        "INSERT INTO files (sha256, kind, name, platform, version, bytes, added, url) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (sha256) DO UPDATE SET url = ?8",
        params![a.sha256, kind, name, platform, version, a.bytes as i64, db::now(), a.url],
    )
}

/// Starts a run: the engine builds and the net come from IronRook's GitHub
/// releases (uploaded files still work for experiments). The run is
/// "preparing" while the farm downloads them and measures the bench; then it
/// becomes the active run and the machines switch to it.
async fn new_run(State(app): State<Shared>, h: HeaderMap, Json(r): Json<NewRun>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    if r.name.is_empty() || !r.name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(bad("run names use letters, digits, '-' and '_'"));
    }
    proto::check_options(&r.options).map_err(bad)?;
    // Look the net and the builds up on GitHub first (two quick requests).
    let gh_net = super::github::nets().await.ok().and_then(|v| v.into_iter().find(|a| a.name == r.net || a.sha256 == r.net));
    let gh_builds = super::github::builds(&r.engine).await.ok();
    let net_sha = {
        let c = app.db.lock().unwrap();
        let net_sha = match &gh_net {
            Some(a) => { upsert_file(&c, "net", &a.name, None, None, a)?; a.sha256.clone() }
            None => c
                .query_row("SELECT sha256 FROM files WHERE kind = 'net' AND (sha256 = ?1 OR name = ?1) ORDER BY added DESC LIMIT 1", [&r.net], |x| x.get(0))
                .optional()?
                .ok_or_else(|| bad(format!("no net called {} on IronRook's nets release (or uploaded)", r.net)))?,
        };
        match &gh_builds {
            Some(builds) => for (plat, a) in builds { upsert_file(&c, "engine", "ironrook", Some(plat), Some(&r.engine), a)?; },
            None => {
                let n: i64 = c.query_row("SELECT COUNT(*) FROM files WHERE kind = 'engine' AND version = ?1", [&r.engine], |x| x.get(0))?;
                if n == 0 { return Err(bad(format!("no IronRook release {} with builds on GitHub (or uploaded)", r.engine))); }
            }
        }
        // A run that never started leaves its name free.
        c.execute("DELETE FROM runs WHERE name = ?1 AND state = 'failed' AND NOT EXISTS (SELECT 1 FROM sent WHERE run_id = runs.id)", [&r.name])?;
        c.execute(
            "INSERT INTO runs (name, net_sha, engine_version, bench, nodes, options, state, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'preparing', ?7)",
            params![r.name, net_sha, r.engine, r.bench.unwrap_or(0) as i64, r.nodes, r.options, db::now()],
        )
        .map_err(|e| if e.to_string().contains("UNIQUE") { bad(format!("a run called {} exists", r.name)) } else { e.into() })?;
        db::event(&c, "info", &format!("run {} preparing: IronRook {}, net {}", r.name, r.engine, r.net));
        net_sha
    };
    tokio::spawn(prepare(app.clone(), r.name.clone(), r.engine.clone(), net_sha, r.bench));
    Ok(Json(json!({ "name": r.name, "state": "preparing" })))
}

/// Downloads the net and a build this server can run, measures the bench
/// (unless given), then makes the run active.
async fn prepare(app: Shared, name: String, engine: String, net_sha: String, bench: Option<u64>) {
    let result: anyhow::Result<u64> = async {
        let dir = app.cfg.data_dir.join("files");
        let flags = crate::client::sys::flags();
        let plats = proto::platforms(crate::client::sys::os(), crate::client::sys::arch(), &flags);
        let (net_url, build) = {
            let c = app.db.lock().unwrap();
            let net_url: Option<String> = c.query_row("SELECT url FROM files WHERE sha256 = ?1", [&net_sha], |x| x.get(0))?;
            let build = plats.iter().find_map(|p| {
                c.query_row("SELECT sha256, url FROM files WHERE kind = 'engine' AND version = ?1 AND platform = ?2", params![engine, p],
                    |x| Ok((x.get::<_, String>(0)?, x.get::<_, Option<String>>(1)?))).optional().ok().flatten()
            });
            (net_url, build)
        };
        let net = match net_url { Some(u) => super::github::download(&u, &net_sha, &dir).await?, None => dir.join(&net_sha) };
        let Some((sha, url)) = build else {
            return bench.ok_or_else(|| anyhow::anyhow!("no build of IronRook {engine} runs on this server to measure the bench; give --bench"));
        };
        let exe = match url { Some(u) => super::github::download(&u, &sha, &dir).await?, None => dir.join(&sha) };
        let out = tokio::time::timeout(std::time::Duration::from_secs(600),
            tokio::process::Command::new(&exe).arg("bench").arg(format!("EvalFile={}", net.display())).output()).await??;
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        let measured: u64 = text.lines().rev().find_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            w.windows(2).find(|p| p[1] == "nodes").and_then(|p| p[0].parse().ok())
        }).ok_or_else(|| anyhow::anyhow!("bench printed no node count"))?;
        if let Some(b) = bench && b != measured { anyhow::bail!("bench is {measured} here, not {b}"); }
        Ok(measured)
    }.await;
    match result {
        Ok(b) => {
            {
                let c = app.db.lock().unwrap();
                let now = db::now();
                let _ = c.execute("UPDATE runs SET state = 'ended', ended = ?1 WHERE state IN ('active', 'paused')", [now]);
                let _ = c.execute("UPDATE runs SET state = 'active', bench = ?1 WHERE name = ?2", params![b as i64, name]);
                db::event(&c, "info", &format!("run {name} started (bench {b})"));
            }
            keep_builds(&app, &engine).await;
        }
        Err(e) => {
            let c = app.db.lock().unwrap();
            let _ = c.execute("UPDATE runs SET state = 'failed', note = ?1 WHERE name = ?2", params![format!("{e:#}"), name]);
            db::event(&c, "warning", &format!("run {name} could not start: {e:#}"));
        }
    }
}

/// Keeps a copy of the run's builds for the kinds of machines the farm has, to
/// serve them when a machine cannot reach GitHub.
async fn keep_builds(app: &Shared, engine: &str) {
    let wanted: Vec<(String, String)> = {
        let c = app.db.lock().unwrap();
        let list = machine_list(&c).unwrap_or_default();
        let plats: std::collections::BTreeSet<String> = list.iter().filter_map(|m| m["build"].as_str().map(String::from)).collect();
        plats.iter().filter_map(|p| c.query_row("SELECT url, sha256 FROM files WHERE kind = 'engine' AND version = ?1 AND platform = ?2 AND url IS NOT NULL",
            params![engine, p], |x| Ok((x.get(0)?, x.get(1)?))).optional().ok().flatten()).collect()
    };
    let dir = app.cfg.data_dir.join("files");
    for (url, sha) in wanted {
        if let Err(e) = super::github::download(&url, &sha, &dir).await {
            db::event(&app.db.lock().unwrap(), "warning", &format!("could not keep a copy of an IronRook {engine} build: {e:#}"));
        }
    }
}

/// At start: takes up runs that were being prepared when the server stopped.
pub async fn resume_preparing(app: Shared) {
    let runs: Vec<(String, String, String, i64)> = app.db.lock().unwrap()
        .prepare("SELECT name, engine_version, net_sha, bench FROM runs WHERE state = 'preparing' ORDER BY id")
        .and_then(|mut st| st.query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))?.collect())
        .unwrap_or_default();
    for (name, engine, net, bench) in runs {
        prepare(app.clone(), name, engine, net, (bench > 0).then_some(bench as u64)).await;
    }
}

/// IronRook's releases with builds, and its nets, for the new-run form.
async fn github(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let releases = super::github::releases().await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    let nets = super::github::nets().await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok(Json(json!({
        "releases": releases.iter().map(|(t, p)| json!({ "tag": t, "platforms": p })).collect::<Vec<_>>(),
        "nets": nets.iter().map(|a| json!({ "name": a.name, "bytes": a.bytes, "sha256": a.sha256 })).collect::<Vec<_>>(),
    })))
}

async fn run_action(State(app): State<Shared>, h: HeaderMap, Path((name, action)): Path<(String, String)>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let (from, to) = match action.as_str() {
        "pause" => ("active", "paused"),
        "resume" => ("paused", "active"),
        _ => return Err(bad("pause or resume")),
    };
    let c = app.db.lock().unwrap();
    let n = c.execute("UPDATE runs SET state = ?1 WHERE name = ?2 AND state = ?3", params![to, name, from])?;
    if n == 0 { return Err(bad(format!("{name} is not {from}"))); }
    db::event(&c, "info", &format!("run {name} {to}"));
    Ok(Json(json!({ "name": name, "state": to })))
}

async fn keys(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare(
        "SELECT k.name, k.created, k.revoked, k.may_test, GROUP_CONCAT(m.name, ', '), MAX(m.last_seen)
         FROM keys k LEFT JOIN machines m ON m.key_id = k.id GROUP BY k.id ORDER BY k.created DESC",
    )?;
    let rows = st.query_map([], |r| {
        Ok(json!({ "name": r.get::<_, String>(0)?, "created": r.get::<_, i64>(1)?, "revoked": r.get::<_, Option<i64>>(2)?,
                   "may_test": r.get::<_, bool>(3)?, "machines": r.get::<_, Option<String>>(4)?, "last_seen": r.get::<_, Option<i64>>(5)? }))
    })?;
    Ok(Json(Value::Array(rows.collect::<Result<_, _>>()?)))
}

#[derive(Deserialize)]
struct NewKey { name: String, #[serde(default)] tests: bool }

async fn new_key(State(app): State<Shared>, h: HeaderMap, Json(k): Json<NewKey>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    if k.name.is_empty() || k.name.len() > 64 {
        return Err(bad("give the key a name (64 characters at most)"));
    }
    let key = proto::new_key("if_");
    let c = app.db.lock().unwrap();
    c.execute(
        "INSERT INTO keys (name, hash, created, may_test) VALUES (?1, ?2, ?3, ?4)",
        params![k.name, proto::key_hash(&key), db::now(), k.tests],
    )
    .map_err(|e| if e.to_string().contains("UNIQUE") { bad(format!("a key called {} exists", k.name)) } else { e.into() })?;
    db::event(&c, "info", &format!("key {} made", k.name));
    let url = &app.cfg.public_url;
    Ok(Json(json!({
        "name": k.name, "key": key,
        "install": {
            "linux": format!("curl -fsSL {url}/install.sh | sh -s -- join {key}"),
            "macos": format!("curl -fsSL {url}/install.sh | sh -s -- join {key}"),
            "windows": format!("irm {url}/install.ps1 | iex; ironfarm join {key} --server {url}; ironfarm service install"),
            "docker": format!("docker run -d --name ironfarm --restart unless-stopped --stop-timeout 300 -e IRONFARM_KEY={key} -e IRONFARM_SERVER={url} -v ironfarm:/data ghcr.io/ahutlet/ironfarm:1"),
        }
    })))
}

async fn revoke_key(State(app): State<Shared>, h: HeaderMap, Path(name): Path<String>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let n = c.execute("UPDATE keys SET revoked = ?1 WHERE name = ?2 AND revoked IS NULL", params![db::now(), name])?;
    if n == 0 { return Err(bad(format!("no active key called {name}"))); }
    db::event(&c, "info", &format!("key {name} revoked"));
    Ok(Json(json!({ "name": name, "revoked": true })))
}

/// Takes a revoked key off the list, which also frees its name. One that a
/// machine has used stays: the machine, and through it its games, point to it.
async fn delete_key(State(app): State<Shared>, h: HeaderMap, Path(name): Path<String>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let n = c.execute(
        "DELETE FROM keys WHERE name = ?1 AND revoked IS NOT NULL AND id NOT IN (SELECT key_id FROM machines)", [&name])?;
    if n == 0 {
        let found = c.query_row("SELECT revoked IS NULL FROM keys WHERE name = ?1", [&name], |r| r.get::<_, bool>(0)).optional()?;
        return Err(bad(match found {
            None => format!("no key called {name}"),
            Some(true) => format!("{name} is active: revoke it first"),
            Some(false) => format!("{name} was used by a machine, whose games stay on record: it cannot be deleted"),
        }));
    }
    db::event(&c, "info", &format!("key {name} deleted"));
    Ok(Json(json!({ "name": name, "deleted": true })))
}

async fn files(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare("SELECT sha256, kind, name, platform, version, bytes, added FROM files ORDER BY added DESC")?;
    let rows = st.query_map([], |r| {
        Ok(json!({ "sha256": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                   "platform": r.get::<_, Option<String>>(3)?, "version": r.get::<_, Option<String>>(4)?,
                   "bytes": r.get::<_, i64>(5)?, "added": r.get::<_, i64>(6)? }))
    })?;
    Ok(Json(Value::Array(rows.collect::<Result<_, _>>()?)))
}

#[derive(Deserialize)]
struct AddFile { kind: String, name: String, platform: Option<String>, version: Option<String> }

/// The largest file that can be uploaded.
const FILE_MAX: u64 = 1 << 30;

/// Takes a build or net of the owner's own, written to disk as it arrives.
async fn add_file(State(app): State<Shared>, h: HeaderMap, Query(q): Query<AddFile>, body: Body) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    match q.kind.as_str() {
        "net" => {}
        "engine" if q.platform.is_some() && q.version.is_some() => {}
        "engine" => return Err(bad("an engine needs --platform and --version")),
        _ => return Err(bad("kind is net or engine")),
    }
    let dir = app.cfg.data_dir.join("files");
    let tmp = dir.join(format!("upload-{:016x}.part", rand::random::<u64>()));
    let r = receive(body, &tmp).await;
    let (sha, bytes) = match r {
        Ok(x) => x,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
    }
    tokio::fs::rename(&tmp, dir.join(&sha)).await?;
    let c = app.db.lock().unwrap();
    // A file known from GitHub keeps its record (runs refer to it).
    c.execute(
        "INSERT INTO files (sha256, kind, name, platform, version, bytes, added) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (sha256) DO UPDATE SET kind = ?2, name = ?3, platform = ?4, version = ?5, added = ?7",
        params![sha, q.kind, q.name, q.platform, q.version, bytes as i64, db::now()],
    )?;
    Ok(Json(json!({ "sha256": sha, "bytes": bytes })))
}

/// Writes a request's body to a file: its SHA-256 and size.
async fn receive(body: Body, to: &std::path::Path) -> Result<(String, u64), ApiError> {
    use futures_core::Stream;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::File::create(to).await?;
    let (mut sum, mut n) = (Sha256::new(), 0u64);
    let mut stream = std::pin::pin!(body.into_data_stream());
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        let chunk = chunk.map_err(|e| bad(format!("the upload was cut off: {e}")))?;
        n += chunk.len() as u64;
        if n > FILE_MAX {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "files can be up to 1 GB".into()));
        }
        sum.update(&chunk);
        f.write_all(&chunk).await?;
    }
    f.sync_all().await?;
    Ok((hex::encode(sum.finalize()), n))
}

#[derive(Deserialize)]
struct RateQ { hours: Option<i64> }

/// Positions received per hour over the last `hours` hours (168 by default).
async fn rate(State(app): State<Shared>, h: HeaderMap, Query(q): Query<RateQ>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let hours = q.hours.unwrap_or(168).clamp(1, 24 * 90);
    let now = db::now();
    // Complete hours only: the hour in progress would show as a drop.
    let start = (now / 3600 - hours) * 3600;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare("SELECT at / 3600, SUM(positions) FROM uploads WHERE at >= ?1 AND at < ?2 GROUP BY at / 3600")?;
    let mut by_hour = std::collections::HashMap::new();
    for row in st.query_map([start, now / 3600 * 3600], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        let (hr, p) = row?;
        by_hour.insert(hr, p);
    }
    let series: Vec<Value> = (0..hours).map(|i| {
        let hr = start / 3600 + i;
        json!({ "t": hr * 3600, "positions": by_hour.get(&hr).copied().unwrap_or(0) })
    }).collect();
    Ok(Json(Value::Array(series)))
}

async fn events(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare("SELECT at, level, text FROM events ORDER BY id DESC LIMIT 100")?;
    let rows = st.query_map([], |r| Ok(json!({ "at": r.get::<_, i64>(0)?, "level": r.get::<_, String>(1)?, "text": r.get::<_, String>(2)? })))?;
    Ok(Json(Value::Array(rows.collect::<Result<_, _>>()?)))
}

/// The machine list with derived statuses, for the notification watcher.
pub fn machine_list_pub(c: &rusqlite::Connection) -> Result<Vec<Value>, ApiError> {
    machine_list(c)
}

// ---------- backups and the data manager

fn hf_ready(app: &super::App) -> bool {
    app.cfg.hf_repo.is_some() && std::env::var("HF_TOKEN").map(|t| !t.is_empty()).unwrap_or(false)
}

async fn backups(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let (waiting, verified, lost): (i64, i64, i64) =
        c.query_row("SELECT COALESCE(SUM(bytes - backed_up), 0), COALESCE(SUM(backed_up - base), 0), COALESCE(SUM(lost), 0) FROM sent", [], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?;
    let mut st = c.prepare("SELECT at, reason, ok, summary FROM backup_runs ORDER BY at DESC LIMIT 14")?;
    let runs: Vec<Value> = st.query_map([], |x| Ok(json!({ "at": x.get::<_, i64>(0)?, "reason": x.get::<_, String>(1)?, "ok": x.get::<_, bool>(2)?, "summary": x.get::<_, String>(3)? })))?
        .collect::<Result<_, _>>()?;
    let mut st = c.prepare("SELECT at, path, bytes, zst_bytes, positions, ok FROM backups ORDER BY id DESC LIMIT 40")?;
    let parts: Vec<Value> = st.query_map([], |x| Ok(json!({ "at": x.get::<_, i64>(0)?, "path": x.get::<_, String>(1)?, "bytes": x.get::<_, i64>(2)?,
        "zst_bytes": x.get::<_, Option<i64>>(3)?, "positions": x.get::<_, Option<i64>>(4)?, "ok": x.get::<_, bool>(5)? })))?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({
        "repo": app.cfg.hf_repo, "ready": hf_ready(&app), "token": std::env::var("HF_TOKEN").map(|t| !t.is_empty()).unwrap_or(false),
        "time": app.cfg.backup_time, "min_bytes": app.cfg.backup_min_bytes, "free_at_percent": app.cfg.free_at_percent,
        "running": super::backup::busy(), "waiting": waiting, "verified_on_disk": verified, "lost": lost,
        "runs": runs, "parts": parts, "disk": disk_usage(&app.cfg.data_dir),
    })))
}

async fn backup_now(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    if !hf_ready(&app) {
        return Err(bad("backups are not set up: hf_repo in ironfarm.toml and HF_TOKEN in the environment"));
    }
    if super::backup::busy() {
        return Err(bad("a backup is already running"));
    }
    let app2 = app.clone();
    tokio::spawn(async move { let _ = super::backup::run(app2, "by hand").await; });
    Ok(Json(json!({ "started": true })))
}

/// Every machine's file for every run, with what is on disk, verified on
/// Hugging Face and only here; and the cached builds and nets.
async fn data(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare(
        "SELECT r.name, r.state, s.machine_id, m.name, s.bytes, s.base, s.backed_up, s.parts, s.hf_index, s.lost, s.games, s.positions, m.last_upload
         FROM sent s JOIN runs r ON r.id = s.run_id JOIN machines m ON m.id = s.machine_id ORDER BY r.created DESC, m.name",
    )?;
    let files: Vec<Value> = st.query_map([], |x| {
        let run: String = x.get(0)?;
        let mid: i64 = x.get(2)?;
        let (bytes, base, backed_up): (i64, i64, i64) = (x.get(4)?, x.get(5)?, x.get(6)?);
        let on_disk = std::fs::metadata(super::backup::file_of(&app, &run, mid)).map(|m| m.len() as i64).unwrap_or(0);
        let g = super::backup::generation(&run);
        Ok(json!({
            "run": run, "run_state": x.get::<_, String>(1)?, "machine_id": mid, "machine": x.get::<_, String>(3)?,
            "bytes": bytes, "on_disk": on_disk, "freed": base, "verified": backed_up - base, "only_here": bytes - backed_up,
            "parts": x.get::<_, i64>(7)?, "hf_prefix": x.get::<_, Option<i64>>(8)?.map(|i| format!("{g}/{g}-f{i:02}")),
            "lost": x.get::<_, i64>(9)?, "games": x.get::<_, i64>(10)?, "positions": x.get::<_, i64>(11)?, "last_upload": x.get::<_, Option<i64>>(12)?,
        }))
    })?.collect::<Result<_, _>>()?;
    let mut st = c.prepare(
        "SELECT f.sha256, f.kind, f.name, f.platform, f.version, f.bytes, f.url,
                EXISTS (SELECT 1 FROM runs r WHERE r.state IN ('active', 'paused', 'preparing') AND (r.net_sha = f.sha256 OR (f.kind = 'engine' AND r.engine_version = f.version)))
         FROM files f ORDER BY f.added DESC",
    )?;
    let dir = app.cfg.data_dir.join("files");
    let cached: Vec<Value> = st.query_map([], |x| {
        let sha: String = x.get(0)?;
        Ok(json!({ "sha256": sha.clone(), "kind": x.get::<_, String>(1)?, "name": x.get::<_, String>(2)?, "platform": x.get::<_, Option<String>>(3)?,
            "version": x.get::<_, Option<String>>(4)?, "bytes": x.get::<_, i64>(5)?, "github": x.get::<_, Option<String>>(6)?.is_some(),
            "in_use": x.get::<_, bool>(7)?, "on_disk": dir.join(&sha).exists() }))
    })?.collect::<Result<_, _>>()?;
    Ok(Json(json!({ "files": files, "cached": cached, "disk": disk_usage(&app.cfg.data_dir), "backup_running": super::backup::busy() })))
}

#[derive(Deserialize)]
struct DataRef {
    run: String,
    machine_id: i64,
    #[serde(default)]
    confirm: String,
}

fn data_target(app: &super::App, r: &DataRef) -> Result<i64, ApiError> {
    if super::backup::busy() {
        return Err(bad("a backup is running; try again when it has finished"));
    }
    let c = app.db.lock().unwrap();
    let run_id = db::run_id(&c, &r.run).ok_or_else(|| bad(format!("no run named {}", r.run)))?;
    let n: i64 = c.query_row("SELECT COUNT(*) FROM sent WHERE run_id = ?1 AND machine_id = ?2", params![run_id, r.machine_id], |x| x.get(0))?;
    if n == 0 {
        return Err(bad("that machine sent nothing for this run"));
    }
    Ok(run_id)
}

/// Frees the part of a file already verified on Hugging Face.
async fn data_free(State(app): State<Shared>, h: HeaderMap, Json(r): Json<DataRef>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let run_id = data_target(&app, &r)?;
    let app2 = app.clone();
    let freed = tokio::task::spawn_blocking(move || super::backup::free_verified(&app2, run_id, &r.run, r.machine_id))
        .await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(json!({ "freed": freed })))
}

/// Deletes a machine's whole file for a run. When part of it is not on
/// Hugging Face, `confirm` must be the run's name.
async fn data_delete(State(app): State<Shared>, h: HeaderMap, Json(r): Json<DataRef>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    let run_id = data_target(&app, &r)?;
    let only_here: i64 = app.db.lock().unwrap()
        .query_row("SELECT bytes - backed_up FROM sent WHERE run_id = ?1 AND machine_id = ?2", params![run_id, r.machine_id], |x| x.get(0))?;
    if only_here > 0 && r.confirm != r.run {
        return Err(bad(format!("{:.1} MB of this file is not on Hugging Face; type the run's name to delete it anyway", only_here as f64 / 1e6)));
    }
    let app2 = app.clone();
    let (deleted, lost) = tokio::task::spawn_blocking(move || super::backup::delete_file(&app2, run_id, &r.run, r.machine_id))
        .await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(json!({ "deleted": deleted, "lost": lost })))
}

#[derive(Deserialize, Default)]
struct Confirm {
    #[serde(default)]
    confirm: String,
}

/// Removes the farm's copy of a build or net. A GitHub file comes back by
/// itself when needed; an uploaded one needs its name typed, and one in use
/// by the current run cannot be removed.
async fn drop_file(State(app): State<Shared>, h: HeaderMap, Path(sha): Path<String>, Json(b): Json<Confirm>) -> Result<Json<Value>, ApiError> {
    admin(&app, &h)?;
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad("not a file id"));
    }
    let (name, url, in_use): (String, Option<String>, bool) = app.db.lock().unwrap().query_row(
        "SELECT f.name, f.url, EXISTS (SELECT 1 FROM runs r WHERE r.state IN ('active', 'paused', 'preparing') AND (r.net_sha = f.sha256 OR (f.kind = 'engine' AND r.engine_version = f.version)))
         FROM files f WHERE f.sha256 = ?1", [&sha], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
    ).optional()?.ok_or_else(|| bad("no such file"))?;
    if url.is_none() && in_use {
        return Err(bad("the current run uses this uploaded file and it is not on GitHub"));
    }
    if url.is_none() && b.confirm != name {
        return Err(bad(format!("{name} was uploaded by hand and is not on GitHub; type its name to remove it")));
    }
    let path = app.cfg.data_dir.join("files").join(&sha);
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_file(&path);
    // The record stays: runs and their backups refer to it.
    db::event(&app.db.lock().unwrap(), "info", &format!("removed the farm's copy of {name} ({:.1} MB)", bytes as f64 / 1e6));
    Ok(Json(json!({ "freed": bytes })))
}
