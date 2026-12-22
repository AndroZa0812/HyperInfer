//! Tests for the ACP dispatcher: JSON-RPC envelope, session lifecycle, and
//! turn dispatch over an in-memory transport.

use crate::acp::*;
use crate::agent::{Agent, AgentConfig, ApprovalMode, ChatBackend, ChatStream};
use crate::session::SessionStore;
use crate::tool::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, HyperInferError, MessageRole, ToolCall,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;

/// Inbound half over an mpsc receiver (the test client writes into it).
struct ChannelInbound {
    rx: tokio::sync::mpsc::Receiver<String>,
}

#[async_trait]
impl AcpInbound for ChannelInbound {
    async fn recv(&mut self) -> Option<String> {
        self.rx.recv().await
    }
}

/// Mock backend: one final assistant chunk after `delay_ms`.
struct MockBackend {
    delay_ms: u64,
    calls: AtomicUsize,
    requests: std::sync::Mutex<Vec<Vec<ChatMessage>>>,
}

#[async_trait]
impl ChatBackend for MockBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _key: &str,
        request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages.clone());
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        let chunk = ChatChunk {
            id: "c1".to_string(),
            model: "mock".to_string(),
            delta: "done".to_string(),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
    }
}

/// A dispatcher plus its client-side endpoints.
struct Harness {
    in_tx: tokio::sync::mpsc::Sender<String>,
    out_rx: tokio::sync::mpsc::Receiver<String>,
    store: Arc<SessionStore>,
    workspace: tempfile::TempDir,
    backend: Arc<MockBackend>,
}

async fn start(delay_ms: u64) -> Harness {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let backend = Arc::new(MockBackend {
        delay_ms,
        calls: AtomicUsize::new(0),
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let store = Arc::new(SessionStore::in_memory().unwrap());

    let factory_root = root.clone();
    let factory_backend = backend.clone();
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            factory_backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(factory_root.clone()),
        )
    });

    let dispatcher = Arc::new(AcpDispatcher::new(
        factory,
        Some(store.clone()),
        root.clone(),
    ));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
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

    async fn reply(&mut self) -> Value {
        let raw = tokio::time::timeout(Duration::from_secs(10), self.out_rx.recv())
            .await
            .expect("no reply within 10s")
            .expect("outbound closed");
        serde_json::from_str(&raw).expect("reply is JSON")
    }

    /// Skip notifications and return the next response (has "result" or "error").
    async fn next_response(&mut self) -> Value {
        loop {
            let msg = self.reply().await;
            if msg.get("result").is_some() || msg.get("error").is_some() {
                return msg;
            }
            // Otherwise it's a notification (has "method") - skip it.
        }
    }

    /// Close the client end of the connection (serve loop ends, cancels turns).
    fn close(&mut self) {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let old = std::mem::replace(&mut self.in_tx, tx);
        drop(old);
    }

    async fn new_session(&mut self) -> String {
        self.send(request(
            serde_json::json!(10),
            "session/new",
            serde_json::json!({"cwd": self.root().to_string_lossy(), "mcpServers": []}),
        ))
        .await;
        let reply = self.reply().await;
        reply["result"]["sessionId"].as_str().unwrap().to_string()
    }
}

