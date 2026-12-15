//! Tests for the hypercode self-updater: version comparison, the update
//! check cache, environment guards, and GitHub release resolution.

use super::*;
use std::sync::Arc;

// --- version parsing / comparison -------------------------------------------

#[test]
fn test_parse_version_forms() {
    assert_eq!(parse_version("v0.2.1"), Some((0, 2, 1)));
    assert_eq!(parse_version("0.10.0"), Some((0, 10, 0)));
    assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
    assert_eq!(parse_version("v1.2.3-rc1"), Some((1, 2, 3)));
    assert_eq!(parse_version("garbage"), None);
    assert_eq!(parse_version(""), None);
}

#[test]
fn test_compare_versions_numeric() {
    use std::cmp::Ordering;
    assert_eq!(compare_versions("0.2.1", "0.10.0"), Ordering::Less);
    assert_eq!(compare_versions("2.0.0", "10.0.0"), Ordering::Less);
    assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
    assert_eq!(compare_versions("0.2.1", "v0.2.1"), Ordering::Equal);
    assert_eq!(compare_versions("1.0", "1.0.1"), Ordering::Less);
    // Missing/garbage versions compare as (0, 0, 0).
    assert_eq!(compare_versions("garbage", "0.0.1"), Ordering::Less);
    assert_eq!(compare_versions("", "0.0.0"), Ordering::Equal);
}

// --- environment guards ------------------------------------------------------

#[test]
fn test_update_check_enabled_env_guards() {
    let none = |_: &str| -> Option<String> { None };
    assert!(update_check_enabled(&none));

    let no_check = |k: &str| -> Option<String> {
        match k {
            "HYPERCODE_NO_UPDATE_CHECK" => Some("1".into()),
            _ => None,
        }
    };
    assert!(!update_check_enabled(&no_check));

    let no_check_true = |k: &str| -> Option<String> {
        match k {
            "HYPERCODE_NO_UPDATE_CHECK" => Some("TRUE".into()),
            _ => None,
        }
    };
    assert!(!update_check_enabled(&no_check_true));

    let ci = |k: &str| -> Option<String> {
        match k {
            "CI" => Some("true".into()),
            _ => None,
        }
    };
    assert!(!update_check_enabled(&ci));

    // CI=false or other values do not disable the check.
    let ci_false = |k: &str| -> Option<String> {
        match k {
            "CI" => Some("false".into()),
            _ => None,
        }
    };
    assert!(update_check_enabled(&ci_false));
}

// --- cache -------------------------------------------------------------------

#[test]
fn test_update_check_cache_roundtrip_and_ttl() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("update_check.json");
    let now = 1_000_000i64;

    // Missing file.
    assert!(read_cached_check(&path, now).is_none());

    // Roundtrip.
    write_cached_check(&path, "0.3.0", now);
    let cached = read_cached_check(&path, now + 60).expect("cache hit within TTL");
    assert_eq!(cached.latest, "0.3.0");
    assert_eq!(cached.checked_at, now);

    // TTL expiry.
    assert!(read_cached_check(&path, now + UPDATE_CHECK_TTL_SECS + 1).is_none());

    // Corrupt file.
    std::fs::write(&path, "{not json").unwrap();
    assert!(read_cached_check(&path, now).is_none());
}

#[test]
#[cfg(unix)]
fn test_write_cached_check_preserves_existing_dir_mode() {
    // M5 regression: write_cached_check must not clobber the mode of an
    // existing ~/.hypercode directory.
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hypercode");
    std::fs::create_dir(&dir).unwrap();
    // Set a non-0700 mode.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();

    let path = dir.join("update_check.json");
    write_cached_check(&path, "0.3.0", 1_000_000i64);

    // Directory mode must still be 0750, not 0700.
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750, "existing dir mode was clobbered");
}

