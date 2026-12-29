//! Integration tests for ACP v2 (HYP-163): version negotiation, strict
//! JSON-RPC rules, `_meta` patch semantics, non-blocking prompts with steering,
//! native baseline events, config options / modes, and `session/list` +
//! `session/resume` replay.

use crate::acp::*;
use crate::agent::{
    Agent, AgentConfig, AgentEvent, AgentPhase, ApprovalMode, ChatBackend, ChatStream,
};
use crate::session::SessionStore;
use crate::tool::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use hyperinfer_core::{ChatChunk, ChatMessage, ChatRequest, ChatResponse, HyperInferError, Usage};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct ChannelInbound {
    rx: tokio::sync::mpsc::Receiver<String>,
}

#[async_trait]
impl AcpInbound for ChannelInbound {
    async fn recv(&mut self) -> Option<String> {
        self.rx.recv().await
    }
}

struct MockBackend {
    delay_ms: u64,
    calls: AtomicUsize,
    requests: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
}

#[async_trait]
impl ChatBackend for MockBackend {
    async fn chat(&self, _k: &str, _r: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _k: &str,
        request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages.clone());
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        Ok(Box::pin(futures::stream::iter(vec![Ok(ChatChunk {
            id: "c1".into(),
            model: "mock".into(),
            delta: "done".into(),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: Some(Usage {
                input_tokens: 12,
                output_tokens: 5,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            }),
        })])))
    }
}

struct Harness {
    in_tx: tokio::sync::mpsc::Sender<String>,
    out_rx: tokio::sync::mpsc::Receiver<String>,
    store: Arc<SessionStore>,
    workspace: tempfile::TempDir,
    backend: Arc<MockBackend>,
}

async fn start(delay_ms: u64, require_initialize: bool, models: Vec<String>) -> Harness {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let backend = Arc::new(MockBackend {
        delay_ms,
        calls: AtomicUsize::new(0),
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let store = Arc::new(SessionStore::in_memory().unwrap());
    let (fr, fb) = (root.clone(), backend.clone());
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        Agent::new(
            AgentConfig {
                model: "mock".into(),
                api_key_id: "k".into(),
                max_steps: 5,
                approval_mode: ApprovalMode::AutoApprove,
                ..Default::default()
            },
            fb.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(fr.clone()),
        )
    });
    let mut dispatcher = AcpDispatcher::new(factory, Some(store.clone()), root.clone())
        .with_require_initialize(require_initialize);
    if !models.is_empty() {
        dispatcher = dispatcher.with_available_models(models);
    }
    let dispatcher = Arc::new(dispatcher);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(32);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });
    Harness {
        in_tx,
        out_rx,
        store,
        workspace,
        backend,
    }
}

impl Harness {
    fn root(&self) -> PathBuf {
        self.workspace.path().to_path_buf()
    }

    async fn send(&self, msg: Value) {
        self.in_tx.send(msg.to_string()).await.unwrap();
    }

    async fn send_raw(&self, raw: &str) {
        self.in_tx.send(raw.to_string()).await.unwrap();
    }

    async fn reply(&mut self) -> Value {
        let raw = tokio::time::timeout(Duration::from_secs(10), self.out_rx.recv())
            .await
            .expect("no reply within 10s")
            .expect("outbound closed");
        serde_json::from_str(&raw).expect("JSON reply")
    }

    async fn collect(&mut self) -> (Vec<Value>, Value) {
        let mut notes = Vec::new();
        loop {
            let msg = self.reply().await;
            if msg.get("result").is_some() || msg.get("error").is_some() {
                return (notes, msg);
            }
            notes.push(msg);
        }
    }

    async fn next_response(&mut self) -> Value {
        self.collect().await.1
    }

    async fn initialize(&mut self, version: Value) -> Value {
        self.send(request(
            json!(1),
            "initialize",
            json!({"protocolVersion": version}),
        ))
        .await;
        self.next_response().await
    }
}

fn persisted(id: &str, workspace: &str) -> crate::session::PersistedSession {
    crate::session::PersistedSession {
        id: id.to_string(),
        title: "v2 persisted".to_string(),
        model: "mock".to_string(),
        workspace: workspace.to_string(),
        status: crate::session::SessionStatus::Active,
        pending_approval: None,
        ui_state_json: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    }
}

fn step(
    session_id: &str,
    index: usize,
    messages: Vec<ChatMessage>,
) -> crate::session::SessionStepRecord {
    crate::session::SessionStepRecord {
        session_id: session_id.to_string(),
        step_index: index,
        messages,
        tool_results: Vec::new(),
        token_usage: None,
        pending_approval: None,
        git_snapshot_ref: None,
        created_at: chrono::Utc::now(),
    }
}

// --- ACP v2 tests appended below ---