fn persisted(id: &str) -> crate::session::PersistedSession {
    crate::session::PersistedSession {
        id: id.to_string(),
        title: "t".to_string(),
        model: "mock".to_string(),
        workspace: "/tmp".to_string(),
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

// --- Task 1: envelope & initialize ---

#[tokio::test]
async fn test_initialize_handshake() {
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(1),
        "initialize",
        serde_json::json!({"protocolVersion": 1}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["protocolVersion"], 1);
    assert_eq!(reply["result"]["agentCapabilities"]["loadSession"], true);
}

#[tokio::test]
async fn test_unknown_method_is_32601() {
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(2),
        "does/not/exist",
        serde_json::json!({}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::METHOD_NOT_FOUND);
    assert_eq!(reply["id"], 2);
}

#[tokio::test]
async fn test_malformed_json_keeps_serving() {
    let mut h = start(0).await;
    h.in_tx.send("{not json".to_string()).await.unwrap();
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::PARSE_ERROR);
    assert_eq!(reply["id"], Value::Null);

    // The dispatcher is still serving.
    h.send(request(
        serde_json::json!(3),
        "initialize",
        serde_json::json!({}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["agentCapabilities"]["loadSession"], true);
}

#[tokio::test]
async fn test_missing_method_is_error() {
    let mut h = start(0).await;
    h.send(serde_json::json!({"jsonrpc": "2.0", "id": 4})).await;
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::INVALID_REQUEST);
    assert_eq!(reply["id"], 4);
}

// --- Task 2: session lifecycle ---

#[tokio::test]
async fn test_session_new_confines_cwd() {
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(5),
        "session/new",
        serde_json::json!({"cwd": "/", "mcpServers": []}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::INVALID_PARAMS);
}

#[tokio::test]
async fn test_session_new_returns_id() {
    let mut h = start(0).await;
    let id = h.new_session().await;
    assert!(!id.is_empty());
}

#[tokio::test]
async fn test_load_unknown_session_errors() {
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(6),
        "session/load",
        serde_json::json!({"sessionId": "nope", "cwd": h.root().to_string_lossy(), "mcpServers": []}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::INVALID_PARAMS);
}

#[tokio::test]
async fn test_load_replays_history_before_response() {
    let mut h = start(0).await;
    h.store.upsert_session(&persisted("s-1")).unwrap();
    h.store
        .append_step(&step(
            "s-1",
            0,
            vec![
                ChatMessage::system("SYS PROMPT"),
                ChatMessage::user("first question"),
                ChatMessage::tool_result("t1", "read_file", "RAW TOOL PAYLOAD"),
                ChatMessage::assistant("first answer"),
                ChatMessage::assistant(""),
            ],
        ))
        .unwrap();

    h.send(request(
        serde_json::json!(7),
        "session/load",
        serde_json::json!({"sessionId": "s-1", "cwd": h.root().to_string_lossy(), "mcpServers": []}),
    ))
    .await;

    // Notifications arrive BEFORE the response, filtered to user + non-empty
    // assistant text (system and tool messages never replay).
    let first = h.reply().await;
    assert_eq!(first["method"], "session/update");
    assert_eq!(
        first["params"]["update"]["sessionUpdate"],
        "user_message_chunk"
    );
    assert_eq!(
        first["params"]["update"]["content"]["text"],
        "first question"
    );

    let second = h.reply().await;
    assert_eq!(second["method"], "session/update");
    assert_eq!(
        second["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(
        second["params"]["update"]["content"]["text"],
        "first answer"
    );

    let third = h.next_response().await;
    assert!(
        third.get("result").is_some(),
        "response after the replay: {third}"
    );
}

#[tokio::test]
async fn test_load_empty_session_replays_nothing() {
    let mut h = start(0).await;
    h.store.upsert_session(&persisted("s-2")).unwrap();
    h.send(request(
        serde_json::json!(8),
        "session/load",
        serde_json::json!({"sessionId": "s-2", "cwd": h.root().to_string_lossy(), "mcpServers": []}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"], serde_json::json!({}));
}

// --- Task 3: prompt dispatch ---

#[tokio::test]
async fn test_prompt_returns_end_turn() {
    let mut h = start(0).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(9),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "hello"}]}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn test_second_prompt_is_busy_while_first_runs() {
    let mut h = start(200).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(11),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "one"}]}),
    ))
    .await;
    // While the first runs, a second prompt is rejected...
    h.send(request(
        serde_json::json!(12),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "two"}]}),
    ))
    .await;
    let busy = h.next_response().await;
    assert_eq!(busy["error"]["code"], errors::SERVER_ERROR_BUSY);
    // ...and the first still completes normally.
    let first = h.next_response().await;
    assert_eq!(first["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn test_cancel_mid_turn_returns_cancelled() {
    let mut h = start(300).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(13),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "slow"}]}),
    ))
    .await;
    // Give the turn a moment to start, then cancel it.
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.send(notification(
        "session/cancel",
        serde_json::json!({"sessionId": id}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["stopReason"], "cancelled");
}

#[tokio::test]
async fn test_followup_prompt_after_cancel_works() {
    // A cancelled token stays cancelled forever: the next turn must mint a
    // FRESH one, or this second prompt would abort instantly.
    let mut h = start(300).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(14),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "slow"}]}),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.send(notification(
        "session/cancel",
        serde_json::json!({"sessionId": id}),
    ))
    .await;
    let cancelled = h.next_response().await;
    assert_eq!(cancelled["result"]["stopReason"], "cancelled");

    h.send(request(
        serde_json::json!(15),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "again"}]}),
    ))
    .await;
    let second = h.next_response().await;
    assert_eq!(
        second["result"]["stopReason"], "end_turn",
        "a later turn must not inherit the cancelled token"
    );
}

#[test]
fn test_resource_blocks_flattened() {
    let params = serde_json::json!({
        "prompt": [
            {"type": "text", "text": "look at this"},
            {"type": "resource", "resource": {"uri": "file:///a.rs", "text": "fn a() {}".to_string()}},
            {"type": "resource_link", "uri": "file:///b.rs"},
            {"type": "image", "data": "xxx"},
        ]
    });
    let flat = flatten_prompt(&params);
    assert!(flat.contains("look at this"));
    assert!(flat.contains("fn a() {}"));
    assert!(flat.contains("file:///b.rs"));
    // An unsupported block never rejects the prompt.
    assert!(!flat.contains("xxx"));
}

