//! `ironfarm run`: the client's working loop. Every few seconds it rereads the
//! owner's settings; every poll it says hello and gets its job; it downloads
//! and checks the engine and net, runs `ironrook datagen` while allowed, and
//! sends finished games in checked batches.

use super::config::{self, Config, Status, log};
use super::sys;
use crate::proto::{self, Hello, HelloReply, Job, State, UploadReply};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const UPLOAD_EVERY: Duration = Duration::from_secs(180);
const UPLOAD_MAX: u64 = 32 << 20;
const TICK: Duration = Duration::from_secs(5);
/// How long a run is given to finish its games after the stop file appears.
const STOP_GRACE: Duration = Duration::from_secs(600);

struct Running {
    child: Child,
    run: String,
    threads: u32,
    engine: String,
    net: String,
    /// The datagen options it was started with (a change, e.g. a new shard
    /// when machines join the farm, restarts it after its current games).
    options: String,
    stop_asked: Option<Instant>,
}

pub struct Worker {
    http: reqwest::Client,
    dir: PathBuf,
    cfg: Config,
    reply: Option<HelloReply>,
    next_hello: Instant,
    next_upload: Instant,
    running: Option<Running>,
    /// (engine sha, net sha) pairs whose bench matched.
    checked: HashSet<(String, String)>,
    /// A job that failed its checks, not retried until the job changes.
    refused: Option<String>,
    restart_after: Option<Instant>,
    status: Status,
    day: chrono::NaiveDate,
}

impl Worker {
    pub fn new(cfg: Config) -> Result<Worker> {
        let dir = sys::data_dir();
        for d in ["files", "runs"] {
            std::fs::create_dir_all(dir.join(d))?;
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("ironfarm/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .build()?;
        let threads_total = sys::threads_total();
        let status = Status {
            version: env!("CARGO_PKG_VERSION").into(),
            machine: cfg.name.clone(),
            server: cfg.server.clone(),
            threads_total,
            cpu: sys::cpu_name(),
            build: proto::platforms(sys::os(), sys::arch(), &sys::flags()).first().cloned(),
            data_dir: dir.display().to_string(),
            ..Default::default()
        };
        Ok(Worker {
            http, dir, cfg, reply: None, next_hello: Instant::now(), next_upload: Instant::now() + Duration::from_secs(60),
            running: None, checked: HashSet::new(), refused: None, restart_after: None, status,
            day: chrono::Local::now().date_naive(),
        })
    }

    pub async fn run(mut self) -> Result<()> {
        log(&format!("IronFarm {} started on {} ({})", env!("CARGO_PKG_VERSION"), self.cfg.name, self.status.cpu));
        let mut stop = Box::pin(tokio::signal::ctrl_c());
        loop {
            if let Err(e) = self.tick().await {
                self.status.message = Some(format!("{e:#}"));
            }
            self.status.updated = crate::server::db::now();
            self.status.save();
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = &mut stop => {
                    log("Stopping: finishing the games in progress, then sending them");
                    self.stop_datagen(true).await;
                    let _ = self.upload_all().await;
                    self.status.working = false;
                    self.status.why_idle = Some("stopped".into());
                    self.status.save();
                    return Ok(());
                }
            }
        }
    }

    async fn tick(&mut self) -> Result<()> {
        if let Ok(Some(c)) = Config::load() {
            self.cfg = c;
        }
        let today = chrono::Local::now().date_naive();
        if today != self.day {
            self.day = today;
            self.status.positions_today = 0;
            self.status.sent_today_bytes = 0;
            self.status.hourly = vec![0; 24];
        }
        if Instant::now() >= self.next_hello {
            match self.hello().await {
                Ok(r) => {
                    self.next_hello = Instant::now() + Duration::from_secs(r.poll_seconds.clamp(15, 900));
                    self.status.message = r.message.clone();
                    self.status.last_contact = Some(crate::server::db::now());
                    self.status.sent = r.sent.clone();
                    self.reply = Some(r);
                }
                Err(e) => {
                    self.next_hello = Instant::now() + Duration::from_secs(60);
                    self.status.message = Some(format!("cannot reach the farm: {e:#}"));
                }
            }
        }
        let why = self.why_idle();
        let job = self.reply.as_ref().and_then(|r| r.job.clone());
        match (&why, job) {
            (None, Some(job)) => self.work(job).await?,
            (reason, _) => {
                if self.running.is_some() {
                    log(&format!("Stopping datagen: {}", reason.as_deref().unwrap_or("no job")));
                }
                self.stop_datagen(false).await;
                self.status.why_idle = reason.clone().or(Some("no job from the farm".into()));
            }
        }
        self.reap().await;
        self.status.working = self.running.as_ref().is_some_and(|r| r.stop_asked.is_none());
        if self.status.working {
            self.status.why_idle = None;
        }
        self.update_rate();
        if Instant::now() >= self.next_upload {
            self.next_upload = Instant::now() + UPLOAD_EVERY;
            if let Err(e) = self.upload_all().await {
                self.status.message = Some(format!("upload failed, will retry: {e:#}"));
            }
        }
        Ok(())
    }

    /// Why this machine should not work right now (None: it may).
    fn why_idle(&self) -> Option<String> {
        let now = crate::server::db::now();
        if let Some(t) = self.cfg.paused_until
            && t > now {
                return Some(if t == i64::MAX { "paused".into() } else { format!("paused until {}", fmt_time(t)) });
            }
        if !config::within_hours(&self.cfg.limits.hours) {
            return Some("outside its hours".into());
        }
        if self.cfg.limits.on_battery == "pause" && sys::on_battery() {
            return Some("on battery".into());
        }
        None
    }

    async fn hello(&mut self) -> Result<HelloReply> {
        let s = &self.status;
        let h = Hello {
            name: self.cfg.name.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            os: sys::os().into(),
            arch: sys::arch().into(),
            cpu: s.cpu.clone(),
            flags: sys::flags(),
            threads_total: s.threads_total,
            limits: self.cfg.limits.clone(),
            state: State {
                working: s.working,
                run: s.run.clone(),
                threads: s.threads,
                paused_until: self.cfg.paused_until,
                positions_per_hour: s.positions_per_hour,
                disk_free_bytes: sys::disk_free(&self.dir),
                why_idle: s.why_idle.clone(),
            },
        };
        let r = self.http.post(format!("{}/api/v1/hello", self.cfg.server)).bearer_auth(&self.cfg.key).json(&h).send().await?;
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            bail!("the farm does not accept this machine's key (revoked?). Ask the farm's owner for a new one: ironfarm join <key>");
        }
        if !r.status().is_success() {
            bail!("the farm answered {}: {}", r.status(), r.text().await.unwrap_or_default());
        }
        Ok(r.json().await?)
    }

