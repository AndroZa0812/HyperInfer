use async_trait::async_trait;

pub mod composite;
pub mod embed;
pub mod remote;
pub mod rrf;
pub mod runtime;
pub mod sqlite;
pub mod tier0;
pub mod types;

pub use sqlite::{default_memory_db_path, LocalSqliteMemoryStore};
pub use types::{
    MemoryDraft, MemoryError, MemoryHit, MemoryRecord, MemoryScope, MemorySource, MemoryStats,
    MemoryStatus, ScopeStats,
};

/// Persistent memory store interface.
#[async_trait]
pub trait MemoryStore: Send + Sync {
    /// Search memories using FTS5 BM25 ranking.
    async fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError>;

    /// Save a new memory, optionally superseding an existing one.
    async fn save(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError>;

    /// List memories, optionally filtered by scope and including expired rows.
    async fn list(
        &self,
        scope: Option<MemoryScope>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError>;

    /// Get a single memory by id.
    async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError>;

    /// Clear memories: soft-expire current rows, or purge already-expired history.
    async fn clear(&self, scope: MemoryScope, purge_history: bool) -> Result<usize, MemoryError>;

    /// Return store statistics.
    async fn stats(&self) -> Result<MemoryStats, MemoryError>;

    /// Reindex memories that are missing embeddings or have stale model versions.
    /// Returns (reindexed_count, failed_count).
    async fn reindex(&self) -> Result<(usize, usize), MemoryError> {
        Ok((0, 0))
    }
}

#[cfg(test)]
mod tests;