// --- Task 4: stdio adapter ---

#[test]
fn test_cli_parses_acp_flag() {
    let opts = crate::cli::CliOptions::parse_from(["--acp"]).unwrap();
    assert!(opts.acp, "--acp must set the flag");
    let default = crate::cli::CliOptions::parse_from([] as [&str; 0]).unwrap();
    assert!(!default.acp, "the flag is off by default");
}

#[tokio::test]
async fn test_stdio_inbound_over_duplex() {
    use tokio::io::AsyncWriteExt;

    // The same line-oriented adapter the real stdin uses, over a duplex pipe.
    let (client, server) = tokio::io::duplex(1024);
    let mut inbound = StdioInbound::from_reader(server);

    let mut client = client;
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
        .await
        .unwrap();
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\"}\n")
        .await
        .unwrap();

    let first = inbound.recv().await.unwrap();
    assert!(first.contains("\"initialize\""));
    let second = inbound.recv().await.unwrap();
    assert!(second.contains("session/new"));

    drop(client); // EOF
    assert!(inbound.recv().await.is_none());
}

#[tokio::test]
async fn test_close_cancels_active_turns() {
    let mut h = start(300).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(20),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "slow"}]}),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Closing the connection must cancel the in-flight turn.
    h.close();
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["stopReason"], "cancelled");
}

#[tokio::test]
async fn test_load_rejects_busy_session() {
    let mut h = start(300).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(21),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "slow"}]}),
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    h.send(request(
        serde_json::json!(22),
        "session/load",
        serde_json::json!({"sessionId": id, "cwd": h.root().to_string_lossy(), "mcpServers": []}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["error"]["code"], errors::SERVER_ERROR_BUSY);
    // The running turn still completes.
    let running = h.next_response().await;
    assert_eq!(running["result"]["stopReason"], "end_turn");
}

/// Backend that keeps asking for a tool call, so the step budget is what ends the turn.
struct LoopingBackend;

#[async_trait]
impl ChatBackend for LoopingBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        let chunk = ChatChunk {
            id: "c1".to_string(),
            model: "mock".to_string(),
            delta: String::new(),
            tool_calls: Some(vec![hyperinfer_core::ToolCall {
                id: "call-1".to_string(),
                name: "list_files".to_string(),
                arguments: serde_json::json!({"path": "."}).to_string(),
            }]),
            finish_reason: Some("tool_calls".to_string()),
            usage: None,
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
    }
}

