//! This machine's games files, `runs/<run>.games`, and how each lines up with
//! the farm's copy.
//!
//! The farm counts a machine's games for a run in bytes from the first game
//! it ever sent. Usually the file here is the same bytes, so offsets agree;
//! `<run>.at` records where they do not:
//! - after a power cut the file can be shorter than what was already sent, so
//!   new games follow at a later offset on the farm than here;
//! - when the disk gets low, games verified on Hugging Face are cleared here:
//!   each leaves its 34-byte header (as a game of 0 plies), which keeps
//!   datagen's `unique_starts` working and frees over 90% of the space.

use crate::proto;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

/// Byte `local` of the file here is byte `farm` of the farm's copy, and so on
/// from there. What comes before `local` is never sent (again).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct At {
    pub local: u64,
    pub farm: u64,
}

#[derive(Clone, Debug)]
pub struct RunFile {
    pub run: String,
    pub games: PathBuf,
}

fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(d) = path.parent().and_then(|p| File::open(p).ok()) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

impl RunFile {
    pub fn new(dir: &Path, run: &str) -> RunFile {
        RunFile { run: run.into(), games: dir.join("runs").join(format!("{run}.games")) }
    }

    /// Every run with a games file here.
    pub fn all(dir: &Path) -> Vec<RunFile> {
        let mut v: Vec<RunFile> = std::fs::read_dir(dir.join("runs"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "games"))
            .filter_map(|p| Some(RunFile { run: p.file_stem()?.to_string_lossy().into_owned(), games: p.clone() }))
            .collect();
        v.sort_by(|a, b| a.run.cmp(&b.run));
        v
    }

    fn at_path(&self) -> PathBuf { self.games.with_extension("at") }
    fn next_path(&self) -> PathBuf { self.games.with_extension("at-next") }
    fn part_path(&self) -> PathBuf { self.games.with_extension("games-part") }

    pub fn len(&self) -> u64 { std::fs::metadata(&self.games).map(|m| m.len()).unwrap_or(0) }

