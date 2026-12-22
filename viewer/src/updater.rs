//! Built-in cross-platform auto-updater for BeichenBiomes.
//!
//! Flow:
//! - Startup cleans up any leftover `.old` executable from a previous Windows update.
//! - First silent check runs 2 seconds after launch (off the boot path), then re-checks
//!   every 30 minutes while open (or immediately when triggered manually in Options).
//! - Primary feed: `https://beichen.uhce.top/biomes/latest.json` (override with
//!   `BEICHEN_BIOMES_UPDATE_URL`). Falls back automatically to GitHub Releases API
//!   (`https://api.github.com/repos/beichenmc/beichenbiomes/releases/latest`) so pushing
//!   a tagged GitHub release with `SHA256SUMS.txt` immediately reaches users even if
//!   `latest.json` has not been refreshed yet.
//! - Every downloaded binary is streamed with progress updates, size-capped (`128 MiB`),
//!   and verified against its expected 64-hex SHA-256 digest before touching the installed
//!   executable.
//! - Atomic self-replacement + relaunch:
//!   - Windows: renames running `.exe` -> `.exe.old`, moves verified binary into place,
//!     spawns the new binary, and asks the UI to close.
//!   - Linux: sets `0755`, atomically renames over the running binary, spawns the new
//!     binary, and asks the UI to close.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PRIMARY_FEED_URL: &str = "https://beichen.uhce.top/biomes/latest.json";
pub const GITHUB_LATEST_API: &str =
    "https://api.github.com/repos/beichenmc/beichenbiomes/releases/latest";
pub const DEFAULT_RELEASE_PAGE: &str =
    "https://github.com/beichenmc/beichenbiomes/releases/latest";
pub const ENDPOINT_ENV: &str = "BEICHEN_BIOMES_UPDATE_URL";
pub const DISABLE_ENV: &str = "BEICHEN_NO_UPDATE_CHECK";

pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(2);
pub const RECHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_FEED_BYTES: usize = 512 * 1024;
const MAX_BINARY_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub release_url: String,
    pub notes: String,
    pub download_url: String,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub enum InstallProgress {
    Downloading { received: u64, total: Option<u64> },
    Verifying,
    Installing,
    DoneRelaunched,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer(pub u32, pub u32, pub u32);

pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    Some(SemVer(major, minor, patch))
}

pub fn platform_key() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x86_64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64")
    } else {
        None
    }
}

pub fn is_auto_check_disabled() -> bool {
    matches!(
        std::env::var(DISABLE_ENV).as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

/// Remove any leftover `.old` executable left behind by a previous Windows self-update.
pub fn cleanup_old_update_binary() {
    if let Ok(exe) = current_exe_clean() {
        let old = old_backup_path(&exe);
        if old.is_file() {
            let _ = std::fs::remove_file(&old);
        }
        let stage = stage_new_path(&exe);
        if stage.is_file() {
            let _ = std::fs::remove_file(&stage);
        }
    }
}

fn current_exe_clean() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    #[cfg(target_os = "linux")]
    {
        let s = exe.to_string_lossy();
        if let Some(stripped) = s.strip_suffix(" (deleted)") {
            return Ok(PathBuf::from(stripped));
        }
    }
    Ok(exe)
}

fn old_backup_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

fn stage_new_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".update.tmp");
    PathBuf::from(os)
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(timeout)
        .user_agent(&format!("BeichenBiomes/{CURRENT_VERSION}"))
        .build()
}

fn is_allowed_download_url(url: &str, custom_feed: bool) -> bool {
    let u = url.trim();
    if u.starts_with("https://") {
        return true;
    }
    if custom_feed && (u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:")) {
        return true;
    }
    false
}

fn read_response_capped(resp: ureq::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut reader = resp.into_reader().take((max_bytes as u64) + 1);
    reader
        .read_to_end(&mut out)
        .map_err(|e| format!("read response: {e}"))?;
    if out.len() > max_bytes {
        return Err(format!("response exceeded {max_bytes} byte safety limit"));
    }
    Ok(out)
}

#[derive(Deserialize)]
struct LatestFeed {
    version: String,
    #[serde(default)]
    release_url: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    platforms: HashMap<String, FeedPlatform>,
}

#[derive(Deserialize)]
struct FeedPlatform {
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_sha256sums(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name_raw) = parts.next() else {
            continue;
        };
        let name = name_raw.trim_start_matches('*');
        if is_valid_sha256_hex(hash) && !name.is_empty() {
            map.insert(name.to_string(), hash.to_ascii_lowercase());
        }
    }
    map
}

