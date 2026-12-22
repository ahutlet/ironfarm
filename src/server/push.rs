//! Notifications to the owner's phone and computers by Web Push: the farm's
//! own VAPID key pair (made at first start), encrypted messages (RFC 8291,
//! aes128gcm), signed requests (RFC 8292), device subscriptions, and a watcher
//! that notices machines going quiet or offline, a filling disk, and sends a
//! daily summary.

use super::{ApiError, Shared, bad, db};
use aes_gcm::{Aes128Gcm, KeyInit, aead::Aead};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::{get, post}};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS vapid (id INTEGER PRIMARY KEY CHECK (id = 1), private BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS push_devices (
  id INTEGER PRIMARY KEY, endpoint TEXT UNIQUE NOT NULL, p256dh TEXT NOT NULL, auth TEXT NOT NULL,
  label TEXT NOT NULL, user TEXT, daily INTEGER NOT NULL DEFAULT 1, created INTEGER NOT NULL, last_ok INTEGER);
CREATE TABLE IF NOT EXISTS notices (key TEXT PRIMARY KEY, at INTEGER NOT NULL);
";

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/push/key", get(key))
        .route("/push/devices", get(devices))
        .route("/push/subscribe", post(subscribe))
        .route("/push/unsubscribe", post(unsubscribe))
        .route("/push/test", post(test))
}

fn random_secret() -> SecretKey {
    use rand::RngCore;
    loop {
        let mut b = [0u8; 32];
        rand::rng().fill_bytes(&mut b);
        if let Ok(k) = SecretKey::from_slice(&b) {
            return k;
        }
    }
}

/// The farm's VAPID key, made on first use.
pub fn vapid_key(c: &rusqlite::Connection) -> anyhow::Result<SecretKey> {
    c.execute_batch(SCHEMA)?;
    if let Some(b) = c.query_row("SELECT private FROM vapid WHERE id = 1", [], |r| r.get::<_, Vec<u8>>(0)).optional()? {
        return Ok(SecretKey::from_slice(&b)?);
    }
    let k = random_secret();
    c.execute("INSERT INTO vapid (id, private) VALUES (1, ?1)", [k.to_bytes().to_vec()])?;
    Ok(k)
}

fn public_b64(k: &SecretKey) -> String {
    B64.encode(k.public_key().to_encoded_point(false).as_bytes())
}

/// RFC 8291: encrypts `payload` for one browser subscription. `salt` and the
/// sender's one-time key are parameters so the RFC's example can be checked.
pub fn encrypt(payload: &[u8], ua_public: &[u8], auth: &[u8], salt: [u8; 16], as_secret: &SecretKey) -> anyhow::Result<Vec<u8>> {
    let ua = PublicKey::from_sec1_bytes(ua_public)?;
    let as_public = as_secret.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua.as_affine());
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes()).expand(&key_info, &mut ikm).map_err(|e| anyhow::anyhow!("{e}"))?;
    let hk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let (mut cek, mut nonce) = ([0u8; 16], [0u8; 12]);
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|e| anyhow::anyhow!("{e}"))?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut plain = payload.to_vec();
    plain.push(2); // the last (and only) record
    let cipher = Aes128Gcm::new_from_slice(&cek)?.encrypt((&nonce).into(), plain.as_slice()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(as_public.as_bytes().len() as u8);
    body.extend_from_slice(as_public.as_bytes());
    body.extend_from_slice(&cipher);
    Ok(body)
}

/// RFC 8292: the signed token that identifies the farm to the push service.
fn vapid_jwt(key: &SecretKey, audience: &str, subject: &str) -> String {
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = B64.encode(json!({ "aud": audience, "exp": db::now() + 12 * 3600, "sub": subject }).to_string());
    let input = format!("{header}.{claims}");
    let sig: Signature = SigningKey::from(key).sign(input.as_bytes());
    format!("{input}.{}", B64.encode(sig.to_bytes()))
}

struct Device { id: i64, endpoint: String, p256dh: String, auth: String }

/// Sends one notification to one device; false when the device is gone.
async fn send(app: &super::App, key: &SecretKey, d: &Device, msg: &Value) -> Result<bool, String> {
    let ua = B64.decode(d.p256dh.trim_end_matches('=')).map_err(|e| e.to_string())?;
    let auth = B64.decode(d.auth.trim_end_matches('=')).map_err(|e| e.to_string())?;
    let salt: [u8; 16] = { use rand::RngCore; let mut s = [0u8; 16]; rand::rng().fill_bytes(&mut s); s };
    let body = encrypt(msg.to_string().as_bytes(), &ua, &auth, salt, &random_secret()).map_err(|e| e.to_string())?;
    let url = reqwest::Url::parse(&d.endpoint).map_err(|e| e.to_string())?;
    let audience = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    let r = reqwest::Client::new()
        .post(url)
        .header("authorization", format!("vapid t={}, k={}", vapid_jwt(key, &audience, &app.cfg.public_url), public_b64(key)))
        .header("content-encoding", "aes128gcm")
        .header("content-type", "application/octet-stream")
        .header("ttl", "86400")
        .header("urgency", "normal")
        .timeout(std::time::Duration::from_secs(15))
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match r.status().as_u16() {
        200..=299 => {
            let _ = app.db.lock().unwrap().execute("UPDATE push_devices SET last_ok = ?1 WHERE id = ?2", params![db::now(), d.id]);
            Ok(true)
        }
        404 | 410 => Ok(false),
        s => Err(format!("push service answered {s}: {}", r.text().await.unwrap_or_default().chars().take(200).collect::<String>())),
    }
}

