//! The client's one-shot commands: join, status, pause, resume, limit, logs,
//! ui, leave. They read and write the files in IronFarm's folder; a running
//! worker notices changes within a few seconds.

use super::config::{self, Config, Install, Status, log};
use super::sys;
use crate::cli;
use crate::proto::{Hello, HelloReply, Limits, State};
use anyhow::{Context, Result, bail};

pub async fn join(j: cli::Join) -> Result<()> {
    if !j.key.starts_with("if_") {
        bail!("that does not look like a machine key (they start with if_)");
    }
    let server = j.server.trim_end_matches('/').to_string();
    let name = j.name.unwrap_or_else(sys::host_name);
    let mut cfg = Config::load()?.unwrap_or_default();
    if cfg.server != server {
        // What one farm's owner was allowed is not for the next one.
        (cfg.limits.remote, cfg.custom_builds, cfg.limits_id) = (false, false, 0);
    }
    cfg.limits.remote |= j.remote_limits;
    cfg.server = server.clone();
    cfg.key = j.key.trim().to_string();
    cfg.name = name.clone();
    cfg.leaving = false;
    if cfg.limits.hours.is_empty() {
        cfg.limits = Limits { threads: None, hours: "any".into(), on_battery: "pause".into(), remote: j.remote_limits };
    }
    // Check the key before saving it.
    let hello = Hello {
        name: name.clone(), version: env!("CARGO_PKG_VERSION").into(), os: sys::os().into(), arch: sys::arch().into(),
        cpu: sys::cpu_name(), flags: sys::flags(), threads_total: sys::threads_total(), limits: cfg.limits.clone(),
        state: State { why_idle: Some("just joined".into()), ..Default::default() },
        install: Some(Install::ensure(&server, false)?.id),
        limits_id: cfg.limits_id,
    };
    let r = reqwest::Client::new().post(format!("{server}/api/v1/hello")).bearer_auth(&cfg.key).json(&hello).send().await
        .with_context(|| format!("cannot reach the farm at {server}"))?;
    match r.status() {
        s if s.is_success() => {}
        reqwest::StatusCode::UNAUTHORIZED => bail!("the farm does not accept this key: check it with the farm's owner"),
        s => bail!("the farm answered {s}: {}", r.text().await.unwrap_or_default()),
    }
    let reply: HelloReply = r.json().await?;
    cfg.name = reply.machine.clone();
    cfg.save()?;
    log(&format!("Joined the farm at {server} as {}", cfg.name));
    if cfg.name != name {
        println!("The farm has another machine called {name}, so this one is {} there.", cfg.name);
    }
    println!();
    match &reply.job {
        Some(job) => println!("The farm's current job: run {} with {} ({} nodes a move).", job.run, job.net.name, job.nodes),
        None => println!("The farm has no job for this machine yet{}.", reply.message.map(|m| format!(" ({m})")).unwrap_or_default()),
    }
    if cfg.limits.remote {
        println!("The farm's owner may change its limits (ironfarm limit --remote refuse stops that).");
    }
    println!(
        "It will use up to {} of this machine's {} threads, at any hour, pausing on battery.\n\n\
         Next:\n  ironfarm service install    start working now, and whenever the computer starts\n  \
         ironfarm limit --help       change threads, hours or battery behaviour\n  ironfarm status             see what it is doing",
        cfg.threads(sys::threads_total()),
        sys::threads_total()
    );
    Ok(())
}

fn need_config() -> Result<Config> {
    Config::load()?.context("this machine has not joined a farm yet: ironfarm join <key>")
}

