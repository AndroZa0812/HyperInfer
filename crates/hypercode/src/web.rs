//! Local localhost HTTP + SSE daemon for `hypercode web` (HYP-75).
//!
//! Strictly binds to `127.0.0.1` with constant-time auth token protection
//! (`Authorization: Bearer` or `HttpOnly; SameSite=Strict` cookie) and
//! strict localhost `Origin` checks. Serves the embedded SvelteKit UI
//! (`apps/hypercode-web`) when compiled with `--features embedded-web`.

use crate::acp::{AcpDispatcher, WsInbound};
use crate::agent::{
    Agent, AgentConfig, AgentEvent, ApprovalHandler, ChatBackend, EventSink, NoopEventSink,
    RejectAllHandler,
};
use crate::checkpoint::{CheckpointScope, RewindResult, TurnCheckpoint};
use crate::cli::format_tool_call_preview;
use crate::commands::{
    execute_repl_command, filter_commands, parse_repl_command, ReplCommand, SLASH_COMMANDS,
};
use crate::config::{
    approval_mode_to_str, build_client_from_effective, resolve_effective_config,
    validate_approval_mode, validate_endpoint_url, CliConfigOverrides, ConfigStore,
    PersistedConfig,
};
use crate::context::WorkspaceContext;
use crate::gates::{load_gates_from_workspace, run_all_gates, VerificationGate};
use crate::gateway::{
    default_role_presets, GatewayClient, GatewayStatus, TrajectorySyncEvent, TrajectorySyncPayload,
};
use crate::mcp::McpManager;
use crate::tool::{ToolContext, ToolRegistry};
use crate::workflows::{discover_workflows, find_workflow, render_workflow};
use crate::worktree::WorktreeManager;
use async_trait::async_trait;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, Request, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures::stream::Stream;
use hyperinfer_core::{ChatRequest, ChatResponse, HyperInferError, ToolCall};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use uuid::Uuid;

const AUTH_COOKIE_NAME: &str = "hypercode_web_token";

/// Backend that returns an error when no provider is configured.
struct UnconfiguredBackend {
    message: String,
}

#[async_trait]
impl ChatBackend for UnconfiguredBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other(
            self.message.clone(),
        )))
    }
}

/// Configuration for [`WebServer`].
#[derive(Debug, Clone)]
pub struct WebServerConfig {
    /// Auth token required on all `/api/*` endpoints (generated randomly if empty).
    pub auth_token: String,
    /// Human-readable sandbox label shown in the web UI.
    pub sandbox_label: String,
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            auth_token: generate_auth_token(),
            sandbox_label: "Host (secret-env stripped)".to_string(),
        }
    }
}

/// Generate a 256-bit random hex auth token.
pub fn generate_auth_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_allowed_localhost_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    lower == "http://127.0.0.1"
        || lower.starts_with("http://127.0.0.1:")
        || lower == "http://localhost"
        || lower.starts_with("http://localhost:")
        || lower == "http://[::1]"
        || lower.starts_with("http://[::1]:")
}

fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let (k, v) = pair.trim().split_once('=')?;
        if k.trim() == name {
            return Some(v.trim());
        }
    }
    None
}

// ── Wire Types ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebInfoResponse {
    pub workspace: String,
    pub git_branch: Option<String>,
    pub model: String,
    pub approval_mode: String,
    pub sandbox: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebChatMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub timestamp: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_events: Vec<WebToolExecution>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebToolExecution {
    pub tool_name: String,
    pub arguments: String,
    pub output: String,
    pub is_error: bool,
    pub timestamp: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentStatusEntry {
    pub id: String,
    pub role: String,
    pub status: String,
    pub summary: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApprovalInfo {
    pub approval_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub preview: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub message_count: usize,
    pub running: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<crate::worktree::WorktreeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub message_index: usize,
    pub active_branch: usize,
    pub total_branches: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetail {
    pub id: String,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub running: bool,
    pub model: String,
    pub approval_mode: String,
    pub messages: Vec<WebChatMessage>,
    pub command_logs: Vec<WebToolExecution>,
    pub subagents: Vec<SubagentStatusEntry>,
    pub pending_approvals: Vec<PendingApprovalInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<BranchInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<crate::worktree::WorktreeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub gate_results: Vec<crate::gates::GateResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan::PlanState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitFileStatus {
    pub path: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitDiffResponse {
    pub branch: Option<String>,
    pub files: Vec<GitFileStatus>,
    pub diff: String,
}

/// Typed SSE events streamed by `POST /api/sessions/{id}/messages`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WebStreamEvent {
    TurnStarted {
        session_id: String,
        prompt: String,
    },
    StepStarted {
        step: usize,
    },
    AssistantDelta {
        text: String,
    },
    ToolApprovalRequired {
        approval_id: String,
        tool_name: String,
        preview: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
    },
    ToolApprovalResolved {
        approval_id: String,
        tool_name: String,
        approved: bool,
        reason: String,
    },
    ToolExecuted {
        tool_name: String,
        arguments: String,
        output: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
    },
    SubagentUpdate {
        id: String,
        role: String,
        status: String,
        summary: String,
    },
    PlanUpdated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explanation: Option<String>,
        steps: Vec<crate::plan::PlanStep>,
        #[serde(default)]
        plan_revision: u64,
    },
    ContextCompacted {
        tokens_before: usize,
        tokens_after: usize,
    },
    CommandResult {
        command: String,
        output: String,
        is_error: bool,
        cleared: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        approval_mode: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_before: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_after: Option<usize>,
    },
    TurnCompleted {
        final_response: String,
        steps_taken: usize,
        input_tokens: u32,
        output_tokens: u32,
    },
    PhaseChanged {
        phase: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    ToolStarted {
        tool_name: String,
        target: String,
        arguments: String,
    },
    Error {
        message: String,
    },
    VerificationGatesCompleted {
        results: Vec<crate::gates::GateResult>,
        all_passed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repair_prompt: Option<String>,
    },
    CostLimitExceeded {
        current_cost_usd: f64,
        max_cost_usd: f64,
    },
}

#[derive(Debug, Deserialize)]
struct AuthRequest {
    token: String,
}

#[derive(Debug, Deserialize, Default)]
struct CreateSessionRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    worktree: bool,
    #[serde(default)]
    worktree_name: Option<String>,
    #[serde(default)]
    max_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAttachmentInput {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAttachmentInput {
    pub name: String,
    pub mime_type: String,
    pub data_url: String,
}

#[derive(Debug, Deserialize)]
struct SendMessageRequest {
    prompt: String,
    #[serde(default)]
    attachments: Vec<FileAttachmentInput>,
    #[serde(default)]
    images: Vec<ImageAttachmentInput>,
    #[serde(default)]
    edit_message_index: Option<usize>,
    #[serde(default)]
    regenerate_message_index: Option<usize>,
    #[serde(default)]
    expected_plan_revision: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CheckpointsResponse {
    pub checkpoints: Vec<TurnCheckpoint>,
    pub is_git_repo: bool,
}

#[derive(Debug, Deserialize)]
struct RewindRequest {
    #[serde(default)]
    pub turn: Option<usize>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RewindResponse {
    pub result: RewindResult,
    pub message_count: usize,
}

#[derive(Debug, Deserialize)]
struct ForkRequest {
    #[serde(default)]
    pub message_index: Option<usize>,
    #[serde(default)]
    pub turn: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct SwitchBranchRequest {
    pub message_index: usize,
    pub branch_index: usize,
}

#[derive(Debug, Deserialize)]
struct ResolveApprovalRequest {
    approved: bool,
}

#[derive(Debug, Deserialize, Default)]
struct ModelsQuery {
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebModelsResponse {
    pub models: Vec<crate::models::DiscoveredModelInfo>,
    pub warnings: Vec<String>,
    pub cached: bool,
    pub active_model: String,
}

#[derive(Debug, Deserialize)]
struct SwitchModelRequest {
    model: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectGatewayRequest {
    pub gateway_url: String,
    pub api_key: String,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub editor_model: Option<String>,
    #[serde(default)]
    pub compaction_model: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateConfigRequest {
    pub default_model: Option<String>,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: Option<String>,
    pub local_url: Option<String>,
    pub gateway_url: Option<String>,
    pub custom_base_url: Option<String>,
    pub openai_api_key: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub gemini_api_key: Option<String>,
    pub antigravity_api_key: Option<String>,
    pub local_api_key: Option<String>,
    pub gateway_api_key: Option<String>,
    pub custom_api_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetModeRequest {
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VerifySessionRequest {
    #[serde(default)]
    gates: Option<Vec<crate::gates::VerificationGate>>,
}

#[derive(Debug, Deserialize)]
struct SetCostLimitRequest {
    #[serde(default)]
    max_cost_usd: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RenderWorkflowRequest {
    #[serde(default)]
    params: std::collections::HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct DiffQueryParams {
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ScopedDiffFile {
    pub path: String,
    pub status: String,
    pub additions: i32,
    pub deletions: i32,
    pub diff: String,
}

#[derive(Debug, Serialize)]
pub struct ScopedDiffResponse {
    pub scope: String,
    pub files: Vec<ScopedDiffFile>,
    pub total_additions: i32,
    pub total_deletions: i32,
}

// ── Internal Session & Approval State ────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct BranchVariant {
    messages_tail: Vec<WebChatMessage>,
    agent_history_tail: Vec<hyperinfer_core::ChatMessage>,
    history_offset: usize,
}

pub(crate) struct MessageBranchGroup {
    active_index: usize,
    variants: Vec<BranchVariant>,
}

pub(crate) struct WebSession {
    id: String,
    title: String,
    created_at: DateTime<Utc>,
    running: bool,
    messages: Vec<WebChatMessage>,
    command_logs: Vec<WebToolExecution>,
    subagents: Vec<SubagentStatusEntry>,
    agent: Agent,
    /// Build approval policy (preserved across mode cycling).
    build_approval_mode: crate::agent::ApprovalMode,
    /// Files mutated during the last turn (for scope=last_turn diffs).
    last_turn_files: Vec<String>,
    /// Maps 1-based turn_index -> session.messages.len() before that turn.
    turn_message_offsets: HashMap<usize, usize>,
    /// Maps message index in session.messages -> agent.history().len() before that turn's user message.
    message_history_offsets: HashMap<usize, usize>,
    /// Branches keyed by the message index where branching occurred.
    branches: HashMap<usize, MessageBranchGroup>,
    worktree: Option<crate::worktree::WorktreeManager>,
    gate_results: Vec<crate::gates::GateResult>,
}

impl WebSession {
    pub(crate) fn subagent_registry(
        &self,
    ) -> &Arc<std::sync::RwLock<crate::subagent_registry::SubagentRegistry>> {
        self.agent.subagent_registry()
    }

    fn build_session_detail(&self, pending_approvals: Vec<PendingApprovalInfo>) -> SessionDetail {
        let mut messages = self.messages.clone();
        let mut branch_infos = Vec::new();

        for (msg_idx, group) in &self.branches {
            if group.variants.len() > 1 {
                branch_infos.push(BranchInfo {
                    message_index: *msg_idx,
                    active_branch: group.active_index + 1,
                    total_branches: group.variants.len(),
                });
                // Annotate messages in the active branch
                if let Some(active_variant) = group.variants.get(group.active_index) {
                    for (i, _msg) in active_variant.messages_tail.iter().enumerate() {
                        let target_idx = msg_idx + i;
                        if target_idx < messages.len() {
                            messages[target_idx].branch_index = Some(group.active_index + 1);
                            messages[target_idx].branch_count = Some(group.variants.len());
                        }
                    }
                }
            }
        }

        SessionDetail {
            id: self.id.clone(),
            title: self.title.clone(),
            created_at: self.created_at,
            running: self.running,
            model: self.agent.model().to_string(),
            approval_mode: format!("{:?}", self.agent.approval_mode()),
            messages,
            command_logs: self.command_logs.clone(),
            subagents: self.subagents.clone(),
            pending_approvals,
            branches: branch_infos,
            worktree: self.worktree.as_ref().map(|wt| wt.info().clone()),
            max_cost_usd: self.agent.max_cost_usd(),
            gate_results: self.gate_results.clone(),
            plan: self.agent.plan_state(),
        }
    }
}

pub(crate) struct PendingApproval {
    info: PendingApprovalInfo,
    tx: oneshot::Sender<bool>,
}

/// Extract bash exit code from tool output.
pub fn extract_bash_exit_code(tool_name: &str, output: &str, is_error: bool) -> Option<i32> {
    if tool_name != "bash" && tool_name != "run_command" {
        return None;
    }
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("Exit code: ") {
            if let Some(code_str) = rest.split_whitespace().next() {
                if let Ok(code) = code_str.parse::<i32>() {
                    return Some(code);
                }
            }
        }
    }
    if is_error {
        Some(1)
    } else {
        None
    }
}

/// Extract file path from tool arguments.
pub fn extract_tool_file_path(tool_name: &str, arguments: &str) -> Option<String> {
    let file_tools = ["write_file", "edit_file", "read_file", "list_files", "grep"];
    if !file_tools.contains(&tool_name) {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(arguments).ok()?;
    if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
        return Some(path.to_string());
    }
    if let Some(path) = args.get("file_path").and_then(|v| v.as_str()) {
        return Some(path.to_string());
    }
    None
}

/// Build a unified diff for file tool operations.
pub fn build_tool_diff(
    tool_name: &str,
    arguments: &str,
    workspace_root: &std::path::Path,
) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(arguments).ok()?;

    if tool_name == "edit_file" {
        let path = args.get("path")?.as_str()?.to_string();
        let target = args.get("target")?.as_str()?.to_string();
        let replacement = args.get("replacement")?.as_str()?.to_string();

        let old_lines = target.lines().count();
        let new_lines = replacement.lines().count();

        let mut diff = format!("--- a/{}\n+++ b/{}\n", path, path);
        diff.push_str(&format!("@@ -1,{} +1,{} @@\n", old_lines, new_lines));
        for line in target.lines() {
            diff.push_str(&format!("-{}\n", line));
        }
        for line in replacement.lines() {
            diff.push_str(&format!("+{}\n", line));
        }
        return Some(diff);
    }

    if tool_name == "write_file" {
        let path = args.get("path")?.as_str()?.to_string();
        let content = args.get("content")?.as_str()?.to_string();

        let tool_ctx = ToolContext::new(workspace_root);
        let full_path = match tool_ctx.resolve_path(&path) {
            Ok(p) => p,
            Err(_) => return None,
        };

        let mut diff = format!("--- a/{}\n+++ b/{}\n", path, path);
        let mut line_count = 0;
        let max_lines = 400;

        if full_path.exists() {
            if let Ok(existing) = std::fs::read_to_string(&full_path) {
                let old_lines = existing.lines().count();
                let new_lines = content.lines().count();
                diff.push_str(&format!("@@ -1,{} +1,{} @@\n", old_lines, new_lines));
                for line in existing.lines() {
                    if line_count >= max_lines {
                        break;
                    }
                    diff.push_str(&format!("-{}\n", line));
                    line_count += 1;
                }
                for line in content.lines() {
                    if line_count >= max_lines {
                        break;
                    }
                    diff.push_str(&format!("+{}\n", line));
                    line_count += 1;
                }
            } else {
                diff.push_str("@@ -0,0 +1 @@\n");
                for line in content.lines() {
                    if line_count >= max_lines {
                        break;
                    }
                    diff.push_str(&format!("+{}\n", line));
                    line_count += 1;
                }
            }
        } else {
            diff.push_str("@@ -0,0 +1 @@\n");
            for line in content.lines() {
                if line_count >= max_lines {
                    break;
                }
                diff.push_str(&format!("+{}\n", line));
                line_count += 1;
            }
        }

        if line_count >= max_lines {
            diff.push_str("... (diff truncated)\n");
        }

        return Some(diff);
    }

    None
}

pub(crate) struct WebState {
    pub(crate) auth_token: String,
    pub(crate) sandbox_label: String,
    pub(crate) agent_config: RwLock<AgentConfig>,
    pub(crate) backend: RwLock<Arc<dyn ChatBackend>>,
    pub(crate) tools: ToolRegistry,
    pub(crate) tool_ctx: ToolContext,
    pub(crate) workspace_ctx: WorkspaceContext,
    pub(crate) mcp_manager: Arc<McpManager>,
    pub(crate) sessions: RwLock<HashMap<String, Arc<Mutex<WebSession>>>>,
    /// Turn state per session id, deliberately OUTSIDE WebSession so cancel and
    /// busy checks never wait on a session lock held by a running turn.
    pub(crate) turns: RwLock<HashMap<String, Arc<crate::acp::TurnHandle>>>,
    pub(crate) approvals: RwLock<HashMap<String, PendingApproval>>,
    pub(crate) config_store: ConfigStore,
    pub(crate) model_cache: crate::models::ModelDiscoveryCache,
    pub(crate) cli_overrides: CliConfigOverrides,
    pub(crate) session_store: Option<Arc<crate::session::SessionStore>>,
    pub(crate) worktrees: Mutex<HashMap<String, WorktreeManager>>,
    pub(crate) gates: Mutex<Vec<VerificationGate>>,
    pub(crate) workspace_root: PathBuf,
}

impl WebState {
    /// Sync MCP tools for all active sessions after MCP state changes.
    pub(crate) async fn sync_all_session_mcp_tools(&self) {
        let session_ids = self
            .sessions
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for s in session_ids {
            let mut locked = s.lock().await;
            let _ = locked.agent.sync_mcp_tools().await;
        }
    }
}

/// Interactive `hypercode web` local HTTP + SSE server.
pub struct WebServer {
    state: Arc<WebState>,
}

impl WebServer {
    pub fn new(
        config: WebServerConfig,
        agent_config: AgentConfig,
        backend: Arc<dyn ChatBackend>,
        tools: ToolRegistry,
        tool_ctx: ToolContext,
        workspace_ctx: WorkspaceContext,
    ) -> Self {
        let auth_token = if config.auth_token.trim().is_empty() {
            generate_auth_token()
        } else {
            config.auth_token
        };
        let config_store = ConfigStore::default_location()
            .unwrap_or_else(|_| ConfigStore::new(workspace_ctx.workspace_root.join(".hypercode")));
        let mcp_manager = Arc::new(McpManager::load_for_workspace(&tool_ctx.workspace_root));
        let workspace_root = workspace_ctx.workspace_root.clone();
        let gates = load_gates_from_workspace(&workspace_root);
        Self {
            state: Arc::new(WebState {
                auth_token,
                sandbox_label: config.sandbox_label,
                agent_config: RwLock::new(agent_config),
                backend: RwLock::new(backend),
                tools,
                tool_ctx,
                workspace_ctx,
                mcp_manager,
                sessions: RwLock::new(HashMap::new()),
                turns: RwLock::new(HashMap::new()),
                approvals: RwLock::new(HashMap::new()),
                config_store,
                model_cache: crate::models::ModelDiscoveryCache::default(),
                cli_overrides: CliConfigOverrides::default(),
                session_store: None,
                worktrees: Mutex::new(HashMap::new()),
                gates: Mutex::new(gates),
                workspace_root,
            }),
        }
    }

    /// Override the config store location (useful for tests).
    pub fn with_config_store(mut self, store: ConfigStore) -> Self {
        if let Some(state) = Arc::get_mut(&mut self.state) {
            state.config_store = store;
        }
        self
    }

    /// Override CLI config overrides (useful for tests).
    pub fn with_cli_overrides(mut self, overrides: CliConfigOverrides) -> Self {
        if let Some(state) = Arc::get_mut(&mut self.state) {
            state.cli_overrides = overrides;
        }
        self
    }

    /// Attach a session store for durable persistence.
    pub fn with_session_store(mut self, store: Arc<crate::session::SessionStore>) -> Self {
        if let Some(state) = Arc::get_mut(&mut self.state) {
            state.session_store = Some(store.clone());
        }
        self
    }

    /// Load persisted sessions from the attached store into in-memory state.
    pub async fn reload_persisted_sessions(&self) {
        load_persisted_sessions(&self.state).await;
    }

    /// Return the active authentication token for this server instance.
    pub fn auth_token(&self) -> &str {
        &self.state.auth_token
    }

    /// Build the Axum [`Router`] with auth middleware, API routes, and embedded SPA fallback.
    pub fn router(&self) -> Router {
        let protected_api = Router::new()
            .route("/api/info", get(info_handler))
            .route("/api/onboarding/probe", get(onboarding_probe_handler))
            .route("/api/commands", get(list_commands_handler))
            .route("/api/commands/complete", get(complete_command_handler))
            .route("/api/completions", get(completions_handler))
            .route(
                "/api/sessions",
                get(list_sessions_handler).post(create_session_handler),
            )
            .route("/api/sessions/{id}", get(get_session_handler))
            .route(
                "/api/sessions/{id}/messages",
                post(send_message_handler)
                    .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
            )
            .route("/api/sessions/{id}/cancel", post(cancel_session_handler))
            .route(
                "/api/approvals/{approval_id}",
                post(resolve_approval_handler),
            )
            .route("/api/git/diff", get(git_diff_handler))
            .route("/api/sessions/{id}/mode", put(set_session_mode_handler))
            .route("/api/sessions/{id}/diff", get(session_diff_handler))
            .route(
                "/api/sessions/{id}/worktree/accept",
                post(session_worktree_accept_handler),
            )
            .route(
                "/api/sessions/{id}/worktree/discard",
                post(session_worktree_discard_handler),
            )
            .route("/api/sessions/{id}/verify", post(session_verify_handler))
            .route(
                "/api/sessions/{id}/cost-limit",
                put(set_session_cost_limit_handler),
            )
            .route(
                "/api/workflows/{name}/render",
                post(render_workflow_handler),
            )
            .route("/api/conventions", get(conventions_handler))
            .route(
                "/api/config",
                get(get_config_handler).put(put_config_handler),
            )
            .route("/api/models", get(list_models_handler))
            .route(
                "/api/sessions/{id}/model",
                put(switch_session_model_handler),
            )
            .route(
                "/api/mcp/servers",
                get(crate::web_mcp::list_mcp_servers_handler)
                    .post(crate::web_mcp::add_mcp_server_handler),
            )
            .route(
                "/api/mcp/servers/{name}",
                delete(crate::web_mcp::delete_mcp_server_handler),
            )
            .route(
                "/api/mcp/servers/{name}/load",
                post(crate::web_mcp::load_mcp_server_handler),
            )
            .route(
                "/api/mcp/servers/{name}/unload",
                post(crate::web_mcp::unload_mcp_server_handler),
            )
            .route(
                "/api/mcp/servers/{name}/reload",
                post(crate::web_mcp::reload_mcp_server_handler),
            )
            .route(
                "/api/mcp/catalog-mode",
                post(crate::web_mcp::set_mcp_catalog_mode_handler),
            )
            .route(
                "/api/mcp/tools",
                get(crate::web_mcp::list_mcp_tools_handler),
            )
            .route("/api/files", get(list_files_handler))
            .route("/api/gateway/status", get(gateway_status_handler))
            .route("/api/gateway/connect", post(gateway_connect_handler))
            .route(
                "/api/sessions/{id}/checkpoints",
                get(list_checkpoints_handler),
            )
            .route("/api/sessions/{id}/rewind", post(rewind_session_handler))
            .route("/api/sessions/{id}/fork", post(fork_session_handler))
            .route(
                "/api/sessions/{id}/branches/switch",
                post(switch_branch_handler),
            )
            .route(
                "/api/worktrees",
                get(list_worktrees_handler).post(create_worktree_handler),
            )
            .route(
                "/api/worktrees/{name}",
                get(get_worktree_handler).delete(delete_worktree_handler),
            )
            .route("/api/worktrees/{name}/diff", get(worktree_diff_handler))
            .route("/api/worktrees/{name}/merge", post(merge_worktree_handler))
            .route("/api/gates", get(list_gates_handler))
            .route("/api/gates/run", post(run_gates_handler))
            .route("/api/workflows", get(list_workflows_handler))
            .route("/api/workflows/{name}/run", post(run_workflow_handler))
            .route("/api/acp", get(acp_websocket_handler))
            .route(
                "/api/sessions/{id}/subagents",
                get(crate::web_subagents::list_session_subagents_handler),
            )
            .route(
                "/api/sessions/{id}/subagents/{subagent_id}",
                get(crate::web_subagents::get_session_subagent_handler),
            )
            .layer(middleware::from_fn_with_state(
                self.state.clone(),
                web_auth_middleware,
            ));

        let public_api = Router::new()
            .route("/api/health", get(health_handler))
            .route("/api/auth", post(auth_handler))
            .layer(middleware::from_fn(origin_guard_middleware));

        Router::new()
            .merge(public_api)
            .merge(protected_api)
            .fallback(spa_handler)
            .with_state(self.state.clone())
    }

    /// Serve strictly on `127.0.0.1:<port>`.
    pub async fn serve_localhost(&self, port: u16) -> Result<(), String> {
        // initialize advertises loadSession; a persisted id must be in memory
        // before any ACP client can ask for it.
        load_persisted_sessions(&self.state).await;
        let bind_addr = format!("127.0.0.1:{}", port);
        let listener = tokio::net::TcpListener::bind(&bind_addr)
            .await
            .map_err(|e| format!("Failed to bind {}: {}", bind_addr, e))?;
        axum::serve(listener, self.router())
            .await
            .map_err(|e| format!("Web server error: {}", e))
    }
}

// ── Middleware ───────────────────────────────────────────────────────────────

fn is_same_daemon_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin_str) = origin.to_str() else {
        return false;
    };
    if !is_allowed_localhost_origin(origin_str) {
        return false;
    }
    match headers.get(header::HOST).and_then(|h| h.to_str().ok()) {
        Some(host) => origin_str.eq_ignore_ascii_case(&format!("http://{host}")),
        None => true,
    }
}

async fn origin_guard_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    if !is_same_daemon_origin(req.headers()) {
        return (StatusCode::FORBIDDEN, "Cross-origin requests are forbidden").into_response();
    }
    next.run(req).await
}

async fn web_auth_middleware(
    State(state): State<Arc<WebState>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    if !is_same_daemon_origin(req.headers()) {
        return (StatusCode::FORBIDDEN, "Cross-origin requests are forbidden").into_response();
    }

    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let cookie = extract_cookie(req.headers(), AUTH_COOKIE_NAME);

    let candidate = bearer.or(cookie);
    let valid = candidate
        .map(|tok| constant_time_eq(tok.as_bytes(), state.auth_token.as_bytes()))
        .unwrap_or(false);

    if !valid {
        return (StatusCode::UNAUTHORIZED, "Invalid or missing auth token").into_response();
    }

    next.run(req).await
}

// ── Route Handlers ───────────────────────────────────────────────────────────

async fn health_handler() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

#[derive(Debug, Deserialize, Default)]
struct FilesQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_files_handler(
    State(state): State<Arc<WebState>>,
    Query(query): Query<FilesQuery>,
) -> impl IntoResponse {
    let root = state.workspace_ctx.workspace_root.clone();
    let q = query.q.clone();
    let limit = query.limit.unwrap_or(50).clamp(1, 200);

    let files = tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        let skip_dirs = [
            ".git",
            "node_modules",
            "target",
            ".svelte-kit",
            "dist",
            ".hypercode",
            "build",
            "__pycache__",
        ];
        let max_walk_entries = 5_000usize;
        let collect_limit = limit.saturating_mul(4).max(200);

        #[allow(clippy::too_many_arguments)]
        fn walk_dir(
            path: &std::path::Path,
            root: &std::path::Path,
            depth: usize,
            skip_dirs: &[&str],
            results: &mut Vec<String>,
            visited: &mut usize,
            max_walk_entries: usize,
            collect_limit: usize,
        ) {
            if depth > 6 || *visited > max_walk_entries || results.len() >= collect_limit {
                return;
            }
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    *visited += 1;
                    if *visited > max_walk_entries || results.len() >= collect_limit {
                        return;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    if skip_dirs.contains(&name.as_str()) {
                        continue;
                    }
                    let rel = entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(&entry.path())
                        .to_string_lossy()
                        .to_string();
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        walk_dir(
                            &entry.path(),
                            root,
                            depth + 1,
                            skip_dirs,
                            results,
                            visited,
                            max_walk_entries,
                            collect_limit,
                        );
                    } else {
                        results.push(rel);
                    }
                }
            }
        }

        let mut visited = 0usize;
        walk_dir(
            &root,
            &root,
            0,
            &skip_dirs,
            &mut files,
            &mut visited,
            max_walk_entries,
            collect_limit,
        );

        if let Some(q) = &q {
            let q_lower = q.to_lowercase();
            files.retain(|f| f.to_lowercase().contains(&q_lower));
        }

        files.sort();
        files.truncate(limit);
        files
    })
    .await
    .unwrap_or_default();

    Json(serde_json::json!({ "files": files }))
}

async fn auth_handler(
    State(state): State<Arc<WebState>>,
    Json(body): Json<AuthRequest>,
) -> Response {
    if !constant_time_eq(body.token.trim().as_bytes(), state.auth_token.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, "Invalid auth token").into_response();
    }

    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Strict; Path=/",
        AUTH_COOKIE_NAME, state.auth_token
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(serde_json::json!({ "authenticated": true })),
    )
        .into_response()
}

async fn info_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    let branch = read_git_branch(&state.workspace_ctx.workspace_root).await;
    let ac = state.agent_config.read().await;
    Json(WebInfoResponse {
        workspace: state.workspace_ctx.workspace_root.display().to_string(),
        git_branch: branch,
        model: ac.model.clone(),
        approval_mode: format!("{:?}", ac.approval_mode),
        sandbox: state.sandbox_label.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn onboarding_probe_handler(
    State(state): State<Arc<WebState>>,
) -> Json<crate::probe::OnboardingProbeResponse> {
    let targets = crate::probe::default_local_probe_targets();
    let runtimes = crate::probe::probe_local_runtimes(&targets, Duration::from_millis(450)).await;

    // Check if any provider is configured using redacted view. Named
    // endpoints count even without a key (a keyless local endpoint is a
    // configured provider; the legacy slot statuses are key-based).
    let any_provider_configured = match state.config_store.redacted_view() {
        Ok(view) => {
            !view.endpoints.is_empty()
                || view.providers.openai.configured
                || view.providers.anthropic.configured
                || view.providers.gemini.configured
                || view.providers.antigravity.configured
                || view.providers.local.configured
                || view.providers.gateway.configured
                || view.providers.custom.configured
        }
        Err(_) => false,
    };

    Json(crate::probe::OnboardingProbeResponse {
        runtimes,
        any_provider_configured,
    })
}

async fn list_models_handler(
    State(state): State<Arc<WebState>>,
    Query(query): Query<ModelsQuery>,
) -> Response {
    let persisted = state.config_store.load().unwrap_or_default();
    let eff =
        match resolve_effective_config(&persisted, &state.cli_overrides, |k| std::env::var(k).ok())
        {
            Ok(e) => e,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        serde_json::json!({ "error": format!("Failed to resolve config: {}", e) }),
                    ),
                )
                    .into_response();
            }
        };

    let resp = state
        .model_cache
        .get_or_discover(&eff, None, query.refresh)
        .await;
    let active_model = state.agent_config.read().await.model.clone();

    Json(WebModelsResponse {
        models: resp.models,
        warnings: resp.warnings,
        cached: resp.cached,
        active_model,
    })
    .into_response()
}

async fn switch_session_model_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(body): Json<SwitchModelRequest>,
) -> Response {
    let new_model = body.model.trim().to_string();
    if new_model.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model must not be empty" })),
        )
            .into_response();
    }

    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };

    let mut s = session_arc.lock().await;
    s.agent.set_model(new_model.clone());

    state.agent_config.write().await.model = new_model.clone();

    Json(serde_json::json!({
        "session_id": id,
        "model": new_model
    }))
    .into_response()
}

