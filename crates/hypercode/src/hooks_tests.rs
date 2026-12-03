use crate::agent::{Agent, AgentConfig, ApprovalMode, ChatBackend};
use crate::commands::{execute_repl_command, ReplCommand};
use crate::hooks::{HookDefinition, HookEvent, HookMatcher, HookOutcome, HookPayload, HookRunner};
use crate::tool::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use hyperinfer_core::types::{
    ChatMessage, ChatRequest, ChatResponse, Choice, MessageRole, ToolCall, Usage,
};
use hyperinfer_core::HyperInferError;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

fn mk(event: HookEvent, cmd: &str, matcher: Option<HookMatcher>) -> HookDefinition {
    HookDefinition {
        name: None,
        event,
        command: cmd.to_string(),
        args: vec![],
        matcher,
        timeout_ms: 10_000,
        enabled: true,
    }
}

struct ScriptedBackend {
    responses: Vec<ChatMessage>,
    count: AtomicUsize,
}
#[async_trait]
impl ChatBackend for ScriptedBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        let i = self.count.fetch_add(1, Ordering::SeqCst);
        let msg = if i < self.responses.len() {
            self.responses[i].clone()
        } else {
            ChatMessage::assistant("done")
        };
        Ok(ChatResponse {
            id: "test".to_string(),
            model: "test".to_string(),
            choices: vec![Choice {
                index: 0,
                message: msg,
                finish_reason: Some("stop".to_string()),
            }],
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            },
        })
    }
}

#[tokio::test]
async fn test_load_hooks_json_toml_and_merge_order() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(
        user_dir.join("hooks.json"),
        r#"{"hooks":[{"event":"SessionStart","command":"echo user"}]}"#,
    )
    .unwrap();
    let ws_hooks = ws.join(".hypercode");
    fs::create_dir_all(&ws_hooks).unwrap();
    fs::write(
        ws_hooks.join("hooks.json"),
        r#"[{"event":"Stop","command":"echo workspace"}]"#,
    )
    .unwrap();
    let toml_dir = ws_hooks.join("hooks");
    fs::create_dir_all(&toml_dir).unwrap();
    fs::write(
        toml_dir.join("01_first.toml"),
        "event = \"PreToolUse\"\ncommand = \"echo first\"\n",
    )
    .unwrap();
    fs::write(
        toml_dir.join("02_second.toml"),
        "[[hooks]]\nevent = \"PostToolUse\"\ncommand = \"echo second\"\n",
    )
    .unwrap();
    fs::write(toml_dir.join("03_bad.toml"), "not valid toml {{{").unwrap();
    let runner = HookRunner::load_from_paths(ws, Some(&user_dir.join("hooks.json")));
    let hooks = runner.hooks();
    assert_eq!(hooks.len(), 4);
    assert_eq!(hooks[0].event, HookEvent::SessionStart);
    assert_eq!(hooks[0].command, "echo user");
    assert_eq!(hooks[1].event, HookEvent::Stop);
    assert_eq!(hooks[1].command, "echo workspace");
    assert_eq!(hooks[2].event, HookEvent::PreToolUse);
    assert_eq!(hooks[2].command, "echo first");
    assert_eq!(hooks[3].event, HookEvent::PostToolUse);
    assert_eq!(hooks[3].command, "echo second");
    let empty = TempDir::new().unwrap();
    assert!(HookRunner::load_from_paths(empty.path(), None).is_empty());
}

#[test]
fn test_hook_matcher_regex_and_glob() {
    let m = HookMatcher {
        tool: Some("write_file|edit_file".to_string()),
        path: None,
    };
    assert!(m.matches(Some("write_file"), None));
    assert!(m.matches(Some("edit_file"), None));
    assert!(!m.matches(Some("read_file"), None));
    let m = HookMatcher {
        tool: Some("regex:^bash$".to_string()),
        path: None,
    };
    assert!(m.matches(Some("bash"), None));
    assert!(!m.matches(Some("bash_script"), None));
    let m = HookMatcher {
        tool: Some("*_file".to_string()),
        path: None,
    };
    assert!(m.matches(Some("write_file"), None));
    assert!(!m.matches(Some("bash"), None));
    let m = HookMatcher {
        tool: None,
        path: Some("*.rs".to_string()),
    };
    assert!(m.matches(None, Some("src/main.rs")));
    assert!(!m.matches(None, Some("src/main.ts")));
    let m = HookMatcher {
        tool: None,
        path: Some("src/**/*.rs".to_string()),
    };
    assert!(m.matches(None, Some("src/lib.rs")));
    assert!(m.matches(None, Some("src/a/b.rs")));
    assert!(!m.matches(None, Some("tests/foo.rs")));
    let m = HookMatcher {
        tool: None,
        path: Some("regex:^Cargo\\.toml$".to_string()),
    };
    assert!(m.matches(None, Some("Cargo.toml")));
    assert!(!m.matches(None, Some("src/Cargo.toml")));
    let m = HookMatcher {
        tool: Some("write_file".to_string()),
        path: Some("*.rs".to_string()),
    };
    assert!(m.matches(Some("write_file"), Some("src/main.rs")));
    assert!(!m.matches(Some("write_file"), Some("src/main.ts")));
    assert!(!m.matches(Some("read_file"), Some("src/main.rs")));
    let m = HookMatcher {
        tool: None,
        path: None,
    };
    assert!(m.matches(None, None));
}

