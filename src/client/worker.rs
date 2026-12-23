//! `ironfarm run`: the client's working loop. Every few seconds it rereads the
//! owner's settings; every poll it says hello and gets its job; it downloads
//! and checks the engine and net, runs `ironrook datagen` while allowed, and
//! sends finished games in checked batches. Downloads and uploads run beside
//! the loop, so the farm keeps hearing from the machine and a pause works at
//! once.

use super::config::{self, Config, Install, Status, log};
use super::runs::{At, RunFile};
use super::{engine, sys};
use crate::proto::{self, Hello, HelloReply, Job, State, UploadReply, WantedLimits};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

/// Batches start small and grow while they go through quickly, so a slow line
/// still finishes one well inside the request's time limit.
const BATCH_MIN: u64 = 512 << 10;
const BATCH_START: u64 = 4 << 20;
const BATCH_MAX: u64 = 32 << 20;
const TICK: Duration = Duration::from_secs(5);
/// How long a run is given to finish its games after the stop file appears.
const STOP_GRACE: Duration = Duration::from_secs(600);
/// Below this much free disk (MB; IRONFARM_CLEAR_BELOW_MB changes it), games
/// verified on Hugging Face are cleared here…
const LOW_DISK_MB: u64 = 3 << 10;
/// …when that gives at least this much…
const WORTH_CLEARING: u64 = 100 << 20;
/// …and below this much the machine stops working.
const FULL_DISK: u64 = 500 << 20;

