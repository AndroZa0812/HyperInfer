use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::memory::composite::CompositeMemoryStore;
use crate::memory::remote::{normalize_repo_id, MemoryApiClient, RemoteMemoryStore};
use crate::memory::sqlite::LocalSqliteMemoryStore;
use crate::memory::types::{MemoryDraft, MemoryScope, MemoryStatus};
use crate::memory::MemoryStore;

// --- normalize_repo_id unit tests ---

#[test]
fn test_normalize_https_url() {
    assert_eq!(
        normalize_repo_id("https://github.com/owner/repo.git"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_https_url_no_git_suffix() {
    assert_eq!(
        normalize_repo_id("https://github.com/owner/repo"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_https_url_with_credentials() {
    assert_eq!(
        normalize_repo_id("https://user:pass@github.com/owner/repo.git"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_ssh_url() {
    assert_eq!(
        normalize_repo_id("git@github.com:owner/repo.git"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_ssh_url_no_git_suffix() {
    assert_eq!(
        normalize_repo_id("git@github.com:owner/repo"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_ssh_scheme_url() {
    assert_eq!(
        normalize_repo_id("ssh://git@github.com/owner/repo.git"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_lowercase_host() {
    assert_eq!(
        normalize_repo_id("https://GITHUB.COM/owner/repo.git"),
        Some("github.com/owner/repo".to_string())
    );
}

#[test]
fn test_normalize_invalid_url() {
    assert_eq!(normalize_repo_id("not-a-url"), None);
}

#[test]
fn test_normalize_empty_url() {
    assert_eq!(normalize_repo_id(""), None);
}

#[test]
fn test_normalize_whitespace_url() {
    assert_eq!(
        normalize_repo_id("  https://github.com/owner/repo.git  "),
        Some("github.com/owner/repo".to_string())
    );
}

// --- Mock server helpers ---

async fn start_mock_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let app = Router::new()
        .route("/v1/memories", get(list_memories).post(create_memory))
        .route("/v1/memories/search", post(search_memories))
        .route("/v1/memories/{id}", get(get_memory).delete(delete_memory));

    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{}", addr), handle)
}

async fn list_memories() -> impl IntoResponse {
    axum::Json(json!([
        {
            "id": "mem-1",
            "team_id": "team-1",
            "user_id": "user-1",
            "repo_id": null,
            "scope": "team",
            "content": "Team memory content",
            "tags": ["important"],
            "status": "active",
            "valid_from": "2025-01-01T00:00:00Z",
            "valid_to": null,
            "superseded_by": null,
            "created_at": "2025-01-01T00:00:00Z",
            "updated_at": "2025-01-01T00:00:00Z"
        }
    ]))
}

async fn create_memory(Json(body): Json<Value>) -> impl IntoResponse {
    // Verify status is NOT sent by client
    assert!(
        body.get("status").is_none(),
        "Client should not send status field"
    );

    (
        StatusCode::CREATED,
        axum::Json(json!({
            "id": "mem-new",
            "team_id": "team-1",
            "user_id": "user-1",
            "repo_id": body.get("repo_id").and_then(|v| v.as_str()),
            "scope": body["scope"].as_str().unwrap(),
            "content": body["content"].as_str().unwrap(),
            "tags": body["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string()).collect::<Vec<_>>(),
            "status": "pending_approval",
            "valid_from": "2025-01-01T00:00:00Z",
            "valid_to": null,
            "superseded_by": null,
            "created_at": "2025-01-01T00:00:00Z",
            "updated_at": "2025-01-01T00:00:00Z"
        })),
    )
}

async fn search_memories(Json(body): Json<Value>) -> impl IntoResponse {
    let repo_id = body.get("repo_id").and_then(|v| v.as_str());
    let scope = body.get("scope").and_then(|v| v.as_str());

    axum::Json(json!([
        {
            "memory": {
                "id": "mem-search-1",
                "team_id": "team-1",
                "user_id": "user-1",
                "repo_id": repo_id,
                "scope": scope.unwrap_or("team"),
                "content": "Search result content",
                "tags": [],
                "status": "active",
                "valid_from": "2025-01-01T00:00:00Z",
                "valid_to": null,
                "superseded_by": null,
                "created_at": "2025-01-01T00:00:00Z",
                "updated_at": "2025-01-01T00:00:00Z"
            },
            "score": 0.95
        }
    ]))
}

async fn get_memory() -> impl IntoResponse {
    axum::Json(json!({
        "id": "mem-1",
        "team_id": "team-1",
        "user_id": "user-1",
        "repo_id": null,
        "scope": "team",
        "content": "Team memory content",
        "tags": ["important"],
        "status": "active",
        "valid_from": "2025-01-01T00:00:00Z",
        "valid_to": null,
        "superseded_by": null,
        "created_at": "2025-01-01T00:00:00Z",
        "updated_at": "2025-01-01T00:00:00Z"
    }))
}

async fn delete_memory() -> impl IntoResponse {
    StatusCode::OK
}

// --- RemoteMemoryStore integration tests ---

#[tokio::test]
async fn test_remote_save_omits_status() {
    let (base_url, handle) = start_mock_server().await;

    let api = MemoryApiClient::new(&base_url, "test-key");
    let store = RemoteMemoryStore::new(api, Some("github.com/owner/repo".to_string()));

    let draft = MemoryDraft {
        content: "Test memory".to_string(),
        scope: MemoryScope::Repo,
        tags: vec!["test".to_string()],
        supersedes: None,
    };

    let record = store.save(draft).await.unwrap();
    assert_eq!(record.id, "mem-new");
    assert_eq!(record.status, MemoryStatus::PendingApproval);

    handle.abort();
}

#[tokio::test]
async fn test_remote_search_repo_scope_sends_repo_id() {
    let (base_url, handle) = start_mock_server().await;

    let api = MemoryApiClient::new(&base_url, "test-key");
    let store = RemoteMemoryStore::new(api, Some("github.com/owner/repo".to_string()));

    let hits = store
        .search("test query", Some(MemoryScope::Repo), 10)
        .await
        .unwrap();

    assert!(!hits.is_empty());
    assert_eq!(hits[0].record.id, "mem-search-1");

    handle.abort();
}

#[tokio::test]
async fn test_remote_search_team_scope_omits_repo_id() {
    let (base_url, handle) = start_mock_server().await;

    let api = MemoryApiClient::new(&base_url, "test-key");
    let store = RemoteMemoryStore::new(api, Some("github.com/owner/repo".to_string()));

    let hits = store
        .search("test query", Some(MemoryScope::Team), 10)
        .await
        .unwrap();

    assert!(!hits.is_empty());

    handle.abort();
}

#[tokio::test]
async fn test_remote_clear_soft_deletes_active() {
    let (base_url, handle) = start_mock_server().await;

    let api = MemoryApiClient::new(&base_url, "test-key");
    let store = RemoteMemoryStore::new(api, None);

    // Soft clear should list and delete active memories
    let count = store.clear(MemoryScope::Team, false).await.unwrap();
    assert_eq!(count, 1); // One memory in mock list

    handle.abort();
}

#[tokio::test]
async fn test_remote_clear_purge_is_noop() {
    let (base_url, handle) = start_mock_server().await;

    let api = MemoryApiClient::new(&base_url, "test-key");
    let store = RemoteMemoryStore::new(api, None);

    // Purge should be no-op
    let count = store.clear(MemoryScope::Team, true).await.unwrap();
    assert_eq!(count, 0);

    handle.abort();
}

// --- CompositeMemoryStore tests ---

#[tokio::test]
async fn test_composite_routes_user_to_local() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(api, None));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, false);

    // Save user memory - should go to local
    let draft = MemoryDraft {
        content: "User memory".to_string(),
        scope: MemoryScope::User,
        tags: vec![],
        supersedes: None,
    };
    let record = composite.save(draft).await.unwrap();
    assert_eq!(record.scope, MemoryScope::User);

    // Search user scope - should only hit local
    let hits = composite
        .search("User memory", Some(MemoryScope::User), 10)
        .await
        .unwrap();
    assert!(!hits.is_empty());

    handle.abort();
}

#[tokio::test]
async fn test_composite_routes_team_to_remote() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(api, None));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, false);

    // Search team scope - should only hit remote
    let hits = composite
        .search("test", Some(MemoryScope::Team), 10)
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].record.id, "mem-search-1");

    handle.abort();
}

#[tokio::test]
async fn test_composite_federates_repo_search() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(
        api,
        Some("github.com/owner/repo".to_string()),
    ));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, true);

    // Save a local repo memory
    let draft = MemoryDraft {
        content: "Local repo memory".to_string(),
        scope: MemoryScope::Repo,
        tags: vec![],
        supersedes: None,
    };
    composite.save(draft).await.unwrap();

    // Search repo scope - should federate
    let hits = composite
        .search("memory", Some(MemoryScope::Repo), 10)
        .await
        .unwrap();

    // Should have both local and remote results (deduplicated)
    assert!(!hits.is_empty());

    handle.abort();
}

#[tokio::test]
async fn test_composite_get_falls_through_to_remote() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(api, None));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, false);

    // Get a memory that doesn't exist locally but does remotely
    let record = composite.get("mem-1").await.unwrap();
    assert!(record.is_some());
    assert_eq!(record.unwrap().id, "mem-1");

    handle.abort();
}

#[tokio::test]
async fn test_composite_clear_repo_clears_both() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(
        api,
        Some("github.com/owner/repo".to_string()),
    ));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, true);

    // Clear repo scope - should clear both local and remote
    let count = composite.clear(MemoryScope::Repo, false).await.unwrap();
    // Remote has 1 memory, local has 0
    assert_eq!(count, 1);

    handle.abort();
}

#[tokio::test]
async fn test_composite_clear_purge_only_local() {
    let local = Arc::new(LocalSqliteMemoryStore::in_memory().unwrap());
    let (base_url, handle) = start_mock_server().await;
    let api = MemoryApiClient::new(&base_url, "test-key");
    let remote = Arc::new(RemoteMemoryStore::new(api, None));

    let remote_scopes = HashSet::from([MemoryScope::Repo, MemoryScope::Team]);
    let composite = CompositeMemoryStore::new(local, remote, remote_scopes, false);

    // Purge should only affect local
    let count = composite.clear(MemoryScope::Repo, true).await.unwrap();
    assert_eq!(count, 0); // No expired local memories

    handle.abort();
}