async fn list_commands_handler() -> impl IntoResponse {
    let commands: Vec<serde_json::Value> = SLASH_COMMANDS
        .iter()
        .map(|spec| {
            serde_json::json!({
                "name": spec.name,
                "aliases": spec.aliases,
                "description": spec.description,
                "usage": spec.usage,
            })
        })
        .collect();
    Json(serde_json::json!({ "commands": commands }))
}

async fn complete_command_handler(
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let matches = filter_commands(&prefix);
    let completions: Vec<serde_json::Value> = matches
        .iter()
        .map(|spec| {
            serde_json::json!({
                "name": spec.name,
                "description": spec.description,
                "usage": spec.usage,
            })
        })
        .collect();
    Json(serde_json::json!({ "completions": completions }))
}

#[derive(Debug, Deserialize)]
struct CompletionsQuery {
    #[serde(default)]
    q: String,
    cursor: Option<usize>,
    session_id: Option<String>,
    limit: Option<usize>,
}

async fn completions_handler(
    State(state): State<Arc<WebState>>,
    Query(query): Query<CompletionsQuery>,
) -> impl IntoResponse {
    // Collect model IDs from cache
    let mut models = state.model_cache.cached_model_ids().await;

    // Add configured models
    let agent_cfg = state.agent_config.read().await;
    if !models.contains(&agent_cfg.model) {
        models.push(agent_cfg.model.clone());
    }
    if let Some(m) = &agent_cfg.editor_model {
        if !models.contains(m) {
            models.push(m.clone());
        }
    }
    if let Some(m) = &agent_cfg.compaction_model {
        if !models.contains(m) {
            models.push(m.clone());
        }
    }
    drop(agent_cfg);

    // Add session-specific model if session_id provided
    if let Some(sid) = &query.session_id {
        let sessions = state.sessions.read().await;
        if let Some(session_arc) = sessions.get(sid) {
            let session = session_arc.lock().await;
            let model_id = session.agent.model().to_string();
            if !models.contains(&model_id) {
                models.push(model_id);
            }
            drop(session);
        }
        drop(sessions);
    }

    // Deduplicate and filter empty strings
    let mut seen = std::collections::HashSet::new();
    let models: Vec<String> = models
        .into_iter()
        .filter(|m| !m.is_empty())
        .filter(|m| seen.insert(m.clone()))
        .collect();

    // Collect MCP server names
    let mcp_servers = state
        .mcp_manager
        .list_servers()
        .await
        .into_iter()
        .map(|s| s.name)
        .collect();

    // Build completion context
    let ctx = crate::completions::CompletionContext {
        workspace_root: Some(state.workspace_ctx.workspace_root.clone()),
        models,
        mcp_servers,
        skills: crate::conventions::list_skills(&state.workspace_ctx.workspace_root)
            .into_iter()
            .map(|l| l.skill.name)
            .collect(),
        max_results: query.limit.unwrap_or(20).clamp(1, 50),
    };

    // Compute cursor position
    let cursor = query.cursor.unwrap_or_else(|| query.q.chars().count());

    // Run completion in blocking task to avoid blocking Tokio runtime
    let input = query.q.clone();
    let candidates =
        tokio::task::spawn_blocking(move || crate::completions::complete(&input, cursor, &ctx))
            .await
            .unwrap_or_default();

    Json(serde_json::json!({ "candidates": candidates }))
}

/// Serializable UI state for web session persistence.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WebSessionUiState {
    pub messages: Vec<WebChatMessage>,
    pub command_logs: Vec<WebToolExecution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan::PlanState>,
}

/// Persist a web session to the session store if available.
async fn persist_web_session(state: &WebState, session_id: &str, session: &WebSession) {
    if let Some(store) = &state.session_store {
        let ui_state = WebSessionUiState {
            messages: session.messages.clone(),
            command_logs: session.command_logs.clone(),
            plan: session.agent.plan_state(),
        };
        let ui_state_json = serde_json::to_string(&ui_state).ok();

        let persisted = crate::session::PersistedSession {
            id: session_id.to_string(),
            title: session.title.clone(),
            model: session.agent.model().to_string(),
            workspace: state.workspace_ctx.workspace_root.display().to_string(),
            status: if session.running {
                crate::session::SessionStatus::Active
            } else {
                crate::session::SessionStatus::Completed
            },
            pending_approval: None,
            ui_state_json,
            created_at: session.created_at,
            updated_at: Utc::now(),
        };

        let _ = store.upsert_session(&persisted);
    }
}

/// Load persisted sessions from the store into in-memory state.
async fn load_persisted_sessions(state: &WebState) {
    if let Some(store) = &state.session_store {
        let workspace = state.workspace_ctx.workspace_root.display().to_string();
        if let Ok(entries) = store.list_sessions(Some(&workspace), Some(50)) {
            for entry in entries {
                if let Ok(Some(persisted)) = store.get_session(&entry.id) {
                    // Restore UI state from persisted JSON
                    let ui_state: WebSessionUiState = persisted
                        .ui_state_json
                        .as_ref()
                        .and_then(|j| serde_json::from_str(j).ok())
                        .unwrap_or(WebSessionUiState {
                            messages: vec![],
                            command_logs: vec![],
                            plan: None,
                        });

                    // Create a WebSession from the persisted data. The agent
                    // resumes its history too, or session/load would replay
                    // nothing and the next prompt would start from blank.
                    let mut agent = crate::agent::Agent::new(
                        state.agent_config.read().await.clone(),
                        state.backend.read().await.clone(),
                        state.tools.clone(),
                        state.tool_ctx.clone(),
                    );
                    agent.set_session_store(Some(store.clone()), Some(persisted.id.clone()));
                    let _ = agent.resume_from_store(store, &persisted.id);

                    let session = WebSession {
                        id: persisted.id.clone(),
                        title: persisted.title.clone(),
                        created_at: persisted.created_at,
                        agent,
                        messages: ui_state.messages,
                        command_logs: ui_state.command_logs,
                        subagents: vec![],
                        running: false,
                        build_approval_mode: crate::agent::ApprovalMode::SmartSandbox,
                        last_turn_files: vec![],
                        turn_message_offsets: HashMap::new(),
                        message_history_offsets: HashMap::new(),
                        branches: HashMap::new(),
                        worktree: None,
                        gate_results: Vec::new(),
                    };

                    let sid = persisted.id.clone();
                    state
                        .sessions
                        .write()
                        .await
                        .insert(sid.clone(), Arc::new(Mutex::new(session)));
                    state
                        .turns
                        .write()
                        .await
                        .insert(sid, Arc::new(crate::acp::TurnHandle::new()));
                }
            }
        }
    }
}

async fn list_sessions_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    let session_arcs: Vec<Arc<Mutex<WebSession>>> =
        state.sessions.read().await.values().cloned().collect();
    let mut summaries = Vec::with_capacity(session_arcs.len());
    for arc in session_arcs {
        let s = arc.lock().await;
        summaries.push(SessionSummary {
            id: s.id.clone(),
            title: s.title.clone(),
            created_at: s.created_at,
            message_count: s.messages.len(),
            running: s.running,
            model: s.agent.model().to_string(),
            worktree: s.worktree.as_ref().map(|wt| wt.info().clone()),
            max_cost_usd: s.agent.max_cost_usd(),
        });
    }
    summaries.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    Json(summaries)
}

async fn create_session_handler(
    State(state): State<Arc<WebState>>,
    body: Option<Json<CreateSessionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(b)| b).unwrap_or_default();

    // Validate max_cost_usd
    if let Some(v) = req.max_cost_usd {
        if !v.is_finite() || v < 0.0 {
            return (
                StatusCode::BAD_REQUEST,
                "max_cost_usd must be a non-negative finite number",
            )
                .into_response();
        }
    }

    let id = Uuid::new_v4().to_string();
    let title = req
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "New Session".to_string());
    let created_at = Utc::now();

    // Handle worktree creation
    let mut worktree = None;
    let mut tool_ctx = state.tool_ctx.clone();
    let mut ws_ctx = state.workspace_ctx.clone();
    if req.worktree {
        let wt_name = req
            .worktree_name
            .clone()
            .unwrap_or_else(|| format!("wt-{}", &id[..8.min(id.len())]));
        if let Err(e) = crate::worktree::validate_worktree_name(&wt_name) {
            return (
                StatusCode::BAD_REQUEST,
                format!("Invalid worktree name: {}", e),
            )
                .into_response();
        }
        match crate::worktree::WorktreeManager::create(
            &state.workspace_ctx.workspace_root,
            &wt_name,
        ) {
            Ok(wt) => {
                worktree = Some(wt.clone());
                tool_ctx = wt.confined_tool_context(&tool_ctx);
                ws_ctx = WorkspaceContext::discover(wt.worktree_path());
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("Failed to create worktree: {}", e),
                )
                    .into_response();
            }
        }
    }

    let mut config = state.agent_config.read().await.clone();
    config.max_cost_usd = req.max_cost_usd;

    let agent = Agent::new(
        config,
        state.backend.read().await.clone(),
        state.tools.clone(),
        tool_ctx,
    )
    .with_mcp_manager(state.mcp_manager.clone())
    .with_discovered_context(&ws_ctx)
    .with_session_id(id.clone());

    let session = WebSession {
        id: id.clone(),
        title: title.clone(),
        created_at,
        running: false,
        messages: Vec::new(),
        command_logs: Vec::new(),
        subagents: Vec::new(),
        agent,
        build_approval_mode: state.agent_config.read().await.approval_mode,
        last_turn_files: Vec::new(),
        turn_message_offsets: HashMap::new(),
        message_history_offsets: HashMap::new(),
        branches: HashMap::new(),
        worktree,
        gate_results: Vec::new(),
    };

    let session_arc = Arc::new(Mutex::new(session));
    state
        .sessions
        .write()
        .await
        .insert(id.clone(), session_arc.clone());
    state
        .turns
        .write()
        .await
        .insert(id.clone(), Arc::new(crate::acp::TurnHandle::new()));

    // Persist the new session to the store
    {
        let session = session_arc.lock().await;
        persist_web_session(&state, &id, &session).await;
    }

    (
        StatusCode::CREATED,
        Json(SessionSummary {
            id,
            title,
            created_at,
            message_count: 0,
            running: false,
            model: state.agent_config.read().await.model.clone(),
            worktree: None,
            max_cost_usd: req.max_cost_usd,
        }),
    )
        .into_response()
}

async fn get_session_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let pending_approvals: Vec<PendingApprovalInfo> = state
        .approvals
        .read()
        .await
        .values()
        .filter(|p| p.info.session_id == id)
        .map(|p| p.info.clone())
        .collect();

    let s = session_arc.lock().await;
    Json(s.build_session_detail(pending_approvals)).into_response()
}

async fn session_worktree_accept_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let mut s = session_arc.lock().await;
    let wt = match s.worktree.take() {
        Some(wt) => wt,
        None => {
            return (StatusCode::BAD_REQUEST, "Session has no active worktree").into_response();
        }
    };
    let branch = wt.info().branch.clone();
    match wt.merge_into_base() {
        Ok(output) => Json(serde_json::json!({
            "merged": true,
            "branch": branch,
            "output": output,
        }))
        .into_response(),
        Err(crate::worktree::WorktreeError::MergeConflict(msg)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn session_worktree_discard_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let mut s = session_arc.lock().await;
    let wt = match s.worktree.take() {
        Some(wt) => wt,
        None => {
            return (StatusCode::BAD_REQUEST, "Session has no active worktree").into_response();
        }
    };
    let branch = wt.info().branch.clone();
    if let Err(e) = wt.cleanup(true) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    Json(serde_json::json!({
        "discarded": true,
        "branch": branch,
    }))
    .into_response()
}

async fn session_verify_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    body: Option<Json<VerifySessionRequest>>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let session_root = {
        let s = session_arc.lock().await;
        if let Some(ref wt) = s.worktree {
            wt.worktree_path().to_path_buf()
        } else {
            state.workspace_ctx.workspace_root.clone()
        }
    };

    let gates = match body {
        Some(Json(req)) => match req.gates {
            Some(g) if !g.is_empty() => g,
            _ => crate::gates::load_gates_from_workspace(&session_root),
        },
        None => crate::gates::load_gates_from_workspace(&session_root),
    };

    let results = crate::gates::run_all_gates(&session_root, &gates).await;
    let all_passed = results.iter().all(|r| r.passed);
    let repair_prompt = if all_passed {
        None
    } else {
        Some(crate::gates::format_repair_prompt(&results))
    };

    // Store results on session
    let mut s = session_arc.lock().await;
    s.gate_results = results.clone();

    Json(serde_json::json!({
        "all_passed": all_passed,
        "results": results,
        "repair_prompt": repair_prompt,
    }))
    .into_response()
}

async fn set_session_cost_limit_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    body: Json<SetCostLimitRequest>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let mut s = session_arc.lock().await;

    if let Some(v) = body.max_cost_usd {
        if !v.is_finite() || v < 0.0 {
            return (
                StatusCode::BAD_REQUEST,
                "max_cost_usd must be a non-negative finite number",
            )
                .into_response();
        }
    }

    s.agent.set_max_cost_usd(body.max_cost_usd);

    Json(serde_json::json!({
        "session_id": id,
        "max_cost_usd": body.max_cost_usd,
    }))
    .into_response()
}