#[tokio::test]
async fn test_v2_initialize_negotiation_and_v1_fallback() {
    let mut h = start(0, false, vec![]).await;
    let v2 = h.initialize(json!(2)).await;
    assert_eq!(v2["result"]["protocolVersion"], 2);
    assert_eq!(v2["result"]["agentInfo"]["name"], "hypercode");
    let caps = &v2["result"]["agentCapabilities"]["sessionCapabilities"];
    assert!(caps.get("list").is_some(), "v2 caps: {v2}");
    assert!(caps.get("resume").is_some(), "v2 caps: {v2}");

    let v1 = h.initialize(json!(1)).await;
    assert_eq!(v1["result"]["protocolVersion"], 1);
    assert!(
        v1["result"]["agentCapabilities"]
            .get("sessionCapabilities")
            .is_none(),
        "v1 must not advertise sessionCapabilities: {v1}"
    );

    let zero = h.initialize(json!(0)).await;
    assert_eq!(zero["error"]["code"], -32022);
    assert_eq!(zero["error"]["data"]["supportedVersions"], json!([1, 2]));

    let bad = h.initialize(json!("invalid")).await;
    assert_eq!(bad["error"]["code"], -32022);
    assert_eq!(bad["error"]["data"]["supportedVersions"], json!([1, 2]));
}

