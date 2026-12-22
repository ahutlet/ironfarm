//! The games files on the server's disk, `runs/<run>/<machine id>.games`, and
//! the `sent` table that counts them. A file always ends on a whole game: an
//! append that fails is undone, and what a crash or power cut left behind is
//! put right when the server starts.

use super::{ApiError, db};
use crate::proto;
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

/// Adds whole games to a file of `held` bytes, all or nothing, on the disk for
/// good before the machine is told so.
pub fn append(path: &Path, held: u64, body: &[u8]) -> Result<()> {
    let new = !path.exists();
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    if let Err(e) = f.write_all(body).and_then(|()| f.sync_data()) {
        // A full disk can leave half of it.
        f.set_len(held).and_then(|()| f.sync_data()).context("undoing a failed write")?;
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    if new {
        sync_dir(path);
    }
    Ok(())
}

pub fn sync_dir(path: &Path) {
    if let Some(d) = path.parent().and_then(|p| File::open(p).ok()) {
        let _ = d.sync_all();
    }
}

fn read_at(path: &Path, from: u64, n: u64) -> std::io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity(n as usize);
    f.take(n).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Whether the file (of `held` bytes) ends with what `tail` ("<bytes>-<sha256>")
/// describes. Also true when less than that is on this disk (the rest was freed).
pub fn ends_with(path: &Path, held: u64, tail: &str) -> Result<bool, String> {
    let (n, sha) = tail.split_once('-').ok_or("tail is <bytes>-<sha256>")?;
    let n: u64 = n.parse().ok().filter(|&n| n <= proto::TAIL).ok_or("tail is <bytes>-<sha256>")?;
    if n == 0 || n > held {
        return Ok(true);
    }
    Ok(read_at(path, held - n, n).is_ok_and(|b| proto::sha256_hex(&b) == sha.to_ascii_lowercase()))
}

/// Counts an append in the database: the file's new size (with what was
/// freed), and the games and positions added.
#[allow(clippy::too_many_arguments)]
pub fn record(c: &Connection, run_id: i64, mid: i64, size: u64, added: u64, games: u64, positions: u64, at: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO sent (run_id, machine_id, bytes, games, positions) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (run_id, machine_id) DO UPDATE SET bytes = ?3, games = games + ?4, positions = positions + ?5",
        params![run_id, mid, size as i64, games as i64, positions as i64],
    )?;
    c.execute(
        "INSERT INTO uploads (run_id, machine_id, at, bytes, games, positions) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![run_id, mid, at, added as i64, games as i64, positions as i64],
    )?;
    Ok(())
}

struct Row { run_id: i64, run: String, mid: i64, bytes: u64, base: u64, freeing: Option<i64> }