#[tokio::test]
async fn test_max_steps_maps_to_max_turn_requests() {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let backend: Arc<dyn ChatBackend> = Arc::new(LoopingBackend);
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 2,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(root.clone()),
        )
    });
    let dispatcher = Arc::new(AcpDispatcher::new(
        factory,
        None,
        workspace.path().to_path_buf(),
    ));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });

    in_tx
        .send(
            request(
                serde_json::json!(23),
                "session/new",
                serde_json::json!({"cwd": workspace.path().to_string_lossy(), "mcpServers": []}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let raw = tokio::time::timeout(Duration::from_secs(10), out_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let created: Value = serde_json::from_str(&raw).unwrap();
    let id = created["result"]["sessionId"].as_str().unwrap().to_string();

    in_tx
        .send(
            request(
                serde_json::json!(24),
                "session/prompt",
                serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "loop"}]}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let reply = loop {
        let raw = tokio::time::timeout(Duration::from_secs(10), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("id").is_some() {
            break msg; // the JSON-RPC response (streamed updates have no id)
        }
    };
    assert_eq!(reply["result"]["stopReason"], "max_turn_requests");
}

#[tokio::test]
async fn test_load_then_prompt_carries_history() {
    let mut h = start(0).await;
    h.store.upsert_session(&persisted("s-9")).unwrap();
    h.store
        .append_step(&step(
            "s-9",
            0,
            vec![
                ChatMessage::user("remember 42"),
                ChatMessage::assistant("ok"),
            ],
        ))
        .unwrap();

    h.send(request(
        serde_json::json!(30),
        "session/load",
        serde_json::json!({"sessionId": "s-9", "cwd": h.root().to_string_lossy(), "mcpServers": []}),
    ))
    .await;
    // Drain the replay notifications, then the response.
    loop {
        let msg = h.reply().await;
        if msg.get("result").is_some() {
            break;
        }
    }

    h.send(request(
        serde_json::json!(31),
        "session/prompt",
        serde_json::json!({"sessionId": "s-9", "prompt": [{"type": "text", "text": "what number?"}]}),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");

    // The child prompt must have carried the resumed history.
    let requests = h.backend.requests.lock().unwrap();
    assert!(
        requests[0]
            .iter()
            .any(|m| m.content.contains("remember 42")),
        "resumed history must reach the model: {:?}",
        requests[0].iter().map(|m| &m.content).collect::<Vec<_>>()
    );
}

/// Panics on the first call, answers on the second.
struct PanicOnceBackend {
    calls: AtomicUsize,
}

#[async_trait]
impl ChatBackend for PanicOnceBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            panic!("boom in the detached turn");
        }
        let chunk = ChatChunk {
            id: "c".to_string(),
            model: "mock".to_string(),
            delta: "recovered".to_string(),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
    }
}

#[tokio::test]
async fn test_busy_released_after_panicking_turn() {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let backend: Arc<dyn ChatBackend> = Arc::new(PanicOnceBackend {
        calls: AtomicUsize::new(0),
    });
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "k".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(root.clone()),
        )
    });
    let dispatcher = Arc::new(AcpDispatcher::new(
        factory,
        None,
        workspace.path().to_path_buf(),
    ));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });

    in_tx
        .send(
            request(
                serde_json::json!(40),
                "session/new",
                serde_json::json!({"cwd": workspace.path().to_string_lossy(), "mcpServers": []}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let raw = tokio::time::timeout(Duration::from_secs(10), out_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let created: Value = serde_json::from_str(&raw).unwrap();
    let id = created["result"]["sessionId"].as_str().unwrap().to_string();

    // First prompt panics inside the detached turn (no response).
    in_tx
        .send(
            request(
                serde_json::json!(41),
                "session/prompt",
                serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "boom"}]}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The guard must have released the session: this prompt is accepted.
    in_tx
        .send(
            request(
                serde_json::json!(42),
                "session/prompt",
                serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "again"}]}),
            )
            .to_string(),
        )
        .await
        .unwrap();
    let reply = loop {
        let raw = tokio::time::timeout(Duration::from_secs(10), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("id").is_some() {
            break msg; // the JSON-RPC response (streamed updates carry no id)
        }
    };
    assert_eq!(
        reply["result"]["stopReason"], "end_turn",
        "a panicked turn must not leave the session busy: {reply}"
    );
}

#[tokio::test]
async fn test_cancel_racing_completion_is_exactly_one_response() {
    // Cancel arrives just as the turn is finishing: exactly one response.
    let mut h = start(10).await;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(50),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "quick"}]}),
    ))
    .await;
    h.send(notification(
        "session/cancel",
        serde_json::json!({"sessionId": id}),
    ))
    .await;

    let reply = h.next_response().await;
    let stop = &reply["result"]["stopReason"];
    assert!(
        stop == "end_turn" || stop == "cancelled",
        "exactly one of the two outcomes: {reply}"
    );
    // No second response may ever follow.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), h.out_rx.recv())
            .await
            .is_err(),
        "a turn must answer exactly once"
    );
}

// --- Task 1: event streaming (HYP-130) ---

/// Mock backend that emits multiple text deltas.
struct DeltaBackend {
    deltas: Vec<String>,
}

#[async_trait]
impl ChatBackend for DeltaBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        let chunks: Vec<Result<ChatChunk, HyperInferError>> = self
            .deltas
            .iter()
            .enumerate()
            .map(|(i, d)| {
                Ok(ChatChunk {
                    id: "c1".to_string(),
                    model: "mock".to_string(),
                    delta: d.clone(),
                    tool_calls: None,
                    finish_reason: if i == self.deltas.len() - 1 {
                        Some("stop".to_string())
                    } else {
                        None
                    },
                    usage: None,
                })
            })
            .collect();
        Ok(Box::pin(futures::stream::iter(chunks)))
    }
}

/// Mock backend that emits a tool call.
struct ToolCallBackend {
    tool_name: String,
    tool_args: String,
}

#[async_trait]
impl ChatBackend for ToolCallBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Err(HyperInferError::Config(std::io::Error::other("unused")))
    }

    async fn chat_stream(
        &self,
        _key: &str,
        request: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        // First call: emit a tool call.
        if request.messages.iter().all(|m| m.role != MessageRole::Tool) {
            let chunk = ChatChunk {
                id: "c1".to_string(),
                model: "mock".to_string(),
                delta: String::new(),
                tool_calls: Some(vec![ToolCall {
                    id: "tc-1".to_string(),
                    name: self.tool_name.clone(),
                    arguments: self.tool_args.clone(),
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            };
            return Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])));
        }
        // Second call (after tool result): emit final text.
        let chunk = ChatChunk {
            id: "c2".to_string(),
            model: "mock".to_string(),
            delta: "tool done".to_string(),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(chunk)])))
    }
}