#[test]
fn test_replace_binary_windows_rollback_on_write_failure() {
    // M7 regression: if writing the new binary fails after moving the old
    // one aside, the original must be restored; a subsequent successful
    // write installs the new binary with no stale state.
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("hypercode.exe");
    let original_bytes = b"original binary content";
    std::fs::write(&exe, original_bytes).unwrap();

    // First attempt: the write op fails, expect rollback.
    let result = replace_binary_windows(&exe, b"new bytes", |_, _| {
        Err(UpdateError::Io("simulated write failure".to_string()))
    });
    assert!(result.is_err(), "expected write failure");
    // Original must be restored.
    let restored = std::fs::read(&exe).unwrap();
    assert_eq!(
        restored, original_bytes,
        "original binary not restored after write failure"
    );
    // The .exe.old file should not remain.
    let old = exe.with_extension("exe.old");
    assert!(
        !old.exists(),
        ".exe.old should be cleaned up after rollback"
    );

    // Second attempt: a succeeding write installs the new binary.
    let result = replace_binary_windows(&exe, b"new bytes", |p, b| {
        std::fs::write(p, b).map_err(|e| UpdateError::Io(e.to_string()))
    });
    assert!(result.is_ok(), "expected success on second attempt");
    let new_content = std::fs::read(&exe).unwrap();
    assert_eq!(new_content, b"new bytes");
}

#[test]
fn test_replace_binary_windows_rollback_failure_surfaces_location() {
    // Double failure: the write op fails AND blocks the rollback by
    // leaving a directory at the exe path, so neither the remove nor the
    // restore rename can succeed. The error must still name where the
    // previous binary survived instead of failing silently.
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("hypercode.exe");
    let original = b"original binary content";
    std::fs::write(&exe, original).unwrap();

    let result = replace_binary_windows(&exe, b"new bytes", |_, _| {
        std::fs::create_dir(&exe).ok();
        Err(UpdateError::Io("simulated write failure".to_string()))
    });
    let msg = result.expect_err("expected failure").to_string();
    assert!(msg.contains("simulated write failure"), "{msg}");
    assert!(
        msg.contains(".exe.old"),
        "error must name the backup location: {msg}"
    );
    // The previous binary survives at .exe.old.
    let old = exe.with_extension("exe.old");
    assert_eq!(std::fs::read(&old).unwrap(), original);
}

// --- GitHub release resolution (mock server) ---------------------------------

async fn start_mock_server(router: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

#[tokio::test]
async fn test_fetch_latest_release_parses_tag() {
    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::Json(serde_json::json!({ "tag_name": "v9.9.9" })) }),
    );
    let addr = start_mock_server(app).await;
    let info = fetch_latest_release(&format!("http://{addr}"))
        .await
        .expect("fetch should succeed");
    assert_eq!(info.tag, "v9.9.9");
    assert_eq!(info.version, "9.9.9");
}

#[tokio::test]
async fn test_fetch_latest_release_error_paths() {
    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::http::StatusCode::NOT_FOUND }),
    );
    let addr = start_mock_server(app).await;
    let err = fetch_latest_release(&format!("http://{addr}"))
        .await
        .expect_err("404 must error");
    assert!(
        matches!(err, UpdateError::Api { status: 404, .. }),
        "{err:?}"
    );

    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::http::StatusCode::FORBIDDEN }),
    );
    let addr = start_mock_server(app).await;
    let err = fetch_latest_release(&format!("http://{addr}"))
        .await
        .expect_err("403 must error");
    assert!(matches!(err, UpdateError::RateLimited), "{err:?}");
}

#[tokio::test]
async fn test_check_with_cache_at_roundtrip_and_outcome() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("update_check.json");

    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::Json(serde_json::json!({ "tag_name": "v9.9.9" })) }),
    );
    let addr = start_mock_server(app).await;
    let base = format!("http://{addr}");

    // Fresh fetch (no cache): outcome reports an available update (latest
    // 9.9.9 > current 0.2.1) and the cache file is written.
    let now = 1_000_000i64;
    let outcome = check_with_cache_at(&base, Some(&cache), now)
        .await
        .expect("outcome");
    assert!(outcome.update_available);
    assert_eq!(outcome.latest, "9.9.9");
    assert!(cache.exists());

    // Second call within TTL must NOT hit the API: swap in a server that
    // 500s — the cached answer still wins.
    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
    );
    let addr = start_mock_server(app).await;
    let base = format!("http://{addr}");
    let outcome = check_with_cache_at(&base, Some(&cache), now + 60)
        .await
        .expect("cached outcome");
    assert!(outcome.update_available);
    assert_eq!(outcome.latest, "9.9.9");

    // A release equal to the current version: no update.
    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async {
            let current = current_version();
            axum::Json(serde_json::json!({ "tag_name": format!("v{current}") }))
        }),
    );
    let addr = start_mock_server(app).await;
    let fresh = tmp.path().join("fresh.json");
    let outcome = check_with_cache_at(&format!("http://{addr}"), Some(&fresh), now)
        .await
        .expect("outcome");
    assert!(!outcome.update_available);

    // API failure with no cache: returns None, never panics.
    let app = axum::Router::new().route(
        "/repos/AndroZa0812/HyperInfer/releases/latest",
        axum::routing::get(|| async { axum::http::StatusCode::NOT_FOUND }),
    );
    let addr = start_mock_server(app).await;
    let none = tmp.path().join("none.json");
    assert!(
        check_with_cache_at(&format!("http://{addr}"), Some(&none), now)
            .await
            .is_none()
    );
}

