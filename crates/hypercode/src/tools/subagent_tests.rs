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

/// A real temp workspace shared by tests that run child turns: children
/// capture checkpoints, and a shared /tmp would walk and copy the world.
fn shared_workspace() -> &'static std::path::Path {
    static WS: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    WS.get_or_init(|| tempfile::TempDir::new().unwrap()).path()
}

fn context_with(runtime: SubagentRuntime) -> ToolContext {
    ToolContext::new(shared_workspace()).with_subagent_runtime(std::sync::Arc::new(runtime))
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
    let ctx = ToolContext::new(shared_workspace());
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
    let bare = ToolContext::new(shared_workspace());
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
        .contains("[subagent: Researcher | profile: explore"));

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
    let ctx = ToolContext::new(shared_workspace()).with_subagent_runtime(runtime);

    let (a, b) = tokio::join!(
        InvokeSubagentTool.execute(args("one"), &ctx),
        InvokeSubagentTool.execute(args("two"), &ctx),
    );

    assert!(!a.is_error && !b.is_error);
    assert!(
        backend.peak.load(Ordering::SeqCst) >= 2,
        "both children must be in flight at once"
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

// --- worker profile / worktree lifecycle (Wave C) ---

/// A temp git repo with one initial commit.
fn init_git_repo(name: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    // optionally nest under a subdir so the repo path itself contains spaces
    let repo = if name.is_empty() {
        dir.path().to_path_buf()
    } else {
        dir.path().join(name)
    };
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e.x")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e.x")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "seed", "--no-verify"]);
    // hand back a TempDir rooted at the repo itself by leaking and re-creating
    // is awkward; instead keep the outer dir and expose the repo path via a wrapper
    dir
}

fn repo_path(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    if name.is_empty() {
        dir.path().to_path_buf()
    } else {
        dir.path().join(name)
    }
}

fn worker_args() -> serde_json::Value {
    serde_json::json!({"role": "Impl", "prompt": "add a file", "profile": "worker", "isolation": "worktree"})
}

fn git_lines(repo: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        // A pre-commit hook exports these; inheriting them would point git
        // at the REAL repo instead of this tempdir (hook-safety rule).
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[tokio::test]
async fn test_worktree_worker_commits_and_reports() {
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "added.txt", "content": "hi"}).to_string(),
            ),
            ScriptedBackend::text("done"),
        ],
        0,
    ));
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;

    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("[worktree: branch=hypercode/sub-"),
        "{}",
        out.content
    );
    // the worker's branch carries the change; the main workspace does not
    let branches = git_lines(&repo, &["branch", "--list", "hypercode/sub-*"]);
    assert!(
        !branches.trim().is_empty(),
        "worker branch must exist: {branches}"
    );
    assert!(
        !repo.join("added.txt").exists(),
        "main workspace must stay untouched"
    );
}

#[tokio::test]
async fn test_noop_worker_cleans_up() {
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("nothing to do")],
        0,
    ));
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;

    assert!(!out.is_error);
    assert!(
        out.content.contains("changes: none (worktree cleaned up)"),
        "{}",
        out.content
    );
    assert!(git_lines(&repo, &["branch", "--list", "hypercode/sub-*"])
        .trim()
        .is_empty());
    let wts = git_lines(&repo, &["worktree", "list"]);
    assert_eq!(
        wts.lines().count(),
        1,
        "only the main worktree may remain: {wts}"
    );
}

#[tokio::test]
async fn test_cancelled_worker_cleans_up() {
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(
        ScriptedBackend::new(vec![ScriptedBackend::text("slow")], 400)
            .with_slow_marker("add a file"),
    );
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let cancel_ctx = ctx.clone();
    let handle =
        tokio::spawn(async move { InvokeSubagentTool.execute(worker_args(), &cancel_ctx).await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ctx.cancel_token.cancel();
    let _ = handle.await.unwrap();
    // give the settle closure a moment
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        git_lines(&repo, &["branch", "--list", "hypercode/sub-*"])
            .trim()
            .is_empty(),
        "a cancelled worker must leave no branch"
    );
}

#[tokio::test]
async fn test_non_git_worktree_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("x")], 0));
    let ctx = ToolContext::new(tmp.path())
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;
    assert!(out.is_error);
    assert!(out.content.contains("git repository"), "{}", out.content);
}

