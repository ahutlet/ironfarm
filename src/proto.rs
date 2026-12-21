//! Messages between the client and the server (docs/protocol.md), and the
//! helpers both sides need: key hashing and checking that bytes are whole games.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Limits {
    /// Most threads the farm may use here (None: all but one).
    pub threads: Option<u32>,
    /// "any" or "HH:MM-HH:MM" (may wrap past midnight).
    pub hours: String,
    /// "pause" or "run".
    pub on_battery: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct State {
    pub working: bool,
    pub run: Option<String>,
    pub threads: u32,
    pub paused_until: Option<i64>,
    pub positions_per_hour: f64,
    pub disk_free_bytes: u64,
    /// A short reason when not working: "paused", "outside its hours", "on battery", "no job".
    pub why_idle: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Hello {
    pub name: String,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub flags: Vec<String>,
    pub threads_total: u32,
    pub limits: Limits,
    pub state: State,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EngineRef {
    pub version: String,
    pub sha256: String,
    pub bytes: u64,
    /// Node count `ironrook bench EvalFile=<net>` must print.
    pub bench: u64,
    /// Where to download it (GitHub); the farm serves it when this fails.
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NetRef {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub run: String,
    pub nodes: u32,
    pub options: String,
    pub engine: EngineRef,
    pub net: NetRef,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HelloReply {
    pub machine: String,
    pub poll_seconds: u64,
    pub job: Option<Job>,
    /// Bytes of this machine's file the server holds, per run.
    pub sent: BTreeMap<String, u64>,
    /// Anything the owner should see in `ironfarm status`, e.g. "key revoked".
    pub message: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UploadReply {
    pub run: String,
    pub size: u64,
}

/// Platform names used for engine builds: what this machine can run, best first.
pub fn platforms(os: &str, arch: &str, flags: &[String]) -> Vec<String> {
    let has = |f: &str| flags.iter().any(|x| x == f);
    match (os, arch) {
        ("linux", "x86_64") => {
            let mut v = Vec::new();
            if has("avx512") { v.push("linux-avx512".into()); }
            if has("avx2") { v.push("linux-avx2".into()); }
            v
        }
        ("windows", "x86_64") if has("avx2") => vec!["windows-avx2".into()],
        ("macos", "aarch64") => vec!["macos-arm64".into()],
        ("macos", "x86_64") if has("avx2") => vec!["macos-avx2".into()],
        ("linux", "aarch64") => vec!["linux-arm64".into()],
        _ => Vec::new(),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Keys are stored and compared as SHA-256 hashes.
pub fn key_hash(key: &str) -> String {
    sha256_hex(key.trim().as_bytes())
}

/// A new random key with the given prefix ("if_" machines, "ifa_" admin).
pub fn new_key(prefix: &str) -> String {
    use rand::Rng;
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut r = rand::rng();
    let body: String = (0..24).map(|_| A[r.random_range(0..A.len())] as char).collect();
    format!("{prefix}{body}")
}

/// Length of the longest prefix of `b` made of whole games in IronRook's
/// `format=games` layout: a 34-byte header whose bytes 32..34 are the number
/// of plies (little-endian), then 4 bytes per ply. Returns (bytes, games).
pub fn whole_games(b: &[u8]) -> (usize, u64) {
    let (mut i, mut n) = (0usize, 0u64);
    while i + 34 <= b.len() {
        let plies = (b[i + 32] as usize) | ((b[i + 33] as usize) << 8);
        let end = i + 34 + 4 * plies;
        if end > b.len() {
            break;
        }
        i = end;
        n += 1;
    }
    (i, n)
}

/// Positions in whole games (one per ply, as `unpack` writes them).
pub fn positions_in(b: &[u8]) -> u64 {
    let (mut i, mut p) = (0usize, 0u64);
    while i + 34 <= b.len() {
        let plies = (b[i + 32] as usize) | ((b[i + 33] as usize) << 8);
        let end = i + 34 + 4 * plies;
        if end > b.len() {
            break;
        }
        p += plies as u64;
        i = end;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(plies: u16) -> Vec<u8> {
        let mut g = vec![0u8; 34];
        g[32..34].copy_from_slice(&plies.to_le_bytes());
        g.extend(std::iter::repeat_n(7u8, 4 * plies as usize));
        g
    }

    #[test]
    fn whole_games_stops_before_a_cut_game() {
        let mut b = game(3);
        b.extend(game(5));
        let full = b.len();
        b.extend(&game(4)[..20]);
        assert_eq!(whole_games(&b), (full, 2));
        assert_eq!(positions_in(&b), 8);
        assert_eq!(whole_games(&[]), (0, 0));
    }

    #[test]
    fn keys_have_their_prefix_and_differ() {
        let (a, b) = (new_key("if_"), new_key("if_"));
        assert!(a.starts_with("if_") && a.len() == 27 && a != b);
        assert_eq!(key_hash(&a), key_hash(&format!(" {a}\n")));
    }
}
