//! Unit tests for subagent types, configuration, the model router, and the
//! `invoke_subagent` tool's explore execution.

use super::*;
use crate::agent::ChatBackend;
use crate::config::SubagentConfig;
use crate::tool::Tool;
use async_trait::async_trait;
use hyperinfer_core::{ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Backend for tests that only need a `ChatBackend` value.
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

/// Scripted backend: pops canned assistant messages, records every request,
/// tracks peak concurrency, and can delay each reply.
struct ScriptedBackend {
    replies: Mutex<VecDeque<ChatMessage>>,
    requests: Mutex<Vec<ChatRequest>>,
    active: AtomicUsize,
    peak: AtomicUsize,
    delay_ms: u64,
    /// When set, only requests whose last message contains this marker are delayed.
    slow_marker: Option<String>,
}

impl ScriptedBackend {
    fn new(replies: Vec<ChatMessage>, delay_ms: u64) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            delay_ms,
            slow_marker: None,
        }
    }

    fn with_slow_marker(mut self, marker: &str) -> Self {
        self.slow_marker = Some(marker.to_string());
        self
    }

    fn text(content: &str) -> ChatMessage {
        ChatMessage::assistant(content)
    }

    fn tool_call(name: &str, arguments: &str) -> ChatMessage {
        let mut msg = ChatMessage::assistant("");
        msg.tool_calls = Some(vec![hyperinfer_core::ToolCall {
            id: format!("call-{name}"),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }]);
        msg
    }
}

#[async_trait]
impl ChatBackend for ScriptedBackend {
    async fn chat(
        &self,
        _key: &str,
        request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let is_slow = self.slow_marker.as_deref().map_or(true, |marker| {
            request
                .messages
                .last()
                .map(|m| m.content.contains(marker))
                .unwrap_or(false)
        });
        if self.delay_ms > 0 && is_slow {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
        }
        self.requests.lock().unwrap().push(request);
        self.active.fetch_sub(1, Ordering::SeqCst);
        let message = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ChatMessage::assistant("done"));
        Ok(ChatResponse {
            id: "test".to_string(),
            model: "test-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: Some("stop".to_string()),
            }],
            usage: hyperinfer_core::Usage {
                input_tokens: 3,
                output_tokens: 2,
                ..Default::default()
            },
        })
    }
}

fn context_with(runtime: SubagentRuntime) -> ToolContext {
    ToolContext::new(std::env::temp_dir()).with_subagent_runtime(std::sync::Arc::new(runtime))
}

fn runtime_with(
    backend: std::sync::Arc<dyn ChatBackend>,
    config: SubagentConfig,
) -> SubagentRuntime {
    SubagentRuntime::test_runtime(backend, config, 0)
}

async fn run(backend: std::sync::Arc<dyn ChatBackend>, args: serde_json::Value) -> ToolOutput {
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));
    InvokeSubagentTool.execute(args, &ctx).await
}

fn args(prompt: &str) -> serde_json::Value {
    serde_json::json!({"role": "Researcher", "prompt": prompt})
}

// --- configuration / routing (Wave A) ---

#[test]
fn test_defaults() {
    let c = SubagentConfig::default();
    assert_eq!(c.max_concurrent, 4);
    assert_eq!(c.explore_max_steps, 15);
    assert_eq!(c.worker_max_steps, 25);
    assert_eq!(c.explore_timeout_secs, 120);
    assert_eq!(c.worker_timeout_secs, 300);
    assert!(c.default_model.is_none());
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
    let parsed: SubagentConfig =
        toml::from_str("max_concurrent = 2\nworker_model = \"big\"").unwrap();
    assert_eq!(parsed.max_concurrent, 2);
    assert_eq!(parsed.worker_model.as_deref(), Some("big"));
    assert_eq!(parsed.explore_max_steps, 15);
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
    let router = ConfigModelRouter {
        config: SubagentConfig {
            explore_model: Some("explore".into()),
            default_model: Some("default".into()),
            ..Default::default()
        },
    };
    assert_eq!(router.select_model(&explore_ctx).await, "explore");
    let router = ConfigModelRouter {
        config: SubagentConfig::default(),
    };
    assert_eq!(router.select_model(&explore_ctx).await, "parent");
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
    let drained = runtime.drain_usage();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].1.input_tokens, 10);
    assert!(runtime.drain_usage().is_empty(), "drain empties the ledger");
}

