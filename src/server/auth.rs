//! Logging in to the dashboard: usernames with Argon2 password hashes,
//! session cookies, Cloudflare Turnstile on the login form and a limit on
//! failed attempts. The admin key (Bearer) stays valid for the CLI.

use super::{ApiError, Shared, bad, bearer, db};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

const COOKIE: &str = "ironfarm_session";
const SESSION_DAYS: i64 = 30;
const MAX_FAILURES: i64 = 5;
const FAILURE_WINDOW: i64 = 15 * 60;
pub const MIN_PASSWORD: usize = 10;

/// Who made a request to the admin API.
pub enum Who {
    Key,
    User(String),
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/config", get(config))
        .route("/setup", post(setup))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/password", post(change_password))
}

/// Admin routes accept the admin key (Bearer) or a session cookie. A browser
/// request must also carry `X-IronFarm: 1`, which another site cannot add.
pub fn check(app: &super::App, h: &HeaderMap) -> Result<Who, ApiError> {
    if let Some(key) = bearer(h) {
        return if db::is_admin(&app.db.lock().unwrap(), &key) { Ok(Who::Key) } else { Err(ApiError(StatusCode::UNAUTHORIZED, "wrong admin key".into())) };
    }
    let token = cookie(h).ok_or(ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()))?;
    if h.get("x-ironfarm").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(ApiError(StatusCode::FORBIDDEN, "missing X-IronFarm header".into()));
    }
    session_user(app, &token).map(Who::User).ok_or(ApiError(StatusCode::UNAUTHORIZED, "not logged in".into()))
}

fn session_user(app: &super::App, token: &str) -> Option<String> {
    let c = app.db.lock().unwrap();
    c.query_row(
        "SELECT u.name FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.hash = ?1 AND s.expires > ?2",
        params![crate::proto::sha256_hex(token.as_bytes()), db::now()],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

fn cookie(h: &HeaderMap) -> Option<String> {
    h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == COOKIE && !v.is_empty()).then(|| v.to_string())
    })
}

/// The visitor's address as Cloudflare reports it.
fn client_ip(h: &HeaderMap) -> String {
    h.get("cf-connecting-ip")
        .or_else(|| h.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".into())
}

pub fn hash_password(pw: &str) -> Result<String, ApiError> {
    if pw.chars().count() < MIN_PASSWORD {
        return Err(bad(format!("passwords need at least {MIN_PASSWORD} characters")));
    }
    let salt = {
        use rand::RngCore;
        let mut b = [0u8; 16];
        rand::rng().fill_bytes(&mut b);
        SaltString::encode_b64(&b).map_err(|e| bad(e.to_string()))?
    };
    Argon2::default().hash_password(pw.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| bad(e.to_string()))
}

fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

pub fn valid_username(name: &str) -> bool {
    (2..=32).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn turnstile_secret(app: &super::App) -> Option<String> {
    std::env::var("IRONFARM_TURNSTILE_SECRET").ok().or_else(|| app.cfg.turnstile_secret.clone()).filter(|s| !s.is_empty())
}

async fn config(State(app): State<Shared>) -> Json<serde_json::Value> {
    let has_users: i64 = app.db.lock().unwrap().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0);
    let site_key = app.cfg.turnstile_site_key.clone().filter(|_| turnstile_secret(&app).is_some());
    Json(json!({ "turnstile_site_key": site_key, "has_users": has_users > 0, "min_password": MIN_PASSWORD }))
}

/// Checks a Turnstile token with Cloudflare (when Turnstile is set up).
async fn turnstile_ok(app: &super::App, token: Option<&str>, ip: &str) -> Result<(), ApiError> {
    let Some(secret) = turnstile_secret(app) else { return Ok(()) };
    let token = token.filter(|t| !t.is_empty()).ok_or_else(|| bad("complete the check above the button first"))?;
    let mut form = vec![("secret", secret.as_str()), ("response", token)];
    if ip != "local" {
        form.push(("remoteip", ip));
    }
    let r = reqwest::Client::new()
        .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
        .form(&form)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("could not reach Cloudflare to check the login: {e}")))?;
    let v: serde_json::Value = r.json().await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.to_string()))?;
    if v["success"] == true { Ok(()) } else { Err(bad("the security check failed or expired; try again")) }
}

