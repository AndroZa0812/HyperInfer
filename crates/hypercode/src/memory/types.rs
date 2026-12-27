use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    User,
    Repo,
    Team,
}

impl MemoryScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryScope::User => "user",
            MemoryScope::Repo => "repo",
            MemoryScope::Team => "team",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, MemoryError> {
        match s {
            "user" => Ok(MemoryScope::User),
            "repo" => Ok(MemoryScope::Repo),
            "team" => Ok(MemoryScope::Team),
            other => Err(MemoryError::InvalidScope(other.to_string())),
        }
    }
}

impl std::fmt::Display for MemoryScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    Active,
    PendingApproval,
    Expired,
}

impl MemoryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryStatus::Active => "active",
            MemoryStatus::PendingApproval => "pending_approval",
            MemoryStatus::Expired => "expired",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, MemoryError> {
        match s {
            "active" => Ok(MemoryStatus::Active),
            "pending_approval" => Ok(MemoryStatus::PendingApproval),
            "expired" => Ok(MemoryStatus::Expired),
            other => Err(MemoryError::InvalidStatus(other.to_string())),
        }
    }
}

impl std::fmt::Display for MemoryStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySource {
    Local,
    Remote,
}

impl std::fmt::Display for MemorySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MemorySource::Local => write!(f, "local"),
            MemorySource::Remote => write!(f, "remote"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryRecord {
    pub id: String,
    pub scope: MemoryScope,
    pub content: String,
    pub tags: Vec<String>,
    pub source: MemorySource,
    pub repo_id: Option<String>,
    pub status: MemoryStatus,
    pub embedding_model: Option<String>,
    pub embedding_dim: Option<u32>,
    pub has_embedding: bool,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
    pub superseded_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryDraft {
    pub content: String,
    pub scope: MemoryScope,
    pub tags: Vec<String>,
    pub supersedes: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHit {
    pub record: MemoryRecord,
    pub score: f64,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScopeStats {
    pub current: usize,
    pub expired: usize,
    pub pending: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryStats {
    pub per_scope: std::collections::BTreeMap<MemoryScope, ScopeStats>,
    pub embedded: usize,
    pub db_size_bytes: u64,
    pub last_embedding_error: Option<String>,
}

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid scope: {0}")]
    InvalidScope(String),
    #[error("invalid status: {0}")]
    InvalidStatus(String),
    #[error("invalid content: {0}")]
    InvalidContent(String),
    #[error("embedding unavailable")]
    EmbeddingUnavailable,
    #[error("lock poisoned")]
    LockPoisoned,
    #[error("remote memory API error: {0}")]
    Remote(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_roundtrips_through_strings() {
        for scope in [MemoryScope::User, MemoryScope::Repo, MemoryScope::Team] {
            assert_eq!(MemoryScope::parse_str(scope.as_str()).unwrap(), scope);
        }
        assert!(matches!(
            MemoryScope::parse_str("global"),
            Err(MemoryError::InvalidScope(_))
        ));
    }

    #[test]
    fn status_roundtrips_through_strings() {
        for status in [
            MemoryStatus::Active,
            MemoryStatus::PendingApproval,
            MemoryStatus::Expired,
        ] {
            assert_eq!(MemoryStatus::parse_str(status.as_str()).unwrap(), status);
        }
    }
}
