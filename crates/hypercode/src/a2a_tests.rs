//! Integration tests for A2A authentication, bind guards, validation, and concurrency.

use crate::a2a::{validate_a2a_bind_and_auth, A2aServer, A2aServerConfig, TaskValidationLimits};
use crate::agent::{AgentConfig, ApprovalMode, ChatBackend};
use crate::context::WorkspaceContext;
use crate::tool::{ToolContext, ToolRegistry};
use axum::http::StatusCode;
use axum_test::TestServer;
use hyperinfer_core::{ChatMessage, ChatRequest, ChatResponse, Choice, MessageRole, Usage};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::Notify;

struct MockA2aBackend;

#[async_trait::async_trait]
impl ChatBackend for MockA2aBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, hyperinfer_core::HyperInferError> {
        Ok(ChatResponse {
            id: "mock".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: MessageRole::Assistant,
                    content: "ok".to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    content_parts: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            },
        })
    }
}

/// Backend that blocks on `chat` until released, for concurrency-cap tests.
struct GatedBackend {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait::async_trait]
impl ChatBackend for GatedBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, hyperinfer_core::HyperInferError> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(ChatResponse {
            id: "mock".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: MessageRole::Assistant,
                    content: "done".to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    content_parts: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            },
        })
    }
}

fn make_server_with_config(
    root: Arc<tempfile::TempDir>,
    config: A2aServerConfig,
) -> (TestServer, Arc<tempfile::TempDir>) {
    let backend = Arc::new(MockA2aBackend);
    let tools = ToolRegistry::with_default_coding_tools();
    let tool_ctx = ToolContext::new(root.path().to_path_buf());
    let ws_ctx = WorkspaceContext::discover(root.path());
    let agent_config = AgentConfig {
        model: "mock-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let server = A2aServer::new_with_config(
        "http://127.0.0.1:41241",
        agent_config,
        backend,
        tools,
        tool_ctx,
        ws_ctx,
        config,
    );
    let test_server = TestServer::new(server.router()).unwrap();
    (test_server, root)
}

fn make_server_with_token(token: Option<String>) -> (TestServer, Arc<tempfile::TempDir>) {
    let root = Arc::new(tempdir().unwrap());
    let backend = Arc::new(MockA2aBackend);
    let tools = ToolRegistry::with_default_coding_tools();
    let tool_ctx = ToolContext::new(root.path().to_path_buf());
    let ws_ctx = WorkspaceContext::discover(root.path());
    let config = A2aServerConfig {
        bearer_token: token,
        ..Default::default()
    };
    let agent_config = AgentConfig {
        model: "mock-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let server = A2aServer::new_with_config(
        "http://127.0.0.1:41241",
        agent_config,
        backend,
        tools,
        tool_ctx,
        ws_ctx,
        config,
    );
    let test_server = TestServer::new(server.router()).unwrap();
    (test_server, root)
}

#[tokio::test]
async fn test_bearer_auth_missing_invalid_valid() {
    let (test_server, _root) = make_server_with_token(Some("super-secret-token".to_string()));
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"agent/card","params":{}});

    let res = test_server.post("/").json(&body).await;
    res.assert_status(StatusCode::UNAUTHORIZED);
    let www_auth = res.headers().get("www-authenticate").unwrap();
    assert!(www_auth.to_str().unwrap().contains("Bearer"));

    let res = test_server
        .post("/")
        .add_header("Authorization", "Bearer wrong-token")
        .json(&body)
        .await;
    res.assert_status(StatusCode::UNAUTHORIZED);

    let res = test_server
        .post("/")
        .add_header("Authorization", "Basic abc")
        .json(&body)
        .await;
    res.assert_status(StatusCode::UNAUTHORIZED);

    let res = test_server
        .post("/")
        .add_header("Authorization", "Bearer super-secret-token")
        .json(&body)
        .await;
    res.assert_status(StatusCode::OK);

    let res = test_server
        .post("/")
        .add_header("Authorization", "bearer super-secret-token")
        .json(&body)
        .await;
    res.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn test_agent_card_auth_advertisement_and_no_secret_leak() {
    let (test_server, _root) = make_server_with_token(Some("super-secret-token".to_string()));

    let res = test_server.get("/.well-known/agent.json").await;
    res.assert_status(StatusCode::OK);
    let card: serde_json::Value = res.json();
    let auth = card
        .get("authentication")
        .expect("authentication field present");
    let schemes = auth.get("schemes").expect("schemes field present");
    assert_eq!(schemes, &serde_json::json!(["Bearer"]));
    let credentials = auth.get("credentials");
    assert!(credentials.is_none() || credentials == Some(&serde_json::Value::Null));
    assert!(!card.to_string().contains("super-secret-token"));

    let config = A2aServerConfig {
        bearer_token: Some("super-secret-token".to_string()),
        ..Default::default()
    };
    let config_debug = format!("{:?}", config);
    assert!(!config_debug.contains("super-secret-token"));
    assert!(config_debug.contains("[REDACTED]"));

    let (test_server2, _root2) = make_server_with_token(None);
    let res2 = test_server2.get("/.well-known/agent.json").await;
    res2.assert_status(StatusCode::OK);
    let card2: serde_json::Value = res2.json();
    assert!(card2.get("authentication").is_none());
}

