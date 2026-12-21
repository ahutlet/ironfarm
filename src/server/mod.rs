//! `ironfarm server`: receives games from the machines, keeps them, serves the
//! dashboard and the admin API.

mod admin_api;
pub mod auth;
pub mod push;
pub mod db;
pub mod web;
pub mod github;
pub mod backup;

use crate::proto::{self, EngineRef, Hello, HelloReply, Job, NetRef, UploadReply};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}};

#[derive(Deserialize, Clone)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_data")]
    pub data_dir: PathBuf,
    /// The farm's address as machines reach it (shown in install lines).
    #[serde(default = "default_url")]
    pub public_url: String,
    #[serde(default = "default_poll")]
    pub poll_seconds: u64,
    /// Cloudflare Turnstile on the login form: the widget's site key (public)…
    pub turnstile_site_key: Option<String>,
    /// …and its secret (better given as IRONFARM_TURNSTILE_SECRET).
    pub turnstile_secret: Option<String>,
    /// The Hugging Face dataset backups go to (user/name); no backups without it.
    /// The token comes from HF_TOKEN.
    pub hf_repo: Option<String>,
    /// When the nightly backup runs (local time, HH:MM).
    #[serde(default = "default_backup_time")]
    pub backup_time: String,
    /// A machine's file waits until this much is new (ended runs: any amount).
    #[serde(default = "default_backup_min")]
    pub backup_min_bytes: u64,
    /// Disk use (%) above which data already verified on Hugging Face is freed.
    #[serde(default = "default_free_at")]
    pub free_at_percent: f64,
    /// The Python that runs the upload helper, and the helper itself.
    #[serde(default = "default_python")]
    pub python: String,
    #[serde(default = "default_helper")]
    pub hf_helper: PathBuf,
}
fn default_backup_time() -> String { "03:00".into() }
fn default_backup_min() -> u64 { 64 << 20 }
fn default_free_at() -> f64 { 90.0 }
fn default_python() -> String { "python3".into() }
fn default_helper() -> PathBuf { "/usr/local/share/ironfarm/hf_push.py".into() }
fn default_listen() -> String { "0.0.0.0:8080".into() }
fn default_data() -> PathBuf { "data".into() }
fn default_url() -> String { "https://farm.ironrook.dev".into() }
fn default_poll() -> u64 { 60 }

pub struct App {
    pub cfg: Config,
    pub db: Mutex<Connection>,
    /// Serialises appends, so two uploads never interleave in one file.
    pub append: Mutex<()>,
}
pub type Shared = Arc<App>;

