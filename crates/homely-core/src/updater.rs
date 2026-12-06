//! GitHub Releases self-updater for Windows (Inno Setup) and Linux (`.deb` / `.rpm`) installers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/adromir/homely-3D/releases/latest";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseAssetInfo {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub notes: String,
    pub html_url: String,
    pub selected_asset: Option<ReleaseAssetInfo>,
}

/// Parse a `vX.Y.Z` or `X.Y.Z` string into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` if `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// Select the best installer asset from a GitHub Release `assets` JSON array for the target OS.
pub fn select_platform_asset(assets: &[Value], is_windows: bool, prefer_deb: bool) -> Option<ReleaseAssetInfo> {
    let parsed: Vec<ReleaseAssetInfo> = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.to_string();
            let download_url = a.get("browser_download_url")?.as_str()?.to_string();
            let size_bytes = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            if !download_url.starts_with("https://") {
                return None;
            }
            Some(ReleaseAssetInfo {
                name,
                download_url,
                size_bytes,
            })
        })
        .collect();

    if is_windows {
        parsed
            .into_iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with("-setup.exe"))
    } else if prefer_deb {
        parsed
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".deb"))
            .cloned()
            .or_else(|| {
                parsed
                    .into_iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".rpm"))
            })
    } else {
        parsed
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".rpm"))
            .cloned()
            .or_else(|| {
                parsed
                    .into_iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".deb"))
            })
    }
}

/// Parse a GitHub `/releases/latest` JSON payload into [`ReleaseInfo`].
pub fn parse_github_release(json: &Value, is_windows: bool, prefer_deb: bool) -> Result<ReleaseInfo, String> {
    let tag_name = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing tag_name in GitHub release JSON".to_string())?
        .to_string();
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let notes = json
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let html_url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://github.com/adromir/homely-3D/releases")
        .to_string();
    let assets = json
        .get("assets")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let selected_asset = select_platform_asset(assets, is_windows, prefer_deb);

    Ok(ReleaseInfo {
        tag_name,
        version,
        notes,
        html_url,
        selected_asset,
    })
}

/// Query GitHub Releases for the latest version of Homely 3D.
pub fn check_latest_github_release(current_version: &str) -> Result<ReleaseInfo, String> {
    let resp = ureq::get(GITHUB_LATEST_RELEASE_URL)
        .set("User-Agent", &format!("Homely3D/{current_version}"))
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("GitHub release check failed: {e}"))?;
    let val: Value =
        serde_json::from_reader(resp.into_reader()).map_err(|e| format!("Invalid JSON: {e}"))?;
    let prefer_deb = Path::new("/etc/debian_version").exists();
    parse_github_release(&val, cfg!(windows), prefer_deb)
}

/// Download a release installer asset into the OS temp directory.
pub fn download_release_installer(asset: &ReleaseAssetInfo, current_version: &str) -> Result<PathBuf, String> {
    if !asset.download_url.starts_with("https://") {
        return Err("Refusing non-HTTPS update download URL".into());
    }
    let safe_name: String = asset
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest = std::env::temp_dir().join(format!("homely3d-update-{safe_name}"));
    let resp = ureq::get(&asset.download_url)
        .set("User-Agent", &format!("Homely3D/{current_version}"))
        .call()
        .map_err(|e| format!("Installer download failed: {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
    std::io::copy(&mut reader, &mut file).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Launch the downloaded platform installer. Returns `true` if the application should exit immediately.
pub fn launch_installer(installer_path: &Path) -> Result<bool, String> {
    #[cfg(windows)]
    {
        std::process::Command::new(installer_path)
            .args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"])
            .spawn()
            .map_err(|e| format!("Failed to launch Windows installer: {e}"))?;
        Ok(true)
    }

    #[cfg(not(windows))]
    {
        let ext = installer_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let path_str = installer_path.to_string_lossy().into_owned();
        let spawned = if ext == "deb" {
            std::process::Command::new("pkexec")
                .args(["apt", "install", "-y", &path_str])
                .spawn()
        } else if ext == "rpm" {
            std::process::Command::new("pkexec")
                .args(["dnf", "install", "-y", &path_str])
                .spawn()
        } else {
            std::process::Command::new("xdg-open").arg(&path_str).spawn()
        };
        spawned
            .or_else(|_| std::process::Command::new("xdg-open").arg(&path_str).spawn())
            .map_err(|e| format!("Failed to launch Linux installer: {e}"))?;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn semver_comparison_and_platform_asset_selection_work() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.3.0", "0.2.9"));

        let release_json = json!({
            "tag_name": "v0.2.0",
            "body": "Bugfixes & installers",
            "html_url": "https://github.com/adromir/homely-3D/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "Homely3D-0.2.0-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/adromir/homely-3D/releases/download/v0.2.0/Homely3D-0.2.0-windows-x64-setup.exe",
                    "size": 12345678
                },
                {
                    "name": "homely-3d_0.2.0-1_amd64.deb",
                    "browser_download_url": "https://github.com/adromir/homely-3D/releases/download/v0.2.0/homely-3d_0.2.0-1_amd64.deb",
                    "size": 9876543
                },
                {
                    "name": "homely-3d-0.2.0-1.x86_64.rpm",
                    "browser_download_url": "https://github.com/adromir/homely-3D/releases/download/v0.2.0/homely-3d-0.2.0-1.x86_64.rpm",
                    "size": 9999999
                }
            ]
        });

        let win = parse_github_release(&release_json, true, false).unwrap();
        assert_eq!(win.version, "0.2.0");
        assert!(win.selected_asset.unwrap().name.ends_with("-setup.exe"));

        let deb = parse_github_release(&release_json, false, true).unwrap();
        assert!(deb.selected_asset.unwrap().name.ends_with(".deb"));

        let rpm = parse_github_release(&release_json, false, false).unwrap();
        assert!(rpm.selected_asset.unwrap().name.ends_with(".rpm"));
    }
}