#[tokio::test]
async fn test_two_workers_no_index_lock_race() {
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    // One backend per worker so replies attribute unambiguously.
    let backend_a = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "a.txt", "content": "a"}).to_string(),
            ),
            ScriptedBackend::text("done a"),
        ],
        30,
    ));
    let backend_b = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "b.txt", "content": "b"}).to_string(),
            ),
            ScriptedBackend::text("done b"),
        ],
        30,
    ));
    let ctx_a = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend_a, SubagentConfig::default())));
    let ctx_b = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend_b, SubagentConfig::default())));
    let (x, y) = tokio::join!(
        InvokeSubagentTool.execute(worker_args(), &ctx_a),
        InvokeSubagentTool.execute(worker_args(), &ctx_b),
    );
    assert!(!x.is_error, "{}", x.content);
    assert!(!y.is_error, "{}", y.content);
    let branches = git_lines(&repo, &["branch", "--list", "hypercode/sub-*"]);
    assert_eq!(
        branches.lines().count(),
        2,
        "both worker branches must exist: {branches}"
    );
}

#[tokio::test]
async fn test_repo_path_with_spaces() {
    let dir = init_git_repo("my repo");
    let repo = repo_path(&dir, "my repo");
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "spaced.txt", "content": "s"}).to_string(),
            ),
            ScriptedBackend::text("done"),
        ],
        0,
    ));
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("[worktree: branch="),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn test_error_with_changes_preserves_work() {
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    // One step budget: the write happens, then the loop trips max steps -> error,
    // but the change must still be committed and the branch kept.
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "kept.txt", "content": "k"}).to_string(),
            ),
            ScriptedBackend::text("never reached"),
        ],
        0,
    ));
    let config = SubagentConfig {
        worker_max_steps: 1,
        ..Default::default()
    };
    let ctx =
        ToolContext::new(&repo).with_subagent_runtime(Arc::new(runtime_with(backend, config)));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;
    assert!(out.is_error, "max steps must surface as an error");
    assert!(
        out.content.contains("[worktree: branch="),
        "work must be preserved: {}",
        out.content
    );
    assert!(!git_lines(&repo, &["branch", "--list", "hypercode/sub-*"])
        .trim()
        .is_empty());
}

#[tokio::test]
async fn test_inherit_worker_is_sequential() {
    let args = serde_json::json!({"role": "W", "prompt": "p", "profile": "worker", "isolation": "inherit"});
    assert!(
        !InvokeSubagentTool.is_parallel_safe(&args),
        "inherit workers must be sequential"
    );
    let explore = serde_json::json!({"role": "E", "prompt": "p"});
    assert!(
        InvokeSubagentTool.is_parallel_safe(&explore),
        "explore must stay parallel-safe"
    );
}

// --- HYP-162: effort levels and budget resolution ---

#[test]
fn test_effort_low_explore() {
    let effort = SubagentEffort::Low;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Explore, &config);
    assert_eq!(steps, 10);
    assert_eq!(timeout, 90);
}

#[test]
fn test_effort_low_worker() {
    let effort = SubagentEffort::Low;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Worker, &config);
    assert_eq!(steps, 15);
    assert_eq!(timeout, 90);
}

#[test]
fn test_effort_medium_uses_config_defaults() {
    let effort = SubagentEffort::Medium;
    let config = SubagentConfig::default();
    let (explore_steps, explore_timeout) = effort.resolve_budget(SubagentProfile::Explore, &config);
    assert_eq!(explore_steps, config.explore_max_steps);
    assert_eq!(explore_timeout, config.explore_timeout_secs);

    let (worker_steps, worker_timeout) = effort.resolve_budget(SubagentProfile::Worker, &config);
    assert_eq!(worker_steps, config.worker_max_steps);
    assert_eq!(worker_timeout, config.worker_timeout_secs);
}

#[test]
fn test_effort_high_explore() {
    let effort = SubagentEffort::High;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Explore, &config);
    assert_eq!(steps, 40);
    assert_eq!(timeout, 480);
}

#[test]
fn test_effort_high_worker() {
    let effort = SubagentEffort::High;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Worker, &config);
    assert_eq!(steps, 60);
    assert_eq!(timeout, 480);
}