#[test]
fn test_context_default_has_no_runtime() {
    let ctx = ToolContext::new(std::env::temp_dir());
    assert!(ctx.subagent_runtime.is_none());
}

// --- invoke_subagent execution (Wave B) ---

#[tokio::test]
async fn test_validation_errors() {
    let backend: Arc<dyn ChatBackend> = Arc::new(StubBackend);
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    let out = InvokeSubagentTool
        .execute(serde_json::json!({"role": "", "prompt": "x"}), &ctx)
        .await;
    assert!(out.is_error);
    let out = InvokeSubagentTool
        .execute(serde_json::json!({"role": "r", "prompt": "  "}), &ctx)
        .await;
    assert!(out.is_error);
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "r", "prompt": "x", "profile": "boss"}),
            &ctx,
        )
        .await;
    assert!(out.is_error);
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "r", "prompt": "x", "profile": "explore", "isolation": "worktree"}),
            &ctx,
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("worktree"));
}

#[tokio::test]
async fn test_recursion_prevented() {
    let backend: Arc<dyn ChatBackend> = Arc::new(StubBackend);
    // depth == max_depth: a child may not delegate further.
    let ctx = context_with(SubagentRuntime::test_runtime(
        backend,
        SubagentConfig::default(),
        1,
    ));
    let out = InvokeSubagentTool.execute(args("go"), &ctx).await;
    assert!(out.is_error);
    assert!(out.content.contains("Nested subagents are not permitted"));

    // No runtime at all: same refusal.
    let bare = ToolContext::new(std::env::temp_dir());
    let out = InvokeSubagentTool.execute(args("go"), &bare).await;
    assert!(out.is_error);
    assert!(out.content.contains("Nested subagents are not permitted"));
}

#[tokio::test]
async fn test_isolated_context() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("the final summary")],
        0,
    ));
    let out = run(backend.clone(), args("find the parser")).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("the final summary"));
    assert!(out
        .content
        .contains("[subagent: Researcher | profile: Explore"));

    // The child saw exactly its system prompt and the task: no parent history.
    let requests = backend.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].messages.len(), 2);
    assert_eq!(requests[0].messages[1].content, "find the parser");
}

#[tokio::test]
async fn test_explore_cannot_write() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("must_not_exist.txt");
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": target.to_string_lossy(), "content": "x"}).to_string(),
            ),
            ScriptedBackend::text("done"),
        ],
        0,
    ));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));
    let out = InvokeSubagentTool.execute(args("write it"), &ctx).await;
    let _ = out;
    // The read-only registry never provides write_file, so nothing is written.
    assert!(!target.exists(), "explore child must not be able to write");
}

#[tokio::test]
async fn test_parallel_explore_fan_out() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("a"), ScriptedBackend::text("b")],
        150,
    ));
    let runtime = Arc::new(runtime_with(backend.clone(), SubagentConfig::default()));
    let ctx = ToolContext::new(std::env::temp_dir()).with_subagent_runtime(runtime);

    let start = tokio::time::Instant::now();
    let (a, b) = tokio::join!(
        InvokeSubagentTool.execute(args("one"), &ctx),
        InvokeSubagentTool.execute(args("two"), &ctx),
    );
    let elapsed = start.elapsed();

    assert!(!a.is_error && !b.is_error);
    assert!(
        backend.peak.load(Ordering::SeqCst) >= 2,
        "both children must be in flight at once"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(280),
        "fan-out must overlap, took {elapsed:?}"
    );
}