// --- install path: verify / extract / replace -------------------------------

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Build a fake `hypercode-v{version}-{target}` release archive containing
/// the given binary bytes, plus the matching SHA256SUMS text.
///
/// Unix-only: the fixture is a tar.gz (flate2 + tar are unix-gated deps;
/// Windows builds `.zip` assets, so no equivalent fixture exists there).
#[cfg(unix)]
fn build_fake_release(binary: &[u8], version: &str) -> (Vec<u8>, String) {
    use std::io::Write;
    let asset = asset_name(version, detect_target().expect("host is a release target"));

    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);
        let mut header = tar::Header::new_gnu();
        header.set_size(binary.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "hypercode", std::io::Cursor::new(binary))
            .unwrap();
        builder.finish().unwrap();
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar_buf).unwrap();
    let archive = gz.finish().unwrap();

    let sums = format!("{}  {}\n", sha256_hex(&archive), asset);
    (archive, sums)
}

#[test]
fn test_detect_target_refuses_musl_and_unknown() {
    // The release matrix ships glibc (gnu) Linux builds only; a musl host
    // must be refused rather than silently fed a gnu binary.
    assert!(target_for("linux", "x86_64", "gnu").is_some());
    assert!(target_for("linux", "aarch64", "gnu").is_some());
    assert!(target_for("linux", "x86_64", "musl").is_none());
    assert!(target_for("linux", "aarch64", "musl").is_none());
    assert!(target_for("macos", "x86_64", "").is_some());
    assert!(target_for("windows", "x86_64", "msvc").is_some());
    assert!(target_for("freebsd", "x86_64", "").is_none());
    assert!(target_for("linux", "riscv64", "gnu").is_none());
}

#[test]
fn test_verify_sha256_paths() {
    let data = b"hello world";
    let asset = "hypercode-v9.9.9-x86_64-unknown-linux-gnu.tar.gz";
    let sums = format!("{}  {}\n", sha256_hex(data), asset);

    assert!(verify_sha256(data, &sums, asset).is_ok());

    let tampered = format!("{}  {}\n", "0".repeat(64), asset);
    assert!(matches!(
        verify_sha256(data, &tampered, asset),
        Err(UpdateError::Checksum { .. })
    ));

    assert!(matches!(
        verify_sha256(data, &sums, "some-other-asset"),
        Err(UpdateError::NoAsset { .. })
    ));
}

#[test]
#[cfg(unix)]
fn test_extract_binary_tar_gz() {
    let binary = b"#!/bin/sh\necho fake-hypercode\n";
    let (archive, _) = build_fake_release(binary, "9.9.9");

    let extracted = extract_binary(&archive).expect("archive should extract");
    assert_eq!(extracted, binary.to_vec());

    assert!(extract_binary(b"this is not an archive").is_err());
}

#[test]
fn test_replace_binary_unix() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("hypercode");
    std::fs::write(&exe, b"old binary").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    replace_binary(&exe, b"new binary").expect("replace should succeed");

    assert_eq!(std::fs::read(&exe).unwrap(), b"new binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&exe).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "replaced binary must stay executable");
        // No leftover temp files.
        let entries: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temp leftovers");
    }
}

#[test]
fn test_asset_name_and_detect_target_consistency() {
    let target = detect_target().expect("test host must be a release target");
    let name = asset_name("0.3.0", target);
    assert!(name.starts_with("hypercode-v0.3.0-"), "{name}");
    if cfg!(windows) {
        assert!(name.ends_with(".zip"));
    } else {
        assert!(name.ends_with(".tar.gz"));
    }
    assert_eq!(
        asset_name("1.0.0", "x86_64-pc-windows-msvc"),
        "hypercode-v1.0.0-x86_64-pc-windows-msvc.zip"
    );
    assert_eq!(
        asset_name("1.0.0", "aarch64-apple-darwin"),
        "hypercode-v1.0.0-aarch64-apple-darwin.tar.gz"
    );
}