#[tokio::test]
async fn test_v2_strict_json_rpc_rules() {
    let mut h = start(0, true, vec![]).await;
    h.send(request(
        json!(1),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let pre = h.next_response().await;
    assert_eq!(pre["error"]["code"], -32600, "pre-init: {pre}");

    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    h.send_raw(r#"[{"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}]"#)
        .await;
    let batch = h.next_response().await;
    assert_eq!(batch["error"]["code"], -32600, "batch: {batch}");
    assert_eq!(batch["id"], Value::Null);

    h.send(request(
        Value::Null,
        "initialize",
        json!({"protocolVersion": 2}),
    ))
    .await;
    let null_id = h.next_response().await;
    assert_eq!(null_id["error"]["code"], -32600, "null id: {null_id}");

    h.send(request(json!(3), "does/not/exist", json!({}))).await;
    let unknown = h.next_response().await;
    assert_eq!(
        unknown["error"]["code"], -32601,
        "unknown method: {unknown}"
    );

    h.send(request(
        json!(4),
        "session/prompt",
        json!({"sessionId": "no-such-session", "prompt": [{"type": "text", "text": "hi"}]}),
    ))
    .await;
    let no_session = h.next_response().await;
    assert_eq!(
        no_session["error"]["code"], -32002,
        "unknown session: {no_session}"
    );
}

#[tokio::test]
async fn test_v2_meta_patch_semantics() {
    let mut h = start(0, false, vec![]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    h.send(request(
        json!(2),
        "session/new",
        json!({
            "cwd": h.root().to_string_lossy(),
            "_meta": {"a": 1, "b": "two"}
        }),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    h.send(request(
        json!(3),
        "session/set_config_option",
        json!({
            "sessionId": session_id,
            "configId": "model",
            "value": "gpt-4o",
            "_meta": {"b": null, "c": true}
        }),
    ))
    .await;
    let (_notes, updated) = h.collect().await;
    assert!(
        updated.get("result").is_some(),
        "set_config_option: {updated}"
    );

    h.send(request(json!(4), "session/list", json!({}))).await;
    let listed = h.next_response().await;
    let entry = listed["result"]["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .find(|s| s["sessionId"] == session_id)
        .expect("created session in list");
    assert_eq!(
        entry["_meta"],
        json!({"a": 1, "c": true}),
        "patched _meta: {entry}"
    );
}

#[tokio::test]
async fn test_v2_non_blocking_session_prompt_and_steering() {
    let mut h = start(150, false, vec![]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    h.send(request(
        json!(10),
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "first"}]}),
    ))
    .await;
    let (notes1, first) = h.collect().await;
    let first_id = first["result"]["messageId"]
        .as_str()
        .expect("first messageId")
        .to_string();
    assert!(first_id.starts_with("msg_"), "first messageId: {first_id}");
    assert!(
        notes1
            .iter()
            .any(|n| n["params"]["update"]["sessionUpdate"] == "state_update"
                && n["params"]["update"]["state"] == "running"),
        "expected running state_update before first response: {notes1:?}"
    );

    // Still running (150ms backend delay): a second prompt steers, not busy.
    h.send(request(
        json!(11),
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "second"}]}),
    ))
    .await;
    let (notes2, second) = h.collect().await;
    assert!(
        second.get("error").is_none(),
        "second prompt must not be busy: {second}"
    );
    let second_id = second["result"]["messageId"]
        .as_str()
        .expect("second messageId")
        .to_string();
    assert!(
        second_id.starts_with("msg_"),
        "second messageId: {second_id}"
    );
    assert!(
        notes2
            .iter()
            .any(|n| n["params"]["update"]["sessionUpdate"] == "user_message_chunk"),
        "expected steering user_message_chunk: {notes2:?}"
    );

    // Drain until the terminal idle state_update arrives.
    let mut saw_usage = false;
    let mut saw_idle = false;
    for _ in 0..50 {
        if saw_usage && saw_idle {
            break;
        }
        let msg = h.reply().await;
        if let Some(update) = msg.get("params").and_then(|p| p.get("update")) {
            match update["sessionUpdate"].as_str() {
                Some("usage_update") => {
                    assert!(
                        update["used"].as_u64().unwrap_or(0) > 0,
                        "usage_update.used: {msg}"
                    );
                    assert!(
                        update["size"].as_u64().unwrap_or(0) > 0,
                        "usage_update.size: {msg}"
                    );
                    saw_usage = true;
                }
                Some("state_update") if update["state"] == "idle" => {
                    assert_eq!(update["stopReason"], "end_turn", "terminal state: {msg}");
                    assert!(
                        update["usage"]["totalTokens"].as_u64().unwrap_or(0) > 0,
                        "state_update.usage.totalTokens required by ACP v2: {msg}"
                    );
                    saw_idle = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_usage, "terminal usage_update was not emitted");
    assert!(saw_idle, "terminal idle state_update was not emitted");
    assert!(
        h.backend.calls.load(Ordering::SeqCst) >= 2,
        "both prompts must be processed, calls={}",
        h.backend.calls.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn test_v2_native_baseline_events_and_no_hypercode_extension() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let sink = AcpEventSink::new_versioned(
        AcpOutbound::new(tx),
        "s1".into(),
        true,
        ACP_PROTOCOL_VERSION_V2,
    );
    let events = vec![
        AgentEvent::SubagentStarted {
            id: "sa-1".into(),
            role: "researcher".into(),
            profile: crate::tools::subagent::SubagentProfile::Explore,
            model: "mock".into(),
            isolation: "none".into(),
        },
        AgentEvent::SubagentCompleted {
            id: "sa-1".into(),
            role: "researcher".into(),
            profile: crate::tools::subagent::SubagentProfile::Explore,
            model: "mock".into(),
            steps_taken: 2,
            usage: Usage {
                input_tokens: 3,
                output_tokens: 4,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            },
            is_error: false,
            worktree_branch: None,
        },
        AgentEvent::ContextCompacted {
            tokens_before: 100,
            tokens_after: 40,
        },
        AgentEvent::VerificationGatesCompleted {
            results: vec![crate::gates::GateResult {
                name: "fmt".into(),
                command: "cargo fmt --check".into(),
                passed: true,
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
                timed_out: false,
            }],
            all_passed: true,
        },
        AgentEvent::PhaseChanged {
            phase: AgentPhase::Thinking,
            detail: None,
        },
        AgentEvent::SteerApplied {
            text: "focus".into(),
        },
        AgentEvent::CostLimitExceeded {
            current_cost_usd: 1.5,
            max_cost_usd: 1.0,
        },
    ];
    for event in &events {
        crate::agent::EventSink::on_event(&sink, event);
    }
    let mut kinds = Vec::new();
    while let Ok(raw) = rx.try_recv() {
        let msg: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            msg["method"], "session/update",
            "v2 must use native updates: {msg}"
        );
        assert_ne!(msg["method"], "_hypercode/update");
        assert_eq!(msg["params"]["sessionId"], "s1");
        kinds.push(
            msg["params"]["update"]["sessionUpdate"]
                .as_str()
                .expect("sessionUpdate kind")
                .to_string(),
        );
    }
    assert_eq!(
        kinds,
        vec![
            "subagent_update",
            "subagent_update",
            "compaction",
            "plan",
            "session_notice",
            "session_notice",
            "session_notice",
        ]
    );
}

#[tokio::test]
async fn test_v2_session_new_config_options_modes_and_available_commands() {
    let mut h = start(0, false, vec!["mock".into(), "gpt-4o".into()]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (notes, created) = h.collect().await;
    assert!(
        created["result"]["sessionId"].as_str().is_some(),
        "session/new: {created}"
    );
    let options = created["result"]["configOptions"]
        .as_array()
        .expect("configOptions array");
    assert!(
        options.iter().any(|o| o["id"] == "model"),
        "model option: {options:?}"
    );
    assert!(
        options.iter().any(|o| o["id"] == "mode"),
        "mode option: {options:?}"
    );
    let modes = &created["result"]["modes"];
    assert!(modes.get("currentModeId").is_some(), "modes: {modes}");
    assert!(modes["availableModes"].is_array(), "modes: {modes}");

    let commands_note = notes
        .iter()
        .find(|n| n["params"]["update"]["sessionUpdate"] == "available_commands_update")
        .expect("available_commands_update notification");
    let commands = commands_note["params"]["update"]["availableCommands"]
        .as_array()
        .expect("availableCommands array");
    assert!(!commands.is_empty(), "expected slash commands");
    assert!(
        commands
            .iter()
            .all(|c| !c["name"].as_str().unwrap_or("").starts_with('/')),
        "command names must not start with '/': {commands:?}"
    );
}

#[tokio::test]
async fn test_v2_set_config_option_model_and_mode() {
    let mut h = start(0, false, vec!["mock".into(), "gpt-4o".into()]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    h.send(request(
        json!(3),
        "session/set_config_option",
        json!({"sessionId": session_id, "configId": "model", "value": "gpt-4o"}),
    ))
    .await;
    let (notes, model_reply) = h.collect().await;
    assert!(
        model_reply.get("result").is_some(),
        "model update: {model_reply}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n["params"]["update"]["sessionUpdate"] == "config_option_update"),
        "expected config_option_update: {notes:?}"
    );
    let model_option = model_reply["result"]["configOptions"]
        .as_array()
        .expect("configOptions")
        .iter()
        .find(|o| o["id"] == "model")
        .expect("model option");
    assert_eq!(model_option["currentValue"], "gpt-4o");

    h.send(request(
        json!(4),
        "session/set_config_option",
        json!({"sessionId": session_id, "configId": "mode", "value": "plan"}),
    ))
    .await;
    let (_notes, mode_reply) = h.collect().await;
    assert!(
        mode_reply.get("result").is_some(),
        "mode update: {mode_reply}"
    );
    assert_eq!(mode_reply["result"]["modes"]["currentModeId"], "plan");

    // Resuming the session must restore the persisted model and approval mode.
    h.send(request(
        json!(41),
        "session/resume",
        json!({"sessionId": session_id}),
    ))
    .await;
    let (_notes, resumed) = h.collect().await;
    assert_eq!(resumed["result"]["modes"]["currentModeId"], "plan");
    let resumed_model = resumed["result"]["configOptions"]
        .as_array()
        .expect("configOptions")
        .iter()
        .find(|o| o["id"] == "model")
        .expect("model option");
    assert_eq!(resumed_model["currentValue"], "gpt-4o");

    h.send(request(
        json!(5),
        "session/set_config_option",
        json!({"sessionId": session_id, "configId": "bogus", "value": "x"}),
    ))
    .await;
    let bad_id = h.next_response().await;
    assert_eq!(
        bad_id["error"]["code"], -32602,
        "invalid configId: {bad_id}"
    );

    h.send(request(
        json!(6),
        "session/set_config_option",
        json!({"sessionId": session_id, "configId": "mode", "value": "no-such-mode"}),
    ))
    .await;
    let bad_mode = h.next_response().await;
    assert_eq!(
        bad_mode["error"]["code"], -32602,
        "invalid mode: {bad_mode}"
    );
}

#[tokio::test]
async fn test_v2_session_list_and_resume_with_replay_complete() {
    let mut h = start(0, false, vec![]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    let workspace = h.root().to_string_lossy().to_string();
    h.store
        .upsert_session(&persisted("v2-resume", &workspace))
        .unwrap();
    h.store
        .append_step(&step(
            "v2-resume",
            0,
            vec![
                ChatMessage::user("hello there"),
                ChatMessage::assistant("hi back"),
            ],
        ))
        .unwrap();

    h.send(request(json!(2), "session/list", json!({}))).await;
    let listed = h.next_response().await;
    assert!(
        listed["result"]["sessions"]
            .as_array()
            .expect("sessions array")
            .iter()
            .any(|s| s["sessionId"] == "v2-resume"),
        "persisted session must be listed: {listed}"
    );

    // Resume without cwd: replay_complete must precede the response.
    h.send(request(
        json!(3),
        "session/resume",
        json!({"sessionId": "v2-resume"}),
    ))
    .await;
    let mut replay_complete_before_response = false;
    let mut saw_user_replay = false;
    let resumed = loop {
        let msg = h.reply().await;
        if msg.get("result").is_some() || msg.get("error").is_some() {
            break msg;
        }
        if msg["params"]["update"]["sessionUpdate"] == "replay_complete" {
            replay_complete_before_response = true;
        }
        if msg["params"]["update"]["sessionUpdate"] == "user_message_chunk" {
            saw_user_replay = true;
        }
    };
    assert!(saw_user_replay, "resume must replay the user message");
    assert!(
        replay_complete_before_response,
        "replay_complete must arrive before the response: {resumed}"
    );
    assert!(resumed.get("result").is_some(), "resume: {resumed}");
    assert!(
        resumed["result"].get("configOptions").is_some(),
        "resume: {resumed}"
    );
    assert!(
        resumed["result"].get("modes").is_some(),
        "resume: {resumed}"
    );

    // replayFrom: 1 skips the first replayed message but still completes.
    h.send(request(
        json!(4),
        "session/resume",
        json!({"sessionId": "v2-resume", "replayFrom": 1}),
    ))
    .await;
    let mut saw_complete = false;
    let mut saw_user = false;
    let resumed2 = loop {
        let msg = h.reply().await;
        if msg.get("result").is_some() || msg.get("error").is_some() {
            break msg;
        }
        if msg["params"]["update"]["sessionUpdate"] == "replay_complete" {
            saw_complete = true;
        }
        if msg["params"]["update"]["sessionUpdate"] == "user_message_chunk" {
            saw_user = true;
        }
    };
    assert!(saw_complete, "replayFrom resume must emit replay_complete");
    assert!(!saw_user, "replayFrom: 1 must skip the first message");
    assert!(
        resumed2.get("result").is_some(),
        "replayFrom resume: {resumed2}"
    );
}

#[tokio::test]
async fn test_v2_model_options_include_provider_labels_and_descriptions() {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let backend = Arc::new(MockBackend {
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let (fr, fb) = (root.clone(), backend.clone());
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        Agent::new(
            AgentConfig {
                model: "qwen3.8-next-flash".into(),
                api_key_id: "k".into(),
                max_steps: 5,
                approval_mode: ApprovalMode::AutoApprove,
                ..Default::default()
            },
            fb.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(fr.clone()),
        )
    });
    let dispatcher = Arc::new(
        AcpDispatcher::new(factory, None, root.clone()).with_model_options(vec![
            AcpModelOption {
                value: "qwen3.8-next-flash".into(),
                name: "qwen3.8-next-flash (llamacpp)".into(),
                description: Some("llamacpp".into()),
            },
            AcpModelOption {
                value: "opencode-go/glm-5.3".into(),
                name: "glm-5.3 (opencode-go)".into(),
                description: Some("opencode-go".into()),
            },
        ]),
    );
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });
    let mut h = Harness {
        in_tx,
        out_rx,
        store: Arc::new(SessionStore::in_memory().unwrap()),
        workspace,
        backend,
    };

    let init = h.initialize(json!(2)).await;
    assert_eq!(
        init["result"]["availableModels"],
        json!(["qwen3.8-next-flash", "opencode-go/glm-5.3"])
    );

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let model_opt = created["result"]["configOptions"]
        .as_array()
        .expect("configOptions")
        .iter()
        .find(|o| o["id"] == "model")
        .expect("model option");
    assert_eq!(
        model_opt["options"],
        json!([
            {
                "value": "qwen3.8-next-flash",
                "name": "qwen3.8-next-flash (llamacpp)",
                "description": "llamacpp"
            },
            {
                "value": "opencode-go/glm-5.3",
                "name": "glm-5.3 (opencode-go)",
                "description": "opencode-go"
            }
        ])
    );
}

#[tokio::test]
async fn test_v2_session_close_cancels_and_removes_session() {
    let mut h = start(150, false, vec![]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);
    assert!(init["result"]["agentCapabilities"]["sessionCapabilities"]
        .get("close")
        .is_some());

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    h.send(request(
        json!(3),
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "work"}]}),
    ))
    .await;
    let (_notes, prompted) = h.collect().await;
    assert!(prompted["result"]["messageId"].is_string());

    h.send(request(
        json!(4),
        "session/close",
        json!({"sessionId": session_id}),
    ))
    .await;
    let closed = h.next_response().await;
    assert_eq!(closed["result"], json!({}), "session/close: {closed}");

    // Subsequent prompt on the closed session returns SESSION_NOT_FOUND (-32002).
    h.send(request(
        json!(5),
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "after close"}]}),
    ))
    .await;
    let after = h.next_response().await;
    assert_eq!(after["error"]["code"], errors::SESSION_NOT_FOUND);
}