    pub fn at(&self) -> Result<At> {
        // A clearing that was cut short: its new file is in place (finish it),
        // or not yet (forget it).
        if self.next_path().exists() {
            if self.part_path().exists() {
                std::fs::remove_file(self.next_path())?;
            } else {
                std::fs::rename(self.next_path(), self.at_path())?;
            }
        }
        match std::fs::read(self.at_path()) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| format!("reading {}", self.at_path().display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(At::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn write_at(path: &Path, at: At) -> Result<()> {
        let tmp = path.with_extension("at-part");
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(&at)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        sync_dir(path);
        Ok(())
    }

    pub fn set_at(&self, at: At) -> Result<()> { Self::write_at(&self.at_path(), at) }

    /// Puts the games on the disk for good. Called before they are sent, so a
    /// power cut cannot leave this machine with less than the farm holds.
    pub fn sync(&self) -> Result<()> {
        // Opened for writing (nothing is written): Windows flushes only then.
        std::fs::OpenOptions::new().append(true).open(&self.games)?.sync_data()?;
        Ok(())
    }

    /// The end of the last whole game, reading from the game that starts at `from`.
    pub fn whole_end(&self, from: u64) -> Result<u64> {
        let len = self.len();
        if len <= from {
            return Ok(len.min(from));
        }
        let mut f = std::io::BufReader::with_capacity(1 << 20, File::open(&self.games)?);
        f.seek(SeekFrom::Start(from))?;
        let (mut end, mut h) = (from, [0u8; 34]);
        while end + 34 <= len {
            f.read_exact(&mut h)?;
            let moves = 4 * u16::from_le_bytes([h[32], h[33]]) as i64;
            if end + 34 + moves as u64 > len {
                break;
            }
            f.seek_relative(moves)?;
            end += 34 + moves as u64;
        }
        Ok(end)
    }

    pub fn read(&self, from: u64, n: u64) -> Result<Vec<u8>> {
        let mut f = File::open(&self.games)?;
        f.seek(SeekFrom::Start(from))?;
        let mut buf = Vec::with_capacity(n as usize);
        f.take(n).read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// "<bytes>-<sha256>" of what comes just before `local` here (up to 64 KB,
    /// not past what lines up with the farm), for the farm to compare.
    pub fn tail(&self, at: At, local: u64) -> Result<Option<String>> {
        let n = local.saturating_sub(at.local).min(proto::TAIL);
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(format!("{n}-{}", proto::sha256_hex(&self.read(local - n, n)?))))
    }

    /// The end of the last whole game, and whether the file is shorter than
    /// `at` says (its end was lost, or it was deleted by hand).
    fn end(&self, at: At) -> Result<(u64, bool)> {
        let short = self.len() < at.local;
        Ok((self.whole_end(if short { 0 } else { at.local })?, short))
    }

    /// Only while datagen is not writing the file. When the farm holds more
    /// than this machine (its last games were lost in a power cut), new games
    /// go after what the farm has. Returns by how many bytes it was ahead.
    pub fn catch_up(&self, farm_size: u64) -> Result<u64> {
        let at = self.at()?;
        let (end, short) = self.end(at)?;
        let here = at.farm + end.saturating_sub(at.local);
        if farm_size <= here && !short {
            return Ok(0);
        }
        if self.games.exists() {
            self.sync()?;
        }
        let farm = farm_size.max(here);
        self.set_at(At { local: end, farm })?;
        Ok(farm - here)
    }

    /// Only while datagen is not writing the file. Gives up on lining the
    /// file up: games made from now on follow what the farm holds (`farm_size`).
    pub fn start_after(&self, farm_size: u64) -> Result<()> {
        let (end, _) = self.end(self.at()?)?;
        if self.games.exists() {
            self.sync()?;
        }
        self.set_at(At { local: end, farm: farm_size })
    }

    /// Only while datagen is not writing the file. Clears the games before
    /// the farm's byte `safe` (verified on Hugging Face), keeping their
    /// headers. Returns the bytes freed.
    pub fn clear(&self, safe: u64) -> Result<u64> {
        let at = self.at()?;
        if safe <= at.farm || !self.games.exists() {
            return Ok(0);
        }
        let len = self.whole_end(at.local)?;
        let until = at.local + (safe - at.farm);
        if until > len {
            bail!("{}: more is on Hugging Face than here; not clearing it", self.run);
        }
        let mut src = std::io::BufReader::with_capacity(1 << 20, File::open(&self.games)?);
        let part = self.part_path();
        let mut dst = std::io::BufWriter::with_capacity(1 << 20, File::create(&part)?);
        let (mut i, mut kept, mut h) = (0u64, 0u64, [0u8; 34]);
        while i < until {
            src.read_exact(&mut h)?;
            let moves = 4 * u16::from_le_bytes([h[32], h[33]]) as i64;
            src.seek_relative(moves)?;
            i += 34 + moves as u64;
            h[32..34].fill(0);
            dst.write_all(&h)?;
            kept += 34;
        }
        if i != until {
            drop(dst);
            let _ = std::fs::remove_file(&part);
            bail!("{}: what is on Hugging Face does not end on a game here; not clearing it", self.run);
        }
        std::io::copy(&mut src.take(len - until), &mut dst)?;
        dst.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        // In this order a power cut leaves either the old pair or the new one (see `at`).
        Self::write_at(&self.next_path(), At { local: kept, farm: safe })?;
        std::fs::rename(&part, &self.games)?;
        sync_dir(&self.games);
        std::fs::rename(self.next_path(), self.at_path())?;
        sync_dir(&self.games);
        Ok(until - kept)
    }

    /// Deletes the file of a run that is over here, once everything in it is
    /// verified on Hugging Face. Returns the bytes freed.
    pub fn delete_if_safe(&self, safe: u64) -> Result<u64> {
        let at = self.at()?;
        let len = self.len();
        if len == 0 || len < at.local || self.whole_end(at.local)? != len || safe < at.farm + len - at.local {
            return Ok(0);
        }
        // All sent; and should the run start again here, its new games go
        // after the farm's (a power cut in between: `catch_up` sees the file gone).
        self.set_at(At { local: len, farm: safe })?;
        std::fs::remove_file(&self.games)?;
        self.set_at(At { local: 0, farm: safe })?;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{check_games, test_game};

    fn file(name: &str, games: std::ops::Range<u8>) -> (RunFile, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("ironfarm-runs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("runs")).unwrap();
        let f = RunFile::new(&dir, "gen1");
        let b: Vec<u8> = games.flat_map(|t| test_game(20 + t as u16, t)).collect();
        std::fs::write(&f.games, &b).unwrap();
        (f, b)
    }

    fn append(f: &RunFile, b: &[u8]) {
        std::fs::OpenOptions::new().append(true).open(&f.games).unwrap().write_all(b).unwrap();
    }

    #[test]
    fn a_file_shorter_than_the_farm_continues_after_it() {
        let (f, b) = file("short", 0..10);
        assert_eq!(f.catch_up(b.len() as u64).unwrap(), 0);
        assert_eq!(f.at().unwrap(), At::default());
        // The last 3 games never reached the disk; half a game did.
        let (kept, _) = crate::proto::whole_games(&b[..b.len() - 350]);
        std::fs::write(&f.games, &b[..kept + 20]).unwrap();
        assert_eq!(f.catch_up(b.len() as u64).unwrap(), (b.len() - kept) as u64);
        assert_eq!(f.at().unwrap(), At { local: kept as u64, farm: b.len() as u64 });
        assert_eq!(f.catch_up(b.len() as u64).unwrap(), 0, "once is enough");
        assert_eq!(f.tail(f.at().unwrap(), kept as u64).unwrap(), None);
    }

    #[test]
    fn a_missing_file_continues_after_the_farm() {
        let (f, _) = file("gone", 0..3);
        std::fs::remove_file(&f.games).unwrap();
        assert_eq!(f.catch_up(5000).unwrap(), 5000);
        assert_eq!(f.at().unwrap(), At { local: 0, farm: 5000 });
    }

    #[test]
    fn clearing_keeps_headers_and_offsets() {
        let (f, b) = file("clear", 0..30);
        let safe: usize = (0..20u8).map(|t| test_game(20 + t as u16, t).len()).sum();
        assert!(f.clear(safe as u64 - 1).is_err(), "not on a game's end");
        assert_eq!(std::fs::read(&f.games).unwrap(), b, "nothing changed");
        let freed = f.clear(safe as u64).unwrap();
        assert_eq!(freed as usize, safe - 20 * 34);
        let at = f.at().unwrap();
        assert_eq!(at, At { local: 20 * 34, farm: safe as u64 });
        let now = std::fs::read(&f.games).unwrap();
        assert_eq!(now[at.local as usize..], b[safe..], "unsent games untouched");
        assert_eq!(check_games(&now).unwrap().0, 30, "still a readable games file");
        let mut i = 0;
        for t in 0..20usize {
            let g = test_game(20 + t as u16, t as u8);
            assert_eq!(now[t * 34..t * 34 + 32], g[..32], "start {t} kept");
            i += g.len();
        }
        assert_eq!(i, safe);
        // More games, then clear again.
        append(&f, &test_game(9, 99));
        let safe2 = b.len() as u64;
        assert!(f.clear(safe2).unwrap() > 0);
        assert_eq!(f.at().unwrap(), At { local: 30 * 34, farm: safe2 });
        assert_eq!(f.clear(safe2).unwrap(), 0);
        assert!(f.clear(safe2 + 10_000).is_err());
    }

    #[test]
    fn an_interrupted_clearing_is_finished_or_forgotten() {
        let (f, b) = file("cut", 0..5);
        // Cut before the new file was in place: forget it.
        std::fs::write(f.part_path(), b"half").unwrap();
        RunFile::write_at(&f.next_path(), At { local: 34, farm: 100 }).unwrap();
        assert_eq!(f.at().unwrap(), At::default());
        assert!(!f.next_path().exists());
        // Cut after: finish it.
        std::fs::remove_file(f.part_path()).unwrap();
        RunFile::write_at(&f.next_path(), At { local: 34, farm: 100 }).unwrap();
        assert_eq!(f.at().unwrap(), At { local: 34, farm: 100 });
        assert_eq!(std::fs::read(&f.games).unwrap(), b);
    }

    #[test]
    fn a_finished_runs_file_goes_only_when_all_of_it_is_safe() {
        let (f, b) = file("done", 0..5);
        assert_eq!(f.delete_if_safe(b.len() as u64 - 1).unwrap(), 0);
        assert!(f.games.exists());
        assert_eq!(f.delete_if_safe(b.len() as u64).unwrap(), b.len() as u64);
        assert!(!f.games.exists());
        assert_eq!(f.at().unwrap(), At { local: 0, farm: b.len() as u64 });
        // The same, cut short right after the file went.
        f.set_at(At { local: b.len() as u64, farm: b.len() as u64 }).unwrap();
        assert_eq!(f.catch_up(b.len() as u64).unwrap(), 0);
        assert_eq!(f.at().unwrap(), At { local: 0, farm: b.len() as u64 });
    }
}