#[tokio::test]
async fn test_unauthenticated_localhost_when_no_token() {
    let (test_server, _root) = make_server_with_token(None);

    let res = test_server
        .post("/")
        .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"agent/card","params":{}}))
        .await;
    res.assert_status(StatusCode::OK);

    let res = test_server.post("/").json(&serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tasks/send","params":{"message":{"role":"user","content":"hello"}}})).await;
    res.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn test_non_loopback_bind_guard() {
    assert!(validate_a2a_bind_and_auth("0.0.0.0", None).is_err());
    assert!(validate_a2a_bind_and_auth("192.168.1.10", Some("   ")).is_err());
    assert!(validate_a2a_bind_and_auth("::", None).is_err());
    assert!(validate_a2a_bind_and_auth("0.0.0.0", Some("tok")).is_ok());
    assert!(validate_a2a_bind_and_auth("127.0.0.1", None).is_ok());
    assert!(validate_a2a_bind_and_auth("::1", None).is_ok());
    assert!(validate_a2a_bind_and_auth("localhost", None).is_ok());

    let root = Arc::new(tempdir().unwrap());
    let backend = Arc::new(MockA2aBackend);
    let tools = ToolRegistry::with_default_coding_tools();
    let tool_ctx = ToolContext::new(root.path().to_path_buf());
    let ws_ctx = WorkspaceContext::discover(root.path());
    let config = A2aServerConfig {
        bearer_token: None,
        ..Default::default()
    };
    let agent_config = AgentConfig {
        model: "mock-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let server = A2aServer::new_with_config(
        "http://0.0.0.0:0",
        agent_config,
        backend,
        tools,
        tool_ctx,
        ws_ctx,
        config,
    );
    let result = server.serve_http("0.0.0.0:0").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_task_send_empty_and_whitespace_rejected() {
    let root = Arc::new(tempdir().unwrap());
    let config = A2aServerConfig::default();
    let (test_server, _root) = make_server_with_config(root, config);

    // Empty parts
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Empty text
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Whitespace-only text
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "  \n\t " }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);
}

#[tokio::test]
async fn test_task_send_oversized_parts_and_payload_rejected() {
    let root = Arc::new(tempdir().unwrap());
    let config = A2aServerConfig {
        validation: TaskValidationLimits {
            max_parts: 2,
            max_payload_bytes: 16,
            ..TaskValidationLimits::default()
        },
        ..Default::default()
    };
    let (test_server, _root) = make_server_with_config(root, config);

    // 3 parts exceeds max_parts=2
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [
                { "text": "a" }, { "text": "b" }, { "text": "c" }
            ] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // 32-byte text exceeds max_payload_bytes=16
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [
                { "text": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
            ] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Data part > 16 bytes
    let res = test_server.post("/").json(&serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tasks/send",
        "params": { "message": { "role": "user", "parts": [
            { "data": { "key": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }, "mimeType": "application/json" }
        ] } }
    })).await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);
}

#[tokio::test]
async fn test_task_send_invalid_metadata_rejected() {
    let root = Arc::new(tempdir().unwrap());
    let config = A2aServerConfig {
        validation: TaskValidationLimits {
            max_metadata_keys: 2,
            max_metadata_key_len: 8,
            max_metadata_value_len: 10,
            ..TaskValidationLimits::default()
        },
        ..Default::default()
    };
    let (test_server, _root) = make_server_with_config(root, config);

    // 3 keys exceeds max_metadata_keys=2
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "hi" }] },
                "metadata": { "a": "1", "b": "2", "c": "3" } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Empty key
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "hi" }] },
                "metadata": { "": "val" } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Key length > 8
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "hi" }] },
                "metadata": { "toolongkey": "val" } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Key with control character (\n)
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "hi" }] },
                "metadata": { "key\nwith\nlfs": "val" } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // Value length > 10
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "text": "hi" }] },
                "metadata": { "k": "toolongvalue" } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);
}