/// A number from the environment, or the default.
fn number(var: &str, default: u64) -> u64 {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// The same in seconds (tests use short ones).
fn seconds(var: &str, default: u64) -> Duration { Duration::from_secs(number(var, default)) }

struct Running {
    child: Child,
    run: String,
    threads: u32,
    engine: String,
    net: String,
    /// The datagen options it was started with (a change, e.g. a new shard
    /// when machines join the farm, restarts it after its current games).
    options: String,
    started: Instant,
    stop_asked: Option<Instant>,
}

/// Getting a job's engine and net ready: their paths.
type Preparing = JoinHandle<Result<(PathBuf, PathBuf)>>;

/// A job that did not pass its checks, tried again after a while.
struct Failed {
    job: String,
    retry: Instant,
    why: String,
}

/// What an upload in progress has done so far; the loop collects it.
#[derive(Default)]
struct Progress {
    sent: BTreeMap<String, u64>,
    positions: u64,
    bytes: u64,
    last: Option<i64>,
    batch: u64,
}

#[derive(Default)]
struct Outcome {
    error: Option<String>,
    key_refused: bool,
    /// Runs whose file no longer lines up with the farm's copy, and its size.
    parted: Vec<(String, u64)>,
    waiting: u64,
}

pub struct Worker {
    http: reqwest::Client,
    dir: PathBuf,
    cfg: Config,
    install: Install,
    reply: Option<HelloReply>,
    next_hello: Instant,
    next_upload: Instant,
    upload_every: Duration,
    running: Option<Running>,
    /// (engine sha, net sha) pairs whose bench matched.
    checked: HashSet<(String, String)>,
    preparing: Option<(String, Preparing)>,
    ready: Option<(String, PathBuf, PathBuf)>,
    failed: Option<Failed>,
    restart_after: Option<Instant>,
    /// Times datagen ended by itself soon after starting, in a row.
    crashes: u32,
    uploading: Option<JoinHandle<Outcome>>,
    progress: Arc<Mutex<Progress>>,
    batch: u64,
    /// Files checked against the farm's sizes since this program started.
    lined_up: bool,
    /// Runs to realign once datagen is not writing them: farm's size.
    parted: BTreeMap<String, u64>,
    times_parted: u32,
    key_refused: bool,
    disk_free: u64,
    low_disk_mb: u64,
    /// The key is gone or `leave` was asked for: finish, send, exit.
    leaving: bool,
    left_tried: Option<Instant>,
    status: Status,
    day: chrono::NaiveDate,
    /// Held for as long as this program runs (one client per folder).
    _lock: std::fs::File,
}

impl Worker {
    pub fn new(cfg: Config) -> Result<Worker> {
        let dir = sys::data_dir();
        for d in ["files", "runs"] {
            std::fs::create_dir_all(dir.join(d))?;
        }
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("client.lock"))?;
        if lock.try_lock().is_err() {
            bail!("IronFarm is already running on this machine (see `ironfarm status`)");
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("ironfarm/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .build()?;
        let install = Install::ensure(&cfg.server, false)?;
        let _ = std::fs::remove_file(stop_file(&dir));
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
        let upload_every = seconds("IRONFARM_UPLOAD_SECONDS", 180);
        let leaving = cfg.leaving;
        Ok(Worker {
            http, dir, cfg, install, reply: None, next_hello: Instant::now(), next_upload: Instant::now() + upload_every.min(Duration::from_secs(60)),
            upload_every, running: None, checked: HashSet::new(), preparing: None, ready: None, failed: None, restart_after: None, crashes: 0,
            uploading: None, progress: Default::default(), batch: BATCH_START, lined_up: false, parted: BTreeMap::new(), times_parted: 0,
            key_refused: false, disk_free: 0, low_disk_mb: number("IRONFARM_CLEAR_BELOW_MB", LOW_DISK_MB), leaving, left_tried: None, status, day: chrono::Local::now().date_naive(), _lock: lock,
        })
    }

    pub async fn run(mut self) -> Result<()> {
        log(&format!("IronFarm {} started on {} ({})", env!("CARGO_PKG_VERSION"), self.cfg.name, self.status.cpu));
        let mut stop = Box::pin(proto::stop_signal());
        let tick = TICK.min(self.upload_every);
        loop {
            if let Err(e) = self.tick().await {
                self.status.message = Some(format!("{e:#}"));
            }
            self.save_status();
            if self.leaving && self.left().await? {
                return Ok(());
            }
            tokio::select! {
                _ = tokio::time::sleep(tick) => if !stop_file(&self.dir).exists() { continue },
                _ = &mut stop => {}
            }
            let _ = std::fs::remove_file(stop_file(&self.dir));
            log("Stopping: finishing the games in progress, then sending them");
            // Asked twice: stop at once.
            tokio::select! {
                _ = self.finish(Duration::from_secs(120)) => {}
                _ = proto::stop_signal() => if let Some(r) = &mut self.running { let _ = r.child.kill(); }
            }
            self.status.working = false;
            self.status.why_idle = Some("stopped".into());
            self.save_status();
            return Ok(());
        }
    }

    fn save_status(&mut self) {
        self.status.updated = crate::server::db::now();
        self.status.save();
    }

    /// Lets datagen finish its games, then sends everything (for at most `limit`).
    async fn finish(&mut self, limit: Duration) {
        self.stop_datagen(true).await;
        let _ = tokio::time::timeout(limit, async {
            if let Some(t) = self.uploading.take() && let Ok(o) = t.await {
                self.uploaded(o);
            }
            self.start_upload();
            if let Some(t) = self.uploading.take() && let Ok(o) = t.await {
                self.uploaded(o);
            }
        }).await;
        self.collect();
    }

    /// `ironfarm leave`: stops and sends; true once nothing is left to send
    /// (or it cannot be sent) and the key is forgotten.
    async fn left(&mut self) -> Result<bool> {
        let by_hand = Config::load()?.is_none();
        if self.left_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) || by_hand {
            self.left_tried = Some(Instant::now());
            if self.reply.is_none() && !self.key_refused {
                self.check_in().await;
            }
            self.finish(Duration::from_secs(1800)).await;
        }
        if self.status.waiting_bytes > 0 && !self.key_refused && !by_hand {
            self.status.why_idle = Some("leaving the farm: sending the last games".into());
            return Ok(false);
        }
        let unsent = self.status.waiting_bytes;
        if !by_hand {
            std::fs::remove_file(Config::path())?;
        }
        log(&format!("Left the farm; key forgotten{}", if unsent > 0 { format!(" ({} could not be sent)", super::commands::size(unsent)) } else { String::new() }));
        self.status.working = false;
        self.status.why_idle = Some("left the farm".into());
        self.save_status();
        Ok(true)
    }

    async fn tick(&mut self) -> Result<()> {
        self.read_settings();
        let today = chrono::Local::now().date_naive();
        if today != self.day {
            self.day = today;
            self.status.positions_today = 0;
            self.status.sent_today_bytes = 0;
            self.status.hourly = vec![0; 24];
        }
        if Instant::now() >= self.next_hello {
            self.check_in().await;
        }
        self.collect();
        if self.uploading.as_ref().is_some_and(|t| t.is_finished()) && let Some(t) = self.uploading.take() {
            match t.await {
                Ok(o) => self.uploaded(o),
                Err(e) => self.status.message = Some(format!("upload stopped: {e}")),
            }
        }
        self.reap();
        self.line_up()?;
        self.realign()?;
        self.make_room()?;
        self.status.problem = self.problem();
        let why = self.why_idle();
        let job = self.reply.as_ref().and_then(|r| r.job.clone());
        let mut result = Ok(());
        match (&why, job) {
            (None, Some(job)) => result = self.work(job).await,
            (reason, _) => {
                if let Some(r) = &self.running && r.stop_asked.is_none() {
                    log(&format!("Stopping datagen: {}", reason.as_deref().unwrap_or("no job")));
                }
                if let Some((_, t)) = self.preparing.take() {
                    t.abort();
                }
                self.stop_datagen(false).await;
                self.status.why_idle = reason.clone().or(Some("no job from the farm".into()));
            }
        }
        self.status.working = self.running.as_ref().is_some_and(|r| r.stop_asked.is_none());
        if self.status.working {
            self.status.why_idle = None;
        }
        self.update_rate();
        if Instant::now() >= self.next_upload && self.uploading.is_none() && !self.leaving {
            self.next_upload = Instant::now() + self.upload_every;
            self.start_upload();
        }
        result
    }

    /// Takes over what the commands and the status page wrote to config.json.
    fn read_settings(&mut self) {
        match Config::load() {
            Ok(Some(c)) => {
                if (&c.key, &c.server) != (&self.cfg.key, &self.cfg.server) {
                    log(&format!("Now on the farm at {} with another key", c.server));
                    // Another farm has other sizes; another key on the same one has not.
                    self.lined_up &= c.server == self.cfg.server;
                    self.reply = None;
                    self.key_refused = false;
                    self.next_hello = Instant::now();
                    self.status.server = c.server.clone();
                }
                if c.custom_builds != self.cfg.custom_builds {
                    self.failed = None;
                }
                self.leaving = c.leaving;
                self.cfg = c;
            }
            // Its key was removed: stop, send what is waiting, end.
            Ok(None) => self.leaving = true,
            Err(_) => {} // being written, or damaged: keep the settings in memory
        }
    }

    async fn check_in(&mut self) {
        self.disk_free = sys::disk_free(&self.dir);
        match self.hello().await {
            Ok(Some(r)) => {
                self.next_hello = Instant::now() + Duration::from_secs(r.poll_seconds.clamp(1, 900));
                self.key_refused = false;
                self.status.message = r.message.clone();
                self.status.last_contact = Some(crate::server::db::now());
                if r.machine != self.cfg.name && Config::load().is_ok_and(|c| c.is_some()) {
                    log(&format!("The farm has another machine called {}: this one is {} there", self.cfg.name, r.machine));
                    self.cfg.name = r.machine.clone();
                    let _ = self.cfg.save();
                }
                if let Some(w) = &r.limits {
                    self.new_limits(w);
                }
                self.status.machine = r.machine.clone();
                self.status.sent = r.sent.clone();
                self.reply = Some(r);
            }
            Ok(None) => {
                self.next_hello = Instant::now() + Duration::from_secs(300);
                if !self.key_refused {
                    log("The farm no longer accepts this machine's key; stopping");
                }
                self.key_refused = true;
                self.reply = None;
                self.status.message = Some("The farm does not accept this machine's key (revoked?). Ask the farm's owner for a new one: ironfarm join <key>".into());
            }
            // Out of reach: carry on with the last job, send later.
            Err(e) => {
                self.next_hello = Instant::now() + seconds("IRONFARM_UPLOAD_SECONDS", 60).min(Duration::from_secs(60));
                self.status.message = Some(format!("cannot reach the farm, will retry: {e:#}"));
            }
        }
    }

    /// Limits from the farm's owner: taken over once, and only when this
    /// machine's own settings allow it (whatever the farm says).
    fn new_limits(&mut self, w: &WantedLimits) {
        // The file, not the copy in memory: it may have changed since.
        let Ok(Some(mut c)) = Config::load() else { return };
        if !c.limits.remote || w.id <= c.limits_id {
            return;
        }
        c.limits_id = w.id;
        let text = match w.check(self.status.threads_total) {
            Ok(()) => {
                let l = &mut c.limits;
                l.threads = w.threads.or(l.threads);
                l.hours = w.hours.clone().unwrap_or(std::mem::take(&mut l.hours));
                l.on_battery = w.on_battery.clone().unwrap_or(std::mem::take(&mut l.on_battery));
                format!("Limits changed by the farm's owner: {}", super::commands::describe_limits(&c))
            }
            Err(e) => format!("Limits from the farm's owner not used: {e}"),
        };
        if c.save().is_ok() {
            log(&text);
            self.cfg = c;
        }
    }

    /// Says hello; None when the farm does not accept the key.
    async fn hello(&self) -> Result<Option<HelloReply>> {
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
                disk_free_bytes: self.disk_free,
                why_idle: s.why_idle.clone(),
                problem: s.problem.clone(),
            },
            install: Some(self.install.id.clone()),
            limits_id: self.cfg.limits_id,
        };
        let r = self.http.post(format!("{}/api/v1/hello", self.cfg.server)).timeout(Duration::from_secs(30)).bearer_auth(&self.cfg.key).json(&h).send().await?;
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        if !r.status().is_success() {
            bail!("the farm answered {}: {}", r.status(), r.text().await.unwrap_or_default());
        }
        Ok(Some(r.json().await?))
    }

    /// Once after starting or joining, with the farm's sizes and before
    /// datagen runs: files that lost their end in a power cut continue after
    /// what the farm has.
    fn line_up(&mut self) -> Result<()> {
        if self.lined_up || self.running.is_some() || self.uploading.is_some() {
            return Ok(());
        }
        let Some(r) = &self.reply else { return Ok(()) };
        let moved = self.install.server != self.cfg.server;
        for f in RunFile::all(&self.dir) {
            if moved {
                // Games made for another farm stay out of this one.
                f.start_after(r.sent.get(&f.run).copied().unwrap_or(0))?;
                continue;
            }
            let ahead = f.catch_up(r.sent.get(&f.run).copied().unwrap_or(0))?;
            if ahead > 0 {
                log(&format!("The farm has {} of {} that this machine lost (a power cut?); going on after it", super::commands::size(ahead), f.run));
            }
        }
        if moved {
            self.install.server = self.cfg.server.clone();
            self.install.save()?;
        }
        self.lined_up = true;
        Ok(())
    }

    /// Something to look at, for the owner here and the farm's.
    fn problem(&self) -> Option<String> {
        if let Some(f) = &self.failed {
            return Some(f.why.clone());
        }
        if self.disk_free > 0 && self.disk_free < FULL_DISK {
            return Some(format!("the disk is nearly full ({} free)", super::commands::size(self.disk_free)));
        }
        if self.crashes >= 3 {
            return Some(format!("datagen keeps stopping; see the .log file in {}", self.dir.join("runs").display()));
        }
        None
    }

    /// Why this machine should not work right now (None: it may).
    fn why_idle(&self) -> Option<String> {
        let now = crate::server::db::now();
        if self.leaving {
            return Some("leaving the farm".into());
        }
        if self.key_refused {
            return Some("the farm does not accept its key".into());
        }
        if !self.lined_up && self.running.is_some() {
            return Some("changing to another farm".into());
        }
        if let Some(t) = self.cfg.paused_until && t > now {
            return Some(if t == i64::MAX { "paused".into() } else { format!("paused until {}", fmt_time(t)) });
        }
        if !config::within_hours(&self.cfg.limits.hours) {
            return Some("outside its hours".into());
        }
        if self.cfg.limits.on_battery == "pause" && sys::on_battery() {
            return Some("on battery".into());
        }
        if self.disk_free > 0 && self.disk_free < FULL_DISK {
            return Some("the disk is nearly full".into());
        }
        None
    }

    async fn work(&mut self, job: Job) -> Result<()> {
        let threads = self.cfg.threads(self.status.threads_total);
        if let Some(r) = &self.running {
            let same = r.run == job.run && r.threads == threads && r.engine == job.engine.sha256 && r.net == job.net.sha256 && r.options == job.options;
            if same || r.stop_asked.is_some() {
                return Ok(());
            }
        }
        // Get the job's files ready first; what is running goes on meanwhile.
        let id = format!("{}/{}/{}/{}/{}", job.run, job.engine.sha256, job.net.sha256, job.options, self.cfg.custom_builds);
        if self.ready.as_ref().is_none_or(|r| r.0 != id) {
            return self.prepare(id, job).await;
        }
        if let Some(r) = &self.running {
            log(&format!("Restarting datagen: {}", if r.run != job.run { format!("the farm switched to {}", job.run) } else { "settings changed".into() }));
            self.stop_datagen(false).await;
            return Ok(());
        }
        if self.restart_after.is_some_and(|t| Instant::now() < t) {
            return Ok(());
        }
        let Some((_, engine, net)) = self.ready.clone() else { return Ok(()) };
        self.start(job, threads, &engine, &net)
    }

    /// Downloads and checks the job's engine and net, beside the loop.
    async fn prepare(&mut self, id: String, job: Job) -> Result<()> {
        if let Some(why) = self.failed.as_ref().filter(|f| f.job == id && Instant::now() < f.retry).map(|f| f.why.clone()) {
            self.stop_datagen(false).await;
            self.status.why_idle = Some(why);
            return Ok(());
        }
        match self.preparing.take() {
            Some((pid, task)) if pid == id => {
                if !task.is_finished() {
                    self.preparing = Some((pid, task));
                    self.status.why_idle = Some(format!("getting IronRook {} and {} ready", job.engine.version, job.net.name));
                    return Ok(());
                }
                match task.await.context("preparing the job").and_then(|r| r) {
                    Ok((engine, net)) => {
                        self.checked.insert((job.engine.sha256.clone(), job.net.sha256.clone()));
                        self.failed = None;
                        self.ready = Some((id, engine, net));
                        return Ok(());
                    }
                    Err(e) => {
                        let refused = e.downcast_ref::<engine::Refused>().is_some();
                        let why = format!("{e:#}");
                        if self.failed.as_ref().is_none_or(|f| f.why != why) {
                            log(&format!("Not running {}: {why}", job.run));
                        }
                        // Tried again later: the cause may pass (or be fixed on the farm).
                        let wait = if refused { seconds("IRONFARM_RETRY_SECONDS", 1800) } else { seconds("IRONFARM_RETRY_SECONDS", 300) };
                        self.failed = Some(Failed { job: id, retry: Instant::now() + wait, why: why.clone() });
                        self.stop_datagen(false).await;
                        self.status.why_idle = Some(why);
                        return Ok(());
                    }
                }
            }
            Some((_, task)) => task.abort(),
            None => {}
        }
        let known = self.checked.contains(&(job.engine.sha256.clone(), job.net.sha256.clone()));
        let task = engine::prepare(self.http.clone(), self.dir.clone(), self.cfg.clone(), job, known);
        self.preparing = Some((id, tokio::spawn(task)));
        self.status.why_idle = Some("checking its new job".into());
        Ok(())
    }

    fn start(&mut self, job: Job, threads: u32, engine: &Path, net: &Path) -> Result<()> {
        let file = RunFile::new(&self.dir, &job.run);
        let Some(lock) = engine::lock_output(&file.games)? else {
            // Started by an IronFarm that was killed: let it finish its games.
            std::fs::write(engine::stop_file(&file.games), b"")?;
            self.status.why_idle = Some("an earlier datagen is still finishing its games".into());
            return Ok(());
        };
        let sent = self.reply.as_ref().and_then(|r| r.sent.get(&job.run).copied()).unwrap_or(0);
        file.catch_up(sent)?;
        let _ = std::fs::remove_file(engine::stop_file(&file.games));
        let log_file = std::fs::OpenOptions::new().create(true).append(true).open(file.games.with_extension("log"))?;
        // The run's options first: the last value counts, so this machine's own do.
        let mut args: Vec<String> = vec!["datagen".into()];
        args.extend(job.options.split_whitespace().map(String::from));
        args.extend([
            format!("nodes={}", job.nodes),
            format!("out={}", file.games.display()),
            "format=games".into(),
            format!("net={}", net.display()),
            format!("threads={threads}"),
            "positions=1000000000000".into(),
        ]);
        let child = engine::low_priority(engine, &args)
            .stdin(lock)
            .stdout(Stdio::from(log_file.try_clone()?))
            .stderr(Stdio::from(log_file))
            .spawn()
            .with_context(|| format!("starting {}", engine.display()))?;
        log(&format!("Started {} on {threads} thread{} with {} ({})", job.run, if threads == 1 { "" } else { "s" }, job.net.name, job.engine.version));
        self.status.run = Some(job.run.clone());
        self.status.net = Some(job.net.name.clone());
        self.status.engine = Some(job.engine.version.clone());
        self.status.threads = threads;
        engine::remove_old_files(&self.dir, &[&job.engine.sha256, &job.net.sha256]);
        self.running = Some(Running { child, run: job.run, threads, engine: job.engine.sha256, net: job.net.sha256, options: job.options, started: Instant::now(), stop_asked: None });
        Ok(())
    }

    /// Asks datagen to finish its games and stop; with `wait`, waits for it.
    async fn stop_datagen(&mut self, wait: bool) {
        let Some(r) = &mut self.running else { return };
        if r.stop_asked.is_none() {
            let _ = std::fs::write(engine::stop_file(&RunFile::new(&self.dir, &r.run).games), b"");
            r.stop_asked = Some(Instant::now());
        }
        if wait {
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline {
                self.reap();
                if self.running.is_none() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if let Some(r) = &mut self.running {
                let _ = r.child.kill();
            }
            self.reap();
        }
    }

    /// Notices a datagen that has ended, and kills one that ignores its stop file.
    fn reap(&mut self) {
        let Some(r) = &mut self.running else { return };
        if r.stop_asked.is_some_and(|t| t.elapsed() > STOP_GRACE) {
            let _ = r.child.kill();
        }
        if let Ok(Some(code)) = r.child.try_wait() {
            let _ = std::fs::remove_file(engine::stop_file(&RunFile::new(&self.dir, &r.run).games));
            if r.stop_asked.is_none() {
                self.crashes = if r.started.elapsed() < Duration::from_secs(600) { self.crashes + 1 } else { 1 };
                let wait = 30 * (1 << self.crashes.min(6)) / 2;
                log(&format!("datagen stopped by itself ({code}); restarting in {wait} s"));
                self.restart_after = Some(Instant::now() + Duration::from_secs(wait));
            }
            self.running = None;
        } else if r.started.elapsed() > Duration::from_secs(600) {
            self.crashes = 0;
        }
    }

    /// Positions per hour from the last progress line datagen wrote ("... 1501/s ...").
    fn update_rate(&mut self) {
        let Some(r) = &self.running else {
            self.status.positions_per_hour = 0.0;
            return;
        };
        if let Some(rate) = last_rate(&RunFile::new(&self.dir, &r.run).games.with_extension("log")) {
            self.status.positions_per_hour = rate * 3600.0;
        }
    }

    /// With the disk low, clears games that are verified on Hugging Face:
    /// whole files of other runs, and the front of the current one (datagen
    /// stops for that and goes on after).
    fn make_room(&mut self) -> Result<()> {
        if self.disk_free == 0 || self.disk_free >> 20 > self.low_disk_mb || self.uploading.is_some() || !self.lined_up {
            return Ok(());
        }
        let Some(r) = &self.reply else { return Ok(()) };
        let current = self.running.as_ref().map(|x| x.run.clone());
        let mut freed = 0;
        for f in RunFile::all(&self.dir) {
            let safe = r.safe.get(&f.run).copied().unwrap_or(0);
            let gain = safe.saturating_sub(f.at()?.farm);
            if current.as_ref() == Some(&f.run) {
                if gain > WORTH_CLEARING.min(f.len() / 2) && let Some(x) = &mut self.running && x.stop_asked.is_none() {
                    log("The disk is getting full: pausing datagen to clear games already on Hugging Face");
                    std::fs::write(engine::stop_file(&f.games), b"")?;
                    x.stop_asked = Some(Instant::now());
                }
                continue;
            }
            if r.job.as_ref().is_none_or(|j| j.run != f.run) {
                freed += f.delete_if_safe(safe)?;
            }
            if gain > 0 && f.games.exists() {
                freed += f.clear(safe)?;
            }
        }
        if freed > 0 {
            log(&format!("Cleared {} of games already verified on Hugging Face", super::commands::size(freed)));
            self.disk_free = sys::disk_free(&self.dir);
        }
        Ok(())
    }

    /// Files that no longer line up with the farm's: new games follow what the
    /// farm holds. When it happens twice, another computer is using this
    /// installation's id (a copied disk): this one takes a new id, and the
    /// farm lists it as a machine of its own.
    fn realign(&mut self) -> Result<()> {
        if self.parted.is_empty() || self.uploading.is_some() {
            return Ok(());
        }
        if let Some(r) = &mut self.running && (self.parted.contains_key(&r.run) || self.times_parted >= 2) {
            if r.stop_asked.is_none() {
                std::fs::write(engine::stop_file(&RunFile::new(&self.dir, &r.run).games), b"")?;
                r.stop_asked = Some(Instant::now());
            }
            return Ok(());
        }
        let parted = std::mem::take(&mut self.parted);
        if self.times_parted >= 2 {
            log("Another computer seems to use this installation's id; taking a new one");
            let sent = self.reply.as_ref().map(|r| r.sent.clone()).unwrap_or_default();
            for f in RunFile::all(&self.dir) {
                let at = f.at()?;
                match sent.get(&f.run) {
                    // What the farm has stays under the old id; the rest follows under the new one.
                    Some(&s) if !parted.contains_key(&f.run) && s >= at.farm && at.local + (s - at.farm) <= f.len() =>
                        f.set_at(At { local: at.local + (s - at.farm), farm: 0 })?,
                    Some(_) => f.start_after(0)?,
                    None => {}
                }
            }
            self.install = Install::ensure(&self.cfg.server, true)?;
            self.times_parted = 0;
            self.reply = None;
            self.next_hello = Instant::now();
            return Ok(());
        }
        for (run, size) in parted {
            log(&format!("{run} here no longer matches the farm's copy; games made from now on follow what the farm has"));
            RunFile::new(&self.dir, &run).start_after(size)?;
        }
        Ok(())
    }

    // ---------- sending

    fn start_upload(&mut self) {
        let Some(r) = self.reply.as_ref().filter(|_| self.lined_up && self.parted.is_empty()) else {
            self.status.waiting_bytes = waiting(&self.dir, &self.status.sent);
            return;
        };
        let up = Uploader {
            http: self.http.clone(), dir: self.dir.clone(), cfg: self.cfg.clone(), install: self.install.id.clone(),
            sent: r.sent.clone(), batch: self.batch, progress: self.progress.clone(),
        };
        self.uploading = Some(tokio::spawn(up.run()));
    }

    /// Takes over what the upload in progress has done so far.
    fn collect(&mut self) {
        let p = std::mem::take(&mut *self.progress.lock().unwrap());
        if p.batch > 0 {
            self.batch = p.batch;
        }
        for (run, size) in p.sent {
            if let Some(r) = &mut self.reply {
                r.sent.insert(run.clone(), size);
            }
            self.status.sent.insert(run, size);
        }
        self.status.positions_today += p.positions;
        self.status.sent_today_bytes += p.bytes;
        if p.positions > 0 {
            use chrono::Timelike;
            if self.status.hourly.len() != 24 {
                self.status.hourly = vec![0; 24];
            }
            self.status.hourly[chrono::Local::now().hour() as usize] += p.positions;
        }
        if p.last.is_some() {
            self.status.last_upload = p.last;
        }
    }

    fn uploaded(&mut self, o: Outcome) {
        self.collect();
        self.status.waiting_bytes = o.waiting;
        if let Some(e) = o.error {
            self.status.message = Some(e);
        }
        if o.key_refused {
            self.next_hello = Instant::now(); // which stops the work
        }
        if !o.parted.is_empty() {
            self.times_parted += 1;
            self.parted.extend(o.parted);
        }
    }
}

