//! Subagent delegation types, model routing, and the per-turn runtime.
//!
//! This module provides the infrastructure for the `invoke_subagent` tool:
//! profile-scoped child agents with isolated contexts. The tool itself lands
//! in a later wave; this module owns what every wave shares.

use crate::agent::{
    Agent, AgentConfig, AgentEvent, ApprovalHandler, ApprovalMode, ChatBackend, EventSink,
};
use crate::config::SubagentConfig;
use crate::tool::{Tool, ToolContext, ToolOutput, ToolRegistry};
use crate::worktree::WorktreeManager;
use async_trait::async_trait;
use hyperinfer_core::{ToolDefinition, Usage};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Subagent profile: what a child is allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentProfile {
    /// Read-only exploration: read_file, grep, list_files.
    Explore,
    /// Full coding worker: the default coding toolset.
    Worker,
}

/// Workspace isolation for a child agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentIsolation {
    /// Run in the parent's workspace (always sequential for workers).
    Inherit,
    /// Run in a dedicated git worktree (parallel-safe).
    Worktree,
}

/// Semantic effort level for subagent budgeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SubagentEffort {
    /// Quick, focused task with minimal steps.
    Low,
    /// Standard effort (default).
    #[default]
    Medium,
    /// Extended effort for complex tasks.
    High,
    /// Maximum effort for very complex tasks.
    Max,
}

impl SubagentEffort {
    /// Resolve the (max_steps, timeout_secs) budget for this effort level and profile.
    /// Uses SubagentConfig defaults for Medium; fixed presets for Low/High/Max.
    pub fn resolve_budget(
        &self,
        profile: SubagentProfile,
        config: &SubagentConfig,
    ) -> (usize, u64) {
        match self {
            SubagentEffort::Low => match profile {
                SubagentProfile::Explore => (10, 90),
                SubagentProfile::Worker => (15, 90),
            },
            SubagentEffort::Medium => match profile {
                SubagentProfile::Explore => (config.explore_max_steps, config.explore_timeout_secs),
                SubagentProfile::Worker => (config.worker_max_steps, config.worker_timeout_secs),
            },
            SubagentEffort::High => match profile {
                SubagentProfile::Explore => (40, 480),
                SubagentProfile::Worker => (60, 480),
            },
            SubagentEffort::Max => match profile {
                SubagentProfile::Explore => (60, 900),
                SubagentProfile::Worker => (100, 900),
            },
        }
    }

    /// Return the display name for this effort level.
    pub fn as_str(&self) -> &'static str {
        match self {
            SubagentEffort::Low => "low",
            SubagentEffort::Medium => "medium",
            SubagentEffort::High => "high",
            SubagentEffort::Max => "max",
        }
    }
}

/// Context a [`SubagentModelRouter`] sees when choosing a model.
#[derive(Debug)]
pub struct ModelRoutingContext<'a> {
    /// The task description sent to the child.
    pub task: &'a str,
    /// Short role label.
    pub role: &'a str,
    /// The child's profile.
    pub profile: SubagentProfile,
    /// The parent agent's model.
    pub parent_model: &'a str,
    /// The editor model, when configured.
    pub editor_model: Option<&'a str>,
    /// Models the provider currently offers.
    pub available_models: &'a [String],
}

/// Pluggable model selection for children.
///
/// v1 ships [`ConfigModelRouter`]; a future local classifier (or a routing
/// endpoint) can implement this trait with zero changes to callers.
#[async_trait]
pub trait SubagentModelRouter: Send + Sync {
    /// Choose the model for this child invocation.
    async fn select_model(&self, ctx: &ModelRoutingContext<'_>) -> String;
}

/// Config-driven router: profile override > default override > parent model.
pub struct ConfigModelRouter {
    /// The `[subagents]` configuration.
    pub config: SubagentConfig,
}

#[async_trait]
impl SubagentModelRouter for ConfigModelRouter {
    async fn select_model(&self, ctx: &ModelRoutingContext<'_>) -> String {
        let profile_model = match ctx.profile {
            SubagentProfile::Explore => self.config.explore_model.as_ref(),
            SubagentProfile::Worker => self.config.worker_model.as_ref(),
        };
        profile_model
            .or(self.config.default_model.as_ref())
            .cloned()
            .unwrap_or_else(|| ctx.parent_model.to_string())
    }
}

/// Everything a child invocation needs from its parent, attached to the
/// per-turn `ToolContext` (root agents only). Later waves fill in behavior;
/// the field set is fixed here so no wave has to churn it.
pub struct SubagentRuntime {
    /// The parent's chat backend (children share the provider connection).
    pub backend: Arc<dyn ChatBackend>,
    /// The `[subagents]` configuration.
    pub config: SubagentConfig,
    /// Model selection strategy.
    pub router: Arc<dyn SubagentModelRouter>,
    /// The parent's model (routing fallback).
    pub parent_model: String,
    /// The editor model, when configured.
    pub editor_model: Option<String>,
    /// Credential id for provider calls.
    pub api_key_id: String,
    /// Sampling overrides inherited from the parent.
    pub temperature: Option<f64>,
    /// Token cap inherited from the parent.
    pub max_tokens: Option<u32>,
    /// The parent's approval mode (inherited by `inherit` workers).
    pub parent_approval_mode: ApprovalMode,
    /// Optional shared live approval-mode slot so background `inherit` workers
    /// observe mid-session approval mode tightening at every step boundary.
    pub approval_mode_slot: Option<Arc<std::sync::Mutex<ApprovalMode>>>,
    /// The parent's approval handler (inherited by `inherit` workers).
    pub approval_handler: Arc<dyn ApprovalHandler>,
    /// Where child lifecycle events are emitted.
    pub event_sink: Arc<dyn EventSink>,
    /// Remaining cost budget, when the parent has a cap.
    pub max_cost_usd_remaining: Option<f64>,
    /// Shared live remaining session cost budget (USD) checked after permit acquisition.
    pub budget_remaining_slot: Option<Arc<std::sync::Mutex<f64>>>,
    /// Caps concurrent children (`[subagents].max_concurrent`).
    pub semaphore: Arc<tokio::sync::Semaphore>,
    /// Completed-child usage (model + usage), drained by the parent.
    pub usage: Arc<std::sync::Mutex<Vec<(String, hyperinfer_core::Usage)>>>,
    /// This agent's depth (0 = root).
    pub depth: usize,
    /// Maximum permitted depth (1: children cannot delegate).
    pub max_depth: usize,
    /// Shared registry for tracking child subagent activity.
    pub subagent_registry: Arc<std::sync::RwLock<crate::subagent_registry::SubagentRegistry>>,
    /// Optional channel to send subagent completions to the parent (for async/background mode).
    pub completion_tx:
        Option<tokio::sync::mpsc::UnboundedSender<crate::subagent_registry::SubagentCompletion>>,
}

impl SubagentRuntime {
    /// Take the completed children's usage so the parent can fold it into
    /// its own accounting.
    pub fn drain_usage(&self) -> Vec<(String, hyperinfer_core::Usage)> {
        // Poison-tolerant like record_usage: a panicked holder must not make
        // every later drain panic too.
        let mut usage = self.usage.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *usage)
    }

