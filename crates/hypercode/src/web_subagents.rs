//! Subagent visibility HTTP handlers for `hypercode web` (HYP-151 Part 3).

use crate::subagent_registry::{SubagentEntry, SubagentStatus};
use crate::web::WebState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;
use std::sync::Arc;

/// Summary view of a subagent (no transcript).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SubagentSummary {
    pub(crate) id: String,
    pub(crate) role: String,
    pub(crate) profile: String,
    pub(crate) model: String,
    pub(crate) isolation: String,
    pub(crate) status: String,
    pub(crate) current_tool: Option<String>,
    pub(crate) started_at_ms: i64,
    pub(crate) completed_at_ms: Option<i64>,
    pub(crate) transcript_len: usize,
}

fn status_to_string(status: &SubagentStatus) -> String {
    match status {
        SubagentStatus::Running => "running".to_string(),
        SubagentStatus::Completed { steps, is_error } => {
            if *is_error {
                format!("completed_with_error({})", steps)
            } else {
                format!("completed({})", steps)
            }
        }
        SubagentStatus::Cancelled => "cancelled".to_string(),
    }
}

fn entry_to_summary(entry: &SubagentEntry) -> SubagentSummary {
    SubagentSummary {
        id: entry.id.clone(),
        role: entry.role.clone(),
        profile: format!("{:?}", entry.profile),
        model: entry.model.clone(),
        isolation: entry.isolation.clone(),
        status: status_to_string(&entry.status),
        current_tool: entry.current_tool.clone(),
        started_at_ms: entry.started_at_ms,
        completed_at_ms: entry.completed_at_ms,
        transcript_len: entry.transcript.len(),
    }
}

pub(crate) async fn list_session_subagents_handler(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<SubagentSummary>>, (StatusCode, String)> {
    let session_arc = match state.sessions.read().await.get(&session_id).cloned() {
        Some(arc) => arc,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("Session '{}' not found", session_id),
            ));
        }
    };

    let s = session_arc.lock().await;
    let registry = s.subagent_registry();
    let entries = match registry.read() {
        Ok(reg) => reg.list(),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read subagent registry: {}", e),
            ));
        }
    };

    let summaries: Vec<SubagentSummary> = entries.iter().map(entry_to_summary).collect();
    Ok(Json(summaries))
}

pub(crate) async fn get_session_subagent_handler(
    State(state): State<Arc<WebState>>,
    Path((session_id, subagent_id)): Path<(String, String)>,
) -> Result<Json<SubagentEntry>, (StatusCode, String)> {
    let session_arc = match state.sessions.read().await.get(&session_id).cloned() {
        Some(arc) => arc,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("Session '{}' not found", session_id),
            ));
        }
    };

    let s = session_arc.lock().await;
    let registry = s.subagent_registry();
    let entry = match registry.read() {
        Ok(reg) => reg.get(&subagent_id),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read subagent registry: {}", e),
            ));
        }
    };

    match entry {
        Some(entry) => Ok(Json(entry)),
        None => Err((
            StatusCode::NOT_FOUND,
            format!(
                "Subagent '{}' not found in session '{}'",
                subagent_id, session_id
            ),
        )),
    }
}

#[cfg(test)]
#[path = "web_subagents_tests.rs"]
mod tests;
