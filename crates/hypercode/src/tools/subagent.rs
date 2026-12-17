//! Subagent delegation types, model routing, and the per-turn runtime.
//!
//! This module provides the infrastructure for the `invoke_subagent` tool:
//! profile-scoped child agents with isolated contexts. The tool itself lands
//! in a later wave; this module owns what every wave shares.

use crate::agent::{ApprovalHandler, ApprovalMode, ChatBackend, EventSink};
use crate::config::SubagentConfig;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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
    /// The parent's approval handler (inherited by `inherit` workers).
    pub approval_handler: Arc<dyn ApprovalHandler>,
    /// Where child lifecycle events are emitted.
    pub event_sink: Arc<dyn EventSink>,
    /// Remaining cost budget, when the parent has a cap.
    pub max_cost_usd_remaining: Option<f64>,
    /// Caps concurrent children (`[subagents].max_concurrent`).
    pub semaphore: Arc<tokio::sync::Semaphore>,
    /// Completed-child usage (model + usage), drained by the parent.
    pub usage: Arc<std::sync::Mutex<Vec<(String, hyperinfer_core::Usage)>>>,
    /// This agent's depth (0 = root).
    pub depth: usize,
    /// Maximum permitted depth (1: children cannot delegate).
    pub max_depth: usize,
}

impl SubagentRuntime {
    /// Take the completed children's usage so the parent can fold it into
    /// its own accounting.
    pub fn drain_usage(&self) -> Vec<(String, hyperinfer_core::Usage)> {
        let mut usage = self.usage.lock().unwrap();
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
            approval_handler: Arc::new(crate::agent::AutoApproveHandler),
            event_sink: Arc::new(crate::agent::NoopEventSink),
            max_cost_usd_remaining: None,
            semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            usage: Arc::new(std::sync::Mutex::new(Vec::new())),
            depth,
            max_depth: 1,
        }
    }
}

#[cfg(test)]
#[path = "subagent_tests.rs"]
mod subagent_tests;