/// Bytes of whole games here that the farm has not confirmed.
fn waiting(dir: &Path, sent: &BTreeMap<String, u64>) -> u64 {
    RunFile::all(dir)
        .iter()
        .filter_map(|f| {
            let at = f.at().ok()?;
            let done = at.local + sent.get(&f.run).copied().unwrap_or(0).saturating_sub(at.farm);
            if done >= f.len() { Some(0) } else { Some(f.whole_end(done).ok()? - done) }
        })
        .sum()
}

struct Uploader {
    http: reqwest::Client,
    dir: PathBuf,
    cfg: Config,
    install: String,
    sent: BTreeMap<String, u64>,
    batch: u64,
    progress: Arc<Mutex<Progress>>,
}

enum Sent { Done, Parted(u64), KeyRefused }

impl Uploader {
    /// Sends every run file's unsent whole games. Trouble with one file does
    /// not hold up the others.
    async fn run(mut self) -> Outcome {
        let mut o = Outcome::default();
        for f in RunFile::all(&self.dir) {
            match self.file(&f).await {
                Ok(Sent::Done) => {}
                Ok(Sent::Parted(size)) => o.parted.push((f.run.clone(), size)),
                Ok(Sent::KeyRefused) => { o.key_refused = true; break; }
                Err(e) => o.error = Some(format!("upload failed, will retry: {e:#}")),
            }
        }
        o.waiting = waiting(&self.dir, &self.sent);
        o
    }

