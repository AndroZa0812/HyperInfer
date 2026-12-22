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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// ACP protocol version this server speaks.
pub const ACP_PROTOCOL_VERSION: i64 = 1;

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
    /// Tool-call ids already announced: a denied call emits ToolExecuted
    /// without ToolStarted, and ACP tool_call_update may only update an
    /// existing tool call.
    started: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl AcpEventSink {
    pub fn new(outbound: AcpOutbound, session_id: String, extensions: bool) -> Self {
        Self {
            outbound,
            session_id,
            extensions,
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
                if self.extensions {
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
    /// Whether the client advertised HyperCode's extension updates.
    client_extensions: Arc<std::sync::atomic::AtomicBool>,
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
            client_extensions: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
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
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let reply = match method.as_str() {
            "initialize" => Some(self.handle_initialize(id, params)),
            "session/new" => Some(self.handle_session_new(id, params, outbound).await),
            "session/load" => self.handle_session_load(id, params, outbound).await,
            "session/prompt" => {
                self.handle_session_prompt(id, params, outbound, is_request, connection_turns)
                    .await
            }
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
        self.client_extensions
            .store(extensions, std::sync::atomic::Ordering::Relaxed);
        let mut capabilities = json!({"loadSession": self.store.is_some()});
        if extensions {
            capabilities["_meta"] = json!({"hypercode": {"extensions": [EXTENSION_UPDATE_METHOD]}});
        }
        response(
            id,
            json!({
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "agentCapabilities": capabilities
            }),
        )
    }

    async fn handle_session_new(&self, id: Value, params: Value, outbound: &AcpOutbound) -> Value {
        let cwd = match params.get("cwd").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return error_response(id, errors::INVALID_PARAMS, "missing cwd", None),
        };
        // mcpServers is parsed and ignored in v1.
        let cwd = match self.confine_cwd(cwd) {
            Ok(p) => p,
            Err(msg) => return error_response(id, errors::INVALID_PARAMS, &msg, None),
        };
        if let Some(source) = &self.session_source {
            return match source.create(&cwd).await {
                Ok((session_id, _attached)) => response(id, json!({"sessionId": session_id})),
                Err(e) => error_response(id, errors::INTERNAL_ERROR, &e, None),
            };
        }
        let mut agent = (self.factory)(cwd.clone());
        let session_id = uuid::Uuid::new_v4().to_string();
        // Persist the session so it stays resumable (CLI and ACP alike).
        if let Some(store) = &self.store {
            let now = chrono::Utc::now();
            let record = crate::session::PersistedSession {
                id: session_id.clone(),
                title: "ACP session".to_string(),
                model: String::new(),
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
        // Attach the event sink so streaming updates reach the client.
        agent.set_event_sink(AcpEventSink::new(
            outbound.clone(),
            session_id.clone(),
            self.client_extensions
                .load(std::sync::atomic::Ordering::Relaxed),
        ));
        // Attach the approval handler so permission requests reach the client.
        agent.set_approval_handler(AcpApprovalHandler::new(
            outbound.clone(),
            session_id.clone(),
            self.pending.clone(),
            self.next_permission_id.clone(),
            self.permission_timeout,
        ));
        let session = Arc::new(AcpSession {
            agent: tokio::sync::Mutex::new(agent),
            turn: TurnHandle::new(),
        });
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.clone(), session);
        response(id, json!({"sessionId": session_id}))
    }

    async fn handle_session_load(
        &self,
        id: Value,
        params: Value,
        outbound: &AcpOutbound,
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
        let cwd = match params.get("cwd").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
                    "missing cwd",
                    None,
                ))
            }
        };
        let cwd = match self.confine_cwd(cwd) {
            Ok(p) => p,
            Err(msg) => return Some(error_response(id, errors::INVALID_PARAMS, &msg, None)),
        };
        if let Some(source) = &self.session_source {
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
                    for msg in history {
                        let kind = match msg.role {
                            MessageRole::User => "user_message_chunk",
                            MessageRole::Assistant if !msg.content.is_empty() => {
                                "agent_message_chunk"
                            }
                            _ => continue,
                        };
                        let note = chunk_notification(&session_id, kind, &msg.content);
                        if outbound.send(note.to_string()).await.is_err() {
                            return None;
                        }
                    }
                    Some(response(id, json!({})))
                }
                Err(e) => Some(error_response(id, errors::INVALID_PARAMS, &e, None)),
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
        match store.get_session(&session_id) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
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
        }

        // Replaying to the CLIENT is not enough: the agent itself must carry
        // the restored conversation or the next prompt starts from nothing.
        let mut agent = (self.factory)(cwd);
        agent.set_session_store(Some(store.clone()), Some(session_id.clone()));
        // Attach the event sink so streaming updates reach the client.
        agent.set_event_sink(AcpEventSink::new(
            outbound.clone(),
            session_id.clone(),
            self.client_extensions
                .load(std::sync::atomic::Ordering::Relaxed),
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
            sessions.insert(
                session_id.clone(),
                Arc::new(AcpSession {
                    agent: tokio::sync::Mutex::new(agent),
                    turn: TurnHandle::new(),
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
                    for msg in &step.messages {
                        let kind = match msg.role {
                            MessageRole::User => "user_message_chunk",
                            MessageRole::Assistant if !msg.content.is_empty() => {
                                "agent_message_chunk"
                            }
                            _ => continue,
                        };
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
        Some(response(id, json!({})))
    }

    async fn handle_session_cancel(&self, params: Value) {
        let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) else {
            return;
        };
        // Shared-source mode (web): the turn handle lives in the web map.
        if let Some(source) = &self.session_source {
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
            let Some(attached) = source.resolve(&session_id).await else {
                return Some(error_response(
                    id,
                    errors::INVALID_PARAMS,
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
            let sink = Arc::new(AcpEventSink::new(
                outbound.clone(),
                session_id.clone(),
                self.client_extensions
                    .load(std::sync::atomic::Ordering::Relaxed),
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
                let outcome = attached
                    .runner
                    .run_turn_with_io(prompt, token, sink, handler)
                    .await;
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
                errors::INVALID_PARAMS,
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
            let outcome = agent.run_turn_with_cancel(prompt, token).await;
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