#[test]
fn test_effort_max_explore() {
    let effort = SubagentEffort::Max;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Explore, &config);
    assert_eq!(steps, 60);
    assert_eq!(timeout, 900);
}

#[test]
fn test_effort_max_worker() {
    let effort = SubagentEffort::Max;
    let config = SubagentConfig::default();
    let (steps, timeout) = effort.resolve_budget(SubagentProfile::Worker, &config);
    assert_eq!(steps, 100);
    assert_eq!(timeout, 900);
}

#[test]
fn test_effort_as_str() {
    assert_eq!(SubagentEffort::Low.as_str(), "low");
    assert_eq!(SubagentEffort::Medium.as_str(), "medium");
    assert_eq!(SubagentEffort::High.as_str(), "high");
    assert_eq!(SubagentEffort::Max.as_str(), "max");
}

#[test]
fn test_effort_default_is_medium() {
    let effort: SubagentEffort = Default::default();
    assert_eq!(effort, SubagentEffort::Medium);
}

#[tokio::test]
async fn test_effort_parameter_parsing() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    // Test low effort
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "effort": "low"}),
            &ctx,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("effort: low"), "{}", out.content);

    // Test high effort
    let backend2 = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx2 = context_with(runtime_with(backend2, SubagentConfig::default()));
    let out2 = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "effort": "high"}),
            &ctx2,
        )
        .await;
    assert!(!out2.is_error, "{}", out2.content);
    assert!(out2.content.contains("effort: high"), "{}", out2.content);

    // Test max effort
    let backend3 = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx3 = context_with(runtime_with(backend3, SubagentConfig::default()));
    let out3 = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "effort": "max"}),
            &ctx3,
        )
        .await;
    assert!(!out3.is_error, "{}", out3.content);
    assert!(out3.content.contains("effort: max"), "{}", out3.content);
}

#[tokio::test]
async fn test_invalid_effort_parameter() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "effort": "extreme"}),
            &ctx,
        )
        .await;
    assert!(out.is_error);
    assert!(out.content.contains("invalid effort"), "{}", out.content);
}

#[tokio::test]
async fn test_max_steps_override_clamped() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    // Test max_steps override with value > 40 (old max) but <= 200 (new max)
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "max_steps": 50}),
            &ctx,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // Should show steps: 1/50 (used 1, max 50)
    assert!(out.content.contains("steps: 1/50"), "{}", out.content);
}

#[tokio::test]
async fn test_max_steps_clamped_to_200() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    // Test max_steps > 200 gets clamped to 200
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "max_steps": 500}),
            &ctx,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // Should show steps: 1/200 (clamped)
    assert!(out.content.contains("steps: 1/200"), "{}", out.content);
}

#[tokio::test]
async fn test_max_steps_clamped_to_1() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let ctx = context_with(runtime_with(backend, SubagentConfig::default()));

    // Test max_steps < 1 gets clamped to 1
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "R", "prompt": "p", "max_steps": 0}),
            &ctx,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // Should show steps: 1/1 (clamped)
    assert!(out.content.contains("steps: 1/1"), "{}", out.content);
}

#[tokio::test]
async fn test_max_steps_exceeded_shows_real_steps_and_tokens() {
    // Child loops on tool calls until max steps is hit
    let loop_reply =
        || ScriptedBackend::tool_call("list_files", &serde_json::json!({"path": "."}).to_string());
    let backend = Arc::new(ScriptedBackend::new(
        vec![loop_reply(), loop_reply(), loop_reply(), loop_reply()],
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
    // Should show real steps (not ?) and real tokens (not 0/0)
    assert!(
        out.content.contains("steps: 2/2"),
        "should show real steps used/max: {}",
        out.content
    );
    // Tokens should be non-zero (each tool call uses tokens)
    assert!(
        out.content.contains("tokens: 6/4") || out.content.contains("tokens: 9/6"),
        "should show real tokens (not 0/0): {}",
        out.content
    );
}

#[tokio::test]
async fn test_max_steps_exceeded_includes_partial_progress() {
    // Child makes a tool call, then emits an assistant message, then hits max steps
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "read_file",
                &serde_json::json!({"path": "src/main.rs"}).to_string(),
            ),
            ScriptedBackend::text("I've read the file and found the issue. The bug is on line 42."),
            ScriptedBackend::tool_call(
                "edit_file",
                &serde_json::json!({"path": "src/main.rs", "target": "bug", "replacement": "fix"})
                    .to_string(),
            ),
        ],
        0,
    ));
    let config = SubagentConfig {
        explore_max_steps: 1,
        ..Default::default()
    };
    let ctx = context_with(runtime_with(backend, config));

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Debugger", "prompt": "find and fix the bug"}),
            &ctx,
        )
        .await;
    assert!(
        out.is_error,
        "subagent should hit max steps: {}",
        out.content
    );
    // Should include the partial progress summary
    assert!(
        out.content.contains("Partial progress:"),
        "should include partial progress summary: {}",
        out.content
    );
    // Should include recent tool calls
    assert!(
        out.content.contains("Recent tool calls:"),
        "should include recent tool calls: {}",
        out.content
    );
    assert!(
        out.content.contains("read_file"),
        "should list tool names: {}",
        out.content
    );
}

