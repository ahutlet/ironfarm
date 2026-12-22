//! The engine on a machine: fetching and checking a job's files, and starting
//! `ironrook datagen` so that two of them never write one file.
//!
//! The farm says what to run, but this side decides what it accepts: only a
//! build that a published IronRook release on GitHub contains (unless the
//! machine's owner allows custom builds), with options that cannot touch this
//! machine's own limits or write elsewhere.

use super::config::{Config, log};
use crate::proto::{self, Job};
use crate::server::github;
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// The job itself is at fault (not the network): tried again much later.
#[derive(Debug)]
pub struct Refused(String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for Refused {}

fn is_sha(s: &str) -> bool { s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()) }

/// What must hold before anything is downloaded.
fn check_job(job: &Job) -> Result<(), Refused> {
    let name_ok = !job.run.is_empty() && job.run.len() <= 100 && job.run.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c));
    if !name_ok || !is_sha(&job.engine.sha256) || !is_sha(&job.net.sha256) {
        return Err(Refused("the farm's job is malformed".into()));
    }
    proto::check_options(&job.options).map_err(|e| Refused(format!("the run's options are not allowed here: {e}")))
}

/// Gets the job's engine and net, checked and ready to run. `known`: this pair
/// passed already since the program started.
pub async fn prepare(http: reqwest::Client, dir: PathBuf, cfg: Config, job: Job, known: bool) -> Result<(PathBuf, PathBuf)> {
    check_job(&job)?;
    if !cfg.custom_builds {
        published(&dir, &job).await?;
    }
    let farm = Farm { http, dir, cfg };
    let engine = farm.fetch(&job.engine.sha256, job.engine.bytes, job.engine.url.as_deref(), &format!("IronRook {}", job.engine.version), known).await?;
    let net = farm.fetch(&job.net.sha256, job.net.bytes, job.net.url.as_deref(), &job.net.name, known).await?;
    if !known {
        match bench(&engine, &net).await {
            Ok(n) if n == job.engine.bench => log(&format!("Engine check: bench {n} nodes, matches")),
            Ok(n) => bail!(Refused(format!("engine check failed: bench printed {n} nodes, the farm expects {}", job.engine.bench))),
            Err(e) => bail!(Refused(format!("engine check failed: {e:#}"))),
        }
    }
    Ok((engine, net))
}

/// Checks with GitHub itself, once per build, that the engine is in the
/// IronRook release the farm says it is.
async fn published(dir: &Path, job: &Job) -> Result<()> {
    let note = dir.join("files").join(format!("{}.published", job.engine.sha256));
    if note.exists() {
        return Ok(());
    }
    if !github::has_build(&job.engine.version, &job.engine.sha256).await.context("checking the engine with GitHub")? {
        bail!(Refused(format!(
            "the farm asks for an engine build that is not in IronRook's published release {}. If you trust the farm's own builds: ironfarm limit --custom-builds allow",
            job.engine.version)));
    }
    std::fs::write(note, &job.engine.version)?;
    Ok(())
}

struct Farm {
    http: reqwest::Client,
    dir: PathBuf,
    cfg: Config,
}

impl Farm {
    /// A file, downloaded once into files/<sha256> and checked: from IronRook's
    /// GitHub releases when the job gives a link there, else (or when that
    /// fails) from the farm.
    async fn fetch(&self, sha: &str, bytes: u64, url: Option<&str>, what: &str, known: bool) -> Result<PathBuf> {
        let path = self.dir.join("files").join(sha);
        if path.exists() {
            // Read back once per start: a power cut can damage a file too.
            if known || std::fs::read(&path).is_ok_and(|b| proto::sha256_hex(&b) == sha) {
                return Ok(path);
            }
            log(&format!("{what} on this disk is damaged; downloading it again"));
            std::fs::remove_file(&path)?;
        }
        log(&format!("Downloading {what} ({:.1} MB)", bytes as f64 / 1e6));
        let mut body = None;
        if let Some(u) = url.filter(|u| u.starts_with(&format!("https://github.com/{}/releases/download/", github::REPO))) {
            match self.http.get(u).send().await.and_then(|r| r.error_for_status()) {
                Ok(r) => match r.bytes().await {
                    Ok(b) if proto::sha256_hex(&b) == sha => body = Some(b),
                    Ok(_) => log(&format!("{what} from GitHub did not match its checksum; trying the farm")),
                    Err(e) => log(&format!("{what} from GitHub failed ({e}); trying the farm")),
                },
                Err(e) => log(&format!("{what} from GitHub failed ({e}); trying the farm")),
            }
        }
        let body = match body {
            Some(b) => b,
            None => {
                let r = self.http.get(format!("{}/api/v1/files/{sha}", self.cfg.server)).bearer_auth(&self.cfg.key).send().await?;
                if !r.status().is_success() {
                    bail!("downloading {what}: the farm answered {}", r.status());
                }
                let b = r.bytes().await?;
                if proto::sha256_hex(&b) != sha {
                    bail!("downloading {what}: checksum does not match; not using it");
                }
                b
            }
        };
        let tmp = path.with_extension("part");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&body)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
            }
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        log(&format!("Downloaded {what}, checksum OK"));
        Ok(path)
    }
}