pub fn status(json: bool) -> Result<()> {
    let cfg = need_config()?;
    let st = Status::load();
    let alive = st.as_ref().is_some_and(|s| crate::server::db::now() - s.updated < 30);
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "running": alive, "config": {
            "server": cfg.server, "name": cfg.name, "limits": cfg.limits, "paused_until": cfg.paused_until }, "status": st }))?);
        return Ok(());
    }
    println!("{} on the farm at {}", cfg.name, cfg.server);
    let Some(s) = st.filter(|_| alive) else {
        println!("\nNot running. Start it with `ironfarm service install` (keeps running) or `ironfarm run` (this window only).");
        return Ok(());
    };
    println!();
    if s.working {
        println!("  Working     {} with {} · {} of {} threads", s.run.as_deref().unwrap_or("?"), s.net.as_deref().unwrap_or("?"), s.threads, s.threads_total);
    } else {
        println!("  Idle        {}", s.why_idle.as_deref().unwrap_or("waiting for a job"));
    }
    println!("  Rate        {} positions an hour", human(s.positions_per_hour as u64));
    println!("  Today       {} positions sent ({})", human(s.positions_today), size(s.sent_today_bytes));
    if s.waiting_bytes > 0 {
        println!("  Waiting     {} not sent yet (kept here until the farm confirms)", size(s.waiting_bytes));
    }
    if let Some(t) = s.last_upload {
        println!("  Last sent   {}", ago(t));
    }
    println!("  Limits      {}", describe_limits(&cfg));
    if let Some(p) = s.problem.as_ref().filter(|p| s.why_idle.as_ref() != Some(p)) {
        println!("\n  Problem: {p}");
    }
    if let Some(m) = &s.message {
        println!("\n  Note: {m}");
    }
    Ok(())
}

pub fn describe_limits(cfg: &Config) -> String {
    let threads = match cfg.limits.threads { Some(1) => "1 thread".into(), Some(t) => format!("{t} threads"), None => "all threads".into() };
    let hours = if cfg.limits.hours.is_empty() || cfg.limits.hours == "any" { "any hour".into() } else { format!("only {}", cfg.limits.hours) };
    let battery = if cfg.limits.on_battery == "run" { "runs on battery" } else { "pauses on battery" };
    format!("{threads}, {hours}, {battery}{}{}", if cfg.limits.remote { ", the farm's owner may change these" } else { "" },
        if cfg.custom_builds { ", the farm's own engine builds allowed" } else { "" })
}

pub fn human(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.2}B", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.0}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

fn ago(t: i64) -> String {
    let d = crate::server::db::now() - t;
    match d {
        d if d < 90 => "just now".into(),
        d if d < 5400 => format!("{} min ago", d / 60),
        d => format!("{} h ago", d / 3600),
    }
}

pub fn pause(p: cli::Pause) -> Result<()> {
    let mut cfg = need_config()?;
    let now = crate::server::db::now();
    let until = if let Some(d) = &p.duration {
        now + config::parse_duration(d).context("durations look like 30m, 2h or 1d")?
    } else if let Some(t) = &p.until {
        let (h, m) = t.split_once(':').context("--until takes a time like 08:00")?;
        let (h, m): (u32, u32) = (h.parse()?, m.parse()?);
        let today = chrono::Local::now().date_naive().and_hms_opt(h, m, 0).context("not a time of day")?;
        use chrono::TimeZone;
        let mut at = chrono::Local.from_local_datetime(&today).single().context("not a time of day")?.timestamp();
        if at <= now { at += 86400; }
        at
    } else {
        i64::MAX
    };
    cfg.paused_until = Some(until);
    cfg.save()?;
    let when = if until == i64::MAX { "until `ironfarm resume`".into() } else { format!("until {}", super::worker::fmt_time(until)) };
    log(&format!("Paused here {when}"));
    println!("Paused {when}. The games in progress are finished and sent first.");
    Ok(())
}

pub fn resume() -> Result<()> {
    let mut cfg = need_config()?;
    cfg.paused_until = None;
    cfg.save()?;
    log("Resumed here");
    println!("Resumed: it starts working again within a few seconds (if inside its hours).");
    Ok(())
}

fn allow(word: &str) -> Option<bool> {
    match word { "allow" => Some(true), "refuse" => Some(false), _ => None }
}

