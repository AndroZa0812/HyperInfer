//! ACP (Agent Client Protocol) server-mode dispatcher.
//!
//! `AcpDispatcher` speaks ACP v1 JSON-RPC over a transport pair
//! (`AcpInbound` / `AcpOutbound`): stdio for editors, WebSocket for the
//! HyperCode UI (HYP-131). This module owns the protocol envelope, the
//! session lifecycle, and the turn dispatch, streamed `session/update`
//! mapping, and permission requests (HYP-129/130).
//!
//! Design: docs/superpowers/specs/2026-12-20-acp-server-mode-design.md

use crate::agent::Agent;
use crate::session::SessionStore;
use async_trait::async_trait;
use futures::SinkExt;
use hyperinfer_core::{MessageRole, ToolCall};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// ACP protocol version this server speaks.
pub const ACP_PROTOCOL_VERSION: i64 = 1;

/// ACP protocol version 2 (negotiated when the client requests >= 2).
pub const ACP_PROTOCOL_VERSION_V2: i64 = 2;

/// JSON-RPC error codes used by the dispatcher.
pub mod errors {
    /// Malformed JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// Valid JSON but not a JSON-RPC request.
    pub const INVALID_REQUEST: i64 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Bad parameters (unknown session, confined cwd, ...).
    pub const INVALID_PARAMS: i64 = -32602;
    /// Server-side failure.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// A session already has a running turn.
    pub const SERVER_ERROR_BUSY: i64 = -32000;
    /// Unknown session (ACP v2).
    pub const SESSION_NOT_FOUND: i64 = -32002;
    /// Unsupported protocol version.
    pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
}

/// Inbound half of an ACP transport: one raw JSON-RPC message at a time.
#[async_trait]
pub trait AcpInbound: Send {
    /// Next message, or `None` at end of stream.
    async fn recv(&mut self) -> Option<String>;
}

/// Outbound half, clonable so spawned turn tasks can write responses while
/// the read loop keeps running. A dedicated writer task drains the channel
/// in each transport adapter.
#[derive(Clone)]
pub struct AcpOutbound {
    tx: mpsc::Sender<String>,
}

impl AcpOutbound {
    /// Wrap the channel sender of a transport's writer task.
    pub fn new(tx: mpsc::Sender<String>) -> Self {
        Self { tx }
    }

    /// Queue one raw JSON-RPC message.
    pub async fn send(&self, msg: String) -> Result<(), String> {
        self.tx
            .send(msg)
            .await
            .map_err(|e| format!("outbound closed: {e}"))
    }

    /// Whether the underlying transport writer has closed.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Non-blocking send for the event-sink path: a slow client must never
    /// stall the agent loop. If the channel is full or closed, the chunk is
    /// dropped (the client simply misses it).
    pub fn try_send(&self, msg: String) -> Result<(), String> {
        self.tx.try_send(msg).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => {
                "outbound channel full (chunk dropped)".to_string()
            }
            mpsc::error::TrySendError::Closed(_) => "outbound channel closed".to_string(),
        })
    }
}

/// Event sink that forwards agent events to the ACP client as `session/update`
/// notifications. Uses `try_send` so a slow client never blocks the agent loop.
pub struct AcpEventSink {
    outbound: AcpOutbound,
    session_id: String,
    /// Whether the client advertised HyperCode's extension updates.
    extensions: bool,
    /// Negotiated ACP protocol version (1 = legacy, >= 2 = native v2 events).
    protocol_version: i64,
    /// Tool-call ids already announced: a denied call emits ToolExecuted
    /// without ToolStarted, and ACP tool_call_update may only update an
    /// existing tool call.
    started: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl AcpEventSink {
    pub fn new(outbound: AcpOutbound, session_id: String, extensions: bool) -> Self {
        Self::new_versioned(outbound, session_id, extensions, ACP_PROTOCOL_VERSION)
    }

    pub fn new_versioned(
        outbound: AcpOutbound,
        session_id: String,
        extensions: bool,
        protocol_version: i64,
    ) -> Self {
        Self {
            outbound,
            session_id,
            extensions,
            protocol_version,
            started: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }
}

/// Extension method carrying HyperCode UI events; unknown `_` methods are
/// ignored by ACP peers by spec.
pub const EXTENSION_UPDATE_METHOD: &str = "_hypercode/update";

/// A `_hypercode/update` extension notification carrying a HyperCode UI
/// event.
pub fn extension_notification(session_id: &str, event: &crate::web::WebStreamEvent) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": EXTENSION_UPDATE_METHOD,
        "params": {"sessionId": session_id, "event": event}
    })
    .to_string()
}

impl crate::agent::EventSink for AcpEventSink {
    fn on_event(&self, event: &crate::agent::AgentEvent) {
        if self.protocol_version >= ACP_PROTOCOL_VERSION_V2 {
            match event {
                crate::agent::AgentEvent::SubagentStarted {
                    id,
                    role,
                    profile,
                    model,
                    isolation,
                } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "subagent_update",
                                "subagentId": id,
                                "role": role,
                                "profile": format!("{profile:?}").to_lowercase(),
                                "model": model,
                                "isolation": isolation,
                                "status": "running"
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::SubagentCompleted {
                    id,
                    role,
                    profile,
                    model,
                    steps_taken,
                    usage,
                    is_error,
                    worktree_branch,
                } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "subagent_update",
                                "subagentId": id,
                                "role": role,
                                "profile": format!("{profile:?}").to_lowercase(),
                                "model": model,
                                "status": if *is_error { "failed" } else { "completed" },
                                "stepsTaken": steps_taken,
                                "usage": {
                                    "inputTokens": usage.input_tokens,
                                    "outputTokens": usage.output_tokens
                                },
                                "worktreeBranch": worktree_branch
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::ContextCompacted {
                    tokens_before,
                    tokens_after,
                } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "compaction",
                                "tokensBefore": tokens_before,
                                "tokensAfter": tokens_after
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::VerificationGatesCompleted {
                    results,
                    all_passed,
                } => {
                    let entries: Vec<Value> = results
                        .iter()
                        .map(|r| {
                            json!({
                                "content": r.name,
                                "priority": "medium",
                                "status": if r.passed { "completed" } else { "pending" }
                            })
                        })
                        .collect();
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "plan",
                                "allPassed": all_passed,
                                "entries": entries
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::PhaseChanged { phase, detail } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "session_notice",
                                "kind": "phase_changed",
                                "phase": format!("{phase:?}"),
                                "detail": detail
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::SteerApplied { text } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "session_notice",
                                "kind": "steer_applied",
                                "message": text
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                crate::agent::AgentEvent::CostLimitExceeded {
                    current_cost_usd,
                    max_cost_usd,
                } => {
                    let msg = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "session_notice",
                                "kind": "cost_limit",
                                "currentCostUsd": current_cost_usd,
                                "maxCostUsd": max_cost_usd
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(msg.to_string());
                    return;
                }
                _ => {}
            }
        }
        match event {
            crate::agent::AgentEvent::AssistantDelta { text } => {
                let msg = chunk_notification(&self.session_id, "agent_message_chunk", text);
                let _ = self.outbound.try_send(msg.to_string());
            }
            crate::agent::AgentEvent::ToolStarted { tool_call, target } => {
                let title = if target.is_empty() {
                    tool_call.name.clone()
                } else {
                    format!("{} ({})", tool_call.name, target)
                };
                let msg = notification(
                    "session/update",
                    json!({
                        "sessionId": self.session_id,
                        "update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": tool_call.id,
                            "title": title,
                            "status": "in_progress"
                        }
                    }),
                );
                if self.outbound.try_send(msg.to_string()).is_ok() {
                    // Only count it announced when the client actually got it.
                    if let Ok(mut started) = self.started.lock() {
                        started.insert(tool_call.id.clone());
                    }
                }
            }
            crate::agent::AgentEvent::ToolExecuted { tool_call, output } => {
                let announced = self
                    .started
                    .lock()
                    .map(|mut started| started.remove(&tool_call.id))
                    .unwrap_or(true);
                if !announced {
                    // Never emit an update for a tool call the client has not
                    // seen: announce the (denied) call first.
                    let status = if output.is_error {
                        "failed"
                    } else {
                        "completed"
                    };
                    let announce = notification(
                        "session/update",
                        json!({
                            "sessionId": self.session_id,
                            "update": {
                                "sessionUpdate": "tool_call",
                                "toolCallId": tool_call.id,
                                "title": tool_call.name,
                                "status": status
                            }
                        }),
                    );
                    let _ = self.outbound.try_send(announce.to_string());
                }
                let status = if output.is_error {
                    "failed"
                } else {
                    "completed"
                };
                // Truncate to 4096 bytes on a UTF-8 char boundary.
                let content = truncate_utf8(&output.content, 4096);
                let msg = notification(
                    "session/update",
                    json!({
                        "sessionId": self.session_id,
                        "update": {
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": tool_call.id,
                            "status": status,
                            "content": [
                                {
                                    "type": "content",
                                    "content": {
                                        "type": "text",
                                        "text": content
                                    }
                                }
                            ]
                        }
                    }),
                );
                let _ = self.outbound.try_send(msg.to_string());
            }
            crate::agent::AgentEvent::ContextCompacted { .. } if !self.extensions => {
                let msg = chunk_notification(
                    &self.session_id,
                    "agent_thought_chunk",
                    "context compacted",
                );
                let _ = self.outbound.try_send(msg.to_string());
            }
            crate::agent::AgentEvent::VerificationGatesCompleted {
                results,
                all_passed,
            } if self.extensions => {
                for ev in crate::web::verification_gates_events(results, *all_passed) {
                    let _ = self
                        .outbound
                        .try_send(extension_notification(&self.session_id, &ev));
                }
            }
            _ => {
                if self.extensions && self.protocol_version < ACP_PROTOCOL_VERSION_V2 {
                    if let Some(ev) = crate::web::web_event(event) {
                        let _ = self
                            .outbound
                            .try_send(extension_notification(&self.session_id, &ev));
                    }
                }
            }
        }
    }
}

/// Truncate `s` to at most `max_bytes` bytes, breaking on a UTF-8 char boundary.
fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut byte_idx = max_bytes;
    // Back up to the start of the current UTF-8 codepoint.
    while byte_idx > 0 && (s.as_bytes()[byte_idx] & 0xC0) == 0x80 {
        byte_idx -= 1;
    }
    s[..byte_idx].to_string()
}

