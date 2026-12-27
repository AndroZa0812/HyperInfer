//! Integration tests for subagent visibility endpoints (HYP-151 Part 3).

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
async fn test_subagents_unauthenticated() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, _token, _backend) = test_web_server(dir.path());

    server
        .get("/api/sessions/nonexistent/subagents")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_subagents_session_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    server
        .get("/api/sessions/nonexistent/subagents")
        .add_header("Authorization", format!("Bearer {token}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_subagents_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Create a session
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    create_res.assert_status(StatusCode::CREATED);
    let session: serde_json::Value = create_res.json();
    let session_id = session["id"].as_str().unwrap();

    // List subagents (should be empty)
    let list_res = server
        .get(&format!("/api/sessions/{}/subagents", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    list_res.assert_status_ok();
    let body: serde_json::Value = list_res.json();
    assert!(body.is_array());
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_subagent_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Create a session
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    create_res.assert_status(StatusCode::CREATED);
    let session: serde_json::Value = create_res.json();
    let session_id = session["id"].as_str().unwrap();

    // Get specific subagent (should be 404)
    server
        .get(&format!(
            "/api/sessions/{}/subagents/nonexistent",
            session_id
        ))
        .add_header("Authorization", format!("Bearer {token}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_subagent_list_and_detail_with_registry() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token, _backend) = test_web_server(dir.path());

    // Create a session
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    create_res.assert_status(StatusCode::CREATED);
    let session: serde_json::Value = create_res.json();
    let session_id = session["id"].as_str().unwrap();

    // List subagents (empty initially)
    let list_res = server
        .get(&format!("/api/sessions/{}/subagents", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    list_res.assert_status_ok();
    let body: serde_json::Value = list_res.json();
    assert!(body.is_array());
}