fn parse_latest_feed_bytes(
    bytes: &[u8],
    current: SemVer,
    plat_key: &str,
    custom_feed: bool,
) -> Result<Option<UpdateInfo>, String> {
    let feed: LatestFeed =
        serde_json::from_slice(bytes).map_err(|e| format!("parse latest.json: {e}"))?;
    let Some(remote) = parse_semver(&feed.version) else {
        return Err(format!("invalid feed version '{}'", feed.version));
    };
    if remote <= current {
        return Ok(None);
    }
    let Some(entry) = feed.platforms.get(plat_key) else {
        return Ok(None);
    };
    let sha = entry.sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha) {
        return Err("update feed missing valid SHA-256 digest".into());
    }
    if !is_allowed_download_url(&entry.url, custom_feed) {
        return Err("update download URL must use HTTPS".into());
    }
    Ok(Some(UpdateInfo {
        version: format!("{}.{}.{}", remote.0, remote.1, remote.2),
        release_url: feed
            .release_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASE_PAGE.to_string()),
        notes: feed.notes.unwrap_or_default(),
        download_url: entry.url.trim().to_string(),
        sha256: sha,
    }))
}

fn check_primary_feed(
    agent: &ureq::Agent,
    url: &str,
    current: SemVer,
    plat_key: &str,
    custom_feed: bool,
) -> Result<Option<UpdateInfo>, String> {
    let resp = agent
        .get(url)
        .set("Accept", "application/json")
        .call()
        .map_err(|e| format!("fetch {url}: {e}"))?;
    if resp.status() == 204 {
        return Ok(None);
    }
    let bytes = read_response_capped(resp, MAX_FEED_BYTES)?;
    parse_latest_feed_bytes(&bytes, current, plat_key, custom_feed)
}

fn check_github_fallback(
    agent: &ureq::Agent,
    current: SemVer,
    plat_key: &str,
) -> Result<Option<UpdateInfo>, String> {
    let resp = agent
        .get(GITHUB_LATEST_API)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("github releases check: {e}"))?;
    let bytes = read_response_capped(resp, MAX_FEED_BYTES)?;
    let rel: GhRelease =
        serde_json::from_slice(&bytes).map_err(|e| format!("parse github release: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let Some(remote) = parse_semver(&rel.tag_name) else {
        return Ok(None);
    };
    if remote <= current {
        return Ok(None);
    }

    let wanted_asset = rel.assets.iter().find(|a| {
        let low = a.name.to_ascii_lowercase();
        match plat_key {
            "windows-x86_64" => {
                low.starts_with("beichenbiomes-v")
                    && low.ends_with("-windows-x86_64.exe")
                    && !low.contains("-cli-")
            }
            "linux-x86_64" => {
                low.starts_with("beichenbiomes-v")
                    && low.ends_with("-linux-x86_64")
                    && !low.contains("-cli-")
            }
            _ => false,
        }
    });
    let Some(bin_asset) = wanted_asset else {
        return Ok(None);
    };
    if !is_allowed_download_url(&bin_asset.browser_download_url, false) {
        return Err("GitHub asset URL must use HTTPS".into());
    }

    let sums_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| "release is missing SHA256SUMS.txt".to_string())?;
    let sums_resp = agent
        .get(&sums_asset.browser_download_url)
        .call()
        .map_err(|e| format!("fetch SHA256SUMS.txt: {e}"))?;
    let sums_bytes = read_response_capped(sums_resp, MAX_FEED_BYTES)?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let sums = parse_sha256sums(&sums_text);
    let sha = sums
        .get(&bin_asset.name)
        .cloned()
        .ok_or_else(|| format!("SHA256SUMS.txt missing entry for {}", bin_asset.name))?;

    let notes = rel
        .body
        .unwrap_or_default()
        .lines()
        .take(8)
        .collect::<Vec<_>>()
        .join("\n");

    Ok(Some(UpdateInfo {
        version: format!("{}.{}.{}", remote.0, remote.1, remote.2),
        release_url: if rel.html_url.is_empty() {
            DEFAULT_RELEASE_PAGE.to_string()
        } else {
            rel.html_url
        },
        notes,
        download_url: bin_asset.browser_download_url.clone(),
        sha256: sha,
    }))
}