async fn render_workflow_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
    body: Json<RenderWorkflowRequest>,
) -> Response {
    let wf = match crate::workflows::find_workflow(&state.workspace_ctx.workspace_root, &name) {
        Some(w) => w,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("Workflow '{}' not found", name) })),
            )
                .into_response();
        }
    };

    match crate::workflows::render_workflow(&wf, &body.params) {
        Ok(prompt) => Json(serde_json::json!({
            "name": wf.name,
            "prompt": prompt,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn conventions_handler(State(state): State<Arc<WebState>>) -> Response {
    let conventions =
        crate::conventions::HypercodeConventions::discover(&state.workspace_ctx.workspace_root);
    Json(serde_json::json!({
        "conventions": conventions,
        "docs": crate::conventions::HYPERCODE_CONVENTIONS_DOCS,
        "builtin_skills": crate::conventions::builtin_skill_descriptors(),
        "user_skills": crate::conventions::discover_user_skills(),
        "skills": crate::conventions::list_skills(&state.workspace_ctx.workspace_root),
    }))
    .into_response()
}

async fn cancel_session_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    if !state.sessions.read().await.contains_key(&id) {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    }

    // Cancel through the turn map: a running turn holds the session lock.
    let mut approvals = state.approvals.write().await;
    let to_remove: Vec<String> = approvals
        .iter()
        .filter(|(_, p)| p.info.session_id == id)
        .map(|(k, _)| k.clone())
        .collect();
    for key in to_remove {
        if let Some(pending) = approvals.remove(&key) {
            let _ = pending.tx.send(false);
        }
    }
    drop(approvals);

    // Never touch the session lock: a running turn holds it.
    let turn = state.turns.read().await.get(&id).cloned();
    if let Some(turn) = turn {
        turn.cancel_active();
    }
    Json(serde_json::json!({ "cancelled": true })).into_response()
}

/// PUT /api/sessions/{id}/mode — set or cycle agent mode.
async fn set_session_mode_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(body): Json<SetModeRequest>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };

    let mut s = session_arc.lock().await;
    let current = s.agent.approval_mode();

    let mode_str = body.mode;
    let new_mode = match mode_str {
        Some(ref m) => match crate::agent::ApprovalMode::parse_str(m) {
            Some(mode) => mode,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("Invalid mode '{}'. Valid: build, plan, chat, auto, smart, mutations, all", m)
                    }))
                    .to_string(),
                )
                    .into_response();
            }
        },
        None => current.cycle(),
    };

    // "build" restores the session's build approval mode
    if new_mode == crate::agent::ApprovalMode::AutoApprove && mode_str.as_deref() == Some("build") {
        let build_mode = s.build_approval_mode;
        s.agent.set_approval_mode(build_mode);
        let actual_mode = s.agent.approval_mode();
        return Json(serde_json::json!({
            "session_id": id,
            "mode": actual_mode.as_str(),
            "approval_mode": actual_mode.as_str()
        }))
        .into_response();
    }

    s.agent.set_approval_mode(new_mode);
    // Update build_approval_mode for non-chat/plan modes
    if new_mode != crate::agent::ApprovalMode::ChatOnly
        && new_mode != crate::agent::ApprovalMode::Plan
    {
        s.build_approval_mode = new_mode;
    }

    Json(serde_json::json!({
        "session_id": id,
        "mode": new_mode.as_str(),
        "approval_mode": new_mode.as_str()
    }))
    .into_response()
}

/// GET /api/sessions/{id}/diff — scoped git diff for a session.
async fn session_diff_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Query(params): Query<DiffQueryParams>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };

    let s = session_arc.lock().await;
    let scope = params.scope.as_deref().unwrap_or("uncommitted");

    // Use worktree path if session has an active worktree
    let workspace_root = if let Some(ref wt) = s.worktree {
        wt.worktree_path().to_path_buf()
    } else {
        state.tool_ctx.workspace_root.clone()
    };

    let result = match scope {
        "uncommitted" => {
            // Try `git diff HEAD` first; fall back to `git diff` if HEAD doesn't exist yet
            let result = compute_scoped_diff(&workspace_root, &["diff", "HEAD"]).await;
            let mut files = match result {
                Ok(files) => files,
                Err(_) => {
                    // HEAD may not exist yet (no commits); fall back to unstaged changes
                    match compute_scoped_diff(&workspace_root, &["diff"]).await {
                        Ok(files) => files,
                        Err(e) => {
                            // Check if it's a "not a git repository" error
                            if e.to_lowercase().contains("not a git repository") {
                                return Json(ScopedDiffResponse {
                                    scope: "uncommitted".to_string(),
                                    files: vec![],
                                    total_additions: 0,
                                    total_deletions: 0,
                                })
                                .into_response();
                            } else {
                                return (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(serde_json::json!({ "error": e })).to_string(),
                                )
                                    .into_response();
                            }
                        }
                    }
                }
            };
            // Include untracked files
            let untracked_out = git_command(&workspace_root)
                .args(["ls-files", "--others", "--exclude-standard", "-z"])
                .output()
                .await;
            if let Ok(o) = untracked_out {
                if o.status.success() {
                    let untracked_str = String::from_utf8_lossy(&o.stdout);
                    let untracked_paths: Vec<&str> = untracked_str
                        .split('\0')
                        .filter(|p| !p.is_empty())
                        .collect();
                    let existing_paths: std::collections::HashSet<String> =
                        files.iter().map(|f| f.path.clone()).collect();
                    for path in untracked_paths {
                        if !existing_paths.contains(path) {
                            if let Some(diff_file) =
                                build_untracked_file_diff(&workspace_root, path)
                            {
                                files.push(diff_file);
                            }
                        }
                    }
                }
            }

            let total_additions: i32 = files.iter().map(|f| f.additions).sum();
            let total_deletions: i32 = files.iter().map(|f| f.deletions).sum();
            Json(ScopedDiffResponse {
                scope: "uncommitted".to_string(),
                files,
                total_additions,
                total_deletions,
            })
            .into_response()
        }
        "last_turn" => {
            let files = s.last_turn_files.clone();
            if files.is_empty() {
                Json(ScopedDiffResponse {
                    scope: "last_turn".to_string(),
                    files: vec![],
                    total_additions: 0,
                    total_deletions: 0,
                })
                .into_response()
            } else {
                // Build git diff args: diff HEAD -- <files>
                let mut args: Vec<&str> = vec!["diff", "HEAD", "--"];
                for f in &files {
                    args.push(f.as_str());
                }
                match compute_scoped_diff(&workspace_root, &args).await {
                    Ok(mut files) => {
                        // Include untracked files from last_turn_files that aren't already in the diff
                        let existing_paths: std::collections::HashSet<String> =
                            files.iter().map(|f| f.path.clone()).collect();
                        for path in &s.last_turn_files {
                            if !existing_paths.contains(path) {
                                if let Some(diff_file) =
                                    build_untracked_file_diff(&workspace_root, path)
                                {
                                    files.push(diff_file);
                                }
                            }
                        }

                        let total_additions: i32 = files.iter().map(|f| f.additions).sum();
                        let total_deletions: i32 = files.iter().map(|f| f.deletions).sum();
                        Json(ScopedDiffResponse {
                            scope: "last_turn".to_string(),
                            files,
                            total_additions,
                            total_deletions,
                        })
                        .into_response()
                    }
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": e })).to_string(),
                    )
                        .into_response(),
                }
            }
        }
        "branch" => {
            // Try main, then master, then origin/main, then origin/master
            let base_candidates = ["main", "master", "origin/main", "origin/master"];
            let mut base = None;
            for candidate in &base_candidates {
                let mb = git_command(&state.tool_ctx.workspace_root)
                    .args(["merge-base", candidate, "HEAD"])
                    .output()
                    .await;
                if let Ok(o) = mb {
                    if o.status.success() {
                        base = Some(String::from_utf8_lossy(&o.stdout).trim().to_string());
                        break;
                    }
                    // Check if it's a "not a git repository" error
                    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
                    let stderr_lower = stderr.to_ascii_lowercase();
                    if stderr_lower.contains("not a git repository") {
                        // Gracefully return empty diff for non-git repos
                        return Json(ScopedDiffResponse {
                            scope: "branch".to_string(),
                            files: vec![],
                            total_additions: 0,
                            total_deletions: 0,
                        })
                        .into_response();
                    }
                }
            }

            match base {
                Some(base_ref) => {
                    match compute_scoped_diff(&state.tool_ctx.workspace_root, &["diff", &base_ref])
                        .await
                    {
                        Ok(files) => {
                            let total_additions: i32 = files.iter().map(|f| f.additions).sum();
                            let total_deletions: i32 = files.iter().map(|f| f.deletions).sum();
                            Json(ScopedDiffResponse {
                                scope: "branch".to_string(),
                                files,
                                total_additions,
                                total_deletions,
                            })
                            .into_response()
                        }
                        Err(e) => {
                            if e.to_lowercase().contains("not a git repository") {
                                Json(ScopedDiffResponse {
                                    scope: "branch".to_string(),
                                    files: vec![],
                                    total_additions: 0,
                                    total_deletions: 0,
                                })
                                .into_response()
                            } else {
                                (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(serde_json::json!({ "error": e })).to_string(),
                                )
                                    .into_response()
                            }
                        }
                    }
                }
                None => {
                    // No base branch found - gracefully return empty diff
                    Json(ScopedDiffResponse {
                        scope: "branch".to_string(),
                        files: vec![],
                        total_additions: 0,
                        total_deletions: 0,
                    })
                    .into_response()
                }
            }
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Invalid scope '{}'. Valid: uncommitted, last_turn, branch", other)
            }))
            .to_string(),
        )
            .into_response(),
    };

    result
}

/// Compute per-file unified diffs for the given git args.
/// Runs `git diff <args>` and parses the unified diff output into per-file entries.
async fn compute_scoped_diff(
    workspace: &StdPath,
    git_args: &[&str],
) -> Result<Vec<ScopedDiffFile>, String> {
    let mut cmd = git_command(workspace);
    cmd.args(["-c", "core.quotepath=false"]);
    cmd.args(git_args);
    let output = cmd.output().await.map_err(|e| e.to_string())?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(stderr.trim().to_string());
    }

    let unified = String::from_utf8_lossy(&output.stdout).to_string();
    Ok(parse_unified_diff(&unified))
}

/// Build a diff entry for an untracked (new) file.
fn build_untracked_file_diff(workspace: &StdPath, rel_path: &str) -> Option<ScopedDiffFile> {
    let full_path = workspace.join(rel_path);
    // Ensure the path is within the workspace
    let workspace_canonical = workspace.canonicalize().ok()?;
    let file_canonical = full_path.canonicalize().ok()?;
    if !file_canonical.starts_with(&workspace_canonical) {
        return None;
    }
    if !file_canonical.is_file() {
        return None;
    }

    // Read up to 64 KiB of content
    let content = std::fs::read_to_string(&file_canonical).unwrap_or_else(|_| {
        // Binary or non-UTF-8: emit a short notice
        "Binary file".to_string()
    });

    let lines: Vec<&str> = content.lines().collect();
    let line_count = lines.len();

    // Build unified diff for new file
    let mut diff = format!(
        "diff --git a/{} b/{}\nnew file mode 100644\n--- /dev/null\n+++ b/{}\n@@ -0,0 +1,{} @@\n",
        rel_path, rel_path, rel_path, line_count
    );
    for line in lines {
        diff.push_str(&format!("+{}\n", line));
    }

    Some(ScopedDiffFile {
        path: rel_path.to_string(),
        status: "added".to_string(),
        additions: line_count as i32,
        deletions: 0,
        diff,
    })
}

/// Parse unified diff text into per-file ScopedDiffFile entries.
fn parse_unified_diff(unified: &str) -> Vec<ScopedDiffFile> {
    let mut files = Vec::new();
    let mut current: Option<ScopedDiffFile> = None;
    let mut in_hunk = false;

    for line in unified.lines() {
        if line.starts_with("diff --git ") {
            // Save previous file
            if let Some(f) = current.take() {
                files.push(f);
            }
            // Extract path from "diff --git a/path b/path"
            let parts: Vec<&str> = line.split_whitespace().collect();
            let path = if parts.len() >= 4 {
                parts[3].strip_prefix("b/").unwrap_or(parts[3]).to_string()
            } else {
                "unknown".to_string()
            };
            current = Some(ScopedDiffFile {
                path,
                status: "modified".to_string(),
                additions: 0,
                deletions: 0,
                diff: String::new(),
            });
            in_hunk = false;
        } else if let Some(f) = current.as_mut() {
            if line.starts_with("new file mode") {
                f.status = "added".to_string();
            } else if line.starts_with("deleted file mode") {
                f.status = "deleted".to_string();
            } else if line.starts_with("rename from") {
                f.status = "renamed".to_string();
            } else if line.starts_with("index ") {
                // Skip index line
            } else if let Some(rest) = line.strip_prefix("--- ") {
                // Old file header - extract path for deleted files (when +++ is /dev/null)
                let p = if let Some(stripped) = rest.strip_prefix('"') {
                    // Quoted path - find closing quote
                    let end = stripped.find('"').unwrap_or(stripped.len());
                    stripped[..end].to_string()
                } else {
                    // Unquoted - take entire rest of line (may contain spaces)
                    rest.trim_end().to_string()
                };
                let p = p.strip_prefix("a/").unwrap_or(&p);
                if p != "/dev/null" {
                    f.path = p.to_string();
                }
            } else if let Some(rest) = line.strip_prefix("+++ ") {
                // New file header - extract path
                let p = if let Some(stripped) = rest.strip_prefix('"') {
                    // Quoted path - find closing quote
                    let end = stripped.find('"').unwrap_or(stripped.len());
                    stripped[..end].to_string()
                } else {
                    // Unquoted - take entire rest of line (may contain spaces)
                    rest.trim_end().to_string()
                };
                let p = p.strip_prefix("b/").unwrap_or(&p);
                if p != "/dev/null" {
                    f.path = p.to_string();
                }
            } else if line.starts_with("@@ ") {
                in_hunk = true;
                f.diff.push_str(line);
                f.diff.push('\n');
            } else if in_hunk {
                if line.starts_with("+") && !line.starts_with("+++") {
                    f.additions += 1;
                } else if line.starts_with("-") && !line.starts_with("---") {
                    f.deletions += 1;
                }
                f.diff.push_str(line);
                f.diff.push('\n');
            }
        }
    }

    // Save last file
    if let Some(f) = current.take() {
        files.push(f);
    }

    files
}

async fn resolve_approval_handler(
    State(state): State<Arc<WebState>>,
    Path(approval_id): Path<String>,
    Json(body): Json<ResolveApprovalRequest>,
) -> Response {
    let pending = state.approvals.write().await.remove(&approval_id);
    match pending {
        Some(p) => {
            let _ = p.tx.send(body.approved);
            Json(serde_json::json!({
                "resolved": true,
                "approval_id": approval_id,
                "approved": body.approved
            }))
            .into_response()
        }
        None => {
            // Check for parked approval in session store
            if let Some(store) = &state.session_store {
                // Find the session that has this approval
                let session_id = {
                    let approvals = state.approvals.read().await;
                    let mut found = None;
                    for (sid, p) in approvals.iter() {
                        if p.info.approval_id == approval_id {
                            found = Some(sid.clone());
                            break;
                        }
                    }
                    found
                };

                if let Some(sid) = session_id {
                    if let Ok(Some(_parked)) = store.resolve_parked_approval(&sid, &approval_id) {
                        // Remove from in-memory pending approvals
                        state.approvals.write().await.remove(&approval_id);
                        return Json(serde_json::json!({
                            "resolved": true,
                            "approval_id": approval_id,
                            "approved": body.approved,
                            "from_store": true
                        }))
                        .into_response();
                    }
                }
            }
            (StatusCode::NOT_FOUND, "Approval request not found").into_response()
        }
    }
}

struct WebEventSink {
    tx: mpsc::UnboundedSender<WebStreamEvent>,
    tool_events: Arc<std::sync::Mutex<Vec<WebToolExecution>>>,
    last_turn_files: Arc<std::sync::Mutex<Vec<String>>>,
    workspace_root: std::path::PathBuf,
}

/// Pure agent-event arms shared by the REST stream and the ACP extension
/// updates. Events owned by a transport (standard ACP updates) or carrying
/// sink side effects stay out and return `None`.
pub(crate) fn web_event(event: &AgentEvent) -> Option<WebStreamEvent> {
    match event {
        AgentEvent::PhaseChanged { phase, detail } => Some(WebStreamEvent::PhaseChanged {
            phase: phase.as_str().to_string(),
            label: phase.format_label(detail.as_deref()),
            detail: detail.clone(),
        }),
        AgentEvent::StepStarted { step } => Some(WebStreamEvent::StepStarted { step: *step }),
        AgentEvent::ToolApprovalChecked {
            tool_call,
            reason,
            approved,
        } => Some(WebStreamEvent::ToolApprovalResolved {
            approval_id: tool_call.id.clone(),
            tool_name: tool_call.name.clone(),
            approved: *approved,
            reason: reason.clone(),
        }),
        AgentEvent::ContextCompacted {
            tokens_before,
            tokens_after,
        } => Some(WebStreamEvent::ContextCompacted {
            tokens_before: *tokens_before,
            tokens_after: *tokens_after,
        }),
        AgentEvent::CostLimitExceeded {
            current_cost_usd,
            max_cost_usd,
        } => Some(WebStreamEvent::CostLimitExceeded {
            current_cost_usd: *current_cost_usd,
            max_cost_usd: *max_cost_usd,
        }),
        AgentEvent::SubagentStarted {
            id,
            role,
            profile,
            model,
            ..
        } => Some(WebStreamEvent::SubagentUpdate {
            id: id.clone(),
            role: role.clone(),
            status: "started".to_string(),
            summary: format!("{:?} on {}", profile, model),
        }),
        AgentEvent::SubagentCompleted {
            id,
            role,
            profile,
            steps_taken,
            is_error,
            ..
        } => Some(WebStreamEvent::SubagentUpdate {
            id: id.clone(),
            role: role.clone(),
            status: if *is_error { "failed" } else { "completed" }.to_string(),
            summary: format!("{:?} in {} steps", profile, steps_taken),
        }),
        AgentEvent::PlanUpdated {
            explanation,
            steps,
            plan_revision,
        } => Some(WebStreamEvent::PlanUpdated {
            explanation: explanation.clone(),
            steps: steps.clone(),
            plan_revision: *plan_revision,
        }),
        _ => None,
    }
}

/// The phase line and the gate payload sent when a verification run
/// finishes, shared by the REST sink and the ACP extension updates.
pub(crate) fn verification_gates_events(
    results: &[crate::gates::GateResult],
    all_passed: bool,
) -> [WebStreamEvent; 2] {
    let failed = results.iter().filter(|g| !g.passed).count();
    let label = if all_passed {
        format!("All {} verification gate(s) passed", results.len())
    } else {
        format!(
            "{} of {} verification gate(s) failed",
            failed,
            results.len()
        )
    };
    [
        WebStreamEvent::PhaseChanged {
            phase: "verification".to_string(),
            label,
            detail: None,
        },
        WebStreamEvent::VerificationGatesCompleted {
            results: results.to_vec(),
            all_passed,
            repair_prompt: if all_passed {
                None
            } else {
                Some(crate::gates::format_repair_prompt(results))
            },
        },
    ]
}

impl EventSink for WebEventSink {
    fn on_event(&self, event: &AgentEvent) {
        // Pure, transport-neutral arms live in `web_event`; the ACP
        // extension updates send exactly the same payloads.
        if let Some(ev) = web_event(event) {
            let _ = self.tx.send(ev);
            return;
        }
        match event {
            AgentEvent::TurnStarted { .. } => {}
            AgentEvent::ToolStarted { tool_call, target } => {
                let _ = self.tx.send(WebStreamEvent::ToolStarted {
                    tool_name: tool_call.name.clone(),
                    target: target.clone(),
                    arguments: tool_call.arguments.clone(),
                });
            }
            AgentEvent::AssistantDelta { text } => {
                let _ = self
                    .tx
                    .send(WebStreamEvent::AssistantDelta { text: text.clone() });
            }
            AgentEvent::AssistantResponse { .. } => {}
            AgentEvent::ToolExecuted { tool_call, output } => {
                let exit_code =
                    extract_bash_exit_code(&tool_call.name, &output.content, output.is_error);
                let file_path = extract_tool_file_path(&tool_call.name, &tool_call.arguments);
                let diff =
                    build_tool_diff(&tool_call.name, &tool_call.arguments, &self.workspace_root);
                let exec = WebToolExecution {
                    tool_name: tool_call.name.clone(),
                    arguments: tool_call.arguments.clone(),
                    output: output.content.clone(),
                    is_error: output.is_error,
                    timestamp: Utc::now(),
                    exit_code,
                    diff: diff.clone(),
                    file_path: file_path.clone(),
                };
                if let Ok(mut guard) = self.tool_events.lock() {
                    guard.push(exec.clone());
                }
                let _ = self.tx.send(WebStreamEvent::ToolExecuted {
                    tool_name: exec.tool_name.clone(),
                    arguments: exec.arguments.clone(),
                    output: exec.output.clone(),
                    is_error: exec.is_error,
                    exit_code: exec.exit_code,
                    diff,
                    file_path,
                });

                // Track files modified by write_file and edit_file for last_turn diff
                if tool_call.name == "write_file" || tool_call.name == "edit_file" {
                    if let Ok(args) =
                        serde_json::from_str::<serde_json::Value>(&tool_call.arguments)
                    {
                        if let Some(path) = args.get("path").and_then(|p| p.as_str()) {
                            if let Ok(mut guard) = self.last_turn_files.lock() {
                                if !guard.contains(&path.to_string()) {
                                    guard.push(path.to_string());
                                }
                            }
                        }
                    }
                }
            }
            AgentEvent::TurnCompleted { .. } => {}
            AgentEvent::SteerApplied { .. } => {}
            AgentEvent::SteerDiscarded { .. } => {}
            AgentEvent::VerificationGatesCompleted {
                results,
                all_passed,
            } => {
                for ev in verification_gates_events(results, *all_passed) {
                    let _ = self.tx.send(ev);
                }
            }
            // New AgentEvent variants land here: if the UI should see one,
            // map it in `web_event` above. The wildcard arm hides the
            // exhaustiveness error on purpose - this sink owns only the
            // transport-specific arms.
            _ => {}
        }
    }
}

struct WebApprovalHandler {
    state: Arc<WebState>,
    session_id: String,
    tx: mpsc::UnboundedSender<WebStreamEvent>,
}

