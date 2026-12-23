use super::sqlite::{default_memory_db_path, LocalSqliteMemoryStore};
use super::{MemoryDraft, MemoryError, MemoryScope, MemoryStatus, MemoryStore};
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