/// Build a JSON-RPC request envelope.
pub fn request(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// Build a JSON-RPC success response envelope.
pub fn response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Build a JSON-RPC error response envelope.
pub fn error_response(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message});
    if let Some(d) = data {
        err["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}

/// Build a JSON-RPC notification envelope (no id).
pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// A `session/update` notification carrying a text chunk.
fn chunk_notification(session_id: &str, kind: &str, text: &str) -> Value {
    notification(
        "session/update",
        json!({
            "sessionId": session_id,
            "update": {
                "sessionUpdate": kind,
                "content": {"type": "text", "text": text}
            }
        }),
    )
}

/// Per-session turn state. The cancellation token is minted FRESH for each
/// turn (a cancelled token stays cancelled forever) and lives behind its own
/// lock, outside the agent mutex, so `session/cancel` never waits for a turn.
#[derive(Default)]
pub struct TurnHandle {
    cancel: Mutex<Option<CancellationToken>>,
    busy: AtomicBool,
}

impl TurnHandle {
    /// New idle handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Atomically claim the session for one turn, minting a fresh token.
    /// `None` when a turn is already running.
    pub fn begin(&self) -> Option<CancellationToken> {
        // Hold the token lock across the CAS and the store: a cancel landing
        // anywhere in between must find the token, never None. Lock order is
        // cancel -> busy, the same as end().
        let mut guard = self.cancel.lock().unwrap_or_else(|p| p.into_inner());
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        Some(token)
    }

    /// Whether a turn is running.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// Cancel the active turn, if any (never blocks on the agent).
    pub fn cancel_active(&self) {
        if let Some(token) = self
            .cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            token.cancel();
        }
    }

    /// Replace the active turn's cancellation token with a fresh uncancelled
    /// token while keeping the session busy (used when transitioning directly
    /// into a follow-up prompt queued after cancellation).
    pub fn reset_token(&self) -> CancellationToken {
        let mut guard = self.cancel.lock().unwrap_or_else(|p| p.into_inner());
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        token
    }

    /// Release the turn: clear the token and the busy claim.
    pub fn end(&self) {
        *self.cancel.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.busy.store(false, Ordering::SeqCst);
    }
}

/// Runs one turn on a shared session with the ACP IO installed.
///
/// Implemented by the layer that owns the session (the web server); acp.rs
/// stays decoupled from WebSession internals.
#[async_trait]
pub trait AttachedTurn: Send + Sync {
    /// Run a turn, restoring the previous sink/handler afterwards.
    async fn run_turn_with_io(
        &self,
        prompt: String,
        token: CancellationToken,
        sink: Arc<dyn crate::agent::EventSink>,
        handler: Arc<dyn crate::agent::ApprovalHandler>,
    ) -> Result<crate::agent::TurnOutcome, crate::agent::AgentError>;

    /// The session's conversation for `session/load` replay. `None` when a
    /// turn currently holds the session: the caller must not wait (the read
    /// loop would wedge behind a permission prompt).
    async fn history(&self) -> Option<Vec<hyperinfer_core::ChatMessage>> {
        None
    }

    /// Execute a slash command directly against the live session agent.
    async fn execute_slash_command(&self, _input: &str) -> crate::acp_slash::AcpSlashAction {
        crate::acp_slash::AcpSlashAction::NotHandled
    }
}

/// A session resolved from a shared source: its turn state plus the runner.
#[derive(Clone)]
pub struct AttachedSession {
    /// Turn claim/cancel state, shared with the other clients.
    pub turn: Arc<TurnHandle>,
    /// The turn runner bound to the live agent.
    pub runner: Arc<dyn AttachedTurn>,
}

/// Shared session lookup: the web server implements this over its own map so
/// `/api/acp` and the REST handlers drive the SAME sessions.
#[async_trait]
pub trait SessionSource: Send + Sync {
    /// Resolve an existing session id.
    async fn resolve(&self, id: &str) -> Option<AttachedSession>;
    /// Create a session rooted at `cwd`; returns its id and handle.
    async fn create(&self, cwd: &Path) -> Result<(String, AttachedSession), String>;
    /// Resume a persisted session id.
    async fn load(&self, id: &str, cwd: &Path) -> Result<AttachedSession, String>;
}

/// The JSON-RPC outcome of a finished turn (shared by both prompt paths).
fn turn_reply(
    id: Value,
    outcome: Result<crate::agent::TurnOutcome, crate::agent::AgentError>,
) -> Value {
    match outcome {
        Ok(outcome) => response(
            id,
            json!({
                "stopReason": "end_turn",
                "stepsTaken": outcome.steps_taken,
                "usage": {
                    "inputTokens": outcome.total_usage.input_tokens,
                    "outputTokens": outcome.total_usage.output_tokens
                }
            }),
        ),
        Err(crate::agent::AgentError::Cancelled) => {
            response(id, json!({"stopReason": "cancelled"}))
        }
        Err(crate::agent::AgentError::MaxStepsExceeded { .. }) => {
            response(id, json!({"stopReason": "max_turn_requests"}))
        }
        Err(crate::agent::AgentError::CostLimitExceeded {
            current_cost_usd,
            max_cost_usd,
        }) => error_response(
            id,
            errors::INTERNAL_ERROR,
            "cost limit exceeded",
            Some(
                json!({"kind": "cost_limit", "message": format!("session cost ${current_cost_usd:.4} reached the ${max_cost_usd:.4} limit"), "currentCostUsd": current_cost_usd, "maxCostUsd": max_cost_usd}),
            ),
        ),
        Err(e) => error_response(
            id,
            errors::INTERNAL_ERROR,
            &format!("turn failed: {e}"),
            Some(json!({"kind": "model_error", "message": e.to_string()})),
        ),
    }
}

/// Swaps the ACP sink and approval handler onto an agent for one turn and
/// restores the previous pair on drop (panic and cancellation included).
/// Borrows the agent: the caller already holds its guard, and Drop never locks.
pub struct IoSwap<'a> {
    agent: &'a mut crate::agent::Agent,
    old_sink: Arc<dyn crate::agent::EventSink>,
    old_handler: Arc<dyn crate::agent::ApprovalHandler>,
}

impl<'a> IoSwap<'a> {
    /// Install the ACP IO, capturing what to restore.
    pub fn new(
        agent: &'a mut crate::agent::Agent,
        sink: Arc<dyn crate::agent::EventSink>,
        handler: Arc<dyn crate::agent::ApprovalHandler>,
    ) -> Self {
        let old_sink = agent.swap_event_sink(sink);
        let old_handler = agent.swap_approval_handler(handler);
        Self {
            agent,
            old_sink,
            old_handler,
        }
    }

    /// The agent under the swapped IO.
    pub fn agent(&mut self) -> &mut crate::agent::Agent {
        self.agent
    }
}

impl Drop for IoSwap<'_> {
    fn drop(&mut self) {
        self.agent.swap_event_sink(self.old_sink.clone());
        self.agent.swap_approval_handler(self.old_handler.clone());
    }
}

/// One loaded ACP session: the agent plus its turn handle.
pub struct AcpSession {
    /// The agent, one turn at a time.
    pub agent: tokio::sync::Mutex<Agent>,
    /// Cancellation and busy state, reachable without the agent lock.
    pub turn: TurnHandle,
    /// Session `_meta` patch state (ACP v2).
    pub meta: Mutex<serde_json::Map<String, Value>>,
    /// Queued steering prompts for a running turn (ACP v2).
    pub steer_queue: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// Workspace root the session was created/loaded with.
    pub cwd: PathBuf,
}

/// The six approval modes advertised in ACP v2 `configOptions` / `modes`:
/// `(id, name, description)`.
const APPROVAL_MODE_CATALOG: &[(&str, &str, &str)] = &[
    (
        "auto",
        "Auto Approve",
        "Approve all tool calls without prompting",
    ),
    (
        "smart",
        "Smart Sandbox",
        "Auto-approve read-only and sandboxed tools; prompt for mutations",
    ),
    (
        "mutations",
        "Approve Mutations",
        "Prompt before mutating tools",
    ),
    ("all", "Approve All", "Prompt before every tool call"),
    (
        "plan",
        "Plan",
        "Read-only planning; mutating tools are blocked",
    ),
    (
        "chat",
        "Chat Only",
        "Text-only responses; no tools are sent",
    ),
];

/// Parse an ACP v2 approval-mode id (case-insensitive) into an `ApprovalMode`.
pub(crate) fn parse_approval_mode_id(value: &str) -> Option<crate::agent::ApprovalMode> {
    use crate::agent::ApprovalMode;
    match value.to_ascii_lowercase().as_str() {
        "auto" => Some(ApprovalMode::AutoApprove),
        "smart" => Some(ApprovalMode::SmartSandbox),
        "mutations" => Some(ApprovalMode::ApproveMutations),
        "all" => Some(ApprovalMode::ApproveAll),
        "plan" => Some(ApprovalMode::Plan),
        "chat" => Some(ApprovalMode::ChatOnly),
        _ => None,
    }
}

/// Build an `available_commands_update` notification for `session_id`:
/// slash commands from `SLASH_COMMANDS` plus skills discovered under `cwd`.
pub(crate) fn available_commands_notification(session_id: &str, cwd: &Path) -> Value {
    let mut commands: Vec<Value> = Vec::new();
    for spec in crate::commands::SLASH_COMMANDS {
        let mut entry = json!({
            "name": spec.name.trim_start_matches('/'),
            "description": spec.description,
        });
        if !spec.usage.is_empty() {
            entry["input"] = json!({ "hint": spec.usage });
        }
        commands.push(entry);
    }
    for skill in crate::conventions::list_skills(cwd) {
        commands.push(json!({
            "name": format!("${}", skill.skill.name),
            "description": skill.skill.description,
            "_meta": { "kind": "skill" }
        }));
    }
    notification(
        "session/update",
        json!({
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": commands
            }
        }),
    )
}

/// Apply a `_meta` patch: `null` values remove keys, non-null values insert/overwrite.
pub(crate) fn apply_meta_patch(target: &mut serde_json::Map<String, Value>, patch: &Value) {
    if let Some(obj) = patch.as_object() {
        for (key, value) in obj {
            if value.is_null() {
                target.remove(key);
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

fn validate_kv_entry(field: &str, key: &str, val: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err(format!("invalid {field} entry: empty name"));
    }
    if key.contains('\0') || val.contains('\0') {
        return Err(format!(
            "invalid {field} entry for '{key}': contains null byte"
        ));
    }
    if field == "headers"
        && (key.contains('\r') || key.contains('\n') || val.contains('\r') || val.contains('\n'))
    {
        return Err(format!(
            "invalid {field} entry for '{key}': contains newline character"
        ));
    }
    Ok(())
}

fn parse_kv_pairs(val: Option<&Value>, field: &str) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    let Some(v) = val else {
        return Ok(map);
    };
    if v.is_null() {
        return Ok(map);
    }
    if let Some(arr) = v.as_array() {
        for entry in arr {
            let Some(k) = entry.get("name").and_then(Value::as_str) else {
                return Err(format!("invalid {field} entry: missing 'name'"));
            };
            let Some(val_str) = entry.get("value").and_then(Value::as_str) else {
                return Err(format!("invalid {field} entry for '{k}': missing 'value'"));
            };
            validate_kv_entry(field, k, val_str)?;
            map.insert(k.to_string(), val_str.to_string());
        }
        Ok(map)
    } else if let Some(obj) = v.as_object() {
        for (k, val_v) in obj {
            let Some(val_str) = val_v.as_str() else {
                return Err(format!("invalid {field} value for '{k}': expected string"));
            };
            validate_kv_entry(field, k, val_str)?;
            map.insert(k.clone(), val_str.to_string());
        }
        Ok(map)
    } else {
        Err(format!("{field} must be an array or object"))
    }
}

fn validate_acp_mcp_url(raw_url: &str, name: &str) -> Result<(), String> {
    let parsed = url::Url::parse(raw_url)
        .map_err(|e| format!("invalid URL for MCP server '{name}': {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "unsupported URL scheme '{other}' for MCP server '{name}'"
            ));
        }
    }
    let Some(host) = parsed.host() else {
        return Err(format!("URL for MCP server '{name}' is missing a host"));
    };
    match host {
        url::Host::Ipv4(ip) => {
            if hyperinfer_client::safe_resolver::is_blocked(std::net::IpAddr::V4(ip)) {
                return Err(format!(
                    "URL for client-supplied MCP server '{name}' targets blocked IP address {ip}"
                ));
            }
        }
        url::Host::Ipv6(ip) => {
            if hyperinfer_client::safe_resolver::is_blocked(std::net::IpAddr::V6(ip)) {
                return Err(format!(
                    "URL for client-supplied MCP server '{name}' targets blocked IP address {ip}"
                ));
            }
        }
        url::Host::Domain(domain) => {
            let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
            if normalized == "localhost"
                || normalized.ends_with(".localhost")
                || normalized
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(hyperinfer_client::safe_resolver::is_blocked)
            {
                return Err(format!(
                    "URL for client-supplied MCP server '{name}' targets blocked host '{domain}'"
                ));
            }
        }
    }
    Ok(())
}