fn start_with_backend<F>(factory: F) -> Harness
where
    F: Fn(PathBuf) -> Agent + Send + Sync + 'static,
{
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let store = Arc::new(SessionStore::in_memory().unwrap());

    let factory_root = root.clone();
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| factory(factory_root.clone()));

    let dispatcher = Arc::new(AcpDispatcher::new(
        factory,
        Some(store.clone()),
        root.clone(),
    ));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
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
        backend: Arc::new(MockBackend {
            delay_ms: 0,
            calls: AtomicUsize::new(0),
            requests: std::sync::Mutex::new(Vec::new()),
        }),
    }
}

#[tokio::test]
async fn test_streams_assistant_deltas() {
    let backend = Arc::new(DeltaBackend {
        deltas: vec!["Hello ".to_string(), "world!".to_string()],
    });
    let h = start_with_backend(move |_cwd| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(_cwd),
        )
    });

    let mut h = h;
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(100),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "hi"}]}),
    ))
    .await;

    // First delta arrives as agent_message_chunk.
    let first = h.reply().await;
    assert_eq!(first["method"], "session/update");
    assert_eq!(
        first["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(first["params"]["update"]["content"]["text"], "Hello ");

    // Second delta arrives as agent_message_chunk.
    let second = h.reply().await;
    assert_eq!(
        second["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(second["params"]["update"]["content"]["text"], "world!");

    // Then the prompt response.
    let third = h.next_response().await;
    assert_eq!(third["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn test_tool_events_streamed() {
    let backend = Arc::new(ToolCallBackend {
        tool_name: "read_file".to_string(),
        tool_args: "{\"path\":\"Cargo.toml\"}".to_string(),
    });
    let h = start_with_backend(move |_cwd| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(_cwd),
        )
    });

    let mut h = h;
    std::fs::write(h.root().join("Cargo.toml"), "content").unwrap();
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(101),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "read file"}]}),
    ))
    .await;

    // tool_call notification.
    let first = h.reply().await;
    assert_eq!(first["method"], "session/update");
    assert_eq!(first["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(first["params"]["update"]["toolCallId"], "tc-1");
    assert_eq!(first["params"]["update"]["status"], "in_progress");

    // tool_call_update notification.
    let second = h.reply().await;
    assert_eq!(second["method"], "session/update");
    assert_eq!(
        second["params"]["update"]["sessionUpdate"],
        "tool_call_update"
    );
    assert_eq!(second["params"]["update"]["toolCallId"], "tc-1");
    assert_eq!(second["params"]["update"]["status"], "completed");
    // Content must be an ARRAY of content blocks.
    let content = &second["params"]["update"]["content"];
    assert!(content.is_array(), "content must be an array");
    assert_eq!(content[0]["type"], "content");
    assert_eq!(content[0]["content"]["type"], "text");

    // Then the prompt response.
    let third = h.next_response().await;
    assert_eq!(third["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn test_tool_output_truncated_utf8() {
    // 3-byte chars and a 41-byte tool prefix: (4096 - 41) % 3 == 2, so a naive
    // byte cut at 4096 lands mid-character and the truncation must walk back.

    let backend = Arc::new(ToolCallBackend {
        tool_name: "read_file".to_string(),
        tool_args: "{\"path\":\"bigg.txt\"}".to_string(),
    });
    let h = start_with_backend(move |_cwd| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(_cwd),
        )
    });

    let mut h = h;
    std::fs::write(h.root().join("bigg.txt"), "€".repeat(2000)).unwrap();
    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(102),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "read big"}]}),
    ))
    .await;

    // Skip tool_call notification.
    let first = h.reply().await;
    assert_eq!(first["params"]["update"]["sessionUpdate"], "tool_call");

    // tool_call_update with truncated content.
    let second = h.reply().await;
    assert_eq!(
        second["params"]["update"]["sessionUpdate"],
        "tool_call_update"
    );
    let text = second["params"]["update"]["content"][0]["content"]["text"]
        .as_str()
        .unwrap();
    // Must be <= 4096 bytes.
    assert!(
        text.len() <= 4096,
        "truncated text must be <= 4096 bytes, got {}",
        text.len()
    );
    // The cut is on a char boundary: lossy conversion would have inserted a
    // replacement char, and a mid-rocket cut would have dropped content.
    assert!(
        !text.contains('\u{FFFD}'),
        "truncation must not split a multi-byte char"
    );
    assert!(
        text.len() >= 4000,
        "the output should be truncated near the cap, got {}",
        text.len()
    );
}

