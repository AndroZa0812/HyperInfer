use super::embed::{cosine_similarity, decode_embedding, encode_embedding, Embedder};
use super::sqlite::{build_fts_match_query, default_memory_db_path, LocalSqliteMemoryStore};
use super::{MemoryDraft, MemoryError, MemoryScope, MemoryStatus, MemoryStore};
use async_trait::async_trait;
use std::sync::Arc;
use tempfile::TempDir;

fn draft(content: &str, scope: MemoryScope) -> MemoryDraft {
    MemoryDraft {
        content: content.into(),
        scope,
        tags: vec![],
        supersedes: None,
    }
}

#[test]
fn open_creates_db_with_wal_and_schema() {
    let tmp = TempDir::new().unwrap();
    let store = LocalSqliteMemoryStore::open_default(tmp.path()).unwrap();
    let path = default_memory_db_path(tmp.path());
    assert!(path.exists());
    let conn = store.conn_for_tests();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);
}

#[cfg(unix)]
#[test]
fn open_sets_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let _store = LocalSqliteMemoryStore::open_default(tmp.path()).unwrap();
    let db = default_memory_db_path(tmp.path());
    let dir_mode = std::fs::metadata(db.parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    let file_mode = std::fs::metadata(&db).unwrap().permissions().mode();
    assert_eq!(dir_mode & 0o777, 0o700);
    assert_eq!(file_mode & 0o777, 0o600);
}

#[test]
fn in_memory_store_has_fts5() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let conn = store.conn_for_tests();
    conn.execute_batch("CREATE VIRTUAL TABLE probe USING fts5(x);")
        .unwrap();
}

#[test]
fn open_does_not_downgrade_a_newer_user_version() {
    let tmp = TempDir::new().unwrap();
    let path = default_memory_db_path(tmp.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE sentinel (x INTEGER); PRAGMA user_version = 2;")
            .unwrap();
    }
    let store = LocalSqliteMemoryStore::open(&path).unwrap();
    let conn = store.conn_for_tests();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
}

#[tokio::test]
async fn save_and_get_roundtrip() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let saved = store
        .save(draft("prefers tabs", MemoryScope::User))
        .await
        .unwrap();
    let fetched = store.get(&saved.id).await.unwrap().unwrap();
    assert_eq!(fetched.content, "prefers tabs");
    assert_eq!(fetched.scope, MemoryScope::User);
    assert_eq!(fetched.status, MemoryStatus::Active);
    assert!(fetched.valid_to.is_none());
}

#[tokio::test]
async fn supersede_hides_old_row_from_current_list_but_keeps_history() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let old = store
        .save(draft("build with make", MemoryScope::Repo))
        .await
        .unwrap();
    let mut d = draft("build with cargo", MemoryScope::Repo);
    d.supersedes = Some(old.id.clone());
    let new = store.save(d).await.unwrap();

    let current = store
        .list(Some(MemoryScope::Repo), false, 10)
        .await
        .unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].id, new.id);
    assert_eq!(current[0].superseded_by, None);

    let history = store.list(Some(MemoryScope::Repo), true, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    let old_row = history.iter().find(|m| m.id == old.id).unwrap();
    assert!(old_row.valid_to.is_some());
    assert_eq!(old_row.superseded_by.as_deref(), Some(new.id.as_str()));
}

#[tokio::test]
async fn superseding_a_missing_or_expired_row_errors() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let mut d = draft("x", MemoryScope::Repo);
    d.supersedes = Some("does-not-exist".into());
    assert!(matches!(store.save(d).await, Err(MemoryError::NotFound(_))));
}

#[tokio::test]
async fn save_rejects_empty_and_oversized_content() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    assert!(matches!(
        store.save(draft("   ", MemoryScope::Repo)).await,
        Err(MemoryError::InvalidContent(_))
    ));
    let huge = "x".repeat(32 * 1024 + 1);
    assert!(matches!(
        store.save(draft(&huge, MemoryScope::Repo)).await,
        Err(MemoryError::InvalidContent(_))
    ));
}

#[tokio::test]
async fn search_ranks_fts_matches_and_filters_scope() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    store
        .save(draft("cargo test runs the suite", MemoryScope::Repo))
        .await
        .unwrap();
    store
        .save(draft("cargo build compiles", MemoryScope::Repo))
        .await
        .unwrap();
    store
        .save(draft("cargo test in another scope", MemoryScope::User))
        .await
        .unwrap();

    let hits = store
        .search("cargo test", Some(MemoryScope::Repo), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].record.content, "cargo test runs the suite");
    assert!(hits.iter().all(|h| h.record.scope == MemoryScope::Repo));
    assert!(hits[0].snippet.is_some());
}