#[tokio::test]
async fn test_hook_allow_with_stdout_feedback_and_stdin_payload() {
    let tmp = TempDir::new().unwrap();
    let runner = HookRunner::new(tmp.path(), vec![mk(HookEvent::PreToolUse, "cat", None)]);
    let payload = HookPayload {
        event: HookEvent::PreToolUse,
        workspace: tmp.path().to_string_lossy().to_string(),
        session_id: "test-session".to_string(),
        tool_name: Some("write_file".to_string()),
        tool_args: Some(serde_json::json!({"path": "test.txt"})),
        file_path: Some("test.txt".to_string()),
        tool_output: None,
        is_error: None,
    };
    let outcome = runner.run_event(&payload).await;
    match outcome {
        HookOutcome::Allow { feedback: Some(f) } => {
            assert!(f.contains("\"event\":\"PreToolUse\""));
            assert!(f.contains("\"tool_name\":\"write_file\""));
            assert!(f.contains("\"file_path\":\"test.txt\""));
            assert!(f.contains("\"session_id\":\"test-session\""));
        }
        other => panic!("Expected Allow with feedback, got {:?}", other),
    }
}

#[tokio::test]
async fn test_hook_pre_tool_use_exit_2_blocks_with_stderr() {
    let tmp = TempDir::new().unwrap();
    let runner = HookRunner::new(
        tmp.path(),
        vec![mk(
            HookEvent::PreToolUse,
            "sh -c 'echo forbidden path >&2; exit 2'",
            None,
        )],
    );
    let payload = HookPayload {
        event: HookEvent::PreToolUse,
        workspace: tmp.path().to_string_lossy().to_string(),
        session_id: "test".to_string(),
        tool_name: Some("write_file".to_string()),
        tool_args: Some(serde_json::json!({})),
        file_path: Some("blocked.txt".to_string()),
        tool_output: None,
        is_error: None,
    };
    let outcome = runner.run_event(&payload).await;
    match outcome {
        HookOutcome::Block { reason } => assert_eq!(reason, "forbidden path"),
        other => panic!("Expected Block, got {:?}", other),
    }
    let runner2 = HookRunner::new(
        tmp.path(),
        vec![mk(HookEvent::PreToolUse, "sh -c 'exit 1'", None)],
    );
    let outcome2 = runner2.run_event(&payload).await;
    match outcome2 {
        HookOutcome::Allow { feedback: None } => {}
        other => panic!("Expected Allow with no feedback, got {:?}", other),
    }
}

#[tokio::test]
async fn test_hook_timeout_enforced() {
    let tmp = TempDir::new().unwrap();
    let hook = HookDefinition {
        name: None,
        event: HookEvent::PreToolUse,
        command: "sleep 5".to_string(),
        args: vec![],
        matcher: None,
        timeout_ms: 100,
        enabled: true,
    };
    let runner = HookRunner::new(tmp.path(), vec![hook]);
    let payload = HookPayload {
        event: HookEvent::PreToolUse,
        workspace: tmp.path().to_string_lossy().to_string(),
        session_id: "test".to_string(),
        tool_name: Some("bash".to_string()),
        tool_args: Some(serde_json::json!({})),
        file_path: None,
        tool_output: None,
        is_error: None,
    };
    let start = std::time::Instant::now();
    let outcome = runner.run_event(&payload).await;
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "Hook should have timed out"
    );
    match outcome {
        HookOutcome::Allow { feedback: None } => {}
        other => panic!(
            "Expected Allow with no feedback on timeout, got {:?}",
            other
        ),
    }
}

#[test]
fn test_hook_strips_secret_env_vars() {
    let tmp = TempDir::new().unwrap();
    let mut cmd = tokio::process::Command::new("env");
    crate::hooks::HookRunner::apply_hook_env_policy(&mut cmd, tmp.path());
    let envs = cmd.as_std().get_envs().collect::<Vec<_>>();
    for secret in crate::sandbox::SENSITIVE_ENV_VARS {
        let found = envs
            .iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new(secret) && v.is_none());
        assert!(found, "Sensitive env var {} should be stripped", secret);
    }
}

