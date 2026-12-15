//! Self-update support: non-blocking release checks against GitHub Releases
//! (cached in `~/.hypercode/update_check.json` with a 24h TTL) and
//! SHA-256-verified binary replacement (`hypercode update`).
//!
//! All network paths degrade silently: a failed check never blocks or
//! crashes a session.

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// GitHub repository that publishes hypercode releases.
pub const GITHUB_REPO: &str = "AndroZa0812/HyperInfer";

/// GitHub REST API base (overridable for tests/self-hosted mirrors).
pub const DEFAULT_API_BASE: &str = "https://api.github.com";

/// How long a cached update-check result stays fresh.
pub const UPDATE_CHECK_TTL_SECS: i64 = 24 * 60 * 60;

/// Maximum bytes to download for a release asset (256 MB).
pub const DOWNLOAD_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Maximum number of download attempts before giving up.
pub const DOWNLOAD_ATTEMPTS: u32 = 3;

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
/// (with 0o700 only when this code created it — an existing directory
/// keeps its user-chosen mode) and the file with 0o600 like the other
/// `~/.hypercode` state files.
pub fn write_cached_check(path: &Path, latest: &str, now: i64) {
    let write_result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let existed = parent.exists();
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if !existed {
                    let _ =
                        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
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

// --- install path ------------------------------------------------------------

/// Release target triple for the running binary, if prebuilt assets are
/// published for it. Musl hosts are refused: the release matrix ships
/// glibc (gnu) Linux builds, and silently installing a gnu binary on a
/// musl host would break the working installation.
pub fn detect_target() -> Option<&'static str> {
    let env = if cfg!(target_env = "musl") {
        "musl"
    } else if cfg!(target_env = "msvc") {
        "msvc"
    } else {
        "gnu"
    };
    target_for(std::env::consts::OS, std::env::consts::ARCH, env)
}

/// Target triple lookup, factored out of [`detect_target`] so the musl
/// refusal and unknown-platform paths are testable.
fn target_for(os: &str, arch: &str, env: &str) -> Option<&'static str> {
    Some(match (os, arch, env) {
        ("linux", "x86_64", "gnu") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64", "gnu") => "aarch64-unknown-linux-gnu",
        ("macos", "x86_64", _) => "x86_64-apple-darwin",
        ("macos", "aarch64", _) => "aarch64-apple-darwin",
        ("windows", "x86_64", "msvc") => "x86_64-pc-windows-msvc",
        _ => return None,
    })
}

/// Release asset file name for a version and target: `.tar.gz` on unix,
/// `.zip` on Windows. This is the contract shared with the release
/// workflow and the install scripts.
pub fn asset_name(version: &str, target: &str) -> String {
    if target.contains("windows") {
        format!("hypercode-v{version}-{target}.zip")
    } else {
        format!("hypercode-v{version}-{target}.tar.gz")
    }
}

/// Download a file over HTTPS with the hypercode user agent, retrying on
/// transient failures and enforcing a size cap.
pub async fn download_bytes(url: &str) -> Result<Vec<u8>, UpdateError> {
    download_bytes_with_cap(url, DOWNLOAD_MAX_BYTES).await
}

/// Internal download with an injectable size cap (for tests).
async fn download_bytes_with_cap(url: &str, max_bytes: usize) -> Result<Vec<u8>, UpdateError> {
    download_bytes_with_cap_and_backoff(url, max_bytes, std::time::Duration::from_secs(2)).await
}

