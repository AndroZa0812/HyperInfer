use super::sqlite::{default_memory_db_path, LocalSqliteMemoryStore};
use tempfile::TempDir;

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