#[tokio::test]
async fn test_session_close_detaches_attached_session() {
    struct DummyRunner;
    #[async_trait]
    impl AttachedTurn for DummyRunner {
        async fn run_turn_with_io(
            &self,
            _prompt: String,
            _token: tokio_util::sync::CancellationToken,
            _sink: Arc<dyn crate::agent::EventSink>,
            _handler: Arc<dyn crate::agent::ApprovalHandler>,
        ) -> Result<crate::agent::TurnOutcome, crate::agent::AgentError> {
            Ok(crate::agent::TurnOutcome {
                final_response: "ok".into(),
                steps_taken: 1,
                tool_calls_executed: 0,
                total_usage: Usage::default(),
                gate_results: Vec::new(),
            })
        }
    }
    struct DummySource {
        session: AttachedSession,
    }
    #[async_trait]
    impl SessionSource for DummySource {
        async fn resolve(&self, id: &str) -> Option<AttachedSession> {
            (id == "shared-1").then(|| self.session.clone())
        }
        async fn create(
            &self,
            _cwd: &std::path::Path,
        ) -> Result<(String, AttachedSession), String> {
            Ok(("shared-1".into(), self.session.clone()))
        }
        async fn load(&self, id: &str, _cwd: &std::path::Path) -> Result<AttachedSession, String> {
            self.resolve(id).await.ok_or_else(|| "not found".into())
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let shared_turn = Arc::new(TurnHandle::new());
    // Simulate a turn owned by ANOTHER connection on the same shared session.
    let other_conn_token = shared_turn.begin().expect("begin other turn");
    let source = Arc::new(DummySource {
        session: AttachedSession {
            turn: shared_turn.clone(),
            runner: Arc::new(DummyRunner),
        },
    });
    let dispatcher = Arc::new(AcpDispatcher::from_source(source, root.clone()));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });

    in_tx
        .send(request(json!(1), "session/close", json!({"sessionId": "shared-1"})).to_string())
        .await
        .unwrap();
    let close_reply: Value = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();
    assert_eq!(close_reply["result"], json!({}));
    assert!(
        !other_conn_token.is_cancelled(),
        "closing from a second connection must not cancel another connection's turn"
    );

    // Sending session/cancel after close on this detached connection must also
    // not cancel another connection's turn.
    in_tx
        .send(notification("session/cancel", json!({"sessionId": "shared-1"})).to_string())
        .await
        .unwrap();

    // Subsequent prompt on the closed shared session is rejected on this connection.
    in_tx
        .send(
            request(
                json!(2),
                "session/prompt",
                json!({"sessionId": "shared-1", "prompt": [{"type": "text", "text": "hi"}]}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let prompt_reply: Value = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();
    assert_eq!(prompt_reply["error"]["code"], errors::INVALID_PARAMS);
    assert!(
        !other_conn_token.is_cancelled(),
        "session/cancel after close must not cancel another connection's turn"
    );
    shared_turn.end();
}

#[tokio::test]
async fn test_v2_slash_commands_execute_without_calling_llm() {
    let mut h = start(0, false, vec!["mock".into(), "gpt-4o".into()]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);
    assert_eq!(
        init["result"]["agentCapabilities"]["mcpCapabilities"],
        json!({"http": true, "sse": false})
    );

    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    let mut req_id = 10;
    for (cmd, expected_substr, expect_cfg_update) in [
        ("/help", "Available slash commands", false),
        ("/status", "Model: mock", false),
        ("/mcp", "MCP", false),
        ("/skills", "", false),
        ("/model gpt-4o", "gpt-4o", true),
        ("/mode plan", "PLAN", true),
        ("/clear", "cleared", false),
    ] {
        req_id += 1;
        h.send(request(
            json!(req_id),
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": cmd}]}),
        ))
        .await;
        let (_pre, resp) = h.collect().await;
        assert!(resp["result"]["messageId"].is_string(), "{cmd}: {resp}");

        let mut chunks = String::new();
        let mut saw_cfg_update = false;
        let mut saw_idle = false;
        for _ in 0..30 {
            let msg = h.reply().await;
            let Some(update) = msg.get("params").and_then(|p| p.get("update")) else {
                continue;
            };
            match update["sessionUpdate"].as_str() {
                Some("agent_message_chunk") => {
                    if let Some(t) = update["content"]["text"].as_str() {
                        chunks.push_str(t);
                    }
                }
                Some("config_option_update") => saw_cfg_update = true,
                Some("state_update") if update["state"] == "idle" => {
                    assert_eq!(update["stopReason"], "end_turn", "{cmd}: {msg}");
                    assert!(
                        update["usage"].get("totalTokens").is_some(),
                        "{cmd} must include usage.totalTokens: {msg}"
                    );
                    saw_idle = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_idle, "{cmd} never emitted idle state_update");
        assert!(!chunks.is_empty(), "{cmd} produced empty output");
        if !expected_substr.is_empty() {
            assert!(
                chunks.contains(expected_substr),
                "{cmd} output '{chunks}' did not contain '{expected_substr}'"
            );
        }
        if expect_cfg_update {
            assert!(saw_cfg_update, "{cmd} should emit config_option_update");
        }
    }

    assert_eq!(
        h.backend.calls.load(Ordering::SeqCst),
        0,
        "built-in slash commands must not call the LLM backend"
    );
}

#[tokio::test]
async fn test_v2_skill_slash_expansion_and_symlink_safety() {
    let mut h = start(0, false, vec![]).await;
    let skills_dir = h.root().join(".hypercode/skills");
    std::fs::create_dir_all(&skills_dir).unwrap();
    std::fs::write(
        skills_dir.join("review-pr.md"),
        "---\nname: review-pr\ndescription: Review a PR\n---\n\nCheck security and tests carefully.",
    )
    .unwrap();

    #[cfg(unix)]
    {
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            outside.path(),
            "---\nname: secret-leak\n---\nTOP_SECRET_BODY",
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), skills_dir.join("secret-leak.md")).unwrap();
        assert!(
            crate::conventions::load_skill(&h.root(), "secret-leak").is_none(),
            "symlinked flat skill file must be rejected"
        );
    }

    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);
    h.send(request(
        json!(2),
        "session/new",
        json!({"cwd": h.root().to_string_lossy()}),
    ))
    .await;
    let (_notes, created) = h.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    h.send(request(
        json!(3),
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "/review-pr focus on auth"}]}),
    ))
    .await;
    let (_pre, resp) = h.collect().await;
    assert!(resp["result"]["messageId"].is_string());

    for _ in 0..30 {
        let msg = h.reply().await;
        if msg["params"]["update"]["sessionUpdate"] == "state_update"
            && msg["params"]["update"]["state"] == "idle"
        {
            break;
        }
    }

    assert_eq!(h.backend.calls.load(Ordering::SeqCst), 1);
    let reqs = h.backend.requests.lock().unwrap();
    let user_text = reqs[0]
        .iter()
        .find(|m| m.role == hyperinfer_core::MessageRole::User)
        .map(|m| m.content.as_str())
        .unwrap_or("");
    assert!(
        user_text.contains("Check security and tests carefully."),
        "expanded skill body missing: {user_text}"
    );
    assert!(
        user_text.contains("focus on auth"),
        "skill args missing: {user_text}"
    );
}