/// Parse and validate ACP `params.mcpServers` into `McpServerConfig` entries.
pub(crate) fn parse_acp_mcp_servers(
    params: &Value,
    allow_stdio: bool,
) -> Result<Vec<crate::mcp::McpServerConfig>, String> {
    let Some(raw) = params.get("mcpServers") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(list) = raw.as_array() else {
        return Err("mcpServers must be an array".to_string());
    };
    let mut configs = Vec::with_capacity(list.len());
    for entry in list {
        let Some(obj) = entry.as_object() else {
            return Err("each mcpServers entry must be an object".to_string());
        };
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
        crate::mcp::config::validate_server_name(name)?;
        let transport_type = obj.get("type").and_then(Value::as_str);
        let transport = match transport_type {
            Some("http") | Some("streamable_http") => {
                let url = obj
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                validate_acp_mcp_url(&url, name)?;
                let headers = parse_kv_pairs(obj.get("headers"), "headers")?;
                crate::mcp::McpTransport::StreamableHttp { url, headers }
            }
            Some("sse") => {
                let url = obj
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                validate_acp_mcp_url(&url, name)?;
                let headers = parse_kv_pairs(obj.get("headers"), "headers")?;
                crate::mcp::McpTransport::Sse { url, headers }
            }
            None | Some("stdio") => {
                if !allow_stdio {
                    return Err(format!(
                        "client-supplied stdio MCP server '{name}' is disabled; start HyperCode with --acp-allow-client-stdio or HYPERCODE_ACP_ALLOW_CLIENT_STDIO=1 to opt in"
                    ));
                }
                let command = obj
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut args = Vec::new();
                if let Some(raw_args) = obj.get("args") {
                    if !raw_args.is_null() {
                        let Some(arr) = raw_args.as_array() else {
                            return Err(format!("args for MCP server '{name}' must be an array"));
                        };
                        for a in arr {
                            let Some(s) = a.as_str() else {
                                return Err(format!(
                                    "args for MCP server '{name}' must be strings"
                                ));
                            };
                            if s.contains('\0') {
                                return Err(format!(
                                    "args for MCP server '{name}' contain null byte"
                                ));
                            }
                            args.push(s.to_string());
                        }
                    }
                }
                let env = parse_kv_pairs(obj.get("env"), "env")?;
                crate::mcp::McpTransport::Stdio { command, args, env }
            }
            Some(other) => {
                return Err(format!(
                    "unsupported transport type '{other}' for MCP server '{name}'"
                ));
            }
        };
        crate::mcp::config::validate_transport(&transport)?;
        configs.push(crate::mcp::McpServerConfig {
            name: name.to_string(),
            transport,
            enabled: true,
            // `apply_acp_mcp_servers` spawns the connection task explicitly, so
            // leave `auto_load` false to avoid duplicate startup connections.
            auto_load: false,
        });
    }
    Ok(configs)
}

/// Register client-supplied MCP servers in memory and spawn bounded-timeout
/// background connections so `session/new` never blocks on slow servers.
pub(crate) async fn apply_acp_mcp_servers(
    mcp: Arc<crate::mcp::McpManager>,
    servers: Vec<crate::mcp::McpServerConfig>,
) {
    for mut cfg in servers {
        cfg.auto_load = false;
        let name = cfg.name.clone();
        if let Err(e) = mcp.register_ephemeral_server(cfg).await {
            tracing::warn!("Failed to register ACP MCP server '{}': {}", name, e);
            continue;
        }
        let mcp_clone = mcp.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(Duration::from_secs(15), mcp_clone.connect_server(&name))
                .await
            {
                Ok(Ok(_)) => tracing::info!("ACP MCP server '{}' connected", name),
                Ok(Err(e)) => tracing::warn!("ACP MCP server '{}' connect failed: {}", name, e),
                Err(_) => tracing::warn!("ACP MCP server '{}' connect timed out", name),
            }
        });
    }
}

/// ACP permission request handler: sends `session/request_permission` to the
/// client and waits for the reply. Uses `send` (not `try_send`) so a burst of
/// streamed chunks never silently drops a permission prompt.
pub struct AcpApprovalHandler {
    outbound: AcpOutbound,
    session_id: String,
    pending: Arc<std::sync::Mutex<HashMap<i64, tokio::sync::oneshot::Sender<Value>>>>,
    next_id: Arc<std::sync::atomic::AtomicI64>,
    timeout: Duration,
}

impl AcpApprovalHandler {
    pub fn new(
        outbound: AcpOutbound,
        session_id: String,
        pending: Arc<std::sync::Mutex<HashMap<i64, tokio::sync::oneshot::Sender<Value>>>>,
        next_id: Arc<std::sync::atomic::AtomicI64>,
        timeout: Duration,
    ) -> Self {
        Self {
            outbound,
            session_id,
            pending,
            next_id,
            timeout,
        }
    }
}

#[async_trait]
impl crate::agent::ApprovalHandler for AcpApprovalHandler {
    async fn approve(&self, call: &ToolCall, reason: &str) -> bool {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = tokio::sync::oneshot::channel();

        // Drop guard removes the pending entry on EVERY exit path, including
        // cancellation, timeout, and early return.
        struct PendingGuard<'a> {
            id: i64,
            pending: &'a std::sync::Mutex<HashMap<i64, tokio::sync::oneshot::Sender<Value>>>,
        }
        impl<'a> Drop for PendingGuard<'a> {
            fn drop(&mut self) {
                let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
                map.remove(&self.id);
            }
        }
        {
            let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            map.insert(id, tx);
        }
        let _guard = PendingGuard {
            id,
            pending: &self.pending,
        };

        // Send the permission request. Use send (not try_send) so a burst of
        // streamed chunks never silently drops a permission prompt.
        let params = json!({
            "sessionId": self.session_id,
            "toolCall": {
                "toolCallId": call.id,
                "title": format!("{}: {}", call.name, reason)
            },
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"}
            ]
        });
        let msg = request(
            serde_json::Value::from(id),
            "session/request_permission",
            params,
        );
        // Bound the send too: a connected-but-not-reading client must not
        // block the approval forever (the wait below has its own timeout).
        if !matches!(
            tokio::time::timeout(self.timeout, self.outbound.send(msg.to_string())).await,
            Ok(Ok(()))
        ) {
            // Connection closed or stuck; deny immediately.
            return false;
        }

        // Wait for the reply with timeout.
        let result = tokio::time::timeout(self.timeout, rx).await;
        match result {
            Ok(Ok(reply)) => {
                // Allow only when the reply is {"outcome":{"outcome":"selected","optionId":"allow"}}
                let outcome = reply
                    .get("outcome")
                    .and_then(|o| o.get("outcome"))
                    .and_then(|o| o.as_str());
                let option_id = reply
                    .get("outcome")
                    .and_then(|o| o.get("optionId"))
                    .and_then(|o| o.as_str());
                outcome == Some("selected") && option_id == Some("allow")
            }
            Ok(Err(_)) => false, // channel closed (sender dropped)
            Err(_) => false,     // timeout
        }
    }
}

/// Builds a fresh `Agent` rooted at a workspace path.
pub type AgentFactory = Arc<dyn Fn(PathBuf) -> Agent + Send + Sync>;

/// One selectable model advertised by ACP v2 `configOptions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpModelOption {
    /// Wire value passed to `session/set_config_option` and `Agent::set_model`.
    pub value: String,
    /// Human-readable display label (e.g. `"glm-5.3 (opencode-go)"`).
    pub name: String,
    /// Optional provider/endpoint description (e.g. `"opencode-go"`).
    pub description: Option<String>,
}

impl AcpModelOption {
    pub fn plain(model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            name: model.clone(),
            value: model,
            description: None,
        }
    }
}

/// Routes ACP JSON-RPC messages to session handlers.
pub struct AcpDispatcher {
    factory: AgentFactory,
    store: Option<Arc<SessionStore>>,
    workspace_root: PathBuf,
    sessions: Arc<Mutex<HashMap<String, Arc<AcpSession>>>>,
    /// Pending permission requests awaiting client replies.
    pending: Arc<std::sync::Mutex<HashMap<i64, tokio::sync::oneshot::Sender<Value>>>>,
    /// Shared counter for permission request IDs.
    next_permission_id: Arc<std::sync::atomic::AtomicI64>,
    /// Timeout for permission requests (default 600s).
    permission_timeout: Duration,
    /// Shared session lookup (web mode); None keeps the private map.
    session_source: Option<Arc<dyn SessionSource>>,
    /// Session IDs closed by this connection in `session_source` mode so
    /// subsequent requests on the same connection treat them as closed until
    /// explicitly re-loaded.
    closed_sessions: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Whether the client advertised HyperCode's extension updates.
    client_extensions: Arc<std::sync::atomic::AtomicBool>,
    /// Models advertised to the client (ACP v2).
    available_models: Vec<AcpModelOption>,
    /// Require `initialize` before other methods.
    require_initialize: bool,
    /// Whether `initialize` has succeeded.
    initialized: Arc<AtomicBool>,
    /// Negotiated protocol version (1 by default for legacy callers).
    negotiated_version: Arc<AtomicI64>,
    /// Explicit opt-in required before accepting client-supplied stdio MCP servers.
    allow_client_mcp_stdio: bool,
}

impl AcpDispatcher {
    /// New dispatcher rooted at `workspace_root`.
    pub fn new(
        factory: AgentFactory,
        store: Option<Arc<SessionStore>>,
        workspace_root: PathBuf,
    ) -> Self {
        Self {
            factory,
            store,
            workspace_root,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_permission_id: Arc::new(std::sync::atomic::AtomicI64::new(1)),
            permission_timeout: Duration::from_secs(600),
            session_source: None,
            closed_sessions: Arc::new(Mutex::new(std::collections::HashSet::new())),
            client_extensions: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            available_models: Vec::new(),
            require_initialize: false,
            initialized: Arc::new(AtomicBool::new(false)),
            negotiated_version: Arc::new(AtomicI64::new(ACP_PROTOCOL_VERSION)),
            allow_client_mcp_stdio: false,
        }
    }

    pub fn with_allow_client_mcp_stdio(mut self, allow: bool) -> Self {
        self.allow_client_mcp_stdio = allow;
        self
    }

    pub fn with_available_models(mut self, models: Vec<String>) -> Self {
        self.available_models = models.into_iter().map(AcpModelOption::plain).collect();
        self
    }

    pub fn with_model_options(mut self, models: Vec<AcpModelOption>) -> Self {
        self.available_models = models;
        self
    }

    pub fn with_require_initialize(mut self, require: bool) -> Self {
        self.require_initialize = require;
        self
    }

    fn is_v2(&self) -> bool {
        self.negotiated_version.load(Ordering::SeqCst) >= ACP_PROTOCOL_VERSION_V2
    }

    fn unknown_session_code(&self) -> i64 {
        if self.is_v2() {
            errors::SESSION_NOT_FOUND
        } else {
            errors::INVALID_PARAMS
        }
    }

    /// ACP v2 `configOptions` for the model and approval mode.
    fn build_config_options(
        &self,
        current_model: &str,
        current_mode: crate::agent::ApprovalMode,
    ) -> Value {
        Self::build_config_options_from(&self.available_models, current_model, current_mode)
    }