/// Internal download with injectable size cap and backoff (for tests).
async fn download_bytes_with_cap_and_backoff(
    url: &str,
    max_bytes: usize,
    backoff_base: std::time::Duration,
) -> Result<Vec<u8>, UpdateError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| UpdateError::Http(e.to_string()))?;

    let mut last_err = None;
    'attempts: for attempt in 1..=DOWNLOAD_ATTEMPTS {
        if attempt > 1 {
            // Exponential backoff: base, base*2, base*4...
            let multiplier = 1u64 << (attempt - 2);
            let backoff = std::time::Duration::from_millis(
                backoff_base.as_millis().saturating_mul(multiplier as u128) as u64,
            );
            tokio::time::sleep(backoff).await;
        }

        let resp = client
            .get(url)
            .header("User-Agent", format!("hypercode/{}", current_version()))
            .send()
            .await;

        match resp {
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    // 4xx (except 429) is non-retriable; 5xx is retriable
                    if status.is_client_error() && status.as_u16() != 429 {
                        return Err(UpdateError::Api {
                            status: status.as_u16(),
                            message: url.to_string(),
                        });
                    }
                    last_err = Some(UpdateError::Api {
                        status: status.as_u16(),
                        message: url.to_string(),
                    });
                    continue 'attempts;
                }

                // Check Content-Length header if present
                if let Some(len) = resp.content_length() {
                    if len > max_bytes as u64 {
                        return Err(UpdateError::Http(format!(
                            "download of {url} exceeded size cap ({len} > {max_bytes} bytes)"
                        )));
                    }
                }

                // Collect bytes with size tracking
                let mut bytes = Vec::new();
                let mut stream = resp.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(chunk) => {
                            // Use saturating_add to prevent overflow on 32-bit
                            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                                return Err(UpdateError::Http(format!(
                                    "download of {url} exceeded size cap (> {max_bytes} bytes)"
                                )));
                            }
                            bytes.extend_from_slice(&chunk);
                        }
                        Err(e) => {
                            // Mid-stream body errors (e.g. "error decoding response body")
                            // are transient — retry the whole download.
                            last_err = Some(UpdateError::Http(e.to_string()));
                            continue 'attempts;
                        }
                    }
                }
                return Ok(bytes);
            }
            Err(e) => {
                // Network/timeout/decode errors are retriable
                last_err = Some(UpdateError::Http(e.to_string()));
            }
        }
    }

    // All attempts failed
    let err_msg = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "unknown error".to_string());
    Err(UpdateError::Http(format!(
        "failed to download {url} after {DOWNLOAD_ATTEMPTS} attempts: {err_msg}. \
         Re-run with `hypercode update --version <x>` or use the install script \
         (curl -fsSL https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.sh | sh)"
    )))
}

/// Verify `data` against the `asset` line of a SHA256SUMS file.
pub fn verify_sha256(data: &[u8], sums: &str, asset: &str) -> Result<(), UpdateError> {
    use sha2::Digest;
    let expected = sums
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some(asset))
        .and_then(|l| l.split_whitespace().next())
        .ok_or_else(|| UpdateError::NoAsset {
            asset: asset.to_string(),
        })?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(data);
    let actual = hex::encode(hasher.finalize());
    if actual != expected.to_ascii_lowercase() {
        return Err(UpdateError::Checksum {
            asset: asset.to_string(),
            expected: expected.to_string(),
            actual,
        });
    }
    Ok(())
}

/// Extract the `hypercode` binary from a release archive
/// (`.tar.gz` on unix, `.zip` on Windows).
#[cfg(unix)]
pub fn extract_binary(archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    use std::io::Read;
    let decoder = flate2::read::GzDecoder::new(archive);
    let mut tar = tar::Archive::new(decoder);
    let entries = tar
        .entries()
        .map_err(|e| UpdateError::Archive(e.to_string()))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| UpdateError::Archive(e.to_string()))?;
        let path = entry
            .path()
            .map_err(|e| UpdateError::Archive(e.to_string()))?;
        if path == std::path::Path::new("hypercode") {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| UpdateError::Archive(e.to_string()))?;
            return Ok(buf);
        }
    }
    Err(UpdateError::Archive(
        "archive did not contain a `hypercode` binary".to_string(),
    ))
}

/// Extract the `hypercode.exe` binary from a `.zip` release archive.
#[cfg(windows)]
pub fn extract_binary(archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    use std::io::Read;
    let cursor = std::io::Cursor::new(archive);
    let mut zip = zip::ZipArchive::new(cursor).map_err(|e| UpdateError::Archive(e.to_string()))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| UpdateError::Archive(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| UpdateError::Archive(e.to_string()))?;
        if name.as_ref() == "hypercode.exe" {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| UpdateError::Archive(e.to_string()))?;
            return Ok(buf);
        }
    }
    Err(UpdateError::Archive(
        "archive did not contain a `hypercode.exe` binary".to_string(),
    ))
}

/// Atomically replace the binary at `current_exe` with `new_bytes`.
///
/// Unix: write a sibling temp file, mark it executable, `rename` over the
/// target (atomic; the running process keeps its inode). Windows: the
/// running executable cannot be overwritten in place, so it is moved aside
/// to `hypercode.exe.old` first (best-effort cleanup).
pub fn replace_binary(current_exe: &Path, new_bytes: &[u8]) -> Result<(), UpdateError> {
    let io = |e: std::io::Error| UpdateError::Io(e.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = current_exe
            .parent()
            .ok_or_else(|| UpdateError::Io("binary has no parent directory".to_string()))?;
        let temp = dir.join(format!("hypercode.new-{}", std::process::id()));
        std::fs::write(&temp, new_bytes).map_err(io)?;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).map_err(io)?;
        std::fs::rename(&temp, current_exe).map_err(io)?;
    }
    #[cfg(windows)]
    {
        replace_binary_windows(current_exe, new_bytes, |p, b| {
            std::fs::write(p, b).map_err(io)
        })?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = new_bytes;
        return Err(UpdateError::UnsupportedTarget(
            std::env::consts::OS.to_string(),
        ));
    }
    Ok(())
}

