//! Unit tests for subagent types, configuration, and the model router.

use super::*;
use crate::agent::ChatBackend;
use crate::config::SubagentConfig;
use async_trait::async_trait;

/// Minimal backend for tests that only need a `ChatBackend` value.
struct StubBackend;

#[async_trait]
impl ChatBackend for StubBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: hyperinfer_core::ChatRequest,
    ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
        Err(hyperinfer_core::HyperInferError::ApiError {
            status: 500,
            message: "stub backend".to_string(),
        })
    }
}

#[test]
fn test_defaults() {
    let c = SubagentConfig::default();
    assert_eq!(c.max_concurrent, 4);
    assert_eq!(c.explore_max_steps, 15);
    assert_eq!(c.worker_max_steps, 25);
    assert_eq!(c.explore_timeout_secs, 120);
    assert_eq!(c.worker_timeout_secs, 300);
    assert!(c.default_model.is_none());
    assert!(c.explore_model.is_none());
    assert!(c.worker_model.is_none());
}

#[test]
fn test_clamps() {
    let c = SubagentConfig {
        max_concurrent: 0,
        explore_max_steps: 0,
        worker_max_steps: 99,
        explore_timeout_secs: 0,
        worker_timeout_secs: 0,
        ..Default::default()
    }
    .clamped();
    assert_eq!(c.max_concurrent, 1);
    assert_eq!(c.explore_max_steps, 1);
    assert_eq!(c.worker_max_steps, 40);
    assert_eq!(c.explore_timeout_secs, 1);
    assert_eq!(c.worker_timeout_secs, 1);
}

#[test]
fn test_serde_roundtrip() {
    // Partial TOML: given keys parse, everything else keeps its default.
    let parsed: SubagentConfig =
        toml::from_str("max_concurrent = 2\nworker_model = \"big\"").unwrap();
    assert_eq!(parsed.max_concurrent, 2);
    assert_eq!(parsed.worker_model.as_deref(), Some("big"));
    assert_eq!(parsed.explore_max_steps, 15);
    assert_eq!(parsed.explore_timeout_secs, 120);
}

#[tokio::test]
async fn test_router_precedence() {
    let available = vec!["m".to_string()];
    let explore_ctx = ModelRoutingContext {
        task: "find x",
        role: "Researcher",
        profile: SubagentProfile::Explore,
        parent_model: "parent",
        editor_model: None,
        available_models: &available,
    };

    // profile model beats default beats parent
    let router = ConfigModelRouter {
        config: SubagentConfig {
            explore_model: Some("explore".into()),
            default_model: Some("default".into()),
            ..Default::default()
        },
    };
    assert_eq!(router.select_model(&explore_ctx).await, "explore");

    let router = ConfigModelRouter {
        config: SubagentConfig {
            default_model: Some("default".into()),
            ..Default::default()
        },
    };
    assert_eq!(router.select_model(&explore_ctx).await, "default");

    let router = ConfigModelRouter {
        config: SubagentConfig::default(),
    };
    assert_eq!(router.select_model(&explore_ctx).await, "parent");

    // worker consults worker_model, not explore_model
    let worker_ctx = ModelRoutingContext {
        task: "implement y",
        role: "Worker",
        profile: SubagentProfile::Worker,
        parent_model: "parent",
        editor_model: None,
        available_models: &available,
    };
    let router = ConfigModelRouter {
        config: SubagentConfig {
            explore_model: Some("explore".into()),
            worker_model: Some("worker".into()),
            ..Default::default()
        },
    };
    assert_eq!(router.select_model(&worker_ctx).await, "worker");
}

#[tokio::test]
async fn test_drain_usage() {
    let backend: Arc<dyn ChatBackend> = Arc::new(StubBackend);
    let runtime = SubagentRuntime::test_runtime(backend, SubagentConfig::default(), 0);
    runtime.record_usage(
        "m1",
        hyperinfer_core::Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        },
    );
    runtime.record_usage(
        "m2",
        hyperinfer_core::Usage {
            input_tokens: 1,
            output_tokens: 2,
            ..Default::default()
        },
    );
    let drained = runtime.drain_usage();
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].0, "m1");
    assert_eq!(drained[0].1.input_tokens, 10);
    assert!(runtime.drain_usage().is_empty(), "drain empties the ledger");
}

#[test]
fn test_context_default_has_no_runtime() {
    let ctx = crate::tool::ToolContext::new(std::env::temp_dir());
    assert!(ctx.subagent_runtime.is_none());
}