#[async_trait]
impl ApprovalHandler for WebApprovalHandler {
    async fn approve(&self, call: &ToolCall, reason: &str) -> bool {
        let approval_id = Uuid::new_v4().to_string();
        let preview = format_tool_call_preview(call);
        let (resp_tx, resp_rx) = oneshot::channel();

        let file_path = extract_tool_file_path(&call.name, &call.arguments);
        let diff = build_tool_diff(
            &call.name,
            &call.arguments,
            &self.state.workspace_ctx.workspace_root,
        );

        let info = PendingApprovalInfo {
            approval_id: approval_id.clone(),
            session_id: self.session_id.clone(),
            tool_name: call.name.clone(),
            preview: preview.clone(),
            reason: reason.to_string(),
            arguments: Some(call.arguments.clone()),
            diff: diff.clone(),
            file_path: file_path.clone(),
        };

        self.state
            .approvals
            .write()
            .await
            .insert(approval_id.clone(), PendingApproval { info, tx: resp_tx });

        let _ = self.tx.send(WebStreamEvent::ToolApprovalRequired {
            approval_id: approval_id.clone(),
            tool_name: call.name.clone(),
            preview,
            reason: reason.to_string(),
            arguments: Some(call.arguments.clone()),
            diff,
            file_path,
        });

        let approved = resp_rx.await.unwrap_or(false);
        self.state.approvals.write().await.remove(&approval_id);
        approved
    }
}

/// Validate and load file and image attachments for a chat message.
///
/// Returns `(file_context_block, attached_paths, image_parts, image_names)`.
type AttachmentResult = Result<
    (
        String,
        Vec<String>,
        Vec<hyperinfer_core::ContentPart>,
        Vec<String>,
    ),
    String,
>;

/// The file context block is a string to prepend to the prompt.
pub fn validate_and_load_attachments(
    tool_ctx: &ToolContext,
    attachments: &[FileAttachmentInput],
    images: &[ImageAttachmentInput],
) -> AttachmentResult {
    let mut file_context = String::new();
    let mut attached_paths = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    // Validate file attachments
    if attachments.len() > 10 {
        return Err("Too many file attachments (max 10)".to_string());
    }

    for att in attachments {
        if att.path.is_empty() {
            return Err("File attachment path is empty".to_string());
        }

        // Resolve and validate path (rejects traversal, outside workspace, symlinks)
        let resolved = tool_ctx
            .resolve_path(&att.path)
            .map_err(|e| format!("Invalid file path '{}': {}", att.path, e))?;

        // Check file exists and is a file
        let metadata = std::fs::metadata(&resolved)
            .map_err(|e| format!("Cannot access file '{}': {}", att.path, e))?;

        if !metadata.is_file() {
            return Err(format!("'{}' is not a file", att.path));
        }

        // Check size (max 512KB)
        if metadata.len() > 512 * 1024 {
            return Err(format!(
                "File '{}' exceeds 512KB limit ({} bytes)",
                att.path,
                metadata.len()
            ));
        }

        // Read content
        let content = std::fs::read_to_string(&resolved)
            .map_err(|e| format!("Cannot read file '{}': {}", att.path, e))?;

        // Deduplicate
        if !seen_paths.insert(att.path.clone()) {
            continue;
        }

        attached_paths.push(att.path.clone());
        file_context.push_str(&format!(
            "<attached_file path=\"{}\">\n{}\n</attached_file>\n",
            att.path, content
        ));
    }

    // Validate image attachments
    let allowed_mimes = ["image/png", "image/jpeg", "image/webp", "image/gif"];
    let mut image_parts = Vec::new();
    let mut image_names = Vec::new();

    if images.len() > 4 {
        return Err("Too many image attachments (max 4)".to_string());
    }

    for (i, img) in images.iter().enumerate() {
        // Validate MIME type
        if !allowed_mimes.contains(&img.mime_type.as_str()) {
            return Err(format!(
                "Image {} has unsupported MIME type '{}'. Allowed: {}",
                i + 1,
                img.mime_type,
                allowed_mimes.join(", ")
            ));
        }

        // Validate data URL prefix
        let expected_prefix = format!("data:{};base64,", img.mime_type);
        if !img.data_url.starts_with(&expected_prefix) {
            return Err(format!(
                "Image {} data URL must start with '{}'",
                i + 1,
                expected_prefix
            ));
        }

        // Extract base64 payload
        let payload = &img.data_url[expected_prefix.len()..];

        // Check non-empty
        if payload.is_empty() {
            return Err(format!("Image {} has empty base64 payload", i + 1));
        }

        // Fast pre-check on raw payload size (base64 is ~4/3 of decoded)
        if payload.len() > 7 * 1024 * 1024 {
            return Err(format!(
                "Image {} exceeds 5MB limit ({} bytes)",
                i + 1,
                payload.len()
            ));
        }

        // Compute decoded size: strip whitespace, then (non_ws_len / 4) * 3 - padding
        let non_ws_len = payload.chars().filter(|c| !c.is_whitespace()).count();
        if non_ws_len == 0 {
            return Err(format!("Image {} has empty base64 payload", i + 1));
        }
        let padding = payload.chars().rev().take_while(|c| *c == '=').count();
        let decoded_size = ((non_ws_len / 4) * 3) - padding;
        if decoded_size > 5 * 1024 * 1024 {
            return Err(format!(
                "Image {} exceeds 5MB limit ({} decoded bytes)",
                i + 1,
                decoded_size
            ));
        }

        // Validate base64 characters
        for ch in payload.chars() {
            if !ch.is_ascii_alphanumeric()
                && ch != '+'
                && ch != '/'
                && ch != '='
                && !ch.is_whitespace()
            {
                return Err(format!(
                    "Image {} contains invalid base64 character '{}'",
                    i + 1,
                    ch
                ));
            }
        }

        image_names.push(format!("image_{}.{}", i + 1, mime_to_ext(&img.mime_type)));
        image_parts.push(hyperinfer_core::ContentPart::ImageUrl {
            image_url: hyperinfer_core::ImageUrl {
                url: img.data_url.clone(),
                detail: None,
            },
        });
    }

    Ok((file_context, attached_paths, image_parts, image_names))
}

fn mime_to_ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    }
}

async fn send_message_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageRequest>,
) -> Response {
    let mut prompt = body.prompt.trim().to_string();
    if prompt.is_empty()
        && body.attachments.is_empty()
        && body.images.is_empty()
        && body.regenerate_message_index.is_none()
    {
        return (StatusCode::BAD_REQUEST, "Prompt must not be empty").into_response();
    }

    let mut is_execute_plan = false;

    // Intercept slash commands before they reach the LLM (only when no attachments)
    if body.attachments.is_empty() && body.images.is_empty() {
        if let Some(cmd_res) = parse_repl_command(&prompt) {
            // `/execute` must claim the turn BEFORE inspecting/transitioning
            // approval mode so concurrent requests cannot observe a premature
            // Plan -> Build flip or race with a busy turn.
            if matches!(cmd_res, Ok(ReplCommand::Execute)) {
                is_execute_plan = true;
            } else {
                let session_arc = match state.sessions.read().await.get(&id).cloned() {
                    Some(arc) => arc,
                    None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
                };
                let mut session = session_arc.lock().await;
                let command = prompt
                    .split_whitespace()
                    .next()
                    .unwrap_or(&prompt)
                    .to_string();
                let is_clear = matches!(
                    cmd_res.as_ref().ok(),
                    Some(ReplCommand::Reset | ReplCommand::Clear)
                );
                let is_quit = matches!(cmd_res.as_ref().ok(), Some(ReplCommand::Quit));

                let (output, is_error, tokens_before, tokens_after) = match cmd_res {
                    Ok(ReplCommand::Compact) => {
                        let before = session.agent.estimated_tokens();
                        let (msg, _) = execute_repl_command(
                            &mut session.agent,
                            ReplCommand::Compact,
                            &state.sandbox_label,
                        )
                        .await;
                        let after = session.agent.estimated_tokens();
                        (msg, false, Some(before), Some(after))
                    }
                    Ok(cmd) => {
                        let (msg, _) =
                            execute_repl_command(&mut session.agent, cmd, &state.sandbox_label)
                                .await;
                        (msg, false, None, None)
                    }
                    Err(err_msg) => (err_msg, true, None, None),
                };

                // For web, /quit does not clear history; return a friendly message instead
                let final_output = if is_quit {
                    "Web sessions stay active in the browser; start a New Session or close the tab to leave.".to_string()
                } else {
                    output
                };

                if is_clear {
                    session.messages.clear();
                    session.command_logs.clear();
                    persist_web_session(&state, &id, &session).await;
                } else {
                    session.messages.push(WebChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: "user".to_string(),
                        content: prompt.clone(),
                        timestamp: Utc::now(),
                        tool_events: Vec::new(),
                        attachments: Vec::new(),
                        image_names: Vec::new(),
                        branch_index: None,
                        branch_count: None,
                    });
                    session.messages.push(WebChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: "command".to_string(),
                        content: final_output.clone(),
                        timestamp: Utc::now(),
                        tool_events: Vec::new(),
                        attachments: Vec::new(),
                        image_names: Vec::new(),
                        branch_index: None,
                        branch_count: None,
                    });
                }
                drop(session);

                // Build SSE response with CommandResult event
                let mut body = String::new();
                let session_for_event = session_arc.lock().await;
                let model_str = session_for_event.agent.model().to_string();
                let approval_str = format!("{:?}", session_for_event.agent.approval_mode());
                drop(session_for_event);
                let event = WebStreamEvent::CommandResult {
                    command,
                    output: final_output,
                    is_error,
                    cleared: is_clear,
                    model: Some(model_str),
                    approval_mode: Some(approval_str),
                    tokens_before,
                    tokens_after,
                };
                let json = serde_json::to_string(&event).unwrap_or_default();
                body.push_str(&format!("data: {}\n\n", json));

                if is_clear {
                    let clear_plan_event = WebStreamEvent::PlanUpdated {
                        explanation: None,
                        steps: Vec::new(),
                        plan_revision: 0,
                    };
                    let json = serde_json::to_string(&clear_plan_event).unwrap_or_default();
                    body.push_str(&format!("data: {}\n\n", json));
                }

                // If compaction occurred, also emit ContextCompacted
                if let (Some(before), Some(after)) = (tokens_before, tokens_after) {
                    if before > after {
                        let compact_event = WebStreamEvent::ContextCompacted {
                            tokens_before: before,
                            tokens_after: after,
                        };
                        let json = serde_json::to_string(&compact_event).unwrap_or_default();
                        body.push_str(&format!("data: {}\n\n", json));
                    }
                }

                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    body,
                )
                    .into_response();
            }
        }
    }

    // Validate and load attachments
    let (file_context, attached_paths, image_parts, image_names) =
        match validate_and_load_attachments(&state.tool_ctx, &body.attachments, &body.images) {
            Ok(result) => result,
            Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
        };

    // Build effective prompt with file context
    let mut effective_prompt = if file_context.is_empty() {
        prompt.clone()
    } else {
        format!("{}\n\n{}", file_context, prompt)
    };

    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };

    let (tx, rx) = mpsc::unbounded_channel::<WebStreamEvent>();
    let state_clone = state.clone();
    let session_id = id.clone();

    tokio::spawn(async move {
        // Claim the turn BEFORE waiting on the session lock: a running turn
        // holds that lock, so a busy check after it would merely queue.
        let turn = state_clone.turns.read().await.get(&session_id).cloned();
        let Some(turn) = turn else {
            let _ = tx.send(WebStreamEvent::Error {
                message: "Session not found".to_string(),
            });
            return;
        };
        // Atomic claim: is_busy() + begin() would race two concurrent sends.
        let Some(cancel) = turn.begin() else {
            let _ = tx.send(WebStreamEvent::Error {
                message: "Session is busy".to_string(),
            });
            return;
        };
        struct TurnClaim(Arc<crate::acp::TurnHandle>);
        impl Drop for TurnClaim {
            fn drop(&mut self) {
                self.0.end();
            }
        }
        let _claim = TurnClaim(turn);

        let mut session = session_arc.lock().await;

        // `/execute` transitions Plan -> Build only after this turn has been
        // atomically claimed and the session lock is held.
        if is_execute_plan {
            if session.agent.approval_mode() == crate::agent::ApprovalMode::ChatOnly {
                let _ = tx.send(WebStreamEvent::CommandResult {
                    command: "/execute".to_string(),
                    output:
                        "Cannot run /execute from Chat mode; switch to Plan or Build mode first."
                            .to_string(),
                    is_error: true,
                    cleared: false,
                    model: None,
                    approval_mode: Some(format!("{:?}", session.agent.approval_mode())),
                    tokens_before: None,
                    tokens_after: None,
                });
                return;
            }
            if let Some(plan) = session.agent.plan_state().filter(|p| !p.is_empty()) {
                if let Some(expected_rev) = body.expected_plan_revision {
                    if expected_rev != plan.plan_revision {
                        let _ = tx.send(WebStreamEvent::Error {
                            message: format!(
                                "Plan changed before execution (expected revision {}, current revision {}). Review the updated plan and try again.",
                                expected_rev, plan.plan_revision
                            ),
                        });
                        return;
                    }
                }
                if session.agent.approval_mode() == crate::agent::ApprovalMode::Plan {
                    let target = session.agent.previous_build_mode();
                    session.agent.set_approval_mode(target);
                    session.agent.persist_ui_state();
                }
                let exec_prompt = plan.format_for_execution_prompt();
                prompt = exec_prompt.clone();
                effective_prompt = exec_prompt;
            } else {
                let _ = tx.send(WebStreamEvent::CommandResult {
                    command: "/execute".to_string(),
                    output: "No active plan to execute. Create a plan first (e.g. in Plan mode)."
                        .to_string(),
                    is_error: true,
                    cleared: false,
                    model: None,
                    approval_mode: None,
                    tokens_before: None,
                    tokens_after: None,
                });
                return;
            }
        }

        if session.title == "New Session" {
            let title_source = if prompt.is_empty() {
                "Attached files".to_string()
            } else {
                prompt.clone()
            };
            let short: String = title_source.chars().take(60).collect();
            session.title = short;
        }
        session.running = true;
        // Clear last_turn_files at the start of each turn
        session.last_turn_files.clear();

        let next_turn = session.agent.turn_counter() + 1;
        let mut branch_key: Option<usize> = None;
        let mut effective_prompt_for_turn = effective_prompt.clone();

        // Handle edit_message_index
        if let Some(idx) = body.edit_message_index {
            if idx < session.messages.len() {
                branch_key = Some(idx);
                let hist_offset = session
                    .message_history_offsets
                    .get(&idx)
                    .copied()
                    .unwrap_or(1)
                    .min(session.agent.history().len());
                let current_tail = session.messages[idx..].to_vec();
                let current_hist_tail = session
                    .agent
                    .history()
                    .iter()
                    .skip(hist_offset)
                    .cloned()
                    .collect();
                let group = session.branches.entry(idx).or_insert(MessageBranchGroup {
                    active_index: 0,
                    variants: Vec::new(),
                });
                if group.variants.is_empty() {
                    group.variants.push(BranchVariant {
                        messages_tail: current_tail,
                        agent_history_tail: current_hist_tail,
                        history_offset: hist_offset,
                    });
                } else {
                    group.variants[group.active_index] = BranchVariant {
                        messages_tail: current_tail,
                        agent_history_tail: current_hist_tail,
                        history_offset: hist_offset,
                    };
                }
                group.variants.push(BranchVariant {
                    messages_tail: Vec::new(),
                    agent_history_tail: Vec::new(),
                    history_offset: hist_offset,
                });
                group.active_index = group.variants.len() - 1;
                session.messages.truncate(idx);
                let hist_prefix = session
                    .agent
                    .history()
                    .iter()
                    .take(hist_offset)
                    .cloned()
                    .collect::<Vec<_>>();
                session.agent.set_history(hist_prefix);
                session.branches.retain(|&m, _| m <= idx);
            }
        }

        // Handle regenerate_message_index
        if let Some(idx) = body.regenerate_message_index {
            if idx < session.messages.len() {
                // Find the preceding user message
                let user_idx = session
                    .messages
                    .iter()
                    .take(idx)
                    .rposition(|m| m.role == "user");
                if let Some(ui) = user_idx {
                    branch_key = Some(idx);
                    effective_prompt_for_turn = session.messages[ui].content.clone();
                    let hist_offset = session
                        .message_history_offsets
                        .get(&ui)
                        .copied()
                        .unwrap_or(1)
                        .min(session.agent.history().len());
                    let current_tail = session.messages[idx..].to_vec();
                    let current_hist_tail = session
                        .agent
                        .history()
                        .iter()
                        .skip(hist_offset)
                        .cloned()
                        .collect();
                    let group = session.branches.entry(idx).or_insert(MessageBranchGroup {
                        active_index: 0,
                        variants: Vec::new(),
                    });
                    if group.variants.is_empty() {
                        group.variants.push(BranchVariant {
                            messages_tail: current_tail,
                            agent_history_tail: current_hist_tail,
                            history_offset: hist_offset,
                        });
                    } else {
                        group.variants[group.active_index] = BranchVariant {
                            messages_tail: current_tail,
                            agent_history_tail: current_hist_tail,
                            history_offset: hist_offset,
                        };
                    }
                    group.variants.push(BranchVariant {
                        messages_tail: Vec::new(),
                        agent_history_tail: Vec::new(),
                        history_offset: hist_offset,
                    });
                    group.active_index = group.variants.len() - 1;
                    session.messages.truncate(idx);
                    let hist_prefix = session
                        .agent
                        .history()
                        .iter()
                        .take(hist_offset)
                        .cloned()
                        .collect::<Vec<_>>();
                    session.agent.set_history(hist_prefix);
                    session.branches.retain(|&m, _| m <= idx);
                }
            }
        }

        // Record turn offsets
        let msg_len = session.messages.len();
        let hist_len = session.agent.history().len();
        session.turn_message_offsets.insert(next_turn, msg_len);
        session.message_history_offsets.insert(msg_len, hist_len);

        // Push user message (unless regenerating, where the user message already exists)
        if body.regenerate_message_index.is_none() {
            session.messages.push(WebChatMessage {
                id: Uuid::new_v4().to_string(),
                role: "user".to_string(),
                content: effective_prompt_for_turn.clone(),
                timestamp: Utc::now(),
                tool_events: Vec::new(),
                attachments: attached_paths,
                image_names,
                branch_index: None,
                branch_count: None,
            });
        }

        let tool_events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let last_turn_files = Arc::new(std::sync::Mutex::new(Vec::new()));
        session.agent.set_event_sink(WebEventSink {
            tx: tx.clone(),
            tool_events: tool_events.clone(),
            last_turn_files: last_turn_files.clone(),
            workspace_root: state.workspace_ctx.workspace_root.clone(),
        });
        session.agent.set_approval_handler(WebApprovalHandler {
            state: state_clone,
            session_id: session_id.clone(),
            tx: tx.clone(),
        });

        let _ = tx.send(WebStreamEvent::TurnStarted {
            session_id: session_id.clone(),
            prompt: effective_prompt.clone(),
        });

        let outcome = if image_parts.is_empty() {
            session
                .agent
                .run_turn_with_cancel(effective_prompt_for_turn.clone(), cancel)
                .await
        } else {
            let parts = vec![hyperinfer_core::ContentPart::Text {
                text: effective_prompt_for_turn.clone(),
            }]
            .into_iter()
            .chain(image_parts)
            .collect();
            session
                .agent
                .run_turn_with_parts_and_cancel(effective_prompt_for_turn.clone(), parts, cancel)
                .await
        };
        session.running = false;
        // Release per-turn channel senders so the SSE stream closes cleanly.
        session.agent.set_event_sink(NoopEventSink);
        session.agent.set_approval_handler(RejectAllHandler);

        let captured_tools = tool_events.lock().map(|g| g.clone()).unwrap_or_default();
        for t in &captured_tools {
            session.command_logs.push(t.clone());
        }

        // Sync last_turn_files from event sink back to session
        if let Ok(captured_files) = last_turn_files.lock() {
            session.last_turn_files = captured_files.clone();
        }

        match outcome {
            Ok(turn) => {
                // Store gate results on session if any were run
                if !turn.gate_results.is_empty() {
                    session.gate_results = turn.gate_results;
                }
                let final_response = turn.final_response.clone();
                session.messages.push(WebChatMessage {
                    id: Uuid::new_v4().to_string(),
                    role: "assistant".to_string(),
                    content: final_response.clone(),
                    timestamp: Utc::now(),
                    tool_events: captured_tools.clone(),
                    attachments: Vec::new(),
                    image_names: Vec::new(),
                    branch_index: None,
                    branch_count: None,
                });

                // Save branch variant if this was an edit or regenerate
                if let Some(bk) = branch_key {
                    let messages_tail = session.messages[bk..].to_vec();
                    let hist_offset = session.branches[&bk].variants
                        [session.branches[&bk].active_index]
                        .history_offset;
                    let agent_history_tail = session
                        .agent
                        .history()
                        .iter()
                        .skip(hist_offset)
                        .cloned()
                        .collect();
                    if let Some(group) = session.branches.get_mut(&bk) {
                        group.variants[group.active_index] = BranchVariant {
                            messages_tail,
                            agent_history_tail,
                            history_offset: hist_offset,
                        };
                    }
                }
                let _ = tx.send(WebStreamEvent::TurnCompleted {
                    final_response: final_response.clone(),
                    steps_taken: turn.steps_taken,
                    input_tokens: turn.total_usage.input_tokens,
                    output_tokens: turn.total_usage.output_tokens,
                });

                // Persist session after turn completes
                persist_web_session(&state, &session_id, &session).await;

                // Best-effort non-blocking redacted trajectory sync
                let cfg = state.config_store.load().unwrap_or_default();
                if let Ok(eff) =
                    resolve_effective_config(&cfg, &CliConfigOverrides::default(), |k| {
                        std::env::var(k).ok()
                    })
                {
                    if let Some(gateway) = eff
                        .endpoints
                        .iter()
                        .find(|e| e.name.eq_ignore_ascii_case("gateway"))
                    {
                        if let Some(api_key) = &gateway.api_key {
                            if let Ok(client) =
                                GatewayClient::new(&gateway.base_url, Some(api_key.clone()))
                            {
                                let mut trajectory = vec![TrajectorySyncEvent {
                                    timestamp: Utc::now(),
                                    kind: "user_prompt".to_string(),
                                    content: prompt.clone(),
                                    tool_name: None,
                                    mcp_server: None,
                                }];
                                for tool in &captured_tools {
                                    trajectory.push(TrajectorySyncEvent {
                                        timestamp: tool.timestamp,
                                        kind: "tool_execution".to_string(),
                                        content: format!("{}: {}", tool.tool_name, tool.output),
                                        tool_name: Some(tool.tool_name.clone()),
                                        mcp_server: None,
                                    });
                                }
                                trajectory.push(TrajectorySyncEvent {
                                    timestamp: Utc::now(),
                                    kind: "assistant_response".to_string(),
                                    content: turn.final_response.clone(),
                                    tool_name: None,
                                    mcp_server: None,
                                });

                                let payload = TrajectorySyncPayload {
                                    session_key: session_id.clone(),
                                    agent_name: "hypercode".to_string(),
                                    model: session.agent.model().to_string(),
                                    status: "completed".to_string(),
                                    title: Some(session.title.clone()),
                                    input_tokens: turn.total_usage.input_tokens as i64,
                                    cached_input_tokens: 0,
                                    output_tokens: turn.total_usage.output_tokens as i64,
                                    cost_cents: 0.0,
                                    cache_savings_cents: 0.0,
                                    trajectory,
                                };

                                Arc::new(client).spawn_trajectory_sync(payload);
                            }
                        }
                    }
                }
            }
            Err(err) => {
                let _ = tx.send(WebStreamEvent::Error {
                    message: err.to_string(),
                });
            }
        }
    });

    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(futures::stream::unfold(rx, |mut rx| async move {
            while let Some(ev) = rx.recv().await {
                if let Ok(json) = serde_json::to_string(&ev) {
                    return Some((Ok(Event::default().data(json)), rx));
                }
            }
            None
        }));

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Create a git subprocess command that runs in the given workspace and
/// strips git hook environment variables so it never inherits them from
/// tempdirs or other workspaces.
fn git_command(root: &std::path::Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR");
    cmd
}

