//! Nightly backups to the Hugging Face dataset, and freeing disk space.
//!
//! Each machine's file for a run is pushed in parts of whole games, as
//! `<generation>/<generation>-fNN-pNNN.games.zst` (NN: the machine's number in
//! that run). tools/hf_push.py does the upload (one commit with the manifest);
//! this side computes every part's SHA-256 itself and records it as backed up
//! only when the hub's manifest holds the same bytes and checksum.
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

/// At most this much of one file goes into one part.
const PART_MAX: u64 = 1 << 30;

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

/// Pushes everything waiting (at least `min_bytes` per file, or any for ended runs).
pub async fn run(app: Shared, reason: &str) -> Result<Value> {
    if BUSY.swap(true, Ordering::SeqCst) {
        bail!("a backup is already running");
    }
    let r = run_inner(&app, reason).await;
    BUSY.store(false, Ordering::SeqCst);
    match &r {
        Ok(v) => {
            let c = app.db.lock().unwrap();
            let summary = v["summary"].as_str().unwrap_or("");
            db::event(&c, "info", &format!("backup: {summary}"));
            let _ = c.execute("INSERT INTO backup_runs (at, reason, ok, summary) VALUES (?1, ?2, 1, ?3)", params![db::now(), reason, summary]);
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
            let mut start = backed_up;
            let mut part = parts;
            while start < bytes {
                let want = (bytes - start).min(PART_MAX);
                let length = if want == bytes - start { want } else { whole_prefix(&file_of(app, &run, mid), start - base, want)? };
                if length == 0 { break; }
                part += 1;
                pending.push(Pending { run_id, run: run.clone(), mid, start, length, base, part, index });
                start += length;
            }
        }
        (pending, gens)
    };
    if pending.is_empty() {
        return Ok(json!({ "parts": 0, "summary": format!("nothing waiting ({reason})") }));
    }
    let parts: Vec<Value> = pending.iter().map(|p| {
        let g = generation(&p.run);
        json!({ "src": file_of(app, &p.run, p.mid), "start": p.start - p.base, "length": p.length,
                "path": format!("{g}/{g}-f{:02}-p{:03}.games", p.index, p.part), "generation": g,
                "run": format!("{g}-f{:02}", p.index), "part": p.part })
    }).collect();
    let dir = app.cfg.data_dir.join("backup");
    std::fs::create_dir_all(&dir)?;
    let plan = dir.join("plan.json");
    std::fs::write(&plan, serde_json::to_vec_pretty(&json!({ "repo": repo, "parts": parts, "generations": gens,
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
    // Verify every part against our own checksum before recording it.
    let mut ok = 0;
    let mut pushed = 0u64;
    for (p, r) in pending.iter().zip(result["parts"].as_array().cloned().unwrap_or_default()) {
        let (sha, n) = slice_sha(&file_of(app, &p.run, p.mid), p.start - p.base, p.length)?;
        let path = r["path"].as_str().unwrap_or_default().to_string();
        let good = r["hub_sha256"].as_str() == Some(sha.as_str()) && r["hub_bytes"].as_u64() == Some(n)
            && r["hub_zst_bytes"].as_u64().is_some() && r["hub_zst_bytes"] == r["zst_bytes"];
        let c = app.db.lock().unwrap();
        c.execute(
            "INSERT INTO backups (at, path, bytes, zst_bytes, games, positions, ok, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![db::now(), path, n as i64, r["zst_bytes"].as_i64(), r["games"].as_i64(), r["positions"].as_i64(), good,
                if good { None } else { Some("the hub's copy does not match") }],
        )?;
        if !good {
            bail!("{path}: the hub's manifest does not match the farm's copy; nothing more recorded");
        }
        c.execute("UPDATE sent SET backed_up = ?1, parts = ?2 WHERE run_id = ?3 AND machine_id = ?4",
            params![(p.start + p.length) as i64, p.part, p.run_id, p.mid])?;
        ok += 1;
        pushed += n;
    }
    let app2 = app.clone();
    let freed = tokio::task::spawn_blocking(move || free_space(&app2)).await??;
    Ok(json!({ "parts": ok, "bytes": pushed, "hub_positions": result["hub_positions"], "hub_games": result["hub_games"], "freed": freed,
        "summary": format!("{ok} part{} ({}) pushed and verified{}", if ok == 1 { "" } else { "s" }, crate::client::commands::size(pushed),
            if freed > 0 { format!("; freed {} of backed-up data", crate::client::commands::size(freed)) } else { String::new() }) }))
}

/// The longest prefix of whole games within `want` bytes from `start` of a file.
fn whole_prefix(path: &PathBuf, start: u64, want: u64) -> Result<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(want as usize);
    f.take(want).read_to_end(&mut buf)?;
    Ok(crate::proto::whole_games(&buf).0 as u64)
}

fn slice_sha(path: &PathBuf, start: u64, length: u64) -> Result<(String, u64)> {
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
    Ok((hex::encode(h.finalize()), length))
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
    std::fs::rename(&tmp, &path)?;
    let c = app.db.lock().unwrap();
    c.execute("UPDATE sent SET base = ?1 WHERE run_id = ?2 AND machine_id = ?3", params![backed_up, run_id, mid])?;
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

/// Runs the backup daily at `backup_time` (local), when Hugging Face is set up.
pub async fn schedule(app: Shared) {
    let mut done_on = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if app.cfg.hf_repo.is_none() {
            continue;
        }
        let now = chrono::Local::now();
        if now.format("%H:%M").to_string() == app.cfg.backup_time && done_on != Some(now.date_naive()) {
            done_on = Some(now.date_naive());
            let _ = run(app.clone(), "nightly").await;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn generations() {
        assert_eq!(super::generation("gen17"), "gen17");
        assert_eq!(super::generation("gen17b"), "gen17");
        assert_eq!(super::generation("gen18-shard"), "gen18");
        assert_eq!(super::generation("test"), "test");
    }
}