/// Windows-style replace: move current aside, write new, remove old.
/// On write failure, roll back by restoring the moved-aside binary.
/// `write_fn` is injected for testability (production passes fs::write).
#[cfg(any(windows, test))]
fn replace_binary_windows<F>(
    current_exe: &Path,
    new_bytes: &[u8],
    write_fn: F,
) -> Result<(), UpdateError>
where
    F: FnOnce(&Path, &[u8]) -> Result<(), UpdateError>,
{
    let io = |e: std::io::Error| UpdateError::Io(e.to_string());
    let old = current_exe.with_extension("exe.old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(current_exe, &old).map_err(io)?;
    if let Err(e) = write_fn(current_exe, new_bytes) {
        // Rollback: restore the original binary. If the restore itself
        // fails (e.g. an AV lock on Windows), say where the previous
        // binary survived instead of failing silently.
        let _ = std::fs::remove_file(current_exe);
        if let Err(rb) = std::fs::rename(&old, current_exe) {
            return Err(UpdateError::Io(format!(
                "{e}; rollback also failed ({rb}) — the previous binary was left at {}",
                old.display()
            )));
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Everything resolved before downloading an update.
#[derive(Debug, Clone)]
pub struct ResolvedUpdate {
    pub version: String,
    pub target: String,
    pub asset: String,
    pub archive_url: String,
    pub sums_url: String,
}

/// Options controlling an update run; `Default` targets real GitHub.
#[derive(Debug, Clone)]
pub struct UpdateOptions {
    /// Only report what would be installed (`hypercode update --check`).
    pub check_only: bool,
    /// Pin a specific version; `None` resolves the latest release.
    pub version: Option<String>,
    /// Skip the confirmation prompt.
    pub yes: bool,
    /// GitHub API base (overridable for tests/mirrors).
    pub api_base: String,
    /// Release download base (overridable for tests/mirrors).
    pub download_base: String,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            check_only: false,
            version: None,
            yes: false,
            api_base: DEFAULT_API_BASE.to_string(),
            download_base: format!("https://github.com/{GITHUB_REPO}/releases"),
        }
    }
}

/// Resolve what an update would install: pinned version or latest, target
/// triple, asset name, and download URLs.
pub async fn resolve_update(opts: &UpdateOptions) -> Result<ResolvedUpdate, UpdateError> {
    let version = match &opts.version {
        Some(v) => strip_v(v).to_string(),
        None => {
            let info = fetch_latest_release(&opts.api_base).await?;
            info.version
        }
    };
    let target = match detect_target() {
        Some(t) => t,
        None => {
            let detail = if cfg!(all(target_os = "linux", target_env = "musl")) {
                "musl-linked Linux (prebuilt releases target glibc; install from source with `cargo install hypercode`)".to_string()
            } else {
                format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
            };
            return Err(UpdateError::UnsupportedTarget(detail));
        }
    };
    let asset = asset_name(&version, target);
    let base = opts.download_base.trim_end_matches('/');
    Ok(ResolvedUpdate {
        archive_url: format!("{base}/download/v{version}/{asset}"),
        sums_url: format!("{base}/download/v{version}/SHA256SUMS"),
        version,
        target: target.to_string(),
        asset,
    })
}

/// Download, verify, extract, and install the resolved update, replacing
/// `current_exe` atomically. Aborts before touching the binary on any
/// error. `on_step` receives human-readable progress lines.
pub async fn perform_update(
    opts: &UpdateOptions,
    current_exe: &Path,
    on_step: &mut (dyn FnMut(&str) + Send),
) -> Result<String, UpdateError> {
    let resolved = resolve_update(opts).await?;
    if opts.check_only {
        return Ok(format!(
            "hypercode {} → {} ({}) — nothing installed (--check).",
            current_version(),
            resolved.version,
            resolved.target
        ));
    }
    on_step(&format!("Downloading {}…", resolved.asset));
    let archive = download_bytes(&resolved.archive_url).await?;
    on_step("Downloading SHA256SUMS…");
    let sums = download_bytes(&resolved.sums_url).await?;
    on_step("Verifying SHA-256…");
    verify_sha256(&archive, &String::from_utf8_lossy(&sums), &resolved.asset)?;
    on_step("Extracting…");
    let binary = extract_binary(&archive)?;
    on_step(&format!("Replacing {}…", current_exe.display()));
    replace_binary(current_exe, &binary)?;
    Ok(format!(
        "Updated hypercode {} → {}. Restart hypercode to use the new version.",
        current_version(),
        resolved.version
    ))
}

#[cfg(test)]
#[path = "updater_tests.rs"]
mod tests;