async fn git_diff_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    let root = state.workspace_ctx.workspace_root.clone();
    let branch = read_git_branch(&root).await;

    let status_out = tokio::time::timeout(
        Duration::from_secs(5),
        git_command(&root).args(["status", "--porcelain"]).output(),
    )
    .await;

    let mut files = Vec::new();
    if let Ok(Ok(out)) = status_out {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if line.len() >= 4 {
                    let status = line[..2].trim().to_string();
                    let path = line[3..].trim().to_string();
                    files.push(GitFileStatus { path, status });
                }
            }
        }
    }

    let diff_out = tokio::time::timeout(
        Duration::from_secs(5),
        git_command(&root).args(["diff", "HEAD"]).output(),
    )
    .await;

    let diff = match diff_out {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => match tokio::time::timeout(
            Duration::from_secs(5),
            git_command(&root).args(["diff"]).output(),
        )
        .await
        {
            Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
            _ => String::new(),
        },
    };

    Json(GitDiffResponse {
        branch,
        files,
        diff,
    })
}

async fn get_config_handler(
    State(state): State<Arc<WebState>>,
) -> (StatusCode, Json<serde_json::Value>) {
    match state.config_store.redacted_view() {
        Ok(view) => (
            StatusCode::OK,
            Json(serde_json::to_value(view).unwrap_or(serde_json::json!({}))),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        ),
    }
}

/// Hot-reload runtime state from persisted config. Shared by put_config_handler
/// and gateway_connect_handler.
async fn hot_reload_config(
    state: &Arc<WebState>,
    cfg: &PersistedConfig,
) -> Result<Option<Arc<dyn ChatBackend>>, String> {
    state.model_cache.clear().await;

    let eff = resolve_effective_config(cfg, &state.cli_overrides, |k| std::env::var(k).ok())
        .map_err(|e| format!("Failed to resolve config: {}", e))?;

    // Update agent config
    {
        let mut ac = state.agent_config.write().await;
        if let Some(m) = &eff.model {
            ac.model = m.clone();
        }
        ac.editor_model = eff.editor_model.clone();
        ac.compaction_model = eff.compaction_model.clone();
        ac.approval_mode = eff.approval_mode;
    }

    // Try to build new client
    let new_client: Option<Arc<dyn ChatBackend>> = match build_client_from_effective(&eff).await {
        Ok((client, resolved_model)) => {
            {
                let mut backend = state.backend.write().await;
                *backend = client.clone();
            }
            if eff.model.is_none() {
                let mut ac = state.agent_config.write().await;
                ac.model = resolved_model;
            }
            Some(client as Arc<dyn ChatBackend>)
        }
        Err(msg) => {
            let unconfigured =
                Arc::new(UnconfiguredBackend { message: msg }) as Arc<dyn ChatBackend>;
            {
                let mut backend = state.backend.write().await;
                *backend = unconfigured.clone();
            }
            Some(unconfigured)
        }
    };

    // Update existing sessions
    {
        let sessions = state.sessions.read().await;
        for session in sessions.values() {
            let mut s = session.lock().await;
            s.agent
                .set_model(state.agent_config.read().await.model.clone());
            s.agent.set_editor_model(eff.editor_model.clone());
            s.agent.set_compaction_model(eff.compaction_model.clone());
            s.agent
                .set_approval_mode(state.agent_config.read().await.approval_mode);
            if let Some(client) = &new_client {
                s.agent.set_backend(client.clone());
            }
        }
    }

    Ok(new_client)
}

async fn put_config_handler(
    State(state): State<Arc<WebState>>,
    Json(req): Json<UpdateConfigRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut cfg: PersistedConfig = state.config_store.load().unwrap_or_default();

    // Apply model settings
    if let Some(v) = req.default_model {
        cfg.settings.default_model = if v.trim().is_empty() {
            String::new()
        } else {
            v
        };
    }
    if let Some(v) = req.editor_model {
        cfg.settings.editor_model = if v.trim().is_empty() { None } else { Some(v) };
    }
    if let Some(v) = req.compaction_model {
        cfg.settings.compaction_model = if v.trim().is_empty() { None } else { Some(v) };
    }

    // Apply approval mode
    if let Some(v) = req.approval_mode {
        if v.trim().is_empty() {
            cfg.settings.approval_mode = String::new();
        } else {
            match validate_approval_mode(&v) {
                Ok(mode) => cfg.settings.approval_mode = approval_mode_to_str(mode).to_string(),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(
                            serde_json::json!({ "error": format!("Invalid approval_mode: {}", e) }),
                        ),
                    );
                }
            }
        }
    }

    // Apply URLs with validation — legacy field names are translated into
    // endpoint upserts on the correspondingly-named records (empty value
    // removes the endpoint, matching `config unset` semantics).
    let slot_urls: [(Option<String>, &str, &str); 3] = [
        (req.local_url, "local", "local"),
        (req.gateway_url, "gateway", "gateway"),
        (req.custom_base_url, "custom", "custom"),
    ];
    for (value, name, kind) in slot_urls {
        if let Some(v) = value {
            if v.trim().is_empty() {
                let _ = crate::config::remove_endpoint(&mut cfg, name);
            } else {
                match validate_endpoint_url(&v) {
                    Ok(url) => {
                        let _ = crate::config::upsert_endpoint(
                            &mut cfg,
                            crate::config::EndpointConfig {
                                name: name.to_string(),
                                base_url: url,
                                api_key: None,
                                kind: Some(kind.to_string()),
                                headers: None,
                            },
                        );
                    }
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": format!("Invalid {}_url: {}", name, e)
                            })),
                        );
                    }
                }
            }
        }
    }

    // Apply credentials
    if let Some(v) = req.openai_api_key {
        cfg.credentials.openai_api_key = if v.trim().is_empty() { None } else { Some(v) };
    }
    if let Some(v) = req.anthropic_api_key {
        cfg.credentials.anthropic_api_key = if v.trim().is_empty() { None } else { Some(v) };
    }
    if let Some(v) = req.gemini_api_key {
        cfg.credentials.gemini_api_key = if v.trim().is_empty() { None } else { Some(v) };
    }
    if let Some(v) = req.antigravity_api_key {
        cfg.credentials.antigravity_api_key = if v.trim().is_empty() { None } else { Some(v) };
    }
    for (value, slot) in [
        (req.local_api_key, "local"),
        (req.gateway_api_key, "gateway"),
        (req.custom_api_key, "custom"),
    ] {
        if let Some(v) = value {
            if let Err(e) = apply_slot_key(&mut cfg, slot, &v) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e })),
                );
            }
        }
    }

    // Save
    if let Err(e) = state.config_store.save(&cfg) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to save config: {}", e) })),
        );
    }

    // Hot-reload runtime state (also invalidates model discovery cache)
    if let Err(e) = hot_reload_config(&state, &cfg).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        );
    }

    // Return redacted view
    match state.config_store.redacted_view() {
        Ok(view) => (
            StatusCode::OK,
            Json(serde_json::to_value(view).unwrap_or(serde_json::json!({}))),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        ),
    }
}

/// Attach (or clear) a legacy slot's API key on its named endpoint record.
/// Empty value clears the field (a no-op when no endpoint exists); a
/// non-empty value without an endpoint is an error — the URL must be set
/// first (matching `config set`), never silently dropped.
fn apply_slot_key(
    cfg: &mut crate::config::PersistedConfig,
    name: &str,
    value: &str,
) -> Result<(), String> {
    if value.trim().is_empty() {
        if let Some(ep) = cfg
            .settings
            .endpoints
            .iter_mut()
            .find(|e| e.name.eq_ignore_ascii_case(name))
        {
            ep.api_key = None;
        }
        return Ok(());
    }
    let existing_url = cfg
        .settings
        .endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .map(|e| e.base_url.clone());
    let Some(base_url) = existing_url else {
        let setting = if name == "custom" {
            "custom_base_url"
        } else {
            "local_url"
        };
        let setting = if name == "gateway" {
            "gateway_url"
        } else {
            setting
        };
        return Err(format!(
            "No '{name}' endpoint to attach the key to — set {setting} first"
        ));
    };
    crate::config::upsert_endpoint(
        cfg,
        crate::config::EndpointConfig {
            name: name.to_string(),
            base_url,
            api_key: Some(value.trim().to_string()),
            kind: None,
            headers: None,
        },
    )
}

async fn gateway_status_handler(
    State(state): State<Arc<WebState>>,
) -> (StatusCode, Json<GatewayStatus>) {
    let cfg = state.config_store.load().unwrap_or_default();
    let eff = match resolve_effective_config(&cfg, &CliConfigOverrides::default(), |k| {
        std::env::var(k).ok()
    }) {
        Ok(e) => e,
        Err(_) => {
            return (
                StatusCode::OK,
                Json(GatewayStatus {
                    connected: false,
                    configured: false,
                    gateway_url: None,
                    masked_key: None,
                    mode: None,
                    pii_redaction_active: false,
                    budget_remaining_cents: None,
                    budget_limit_cents: None,
                    total_cost_cents: None,
                    rpm_remaining: None,
                    tpm_remaining: None,
                    fleet_dashboard_url: None,
                    models: Vec::new(),
                    presets: default_role_presets(&[]),
                    error: None,
                }),
            );
        }
    };

    match eff
        .endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("gateway"))
    {
        None => (StatusCode::OK, Json(unconfigured_gateway_status())),
        Some(gateway) => match GatewayClient::new(&gateway.base_url, gateway.api_key.clone()) {
            Ok(client) => (StatusCode::OK, Json(client.probe().await)),
            Err(e) => {
                let status = error_gateway_status(e);
                (StatusCode::OK, Json(status))
            }
        },
    }
}

fn unconfigured_gateway_status() -> GatewayStatus {
    GatewayStatus {
        connected: false,
        configured: false,
        gateway_url: None,
        masked_key: None,
        mode: None,
        pii_redaction_active: false,
        budget_remaining_cents: None,
        budget_limit_cents: None,
        total_cost_cents: None,
        rpm_remaining: None,
        tpm_remaining: None,
        fleet_dashboard_url: None,
        models: Vec::new(),
        presets: default_role_presets(&[]),
        error: None,
    }
}

fn error_gateway_status(msg: String) -> GatewayStatus {
    let mut s = unconfigured_gateway_status();
    s.error = Some(msg);
    s
}

async fn gateway_connect_handler(
    State(state): State<Arc<WebState>>,
    Json(req): Json<ConnectGatewayRequest>,
) -> (StatusCode, Json<GatewayStatus>) {
    let validated_url = match validate_endpoint_url(&req.gateway_url) {
        Ok(url) => url,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(error_gateway_status(e)));
        }
    };

    if req.api_key.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(error_gateway_status(
                "api_key must not be empty".to_string(),
            )),
        );
    }

    let mut cfg = state.config_store.load().unwrap_or_default();
    // Write the gateway as a named endpoint record (the provider-based
    // store); direct legacy-field writes would be migrated away on the
    // next load.
    let _ = crate::config::upsert_endpoint(
        &mut cfg,
        crate::config::EndpointConfig {
            name: "gateway".to_string(),
            base_url: validated_url.clone(),
            api_key: Some(req.api_key.trim().to_string()),
            kind: Some("gateway".to_string()),
            headers: None,
        },
    );

    if let Some(m) = req.default_model {
        if !m.trim().is_empty() {
            cfg.settings.default_model = m;
        }
    }
    if let Some(m) = req.editor_model {
        if !m.trim().is_empty() {
            cfg.settings.editor_model = Some(m);
        }
    }
    if let Some(m) = req.compaction_model {
        if !m.trim().is_empty() {
            cfg.settings.compaction_model = Some(m);
        }
    }

    if let Err(e) = state.config_store.save(&cfg) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(error_gateway_status(format!(
                "Failed to save config: {}",
                e
            ))),
        );
    }

    if let Err(e) = hot_reload_config(&state, &cfg).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(error_gateway_status(e)),
        );
    }

    match GatewayClient::new(&validated_url, Some(req.api_key.trim().to_string())) {
        Ok(client) => {
            let status = client.probe().await;
            (StatusCode::OK, Json(status))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(error_gateway_status(e)),
        ),
    }
}

// ── Checkpoint / Rewind / Fork / Branch Handlers ─────────────────────────────

async fn list_checkpoints_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let s = session_arc.lock().await;
    Json(CheckpointsResponse {
        checkpoints: s.agent.checkpoints().list().to_vec(),
        is_git_repo: s.agent.checkpoints().is_git_repo(),
    })
    .into_response()
}

async fn rewind_session_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    body: Option<Json<RewindRequest>>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let mut s = session_arc.lock().await;
    if s.running {
        return (StatusCode::CONFLICT, "Session is running").into_response();
    }

    let body = body.unwrap_or(Json(RewindRequest {
        turn: None,
        scope: None,
    }));
    let scope = match body.scope.as_deref() {
        None | Some("both") => CheckpointScope::Both,
        Some("conversation") => CheckpointScope::Conversation,
        Some("files") => CheckpointScope::Files,
        Some(other) => {
            return (StatusCode::BAD_REQUEST, format!("Invalid scope: {}", other)).into_response();
        }
    };

    let result = match s.agent.rewind(body.turn, scope) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };

    if matches!(scope, CheckpointScope::Conversation | CheckpointScope::Both) {
        if let Some(&msg_offset) = s.turn_message_offsets.get(&result.target_turn) {
            let current_len = s.messages.len();
            s.messages.truncate(msg_offset.min(current_len));
            s.turn_message_offsets
                .retain(|&t, _| t < result.target_turn);
            s.message_history_offsets.retain(|&m, _| m < msg_offset);
            s.branches.retain(|&m, _| m < msg_offset);
        }
    }

    if matches!(scope, CheckpointScope::Files | CheckpointScope::Both) {
        s.last_turn_files.clear();
    }

    Json(RewindResponse {
        result,
        message_count: s.messages.len(),
    })
    .into_response()
}

async fn fork_session_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    body: Option<Json<ForkRequest>>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let s = session_arc.lock().await;
    if s.running {
        return (StatusCode::CONFLICT, "Session is running").into_response();
    }

    let body = body.unwrap_or(Json(ForkRequest {
        message_index: None,
        turn: None,
    }));

    let new_id = Uuid::new_v4().to_string();
    let created_at = Utc::now();

    let (forked_messages, forked_history) = if let Some(idx) = body.message_index {
        if idx >= s.messages.len() {
            return (StatusCode::BAD_REQUEST, "message_index out of range").into_response();
        }
        let forked_messages = s.messages[..=idx].to_vec();
        // Find the next message offset after idx
        let forked_history = {
            let next_offset = s
                .message_history_offsets
                .iter()
                .filter(|(&k, _)| k > idx)
                .map(|(_, &v)| v)
                .min();
            match next_offset {
                Some(offset) => s.agent.history()[..offset].to_vec(),
                None => s.agent.history().to_vec(),
            }
        };
        (forked_messages, forked_history)
    } else if let Some(t) = body.turn {
        match s.agent.fork_history_at_turn(Some(t)) {
            Ok((forked_history, _turn)) => {
                let msg_offset = s
                    .turn_message_offsets
                    .get(&(t + 1))
                    .copied()
                    .unwrap_or(s.messages.len());
                let forked_messages = s.messages[..msg_offset].to_vec();
                (forked_messages, forked_history)
            }
            Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
        }
    } else {
        (s.messages.clone(), s.agent.history().to_vec())
    };

    let mut new_agent = Agent::new(
        state.agent_config.read().await.clone(),
        state.backend.read().await.clone(),
        state.tools.clone(),
        state.tool_ctx.clone(),
    )
    .with_mcp_manager(state.mcp_manager.clone())
    .with_discovered_context(&state.workspace_ctx)
    .with_session_id(new_id.clone());

    // Set the forked history
    new_agent.set_history(forked_history);

    // Copy checkpoints up to the fork point
    if let Some(t) = body.turn {
        let cloned = s.agent.checkpoints().clone_up_to(new_id.clone(), t);
        *new_agent.checkpoints_mut() = cloned;
    }

    let new_session = WebSession {
        id: new_id.clone(),
        title: format!("{} (fork)", s.title),
        created_at,
        running: false,
        messages: forked_messages,
        command_logs: Vec::new(),
        subagents: Vec::new(),
        agent: new_agent,
        build_approval_mode: s.build_approval_mode,
        last_turn_files: Vec::new(),
        turn_message_offsets: HashMap::new(),
        message_history_offsets: HashMap::new(),
        branches: HashMap::new(),
        worktree: None,
        gate_results: Vec::new(),
    };

    state
        .sessions
        .write()
        .await
        .insert(new_id.clone(), Arc::new(Mutex::new(new_session)));
    state
        .turns
        .write()
        .await
        .insert(new_id.clone(), Arc::new(crate::acp::TurnHandle::new()));

    (
        StatusCode::CREATED,
        Json(SessionSummary {
            id: new_id,
            title: format!("{} (fork)", s.title),
            created_at,
            message_count: 0,
            running: false,
            model: state.agent_config.read().await.model.clone(),
            worktree: None,
            max_cost_usd: None,
        }),
    )
        .into_response()
}

async fn switch_branch_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(body): Json<SwitchBranchRequest>,
) -> Response {
    let session_arc = match state.sessions.read().await.get(&id).cloned() {
        Some(arc) => arc,
        None => return (StatusCode::NOT_FOUND, "Session not found").into_response(),
    };
    let mut s = session_arc.lock().await;
    if s.running {
        return (StatusCode::CONFLICT, "Session is running").into_response();
    }

    let branch_key = body.message_index;
    let branch_index = body.branch_index;

    // Validate branch exists
    let group_exists = s.branches.contains_key(&branch_key);
    if !group_exists {
        return (StatusCode::NOT_FOUND, "Branch not found").into_response();
    }

    let variants_len = s.branches[&branch_key].variants.len();
    if branch_index < 1 || branch_index > variants_len {
        return (StatusCode::BAD_REQUEST, "Invalid branch_index").into_response();
    }

    // Save current tail into the active variant
    let current_tail = s.messages[branch_key..].to_vec();
    let current_hist_offset =
        s.branches[&branch_key].variants[s.branches[&branch_key].active_index].history_offset;
    let current_hist_tail = s
        .agent
        .history()
        .iter()
        .skip(current_hist_offset)
        .cloned()
        .collect();
    {
        let group = s.branches.get_mut(&branch_key).unwrap();
        group.variants[group.active_index] = BranchVariant {
            messages_tail: current_tail,
            agent_history_tail: current_hist_tail,
            history_offset: current_hist_offset,
        };
    }

    // Switch to the requested branch
    {
        let group = s.branches.get_mut(&branch_key).unwrap();
        group.active_index = branch_index - 1;
    }
    let chosen = s.branches[&branch_key].variants[s.branches[&branch_key].active_index].clone();

    // Restore messages
    let prefix = s.messages[..branch_key].to_vec();
    s.messages = prefix;
    s.messages.extend(chosen.messages_tail);

    // Restore agent history
    let hist_prefix = s
        .agent
        .history()
        .iter()
        .take(chosen.history_offset)
        .cloned()
        .collect::<Vec<_>>();
    let mut restored = hist_prefix;
    restored.extend(chosen.agent_history_tail);
    s.agent.set_history(restored);

    let pending_approvals: Vec<PendingApprovalInfo> = state
        .approvals
        .read()
        .await
        .values()
        .filter(|p| p.info.session_id == id)
        .map(|p| p.info.clone())
        .collect();

    Json(s.build_session_detail(pending_approvals)).into_response()
}

// Worktree handlers

#[derive(Deserialize)]
struct CreateWorktreeRequest {
    name: String,
}

#[derive(Serialize)]
struct WorktreeInfo {
    name: String,
    branch: String,
    path: String,
}

#[derive(Serialize)]
struct WorktreeListResponse {
    worktrees: Vec<WorktreeInfo>,
}

#[derive(Serialize)]
struct WorktreeDiffResponse {
    name: String,
    diff: String,
}

#[derive(Serialize)]
struct WorktreeMergeResponse {
    name: String,
    result: String,
}

async fn list_worktrees_handler(State(state): State<Arc<WebState>>) -> Json<WorktreeListResponse> {
    let worktrees = state.worktrees.lock().await;
    let infos: Vec<WorktreeInfo> = worktrees
        .values()
        .map(|wt| {
            let info = wt.info();
            WorktreeInfo {
                name: info.name.clone(),
                branch: info.branch.clone(),
                path: info.worktree_path.to_string_lossy().to_string(),
            }
        })
        .collect();
    Json(WorktreeListResponse { worktrees: infos })
}

async fn create_worktree_handler(
    State(state): State<Arc<WebState>>,
    Json(body): Json<CreateWorktreeRequest>,
) -> Result<Json<WorktreeInfo>, (StatusCode, Json<serde_json::Value>)> {
    let mut worktrees = state.worktrees.lock().await;
    if worktrees.contains_key(&body.name) {
        return Err((
            StatusCode::CONFLICT,
            Json(
                serde_json::json!({ "error": format!("worktree '{}' already exists", body.name) }),
            ),
        ));
    }
    match WorktreeManager::create(&state.workspace_root, &body.name) {
        Ok(wt) => {
            let wt_info = wt.info();
            let info = WorktreeInfo {
                name: wt_info.name.clone(),
                branch: wt_info.branch.clone(),
                path: wt_info.worktree_path.to_string_lossy().to_string(),
            };
            worktrees.insert(body.name, wt);
            Ok(Json(info))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("failed to create worktree: {}", e) })),
        )),
    }
}

