//! `ironfarm update`: replaces this program with the newest release from
//! GitHub (checking its SHA-256), then restarts the service if it runs as one.

use anyhow::{Context, Result, bail};
use std::process::Command;

const REPO: &str = "ahutlet/ironfarm";

fn asset_name() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "ironfarm-linux-x86_64",
        ("linux", "aarch64") => "ironfarm-linux-arm64",
        ("macos", "aarch64") => "ironfarm-macos-arm64",
        ("macos", "x86_64") => "ironfarm-macos-x86_64",
        ("windows", "x86_64") => "ironfarm-windows-x86_64.exe",
        _ => return None,
    })
}

/// "1.2.10" > "1.2.9".
fn newer(a: &str, b: &str) -> bool {
    let p = |v: &str| v.trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a) > p(b)
}

pub async fn run() -> Result<()> {
    // In IronFarm's own image (which sets IRONFARM_DATA=/data), update by pulling it.
    if std::path::Path::new("/.dockerenv").exists() && std::env::var("IRONFARM_DATA").as_deref() == Ok("/data") {
        println!("This copy runs in Docker: update it by pulling the image again:\n  docker pull ghcr.io/ahutlet/ironfarm:1 && docker restart ironfarm");
        return Ok(());
    }
    let name = asset_name().context("there is no IronFarm build for this kind of computer")?;
    let http = reqwest::Client::builder()
        .user_agent(concat!("ironfarm/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(300))
        .build()?;
    let rel: serde_json::Value = http
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("accept", "application/vnd.github+json")
        .send().await?.error_for_status()?.json().await?;
    let tag = rel["tag_name"].as_str().context("GitHub gave no release")?;
    let mine = env!("CARGO_PKG_VERSION");
    if !newer(tag, mine) {
        println!("IronFarm {mine} is the newest version.");
        return Ok(());
    }
    let asset = rel["assets"].as_array().into_iter().flatten().find(|a| a["name"] == name)
        .with_context(|| format!("release {tag} has no {name}"))?;
    let url = asset["browser_download_url"].as_str().context("no download link")?;
    let want = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).context("GitHub gave no checksum for the download")?;
    println!("Downloading IronFarm {tag} ...");
    let body = http.get(url).send().await?.error_for_status()?.bytes().await?;
    if crate::proto::sha256_hex(&body) != want {
        bail!("the download's checksum does not match the release; not installing it");
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    let new = exe.with_extension("new");
    std::fs::write(&new, &body).with_context(|| format!("writing {}", new.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&new, &exe).with_context(|| format!("replacing {}", exe.display()))?;
    }
    #[cfg(windows)]
    {
        let old = exe.with_extension("old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old)?;
        std::fs::rename(&new, &exe)?;
    }
    println!("Updated IronFarm {mine} -> {tag}.");
    restart_service();
    Ok(())
}

/// Restarts the background service when it is installed (it finishes its
/// current games first).
fn restart_service() {
    let ok = |c: &mut Command| c.output().map(|o| o.status.success()).unwrap_or(false);
    let restarted = if cfg!(target_os = "linux") {
        let unit = std::env::var("HOME").map(|h| format!("{h}/.config/systemd/user/ironfarm.service")).unwrap_or_default();
        std::path::Path::new(&unit).exists() && ok(Command::new("systemctl").args(["--user", "restart", "--no-block", "ironfarm.service"]))
    } else if cfg!(target_os = "macos") {
        let uid = Command::new("id").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        ok(Command::new("launchctl").args(["kickstart", "-k", &format!("gui/{uid}/dev.ironrook.ironfarm")]))
    } else {
        ok(Command::new("schtasks").args(["/End", "/TN", "IronFarm"])) && ok(Command::new("schtasks").args(["/Run", "/TN", "IronFarm"]))
    };
    if restarted {
        println!("The service is restarting with the new version (after its current games).");
    } else {
        println!("If IronFarm runs in the background, restart it to use the new version.");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v1.0.1", "1.0.0"));
        assert!(super::newer("v1.10.0", "1.9.3"));
        assert!(!super::newer("v1.0.0", "1.0.0"));
        assert!(!super::newer("v0.9.0", "1.0.0"));
    }
}