/// At start: finishes what a crash or power cut interrupted, so that every
/// file ends on a whole game and the database agrees with the disk.
pub fn repair(c: &Connection, data_dir: &Path) -> Result<()> {
    let rows: Vec<Row> = c
        .prepare("SELECT s.run_id, r.name, s.machine_id, s.bytes, s.base, s.freeing FROM sent s JOIN runs r ON r.id = s.run_id")?
        .query_map([], |x| Ok(Row { run_id: x.get(0)?, run: x.get(1)?, mid: x.get(2)?, bytes: x.get::<_, i64>(3)? as u64, base: x.get::<_, i64>(4)? as u64, freeing: x.get(5)? }))?
        .collect::<Result<_, _>>()?;
    for mut r in rows {
        let path = data_dir.join("runs").join(&r.run).join(format!("{}.games", r.mid));
        if let Some(to) = r.freeing {
            let part = path.with_extension("games.part");
            if part.exists() {
                let _ = std::fs::remove_file(&part); // the shorter file was not in place yet
            } else {
                r.base = to as u64;
            }
            c.execute("UPDATE sent SET base = ?1, freeing = NULL WHERE run_id = ?2 AND machine_id = ?3", params![r.base as i64, r.run_id, r.mid])?;
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let counted = r.bytes.saturating_sub(r.base);
        if len == counted {
            continue;
        }
        if len > counted {
            // An append the database did not hear of, whole or in part.
            let extra = read_at(&path, counted, len - counted)?;
            let (mut whole, _) = proto::whole_games(&extra);
            let (games, positions) = proto::check_games(&extra[..whole]).unwrap_or_else(|_| { whole = 0; (0, 0) });
            if (whole as u64) < len - counted {
                let f = OpenOptions::new().write(true).open(&path)?;
                f.set_len(counted + whole as u64)?;
                f.sync_all()?;
            }
            if whole > 0 {
                record(c, r.run_id, r.mid, r.bytes + whole as u64, whole as u64, games, positions, db::now())?;
            }
            db::event(c, "warning", &format!("{} (machine {}): put right after an interrupted upload ({} bytes kept, {} dropped; the machine sends them again)",
                r.run, r.mid, whole, len - counted - whole as u64));
        } else {
            // Shorter than recorded: the disk lost what it had confirmed.
            let mut end = 0u64;
            let mut f = std::io::BufReader::new(match File::open(&path) { Ok(f) => f, Err(_) => {
                db::event(c, "warning", &format!("{} (machine {}): its games file is missing", r.run, r.mid));
                continue;
            }});
            let mut h = [0u8; 34];
            while end + 34 <= len {
                f.read_exact(&mut h)?;
                let moves = 4 * u16::from_le_bytes([h[32], h[33]]) as i64;
                if end + 34 + moves as u64 > len { break; }
                f.seek_relative(moves)?;
                end += 34 + moves as u64;
            }
            let f = OpenOptions::new().write(true).open(&path)?;
            f.set_len(end)?;
            f.sync_all()?;
            c.execute("UPDATE sent SET bytes = ?1 WHERE run_id = ?2 AND machine_id = ?3", params![(r.base + end) as i64, r.run_id, r.mid])?;
            db::event(c, "warning", &format!("{} (machine {}): the disk has {} bytes less than recorded; the machine sends them again", r.run, r.mid, counted - end));
        }
    }
    recount(c, data_dir)
}

/// Before 1.1 every ply was counted as a position; the dataset counts only
/// those with a score (about three in four). Counts what is on this disk
/// again, once, upload by upload.
fn recount(c: &Connection, data_dir: &Path) -> Result<()> {
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version >= 1 {
        return Ok(());
    }
    let files: Vec<(i64, String, i64, i64, i64, i64)> = c
        .prepare("SELECT s.run_id, r.name, s.machine_id, s.base, s.bytes, s.positions FROM sent s JOIN runs r ON r.id = s.run_id")?
        .query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?, x.get(5)?)))?
        .collect::<Result<_, _>>()?;
    let tx = c.unchecked_transaction()?;
    for (run_id, run, mid, base, bytes, old_total) in files {
        let path = data_dir.join("runs").join(&run).join(format!("{mid}.games"));
        let ups: Vec<(i64, i64, i64)> = tx
            .prepare("SELECT id, bytes, positions FROM uploads WHERE run_id = ?1 AND machine_id = ?2 ORDER BY id")?
            .query_map(params![run_id, mid], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?
            .collect::<Result<_, _>>()?;
        // Uploads are consecutive slices of the file; the ones already freed
        // (or not adding up) are scaled by what the others show.
        let whole = ups.iter().map(|u| u.1).sum::<i64>() == bytes;
        let (mut at, mut new_total, mut seen_old, mut seen_new, mut rest) = (0i64, 0i64, 0i64, 0i64, Vec::new());
        for (id, n, old) in ups {
            let from = at - base;
            at += n;
            let counted = (whole && from >= 0).then(|| read_at(&path, from as u64, n as u64).ok()).flatten().and_then(|b| proto::check_games(&b).ok());
            match counted {
                Some((_, p)) => {
                    tx.execute("UPDATE uploads SET positions = ?1 WHERE id = ?2", params![p as i64, id])?;
                    new_total += p as i64;
                    seen_old += old;
                    seen_new += p as i64;
                }
                None => rest.push((id, old)),
            }
        }
        let share = if seen_old > 0 { seen_new as f64 / seen_old as f64 } else { 0.76 };
        for (id, old) in &rest {
            let p = (*old as f64 * share).round() as i64;
            tx.execute("UPDATE uploads SET positions = ?1 WHERE id = ?2", params![p, id])?;
            new_total += p;
        }
        if !whole {
            new_total = (old_total as f64 * share).round() as i64;
        }
        tx.execute("UPDATE sent SET positions = ?1 WHERE run_id = ?2 AND machine_id = ?3", params![new_total, run_id, mid])?;
    }
    tx.execute_batch("PRAGMA user_version = 1")?;
    db::event(&tx, "info", "positions counted again the way the dataset counts them (only those with a score)");
    tx.commit()?;
    Ok(())
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self { anyhow::Error::from(e).into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{check_games, test_game};

    struct Farm { dir: std::path::PathBuf, c: Connection }

    impl Farm {
        fn new(name: &str) -> Farm {
            let dir = std::env::temp_dir().join(format!("ironfarm-store-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("runs/gen1")).unwrap();
            let c = db::open(&dir.join("t.db")).unwrap();
            c.execute_batch("INSERT INTO keys (name, hash, created) VALUES ('k', 'k', 0);
                INSERT INTO machines (key_id, name, hello, first_seen, last_seen) VALUES (1, 'm', '{}', 0, 0);
                INSERT INTO files (sha256, kind, name, bytes, added) VALUES ('n', 'net', 'n', 1, 0);
                INSERT INTO runs (name, net_sha, engine_version, bench, nodes, options, state, created) VALUES ('gen1', 'n', 'v', 1, 1, '', 'active', 0);").unwrap();
            Farm { dir, c }
        }
        fn path(&self) -> std::path::PathBuf { self.dir.join("runs/gen1/1.games") }
        fn send(&self, b: &[u8]) {
            let held = std::fs::metadata(self.path()).map(|m| m.len()).unwrap_or(0);
            append(&self.path(), held, b).unwrap();
            let (g, p) = check_games(b).unwrap();
            record(&self.c, 1, 1, held + b.len() as u64, b.len() as u64, g, p, 5).unwrap();
        }
        fn sent(&self) -> (i64, i64, i64, i64) {
            self.c.query_row("SELECT bytes, games, positions, base FROM sent", [], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?))).unwrap()
        }
    }

    fn games(r: std::ops::Range<u8>) -> Vec<u8> { r.flat_map(|t| test_game(10 + t as u16, t)).collect() }

    #[test]
    fn an_append_cut_short_is_put_right() {
        let f = Farm::new("cut");
        let (a, b) = (games(0..5), games(5..9));
        f.send(&a);
        // The second upload reached the disk up to the middle of its third game, the database not at all.
        let two = games(5..7).len();
        std::fs::write(f.path(), [&a[..], &b[..two + 50]].concat()).unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!(std::fs::read(f.path()).unwrap(), [&a[..], &b[..two]].concat());
        let (bytes, n, positions, _) = f.sent();
        assert_eq!((bytes as usize, n), (a.len() + two, 7));
        assert_eq!(positions as u64, check_games(&games(0..7)).unwrap().1);
        // The machine goes on from there.
        f.send(&b[two..]);
        assert_eq!(std::fs::read(f.path()).unwrap(), games(0..9));
        repair(&f.c, &f.dir).unwrap();
        assert_eq!(f.sent().0 as usize, games(0..9).len());
    }

    #[test]
    fn a_file_that_lost_its_end_says_so() {
        let f = Farm::new("lost");
        f.send(&games(0..6));
        std::fs::write(f.path(), &games(0..6)[..games(0..4).len() + 13]).unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!(f.sent().0 as usize, games(0..4).len());
        assert_eq!(std::fs::read(f.path()).unwrap(), games(0..4));
    }

    #[test]
    fn freeing_cut_short_is_finished_or_forgotten() {
        let f = Farm::new("free");
        f.send(&games(0..6));
        let front = games(0..2).len();
        f.c.execute("UPDATE sent SET freeing = ?1", [front as i64]).unwrap();
        std::fs::write(f.path().with_extension("games.part"), b"half").unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!((f.sent().3, std::fs::read(f.path()).unwrap()), (0, games(0..6)));
        // The same with the new file already in place.
        f.c.execute("UPDATE sent SET freeing = ?1", [front as i64]).unwrap();
        std::fs::write(f.path(), games(2..6)).unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!((f.sent().3 as usize, f.sent().0 as usize), (front, games(0..6).len()));
        assert_eq!(std::fs::read(f.path()).unwrap(), games(2..6));
    }

    #[test]
    fn old_counts_become_the_datasets() {
        let f = Farm::new("count");
        for r in [0..3u8, 3..7, 7..8] {
            f.send(&games(r));
        }
        let right = f.sent().2;
        let each = |f: &Farm| -> Vec<i64> { f.c.prepare("SELECT positions FROM uploads ORDER BY id").unwrap().query_map([], |x| x.get(0)).unwrap().flatten().collect() };
        let right_each = each(&f);
        f.c.execute_batch("PRAGMA user_version = 0; UPDATE sent SET positions = 99999; UPDATE uploads SET positions = 9999").unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!((f.sent().2, each(&f)), (right, right_each));
        // Once only.
        f.c.execute("UPDATE sent SET positions = 1", []).unwrap();
        repair(&f.c, &f.dir).unwrap();
        assert_eq!(f.sent().2, 1);
    }

    #[test]
    fn tails_are_compared() {
        let f = Farm::new("tail");
        let b = games(0..9);
        f.send(&b);
        let tail = |b: &[u8], n: usize| format!("{n}-{}", proto::sha256_hex(&b[b.len() - n..]));
        assert_eq!(ends_with(&f.path(), b.len() as u64, &tail(&b, 100)), Ok(true));
        assert_eq!(ends_with(&f.path(), b.len() as u64, &tail(&games(0..8), 100)), Ok(false));
        assert_eq!(ends_with(&f.path(), 50, &tail(&b, 100)), Ok(true), "the rest was freed");
        assert!(ends_with(&f.path(), 50, "nonsense").is_err());
    }
}
