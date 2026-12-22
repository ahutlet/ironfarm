//! `ironfarm service install|remove|status`: start `ironfarm run` with the
//! computer. Linux: a systemd user service (plus "linger" so it runs without a
//! login on servers). macOS: a LaunchAgent. Windows: a scheduled task at logon.

use crate::cli::ServiceAction;
use anyhow::{Context, Result, bail};
use std::process::Command;

const UNIT: &str = "ironfarm.service";
const LABEL: &str = "dev.ironrook.ironfarm";
const TASK: &str = "IronFarm";

pub fn run(action: ServiceAction) -> Result<()> {
    if matches!(action, ServiceAction::Install) {
        super::config::Config::load()?.context("join a farm first: ironfarm join <key>")?;
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    if cfg!(target_os = "linux") {
        linux(action, &exe.display().to_string())
    } else if cfg!(target_os = "macos") {
        macos(action, &exe.display().to_string())
    } else {
        windows(action, &exe.display().to_string())
    }
}

/// Whether `service install` was done here.
pub fn installed() -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    if cfg!(target_os = "linux") {
        std::path::Path::new(&format!("{home}/.config/systemd/user/{UNIT}")).exists()
    } else if cfg!(target_os = "macos") {
        std::path::Path::new(&format!("{home}/Library/LaunchAgents/{LABEL}.plist")).exists()
    } else {
        cfg!(target_os = "windows") && sh("schtasks", &["/Query", "/TN", TASK]).is_ok()
    }
}

fn sh(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd).args(args).output().with_context(|| format!("running {cmd}"))?;
    if !out.status.success() {
        bail!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn linux(action: ServiceAction, exe: &str) -> Result<()> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    let dir = format!("{home}/.config/systemd/user");
    let path = format!("{dir}/{UNIT}");
    match action {
        ServiceAction::Install => {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&path, format!(
                "[Unit]\nDescription=IronFarm: IronRook datagen for the farm\nAfter=network-online.target\n\n\
                 [Service]\nExecStart={exe} run\nRestart=always\nRestartSec=30\nNice=10\n# Only IronFarm is told to stop; it lets datagen finish its games and sends them.\nKillMode=mixed\nKillSignal=SIGINT\nTimeoutStopSec=660\n\n\
                 [Install]\nWantedBy=default.target\n"))?;
            sh("systemctl", &["--user", "daemon-reload"])?;
            sh("systemctl", &["--user", "enable", UNIT])?;
            // Also when it runs already (a newer version, or a changed unit).
            sh("systemctl", &["--user", "restart", UNIT])?;
            let user = std::env::var("USER").unwrap_or_default();
            // Lingering keeps user services running without a login (servers).
            let on = || sh("loginctl", &["show-user", &user, "-p", "Linger"]).is_ok_and(|o| o.trim() == "Linger=yes");
            let linger = on() || (Command::new("loginctl").args(["enable-linger", &user]).output().is_ok_and(|o| o.status.success()) && on());
            println!("Installed: IronFarm runs now and whenever this computer starts.");
            if !linger {
                println!("Note: to keep it running when you are logged out (servers), run: sudo loginctl enable-linger {user}");
            }
            println!("Check it with `ironfarm status`; stop it with `ironfarm service remove`.");
        }
        ServiceAction::Remove => {
            let _ = sh("systemctl", &["--user", "disable", "--now", UNIT]);
            let _ = std::fs::remove_file(&path);
            let _ = sh("systemctl", &["--user", "daemon-reload"]);
            println!("Removed: IronFarm no longer starts with this computer (its key and data are kept).");
        }
        ServiceAction::Status => {
            let state = Command::new("systemctl").args(["--user", "is-active", UNIT]).output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            println!("Service: {}", if std::path::Path::new(&path).exists() { format!("installed, {state}") } else { "not installed".into() });
        }
    }
    Ok(())
}

fn macos(action: ServiceAction, exe: &str) -> Result<()> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    let path = format!("{home}/Library/LaunchAgents/{LABEL}.plist");
    match action {
        ServiceAction::Install => {
            std::fs::create_dir_all(format!("{home}/Library/LaunchAgents"))?;
            std::fs::write(&path, format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n<key>Label</key><string>{LABEL}</string>\n\
                 <key>ProgramArguments</key><array><string>{exe}</string><string>run</string></array>\n\
                 <key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n<key>ProcessType</key><string>Background</string>\n\
                 <key>LowPriorityIO</key><true/>\n<key>Nice</key><integer>10</integer>\n\
                 <key>ExitTimeOut</key><integer>300</integer>\n</dict></plist>\n"))?;
            let _ = sh("launchctl", &["unload", &path]);
            sh("launchctl", &["load", "-w", &path])?;
            println!("Installed: IronFarm runs now and whenever you log in. It stops while the Mac sleeps.");
        }
        ServiceAction::Remove => {
            let _ = sh("launchctl", &["unload", "-w", &path]);
            let _ = std::fs::remove_file(&path);
            println!("Removed: IronFarm no longer starts at login (its key and data are kept).");
        }
        ServiceAction::Status => {
            let listed = sh("launchctl", &["list"]).unwrap_or_default().contains(LABEL);
            println!("Service: {}", if std::path::Path::new(&path).exists() { if listed { "installed, running" } else { "installed, not running" } } else { "not installed" });
        }
    }
    Ok(())
}

/// Task Scheduler can only kill: ask first, and give the games in progress
/// two minutes.
fn stop_windows() {
    let running = || super::config::Status::load().is_some_and(|s| crate::server::db::now() - s.updated < 30 && s.why_idle.as_deref() != Some("stopped"));
    if running() && std::fs::write(super::worker::stop_file(&super::sys::data_dir()), b"").is_ok() {
        println!("Finishing the games in progress ...");
        for _ in 0..120 {
            if !running() { break; }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    let _ = sh("schtasks", &["/End", "/TN", TASK]);
}

fn windows(action: ServiceAction, exe: &str) -> Result<()> {
    match action {
        ServiceAction::Install => {
            stop_windows();
            sh("schtasks", &["/Create", "/F", "/SC", "ONLOGON", "/TN", TASK, "/TR", &format!("\"{exe}\" run"), "/RL", "LIMITED"])?;
            let _ = sh("schtasks", &["/Run", "/TN", TASK]);
            println!("Installed: IronFarm runs now and whenever you log in.");
        }
        ServiceAction::Remove => {
            stop_windows();
            let _ = sh("schtasks", &["/Delete", "/F", "/TN", TASK]);
            println!("Removed: IronFarm no longer starts at login (its key and data are kept).");
        }
        ServiceAction::Status => {
            let q = sh("schtasks", &["/Query", "/TN", TASK]).ok();
            println!("Service: {}", if q.is_some() { "installed" } else { "not installed" });
        }
    }
    Ok(())
}