pub async fn run(config_path: &str) -> Result<()> {
    let cfg: Config = match std::fs::read_to_string(config_path) {
        Ok(s) => toml::from_str(&s).with_context(|| format!("reading {config_path}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("No {config_path}: using defaults (data in ./data, listening on 0.0.0.0:8080).");
            toml::from_str("")?
        }
        Err(e) => return Err(e).with_context(|| format!("reading {config_path}")),
    };
    for d in ["files", "runs"] {
        std::fs::create_dir_all(cfg.data_dir.join(d))?;
    }
    let conn = db::open(&cfg.data_dir.join("ironfarm.db"))?;
    if let Some(key) = db::ensure_admin(&conn)? {
        println!("\nFirst start: the admin key is\n\n    {key}\n\nIt is shown only this once. Keep it safe: the dashboard and `ironfarm admin` need it.\n");
    }
    db::event(&conn, "info", "server started");
    let users: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    if users == 0 {
        println!("No dashboard account yet: open the dashboard to create one (it asks for the admin key once).");
    }
    if cfg.turnstile_site_key.is_none() || (std::env::var("IRONFARM_TURNSTILE_SECRET").is_err() && cfg.turnstile_secret.is_none()) {
        println!("Turnstile is off (set turnstile_site_key and IRONFARM_TURNSTILE_SECRET to turn it on).");
    }
    push::vapid_key(&conn)?;
    let app = Arc::new(App { cfg: cfg.clone(), db: Mutex::new(conn), append: Mutex::new(()) });
    tokio::spawn(push::watch(app.clone()));
    tokio::spawn(backup::schedule(app.clone()));
    match (&app.cfg.hf_repo, std::env::var("HF_TOKEN").map(|t| !t.is_empty()).unwrap_or(false)) {
        (Some(r), true) => println!("Backups: every night at {} to huggingface.co/datasets/{r}.", app.cfg.backup_time),
        (Some(_), false) => println!("Backups are off: hf_repo is set but HF_TOKEN is not."),
        (None, _) => println!("Backups are off (set hf_repo and HF_TOKEN to turn them on)."),
    }
    let router = Router::new()
        .route("/api/v1/hello", post(hello))
        .route("/api/v1/upload", post(upload).layer(DefaultBodyLimit::max(64 << 20)))
        .route("/api/v1/files/{sha}", get(file))
        .nest("/api/admin", admin_api::routes())
        .nest("/api/auth", auth::routes())
        .merge(web::routes())
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(&cfg.listen).await.with_context(|| format!("listening on {}", cfg.listen))?;
    println!("IronFarm server {} listening on {}", env!("CARGO_PKG_VERSION"), cfg.listen);
    axum::serve(listener, router).with_graceful_shutdown(async { let _ = tokio::signal::ctrl_c().await; }).await?;
    Ok(())
}

/// An error answered as JSON: {"error": "..."}.
pub struct ApiError(pub StatusCode, pub String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self { ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) }
}
impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self { ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) }
}
pub fn bad(msg: impl Into<String>) -> ApiError { ApiError(StatusCode::BAD_REQUEST, msg.into()) }

pub fn bearer(h: &HeaderMap) -> Option<String> {
    h.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ").map(|s| s.trim().to_string())
}

fn machine_auth(app: &App, h: &HeaderMap) -> Result<(i64, String), ApiError> {
    let key = bearer(h).ok_or(ApiError(StatusCode::UNAUTHORIZED, "no key".into()))?;
    db::machine_key(&app.db.lock().unwrap(), &key).ok_or(ApiError(StatusCode::UNAUTHORIZED, "unknown or revoked key".into()))
}

fn machine_id(c: &Connection, key_id: i64, name: &str) -> Result<Option<i64>, ApiError> {
    Ok(c.query_row("SELECT id FROM machines WHERE key_id = ?1 AND name = ?2", params![key_id, name], |r| r.get(0)).optional()?)
}

async fn hello(State(app): State<Shared>, h: HeaderMap, Json(m): Json<Hello>) -> Result<Json<HelloReply>, ApiError> {
    let (key_id, key_name) = machine_auth(&app, &h)?;
    let name = if m.name.trim().is_empty() { key_name } else { m.name.trim().to_string() };
    if name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        return Err(bad("machine names may use letters, digits, '-', '_' and '.' (64 at most)"));
    }
    let c = app.db.lock().unwrap();
    let now = db::now();
    let hello_json = serde_json::to_string(&m).unwrap_or_default();
    let mid = match machine_id(&c, key_id, &name)? {
        Some(id) => {
            c.execute("UPDATE machines SET hello = ?1, last_seen = ?2 WHERE id = ?3", params![hello_json, now, id])?;
            id
        }
        None => {
            c.execute(
                "INSERT INTO machines (key_id, name, hello, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![key_id, name, hello_json, now],
            )?;
            let id = c.last_insert_rowid();
            db::event(&c, "info", &format!("{name} joined the farm"));
            id
        }
    };
    let paused: bool = c.query_row("SELECT paused FROM machines WHERE id = ?1", [mid], |r| r.get(0))?;
    let mut sent = BTreeMap::new();
    let mut st = c.prepare("SELECT runs.name, sent.bytes FROM sent JOIN runs ON runs.id = sent.run_id WHERE sent.machine_id = ?1")?;
    for row in st.query_map([mid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (run, bytes) = row?;
        sent.insert(run, bytes as u64);
    }
    let mut message = None;
    let job = match db::active_run(&c) {
        Some(run) if run.state == "active" && !paused => {
            let plats = proto::platforms(&m.os, &m.arch, &m.flags);
            let engine = plats.iter().find_map(|p| {
                c.query_row(
                    "SELECT sha256, bytes, url FROM files WHERE kind = 'engine' AND version = ?1 AND platform = ?2",
                    params![run.engine_version, p],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)),
                )
                .optional()
                .ok()
                .flatten()
            });
            let net = c.query_row("SELECT name, bytes, url FROM files WHERE sha256 = ?1", [&run.net_sha], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
            })?;
            match engine {
                Some((sha, bytes, url)) => Some(Job {
                    run: run.name.clone(),
                    nodes: run.nodes as u32,
                    options: machine_options(&run.options, shard_of(&c, mid)),
                    engine: EngineRef { version: run.engine_version.clone(), sha256: sha, bytes: bytes as u64, bench: run.bench as u64, url },
                    net: NetRef { name: net.0, sha256: run.net_sha.clone(), bytes: net.1 as u64, url: net.2 },
                }),
                None => {
                    message = Some(format!(
                        "no IronRook {} build for this machine ({} {}, needs one of: {})",
                        run.engine_version, m.os, m.arch, if plats.is_empty() { "none supported".into() } else { plats.join(", ") }
                    ));
                    None
                }
            }
        }
        Some(_) if paused => { message = Some("paused by the farm's owner".into()); None }
        _ => None,
    };
    Ok(Json(HelloReply { machine: name, poll_seconds: app.cfg.poll_seconds, job, sent, message }))
}