#[tokio::test]
async fn test_agent_lifecycle_hooks_session_start_pre_block_post_feedback_and_stop() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    fs::write(ws.join("allowed.txt"), "allowed content").unwrap();
    let hooks = vec![
        mk(HookEvent::SessionStart, "echo session_ctx_injected", None),
        mk(
            HookEvent::PreToolUse,
            "sh -c 'echo cannot write blocked.txt >&2; exit 2'",
            Some(HookMatcher {
                tool: Some("write_file".to_string()),
                path: Some("blocked.txt".to_string()),
            }),
        ),
        mk(
            HookEvent::PostToolUse,
            "echo post_read_ok",
            Some(HookMatcher {
                tool: Some("read_file".to_string()),
                path: None,
            }),
        ),
        mk(
            HookEvent::Stop,
            &format!("touch {}", ws.join("stop_ran.txt").to_string_lossy()),
            None,
        ),
    ];
    let runner = Arc::new(HookRunner::new(ws, hooks));
    let backend = Arc::new(ScriptedBackend {
        responses: vec![
            ChatMessage::assistant_with_tools(
                "".to_string(),
                vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    arguments: serde_json::json!({"path": "allowed.txt"}).to_string(),
                }],
            ),
            ChatMessage::assistant_with_tools(
                "".to_string(),
                vec![ToolCall {
                    id: "call_2".to_string(),
                    name: "write_file".to_string(),
                    arguments: serde_json::json!({"path": "blocked.txt", "content": "x"})
                        .to_string(),
                }],
            ),
            ChatMessage::assistant("done"),
        ],
        count: AtomicUsize::new(0),
    });
    let config = AgentConfig {
        model: "test-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        hook_runner: Some(runner),
        ..Default::default()
    };
    let registry = ToolRegistry::with_default_coding_tools();
    let tool_ctx = ToolContext::new(ws);
    let mut agent = Agent::new(config, backend, registry, tool_ctx);
    let outcome = agent.run_turn("test prompt").await.unwrap();
    let sys_msg = agent.history().first().unwrap();
    assert!(sys_msg.content.contains("session_ctx_injected"));
    assert!(!ws.join("blocked.txt").exists());
    let history = agent.history();
    let write_result = history
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.name.as_deref() == Some("write_file"))
        .unwrap();
    assert!(write_result.content.contains("blocked by PreToolUse hook"));
    assert!(write_result.content.contains("cannot write blocked.txt"));
    let read_result = history
        .iter()
        .find(|m| m.role == MessageRole::Tool && m.name.as_deref() == Some("read_file"))
        .unwrap();
    assert!(read_result.content.contains("post_read_ok"));
    assert!(read_result.content.contains("allowed content"));
    assert_eq!(outcome.tool_calls_executed, 1);
    assert!(ws.join("stop_ran.txt").exists());
}

#[tokio::test]
async fn test_hooks_slash_command() {
    let parsed = ReplCommand::parse("/hooks");
    assert!(matches!(parsed, Some(Ok(ReplCommand::Hooks))));
    let tmp = TempDir::new().unwrap();
    let backend = Arc::new(ScriptedBackend {
        responses: vec![],
        count: AtomicUsize::new(0),
    });
    let config = AgentConfig {
        model: "test-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let registry = ToolRegistry::new();
    let tool_ctx = ToolContext::new(tmp.path());
    let mut agent = Agent::new(config, backend, registry, tool_ctx);
    let (output, _) = execute_repl_command(&mut agent, ReplCommand::Hooks, "none").await;
    assert_eq!(output, "No lifecycle hooks configured.");
    let runner = Arc::new(HookRunner::new(
        tmp.path(),
        vec![mk(HookEvent::PreToolUse, "echo test", None)],
    ));
    let config2 = AgentConfig {
        model: "test-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        hook_runner: Some(runner),
        ..Default::default()
    };
    let backend2 = Arc::new(ScriptedBackend {
        responses: vec![],
        count: AtomicUsize::new(0),
    });
    let registry2 = ToolRegistry::new();
    let tool_ctx2 = ToolContext::new(tmp.path());
    let mut agent2 = Agent::new(config2, backend2, registry2, tool_ctx2);
    let (output2, _) = execute_repl_command(&mut agent2, ReplCommand::Hooks, "none").await;
    assert!(output2.contains("Loaded lifecycle hooks"));
    assert!(output2.contains("PreToolUse"));
    assert!(output2.contains("echo test"));
}
