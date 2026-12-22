//! Nightly backups to the Hugging Face dataset, and freeing disk space.
//!
//! Each machine's file for a run is pushed in parts of whole games, as
//! `<generation>/<generation>-fNN-pNNN.games.zst` (NN: the machine's number in
//! that run). tools/hf_push.py cuts the parts and uploads them (one commit with
//! the manifest); this side computes every part's SHA-256 itself and records it
//! as backed up only when the hub's manifest holds the same bytes and checksum.
//!
//! Deleting: nothing is deleted while the disk is under `free_at_percent`;
//! above it, the oldest data already verified on Hugging Face is freed. A file
//! keeps its place in the machine's numbering (`base`), so freed games are
//! never sent again.

use super::{App, Shared, db};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS backups (
  id INTEGER PRIMARY KEY, at INTEGER NOT NULL, path TEXT NOT NULL, bytes INTEGER NOT NULL, zst_bytes INTEGER,
  games INTEGER, positions INTEGER, ok INTEGER NOT NULL, note TEXT);
CREATE TABLE IF NOT EXISTS backup_runs (
  id INTEGER PRIMARY KEY, at INTEGER NOT NULL, reason TEXT NOT NULL, ok INTEGER NOT NULL, summary TEXT NOT NULL);
";

/// At most this much of one file goes into one part (the helper holds one in
/// memory, with its compressed copy).
const PART_MAX: u64 = 256 << 20;
/// A nightly backup that failed is tried again this many times…
const RETRIES: u32 = 3;
/// …this long apart.
const RETRY_AFTER: i64 = 30 * 60;

static BUSY: AtomicBool = AtomicBool::new(false);

pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

pub fn file_of(app: &App, run: &str, mid: i64) -> PathBuf {
    app.cfg.data_dir.join("runs").join(run).join(format!("{mid}.games"))
}

/// The generation a run's data belongs to: "gen18" for runs called gen18 or gen18b.
pub fn generation(run: &str) -> String {
    let digits: String = run.chars().skip(3).take_while(|c| c.is_ascii_digit()).collect();
    if run.starts_with("gen") && !digits.is_empty() { format!("gen{digits}") } else { run.to_string() }
}

/// run id, run, machine, bytes, backed up, parts, HF index, base, state, created, ended, nodes, net
type SentRow = (i64, String, i64, u64, u64, i64, Option<i64>, u64, String, i64, Option<i64>, i64, String);

struct Pending { run_id: i64, run: String, mid: i64, start: u64, length: u64, base: u64, part: i64, index: i64 }

/// One backup at a time, also when one ends in an error or a panic.
struct Busy;
impl Drop for Busy {
    fn drop(&mut self) { BUSY.store(false, Ordering::SeqCst); }
}

/// Pushes everything waiting (at least `min_bytes` per file, or any for ended runs).
pub async fn run(app: Shared, reason: &str) -> Result<Value> {
    if BUSY.swap(true, Ordering::SeqCst) {
        bail!("a backup is already running");
    }
    let busy = Busy;
    let r = run_inner(&app, reason).await;
    drop(busy);
    match &r {
        Ok(v) => {
            let summary = v["summary"].as_str().unwrap_or("");
            let skipped = v["skipped"].as_u64().unwrap_or(0) > 0;
            {
                let c = app.db.lock().unwrap();
                db::event(&c, if skipped { "warning" } else { "info" }, &format!("backup: {summary}"));
                let _ = c.execute("INSERT INTO backup_runs (at, reason, ok, summary) VALUES (?1, ?2, ?3, ?4)", params![db::now(), reason, !skipped, summary]);
            }
            if skipped {
                super::push::notify(&app, "Backup incomplete", &summary.chars().take(180).collect::<String>(), "/#backups", "backup", false).await;
            }
        }
        Err(e) => {
            let msg = format!("{e:#}");
            {
                let c = app.db.lock().unwrap();
                db::event(&c, "warning", &format!("backup failed: {msg}"));
                let _ = c.execute("INSERT INTO backup_runs (at, reason, ok, summary) VALUES (?1, ?2, 0, ?3)", params![db::now(), reason, msg]);
            }
            super::push::notify(&app, "Backup failed", &msg.chars().take(180).collect::<String>(), "/#backups", "backup", false).await;
        }
    }
    r
}

