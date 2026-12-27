use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use tracing::warn;

use super::rrf::reciprocal_rank_fusion;
use super::types::{MemoryDraft, MemoryError, MemoryHit, MemoryRecord, MemoryScope, MemoryStats};
use super::MemoryStore;

/// Composite memory store that routes operations between local and remote stores
/// based on scope, and federates search results using Reciprocal Rank Fusion.
pub struct CompositeMemoryStore {
    local: Arc<dyn MemoryStore>,
    remote: Arc<dyn MemoryStore>,
    remote_scopes: HashSet<MemoryScope>,
    has_repo_id: bool,
}

impl CompositeMemoryStore {
    pub fn new(
        local: Arc<dyn MemoryStore>,
        remote: Arc<dyn MemoryStore>,
        remote_scopes: HashSet<MemoryScope>,
        has_repo_id: bool,
    ) -> Self {
        Self {
            local,
            remote,
            remote_scopes,
            has_repo_id,
        }
    }

    fn should_use_remote(&self, scope: MemoryScope) -> bool {
        if !self.remote_scopes.contains(&scope) {
            return false;
        }
        if scope == MemoryScope::Repo && !self.has_repo_id {
            return false;
        }
        true
    }

    async fn federated_search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError> {
        let local_fut = self.local.search(query, scope, limit);
        let remote_fut = self.remote.search(query, scope, limit);

        let (local_result, remote_result) = tokio::join!(local_fut, remote_fut);

        let local_hits = match local_result {
            Ok(hits) => hits,
            Err(e) => {
                warn!("Local search failed: {}", e);
                vec![]
            }
        };

        let remote_hits = match remote_result {
            Ok(hits) => hits,
            Err(e) => {
                warn!("Remote search failed: {}", e);
                vec![]
            }
        };

        // If only one side has results, return those directly
        if local_hits.is_empty() {
            return Ok(remote_hits);
        }
        if remote_hits.is_empty() {
            return Ok(local_hits);
        }

        // Fuse results using RRF
        let local_ids: Vec<String> = local_hits.iter().map(|h| h.record.id.clone()).collect();
        let remote_ids: Vec<String> = remote_hits.iter().map(|h| h.record.id.clone()).collect();

        let fused = reciprocal_rank_fusion(&local_ids, &remote_ids);

        // Build lookup maps
        let local_map: HashMap<&str, &MemoryHit> = local_hits
            .iter()
            .map(|h| (h.record.id.as_str(), h))
            .collect();
        let remote_map: HashMap<&str, &MemoryHit> = remote_hits
            .iter()
            .map(|h| (h.record.id.as_str(), h))
            .collect();

        // Deduplicate: prefer remote hit if both exist
        let mut results: Vec<MemoryHit> = Vec::new();
        for (id, score) in fused {
            if let Some(hit) = remote_map.get(id.as_str()) {
                let mut h = (*hit).clone();
                h.score = score;
                results.push(h);
            } else if let Some(hit) = local_map.get(id.as_str()) {
                let mut h = (*hit).clone();
                h.score = score;
                results.push(h);
            }
        }

        results.truncate(limit);
        Ok(results)
    }

    async fn federated_list(
        &self,
        scope: Option<MemoryScope>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let local_fut = self.local.list(scope, include_expired, limit);
        let remote_fut = self.remote.list(scope, include_expired, limit);

        let (local_result, remote_result) = tokio::join!(local_fut, remote_fut);

        let local_records = match local_result {
            Ok(records) => records,
            Err(e) => {
                warn!("Local list failed: {}", e);
                vec![]
            }
        };

        let remote_records = match remote_result {
            Ok(records) => records,
            Err(e) => {
                warn!("Remote list failed: {}", e);
                vec![]
            }
        };

        // Deduplicate by id, preferring remote
        let mut seen = HashSet::new();
        let mut results = Vec::new();

        // Add remote first (preferred)
        for record in remote_records {
            if seen.insert(record.id.clone()) {
                results.push(record);
            }
        }

        // Then local
        for record in local_records {
            if seen.insert(record.id.clone()) {
                results.push(record);
            }
        }

        results.truncate(limit);
        Ok(results)
    }
}

#[async_trait]
impl MemoryStore for CompositeMemoryStore {
    async fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError> {
        match scope {
            Some(MemoryScope::User) => {
                if self.should_use_remote(MemoryScope::User) {
                    self.federated_search(query, scope, limit).await
                } else {
                    self.local.search(query, scope, limit).await
                }
            }
            Some(MemoryScope::Team) => {
                if !self.should_use_remote(MemoryScope::Team) {
                    return self.local.search(query, scope, limit).await;
                }
                match self.remote.search(query, scope, limit).await {
                    Ok(hits) => Ok(hits),
                    Err(e) => {
                        warn!("Remote team search failed: {}", e);
                        Ok(vec![])
                    }
                }
            }
            Some(MemoryScope::Repo) => {
                if !self.should_use_remote(MemoryScope::Repo) {
                    return self.local.search(query, scope, limit).await;
                }
                self.federated_search(query, scope, limit).await
            }
            None => self.federated_search(query, None, limit).await,
        }
    }