#[tokio::test]
async fn test_output_cap_utf8_boundary() {
    // 40k two-byte chars: the 32 KiB cut lands mid-character unless the
    // truncation walks back to a boundary.
    let verbose = "é".repeat(40_000);
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text(&verbose)],
        0,
    ));
    let out = run(backend, args("dump")).await;
    assert!(!out.is_error);
    assert!(out.content.contains("[truncated"));
    assert!(!out.content.contains('\u{FFFD}'));
    let body = out.content.split(['\n']).nth(1).unwrap_or("");
    assert!(body.ends_with('é'), "cut must land on a char boundary");
}

#[tokio::test]
async fn test_timeout_isolated() {
    // One child sleeps past a 1s timeout; its sibling answers instantly and
    // must still succeed in the same batch.
    let backend = Arc::new(
        ScriptedBackend::new(
            vec![ScriptedBackend::text("slow"), ScriptedBackend::text("fast")],
            1_100,
        )
        .with_slow_marker("slow task"),
    );
    let config = SubagentConfig {
        explore_timeout_secs: 1,
        ..Default::default()
    };
    let ctx = context_with(runtime_with(backend, config));

    let (slow, fast) = tokio::join!(
        InvokeSubagentTool.execute(args("slow task"), &ctx),
        InvokeSubagentTool.execute(args("fast task"), &ctx),
    );
    assert!(slow.is_error, "the slow child must time out");
    assert!(slow.content.contains("timed out"));
    assert!(
        !fast.is_error,
        "the sibling must not be affected: {}",
        fast.content
    );
}

#[tokio::test]
async fn test_max_steps_isolated() {
    // The child loops on a tool call until its own step budget trips; the
    // parent turn continues with an error output, not an abort.
    let loop_reply =
        || ScriptedBackend::tool_call("list_files", &serde_json::json!({"path": "."}).to_string());
    let backend = Arc::new(ScriptedBackend::new(
        vec![loop_reply(), loop_reply(), loop_reply()],
        0,
    ));
    let config = SubagentConfig {
        explore_max_steps: 2,
        ..Default::default()
    };
    let ctx = context_with(runtime_with(backend, config));

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Looper", "prompt": "loop"}),
            &ctx,
        )
        .await;
    assert!(out.is_error);
    assert!(
        out.content.contains("steps")
            || out.content.contains("Max")
            || out.content.contains("maximum"),
        "max-steps failure must be reported gracefully: {}",
        out.content
    );
}

#[tokio::test]
async fn test_empty_child_response() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("")], 0));
    let out = run(backend, args("nothing to say")).await;
    assert!(
        !out.is_error,
        "an empty answer is not a crash: {}",
        out.content
    );
    assert!(out.content.contains("[subagent: Researcher"));
}

#[tokio::test]
async fn test_queued_child_cancelled() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::text("holder"),
            ScriptedBackend::text("queued"),
        ],
        300,
    ));
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.semaphore = Arc::new(tokio::sync::Semaphore::new(1));
    let semaphore = runtime.semaphore.clone();
    let ctx = context_with(runtime);

    let holder = {
        let ctx = ctx.clone();
        tokio::spawn(async move { InvokeSubagentTool.execute(args("hold"), &ctx).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let queued_ctx = ctx.clone();
    let queued = tokio::spawn(async move {
        InvokeSubagentTool
            .execute(args("queued"), &queued_ctx)
            .await
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    ctx.cancel_token.cancel();

    let queued_out = queued.await.unwrap();
    assert!(queued_out.is_error);
    assert!(
        queued_out.content.contains("cancelled"),
        "queued child must abort cleanly: {}",
        queued_out.content
    );
    let _ = holder.await.unwrap();
    assert_eq!(
        semaphore.available_permits(),
        1,
        "the permit must be released, not leaked"
    );
}