#[tokio::test]
async fn search_survives_fts_operators_and_punctuation() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    store
        .save(draft("handles \"quoted\" text", MemoryScope::Repo))
        .await
        .unwrap();
    for q in ["\"", "*", "-", "AND", "(", "NEAR(foo bar)", "quoted"] {
        let _ = store
            .search(q, None, 10)
            .await
            .expect("query must not error");
    }
}

#[tokio::test]
async fn search_excludes_expired_and_pending_rows() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let old = store
        .save(draft("alpha fact", MemoryScope::Repo))
        .await
        .unwrap();
    let mut d = draft("alpha fact v2", MemoryScope::Repo);
    d.supersedes = Some(old.id);
    store.save(d).await.unwrap();
    let hits = store.search("alpha", None, 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].record.content.ends_with("v2"));
}

#[tokio::test]
async fn two_connections_write_concurrently() {
    let tmp = TempDir::new().unwrap();
    let a = LocalSqliteMemoryStore::open_default(tmp.path()).unwrap();
    let b = LocalSqliteMemoryStore::open_default(tmp.path()).unwrap();
    let (ra, rb) = tokio::join!(
        a.save(draft("from a", MemoryScope::Repo)),
        b.save(draft("from b", MemoryScope::Repo)),
    );
    ra.unwrap();
    rb.unwrap();
    let all = a.list(Some(MemoryScope::Repo), false, 10).await.unwrap();
    assert_eq!(all.len(), 2);
}

#[test]
fn match_query_quotes_every_token() {
    assert_eq!(
        build_fts_match_query("cargo test").as_deref(),
        Some("\"cargo\" OR \"test\"*")
    );
    assert_eq!(build_fts_match_query("   "), None);
    assert_eq!(build_fts_match_query("\"*("), None);
}

#[tokio::test]
async fn clear_soft_expires_current_rows() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    store.save(draft("a", MemoryScope::Repo)).await.unwrap();
    store.save(draft("b", MemoryScope::Repo)).await.unwrap();
    store.save(draft("c", MemoryScope::User)).await.unwrap();

    let cleared = store.clear(MemoryScope::Repo, false).await.unwrap();
    assert_eq!(cleared, 2);

    let current = store
        .list(Some(MemoryScope::Repo), false, 10)
        .await
        .unwrap();
    assert!(current.is_empty());

    let history = store.list(Some(MemoryScope::Repo), true, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|m| m.status == MemoryStatus::Expired));

    let user = store
        .list(Some(MemoryScope::User), false, 10)
        .await
        .unwrap();
    assert_eq!(user.len(), 1);
}

#[tokio::test]
async fn clear_purge_removes_expired_history() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let old = store.save(draft("old", MemoryScope::Repo)).await.unwrap();
    let mut d = draft("new", MemoryScope::Repo);
    d.supersedes = Some(old.id);
    store.save(d).await.unwrap();

    let purged = store.clear(MemoryScope::Repo, true).await.unwrap();
    assert_eq!(purged, 1);

    let all = store.list(Some(MemoryScope::Repo), true, 10).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].content, "new");
}

#[tokio::test]
async fn stats_reports_per_scope_counts() {
    let store = LocalSqliteMemoryStore::in_memory().unwrap();
    let old = store.save(draft("old", MemoryScope::Repo)).await.unwrap();
    let mut d = draft("new", MemoryScope::Repo);
    d.supersedes = Some(old.id);
    store.save(d).await.unwrap();
    store
        .save(draft("user pref", MemoryScope::User))
        .await
        .unwrap();

    let s = store.stats().await.unwrap();
    let repo = s.per_scope.get(&MemoryScope::Repo).unwrap();
    assert_eq!(repo.current, 1);
    assert_eq!(repo.expired, 1);
    let user = s.per_scope.get(&MemoryScope::User).unwrap();
    assert_eq!(user.current, 1);
    assert_eq!(s.embedded, 0);
    assert!(s.db_size_bytes > 0);
}

// Mock embedder that returns deterministic vectors based on keywords.
struct MockEmbedder {
    model: String,
    fail: bool,
}

impl MockEmbedder {
    fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            fail: false,
        }
    }

    fn failing(model: &str) -> Self {
        Self {
            model: model.to_string(),
            fail: true,
        }
    }
}

