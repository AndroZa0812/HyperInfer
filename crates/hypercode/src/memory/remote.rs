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

/// Normalize a git remote URL into a canonical `host/<namespace...>/repo` identifier.
///
/// Handles HTTPS (with or without credentials), SSH (`git@host:owner/repo.git`),
/// and `ssh://` URLs, preserving nested namespaces (e.g. GitLab subgroups).
/// Returns `None` if the URL cannot be parsed.
pub fn normalize_repo_id(remote_url: &str) -> Option<String> {
    let url = remote_url.trim();

    fn build_id(host: &str, raw_path: &str) -> Option<String> {
        let host = host.trim().to_lowercase();
        if host.is_empty() {
            return None;
        }
        let mut segments: Vec<&str> = raw_path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if segments.len() < 2 {
            return None;
        }
        if let Some(last) = segments.last_mut() {
            *last = last.strip_suffix(".git").unwrap_or(last);
            if last.is_empty() {
                return None;
            }
        }
        Some(format!("{}/{}", host, segments.join("/")))
    }

    // Try HTTPS/HTTP first
    if let Some(without_scheme) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        let (authority, path) = without_scheme.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        return build_id(host, path);
    }

    // SSH shorthand: git@host:owner/repo.git
    if let Some(without_user) = url.strip_prefix("git@") {
        let (host, path) = without_user.split_once(':')?;
        return build_id(host, path);
    }

    // ssh:// URL
    if let Some(without_scheme) = url.strip_prefix("ssh://") {
        let (authority, path) = without_scheme.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        return build_id(host, path);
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
        match scope {
            Some(MemoryScope::Repo) => {
                let Some(repo) = self.repo_id.as_deref() else {
                    return Ok(Vec::new());
                };
                self.api
                    .search(query, Some(MemoryScope::Repo), Some(repo), limit)
                    .await
            }
            Some(other) => self.api.search(query, Some(other), None, limit).await,
            None => {
                // Query team without repo filter, and repo with repo_id only when known,
                // so unscoped queries never leak records from unrelated repositories.
                if let Some(repo) = self.repo_id.as_deref() {
                    let (team_res, repo_res) = tokio::join!(
                        self.api.search(query, Some(MemoryScope::Team), None, limit),
                        self.api
                            .search(query, Some(MemoryScope::Repo), Some(repo), limit),
                    );
                    let mut hits = team_res?;
                    let mut seen: std::collections::HashSet<String> =
                        hits.iter().map(|h| h.record.id.clone()).collect();
                    for hit in repo_res? {
                        if seen.insert(hit.record.id.clone()) {
                            hits.push(hit);
                        }
                    }
                    hits.sort_by(|a, b| {
                        b.score
                            .partial_cmp(&a.score)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    hits.truncate(limit);
                    Ok(hits)
                } else {
                    self.api
                        .search(query, Some(MemoryScope::Team), None, limit)
                        .await
                }
            }
        }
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
        match scope {
            Some(MemoryScope::Repo) => {
                let Some(repo) = self.repo_id.as_deref() else {
                    return Ok(Vec::new());
                };
                self.api
                    .list(Some(MemoryScope::Repo), Some(repo), include_expired, limit)
                    .await
            }
            Some(other) => {
                self.api
                    .list(Some(other), None, include_expired, limit)
                    .await
            }
            None => {
                if let Some(repo) = self.repo_id.as_deref() {
                    let (team_res, repo_res) = tokio::join!(
                        self.api
                            .list(Some(MemoryScope::Team), None, include_expired, limit),
                        self.api
                            .list(Some(MemoryScope::Repo), Some(repo), include_expired, limit),
                    );
                    let mut records = team_res?;
                    let mut seen: std::collections::HashSet<String> =
                        records.iter().map(|r| r.id.clone()).collect();
                    for rec in repo_res? {
                        if seen.insert(rec.id.clone()) {
                            records.push(rec);
                        }
                    }
                    records.truncate(limit);
                    Ok(records)
                } else {
                    self.api
                        .list(Some(MemoryScope::Team), None, include_expired, limit)
                        .await
                }
            }
        }
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        self.api.get(id).await
    }

    async fn clear(&self, scope: MemoryScope, purge_history: bool) -> Result<usize, MemoryError> {
        if purge_history {
            // No-op for remote store
            return Ok(0);
        }
        if scope == MemoryScope::Repo && self.repo_id.is_none() {
            return Ok(0);
        }

        // List active memories for this scope and delete each
        let records = self
            .api
            .list(Some(scope), self.repo_id_for_scope(scope), false, 1000)
            .await?;

        let total = records.len();
        let mut count = 0;
        let mut first_error: Option<MemoryError> = None;
        for record in records {
            if let Err(e) = self.api.delete(&record.id).await {
                warn!("Failed to delete remote memory {}: {}", record.id, e);
                if first_error.is_none() {
                    first_error = Some(e);
                }
            } else {
                count += 1;
            }
        }

        if let Some(err) = first_error {
            return Err(MemoryError::Remote(format!(
                "deleted {count}/{total} remote memories before failure: {err}"
            )));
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
