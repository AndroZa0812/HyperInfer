//! Tests for the hypercode self-updater: version comparison, the update
//! check cache, environment guards, and GitHub release resolution.

use super::*;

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
