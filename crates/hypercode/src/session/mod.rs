//! Durable SQLite-backed session persistence for HyperCode.
//!
//! Provides session lifecycle management, approval parking, and step history
//! with zero-compute resume (parked approvals survive process restarts).

pub mod queries;
pub mod store;

#[cfg(test)]
mod tests;

use chrono::{DateTime, Utc};
use hyperinfer_core::{ChatMessage, ToolCall, Usage};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

pub use store::SessionStore;

/// Errors from session persistence operations.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("session not found: {0}")]
    NotFound(String),
    #[error("ambiguous session prefix '{0}' matched {1} sessions")]
    AmbiguousPrefix(String, usize),
    #[error("invalid session status: {0}")]
    InvalidStatus(String),
    #[error("lock poisoned")]
    LockPoisoned,
}

/// Session lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Active,
    Completed,
    ParkedApproval,
    Failed,
    Cancelled,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionStatus::Active => "active",
            SessionStatus::Completed => "completed",
            SessionStatus::ParkedApproval => "parked_approval",
            SessionStatus::Failed => "failed",
            SessionStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, SessionError> {
        match s {
            "active" => Ok(SessionStatus::Active),
            "completed" => Ok(SessionStatus::Completed),
            "parked_approval" => Ok(SessionStatus::ParkedApproval),
            "failed" => Ok(SessionStatus::Failed),
            "cancelled" => Ok(SessionStatus::Cancelled),
            other => Err(SessionError::InvalidStatus(other.to_string())),
        }
    }
}

/// A parked approval waiting for user decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParkedApproval {
    pub approval_id: String,
    pub tool_call: ToolCall,
    pub reason: String,
    pub step_index: usize,
    pub preview: String,
    pub diff: Option<String>,
    pub file_path: Option<String>,
    pub parked_at: DateTime<Utc>,
}

/// A single agent step record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStepRecord {
    pub session_id: String,
    pub step_index: usize,
    pub messages: Vec<ChatMessage>,
    pub tool_results: Vec<serde_json::Value>,
    pub token_usage: Option<Usage>,
    pub pending_approval: Option<ParkedApproval>,
    pub git_snapshot_ref: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// A persisted session (full record).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedSession {
    pub id: String,
    pub title: String,
    pub model: String,
    pub workspace: String,
    pub status: SessionStatus,
    pub pending_approval: Option<ParkedApproval>,
    pub ui_state_json: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A session entry for listing (lightweight).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListEntry {
    pub id: String,
    pub title: String,
    pub model: String,
    pub workspace: String,
    pub status: SessionStatus,
    pub message_count: usize,
    pub step_count: usize,
    pub prompt_preview: String,
    pub pending_approval: Option<ParkedApproval>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Default path for the sessions database.
///
/// Uses `$XDG_DATA_HOME/hypercode/sessions.db` if set and non-empty,
/// otherwise `$HOME/.local/share/hypercode/sessions.db`.
pub fn default_sessions_db_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("hypercode").join("sessions.db");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("hypercode")
            .join("sessions.db");
    }
    PathBuf::from("sessions.db")
}
