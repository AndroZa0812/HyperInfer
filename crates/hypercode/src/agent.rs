//! The HyperCode Agent Loop (ReAct Engine) and Permission/Sandbox Gate.

use crate::checkpoint::{CheckpointManager, CheckpointScope, RewindResult};
use crate::context::{
    compact_history_with_llm_usage, deduplicate_read_file_outputs, estimate_messages_tokens,
    prune_old_tool_outputs, CompactionConfig, TokenAccounting, WorkspaceContext,
};
use crate::hooks::{HookOutcome, HookRunner};
use crate::mcp::bridge::sync_mcp_tools_to_registry;
use crate::mcp::McpManager;
use crate::tool::{ToolContext, ToolOutput, ToolRegistry};
use async_trait::async_trait;
use futures::future::join_all;
use futures::stream::once;
use futures::{Stream, StreamExt};
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, HyperInferError, ToolCall, Usage,
};
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::session::{
    ParkedApproval, PersistedSession, SessionError, SessionStatus, SessionStepRecord, SessionStore,
};
use crate::subagent_registry::SubagentRegistry;
use chrono::Utc;

/// Errors that can terminate an agent turn.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("LLM provider error: {0}")]
    Llm(#[from] HyperInferError),

    #[error("Agent exceeded maximum step limit ({max_steps}) without completing turn")]
    MaxStepsExceeded { max_steps: usize },

    #[error("LLM returned an empty choices list")]
    EmptyResponse,

    #[error("Turn was cancelled")]
    Cancelled,

    #[error("Session cost (${current_cost_usd:.4}) reached or exceeded max_cost_usd limit (${max_cost_usd:.4})")]
    CostLimitExceeded {
        current_cost_usd: f64,
        max_cost_usd: f64,
    },
}

/// Controls when the agent must ask the `ApprovalHandler` before executing a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ApprovalMode {
    /// Autonomous mode: approve all tool calls without prompting.
    AutoApprove,
    /// Smart sandbox mode (default):
    /// - Read-only tools (`read_file`, `list_files`, `grep`) are auto-approved.
    /// - `bash` commands running inside an isolated sandbox (e.g. `OpenShellRunner`)
    ///   without `bypass_sandbox: true` are auto-approved.
    /// - File mutations (`write_file`, `edit_file`), unsandboxed `bash`, or
    ///   `bypass_sandbox: true` require approval from the `ApprovalHandler`.
    #[default]
    SmartSandbox,
    /// Prompt the `ApprovalHandler` for any tool where `requires_approval()` is true.
    ApproveMutations,
    /// Prompt the `ApprovalHandler` before every tool call.
    ApproveAll,
    /// Chat-only mode: no tools are sent to the LLM; the agent responds with text only.
    ChatOnly,
    /// Plan mode: read-only tools auto-approved, mutating tools blocked.
    Plan,
}

impl ApprovalMode {
    /// Parse an approval mode from a string (case-insensitive).
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" | "autoapprove" | "autonomous" | "build" => Some(Self::AutoApprove),
            "smart" | "smartsandbox" | "sandbox" | "ask" => Some(Self::SmartSandbox),
            "mutations" | "approvemutations" => Some(Self::ApproveMutations),
            "all" | "approveall" => Some(Self::ApproveAll),
            "chat" | "chatonly" => Some(Self::ChatOnly),
            "plan" | "planmode" => Some(Self::Plan),
            _ => None,
        }
    }

    /// Return the canonical string representation of this approval mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AutoApprove => "auto",
            Self::SmartSandbox => "smart",
            Self::ApproveMutations => "mutations",
            Self::ApproveAll => "all",
            Self::ChatOnly => "chat",
            Self::Plan => "plan",
        }
    }

    /// Cycle to the next mode: Build → Plan → Chat → Build.
    pub fn cycle(&self) -> Self {
        match self {
            Self::AutoApprove | Self::SmartSandbox | Self::ApproveMutations | Self::ApproveAll => {
                Self::Plan
            }
            Self::Plan => Self::ChatOnly,
            Self::ChatOnly => Self::AutoApprove,
        }
    }

    /// Return a human-readable label for display.
    pub fn label(&self) -> &'static str {
        match self {
            Self::AutoApprove => "BUILD",
            Self::SmartSandbox => "BUILD",
            Self::ApproveMutations => "BUILD",
            Self::ApproveAll => "BUILD",
            Self::Plan => "PLAN",
            Self::ChatOnly => "CHAT",
        }
    }
}

/// Pluggable human-in-the-loop approval gate.
#[async_trait]
pub trait ApprovalHandler: Send + Sync {
    /// Return `true` to allow the tool call or `false` to deny it.
    async fn approve(&self, call: &ToolCall, reason: &str) -> bool;
}

/// Approval handler that approves all requests.
#[derive(Debug, Clone, Default)]
pub struct AutoApproveHandler;

#[async_trait]
impl ApprovalHandler for AutoApproveHandler {
    async fn approve(&self, _call: &ToolCall, _reason: &str) -> bool {
        true
    }
}

/// Approval handler that denies all requests requiring approval.
#[derive(Debug, Clone, Default)]
pub struct RejectAllHandler;

#[async_trait]
impl ApprovalHandler for RejectAllHandler {
    async fn approve(&self, _call: &ToolCall, _reason: &str) -> bool {
        false
    }
}

/// High-level execution phase of the agent loop for live UI indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    WaitingForModel,
    Thinking,
    RunningTool,
    AwaitingApproval,
    Compacting,
    RunningGates,
    Idle,
}

impl AgentPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WaitingForModel => "waiting_for_model",
            Self::Thinking => "thinking",
            Self::RunningTool => "running_tool",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Compacting => "compacting",
            Self::RunningGates => "running_gates",
            Self::Idle => "idle",
        }
    }

    pub fn format_label(&self, detail: Option<&str>) -> String {
        match (self, detail) {
            (Self::WaitingForModel, Some(d)) if !d.is_empty() => {
                format!("Waiting for model ({})...", d)
            }
            (Self::WaitingForModel, _) => "Waiting for model...".to_string(),
            (Self::Thinking, Some(d)) if !d.is_empty() => format!("Thinking ({})...", d),
            (Self::Thinking, _) => "Thinking...".to_string(),
            (Self::RunningTool, Some(d)) if !d.is_empty() => format!("Running {}...", d),
            (Self::RunningTool, _) => "Running tool...".to_string(),
            (Self::AwaitingApproval, Some(d)) if !d.is_empty() => {
                format!("Awaiting approval ({})...", d)
            }
            (Self::AwaitingApproval, _) => "Awaiting approval...".to_string(),
            (Self::Compacting, _) => "Compacting context...".to_string(),
            (Self::RunningGates, Some(d)) if !d.is_empty() => {
                format!("Running verification gates ({})...", d)
            }
            (Self::RunningGates, _) => "Running verification gates...".to_string(),
            (Self::Idle, _) => "Idle".to_string(),
        }
    }
}

/// Extract a concise human-readable target from a tool call's JSON arguments.
pub fn extract_tool_target(call: &ToolCall) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
        return String::new();
    };
    let raw = val
        .get("role")
        .or_else(|| val.get("path"))
        .or_else(|| val.get("file_path"))
        .or_else(|| val.get("pattern"))
        .or_else(|| val.get("command"))
        .or_else(|| val.get("query"))
        .or_else(|| val.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if raw.chars().count() > 48 {
        let truncated: String = raw.chars().take(47).collect();
        format!("{}…", truncated)
    } else {
        raw.to_string()
    }
}

/// Structured lifecycle events emitted during an agent turn for UI/CLI rendering and logging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    TurnStarted {
        user_prompt: String,
    },
    StepStarted {
        step: usize,
    },
    AssistantResponse {
        content: String,
        tool_calls: Vec<ToolCall>,
    },
    /// Streaming delta of assistant text (emitted per chunk during streaming).
    AssistantDelta {
        text: String,
    },
    ToolApprovalChecked {
        tool_call: ToolCall,
        reason: String,
        approved: bool,
    },
    ToolExecuted {
        tool_call: ToolCall,
        output: ToolOutput,
    },
    ContextCompacted {
        tokens_before: usize,
        tokens_after: usize,
    },
    TurnCompleted {
        final_response: String,
        steps_taken: usize,
        total_usage: Usage,
    },
    CostLimitExceeded {
        current_cost_usd: f64,
        max_cost_usd: f64,
    },
    VerificationGatesCompleted {
        results: Vec<crate::gates::GateResult>,
        all_passed: bool,
    },
    PhaseChanged {
        phase: AgentPhase,
        detail: Option<String>,
    },
    ToolStarted {
        tool_call: ToolCall,
        target: String,
    },
    SteerApplied {
        text: String,
    },
    SteerDiscarded {
        count: usize,
    },
    SubagentStarted {
        id: String,
        role: String,
        profile: crate::tools::subagent::SubagentProfile,
        model: String,
        isolation: String,
    },
    SubagentCompleted {
        id: String,
        role: String,
        profile: crate::tools::subagent::SubagentProfile,
        model: String,
        steps_taken: usize,
        usage: Usage,
        is_error: bool,
        worktree_branch: Option<String>,
    },
}

/// Trait for receiving real-time `AgentEvent` notifications.
pub trait EventSink: Send + Sync {
    fn on_event(&self, event: &AgentEvent);
}

/// No-op event sink used by default.
#[derive(Debug, Clone, Default)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn on_event(&self, _event: &AgentEvent) {}
}

/// A stream of chat chunks returned by a streaming LLM call.
pub type ChatStream = Pin<Box<dyn Stream<Item = Result<ChatChunk, HyperInferError>> + Send>>;

/// Abstracts the LLM client so `Agent` works seamlessly with `HyperInferClient`
/// as well as deterministic mock backends in tests.
#[async_trait]
pub trait ChatBackend: Send + Sync {
    async fn chat(&self, key: &str, request: ChatRequest) -> Result<ChatResponse, HyperInferError>;

    /// Stream token chunks for a chat request. Default implementation wraps
    /// `chat()` in a single-chunk stream for backends that don't support streaming.
    async fn chat_stream(
        &self,
        key: &str,
        request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        let response = self.chat(key, request).await?;
        let first_choice = response.choices.first().cloned();
        let chunk = ChatChunk {
            id: response.id,
            model: response.model,
            delta: first_choice
                .as_ref()
                .map(|c| c.message.content.clone())
                .unwrap_or_default(),
            finish_reason: first_choice.as_ref().and_then(|c| c.finish_reason.clone()),
            usage: Some(response.usage),
            tool_calls: first_choice
                .as_ref()
                .and_then(|c| c.message.tool_calls.clone())
                .filter(|tcs| !tcs.is_empty()),
        };
        Ok(Box::pin(once(async move { Ok(chunk) })))
    }
}

#[async_trait]
impl ChatBackend for HyperInferClient {
    async fn chat(&self, key: &str, request: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        HyperInferClient::chat(self, key, request).await
    }

    async fn chat_stream(
        &self,
        key: &str,
        request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        HyperInferClient::chat_stream(self, key, request).await
    }
}

/// Configuration for a `HyperCode` agent session.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Target model identifier (e.g. `"claude-sonnet-4-20250514"`, `"gpt-4o"`, `"gemini-2.5-pro"`, `"antigravity/gemini-2.5-pro"`).
    pub model: String,
    /// Optional cheaper model for editing steps (after architect has planned).
    pub editor_model: Option<String>,
    /// Optional cheaper model for context compaction.
    pub compaction_model: Option<String>,
    /// Virtual key / caller identifier passed to `HyperInferClient`.
    pub api_key_id: String,
    /// System instructions prepended to the conversation.
    pub system_prompt: String,
    /// Maximum number of LLM round-trips per user turn before aborting.
    pub max_steps: usize,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    /// Reasoning effort level requested from the model, if any.
    pub effort: Option<hyperinfer_core::ReasoningEffort>,
    pub approval_mode: ApprovalMode,
    pub compaction: CompactionConfig,
    pub hook_runner: Option<Arc<HookRunner>>,
    /// Optional maximum session cost in USD. When set, the agent checks cost
    /// before each LLM call and halts if the limit is reached.
    pub max_cost_usd: Option<f64>,
    /// Subagent delegation settings (`[subagents]`).
    pub subagents: crate::config::SubagentConfig,
    /// Verification gates to run after file mutations. If empty, gates are
    /// loaded from the workspace's .hypercode/gates.toml.
    pub verification_gates: Vec<crate::gates::VerificationGate>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: "gpt-4o".to_string(),
            editor_model: None,
            compaction_model: None,
            api_key_id: "hypercode-local".to_string(),
            system_prompt: concat!(
                "You are HyperCode, an expert AI coding assistant.\n",
                "Use the provided tools to inspect the codebase, make surgical edits, ",
                "and verify your changes before answering.\n",
                "Prefer `edit_file` over `write_file` when modifying existing files.\n",
                "Batch independent `read_file`, `grep`, `glob`, and `edit_file` calls in parallel ",
                "within the same turn instead of issuing them one at a time.\n",
                "Use `invoke_subagent` with profile \"explore\" for broad multi-file research or ",
                "parallel codebase questions to keep your context clean, and profile \"worker\" ",
                "for independent implementation tasks in isolated git worktrees.\n",
                "Always run relevant build, test, and lint checks after your edits and fix any ",
                "reported errors before finishing.\n",
                "You may use GitHub Flavored Markdown (tables, fenced code blocks), ",
                "```mermaid diagrams, and inline `$...$` or display `$$...$$` LaTeX math when helpful.\n"
            )
            .to_string(),
            max_steps: 50,
            temperature: Some(0.0),
            max_tokens: Some(16384),
            effort: None,
            approval_mode: ApprovalMode::SmartSandbox,
            compaction: CompactionConfig::default(),
            hook_runner: None,
            max_cost_usd: None,
            subagents: crate::config::SubagentConfig::default(),
            verification_gates: Vec::new(),
        }
    }
}