/// Removes engines and nets of earlier jobs, a week after they were downloaded.
pub fn remove_old_files(dir: &Path, keep: &[&str]) {
    for e in std::fs::read_dir(dir.join("files")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(7 * 86400));
        if old && !keep.iter().any(|k| name.starts_with(k)) && name.len() >= 64 && is_sha(&name[..64]) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// `<file>.stop`: datagen finishes its games and ends when it appears.
pub fn stop_file(games: &Path) -> PathBuf { PathBuf::from(format!("{}.stop", games.display())) }

/// Makes sure no datagen is writing this file, and returns what to give the
/// new one as its input so that the next check sees it (None: one still is).
///
/// On Unix the input is a locked file: the lock lives as long as any process
/// has it open, so also when IronFarm is killed and its datagen is not.
/// Windows tells directly whether another program has the games file open.
pub fn lock_output(games: &Path) -> Result<Option<Stdio>> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARING_VIOLATION: i32 = 32;
        return match std::fs::OpenOptions::new().read(true).share_mode(0).open(games) {
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => Ok(None),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(Some(Stdio::null())),
        };
    }
    #[cfg(not(windows))]
    {
        let f = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(games.with_extension("lock"))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(Stdio::from(f))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// A command that runs at low priority, so the owner's own programs come
/// first, and that ends when IronFarm does (Linux), even if that is killed.
pub fn low_priority(program: &Path, args: &[String]) -> Command {
    let mut c = Command::new(program);
    #[cfg(unix)]
    {
        // Lowered to niceness 10, unless already at least that low (the
        // systemd service runs at Nice=10, and nice adds up).
        let now: i32 = Command::new("nice").output().ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0);
        if now < 10 && (Path::new("/usr/bin/nice").exists() || Path::new("/bin/nice").exists()) {
            c = Command::new("nice");
            c.arg("-n").arg((10 - now).to_string()).arg(program);
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id();
        // Only system calls that are safe between fork and exec.
        unsafe {
            c.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                if libc::getppid() as u32 != parent {
                    libc::_exit(1); // IronFarm ended in the meantime
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0000_4000); // BELOW_NORMAL_PRIORITY_CLASS
    }
    c.args(args);
    c
}

/// Runs `<engine> bench EvalFile=<net>` and returns the node count it prints.
pub async fn bench(engine: &Path, net: &Path) -> Result<u64> {
    let run = tokio::process::Command::new(engine).arg("bench").arg(format!("EvalFile={}", net.display())).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(900), run).await.context("bench did not finish in 15 minutes")??;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    text.lines()
        .rev()
        .find_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            w.windows(2).find(|p| p[1] == "nodes").and_then(|p| p[0].parse().ok())
        })
        .context("bench printed no node count")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{EngineRef, NetRef};

    fn job(run: &str, sha: &str, options: &str) -> Job {
        Job {
            run: run.into(), nodes: 5000, options: options.into(),
            engine: EngineRef { version: "v1.2.3".into(), sha256: sha.into(), bytes: 1, bench: 1, url: None },
            net: NetRef { name: "n".into(), sha256: "b".repeat(64), bytes: 1, url: None },
        }
    }

    #[test]
    fn jobs_that_could_reach_outside_are_refused() {
        let sha = "a".repeat(64);
        assert!(check_job(&job("gen18", &sha, "unique_starts=1")).is_ok());
        assert!(check_job(&job("../../x", &sha, "")).is_err());
        assert!(check_job(&job("gen18", "../../../usr/bin/env", "")).is_err());
        assert!(check_job(&job("gen18", &sha, "threads=64")).is_err());
        assert!(check_job(&job("gen18", &sha, "out=/tmp/x")).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn a_datagen_left_behind_is_noticed() {
        let games = std::env::temp_dir().join(format!("ironfarm-lock-{}.games", std::process::id()));
        let input = lock_output(&games).unwrap().expect("free at first");
        let mut child = Command::new("sleep").arg("30").stdin(input).spawn().unwrap();
        assert!(lock_output(&games).unwrap().is_none(), "held by the running child");
        child.kill().unwrap();
        child.wait().unwrap();
        // (A process another test is just starting can hold it for a moment.)
        let free = (0..50).any(|_| { std::thread::sleep(Duration::from_millis(20)); lock_output(&games).unwrap().is_some() });
        assert!(free, "free again");
        let _ = std::fs::remove_file(games.with_extension("lock"));
    }
}