    async fn work(&mut self, job: Job) -> Result<()> {
        let threads = self.cfg.threads(self.status.threads_total);
        if let Some(r) = &self.running {
            let same = r.run == job.run && r.threads == threads && r.engine == job.engine.sha256 && r.net == job.net.sha256 && r.options == job.options;
            if same || r.stop_asked.is_some() {
                return Ok(());
            }
            log(&format!("Restarting datagen: {}", if r.run != job.run { format!("the farm switched to {}", job.run) } else { "settings changed".into() }));
            self.stop_datagen(false).await;
            return Ok(());
        }
        let job_id = format!("{}/{}/{}", job.run, job.engine.sha256, job.net.sha256);
        if self.refused.as_deref() == Some(job_id.as_str()) {
            return Ok(());
        }
        if self.restart_after.is_some_and(|t| Instant::now() < t) {
            return Ok(());
        }
        let engine = self.fetch(&job.engine.sha256, job.engine.bytes, job.engine.url.as_deref(), &format!("IronRook {}", job.engine.version)).await?;
        let net = self.fetch(&job.net.sha256, job.net.bytes, job.net.url.as_deref(), &job.net.name).await?;
        let pair = (job.engine.sha256.clone(), job.net.sha256.clone());
        if !self.checked.contains(&pair) {
            match bench(&engine, &net).await {
                Ok(n) if n == job.engine.bench => {
                    log(&format!("Engine check: bench {n} nodes, matches"));
                    self.checked.insert(pair);
                }
                Ok(n) => {
                    self.refused = Some(job_id);
                    bail!("engine check failed: bench printed {n} nodes, the farm expects {}. Not running it.", job.engine.bench);
                }
                Err(e) => {
                    self.refused = Some(job_id);
                    bail!("engine check failed: {e:#}");
                }
            }
        }
        let out = self.dir.join("runs").join(format!("{}.games", job.run));
        let _ = std::fs::remove_file(stop_file(&out));
        let log_file = std::fs::OpenOptions::new().create(true).append(true).open(out.with_extension("log"))?;
        let mut args: Vec<String> = vec![
            "datagen".into(),
            format!("out={}", out.display()),
            "format=games".into(),
            format!("net={}", net.display()),
            format!("threads={threads}"),
            format!("nodes={}", job.nodes),
            "positions=1000000000000".into(),
        ];
        args.extend(job.options.split_whitespace().map(String::from));
        let child = low_priority(&engine, &args).stdout(Stdio::from(log_file.try_clone()?)).stderr(Stdio::from(log_file)).spawn()
            .with_context(|| format!("starting {}", engine.display()))?;
        log(&format!("Started {} on {threads} thread{} with {} ({})", job.run, if threads == 1 { "" } else { "s" }, job.net.name, job.engine.version));
        self.status.run = Some(job.run.clone());
        self.status.net = Some(job.net.name.clone());
        self.status.engine = Some(job.engine.version.clone());
        self.status.threads = threads;
        self.running = Some(Running { child, run: job.run, threads, engine: job.engine.sha256, net: job.net.sha256, options: job.options, stop_asked: None });
        Ok(())
    }

