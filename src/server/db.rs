//! The server's SQLite database: keys, machines, runs, files, what each machine
//! has sent per run, every upload (for the rate charts) and an event log.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS admin (id INTEGER PRIMARY KEY CHECK (id = 1), key_hash TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS keys (
  id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, hash TEXT UNIQUE NOT NULL,
  created INTEGER NOT NULL, revoked INTEGER, may_test INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS machines (
  id INTEGER PRIMARY KEY, key_id INTEGER NOT NULL REFERENCES keys(id), name TEXT NOT NULL,
  hello TEXT NOT NULL, first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL, last_upload INTEGER,
  paused INTEGER NOT NULL DEFAULT 0, UNIQUE (key_id, name));
CREATE TABLE IF NOT EXISTS files (
  sha256 TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, platform TEXT, version TEXT,
  bytes INTEGER NOT NULL, added INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, net_sha TEXT NOT NULL REFERENCES files(sha256),
  engine_version TEXT NOT NULL, bench INTEGER NOT NULL, nodes INTEGER NOT NULL, options TEXT NOT NULL,
  state TEXT NOT NULL, created INTEGER NOT NULL, ended INTEGER);
CREATE TABLE IF NOT EXISTS sent (
  run_id INTEGER NOT NULL REFERENCES runs(id), machine_id INTEGER NOT NULL REFERENCES machines(id),
  bytes INTEGER NOT NULL DEFAULT 0, games INTEGER NOT NULL DEFAULT 0, positions INTEGER NOT NULL DEFAULT 0,
  backed_up INTEGER NOT NULL DEFAULT 0, parts INTEGER NOT NULL DEFAULT 0, hf_index INTEGER,
  PRIMARY KEY (run_id, machine_id));
CREATE TABLE IF NOT EXISTS uploads (
  id INTEGER PRIMARY KEY, run_id INTEGER NOT NULL, machine_id INTEGER NOT NULL, at INTEGER NOT NULL,
  bytes INTEGER NOT NULL, games INTEGER NOT NULL, positions INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS uploads_at ON uploads (at);
CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, level TEXT NOT NULL, text TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, hash TEXT NOT NULL, created INTEGER NOT NULL, last_login INTEGER);
CREATE TABLE IF NOT EXISTS sessions (
  hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created INTEGER NOT NULL, expires INTEGER NOT NULL, ip TEXT);
CREATE TABLE IF NOT EXISTS login_failures (ip TEXT NOT NULL, at INTEGER NOT NULL);
";

pub fn open(path: &std::path::Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch(SCHEMA)?;
    // Columns added after 0.1 (ignored when they exist).
    c.execute_batch(super::backup::SCHEMA)?;
    for (table, col) in [("files", "url TEXT"), ("runs", "note TEXT"), ("sent", "base INTEGER NOT NULL DEFAULT 0"), ("sent", "lost INTEGER NOT NULL DEFAULT 0"),
        // The machine's installation id, when it was last at work, and a freeing of disk space in progress.
        ("machines", "install TEXT"), ("machines", "last_worked INTEGER"), ("sent", "freeing INTEGER"),
        // Limits the owner wants for a machine that allows it (proto::WantedLimits as JSON).
        ("machines", "wanted TEXT")] {
        let _ = c.execute(&format!("ALTER TABLE {table} ADD COLUMN {col}"), []);
    }
    Ok(c)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn event(c: &Connection, level: &str, text: &str) {
    let _ = c.execute("INSERT INTO events (at, level, text) VALUES (?1, ?2, ?3)", params![now(), level, text]);
}

/// The admin key's hash, creating a key on first start: returns the new key
/// (to print once) when one was made.
pub fn ensure_admin(c: &Connection) -> Result<Option<String>> {
    let have: Option<String> = c.query_row("SELECT key_hash FROM admin WHERE id = 1", [], |r| r.get(0)).optional()?;
    if have.is_some() {
        return Ok(None);
    }
    let key = crate::proto::new_key("ifa_");
    c.execute("INSERT INTO admin (id, key_hash, created) VALUES (1, ?1, ?2)", params![crate::proto::key_hash(&key), now()])?;
    Ok(Some(key))
}

pub fn is_admin(c: &Connection, key: &str) -> bool {
    c.query_row("SELECT 1 FROM admin WHERE id = 1 AND key_hash = ?1", [crate::proto::key_hash(key)], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

/// The machine key's id, or None if unknown or revoked.
pub fn machine_key(c: &Connection, key: &str) -> Option<(i64, String)> {
    c.query_row(
        "SELECT id, name FROM keys WHERE hash = ?1 AND revoked IS NULL",
        [crate::proto::key_hash(key)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

pub struct RunRow {
    pub id: i64,
    pub name: String,
    pub net_sha: String,
    pub engine_version: String,
    pub bench: i64,
    pub nodes: i64,
    pub options: String,
    pub state: String,
}

pub fn active_run(c: &Connection) -> Option<RunRow> {
    c.query_row(
        "SELECT id, name, net_sha, engine_version, bench, nodes, options, state FROM runs WHERE state IN ('active', 'paused') ORDER BY id DESC LIMIT 1",
        [],
        |r| {
            Ok(RunRow {
                id: r.get(0)?,
                name: r.get(1)?,
                net_sha: r.get(2)?,
                engine_version: r.get(3)?,
                bench: r.get(4)?,
                nodes: r.get(5)?,
                options: r.get(6)?,
                state: r.get(7)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

pub fn run_id(c: &Connection, name: &str) -> Option<i64> {
    c.query_row("SELECT id FROM runs WHERE name = ?1", [name], |r| r.get(0)).optional().ok().flatten()
}