#[async_trait]
impl Embedder for MockEmbedder {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn embed_document(&self, text: &str) -> Result<Vec<f32>, MemoryError> {
        if self.fail {
            return Err(MemoryError::EmbeddingUnavailable);
        }
        // Deterministic 4-dim vector based on keyword presence.
        let mut vec = vec![0.0f32; 4];
        if text.contains("cargo") || text.contains("build") {
            vec[0] = 1.0;
        }
        if text.contains("test") {
            vec[1] = 1.0;
        }
        if text.contains("deploy") || text.contains("release") {
            vec[2] = 1.0;
        }
        if text.contains("docs") || text.contains("readme") {
            vec[3] = 1.0;
        }
        Ok(vec)
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>, MemoryError> {
        self.embed_document(text).await
    }
}

#[tokio::test]
async fn hybrid_search_finds_semantic_match_without_exact_keyword() {
    let store = LocalSqliteMemoryStore::in_memory()
        .unwrap()
        .with_embedder(Arc::new(MockEmbedder::new("mock-embed")));

    // Save a memory about "building" — shares embedding space with "cargo"
    store
        .save(draft(
            "compile the project with the build tool",
            MemoryScope::Repo,
        ))
        .await
        .unwrap();

    // Small delay to let async embedding complete.
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // Search for "cargo" — no exact keyword match, but semantic match via embedding.
    let hits = store
        .search("cargo", Some(MemoryScope::Repo), 10)
        .await
        .unwrap();
    assert!(
        !hits.is_empty(),
        "hybrid search should find semantic match even without exact keyword"
    );
}

#[tokio::test]
async fn failing_embedder_still_saves_and_searches_via_fts() {
    let store = LocalSqliteMemoryStore::in_memory()
        .unwrap()
        .with_embedder(Arc::new(MockEmbedder::failing("mock-embed")));

    // Save should succeed even though embedding fails.
    let saved = store
        .save(draft("important fact about cargo test", MemoryScope::Repo))
        .await
        .unwrap();
    assert_eq!(saved.content, "important fact about cargo test");

    // Search should still work via FTS5.
    let hits = store
        .search("cargo test", Some(MemoryScope::Repo), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record.id, saved.id);
}

#[tokio::test]
async fn reindex_backfills_missing_embeddings() {
    // First, save without an embedder.
    let store_no_embed = LocalSqliteMemoryStore::in_memory().unwrap();
    store_no_embed
        .save(draft("cargo test runs tests", MemoryScope::Repo))
        .await
        .unwrap();
    store_no_embed
        .save(draft("cargo build compiles", MemoryScope::Repo))
        .await
        .unwrap();

    // Verify no embeddings.
    let stats = store_no_embed.stats().await.unwrap();
    assert_eq!(stats.embedded, 0);

    // Now attach an embedder and reindex.
    let store_with_embed = store_no_embed
        .clone()
        .with_embedder(Arc::new(MockEmbedder::new("mock-embed")));
    let (reindexed, failed) = store_with_embed.reindex().await.unwrap();
    assert_eq!(reindexed, 2);
    assert_eq!(failed, 0);

    // Verify embeddings are now present.
    let stats = store_with_embed.stats().await.unwrap();
    assert_eq!(stats.embedded, 2);
}

#[tokio::test]
async fn reindex_with_model_change_reembeds() {
    let store = LocalSqliteMemoryStore::in_memory()
        .unwrap()
        .with_embedder(Arc::new(MockEmbedder::new("model-v1")));

    store
        .save(draft("cargo test", MemoryScope::Repo))
        .await
        .unwrap();

    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // Reindex with a different model name — should re-embed.
    let store_v2 = store
        .clone()
        .with_embedder(Arc::new(MockEmbedder::new("model-v2")));
    let (reindexed, failed) = store_v2.reindex().await.unwrap();
    assert_eq!(reindexed, 1);
    assert_eq!(failed, 0);
}

#[test]
fn encode_decode_embedding_roundtrip() {
    let original = vec![0.1, 0.2, 0.3, -0.5, 1.0];
    let encoded = encode_embedding(&original);
    assert_eq!(encoded.len(), original.len() * 4);
    let decoded = decode_embedding(&encoded).unwrap();
    assert_eq!(decoded, original);
}

#[test]
fn cosine_similarity_math() {
    let a = vec![1.0, 0.0];
    let b = vec![0.0, 1.0];
    assert!((cosine_similarity(&a, &b) - 0.0).abs() < 1e-6);

    let c = vec![1.0, 1.0];
    assert!((cosine_similarity(&a, &c) - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3);

    assert!((cosine_similarity(&a, &a) - 1.0).abs() < 1e-6);
}
