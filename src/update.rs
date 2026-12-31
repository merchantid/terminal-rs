//! Self-update from GitHub Releases.
//!
//! A newer release is downloaded and verified in the background, then swapped in when the
//! app quits — never while it runs, because a restart ends every shell. The download is
//! only trusted if it carries the same Developer ID team as the releases do: the check that
//! keeps a tampered or redirected download from ever being launched.
//!
//! `curl`, `ditto` and `codesign` ship with macOS, so this needs no HTTP or zip crate.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "merchantid/terminal-rs";
const TEAM: &str = "HMQ99Q2ZV8";
const ASSET_SUFFIX: &str = "-macos-universal.zip";

/// `v0.2.0` is newer than `0.1.9`. Anything that is not plain dotted numbers is not newer:
/// a release tagged oddly must not put the app into an update loop.
pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| v.trim().trim_start_matches('v').split('.').map(|part| part.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    match (parse(latest), parse(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// The `.app` this process runs from. None for `cargo run`.
fn bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?;
    (app.extension()? == "app").then(|| app.to_path_buf())
}

fn team_of(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign").args(["-dv", "--verbose=2"]).arg(app).output().ok()?;
    String::from_utf8_lossy(&out.stderr).lines().find_map(|line| line.strip_prefix("TeamIdentifier=")).map(str::to_string)
}

fn run(command: &mut Command) -> Result<Vec<u8>> {
    let out = command.output().with_context(|| format!("{command:?}"))?;
    if !out.status.success() {
        bail!("{command:?}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn staged(store: &Path) -> PathBuf {
    store.join("update/new/Terminal.app")
}

/// Whether this bundle is one that may replace itself: a release, signed by us.
///
/// Only a released build updates itself — a dev bundle is signed ad hoc, has no team, and
/// replacing it with a release would silently throw away whatever was just built. The
/// About section asks this before it offers to check, because "you are up to date" said to
/// a dev bundle is a lie.
pub fn self_updates() -> bool {
    bundle().and_then(|app| team_of(&app)).as_deref() == Some(TEAM)
}

/// Blocking — call it off the main thread. Returns the version now waiting to be applied.
pub fn stage(store: &Path) -> Result<Option<String>> {
    if !self_updates() {
        return Ok(None);
    }
    let json = run(Command::new("/usr/bin/curl").args(["-fsSL", "--max-time", "20", "-A", "terminal-rs", "-H", "Accept: application/vnd.github+json"]).arg(format!("https://api.github.com/repos/{REPO}/releases/latest")))?;
    let release: serde_json::Value = serde_json::from_slice(&json)?;
    let tag = release["tag_name"].as_str().context("release has no tag")?;
    if !newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let version = tag.trim_start_matches('v').to_string();
    let dir = store.join("update");
    if std::fs::read_to_string(dir.join("version")).is_ok_and(|v| v == version) && staged(store).exists() {
        return Ok(Some(version));
    }
    let url = release["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(ASSET_SUFFIX))))
        .and_then(|a| a["browser_download_url"].as_str())
        .filter(|url| url.starts_with(&format!("https://github.com/{REPO}/")))
        .context("release has no macOS download")?;

    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("new"))?;
    let zip = dir.join("update.zip");
    run(Command::new("/usr/bin/curl").args(["-fsSL", "--max-time", "600", "-A", "terminal-rs", "-o"]).arg(&zip).arg(url))?;
    run(Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(dir.join("new")))?;
    let _ = std::fs::remove_file(&zip);

    let new = staged(store);
    let verified = run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(&new)).is_ok() && team_of(&new).as_deref() == Some(TEAM);
    if !verified {
        let _ = std::fs::remove_dir_all(&dir);
        bail!("the downloaded update is not signed by this app's developer; discarded");
    }
    std::fs::write(dir.join("version"), &version)?;
    Ok(Some(version))
}

/// Puts the staged bundle where the running one is. Called at quit, after the shells are
/// gone. The old bundle is only deleted once the new one is fully in place.
pub fn apply(store: &Path) -> Result<()> {
    let new = staged(store);
    let Some(app) = bundle().filter(|_| new.exists()) else { return Ok(()) };
    let old = app.with_extension("app.old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(&app, &old)?;
    if let Err(error) = run(Command::new("/usr/bin/ditto").arg(&new).arg(&app)) {
        let _ = std::fs::remove_dir_all(&app);
        std::fs::rename(&old, &app)?;
        return Err(error);
    }
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(store.join("update"));
    Ok(())
}

/// Opens the app again once this process is gone — it must be gone first, or the new one
/// finds the single-instance lock still held and exits.
pub fn relaunch_after_quit() {
    let Some(app) = bundle() else { return };
    let script = format!("while kill -0 {} 2>/dev/null; do sleep 0.2; done; open \"$0\"", std::process::id());
    let _ = Command::new("/bin/sh").arg("-c").arg(script).arg(app).spawn();
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn compares_versions_numerically_and_refuses_odd_tags() {
        assert!(newer("v0.2.0", "0.1.9"));
        assert!(newer("0.10.0", "0.9.0"));
        assert!(newer("v1.0", "0.9.9"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
        assert!(!newer("v0.2.0-beta", "0.1.0"));
    }
}
