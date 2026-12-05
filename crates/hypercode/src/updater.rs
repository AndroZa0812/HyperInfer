//! Self-update support: non-blocking release checks against GitHub Releases
//! (cached in `~/.hypercode/update_check.json` with a 24h TTL) and
//! SHA-256-verified binary replacement (`hypercode update`).
//!
//! All network paths degrade silently: a failed check never blocks or
//! crashes a session.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// GitHub repository that publishes hypercode releases.
pub const GITHUB_REPO: &str = "AndroZa0812/HyperInfer";

/// GitHub REST API base (overridable for tests/self-hosted mirrors).
pub const DEFAULT_API_BASE: &str = "https://api.github.com";

/// How long a cached update-check result stays fresh.
pub const UPDATE_CHECK_TTL_SECS: i64 = 24 * 60 * 60;

/// The hypercode version this binary was built as.
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Strip a leading `v` from a release tag.
pub fn strip_v(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

/// Parse `v?MAJOR.MINOR.PATCH[-pre]` into numeric components. Missing
/// minor/patch default to 0; a non-numeric major version is `None`.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let core = strip_v(s).split('-').next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some((major, minor, patch))
}

/// Compare two version strings numerically. Unparseable versions compare
/// as `(0, 0, 0)`.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    parse_version(a)
        .unwrap_or((0, 0, 0))
        .cmp(&parse_version(b).unwrap_or((0, 0, 0)))
}

/// Whether background update checks are enabled: disabled by
/// `HYPERCODE_NO_UPDATE_CHECK=1|true` and `CI=true`.
pub fn update_check_enabled(env: &dyn Fn(&str) -> Option<String>) -> bool {
    if let Some(v) = env("HYPERCODE_NO_UPDATE_CHECK") {
        if matches!(v.to_ascii_lowercase().as_str(), "1" | "true") {
            return false;
        }
    }
    if let Some(v) = env("CI") {
        if v == "true" {
            return false;
        }
    }
    true
}

/// Cached result of the last update check, stored as JSON at
/// `~/.hypercode/update_check.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedUpdateCheck {
    /// Unix timestamp (seconds) of the check.
    pub checked_at: i64,
    /// Latest release version (no `v` prefix) at check time.
    pub latest: String,
}

/// Path of the update-check cache file.
pub fn update_check_cache_path() -> Option<PathBuf> {
    crate::conventions::user_hypercode_root().map(|root| root.join("update_check.json"))
}

/// Read a fresh (within TTL) cached check. Missing, corrupt, or stale
/// caches return `None`.
pub fn read_cached_check(path: &Path, now: i64) -> Option<CachedUpdateCheck> {
    let raw = std::fs::read_to_string(path).ok()?;
    let cached: CachedUpdateCheck = serde_json::from_str(&raw).ok()?;
    if now.saturating_sub(cached.checked_at) > UPDATE_CHECK_TTL_SECS {
        return None;
    }
    Some(cached)
}

/// Persist a check result. Best-effort: failures are swallowed (the cache
/// is an optimization, not a requirement). Creates the parent directory
/// with 0o700 and the file with 0o600 like the other `~/.hypercode`
/// state files.
pub fn write_cached_check(path: &Path, latest: &str, now: i64) {
    let write_result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let cached = CachedUpdateCheck {
            checked_at: now,
            latest: latest.to_string(),
        };
        let json = serde_json::to_string_pretty(&cached).map_err(std::io::Error::other)?;
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            let mut file = options.open(path)?;
            file.write_all(json.as_bytes())?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, json.as_bytes())?;
        }
        Ok(())
    })();
    if let Err(e) = write_result {
        tracing::debug!(error = %e, "failed to write update-check cache");
    }
}

/// Everything that can go wrong while checking for or installing an update.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("GitHub API error (HTTP {status})")]
    Api { status: u16, message: String },
    #[error("GitHub API rate limited, try again later")]
    RateLimited,
    #[error("failed to parse release metadata: {0}")]
    Parse(String),
    #[error("checksum mismatch for {asset}: expected {expected}, got {actual}")]
    Checksum {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("no checksum entry for {asset} in SHA256SUMS")]
    NoAsset { asset: String },
    #[error("archive error: {0}")]
    Archive(String),
    #[error("unsupported target for self-update: {0}")]
    UnsupportedTarget(String),
    #[error("I/O error: {0}")]
    Io(String),
}

/// Minimal release metadata resolved from GitHub.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    /// Release tag, e.g. `v0.3.0`.
    pub tag: String,
    /// Version without the `v` prefix.
    pub version: String,
}

/// Fetch the latest published release from the GitHub API.
pub async fn fetch_latest_release(api_base: &str) -> Result<ReleaseInfo, UpdateError> {
    let url = format!(
        "{}/repos/{}/releases/latest",
        api_base.trim_end_matches('/'),
        GITHUB_REPO
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| UpdateError::Http(e.to_string()))?;
    let resp = client
        .get(&url)
        .header("User-Agent", format!("hypercode/{}", current_version()))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| UpdateError::Http(e.to_string()))?;
    let status = resp.status();
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err(UpdateError::RateLimited);
    }
    if !status.is_success() {
        let message = resp.text().await.unwrap_or_default();
        return Err(UpdateError::Api {
            status: status.as_u16(),
            message: message.chars().take(200).collect(),
        });
    }
    let value: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| UpdateError::Parse(e.to_string()))?;
    let tag = value
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| UpdateError::Parse("missing tag_name".to_string()))?;
    Ok(ReleaseInfo {
        tag: tag.to_string(),
        version: strip_v(tag).to_string(),
    })
}

/// Result of comparing the running version against the latest release.
#[derive(Debug, Clone)]
pub struct UpdateCheckOutcome {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
}

fn outcome_from_latest(latest: &str) -> UpdateCheckOutcome {
    UpdateCheckOutcome {
        current: current_version().to_string(),
        latest: latest.to_string(),
        update_available: compare_versions(latest, current_version())
            == std::cmp::Ordering::Greater,
    }
}

/// Check for an update, hitting the API.
pub async fn check_for_update(api_base: &str) -> Result<UpdateCheckOutcome, UpdateError> {
    let info = fetch_latest_release(api_base).await?;
    Ok(outcome_from_latest(&info.version))
}

/// Current unix time in seconds (0 if the clock is before the epoch).
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Check for an update using the cache: a fresh cached result short
/// circuits the network. Returns `None` on any failure — a background
/// check must never surface an error to the caller.
pub async fn check_with_cache_at(
    api_base: &str,
    cache_path: Option<&Path>,
    now: i64,
) -> Option<UpdateCheckOutcome> {
    if let Some(path) = cache_path {
        if let Some(cached) = read_cached_check(path, now) {
            return Some(outcome_from_latest(&cached.latest));
        }
    }
    let outcome = check_for_update(api_base).await.ok()?;
    if let Some(path) = cache_path {
        write_cached_check(path, &outcome.latest, now);
    }
    Some(outcome)
}

/// [`check_with_cache_at`] against the default cache location.
pub async fn check_with_cache(api_base: &str) -> Option<UpdateCheckOutcome> {
    let path = update_check_cache_path();
    check_with_cache_at(api_base, path.as_deref(), unix_now()).await
}

#[cfg(test)]
#[path = "updater_tests.rs"]
mod tests;