    fn build_config_options_from(
        available_models: &[AcpModelOption],
        current_model: &str,
        current_mode: crate::agent::ApprovalMode,
    ) -> Value {
        let mut models: Vec<AcpModelOption> = Vec::new();
        for m in available_models {
            if !m.value.is_empty() && !models.iter().any(|x| x.value == m.value) {
                models.push(m.clone());
            }
        }
        if !current_model.is_empty() && !models.iter().any(|x| x.value == current_model) {
            models.push(AcpModelOption::plain(current_model));
        }
        let model_options: Vec<Value> = models
            .iter()
            .map(|m| {
                let mut obj = json!({ "value": m.value, "name": m.name });
                if let Some(desc) = &m.description {
                    obj["description"] = json!(desc);
                }
                obj
            })
            .collect();
        json!([
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": current_model,
                "options": model_options
            },
            {
                "id": "mode",
                "name": "Approval Mode",
                "category": "mode",
                "type": "select",
                "currentValue": crate::config::approval_mode_to_str(current_mode),
                "options": APPROVAL_MODE_CATALOG.iter().map(|(id, name, _)| json!({ "value": id, "name": name })).collect::<Vec<Value>>()
            }
        ])
    }

    /// ACP v2 `modes` object for the current approval mode.
    fn build_modes(current_mode: crate::agent::ApprovalMode) -> Value {
        json!({
            "currentModeId": crate::config::approval_mode_to_str(current_mode),
            "availableModes": APPROVAL_MODE_CATALOG.iter().map(|(id, name, description)| {
                json!({ "id": id, "name": name, "description": description })
            }).collect::<Vec<Value>>()
        })
    }

    #[cfg(test)]
    pub fn with_permission_timeout(mut self, timeout: Duration) -> Self {
        self.permission_timeout = timeout;
        self
    }

    /// A dispatcher that only ever resolves through a shared source (no
    /// local factory): the web `/api/acp` connection.
    pub fn from_source(source: Arc<dyn SessionSource>, workspace_root: PathBuf) -> Self {
        let mut dispatcher = Self::new(
            Arc::new(|_cwd: PathBuf| {
                unreachable!("source-backed dispatcher never uses its factory")
            }),
            None,
            workspace_root,
        );
        dispatcher.session_source = Some(source);
        dispatcher
    }

    /// Resolve sessions through a shared source (the web server's map) so
    /// `/api/acp` and the REST handlers drive the SAME sessions.
    pub fn with_session_source(mut self, source: Arc<dyn SessionSource>) -> Self {
        self.session_source = Some(source);
        self
    }

    #[cfg(test)]
    pub fn pending_len(&self) -> usize {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// Serve messages until the inbound stream ends.
    ///
    /// On close every active turn is cancelled and pending permission requests
    /// are dropped, so their handlers resolve deny.
    pub async fn serve<I: AcpInbound>(&self, inbound: &mut I, outbound: AcpOutbound) {
        // Turns started by THIS connection only: the shared web map may hold
        // other clients' turns, which one socket's close must never cancel.
        let connection_turns: Arc<Mutex<HashMap<String, CancellationToken>>> =
            Arc::new(Mutex::new(HashMap::new()));
        while let Some(line) = inbound.recv().await {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle_line(&line, &outbound, &connection_turns).await {
                if outbound.send(reply.to_string()).await.is_err() {
                    break;
                }
            }
        }
        let sessions: Vec<Arc<AcpSession>> = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for session in sessions {
            session.turn.cancel_active();
        }
        // This connection's detached turns (never another client's).
        let tokens: HashMap<String, CancellationToken> = {
            let mut guard = connection_turns.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *guard)
        };
        for (_, token) in tokens {
            token.cancel();
        }
        // Clear pending permission requests (dropping senders denies awaiting handlers).
        let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        map.clear();
    }

    async fn handle_line(
        &self,
        line: &str,
        outbound: &AcpOutbound,
        connection_turns: &Arc<Mutex<HashMap<String, CancellationToken>>>,
    ) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_response(
                    Value::Null,
                    errors::PARSE_ERROR,
                    &format!("parse error: {e}"),
                    None,
                ))
            }
        };
        if msg.is_array() {
            return Some(error_response(
                Value::Null,
                errors::INVALID_REQUEST,
                "batch requests are not supported",
                None,
            ));
        }
        let strict_envelope =
            self.is_v2() || msg.get("method").and_then(Value::as_str) == Some("initialize");
        if msg.get("method").is_some()
            && (msg.get("id") == Some(&Value::Null)
                || (strict_envelope
                    && (msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                        || !matches!(
                            msg.get("id"),
                            None | Some(Value::String(_) | Value::Number(_))
                        ))))
        {
            return Some(error_response(
                Value::Null,
                errors::INVALID_REQUEST,
                "invalid request envelope",
                None,
            ));
        }
        let method = match msg.get("method").and_then(|m| m.as_str()) {
            Some(m) => m.to_string(),
            None => {
                // A message carrying result/error is a RESPONSE to a request we
                // made (permission replies land here in HYP-130): never answer
                // it with an error. Anything else is an invalid request.
                if msg.get("result").is_some() || msg.get("error").is_some() {
                    // Check if this is a permission reply we're waiting for.
                    if let Some(id_val) = msg.get("id") {
                        if let Some(id) = id_val.as_i64() {
                            let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(tx) = map.remove(&id) {
                                // Deliver the result; an error reply resolves as
                                // Null, which the handler treats as deny.
                                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(result);
                            }
                        }
                    }
                    return None;
                }
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                return Some(error_response(
                    id,
                    errors::INVALID_REQUEST,
                    "missing method",
                    None,
                ));
            }
        };
        // JSON-RPC: notifications (no id) never receive a response.
        let is_request = msg.get("id").is_some();
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        if self.require_initialize
            && !self.initialized.load(Ordering::SeqCst)
            && method != "initialize"
        {
            if is_request {
                return Some(error_response(
                    id,
                    errors::INVALID_REQUEST,
                    "server not initialized",
                    None,
                ));
            }
            return None;
        }
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let reply = match method.as_str() {
            "initialize" => Some(self.handle_initialize(id, params)),
            "session/new" => Some(self.handle_session_new(id, params, outbound).await),
            "session/load" => self.handle_session_load(id, params, outbound, false).await,
            "session/resume" if self.is_v2() => {
                self.handle_session_load(id, params, outbound, true).await
            }
            "session/list" if self.is_v2() => Some(self.handle_session_list(id, params)),
            "session/set_config_option" if self.is_v2() => {
                Some(self.handle_set_config_option(id, params, outbound).await)
            }
            "session/prompt" => {
                self.handle_session_prompt(id, params, outbound, is_request, connection_turns)
                    .await
            }
            "session/close" => Some(
                self.handle_session_close(id, params, connection_turns)
                    .await,
            ),
            // session/cancel is a NOTIFICATION: no response is written.
            "session/cancel" => {
                self.handle_session_cancel(params).await;
                None
            }
            _ => Some(error_response(
                id,
                errors::METHOD_NOT_FOUND,
                &format!("unknown method: {method}"),
                None,
            )),
        };
        if is_request {
            reply
        } else {
            None
        }
    }

    fn handle_initialize(&self, id: Value, params: Value) -> Value {
        let extensions = params
            .get("clientCapabilities")
            .and_then(|c| c.get("_meta"))
            .and_then(|m| m.get("hypercode"))
            .and_then(|h| h.get("extensions"))
            .and_then(|e| e.as_array())
            .map(|list| {
                list.iter()
                    .any(|v| v.as_str() == Some(EXTENSION_UPDATE_METHOD))
            })
            .unwrap_or(false);
        let negotiated: i64 = match params.get("protocolVersion") {
            None | Some(Value::Null) => ACP_PROTOCOL_VERSION,
            Some(Value::Number(n)) => match n.as_i64() {
                Some(v) if v >= ACP_PROTOCOL_VERSION_V2 => ACP_PROTOCOL_VERSION_V2,
                Some(1) => ACP_PROTOCOL_VERSION,
                _ => {
                    return error_response(
                        id,
                        errors::UNSUPPORTED_PROTOCOL_VERSION,
                        "unsupported protocol version",
                        Some(json!({"supportedVersions": [1, 2]})),
                    )
                }
            },
            Some(Value::String(s)) => match s.parse::<i64>() {
                Ok(v) if v >= ACP_PROTOCOL_VERSION_V2 => ACP_PROTOCOL_VERSION_V2,
                Ok(1) => ACP_PROTOCOL_VERSION,
                _ => {
                    return error_response(
                        id,
                        errors::UNSUPPORTED_PROTOCOL_VERSION,
                        "unsupported protocol version",
                        Some(json!({"supportedVersions": [1, 2]})),
                    )
                }
            },
            Some(_) => {
                return error_response(
                    id,
                    errors::UNSUPPORTED_PROTOCOL_VERSION,
                    "unsupported protocol version",
                    Some(json!({"supportedVersions": [1, 2]})),
                )
            }
        };
        // Source-backed dispatchers (WebSocket /api/acp) only implement v1
        // semantics today; cap negotiation at v1 so clients never negotiate v2
        // features (steering, configOptions, session/list) that aren't wired.
        let negotiated = if self.session_source.is_some() {
            ACP_PROTOCOL_VERSION
        } else {
            negotiated
        };
        self.client_extensions
            .store(extensions, std::sync::atomic::Ordering::Relaxed);
        self.negotiated_version.store(negotiated, Ordering::SeqCst);
        self.initialized.store(true, Ordering::SeqCst);
        let mut capabilities = json!({"loadSession": self.store.is_some()});
        if negotiated >= ACP_PROTOCOL_VERSION_V2 {
            capabilities["sessionCapabilities"] = json!({"list": {}, "resume": {}, "close": {}});
            capabilities["mcpCapabilities"] =
                json!({"http": self.session_source.is_none(), "sse": false});
        }
        if extensions && negotiated == ACP_PROTOCOL_VERSION {
            capabilities["_meta"] = json!({"hypercode": {"extensions": [EXTENSION_UPDATE_METHOD]}});
        }
        let mut result = json!({
            "protocolVersion": negotiated,
            "agentCapabilities": capabilities,
            "agentInfo": {
                "name": "hypercode",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        if !self.available_models.is_empty() {
            let ids: Vec<&str> = self
                .available_models
                .iter()
                .map(|m| m.value.as_str())
                .collect();
            result["availableModels"] = json!(ids);
        }
        response(id, result)
    }

    async fn handle_session_new(&self, id: Value, params: Value, outbound: &AcpOutbound) -> Value {
        let cwd = match params.get("cwd").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return error_response(id, errors::INVALID_PARAMS, "missing cwd", None),
        };
        let mcp_servers = match parse_acp_mcp_servers(
            &params,
            self.session_source.is_some() || self.allow_client_mcp_stdio,
        ) {
            Ok(servers) => servers,
            Err(msg) => return error_response(id, errors::INVALID_PARAMS, &msg, None),
        };
        let cwd = match self.confine_cwd(cwd) {
            Ok(p) => p,
            Err(msg) => return error_response(id, errors::INVALID_PARAMS, &msg, None),
        };
        if let Some(source) = &self.session_source {
            if !mcp_servers.is_empty() {
                return error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "client-supplied mcpServers are not supported on shared-source sessions",
                    None,
                );
            }
            return match source.create(&cwd).await {
                Ok((session_id, _attached)) => {
                    self.closed_sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&session_id);
                    if self.is_v2() {
                        response(
                            id,
                            json!({
                                "sessionId": session_id,
                                "configOptions": self.build_config_options(
                                    "",
                                    crate::agent::ApprovalMode::SmartSandbox
                                ),
                                "modes": Self::build_modes(crate::agent::ApprovalMode::SmartSandbox)
                            }),
                        )
                    } else {
                        response(id, json!({"sessionId": session_id}))
                    }
                }
                Err(e) => error_response(id, errors::INTERNAL_ERROR, &e, None),
            };
        }
        let mut agent = (self.factory)(cwd.clone());
        if !mcp_servers.is_empty() {
            apply_acp_mcp_servers(agent.mcp_manager().clone(), mcp_servers).await;
        }
        let current_model = agent.model().to_string();
        let current_mode = agent.approval_mode();
        let session_id = uuid::Uuid::new_v4().to_string();
        // Persist the session so it stays resumable (CLI and ACP alike).
        if let Some(store) = &self.store {
            let now = chrono::Utc::now();
            let record = crate::session::PersistedSession {
                id: session_id.clone(),
                title: "ACP session".to_string(),
                model: current_model.clone(),
                workspace: cwd.display().to_string(),
                status: crate::session::SessionStatus::Active,
                pending_approval: None,
                ui_state_json: None,
                created_at: now,
                updated_at: now,
            };
            let _ = store.upsert_session(&record);
            agent.set_session_store(Some(store.clone()), Some(session_id.clone()));
        }
        let steer_queue: Arc<Mutex<std::collections::VecDeque<String>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        agent = agent.with_steer_queue(steer_queue.clone());
        // Attach the event sink so streaming updates reach the client.
        agent.set_event_sink(AcpEventSink::new_versioned(
            outbound.clone(),
            session_id.clone(),
            self.client_extensions
                .load(std::sync::atomic::Ordering::Relaxed),
            self.negotiated_version.load(Ordering::SeqCst),
        ));
        // Attach the approval handler so permission requests reach the client.
        agent.set_approval_handler(AcpApprovalHandler::new(
            outbound.clone(),
            session_id.clone(),
            self.pending.clone(),
            self.next_permission_id.clone(),
            self.permission_timeout,
        ));
        let mut meta = serde_json::Map::new();
        if let Some(patch) = params.get("_meta") {
            apply_meta_patch(&mut meta, patch);
        }
        let session = Arc::new(AcpSession {
            agent: tokio::sync::Mutex::new(agent),
            turn: TurnHandle::new(),
            meta: Mutex::new(meta),
            steer_queue,
            cwd: cwd.clone(),
        });
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.clone(), session);
        if self.is_v2() {
            let note = available_commands_notification(&session_id, &cwd);
            let _ = outbound.try_send(note.to_string());
            response(
                id,
                json!({
                    "sessionId": session_id,
                    "configOptions": self.build_config_options(&current_model, current_mode),
                    "modes": Self::build_modes(current_mode)
                }),
            )
        } else {
            response(id, json!({"sessionId": session_id}))
        }
    }

    async fn handle_session_load(
        &self,
        id: Value,
        params: Value,
        outbound: &AcpOutbound,
        is_resume: bool,
    ) -> Option<Value> {
        let session_id = match params.get("sessionId").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "missing sessionId",
                    None,
                ))
            }
        };
        let replay_from = params
            .get("replayFrom")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let explicit_cwd = params.get("cwd").and_then(|v| v.as_str());
        let cwd = match explicit_cwd {
            Some(c) => match self.confine_cwd(c) {
                Ok(p) => p,
                Err(msg) => return Some(error_response(id, errors::INVALID_PARAMS, &msg, None)),
            },
            None if is_resume => {
                // session/resume: cwd is optional; use the persisted session's
                // workspace (or the server workspace root if none exists) and
                // fail closed if that workspace is missing or no longer allowed.
                let persisted_ws = self
                    .store
                    .as_ref()
                    .and_then(|store| store.get_session(&session_id).ok().flatten())
                    .map(|record| record.workspace);
                let candidate =
                    persisted_ws.unwrap_or_else(|| self.workspace_root.display().to_string());
                match self.confine_cwd(&candidate) {
                    Ok(p) => p,
                    Err(msg) => {
                        return Some(error_response(id, errors::INVALID_PARAMS, &msg, None))
                    }
                }
            }
            None => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "missing cwd",
                    None,
                ))
            }
        };
        let mcp_servers = match parse_acp_mcp_servers(
            &params,
            self.session_source.is_some() || self.allow_client_mcp_stdio,
        ) {
            Ok(servers) => servers,
            Err(msg) => return Some(error_response(id, errors::INVALID_PARAMS, &msg, None)),
        };
        if let Some(source) = &self.session_source {
            if !mcp_servers.is_empty() {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "client-supplied mcpServers are not supported on shared-source sessions",
                    None,
                ));
            }
            return match source.load(&session_id, &cwd).await {
                Ok(attached) => {
                    // Replay the live conversation before the response so a
                    // reconnecting client can resync.
                    let Some(history) = attached.runner.history().await else {
                        return Some(error_response(
                            id,
                            errors::SERVER_ERROR_BUSY,
                            "session already has a running turn",
                            None,
                        ));
                    };
                    self.closed_sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&session_id);
                    let mut replayed = 0usize;
                    for msg in history {
                        let kind = match msg.role {
                            MessageRole::User => "user_message_chunk",
                            MessageRole::Assistant if !msg.content.is_empty() => {
                                "agent_message_chunk"
                            }
                            _ => continue,
                        };
                        if replayed < replay_from {
                            replayed += 1;
                            continue;
                        }
                        replayed += 1;
                        let note = chunk_notification(&session_id, kind, &msg.content);
                        if outbound.send(note.to_string()).await.is_err() {
                            return None;
                        }
                    }
                    if self.is_v2() {
                        let note = notification(
                            "session/update",
                            json!({
                                "sessionId": session_id,
                                "update": { "sessionUpdate": "replay_complete" }
                            }),
                        );
                        if outbound.send(note.to_string()).await.is_err() {
                            return None;
                        }
                        let note = available_commands_notification(&session_id, &cwd);
                        let _ = outbound.try_send(note.to_string());
                        Some(response(
                            id,
                            json!({
                                "configOptions": self.build_config_options("", crate::agent::ApprovalMode::SmartSandbox),
                                "modes": Self::build_modes(crate::agent::ApprovalMode::SmartSandbox)
                            }),
                        ))
                    } else {
                        Some(response(id, json!({})))
                    }
                }
                Err(e) => Some(error_response(id, self.unknown_session_code(), &e, None)),
            };
        }

        // Never resume over a running turn.
        {
            let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = sessions.get(&session_id) {
                if existing.turn.is_busy() {
                    return Some(error_response(
                        id,
                        errors::SERVER_ERROR_BUSY,
                        "session already has a running turn",
                        None,
                    ));
                }
            }
        }

        let store = match &self.store {
            Some(store) => store,
            None => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "no session store configured",
                    None,
                ))
            }
        };
        let persisted_record = match store.get_session(&session_id) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                return Some(error_response(
                    id,
                    self.unknown_session_code(),
                    &format!("session '{session_id}' not found"),
                    None,
                ))
            }
            Err(e) => {
                return Some(error_response(
                    id,
                    errors::INTERNAL_ERROR,
                    &format!("failed to load session: {e}"),
                    None,
                ))
            }
        };

        if self.is_v2() && self.confine_cwd(&persisted_record.workspace).is_err() {
            return Some(error_response(
                id,
                errors::INVALID_PARAMS,
                "saved session workspace is not allowed",
                None,
            ));
        }

        // Replaying to the CLIENT is not enough: the agent itself must carry
        // the restored conversation or the next prompt starts from nothing.
        let mut agent = (self.factory)(cwd.clone());
        if !mcp_servers.is_empty() {
            apply_acp_mcp_servers(agent.mcp_manager().clone(), mcp_servers).await;
        }
        if !persisted_record.model.is_empty() {
            agent.set_model(persisted_record.model.clone());
        }
        if self.is_v2() {
            if let Some(ui_json) = &persisted_record.ui_state_json {
                if let Ok(state) = serde_json::from_str::<Value>(ui_json) {
                    if let Some(mode_str) = state.get("approval_mode").and_then(|v| v.as_str()) {
                        if let Some(mode) = parse_approval_mode_id(mode_str) {
                            agent.set_approval_mode(mode);
                        }
                    }
                }
            }
        }
        agent.set_session_store(Some(store.clone()), Some(session_id.clone()));
        let steer_queue: Arc<Mutex<std::collections::VecDeque<String>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        agent = agent.with_steer_queue(steer_queue.clone());
        // Attach the event sink so streaming updates reach the client.
        agent.set_event_sink(AcpEventSink::new_versioned(
            outbound.clone(),
            session_id.clone(),
            self.client_extensions
                .load(std::sync::atomic::Ordering::Relaxed),
            self.negotiated_version.load(Ordering::SeqCst),
        ));
        // Attach the approval handler so permission requests reach the client.
        agent.set_approval_handler(AcpApprovalHandler::new(
            outbound.clone(),
            session_id.clone(),
            self.pending.clone(),
            self.next_permission_id.clone(),
            self.permission_timeout,
        ));
        if let Err(e) = agent.resume_from_store(store, &session_id) {
            return Some(error_response(
                id,
                errors::INTERNAL_ERROR,
                &format!("failed to resume session: {e}"),
                None,
            ));
        }

        // Re-check under the same lock as the insert: a prompt claimed between
        // the advisory check above and here must not be orphaned by a
        // replacement handle.
        {
            // Scoped so the map guard is lexically gone before the replay awaits.
            let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = sessions.get(&session_id) {
                if existing.turn.is_busy() {
                    return Some(error_response(
                        id,
                        errors::SERVER_ERROR_BUSY,
                        "session already has a running turn",
                        None,
                    ));
                }
            }
            let mut meta = sessions
                .get(&session_id)
                .and_then(|existing| existing.meta.lock().ok().map(|m| m.clone()))
                .unwrap_or_default();
            if let Some(patch) = params.get("_meta") {
                apply_meta_patch(&mut meta, patch);
            }
            sessions.insert(
                session_id.clone(),
                Arc::new(AcpSession {
                    agent: tokio::sync::Mutex::new(agent),
                    turn: TurnHandle::new(),
                    meta: Mutex::new(meta),
                    steer_queue,
                    cwd: cwd.clone(),
                }),
            );
        }
        // Replay BEFORE the response, from the LATEST step snapshot only:
        // step records store the cumulative history, so replaying every step
        // would stream the whole conversation once per step. Only user text
        // and non-empty assistant text; system prompts and tool payloads are
        // never echoed.
        match store.list_steps(&session_id) {
            Ok(steps) => {
                if let Some(step) = steps.last() {
                    let mut replayed = 0usize;
                    for msg in &step.messages {
                        let kind = match msg.role {
                            MessageRole::User => "user_message_chunk",
                            MessageRole::Assistant if !msg.content.is_empty() => {
                                "agent_message_chunk"
                            }
                            _ => continue,
                        };
                        if replayed < replay_from {
                            replayed += 1;
                            continue;
                        }
                        replayed += 1;
                        let note = chunk_notification(&session_id, kind, &msg.content);
                        if outbound.send(note.to_string()).await.is_err() {
                            return None; // the client went away
                        }
                    }
                }
            }
            Err(e) => {
                return Some(error_response(
                    id,
                    errors::INTERNAL_ERROR,
                    &format!("failed to read session history: {e}"),
                    None,
                ))
            }
        }
        if self.is_v2() {
            let note = notification(
                "session/update",
                json!({
                    "sessionId": session_id,
                    "update": { "sessionUpdate": "replay_complete" }
                }),
            );
            if outbound.send(note.to_string()).await.is_err() {
                return None;
            }
            let note = available_commands_notification(&session_id, &cwd);
            let _ = outbound.try_send(note.to_string());
            // Read the live agent's model/mode for the v2 response.
            let (config_options, modes) = {
                let session = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&session_id)
                    .cloned();
                match session {
                    Some(session) => match session.agent.try_lock() {
                        Ok(agent) => (
                            self.build_config_options(agent.model(), agent.approval_mode()),
                            Self::build_modes(agent.approval_mode()),
                        ),
                        Err(_) => (
                            self.build_config_options("", crate::agent::ApprovalMode::SmartSandbox),
                            Self::build_modes(crate::agent::ApprovalMode::SmartSandbox),
                        ),
                    },
                    None => (
                        self.build_config_options("", crate::agent::ApprovalMode::SmartSandbox),
                        Self::build_modes(crate::agent::ApprovalMode::SmartSandbox),
                    ),
                }
            };
            Some(response(
                id,
                json!({ "configOptions": config_options, "modes": modes }),
            ))
        } else {
            Some(response(id, json!({})))
        }
    }

    async fn handle_set_config_option(
        &self,
        id: Value,
        params: Value,
        outbound: &AcpOutbound,
    ) -> Value {
        let session_id = match params.get("sessionId").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => return error_response(id, errors::INVALID_PARAMS, "missing sessionId", None),
        };
        let config_id = match params.get("configId").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => return error_response(id, errors::INVALID_PARAMS, "missing configId", None),
        };
        let value = match params.get("value").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => return error_response(id, errors::INVALID_PARAMS, "missing value", None),
        };
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session_id)
            .cloned();
        let Some(session) = session else {
            return error_response(
                id,
                self.unknown_session_code(),
                &format!("session '{session_id}' not found"),
                None,
            );
        };
        let mut agent = match session.agent.try_lock() {
            Ok(agent) => agent,
            Err(_) => {
                return error_response(id, errors::SERVER_ERROR_BUSY, "session is busy", None)
            }
        };
        match config_id.as_str() {
            "model" => {
                if value.trim().is_empty() {
                    return error_response(id, errors::INVALID_PARAMS, "empty model", None);
                }
                agent.set_model(value);
            }
            "mode" => match parse_approval_mode_id(&value) {
                Some(mode) => agent.set_approval_mode(mode),
                None => {
                    return error_response(
                        id,
                        errors::INVALID_PARAMS,
                        &format!("unknown approval mode: {value}"),
                        None,
                    )
                }
            },
            other => {
                return error_response(
                    id,
                    errors::INVALID_PARAMS,
                    &format!("unknown configId: {other}"),
                    None,
                )
            }
        }
        if let Some(patch) = params.get("_meta") {
            if let Ok(mut meta) = session.meta.lock() {
                apply_meta_patch(&mut meta, patch);
            }
        }
        let updated_model = agent.model().to_string();
        let updated_mode = agent.approval_mode();
        let config_options = self.build_config_options(&updated_model, updated_mode);
        let modes = Self::build_modes(updated_mode);
        drop(agent);
        // Persist updated model and approval_mode so session/resume restores them.
        if let Some(store) = &self.store {
            if let Ok(Some(mut record)) = store.get_session(&session_id) {
                record.model = updated_model;
                let mut ui_state = record
                    .ui_state_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<serde_json::Map<String, Value>>(s).ok())
                    .unwrap_or_default();
                ui_state.insert(
                    "approval_mode".to_string(),
                    Value::String(crate::config::approval_mode_to_str(updated_mode).to_string()),
                );
                record.ui_state_json = Some(Value::Object(ui_state).to_string());
                record.updated_at = chrono::Utc::now();
                let _ = store.upsert_session(&record);
            }
        }
        let note = notification(
            "session/update",
            json!({
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": config_options
                }
            }),
        );
        let _ = outbound.try_send(note.to_string());
        response(
            id,
            json!({ "configOptions": config_options, "modes": modes }),
        )
    }

    fn handle_session_list(&self, id: Value, params: Value) -> Value {
        let cwd_filter = match params.get("cwd").and_then(|v| v.as_str()) {
            Some(raw) => match self.confine_cwd(raw) {
                Ok(p) => Some(p.display().to_string()),
                Err(msg) => return error_response(id, errors::INVALID_PARAMS, &msg, None),
            },
            None => None,
        };
        let allowed_roots: Vec<PathBuf> = self
            .workspace_root
            .canonicalize()
            .map(|root| {
                let mut roots = vec![root.clone()];
                roots.extend(registered_worktrees(&root));
                roots
            })
            .unwrap_or_default();
        let is_allowed_workspace = |ws: &str| -> bool {
            if allowed_roots.is_empty() {
                return false;
            }
            let p = Path::new(ws);
            let canonical = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            allowed_roots.iter().any(|r| r == &canonical)
        };
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let mut sessions: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(store) = &self.store {
            if let Ok(entries) = store.list_sessions(cwd_filter.as_deref(), None) {
                for entry in entries {
                    if cwd_filter.is_none() && !is_allowed_workspace(&entry.workspace) {
                        continue;
                    }
                    seen.insert(entry.id.clone());
                    let mut obj = json!({
                        "sessionId": entry.id,
                        "cwd": entry.workspace,
                        "title": entry.title,
                        "updatedAt": entry.updated_at.to_rfc3339()
                    });
                    if let Some(session) = self
                        .sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&entry.id)
                    {
                        if let Ok(meta) = session.meta.lock() {
                            if !meta.is_empty() {
                                obj["_meta"] = Value::Object(meta.clone());
                            }
                        }
                    }
                    sessions.push(obj);
                }
            }
        }
        // Active in-memory sessions not already listed (e.g. no store).
        let snapshot: Vec<(String, Arc<AcpSession>)> = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (session_id, session) in snapshot {
            if seen.contains(&session_id) {
                continue;
            }
            let ws = session.cwd.display().to_string();
            if let Some(filter) = &cwd_filter {
                if ws != *filter {
                    continue;
                }
            } else if !is_allowed_workspace(&ws) {
                continue;
            }
            let mut obj = json!({
                "sessionId": session_id,
                "cwd": ws,
                "title": "ACP session",
                "updatedAt": chrono::Utc::now().to_rfc3339()
            });
            if let Ok(meta) = session.meta.lock() {
                if !meta.is_empty() {
                    obj["_meta"] = Value::Object(meta.clone());
                }
            }
            sessions.push(obj);
        }
        if let Some(limit) = limit {
            sessions.truncate(limit);
        }
        response(id, json!({ "sessions": sessions }))
    }

    async fn handle_session_close(
        &self,
        id: Value,
        params: Value,
        connection_turns: &Arc<Mutex<HashMap<String, CancellationToken>>>,
    ) -> Value {
        let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) else {
            return error_response(id, errors::INVALID_PARAMS, "missing sessionId", None);
        };
        if let Some(token) = connection_turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id)
        {
            token.cancel();
        }
        if let Some(source) = &self.session_source {
            // Only track closure for sessions that actually exist in the shared
            // source (avoids unbounded growth from nonexistent IDs), and never
            // cancel the shared `attached.turn` directly because it may belong
            // to another connection — `connection_turns` above already cancelled
            // any turn started by this connection.
            if source.resolve(session_id).await.is_some() {
                self.closed_sessions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(session_id.to_string());
            }
            return response(id, json!({}));
        }
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        if let Some(session) = session {
            let mut queue = session
                .steer_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            queue.clear();
            session.turn.cancel_active();
        }
        response(id, json!({}))
    }

    async fn handle_session_cancel(&self, params: Value) {
        let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) else {
            return;
        };
        // Shared-source mode (web): the turn handle lives in the web map.
        if let Some(source) = &self.session_source {
            if self
                .closed_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(session_id)
            {
                return;
            }
            if let Some(attached) = source.resolve(session_id).await {
                attached.turn.cancel_active();
            }
            return;
        }
        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned();
        if let Some(session) = session {
            // Clear any steering queued before cancellation atomically with
            // cancelling the active token so only prompts submitted AFTER
            // `session/cancel` can start a fresh turn.
            let mut queue = session
                .steer_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            queue.clear();
            session.turn.cancel_active();
        }
    }

    async fn handle_session_prompt(
        &self,
        id: Value,
        params: Value,
        outbound: &AcpOutbound,
        is_request: bool,
        connection_turns: &Arc<Mutex<HashMap<String, CancellationToken>>>,
    ) -> Option<Value> {
        let session_id = match params.get("sessionId").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "missing sessionId",
                    None,
                ))
            }
        };

        // Shared-source mode (web): the live session comes from the web map.
        if let Some(source) = &self.session_source {
            if self
                .closed_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&session_id)
            {
                return Some(error_response(
                    id,
                    self.unknown_session_code(),
                    &format!("session '{session_id}' not found"),
                    None,
                ));
            }
            let Some(attached) = source.resolve(&session_id).await else {
                return Some(error_response(
                    id,
                    self.unknown_session_code(),
                    &format!("session '{session_id}' not found"),
                    None,
                ));
            };
            let prompt = flatten_prompt(&params);
            if prompt.trim().is_empty() {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "empty prompt",
                    None,
                ));
            }
            let Some(token) = attached.turn.begin() else {
                return Some(error_response(
                    id,
                    errors::SERVER_ERROR_BUSY,
                    "session already has a running turn",
                    None,
                ));
            };
            connection_turns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(session_id.clone(), token.clone());
            let outbound = outbound.clone();
            let sink = Arc::new(AcpEventSink::new_versioned(
                outbound.clone(),
                session_id.clone(),
                self.client_extensions
                    .load(std::sync::atomic::Ordering::Relaxed),
                self.negotiated_version.load(Ordering::SeqCst),
            ));
            let handler = Arc::new(AcpApprovalHandler::new(
                outbound.clone(),
                session_id.clone(),
                self.pending.clone(),
                self.next_permission_id.clone(),
                self.permission_timeout,
            ));
            let connection_turns = connection_turns.clone();
            tokio::spawn(async move {
                struct SharedTurnGuard(
                    Arc<TurnHandle>,
                    Arc<Mutex<HashMap<String, CancellationToken>>>,
                    String,
                );
                impl Drop for SharedTurnGuard {
                    fn drop(&mut self) {
                        self.0.end();
                        // Prune the finished turn: a long-lived tab must not
                        // accumulate dead tokens.
                        if let Ok(mut map) = self.1.lock() {
                            map.remove(&self.2);
                        }
                    }
                }
                let _guard = SharedTurnGuard(
                    attached.turn.clone(),
                    connection_turns.clone(),
                    session_id.clone(),
                );
                let effective_prompt = prompt;
                let outcome = if effective_prompt.trim_start().starts_with('/') {
                    match attached
                        .runner
                        .execute_slash_command(&effective_prompt)
                        .await
                    {
                        crate::acp_slash::AcpSlashAction::Executed { output, .. } => {
                            let note =
                                chunk_notification(&session_id, "agent_message_chunk", &output);
                            let _ = outbound.send(note.to_string()).await;
                            Ok(crate::agent::TurnOutcome {
                                final_response: output,
                                steps_taken: 0,
                                tool_calls_executed: 0,
                                total_usage: hyperinfer_core::Usage::default(),
                                gate_results: Vec::new(),
                            })
                        }
                        crate::acp_slash::AcpSlashAction::ExpandedPrompt(expanded) => {
                            attached
                                .runner
                                .run_turn_with_io(expanded, token, sink, handler)
                                .await
                        }
                        crate::acp_slash::AcpSlashAction::NotHandled => {
                            attached
                                .runner
                                .run_turn_with_io(effective_prompt, token, sink, handler)
                                .await
                        }
                    }
                } else {
                    attached
                        .runner
                        .run_turn_with_io(effective_prompt, token, sink, handler)
                        .await
                };
                // (the guard above releases the turn even on panic)
                if is_request {
                    let _ = outbound.send(turn_reply(id, outcome).to_string()).await;
                }
            });
            return None;
        }

        let session = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session_id)
            .cloned();
        let Some(session) = session else {
            return Some(error_response(
                id,
                self.unknown_session_code(),
                &format!("session '{session_id}' not found"),
                None,
            ));
        };

        let prompt = flatten_prompt(&params);
        if prompt.trim().is_empty() {
            return Some(error_response(
                id,
                errors::INVALID_PARAMS,
                "empty prompt",
                None,
            ));
        }

        if let Some(patch) = params.get("_meta") {
            if let Ok(mut meta) = session.meta.lock() {
                apply_meta_patch(&mut meta, patch);
            }
        }

        if self.is_v2() {
            let message_id = format!("msg_{}", uuid::Uuid::new_v4());
            // Serialize busy check + steer enqueue under `steer_queue` mutex so
            // a steer can never land between the worker's final drain and
            // `turn.end()`.
            let claimed_token = {
                let mut queue = session
                    .steer_queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                match session.turn.begin() {
                    Some(token) => Some(token),
                    None => {
                        queue.push_back(prompt.clone());
                        None
                    }
                }
            };
            let Some(token) = claimed_token else {
                // A turn is already running: steered atomically above.
                let note = notification(
                    "session/update",
                    json!({
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "user_message_chunk",
                            "messageId": message_id,
                            "content": {"type": "text", "text": prompt}
                        }
                    }),
                );
                let _ = outbound.try_send(note.to_string());
                return Some(response(id, json!({"messageId": message_id})));
            };
            // Track this turn's token so connection close cancels it cleanly.
            connection_turns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(session_id.clone(), token.clone());
            // Idle: announce running, then spawn the turn and return at once.
            let note = notification(
                "session/update",
                json!({
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "state_update",
                        "state": "running",
                        "messageId": message_id
                    }
                }),
            );
            let _ = outbound.try_send(note.to_string());
            let outbound = outbound.clone();
            let session_id_for_task = session_id.clone();
            let connection_turns = connection_turns.clone();
            let available_models = self.available_models.clone();
            let store_for_task = self.store.clone();
            tokio::spawn(async move {
                struct TurnGuard {
                    session: Arc<AcpSession>,
                    connection_turns: Arc<Mutex<HashMap<String, CancellationToken>>>,
                    session_id: String,
                    active: bool,
                }
                impl Drop for TurnGuard {
                    fn drop(&mut self) {
                        if self.active {
                            // Remove the connection registration BEFORE releasing
                            // the turn so a new turn's token can never be deleted
                            // by an exiting guard.
                            if let Ok(mut map) = self.connection_turns.lock() {
                                map.remove(&self.session_id);
                            }
                            self.session.turn.end();
                        }
                    }
                }
                let mut guard = TurnGuard {
                    session: session.clone(),
                    connection_turns: connection_turns.clone(),
                    session_id: session_id_for_task.clone(),
                    active: true,
                };
                let mut current_prompt = prompt;
                let mut current_token = token;
                let mut accumulated_steps: usize = 0;
                let mut accumulated_usage = hyperinfer_core::Usage::default();
                loop {
                    let mut agent = session.agent.lock().await;
                    let mut outcome = if current_prompt.trim_start().starts_with('/') {
                        match crate::acp_slash::handle_acp_slash_command(
                            &mut agent,
                            &session.cwd,
                            &current_prompt,
                        )
                        .await
                        {
                            crate::acp_slash::AcpSlashAction::Executed {
                                output,
                                config_changed,
                            } => {
                                let note = chunk_notification(
                                    &session_id_for_task,
                                    "agent_message_chunk",
                                    &output,
                                );
                                let _ = outbound.send(note.to_string()).await;
                                if config_changed {
                                    let updated_model = agent.model().to_string();
                                    let updated_mode = agent.approval_mode();
                                    let config_options = Self::build_config_options_from(
                                        &available_models,
                                        &updated_model,
                                        updated_mode,
                                    );
                                    if let Some(store) = &store_for_task {
                                        if let Ok(Some(mut record)) =
                                            store.get_session(&session_id_for_task)
                                        {
                                            record.model = updated_model;
                                            let mut ui_state = record
                                                .ui_state_json
                                                .as_deref()
                                                .and_then(|s| {
                                                    serde_json::from_str::<
                                                        serde_json::Map<String, Value>,
                                                    >(
                                                        s
                                                    )
                                                    .ok()
                                                })
                                                .unwrap_or_default();
                                            ui_state.insert(
                                                "approval_mode".to_string(),
                                                Value::String(
                                                    crate::config::approval_mode_to_str(
                                                        updated_mode,
                                                    )
                                                    .to_string(),
                                                ),
                                            );
                                            record.ui_state_json =
                                                Some(Value::Object(ui_state).to_string());
                                            record.updated_at = chrono::Utc::now();
                                            let _ = store.upsert_session(&record);
                                        }
                                    }
                                    let cfg_note = notification(
                                        "session/update",
                                        json!({
                                            "sessionId": session_id_for_task,
                                            "update": {
                                                "sessionUpdate": "config_option_update",
                                                "configOptions": config_options
                                            }
                                        }),
                                    );
                                    let _ = outbound.send(cfg_note.to_string()).await;
                                }
                                Ok(crate::agent::TurnOutcome {
                                    final_response: output,
                                    steps_taken: 0,
                                    tool_calls_executed: 0,
                                    total_usage: hyperinfer_core::Usage::default(),
                                    gate_results: Vec::new(),
                                })
                            }
                            crate::acp_slash::AcpSlashAction::ExpandedPrompt(expanded) => {
                                agent
                                    .run_turn_with_cancel(expanded, current_token.clone())
                                    .await
                            }
                            crate::acp_slash::AcpSlashAction::NotHandled => {
                                agent
                                    .run_turn_with_cancel(current_prompt, current_token.clone())
                                    .await
                            }
                        }
                    } else {
                        agent
                            .run_turn_with_cancel(current_prompt, current_token.clone())
                            .await
                    };
                    // Drain any steering that arrived as the turn ended.
                    while outcome.is_ok() && !current_token.is_cancelled() {
                        let queued: Vec<String> = session
                            .steer_queue
                            .lock()
                            .map(|mut q| q.drain(..).collect())
                            .unwrap_or_default();
                        if queued.is_empty() {
                            break;
                        }
                        let follow_up = queued.join("\n");
                        match agent
                            .run_turn_with_cancel(follow_up, current_token.clone())
                            .await
                        {
                            Ok(follow) => {
                                if let Ok(first) = &mut outcome {
                                    first.steps_taken += follow.steps_taken;
                                    first.total_usage.input_tokens +=
                                        follow.total_usage.input_tokens;
                                    first.total_usage.output_tokens +=
                                        follow.total_usage.output_tokens;
                                }
                            }
                            Err(e) => outcome = Err(e),
                        }
                    }
                    let session_model = agent.model().to_string();
                    let context_used =
                        crate::context::estimate_messages_tokens(agent.history()) as u64;
                    drop(agent);

                    if let Ok(o) = &mut outcome {
                        accumulated_steps += o.steps_taken;
                        accumulated_usage.input_tokens += o.total_usage.input_tokens;
                        accumulated_usage.output_tokens += o.total_usage.output_tokens;
                        o.steps_taken = accumulated_steps;
                        o.total_usage = accumulated_usage.clone();
                    }

                    // Pre-build terminal notifications matching ACP v2 schema
                    // (`Usage.totalTokens`, `usage_update.{used,size}`, and
                    // `state_update.error.{code,message}`) so we can enqueue
                    // them atomically before releasing `session.turn`.
                    let context_size =
                        crate::context::model_context_profile(&session_model).context_window;
                    let terminal_notes: Vec<String> = match &outcome {
                        Ok(o) => {
                            let total_tokens =
                                o.total_usage.input_tokens + o.total_usage.output_tokens;
                            vec![
                                notification(
                                    "session/update",
                                    json!({
                                        "sessionId": session_id_for_task,
                                        "update": {
                                            "sessionUpdate": "usage_update",
                                            "used": context_used,
                                            "size": context_size
                                        }
                                    }),
                                )
                                .to_string(),
                                notification(
                                    "session/update",
                                    json!({
                                        "sessionId": session_id_for_task,
                                        "update": {
                                            "sessionUpdate": "state_update",
                                            "state": "idle",
                                            "stopReason": "end_turn",
                                            "usage": {
                                                "totalTokens": total_tokens,
                                                "inputTokens": o.total_usage.input_tokens,
                                                "outputTokens": o.total_usage.output_tokens
                                            }
                                        }
                                    }),
                                )
                                .to_string(),
                            ]
                        }
                        Err(crate::agent::AgentError::Cancelled) => vec![notification(
                            "session/update",
                            json!({
                                "sessionId": session_id_for_task,
                                "update": {
                                    "sessionUpdate": "state_update",
                                    "state": "idle",
                                    "stopReason": "cancelled"
                                }
                            }),
                        )
                        .to_string()],
                        Err(crate::agent::AgentError::MaxStepsExceeded { .. }) => {
                            vec![notification(
                                "session/update",
                                json!({
                                    "sessionId": session_id_for_task,
                                    "update": {
                                        "sessionUpdate": "state_update",
                                        "state": "idle",
                                        "stopReason": "max_turn_requests"
                                    }
                                }),
                            )
                            .to_string()]
                        }
                        Err(crate::agent::AgentError::CostLimitExceeded {
                            current_cost_usd,
                            max_cost_usd,
                        }) => vec![notification(
                            "session/update",
                            json!({
                                "sessionId": session_id_for_task,
                                "update": {
                                    "sessionUpdate": "state_update",
                                    "state": "idle",
                                    "stopReason": "error",
                                    "error": {
                                        "code": errors::INTERNAL_ERROR,
                                        "message": format!("session cost ${current_cost_usd:.4} reached the ${max_cost_usd:.4} limit"),
                                        "data": {
                                            "kind": "cost_limit",
                                            "currentCostUsd": current_cost_usd,
                                            "maxCostUsd": max_cost_usd
                                        }
                                    }
                                }
                            }),
                        )
                        .to_string()],
                        Err(e) => vec![notification(
                            "session/update",
                            json!({
                                "sessionId": session_id_for_task,
                                "update": {
                                    "sessionUpdate": "state_update",
                                    "state": "idle",
                                    "stopReason": "error",
                                    "error": {
                                        "code": errors::INTERNAL_ERROR,
                                        "message": e.to_string(),
                                        "data": {"kind": "model_error"}
                                    }
                                }
                            }),
                        )
                        .to_string()],
                    };

                    // Atomically decide whether to continue with queued prompts
                    // or release the turn. If the outbound channel is closed
                    // (connection teardown), never restart a new turn.
                    enum NextStep {
                        ContinueSameTurn(String),
                        StartFreshAfterCancel(String, CancellationToken),
                        Finish { unsent_notes: Vec<String> },
                    }
                    let next_step = {
                        let mut queue = session
                            .steer_queue
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        if outbound.is_closed() {
                            queue.clear();
                            if let Ok(mut map) = connection_turns.lock() {
                                map.remove(&session_id_for_task);
                            }
                            guard.active = false;
                            session.turn.end();
                            NextStep::Finish {
                                unsent_notes: Vec::new(),
                            }
                        } else if !queue.is_empty() && !current_token.is_cancelled() {
                            let stranded: Vec<String> = queue.drain(..).collect();
                            NextStep::ContinueSameTurn(stranded.join("\n"))
                        } else if !queue.is_empty() && current_token.is_cancelled() {
                            let stranded: Vec<String> = queue.drain(..).collect();
                            let fresh_token = session.turn.reset_token();
                            if let Ok(mut map) = connection_turns.lock() {
                                map.insert(session_id_for_task.clone(), fresh_token.clone());
                            }
                            NextStep::StartFreshAfterCancel(stranded.join("\n"), fresh_token)
                        } else {
                            // Enqueue terminal `idle` into the FIFO channel
                            // BEFORE releasing the turn so a pipelined prompt
                            // can never enqueue `running` ahead of `idle`.
                            let mut unsent_notes = Vec::new();
                            for note in terminal_notes.iter() {
                                if outbound.try_send(note.clone()).is_err() {
                                    unsent_notes.push(note.clone());
                                }
                            }
                            if unsent_notes.is_empty() {
                                if let Ok(mut map) = connection_turns.lock() {
                                    map.remove(&session_id_for_task);
                                }
                                guard.active = false;
                                session.turn.end();
                            }
                            NextStep::Finish { unsent_notes }
                        }
                    };

                    match next_step {
                        NextStep::ContinueSameTurn(next_prompt) => {
                            current_prompt = next_prompt;
                            continue;
                        }
                        NextStep::StartFreshAfterCancel(next_prompt, fresh_token) => {
                            for note in terminal_notes {
                                let _ = outbound.send(note).await;
                            }
                            accumulated_steps = 0;
                            accumulated_usage = hyperinfer_core::Usage::default();
                            current_prompt = next_prompt;
                            current_token = fresh_token;
                            let running_note = notification(
                                "session/update",
                                json!({
                                    "sessionId": session_id_for_task,
                                    "update": {
                                        "sessionUpdate": "state_update",
                                        "state": "running"
                                    }
                                }),
                            );
                            let _ = outbound.send(running_note.to_string()).await;
                        }
                        NextStep::Finish { unsent_notes } => {
                            if !unsent_notes.is_empty() {
                                // Channel was transiently full: flush reliably
                                // while still holding the turn, then release.
                                for note in unsent_notes {
                                    let _ = outbound.send(note).await;
                                }
                                let _queue = session
                                    .steer_queue
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                if let Ok(mut map) = connection_turns.lock() {
                                    map.remove(&session_id_for_task);
                                }
                                guard.active = false;
                                session.turn.end();
                            }
                            break;
                        }
                    }
                }
            });
            return Some(response(id, json!({"messageId": message_id})));
        }

        // Atomic busy claim; the token is fresh for every turn.
        let Some(token) = session.turn.begin() else {
            return Some(error_response(
                id,
                errors::SERVER_ERROR_BUSY,
                "session already has a running turn",
                None,
            ));
        };

        // Detached turn: the read loop stays live for cancel and (HYP-130)
        // permission replies. The response is written from the task.
        let outbound = outbound.clone();
        let session_id_v1 = session_id.clone();
        tokio::spawn(async move {
            // The guard releases busy and clears the token even if the turn
            // panics: a session must never stay busy forever.
            struct TurnGuard(Arc<AcpSession>);
            impl Drop for TurnGuard {
                fn drop(&mut self) {
                    self.0.turn.end();
                }
            }
            let _guard = TurnGuard(session.clone());
            let mut agent = session.agent.lock().await;
            let outcome = if prompt.trim_start().starts_with('/') {
                match crate::acp_slash::handle_acp_slash_command(&mut agent, &session.cwd, &prompt)
                    .await
                {
                    crate::acp_slash::AcpSlashAction::Executed { output, .. } => {
                        let note =
                            chunk_notification(&session_id_v1, "agent_message_chunk", &output);
                        let _ = outbound.send(note.to_string()).await;
                        Ok(crate::agent::TurnOutcome {
                            final_response: output,
                            steps_taken: 0,
                            tool_calls_executed: 0,
                            total_usage: hyperinfer_core::Usage::default(),
                            gate_results: Vec::new(),
                        })
                    }
                    crate::acp_slash::AcpSlashAction::ExpandedPrompt(expanded) => {
                        agent.run_turn_with_cancel(expanded, token).await
                    }
                    crate::acp_slash::AcpSlashAction::NotHandled => {
                        agent.run_turn_with_cancel(prompt, token).await
                    }
                }
            } else {
                agent.run_turn_with_cancel(prompt, token).await
            };
            drop(agent);
            let reply = turn_reply(id, outcome);
            if is_request {
                let _ = outbound.send(reply.to_string()).await;
            }
        });
        None
    }

    /// `cwd` must be the canonicalized workspace root or a registered worktree.
    fn confine_cwd(&self, raw: &str) -> Result<PathBuf, String> {
        let cwd = Path::new(raw)
            .canonicalize()
            .map_err(|e| format!("cannot resolve cwd '{raw}': {e}"))?;
        let root = self
            .workspace_root
            .canonicalize()
            .map_err(|e| format!("cannot resolve workspace root: {e}"))?;
        if cwd == root || registered_worktrees(&root).contains(&cwd) {
            return Ok(cwd);
        }
        Err(format!(
            "cwd '{}' is not the workspace root or a registered worktree",
            cwd.display()
        ))
    }
}