#[tokio::test]
async fn test_v2_session_new_mcp_servers_validation_and_registration() {
    let mut h = start(0, false, vec![]).await;
    let init = h.initialize(json!(2)).await;
    assert_eq!(init["result"]["protocolVersion"], 2);

    // Invalid/empty server names are rejected with INVALID_PARAMS (-32602).
    for bad_name in ["", "   ", "bad__name", "bad name!"] {
        h.send(request(
            json!(10),
            "session/new",
            json!({
                "cwd": h.root().to_string_lossy(),
                "mcpServers": [{"name": bad_name, "command": "echo"}]
            }),
        ))
        .await;
        let err = h.next_response().await;
        assert_eq!(
            err["error"]["code"],
            errors::INVALID_PARAMS,
            "expected INVALID_PARAMS for name '{bad_name}': {err}"
        );
    }

    // Client-supplied stdio MCP servers are rejected by default without explicit opt-in.
    h.send(request(
        json!(15),
        "session/new",
        json!({
            "cwd": h.root().to_string_lossy(),
            "mcpServers": [
                {
                    "name": "local-stdio",
                    "command": "/nonexistent-acp-mcp-binary",
                    "args": ["--flag"],
                    "env": [{"name": "API_KEY", "value": "secret"}]
                }
            ]
        }),
    ))
    .await;
    let stdio_err = h.next_response().await;
    assert_eq!(
        stdio_err["error"]["code"],
        errors::INVALID_PARAMS,
        "stdio MCP server must be rejected without explicit opt-in: {stdio_err}"
    );

    // Client-supplied HTTP/SSE MCP servers targeting loopback/private/link-local
    // addresses or localhost are rejected to prevent SSRF.
    for blocked_url in [
        "http://127.0.0.1:1/mcp",
        "http://169.254.169.254/latest/meta-data/",
        "http://localhost:8080/mcp",
        "http://[::1]:8080/mcp",
    ] {
        h.send(request(
            json!(15),
            "session/new",
            json!({
                "cwd": h.root().to_string_lossy(),
                "mcpServers": [
                    {
                        "type": "http",
                        "name": "blocked-http",
                        "url": blocked_url
                    }
                ]
            }),
        ))
        .await;
        let blocked_err = h.next_response().await;
        assert_eq!(
            blocked_err["error"]["code"],
            errors::INVALID_PARAMS,
            "blocked URL '{blocked_url}' must be rejected: {blocked_err}"
        );
    }

    // Public HTTP client-supplied MCP servers are still accepted by default without opt-in.
    h.send(request(
        json!(16),
        "session/new",
        json!({
            "cwd": h.root().to_string_lossy(),
            "mcpServers": [
                {
                    "type": "http",
                    "name": "remote-http",
                    "url": "https://mcp.invalid/mcp",
                    "headers": {"Authorization": "Bearer tok"}
                }
            ]
        }),
    ))
    .await;
    let (_notes, http_created) = h.collect().await;
    assert!(
        http_created["result"]["sessionId"].is_string(),
        "HTTP client MCP server should be accepted by default: {http_created}"
    );
    assert!(
        !h.root().join(".hypercode/mcp.json").exists(),
        "client-supplied mcpServers must not be persisted to disk"
    );

    // With explicit opt-in, valid stdio + http descriptors register in-memory without writing mcp.json.
    let workspace_opt = tempfile::TempDir::new().unwrap();
    let root_opt = workspace_opt.path().to_path_buf();
    let backend_opt = Arc::new(MockBackend {
        delay_ms: 0,
        calls: AtomicUsize::new(0),
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let store_opt = Arc::new(SessionStore::in_memory().unwrap());
    let (fr, fb) = (root_opt.clone(), backend_opt.clone());
    let factory_opt: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        Agent::new(
            AgentConfig {
                model: "mock".into(),
                api_key_id: "k".into(),
                max_steps: 5,
                approval_mode: ApprovalMode::AutoApprove,
                ..Default::default()
            },
            fb.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(fr.clone()),
        )
    });
    let dispatcher_opt = Arc::new(
        AcpDispatcher::new(factory_opt, Some(store_opt.clone()), root_opt.clone())
            .with_allow_client_mcp_stdio(true),
    );
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(32);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher_opt
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });
    let mut h_opt = Harness {
        in_tx,
        out_rx,
        store: store_opt,
        workspace: workspace_opt,
        backend: backend_opt,
    };
    let _ = h_opt.initialize(json!(2)).await;

    h_opt
        .send(request(
            json!(20),
            "session/new",
            json!({
                "cwd": h_opt.root().to_string_lossy(),
                "mcpServers": [
                    {
                        "name": "local-stdio",
                        "command": "/nonexistent-acp-mcp-binary",
                        "args": ["--flag"],
                        "env": [{"name": "API_KEY", "value": "secret"}]
                    },
                    {
                        "type": "http",
                        "name": "remote-http",
                        "url": "https://mcp.invalid/mcp",
                        "headers": {"Authorization": "Bearer tok"}
                    }
                ]
            }),
        ))
        .await;
    let (_notes, created) = h_opt.collect().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();

    // Ephemeral registration must NOT create `.hypercode/mcp.json` on disk.
    assert!(
        !h_opt.root().join(".hypercode/mcp.json").exists(),
        "client-supplied mcpServers must not be persisted to disk"
    );

    // Verify both servers are registered on the session's McpManager via `/mcp list`.
    h_opt
        .send(request(
            json!(21),
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "/mcp list"}]}),
        ))
        .await;
    let (_pre, resp) = h_opt.collect().await;
    assert!(resp["result"]["messageId"].is_string());

    let mut chunks = String::new();
    for _ in 0..30 {
        let msg = h_opt.reply().await;
        let Some(update) = msg.get("params").and_then(|p| p.get("update")) else {
            continue;
        };
        if update["sessionUpdate"] == "agent_message_chunk" {
            if let Some(t) = update["content"]["text"].as_str() {
                chunks.push_str(t);
            }
        }
        if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
            break;
        }
    }
    assert!(
        chunks.contains("local-stdio"),
        "expected local-stdio in /mcp list: {chunks}"
    );
    assert!(
        chunks.contains("remote-http"),
        "expected remote-http in /mcp list: {chunks}"
    );
}

