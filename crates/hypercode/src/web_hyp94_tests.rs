//! Integration tests for workflows, conventions, verification gates, cost limits, and worktrees.

use crate::agent::{AgentConfig, ApprovalMode, ChatBackend};
use crate::context::WorkspaceContext;
use crate::tool::{ToolContext, ToolRegistry};
use crate::web::{WebServer, WebServerConfig};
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
async fn test_workflows_and_conventions_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Create a workflow file (TOML format)
    let workflows_dir = root.join(".hypercode").join("workflows");
    std::fs::create_dir_all(&workflows_dir).unwrap();
    std::fs::write(
        workflows_dir.join("review.toml"),
        r#"name = "review"
description = "Code review workflow"
prompt = "Review this code: {{code}}"
[[params]]
name = "code"
description = "Code to review"
required = true
"#,
    )
    .unwrap();

    let (_web, server, token, _backend) = test_web_server(root);

    // List workflows
    let list_res = server
        .get("/api/workflows")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    list_res.assert_status_ok();
    let list_body: serde_json::Value = list_res.json::<serde_json::Value>();
    assert!(list_body["workflows"].is_array());
    assert_eq!(list_body["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(list_body["workflows"][0]["name"], "review");

    // Render workflow with params
    let render_res = server
        .post("/api/workflows/review/render")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "params": { "code": "fn hello() { return 'world'; }" } }))
        .await;
    render_res.assert_status_ok();
    let render_body: serde_json::Value = render_res.json::<serde_json::Value>();
    assert!(render_body["prompt"].to_string().contains("fn hello()"));

    // Render workflow missing required param
    let missing_res = server
        .post("/api/workflows/review/render")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "params": {} }))
        .await;
    assert_eq!(missing_res.status_code(), 400);

    // Render unknown workflow
    let unknown_res = server
        .post("/api/workflows/unknown/render")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    assert_eq!(unknown_res.status_code(), 404);

    // Get conventions
    let conv_res = server
        .get("/api/conventions")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    conv_res.assert_status_ok();
    let conv_body: serde_json::Value = conv_res.json::<serde_json::Value>();
    assert!(conv_body["docs"].to_string().contains(".hypercode"));

    // The built-in skills registry and the merged skill listing are exposed.
    let builtin = conv_body["builtin_skills"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let builtin_names: Vec<String> = builtin
        .iter()
        .filter_map(|s| s["name"].as_str().map(|n| n.to_string()))
        .collect();
    for expected in [
        "hypercode-setup",
        "migrate-from-claude-code",
        "migrate-from-cursor",
        "migrate-from-agy-codex",
        "create-hypercode-skill",
        "hypercode-conventions",
    ] {
        assert!(
            builtin_names.iter().any(|n| n == expected),
            "builtin_skills missing {} (have {:?})",
            expected,
            builtin_names
        );
        let entry = builtin
            .iter()
            .find(|s| s["name"].as_str() == Some(expected))
            .expect("entry");
        assert!(
            !entry["description"].as_str().unwrap_or("").is_empty(),
            "{} has no description",
            expected
        );
        assert_eq!(entry["path"].as_str(), Some("built-in"));
    }
    let skills = conv_body["skills"].as_array().cloned().unwrap_or_default();
    assert!(
        skills
            .iter()
            .any(|l| l["source"] == "builtin"
                && l["skill"]["name"].as_str() == Some("hypercode-setup")),
        "skills listing missing built-in hypercode-setup: {:?}",
        conv_body["skills"]
    );
}

#[tokio::test]
async fn test_session_cost_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let (_web, server, token, _backend) = test_web_server(root);

    // Create session
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    assert_eq!(create_res.status_code(), 201);
    let create_body: serde_json::Value = create_res.json::<serde_json::Value>();
    let session_id = create_body["id"].as_str().unwrap().to_string();

    // Set cost limit (valid)
    let cost_res = server
        .put(&format!("/api/sessions/{}/cost-limit", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "max_cost_usd": 1.5 }))
        .await;
    cost_res.assert_status_ok();

    // Set cost limit (negative -> 400)
    let cost_bad_res = server
        .put(&format!("/api/sessions/{}/cost-limit", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "max_cost_usd": -1.0 }))
        .await;
    assert_eq!(cost_bad_res.status_code(), 400);
}