/// Prompt text from ACP content blocks: text parts concatenated, embedded
/// resources flattened, resource links rendered as their URI, unknown block
/// types ignored (never rejected).
pub(crate) fn flatten_prompt(params: &Value) -> String {
    let Some(blocks) = params.get("prompt").and_then(|p| p.as_array()) else {
        return String::new();
    };
    let mut out = String::new();
    for block in blocks {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                }
            }
            Some("resource") => {
                let resource = block.get("resource");
                let text = resource
                    .and_then(|r| r.get("text"))
                    .and_then(|t| t.as_str())
                    .or_else(|| resource.and_then(|r| r.get("uri")).and_then(|u| u.as_str()));
                if let Some(text) = text {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                }
            }
            Some("resource_link") => {
                if let Some(uri) = block.get("uri").and_then(|u| u.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(uri);
                }
            }
            _ => {}
        }
    }
    out
}

/// Canonical paths of this repository's registered worktrees.
fn registered_worktrees(root: &Path) -> Vec<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(root)
        // Hook safety, same rule as worktree.rs: never inherit a caller's git env.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .output();
    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .filter_map(|p| Path::new(p).canonicalize().ok())
        .collect()
}

/// Stdio-based ACP inbound adapter: reads JSON-RPC frames from stdin.
pub struct StdioInbound<R = tokio::io::Stdin> {
    reader: BufReader<R>,
}