/// Check for a newer release (`Ok(Some(info))` when an update is available, `Ok(None)` when up to date).
pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    let Some(plat_key) = platform_key() else {
        return Ok(None);
    };
    let current = parse_semver(CURRENT_VERSION)
        .ok_or_else(|| format!("invalid compiled version '{CURRENT_VERSION}'"))?;
    let agent = http_agent(CHECK_TIMEOUT);

    if let Ok(override_url) = std::env::var(ENDPOINT_ENV) {
        let trimmed = override_url.trim();
        if !trimmed.is_empty() {
            return check_primary_feed(&agent, trimmed, current, plat_key, true);
        }
    }

    match check_primary_feed(&agent, PRIMARY_FEED_URL, current, plat_key, false) {
        Ok(Some(found)) => Ok(Some(found)),
        Ok(None) => {
            // Also check GitHub Releases in case a new tag was pushed before `latest.json` refreshed.
            match check_github_fallback(&agent, current, plat_key) {
                Ok(found) => Ok(found),
                Err(_) => Ok(None),
            }
        }
        Err(primary_err) => match check_github_fallback(&agent, current, plat_key) {
            Ok(found) => Ok(found),
            Err(gh_err) => Err(format!("{primary_err} (fallback: {gh_err})")),
        },
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Stream-download the new executable, verify SHA-256, atomically replace the running binary,
/// and relaunch the updated executable.
pub fn download_and_install(info: &UpdateInfo, tx: &Sender<InstallProgress>) {
    let custom_feed = std::env::var(ENDPOINT_ENV)
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    if !is_allowed_download_url(&info.download_url, custom_feed) {
        let _ = tx.send(InstallProgress::Failed(
            "Refusing non-HTTPS update URL".into(),
        ));
        return;
    }

    let agent = http_agent(DOWNLOAD_TIMEOUT);
    let resp = match agent
        .get(&info.download_url)
        .set("Accept", "application/octet-stream")
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(InstallProgress::Failed(format!("Download failed: {e}")));
            return;
        }
    };

    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0);
    if let Some(len) = total
        && len as usize > MAX_BINARY_BYTES
    {
        let _ = tx.send(InstallProgress::Failed(format!(
            "Update binary too large ({len} bytes)"
        )));
        return;
    }

    let mut bytes = Vec::with_capacity(total.map(|n| n as usize).unwrap_or(0).min(MAX_BINARY_BYTES));
    let mut reader = resp.into_reader();
    let mut chunk = [0u8; 64 * 1024];
    let mut last_report = 0u64;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if bytes.len().saturating_add(n) > MAX_BINARY_BYTES {
                    let _ = tx.send(InstallProgress::Failed(
                        "Update download exceeded 128 MiB limit".into(),
                    ));
                    return;
                }
                bytes.extend_from_slice(&chunk[..n]);
                let rec = bytes.len() as u64;
                if rec.saturating_sub(last_report) >= 256 * 1024 {
                    last_report = rec;
                    let _ = tx.send(InstallProgress::Downloading {
                        received: rec,
                        total,
                    });
                }
            }
            Err(e) => {
                let _ = tx.send(InstallProgress::Failed(format!("Download interrupted: {e}")));
                return;
            }
        }
    }
    let _ = tx.send(InstallProgress::Downloading {
        received: bytes.len() as u64,
        total: total.or(Some(bytes.len() as u64)),
    });

    let _ = tx.send(InstallProgress::Verifying);
    let got_sha = sha256_hex(&bytes);
    if !got_sha.eq_ignore_ascii_case(&info.sha256) {
        let _ = tx.send(InstallProgress::Failed(format!(
            "SHA-256 mismatch (expected {}…, got {}…)",
            &info.sha256[..12.min(info.sha256.len())],
            &got_sha[..12.min(got_sha.len())]
        )));
        return;
    }

    let _ = tx.send(InstallProgress::Installing);
    match install_binary_and_relaunch(&bytes) {
        Ok(()) => {
            let _ = tx.send(InstallProgress::DoneRelaunched);
        }
        Err(e) => {
            let _ = tx.send(InstallProgress::Failed(e));
        }
    }
}