    /// Record a completed child's usage.
    pub fn record_usage(&self, model: &str, usage: hyperinfer_core::Usage) {
        if let Ok(mut ledger) = self.usage.lock() {
            ledger.push((model.to_string(), usage));
        }
    }

    /// Minimal runtime for unit tests (mock backend, small limits).
    #[cfg(test)]
    pub fn test_runtime(
        backend: Arc<dyn ChatBackend>,
        config: SubagentConfig,
        depth: usize,
    ) -> Self {
        let router: Arc<dyn SubagentModelRouter> = Arc::new(ConfigModelRouter {
            config: config.clone(),
        });
        Self {
            backend,
            config: config.clamped(),
            router,
            parent_model: "test-model".to_string(),
            editor_model: None,
            api_key_id: "test-key".to_string(),
            temperature: None,
            max_tokens: None,
            parent_approval_mode: ApprovalMode::AutoApprove,
            approval_mode_slot: None,
            approval_handler: Arc::new(crate::agent::AutoApproveHandler),
            event_sink: Arc::new(crate::agent::NoopEventSink),
            max_cost_usd_remaining: None,
            budget_remaining_slot: None,
            semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            usage: Arc::new(std::sync::Mutex::new(Vec::new())),
            depth,
            max_depth: 1,
            subagent_registry: Arc::new(std::sync::RwLock::new(
                crate::subagent_registry::SubagentRegistry::new(),
            )),
            completion_tx: None,
        }
    }
}

/// Serializes git-mutating worktree operations: `git worktree add` and the
/// commit/cleanup pass touch shared repo locks, so concurrent workers must
/// not run them simultaneously (their child runs still overlap).
static WORKTREE_GIT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The `invoke_subagent` tool.
///
/// Spawns a child agent with an isolated context to perform a focused task.
/// `explore` is read-only and parallel-safe; `worker` is write-capable and
/// approval-gated (its worktree lifecycle lands in a later wave).
pub struct InvokeSubagentTool;

fn profile_prompt(profile: SubagentProfile) -> &'static str {
    match profile {
        SubagentProfile::Explore => {
            "You are a read-only research subagent working for a parent coding agent. \
             Use read_file, grep, and list_files to answer the prompt accurately and \
             concisely. Cite file paths and line numbers. Do not suggest edits you were \
             not asked for."
        }
        SubagentProfile::Worker => {
            "You are an implementation subagent working in an isolated workspace for a \
             parent coding agent. Complete the assigned task, run relevant verification \
             checks, and return a concise summary of what you changed and verified."
        }
    }
}

/// Cap a child's final text at 32 KiB on a UTF-8 boundary.
fn cap_output(text: String) -> (String, String) {
    const MAX_OUTPUT: usize = 32 * 1024;
    if text.len() > MAX_OUTPUT {
        let mut cut = MAX_OUTPUT;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let footer = format!("\n... [truncated {} bytes]", text.len() - cut);
        (text[..cut].to_string(), footer)
    } else {
        (text, String::new())
    }
}

/// Extract actual usage from a child agent's token accounting.
fn child_usage(child: &Agent) -> Usage {
    let ta = child.token_accounting();
    Usage {
        input_tokens: ta.input_tokens as u32,
        output_tokens: ta.output_tokens as u32,
        cache_read_tokens: Some(ta.cache_read_tokens as u32),
        cache_creation_tokens: Some(ta.cache_creation_tokens as u32),
    }
}

