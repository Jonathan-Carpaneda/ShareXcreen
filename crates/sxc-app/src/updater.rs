use anyhow::{anyhow, Context, Result};
use eframe::egui;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Jonathan-Carpaneda/ShareXcreen/releases/latest";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub tag: String,
    pub version: String,
    pub html_url: String,
}

/// Parses a version string such as `"v0.1.2"`, `"0.1.2"`, or `"0.1.2-rc1"` into `(major, minor, patch)`.
pub fn parse_semver_triple(raw: &str) -> Option<(u32, u32, u32)> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    let core = stripped.split('-').next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_triple(latest), parse_semver_triple(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn check_latest_github_release() -> Option<AvailableUpdate> {
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--max-time",
            "6",
            "-H",
            "User-Agent: ShareXcreen",
            "-H",
            "Accept: application/vnd.github+json",
            LATEST_RELEASE_API,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let body: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let tag = body.get("tag_name")?.as_str()?.trim().to_string();
    let html_url = body
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://github.com/Jonathan-Carpaneda/ShareXcreen/releases/latest")
        .to_string();

    if !is_newer_version(CURRENT_VERSION, &tag) {
        return None;
    }

    let version = tag.trim_start_matches(['v', 'V']).to_string();
    Some(AvailableUpdate {
        tag,
        version,
        html_url,
    })
}

pub fn spawn_update_check(ctx: egui::Context) -> Receiver<Option<AvailableUpdate>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("sxc-update-check".to_string())
        .spawn(move || {
            let res = check_latest_github_release();
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    rx
}

fn locate_updater_binary() -> Option<(PathBuf, PathBuf)> {
    let current_exe = std::env::current_exe().ok();
    let exe_dir = current_exe
        .as_ref()
        .and_then(|p| p.parent())
        .map(PathBuf::from);
    let local_dir = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|l| PathBuf::from(l).join("ShareXcreen"));

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = &exe_dir {
        candidates.push(dir.join("Updater.exe"));
        candidates.push(dir.join("ShareXcreen-Setup.exe"));
    }
    if let Some(dir) = &local_dir {
        candidates.push(dir.join("Updater.exe"));
        candidates.push(dir.join("ShareXcreen-Setup.exe"));
    }

    for bin in candidates {
        if bin.is_file() {
            let install_dir = bin
                .parent()
                .map(PathBuf::from)
                .or_else(|| exe_dir.clone())
                .or_else(|| local_dir.clone())
                .unwrap_or_else(|| PathBuf::from("."));
            return Some((bin, install_dir));
        }
    }
    None
}

/// Spawns `Updater.exe` (or `ShareXcreen-Setup.exe --update`) in a standalone process so
/// `sharexcreen.exe` can exit immediately while `Updater.exe` pulls GitHub changes & rebuilds.
pub fn launch_updater_exe(target_tag: &str) -> Result<()> {
    let (updater_bin, install_dir) = locate_updater_binary().ok_or_else(|| {
        anyhow!("Updater.exe não encontrado na pasta do aplicativo.")
    })?;
    let pid = std::process::id().to_string();
    Command::new(&updater_bin)
        .args([
            "--update",
            "--dir",
            &install_dir.to_string_lossy(),
            "--pid",
            &pid,
            "--target-version",
            target_tag,
        ])
        .current_dir(&install_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("Falha ao abrir {}", updater_bin.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_detects_newer_versions() {
        assert_eq!(parse_semver_triple("v0.1.2"), Some((0, 1, 2)));
        assert_eq!(parse_semver_triple("0.1.10-beta"), Some((0, 1, 10)));
        assert!(is_newer_version("0.1.2", "v0.1.3"));
        assert!(is_newer_version("0.1.9", "v0.1.10"));
        assert!(is_newer_version("0.1.9", "v0.2.0"));
        assert!(!is_newer_version("0.1.2", "v0.1.2"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
    }
}