    /// A file, downloaded once into files/<sha256> and checked: from GitHub
    /// when the job gives a link, else (or when that fails) from the farm.
    async fn fetch(&self, sha: &str, bytes: u64, url: Option<&str>, what: &str) -> Result<PathBuf> {
        let path = self.dir.join("files").join(sha);
        if path.exists() {
            return Ok(path);
        }
        log(&format!("Downloading {what} ({:.1} MB)", bytes as f64 / 1e6));
        let mut body = None;
        if let Some(u) = url {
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
        std::fs::write(&tmp, &body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &path)?;
        log(&format!("Downloaded {what}, checksum OK"));
        Ok(path)
    }

    /// Asks datagen to finish its games and stop; with `wait`, waits for it.
    async fn stop_datagen(&mut self, wait: bool) {
        let Some(r) = &mut self.running else { return };
        if r.stop_asked.is_none() {
            let out = self.dir.join("runs").join(format!("{}.games", r.run));
            let _ = std::fs::write(stop_file(&out), b"");
            r.stop_asked = Some(Instant::now());
        }
        if wait {
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline {
                self.reap().await;
                if self.running.is_none() {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if let Some(r) = &mut self.running {
                let _ = r.child.kill();
            }
            self.reap().await;
        }
    }

    /// Notices a datagen that has ended, and kills one that ignores its stop file.
    async fn reap(&mut self) {
        let Some(r) = &mut self.running else { return };
        if r.stop_asked.is_some_and(|t| t.elapsed() > STOP_GRACE) {
            let _ = r.child.kill();
        }
        if let Ok(Some(code)) = r.child.try_wait() {
            let out = self.dir.join("runs").join(format!("{}.games", r.run));
            let _ = std::fs::remove_file(stop_file(&out));
            if r.stop_asked.is_none() {
                log(&format!("datagen stopped by itself ({code}); restarting in 30 s"));
                self.restart_after = Some(Instant::now() + Duration::from_secs(30));
            }
            self.running = None;
        }
    }

    /// Positions per hour from the last progress line datagen wrote ("... 1501/s ...").
    fn update_rate(&mut self) {
        let Some(r) = &self.running else {
            self.status.positions_per_hour = 0.0;
            return;
        };
        let log_path = self.dir.join("runs").join(format!("{}.log", r.run));
        if let Some(rate) = last_rate(&log_path) {
            self.status.positions_per_hour = rate * 3600.0;
        }
    }

    /// Sends every run file's unsent whole games, in batches of up to 32 MB.
    async fn upload_all(&mut self) -> Result<()> {
        let Some(sent) = self.reply.as_ref().map(|r| r.sent.clone()) else { return Ok(()) };
        let mut sent: BTreeMap<String, u64> = sent;
        let mut waiting = 0u64;
        let files: Vec<PathBuf> = std::fs::read_dir(self.dir.join("runs"))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "games"))
            .collect();
        for path in files {
            let run = path.file_stem().unwrap().to_string_lossy().to_string();
            let mut done = sent.get(&run).copied().unwrap_or(0);
            loop {
                let size = std::fs::metadata(&path)?.len();
                if done > size {
                    self.status.message = Some(format!("the farm holds more of {run} than this machine has; not sending it (ask the farm's owner)"));
                    break;
                }
                if size == done {
                    break;
                }
                let n = (size - done).min(UPLOAD_MAX);
                let chunk = read_range(&path, done, n)?;
                let (whole, games) = proto::whole_games(&chunk);
                if whole == 0 {
                    waiting += size - done;
                    break;
                }
                let body = chunk[..whole].to_vec();
                let positions = proto::positions_in(&body);
                let r = self
                    .http
                    .post(format!("{}/api/v1/upload", self.cfg.server))
                    .query(&[("run", run.as_str()), ("offset", &done.to_string()), ("name", &self.cfg.name)])
                    .bearer_auth(&self.cfg.key)
                    .header("x-sha256", proto::sha256_hex(&body))
                    .body(body)
                    .send()
                    .await?;
                let code = r.status();
                if code == reqwest::StatusCode::CONFLICT {
                    let u: UploadReply = r.json().await?;
                    done = u.size;
                    continue;
                }
                if !code.is_success() {
                    bail!("the farm refused {run}: {} {}", code, r.text().await.unwrap_or_default());
                }
                let u: UploadReply = r.json().await?;
                done = u.size;
                self.status.positions_today += positions;
                {
                    use chrono::Timelike;
                    if self.status.hourly.len() != 24 { self.status.hourly = vec![0; 24]; }
                    self.status.hourly[chrono::Local::now().hour() as usize] += positions;
                }
                self.status.sent_today_bytes += whole as u64;
                self.status.last_upload = Some(crate::server::db::now());
                log(&format!("Sent {games} game{} of {run} ({}), confirmed", if games == 1 { "" } else { "s" }, super::commands::size(whole as u64)));
            }
            sent.insert(run, done);
        }
        self.status.sent = sent.clone();
        self.status.waiting_bytes = waiting;
        if let Some(r) = &mut self.reply {
            r.sent = sent;
        }
        Ok(())
    }
}

fn stop_file(out: &Path) -> PathBuf {
    PathBuf::from(format!("{}.stop", out.display()))
}

fn read_range(path: &Path, from: u64, n: u64) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity(n as usize);
    f.take(n).read_to_end(&mut buf)?;
    Ok(buf)
}