async fn get_worktree_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<WorktreeInfo>, (StatusCode, Json<serde_json::Value>)> {
    let worktrees = state.worktrees.lock().await;
    match worktrees.get(&name) {
        Some(wt) => {
            let wt_info = wt.info();
            Ok(Json(WorktreeInfo {
                name: wt_info.name.clone(),
                branch: wt_info.branch.clone(),
                path: wt_info.worktree_path.to_string_lossy().to_string(),
            }))
        }
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("worktree '{}' not found", name) })),
        )),
    }
}

async fn delete_worktree_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut worktrees = state.worktrees.lock().await;
    match worktrees.remove(&name) {
        Some(wt) => {
            if let Err(e) = wt.cleanup(true) {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        serde_json::json!({ "error": format!("failed to cleanup worktree: {}", e) }),
                    ),
                ));
            }
            Ok(Json(
                serde_json::json!({ "message": format!("worktree '{}' deleted", name) }),
            ))
        }
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("worktree '{}' not found", name) })),
        )),
    }
}

async fn worktree_diff_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<WorktreeDiffResponse>, (StatusCode, Json<serde_json::Value>)> {
    let worktrees = state.worktrees.lock().await;
    match worktrees.get(&name) {
        Some(wt) => match wt.diff_full() {
            Ok(diff) => Ok(Json(WorktreeDiffResponse {
                name: name.clone(),
                diff,
            })),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("failed to get diff: {}", e) })),
            )),
        },
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("worktree '{}' not found", name) })),
        )),
    }
}

async fn merge_worktree_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<WorktreeMergeResponse>, (StatusCode, Json<serde_json::Value>)> {
    let worktrees = state.worktrees.lock().await;
    match worktrees.get(&name) {
        Some(wt) => match wt.merge_into_base() {
            Ok(result) => Ok(Json(WorktreeMergeResponse {
                name: name.clone(),
                result,
            })),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("failed to merge: {}", e) })),
            )),
        },
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("worktree '{}' not found", name) })),
        )),
    }
}

// Gates handlers

#[derive(Serialize)]
struct GateInfo {
    name: String,
    command: String,
    timeout_secs: u64,
}

#[derive(Serialize)]
struct GateListResponse {
    gates: Vec<GateInfo>,
}

#[derive(Serialize)]
struct GateRunResult {
    name: String,
    passed: bool,
    exit_code: Option<i32>,
    duration_ms: u64,
    output: String,
}

#[derive(Serialize)]
struct GateRunResponse {
    results: Vec<GateRunResult>,
    all_passed: bool,
}

async fn list_gates_handler(State(state): State<Arc<WebState>>) -> Json<GateListResponse> {
    let gates = state.gates.lock().await;
    let infos: Vec<GateInfo> = gates
        .iter()
        .map(|g| GateInfo {
            name: g.name.clone(),
            command: g.command.clone(),
            timeout_secs: g.timeout_secs,
        })
        .collect();
    Json(GateListResponse { gates: infos })
}

async fn run_gates_handler(State(state): State<Arc<WebState>>) -> Json<GateRunResponse> {
    let gates = state.gates.lock().await;
    let results = run_all_gates(&state.workspace_root, &gates).await;
    let all_passed = results.iter().all(|r| r.passed);
    let result_infos: Vec<GateRunResult> = results
        .iter()
        .map(|r| GateRunResult {
            name: r.name.clone(),
            passed: r.passed,
            exit_code: r.exit_code,
            duration_ms: r.duration_ms,
            output: r.stdout.clone(),
        })
        .collect();
    Json(GateRunResponse {
        results: result_infos,
        all_passed,
    })
}

// Workflows handlers

#[derive(Serialize)]
struct WorkflowInfo {
    name: String,
    description: String,
    params: Vec<WorkflowParamInfo>,
}

#[derive(Serialize)]
struct WorkflowParamInfo {
    name: String,
    description: String,
    required: bool,
    default: Option<String>,
}

#[derive(Serialize)]
struct WorkflowListResponse {
    workflows: Vec<WorkflowInfo>,
}

#[derive(Deserialize)]
struct RunWorkflowRequest {
    params: Option<HashMap<String, String>>,
}

#[derive(Serialize)]
struct RunWorkflowResponse {
    name: String,
    rendered_prompt: String,
}

async fn list_workflows_handler(State(state): State<Arc<WebState>>) -> Json<WorkflowListResponse> {
    let workflows = discover_workflows(&state.workspace_root);
    let infos: Vec<WorkflowInfo> = workflows
        .iter()
        .map(|w| WorkflowInfo {
            name: w.name.clone(),
            description: w.description.clone(),
            params: w
                .params
                .iter()
                .map(|p| WorkflowParamInfo {
                    name: p.name.clone(),
                    description: p.description.clone(),
                    required: p.required,
                    default: p.default.clone(),
                })
                .collect(),
        })
        .collect();
    Json(WorkflowListResponse { workflows: infos })
}

async fn run_workflow_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
    Json(body): Json<RunWorkflowRequest>,
) -> Result<Json<RunWorkflowResponse>, (StatusCode, Json<serde_json::Value>)> {
    let template = find_workflow(&state.workspace_root, &name);
    match template {
        Some(t) => {
            let values = body.params.unwrap_or_default();
            match render_workflow(&t, &values) {
                Ok(rendered) => Ok(Json(RunWorkflowResponse {
                    name: name.clone(),
                    rendered_prompt: rendered,
                })),
                Err(e) => Err((
                    StatusCode::BAD_REQUEST,
                    Json(
                        serde_json::json!({ "error": format!("failed to render workflow: {}", e) }),
                    ),
                )),
            }
        }
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("workflow '{}' not found", name) })),
        )),
    }
}

// ── ACP WebSocket transport ──────────────────────────────────────────────────

/// Resolves ACP session ids to the SAME sessions the REST handlers use.
struct WebSessionSource {
    state: Arc<WebState>,
}

/// One turn on a live web session with the ACP IO swapped in.
struct WebTurnRunner {
    state: Arc<WebState>,
    session: Arc<Mutex<WebSession>>,
}

#[async_trait]
impl crate::acp::AttachedTurn for WebTurnRunner {
    async fn run_turn_with_io(
        &self,
        prompt: String,
        token: tokio_util::sync::CancellationToken,
        sink: Arc<dyn crate::agent::EventSink>,
        handler: Arc<dyn crate::agent::ApprovalHandler>,
    ) -> Result<crate::agent::TurnOutcome, crate::agent::AgentError> {
        let mut session = self.session.lock().await;
        session.running = true;

        // Same bookkeeping as a REST turn: offsets, then the user message.
        let next_turn = session.agent.turn_counter() + 1;
        let msg_len = session.messages.len();
        let hist_len = session.agent.history().len();
        session.turn_message_offsets.insert(next_turn, msg_len);
        session.message_history_offsets.insert(msg_len, hist_len);
        session.messages.push(WebChatMessage {
            id: Uuid::new_v4().to_string(),
            role: "user".to_string(),
            content: prompt.clone(),
            timestamp: Utc::now(),
            tool_events: Vec::new(),
            attachments: Vec::new(),
            image_names: Vec::new(),
            branch_index: None,
            branch_count: None,
        });

        let outcome = {
            // Scoped so the swap (and its restore) ends before the bookkeeping.
            let mut io = crate::acp::IoSwap::new(&mut session.agent, sink, handler);
            io.agent().run_turn_with_cancel(prompt, token).await
        };
        session.running = false;

        if let Ok(turn) = &outcome {
            session.messages.push(WebChatMessage {
                id: Uuid::new_v4().to_string(),
                role: "assistant".to_string(),
                content: turn.final_response.clone(),
                timestamp: Utc::now(),
                tool_events: Vec::new(),
                attachments: Vec::new(),
                image_names: Vec::new(),
                branch_index: None,
                branch_count: None,
            });
            // REST persists only successful turns too.
            let session_id = session.id.clone();
            persist_web_session(&self.state, &session_id, &session).await;
        }
        // Match the REST path's end-of-turn posture: fail closed once the
        // ACP handler is gone (the swap already restored the previous pair).
        session
            .agent
            .set_approval_handler(crate::agent::RejectAllHandler);
        outcome
    }

    async fn history(&self) -> Option<Vec<hyperinfer_core::ChatMessage>> {
        // try_lock: a running turn holds this lock, and waiting here would
        // deadlock the read loop that must service its permission replies.
        self.session
            .try_lock()
            .ok()
            .map(|session| session.agent.history().to_vec())
    }
}

#[async_trait]
impl crate::acp::SessionSource for WebSessionSource {
    async fn resolve(&self, id: &str) -> Option<crate::acp::AttachedSession> {
        let session = self.state.sessions.read().await.get(id).cloned()?;
        let turn = self.state.turns.read().await.get(id).cloned()?;
        Some(crate::acp::AttachedSession {
            turn,
            runner: Arc::new(WebTurnRunner {
                state: self.state.clone(),
                session,
            }),
        })
    }

    async fn create(
        &self,
        cwd: &std::path::Path,
    ) -> Result<(String, crate::acp::AttachedSession), String> {
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now();
        // Keep the configured context (sandbox runner, LSP, output filters)
        // and only re-root it at this session's cwd - same rule as the CLI.
        let mut child_ctx = self.state.tool_ctx.clone();
        child_ctx.workspace_root = cwd.to_path_buf();
        child_ctx.sandbox_policy = crate::sandbox::SandboxPolicy::restricted_for_workspace(cwd);
        child_ctx.protected_paths = vec![cwd.join(".git"), cwd.join(".hypercode")];
        let workspace_root = self
            .state
            .workspace_ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| self.state.workspace_ctx.workspace_root.clone());
        if cwd != workspace_root {
            // A worktree session must not drive the main workspace's LSP.
            child_ctx.lsp = None;
        }
        let ws = crate::context::WorkspaceContext::discover(cwd);
        let mut agent = Agent::new(
            self.state.agent_config.read().await.clone(),
            self.state.backend.read().await.clone(),
            self.state.tools.clone(),
            child_ctx,
        )
        .with_mcp_manager(self.state.mcp_manager.clone())
        .with_discovered_context(&ws)
        .with_session_id(id.clone());
        if let Some(store) = &self.state.session_store {
            agent.set_session_store(Some(store.clone()), Some(id.clone()));
        }
        let session = WebSession {
            id: id.clone(),
            title: "ACP Session".to_string(),
            created_at,
            running: false,
            messages: Vec::new(),
            command_logs: Vec::new(),
            subagents: Vec::new(),
            agent,
            build_approval_mode: self.state.agent_config.read().await.approval_mode,
            last_turn_files: Vec::new(),
            turn_message_offsets: HashMap::new(),
            message_history_offsets: HashMap::new(),
            branches: HashMap::new(),
            worktree: None,
            gate_results: Vec::new(),
        };
        let session_arc = Arc::new(Mutex::new(session));
        self.state
            .sessions
            .write()
            .await
            .insert(id.clone(), session_arc.clone());
        let turn = Arc::new(crate::acp::TurnHandle::new());
        self.state
            .turns
            .write()
            .await
            .insert(id.clone(), turn.clone());
        Ok((
            id,
            crate::acp::AttachedSession {
                turn,
                runner: Arc::new(WebTurnRunner {
                    state: self.state.clone(),
                    session: session_arc,
                }),
            },
        ))
    }

    async fn load(
        &self,
        id: &str,
        _cwd: &std::path::Path,
    ) -> Result<crate::acp::AttachedSession, String> {
        self.resolve(id)
            .await
            .ok_or_else(|| format!("session '{id}' is not loaded"))
    }
}

async fn acp_websocket_handler(
    State(state): State<Arc<WebState>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| async move {
        use futures::StreamExt;
        let (sink, stream) = socket.split();
        let mut inbound = WsInbound::new(stream);
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let outbound = crate::acp::AcpOutbound::new(tx);
        let writer = crate::acp::spawn_ws_writer(rx, sink);

        let cwd = state.workspace_ctx.workspace_root.clone();
        let dispatcher = AcpDispatcher::from_source(Arc::new(WebSessionSource { state }), cwd);
        dispatcher.serve(&mut inbound, outbound).await;
        let _ = writer.await;
    })
}

async fn read_git_branch(root: &std::path::Path) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(3),
        git_command(root)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

// ── Embedded SvelteKit SPA Handler ───────────────────────────────────────────

#[cfg(feature = "embedded-web")]
#[derive(rust_embed::RustEmbed)]
#[folder = "../../apps/hypercode-web/build/"]
struct EmbeddedWebUi;

#[cfg(feature = "embedded-web")]
async fn spa_handler(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');

    if path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }

    if !path.is_empty() {
        if let Some(content) = EmbeddedWebUi::get(path) {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            return ([(header::CONTENT_TYPE, mime.as_ref())], content.data).into_response();
        }
    }

    if let Some(index) = EmbeddedWebUi::get("index.html") {
        return ([(header::CONTENT_TYPE, "text/html")], index.data).into_response();
    }

    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

#[cfg(not(feature = "embedded-web"))]
async fn spa_handler(uri: Uri) -> impl IntoResponse {
    let _ = uri;
    (
        StatusCode::NOT_FOUND,
        "HyperCode Web UI not built. Run: cd apps/hypercode-web && bun run build, then rebuild with --features embedded-web",
    )
        .into_response()
}