#[tokio::test]
async fn test_chatty_child_never_blocks() {
    // Use a small channel so try_send can fail when full.
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let store = Arc::new(SessionStore::in_memory().unwrap());

    let backend = Arc::new(DeltaBackend {
        deltas: (0..100).map(|i| format!("chunk {}", i)).collect(),
    });

    let factory_root = root.clone();
    let factory: AgentFactory = Arc::new(move |_cwd: PathBuf| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "test-key".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::AutoApprove,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_read_only_tools(),
            ToolContext::new(factory_root.clone()),
        )
    });

    let dispatcher = Arc::new(AcpDispatcher::new(
        factory,
        Some(store.clone()),
        root.clone(),
    ));
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    // Small channel: will fill up quickly with 100 deltas.
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });

    let mut h = Harness {
        in_tx,
        out_rx,
        store,
        workspace,
        backend: Arc::new(MockBackend {
            delay_ms: 0,
            calls: AtomicUsize::new(0),
            requests: std::sync::Mutex::new(Vec::new()),
        }),
    };

    let id = h.new_session().await;
    h.send(request(
        serde_json::json!(103),
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "chatty"}]}),
    ))
    .await;

    // Drain some notifications, but not all.
    for _ in 0..10 {
        match tokio::time::timeout(Duration::from_millis(100), h.out_rx.recv()).await {
            Ok(Some(raw)) => {
                let msg: Value = serde_json::from_str(&raw).unwrap();
                if msg.get("result").is_some() {
                    // Got the response - success!
                    assert_eq!(msg["result"]["stopReason"], "end_turn");
                    return;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }

    // Even if the channel filled up and chunks were dropped, the prompt
    // must still complete (not block forever).
    let final_msg = tokio::time::timeout(Duration::from_secs(5), h.out_rx.recv())
        .await
        .expect("prompt must complete even with chatty backend");
    let final_msg = final_msg.expect("outbound closed");
    let final_msg: Value = serde_json::from_str(&final_msg).unwrap();
    assert_eq!(
        final_msg["result"]["stopReason"], "end_turn",
        "chatty backend must not block the turn"
    );
}

// ============================================================================
// Task 2: permission requests
// ============================================================================

/// Read messages until a `session/request_permission` arrives; returns its id.
async fn await_permission(rx: &mut tokio::sync::mpsc::Receiver<String>) -> i64 {
    loop {
        let raw = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("permission request should arrive")
            .expect("outbound closed");
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg["method"] == "session/request_permission" {
            return msg["id"].as_i64().expect("numeric permission id");
        }
    }
}

/// Read messages until the JSON-RPC response (streamed updates carry no id).
async fn await_response(rx: &mut tokio::sync::mpsc::Receiver<String>) -> Value {
    loop {
        let raw = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a response should arrive")
            .expect("outbound closed");
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("id").is_some() && msg.get("method").is_none() {
            return msg;
        }
    }
}

/// Dispatcher whose root agent wants to write one file (gated in SmartSandbox),
/// with a short permission timeout and the dispatcher kept observable.
fn permission_setup(
    timeout_ms: u64,
) -> (
    Arc<AcpDispatcher>,
    tokio::sync::mpsc::Sender<String>,
    tokio::sync::mpsc::Receiver<String>,
    tempfile::TempDir,
) {
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let target = root.join("written.txt");
    let backend = Arc::new(ToolCallBackend {
        tool_name: "write_file".to_string(),
        tool_args: serde_json::json!({"path": target.to_string_lossy(), "content": "hi"})
            .to_string(),
    });
    let factory_root = root.clone();
    let factory: AgentFactory = Arc::new(move |_cwd| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "k".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::SmartSandbox,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_default_coding_tools(),
            ToolContext::new(factory_root.clone()),
        )
    });
    let dispatcher = Arc::new(
        AcpDispatcher::new(factory, None, root)
            .with_permission_timeout(Duration::from_millis(timeout_ms)),
    );
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
    let d = dispatcher.clone();
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        d.serve(&mut inbound, AcpOutbound::new(out_tx)).await;
    });
    (dispatcher, in_tx, out_rx, workspace)
}

async fn create_session(
    tx: &tokio::sync::mpsc::Sender<String>,
    rx: &mut tokio::sync::mpsc::Receiver<String>,
    root: &std::path::Path,
) -> String {
    tx.send(
        request(
            serde_json::json!(1),
            "session/new",
            serde_json::json!({"cwd": root.to_string_lossy(), "mcpServers": []}),
        )
        .to_string(),
    )
    .await
    .unwrap();
    let reply = await_response(rx).await;
    reply["result"]["sessionId"].as_str().unwrap().to_string()
}

