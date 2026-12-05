//! Integration tests for durable web sessions and onboarding probe.

use crate::agent::{AgentConfig, ApprovalMode, ChatBackend};
use crate::context::WorkspaceContext;
use crate::session::{ParkedApproval, SessionStatus, SessionStore};
use crate::tool::{ToolContext, ToolRegistry};
use crate::web::{WebServer, WebServerConfig};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum_test::TestServer;
use chrono::Utc;
use hyperinfer_core::{
    ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError, MessageRole, ToolCall, Usage,
};
use std::sync::Arc;

struct MockWebBackend;

#[async_trait]
impl ChatBackend for MockWebBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        Ok(ChatResponse {
            id: "resp-1".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: MessageRole::Assistant,
                    content: "Done.".to_string(),
                    name: None,
                    content_parts: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: None,
                cache_creation_tokens: None,
            },
        })
    }
}

fn test_web_server(root: &std::path::Path) -> (WebServer, TestServer, String) {
    let token = "test-secret-token-12345".to_string();
    let ws = WorkspaceContext::discover(root);
    let store = crate::config::ConfigStore::new(root.join(".hypercode-config"));
    let backend = Arc::new(MockWebBackend);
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
        backend,
        ToolRegistry::with_default_coding_tools(),
        ToolContext::new(root),
        ws,
    )
    .with_config_store(store);
    let test_server = TestServer::new(server.router()).unwrap();
    (server, test_server, token)
}

#[tokio::test]
async fn test_onboarding_probe_requires_auth_and_returns_runtimes() {
    let dir = tempfile::tempdir().unwrap();
    let (_web, server, token) = test_web_server(dir.path());

    let unauth = server.get("/api/onboarding/probe").await;
    unauth.assert_status(StatusCode::UNAUTHORIZED);

    let auth = server
        .get("/api/onboarding/probe")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    auth.assert_status_ok();
    let body: serde_json::Value = auth.json();
    assert!(body["runtimes"].is_array());
    assert!(body["any_provider_configured"].is_boolean());
}

#[tokio::test]
async fn test_onboarding_probe_counts_keyless_named_endpoint() {
    let dir = tempfile::tempdir().unwrap();

    // Seed the exact store test_web_server will use with a keyless,
    // non-legacy-slot endpoint (`ollama`): no cloud key and no slot key,
    // so only the endpoint store can make this configured.
    let store = crate::config::ConfigStore::new(dir.path().join(".hypercode-config"));
    let mut cfg = crate::config::PersistedConfig::default();
    crate::config::upsert_endpoint(
        &mut cfg,
        crate::config::EndpointConfig {
            name: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
            api_key: None,
            kind: Some("local".to_string()),
            headers: None,
        },
    )
    .unwrap();
    store.save(&cfg).unwrap();

    let (_web, server, token) = test_web_server(dir.path());
    let auth = server
        .get("/api/onboarding/probe")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    auth.assert_status_ok();
    let body: serde_json::Value = auth.json();
    assert_eq!(body["any_provider_configured"], serde_json::json!(true));
}

#[tokio::test]
async fn test_web_sessions_persist_and_reload_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("sessions.db");

    // First server instance: create session and park approval
    let store1 = Arc::new(SessionStore::open(&db_path).unwrap());
    let (web1, _server1, token) = test_web_server(dir.path());
    let web1_with_store = web1.with_session_store(store1.clone());
    let server1_with_store = TestServer::new(web1_with_store.router()).unwrap();

    let created = server1_with_store
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "title": "Durable Web Session" }))
        .await;
    created.assert_status(StatusCode::CREATED);
    let summary: serde_json::Value = created.json();
    let session_id = summary["id"].as_str().unwrap().to_string();

    // Persist the session to the store
    let now = Utc::now();
    let persisted = crate::session::PersistedSession {
        id: session_id.clone(),
        title: "Durable Web Session".to_string(),
        model: "mock-model".to_string(),
        workspace: dir.path().display().to_string(),
        status: SessionStatus::Active,
        pending_approval: None,
        ui_state_json: Some(
            serde_json::to_string(&serde_json::json!({
                "messages": [],
                "command_logs": []
            }))
            .unwrap(),
        ),
        created_at: now,
        updated_at: now,
    };
    store1.upsert_session(&persisted).unwrap();

    // Park an approval
    let approval = ParkedApproval {
        approval_id: "test-approval-1".to_string(),
        tool_call: ToolCall {
            id: "call-1".to_string(),
            name: "write_file".to_string(),
            arguments: "{}".to_string(),
        },
        reason: "Test approval".to_string(),
        step_index: 0,
        preview: "Test preview".to_string(),
        diff: None,
        file_path: None,
        parked_at: Utc::now(),
    };
    store1.park_approval(&session_id, &approval).unwrap();

    // Drop first server instance
    drop(server1_with_store);
    drop(web1_with_store);
    drop(_server1);

    // Second server instance: reload and verify persistence
    let store2 = Arc::new(SessionStore::open(&db_path).unwrap());
    let (web2, _server2, _token2) = test_web_server(dir.path());
    let web2_with_store = web2.with_session_store(store2.clone());
    web2_with_store.reload_persisted_sessions().await;

    // Verify session is in store after reload
    let entries = store2.list_sessions(None, Some(50)).unwrap();
    let found = entries.iter().any(|e| e.title == "Durable Web Session");
    assert!(found, "Durable session not found in store after reload");

    // Verify approval was persisted
    let session = store2
        .get_session(&session_id)
        .unwrap()
        .expect("session should exist");
    assert!(session.pending_approval.is_some(), "Approval not persisted");

    // Resolve the approval
    store2
        .resolve_parked_approval(&session_id, "test-approval-1")
        .unwrap();
    let session_after = store2
        .get_session(&session_id)
        .unwrap()
        .expect("session should exist");
    assert!(
        session_after.pending_approval.is_none(),
        "Approval not cleared"
    );
}