/// Extract a partial progress summary from a child agent's history.
/// Returns the last non-empty assistant message and a list of recent tool calls.
fn partial_progress_summary(child: &Agent) -> Option<String> {
    let history = child.history();
    if history.is_empty() {
        return None;
    }

    // Find the last non-empty assistant message
    let last_assistant = history
        .iter()
        .rev()
        .find(|m| m.role == hyperinfer_core::MessageRole::Assistant && !m.content.trim().is_empty())
        .map(|m| m.content.trim().to_string());

    // Find recent tool calls (last 5)
    let recent_tools: Vec<String> = history
        .iter()
        .rev()
        .filter_map(|m| {
            m.tool_calls
                .as_ref()
                .and_then(|tcs| tcs.first())
                .map(|tc| tc.name.clone())
        })
        .take(5)
        .collect();

    let mut parts = Vec::new();
    if let Some(msg) = last_assistant {
        // Cap at ~1500 chars on a char boundary
        let capped = if msg.chars().count() > 1500 {
            let cut: String = msg.chars().take(1497).collect();
            format!("{}...", cut)
        } else {
            msg
        };
        parts.push(format!("Last assistant message:\n{capped}"));
    }
    if !recent_tools.is_empty() {
        parts.push(format!("Recent tool calls: {}", recent_tools.join(", ")));
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn output_header(
    role: &str,
    profile: SubagentProfile,
    effort: SubagentEffort,
    model: &str,
    steps_used: usize,
    steps_max: usize,
    usage: &Usage,
) -> String {
    let profile = match profile {
        SubagentProfile::Explore => "explore",
        SubagentProfile::Worker => "worker",
    };
    format!(
        "[subagent: {role} | profile: {profile} | effort: {} | model: {model} | steps: {}/{} | tokens: {}/{}]",
        effort.as_str(),
        steps_used,
        steps_max,
        usage.input_tokens,
        usage.output_tokens
    )
}

/// Adapts a shared `Arc<dyn ApprovalHandler>` to the by-value builder.
struct SharedApprovalHandler(Arc<dyn ApprovalHandler>);

#[async_trait]
impl ApprovalHandler for SharedApprovalHandler {
    async fn approve(&self, call: &hyperinfer_core::ToolCall, reason: &str) -> bool {
        self.0.approve(call, reason).await
    }
}

/// Emit the completing half of a started subagent when setup fails, so the
/// UI never shows a dangling "started" state.
fn subagent_setup_failed(
    runtime: &SubagentRuntime,
    id: &str,
    role: &str,
    profile: SubagentProfile,
    model: &str,
    message: String,
) -> ToolOutput {
    if let Ok(mut reg) = runtime.subagent_registry.write() {
        reg.record_error(id, message.clone());
        reg.complete(id, 0, true);
    }
    runtime.event_sink.on_event(&AgentEvent::SubagentCompleted {
        id: id.to_string(),
        role: role.to_string(),
        profile,
        model: model.to_string(),
        steps_taken: 0,
        usage: Usage::default(),
        is_error: true,
        worktree_branch: None,
    });
    ToolOutput::error(message)
}

/// Structured result from running a subagent, carrying both the formatted
/// `ToolOutput` and exact execution metadata for background completions.
struct SubagentRunResult {
    output: ToolOutput,
    steps_taken: usize,
    usage: Usage,
    worktree_branch: Option<String>,
    cancelled: bool,
}

impl SubagentRunResult {
    fn from_setup_error(output: ToolOutput) -> Self {
        Self {
            output,
            steps_taken: 0,
            usage: Usage::default(),
            worktree_branch: None,
            cancelled: false,
        }
    }
}

/// Run a subagent inline (inherit isolation or explore profile).
#[allow(clippy::too_many_arguments)]
async fn run_inline_subagent(
    runtime: &SubagentRuntime,
    ctx: &ToolContext,
    subagent_id: &str,
    role: &str,
    prompt: &str,
    profile: SubagentProfile,
    effort: SubagentEffort,
    isolation_str: &str,
    model: &str,
    child_config: &AgentConfig,
    timeout_secs: u64,
    child_cancel: CancellationToken,
) -> SubagentRunResult {
    // Register the subagent in the shared registry
    if let Ok(mut reg) = runtime.subagent_registry.write() {
        reg.register(
            subagent_id.to_string(),
            role.to_string(),
            profile,
            model.to_string(),
            isolation_str.to_string(),
        );
        reg.record_prompt(subagent_id, prompt.to_string());
    }

    // Keep the parent's execution context (sandbox command runner, output
    // filters, protected paths); only the turn-scoped bits are reset.
    let mut child_ctx = ctx.clone().with_cancel_token(child_cancel.clone());
    child_ctx.subagent_runtime = None;
    child_ctx.allow_protected_writes = false;
    if profile == SubagentProfile::Explore {
        // Read-only children need no LSP: zero lock contention in fan-out.
        child_ctx.lsp = None;
    }
    let child_registry = match profile {
        SubagentProfile::Explore => ToolRegistry::with_read_only_tools(),
        SubagentProfile::Worker => ToolRegistry::with_default_coding_tools(),
    };
    let child_max_steps = child_config.max_steps;
    let child_sink = crate::subagent_registry::ChildSubagentSink::new(
        subagent_id.to_string(),
        runtime.subagent_registry.clone(),
        None,
    );
    let mut child = Agent::new_subagent(
        child_config.clone(),
        runtime.backend.clone(),
        child_registry,
        child_ctx,
        runtime.depth + 1,
    );
    child.set_event_sink(child_sink);
    if profile == SubagentProfile::Worker {
        // Inherit isolation runs in the LIVE workspace: the child obeys the
        // parent's approval gate (never auto-approves there) and tracks live
        // approval-mode changes via the shared slot when present.
        let live_mode = runtime
            .approval_mode_slot
            .as_ref()
            .and_then(|s| s.lock().ok().map(|g| *g))
            .unwrap_or(runtime.parent_approval_mode);
        child.set_approval_mode(live_mode);
        if let Some(slot) = &runtime.approval_mode_slot {
            child = child.with_approval_mode_slot(slot.clone());
        }
        child =
            child.with_approval_handler(SharedApprovalHandler(runtime.approval_handler.clone()));
    }

    let run_token = child_cancel.clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        child.run_turn_with_cancel(prompt, run_token),
    )
    .await;
    if result.is_err() {
        // Per-child timeout: cancel only this child, siblings continue.
        child_cancel.cancel();
    }

    let (steps_taken, is_error, output_text, usage): (usize, bool, String, Usage) = match result {
        Ok(Ok(outcome)) => (
            outcome.steps_taken,
            false,
            outcome.final_response,
            outcome.total_usage,
        ),
        Ok(Err(e)) => {
            let child_usage = child_usage(&child);
            let steps = child.current_step_index();
            let mut text = format!("Error: {e}");
            if let Some(summary) = partial_progress_summary(&child) {
                text.push_str(&format!("\n\nPartial progress:\n{summary}"));
            }
            (steps, true, text, child_usage)
        }
        Err(_) => {
            let child_usage = child_usage(&child);
            let steps = child.current_step_index();
            let mut text = format!("Subagent '{role}' timed out after {timeout_secs}s");
            if let Some(summary) = partial_progress_summary(&child) {
                text.push_str(&format!("\n\nPartial progress:\n{summary}"));
            }
            (steps, true, text, child_usage)
        }
    };

    runtime.record_usage(model, usage.clone());
    if let Ok(mut reg) = runtime.subagent_registry.write() {
        if child_cancel.is_cancelled() {
            reg.cancel(subagent_id);
        } else {
            reg.complete(subagent_id, steps_taken, is_error);
        }
    }
    runtime.event_sink.on_event(&AgentEvent::SubagentCompleted {
        id: subagent_id.to_string(),
        role: role.to_string(),
        profile,
        model: model.to_string(),
        steps_taken,
        usage: usage.clone(),
        is_error,
        worktree_branch: None,
    });

    // Cap the summary so a verbose child cannot blow up the parent context.
    let (text, footer) = cap_output(output_text);
    let header = output_header(
        role,
        profile,
        effort,
        model,
        steps_taken,
        child_max_steps,
        &usage,
    );
    let body = format!("{header}\n{text}{footer}");
    let output = if is_error {
        ToolOutput::error(body)
    } else {
        ToolOutput::success(body)
    };
    SubagentRunResult {
        output,
        steps_taken,
        usage,
        worktree_branch: None,
        cancelled: child_cancel.is_cancelled(),
    }
}

/// The full worktree-worker flow, run inside a detached task: dropping the
/// tool future (parent Ctrl+C) must never orphan the worktree, so the
/// create -> run -> settle sequence owns its own lifetime.
#[allow(clippy::too_many_arguments)]
async fn run_worktree_worker(
    runtime: Arc<SubagentRuntime>,
    parent_ctx: ToolContext,
    subagent_id: String,
    role: String,
    prompt: String,
    profile: SubagentProfile,
    effort: SubagentEffort,
    _isolation_str: String,
    model: String,
    child_config: AgentConfig,
    timeout_secs: u64,
    _permit: tokio::sync::OwnedSemaphorePermit,
) -> SubagentRunResult {
    // Register the subagent in the shared registry
    if let Ok(mut reg) = runtime.subagent_registry.write() {
        reg.register(
            subagent_id.clone(),
            role.clone(),
            profile,
            model.clone(),
            "worktree".to_string(),
        );
        reg.record_prompt(&subagent_id, prompt.clone());
    }
    let child_cancel = parent_ctx.cancel_token.child_token();
    if child_cancel.is_cancelled() {
        if let Ok(mut reg) = runtime.subagent_registry.write() {
            reg.cancel(&subagent_id);
        }
        return SubagentRunResult {
            output: ToolOutput::error("Subagent cancelled before worktree creation."),
            steps_taken: 0,
            usage: Usage::default(),
            worktree_branch: None,
            cancelled: true,
        };
    }
    let repo_root = parent_ctx.workspace_root.clone();
    let wt_name = format!("sub-{}", &subagent_id[..8]);
    let create = {
        let _git_guard = tokio::select! {
            biased;
            _ = child_cancel.cancelled() => {
                if let Ok(mut reg) = runtime.subagent_registry.write() {
                    reg.cancel(&subagent_id);
                }
                return SubagentRunResult {
                    output: ToolOutput::error("Subagent cancelled while waiting for worktree lock."),
                    steps_taken: 0,
                    usage: Usage::default(),
                    worktree_branch: None,
                    cancelled: true,
                };
            }
            guard = WORKTREE_GIT_LOCK.lock() => guard,
        };
        if child_cancel.is_cancelled() {
            if let Ok(mut reg) = runtime.subagent_registry.write() {
                reg.cancel(&subagent_id);
            }
            return SubagentRunResult {
                output: ToolOutput::error("Subagent cancelled before worktree creation."),
                steps_taken: 0,
                usage: Usage::default(),
                worktree_branch: None,
                cancelled: true,
            };
        }
        tokio::task::spawn_blocking(move || WorktreeManager::create(&repo_root, &wt_name)).await
    };
    let manager = match create {
        Ok(Ok(m)) => m,
        Ok(Err(crate::worktree::WorktreeError::NotAGitRepo(_))) => {
            return SubagentRunResult::from_setup_error(subagent_setup_failed(
                &runtime,
                &subagent_id,
                &role,
                profile,
                &model,
                "worktree isolation requires a git repository; use isolation: \"inherit\" instead"
                    .to_string(),
            ));
        }
        Ok(Err(e)) => {
            return SubagentRunResult::from_setup_error(subagent_setup_failed(
                &runtime,
                &subagent_id,
                &role,
                profile,
                &model,
                format!("worktree creation failed: {e}"),
            ));
        }
        Err(e) => {
            return SubagentRunResult::from_setup_error(subagent_setup_failed(
                &runtime,
                &subagent_id,
                &role,
                profile,
                &model,
                format!("worktree task failed: {e}"),
            ));
        }
    };
    let wt_path = manager.worktree_path().to_path_buf();

    let mut child_ctx = manager.confined_tool_context(&parent_ctx);
    child_ctx.lsp = None;
    child_ctx.subagent_runtime = None;
    child_ctx.allow_protected_writes = false;
    // Re-root protection at the worktree (its .git is a FILE there).
    child_ctx.protected_paths = vec![wt_path.join(".git"), wt_path.join(".hypercode")];
    child_ctx = child_ctx.with_cancel_token(child_cancel.clone());

    let child_max_steps = child_config.max_steps;
    let child_sink = crate::subagent_registry::ChildSubagentSink::new(
        subagent_id.clone(),
        runtime.subagent_registry.clone(),
        None,
    );
    let mut child = Agent::new_subagent(
        child_config,
        runtime.backend.clone(),
        ToolRegistry::with_default_coding_tools(),
        child_ctx,
        runtime.depth + 1,
    );
    child.set_approval_mode(ApprovalMode::AutoApprove);
    child.set_event_sink(child_sink);

    let run_token = child_cancel.clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        child.run_turn_with_cancel(&prompt, run_token),
    )
    .await;
    if result.is_err() {
        child_cancel.cancel();
    }

    let (steps_taken, is_error, output_text, usage) = match result {
        Ok(Ok(outcome)) => (
            outcome.steps_taken,
            false,
            outcome.final_response,
            outcome.total_usage,
        ),
        Ok(Err(e)) => {
            let child_usage = child_usage(&child);
            let steps = child.current_step_index();
            let mut text = format!("Error: {e}");
            if let Some(summary) = partial_progress_summary(&child) {
                text.push_str(&format!("\n\nPartial progress:\n{summary}"));
            }
            (steps, true, text, child_usage)
        }
        Err(_) => {
            let child_usage = child_usage(&child);
            let steps = child.current_step_index();
            let mut text = format!("Subagent '{role}' timed out after {timeout_secs}s");
            if let Some(summary) = partial_progress_summary(&child) {
                text.push_str(&format!("\n\nPartial progress:\n{summary}"));
            }
            (steps, true, text, child_usage)
        }
    };

    // Settle the worktree off the async workers; the cancellation
    // check runs INSIDE the closure, right before committing.
    let parent_cancel = parent_ctx.cancel_token.clone();
    let commit_role = role.clone();
    let settle = {
        let _git_guard = WORKTREE_GIT_LOCK.lock().await;
        tokio::task::spawn_blocking(move || {
            if parent_cancel.is_cancelled() {
                let _ = manager.cleanup(true);
                return (None, false);
            }
            let committed = manager
                .commit_if_dirty(&format!("hypercode subagent: {commit_role}"))
                .is_ok_and(|c| c);
            // A worker may have committed through bash: the tree is clean but
            // the branch is ahead of base. diff_summary() diffs against the base
            // commit, so it sees those commits; on error, keep the worktree
            // rather than risk deleting work.
            let diff = manager
                .diff_summary()
                .unwrap_or_else(|_| "diff unavailable".to_string());
            // Fail-safe: if we cannot tell, keep the worktree.
            let has_commits_ahead = manager.has_commits_ahead().unwrap_or(true);
            if committed || has_commits_ahead {
                let branch = manager.info().branch.clone();
                (Some((branch, diff)), false)
            } else {
                let _ = manager.cleanup(true);
                (None, true)
            }
        })
        .await
    };
    let (worktree_info, cleaned) = settle.unwrap_or_default();

    runtime.record_usage(&model, usage.clone());
    if let Ok(mut reg) = runtime.subagent_registry.write() {
        if child_cancel.is_cancelled() {
            reg.cancel(&subagent_id);
        } else {
            reg.complete(&subagent_id, steps_taken, is_error);
        }
    }
    runtime.event_sink.on_event(&AgentEvent::SubagentCompleted {
        id: subagent_id,
        role: role.clone(),
        profile,
        model: model.clone(),
        steps_taken,
        usage: usage.clone(),
        is_error,
        worktree_branch: worktree_info.as_ref().map(|(b, _)| b.clone()),
    });

    let header = output_header(
        &role,
        profile,
        effort,
        &model,
        steps_taken,
        child_max_steps,
        &usage,
    );
    let (text, footer) = cap_output(output_text);
    let mut body = format!("{header}\n{text}{footer}");
    let worktree_branch = worktree_info.as_ref().map(|(b, _)| b.clone());
    match worktree_info {
        Some((branch, diff)) => body.push_str(&format!(
            "\n[worktree: branch={branch} path={}]\n{diff}",
            wt_path.display()
        )),
        None if cleaned => body.push_str("\nchanges: none (worktree cleaned up)"),
        None => body.push_str("\nworktree state unknown (cleanup failed)"),
    }
    let output = if is_error {
        ToolOutput::error(body)
    } else {
        ToolOutput::success(body)
    };
    SubagentRunResult {
        output,
        steps_taken,
        usage,
        worktree_branch,
        cancelled: child_cancel.is_cancelled(),
    }
}