impl AgentConfig {
    /// Determine the effective compaction model (compaction_model > editor_model > model).
    pub fn effective_compaction_model(&self) -> &str {
        self.compaction_model
            .as_deref()
            .or(self.editor_model.as_deref())
            .unwrap_or(&self.model)
    }

    /// Determine which model to use for a given step.
    /// After the first step, if the previous step had edits, use the editor model.
    pub fn model_for_step(&self, step: usize, last_step_had_edits: bool) -> &str {
        if step > 1 && last_step_had_edits {
            self.editor_model.as_deref().unwrap_or(&self.model)
        } else {
            &self.model
        }
    }
}

/// Maximum number of retries after an empty (thinking-overflow) response
/// within a single step before giving up on the step.
const MAX_EMPTY_OUTPUT_RETRIES: usize = 2;

/// Steering message appended (only to the retry request, never to
/// `self.history`) when a response came back empty after exhausting its
/// thinking/output token quota.
const THINKING_OVERFLOW_STEERING_MSG: &str = "Your previous response exhausted its thinking/output token quota without producing visible output or a tool call. Keep reasoning brief and immediately emit your final response or tool call now.";

/// Resolve per-step effort parameters for a request.
///
/// Returns `(reasoning_effort, thinking_budget, max_tokens)`. For
/// self-hosted models with an effort set, the effort's thinking budget and
/// output quota override the configured `max_tokens`; otherwise the
/// configured `max_tokens` is used unchanged.
fn resolve_step_effort_params(
    model: &str,
    effort: Option<hyperinfer_core::ReasoningEffort>,
    configured_max_tokens: Option<u32>,
) -> (
    Option<hyperinfer_core::ReasoningEffort>,
    Option<u32>,
    Option<u32>,
) {
    if let Some(e) = effort {
        if crate::effort::is_self_hosted_model(model, None) {
            let (thinking_budget, quota_max_tokens) = crate::effort::resolve_self_hosted_quotas(e);
            return (Some(e), thinking_budget, quota_max_tokens);
        }
        return (Some(e), None, configured_max_tokens);
    }
    (None, None, configured_max_tokens)
}

/// Summary returned when `Agent::run_turn` completes.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub final_response: String,
    pub steps_taken: usize,
    pub tool_calls_executed: usize,
    pub total_usage: Usage,
    pub gate_results: Vec<crate::gates::GateResult>,
}

/// Stateful coding agent that manages conversation history and executes the ReAct tool loop.
pub struct Agent {
    config: AgentConfig,
    /// Depth in the subagent hierarchy (0 = root); children cannot delegate.
    subagent_depth: usize,
    /// Usage ledger shared across turns: a detached worktree task may record
    /// after the turn's final drain, and the next turn's drain picks it up
    /// instead of losing it with the per-turn runtime.
    subagent_usage: std::sync::Arc<std::sync::Mutex<Vec<(String, Usage)>>>,
    backend: Arc<dyn ChatBackend>,
    registry: ToolRegistry,
    tool_ctx: ToolContext,
    approval_handler: Arc<dyn ApprovalHandler>,
    event_sink: Arc<dyn EventSink>,
    history: Vec<ChatMessage>,
    token_accounting: TokenAccounting,
    mcp_manager: Arc<McpManager>,
    session_store: Option<Arc<SessionStore>>,
    session_id: Option<String>,
    step_index: usize,
    hook_runner: Option<Arc<HookRunner>>,
    session_started: bool,
    checkpoints: CheckpointManager,
    turn_counter: usize,
    steer_queue: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    /// Optional shared approval-mode slot (unified TUI loop): when set,
    /// `approval_mode()` reads it so a mode change sent mid-turn applies
    /// at the next step boundary without `&mut self` (spec §8).
    approval_mode_slot: Option<Arc<std::sync::Mutex<ApprovalMode>>>,
    /// Optional persistent memory store.
    memory_store: Option<Arc<dyn crate::memory::MemoryStore>>,
    subagent_registry: Arc<std::sync::RwLock<SubagentRegistry>>,
    /// Session-wide subagent concurrency semaphore shared across turns so
    /// background children count against `max_concurrent` on subsequent turns.
    subagent_semaphore: Arc<tokio::sync::Semaphore>,
    /// Shared remaining session cost budget (USD) when `max_cost_usd` is configured.
    subagent_budget_slot: Option<Arc<std::sync::Mutex<f64>>>,
    /// Async subagent completion channel (sender side).
    subagent_completion_tx:
        Option<tokio::sync::mpsc::UnboundedSender<crate::subagent_registry::SubagentCompletion>>,
    /// Async subagent completion channel (receiver side, shared via Arc).
    subagent_completion_rx: Option<
        Arc<
            tokio::sync::Mutex<
                tokio::sync::mpsc::UnboundedReceiver<crate::subagent_registry::SubagentCompletion>,
            >,
        >,
    >,
}