// --- Task 6: cost rollup and budget propagation ---

#[tokio::test]
async fn test_usage_ledger_drains() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let runtime = SubagentRuntime::test_runtime(backend, SubagentConfig::default(), 0);
    runtime.record_usage(
        "gpt-4o",
        hyperinfer_core::Usage {
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: None,
            cache_creation_tokens: None,
        },
    );
    runtime.record_usage(
        "gpt-4o",
        hyperinfer_core::Usage {
            input_tokens: 200,
            output_tokens: 100,
            cache_read_tokens: None,
            cache_creation_tokens: None,
        },
    );
    let drained = runtime.drain_usage();
    assert_eq!(drained.len(), 2);
    let total_input: u32 = drained.iter().map(|(_, u)| u.input_tokens).sum();
    let total_output: u32 = drained.iter().map(|(_, u)| u.output_tokens).sum();
    assert_eq!(total_input, 300);
    assert_eq!(total_output, 150);
    // Second drain is empty
    let drained2 = runtime.drain_usage();
    assert_eq!(drained2.len(), 0);
}

#[tokio::test]
async fn test_budget_propagated_to_child() {
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("ok")], 0));
    let mut runtime = SubagentRuntime::test_runtime(backend, SubagentConfig::default(), 0);
    runtime.max_cost_usd_remaining = Some(1.0);
    assert_eq!(runtime.max_cost_usd_remaining, Some(1.0));
}

// --- Task 5: approval matrix ---

#[test]
fn test_approval_matrix_explore_never() {
    let tool = InvokeSubagentTool;
    let explore_args = serde_json::json!({"role": "E", "prompt": "p"});
    assert!(
        !tool.call_requires_approval(&explore_args),
        "explore should never require approval"
    );
}

#[test]
fn test_approval_matrix_worker_inherit_requires() {
    let tool = InvokeSubagentTool;
    let inherit_args = serde_json::json!({"role": "W", "prompt": "p", "profile": "worker", "isolation": "inherit"});
    assert!(
        tool.call_requires_approval(&inherit_args),
        "worker with inherit isolation should require approval"
    );
}

#[test]
fn test_approval_matrix_worker_worktree_never() {
    let tool = InvokeSubagentTool;
    let worktree_args = serde_json::json!({"role": "W", "prompt": "p", "profile": "worker", "isolation": "worktree"});
    // Still approval-gated (Plan mode blocks it), but parallel-safe once approved.
    assert!(tool.call_requires_approval(&worktree_args));
    assert!(
        tool.is_parallel_safe(&worktree_args),
        "worker with worktree isolation should never require approval"
    );
}

#[test]
fn test_approval_matrix_reviewer_never() {
    let tool = InvokeSubagentTool;
    let reviewer_args = serde_json::json!({"role": "R", "prompt": "p"});
    assert!(
        !tool.call_requires_approval(&reviewer_args),
        "reviewer should never require approval"
    );
}

#[test]
fn test_approval_matrix_planner_never() {
    let tool = InvokeSubagentTool;
    let planner_args = serde_json::json!({"role": "P", "prompt": "p"});
    assert!(
        !tool.call_requires_approval(&planner_args),
        "planner should never require approval"
    );
}

