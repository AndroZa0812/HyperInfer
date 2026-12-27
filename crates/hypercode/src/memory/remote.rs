use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::types::{
    MemoryDraft, MemoryError, MemoryHit, MemoryRecord, MemoryScope, MemorySource, MemoryStats,
    MemoryStatus,
};

/// Normalize a git remote URL into a canonical `host/owner/repo` identifier.
///
/// Handles HTTPS (with or without credentials), SSH (`git@host:owner/repo.git`),
/// and `ssh://` URLs. Returns `None` if the URL cannot be parsed.
pub fn normalize_repo_id(remote_url: &str) -> Option<String> {
    let url = remote_url.trim();

    // Try HTTPS first
    if url.starts_with("https://") || url.starts_with("http://") {
        let without_scheme = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))?;
        // Strip credentials if present
        let without_creds = without_scheme.split('@').next_back()?;
        let path = without_creds.split('/').collect::<Vec<_>>();
        if path.len() < 3 {
            return None;
        }
        let host = path[0].to_lowercase();
        let owner = path[1];
        let repo = path[2].strip_suffix(".git").unwrap_or(path[2]);
        return Some(format!("{}/{}/{}", host, owner, repo));
    }

    // SSH shorthand: git@host:owner/repo.git
    if url.starts_with("git@") {
        let without_user = url.strip_prefix("git@")?;
        let parts: Vec<&str> = without_user.split(':').collect();
        if parts.len() != 2 {
            return None;
        }
        let host = parts[0].to_lowercase();
        let path = parts[1].split('/').collect::<Vec<_>>();
        if path.len() < 2 {
            return None;
        }
        let owner = path[0];
        let repo = path[1].strip_suffix(".git").unwrap_or(path[1]);
        return Some(format!("{}/{}/{}", host, owner, repo));
    }

    // ssh:// URL
    if url.starts_with("ssh://") {
        let without_scheme = url.strip_prefix("ssh://")?;
        let without_user = without_scheme.split('@').next_back()?;
        let path = without_user.split('/').collect::<Vec<_>>();
        if path.len() < 3 {
            return None;
        }
        let host = path[0].to_lowercase();
        let owner = path[1];
        let repo = path[2].strip_suffix(".git").unwrap_or(path[2]);
        return Some(format!("{}/{}/{}", host, owner, repo));
    }

    None
}

/// Derive a repo ID from the workspace root by inspecting the git remote.
/// If `override_id` is provided, it takes precedence.
pub fn derive_repo_id(workspace_root: &Path, override_id: Option<&str>) -> Option<String> {
    if let Some(oid) = override_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(oid.to_string());
    }

    // Try to read git remote origin URL
    let output = std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(workspace_root)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    normalize_repo_id(&url)
}

// --- API request/response types ---

#[derive(Debug, Serialize)]
struct CreateMemoryRequest {
    content: String,
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_id: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct SearchMemoriesRequest {
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_id: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    limit: i64,
}

#[derive(Debug, Deserialize)]
struct ApiMemory {
    id: String,
    #[allow(dead_code)]
    team_id: String,
    #[allow(dead_code)]
    user_id: String,
    repo_id: Option<String>,
    scope: String,
    content: String,
    tags: Vec<String>,
    status: String,
    valid_from: String,
    valid_to: Option<String>,
    superseded_by: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct ApiSearchResult {
    memory: ApiMemory,
    score: f64,
}

fn parse_datetime(s: &str) -> DateTime<Utc> {
    DateTime::from_str(s).unwrap_or_else(|_| Utc::now())
}

fn api_memory_to_record(mem: ApiMemory) -> MemoryRecord {
    MemoryRecord {
        id: mem.id,
        scope: MemoryScope::parse_str(&mem.scope).unwrap_or(MemoryScope::Team),
        content: mem.content,
        tags: mem.tags,
        source: MemorySource::Remote,
        repo_id: mem.repo_id,
        status: MemoryStatus::parse_str(&mem.status).unwrap_or(MemoryStatus::Active),
        embedding_model: None,
        embedding_dim: None,
        has_embedding: false,
        valid_from: parse_datetime(&mem.valid_from),
        valid_to: mem.valid_to.as_deref().map(parse_datetime),
        superseded_by: mem.superseded_by,
        created_at: parse_datetime(&mem.created_at),
        updated_at: parse_datetime(&mem.updated_at),
    }
}

/// HTTP client for the HyperInfer memories API.
pub struct MemoryApiClient {
    client: Client,
    base_url: String,
    api_key: String,
}

impl MemoryApiClient {
    pub fn new(base_url: &str, api_key: &str) -> Self {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to build reqwest client");
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
        }
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.api_key)
    }