#[async_trait]
impl Tool for InvokeSubagentTool {
    fn name(&self) -> &str {
        "invoke_subagent"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "invoke_subagent".to_string(),
            description: "Delegate a focused task to a child subagent with an isolated context. 'explore' is read-only research (parallel-safe); 'worker' is write-capable (approval-gated).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Short 2-5 word role label (e.g. 'Auth Researcher')." },
                    "prompt": { "type": "string", "description": "Self-contained task instructions and what the subagent should return." },
                    "profile": { "type": "string", "enum": ["explore", "worker"], "default": "explore", "description": "'explore' is read-only; 'worker' has the full coding toolset." },
                    "isolation": { "type": "string", "enum": ["inherit", "worktree"], "description": "Workspace isolation: defaults to 'inherit' for explore and 'worktree' for worker." },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "max"], "default": "medium", "description": "Semantic effort level controlling step/timeout budget. Low=quick, Medium=standard, High=extended, Max=very complex." },
                    "max_steps": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Optional explicit step budget override (clamped 1..=200). Overrides effort preset." },
                    "background": { "type": "boolean", "description": "Run the subagent in the background and return immediately. You will be notified when it completes. Defaults to true when async subagents are enabled." }
                },
                "required": ["role", "prompt"]
            }),
        }
    }

    fn call_requires_approval(&self, args: &serde_json::Value) -> bool {
        args.get("profile")
            .and_then(|v| v.as_str())
            .unwrap_or("explore")
            == "worker"
    }

    fn is_parallel_safe(&self, args: &serde_json::Value) -> bool {
        // explore: parallel. worker in a worktree: parallel once approved.
        // worker inherit: shares the live workspace, so always sequential.
        let profile = args
            .get("profile")
            .and_then(|v| v.as_str())
            .unwrap_or("explore");
        if profile == "worker" {
            args.get("isolation")
                .and_then(|v| v.as_str())
                .unwrap_or("worktree")
                == "worktree"
        } else {
            true
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
        let role = match args.get("role").and_then(|v| v.as_str()) {
            Some(r) if !r.trim().is_empty() => r.to_string(),
            _ => return ToolOutput::error("role is required and must be non-empty"),
        };
        let prompt = match args.get("prompt").and_then(|v| v.as_str()) {
            Some(p) if !p.trim().is_empty() => p.to_string(),
            _ => return ToolOutput::error("prompt is required and must be non-empty"),
        };
        let profile = match args
            .get("profile")
            .and_then(|v| v.as_str())
            .unwrap_or("explore")
        {
            "explore" => SubagentProfile::Explore,
            "worker" => SubagentProfile::Worker,
            other => return ToolOutput::error(format!("invalid profile: {other}")),
        };
        let isolation_str =
            args.get("isolation")
                .and_then(|v| v.as_str())
                .unwrap_or(match profile {
                    SubagentProfile::Explore => "inherit",
                    SubagentProfile::Worker => "worktree",
                });
        let isolation = match isolation_str {
            "inherit" => SubagentIsolation::Inherit,
            "worktree" => SubagentIsolation::Worktree,
            other => return ToolOutput::error(format!("invalid isolation: {other}")),
        };
        if profile == SubagentProfile::Explore && isolation == SubagentIsolation::Worktree {
            return ToolOutput::error("explore profile cannot use worktree isolation");
        }

        let runtime = match &ctx.subagent_runtime {
            Some(r) => r,
            None => return ToolOutput::error("Nested subagents are not permitted"),
        };
        if runtime.depth >= runtime.max_depth {
            return ToolOutput::error("Nested subagents are not permitted");
        }
        if runtime.max_cost_usd_remaining == Some(0.0) {
            return ToolOutput::error("Cost budget exhausted");
        }

        // Parse effort level
        let effort = match args
            .get("effort")
            .and_then(|v| v.as_str())
            .unwrap_or("medium")
        {
            "low" => SubagentEffort::Low,
            "medium" => SubagentEffort::Medium,
            "high" => SubagentEffort::High,
            "max" => SubagentEffort::Max,
            other => return ToolOutput::error(format!("invalid effort: {other}")),
        };

        // Resolve budget from effort level
        let (default_steps, timeout_secs) = effort.resolve_budget(profile, &runtime.config);

        // Explicit max_steps override (clamped 1..=200)
        let max_steps = args
            .get("max_steps")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).clamp(1, 200))
            .unwrap_or(default_steps);

        // Determine background mode: explicit arg wins, otherwise default to
        // async when a completion channel is wired.
        let background = match args.get("background").and_then(|v| v.as_bool()) {
            Some(b) => b,
            None => runtime.completion_tx.is_some(),
        };

        let subagent_id = uuid::Uuid::new_v4().to_string();
        let model = runtime
            .router
            .select_model(&ModelRoutingContext {
                task: &prompt,
                role: &role,
                profile,
                parent_model: &runtime.parent_model,
                editor_model: runtime.editor_model.as_deref(),
                available_models: &[],
            })
            .await;

        runtime.event_sink.on_event(&AgentEvent::SubagentStarted {
            id: subagent_id.clone(),
            role: role.clone(),
            profile,
            model: model.clone(),
            isolation: isolation_str.to_string(),
        });

        let child_config = AgentConfig {
            model: model.clone(),
            api_key_id: runtime.api_key_id.clone(),
            system_prompt: profile_prompt(profile).to_string(),
            max_steps,
            temperature: runtime.temperature,
            max_tokens: runtime.max_tokens,
            max_cost_usd: runtime.max_cost_usd_remaining,
            ..Default::default()
        };

        let child_cancel = ctx.cancel_token.child_token();

        // Background mode: reject explicit `background: true` when no completion
        // channel is wired rather than silently blocking synchronously.
        if background && runtime.completion_tx.is_none() {
            return ToolOutput::error(
                "Background subagents are unavailable in this session; pass background: false to run synchronously.",
            );
        }
        if background {
            // Bound total active + queued background invocations so repeated
            // delegation cannot accumulate unbounded pending tasks.
            let max_pending = runtime.config.max_concurrent.saturating_mul(4).max(8);
            // Detached background subagents own an independent cancellation token
            // (cancelled via manage_subagents or TUI shutdown, not by parent turn end).
            let bg_cancel = CancellationToken::new();
            // Register in the registry BEFORE spawning so it's immediately
            // visible in manage_subagents / TUI sidebar.
            if let Ok(mut reg) = runtime.subagent_registry.write() {
                if reg.running_count() >= max_pending {
                    return ToolOutput::error(format!(
                        "Too many background subagents already running or queued ({}/{}). Wait for completions or cancel existing subagents via manage_subagents.",
                        reg.running_count(),
                        max_pending
                    ));
                }
                reg.register(
                    subagent_id.clone(),
                    role.clone(),
                    profile,
                    model.clone(),
                    isolation_str.to_string(),
                );
                reg.record_prompt(&subagent_id, prompt.clone());
                reg.register_cancel_token(&subagent_id, bg_cancel.clone());
            }

            let runtime_clone = runtime.clone();
            let ctx_clone = ctx.clone().with_cancel_token(bg_cancel.clone());
            let subagent_id_clone = subagent_id.clone();
            let role_clone = role.clone();
            let prompt_clone = prompt.clone();
            let model_clone = model.clone();
            let child_config_clone = child_config.clone();
            let child_cancel_clone = bg_cancel.clone();
            let isolation_str_owned = isolation_str.to_string();

            let bg_handle = tokio::spawn(async move {
                // Acquire permit inside the spawned task so invoke_subagent
                // returns immediately even if the semaphore is full, and honour
                // cancellation while queued so cancelled children never start.
                let permit = tokio::select! {
                    biased;
                    _ = child_cancel_clone.cancelled() => {
                        if let Ok(mut reg) = runtime_clone.subagent_registry.write() {
                            reg.cancel(&subagent_id_clone);
                        }
                        if let Some(tx) = &runtime_clone.completion_tx {
                            let _ = tx.send(crate::subagent_registry::SubagentCompletion {
                                id: subagent_id_clone,
                                role: role_clone,
                                profile,
                                model: model_clone,
                                steps_taken: 0,
                                is_error: true,
                                cancelled: true,
                                output: "Subagent cancelled while waiting for a concurrency slot."
                                    .to_string(),
                                worktree_branch: None,
                                usage: Usage::default(),
                            });
                        }
                        return;
                    }
                    permit = runtime_clone.semaphore.clone().acquire_owned() => match permit {
                        Ok(p) => p,
                        Err(_) => {
                            if let Ok(mut reg) = runtime_clone.subagent_registry.write() {
                                reg.complete(&subagent_id_clone, 0, true);
                            }
                            return;
                        }
                    },
                };
                if child_cancel_clone.is_cancelled() {
                    drop(permit);
                    if let Ok(mut reg) = runtime_clone.subagent_registry.write() {
                        reg.cancel(&subagent_id_clone);
                    }
                    if let Some(tx) = &runtime_clone.completion_tx {
                        let _ = tx.send(crate::subagent_registry::SubagentCompletion {
                            id: subagent_id_clone,
                            role: role_clone,
                            profile,
                            model: model_clone,
                            steps_taken: 0,
                            is_error: true,
                            cancelled: true,
                            output: "Subagent cancelled before starting.".to_string(),
                            worktree_branch: None,
                            usage: Usage::default(),
                        });
                    }
                    return;
                }

                // Recheck live session budget after acquiring a permit so queued
                // children cannot start paid calls after the budget is exhausted.
                let mut child_config_live = child_config_clone;
                if let Some(slot) = &runtime_clone.budget_remaining_slot {
                    if let Ok(rem) = slot.lock() {
                        if *rem <= 0.0 {
                            drop(permit);
                            let msg =
                                "Refusing to start queued subagent: session cost budget exhausted."
                                    .to_string();
                            if let Ok(mut reg) = runtime_clone.subagent_registry.write() {
                                reg.record_error(&subagent_id_clone, msg.clone());
                                reg.complete(&subagent_id_clone, 0, true);
                            }
                            if let Some(tx) = &runtime_clone.completion_tx {
                                let _ = tx.send(crate::subagent_registry::SubagentCompletion {
                                    id: subagent_id_clone,
                                    role: role_clone,
                                    profile,
                                    model: model_clone,
                                    steps_taken: 0,
                                    is_error: true,
                                    cancelled: false,
                                    output: msg,
                                    worktree_branch: None,
                                    usage: Usage::default(),
                                });
                            }
                            return;
                        }
                        child_config_live.max_cost_usd = Some(*rem);
                    }
                }

                let run = if profile == SubagentProfile::Worker
                    && isolation == SubagentIsolation::Worktree
                {
                    run_worktree_worker(
                        runtime_clone.clone(),
                        ctx_clone,
                        subagent_id_clone.clone(),
                        role_clone.clone(),
                        prompt_clone.clone(),
                        profile,
                        effort,
                        isolation_str_owned.clone(),
                        model_clone.clone(),
                        child_config_live,
                        timeout_secs,
                        permit,
                    )
                    .await
                } else {
                    // Run inline (inherit isolation or explore), holding permit until done.
                    let _permit = permit;
                    run_inline_subagent(
                        &runtime_clone,
                        &ctx_clone,
                        &subagent_id_clone,
                        &role_clone,
                        &prompt_clone,
                        profile,
                        effort,
                        &isolation_str_owned,
                        &model_clone,
                        &child_config_live,
                        timeout_secs,
                        child_cancel_clone.clone(),
                    )
                    .await
                };

                // Send completion to parent with real metadata from the runner.
                if let Some(tx) = &runtime_clone.completion_tx {
                    let completion = crate::subagent_registry::SubagentCompletion {
                        id: subagent_id_clone,
                        role: role_clone,
                        profile,
                        model: model_clone,
                        steps_taken: run.steps_taken,
                        is_error: run.output.is_error,
                        cancelled: run.cancelled,
                        output: run.output.content,
                        worktree_branch: run.worktree_branch,
                        usage: run.usage,
                    };
                    let _ = tx.send(completion);
                }
            });
            if let Ok(mut reg) = runtime.subagent_registry.write() {
                reg.register_task_handle(bg_handle);
            }

            let profile_str = match profile {
                SubagentProfile::Explore => "explore",
                SubagentProfile::Worker => "worker",
            };
            return ToolOutput::success(format!(
                "Subagent '{}' started in background (id: {}, profile: {}, model: {}). You will be notified automatically when it completes; do not poll. Use manage_subagents to list or cancel running subagents.",
                role, subagent_id, profile_str, model
            ));
        }

        // One owned permit for the whole call: the worktree branch moves it
        // into the detached task, every other path drops it after the run.
        let permit = tokio::select! {
            permit = runtime.semaphore.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => return ToolOutput::error("subagent concurrency limit closed"),
            },
            _ = ctx.cancel_token.cancelled() => {
                return ToolOutput::error("cancelled while waiting for a subagent slot");
            }
        };

        // Worker + worktree: the whole flow runs in a detached task, so a
        // parent cancellation drops only our await, never the cleanup.
        if profile == SubagentProfile::Worker && isolation == SubagentIsolation::Worktree {
            // The permit travels INTO the task: post-cancel settling stays
            // bounded by max_concurrent even after this future is dropped.
            let task = tokio::spawn(run_worktree_worker(
                runtime.clone(),
                ctx.clone(),
                subagent_id.clone(),
                role.clone(),
                prompt.clone(),
                profile,
                effort,
                isolation_str.to_string(),
                model.clone(),
                child_config.clone(),
                timeout_secs,
                permit,
            ));
            let output = tokio::select! {
                out = task => out
                    .map(|r| r.output)
                    .unwrap_or_else(|e| {
                        ToolOutput::error(format!("worker task failed: {e}"))
                    }),
                _ = ctx.cancel_token.cancelled() => ToolOutput::error(format!(
                    "Subagent '{role}' cancelled; its worktree is settled in the background"
                )),
            };
            return output;
        }
        // Inline execution (non-background): keep permit held until the child finishes.
        let _permit = permit;
        run_inline_subagent(
            runtime,
            ctx,
            &subagent_id,
            &role,
            &prompt,
            profile,
            effort,
            isolation_str,
            &model,
            &child_config,
            timeout_secs,
            child_cancel,
        )
        .await
        .output
    }
}