fn prompt(id: i64, session: &str) -> String {
    request(
        serde_json::json!(id),
        "session/prompt",
        serde_json::json!({"sessionId": session, "prompt": [{"type": "text", "text": "write it"}]}),
    )
    .to_string()
}

fn permission_reply(id: i64, option: &str) -> String {
    serde_json::json!({
        "jsonrpc": "2.0", "id": id,
        "result": {"outcome": {"outcome": "selected", "optionId": option}}
    })
    .to_string()
}

#[tokio::test]
async fn test_permission_allow_round_trip() {
    let (_d, tx, mut rx, ws) = permission_setup(5_000);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(2, &session)).await.unwrap();

    let perm_id = await_permission(&mut rx).await;
    tx.send(permission_reply(perm_id, "allow")).await.unwrap();

    let resp = await_response(&mut rx).await;
    assert_eq!(resp["result"]["stopReason"], "end_turn");
    assert!(
        ws.path().join("written.txt").exists(),
        "the allowed write must land"
    );
}

#[tokio::test]
async fn test_permission_deny() {
    let (_d, tx, mut rx, ws) = permission_setup(5_000);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(3, &session)).await.unwrap();

    let perm_id = await_permission(&mut rx).await;
    tx.send(permission_reply(perm_id, "reject")).await.unwrap();

    let resp = await_response(&mut rx).await;
    assert_eq!(
        resp["result"]["stopReason"], "end_turn",
        "the child continues after a denial"
    );
    assert!(
        !ws.path().join("written.txt").exists(),
        "a denied write must not land"
    );
}

#[tokio::test]
async fn test_permission_timeout_denies() {
    let (_d, tx, mut rx, ws) = permission_setup(50);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(4, &session)).await.unwrap();

    let _perm_id = await_permission(&mut rx).await;
    // No reply: the timeout must deny and the turn must still finish.
    let resp = await_response(&mut rx).await;
    assert_eq!(resp["result"]["stopReason"], "end_turn");
    assert!(!ws.path().join("written.txt").exists());
}

#[tokio::test]
async fn test_permission_wrong_id_ignored() {
    // Long timeout: the wrong-id reply is guaranteed to be processed while the
    // request is still pending (with 50ms the timeout could win the race).
    let (_d, tx, mut rx, ws) = permission_setup(1_000);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(5, &session)).await.unwrap();

    let perm_id = await_permission(&mut rx).await;
    // An unrelated id must not resolve the pending request.
    tx.send(permission_reply(perm_id + 9_999, "allow"))
        .await
        .unwrap();

    let resp = await_response(&mut rx).await;
    assert_eq!(resp["result"]["stopReason"], "end_turn");
    assert!(
        !ws.path().join("written.txt").exists(),
        "the wrong-id reply must not count as an allow"
    );
}

#[tokio::test]
async fn test_permission_cancel_cleans_pending() {
    let (dispatcher, tx, mut rx, ws) = permission_setup(60_000);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(6, &session)).await.unwrap();

    let _perm_id = await_permission(&mut rx).await;
    tx.send(notification("session/cancel", serde_json::json!({"sessionId": session})).to_string())
        .await
        .unwrap();

    let resp = await_response(&mut rx).await;
    assert_eq!(resp["result"]["stopReason"], "cancelled");
    // The handler's guard removed its pending entry on cancellation.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(dispatcher.pending_len(), 0, "pending must not leak");
}

#[tokio::test]
async fn test_permission_disconnect_denies() {
    let (_d, tx, mut rx, ws) = permission_setup(60_000);
    let session = create_session(&tx, &mut rx, ws.path()).await;
    tx.send(prompt(7, &session)).await.unwrap();
    let _perm_id = await_permission(&mut rx).await;

    // The client disappears while the approval is pending: the connection
    // close must settle the turn (deny + cancel), never hang it.
    drop(tx);
    let resp = tokio::time::timeout(Duration::from_secs(10), await_response(&mut rx))
        .await
        .expect("the turn must settle on disconnect");
    let stop = &resp["result"]["stopReason"];
    assert!(stop == "cancelled" || stop == "end_turn", "{resp}");
    assert!(
        !ws.path().join("written.txt").exists(),
        "a disconnect must never allow the pending write"
    );
}