    pub async fn list(
        &self,
        scope: Option<MemoryScope>,
        repo_id: Option<&str>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let base = format!("{}/v1/memories", self.base_url);
        let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if include_expired {
            params.push(("include_expired", "true".to_string()));
        }
        if let Some(s) = scope {
            params.push(("scope", s.as_str().to_string()));
        }
        if let Some(rid) = repo_id {
            params.push(("repo_id", rid.to_string()));
        }
        let url = reqwest::Url::parse_with_params(&base, &params)
            .map_err(|e| MemoryError::Remote(format!("invalid list url: {}", e)))?;

        let resp = self
            .client
            .get(url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MemoryError::Remote(format!("list request failed: {}", e)))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Remote(format!(
                "list failed with status {}: {}",
                status, body
            )));
        }

        let memories: Vec<ApiMemory> = resp
            .json()
            .await
            .map_err(|e| MemoryError::Remote(format!("list JSON parse failed: {}", e)))?;

        Ok(memories.into_iter().map(api_memory_to_record).collect())
    }

    pub async fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        repo_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError> {
        let body = SearchMemoriesRequest {
            query: query.to_string(),
            scope: scope.map(|s| s.as_str().to_string()),
            repo_id: repo_id.map(|s| s.to_string()),
            tags: vec![],
            limit: limit as i64,
        };

        let resp = self
            .client
            .post(format!("{}/v1/memories/search", self.base_url))
            .header("Authorization", self.auth_header())
            .json(&body)
            .send()
            .await
            .map_err(|e| MemoryError::Remote(format!("search request failed: {}", e)))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Remote(format!(
                "search failed with status {}: {}",
                status, body
            )));
        }

        let results: Vec<ApiSearchResult> = resp
            .json()
            .await
            .map_err(|e| MemoryError::Remote(format!("search JSON parse failed: {}", e)))?;

        Ok(results
            .into_iter()
            .map(|r| MemoryHit {
                record: api_memory_to_record(r.memory),
                score: r.score,
                snippet: None,
            })
            .collect())
    }

    pub async fn create(
        &self,
        draft: &MemoryDraft,
        repo_id: Option<&str>,
    ) -> Result<MemoryRecord, MemoryError> {
        let body = CreateMemoryRequest {
            content: draft.content.clone(),
            scope: draft.scope.as_str().to_string(),
            repo_id: repo_id.map(|s| s.to_string()),
            tags: draft.tags.clone(),
            supersedes_id: draft.supersedes.clone(),
        };

        let resp = self
            .client
            .post(format!("{}/v1/memories", self.base_url))
            .header("Authorization", self.auth_header())
            .json(&body)
            .send()
            .await
            .map_err(|e| MemoryError::Remote(format!("create request failed: {}", e)))?;

        let status = resp.status();
        if !status.is_success() && status != reqwest::StatusCode::CREATED {
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Remote(format!(
                "create failed with status {}: {}",
                status, body
            )));
        }

        let mem: ApiMemory = resp
            .json()
            .await
            .map_err(|e| MemoryError::Remote(format!("create JSON parse failed: {}", e)))?;

        Ok(api_memory_to_record(mem))
    }

    pub async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        let resp = self
            .client
            .get(format!("{}/v1/memories/{}", self.base_url, id))
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MemoryError::Remote(format!("get request failed: {}", e)))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Remote(format!(
                "get failed with status {}: {}",
                status, body
            )));
        }

        let mem: ApiMemory = resp
            .json()
            .await
            .map_err(|e| MemoryError::Remote(format!("get JSON parse failed: {}", e)))?;

        Ok(Some(api_memory_to_record(mem)))
    }

    pub async fn delete(&self, id: &str) -> Result<(), MemoryError> {
        let resp = self
            .client
            .delete(format!("{}/v1/memories/{}", self.base_url, id))
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MemoryError::Remote(format!("delete request failed: {}", e)))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Remote(format!(
                "delete failed with status {}: {}",
                status, body
            )));
        }

        Ok(())
    }
}

/// Remote memory store backed by the HyperInfer memories API.
pub struct RemoteMemoryStore {
    api: MemoryApiClient,
    repo_id: Option<String>,
}

impl RemoteMemoryStore {
    pub fn new(api: MemoryApiClient, repo_id: Option<String>) -> Self {
        Self { api, repo_id }
    }

    fn repo_id_for_scope(&self, scope: MemoryScope) -> Option<&str> {
        if scope == MemoryScope::Repo {
            self.repo_id.as_deref()
        } else {
            None
        }
    }
}

#[async_trait]
impl super::MemoryStore for RemoteMemoryStore {
    async fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>, MemoryError> {
        let scope_str = scope;
        let repo = self.repo_id_for_scope(scope.unwrap_or(MemoryScope::Repo));
        self.api.search(query, scope_str, repo, limit).await
    }

    async fn save(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError> {
        let repo = self.repo_id_for_scope(draft.scope);
        self.api.create(&draft, repo).await
    }

    async fn list(
        &self,
        scope: Option<MemoryScope>,
        include_expired: bool,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let repo = scope.and_then(|s| self.repo_id_for_scope(s));
        self.api.list(scope, repo, include_expired, limit).await
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        self.api.get(id).await
    }

    async fn clear(&self, scope: MemoryScope, purge_history: bool) -> Result<usize, MemoryError> {
        if purge_history {
            // No-op for remote store
            return Ok(0);
        }

        // List active memories for this scope and delete each
        let records = self
            .api
            .list(Some(scope), self.repo_id_for_scope(scope), false, 1000)
            .await?;

        let mut count = 0;
        for record in records {
            if let Err(e) = self.api.delete(&record.id).await {
                warn!("Failed to delete remote memory {}: {}", record.id, e);
            } else {
                count += 1;
            }
        }

        Ok(count)
    }

    async fn stats(&self) -> Result<MemoryStats, MemoryError> {
        // Remote store doesn't track stats; return empty
        Ok(MemoryStats {
            per_scope: std::collections::BTreeMap::new(),
            embedded: 0,
            db_size_bytes: 0,
            last_embedding_error: None,
        })
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