async fn run_inner(app: &Shared, reason: &str) -> Result<Value> {
    let repo = app.cfg.hf_repo.clone().context("no hf_repo in the settings")?;
    let token = std::env::var("HF_TOKEN").ok().filter(|t| !t.is_empty()).context("HF_TOKEN is not set")?;
    let min = app.cfg.backup_min_bytes;
    // Plan: each file's unpushed whole games, in parts of at most PART_MAX.
    let (pending, gens) = {
        let c = app.db.lock().unwrap();
        c.execute_batch(SCHEMA)?;
        let mut st = c.prepare(
            "SELECT s.run_id, r.name, s.machine_id, s.bytes, s.backed_up, s.parts, s.hf_index, s.base, r.state, r.created, r.ended, r.nodes, f.name
             FROM sent s JOIN runs r ON r.id = s.run_id JOIN files f ON f.sha256 = r.net_sha ORDER BY r.created, s.machine_id",
        )?;
        let rows: Vec<SentRow> = st
            .query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get::<_, i64>(3)? as u64, x.get::<_, i64>(4)? as u64, x.get(5)?, x.get(6)?,
                x.get::<_, i64>(7)? as u64, x.get(8)?, x.get(9)?, x.get(10)?, x.get(11)?, x.get(12)?)))?
            .collect::<Result<_, _>>()?;
        let mut pending = Vec::new();
        let mut gens = serde_json::Map::new();
        for (run_id, run, mid, bytes, backed_up, parts, index, base, state, created, ended, nodes, net) in rows {
            let waiting = bytes.saturating_sub(backed_up);
            if waiting == 0 || (waiting < min && state != "ended") {
                continue;
            }
            let index = match index {
                Some(i) => i,
                None => {
                    // Numbers are unique within a generation (several runs can
                    // share one, e.g. gen17 and gen17b): file names on the hub
                    // carry only the generation.
                    let g = generation(&run);
                    let mut st = c.prepare("SELECT r.name, s.hf_index FROM sent s JOIN runs r ON r.id = s.run_id WHERE s.hf_index IS NOT NULL")?;
                    let used: Vec<(String, i64)> = st.query_map([], |x| Ok((x.get(0)?, x.get(1)?)))?.collect::<Result<_, _>>()?;
                    let next = used.iter().filter(|(r, _)| generation(r) == g).map(|(_, i)| *i).max().unwrap_or(0) + 1;
                    c.execute("UPDATE sent SET hf_index = ?1 WHERE run_id = ?2 AND machine_id = ?3", params![next, run_id, mid])?;
                    next
                }
            };
            let fmt = |t: i64| { use chrono::TimeZone; chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%b %-d").to_string()).unwrap_or_default() };
            gens.insert(generation(&run), json!({ "dates": format!("{} – {}", fmt(created), ended.map(fmt).unwrap_or_else(|| "now".into())), "net": net, "nodes": nodes }));
            pending.push(Pending { run_id, run, mid, start: backed_up, length: bytes - backed_up, base, part: parts + 1, index });
        }
        (pending, gens)
    };
    if pending.is_empty() {
        return Ok(json!({ "parts": 0, "summary": format!("nothing waiting ({reason})") }));
    }
    let files: Vec<Value> = pending.iter().map(|p| {
        let g = generation(&p.run);
        json!({ "src": file_of(app, &p.run, p.mid), "start": p.start - p.base, "length": p.length,
                "prefix": format!("{g}/{g}-f{:02}", p.index), "generation": g,
                "run": format!("{g}-f{:02}", p.index), "part": p.part })
    }).collect();
    let dir = app.cfg.data_dir.join("backup");
    std::fs::create_dir_all(&dir)?;
    let plan = dir.join("plan.json");
    std::fs::write(&plan, serde_json::to_vec_pretty(&json!({ "repo": repo, "files": files, "part_max": PART_MAX, "generations": gens,
        "card_template": app.cfg.data_dir.join("hf-card-template.md"), "work_dir": dir }))?)?;
    let out = tokio::time::timeout(std::time::Duration::from_secs(6 * 3600),
        tokio::process::Command::new(&app.cfg.python).arg(&app.cfg.hf_helper).arg(&plan)
            .env("HF_TOKEN", token).env("HF_HOME", dir.join("hf-cache")).kill_on_drop(true).output())
        .await.context("the upload took over 6 hours")?
        .with_context(|| format!("running {} {}", app.cfg.python, app.cfg.hf_helper.display()))?;
    if !out.status.success() {
        bail!("upload failed: {}", String::from_utf8_lossy(&out.stderr).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no message"));
    }
    let result: Value = serde_json::from_slice(&out.stdout).context("reading the upload's result")?;
    let app2 = app.clone();
    let hub = (result["hub_positions"].clone(), result["hub_games"].clone());
    let (parts, pushed, trouble) = tokio::task::spawn_blocking(move || record(&app2, &pending, &result)).await??;
    let skipped = trouble.len();
    let mut summary = format!("{parts} part{} ({}) pushed and verified", if parts == 1 { "" } else { "s" }, crate::client::commands::size(pushed));
    if skipped > 0 {
        summary += &format!("; {skipped} file{} skipped: {}", if skipped == 1 { "" } else { "s" }, trouble.join("; "));
    }
    Ok(json!({ "parts": parts, "bytes": pushed, "hub_positions": hub.0, "hub_games": hub.1, "skipped": skipped, "summary": summary }))
}

