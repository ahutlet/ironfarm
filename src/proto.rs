//! Messages between the client and the server (docs/protocol.md), and the
//! helpers both sides need: key hashing and checking that bytes are whole games.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Limits {
    /// Most threads the farm may use here (None: all of them).
    pub threads: Option<u32>,
    /// "any" or "HH:MM-HH:MM" (may wrap past midnight).
    pub hours: String,
    /// "pause" or "run".
    pub on_battery: String,
    /// This machine's owner lets the farm's owner change the three above.
    /// Only ever set on the machine itself.
    #[serde(default)]
    pub remote: bool,
}

/// Limits the farm's owner wants for a machine that allows it. What is None stays.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct WantedLimits {
    /// Grows with every change; a machine takes each one over once, so what is
    /// set on it afterwards counts. (The farm gives the number.)
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub threads: Option<u32>,
    #[serde(default)]
    pub hours: Option<String>,
    #[serde(default)]
    pub on_battery: Option<String>,
}

impl WantedLimits {
    /// Checks the values for a machine with `total` threads (both sides do).
    pub fn check(&self, total: u32) -> Result<(), String> {
        if self.threads.is_some_and(|t| t == 0 || t > total) {
            return Err(format!("threads must be between 1 and {total} on this machine"));
        }
        if self.hours.as_ref().is_some_and(|h| parse_hours(h).is_none()) {
            return Err("hours are \"any\" or a range like 22:00-08:00 (two different times)".into());
        }
        if self.on_battery.as_ref().is_some_and(|b| b != "pause" && b != "run") {
            return Err("on battery is pause or run".into());
        }
        Ok(())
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
    /// Something its owner or the farm's must look at (a failed engine check, a full disk).
    #[serde(default)]
    pub problem: Option<String>,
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
    /// This installation's random id: tells two computers of one name apart,
    /// and recognises one that joins again with a new key.
    #[serde(default)]
    pub install: Option<String>,
    /// The last change of limits from the farm this machine has taken over.
    #[serde(default)]
    pub limits_id: i64,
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
    /// Bytes of it verified on Hugging Face, per run: a machine short of disk
    /// space may clear its own copy of these.
    #[serde(default)]
    pub safe: BTreeMap<String, u64>,
    /// Anything the owner should see in `ironfarm status`, e.g. "key revoked".
    pub message: Option<String>,
    /// New limits from the farm's owner, for a machine that allows it.
    #[serde(default)]
    pub limits: Option<WantedLimits>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UploadReply {
    pub run: String,
    pub size: u64,
    /// The bytes before the offset are not the ones the farm holds: this
    /// machine's file and the farm's have parted ways, and nothing was added.
    #[serde(default)]
    pub differs: bool,
}

/// How much before an upload's offset the client vouches for with a checksum.
pub const TAIL: u64 = 64 << 10;

/// Datagen options the client sets itself, or that write files the farm never
/// collects: a run may not contain them (the client refuses such a job too).
const OWN_OPTIONS: [&str; 7] = ["out", "threads", "net", "format", "positions", "tree", "seed"];

/// Checks a run's datagen options: `name=value` words, none of `OWN_OPTIONS`.
pub fn check_options(options: &str) -> Result<(), String> {
    for o in options.split_whitespace() {
        let Some((name, _)) = o.split_once('=') else { return Err(format!("{o:?} is not an option: they look like name=value")) };
        if OWN_OPTIONS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("{name}= is set by each machine itself and cannot be a run option"));
        }
    }
    Ok(())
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

/// The score of a ply that does not become a training position.
const SKIP: [u8; 2] = (-32768i16).to_le_bytes();

/// Whether a game's 34-byte header is one datagen writes: a start position
/// with 2 to 32 pieces, one king a side, and small flags. Bytes read from a
/// wrong offset practically never look like this.
fn is_game(h: &[u8]) -> bool {
    let n = u64::from_le_bytes(h[..8].try_into().unwrap()).count_ones() as usize;
    if !(2..=32).contains(&n) || h[24] > 1 || h[28] > 2 || h[29] > 15 {
        return false;
    }
    let mut kings = [0u8; 2];
    for i in 0..32 {
        let code = (h[8 + i / 2] >> (4 * (i % 2))) & 15;
        match code {
            0 if i >= n => {}
            _ if i >= n || code & 7 > 5 => return false,
            _ if code & 7 == 5 => kings[(code >> 3) as usize] += 1,
            _ => {}
        }
    }
    kings == [1, 1]
}

/// Checks that `b` is whole, well-formed games and counts them: (games,
/// training positions). Plies without a score are not training positions, as
/// in the dataset's own counts.
pub fn check_games(b: &[u8]) -> Result<(u64, u64), String> {
    let (mut i, mut games, mut positions) = (0usize, 0u64, 0u64);
    while i < b.len() {
        let Some(h) = b.get(i..i + 34) else { return Err("the data ends inside a game".into()) };
        let plies = u16::from_le_bytes([h[32], h[33]]) as usize;
        let Some(moves) = b.get(i + 34..i + 34 + 4 * plies) else { return Err("the data ends inside a game".into()) };
        if !is_game(h) {
            return Err(format!("the bytes at {i} are not a game"));
        }
        positions += moves.as_chunks::<4>().0.iter().filter(|p| p[2..] != SKIP).count() as u64;
        games += 1;
        i += 34 + 4 * plies;
    }
    Ok((games, positions))
}

/// Finishes when this process is asked to stop: Ctrl-C, or SIGTERM (what
/// `docker stop`, systemd and launchd send).
pub async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// A game for tests: kings (and one pawn) on the board, `plies` moves of which
/// every fourth has no score; `tag` makes games differ.
#[cfg(test)]
pub fn test_game(plies: u16, tag: u8) -> Vec<u8> {
    let mut g = vec![0u8; 34];
    g[..8].copy_from_slice(&((1u64 << 4) | (1 << (8 + tag % 40)) | (1 << 60)).to_le_bytes());
    g[8] = 5; // white king, white pawn
    g[9] = 13; // black king
    g[25] = tag / 40;
    g[32..34].copy_from_slice(&plies.to_le_bytes());
    for i in 0..plies {
        g.extend([tag, i as u8]);
        g.extend(if i % 4 == 0 { SKIP } else { [1, 0] });
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_games_stops_before_a_cut_game() {
        let mut b = test_game(3, 1);
        b.extend(test_game(5, 2));
        let full = b.len();
        b.extend(&test_game(4, 3)[..20]);
        assert_eq!(whole_games(&b), (full, 2));
        assert_eq!(whole_games(&[]), (0, 0));
        assert!(check_games(&b).is_err());
        // 8 plies, of which 0 and 0, 4 have no score.
        assert_eq!(check_games(&b[..full]), Ok((2, 5)));
        assert_eq!(check_games(&[]), Ok((0, 0)));
    }

    #[test]
    fn bytes_from_a_wrong_offset_are_not_games() {
        let b: Vec<u8> = (0..60).flat_map(|t| test_game(40 + t as u16, t)).collect();
        assert!(check_games(&b).is_ok());
        for off in 1..190 {
            let (whole, _) = whole_games(&b[off..]);
            assert!(whole == 0 || check_games(&b[off..off + whole]).is_err(), "offset {off}");
        }
    }

    #[test]
    fn options_the_client_sets_are_refused() {
        assert!(check_options("plausible=50 unique_starts=1 shard=auto").is_ok());
        assert!(check_options("").is_ok());
        for bad in ["threads=64", "a=1 out=/etc/passwd", "OUT=x", "net=y", "tree=3", "--help"] {
            assert!(check_options(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_have_their_prefix_and_differ() {
        let (a, b) = (new_key("if_"), new_key("if_"));
        assert!(a.starts_with("if_") && a.len() == 27 && a != b);
        assert_eq!(key_hash(&a), key_hash(&format!(" {a}\n")));
    }
}