#[derive(Deserialize)]
struct UploadQuery {
    run: String,
    offset: u64,
    name: String,
}

/// `shard=auto`: this machine's place among the farm's machines (keys not
/// revoked, seen in the last day, in the order they joined) and how many there
/// are. Together the machines cover every opening (IronRook's `shard=i/n`
/// splits the 400 two-move prefixes), and no two of them play the same one.
fn shard_of(c: &rusqlite::Connection, mid: i64) -> (usize, usize) {
    let since = db::now() - 86_400;
    let ids: Vec<i64> = c
        .prepare("SELECT m.id FROM machines m JOIN keys k ON k.id = m.key_id WHERE k.revoked IS NULL AND (m.last_seen >= ?1 OR m.id = ?2) ORDER BY m.id")
        .and_then(|mut st| st.query_map(params![since, mid], |r| r.get(0))?.collect())
        .unwrap_or_default();
    let n = ids.len().clamp(1, 400);
    (ids.iter().position(|&x| x == mid).unwrap_or(0) % n, n)
}

/// A run's options as one machine runs them: `shard=auto` becomes that
/// machine's `shard=i/n` (left out when it is the only machine).
fn machine_options(options: &str, (i, n): (usize, usize)) -> String {
    options
        .split_whitespace()
        .filter_map(|o| match o {
            "shard=auto" if n <= 1 => None,
            "shard=auto" => Some(format!("shard={i}/{n}")),
            o => Some(o.to_string()),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

async fn upload(State(app): State<Shared>, h: HeaderMap, Query(q): Query<UploadQuery>, body: Bytes) -> Result<Response, ApiError> {
    let (key_id, _) = machine_auth(&app, &h)?;
    let want = h.get("x-sha256").and_then(|v| v.to_str().ok()).ok_or_else(|| bad("missing X-Sha256"))?.to_ascii_lowercase();
    if proto::sha256_hex(&body) != want {
        return Err(bad("checksum does not match the data"));
    }
    let (whole, games) = proto::whole_games(&body);
    if whole != body.len() || games == 0 {
        return Err(bad("the data must be whole games"));
    }
    let positions = proto::positions_in(&body);
    let app2 = app.clone();
    tokio::task::spawn_blocking(move || -> Result<Response, ApiError> {
        let _guard = app2.append.lock().unwrap();
        let (run_id, mid) = {
            let c = app2.db.lock().unwrap();
            let run_id = db::run_id(&c, &q.run).ok_or_else(|| bad(format!("no run named {}", q.run)))?;
            let mid = machine_id(&c, key_id, &q.name)?.ok_or_else(|| bad("say hello first"))?;
            (run_id, mid)
        };
        let dir = app2.cfg.data_dir.join("runs").join(&q.run);
        std::fs::create_dir_all(&dir).map_err(anyhow::Error::from)?;
        let path = dir.join(format!("{mid}.games"));
        // The file is the truth (it survives a crash between write and database
        // update); `base` is what was freed from its start after a backup.
        let base: i64 = app2.db.lock().unwrap()
            .query_row("SELECT base FROM sent WHERE run_id = ?1 AND machine_id = ?2", params![run_id, mid], |r| r.get(0))
            .optional()?.unwrap_or(0);
        let have = base as u64 + std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if q.offset != have {
            return Ok((StatusCode::CONFLICT, Json(UploadReply { run: q.run, size: have })).into_response());
        }
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(anyhow::Error::from)?;
            f.write_all(&body).map_err(anyhow::Error::from)?;
            f.sync_data().map_err(anyhow::Error::from)?;
        }
        let size = have + body.len() as u64;
        let c = app2.db.lock().unwrap();
        let now = db::now();
        c.execute(
            "INSERT INTO sent (run_id, machine_id, bytes, games, positions) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (run_id, machine_id) DO UPDATE SET bytes = ?3, games = games + ?4, positions = positions + ?5",
            params![run_id, mid, size as i64, games as i64, positions as i64],
        )?;
        c.execute(
            "INSERT INTO uploads (run_id, machine_id, at, bytes, games, positions) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![run_id, mid, now, body.len() as i64, games as i64, positions as i64],
        )?;
        c.execute("UPDATE machines SET last_upload = ?1 WHERE id = ?2", params![now, mid])?;
        Ok(Json(UploadReply { run: q.run, size }).into_response())
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

async fn file(State(app): State<Shared>, h: HeaderMap, Path(sha): Path<String>) -> Result<Response, ApiError> {
    machine_auth(&app, &h)?;
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(bad("not a file id"));
    }
    let dir = app.cfg.data_dir.join("files");
    let path = dir.join(&sha);
    if !path.exists() {
        // A GitHub file the farm has not kept yet: fetch it now, then serve it.
        let url: Option<String> = app.db.lock().unwrap().query_row("SELECT url FROM files WHERE sha256 = ?1", [&sha], |r| r.get(0)).optional()?.flatten();
        let url = url.ok_or(ApiError(StatusCode::NOT_FOUND, "no such file".into()))?;
        github::download(&url, &sha, &dir).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    }
    let f = tokio::fs::File::open(&path).await.map_err(|_| ApiError(StatusCode::NOT_FOUND, "no such file".into()))?;
    let len = f.metadata().await.map_err(anyhow::Error::from)?.len();
    let stream = tokio_util_stream(f);
    Ok(([("content-length", len.to_string()), ("content-type", "application/octet-stream".into())], Body::from_stream(stream)).into_response())
}

/// A file as a stream of chunks, without pulling in tokio-util.
fn tokio_util_stream(mut f: tokio::fs::File) -> impl futures_core::Stream<Item = std::io::Result<Bytes>> {
    async_stream(move |tx| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            match f.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => { if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() { break; } }
                Err(e) => { let _ = tx.send(Err(e)).await; break; }
            }
        }
    })
}

/// A tiny channel-backed stream.
fn async_stream<F, Fut>(f: F) -> impl futures_core::Stream<Item = std::io::Result<Bytes>>
where
    F: FnOnce(tokio::sync::mpsc::Sender<std::io::Result<Bytes>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tokio::spawn(f(tx));
    ReceiverStream(rx)
}

struct ReceiverStream(tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>);
impl futures_core::Stream for ReceiverStream {
    type Item = std::io::Result<Bytes>;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shard_auto() {
        assert_eq!(super::machine_options("nodes=5000 shard=auto unique_starts=1", (2, 4)), "nodes=5000 shard=2/4 unique_starts=1");
        assert_eq!(super::machine_options("shard=auto unique_starts=1", (0, 1)), "unique_starts=1");
        assert_eq!(super::machine_options("plausible=50", (3, 7)), "plausible=50");
    }
}