// --- download retry / size cap (mock server) ---------------------------------

#[tokio::test]
async fn test_download_bytes_retry_succeeds_after_failures() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let request_count = Arc::new(AtomicU32::new(0));
    let body = b"fake release asset bytes";

    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get({
            let request_count = request_count.clone();
            move || {
                let request_count = request_count.clone();
                async move {
                    let count = request_count.fetch_add(1, Ordering::SeqCst);
                    if count < 2 {
                        // First two attempts: fail with 500
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            axum::body::Bytes::new(),
                        )
                    } else {
                        // Third attempt: succeed
                        (
                            axum::http::StatusCode::OK,
                            axum::body::Bytes::from(body.to_vec()),
                        )
                    }
                }
            }
        }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    let result = download_bytes_with_cap_and_backoff(
        &url,
        DOWNLOAD_MAX_BYTES,
        std::time::Duration::from_millis(1),
    )
    .await;
    assert!(
        result.is_ok(),
        "download should succeed after retries: {result:?}"
    );
    assert_eq!(result.unwrap(), body.to_vec());
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        3,
        "should have made 3 attempts"
    );
}

#[tokio::test]
async fn test_download_bytes_all_attempts_fail() {
    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    let result = download_bytes_with_cap_and_backoff(
        &url,
        DOWNLOAD_MAX_BYTES,
        std::time::Duration::from_millis(1),
    )
    .await;
    assert!(result.is_err(), "download should fail after all attempts");
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("after 3 attempts"),
        "error should mention attempt count: {err_msg}"
    );
    assert!(
        err_msg.contains("--version"),
        "error should mention --version guidance: {err_msg}"
    );
    assert!(
        err_msg.contains("install.sh"),
        "error should mention install script: {err_msg}"
    );
}

#[tokio::test]
async fn test_download_bytes_404_fails_fast() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let request_count = Arc::new(AtomicU32::new(0));

    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get({
            let request_count = request_count.clone();
            move || {
                let request_count = request_count.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::NOT_FOUND
                }
            }
        }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    let result = download_bytes_with_cap_and_backoff(
        &url,
        DOWNLOAD_MAX_BYTES,
        std::time::Duration::from_millis(1),
    )
    .await;
    assert!(result.is_err(), "download should fail on 404");
    assert!(
        matches!(result.unwrap_err(), UpdateError::Api { status: 404, .. }),
        "should be Api error with status 404"
    );
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "404 should fail fast with exactly 1 attempt"
    );
}

#[tokio::test]
async fn test_download_bytes_size_cap_exceeded() {
    // Use a tiny cap for the test
    let body = b"this is a fairly large body that exceeds the tiny cap";
    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get(|| async { axum::body::Bytes::from(body.to_vec()) }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    // Cap at 10 bytes - body is much larger
    let result = download_bytes_with_cap(&url, 10).await;
    assert!(
        result.is_err(),
        "download should fail when exceeding size cap"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("exceeded size cap"),
        "error should mention size cap: {err_msg}"
    );
}

#[tokio::test]
async fn test_download_bytes_midstream_body_error_retries() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let request_count = Arc::new(AtomicU32::new(0));
    let body = b"fake release asset bytes";

    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get({
            let request_count = request_count.clone();
            move || {
                let request_count = request_count.clone();
                async move {
                    let count = request_count.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        // First attempt: 200 OK but broken body (Content-Length
                        // larger than actual data, then connection drops)
                        axum::response::Response::builder()
                            .status(axum::http::StatusCode::OK)
                            .header("Content-Length", "999999")
                            .body(axum::body::Body::from("partial"))
                            .unwrap()
                    } else {
                        // Second attempt: succeed with real body
                        axum::response::Response::builder()
                            .status(axum::http::StatusCode::OK)
                            .body(axum::body::Body::from(body.to_vec()))
                            .unwrap()
                    }
                }
            }
        }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    let result = download_bytes_with_cap_and_backoff(
        &url,
        DOWNLOAD_MAX_BYTES,
        std::time::Duration::from_millis(1),
    )
    .await;
    assert!(
        result.is_ok(),
        "download should succeed after mid-stream error retry: {result:?}"
    );
    assert_eq!(result.unwrap(), body.to_vec());
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        2,
        "should have made 2 attempts (1 failed mid-stream, 1 succeeded)"
    );
}