#[tokio::test]
async fn test_denied_tool_call_announced() {
    // A denied call emits ToolExecuted without ToolStarted; the client must
    // still see a tool_call before its tool_call_update.
    let workspace = tempfile::TempDir::new().unwrap();
    let root = workspace.path().to_path_buf();
    let target = root.join("denied.txt");
    let backend = Arc::new(ToolCallBackend {
        tool_name: "write_file".to_string(),
        tool_args: serde_json::json!({"path": target.to_string_lossy(), "content": "x"})
            .to_string(),
    });
    let factory_root = root.clone();
    let factory: AgentFactory = Arc::new(move |_cwd| {
        let config = AgentConfig {
            model: "mock".to_string(),
            api_key_id: "k".to_string(),
            max_steps: 5,
            approval_mode: ApprovalMode::SmartSandbox,
            ..Default::default()
        };
        Agent::new(
            config,
            backend.clone(),
            ToolRegistry::with_default_coding_tools(),
            ToolContext::new(factory_root.clone()),
        )
    });
    let dispatcher = Arc::new(
        AcpDispatcher::new(factory, None, root).with_permission_timeout(Duration::from_millis(200)),
    );
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let mut inbound = ChannelInbound { rx: in_rx };
        dispatcher
            .serve(&mut inbound, AcpOutbound::new(out_tx))
            .await;
    });
    let session = create_session(&in_tx, &mut out_rx, workspace.path()).await;
    in_tx.send(prompt(70, &session)).await.unwrap();

    let _perm = await_permission(&mut out_rx).await; // never answered -> timeout deny
                                                     // Walk the stream: any tool_call_update must be preceded by its tool_call.
    let mut announced = std::collections::HashSet::new();
    loop {
        let raw = tokio::time::timeout(Duration::from_secs(10), out_rx.recv())
            .await
            .expect("response")
            .expect("closed");
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if let Some(update) = msg.get("params").and_then(|p| p.get("update")) {
            let id = update["toolCallId"].as_str().unwrap_or("").to_string();
            match update["sessionUpdate"].as_str() {
                Some("tool_call") => {
                    announced.insert(id);
                }
                Some("tool_call_update") => {
                    assert!(announced.contains(&id), "orphan tool_call_update: {msg}");
                }
                _ => {}
            }
        }
        if msg.get("id").is_some() && msg.get("method").is_none() {
            break;
        }
    }
}

// --- HYP-133: HyperCode extension updates ---

fn subagent_started() -> crate::agent::AgentEvent {
    crate::agent::AgentEvent::SubagentStarted {
        id: "sa-1".into(),
        role: "researcher".into(),
        profile: crate::tools::subagent::SubagentProfile::Explore,
        model: "mock".into(),
        isolation: "none".into(),
    }
}

#[tokio::test]
async fn test_extension_carries_unmapped_events_when_enabled() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = AcpEventSink::new(AcpOutbound::new(tx), "s1".into(), true);
    crate::agent::EventSink::on_event(&sink, &subagent_started());
    let msg: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(msg["method"], "_hypercode/update");
    assert_eq!(msg["params"]["sessionId"], "s1");
    assert_eq!(msg["params"]["event"]["type"], "subagent_update");
    assert_eq!(msg["params"]["event"]["role"], "researcher");
}

#[tokio::test]
async fn test_extension_not_sent_when_not_advertised() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = AcpEventSink::new(AcpOutbound::new(tx), "s1".into(), false);
    crate::agent::EventSink::on_event(&sink, &subagent_started());
    assert!(
        rx.try_recv().is_err(),
        "no extension frame without the capability"
    );
}

#[tokio::test]
async fn test_standard_updates_are_not_duplicated() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = AcpEventSink::new(AcpOutbound::new(tx), "s1".into(), true);
    crate::agent::EventSink::on_event(
        &sink,
        &crate::agent::AgentEvent::AssistantDelta { text: "hi".into() },
    );
    let msg: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(msg["method"], "session/update");
    assert!(
        rx.try_recv().is_err(),
        "the delta must not also be an extension"
    );
}

#[tokio::test]
async fn test_initialize_echoes_advertised_extensions() {
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(1),
        "initialize",
        serde_json::json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "_meta": { "hypercode": { "extensions": ["_hypercode/update"] } }
            }
        }),
    ))
    .await;
    let reply = h.next_response().await;
    assert_eq!(
        reply["result"]["agentCapabilities"]["_meta"]["hypercode"]["extensions"][0],
        "_hypercode/update"
    );
}

#[tokio::test]
async fn test_initialize_without_capabilities_echoes_nothing() {
    // Regression guard for the gating: nothing is echoed unless advertised.
    let mut h = start(0).await;
    h.send(request(
        serde_json::json!(1),
        "initialize",
        serde_json::json!({"protocolVersion": 1}),
    ))
    .await;
    let reply = h.next_response().await;
    assert!(reply["result"]["agentCapabilities"].get("_meta").is_none());
}