    async fn file(&mut self, f: &RunFile) -> Result<Sent> {
        let at = f.at()?;
        let mut done = self.sent.get(&f.run).copied().unwrap_or(0);
        let mut conflicts = 0;
        loop {
            if done < at.farm {
                bail!("the farm holds less of {} than it confirmed before; not sending more of it (tell the farm's owner)", f.run);
            }
            let (local, size) = (at.local + (done - at.farm), f.len());
            if local > size {
                return Ok(Sent::Parted(done));
            }
            if local == size {
                break;
            }
            // On the disk here for good before the farm has it.
            f.sync()?;
            let n = (size - local).min(self.batch);
            let mut body = f.read(local, n)?;
            let (whole, games) = proto::whole_games(&body);
            if whole == 0 {
                if n < size - local && n < BATCH_MIN {
                    self.batch = BATCH_MIN;
                    continue;
                }
                if size - local > BATCH_MIN {
                    return Ok(Sent::Parted(done)); // no game is that long
                }
                break; // a game being written just now
            }
            body.truncate(whole);
            let Ok((_, positions)) = proto::check_games(&body) else { return Ok(Sent::Parted(done)) };
            let mut q = vec![("run", f.run.clone()), ("offset", done.to_string()), ("name", self.cfg.name.clone()), ("install", self.install.clone())];
            if let Some(t) = f.tail(at, local)? {
                q.push(("tail", t));
            }
            let began = Instant::now();
            let sent = self.http.post(format!("{}/api/v1/upload", self.cfg.server)).query(&q).bearer_auth(&self.cfg.key)
                .header("x-sha256", proto::sha256_hex(&body)).body(body).send().await;
            let r = match sent {
                Ok(r) => r,
                Err(e) => {
                    self.set_batch((self.batch / 4).max(BATCH_MIN));
                    return Err(e.into());
                }
            };
            let code = r.status();
            if code == reqwest::StatusCode::UNAUTHORIZED {
                return Ok(Sent::KeyRefused);
            }
            if code == reqwest::StatusCode::CONFLICT {
                let u: UploadReply = r.json().await?;
                conflicts += 1;
                if u.differs || conflicts > 5 {
                    return Ok(Sent::Parted(u.size));
                }
                done = u.size;
                self.confirmed(f, done, 0, 0);
                continue;
            }
            if !code.is_success() {
                bail!("the farm refused {}: {code} {}", f.run, r.text().await.unwrap_or_default());
            }
            let u: UploadReply = r.json().await?;
            done = u.size;
            self.confirmed(f, done, positions, whole as u64);
            if began.elapsed() < Duration::from_secs(20) {
                self.set_batch((self.batch * 2).min(BATCH_MAX));
            }
            log(&format!("Sent {games} game{} of {} ({}), confirmed", if games == 1 { "" } else { "s" }, f.run, super::commands::size(whole as u64)));
        }
        Ok(Sent::Done)
    }