/// The `manage_subagents` tool: list, cancel, or cancel all running subagents.
pub struct ManageSubagentsTool;

#[async_trait]
impl Tool for ManageSubagentsTool {
    fn name(&self) -> &str {
        "manage_subagents"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "manage_subagents".to_string(),
            description: "List, cancel, or cancel all running subagents.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "cancel", "cancel_all"], "description": "Action to perform: 'list' shows all subagents, 'cancel' cancels one by id, 'cancel_all' cancels all running." },
                    "subagent_id": { "type": "string", "description": "Required when action is 'cancel': the id of the subagent to cancel." }
                },
                "required": ["action"]
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
        let action = match args.get("action").and_then(|v| v.as_str()) {
            Some(a) => a,
            None => return ToolOutput::error("action is required"),
        };

        let runtime = match &ctx.subagent_runtime {
            Some(r) => r,
            None => return ToolOutput::error("No subagent runtime available"),
        };

        match action {
            "list" => {
                let entries = runtime.subagent_registry.read().unwrap().list();
                if entries.is_empty() {
                    return ToolOutput::success("No subagents have been spawned in this session.");
                }
                let mut lines = Vec::new();
                for e in &entries {
                    let status = match &e.status {
                        crate::subagent_registry::SubagentStatus::Running => "running".to_string(),
                        crate::subagent_registry::SubagentStatus::Completed { steps, is_error } => {
                            if *is_error {
                                format!("failed ({} steps)", steps)
                            } else {
                                format!("completed ({} steps)", steps)
                            }
                        }
                        crate::subagent_registry::SubagentStatus::Cancelled => {
                            "cancelled".to_string()
                        }
                    };
                    let tool = e.current_tool.as_deref().unwrap_or("idle");
                    lines.push(format!(
                        "  [{}] {} (profile: {:?}, model: {}) - {} - current: {}",
                        e.id, e.role, e.profile, e.model, status, tool
                    ));
                }
                ToolOutput::success(format!("Subagents:\n{}", lines.join("\n")))
            }
            "cancel" => {
                let id = match args.get("subagent_id").and_then(|v| v.as_str()) {
                    Some(i) => i,
                    None => return ToolOutput::error("subagent_id is required for cancel action"),
                };
                let cancelled = runtime
                    .subagent_registry
                    .write()
                    .unwrap()
                    .cancel_subagent(id);
                if cancelled {
                    ToolOutput::success(format!("Subagent '{}' cancelled.", id))
                } else {
                    ToolOutput::error(format!("Subagent '{}' not found or not running.", id))
                }
            }
            "cancel_all" => {
                let count = runtime
                    .subagent_registry
                    .write()
                    .unwrap()
                    .cancel_all_running();
                ToolOutput::success(format!("Cancelled {} running subagent(s).", count))
            }
            _ => ToolOutput::error(format!("Invalid action: {}", action)),
        }
    }
}

#[cfg(test)]
#[path = "subagent_tests.rs"]
mod subagent_tests;