/// Verifies every part against our own checksum before recording it: (parts,
/// bytes, what went wrong with which file).
fn record(app: &App, pending: &[Pending], result: &Value) -> Result<(usize, u64, Vec<String>)> {
    let (mut ok, mut pushed, mut trouble) = (0, 0u64, Vec::new());
    let files = result["files"].as_array().context("the helper reported no files")?;
    for (p, r) in pending.iter().zip(files) {
        let mut at = p.start;
        let mut error = r["error"].as_str().map(String::from);
        for part in r["parts"].as_array().into_iter().flatten() {
            let path = part["path"].as_str().unwrap_or_default().to_string();
            let (start, n) = (part["start"].as_u64().unwrap_or(u64::MAX), part["length"].as_u64().unwrap_or(0));
            if start != at - p.base || n == 0 || at + n > p.start + p.length {
                error = Some(format!("{path} is not where it should be"));
                break;
            }
            let sha = slice_sha(&file_of(app, &p.run, p.mid), start, n)?;
            let good = part["hub_sha256"].as_str() == Some(sha.as_str()) && part["hub_bytes"].as_u64() == Some(n)
                && part["hub_zst_bytes"].as_u64().is_some() && part["hub_zst_bytes"] == part["zst_bytes"];
            let c = app.db.lock().unwrap();
            c.execute(
                "INSERT INTO backups (at, path, bytes, zst_bytes, games, positions, ok, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![db::now(), path, n as i64, part["zst_bytes"].as_i64(), part["games"].as_i64(), part["positions"].as_i64(), good,
                    match (good, part["found"] == true) { (false, _) => Some("the hub's copy does not match"), (_, true) => Some("was on the hub already"), _ => None }],
            )?;
            if !good {
                error = Some(format!("{path}: the hub's manifest does not match the farm's copy"));
                break;
            }
            at += n;
            c.execute("UPDATE sent SET backed_up = ?1, parts = ?2 WHERE run_id = ?3 AND machine_id = ?4",
                params![at as i64, part["part"].as_i64(), p.run_id, p.mid])?;
            ok += 1;
            pushed += n;
        }
        if let Some(e) = error {
            trouble.push(format!("{} (machine {}): {e}", p.run, p.mid));
        }
    }
    Ok((ok, pushed, trouble))
}

fn slice_sha(path: &PathBuf, start: u64, length: u64) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut h = Sha256::new();
    let (mut left, mut buf) = (length, vec![0u8; 1 << 20]);
    while left > 0 {
        let n = f.read(&mut buf[..left.min(1 << 20) as usize])?;
        if n == 0 { bail!("{}: shorter than expected", path.display()); }
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(hex::encode(h.finalize()))
}