#[tokio::test]
async fn test_session_worktree_create_accept_and_discard() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Initialize git repo (clear git env vars so tests are isolated even when
    // invoked from a git hook like lefthook pre-commit).
    fn git_cmd(path: &std::path::Path) -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_PREFIX",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        ] {
            cmd.env_remove(var);
        }
        cmd.current_dir(path);
        cmd
    }

    let output = git_cmd(root).args(["init", "-b", "main"]).output().unwrap();
    assert!(output.status.success());
    std::fs::write(root.join("README.md"), "initial").unwrap();
    let _ = git_cmd(root).args(["add", "."]).output();
    let _ = git_cmd(root)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@test.com",
            "commit",
            "--no-verify",
            "-m",
            "initial",
        ])
        .output();

    let (_web, server, token, _backend) = test_web_server(root);

    // Create session with worktree
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "worktree": true,
            "worktree_name": "wt-accept"
        }))
        .await;
    assert_eq!(create_res.status_code(), 201);
    let create_body: serde_json::Value = create_res.json::<serde_json::Value>();
    let session_id = create_body["id"].as_str().unwrap().to_string();

    // Modify a file in the worktree
    let wt_path = root
        .join(".git")
        .join("hypercode-worktrees")
        .join("wt-accept");
    if wt_path.exists() {
        std::fs::write(wt_path.join("README.md"), "modified in worktree").unwrap();
    }

    // Accept worktree changes
    let accept_res = server
        .post(&format!("/api/sessions/{}/worktree/accept", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    accept_res.assert_status_ok();

    // Verify changes merged into base repo
    let readme_content = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme_content.contains("modified in worktree"));

    // Create second session with worktree and discard
    let create2_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "worktree": true,
            "worktree_name": "wt-discard"
        }))
        .await;
    assert_eq!(create2_res.status_code(), 201);
    let create2_body: serde_json::Value = create2_res.json::<serde_json::Value>();
    let session2_id = create2_body["id"].as_str().unwrap().to_string();

    let discard_res = server
        .post(&format!("/api/sessions/{}/worktree/discard", session2_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    discard_res.assert_status_ok();
}

#[tokio::test]
async fn test_session_cost_limit_persists() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let (_web, server, token, _backend) = test_web_server(root);

    // Create session with cost limit
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({ "max_cost_usd": 2.5 }))
        .await;
    assert_eq!(create_res.status_code(), 201);
    let create_body: serde_json::Value = create_res.json::<serde_json::Value>();
    let session_id = create_body["id"].as_str().unwrap().to_string();
    assert_eq!(create_body["max_cost_usd"], 2.5);

    // Get session and verify cost limit persisted
    let get_res = server
        .get(&format!("/api/sessions/{}", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    get_res.assert_status_ok();
    let get_body: serde_json::Value = get_res.json::<serde_json::Value>();
    assert_eq!(get_body["max_cost_usd"], 2.5);
}

#[tokio::test]
async fn test_session_verify_gates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Create gates.toml with one passing and one failing gate
    let hypercode_dir = root.join(".hypercode");
    std::fs::create_dir_all(&hypercode_dir).unwrap();
    std::fs::write(
        hypercode_dir.join("gates.toml"),
        r#"[[gates]]
name = "always-pass"
command = "true"

[[gates]]
name = "always-fail"
command = "false"
"#,
    )
    .unwrap();

    let (_web, server, token, _backend) = test_web_server(root);

    // Create session
    let create_res = server
        .post("/api/sessions")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    assert_eq!(create_res.status_code(), 201);
    let create_body: serde_json::Value = create_res.json::<serde_json::Value>();
    let session_id = create_body["id"].as_str().unwrap().to_string();

    // Run verification
    let verify_res = server
        .post(&format!("/api/sessions/{}/verify", session_id))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .await;
    verify_res.assert_status_ok();
    let verify_body: serde_json::Value = verify_res.json::<serde_json::Value>();

    // Should have 2 results, not all passed
    assert_eq!(verify_body["results"].as_array().unwrap().len(), 2);
    assert_eq!(verify_body["all_passed"], false);

    // Repair prompt should mention the failing gate
    let repair = verify_body["repair_prompt"].as_str().unwrap();
    assert!(repair.contains("always-fail"));
}