/// Sends to every device (or only those that want the daily summary).
pub async fn notify(app: &super::App, title: &str, body: &str, url: &str, tag: &str, daily_only: bool) -> usize {
    let (key, devices) = {
        let c = app.db.lock().unwrap();
        let Ok(key) = vapid_key(&c) else { return 0 };
        let mut st = match c.prepare("SELECT id, endpoint, p256dh, auth FROM push_devices WHERE ?1 = 0 OR daily = 1") { Ok(s) => s, Err(_) => return 0 };
        let devices: Vec<Device> = st
            .query_map([daily_only as i64], |r| Ok(Device { id: r.get(0)?, endpoint: r.get(1)?, p256dh: r.get(2)?, auth: r.get(3)? }))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        (key, devices)
    };
    let msg = json!({ "title": title, "body": body, "url": url, "tag": tag });
    let mut sent = 0;
    for d in &devices {
        match send(app, &key, d, &msg).await {
            Ok(true) => sent += 1,
            Ok(false) => {
                let c = app.db.lock().unwrap();
                let _ = c.execute("DELETE FROM push_devices WHERE id = ?1", [d.id]);
                db::event(&c, "info", "a notification device was gone and is removed");
            }
            Err(e) => db::event(&app.db.lock().unwrap(), "warning", &format!("notification not delivered: {e}")),
        }
    }
    sent
}

async fn key(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    super::auth::check(&app, &h)?;
    let k = vapid_key(&app.db.lock().unwrap())?;
    Ok(Json(json!({ "public_key": public_b64(&k) })))
}

async fn devices(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    super::auth::check(&app, &h)?;
    let c = app.db.lock().unwrap();
    c.execute_batch(SCHEMA)?;
    let mut st = c.prepare("SELECT id, label, user, daily, created, last_ok, endpoint FROM push_devices ORDER BY created")?;
    let rows = st.query_map([], |r| {
        Ok(json!({ "id": r.get::<_, i64>(0)?, "label": r.get::<_, String>(1)?, "user": r.get::<_, Option<String>>(2)?, "daily": r.get::<_, bool>(3)?,
                   "created": r.get::<_, i64>(4)?, "last_ok": r.get::<_, Option<i64>>(5)?, "endpoint": r.get::<_, String>(6)? }))
    })?;
    Ok(Json(Value::Array(rows.collect::<Result<_, _>>()?)))
}

#[derive(Deserialize)]
struct Keys { p256dh: String, auth: String }
#[derive(Deserialize)]
struct Subscribe { endpoint: String, keys: Keys, label: Option<String>, daily: Option<bool> }

async fn subscribe(State(app): State<Shared>, h: HeaderMap, Json(s): Json<Subscribe>) -> Result<Json<Value>, ApiError> {
    let who = super::auth::check(&app, &h)?;
    if !s.endpoint.starts_with("https://") {
        return Err(bad("not a push endpoint"));
    }
    let user = match who { super::auth::Who::User(n) => Some(n), super::auth::Who::Key => None };
    let label: String = s.label.unwrap_or_else(|| "a device".into()).chars().take(80).collect();
    let c = app.db.lock().unwrap();
    c.execute_batch(SCHEMA)?;
    c.execute(
        "INSERT INTO push_devices (endpoint, p256dh, auth, label, user, daily, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (endpoint) DO UPDATE SET p256dh = ?2, auth = ?3, label = ?4, user = ?5, daily = ?6",
        params![s.endpoint, s.keys.p256dh, s.keys.auth, label, user, s.daily.unwrap_or(true), db::now()],
    )?;
    db::event(&c, "info", &format!("notifications turned on for {label}"));
    Ok(Json(json!({ "subscribed": true })))
}

#[derive(Deserialize)]
struct Unsubscribe { endpoint: Option<String>, id: Option<i64> }

async fn unsubscribe(State(app): State<Shared>, h: HeaderMap, Json(u): Json<Unsubscribe>) -> Result<Json<Value>, ApiError> {
    super::auth::check(&app, &h)?;
    let c = app.db.lock().unwrap();
    let n = c.execute("DELETE FROM push_devices WHERE endpoint = ?1 OR id = ?2", params![u.endpoint, u.id])?;
    Ok(Json(json!({ "removed": n })))
}

async fn test(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    super::auth::check(&app, &h)?;
    let sent = notify(&app, "IronFarm", "Test notification: this device will get the farm's alerts.", "/#settings", "test", false).await;
    Ok(Json(json!({ "sent": sent })))
}