/// Drops the verified part of a file from disk (everything before backed_up).
/// Returns the bytes freed. Holds the append lock so no upload interleaves.
pub fn free_verified(app: &App, run_id: i64, run: &str, mid: i64) -> Result<u64> {
    let _guard = app.append.lock().unwrap();
    let (base, backed_up): (i64, i64) = app.db.lock().unwrap()
        .query_row("SELECT base, backed_up FROM sent WHERE run_id = ?1 AND machine_id = ?2", params![run_id, mid], |x| Ok((x.get(0)?, x.get(1)?)))?;
    if backed_up <= base {
        return Ok(0);
    }
    let path = file_of(app, run, mid);
    let drop = (backed_up - base) as u64;
    let tmp = path.with_extension("games.part");
    {
        use std::io::{Seek, SeekFrom};
        let mut src = std::fs::File::open(&path)?;
        src.seek(SeekFrom::Start(drop))?;
        let mut dst = std::fs::File::create(&tmp)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
    }
    // Noted first: after a crash in between, `store::repair` sees from the
    // files which side of the rename it was.
    let note = |sql: &str| app.db.lock().unwrap().execute(sql, params![backed_up, run_id, mid]);
    note("UPDATE sent SET freeing = ?1 WHERE run_id = ?2 AND machine_id = ?3")?;
    std::fs::rename(&tmp, &path)?;
    super::store::sync_dir(&path);
    note("UPDATE sent SET base = ?1, freeing = NULL WHERE run_id = ?2 AND machine_id = ?3")?;
    let c = app.db.lock().unwrap();
    db::event(&c, "info", &format!("freed {:.1} MB of {run} (machine {mid}), already verified on Hugging Face", drop as f64 / 1e6));
    Ok(drop)
}