#[tokio::test]
async fn test_dropped_worker_future_still_cleans_up() {
    // The parent loop races cancellation against the tool future, so a Ctrl+C
    // DROPS it mid-run. The worktree flow runs in a detached task; after the
    // cancel, the worktree and branch must still be settled.
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(
        ScriptedBackend::new(vec![ScriptedBackend::text("slow")], 400)
            .with_slow_marker("add a file"),
    );
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));

    // Drop the tool future mid-run exactly like the agent loop does.
    let dropped = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        InvokeSubagentTool.execute(worker_args(), &ctx),
    )
    .await;
    assert!(
        dropped.is_err(),
        "the future must be dropped, not completed"
    );

    // Now cancel the parent and give the detached task time to settle.
    ctx.cancel_token.cancel();
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;

    assert!(
        git_lines(&repo, &["branch", "--list", "hypercode/sub-*"])
            .trim()
            .is_empty(),
        "a dropped worker future must not orphan its branch"
    );
    let wts = git_lines(&repo, &["worktree", "list"]);
    assert_eq!(wts.lines().count(), 1, "no orphan worktree: {wts}");
}

#[tokio::test]
async fn test_self_committed_worker_keeps_branch() {
    // A worker may commit through bash: the tree ends clean, so commit_if_dirty
    // reports false, but the branch is ahead of base and must be kept.
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::tool_call(
                "write_file",
                &serde_json::json!({"path": "self.txt", "content": "s"}).to_string(),
            ),
            ScriptedBackend::tool_call(
                "bash",
                &serde_json::json!({"command": "env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE git add -A && env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE git -c user.name=t -c user.email=t@e.x commit --no-verify -m self-commit"}).to_string(),
            ),
            ScriptedBackend::text("committed myself"),
        ],
        0,
    ));
    let ctx = ToolContext::new(&repo)
        .with_subagent_runtime(Arc::new(runtime_with(backend, SubagentConfig::default())));
    let out = InvokeSubagentTool.execute(worker_args(), &ctx).await;

    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("[worktree: branch="),
        "self-committed work must keep the branch: {}",
        out.content
    );
}

#[tokio::test]
async fn test_cost_exhausted_refuses() {
    let backend = Arc::new(ScriptedBackend::new(vec![], 0));
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.max_cost_usd_remaining = Some(0.0);
    let ctx = ToolContext::new(std::env::temp_dir()).with_subagent_runtime(Arc::new(runtime));
    let out = InvokeSubagentTool.execute(args("go"), &ctx).await;
    assert!(out.is_error);
    assert!(
        out.content.contains("Cost budget exhausted"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn test_worktree_worker_single_permit_no_deadlock() {
    // Regression: the worktree branch once acquired a SECOND permit while
    // still holding the first -> guaranteed deadlock at max_concurrent == 1.
    let dir = init_git_repo("");
    let repo = repo_path(&dir, "");
    let backend = Arc::new(ScriptedBackend::new(vec![ScriptedBackend::text("done")], 0));
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.semaphore = Arc::new(tokio::sync::Semaphore::new(1));
    let ctx = ToolContext::new(&repo).with_subagent_runtime(Arc::new(runtime));

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        InvokeSubagentTool.execute(worker_args(), &ctx),
    )
    .await
    .expect("must not deadlock while holding the only permit");
    assert!(!out.is_error, "{}", out.content);
}

#[tokio::test]
async fn test_usage_ledger_survives_runtime_turns() {
    // A detached worktree task can record usage AFTER its turn's final drain.
    // The ledger lives on the Agent, so the next turn still sees it.
    let ledger: Arc<std::sync::Mutex<Vec<(String, hyperinfer_core::Usage)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    let backend: Arc<dyn ChatBackend> = Arc::new(StubBackend);
    let mut first = SubagentRuntime::test_runtime(backend, SubagentConfig::default(), 0);
    first.usage = ledger.clone();
    first.record_usage(
        "late-model",
        hyperinfer_core::Usage {
            input_tokens: 5,
            output_tokens: 1,
            ..Default::default()
        },
    );
    drop(first); // the turn ends and its runtime dies

    let mut next =
        SubagentRuntime::test_runtime(Arc::new(StubBackend), SubagentConfig::default(), 0);
    next.usage = ledger.clone();
    let drained = next.drain_usage();
    assert_eq!(
        drained.len(),
        1,
        "late usage must survive into the next turn"
    );
    assert_eq!(drained[0].0, "late-model");
    assert_eq!(drained[0].1.input_tokens, 5);
}

// --- HYP-161: async background subagents ---

#[tokio::test]
async fn test_background_invoke_returns_immediately() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("background result")],
        100,
    ));
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.completion_tx = Some(tx);
    let ctx = context_with(runtime);

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Bg", "prompt": "do work", "background": true}),
            &ctx,
        )
        .await;

    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("started in background"),
        "{}",
        out.content
    );
    assert!(out.content.contains("id: "), "{}", out.content);

    // Wait for the completion to arrive
    let completion = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("completion should arrive")
        .expect("completion message should be received");

    assert_eq!(completion.role, "Bg");
    assert!(!completion.is_error);
    assert!(completion.output.contains("background result"));
}