fn too_many_failures(app: &super::App, ip: &str) -> Result<(), ApiError> {
    let c = app.db.lock().unwrap();
    let now = db::now();
    let _ = c.execute("DELETE FROM login_failures WHERE at < ?1", [now - FAILURE_WINDOW]);
    let (n, first): (i64, Option<i64>) =
        c.query_row("SELECT COUNT(*), MIN(at) FROM login_failures WHERE ip = ?1", [ip], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if n >= MAX_FAILURES {
        let wait = (first.unwrap_or(now) + FAILURE_WINDOW - now).max(60) / 60;
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, format!("too many failed logins from here; try again in {wait} minutes")));
    }
    Ok(())
}

/// Starts a session for the user and returns the response with its cookie.
fn start_session(app: &super::App, user_id: i64, ip: &str, body: serde_json::Value) -> Result<Response, ApiError> {
    let token = {
        use rand::RngCore;
        let mut b = [0u8; 32];
        rand::rng().fill_bytes(&mut b);
        hex::encode(b)
    };
    let now = db::now();
    let c = app.db.lock().unwrap();
    c.execute(
        "INSERT INTO sessions (hash, user_id, created, expires, ip) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![crate::proto::sha256_hex(token.as_bytes()), user_id, now, now + SESSION_DAYS * 86400, ip],
    )?;
    c.execute("UPDATE users SET last_login = ?1 WHERE id = ?2", params![now, user_id])?;
    c.execute("DELETE FROM sessions WHERE expires < ?1", [now])?;
    let secure = if app.cfg.public_url.starts_with("https://") { "; Secure" } else { "" };
    let set = format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}", SESSION_DAYS * 86400);
    let mut res = Json(body).into_response();
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&set).map_err(|e| bad(e.to_string()))?);
    Ok(res)
}

#[derive(Deserialize)]
struct Setup { admin_key: String, username: String, password: String }

/// Creates the first account, once, with the admin key.
async fn setup(State(app): State<Shared>, h: HeaderMap, Json(s): Json<Setup>) -> Result<Response, ApiError> {
    let ip = client_ip(&h);
    too_many_failures(&app, &ip)?;
    let any: i64 = app.db.lock().unwrap().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    if any > 0 {
        return Err(bad("an account exists already; log in instead"));
    }
    if !db::is_admin(&app.db.lock().unwrap(), &s.admin_key) {
        let c = app.db.lock().unwrap();
        c.execute("INSERT INTO login_failures (ip, at) VALUES (?1, ?2)", params![ip, db::now()])?;
        return Err(ApiError(StatusCode::UNAUTHORIZED, "that is not the admin key".into()));
    }
    if !valid_username(&s.username) {
        return Err(bad("usernames are 2 to 32 letters, digits, '-', '_' or '.'"));
    }
    let hash = hash_password(&s.password)?;
    let id = {
        let c = app.db.lock().unwrap();
        c.execute("INSERT INTO users (name, hash, created) VALUES (?1, ?2, ?3)", params![s.username, hash, db::now()])?;
        let id = c.last_insert_rowid();
        db::event(&c, "info", &format!("account {} created", s.username));
        id
    };
    start_session(&app, id, &ip, json!({ "username": s.username }))
}

#[derive(Deserialize)]
struct Login { username: String, password: String, turnstile: Option<String> }

async fn login(State(app): State<Shared>, h: HeaderMap, Json(l): Json<Login>) -> Result<Response, ApiError> {
    let ip = client_ip(&h);
    too_many_failures(&app, &ip)?;
    turnstile_ok(&app, l.turnstile.as_deref(), &ip).await?;
    let user: Option<(i64, String)> = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT id, hash FROM users WHERE name = ?1", [&l.username], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    // Verify even for unknown names, so the time taken does not reveal which exist.
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let dummy = DUMMY.get_or_init(|| hash_password("not a real password, only for timing").unwrap_or_default());
    let ok = verify_password(&l.password, user.as_ref().map_or(dummy.as_str(), |u| u.1.as_str())) && user.is_some();
    if !ok {
        let c = app.db.lock().unwrap();
        c.execute("INSERT INTO login_failures (ip, at) VALUES (?1, ?2)", params![ip, db::now()])?;
        db::event(&c, "warning", &format!("failed login for {:?} from {ip}", l.username.chars().take(32).collect::<String>()));
        return Err(ApiError(StatusCode::UNAUTHORIZED, "wrong username or password".into()));
    }
    start_session(&app, user.unwrap().0, &ip, json!({ "username": l.username }))
}

async fn logout(State(app): State<Shared>, h: HeaderMap) -> Result<Response, ApiError> {
    if let Some(t) = cookie(&h) {
        let _ = app.db.lock().unwrap().execute("DELETE FROM sessions WHERE hash = ?1", [crate::proto::sha256_hex(t.as_bytes())]);
    }
    let mut res = Json(json!({ "logged_out": true })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_static("ironfarm_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"));
    Ok(res)
}