/// Deletes a machine's whole file for a run, by hand. Games not yet verified on
/// Hugging Face are counted as `lost` (the dashboard asks for the run's name first).
pub fn delete_file(app: &App, run_id: i64, run: &str, mid: i64) -> Result<(u64, u64)> {
    let _guard = app.append.lock().unwrap();
    let c = app.db.lock().unwrap();
    let (bytes, base, backed_up): (i64, i64, i64) =
        c.query_row("SELECT bytes, base, backed_up FROM sent WHERE run_id = ?1 AND machine_id = ?2", params![run_id, mid], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?;
    let path = file_of(app, run, mid);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let lost = (bytes - backed_up).max(0);
    c.execute("UPDATE sent SET base = ?1, backed_up = ?1, lost = lost + ?2 WHERE run_id = ?3 AND machine_id = ?4", params![bytes, lost, run_id, mid])?;
    db::event(&c, if lost > 0 { "warning" } else { "info" }, &format!("deleted {:.1} MB of {run} (machine {mid}) by hand{}", (bytes - base) as f64 / 1e6,
        if lost > 0 { format!("; {:.1} MB of it was not on Hugging Face", lost as f64 / 1e6) } else { String::new() }));
    Ok(((bytes - base) as u64, lost as u64))
}

/// Above `free_at_percent` disk use, frees the oldest verified data until 5% under it.
pub fn free_space(app: &App) -> Result<u64> {
    let used = |app: &App| super::admin_api::disk_usage(&app.cfg.data_dir).and_then(|d| Some(100.0 * d["used"].as_f64()? / d["total"].as_f64()?));
    let Some(pct) = used(app) else { return Ok(0) };
    if pct < app.cfg.free_at_percent {
        return Ok(0);
    }
    let rows: Vec<(i64, String, i64)> = {
        let c = app.db.lock().unwrap();
        let mut st = c.prepare("SELECT s.run_id, r.name, s.machine_id FROM sent s JOIN runs r ON r.id = s.run_id WHERE s.backed_up > s.base ORDER BY r.created, s.machine_id")?;
        st.query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?.collect::<Result<_, _>>()?
    };
    let mut freed = 0;
    for (run_id, run, mid) in rows {
        if used(app).is_some_and(|p| p < app.cfg.free_at_percent - 5.0) {
            break;
        }
        freed += free_verified(app, run_id, &run, mid)?;
    }
    Ok(freed)
}

/// The latest time the nightly backup should have run by `now` (unix time).
fn due(now: chrono::DateTime<chrono::Local>, at: &str) -> Option<i64> {
    use chrono::TimeZone;
    let t = chrono::NaiveTime::parse_from_str(at, "%H:%M").ok()?;
    (0..3).find_map(|back| {
        let d = now.date_naive().checked_sub_days(chrono::Days::new(back))?;
        // A time the clocks skip that night counts as an hour later.
        let x = chrono::Local.from_local_datetime(&d.and_time(t)).earliest().or_else(|| chrono::Local.from_local_datetime(&(d.and_time(t) + chrono::Duration::hours(1))).earliest())?;
        (x <= now).then(|| x.timestamp())
    })
}

/// Whether to back up now, from the nights done so far (time, ok), newest
/// first: once after each `backup_time`, also when the farm was down then, and
/// again after a failure.
fn wants_backup(now: i64, due: i64, nights: &[(i64, bool)]) -> bool {
    let tries: Vec<_> = nights.iter().take_while(|n| n.0 >= due).collect();
    match tries.first() {
        None => true,
        Some((_, true)) => false,
        Some((at, false)) => tries.len() as u32 <= RETRIES && now - at >= RETRY_AFTER,
    }
}

/// Every half minute: the nightly backup when it is due, and (every ten
/// minutes, whatever the backups do) freeing space on a disk that is too full.
pub async fn schedule(app: Shared) {
    let mut tick = 0u32;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if tick.is_multiple_of(20) && !busy() {
            let app2 = app.clone();
            let freed = tokio::task::spawn_blocking(move || free_space(&app2)).await;
            if let Ok(Err(e)) = freed {
                db::event(&app.db.lock().unwrap(), "warning", &format!("could not free disk space: {e:#}"));
            }
        }
        tick = tick.wrapping_add(1);
        if app.cfg.hf_repo.is_none() || std::env::var("HF_TOKEN").map(|t| t.is_empty()).unwrap_or(true) || busy() {
            continue;
        }
        let Some(due) = due(chrono::Local::now(), &app.cfg.backup_time) else { continue };
        let nights: Vec<(i64, bool)> = {
            let c = app.db.lock().unwrap();
            c.prepare("SELECT at, ok FROM backup_runs WHERE reason = 'nightly' ORDER BY at DESC LIMIT 8")
                .and_then(|mut st| st.query_map([], |x| Ok((x.get(0)?, x.get(1)?)))?.collect()).unwrap_or_default()
        };
        if wants_backup(db::now(), due, &nights) {
            let _ = run(app.clone(), "nightly").await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RETRY_AFTER, due, wants_backup};

    #[test]
    fn nights_are_not_missed() {
        use chrono::TimeZone;
        let at = |d, h, m| chrono::Local.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap();
        assert_eq!(due(at(21, 4, 39), "04:40"), Some(at(20, 4, 40).timestamp()));
        assert_eq!(due(at(21, 4, 40), "04:40"), Some(at(21, 4, 40).timestamp()));
        assert_eq!(due(at(21, 23, 0), "04:40"), Some(at(21, 4, 40).timestamp()));
        assert_eq!(due(at(21, 23, 0), "nonsense"), None);
        let d = 1_000_000;
        assert!(wants_backup(d + 10, d, &[]));
        assert!(wants_backup(d + 10, d, &[(d - 80_000, true)]), "tonight's is due");
        assert!(wants_backup(d + 50_000, d, &[(d - 80_000, true)]), "made up when the farm was down");
        assert!(!wants_backup(d + 500, d, &[(d + 100, true), (d - 80_000, true)]));
        let r = RETRY_AFTER;
        assert!(!wants_backup(d + 500, d, &[(d + 100, false)]), "not at once");
        assert!(wants_backup(d + 100 + r, d, &[(d + 100, false)]));
        assert!(wants_backup(d + 200 + 3 * r, d, &[(d + 100 + 2 * r, false), (d + 100 + r, false), (d + 100, false)]));
        let four = [(d + 100 + 3 * r, false), (d + 100 + 2 * r, false), (d + 100 + r, false), (d + 100, false)];
        assert!(!wants_backup(d + 40_000, d, &four), "then not until the next night");
    }

    #[test]
    fn generations() {
        assert_eq!(super::generation("gen17"), "gen17");
        assert_eq!(super::generation("gen17b"), "gen17");
        assert_eq!(super::generation("gen18-shard"), "gen18");
        assert_eq!(super::generation("test"), "test");
    }
}