#[tokio::test]
async fn test_invalid_id_and_session_id_rejected() {
    let root = Arc::new(tempdir().unwrap());
    let config = A2aServerConfig::default();
    let (test_server, _root) = make_server_with_config(root, config);

    // id > 128 chars
    let long_id = "a".repeat(129);
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tasks/send",
            "params": { "id": long_id, "message": { "role": "user", "parts": [{ "text": "hi" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // id with path traversal
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/send",
            "params": { "id": "../etc", "message": { "role": "user", "parts": [{ "text": "hi" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // id with slash
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tasks/send",
            "params": { "id": "a/b", "message": { "role": "user", "parts": [{ "text": "hi" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // id with space
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tasks/send",
            "params": { "id": "a b", "message": { "role": "user", "parts": [{ "text": "hi" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // id with null byte
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tasks/send",
            "params": { "id": "a\x00b", "message": { "role": "user", "parts": [{ "text": "hi" }] } }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // sessionId with path traversal
    let res = test_server.post("/").json(&serde_json::json!({
        "jsonrpc": "2.0", "id": 6, "method": "tasks/send",
        "params": { "sessionId": "../escape", "message": { "role": "user", "parts": [{ "text": "hi" }] } }
    })).await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // tasks/get with path traversal id
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "method": "tasks/get",
            "params": { "id": "../etc" }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);

    // tasks/cancel with path traversal id
    let res = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 8, "method": "tasks/cancel",
            "params": { "id": "../etc" }
        }))
        .await;
    let body: serde_json::Value = res.json();
    assert_eq!(body["error"]["code"], -32602);
}

#[tokio::test]
async fn test_http_body_limit_413() {
    let root = Arc::new(tempdir().unwrap());
    let config = A2aServerConfig {
        max_body_bytes: 512,
        ..Default::default()
    };
    let (test_server, _root) = make_server_with_config(root, config);

    // Build a JSON body > 1024 bytes
    let large_text = "x".repeat(2048);
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tasks/send",
        "params": { "message": { "role": "user", "parts": [{ "text": large_text }] } }
    });
    let body_str = body.to_string();
    assert!(body_str.len() > 1024);

    let res = test_server.post("/").json(&body).await;
    res.assert_status(StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn test_active_task_concurrency_cap_429() {
    let root = Arc::new(tempdir().unwrap());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let backend = Arc::new(GatedBackend {
        started: started.clone(),
        release: release.clone(),
    });

    let tools = ToolRegistry::with_default_coding_tools();
    let tool_ctx = ToolContext::new(root.path().to_path_buf());
    let ws_ctx = WorkspaceContext::discover(root.path());
    let config = A2aServerConfig {
        max_active_tasks: 1,
        ..Default::default()
    };
    let agent_config = AgentConfig {
        model: "mock-model".to_string(),
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let server = A2aServer::new_with_config(
        "http://127.0.0.1:41241",
        agent_config,
        backend,
        tools,
        tool_ctx,
        ws_ctx,
        config,
    );
    let test_server = TestServer::new(server.clone().router()).unwrap();

    // Send task 1 via handle_rpc (blocks until completion)
    let server_clone = server.clone();
    let handle1 = tokio::spawn(async move {
        server_clone
            .handle_rpc(crate::a2a::JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(1)),
                method: "tasks/send".into(),
                params: serde_json::json!({
                    "message": {
                        "role": "user",
                        "parts": [{ "type": "text", "text": "task 1" }]
                    }
                }),
            })
            .await
    });

    // Wait for task 1's work task to start and acquire the semaphore
    started.notified().await;

    // Send task 2 via HTTP -> should get 429 (semaphore held by task 1)
    let res2 = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "type": "text", "text": "task 2" }] } }
        }))
        .await;
    res2.assert_status(StatusCode::TOO_MANY_REQUESTS);
    let body: serde_json::Value = res2.json();
    assert_eq!(body["error"]["code"], -32029);

    // Release task 1
    release.notify_one();

    // Wait for task 1 to complete and release semaphore
    let r1 = handle1.await.unwrap();
    assert!(r1.error.is_none());

    // Now task 3 should succeed
    let s3 = started.clone();
    let rel3 = release.clone();
    tokio::spawn(async move {
        s3.notified().await;
        rel3.notify_one();
    });
    let res3 = test_server
        .post("/")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tasks/send",
            "params": { "message": { "role": "user", "parts": [{ "type": "text", "text": "task 3" }] } }
        }))
        .await;
    res3.assert_status(StatusCode::OK);
}