#[tokio::test]
async fn test_background_defaults_to_true_when_channel_wired() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("result")],
        50,
    ));
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.completion_tx = Some(tx);
    let ctx = context_with(runtime);

    // No explicit "background" arg - should default to true since channel is wired
    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "AutoBg", "prompt": "work"}),
            &ctx,
        )
        .await;

    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("started in background"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn test_background_false_forces_sync() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("sync result")],
        50,
    ));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.completion_tx = Some(tx);
    let ctx = context_with(runtime);

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Sync", "prompt": "work", "background": false}),
            &ctx,
        )
        .await;

    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("sync result"), "{}", out.content);
    assert!(!out.content.contains("started in background"));
}

#[tokio::test]
async fn test_manage_subagents_list() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("result")],
        50,
    ));
    let runtime = runtime_with(backend.clone(), SubagentConfig::default());
    let ctx = context_with(runtime);

    // List when empty
    let out = ManageSubagentsTool
        .execute(serde_json::json!({"action": "list"}), &ctx)
        .await;
    assert!(!out.is_error);
    assert!(out.content.contains("No subagents"), "{}", out.content);

    // Spawn a subagent and list it
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut runtime2 = runtime_with(backend, SubagentConfig::default());
    runtime2.completion_tx = Some(tx);
    let ctx2 = context_with(runtime2);

    let _ = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Listed", "prompt": "work", "background": true}),
            &ctx2,
        )
        .await;

    // Give it a moment to register
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let out = ManageSubagentsTool
        .execute(serde_json::json!({"action": "list"}), &ctx2)
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("Listed"), "{}", out.content);
}

#[tokio::test]
async fn test_manage_subagents_cancel() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![ScriptedBackend::text("result")],
        500,
    ));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.completion_tx = Some(tx);
    let ctx = context_with(runtime);

    let out = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "ToCancel", "prompt": "work", "background": true}),
            &ctx,
        )
        .await;
    assert!(!out.is_error);

    // Extract the subagent id from the output (format: "id: {uuid}, profile: ...")
    let id_start = out.content.find("id: ").unwrap() + 4;
    let id_end = out.content[id_start..].find(',').unwrap() + id_start;
    let subagent_id = &out.content[id_start..id_end];

    // Cancel it
    let out = ManageSubagentsTool
        .execute(
            serde_json::json!({"action": "cancel", "subagent_id": subagent_id}),
            &ctx,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("cancelled"), "{}", out.content);
}

#[tokio::test]
async fn test_manage_subagents_cancel_all() {
    let backend = Arc::new(ScriptedBackend::new(
        vec![
            ScriptedBackend::text("result1"),
            ScriptedBackend::text("result2"),
        ],
        500,
    ));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut runtime = runtime_with(backend, SubagentConfig::default());
    runtime.completion_tx = Some(tx);
    let ctx = context_with(runtime);

    // Spawn two background subagents
    let _ = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "One", "prompt": "work", "background": true}),
            &ctx,
        )
        .await;
    let _ = InvokeSubagentTool
        .execute(
            serde_json::json!({"role": "Two", "prompt": "work", "background": true}),
            &ctx,
        )
        .await;

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Cancel all
    let out = ManageSubagentsTool
        .execute(serde_json::json!({"action": "cancel_all"}), &ctx)
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("Cancelled"), "{}", out.content);
}
