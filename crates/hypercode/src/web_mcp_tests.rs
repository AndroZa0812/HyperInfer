//! Integration tests for MCP management endpoints.

use crate::agent::{AgentConfig, ApprovalMode, ChatBackend};
use crate::context::WorkspaceContext;
use crate::tool::{ToolContext, ToolRegistry};
use crate::web::{WebServer, WebServerConfig};
use axum::http::StatusCode;
use axum_test::TestServer;
use hyperinfer_core::types::{ChatMessage, ChatRequest, ChatResponse, Choice, MessageRole, Usage};
use hyperinfer_core::HyperInferError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct MockWebBackend {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ChatBackend for MockWebBackend {
    async fn chat(
        &self,
        _key: &str,
        _request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ChatResponse {
            id: "test".to_string(),
            model: "mock".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: MessageRole::Assistant,
                    content: "test response".to_string(),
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

fn test_web_server(root: &std::path::Path) -> (WebServer, TestServer, String, Arc<MockWebBackend>) {
    let token = "test-secret-token-12345".to_string();
    let ws = WorkspaceContext::discover(root);
    let backend = Arc::new(MockWebBackend {
        calls: AtomicUsize::new(0),
    });
    let server = WebServer::new(
        WebServerConfig {
            auth_token: token.clone(),
            sandbox_label: "Test".to_string(),
        },
        AgentConfig {
            model: "mock-model".to_string(),
            approval_mode: ApprovalMode::ApproveAll,
            ..Default::default()
        },
        backend.clone(),
        ToolRegistry::with_default_coding_tools(),
        ToolContext::new(root),
        ws,
    );
    let test_server = TestServer::new(server.router()).unwrap();
    (server, test_server, token, backend)
}

#[tokio::test]
async fn test_mcp_servers_unauthenticated() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, _token, _backend) = test_web_server(dir.path());

    server
        .get("/api/mcp/servers")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_add_mcp_server_masks_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Add server with secret in headers
    let add_res = server
        .post("/api/mcp/servers")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "name": "secret-server",
            "transport": {
                "type": "streamable_http",
                "url": "http://localhost:9999/mcp",
                "headers": {
                    "Authorization": "Bearer super-secret-token"
                }
            }
        }))
        .await;
    add_res.assert_status_ok();

    // List servers and verify secret is masked
    let list_res = server
        .get("/api/mcp/servers")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    list_res.assert_status_ok();
    let body = list_res.text();
    assert!(!body.contains("super-secret-token"));
    assert!(body.contains("***"));
}

#[tokio::test]
async fn test_add_mcp_server_invalid_name() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    let res = server
        .post("/api/mcp/servers")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "name": "bad__name",
            "transport": {
                "type": "stdio",
                "command": "echo",
                "args": ["test"]
            }
        }))
        .await;
    res.assert_status(StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_catalog_mode_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Disable catalog mode
    let res1 = server
        .post("/api/mcp/catalog-mode")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "enabled": false }))
        .await;
    res1.assert_status_ok();
    let body1: serde_json::Value = res1.json();
    assert_eq!(body1["catalog_mode"], false);

    // Enable catalog mode
    let res2 = server
        .post("/api/mcp/catalog-mode")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "enabled": true }))
        .await;
    res2.assert_status_ok();
    let body2: serde_json::Value = res2.json();
    assert_eq!(body2["catalog_mode"], true);
}

#[tokio::test]
async fn test_mcp_server_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Add a mock stdio MCP server
    let add_res = server
        .post("/api/mcp/servers")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "name": "mock",
            "transport": {
                "type": "stdio",
                "command": "python3",
                "args": ["-c", "import sys; sys.stdout.write('hello')"]
            }
        }))
        .await;
    add_res.assert_status_ok();

    // Load the server
    let load_res = server
        .post("/api/mcp/servers/mock/load")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    // May succeed or fail depending on python3 availability
    assert!(load_res.status_code() == 200 || load_res.status_code() == 502);

    // List tools
    let tools_res = server
        .get("/api/mcp/tools")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    tools_res.assert_status_ok();

    // Reload
    let reload_res = server
        .post("/api/mcp/servers/mock/reload")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    assert!(reload_res.status_code() == 200 || reload_res.status_code() == 502);

    // Unload
    let unload_res = server
        .post("/api/mcp/servers/mock/unload")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    assert!(unload_res.status_code() == 200 || unload_res.status_code() == 404);

    // Delete
    let delete_res = server
        .delete("/api/mcp/servers/mock")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    delete_res.assert_status_ok();
}