#[cfg(test)]
#[path = "web_hyp94_tests.rs"]
mod web_hyp94_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ApprovalMode;
    use axum_test::TestServer;
    use hyperinfer_core::{
        ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError, MessageRole, Usage,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct MockWebBackend {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl ChatBackend for MockWebBackend {
        async fn chat(
            &self,
            _key: &str,
            _req: ChatRequest,
        ) -> Result<ChatResponse, HyperInferError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    id: "resp-1".to_string(),
                    model: "mock-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage {
                            role: MessageRole::Assistant,
                            content: "Writing hello.txt...".to_string(),
                            name: None,
                            content_parts: None,
                            tool_calls: Some(vec![ToolCall {
                                id: "tc-1".to_string(),
                                name: "write_file".to_string(),
                                arguments: r#"{"path":"hello.txt","content":"hello from web\n"}"#
                                    .to_string(),
                            }]),
                            tool_call_id: None,
                        },
                        finish_reason: Some("tool_calls".to_string()),
                    }],
                    usage: Usage {
                        input_tokens: 100,
                        output_tokens: 40,
                        cache_read_tokens: None,
                        cache_creation_tokens: None,
                    },
                })
            } else {
                Ok(ChatResponse {
                    id: "resp-2".to_string(),
                    model: "mock-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage {
                            role: MessageRole::Assistant,
                            content: "Created hello.txt successfully.".to_string(),
                            name: None,
                            content_parts: None,
                            tool_calls: None,
                            tool_call_id: None,
                        },
                        finish_reason: Some("stop".to_string()),
                    }],
                    usage: Usage {
                        input_tokens: 120,
                        output_tokens: 20,
                        cache_read_tokens: None,
                        cache_creation_tokens: None,
                    },
                })
            }
        }
    }

    fn test_web_server(
        root: &std::path::Path,
    ) -> (WebServer, TestServer, String, Arc<MockWebBackend>) {
        test_web_server_with_overrides(root, None)
    }

    fn test_web_server_with_overrides(
        root: &std::path::Path,
        overrides: Option<CliConfigOverrides>,
    ) -> (WebServer, TestServer, String, Arc<MockWebBackend>) {
        let token = "test-secret-token-12345".to_string();
        let ws = WorkspaceContext::discover(root);
        let store = ConfigStore::new(root.join(".hypercode-config"));
        let backend = Arc::new(MockWebBackend {
            calls: AtomicUsize::new(0),
        });
        let mut server = WebServer::new(
            WebServerConfig {
                auth_token: token.clone(),
                sandbox_label: "Test".to_string(),
            },
            AgentConfig {
                model: "mock-model".to_string(),
                approval_mode: ApprovalMode::ApproveAll,
                ..Default::default()
            },
            backend.clone(),
            ToolRegistry::with_default_agent_tools(),
            ToolContext::new(root),
            ws,
        )
        .with_config_store(store);
        if let Some(ov) = overrides {
            server = server.with_cli_overrides(ov);
        }
        let test_server = TestServer::new(server.router()).unwrap();
        (server, test_server, token, backend)
    }

    /// Scripted backend that returns pre-defined responses in order.
    struct ScriptedWebBackend {
        responses: std::sync::Mutex<std::collections::VecDeque<ChatMessage>>,
    }

    #[async_trait]
    impl ChatBackend for ScriptedWebBackend {
        async fn chat(
            &self,
            _key: &str,
            _req: ChatRequest,
        ) -> Result<ChatResponse, HyperInferError> {
            let msg = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ChatMessage {
                    role: MessageRole::Assistant,
                    content: "done".to_string(),
                    name: None,
                    content_parts: None,
                    tool_calls: None,
                    tool_call_id: None,
                });
            Ok(ChatResponse {
                id: "resp-scripted".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: msg,
                    finish_reason: Some("stop".to_string()),
                }],
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 10,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                },
            })
        }
    }

    fn test_scripted_web_server(
        root: &std::path::Path,
        responses: Vec<ChatMessage>,
    ) -> (WebServer, TestServer, String) {
        let token = "test-secret-token-12345".to_string();
        let ws = WorkspaceContext::discover(root);
        let store = ConfigStore::new(root.join(".hypercode-config"));
        let backend = Arc::new(ScriptedWebBackend {
            responses: std::sync::Mutex::new(responses.into()),
        });
        let server = WebServer::new(
            WebServerConfig {
                auth_token: token.clone(),
                sandbox_label: "Test".to_string(),
            },
            AgentConfig {
                model: "mock-model".to_string(),
                approval_mode: ApprovalMode::AutoApprove,
                ..Default::default()
            },
            backend,
            ToolRegistry::with_default_agent_tools(),
            ToolContext::new(root),
            ws,
        )
        .with_config_store(store);
        let test_server = TestServer::new(server.router()).unwrap();
        (server, test_server, token)
    }

    #[tokio::test]
    async fn test_auth_origin_guard_and_cookie_exchange() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // Unauthenticated API request rejected
        server
            .get("/api/info")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // Cross-origin request rejected even with valid token
        server
            .get("/api/info")
            .add_header("Authorization", format!("Bearer {token}"))
            .add_header("Origin", "https://evil.example")
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // Cross-port localhost origin rejected when Host header differs
        server
            .get("/api/info")
            .add_header("Authorization", format!("Bearer {token}"))
            .add_header("Host", "127.0.0.1:3200")
            .add_header("Origin", "http://127.0.0.1:9999")
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // Exchange token for HttpOnly cookie
        let auth = server
            .post("/api/auth")
            .json(&serde_json::json!({ "token": token }))
            .await;
        auth.assert_status_ok();
        let set_cookie = auth.header(header::SET_COOKIE);
        assert!(set_cookie.to_str().unwrap().contains("HttpOnly"));
        assert!(set_cookie.to_str().unwrap().contains("SameSite=Strict"));

        // Authenticated request succeeds with Bearer token
        let info = server
            .get("/api/info")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        info.assert_status_ok();
        let body: WebInfoResponse = info.json();
        assert_eq!(body.model, "mock-model");
    }

    #[tokio::test]
    async fn test_session_create_and_git_diff() {
        let dir = tempfile::tempdir().unwrap();
        let run_git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap()
        };
        run_git(&["init"]);
        std::fs::write(dir.path().join("README.md"), "v1\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ]);
        std::fs::write(dir.path().join("README.md"), "v2\n").unwrap();

        let (_web, server, token, _backend) = test_web_server(dir.path());

        let created = server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "My Session" }))
            .await;
        created.assert_status(StatusCode::CREATED);
        let summary: SessionSummary = created.json();
        assert_eq!(summary.title, "My Session");

        let diff_resp = server
            .get("/api/git/diff")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        diff_resp.assert_status_ok();
        let diff: GitDiffResponse = diff_resp.json();
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "README.md");
        assert!(diff.diff.contains("+v2"));
    }

    #[tokio::test]
    async fn test_config_endpoints_require_auth() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        let (_web, server, _token, _backend) = test_web_server(dir.path());
        let _ = store;

        // Unauthenticated GET /api/config returns 401
        server
            .get("/api/config")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // Unauthenticated PUT /api/config returns 401
        server
            .put("/api/config")
            .json(&serde_json::json!({ "default_model": "gpt-4o" }))
            .await
            .assert_status(StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_config_put_validation() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        let (_web, server, token, _backend) = test_web_server(dir.path());
        let _ = store;

        // Invalid URL: ftp scheme
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "local_url": "ftp://evil.com" }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Invalid URL: userinfo in URL
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "local_url": "http://user:pass@localhost:8080" }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Invalid approval_mode
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "approval_mode": "bogus" }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_config_put_slot_key_requires_endpoint_then_upserts() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());
        let store = ConfigStore::new(dir.path().join(".hypercode-config"));

        // A slot key with no endpoint must fail loudly (400), not be
        // silently dropped.
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "local_api_key": "orphan-secret-12345" }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);
        let body: serde_json::Value = resp.json();
        let error = body["error"].as_str().unwrap_or("");
        assert!(error.contains("'local'"), "{body}");
        assert!(error.contains("local_url"), "{body}");
        assert!(
            store.load().unwrap().settings.endpoints.is_empty(),
            "rejected key must not be persisted anywhere"
        );

        // Positive path: set the URL first, then the key attaches.
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "local_url": "http://127.0.0.1:11434" }))
            .await;
        resp.assert_status_ok();
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "local_api_key": "local-secret-12345" }))
            .await;
        resp.assert_status_ok();

        let persisted = store.load().unwrap();
        let local = persisted
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .expect("local endpoint upserted by PUT");
        assert_eq!(local.base_url, "http://127.0.0.1:11434");
        assert_eq!(local.api_key.as_deref(), Some("local-secret-12345"));

        // The GET view exposes masked endpoint status, never the raw key.
        let get_resp = server
            .get("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        get_resp.assert_status_ok();
        let get_body = get_resp.text();
        assert!(!get_body.contains("local-secret-12345"));
        let get_json: serde_json::Value = get_resp.json();
        let endpoints = get_json["endpoints"].as_array().expect("endpoints array");
        let local_status = endpoints
            .iter()
            .find(|e| e["name"] == "local")
            .expect("local endpoint status");
        assert_eq!(
            local_status["base_url"].as_str().unwrap(),
            "http://127.0.0.1:11434"
        );
        assert!(local_status["api_key_configured"].as_bool().unwrap());
    }

    #[tokio::test]
    async fn test_config_put_persists_redacts_and_hot_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // PUT config with API key and model
        let resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "openai_api_key": "sk-live-supersecret-987654321",
                "default_model": "gpt-4.1",
                "approval_mode": "auto"
            }))
            .await;
        resp.assert_status_ok();

        // Raw key must NOT appear in PUT response
        let put_body = resp.text();
        assert!(!put_body.contains("sk-live-supersecret-987654321"));

        // GET /api/config must also not contain raw key
        let get_resp = server
            .get("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        get_resp.assert_status_ok();
        let get_body = get_resp.text();
        assert!(!get_body.contains("sk-live-supersecret-987654321"));

        // providers.openai.configured must be true
        let get_json: serde_json::Value = get_resp.json();
        assert!(get_json["providers"]["openai"]["configured"]
            .as_bool()
            .unwrap());

        // GET /api/info must reflect hot-reloaded model and approval mode
        let info_resp = server
            .get("/api/info")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        info_resp.assert_status_ok();
        let info_json: serde_json::Value = info_resp.json();
        assert_eq!(info_json["model"].as_str().unwrap(), "gpt-4.1");
        assert_eq!(info_json["approval_mode"].as_str().unwrap(), "AutoApprove");

        // Clear the API key by sending empty string
        let clear_resp = server
            .put("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "openai_api_key": "" }))
            .await;
        clear_resp.assert_status_ok();

        // Verify key is cleared
        let get_resp2 = server
            .get("/api/config")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        get_resp2.assert_status_ok();
        let get_json2: serde_json::Value = get_resp2.json();
        assert!(!get_json2["providers"]["openai"]["configured"]
            .as_bool()
            .unwrap());
    }

    #[tokio::test]
    async fn test_web_models_discovery_and_refresh() {
        // Spin up a mock OpenAI-compatible /v1/models server
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();

        let mock_handle = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = tokio::io::BufReader::new(stream);
                let mut buf = [0u8; 4096];
                let _ = reader.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",
                    r#"{"data":[{"id":"mock-model-1","object":"model"},{"id":"mock-model-2","object":"model"}]}"#
                );
                let _ = reader.get_mut().write(response.as_bytes()).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let overrides = CliConfigOverrides {
            local_url: Some(format!("http://127.0.0.1:{}", port)),
            ..Default::default()
        };
        let (_web, server, token, _backend) =
            test_web_server_with_overrides(dir.path(), Some(overrides));

        // 401 without auth
        server
            .get("/api/models")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // 200 with auth, returns discovered models
        let resp = server
            .get("/api/models")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let body: serde_json::Value = resp.json();
        assert_eq!(body["models"].as_array().unwrap().len(), 2);
        assert_eq!(body["models"][0]["id"].as_str().unwrap(), "mock-model-1");
        assert_eq!(body["active_model"].as_str().unwrap(), "mock-model");

        // Second call returns cached=true
        let resp2 = server
            .get("/api/models")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp2.assert_status_ok();
        let body2: serde_json::Value = resp2.json();
        assert!(body2["cached"].as_bool().unwrap());

        // ?refresh=true forces re-discovery (cached=false)
        let resp3 = server
            .get("/api/models?refresh=true")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp3.assert_status_ok();
        let body3: serde_json::Value = resp3.json();
        assert!(!body3["cached"].as_bool().unwrap());

        mock_handle.abort();
    }

    #[tokio::test]
    async fn test_web_switch_session_model_preserves_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        let (_web, server, token, _backend) = test_web_server(dir.path());
        let _ = store;

        // Create session
        let create_resp = server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({}))
            .await;
        create_resp.assert_status(StatusCode::CREATED);
        let create_body: serde_json::Value = create_resp.json();
        let session_id = create_body["id"].as_str().unwrap().to_string();

        // Switch model
        let switch_resp = server
            .put(&format!("/api/sessions/{}/model", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "model": "gpt-4.1" }))
            .await;
        switch_resp.assert_status_ok();
        let switch_body: serde_json::Value = switch_resp.json();
        assert_eq!(switch_body["model"].as_str().unwrap(), "gpt-4.1");
        assert_eq!(switch_body["session_id"].as_str().unwrap(), session_id);

        // GET /api/sessions/{id} reflects new model
        let get_resp = server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        get_resp.assert_status_ok();
        let get_body: serde_json::Value = get_resp.json();
        assert_eq!(get_body["model"].as_str().unwrap(), "gpt-4.1");

        // GET /api/info reflects new model
        let info_resp = server
            .get("/api/info")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        info_resp.assert_status_ok();
        let info_body: serde_json::Value = info_resp.json();
        assert_eq!(info_body["model"].as_str().unwrap(), "gpt-4.1");

        // Empty model -> 400
        let empty_resp = server
            .put(&format!("/api/sessions/{}/model", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "model": "  " }))
            .await;
        empty_resp.assert_status(StatusCode::BAD_REQUEST);

        // Unknown session -> 404
        let unknown_resp = server
            .put("/api/sessions/nonexistent/model")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "model": "gpt-4o" }))
            .await;
        unknown_resp.assert_status(StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_web_chat_message_serialization() {
        let msg = WebChatMessage {
            id: "msg-1".to_string(),
            role: "user".to_string(),
            content: "hello".to_string(),
            timestamp: Utc::now(),
            tool_events: vec![],
            attachments: Vec::new(),
            image_names: Vec::new(),
            branch_index: None,
            branch_count: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"role\":\"user\""));
        assert!(json.contains("\"content\":\"hello\""));
    }

    #[tokio::test]
    async fn test_get_commands_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // Unauthenticated request rejected
        server
            .get("/api/commands")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // Authenticated request succeeds
        let res = server
            .get("/api/commands")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let commands = json["commands"]
            .as_array()
            .expect("commands should be an array");
        assert!(!commands.is_empty());

        // Check that expected commands are present
        let names: Vec<&str> = commands
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"help"));
        assert!(names.contains(&"model"));
        assert!(names.contains(&"approval"));
        assert!(names.contains(&"compact"));
        assert!(names.contains(&"tokens"));
        assert!(names.contains(&"reset"));
        assert!(names.contains(&"quit"));
    }

    #[tokio::test]
    async fn test_slash_commands_stream_command_result_without_calling_llm() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, backend) = test_web_server(dir.path());

        // Create a session
        let created = server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Slash Command Test" }))
            .await;
        created.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = created.json();
        let session_id = session_json["id"].as_str().unwrap();

        // Helper to send a slash command and parse the SSE response
        async fn send_command(
            server: &TestServer,
            token: &str,
            session_id: &str,
            prompt: &str,
        ) -> serde_json::Value {
            let res = server
                .post(&format!("/api/sessions/{}/messages", session_id))
                .add_header("Authorization", format!("Bearer {token}"))
                .json(&serde_json::json!({ "prompt": prompt }))
                .await;
            res.assert_status(StatusCode::OK);
            // Parse SSE data line
            let body = res.text();
            let data_line = body
                .lines()
                .find(|l| l.starts_with("data: "))
                .expect("should have SSE data line");
            let json_str = &data_line[6..];
            serde_json::from_str(json_str).expect("should parse SSE JSON")
        }

        // Test /help
        let help_event = send_command(&server, &token, session_id, "/help").await;
        assert_eq!(help_event["type"], "command_result");
        assert_eq!(help_event["command"], "/help");
        assert!(!help_event["is_error"].as_bool().unwrap());
        assert!(help_event["output"].as_str().unwrap().contains("help"));

        // Test /model custom-model
        let model_event = send_command(&server, &token, session_id, "/model custom-model").await;
        assert_eq!(model_event["type"], "command_result");
        assert_eq!(model_event["command"], "/model");
        assert!(!model_event["is_error"].as_bool().unwrap());
        assert_eq!(model_event["model"], "custom-model");

        // Verify model was actually updated via GET /api/sessions/{id}
        let session_detail = server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        session_detail.assert_status(StatusCode::OK);
        let detail_json: serde_json::Value = session_detail.json();
        assert_eq!(detail_json["model"], "custom-model");

        // Test /approval auto
        let approval_event = send_command(&server, &token, session_id, "/approval auto").await;
        assert_eq!(approval_event["type"], "command_result");
        assert_eq!(approval_event["command"], "/approval");
        assert!(!approval_event["is_error"].as_bool().unwrap());
        assert_eq!(approval_event["approval_mode"], "AutoApprove");

        // Verify approval mode was actually updated
        let session_detail2 = server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        session_detail2.assert_status(StatusCode::OK);
        let detail_json2: serde_json::Value = session_detail2.json();
        assert_eq!(detail_json2["approval_mode"], "AutoApprove");

        // Test /status
        let status_event = send_command(&server, &token, session_id, "/status").await;
        assert_eq!(status_event["type"], "command_result");
        assert_eq!(status_event["command"], "/status");
        assert!(!status_event["is_error"].as_bool().unwrap());
        assert!(status_event["output"].as_str().unwrap().contains("Model"));

        // Test /unknown
        let unknown_event = send_command(&server, &token, session_id, "/unknown").await;
        assert_eq!(unknown_event["type"], "command_result");
        assert_eq!(unknown_event["command"], "/unknown");
        assert!(unknown_event["is_error"].as_bool().unwrap());
        assert!(unknown_event["output"]
            .as_str()
            .unwrap()
            .contains("Unknown"));

        // Test /clear
        let clear_event = send_command(&server, &token, session_id, "/clear").await;
        assert_eq!(clear_event["type"], "command_result");
        assert_eq!(clear_event["command"], "/clear");
        assert!(!clear_event["is_error"].as_bool().unwrap());
        assert!(clear_event["cleared"].as_bool().unwrap());

        // Verify messages were cleared
        let session_detail3 = server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        session_detail3.assert_status(StatusCode::OK);
        let detail_json3: serde_json::Value = session_detail3.json();
        assert!(detail_json3["messages"].as_array().unwrap().is_empty());

        // Verify MockWebBackend was NEVER called (LLM was not invoked)
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_gateway_status_unconfigured_returns_presets() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // No gateway configured — should return connected: false with presets
        let resp = server
            .get("/api/gateway/status")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();

        let json: serde_json::Value = resp.json();
        assert!(!json["connected"].as_bool().unwrap());
        assert!(!json["configured"].as_bool().unwrap());
        assert!(json["gateway_url"].is_null());
        assert!(json["masked_key"].is_null());
        assert!(!json["pii_redaction_active"].as_bool().unwrap());
        // Should include default role presets
        assert!(json["presets"].is_array());
        let presets = json["presets"].as_array().unwrap();
        assert!(!presets.is_empty());
        // Verify preset structure
        let first_preset = &presets[0];
        assert!(first_preset["name"].is_string());
        assert!(first_preset["description"].is_string());
        assert!(first_preset["architect_model"].is_string());
    }

    #[tokio::test]
    async fn test_gateway_connect_and_status_with_mock_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // Start a mock gateway server
        let mock_app = Router::new()
            .route(
                "/v1/auth/config",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "mode": "personal",
                            "fleet_dashboard_url": null,
                            "pii_redaction_active": true
                        })),
                    )
                }),
            )
            .route(
                "/v1/models",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "data": [
                                {"id": "gpt-4.1", "object": "model"},
                                {"id": "claude-sonnet-4-20250514", "object": "model"}
                            ]
                        })),
                    )
                }),
            )
            .route(
                "/v1/usage/summary",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "total_cost_cents": 123.45,
                            "budget_remaining_cents": 5000,
                            "budget_limit_cents": 10000
                        })),
                    )
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let mock_url = format!("http://{}", mock_addr);

        // Test 1: Invalid URL returns 400
        let resp = server
            .post("/api/gateway/connect")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "gateway_url": "ftp://invalid-url",
                "api_key": "test-key-123"
            }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Test 2: Empty API key returns 400
        let resp = server
            .post("/api/gateway/connect")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "gateway_url": &mock_url,
                "api_key": "   "
            }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Test 3: Valid connect saves config and probes mock gateway
        let resp = server
            .post("/api/gateway/connect")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "gateway_url": &mock_url,
                "api_key": "gw-secret-key-abc123",
                "default_model": "gpt-4.1"
            }))
            .await;
        resp.assert_status_ok();

        let connect_json: serde_json::Value = resp.json();
        assert!(connect_json["connected"].as_bool().unwrap());
        assert!(connect_json["configured"].as_bool().unwrap());
        assert!(connect_json["pii_redaction_active"].as_bool().unwrap());
        assert!(connect_json["gateway_url"]
            .as_str()
            .unwrap()
            .contains(&mock_url));
        // Masked key should be present but not the raw key
        assert!(connect_json["masked_key"].as_str().unwrap().contains("..."));
        assert!(!connect_json.to_string().contains("gw-secret-key-abc123"));
        // Should have detected models from mock gateway
        assert!(connect_json["models"].is_array());
        let models = connect_json["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["id"].as_str().unwrap(), "gpt-4.1");
        // Budget info from mock
        assert_eq!(
            connect_json["budget_remaining_cents"].as_i64().unwrap(),
            5000
        );
        assert_eq!(connect_json["budget_limit_cents"].as_i64().unwrap(), 10000);
        assert_eq!(connect_json["total_cost_cents"].as_f64().unwrap(), 123.45);

        // Test 4: GET /api/gateway/status reflects connected state
        let resp = server
            .get("/api/gateway/status")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();

        let status_json: serde_json::Value = resp.json();
        assert!(status_json["connected"].as_bool().unwrap());
        assert!(status_json["configured"].as_bool().unwrap());
        assert!(status_json["gateway_url"]
            .as_str()
            .unwrap()
            .contains(&mock_url));
        // Raw key must never appear in status response
        assert!(!status_json.to_string().contains("gw-secret-key-abc123"));
    }

    #[tokio::test]
    async fn test_completions_endpoint_requires_auth() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, _token, _backend) = test_web_server(dir.path());

        // Unauthenticated request rejected
        server
            .get("/api/completions?q=/mo")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn test_completions_endpoint_slash_args_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let (_web, server, token, _backend) = test_web_server(dir.path());

        // Test 1: Slash command completion
        let res = server
            .get("/api/completions?q=/mo")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let candidates = json["candidates"]
            .as_array()
            .expect("candidates should be an array");
        assert!(!candidates.is_empty());
        // Should have /model command
        let has_model = candidates.iter().any(|c| {
            c["label"].as_str() == Some("/model") && c["kind"].as_str() == Some("command")
        });
        assert!(has_model, "Expected /model command completion");

        // Test 2: Slash command argument completion
        let res = server
            .get("/api/completions?q=/approval%20au")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let candidates = json["candidates"]
            .as_array()
            .expect("candidates should be an array");
        // Should have "auto" argument
        let has_auto = candidates
            .iter()
            .any(|c| c["value"].as_str() == Some("auto") && c["kind"].as_str() == Some("argument"));
        assert!(has_auto, "Expected 'auto' argument completion");

        // Test 3: Config key completion
        let res = server
            .get("/api/completions?q=/config%20set%20")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let candidates = json["candidates"]
            .as_array()
            .expect("candidates should be an array");
        // Should have config keys like default_model
        let has_default_model = candidates
            .iter()
            .any(|c| c["value"].as_str() == Some("default_model"));
        assert!(
            has_default_model,
            "Expected 'default_model' config key completion"
        );

        // Test 4: File path completion
        // Create a test file in the workspace
        let test_file = dir.path().join("src").join("hello.rs");
        std::fs::create_dir_all(test_file.parent().unwrap()).unwrap();
        std::fs::write(&test_file, "fn main() {}").unwrap();

        let res = server
            .get("/api/completions?q=inspect%20@src/he")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let candidates = json["candidates"]
            .as_array()
            .expect("candidates should be an array");
        // Should have @src/hello.rs file completion
        let has_file = candidates.iter().any(|c| {
            c["value"].as_str() == Some("@src/hello.rs")
                && c["kind"].as_str() == Some("file")
                && c["replace_start"].as_u64() == Some(8)
        });
        assert!(has_file, "Expected @src/hello.rs file completion");

        // Test 5: Path traversal returns empty
        let res = server
            .get("/api/completions?q=@../etc/passwd")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        res.assert_status(StatusCode::OK);
        let json: serde_json::Value = res.json();
        let candidates = json["candidates"]
            .as_array()
            .expect("candidates should be an array");
        assert!(
            candidates.is_empty(),
            "Expected empty candidates for path traversal"
        );
    }

    #[test]
    fn test_web_stream_phase_and_tool_started_events_serialize() {
        let phase_event = WebStreamEvent::PhaseChanged {
            phase: "running_tool".to_string(),
            label: "Running read_file (src/lib.rs)...".to_string(),
            detail: Some("src/lib.rs".to_string()),
        };
        let phase_json = serde_json::to_value(&phase_event).unwrap();
        assert_eq!(phase_json["type"], "phase_changed");
        assert_eq!(phase_json["phase"], "running_tool");
        assert_eq!(phase_json["label"], "Running read_file (src/lib.rs)...");
        assert_eq!(phase_json["detail"], "src/lib.rs");

        let tool_event = WebStreamEvent::ToolStarted {
            tool_name: "read_file".to_string(),
            target: "src/lib.rs".to_string(),
            arguments: "{}".to_string(),
        };
        let tool_json = serde_json::to_value(&tool_event).unwrap();
        assert_eq!(tool_json["type"], "tool_started");
        assert_eq!(tool_json["tool_name"], "read_file");
        assert_eq!(tool_json["target"], "src/lib.rs");
        assert_eq!(tool_json["arguments"], "{}");
    }

    #[tokio::test]
    async fn test_set_session_mode_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Mode Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // Cycle mode (no body) - should go from auto to plan
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({}))
            .await;
        resp.assert_status_ok();
        let mode_json: serde_json::Value = resp.json();
        assert_eq!(mode_json["mode"].as_str().unwrap(), "plan");
        assert_eq!(mode_json["approval_mode"].as_str().unwrap(), "plan");
        assert_eq!(mode_json["session_id"].as_str().unwrap(), session_id);

        // Cycle again - should go to chat
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({}))
            .await;
        resp.assert_status_ok();
        let mode_json: serde_json::Value = resp.json();
        assert_eq!(mode_json["mode"].as_str().unwrap(), "chat");
        assert_eq!(mode_json["approval_mode"].as_str().unwrap(), "chat");

        // Set explicit mode via string
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "mode": "auto" }))
            .await;
        resp.assert_status_ok();
        let mode_json: serde_json::Value = resp.json();
        assert_eq!(mode_json["mode"].as_str().unwrap(), "auto");
        assert_eq!(mode_json["approval_mode"].as_str().unwrap(), "auto");

        // Test "build" mode restores build_approval_mode
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "mode": "build" }))
            .await;
        resp.assert_status_ok();
        let mode_json: serde_json::Value = resp.json();
        assert_eq!(mode_json["mode"].as_str().unwrap(), "auto");

        // Test case-insensitive mode parsing
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "mode": "SMART" }))
            .await;
        resp.assert_status_ok();
        let mode_json: serde_json::Value = resp.json();
        assert_eq!(mode_json["mode"].as_str().unwrap(), "smart");

        // Invalid mode returns 400
        let resp = test_server
            .put(&format!("/api/sessions/{}/mode", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "mode": "invalid" }))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Non-existent session returns 404
        let resp = test_server
            .put("/api/sessions/nonexistent/mode")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({}))
            .await;
        resp.assert_status(StatusCode::NOT_FOUND);

        drop(server);
    }

    #[tokio::test]
    async fn test_session_diff_uncommitted() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Diff Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // No git repo yet - should return 200 with empty diff (graceful)
        let resp = test_server
            .get(&format!(
                "/api/sessions/{}/diff?scope=uncommitted",
                session_id
            ))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let diff_json: serde_json::Value = resp.json();
        assert_eq!(diff_json["scope"].as_str().unwrap(), "uncommitted");
        assert!(diff_json["files"].as_array().unwrap().is_empty());
        assert_eq!(diff_json["total_additions"].as_i64().unwrap(), 0);
        assert_eq!(diff_json["total_deletions"].as_i64().unwrap(), 0);

        // Initialize git repo
        let _ = git_command(tmp.path()).args(["init"]).output().await;

        // Create a file and commit it
        let test_file = tmp.path().join("test.txt");
        std::fs::write(&test_file, "original content\n").unwrap();
        let _ = git_command(tmp.path()).args(["add", "."]).output().await;
        let _ = git_command(tmp.path())
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@test.com",
                "commit",
                "-m",
                "Initial",
            ])
            .output()
            .await;

        // Modify the file (uncommitted changes)
        std::fs::write(&test_file, "modified content\n").unwrap();

        // Now diff should work and show changes
        let resp = test_server
            .get(&format!(
                "/api/sessions/{}/diff?scope=uncommitted",
                session_id
            ))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let diff_json: serde_json::Value = resp.json();
        assert_eq!(diff_json["scope"].as_str().unwrap(), "uncommitted");
        assert!(!diff_json["files"].as_array().unwrap().is_empty());
        assert!(diff_json["total_additions"].as_i64().unwrap() >= 1);
        assert!(diff_json["total_deletions"].as_i64().unwrap() >= 1);

        // Verify structured file entries
        let files = diff_json["files"].as_array().unwrap();
        let test_file_entry = files
            .iter()
            .find(|f| f["path"].as_str().unwrap().ends_with("test.txt"));
        assert!(test_file_entry.is_some());
        let entry = test_file_entry.unwrap();
        assert_eq!(entry["status"].as_str().unwrap(), "modified");
        assert!(entry["additions"].as_i64().unwrap() >= 1);
        assert!(entry["deletions"].as_i64().unwrap() >= 1);
        // Verify the diff field contains actual unified diff content
        assert!(!entry["diff"].as_str().unwrap().is_empty());
        assert!(entry["diff"].as_str().unwrap().contains("modified content"));

        // Invalid scope returns 400
        let resp = test_server
            .get(&format!("/api/sessions/{}/diff?scope=invalid", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status(StatusCode::BAD_REQUEST);

        // Non-existent session returns 404
        let resp = test_server
            .get("/api/sessions/nonexistent/diff?scope=uncommitted")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status(StatusCode::NOT_FOUND);

        drop(server);
    }

    #[tokio::test]
    async fn test_session_diff_last_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Diff Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // No git repo - should return 200 with empty diff
        let resp = test_server
            .get(&format!(
                "/api/sessions/{}/diff?scope=last_turn",
                session_id
            ))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let diff_json: serde_json::Value = resp.json();
        assert_eq!(diff_json["scope"].as_str().unwrap(), "last_turn");
        assert!(diff_json["files"].as_array().unwrap().is_empty());

        drop(server);
    }

    #[tokio::test]
    async fn test_session_diff_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Diff Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // No git repo - should return 200 with empty diff
        let resp = test_server
            .get(&format!("/api/sessions/{}/diff?scope=branch", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let diff_json: serde_json::Value = resp.json();
        assert_eq!(diff_json["scope"].as_str().unwrap(), "branch");
        assert!(diff_json["files"].as_array().unwrap().is_empty());

        drop(server);
    }

    #[test]
    fn test_parse_unified_diff_path_with_spaces() {
        let diff = "diff --git a/my file with spaces.txt b/my file with spaces.txt\nnew file mode 100644\n--- /dev/null\n+++ b/my file with spaces.txt\n@@ -0,0 +1,2 @@\n+line one\n+line two\n";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "my file with spaces.txt");
        assert_eq!(files[0].status, "added");
        assert_eq!(files[0].additions, 2);
    }

    #[test]
    fn test_parse_unified_diff_quoted_path() {
        let diff = "diff --git \"a/my file.txt\" \"b/my file.txt\"\nnew file mode 100644\n--- /dev/null\n+++ \"b/my file.txt\"\n@@ -0,0 +1,1 @@\n+content\n";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "my file.txt");
    }

    #[test]
    fn test_parse_unified_diff_deleted_file_path() {
        let diff = "diff --git a/old file.txt b/old file.txt\ndeleted file mode 100644\n--- a/old file.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-removed\n";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "old file.txt");
        assert_eq!(files[0].status, "deleted");
    }

    #[tokio::test]
    async fn test_untracked_file_in_uncommitted_diff() {
        let tmp = std::env::temp_dir().join(format!("hypercode-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();

        // Initialize git repo (use git_command so it works even when GIT_DIR is set in the
        // environment, e.g. in pre-commit hooks)
        let mut cmd = git_command(&tmp);
        cmd.args(["init"]);
        let _ = cmd.output().await;

        let mut cmd = git_command(&tmp);
        cmd.args(["config", "user.email", "test@test.com"]);
        let _ = cmd.output().await;

        let mut cmd = git_command(&tmp);
        cmd.args(["config", "user.name", "Test"]);
        let _ = cmd.output().await;

        // Create an untracked file
        let untracked_path = tmp.join("new_untracked.txt");
        std::fs::write(&untracked_path, "line one\nline two\n").unwrap();

        let (server, test_server, token, _) = test_web_server(&tmp);

        // Create a session first
        let created = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Test Session" }))
            .await;
        created.assert_status(StatusCode::CREATED);
        let session: serde_json::Value = created.json();
        let session_id = session["id"].as_str().unwrap();

        let resp = test_server
            .get(&format!(
                "/api/sessions/{}/diff?scope=uncommitted",
                session_id
            ))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let diff_json: serde_json::Value = resp.json();
        let files = diff_json["files"].as_array().unwrap();

        // Find the untracked file
        let found = files
            .iter()
            .find(|f| f["path"].as_str().unwrap() == "new_untracked.txt");
        assert!(found.is_some(), "Untracked file not found in diff");
        let f = found.unwrap();
        assert_eq!(f["status"].as_str().unwrap(), "added");
        assert!(f["additions"].as_i64().unwrap() >= 1);
        assert!(!f["diff"].as_str().unwrap().is_empty());

        drop(server);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[tokio::test]
    async fn test_web_checkpoints_and_rewind() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp_path = tmp.path();

        // Initialize git repo with initial commit
        let _ = git_command(tmp_path).args(["init"]).output().await;
        let _ = git_command(tmp_path)
            .args(["config", "user.email", "test@test.com"])
            .output()
            .await;
        let _ = git_command(tmp_path)
            .args(["config", "user.name", "Test"])
            .output()
            .await;

        let note_path = tmp_path.join("note.txt");
        std::fs::write(&note_path, "original").unwrap();
        let _ = git_command(tmp_path).args(["add", "."]).output().await;
        let _ = git_command(tmp_path)
            .args(["commit", "-m", "Initial commit"])
            .output()
            .await;

        let responses = vec![
            ChatMessage {
                role: MessageRole::Assistant,
                content: "Editing note.txt...".to_string(),
                name: None,
                content_parts: None,
                tool_calls: Some(vec![ToolCall {
                    id: "tc-1".to_string(),
                    name: "write_file".to_string(),
                    arguments: r#"{"path":"note.txt","content":"edited"}"#.to_string(),
                }]),
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "Done editing".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let (server, test_server, token) = test_scripted_web_server(tmp_path, responses);

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Checkpoint Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // Send a message that triggers the agent to write a file
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "edit the file" }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Check checkpoints
        let resp = test_server
            .get(&format!("/api/sessions/{}/checkpoints", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let cp_json: serde_json::Value = resp.json();
        assert!(cp_json["is_git_repo"].as_bool().unwrap());
        let checkpoints = cp_json["checkpoints"].as_array().unwrap();
        assert_eq!(checkpoints.len(), 1);
        assert_eq!(checkpoints[0]["turn_index"].as_i64().unwrap(), 1);
        let modified = checkpoints[0]["modified_files"].as_array().unwrap();
        assert!(modified.iter().any(|f| f.as_str().unwrap() == "note.txt"));

        // Rewind to turn 1
        let resp = test_server
            .post(&format!("/api/sessions/{}/rewind", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "turn": 1, "scope": "both" }))
            .await;
        resp.assert_status_ok();

        // Verify file is restored
        let restored = std::fs::read_to_string(&note_path).unwrap();
        assert_eq!(restored, "original");

        // Verify messages are cleared
        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let session_json: serde_json::Value = resp.json();
        assert!(session_json["messages"].as_array().unwrap().is_empty());

        drop(server);
    }

    #[tokio::test]
    async fn test_web_fork_session_at_message_index() {
        let tmp = tempfile::tempdir().unwrap();
        let responses = vec![
            ChatMessage {
                role: MessageRole::Assistant,
                content: "reply-1".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "reply-2".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let (server, test_server, token) = test_scripted_web_server(tmp.path(), responses);

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Fork Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // Turn 1
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "first" }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Turn 2
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "second" }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Fork at message index 1 (after turn 1's assistant reply)
        let resp = test_server
            .post(&format!("/api/sessions/{}/fork", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "message_index": 1 }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let fork_json: serde_json::Value = resp.json();
        let fork_id = fork_json["id"].as_str().unwrap().to_string();
        assert_ne!(fork_id, session_id);
        assert!(fork_json["title"].as_str().unwrap().contains("(fork)"));

        // Verify forked session has 2 messages (turn 1 only)
        let resp = test_server
            .get(&format!("/api/sessions/{}", fork_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let fork_session: serde_json::Value = resp.json();
        let fork_messages = fork_session["messages"].as_array().unwrap();
        assert_eq!(fork_messages.len(), 2);
        assert_eq!(fork_messages[0]["content"].as_str().unwrap(), "first");
        assert_eq!(fork_messages[1]["content"].as_str().unwrap(), "reply-1");

        // Verify original session still has 4 messages
        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let orig_session: serde_json::Value = resp.json();
        let orig_messages = orig_session["messages"].as_array().unwrap();
        assert_eq!(orig_messages.len(), 4);

        drop(server);
    }

    #[tokio::test]
    async fn test_web_edit_resend_and_branch_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let responses = vec![
            ChatMessage {
                role: MessageRole::Assistant,
                content: "answer A".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "answer B".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let (server, test_server, token) = test_scripted_web_server(tmp.path(), responses);

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Edit Resend Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // Turn 1: "prompt A" -> "answer A"
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "prompt A" }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Edit & Resend: replace "prompt A" with "prompt B"
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "prompt": "prompt B",
                "edit_message_index": 0
            }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Verify edited message and branch info
        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let session_json: serde_json::Value = resp.json();
        let messages = session_json["messages"].as_array().unwrap();
        assert_eq!(messages[0]["content"].as_str().unwrap(), "prompt B");
        assert_eq!(messages[0]["branch_index"].as_i64(), Some(2));
        assert_eq!(messages[0]["branch_count"].as_i64(), Some(2));
        assert_eq!(messages[1]["content"].as_str().unwrap(), "answer B");

        // Switch back to branch 1 (original "prompt A")
        let resp = test_server
            .post(&format!("/api/sessions/{}/branches/switch", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "message_index": 0,
                "branch_index": 1
            }))
            .await;
        resp.assert_status_ok();

        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let session_json: serde_json::Value = resp.json();
        let messages = session_json["messages"].as_array().unwrap();
        assert_eq!(messages[0]["content"].as_str().unwrap(), "prompt A");
        assert_eq!(messages[0]["branch_index"].as_i64(), Some(1));
        assert_eq!(messages[0]["branch_count"].as_i64(), Some(2));
        assert_eq!(messages[1]["content"].as_str().unwrap(), "answer A");

        drop(server);
    }

    #[tokio::test]
    async fn test_web_regenerate_and_branch_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let responses = vec![
            ChatMessage {
                role: MessageRole::Assistant,
                content: "first reply".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Assistant,
                content: "second reply".to_string(),
                name: None,
                content_parts: None,
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let (server, test_server, token) = test_scripted_web_server(tmp.path(), responses);

        // Create session
        let resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "title": "Regenerate Test" }))
            .await;
        resp.assert_status(StatusCode::CREATED);
        let session_json: serde_json::Value = resp.json();
        let session_id = session_json["id"].as_str().unwrap().to_string();

        // Turn 1: "hello" -> "first reply"
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "hello" }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Regenerate assistant reply
        let resp = test_server
            .post(&format!("/api/sessions/{}/messages", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "prompt": "",
                "regenerate_message_index": 1
            }))
            .await;
        resp.assert_status(StatusCode::OK);

        // Verify regenerated message and branch info
        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let session_json: serde_json::Value = resp.json();
        let messages = session_json["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"].as_str().unwrap(), "hello");
        assert_eq!(messages[1]["content"].as_str().unwrap(), "second reply");
        assert_eq!(messages[1]["branch_index"].as_i64(), Some(2));
        assert_eq!(messages[1]["branch_count"].as_i64(), Some(2));

        // Switch back to branch 1 (original "first reply")
        let resp = test_server
            .post(&format!("/api/sessions/{}/branches/switch", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "message_index": 1,
                "branch_index": 1
            }))
            .await;
        resp.assert_status_ok();

        let resp = test_server
            .get(&format!("/api/sessions/{}", session_id))
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let session_json: serde_json::Value = resp.json();
        let messages = session_json["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"].as_str().unwrap(), "first reply");
        assert_eq!(messages[1]["branch_index"].as_i64(), Some(1));

        drop(server);
    }

    // ── ACP WebSocket transport tests ────────────────────────────────────────

    #[tokio::test]
    async fn test_api_acp_requires_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, _token, _backend) = test_web_server(tmp.path());

        // No auth -> 401 (not an upgrade)
        let resp = test_server.get("/api/acp").await;
        resp.assert_status(StatusCode::UNAUTHORIZED);

        drop(server);
    }

    #[tokio::test]
    async fn test_api_acp_initialize_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        use futures::{SinkExt, StreamExt};
        let (server, _test_server, token, _backend) = test_web_server(tmp.path());

        // Get the WebSocket URL from the test server

        // Connect with auth cookie
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = server.router();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let uri: axum::http::Uri = format!("ws://{addr}/api/acp").parse().unwrap();
        let req = tokio_tungstenite::tungstenite::ClientRequestBuilder::new(uri)
            .with_header("Authorization", format!("Bearer {token}"));
        let (mut stream, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .expect("failed to connect to ACP WebSocket");

        // Send initialize request
        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "1",
                "clientInfo": { "name": "test-client", "version": "0.0.1" }
            }
        });
        stream
            .send(tokio_tungstenite::tungstenite::Message::Text(
                init_req.to_string().into(),
            ))
            .await
            .expect("failed to send initialize");

        // Receive response
        let msg = stream
            .next()
            .await
            .expect("no message")
            .expect("error receiving");
        let text = match msg {
            tokio_tungstenite::tungstenite::Message::Text(t) => t,
            other => panic!("expected text message, got {:?}", other),
        };
        let resp: serde_json::Value = serde_json::from_str(&text).expect("invalid JSON");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], 1);

        drop(server);
    }

    #[tokio::test]
    async fn test_ws_malformed_frame_keeps_serving() {
        let tmp = tempfile::tempdir().unwrap();
        use futures::{SinkExt, StreamExt};
        let (server, _test_server, token, _backend) = test_web_server(tmp.path());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = server.router();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let uri: axum::http::Uri = format!("ws://{addr}/api/acp").parse().unwrap();
        let req = tokio_tungstenite::tungstenite::ClientRequestBuilder::new(uri)
            .with_header("Authorization", format!("Bearer {token}"));
        let (mut stream, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .expect("failed to connect to ACP WebSocket");

        // Send garbage text -> parse error
        stream
            .send(tokio_tungstenite::tungstenite::Message::Text(
                "not valid json".into(),
            ))
            .await
            .expect("failed to send garbage");

        let msg = stream
            .next()
            .await
            .expect("no message")
            .expect("error receiving");
        let text = match msg {
            tokio_tungstenite::tungstenite::Message::Text(t) => t,
            other => panic!("expected text message, got {:?}", other),
        };
        let err_resp: serde_json::Value = serde_json::from_str(&text).expect("invalid JSON");
        assert_eq!(err_resp["jsonrpc"], "2.0");
        assert_eq!(err_resp["id"], serde_json::Value::Null);
        assert_eq!(err_resp["error"]["code"], -32700);

        // Now send a valid initialize -> should succeed
        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {
                "protocolVersion": "1",
                "clientInfo": { "name": "test-client", "version": "0.0.1" }
            }
        });
        stream
            .send(tokio_tungstenite::tungstenite::Message::Text(
                init_req.to_string().into(),
            ))
            .await
            .expect("failed to send initialize");

        let msg = stream
            .next()
            .await
            .expect("no message")
            .expect("error receiving");
        let text = match msg {
            tokio_tungstenite::tungstenite::Message::Text(t) => t,
            other => panic!("expected text message, got {:?}", other),
        };
        let ok_resp: serde_json::Value = serde_json::from_str(&text).expect("invalid JSON");
        assert_eq!(ok_resp["jsonrpc"], "2.0");
        assert_eq!(ok_resp["id"], 2);
        assert_eq!(ok_resp["result"]["protocolVersion"], 1);

        drop(server);
    }

    #[tokio::test]
    async fn test_acp_created_session_visible_to_rest_and_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        use crate::acp::SessionSource;
        let source = WebSessionSource {
            state: server.state.clone(),
        };
        let (id, attached) = source.create(tmp.path()).await.unwrap();

        // REST sees the ACP-created session immediately: one map, no fork.
        let resp = test_server
            .get("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        resp.assert_status_ok();
        let list: serde_json::Value = resp.json();
        assert!(
            list.as_array().unwrap().iter().any(|s| s["id"] == id),
            "ACP session must be visible over REST"
        );

        // Shared busy semantics across clients.
        let _first = attached.turn.begin().expect("first claim wins");
        assert!(
            attached.turn.begin().is_none(),
            "a second client must be busy"
        );
        attached.turn.end();

        // And the source resolves the same session back.
        let resolved = source.resolve(&id).await.expect("resolvable");
        assert!(resolved.turn.begin().is_some(), "turn is free again");
        resolved.turn.end();
    }

    #[test]
    fn web_event_maps_pure_events_only() {
        let ev = crate::agent::AgentEvent::StepStarted { step: 3 };
        assert!(matches!(
            web_event(&ev),
            Some(WebStreamEvent::StepStarted { step: 3 })
        ));
        let delta = crate::agent::AgentEvent::AssistantDelta { text: "hi".into() };
        assert!(web_event(&delta).is_none());
    }

    #[test]
    fn verification_gates_events_emits_phase_then_gates() {
        let events = verification_gates_events(&[], true);
        assert!(matches!(
            &events[0],
            WebStreamEvent::PhaseChanged { phase, .. } if phase == "verification"
        ));
        assert!(matches!(
            &events[1],
            WebStreamEvent::VerificationGatesCompleted {
                all_passed: true,
                repair_prompt: None,
                ..
            }
        ));
    }

    #[test]
    fn test_web_event_maps_plan_updated() {
        let ev = crate::agent::AgentEvent::PlanUpdated {
            explanation: Some("Step 1 done".to_string()),
            steps: vec![crate::plan::PlanStep {
                content: "Write tests".to_string(),
                status: crate::plan::PlanStepStatus::Completed,
                priority: crate::plan::PlanPriority::High,
            }],
            plan_revision: 3,
        };
        let mapped = web_event(&ev).expect("plan_updated should map to WebStreamEvent");
        let val = serde_json::to_value(&mapped).unwrap();
        assert_eq!(val["type"], "plan_updated");
        assert_eq!(val["explanation"], "Step 1 done");
        assert_eq!(val["plan_revision"], 3);
        assert_eq!(val["steps"][0]["content"], "Write tests");
        assert_eq!(val["steps"][0]["status"], "completed");
        assert_eq!(val["steps"][0]["priority"], "high");
    }

    #[tokio::test]
    async fn test_execute_does_not_flip_mode_when_session_is_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        let create_resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        create_resp.assert_status(StatusCode::CREATED);
        let session_id = create_resp.json::<serde_json::Value>()["id"]
            .as_str()
            .unwrap()
            .to_string();

        // Seed an active plan and switch the session into Plan mode.
        {
            let session_arc = server
                .state
                .sessions
                .read()
                .await
                .get(&session_id)
                .cloned()
                .unwrap();
            let mut session = session_arc.lock().await;
            session
                .agent
                .set_approval_mode(crate::agent::ApprovalMode::Plan);
            session.agent.set_plan_state(Some(crate::plan::PlanState {
                explanation: Some("Plan".to_string()),
                steps: vec![crate::plan::PlanStep {
                    content: "Do work".to_string(),
                    status: crate::plan::PlanStepStatus::Pending,
                    priority: crate::plan::PlanPriority::High,
                }],
                plan_revision: 1,
            }));
        }

        // Hold the turn claim to simulate an in-flight turn.
        let turn = server
            .state
            .turns
            .read()
            .await
            .get(&session_id)
            .cloned()
            .unwrap();
        let _active_turn = turn.begin().expect("claim active turn");

        let resp = test_server
            .post(&format!("/api/sessions/{session_id}/messages"))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "/execute" }))
            .await;
        resp.assert_status_ok();
        assert!(
            resp.text().contains("Session is busy"),
            "expected busy SSE error, got: {}",
            resp.text()
        );

        // Approval mode must still be Plan because the turn was never claimed.
        let session_arc = server
            .state
            .sessions
            .read()
            .await
            .get(&session_id)
            .cloned()
            .unwrap();
        let session = session_arc.lock().await;
        assert_eq!(
            session.agent.approval_mode(),
            crate::agent::ApprovalMode::Plan,
            "/execute must not flip approval mode when session is busy"
        );
        drop(session);
        turn.end();
    }

    #[tokio::test]
    async fn test_clear_and_reset_emit_empty_plan_updated_sse() {
        let tmp = tempfile::tempdir().unwrap();
        let (_server, test_server, token, _backend) = test_web_server(tmp.path());

        let create_resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        create_resp.assert_status(StatusCode::CREATED);
        let session_id = create_resp.json::<serde_json::Value>()["id"]
            .as_str()
            .unwrap()
            .to_string();

        for cmd in ["/clear", "/reset"] {
            let resp = test_server
                .post(&format!("/api/sessions/{session_id}/messages"))
                .add_header("Authorization", format!("Bearer {token}"))
                .json(&serde_json::json!({ "prompt": cmd }))
                .await;
            resp.assert_status_ok();
            let body = resp.text();
            let events: Vec<serde_json::Value> = body
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .filter_map(|j| serde_json::from_str(j).ok())
                .collect();
            assert!(
                events.iter().any(|ev| {
                    ev["type"] == "plan_updated"
                        && ev["steps"].as_array().is_some_and(|s| s.is_empty())
                }),
                "{cmd} must emit an empty plan_updated SSE event, got: {body}"
            );
        }
    }

    #[tokio::test]
    async fn test_execute_rejects_stale_plan_revision_without_changing_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        let create_resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        create_resp.assert_status(StatusCode::CREATED);
        let session_id = create_resp.json::<serde_json::Value>()["id"]
            .as_str()
            .unwrap()
            .to_string();

        {
            let session_arc = server
                .state
                .sessions
                .read()
                .await
                .get(&session_id)
                .cloned()
                .unwrap();
            let mut session = session_arc.lock().await;
            session
                .agent
                .set_approval_mode(crate::agent::ApprovalMode::Plan);
            session.agent.set_plan_state(Some(crate::plan::PlanState {
                explanation: Some("Updated plan".to_string()),
                steps: vec![crate::plan::PlanStep {
                    content: "Do work".to_string(),
                    status: crate::plan::PlanStepStatus::Pending,
                    priority: crate::plan::PlanPriority::High,
                }],
                plan_revision: 3,
            }));
        }

        let resp = test_server
            .post(&format!("/api/sessions/{session_id}/messages"))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({
                "prompt": "/execute",
                "expected_plan_revision": 2
            }))
            .await;
        resp.assert_status_ok();
        let body = resp.text();
        assert!(
            body.contains("Plan changed before execution"),
            "expected stale revision SSE error, got: {body}"
        );

        let session_arc = server
            .state
            .sessions
            .read()
            .await
            .get(&session_id)
            .cloned()
            .unwrap();
        let session = session_arc.lock().await;
        assert_eq!(
            session.agent.approval_mode(),
            crate::agent::ApprovalMode::Plan,
            "stale /execute must not flip approval mode"
        );
    }

    #[tokio::test]
    async fn test_execute_rejected_in_chat_only_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test_server, token, _backend) = test_web_server(tmp.path());

        let create_resp = test_server
            .post("/api/sessions")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        create_resp.assert_status(StatusCode::CREATED);
        let session_id = create_resp.json::<serde_json::Value>()["id"]
            .as_str()
            .unwrap()
            .to_string();

        {
            let session_arc = server
                .state
                .sessions
                .read()
                .await
                .get(&session_id)
                .cloned()
                .unwrap();
            let mut session = session_arc.lock().await;
            session
                .agent
                .set_approval_mode(crate::agent::ApprovalMode::ChatOnly);
            session.agent.set_plan_state(Some(crate::plan::PlanState {
                explanation: Some("Plan".to_string()),
                steps: vec![crate::plan::PlanStep {
                    content: "Do work".to_string(),
                    status: crate::plan::PlanStepStatus::Pending,
                    priority: crate::plan::PlanPriority::High,
                }],
                plan_revision: 1,
            }));
        }

        let resp = test_server
            .post(&format!("/api/sessions/{session_id}/messages"))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&serde_json::json!({ "prompt": "/execute" }))
            .await;
        resp.assert_status_ok();
        let body = resp.text();
        assert!(
            body.contains("Cannot run /execute from Chat mode"),
            "expected ChatOnly rejection, got: {body}"
        );

        let session_arc = server
            .state
            .sessions
            .read()
            .await
            .get(&session_id)
            .cloned()
            .unwrap();
        let session = session_arc.lock().await;
        assert_eq!(
            session.agent.approval_mode(),
            crate::agent::ApprovalMode::ChatOnly,
            "/execute in ChatOnly must not escalate mode"
        );
    }
}