    fn set_batch(&mut self, n: u64) {
        self.batch = n;
        self.progress.lock().unwrap().batch = n;
    }

    fn confirmed(&mut self, f: &RunFile, size: u64, positions: u64, bytes: u64) {
        self.sent.insert(f.run.clone(), size);
        let mut p = self.progress.lock().unwrap();
        p.sent.insert(f.run.clone(), size);
        p.positions += positions;
        p.bytes += bytes;
        if bytes > 0 {
            p.last = Some(crate::server::db::now());
        }
    }
}

/// Its appearance asks a running client to stop, as Ctrl-C does (Windows'
/// Task Scheduler has no gentle way of its own).
pub fn stop_file(dir: &Path) -> PathBuf { dir.join("stop") }

fn last_rate(log_path: &Path) -> Option<f64> {
    let mut f = std::fs::File::open(log_path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    String::from_utf8_lossy(&tail).lines().rev().find_map(|l| {
        l.split_whitespace().find_map(|w| w.strip_suffix("/s").and_then(|n| n.parse::<f64>().ok()))
    })
}

pub fn fmt_time(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_rate_comes_from_the_logs_end() {
        let p = std::env::temp_dir().join(format!("ironfarm-rate-{}.log", std::process::id()));
        // Multi-byte characters across the 4 KB cut must not matter.
        std::fs::write(&p, format!("{}\n   1.0 min  90000 positions  1501/s  1200 games\nnoise\n", "é".repeat(4001))).unwrap();
        assert_eq!(super::last_rate(&p), Some(1501.0));
        let _ = std::fs::remove_file(&p);
        assert_eq!(super::last_rate(&p), None);
    }
}