    async fn save(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError> {
        if self.should_use_remote(draft.scope) {
            self.remote.save(draft).await
        } else {
            self.local.save(draft).await
        }
    }

    async fn list(
        &self,
        scope: Option<MemoryScope>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        match scope {
            Some(MemoryScope::User) => {
                if self.should_use_remote(MemoryScope::User) {
                    self.federated_list(scope, include_expired, limit).await
                } else {
                    self.local.list(scope, include_expired, limit).await
                }
            }
            Some(MemoryScope::Team) => {
                if !self.should_use_remote(MemoryScope::Team) {
                    return self.local.list(scope, include_expired, limit).await;
                }
                match self.remote.list(scope, include_expired, limit).await {
                    Ok(records) => Ok(records),
                    Err(e) => {
                        warn!("Remote team list failed: {}", e);
                        Ok(vec![])
                    }
                }
            }
            Some(MemoryScope::Repo) => {
                if !self.should_use_remote(MemoryScope::Repo) {
                    return self.local.list(scope, include_expired, limit).await;
                }
                self.federated_list(scope, include_expired, limit).await
            }
            None => self.federated_list(None, include_expired, limit).await,
        }
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        // Try local first
        match self.local.get(id).await {
            Ok(Some(record)) => Ok(Some(record)),
            Ok(None) => {
                // Fall through to remote
                match self.remote.get(id).await {
                    Ok(record) => Ok(record),
                    Err(e) => {
                        warn!("Remote get failed for {}: {}", id, e);
                        Ok(None)
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn clear(&self, scope: MemoryScope, purge_history: bool) -> Result<usize, MemoryError> {
        if purge_history {
            // Only purge local history
            return self.local.clear(scope, true).await;
        }

        match scope {
            MemoryScope::Repo => {
                if !self.should_use_remote(MemoryScope::Repo) {
                    return self.local.clear(scope, false).await;
                }
                // Clear both local and remote and propagate any failure.
                let (local_result, remote_result) = tokio::join!(
                    self.local.clear(scope, false),
                    self.remote.clear(scope, false),
                );
                match (local_result, remote_result) {
                    (Ok(l), Ok(r)) => Ok(l + r),
                    (Ok(l), Err(e)) => Err(MemoryError::Remote(format!(
                        "cleared {l} local repo memories, but remote clear failed: {e}"
                    ))),
                    (Err(e), Ok(r)) => Err(MemoryError::Remote(format!(
                        "cleared {r} remote repo memories, but local clear failed: {e}"
                    ))),
                    (Err(le), Err(re)) => Err(MemoryError::Remote(format!(
                        "local clear failed ({le}); remote clear failed ({re})"
                    ))),
                }
            }
            MemoryScope::Team => {
                if self.should_use_remote(MemoryScope::Team) {
                    self.remote.clear(scope, false).await
                } else {
                    self.local.clear(scope, false).await
                }
            }
            MemoryScope::User => {
                if self.should_use_remote(scope) {
                    self.remote.clear(scope, false).await
                } else {
                    self.local.clear(scope, false).await
                }
            }
        }
    }

    async fn stats(&self) -> Result<MemoryStats, MemoryError> {
        let local_stats = self.local.stats().await;
        let remote_stats = self.remote.stats().await;

        let local = match local_stats {
            Ok(s) => s,
            Err(e) => {
                warn!("Local stats failed: {}", e);
                MemoryStats {
                    per_scope: std::collections::BTreeMap::new(),
                    embedded: 0,
                    db_size_bytes: 0,
                    last_embedding_error: None,
                }
            }
        };

        let remote = match remote_stats {
            Ok(s) => s,
            Err(e) => {
                warn!("Remote stats failed: {}", e);
                MemoryStats {
                    per_scope: std::collections::BTreeMap::new(),
                    embedded: 0,
                    db_size_bytes: 0,
                    last_embedding_error: None,
                }
            }
        };

        // Merge stats
        let mut per_scope = local.per_scope;
        for (scope, remote_scope_stats) in remote.per_scope {
            match per_scope.get_mut(&scope) {
                Some(local_scope_stats) => {
                    local_scope_stats.current += remote_scope_stats.current;
                    local_scope_stats.expired += remote_scope_stats.expired;
                    local_scope_stats.pending += remote_scope_stats.pending;
                }
                None => {
                    per_scope.insert(scope, remote_scope_stats);
                }
            }
        }

        Ok(MemoryStats {
            per_scope,
            embedded: local.embedded + remote.embedded,
            db_size_bytes: local.db_size_bytes + remote.db_size_bytes,
            last_embedding_error: local.last_embedding_error,
        })
    }

    async fn reindex(&self) -> Result<(usize, usize), MemoryError> {
        self.local.reindex().await
    }
}
