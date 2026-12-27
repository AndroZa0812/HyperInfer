use super::{
    embed::{cosine_similarity, decode_embedding, encode_embedding, Embedder},
    MemoryDraft, MemoryError, MemoryHit, MemoryRecord, MemoryScope, MemorySource, MemoryStats,
    MemoryStatus, MemoryStore, ScopeStats,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Default path for the local memory database: `<workspace>/.hypercode/memory.db`.
pub fn default_memory_db_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".hypercode").join("memory.db")
}

/// Local SQLite-backed memory store with WAL, FTS5, and temporal validity.
#[derive(Clone)]
pub struct LocalSqliteMemoryStore {
    conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
    embedder: Option<Arc<dyn Embedder>>,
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

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(MemoryError::Sqlite)?;
        if version < 1 {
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
        }

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path,
            embedder: None,
        })
    }

    /// Attach an embedder for hybrid BM25+vector search.
    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// Test-only accessor to the underlying connection.
    #[cfg(test)]
    pub(crate) fn conn_for_tests(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("connection lock poisoned")
    }
}

#[async_trait]
impl MemoryStore for LocalSqliteMemoryStore {
    async fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError> {
        // Always run FTS5 BM25 search first.
        let match_query = match build_fts_match_query(query) {
            Some(q) => q,
            None => return Ok(vec![]),
        };

        let conn = self.conn.clone();
        let scope_str = scope.map(|s| s.as_str().to_string());
        let embedder = self.embedder.clone();

        // Fetch more FTS candidates than the limit to allow RRF fusion.
        let fts_limit = limit.max(20);

        let fts_result: Result<Vec<MemoryHit>, MemoryError> =
            tokio::task::spawn_blocking(move || {
                let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;

                let mut sql =
                    "SELECT m.id, m.scope, m.content, m.tags, m.source, m.repo_id, m.status, \
                 m.embedding, m.embedding_model, m.embedding_dim, m.embedded_at, \
                 m.valid_from, m.valid_to, m.superseded_by, m.created_at, m.updated_at, \
                 snippet(memories_fts, 0, '[', ']', '…', 12), -bm25(memories_fts)
                 FROM memories m
                 JOIN memories_fts ON m.rowid = memories_fts.rowid
                 WHERE memories_fts MATCH ?
                   AND m.valid_to IS NULL
                   AND m.status = 'active'"
                        .to_string();
                let mut values: Vec<rusqlite::types::Value> = vec![match_query.into()];

                if let Some(scope) = scope_str {
                    sql.push_str(" AND m.scope = ?");
                    values.push(scope.into());
                }

                sql.push_str(" ORDER BY bm25(memories_fts) LIMIT ?");
                values.push((fts_limit as i64).into());

                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
                let mut hits = Vec::new();

                while let Some(row) = rows.next()? {
                    let record = row_to_record(row)?;
                    let snippet: Option<String> = row.get(16)?;
                    let score: f64 = row.get(17)?;
                    hits.push(MemoryHit {
                        record,
                        score,
                        snippet,
                    });
                }

                Ok(hits)
            })
            .await
            .map_err(join_error)?;

        let fts_hits = fts_result?;
        let fts_ids: Vec<String> = fts_hits.iter().map(|h| h.record.id.clone()).collect();

        // If no embedder, return FTS results directly.
        if embedder.is_none() {
            return Ok(fts_hits.into_iter().take(limit).collect());
        }

        let emb = embedder.unwrap();
        let model_name = emb.model_name().to_string();

        // Try vector search; on failure, degrade to FTS-only.
        let qvec = match emb.embed_query(query).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "vector search failed, falling back to FTS");
                return Ok(fts_hits.into_iter().take(limit).collect());
            }
        };

        // Fetch all active memories with embeddings for vector scoring.
        let conn = self.conn.clone();
        let scope_str = scope.map(|s| s.as_str().to_string());
        let vec_scores: Result<Vec<(String, f32)>, MemoryError> =
            tokio::task::spawn_blocking(move || {
                let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;

                let mut sql = "SELECT m.id, m.embedding FROM memories m \
                 WHERE m.embedding IS NOT NULL \
                   AND m.embedding_model = ? \
                   AND m.embedding_dim = ? \
                   AND m.valid_to IS NULL \
                   AND m.status = 'active'"
                    .to_string();
                let mut values: Vec<rusqlite::types::Value> =
                    vec![model_name.into(), (qvec.len() as i64).into()];

                if let Some(scope) = scope_str {
                    sql.push_str(" AND m.scope = ?");
                    values.push(scope.into());
                }

                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(values))?;

                let mut scores: Vec<(String, f32)> = Vec::new();
                while let Some(row) = rows.next()? {
                    let id: String = row.get(0)?;
                    let emb_bytes: Option<Vec<u8>> = row.get(1)?;
                    if let Some(bytes) = emb_bytes {
                        if let Some(doc_vec) = decode_embedding(&bytes) {
                            if doc_vec.len() != qvec.len() {
                                continue;
                            }
                            let sim = cosine_similarity(&qvec, &doc_vec);
                            scores.push((id, sim));
                        }
                    }
                }

                // Sort by similarity descending.
                scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                Ok(scores)
            })
            .await
            .map_err(join_error)?;

        let vec_scores = match vec_scores {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "vector scoring failed, falling back to FTS");
                return Ok(fts_hits.into_iter().take(limit).collect());
            }
        };

        let vec_ids: Vec<String> = vec_scores.iter().map(|(id, _)| id.clone()).collect();

        // Fuse BM25 and vector rankings using RRF.
        let fused = crate::memory::rrf::reciprocal_rank_fusion(&fts_ids, &vec_ids);

        // Build a map of id -> hit for efficient lookup.
        let mut hit_map = std::collections::HashMap::new();
        for hit in fts_hits {
            hit_map.insert(hit.record.id.clone(), hit);
        }

        // For vector-only hits not in FTS results, fetch the records.
        let mut final_hits = Vec::new();
        for (id, score) in fused.into_iter().take(limit) {
            if let Some(mut hit) = hit_map.remove(&id) {
                hit.score = score;
                final_hits.push(hit);
            } else {
                // Fetch the record for vector-only hits.
                let conn = self.conn.clone();
                let id_clone = id.clone();
                let record = tokio::task::spawn_blocking(move || {
                    let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
                    fetch_one(&conn, &id_clone)
                })
                .await
                .map_err(join_error)?;

                if let Ok(Some(record)) = record {
                    final_hits.push(MemoryHit {
                        record,
                        score,
                        snippet: None,
                    });
                }
            }
        }

        Ok(final_hits)
    }

    async fn save(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError> {
        if draft.content.trim().is_empty() {
            return Err(MemoryError::InvalidContent(
                "content must not be empty".to_string(),
            ));
        }
        if draft.content.len() > MAX_CONTENT_BYTES {
            return Err(MemoryError::InvalidContent(format!(
                "content exceeds the {MAX_CONTENT_BYTES} byte limit"
            )));
        }

        let conn = self.conn.clone();
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let tags = serde_json::to_string(&draft.tags)?;
        let content = draft.content.clone();
        let embedder = self.embedder.clone();

        // Save the row first so a failing embedder never blocks the save.
        let id_for_save = id.clone();
        let content_for_save = content.clone();
        let now_for_save = now.clone();
        let tags_for_save = tags.clone();
        let scope_for_save = draft.scope;
        let supersedes_for_save = draft.supersedes.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

            if let Some(old_id) = supersedes_for_save.as_deref() {
                let current = tx
                    .query_row(
                        "SELECT 1 FROM memories WHERE id = ? AND valid_to IS NULL AND status = 'active'",
                        [old_id],
                        |_| Ok(()),
                    )
                    .optional()?;
                if current.is_none() {
                    return Err(MemoryError::NotFound(format!(
                        "memory {old_id} not found or not current"
                    )));
                }
            }

            tx.execute(
                "INSERT INTO memories (id, scope, content, tags, source, status, valid_from, created_at, updated_at)
                 VALUES (?, ?, ?, ?, 'local', 'active', ?, ?, ?)",
                (
                    &id_for_save,
                    scope_for_save.as_str(),
                    &content_for_save,
                    &tags_for_save,
                    &now_for_save,
                    &now_for_save,
                    &now_for_save,
                ),
            )?;

            if let Some(old_id) = supersedes_for_save.as_deref() {
                tx.execute(
                    "UPDATE memories SET valid_to = ?, superseded_by = ?, updated_at = ? WHERE id = ?",
                    (&now_for_save, &id_for_save, &now_for_save, old_id),
                )?;
            }

            tx.commit()?;
            Ok(())
        })
        .await
        .map_err(join_error)??;

        // Embed asynchronously after the row is persisted.
        if let Some(emb) = embedder {
            let model_name = emb.model_name().to_string();
            let emb_clone = emb.clone();
            let id_for_embed = id.clone();
            let content_for_embed = content.clone();
            let conn_for_embed = self.conn.clone();
            tokio::spawn(async move {
                match emb_clone.embed_document(&content_for_embed).await {
                    Ok(vec) => {
                        let encoded = encode_embedding(&vec);
                        let dim = vec.len() as i64;
                        let now_embed = Utc::now().to_rfc3339();
                        let id_for_warn = id_for_embed.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Ok(conn) = conn_for_embed.lock() {
                                if let Err(e) = conn.execute(
                                    "UPDATE memories SET embedding = ?, embedding_model = ?, embedding_dim = ?, embedded_at = ?, updated_at = ? WHERE id = ?",
                                    (encoded, model_name, dim, now_embed.clone(), now_embed, id_for_embed),
                                ) {
                                    tracing::warn!(error = %e, id = %id_for_warn, "failed to store embedding");
                                }
                            }
                        })
                        .await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, id = %id_for_embed, "embedding failed during save");
                    }
                }
            });
        }

        // Return the saved record.
        let conn = self.conn.clone();
        let id_for_fetch = id.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            fetch_one(&conn, &id_for_fetch)
        })
        .await
        .map_err(join_error)??
        .ok_or_else(|| MemoryError::NotFound(id))
    }

    async fn list(
        &self,
        scope: Option<MemoryScope>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let conn = self.conn.clone();
        let scope = scope.map(|s| s.as_str().to_string());

        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            let mut sql = format!("SELECT {SELECT_COLUMNS} FROM memories WHERE 1 = 1");
            let mut values: Vec<rusqlite::types::Value> = Vec::new();
            if !include_expired {
                sql.push_str(" AND valid_to IS NULL AND status = 'active'");
            }
            if let Some(scope) = scope {
                sql.push_str(" AND scope = ?");
                values.push(scope.into());
            }
            sql.push_str(" ORDER BY updated_at DESC LIMIT ?");
            values.push((limit as i64).into());

            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
            let mut records = Vec::new();
            while let Some(row) = rows.next()? {
                records.push(row_to_record(row)?);
            }
            Ok(records)
        })
        .await
        .map_err(join_error)?
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        let conn = self.conn.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            fetch_one(&conn, &id)
        })
        .await
        .map_err(join_error)?
    }

    async fn clear(&self, scope: MemoryScope, purge_history: bool) -> Result<usize, MemoryError> {
        let conn = self.conn.clone();
        let scope = scope.as_str().to_string();

        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            let now = Utc::now().to_rfc3339();

            if purge_history {
                let result = conn.execute(
                    "DELETE FROM memories WHERE scope = ? AND (valid_to IS NOT NULL OR status = 'expired')",
                    [&scope],
                )?;
                Ok(result)
            } else {
                let result = conn.execute(
                    "UPDATE memories SET valid_to = ?, status = 'expired', updated_at = ? WHERE scope = ? AND valid_to IS NULL AND status = 'active'",
                    (&now, &now, &scope),
                )?;
                Ok(result)
            }
        })
        .await
        .map_err(join_error)?
    }

    async fn stats(&self) -> Result<MemoryStats, MemoryError> {
        let conn = self.conn.clone();
        let path = self.path.clone();

        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;

            let mut per_scope = std::collections::BTreeMap::new();
            for scope in [MemoryScope::User, MemoryScope::Repo, MemoryScope::Team] {
                let current: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM memories WHERE scope = ? AND valid_to IS NULL AND status = 'active'",
                        [scope.as_str()],
                        |r| r.get(0),
                    )?;
                let expired: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM memories WHERE scope = ? AND (valid_to IS NOT NULL OR status = 'expired')",
                        [scope.as_str()],
                        |r| r.get(0),
                    )?;
                let pending: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM memories WHERE scope = ? AND status = 'pending_approval'",
                        [scope.as_str()],
                        |r| r.get(0),
                    )?;
                per_scope.insert(
                    scope,
                    ScopeStats {
                        current: current as usize,
                        expired: expired as usize,
                        pending: pending as usize,
                    },
                );
            }

            let embedded: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM memories WHERE embedding IS NOT NULL",
                    [],
                    |r| r.get(0),
                )?;

            let db_size_bytes = match &path {
                Some(p) => fs::metadata(p)
                    .map(|m| m.len())
                    .unwrap_or(0),
                None => {
                    let page_count: i64 = conn
                        .query_row("PRAGMA page_count", [], |r| r.get(0))?;
                    let page_size: i64 = conn
                        .query_row("PRAGMA page_size", [], |r| r.get(0))?;
                    (page_count * page_size) as u64
                }
            };

            Ok(MemoryStats {
                per_scope,
                embedded: embedded as usize,
                db_size_bytes,
                last_embedding_error: None,
            })
        })
        .await
        .map_err(join_error)?
    }

    async fn reindex(&self) -> Result<(usize, usize), MemoryError> {
        let embedder = match &self.embedder {
            Some(e) => e.clone(),
            None => return Ok((0, 0)),
        };

        let model_name = embedder.model_name().to_string();
        let expected_dim = embedder.dimensions().map(|d| d as i64);
        let conn = self.conn.clone();

        // Find rows that need reindexing.
        let model_name_for_query = model_name.clone();
        let rows_to_reindex = tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
            let mut result = Vec::new();
            if let Some(dim) = expected_dim {
                let mut stmt = conn.prepare(
                    "SELECT id, content FROM memories \
                     WHERE valid_to IS NULL AND status = 'active' \
                       AND (embedding IS NULL OR embedding_model != ? OR embedding_dim IS NULL OR embedding_dim != ?)",
                )?;
                let mut rows = stmt.query((model_name_for_query, dim))?;
                while let Some(row) = rows.next()? {
                    result.push((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, content FROM memories \
                     WHERE valid_to IS NULL AND status = 'active' \
                       AND (embedding IS NULL OR embedding_model != ?)",
                )?;
                let mut rows = stmt.query([model_name_for_query])?;
                while let Some(row) = rows.next()? {
                    result.push((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
                }
            }
            Ok(result)
        })
        .await
        .map_err(join_error)?;

        let rows_to_reindex = match rows_to_reindex {
            Ok(r) => r,
            Err(e) => return Err(e),
        };

        if rows_to_reindex.is_empty() {
            return Ok((0, 0));
        }

        // Embed in batches of 100.
        let mut reindexed = 0;
        let mut failed = 0;
        let batch_size = 100;

        for chunk in rows_to_reindex.chunks(batch_size) {
            let texts: Vec<String> = chunk.iter().map(|(_, c)| c.clone()).collect();
            let ids: Vec<String> = chunk.iter().map(|(id, _)| id.clone()).collect();

            match embedder.embed_batch(&texts).await {
                Ok(embeddings) => {
                    let conn = self.conn.clone();
                    let model_name = model_name.clone();
                    let ids = ids.clone();
                    let embeddings = embeddings.clone();
                    let update_result: Result<(), MemoryError> = tokio::task::spawn_blocking(move || {
                        let mut conn = conn.lock().map_err(|_| MemoryError::LockPoisoned)?;
                        let tx = conn.transaction()?;
                        let now = Utc::now().to_rfc3339();
                        for (i, id) in ids.iter().enumerate() {
                            let encoded = encode_embedding(&embeddings[i]);
                            let dim = embeddings[i].len() as i64;
                            tx.execute(
                                "UPDATE memories SET embedding = ?, embedding_model = ?, embedding_dim = ?, embedded_at = ?, updated_at = ? WHERE id = ?",
                                (encoded, model_name.clone(), dim, now.clone(), now.clone(), id),
                            )?;
                        }
                        tx.commit()?;
                        Ok(())
                    })
                    .await
                    .map_err(join_error)?;
                    if let Err(e) = update_result {
                        tracing::warn!(error = %e, "reindex batch update failed");
                        failed += chunk.len();
                    } else {
                        reindexed += chunk.len();
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reindex batch embedding failed");
                    failed += chunk.len();
                }
            }
        }

        Ok((reindexed, failed))
    }
}

const MAX_CONTENT_BYTES: usize = 32 * 1024;

const SELECT_COLUMNS: &str = "id, scope, content, tags, source, repo_id, status, \
     embedding, embedding_model, embedding_dim, embedded_at, valid_from, valid_to, \
     superseded_by, created_at, updated_at";

fn join_error(err: tokio::task::JoinError) -> MemoryError {
    MemoryError::Io(std::io::Error::other(format!("memory task failed: {err}")))
}

/// Build an FTS5 MATCH query from raw user input.
///
/// Splits on whitespace, strips FTS operator characters from each token,
/// wraps surviving tokens in double quotes, joins with ` OR `, and appends
/// a wildcard `*` to the last token. Returns `None` if no tokens survive.
pub fn build_fts_match_query(raw: &str) -> Option<String> {
    let mut tokens = Vec::new();
    for token in raw.split_whitespace() {
        let cleaned: String = token
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
            .collect();
        if !cleaned.is_empty() {
            tokens.push(cleaned);
        }
    }
    if tokens.is_empty() {
        return None;
    }
    let quoted: Vec<String> = tokens.iter().map(|t| format!("\"{t}\"")).collect();
    let joined = quoted.join(" OR ");
    Some(format!("{joined}*"))
}

fn fetch_one(conn: &Connection, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_COLUMNS} FROM memories WHERE id = ?"
    ))?;
    let mut rows = stmt.query([id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_record(row)?)),
        None => Ok(None),
    }
}