#[tokio::test]
async fn test_download_bytes_streamed_size_cap_exceeded() {
    use futures::stream;

    // Serve a chunked stream WITHOUT Content-Length that exceeds the cap
    let body = b"this is a fairly large body that exceeds the tiny cap";
    let body_bytes = body.to_vec();

    let app = axum::Router::new().route(
        "/asset",
        axum::routing::get({
            move || {
                let body_bytes = body_bytes.clone();
                async move {
                    let chunks: Vec<_> = body_bytes
                        .chunks(5)
                        .map(|c| Ok::<_, std::io::Error>(axum::body::Bytes::from(c.to_vec())))
                        .collect();
                    let stream_body = stream::iter(chunks);
                    axum::response::Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .body(axum::body::Body::from_stream(stream_body))
                        .unwrap()
                }
            }
        }),
    );
    let addr = start_mock_server(app).await;
    let url = format!("http://{addr}/asset");

    // Cap at 10 bytes - body is much larger, no Content-Length header
    let result =
        download_bytes_with_cap_and_backoff(&url, 10, std::time::Duration::from_millis(1)).await;
    assert!(
        result.is_err(),
        "download should fail when streamed body exceeds size cap"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("exceeded size cap"),
        "error should mention size cap: {err_msg}"
    );
}

// --- perform_update end-to-end (mock release server) -------------------------

#[tokio::test]
#[cfg(unix)]
async fn test_perform_update_end_to_end() {
    let binary = b"#!/bin/sh\necho fake-hypercode 9.9.9\n".to_vec();
    let (archive, sums) = build_fake_release(&binary, "9.9.9");
    let asset = asset_name("9.9.9", detect_target().unwrap());

    let app = axum::Router::new()
        .route(
            &format!("/download/v9.9.9/{asset}"),
            axum::routing::get({
                let archive = archive.clone();
                move || {
                    let archive = archive.clone();
                    async move { axum::body::Bytes::from(archive) }
                }
            }),
        )
        .route(
            "/download/v9.9.9/SHA256SUMS",
            axum::routing::get({
                let sums = sums.clone();
                move || {
                    let sums = sums.clone();
                    async move { sums }
                }
            }),
        );
    let addr = start_mock_server(app).await;

    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("hypercode");
    std::fs::write(&exe, b"old").unwrap();

    let opts = UpdateOptions {
        version: Some("9.9.9".into()),
        download_base: format!("http://{addr}"),
        ..Default::default()
    };
    let mut steps = Vec::new();
    let mut on_step = |s: &str| steps.push(s.to_string());
    let result = perform_update(&opts, &exe, &mut on_step)
        .await
        .expect("update should succeed");

    assert!(result.contains("9.9.9"), "{result}");
    assert_eq!(std::fs::read(&exe).unwrap(), binary, "binary replaced");
    assert!(steps.len() >= 3, "progress steps recorded: {steps:?}");
    assert!(
        steps.iter().any(|s| s.contains("Verifying SHA-256")),
        "verification step reported: {steps:?}"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn test_perform_update_tampered_sums_leave_binary_untouched() {
    let binary = b"#!/bin/sh\necho evil\n".to_vec();
    let (archive, _real_sums) = build_fake_release(&binary, "9.9.9");
    let asset = asset_name("9.9.9", detect_target().unwrap());
    let tampered_sums = format!("{}  {}\n", "0".repeat(64), asset);

    let app = axum::Router::new()
        .route(
            &format!("/download/v9.9.9/{asset}"),
            axum::routing::get({
                let archive = archive.clone();
                move || {
                    let archive = archive.clone();
                    async move { axum::body::Bytes::from(archive) }
                }
            }),
        )
        .route(
            "/download/v9.9.9/SHA256SUMS",
            axum::routing::get(move || async move { tampered_sums.clone() }),
        );
    let addr = start_mock_server(app).await;

    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("hypercode");
    std::fs::write(&exe, b"precious current binary").unwrap();

    let opts = UpdateOptions {
        version: Some("9.9.9".into()),
        download_base: format!("http://{addr}"),
        ..Default::default()
    };
    let mut steps = Vec::new();
    let err = perform_update(&opts, &exe, &mut |s: &str| steps.push(s.to_string()))
        .await
        .expect_err("tampered sums must abort the update");

    assert!(matches!(err, UpdateError::Checksum { .. }), "{err:?}");
    assert_eq!(
        std::fs::read(&exe).unwrap(),
        b"precious current binary",
        "failed update must NOT touch the installed binary"
    );
}