async fn me(State(app): State<Shared>, h: HeaderMap) -> Result<Json<serde_json::Value>, ApiError> {
    match check(&app, &h)? {
        Who::User(name) => Ok(Json(json!({ "username": name }))),
        Who::Key => Ok(Json(json!({ "username": null, "admin_key": true }))),
    }
}

#[derive(Deserialize)]
struct ChangePassword { current: String, new: String }

async fn change_password(State(app): State<Shared>, h: HeaderMap, Json(p): Json<ChangePassword>) -> Result<Json<serde_json::Value>, ApiError> {
    let Who::User(name) = check(&app, &h)? else { return Err(bad("log in with a username to change its password")) };
    let hash: String = app.db.lock().unwrap().query_row("SELECT hash FROM users WHERE name = ?1", [&name], |r| r.get(0))?;
    if !verify_password(&p.current, &hash) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "the current password is wrong".into()));
    }
    let new = hash_password(&p.new)?;
    let c = app.db.lock().unwrap();
    c.execute("UPDATE users SET hash = ?1 WHERE name = ?2", params![new, name])?;
    // Every other place it is logged in must log in again.
    let here = cookie(&h).map(|t| crate::proto::sha256_hex(t.as_bytes())).unwrap_or_default();
    c.execute("DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE name = ?1) AND hash <> ?2", params![name, here])?;
    db::event(&c, "info", &format!("password changed for {name}; its other sessions are logged out"));
    Ok(Json(json!({ "changed": true })))
}

// ---- user management for the admin API (CLI with the admin key, or a logged-in user)

pub async fn users(State(app): State<Shared>, h: HeaderMap) -> Result<Json<serde_json::Value>, ApiError> {
    check(&app, &h)?;
    let c = app.db.lock().unwrap();
    let mut st = c.prepare("SELECT name, created, last_login FROM users ORDER BY name")?;
    let rows = st.query_map([], |r| Ok(json!({ "name": r.get::<_, String>(0)?, "created": r.get::<_, i64>(1)?, "last_login": r.get::<_, Option<i64>>(2)? })))?;
    Ok(Json(serde_json::Value::Array(rows.collect::<Result<_, _>>()?)))
}

#[derive(Deserialize)]
pub struct NewUser { name: String, password: String }

pub async fn add_user(State(app): State<Shared>, h: HeaderMap, Json(u): Json<NewUser>) -> Result<Json<serde_json::Value>, ApiError> {
    check(&app, &h)?;
    if !valid_username(&u.name) {
        return Err(bad("usernames are 2 to 32 letters, digits, '-', '_' or '.'"));
    }
    let hash = hash_password(&u.password)?;
    let c = app.db.lock().unwrap();
    c.execute("INSERT INTO users (name, hash, created) VALUES (?1, ?2, ?3)", params![u.name, hash, db::now()])
        .map_err(|e| if e.to_string().contains("UNIQUE") { bad(format!("{} exists", u.name)) } else { e.into() })?;
    db::event(&c, "info", &format!("account {} created", u.name));
    Ok(Json(json!({ "name": u.name })))
}

#[derive(Deserialize)]
pub struct SetPassword { password: String }

pub async fn set_password(State(app): State<Shared>, h: HeaderMap, Path(name): Path<String>, Json(p): Json<SetPassword>) -> Result<Json<serde_json::Value>, ApiError> {
    check(&app, &h)?;
    let hash = hash_password(&p.password)?;
    let c = app.db.lock().unwrap();
    let n = c.execute("UPDATE users SET hash = ?1 WHERE name = ?2", params![hash, name])?;
    if n == 0 { return Err(ApiError(StatusCode::NOT_FOUND, format!("no account called {name}"))); }
    // A reset signs that account out everywhere.
    c.execute("DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE name = ?1)", [&name])?;
    db::event(&c, "info", &format!("password reset for {name}"));
    Ok(Json(json!({ "name": name })))
}

pub async fn remove_user(State(app): State<Shared>, h: HeaderMap, Path(name): Path<String>) -> Result<Json<serde_json::Value>, ApiError> {
    check(&app, &h)?;
    let c = app.db.lock().unwrap();
    c.execute("DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE name = ?1)", [&name])?;
    let n = c.execute("DELETE FROM users WHERE name = ?1", [&name])?;
    if n == 0 { return Err(ApiError(StatusCode::NOT_FOUND, format!("no account called {name}"))); }
    db::event(&c, "info", &format!("account {name} removed"));
    Ok(Json(json!({ "removed": name })))
}