fn row_to_record(row: &Row<'_>) -> Result<MemoryRecord, MemoryError> {
    let id: String = row.get(0)?;
    let scope = MemoryScope::parse_str(&row.get::<_, String>(1)?)?;
    let content: String = row.get(2)?;
    let tags: Vec<String> = serde_json::from_str(&row.get::<_, String>(3)?)?;
    let source = match row.get::<_, String>(4)?.as_str() {
        "remote" => MemorySource::Remote,
        _ => MemorySource::Local,
    };
    let repo_id: Option<String> = row.get(5)?;
    let status = MemoryStatus::parse_str(&row.get::<_, String>(6)?)?;
    let has_embedding = row.get::<_, Option<Vec<u8>>>(7)?.is_some();
    let embedding_model: Option<String> = row.get(8)?;
    let embedding_dim: Option<u32> = row.get::<_, Option<i64>>(9)?.map(|d| d as u32);

    fn timestamp(raw: &str) -> Result<DateTime<Utc>, MemoryError> {
        DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| MemoryError::InvalidContent(format!("invalid timestamp {raw:?}: {e}")))
    }

    let valid_from = timestamp(&row.get::<_, String>(11)?)?;
    let valid_to = row
        .get::<_, Option<String>>(12)?
        .map(|raw| timestamp(&raw))
        .transpose()?;
    let superseded_by: Option<String> = row.get(13)?;
    let created_at = timestamp(&row.get::<_, String>(14)?)?;
    let updated_at = timestamp(&row.get::<_, String>(15)?)?;

    Ok(MemoryRecord {
        id,
        scope,
        content,
        tags,
        source,
        repo_id,
        status,
        embedding_model,
        embedding_dim,
        has_embedding,
        valid_from,
        valid_to,
        superseded_by,
        created_at,
        updated_at,
    })
}