#[tokio::test]
async fn test_shared_source_rejects_client_mcp_servers() {
    struct DummyRunner;
    #[async_trait]
    impl AttachedTurn for DummyRunner {
        async fn run_turn_with_io(
            &self,
            _prompt: String,
            _token: tokio_util::sync::CancellationToken,
            _sink: Arc<dyn crate::agent::EventSink>,
            _handler: Arc<dyn crate::agent::ApprovalHandler>,
        ) -> Result<crate::agent::TurnOutcome, crate::agent::AgentError> {
            unreachable!()
        }
    }

    struct DummySource {
        session: AttachedSession,
    }
    #[async_trait]
    impl SessionSource for DummySource {
        async fn resolve(&self, id: &str) -> Option<AttachedSession> {
            (id == "shared-1").then(|| self.session.clone())
        }
        async fn create(
            &self,
            _cwd: &std::path::Path,
        ) -> Result<(String, AttachedSession), String> {
            Ok(("shared-1".into(), self.session.clone()))
        }
        async fn load(&self, id: &str, _cwd: &std::path::Path) -> Result<AttachedSession, String> {
            self.resolve(id).await.ok_or_else(|| "not found".into())
        }
    }

    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let source = Arc::new(DummySource {
        session: AttachedSession {
            turn: Arc::new(TurnHandle::new()),
            runner: Arc::new(DummyRunner),
        },
    });
    let dispatcher = Arc::new(AcpDispatcher::from_source(source, root.clone()));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });

    // session/new with non-empty mcpServers must be rejected on shared-source sessions.
    in_tx
        .send(
            request(
                json!(1),
                "session/new",
                json!({
                    "cwd": root.to_string_lossy(),
                    "mcpServers": [{
                        "type": "http",
                        "name": "remote-http",
                        "url": "http://127.0.0.1:1/mcp"
                    }]
                }),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let new_reply: Value = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();
    assert_eq!(new_reply["error"]["code"], errors::INVALID_PARAMS);

    // session/load with non-empty mcpServers must also be rejected on shared-source sessions.
    in_tx
        .send(
            request(
                json!(2),
                "session/load",
                json!({
                    "sessionId": "shared-1",
                    "cwd": root.to_string_lossy(),
                    "mcpServers": [{
                        "type": "http",
                        "name": "remote-http",
                        "url": "http://127.0.0.1:1/mcp"
                    }]
                }),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let load_reply: Value = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();
    assert_eq!(load_reply["error"]["code"], errors::INVALID_PARAMS);
}

#[tokio::test]
async fn test_auto_load_mcp_wiring() {
    let ws = tempfile::TempDir::new().unwrap();
    let cfg = crate::mcp::McpFileConfig {
        catalog_mode: true,
        servers: vec![
            crate::mcp::McpServerConfig {
                name: "auto-srv".to_string(),
                transport: crate::mcp::McpTransport::Stdio {
                    command: "/nonexistent-auto-load-mcp-bin".to_string(),
                    args: Vec::new(),
                    env: std::collections::HashMap::new(),
                },
                enabled: true,
                auto_load: true,
            },
            crate::mcp::McpServerConfig {
                name: "manual-srv".to_string(),
                transport: crate::mcp::McpTransport::Stdio {
                    command: "/nonexistent-manual-mcp-bin".to_string(),
                    args: Vec::new(),
                    env: std::collections::HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            },
        ],
    };
    let mcp = Arc::new(crate::mcp::McpManager::with_config(ws.path(), cfg));
    crate::cli::spawn_auto_load_mcp(mcp.clone());

    let mut auto_attempted = false;
    for _ in 0..40 {
        let views = mcp.list_servers().await;
        let auto_v = views.iter().find(|v| v.name == "auto-srv").unwrap();
        let manual_v = views.iter().find(|v| v.name == "manual-srv").unwrap();
        assert_eq!(
            manual_v.status,
            crate::mcp::McpConnectionStatus::Disconnected,
            "auto_load=false server must not be connected automatically"
        );
        if matches!(auto_v.status, crate::mcp::McpConnectionStatus::Error { .. }) {
            auto_attempted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        auto_attempted,
        "spawn_auto_load_mcp should attempt connection for enabled auto_load servers"
    );
}