pub fn limit(l: cli::Limit) -> Result<()> {
    let mut cfg = need_config()?;
    let total = sys::threads_total();
    let changing = l.threads.is_some() || l.hours.is_some() || l.on_battery.is_some() || l.custom_builds.is_some() || l.remote.is_some();
    if let Some(t) = l.threads {
        if t == 0 || t > total { bail!("threads must be between 1 and {total} on this machine"); }
        cfg.limits.threads = Some(t);
    }
    if let Some(h) = &l.hours {
        config::parse_hours(h).context("hours are \"any\" or a range like 22:00-08:00 (two different times)")?;
        cfg.limits.hours = h.trim().to_string();
    }
    if let Some(b) = &l.on_battery {
        if b != "pause" && b != "run" { bail!("--on-battery is pause or run"); }
        cfg.limits.on_battery = b.clone();
    }
    if let Some(b) = &l.custom_builds {
        cfg.custom_builds = allow(b).context("--custom-builds is allow or refuse")?;
    }
    if let Some(b) = &l.remote {
        cfg.limits.remote = allow(b).context("--remote is allow or refuse")?;
    }
    if changing {
        cfg.save()?;
        log(&format!("Limits changed here: {}", describe_limits(&cfg)));
    }
    println!("{}: {}", if changing { "Limits now" } else { "Limits" }, describe_limits(&cfg));
    println!("(The farm never uses more; it uses {} of this machine's {total} threads.)", cfg.threads(total));
    Ok(())
}

pub fn logs(lines: usize, json: bool) -> Result<()> {
    let text = std::fs::read_to_string(config::log_path()).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let tail = &all[all.len().saturating_sub(lines)..];
    if json {
        println!("{}", serde_json::to_string_pretty(&tail)?);
    } else if tail.is_empty() {
        println!("Nothing logged yet.");
    } else {
        for l in tail { println!("{l}"); }
    }
    Ok(())
}

pub fn ui() -> Result<()> {
    let port = super::local_ui::port();
    let url = format!("http://localhost:{port}");
    // Over SSH, or on a Linux server with no desktop, there is no browser here:
    // say how to reach the page through an SSH tunnel instead.
    let ssh = std::env::var("SSH_CONNECTION").ok();
    let headless = ssh.is_some() || (cfg!(target_os = "linux") && std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none());
    if !headless && sys::open_url(&url) {
        return Ok(());
    }
    println!("IronFarm's page on this machine is {url}: it answers only here (IronFarm must be running).");
    if headless {
        let host = ssh.as_deref().and_then(|s| s.split_whitespace().nth(2)).map(String::from).unwrap_or_else(sys::host_name);
        let user = std::env::var("USER").unwrap_or_else(|_| "you".into());
        println!("To see it from your own computer, open an SSH tunnel there:\n\n  ssh -N -L {port}:localhost:{port} {user}@{host}\n\nthen browse to {url} on that computer (Ctrl-C in the ssh window closes it).");
    }
    Ok(())
}

/// Stops, sends what is waiting, forgets the key and removes the service.
/// The worker does the first three (here, when it is not running).
pub async fn leave(l: cli::Leave) -> Result<()> {
    let mut cfg = need_config()?;
    if !l.yes {
        use std::io::Write;
        print!("Disconnect {} from the farm at {} and forget its key? Games not sent yet are sent first. [y/N] ", cfg.name, cfg.server);
        std::io::stdout().flush()?;
        let mut a = String::new();
        std::io::stdin().read_line(&mut a)?;
        if !a.trim().eq_ignore_ascii_case("y") { println!("Nothing changed."); return Ok(()); }
    }
    let alive = Status::load().is_some_and(|s| crate::server::db::now() - s.updated < 30);
    if l.now {
        std::fs::remove_file(Config::path())?;
        log("Leaving the farm at once; key forgotten");
    } else {
        cfg.leaving = true;
        cfg.save()?;
        println!("Finishing the games in progress and sending them ...");
        if alive {
            let mut said = String::new();
            while Config::load()?.is_some_and(|c| c.leaving) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let note = Status::load().and_then(|s| s.message).unwrap_or_default();
                if !note.is_empty() && note != said {
                    println!("  {note}\n  (Ctrl-C stops waiting; `ironfarm leave --now` leaves without sending.)");
                    said = note;
                }
            }
        } else {
            super::worker::Worker::new(cfg)?.run().await?;
        }
    }
    println!("Left the farm; its key is forgotten.");
    if super::service::installed() {
        super::service::run(cli::ServiceAction::Remove)?;
    }
    println!("This machine's own copies of its games are in {} (delete them by hand if you want the space).", sys::data_dir().join("runs").display());
    Ok(())
}

/// "830 KB", "1.6 MB", "2.4 GB".
pub fn size(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b => format!("{} KB", b.div_ceil(1000)),
    }
}
