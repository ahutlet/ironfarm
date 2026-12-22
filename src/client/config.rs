//! The client's two files in its folder: `config.json` (the key, the farm's
//! address, this machine's name, the owner's limits, a pause) and
//! `state.json` (what the running worker is doing, for `status` and the page),
//! plus `activity.log`, one line per event.

use crate::proto::Limits;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    pub server: String,
    pub key: String,
    pub name: String,
    pub limits: Limits,
    /// Unix time until which this machine is paused; i64::MAX: until resumed.
    pub paused_until: Option<i64>,
    /// The owner lets the farm run engine builds that are not in a published
    /// IronRook release (its own test builds).
    #[serde(default)]
    pub custom_builds: bool,
    /// `ironfarm leave` was asked for: finish, send everything, forget the key.
    #[serde(default)]
    pub leaving: bool,
}

/// `install.json`: this installation's random id and the farm its games went
/// to. Kept when the machine leaves or joins again, so the farm knows it.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Install {
    pub id: String,
    pub server: String,
}

impl Install {
    fn path() -> PathBuf { super::sys::data_dir().join("install.json") }

    pub fn load() -> Result<Option<Install>> {
        match std::fs::read(Self::path()) {
            Ok(b) => Ok(serde_json::from_slice(&b).ok().filter(|i: &Install| !i.id.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> { write_private(&Self::path(), &serde_json::to_vec_pretty(self)?) }

    /// The id, made on first use (and a new one with `fresh`).
    pub fn ensure(server: &str, fresh: bool) -> Result<Install> {
        if let Some(i) = Self::load()?.filter(|_| !fresh) {
            return Ok(i);
        }
        let i = Install { id: crate::proto::new_key("im_"), server: server.into() };
        i.save()?;
        Ok(i)
    }
}

/// Writes a file whole or not at all (temp file, flush, rename), private to
/// this user on Unix.
pub fn write_private(p: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("json.part");
    let mut f = std::fs::File::create(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, p)?;
    Ok(())
}

impl Config {
    pub fn path() -> PathBuf { super::sys::data_dir().join("config.json") }

    pub fn load() -> Result<Option<Config>> {
        match std::fs::read_to_string(Self::path()) {
            Ok(s) => Ok(Some(serde_json::from_str(&s).context("reading config.json")?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> { write_private(&Self::path(), &serde_json::to_vec_pretty(self)?) }

    /// The threads the farm may use: the owner's limit, or all of them.
    pub fn threads(&self, total: u32) -> u32 {
        self.limits.threads.unwrap_or(total).clamp(1, total.max(1))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Status {
    pub updated: i64,
    pub version: String,
    pub machine: String,
    pub server: String,
    pub working: bool,
    pub why_idle: Option<String>,
    /// Something to look at: a failed engine check, a full disk.
    #[serde(default)]
    pub problem: Option<String>,
    pub run: Option<String>,
    pub net: Option<String>,
    pub engine: Option<String>,
    pub threads: u32,
    pub threads_total: u32,
    pub positions_per_hour: f64,
    pub positions_today: u64,
    /// Positions sent in each hour of today (local time), for the page's chart.
    pub hourly: Vec<u64>,
    /// Bytes of each run's file the farm has confirmed.
    pub sent: BTreeMap<String, u64>,
    pub sent_today_bytes: u64,
    pub waiting_bytes: u64,
    pub last_upload: Option<i64>,
    pub last_contact: Option<i64>,
    pub message: Option<String>,
    pub cpu: String,
    pub build: Option<String>,
    pub data_dir: String,
}

impl Status {
    pub fn path() -> PathBuf { super::sys::data_dir().join("state.json") }
    pub fn load() -> Option<Status> { serde_json::from_str(&std::fs::read_to_string(Self::path()).ok()?).ok() }
    pub fn save(&self) {
        let p = Self::path();
        let tmp = p.with_extension("json.part");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

pub fn log_path() -> PathBuf { super::sys::data_dir().join("activity.log") }

/// One line in activity.log: "2026-12-28 18:41  Sent 412 games (1.6 MB), confirmed".
pub fn log(line: &str) {
    use std::io::Write;
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M");
    let text = format!("{stamp}  {line}\n");
    print!("{text}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Parses "any" or "HH:MM-HH:MM"; returns None when invalid (also when the
/// two times are the same, which would mean never).
pub fn parse_hours(s: &str) -> Option<Option<(u32, u32)>> {
    if s.trim().eq_ignore_ascii_case("any") || s.trim().is_empty() {
        return Some(None);
    }
    let (a, b) = s.split_once('-')?;
    let m = |t: &str| -> Option<u32> {
        let (h, mi) = t.trim().split_once(':')?;
        let (h, mi): (u32, u32) = (h.parse().ok()?, mi.parse().ok()?);
        (h < 24 && mi < 60).then_some(h * 60 + mi)
    };
    let (a, b) = (m(a)?, m(b)?);
    (a != b).then_some(Some((a, b)))
}

/// Whether the local time now falls in the allowed hours (ranges may wrap midnight).
pub fn within_hours(hours: &str) -> bool {
    use chrono::Timelike;
    match parse_hours(hours) {
        Some(None) | None => true,
        Some(Some((a, b))) => {
            let t = chrono::Local::now();
            let now = t.hour() * 60 + t.minute();
            if a <= b { now >= a && now < b } else { now >= a || now < b }
        }
    }
}

/// "30m", "2h", "1d" -> seconds.
pub fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = n.parse().ok()?;
    Some(n * match unit { "s" => 1, "m" => 60, "h" => 3600, "d" => 86400, _ => return None })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_thread_by_default() {
        let mut c = Config::default();
        assert_eq!((c.threads(1), c.threads(16)), (1, 16));
        c.limits.threads = Some(6);
        assert_eq!((c.threads(16), c.threads(4)), (6, 4));
    }
    #[test]
    fn hours_and_durations() {
        assert_eq!(parse_hours("22:00-08:00"), Some(Some((1320, 480))));
        assert_eq!(parse_hours("any"), Some(None));
        assert_eq!(parse_hours("25:00-08:00"), None);
        assert_eq!(parse_hours("08:00-08:00"), None);
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("30m"), Some(1800));
        assert_eq!(parse_duration("2x"), None);
    }
}