fn replace_executable_at(exe: &Path, new_bytes: &[u8]) -> Result<(), String> {
    let stage = stage_new_path(exe);
    std::fs::write(&stage, new_bytes).map_err(|e| {
        format!(
            "Cannot write update to {} (folder may be read-only): {e}",
            stage.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o755)) {
            let _ = std::fs::remove_file(&stage);
            return Err(format!("chmod update binary: {e}"));
        }
        if let Err(e) = std::fs::rename(&stage, exe) {
            let _ = std::fs::remove_file(&stage);
            return Err(format!("replace {}: {e}", exe.display()));
        }
    }

    #[cfg(windows)]
    {
        let backup = old_backup_path(exe);
        let _ = std::fs::remove_file(&backup);
        if let Err(e) = std::fs::rename(exe, &backup) {
            let _ = std::fs::remove_file(&stage);
            return Err(format!("rename running executable: {e}"));
        }
        if let Err(e) = std::fs::rename(&stage, exe) {
            // Roll back immediately if moving the new binary into place fails.
            let _ = std::fs::rename(&backup, exe);
            let _ = std::fs::remove_file(&stage);
            return Err(format!("install new executable: {e}"));
        }
    }

    Ok(())
}

fn install_binary_and_relaunch(new_bytes: &[u8]) -> Result<(), String> {
    let exe = current_exe_clean()?;
    replace_executable_at(&exe, new_bytes)?;

    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::Command::new(&exe)
        .args(&args)
        .spawn()
        .map_err(|e| format!("relaunch {}: {e}", exe.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering() {
        assert_eq!(parse_semver("v0.2.0"), Some(SemVer(0, 2, 0)));
        assert_eq!(parse_semver("0.2.1-rc1"), Some(SemVer(0, 2, 1)));
        assert!(parse_semver("v0.2.1").unwrap() > parse_semver("0.2.0").unwrap());
        assert!(parse_semver("v1.0.0").unwrap() > parse_semver("0.9.9").unwrap());
        assert!(parse_semver("0.2.0").unwrap() == parse_semver("v0.2.0").unwrap());
        assert_eq!(parse_semver("not-a-version"), None);
    }

    #[test]
    fn parse_sha256sums_handles_standard_and_binary_marker() {
        let hash = "a".repeat(64);
        let txt = format!("{hash}  BeichenBiomes-v0.2.0-windows-x86_64.exe\n{hash} *beichenbiomes-v0.2.0-linux-x86_64\n");
        let parsed = parse_sha256sums(&txt);
        assert_eq!(
            parsed.get("BeichenBiomes-v0.2.0-windows-x86_64.exe"),
            Some(&hash)
        );
        assert_eq!(
            parsed.get("beichenbiomes-v0.2.0-linux-x86_64"),
            Some(&hash)
        );
    }

    #[test]
    fn feed_parser_accepts_newer_and_rejects_downgrade_or_http() {
        let sha = sha256_hex(b"hello-update");
        let json = serde_json::json!({
            "version": "0.3.0",
            "release_url": "https://github.com/beichenmc/beichenbiomes/releases/tag/v0.3.0",
            "notes": "New stuff",
            "platforms": {
                "linux-x86_64": {
                    "url": "https://github.com/beichenmc/beichenbiomes/releases/download/v0.3.0/beichenbiomes-v0.3.0-linux-x86_64",
                    "sha256": sha,
                }
            }
        });
        let raw = serde_json::to_vec(&json).unwrap();
        let got = parse_latest_feed_bytes(&raw, SemVer(0, 2, 0), "linux-x86_64", false)
            .unwrap()
            .expect("should find update");
        assert_eq!(got.version, "0.3.0");
        assert_eq!(got.sha256, sha);

        // Same or older version returns Ok(None)
        assert!(
            parse_latest_feed_bytes(&raw, SemVer(0, 3, 0), "linux-x86_64", false)
                .unwrap()
                .is_none()
        );
        assert!(
            parse_latest_feed_bytes(&raw, SemVer(0, 4, 0), "linux-x86_64", false)
                .unwrap()
                .is_none()
        );

        // Reject insecure HTTP download on production feed
        let bad = serde_json::json!({
            "version": "0.3.0",
            "platforms": {
                "linux-x86_64": {
                    "url": "http://example.com/evil.bin",
                    "sha256": sha,
                }
            }
        });
        assert!(
            parse_latest_feed_bytes(
                &serde_json::to_vec(&bad).unwrap(),
                SemVer(0, 2, 0),
                "linux-x86_64",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn atomic_replace_executable_works_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "beichenbiomes-updater-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("beichenbiomes-dummy");
        std::fs::write(&exe, b"old-version-bytes").unwrap();
        replace_executable_at(&exe, b"new-version-bytes").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-version-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