impl StdioInbound<tokio::io::Stdin> {
    /// Read newline-delimited JSON-RPC from the process stdin.
    pub fn new() -> Self {
        Self {
            reader: BufReader::new(tokio::io::stdin()),
        }
    }
}

impl<R: tokio::io::AsyncRead + Unpin + Send> StdioInbound<R> {
    /// Same line-oriented adapter over any reader (tests use a duplex pipe).
    pub fn from_reader(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
        }
    }
}

impl Default for StdioInbound<tokio::io::Stdin> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<R: tokio::io::AsyncRead + Unpin + Send> AcpInbound for StdioInbound<R> {
    async fn recv(&mut self) -> Option<String> {
        // Bytes, not read_line: invalid UTF-8 becomes a parse error downstream
        // instead of ending the connection, and the cap bounds memory.
        const MAX_LINE: usize = 16 * 1024 * 1024;
        loop {
            // fill_buf/consume so an oversized frame never allocates past the
            // cap: we stop copying at MAX_LINE and discard the remainder.
            let mut buf: Vec<u8> = Vec::new();
            let mut overflow = false;
            loop {
                let available = match self.reader.fill_buf().await {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("ACP stdio read error: {}", e);
                        return None;
                    }
                };
                if available.is_empty() {
                    if buf.is_empty() {
                        return None; // EOF
                    }
                    break;
                }
                let newline = available.iter().position(|&b| b == b'\n');
                let take = newline.map(|pos| pos + 1).unwrap_or(available.len());
                if buf.len() < MAX_LINE {
                    let room = MAX_LINE - buf.len();
                    buf.extend_from_slice(&available[..take.min(room)]);
                    if take > room {
                        overflow = true;
                    }
                } else {
                    overflow = true;
                }
                self.reader.consume(take);
                if newline.is_some() {
                    break;
                }
            }
            if overflow {
                eprintln!("ACP stdio: oversized frame truncated at {MAX_LINE} bytes");
            }
            let line = String::from_utf8_lossy(&buf);
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
}

/// Spawn a task that drains an mpsc channel and writes JSON-RPC frames to stdout.
/// Returns the outbound sender and the writer's join handle: on shutdown the
/// caller drops every sender and awaits the handle so a queued final reply can
/// never race process exit before its flush. This is the ONLY thing that may
/// write to stdout under --acp.
pub fn spawn_stdio_writer() -> (AcpOutbound, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
    let handle = tokio::spawn(async move {
        let stdout = tokio::io::stdout();
        let mut writer = BufWriter::new(stdout);
        while let Some(frame) = rx.recv().await {
            let line = format!("{}\n", frame);
            if let Err(e) = writer.write_all(line.as_bytes()).await {
                eprintln!("ACP stdio write error: {}", e);
                break;
            }
            if let Err(e) = writer.flush().await {
                eprintln!("ACP stdio flush error: {}", e);
                break;
            }
        }
    });
    (AcpOutbound::new(tx), handle)
}

// ── WebSocket adapter ────────────────────────────────────────────────────────

use axum::extract::ws::{Message, WebSocket};
use futures::stream::SplitSink;

/// WebSocket inbound adapter: reads text frames as JSON-RPC lines.
/// Binary frames are reported as malformed lines (parse error) so the
/// dispatcher can answer and keep serving. Close/None ends the stream.
/// Ping/Pong frames are skipped (axum answers pings automatically).
pub struct WsInbound {
    stream: futures::stream::SplitStream<WebSocket>,
}

impl WsInbound {
    pub fn new(stream: futures::stream::SplitStream<WebSocket>) -> Self {
        Self { stream }
    }
}

#[async_trait]
impl AcpInbound for WsInbound {
    async fn recv(&mut self) -> Option<String> {
        loop {
            match futures::StreamExt::next(&mut self.stream).await {
                Some(Ok(Message::Text(text))) => {
                    return Some(text.to_string());
                }
                Some(Ok(Message::Binary(_))) => {
                    // Binary frames are not valid JSON-RPC; report as malformed
                    // so the dispatcher answers a parse error and keeps serving.
                    return Some("__binary_frame__".to_string());
                }
                Some(Ok(Message::Close(_))) => {
                    return None;
                }
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                    // Skip; axum answers pings automatically.
                    continue;
                }
                Some(Err(_)) | None => {
                    return None;
                }
            }
        }
    }
}

/// Spawn a task that drains the outbound channel and writes text frames.
/// Closes the WebSocket when the channel is exhausted.
pub fn spawn_ws_writer(
    tx: tokio::sync::mpsc::Receiver<String>,
    sink: SplitSink<WebSocket, Message>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut sink = sink;
        let mut tx = tx;
        loop {
            match tx.recv().await {
                Some(line) => {
                    if sink.send(Message::Text(line.into())).await.is_err() {
                        break;
                    }
                }
                None => {
                    // Channel closed; close the WebSocket.
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
        }
    })
}
