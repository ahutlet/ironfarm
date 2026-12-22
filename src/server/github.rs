//! Engine builds and nets come from IronRook's GitHub releases: a run names a
//! release tag (its PGO builds, one per platform) and a net from the `nets`
//! release. GitHub gives each file's SHA-256; machines download straight from
//! GitHub and check it, and the farm keeps a copy to serve if GitHub fails.

use anyhow::{Context, Result, bail};
use serde_json::Value;

pub const REPO: &str = "ahutlet/IronRook";

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().user_agent(concat!("ironfarm/", env!("CARGO_PKG_VERSION"))).timeout(std::time::Duration::from_secs(60)).build()?)
}

async fn get(path: &str) -> Result<Value> {
    let r = client()?.get(format!("https://api.github.com/repos/{REPO}{path}")).header("accept", "application/vnd.github+json").send().await?;
    if !r.status().is_success() {
        bail!("GitHub answered {} for {path}", r.status());
    }
    Ok(r.json().await?)
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

fn assets(release: &Value) -> Vec<Asset> {
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(Asset {
                name: a["name"].as_str()?.to_string(),
                url: a["browser_download_url"].as_str()?.to_string(),
                sha256: a["digest"].as_str()?.strip_prefix("sha256:")?.to_string(),
                bytes: a["size"].as_u64()?,
            })
        })
        .collect()
}

/// Release asset names ("ironrook-v1.2.2-linux-x86-64-avx512") to the farm's platform names.
pub fn platform_of(asset: &str, tag: &str) -> Option<&'static str> {
    let rest = asset.strip_prefix(&format!("ironrook-{tag}-"))?;
    Some(match rest.trim_end_matches(".exe") {
        "linux-x86-64-avx512" => "linux-avx512",
        "linux-x86-64-avx2" => "linux-avx2",
        "linux-arm64" | "linux-aarch64" => "linux-arm64",
        "windows-x86-64-avx2" => "windows-avx2",
        "macos-arm64" => "macos-arm64",
        "macos-x86-64-avx2" => "macos-avx2",
        _ => return None,
    })
}

/// IronRook's releases that have engine builds, newest first: (tag, platforms).
pub async fn releases() -> Result<Vec<(String, Vec<&'static str>)>> {
    let v = get("/releases?per_page=30").await?;
    let mut out = Vec::new();
    for r in v.as_array().into_iter().flatten() {
        let tag = r["tag_name"].as_str().unwrap_or_default().to_string();
        if tag == "nets" || r["draft"] == true {
            continue;
        }
        let plats: Vec<&'static str> = assets(r).iter().filter_map(|a| platform_of(&a.name, &tag)).collect();
        if !plats.is_empty() {
            out.push((tag, plats));
        }
    }
    Ok(out)
}

/// Tags are put into an address: letters, digits, '.', '-' and '_' only.
fn is_tag(tag: &str) -> bool {
    !tag.is_empty() && !tag.contains("..") && tag.bytes().all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
}

/// Whether a published IronRook release holds an engine build with this checksum.
pub async fn has_build(tag: &str, sha256: &str) -> Result<bool> {
    if !is_tag(tag) {
        return Ok(false);
    }
    let r = client()?.get(format!("https://api.github.com/repos/{REPO}/releases/tags/{tag}")).header("accept", "application/vnd.github+json").send().await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    let v: Value = r.error_for_status()?.json().await?;
    Ok(v["draft"] != true && assets(&v).iter().any(|a| a.sha256 == sha256 && platform_of(&a.name, tag).is_some()))
}

/// One release's engine builds: (platform, asset).
pub async fn builds(tag: &str) -> Result<Vec<(&'static str, Asset)>> {
    if !is_tag(tag) {
        bail!("{tag:?} is not a release tag");
    }
    let r = get(&format!("/releases/tags/{tag}")).await.with_context(|| format!("IronRook release {tag}"))?;
    let v: Vec<(&'static str, Asset)> = assets(&r).into_iter().filter_map(|a| platform_of(&a.name, tag).map(|p| (p, a))).collect();
    if v.is_empty() {
        bail!("IronRook {tag} has no engine builds");
    }
    Ok(v)
}

/// The nets on IronRook's `nets` release, by name without ".nnue".
pub async fn nets() -> Result<Vec<Asset>> {
    let r = get("/releases/tags/nets").await.context("IronRook's nets release")?;
    Ok(assets(&r)
        .into_iter()
        .filter(|a| a.name.ends_with(".nnue"))
        .map(|mut a| {
            a.name = a.name.trim_end_matches(".nnue").to_string();
            a
        })
        .collect())
}

/// Downloads a file into the farm's cache (files/<sha256>), checking its checksum.
pub async fn download(url: &str, sha256: &str, dir: &std::path::Path) -> Result<std::path::PathBuf> {
    let path = dir.join(sha256);
    if path.exists() {
        return Ok(path);
    }
    let r = client()?.get(url).timeout(std::time::Duration::from_secs(900)).send().await?;
    if !r.status().is_success() {
        bail!("downloading {url}: {}", r.status());
    }
    let body = r.bytes().await?;
    if crate::proto::sha256_hex(&body) != sha256 {
        bail!("{url}: checksum does not match GitHub's");
    }
    let tmp = path.with_extension("part");
    tokio::fs::write(&tmp, &body).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    tokio::fs::rename(&tmp, &path).await?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tags_stay_inside_the_repository() {
        assert!(super::is_tag("v1.2.3") && super::is_tag("nets"));
        for t in ["", "../../../other/repo/releases/tags/v1", "v1/../x", "..", "v1?x=1", "a b"] {
            assert!(!super::is_tag(t), "{t}");
        }
    }

    #[test]
    fn platform_names() {
        use super::platform_of;
        assert_eq!(platform_of("ironrook-v1.2.1-linux-x86-64-avx512", "v1.2.1"), Some("linux-avx512"));
        assert_eq!(platform_of("ironrook-v1.2.1-windows-x86-64-avx2.exe", "v1.2.1"), Some("windows-avx2"));
        assert_eq!(platform_of("ironrook-v1.2.1-macos-arm64", "v1.2.1"), Some("macos-arm64"));
        assert_eq!(platform_of("ironrook-v1.2.3-linux-arm64", "v1.2.3"), Some("linux-arm64"));
        assert_eq!(platform_of("ironrook-v1.2.3-macos-x86-64-avx2", "v1.2.3"), Some("macos-avx2"));
        assert_eq!(platform_of("TF16-1024.nnue", "v1.2.1"), None);
        assert_eq!(platform_of("ironrook-v1.2.0-macos-arm64", "v1.2.1"), None);
    }
}