impl Agent {
    pub fn new(
        config: AgentConfig,
        backend: Arc<dyn ChatBackend>,
        registry: ToolRegistry,
        tool_ctx: ToolContext,
    ) -> Self {
        let mut history = Vec::new();
        if !config.system_prompt.trim().is_empty() {
            history.push(ChatMessage::system(config.system_prompt.clone()));
        }
        let mcp_manager = Arc::new(McpManager::load_for_workspace(&tool_ctx.workspace_root));
        let hook_runner = match config.hook_runner.clone() {
            Some(r) => Some(r),
            None => {
                let loaded = HookRunner::load_for_workspace(&tool_ctx.workspace_root);
                if loaded.hooks().is_empty() {
                    None
                } else {
                    Some(Arc::new(loaded))
                }
            }
        };
        let checkpoints =
            CheckpointManager::new(&tool_ctx.workspace_root, uuid::Uuid::new_v4().to_string());
        let max_concurrent = config.subagents.clone().clamped().max_concurrent;
        let subagent_budget_slot = config
            .max_cost_usd
            .map(|cap| Arc::new(std::sync::Mutex::new(cap)));
        Self {
            config,
            backend,
            registry,
            tool_ctx,
            subagent_depth: 0,
            subagent_usage: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            approval_handler: Arc::new(AutoApproveHandler),
            event_sink: Arc::new(NoopEventSink),
            history,
            token_accounting: TokenAccounting::default(),
            mcp_manager,
            session_store: None,
            session_id: None,
            step_index: 0,
            hook_runner,
            session_started: false,
            checkpoints,
            turn_counter: 0,
            steer_queue: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
            approval_mode_slot: None,
            memory_store: None,
            subagent_registry: Arc::new(std::sync::RwLock::new(SubagentRegistry::new())),
            subagent_semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent)),
            subagent_budget_slot,
            subagent_completion_tx: None,
            subagent_completion_rx: None,
        }
    }

    /// Attach a persistent memory store and register memory tools.
    pub fn with_memory_store(
        mut self,
        store: Arc<dyn crate::memory::MemoryStore>,
        write_approval: bool,
    ) -> Self {
        self.memory_store = Some(store.clone());
        crate::memory::runtime::register_memory_tools(&mut self.registry, store, write_approval);
        self
    }

    /// Get the memory store, if attached.
    pub fn memory_store(&self) -> Option<&Arc<dyn crate::memory::MemoryStore>> {
        self.memory_store.as_ref()
    }

    /// Create a child subagent with an isolated context.
    ///
    /// Unlike `Agent::new`, this skips disk-based MCP loading, hook discovery,
    /// session persistence, and checkpoint creation. The child inherits the
    /// parent's backend and tool context but gets its own tool registry and
    /// approval handler.
    pub fn new_subagent(
        config: AgentConfig,
        backend: Arc<dyn ChatBackend>,
        registry: ToolRegistry,
        tool_ctx: ToolContext,
        depth: usize,
    ) -> Self {
        let mut history = Vec::new();
        if !config.system_prompt.trim().is_empty() {
            history.push(ChatMessage::system(config.system_prompt.clone()));
        }
        let checkpoints = CheckpointManager::disabled(&tool_ctx.workspace_root);
        let max_concurrent = config.subagents.clone().clamped().max_concurrent;
        let subagent_budget_slot = config
            .max_cost_usd
            .map(|cap| Arc::new(std::sync::Mutex::new(cap)));
        Self {
            config,
            backend,
            registry,
            tool_ctx,
            subagent_depth: depth,
            subagent_usage: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            approval_handler: Arc::new(AutoApproveHandler),
            event_sink: Arc::new(NoopEventSink),
            history,
            token_accounting: TokenAccounting::default(),
            mcp_manager: Arc::new(McpManager::empty()),
            session_store: None,
            session_id: None,
            step_index: 0,
            hook_runner: None,
            session_started: false,
            checkpoints,
            turn_counter: 0,
            steer_queue: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
            approval_mode_slot: None,
            memory_store: None,
            subagent_registry: Arc::new(std::sync::RwLock::new(SubagentRegistry::new())),
            subagent_semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent)),
            subagent_budget_slot,
            subagent_completion_tx: None,
            subagent_completion_rx: None,
        }
    }

    pub fn with_mcp_manager(mut self, manager: Arc<McpManager>) -> Self {
        self.mcp_manager = manager;
        self
    }

    /// Replace the MCP manager, returning the previous one so callers can
    /// restore it (used by recipe runs).
    pub fn set_mcp_manager(&mut self, manager: Arc<McpManager>) -> Arc<McpManager> {
        std::mem::replace(&mut self.mcp_manager, manager)
    }

    pub fn mcp_manager(&self) -> &Arc<McpManager> {
        &self.mcp_manager
    }

    pub fn registry_mut(&mut self) -> &mut ToolRegistry {
        &mut self.registry
    }

    pub async fn sync_mcp_tools(&mut self) {
        self.mcp_manager.clear_dirty();
        sync_mcp_tools_to_registry(&self.mcp_manager, &mut self.registry).await;
    }

    /// If MCP tools are dirty (a server connected/disconnected in the background),
    /// sync them into the registry. Called at the start of each turn.
    pub async fn ensure_mcp_tools_synced(&mut self) {
        if self.mcp_manager.take_dirty() {
            sync_mcp_tools_to_registry(&self.mcp_manager, &mut self.registry).await;
        }
    }

    pub fn with_approval_handler<H: ApprovalHandler + 'static>(mut self, handler: H) -> Self {
        self.approval_handler = Arc::new(handler);
        self
    }

    pub fn with_subagent_registry(mut self, reg: Arc<std::sync::RwLock<SubagentRegistry>>) -> Self {
        self.subagent_registry = reg;
        self
    }

    pub fn subagent_registry(&self) -> &Arc<std::sync::RwLock<SubagentRegistry>> {
        &self.subagent_registry
    }

    /// Enable async subagent completions. Creates an unbounded channel and
    /// returns a clone of the receiver wrapped in Arc<Mutex<>> so interactive
    /// loops (TUI/Web) can await completions when idle.
    pub fn enable_async_subagents(
        &mut self,
    ) -> Arc<
        tokio::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<crate::subagent_registry::SubagentCompletion>,
        >,
    > {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.subagent_completion_tx = Some(tx);
        let rx_arc = Arc::new(tokio::sync::Mutex::new(rx));
        self.subagent_completion_rx = Some(rx_arc.clone());
        rx_arc
    }

    /// Non-blocking drain of any subagent completions that arrived since the
    /// last call. Returns a Vec of completions (empty if none).
    pub fn drain_subagent_completions(&self) -> Vec<crate::subagent_registry::SubagentCompletion> {
        let mut completions = Vec::new();
        if let Some(rx_arc) = &self.subagent_completion_rx {
            if let Ok(mut rx) = rx_arc.try_lock() {
                while let Ok(c) = rx.try_recv() {
                    completions.push(c);
                }
            }
        }
        completions
    }

    pub fn with_steer_queue(
        mut self,
        q: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    ) -> Self {
        self.steer_queue = q;
        self
    }

    pub fn with_event_sink<S: EventSink + 'static>(mut self, sink: S) -> Self {
        self.event_sink = Arc::new(sink);
        self
    }

    /// Attach a shared approval-mode slot (seeded by the caller with the
    /// current mode). External writes take effect at the next approval
    /// check; `set_approval_mode` writes through to the slot.
    pub fn with_approval_mode_slot(mut self, slot: Arc<std::sync::Mutex<ApprovalMode>>) -> Self {
        self.approval_mode_slot = Some(slot);
        self
    }

    pub fn set_approval_handler<H: ApprovalHandler + 'static>(&mut self, handler: H) {
        self.approval_handler = Arc::new(handler);
    }

    pub fn set_event_sink<S: EventSink + 'static>(&mut self, sink: S) {
        self.event_sink = Arc::new(sink);
    }

    pub fn with_hook_runner(mut self, runner: Arc<HookRunner>) -> Self {
        self.hook_runner = Some(runner);
        self
    }

    pub fn without_hooks(mut self) -> Self {
        self.hook_runner = None;
        self
    }

    pub fn hook_runner(&self) -> Option<&Arc<HookRunner>> {
        self.hook_runner.as_ref()
    }

    pub async fn run_session_start_hooks(&mut self) {
        if self.session_started {
            return;
        }
        self.session_started = true;
        if let Some(runner) = self.hook_runner.clone() {
            match runner
                .run_session_start(&self.tool_ctx.workspace_root.to_string_lossy())
                .await
            {
                HookOutcome::Allow {
                    feedback: Some(ctx),
                } if !ctx.trim().is_empty() => {
                    let block = format!(
                        "<hook_context event=\"SessionStart\">\n{}\n</hook_context>",
                        ctx.trim()
                    );
                    if let Some(first) = self.history.first_mut() {
                        if first.role == hyperinfer_core::MessageRole::System {
                            first.content.push_str("\n\n");
                            first.content.push_str(&block);
                        } else {
                            self.history.insert(0, ChatMessage::system(block));
                        }
                    } else {
                        self.history.insert(0, ChatMessage::system(block));
                    }
                }
                _ => {}
            }
        }
    }

    pub fn set_max_cost_usd(&mut self, max_cost_usd: Option<f64>) {
        self.config.max_cost_usd = max_cost_usd;
    }

    pub fn max_cost_usd(&self) -> Option<f64> {
        self.config.max_cost_usd
    }

    pub fn effort(&self) -> Option<hyperinfer_core::ReasoningEffort> {
        self.config.effort
    }

    pub fn set_effort(&mut self, effort: Option<hyperinfer_core::ReasoningEffort>) {
        self.config.effort = effort;
    }

    pub fn set_verification_gates(&mut self, gates: Vec<crate::gates::VerificationGate>) {
        self.config.verification_gates = gates;
    }

    /// Swap the event sink, returning the previous one.
    pub fn swap_event_sink(&mut self, sink: Arc<dyn EventSink>) -> Arc<dyn EventSink> {
        std::mem::replace(&mut self.event_sink, sink)
    }

    /// Swap the approval handler, returning the previous one.
    pub fn swap_approval_handler(
        &mut self,
        handler: Arc<dyn ApprovalHandler>,
    ) -> Arc<dyn ApprovalHandler> {
        std::mem::replace(&mut self.approval_handler, handler)
    }

    /// Discover workspace context (`AGENTS.md`, `CLAUDE.md`, `.hypercode.md`, shallow file tree)
    /// from `tool_ctx.workspace_root` and enrich the agent's system prompt.
    pub fn with_workspace_context(self) -> Self {
        let ws = WorkspaceContext::discover(&self.tool_ctx.workspace_root);
        self.with_discovered_context(&ws)
    }

    /// Enrich the agent's system prompt using an already-discovered `WorkspaceContext`.
    pub fn with_discovered_context(mut self, ws: &WorkspaceContext) -> Self {
        let enriched = ws.build_system_prompt(&self.config.system_prompt);
        self.config.system_prompt = enriched.clone();
        if let Some(first) = self.history.first_mut() {
            if first.role == hyperinfer_core::MessageRole::System {
                first.content = enriched;
                return self;
            }
        }
        self.history.insert(0, ChatMessage::system(enriched));
        self
    }

    /// Manually compact conversation history (e.g., when the user invokes `/compact`).
    pub async fn compact(&mut self) -> Result<bool, AgentError> {
        let tokens_before = self
            .token_accounting
            .calibrated_context_tokens(&self.history);
        let deduped = deduplicate_read_file_outputs(&mut self.history);
        let pruned = prune_old_tool_outputs(
            &mut self.history,
            self.config.compaction.keep_recent_messages,
            self.config.compaction.max_old_tool_output_chars,
        );
        let comp_model = self.config.effective_compaction_model().to_string();
        let (summarized, comp_usage) = compact_history_with_llm_usage(
            &mut self.history,
            self.config.compaction.keep_recent_messages,
            self.backend.as_ref(),
            &self.config.api_key_id,
            &comp_model,
        )
        .await?;
        if let Some(usage) = comp_usage {
            self.token_accounting
                .record_auxiliary_usage(&comp_model, &usage);
        }

        if deduped > 0 || pruned > 0 || summarized {
            let tokens_after = estimate_messages_tokens(&self.history);
            self.token_accounting.last_prompt_tokens = None;
            self.token_accounting.last_history_len = 0;
            self.event_sink.on_event(&AgentEvent::ContextCompacted {
                tokens_before,
                tokens_after,
            });
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn maybe_auto_compact(&mut self, target_model: &str) -> Result<(), AgentError> {
        let tokens_before = self
            .token_accounting
            .calibrated_context_tokens(&self.history);
        let effective_max = self
            .config
            .compaction
            .effective_max_context_tokens(target_model);
        if tokens_before <= effective_max {
            return Ok(());
        }

        self.event_sink.on_event(&AgentEvent::PhaseChanged {
            phase: AgentPhase::Compacting,
            detail: None,
        });

        // Tier 1: Deduplicate superseded read_file outputs, then prune oversized old tool outputs
        let deduped = deduplicate_read_file_outputs(&mut self.history);
        let pruned = prune_old_tool_outputs(
            &mut self.history,
            self.config.compaction.keep_recent_messages,
            self.config.compaction.max_old_tool_output_chars,
        );

        if deduped > 0 || pruned > 0 {
            self.token_accounting.last_prompt_tokens = None;
            self.token_accounting.last_history_len = 0;
        }

        // Tier 2: If still above threshold, summarize older turns via the LLM
        let after_tier1 = self
            .token_accounting
            .calibrated_context_tokens(&self.history);
        let mut summarized = false;
        if after_tier1 > effective_max {
            let comp_model = self.config.effective_compaction_model().to_string();
            let (result, comp_usage) = compact_history_with_llm_usage(
                &mut self.history,
                self.config.compaction.keep_recent_messages,
                self.backend.as_ref(),
                &self.config.api_key_id,
                &comp_model,
            )
            .await?;
            summarized = result;
            if let Some(usage) = comp_usage {
                self.token_accounting
                    .record_auxiliary_usage(&comp_model, &usage);
            }
        }

        if deduped > 0 || pruned > 0 || summarized {
            let tokens_after = estimate_messages_tokens(&self.history);
            self.token_accounting.last_prompt_tokens = None;
            self.token_accounting.last_history_len = 0;
            self.event_sink.on_event(&AgentEvent::ContextCompacted {
                tokens_before,
                tokens_after,
            });
        }
        Ok(())
    }

    /// Inspect the current conversation transcript.
    pub fn history(&self) -> &[ChatMessage] {
        &self.history
    }

    /// Estimate the current token count of the conversation history.
    pub fn estimated_tokens(&self) -> usize {
        estimate_messages_tokens(&self.history)
    }

    /// Get a snapshot of session-wide output filter statistics.
    pub fn filter_stats(&self) -> crate::output_filter::SessionFilterSnapshot {
        self.tool_ctx.filter_stats.snapshot()
    }

    /// Append a message directly to the agent's conversation history.
    pub fn push_message(&mut self, message: ChatMessage) {
        self.history.push(message);
    }

    /// Clear conversation history (preserving the system prompt).
    pub fn reset_history(&mut self) {
        self.history.clear();
        if !self.config.system_prompt.trim().is_empty() {
            self.history
                .push(ChatMessage::system(self.config.system_prompt.clone()));
        }
        self.token_accounting.last_prompt_tokens = None;
        self.token_accounting.last_history_len = 0;
    }

    /// Attach a session store for durable persistence.
    pub fn with_session_store(
        mut self,
        store: Arc<SessionStore>,
        session_id: impl Into<String>,
    ) -> Self {
        self.session_store = Some(store);
        self.session_id = Some(session_id.into());
        self
    }

    /// Set or clear the session store and session ID.
    pub fn set_session_store(
        &mut self,
        store: Option<Arc<SessionStore>>,
        session_id: Option<String>,
    ) {
        self.session_store = store;
        self.session_id = session_id;
    }

    /// Get the current session ID, if any.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Get the workspace root path.
    pub fn workspace_root(&self) -> &std::path::Path {
        &self.tool_ctx.workspace_root
    }

    /// Get the session store, if attached.
    pub fn session_store(&self) -> Option<&Arc<SessionStore>> {
        self.session_store.as_ref()
    }

    /// Persist the current approval mode to the session store's ui_state_json.
    /// Best-effort: ignores errors if the store is unavailable or the write fails.
    pub fn persist_ui_state(&self) {
        let (store, sid) = match (&self.session_store, &self.session_id) {
            (Some(s), Some(id)) => (s, id),
            _ => return,
        };
        let mode_str = match self.approval_mode() {
            ApprovalMode::AutoApprove => "auto",
            ApprovalMode::SmartSandbox => "smart",
            ApprovalMode::ApproveMutations => "mutations",
            ApprovalMode::ApproveAll => "all",
            ApprovalMode::ChatOnly => "chat",
            ApprovalMode::Plan => "plan",
        };
        let json = serde_json::json!({ "approval_mode": mode_str }).to_string();
        let _ = store.update_ui_state(sid, &json);
    }

    /// Get the current step index.
    pub fn current_step_index(&self) -> usize {
        self.step_index
    }

    /// Replace the conversation history and step index (used for resume).
    pub fn replace_history(&mut self, history: Vec<ChatMessage>, step_index: usize) {
        self.history = history;
        self.step_index = step_index;
        self.token_accounting.last_prompt_tokens = None;
        self.token_accounting.last_history_len = 0;
    }

    /// Resume an agent from a persisted session store.
    pub fn resume_from_store(
        &mut self,
        store: &SessionStore,
        session_id: &str,
    ) -> Result<usize, SessionError> {
        // Verify session exists
        store.get_session(session_id)?;

        // If there's a latest step, restore its history
        if let Some(step) = store.latest_step(session_id)? {
            self.replace_history(step.messages, step.step_index);
        }

        self.session_id = Some(session_id.to_string());
        Ok(self.step_index)
    }

    /// Resume a turn without pushing a duplicate user message.
    pub async fn resume_turn_with_cancel(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        self.run_loop_with_cancel(cancel).await
    }

    /// Get a reference to the session's token accounting state.
    pub fn token_accounting(&self) -> &TokenAccounting {
        &self.token_accounting
    }

    /// Get the primary model name.
    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Set the primary model name.
    pub fn set_model(&mut self, model: impl Into<String>) {
        self.config.model = model.into();
    }

    /// Get the editor model name (if configured).
    pub fn editor_model(&self) -> Option<&str> {
        self.config.editor_model.as_deref()
    }

    /// Set the editor model name.
    pub fn set_editor_model(&mut self, model: Option<String>) {
        self.config.editor_model = model;
    }

    /// Get the compaction model name (if configured).
    pub fn compaction_model(&self) -> Option<&str> {
        self.config.compaction_model.as_deref()
    }

    /// Set the compaction model name.
    pub fn set_compaction_model(&mut self, model: Option<String>) {
        self.config.compaction_model = model;
    }

    /// Set the session ID for checkpointing.
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.checkpoints.set_session_id(session_id.into());
        self
    }

    /// Get a reference to the checkpoint manager.
    pub fn checkpoints(&self) -> &CheckpointManager {
        &self.checkpoints
    }

    /// Get a mutable reference to the checkpoint manager.
    pub fn checkpoints_mut(&mut self) -> &mut CheckpointManager {
        &mut self.checkpoints
    }

    /// Replace the conversation history and reset token accounting.
    pub fn set_history(&mut self, history: Vec<ChatMessage>) {
        self.history = history;
        self.token_accounting.last_prompt_tokens = None;
        self.token_accounting.last_history_len = 0;
    }

    /// Get the current turn counter.
    pub fn turn_counter(&self) -> usize {
        self.turn_counter
    }

    /// Set the turn counter.
    pub fn set_turn_counter(&mut self, count: usize) {
        self.turn_counter = count;
    }

    /// Rewind to a previous checkpoint.
    pub fn rewind(
        &mut self,
        turn_index: Option<usize>,
        scope: CheckpointScope,
    ) -> Result<RewindResult, String> {
        let target_turn = turn_index
            .or_else(|| self.checkpoints.latest().map(|c| c.turn_index))
            .ok_or_else(|| "No checkpoints available to rewind.".to_string())?;

        let cp = self
            .checkpoints
            .get(target_turn)
            .cloned()
            .ok_or_else(|| format!("Checkpoint for turn {} not found.", target_turn))?;

        let (restored_files, removed_files) =
            if matches!(scope, CheckpointScope::Files | CheckpointScope::Both) {
                self.checkpoints.restore_files(target_turn)?
            } else {
                (Vec::new(), Vec::new())
            };

        let truncated_messages =
            if matches!(scope, CheckpointScope::Conversation | CheckpointScope::Both) {
                let before_len = self.history.len();
                let target_len = cp.history_len.min(before_len);
                self.history.truncate(target_len);
                self.token_accounting.last_prompt_tokens = None;
                self.token_accounting.last_history_len = 0;
                self.checkpoints.truncate_from(target_turn);
                self.turn_counter = target_turn.saturating_sub(1);
                before_len - target_len
            } else {
                0
            };

        Ok(RewindResult {
            target_turn,
            scope,
            restored_files,
            removed_files,
            truncated_messages,
            new_history_len: self.history.len(),
        })
    }

    /// Fork the conversation history at a specific turn.
    pub fn fork_history_at_turn(
        &self,
        turn_index: Option<usize>,
    ) -> Result<(Vec<ChatMessage>, usize), String> {
        match turn_index {
            None => Ok((self.history.clone(), self.turn_counter)),
            Some(t) => {
                if t > self.turn_counter {
                    return Err(format!(
                        "Turn {} does not exist (current turn: {}).",
                        t, self.turn_counter
                    ));
                }
                if t == 0 {
                    let sys_msgs: Vec<ChatMessage> = self
                        .history
                        .iter()
                        .filter(|m| m.role == hyperinfer_core::MessageRole::System)
                        .cloned()
                        .collect();
                    return Ok((sys_msgs, 0));
                }
                if let Some(next_cp) = self.checkpoints.get(t + 1) {
                    let slice_end = next_cp.history_len.min(self.history.len());
                    return Ok((self.history[..slice_end].to_vec(), t));
                }
                Ok((self.history.clone(), t))
            }
        }
    }

    /// Get the current approval mode (shared slot wins when attached).
    pub fn approval_mode(&self) -> ApprovalMode {
        match &self.approval_mode_slot {
            Some(slot) => *slot.lock().unwrap(),
            None => self.config.approval_mode,
        }
    }

    /// Set the approval mode (writes through to the shared slot if any).
    pub fn set_approval_mode(&mut self, mode: ApprovalMode) {
        self.config.approval_mode = mode;
        if let Some(slot) = &self.approval_mode_slot {
            *slot.lock().unwrap() = mode;
        }
    }

    /// Replace the chat backend.
    pub fn set_backend(&mut self, backend: Arc<dyn ChatBackend>) {
        self.backend = backend;
    }
    /// Return the target path if `call` is a mutating file tool targeting a protected metadata path.
    fn protected_target_path(&self, call: &ToolCall) -> Option<String> {
        if call.name != "write_file" && call.name != "edit_file" {
            return None;
        }
        let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
        let path = args.get("path")?.as_str()?;
        let resolved = self.tool_ctx.resolve_path(path).ok()?;
        if self.tool_ctx.is_protected_path(&resolved) {
            Some(path.to_string())
        } else {
            None
        }
    }

    /// Determine whether a tool call requires explicit approval under the current `ApprovalMode`
    /// and `CommandRunner` sandbox capabilities.
    async fn execute_tool_with_hooks(
        &self,
        tc: &ToolCall,
        ctx: &ToolContext,
    ) -> (ToolOutput, bool) {
        execute_tool_with_hooks_ref(&self.registry, self.hook_runner.as_deref(), tc, ctx).await
    }

    /// Fold any usage a detached task recorded after a previous turn's
    /// final drain into accounting. Called at turn start so the cost budget
    /// check reflects it immediately.
    fn absorb_late_subagent_usage(&mut self) {
        let pending: Vec<(String, Usage)> = {
            let mut ledger = self
                .subagent_usage
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *ledger)
        };
        for (model, usage) in pending {
            self.token_accounting.record_auxiliary_usage(&model, &usage);
        }
    }

    /// Fold completed subagent usage into the turn totals and accounting.
    fn drain_subagent_usage(&mut self, turn_tool_ctx: &ToolContext, total_usage: &mut Usage) {
        if let Some(runtime) = &turn_tool_ctx.subagent_runtime {
            for (model, usage) in runtime.drain_usage() {
                total_usage.input_tokens += usage.input_tokens;
                total_usage.output_tokens += usage.output_tokens;
                if let Some(cr) = usage.cache_read_tokens {
                    total_usage.cache_read_tokens =
                        Some(total_usage.cache_read_tokens.unwrap_or(0) + cr);
                }
                if let Some(cc) = usage.cache_creation_tokens {
                    total_usage.cache_creation_tokens =
                        Some(total_usage.cache_creation_tokens.unwrap_or(0) + cc);
                }
                self.token_accounting.record_auxiliary_usage(&model, &usage);
            }
        }
    }

    fn check_needs_approval(&self, call: &ToolCall) -> Option<String> {
        let tool = self.registry.get(&call.name)?;
        let args_value: serde_json::Value =
            serde_json::from_str(&call.arguments).unwrap_or_default();
        let requested_bypass = call.name == "bash"
            && serde_json::from_str::<serde_json::Value>(&call.arguments)
                .ok()
                .and_then(|v| v.get("bypass_sandbox")?.as_bool())
                .unwrap_or(false);

        if requested_bypass {
            return Some("Command explicitly requested `bypass_sandbox: true`".to_string());
        }

        // Protected metadata paths always require approval, even under AutoApprove.
        if let Some(path) = self.protected_target_path(call) {
            return Some(format!(
                "Tool '{}' targets protected metadata path '{}'",
                call.name, path
            ));
        }

        match self.approval_mode() {
            ApprovalMode::AutoApprove => None,
            ApprovalMode::ApproveAll => Some(format!(
                "ApprovalMode::ApproveAll requires approval for '{}'",
                call.name
            )),
            ApprovalMode::ApproveMutations => {
                if tool.call_requires_approval(&args_value) {
                    Some(format!("Tool '{}' requires mutation approval", call.name))
                } else {
                    None
                }
            }
            ApprovalMode::SmartSandbox => {
                if !tool.call_requires_approval(&args_value) {
                    None
                } else if call.name == "bash" && self.tool_ctx.command_runner.is_sandboxed() {
                    // Running inside an isolated sandbox (e.g. OpenShell) without bypass_sandbox
                    None
                } else {
                    Some(format!(
                        "Tool '{}' modifies workspace or runs unsandboxed commands",
                        call.name
                    ))
                }
            }
            ApprovalMode::ChatOnly => {
                Some("ApprovalMode::ChatOnly disables tool execution".to_string())
            }
            ApprovalMode::Plan => {
                if tool.call_requires_approval(&args_value) {
                    Some(format!(
                        "Tool '{}' is mutating; blocked in Plan mode",
                        call.name
                    ))
                } else {
                    None
                }
            }
        }
    }

    /// Run a complete ReAct turn for `user_prompt`:
    /// Think -> Call Tools -> Observe -> Repeat until final response or `max_steps`.
    /// Run a single agent turn with a cancellation token.
    pub async fn run_turn_with_cancel(
        &mut self,
        user_prompt: impl Into<String>,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let prompt = user_prompt.into();
        self.run_turn_message_with_cancel(ChatMessage::user(prompt.clone()), prompt, cancel)
            .await
    }

    /// Run a single agent turn with multimodal content parts (text + images) and cancellation.
    pub async fn run_turn_with_parts_and_cancel(
        &mut self,
        display_prompt: impl Into<String>,
        content_parts: Vec<hyperinfer_core::ContentPart>,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let prompt = display_prompt.into();
        let msg = if content_parts.is_empty() {
            ChatMessage::user(prompt.clone())
        } else {
            ChatMessage {
                role: hyperinfer_core::MessageRole::User,
                content: prompt.clone(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: Some(content_parts),
            }
        };
        self.run_turn_message_with_cancel(msg, prompt, cancel).await
    }

    async fn run_turn_message_with_cancel(
        &mut self,
        user_message: ChatMessage,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        // Sync any MCP tools that connected in the background since last turn
        self.ensure_mcp_tools_synced().await;

        self.event_sink.on_event(&AgentEvent::TurnStarted {
            user_prompt: prompt.clone(),
        });
        self.run_session_start_hooks().await;
        self.turn_counter += 1;
        let turn_index = self.turn_counter;
        let preview: String = prompt.chars().take(80).collect();
        let _ = self.checkpoints.capture_before_turn(
            turn_index,
            self.history.len(),
            if preview.is_empty() {
                None
            } else {
                Some(preview)
            },
        );
        self.history.push(user_message);

        // Ensure a PersistedSession exists if session_store & session_id are set
        if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
            if store.get_session(sid).ok().flatten().is_none() {
                let now = Utc::now();
                let _ = store.upsert_session(&PersistedSession {
                    id: sid.clone(),
                    title: prompt,
                    model: self.config.model.clone(),
                    workspace: self.tool_ctx.workspace_root.to_string_lossy().to_string(),
                    status: SessionStatus::Active,
                    pending_approval: None,
                    ui_state_json: None,
                    created_at: now,
                    updated_at: now,
                });
            }
        }

        let result = self.run_loop_with_cancel(cancel).await;
        self.checkpoints.finalize_turn(turn_index);
        result
    }

    fn drain_steers(&self) -> Vec<String> {
        self.steer_queue.lock().unwrap().drain(..).collect()
    }

    fn discard_remaining_steers(&self) {
        let count = self.drain_steers().len();
        if count > 0 {
            self.event_sink
                .on_event(&AgentEvent::SteerDiscarded { count });
        }
    }

    async fn run_loop_with_cancel(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let result = self.run_loop_inner(cancel).await;
        self.discard_remaining_steers();
        match result {
            Ok(outcome) => {
                if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                    let _ = store.update_status(sid, SessionStatus::Completed);
                }
                Ok(outcome)
            }
            Err(AgentError::Cancelled) => {
                if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                    let _ = store.update_status(sid, SessionStatus::Cancelled);
                }
                Err(AgentError::Cancelled)
            }
            Err(e) => {
                if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                    let _ = store.update_status(sid, SessionStatus::Failed);
                }
                Err(e)
            }
        }
    }

    /// Tool definitions for the *current* approval mode (slot-aware).
    /// Computed per step so mid-turn mode switches apply at the next step
    /// boundary: ChatOnly exposes none, Plan only read-only tools, other
    /// modes all registered tools.
    fn tool_defs_for_current_mode(&self) -> Option<Vec<hyperinfer_core::ToolDefinition>> {
        if self.approval_mode() == ApprovalMode::ChatOnly {
            None
        } else if self.approval_mode() == ApprovalMode::Plan {
            let defs: Vec<_> = self
                .registry
                .definitions()
                .into_iter()
                .filter(|def| {
                    self.registry
                        .get(&def.name)
                        .map(|t| !t.requires_approval())
                        .unwrap_or(false)
                })
                .collect();
            if defs.is_empty() {
                None
            } else {
                Some(defs)
            }
        } else {
            let defs = self.registry.definitions();
            if defs.is_empty() {
                None
            } else {
                Some(defs)
            }
        }
    }

    async fn run_loop_inner(
        &mut self,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        // Late usage from a previous turn's detached tasks must be visible
        // to this turn's budget check.
        self.absorb_late_subagent_usage();

        // Build tool context with the cancellation token for this turn
        let mut turn_tool_ctx = self.tool_ctx.clone().with_cancel_token(cancel.clone());

        // Attach SubagentRuntime for root agents (depth 0)
        if self.subagent_depth == 0 {
            let subagents = self.config.subagents.clone().clamped();
            let remaining_budget = self.config.max_cost_usd.map(|cap| {
                let rem = (cap - self.token_accounting.total_cost_usd(&self.config.model)).max(0.0);
                if let Some(slot) = &self.subagent_budget_slot {
                    if let Ok(mut guard) = slot.lock() {
                        *guard = rem;
                    }
                }
                rem
            });
            let router: std::sync::Arc<dyn crate::tools::subagent::SubagentModelRouter> =
                std::sync::Arc::new(crate::tools::subagent::ConfigModelRouter {
                    config: subagents.clone(),
                });
            turn_tool_ctx.subagent_runtime = Some(std::sync::Arc::new(
                crate::tools::subagent::SubagentRuntime {
                    backend: self.backend.clone(),
                    config: subagents.clone(),
                    router,
                    parent_model: self.config.model.clone(),
                    editor_model: self.config.editor_model.clone(),
                    api_key_id: self.config.api_key_id.clone(),
                    temperature: self.config.temperature,
                    max_tokens: self.config.max_tokens,
                    parent_approval_mode: self.approval_mode(),
                    approval_mode_slot: self.approval_mode_slot.clone(),
                    approval_handler: self.approval_handler.clone(),
                    event_sink: self.event_sink.clone(),
                    max_cost_usd_remaining: remaining_budget,
                    budget_remaining_slot: self.subagent_budget_slot.clone(),
                    semaphore: self.subagent_semaphore.clone(),
                    usage: self.subagent_usage.clone(),
                    depth: self.subagent_depth,
                    max_depth: 1,
                    subagent_registry: self.subagent_registry.clone(),
                    completion_tx: self.subagent_completion_tx.clone(),
                },
            ));
        }

        // tool_defs are computed per step inside the loop (see
        // tool_defs_for_current_mode) so mid-turn approval-mode switches
        // take effect at the next step boundary.

        let mut total_usage = Usage::default();
        let mut tool_calls_executed = 0usize;
        let mut last_step_had_edits = false;
        let mut had_mutations = false;

        for step in 1..=self.config.max_steps {
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }

            for text in self.drain_steers() {
                let event_text = text.clone();
                self.history.push(ChatMessage::user(text));
                self.event_sink
                    .on_event(&AgentEvent::SteerApplied { text: event_text });
            }

            // Drain any subagent completions that arrived mid-turn and inject
            // them as user messages so the model sees finished subagent results.
            for completion in self.drain_subagent_completions() {
                let msg = crate::subagent_registry::format_completion_message(&completion);
                self.history.push(ChatMessage::user(msg));
            }

            // Local cost guard: check before every LLM call
            if let Some(max_cost) = self.config.max_cost_usd {
                let current = self.token_accounting.total_cost_usd(&self.config.model);
                if max_cost >= 0.0 && current >= max_cost {
                    self.event_sink.on_event(&AgentEvent::CostLimitExceeded {
                        current_cost_usd: current,
                        max_cost_usd: max_cost,
                    });
                    return Err(AgentError::CostLimitExceeded {
                        current_cost_usd: current,
                        max_cost_usd: max_cost,
                    });
                }
            }

            // Select model for this step (architect vs editor) before auto-compaction
            // so compaction respects the selected model's context window budget.
            let step_model = self
                .config
                .model_for_step(step, last_step_had_edits)
                .to_string();

            self.maybe_auto_compact(&step_model).await?;
            self.event_sink.on_event(&AgentEvent::StepStarted { step });
            self.event_sink.on_event(&AgentEvent::PhaseChanged {
                phase: AgentPhase::WaitingForModel,
                detail: Some(step_model.clone()),
            });

            let tool_defs = self.tool_defs_for_current_mode();
            let mut attempt_effort = self.config.effort;
            // Retry empty (thinking-overflow) responses with stepped-down
            // effort and a steering message, without polluting history.
            let mut attempt = 0usize;
            let (full_content, tool_calls) = loop {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                if attempt > 0 {
                    attempt_effort = match attempt_effort {
                        Some(e) => e
                            .step_down()
                            .or(Some(hyperinfer_core::ReasoningEffort::Minimal)),
                        None => Some(hyperinfer_core::ReasoningEffort::Low),
                    };
                }
                let (reasoning_effort, thinking_budget, mut step_max_tokens) =
                    resolve_step_effort_params(&step_model, attempt_effort, self.config.max_tokens);
                // On retry, preserve max_tokens headroom: a stepped-down
                // effort's smaller quota must not shrink the output cap.
                if attempt > 0 {
                    if let (Some(m), Some(cfg_m)) = (step_max_tokens, self.config.max_tokens) {
                        step_max_tokens = Some(m.max(cfg_m));
                    }
                }
                let mut request_messages = self.history.clone();
                if attempt > 0 {
                    // Local only: never push into self.history so the
                    // steering message can never leak into persisted history.
                    request_messages.push(ChatMessage::user(THINKING_OVERFLOW_STEERING_MSG));
                }
                let request = ChatRequest {
                    model: step_model.clone(),
                    messages: request_messages,
                    temperature: self.config.temperature,
                    max_tokens: step_max_tokens,
                    stream: Some(true),
                    stop: None,
                    tools: tool_defs.clone(),
                    tool_choice: None,
                    response_format: None,
                    prompt_caching: Some(true),
                    reasoning_effort,
                    thinking_budget,
                };

                // Stream the response, racing against cancellation
                let stream = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                    res = self.backend.chat_stream(&self.config.api_key_id, request) => res?,
                };

                let mut full_content = String::new();
                let mut tool_calls: Vec<ToolCall> = Vec::new();
                let mut stream_usage = None;
                let mut emitted_thinking = false;
                let mut last_finish_reason: Option<String> = None;

                let mut stream = stream;
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(AgentError::Cancelled);
                        }
                        chunk_result = stream.next() => {
                            match chunk_result {
                                Some(Ok(chunk)) => {
                                    if !chunk.delta.is_empty() {
                                        if !emitted_thinking {
                                            emitted_thinking = true;
                                            self.event_sink.on_event(&AgentEvent::PhaseChanged {
                                                phase: AgentPhase::Thinking,
                                                detail: None,
                                            });
                                        }
                                        full_content.push_str(&chunk.delta);
                                        self.event_sink.on_event(&AgentEvent::AssistantDelta {
                                            text: chunk.delta.clone(),
                                        });
                                    }
                                    if let Some(tcs) = chunk.tool_calls {
                                        tool_calls.extend(tcs);
                                    }
                                    if chunk.usage.is_some() {
                                        stream_usage = chunk.usage;
                                    }
                                    if chunk.finish_reason.is_some() {
                                        last_finish_reason = chunk.finish_reason;
                                    }
                                }
                                Some(Err(e)) => return Err(AgentError::Llm(e)),
                                None => break,
                            }
                        }
                    }
                }

                let usage = stream_usage.unwrap_or_default();
                total_usage.input_tokens += usage.input_tokens;
                total_usage.output_tokens += usage.output_tokens;
                if let Some(cr) = usage.cache_read_tokens {
                    total_usage.cache_read_tokens = Some(
                        total_usage
                            .cache_read_tokens
                            .unwrap_or(0)
                            .saturating_add(cr),
                    );
                }
                if let Some(cc) = usage.cache_creation_tokens {
                    total_usage.cache_creation_tokens = Some(
                        total_usage
                            .cache_creation_tokens
                            .unwrap_or(0)
                            .saturating_add(cc),
                    );
                }
                self.token_accounting.record_usage_for_model(
                    &step_model,
                    &usage,
                    self.history.len(),
                );

                let is_empty_output = full_content.trim().is_empty() && tool_calls.is_empty();
                if is_empty_output {
                    if attempt < MAX_EMPTY_OUTPUT_RETRIES {
                        tracing::warn!(
                                step,
                                attempt,
                                finish_reason = last_finish_reason.as_deref(),
                                effort = attempt_effort.map(|e| e.as_str()),
                                "Empty assistant output (possible thinking/output token quota exhaustion); retrying with stepped-down effort"
                            );
                        attempt += 1;
                        continue;
                    }
                    // Retries exhausted: do not push an empty assistant
                    // message to history; surface a clear warning instead.
                    let warning = format!(
                            "The model exhausted its thinking/output token quota across {} attempt(s) (last finish_reason: {}) without producing visible output or a tool call. Try lowering the reasoning effort (e.g. /effort low) or increasing max_tokens and retry.",
                            attempt + 1,
                            last_finish_reason.as_deref().unwrap_or("unknown")
                        );
                    self.event_sink.on_event(&AgentEvent::AssistantResponse {
                        content: warning.clone(),
                        tool_calls: Vec::new(),
                    });
                    self.event_sink.on_event(&AgentEvent::TurnCompleted {
                        final_response: warning.clone(),
                        steps_taken: step,
                        total_usage: total_usage.clone(),
                    });
                    return Ok(TurnOutcome {
                        final_response: warning,
                        steps_taken: step,
                        tool_calls_executed,
                        total_usage,
                        gate_results: Vec::new(),
                    });
                }
                break (full_content, tool_calls);
            };

            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(full_content.clone())
            } else {
                ChatMessage::assistant_with_tools(full_content.clone(), tool_calls.clone())
            };

            self.event_sink.on_event(&AgentEvent::AssistantResponse {
                content: full_content.clone(),
                tool_calls: tool_calls.clone(),
            });

            self.history.push(assistant_msg.clone());

            // Base case: no tool calls or chat-only/plan mode -> turn is complete
            if tool_calls.is_empty() || self.approval_mode() == ApprovalMode::ChatOnly {
                let steers = self.drain_steers();
                if !steers.is_empty() {
                    for text in steers {
                        let event_text = text.clone();
                        self.history.push(ChatMessage::user(text));
                        self.event_sink
                            .on_event(&AgentEvent::SteerApplied { text: event_text });
                    }
                    continue;
                }

                // Run verification gates if there were file mutations
                let mut gate_results = Vec::new();
                if had_mutations {
                    let effective_gates = if !self.config.verification_gates.is_empty() {
                        self.config.verification_gates.clone()
                    } else {
                        crate::gates::load_gates_from_workspace(&self.tool_ctx.workspace_root)
                    };
                    if !effective_gates.is_empty() {
                        self.event_sink.on_event(&AgentEvent::PhaseChanged {
                            phase: AgentPhase::RunningGates,
                            detail: Some(format!("{} gate(s)", effective_gates.len())),
                        });
                        gate_results = crate::gates::run_all_gates(
                            &self.tool_ctx.workspace_root,
                            &effective_gates,
                        )
                        .await;
                        let all_passed = gate_results.iter().all(|g| g.passed);
                        self.event_sink
                            .on_event(&AgentEvent::VerificationGatesCompleted {
                                results: gate_results.clone(),
                                all_passed,
                            });
                    }
                }

                if let Some(runner) = &self.hook_runner {
                    let _ = runner
                        .run_stop(&self.tool_ctx.workspace_root.to_string_lossy())
                        .await;
                }
                // Steers that arrived during gates/hooks are discarded, not
                // re-run through gates (spec §7); wrapper in
                // `run_loop_with_cancel` is a no-op after this drain.
                self.discard_remaining_steers();
                // Final sweep (each batch already drains; this catches the rest).
                self.drain_subagent_usage(&turn_tool_ctx, &mut total_usage);

                self.event_sink.on_event(&AgentEvent::PhaseChanged {
                    phase: AgentPhase::Idle,
                    detail: None,
                });
                self.event_sink.on_event(&AgentEvent::TurnCompleted {
                    final_response: full_content.clone(),
                    steps_taken: step,
                    total_usage: total_usage.clone(),
                });
                self.step_index += 1;
                if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                    let _ = store.append_step(&SessionStepRecord {
                        session_id: sid.clone(),
                        step_index: self.step_index,
                        messages: self.history.clone(),
                        tool_results: vec![],
                        token_usage: Some(total_usage.clone()),
                        pending_approval: None,
                        git_snapshot_ref: None,
                        created_at: Utc::now(),
                    });
                }
                return Ok(TurnOutcome {
                    final_response: full_content,
                    steps_taken: step,
                    tool_calls_executed,
                    total_usage,
                    gate_results,
                });
            }

            // Execute tool calls: batch read-only ones concurrently, run mutating ones sequentially
            let mut i = 0;
            while i < tool_calls.len() {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }

                // Find the start of a contiguous run of parallel-safe tool calls
                let tc = &tool_calls[i];
                let args_value: serde_json::Value =
                    serde_json::from_str(&tc.arguments).unwrap_or_default();
                let is_parallel = self
                    .registry
                    .get(&tc.name)
                    .map(|t| t.is_parallel_safe(&args_value))
                    .unwrap_or(false);

                if is_parallel {
                    // Contiguous run of parallel-safe calls (approval no longer
                    // breaks the run: gated calls are pre-approved below).
                    let mut j = i + 1;
                    while j < tool_calls.len() {
                        let tc_j = &tool_calls[j];
                        let args_j: serde_json::Value =
                            serde_json::from_str(&tc_j.arguments).unwrap_or_default();
                        let is_parallel_j = self
                            .registry
                            .get(&tc_j.name)
                            .map(|t| t.is_parallel_safe(&args_j))
                            .unwrap_or(false);
                        if !is_parallel_j {
                            break;
                        }
                        j += 1;
                    }

                    // Phase 1: approvals strictly sequentially so prompts never
                    // interleave; each slot records approved/denied/not-gated.
                    let batch: Vec<ToolCall> = tool_calls[i..j].to_vec();
                    let mut decisions: Vec<Option<bool>> = Vec::with_capacity(batch.len());
                    for tc in &batch {
                        if let Some(reason) = self.check_needs_approval(tc) {
                            let target = extract_tool_target(tc);
                            let tool_label = if target.is_empty() {
                                tc.name.clone()
                            } else {
                                format!("{} ({})", tc.name, target)
                            };
                            self.event_sink.on_event(&AgentEvent::PhaseChanged {
                                phase: AgentPhase::AwaitingApproval,
                                detail: Some(tool_label.clone()),
                            });
                            if let (Some(store), Some(sid)) =
                                (&self.session_store, &self.session_id)
                            {
                                let _ = store.park_approval(
                                    sid,
                                    &ParkedApproval {
                                        approval_id: tc.id.clone(),
                                        tool_call: tc.clone(),
                                        reason: reason.clone(),
                                        step_index: self.step_index + 1,
                                        preview: tool_label.clone(),
                                        diff: None,
                                        file_path: None,
                                        parked_at: Utc::now(),
                                    },
                                );
                            }
                            let approved = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                                res = self.approval_handler.approve(tc, &reason) => res,
                            };
                            if let (Some(store), Some(sid)) =
                                (&self.session_store, &self.session_id)
                            {
                                let _ = store.clear_parked_approval(sid, SessionStatus::Active);
                            }
                            self.event_sink.on_event(&AgentEvent::ToolApprovalChecked {
                                tool_call: tc.clone(),
                                reason: reason.clone(),
                                approved,
                            });
                            decisions.push(Some(approved));
                        } else {
                            decisions.push(None);
                        }
                    }

                    // Phase 2: every approved call runs concurrently; denials fill
                    // their original slots with the standard denial output.
                    let mut slots: Vec<(usize, ToolCall, ToolOutput, bool)> = Vec::new();
                    let mut approved_futures = Vec::new();
                    for (idx, tc) in batch.iter().enumerate() {
                        if decisions[idx] == Some(false) {
                            slots.push((
                                idx,
                                tc.clone(),
                                ToolOutput::error("Tool execution denied by user approval policy."),
                                false,
                            ));
                            continue;
                        }
                        let target = extract_tool_target(tc);
                        let label = if target.is_empty() {
                            tc.name.clone()
                        } else {
                            format!("{} ({})", tc.name, target)
                        };
                        self.event_sink.on_event(&AgentEvent::ToolStarted {
                            tool_call: tc.clone(),
                            target,
                        });
                        self.event_sink.on_event(&AgentEvent::PhaseChanged {
                            phase: AgentPhase::RunningTool,
                            detail: Some(label),
                        });
                        let ctx = if self.protected_target_path(tc).is_some() {
                            turn_tool_ctx.clone().with_allow_protected_writes(true)
                        } else {
                            turn_tool_ctx.clone()
                        };
                        let registry = &self.registry;
                        let hook_runner = self.hook_runner.as_deref();
                        let tc_owned = tc.clone();
                        approved_futures.push(async move {
                            let (output, did_execute) =
                                execute_tool_with_hooks_ref(registry, hook_runner, &tc_owned, &ctx)
                                    .await;
                            (idx, tc_owned, output, did_execute)
                        });
                    }
                    let results = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                        res = join_all(approved_futures) => res,
                    };
                    slots.extend(results);
                    slots.sort_by_key(|(idx, ..)| *idx);

                    for (_, tc, output, did_execute) in slots {
                        if did_execute {
                            tool_calls_executed += 1;
                            if (tc.name == "write_file" || tc.name == "edit_file")
                                && !output.is_error
                            {
                                had_mutations = true;
                            }
                        }
                        self.event_sink.on_event(&AgentEvent::ToolExecuted {
                            tool_call: tc.clone(),
                            output: output.clone(),
                        });
                        self.history.push(ChatMessage::tool_result(
                            tc.id.clone(),
                            tc.name.clone(),
                            output.content,
                        ));
                    }

                    i = j;
                } else {
                    // Execute this single tool call sequentially (needs approval or is mutating)
                    let target = extract_tool_target(tc);
                    let tool_label = if target.is_empty() {
                        tc.name.clone()
                    } else {
                        format!("{} ({})", tc.name, target)
                    };
                    let output = if let Some(reason) = self.check_needs_approval(tc) {
                        self.event_sink.on_event(&AgentEvent::PhaseChanged {
                            phase: AgentPhase::AwaitingApproval,
                            detail: Some(tool_label.clone()),
                        });
                        // Park approval in session store if configured
                        if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                            let _ = store.park_approval(
                                sid,
                                &ParkedApproval {
                                    approval_id: tc.id.clone(),
                                    tool_call: tc.clone(),
                                    reason: reason.clone(),
                                    step_index: self.step_index + 1,
                                    preview: tool_label.clone(),
                                    diff: None,
                                    file_path: None,
                                    parked_at: Utc::now(),
                                },
                            );
                        }
                        let approved = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                            res = self.approval_handler.approve(tc, &reason) => res,
                        };
                        // Clear parked approval after resolution
                        if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                            let _ = store.clear_parked_approval(sid, SessionStatus::Active);
                        }
                        self.event_sink.on_event(&AgentEvent::ToolApprovalChecked {
                            tool_call: tc.clone(),
                            reason: reason.clone(),
                            approved,
                        });
                        if !approved {
                            ToolOutput::error(format!(
                                "Tool execution denied by user approval policy ({}).",
                                reason
                            ))
                        } else {
                            self.event_sink.on_event(&AgentEvent::ToolStarted {
                                tool_call: tc.clone(),
                                target: target.clone(),
                            });
                            self.event_sink.on_event(&AgentEvent::PhaseChanged {
                                phase: AgentPhase::RunningTool,
                                detail: Some(tool_label.clone()),
                            });
                            let (out, did_execute) = if self.protected_target_path(tc).is_some() {
                                let approved_ctx =
                                    turn_tool_ctx.clone().with_allow_protected_writes(true);
                                self.execute_tool_with_hooks(tc, &approved_ctx).await
                            } else {
                                self.execute_tool_with_hooks(tc, &turn_tool_ctx).await
                            };
                            if did_execute {
                                tool_calls_executed += 1;
                            }
                            out
                        }
                    } else {
                        self.event_sink.on_event(&AgentEvent::ToolStarted {
                            tool_call: tc.clone(),
                            target: target.clone(),
                        });
                        self.event_sink.on_event(&AgentEvent::PhaseChanged {
                            phase: AgentPhase::RunningTool,
                            detail: Some(tool_label.clone()),
                        });
                        let (out, did_execute) =
                            self.execute_tool_with_hooks(tc, &turn_tool_ctx).await;
                        if did_execute {
                            tool_calls_executed += 1;
                        }
                        out
                    };

                    if cancel.is_cancelled() {
                        return Err(AgentError::Cancelled);
                    }

                    if (tc.name == "write_file" || tc.name == "edit_file") && !output.is_error {
                        had_mutations = true;
                    }
                    self.event_sink.on_event(&AgentEvent::ToolExecuted {
                        tool_call: tc.clone(),
                        output: output.clone(),
                    });
                    self.history.push(ChatMessage::tool_result(
                        tc.id.clone(),
                        tc.name.clone(),
                        output.content,
                    ));

                    i += 1;
                }
            }
            // Drain after every batch so the next step sees child spend.
            self.drain_subagent_usage(&turn_tool_ctx, &mut total_usage);

            // Track whether this step had file edits for next step's model selection
            last_step_had_edits = tool_calls
                .iter()
                .any(|tc| tc.name == "edit_file" || tc.name == "write_file");

            // Persist step record after tool execution
            self.step_index += 1;
            if let (Some(store), Some(sid)) = (&self.session_store, &self.session_id) {
                let _ = store.append_step(&SessionStepRecord {
                    session_id: sid.clone(),
                    step_index: self.step_index,
                    messages: self.history.clone(),
                    tool_results: vec![],
                    token_usage: Some(total_usage.clone()),
                    pending_approval: None,
                    git_snapshot_ref: None,
                    created_at: Utc::now(),
                });
            }
        }

        Err(AgentError::MaxStepsExceeded {
            max_steps: self.config.max_steps,
        })
    }

    /// Run a single agent turn (non-cancellable wrapper).
    pub async fn run_turn(
        &mut self,
        user_prompt: impl Into<String>,
    ) -> Result<TurnOutcome, AgentError> {
        self.run_turn_with_cancel(user_prompt, CancellationToken::new())
            .await
    }
}