/// Once a minute: machines that went quiet or offline (and came back) or that
/// report a problem, a disk over 80%, and a summary at 08:00 local time.
pub async fn watch(app: Shared) {
    let mut last_summary_day = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        let (changes, disk_pct, summary) = {
            let c = app.db.lock().unwrap();
            let _ = c.execute_batch(SCHEMA);
            let list = super::admin_api::machine_list_pub(&c).unwrap_or_default();
            let mut changes = Vec::new();
            for m in &list {
                let (id, name, status) = (m["id"].as_i64().unwrap_or(0), m["name"].as_str().unwrap_or("?").to_string(), m["status"].as_str().unwrap_or(""));
                // A problem the machine reports itself (a failed engine check, a
                // full disk): once when it appears, and once when it is over.
                let k = format!("machine:{id}:problem");
                let noted = c.query_row("SELECT 1 FROM notices WHERE key = ?1", [&k], |_| Ok(())).optional().ok().flatten().is_some();
                match m["problem"].as_str().filter(|_| status != "offline") {
                    Some(p) if !noted => {
                        let _ = c.execute("INSERT OR REPLACE INTO notices (key, at) VALUES (?1, ?2)", params![k, db::now()]);
                        db::event(&c, "warning", &format!("{name}: {p}"));
                        changes.push((format!("{name} has a problem"), p.chars().take(180).collect(), format!("machine-{id}")));
                    }
                    None if noted && status != "offline" => {
                        let _ = c.execute("DELETE FROM notices WHERE key = ?1", [&k]);
                        changes.push((format!("{name} is fine again"), format!("It is {status}."), format!("machine-{id}")));
                    }
                    _ => {}
                }
                for bad_state in ["quiet", "offline"] {
                    let k = format!("machine:{id}:{bad_state}");
                    let noted = c.query_row("SELECT 1 FROM notices WHERE key = ?1", [&k], |_| Ok(())).optional().ok().flatten().is_some();
                    if status == bad_state && !noted {
                        let _ = c.execute("INSERT OR REPLACE INTO notices (key, at) VALUES (?1, ?2)", params![k, db::now()]);
                        changes.push((format!("{name} is {bad_state}"), if bad_state == "quiet" { "It says it is working but has sent nothing for 30 minutes." } else { "No contact for 10 minutes." }.to_string(), format!("machine-{id}")));
                    } else if status != bad_state && noted && (status == "working" || status == "idle" || status == "paused") {
                        let _ = c.execute("DELETE FROM notices WHERE key = ?1", [&k]);
                        changes.push((format!("{name} is back"), format!("It is {status} again."), format!("machine-{id}")));
                    }
                }
            }
            let disk_pct = super::admin_api::disk_usage(&app.cfg.data_dir)
                .and_then(|d| Some(100.0 * d["used"].as_f64()? / d["total"].as_f64()?));
            let summary = {
                use chrono::Timelike;
                let now = chrono::Local::now();
                (now.hour() == 8 && last_summary_day != Some(now.date_naive())).then(|| {
                    let today: i64 = list.iter().map(|m| m["positions_today"].as_i64().unwrap_or(0)).sum();
                    let yesterday: i64 = c
                        .query_row("SELECT COALESCE(SUM(positions), 0) FROM uploads WHERE at >= ?1 - 86400 AND at < ?1", [db::now() - (now.hour() as i64) * 3600], |r| r.get(0))
                        .unwrap_or(0);
                    let working = list.iter().filter(|m| m["status"] == "working").count();
                    (now.date_naive(), format!("Yesterday {} positions; {working} of {} machines working now{}.", crate::client::commands::human(yesterday as u64), list.len(),
                        if today > 0 { format!(", {} so far today", crate::client::commands::human(today as u64)) } else { String::new() }))
                })
            };
            (changes, disk_pct, summary)
        };
        for (title, body, tag) in changes {
            notify(&app, &title, &body, "/#machines", &tag, false).await;
        }
        if let Some(p) = disk_pct {
            let day = chrono::Local::now().date_naive().to_string();
            let k = format!("disk:{day}");
            let first = p > 80.0 && app.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices (key, at) VALUES (?1, ?2)", params![k, db::now()]).unwrap_or(0) == 1;
            if first {
                notify(&app, "Farm disk is getting full", &format!("{p:.0}% used. Data already on Hugging Face is freed automatically above {:.0}%.", app.cfg.free_at_percent), "/#backups", "disk", false).await;
            }
        }
        if let Some((day, text)) = summary {
            last_summary_day = Some(day);
            notify(&app, "IronFarm today", &text, "/#overview", "daily", true).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example of RFC 8291, section 5.
    #[test]
    fn rfc8291_example() {
        let d = |s: &str| B64.decode(s).unwrap();
        let as_secret = SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let ua_public = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt(b"When I grow up, I want to be a watermelon", &ua_public, &auth, salt, &as_secret).unwrap();
        assert_eq!(
            B64.encode(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }
}
