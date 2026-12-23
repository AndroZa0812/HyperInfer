use super::MemoryError;
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Default path for the local memory database: `<workspace>/.hypercode/memory.db`.
pub fn default_memory_db_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".hypercode").join("memory.db")
}

/// Local SQLite-backed memory store with WAL, FTS5, and temporal validity.
#[derive(Clone)]
pub struct LocalSqliteMemoryStore {
    // Consumed by the MemoryStore implementation in the next task.
    #[allow(dead_code)]
    conn: Arc<Mutex<Connection>>,
    #[allow(dead_code)]
    path: Option<PathBuf>,
}

impl LocalSqliteMemoryStore {
    /// Open a memory store at the given path, creating the directory and file
    /// with restrictive permissions (0700 dir, 0600 file on Unix).
    pub fn open(path: &Path) -> Result<Self, MemoryError> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent).map_err(MemoryError::Io)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                }
            }
        }
        let conn = Connection::open(path).map_err(MemoryError::Sqlite)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Self::configure_and_init(conn, Some(path.to_path_buf()))
    }

    /// Open the default memory store at `<workspace>/.hypercode/memory.db`.
    pub fn open_default(workspace_root: &Path) -> Result<Self, MemoryError> {
        Self::open(&default_memory_db_path(workspace_root))
    }

    /// Open an in-memory store (useful for tests).
    pub fn in_memory() -> Result<Self, MemoryError> {
        let conn = Connection::open_in_memory().map_err(MemoryError::Sqlite)?;
        Self::configure_and_init(conn, None)
    }

    /// Apply PRAGMAs and create the schema.
    fn configure_and_init(conn: Connection, path: Option<PathBuf>) -> Result<Self, MemoryError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )
        .map_err(MemoryError::Sqlite)?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memories (
                id            TEXT PRIMARY KEY,
                scope         TEXT NOT NULL CHECK (scope IN ('user','repo','team')),
                content       TEXT NOT NULL,
                tags          TEXT NOT NULL DEFAULT '[]',
                source        TEXT NOT NULL DEFAULT 'local',
                repo_id       TEXT,
                status        TEXT NOT NULL DEFAULT 'active',
                embedding     BLOB,
                embedding_model TEXT,
                embedding_dim INTEGER,
                embedded_at   TEXT,
                valid_from    TEXT NOT NULL,
                valid_to      TEXT,
                superseded_by TEXT,
                created_at    TEXT NOT NULL,
                updated_at    TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memories_scope_valid ON memories(scope, valid_to);
            CREATE INDEX IF NOT EXISTS idx_memories_repo ON memories(repo_id);
            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                content, tags, content='memories', content_rowid='rowid'
            );
            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, content, tags) VALUES (new.rowid, new.content, new.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content, tags) VALUES('delete', old.rowid, old.content, old.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE OF content, tags ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content, tags) VALUES('delete', old.rowid, old.content, old.tags);
                INSERT INTO memories_fts(rowid, content, tags) VALUES (new.rowid, new.content, new.tags);
            END;",
        )
        .map_err(MemoryError::Sqlite)?;

        conn.execute("PRAGMA user_version = 1", [])
            .map_err(MemoryError::Sqlite)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path,
        })
    }

    /// Test-only accessor to the underlying connection.
    #[cfg(test)]
    pub(crate) fn conn_for_tests(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("connection lock poisoned")
    }
}