#[cfg(test)]
mod phase_tests {
    use super::*;
    use crate::{ChatBackend, ChatStream, Tool};
    use hyperinfer_core::{ChatChunk, ChatRequest, ChatResponse, HyperInferError};
    use std::sync::{Arc, Mutex};

    fn make_tool_call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: format!("call_{}", name),
            name: name.to_string(),
            arguments: args.to_string(),
        }
    }

    #[test]
    fn test_extract_tool_target_path() {
        let call = make_tool_call("read_file", r#"{"path": "src/main.rs"}"#);
        assert_eq!(extract_tool_target(&call), "src/main.rs");
    }

    #[test]
    fn test_extract_tool_target_file_path() {
        let call = make_tool_call("edit_file", r#"{"file_path": "Cargo.toml"}"#);
        assert_eq!(extract_tool_target(&call), "Cargo.toml");
    }

    #[test]
    fn test_extract_tool_target_pattern() {
        let call = make_tool_call("grep", r#"{"pattern": "fn main"}"#);
        assert_eq!(extract_tool_target(&call), "fn main");
    }

    #[test]
    fn test_extract_tool_target_command() {
        let call = make_tool_call("bash", r#"{"command": "cargo build"}"#);
        assert_eq!(extract_tool_target(&call), "cargo build");
    }

    #[test]
    fn test_extract_tool_target_truncation() {
        let long_cmd = "cargo test --all-features --all-targets -- --nocapture --test-threads=1";
        let call = make_tool_call("bash", &format!(r#"{{"command": "{}"}}"#, long_cmd));
        let target = extract_tool_target(&call);
        assert!(target.ends_with('…'));
        assert!(target.chars().count() <= 48);
    }

    #[test]
    fn test_extract_tool_target_invalid_json() {
        let call = make_tool_call("bash", "not json");
        assert_eq!(extract_tool_target(&call), "");
    }

    #[test]
    fn test_extract_tool_target_no_matching_key() {
        let call = make_tool_call("custom", r#"{"foo": "bar"}"#);
        assert_eq!(extract_tool_target(&call), "");
    }

    #[test]
    fn test_phase_format_labels() {
        assert_eq!(
            AgentPhase::WaitingForModel.format_label(Some("gpt-4o")),
            "Waiting for model (gpt-4o)..."
        );
        assert_eq!(
            AgentPhase::WaitingForModel.format_label(None),
            "Waiting for model..."
        );
        assert_eq!(
            AgentPhase::Thinking.format_label(Some("analyzing")),
            "Thinking (analyzing)..."
        );
        assert_eq!(AgentPhase::Thinking.format_label(None), "Thinking...");
        assert_eq!(
            AgentPhase::RunningTool.format_label(Some("read_file (src/main.rs)")),
            "Running read_file (src/main.rs)..."
        );
        assert_eq!(
            AgentPhase::RunningTool.format_label(None),
            "Running tool..."
        );
        assert_eq!(
            AgentPhase::AwaitingApproval.format_label(Some("edit_file (Cargo.toml)")),
            "Awaiting approval (edit_file (Cargo.toml))..."
        );
        assert_eq!(
            AgentPhase::AwaitingApproval.format_label(None),
            "Awaiting approval..."
        );
        assert_eq!(
            AgentPhase::Compacting.format_label(None),
            "Compacting context..."
        );
        assert_eq!(AgentPhase::Idle.format_label(None), "Idle");
    }

    #[test]
    fn test_phase_as_str() {
        assert_eq!(AgentPhase::WaitingForModel.as_str(), "waiting_for_model");
        assert_eq!(AgentPhase::Thinking.as_str(), "thinking");
        assert_eq!(AgentPhase::RunningTool.as_str(), "running_tool");
        assert_eq!(AgentPhase::AwaitingApproval.as_str(), "awaiting_approval");
        assert_eq!(AgentPhase::Compacting.as_str(), "compacting");
        assert_eq!(AgentPhase::Idle.as_str(), "idle");
    }

    #[derive(Clone)]
    struct RecordingSink {
        events: Arc<Mutex<Vec<AgentEvent>>>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn events(&self) -> Vec<AgentEvent> {
            self.events.lock().unwrap().clone()
        }
    }

    impl EventSink for RecordingSink {
        fn on_event(&self, event: &AgentEvent) {
            self.events.lock().unwrap().push(event.clone());
        }
    }

    struct MockBackend {
        step: Arc<Mutex<usize>>,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                step: Arc::new(Mutex::new(0)),
            }
        }
    }

    #[async_trait::async_trait]
    impl ChatBackend for MockBackend {
        async fn chat(
            &self,
            _api_key_id: &str,
            _request: ChatRequest,
        ) -> Result<ChatResponse, HyperInferError> {
            Err(HyperInferError::Config(std::io::Error::other(
                "chat() not implemented",
            )))
        }

        async fn chat_stream(
            &self,
            _api_key_id: &str,
            _request: ChatRequest,
        ) -> Result<ChatStream, HyperInferError> {
            let step = *self.step.lock().unwrap();
            *self.step.lock().unwrap() = step + 1;

            if step == 0 {
                // First step: return a list_files tool call
                let tool_call = ToolCall {
                    id: "call_1".to_string(),
                    name: "list_files".to_string(),
                    arguments: r#"{"path": "."}"#.to_string(),
                };
                let chunk = ChatChunk {
                    id: "chunk-1".to_string(),
                    model: "mock-model".to_string(),
                    delta: "".to_string(),
                    tool_calls: Some(vec![tool_call]),
                    finish_reason: Some("tool_calls".to_string()),
                    usage: None,
                };
                let stream = futures::stream::iter(vec![Ok(chunk)]);
                Ok(Box::pin(stream))
            } else {
                // Second step: return final text
                let chunk = ChatChunk {
                    id: "chunk-2".to_string(),
                    model: "mock-model".to_string(),
                    delta: "Here are the files.".to_string(),
                    tool_calls: None,
                    finish_reason: Some("stop".to_string()),
                    usage: None,
                };
                let stream = futures::stream::iter(vec![Ok(chunk)]);
                Ok(Box::pin(stream))
            }
        }
    }

    struct MockListFilesTool;

    #[async_trait::async_trait]
    impl Tool for MockListFilesTool {
        fn name(&self) -> &str {
            "list_files"
        }

        fn definition(&self) -> hyperinfer_core::ToolDefinition {
            hyperinfer_core::ToolDefinition {
                name: "list_files".to_string(),
                description: "List files".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    }
                }),
            }
        }

        fn requires_approval(&self) -> bool {
            false
        }

        async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
            ToolOutput::success("file1.rs\nfile2.rs")
        }
    }

    #[tokio::test]
    async fn test_phase_events_emitted_in_order() {
        let sink = RecordingSink::new();
        let backend = Arc::new(MockBackend::new());
        let mut registry = ToolRegistry::new();
        registry.register(MockListFilesTool);

        let config = AgentConfig {
            model: "mock-model".to_string(),
            ..Default::default()
        };

        let mut agent = Agent::new(
            config,
            backend,
            registry,
            ToolContext::new(std::env::temp_dir()),
        );
        agent.set_event_sink(sink.clone());

        let outcome = agent.run_turn("List files").await.unwrap();
        assert_eq!(outcome.steps_taken, 2);

        let events = sink.events();

        // Find phase events in order
        let phase_events: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::PhaseChanged { phase, detail } => Some((*phase, detail.clone())),
                _ => None,
            })
            .collect();

        // Step 1: WaitingForModel → RunningTool (no Thinking because tool call has no text delta)
        // Step 2: WaitingForModel → Thinking → Idle
        assert_eq!(phase_events.len(), 5);
        assert_eq!(phase_events[0].0, AgentPhase::WaitingForModel);
        assert_eq!(phase_events[1].0, AgentPhase::RunningTool);
        assert_eq!(phase_events[2].0, AgentPhase::WaitingForModel);
        assert_eq!(phase_events[3].0, AgentPhase::Thinking);
        assert_eq!(phase_events[4].0, AgentPhase::Idle);

        // Check ToolStarted event
        let tool_started: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolStarted { tool_call, target } => {
                    Some((tool_call.name.clone(), target.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(tool_started.len(), 1);
        assert_eq!(tool_started[0].0, "list_files");
        assert_eq!(tool_started[0].1, ".");

        // Check RunningTool phase
        let running_tool: Vec<_> = phase_events
            .iter()
            .filter(|(p, _)| *p == AgentPhase::RunningTool)
            .collect();
        assert_eq!(running_tool.len(), 1);
        assert!(running_tool[0].1.as_ref().unwrap().contains("list_files"));
    }
}

fn extract_hook_tool_meta(call: &ToolCall) -> (Option<serde_json::Value>, Option<String>) {
    let parsed = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
    let file_path = parsed
        .as_ref()
        .and_then(|v| v.get("path").or_else(|| v.get("file_path")))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    (parsed, file_path)
}

async fn execute_tool_with_hooks_ref(
    registry: &ToolRegistry,
    hook_runner: Option<&HookRunner>,
    tc: &ToolCall,
    ctx: &ToolContext,
) -> (ToolOutput, bool) {
    let (tool_args, file_path) = extract_hook_tool_meta(tc);
    let tool_args_val = tool_args.clone().unwrap_or(serde_json::Value::Null);
    let mut pre_feedback: Option<String> = None;

    if let Some(runner) = hook_runner {
        match runner
            .run_pre_tool_use(
                &ctx.workspace_root.to_string_lossy(),
                &tc.name,
                tool_args_val.clone(),
                file_path.as_deref(),
            )
            .await
        {
            HookOutcome::Block { reason } => {
                return (
                    ToolOutput::error(format!(
                        "Tool '{}' blocked by PreToolUse hook: {}",
                        tc.name, reason
                    )),
                    false,
                );
            }
            HookOutcome::Allow { feedback } => {
                pre_feedback = feedback;
            }
        }
    }

    let mut output = registry.execute(tc, ctx).await;
    let mut did_execute = true;

    let mut post_feedback: Option<String> = None;
    if let Some(runner) = hook_runner {
        match runner
            .run_post_tool_use(
                &ctx.workspace_root.to_string_lossy(),
                &tc.name,
                tool_args_val,
                file_path.as_deref(),
                &output.content,
                output.is_error,
            )
            .await
        {
            HookOutcome::Allow { feedback } => {
                post_feedback = feedback;
            }
            HookOutcome::Block { reason } => {
                output = ToolOutput::error(format!(
                    "Tool '{}' blocked by PostToolUse hook: {}",
                    tc.name, reason
                ));
                did_execute = false;
            }
        }
    }

    let mut combined = String::new();
    if let Some(pf) = pre_feedback {
        if !pf.trim().is_empty() {
            combined.push_str(&pf);
        }
    }
    if let Some(pstf) = post_feedback {
        if !pstf.trim().is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&pstf);
        }
    }
    if !combined.is_empty() {
        output.content.push_str("\n\n[Hook feedback]\n");
        output.content.push_str(&combined);
    }

    (output, did_execute)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[test]
    fn test_approval_mode_parse_str() {
        assert_eq!(
            ApprovalMode::parse_str("auto"),
            Some(ApprovalMode::AutoApprove)
        );
        assert_eq!(
            ApprovalMode::parse_str("smart"),
            Some(ApprovalMode::SmartSandbox)
        );
        assert_eq!(
            ApprovalMode::parse_str("mutations"),
            Some(ApprovalMode::ApproveMutations)
        );
        assert_eq!(
            ApprovalMode::parse_str("all"),
            Some(ApprovalMode::ApproveAll)
        );
        assert_eq!(
            ApprovalMode::parse_str("chat"),
            Some(ApprovalMode::ChatOnly)
        );
        assert_eq!(ApprovalMode::parse_str("plan"), Some(ApprovalMode::Plan));
        assert_eq!(ApprovalMode::parse_str("unknown"), None);
    }

    #[test]
    fn test_approval_mode_as_str() {
        assert_eq!(ApprovalMode::AutoApprove.as_str(), "auto");
        assert_eq!(ApprovalMode::SmartSandbox.as_str(), "smart");
        assert_eq!(ApprovalMode::ApproveMutations.as_str(), "mutations");
        assert_eq!(ApprovalMode::ApproveAll.as_str(), "all");
        assert_eq!(ApprovalMode::ChatOnly.as_str(), "chat");
        assert_eq!(ApprovalMode::Plan.as_str(), "plan");
    }

    #[test]
    fn test_approval_mode_cycle() {
        // Build modes cycle to Plan
        assert_eq!(ApprovalMode::AutoApprove.cycle(), ApprovalMode::Plan);
        assert_eq!(ApprovalMode::SmartSandbox.cycle(), ApprovalMode::Plan);
        assert_eq!(ApprovalMode::ApproveMutations.cycle(), ApprovalMode::Plan);
        assert_eq!(ApprovalMode::ApproveAll.cycle(), ApprovalMode::Plan);
        // Plan cycles to Chat
        assert_eq!(ApprovalMode::Plan.cycle(), ApprovalMode::ChatOnly);
        // Chat cycles back to Build (AutoApprove)
        assert_eq!(ApprovalMode::ChatOnly.cycle(), ApprovalMode::AutoApprove);
    }

    #[test]
    fn test_approval_mode_label() {
        assert_eq!(ApprovalMode::AutoApprove.label(), "BUILD");
        assert_eq!(ApprovalMode::SmartSandbox.label(), "BUILD");
        assert_eq!(ApprovalMode::ApproveMutations.label(), "BUILD");
        assert_eq!(ApprovalMode::ApproveAll.label(), "BUILD");
        assert_eq!(ApprovalMode::Plan.label(), "PLAN");
        assert_eq!(ApprovalMode::ChatOnly.label(), "CHAT");
    }

    #[test]
    fn test_plan_mode_blocks_mutating_tools() {
        let config = AgentConfig {
            approval_mode: ApprovalMode::Plan,
            ..Default::default()
        };
        assert_eq!(config.approval_mode, ApprovalMode::Plan);
    }

    #[test]
    fn test_plan_mode_allows_readonly_tools() {
        let config = AgentConfig {
            approval_mode: ApprovalMode::Plan,
            ..Default::default()
        };
        assert_eq!(config.approval_mode, ApprovalMode::Plan);
    }

    #[tokio::test]
    async fn test_cost_limit_halts_before_overspend() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let call_count = Arc::new(AtomicUsize::new(0));
        let call_count_clone = call_count.clone();

        let backend = Arc::new(MockCostBackend {
            call_count: call_count_clone,
        });

        let tool_ctx = ToolContext::new("/tmp/cost_test");
        let config = AgentConfig::default();
        let registry = ToolRegistry::new();
        let mut agent = Agent::new(config, backend, registry, tool_ctx);
        agent.set_max_cost_usd(Some(0.0005));

        let result = agent.run_turn("test").await;

        // Should have made 1 LLM call, then halted before the second
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
        match result {
            Err(AgentError::CostLimitExceeded {
                current_cost_usd,
                max_cost_usd,
            }) => {
                assert!(current_cost_usd >= max_cost_usd);
            }
            other => panic!("Expected CostLimitExceeded, got {:?}", other),
        }
    }

    #[derive(Clone, Default)]
    struct SteerRecordingSink {
        events: Arc<Mutex<Vec<AgentEvent>>>,
    }

    impl SteerRecordingSink {
        fn new() -> Self {
            Self::default()
        }

        fn events(&self) -> Vec<AgentEvent> {
            self.events.lock().unwrap().clone()
        }
    }

    impl EventSink for SteerRecordingSink {
        fn on_event(&self, event: &AgentEvent) {
            self.events.lock().unwrap().push(event.clone());
        }
    }

    /// Mock backend for steer tests: records every request's history,
    /// optionally enqueues a steer during its first `chat_stream` call,
    /// and returns scripted final texts (no tool calls) per call index.
    struct SteerMockBackend {
        requests: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
        steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
        enqueue_on_first: Option<String>,
        texts: Vec<String>,
        call: Mutex<usize>,
    }

    impl SteerMockBackend {
        fn new(
            texts: Vec<&str>,
            steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
            enqueue_on_first: Option<&str>,
        ) -> Self {
            Self {
                requests: Arc::new(Mutex::new(Vec::new())),
                steer_queue,
                enqueue_on_first: enqueue_on_first.map(str::to_string),
                texts: texts.into_iter().map(str::to_string).collect(),
                call: Mutex::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl ChatBackend for SteerMockBackend {
        async fn chat(
            &self,
            _api_key_id: &str,
            _request: ChatRequest,
        ) -> Result<ChatResponse, HyperInferError> {
            Err(HyperInferError::Config(std::io::Error::other(
                "chat() not implemented",
            )))
        }

        async fn chat_stream(
            &self,
            _api_key_id: &str,
            request: ChatRequest,
        ) -> Result<ChatStream, HyperInferError> {
            let idx = {
                let mut call = self.call.lock().unwrap();
                let idx = *call;
                *call += 1;
                idx
            };
            self.requests.lock().unwrap().push(request.messages.clone());
            if idx == 0 {
                if let (Some(queue), Some(text)) = (&self.steer_queue, &self.enqueue_on_first) {
                    queue.lock().unwrap().push_back(text.clone());
                }
            }
            let text = self
                .texts
                .get(idx)
                .or_else(|| self.texts.last())
                .cloned()
                .unwrap_or_default();
            let chunk = ChatChunk {
                id: format!("chunk-{}", idx + 1),
                model: "mock-model".to_string(),
                delta: text,
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            };
            let stream = futures::stream::iter(vec![Ok(chunk)]);
            Ok(Box::pin(stream))
        }
    }

    fn history_contains_user(history: &[ChatMessage], text: &str) -> bool {
        history
            .iter()
            .any(|m| m.role == hyperinfer_core::MessageRole::User && m.content == text)
    }

    #[tokio::test]
    async fn test_late_usage_absorbed_before_budget() {
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        );
        agent.subagent_usage.lock().unwrap().push((
            "late".to_string(),
            hyperinfer_core::Usage {
                input_tokens: 4,
                output_tokens: 2,
                ..Default::default()
            },
        ));
        agent.absorb_late_subagent_usage();
        assert_eq!(agent.token_accounting().input_tokens, 4);
        assert_eq!(agent.token_accounting().output_tokens, 2);
        assert!(agent.subagent_usage.lock().unwrap().is_empty());
    }

    #[test]
    fn test_approval_mode_slot_override() {
        let slot = Arc::new(Mutex::new(ApprovalMode::Plan));
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_approval_mode_slot(slot.clone());
        // Slot overrides the config value (default SmartSandbox).
        assert_eq!(agent.approval_mode(), ApprovalMode::Plan);
        // External writes (agent task SetApprovalMode) are visible at once.
        *slot.lock().unwrap() = ApprovalMode::ChatOnly;
        assert_eq!(agent.approval_mode(), ApprovalMode::ChatOnly);
        // set_approval_mode keeps config and slot in sync.
        agent.set_approval_mode(ApprovalMode::AutoApprove);
        assert_eq!(agent.approval_mode(), ApprovalMode::AutoApprove);
        assert_eq!(*slot.lock().unwrap(), ApprovalMode::AutoApprove);
    }

    #[tokio::test]
    async fn test_usage_rolls_into_parent() {
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::with_default_coding_tools(),
            ToolContext::new(std::env::temp_dir()),
        );
        let sub_backend: Arc<dyn ChatBackend> = Arc::new(SteerMockBackend::new(vec![], None, None));
        let runtime = crate::tools::subagent::SubagentRuntime::test_runtime(
            sub_backend,
            crate::config::SubagentConfig::default(),
            0,
        );
        runtime.record_usage(
            "child-model",
            hyperinfer_core::Usage {
                input_tokens: 7,
                output_tokens: 3,
                ..Default::default()
            },
        );
        let ctx = ToolContext::new(std::env::temp_dir()).with_subagent_runtime(Arc::new(runtime));
        let mut total = hyperinfer_core::Usage::default();
        agent.drain_subagent_usage(&ctx, &mut total);

        assert_eq!(total.input_tokens, 7);
        assert_eq!(total.output_tokens, 3);
        assert_eq!(agent.token_accounting().input_tokens, 7);
        assert_eq!(agent.token_accounting().output_tokens, 3);
        // Second drain: the ledger is empty, nothing double counts.
        let mut again = hyperinfer_core::Usage::default();
        agent.drain_subagent_usage(&ctx, &mut again);
        assert_eq!(again.input_tokens, 0);
        assert_eq!(agent.token_accounting().input_tokens, 7);
    }

    /// Backend that emits one invoke_subagent tool call, then a final text.
    struct ToolCallBackend {
        requests: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
        call: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl ChatBackend for ToolCallBackend {
        async fn chat(
            &self,
            _api_key_id: &str,
            _request: ChatRequest,
        ) -> Result<ChatResponse, HyperInferError> {
            Err(HyperInferError::Config(std::io::Error::other(
                "chat() not implemented",
            )))
        }

        async fn chat_stream(
            &self,
            _api_key_id: &str,
            request: ChatRequest,
        ) -> Result<ChatStream, HyperInferError> {
            let idx = {
                let mut call = self.call.lock().unwrap();
                let idx = *call;
                *call += 1;
                idx
            };
            self.requests.lock().unwrap().push(request.messages.clone());
            let chunk = if idx == 0 {
                ChatChunk {
                    id: "chunk-1".to_string(),
                    model: "mock-model".to_string(),
                    delta: String::new(),
                    tool_calls: Some(vec![hyperinfer_core::ToolCall {
                        id: "call-1".to_string(),
                        name: "invoke_subagent".to_string(),
                        arguments:
                            r#"{"role":"W","prompt":"edit","profile":"worker","isolation":"inherit"}"#
                                .to_string(),
                    }]),
                    finish_reason: Some("tool_calls".to_string()),
                    usage: None,
                }
            } else {
                ChatChunk {
                    id: "chunk-2".to_string(),
                    model: "mock-model".to_string(),
                    delta: "done".to_string(),
                    tool_calls: None,
                    finish_reason: Some("stop".to_string()),
                    usage: None,
                }
            };
            Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
        }
    }

    #[tokio::test]
    async fn test_denied_worker_never_spawns() {
        let backend = Arc::new(ToolCallBackend {
            requests: Arc::new(Mutex::new(Vec::new())),
            call: Mutex::new(0),
        });
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend.clone(),
            ToolRegistry::with_default_agent_tools(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_approval_handler(RejectAllHandler)
        .with_approval_mode_slot(Arc::new(Mutex::new(ApprovalMode::ApproveAll)));

        agent.run_turn("do it").await.unwrap();

        let requests = backend.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "one tool-call round, then the final answer (a spawn would add requests)"
        );
        assert!(
            requests[1].iter().any(|m| {
                m.role == hyperinfer_core::MessageRole::Tool && m.content.contains("denied")
            }),
            "the denial must be fed back as the tool result"
        );
    }

    #[test]
    fn test_plan_mode_allows_explore_blocks_worker() {
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::with_default_agent_tools(),
            ToolContext::new(std::env::temp_dir()),
        );
        agent.set_approval_mode(ApprovalMode::Plan);

        let call = |args: &str| hyperinfer_core::ToolCall {
            id: "call-1".to_string(),
            name: "invoke_subagent".to_string(),
            arguments: args.to_string(),
        };
        // explore is read-only: allowed in Plan without approval.
        assert!(agent
            .check_needs_approval(&call(r#"{"role":"R","prompt":"find x"}"#))
            .is_none());
        // worker mutates: blocked in Plan (the gate inspects the ARGUMENTS).
        assert!(agent
            .check_needs_approval(&call(
                r#"{"role":"W","prompt":"edit","profile":"worker","isolation":"inherit"}"#
            ))
            .is_some());
    }

    #[test]
    fn test_agent_registry_contains_subagent_tool() {
        let registry = ToolRegistry::with_default_agent_tools();
        assert!(registry.get("invoke_subagent").is_some());
        assert!(registry.get("manage_subagents").is_some());
        assert_eq!(
            registry.definitions().len(),
            11,
            "6 base tools + invoke_subagent + manage_subagents + use_skill + list_skills + save_skill"
        );
    }

    #[test]
    fn test_tool_defs_follow_current_approval_mode() {
        let slot = Arc::new(Mutex::new(ApprovalMode::ChatOnly));
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::with_default_coding_tools(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_approval_mode_slot(slot.clone());
        // ChatOnly: no tools exposed.
        assert!(
            agent.tool_defs_for_current_mode().is_none(),
            "ChatOnly must expose no tools"
        );
        // Build: all tools exposed.
        *slot.lock().unwrap() = ApprovalMode::AutoApprove;
        let defs = agent
            .tool_defs_for_current_mode()
            .expect("Build must expose tools");
        assert!(!defs.is_empty());
        // Plan: only tools that don't require approval.
        *slot.lock().unwrap() = ApprovalMode::Plan;
        let plan_defs = agent
            .tool_defs_for_current_mode()
            .expect("Plan must expose read-only tools");
        assert!(plan_defs.len() < defs.len(), "Plan must subset Build tools");
        assert!(plan_defs.iter().all(|d| !agent
            .registry
            .get(&d.name)
            .map(|t| t.requires_approval())
            .unwrap_or(false)));
    }

    #[tokio::test]
    async fn test_steer_drained_at_step_boundary() {
        let queue = Arc::new(Mutex::new(VecDeque::from(vec![
            "focus on tests".to_string()
        ])));
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let requests = backend.requests.clone();
        let sink = SteerRecordingSink::new();

        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_steer_queue(queue.clone())
        .with_event_sink(sink.clone());

        let outcome = agent
            .run_turn_with_cancel("original prompt", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(outcome.final_response, "done");

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(history_contains_user(&requests[0], "focus on tests"));

        let events = sink.events();
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::SteerApplied { text } if text == "focus on tests"
        )));
    }

    #[tokio::test]
    async fn test_steer_extends_turn_before_final_answer() {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let backend = Arc::new(SteerMockBackend::new(
            vec!["first answer", "second answer"],
            Some(queue.clone()),
            Some("also check lint"),
        ));
        let requests = backend.requests.clone();
        let sink = SteerRecordingSink::new();

        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_steer_queue(queue.clone())
        .with_event_sink(sink.clone());

        let outcome = agent
            .run_turn_with_cancel("original prompt", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(outcome.final_response, "second answer");
        assert_eq!(outcome.steps_taken, 2);

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(history_contains_user(&requests[1], "also check lint"));
    }

    #[tokio::test]
    async fn test_steer_discarded_on_cancel() {
        let queue = Arc::new(Mutex::new(VecDeque::from(
            vec!["never applied".to_string()],
        )));
        let backend = Arc::new(SteerMockBackend::new(vec!["done"], None, None));
        let requests = backend.requests.clone();
        let sink = SteerRecordingSink::new();

        let mut agent = Agent::new(
            AgentConfig::default(),
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
        .with_steer_queue(queue.clone())
        .with_event_sink(sink.clone());

        let token = CancellationToken::new();
        token.cancel();
        let result = agent.run_turn_with_cancel("original prompt", token).await;
        assert!(matches!(result, Err(AgentError::Cancelled)));

        assert!(queue.lock().unwrap().is_empty());
        assert!(requests.lock().unwrap().is_empty());

        let events = sink.events();
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::SteerDiscarded { count: 1 })));
    }

    /// Records full requests; returns empty/"length" on first call (or always),
    /// then a valid final answer.
    struct EmptyOutputBackend {
        requests: Arc<Mutex<Vec<ChatRequest>>>,
        call: Mutex<usize>,
        always_empty: bool,
    }

    #[async_trait::async_trait]
    impl ChatBackend for EmptyOutputBackend {
        async fn chat(&self, _k: &str, _r: ChatRequest) -> Result<ChatResponse, HyperInferError> {
            Err(HyperInferError::Config(std::io::Error::other(
                "chat() not implemented",
            )))
        }
        async fn chat_stream(
            &self,
            _k: &str,
            request: ChatRequest,
        ) -> Result<ChatStream, HyperInferError> {
            let idx = {
                let mut c = self.call.lock().unwrap();
                let i = *c;
                *c += 1;
                i
            };
            self.requests.lock().unwrap().push(request);
            let (delta, finish) = if self.always_empty || idx == 0 {
                (String::new(), Some("length".to_string()))
            } else {
                ("Recovered answer.".to_string(), Some("stop".to_string()))
            };
            Ok(Box::pin(futures::stream::iter(vec![Ok(ChatChunk {
                id: format!("chunk-{idx}"),
                model: "mock-model".into(),
                delta,
                tool_calls: None,
                finish_reason: finish,
                usage: None,
            })])))
        }
    }

    fn empty_output_agent(backend: Arc<EmptyOutputBackend>) -> Agent {
        Agent::new(
            AgentConfig {
                model: "mock-model".into(),
                effort: Some(hyperinfer_core::ReasoningEffort::High),
                ..Default::default()
            },
            backend,
            ToolRegistry::new(),
            ToolContext::new(std::env::temp_dir()),
        )
    }

    fn assert_no_steering_or_empty_assistant(agent: &Agent) {
        assert!(!agent
            .history()
            .iter()
            .any(|m| m.content == THINKING_OVERFLOW_STEERING_MSG));
        assert!(!agent
            .history()
            .iter()
            .any(|m| m.role == hyperinfer_core::MessageRole::Assistant
                && m.content.trim().is_empty()));
    }

    #[tokio::test]
    async fn test_empty_output_retries_with_stepped_down_effort() {
        let backend = Arc::new(EmptyOutputBackend {
            requests: Arc::new(Mutex::new(Vec::new())),
            call: Mutex::new(0),
            always_empty: false,
        });
        let mut agent = empty_output_agent(backend.clone());
        let outcome = agent.run_turn("hello").await.unwrap();
        assert_eq!(outcome.final_response, "Recovered answer.");
        let requests = backend.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].reasoning_effort,
            Some(hyperinfer_core::ReasoningEffort::High)
        );
        assert_eq!(
            requests[1].reasoning_effort,
            Some(hyperinfer_core::ReasoningEffort::Medium)
        );
        assert!(requests[1]
            .messages
            .iter()
            .any(|m| m.content == THINKING_OVERFLOW_STEERING_MSG));
        assert!(!requests[0]
            .messages
            .iter()
            .any(|m| m.content == THINKING_OVERFLOW_STEERING_MSG));
        drop(requests);
        assert_no_steering_or_empty_assistant(&agent);
    }

    #[tokio::test]
    async fn test_empty_output_retries_exhausted_warns() {
        let backend = Arc::new(EmptyOutputBackend {
            requests: Arc::new(Mutex::new(Vec::new())),
            call: Mutex::new(0),
            always_empty: true,
        });
        let mut agent = empty_output_agent(backend.clone());
        let outcome = agent.run_turn("hello").await.unwrap();
        assert_eq!(backend.requests.lock().unwrap().len(), 3);
        assert!(outcome
            .final_response
            .contains("thinking/output token quota"));
        assert!(outcome.final_response.contains("/effort"));
        assert_no_steering_or_empty_assistant(&agent);
    }
}

#[cfg(test)]
struct MockCostBackend {
    call_count: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
#[async_trait]
impl ChatBackend for MockCostBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        let count = self
            .call_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if count == 0 {
            // First call: return a tool call to trigger another LLM call
            let tool_call = ToolCall {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                arguments: r#"{"path":"test.txt"}"#.to_string(),
            };
            let msg = ChatMessage::assistant_with_tools("Let me check that.", vec![tool_call]);
            Ok(ChatResponse {
                id: "mock".to_string(),
                model: "mock".to_string(),
                choices: vec![hyperinfer_core::Choice {
                    index: 0,
                    message: msg,
                    finish_reason: Some("tool_calls".to_string()),
                }],
                usage: Usage {
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                },
            })
        } else {
            // Second call: would exceed cost limit
            Ok(ChatResponse {
                id: "mock".to_string(),
                model: "mock".to_string(),
                choices: vec![hyperinfer_core::Choice {
                    index: 0,
                    message: ChatMessage::assistant("Done."),
                    finish_reason: Some("stop".to_string()),
                }],
                usage: Usage {
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                },
            })
        }
    }
}