fn last_rate(log_path: &Path) -> Option<f64> {
    let text = std::fs::read_to_string(log_path).ok()?;
    let tail = &text[text.len().saturating_sub(4096)..];
    tail.lines().rev().find_map(|l| {
        l.split_whitespace().find_map(|w| w.strip_suffix("/s").and_then(|n| n.parse::<f64>().ok()))
    })
}

/// A command that runs at low priority, so the owner's own programs come first.
fn low_priority(program: &Path, args: &[String]) -> Command {
    #[cfg(unix)]
    {
        // Lowered to niceness 10, unless already at least that low (the
        // systemd service runs at Nice=10, and nice adds up).
        let now: i32 = std::process::Command::new("nice").output().ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0);
        if now < 10 && (Path::new("/usr/bin/nice").exists() || Path::new("/bin/nice").exists()) {
            let mut c = Command::new("nice");
            c.arg("-n").arg((10 - now).to_string()).arg(program).args(args);
            return c;
        }
    }
    let mut c = Command::new(program);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0000_4000); // BELOW_NORMAL_PRIORITY_CLASS
    }
    c
}

/// Runs `<engine> bench EvalFile=<net>` and returns the node count it prints.
async fn bench(engine: &Path, net: &Path) -> Result<u64> {
    let out = tokio::process::Command::new(engine).arg("bench").arg(format!("EvalFile={}", net.display())).output().await?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    text.lines()
        .rev()
        .find_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            w.windows(2).find(|p| p[1] == "nodes").and_then(|p| p[0].parse().ok())
        })
        .context("bench printed no node count")
}

pub fn fmt_time(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}
