//! Unit tests for web tool cards, chips, and attachment validation.

use super::web::{
    build_tool_diff, extract_bash_exit_code, validate_and_load_attachments, FileAttachmentInput,
    ImageAttachmentInput, WebServer, WebServerConfig,
};
use crate::agent::{AgentConfig, ApprovalMode, ChatBackend};
use crate::context::WorkspaceContext;
use crate::tool::ToolContext;
use crate::tool::ToolRegistry;
use axum_test::TestServer;
use hyperinfer_core::{
    ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError, MessageRole, Usage,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

struct MockWebBackend {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ChatBackend for MockWebBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(ChatResponse {
                id: "resp-1".to_string(),
                model: "mock".to_string(),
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
        } else {
            Err(HyperInferError::ApiError {
                status: 500,
                message: "mock error".to_string(),
            })
        }
    }
}

#[test]
fn test_extract_bash_exit_code() {
    // Success case
    assert_eq!(
        extract_bash_exit_code("bash", "Exit code: 0 (runner: host)\nok", false),
        Some(0)
    );

    // Non-zero exit
    assert_eq!(
        extract_bash_exit_code("bash", "Exit code: 127 (runner: sandboxed)\n", true),
        Some(127)
    );

    // Error fallback
    assert_eq!(
        extract_bash_exit_code("bash", "command not found", true),
        Some(1)
    );

    // Non-bash tool
    assert_eq!(
        extract_bash_exit_code("read_file", "Exit code: 0", false),
        None
    );
}

#[test]
fn test_build_tool_diff() {
    let tmp = TempDir::new().unwrap();

    // edit_file diff
    let edit_args = serde_json::json!({
        "path": "src/main.rs",
        "target": "fn old() {}",
        "replacement": "fn new() {}"
    })
    .to_string();
    let edit_diff = build_tool_diff("edit_file", &edit_args, tmp.path()).unwrap();
    assert!(edit_diff.contains("--- a/src/main.rs"));
    assert!(edit_diff.contains("+++ b/src/main.rs"));
    assert!(edit_diff.contains("@@"));
    assert!(edit_diff.contains("-fn old() {}"));
    assert!(edit_diff.contains("+fn new() {}"));

    // write_file new file diff
    let write_args = serde_json::json!({
        "path": "new.txt",
        "content": "hello\nworld\n"
    })
    .to_string();
    let write_diff = build_tool_diff("write_file", &write_args, tmp.path()).unwrap();
    assert!(write_diff.contains("--- a/new.txt"));
    assert!(write_diff.contains("+++ b/new.txt"));
    assert!(write_diff.contains("+hello"));
    assert!(write_diff.contains("+world"));

    // write_file existing file overwrite diff
    let existing_path = tmp.path().join("existing.txt");
    std::fs::write(&existing_path, "old content\n").unwrap();
    let overwrite_args = serde_json::json!({
        "path": "existing.txt",
        "content": "new content\n"
    })
    .to_string();
    let overwrite_diff = build_tool_diff("write_file", &overwrite_args, tmp.path()).unwrap();
    assert!(overwrite_diff.contains("-old content"));
    assert!(overwrite_diff.contains("+new content"));

    // write_file path traversal safety
    let traversal_args = serde_json::json!({
        "path": "../escape.txt",
        "content": "escaped\n"
    })
    .to_string();
    let traversal_diff = build_tool_diff("write_file", &traversal_args, tmp.path());
    assert!(traversal_diff.is_none());
}

#[test]
fn test_validate_and_load_attachments_files_and_traversal() {
    let tmp = TempDir::new().unwrap();
    let ctx = ToolContext::new(tmp.path());

    // Create a valid workspace file
    let file_path = tmp.path().join("hello.txt");
    std::fs::write(&file_path, "Hello, World!").unwrap();

    // Valid file attachment succeeds
    let attachments = vec![FileAttachmentInput {
        path: "hello.txt".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &attachments, &[]);
    assert!(result.is_ok());
    let (file_context, attached_paths, _, _) = result.unwrap();
    assert!(file_context.contains("<attached_file path=\"hello.txt\">"));
    assert!(file_context.contains("Hello, World!"));
    assert_eq!(attached_paths, vec!["hello.txt".to_string()]);

    // Path traversal is rejected
    let traversal = vec![FileAttachmentInput {
        path: "../escape.txt".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &traversal, &[]);
    assert!(result.is_err());

    // Absolute path outside workspace is rejected
    let absolute = vec![FileAttachmentInput {
        path: "/etc/passwd".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &absolute, &[]);
    assert!(result.is_err());
}

#[test]
fn test_validate_and_load_attachments_images() {
    let tmp = TempDir::new().unwrap();
    let ctx = ToolContext::new(tmp.path());

    // Valid PNG image
    let images = vec![ImageAttachmentInput {
        name: "test.png".to_string(),
        mime_type: "image/png".to_string(),
        data_url: "data:image/png;base64,iVBORw0KGgo=".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &[], &images);
    assert!(result.is_ok());
    let (_, _, image_parts, image_names) = result.unwrap();
    assert_eq!(image_parts.len(), 1);
    assert_eq!(image_names, vec!["image_1.png".to_string()]);

    // Unsupported MIME type
    let svg_images = vec![ImageAttachmentInput {
        name: "test.svg".to_string(),
        mime_type: "image/svg+xml".to_string(),
        data_url: "data:image/svg+xml;base64,PHN2Zz4=".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &[], &svg_images);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unsupported MIME type"));

    // Mismatched data URL prefix
    let mismatched = vec![ImageAttachmentInput {
        name: "test.png".to_string(),
        mime_type: "image/png".to_string(),
        data_url: "data:image/jpeg;base64,/9j/4AAQSkZJRg==".to_string(),
    }];
    let result = validate_and_load_attachments(&ctx, &[], &mismatched);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("must start with"));

    // Oversized payload (> 5 MiB decoded)
    // 7 MiB of base64 'A' chars decodes to ~5.25 MiB, exceeding the 5 MiB limit
    let large_payload = "A".repeat(7 * 1024 * 1024);
    let large_images = vec![ImageAttachmentInput {
        name: "large.png".to_string(),
        mime_type: "image/png".to_string(),
        data_url: format!("data:image/png;base64,{}", large_payload),
    }];
    let result = validate_and_load_attachments(&ctx, &[], &large_images);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("exceeds 5MB"));

    // 4 MiB decoded payload should be accepted (base64 length ~5.33 MiB)
    let ok_payload = "A".repeat(5 * 1024 * 1024);
    let ok_images = vec![ImageAttachmentInput {
        name: "ok.png".to_string(),
        mime_type: "image/png".to_string(),
        data_url: format!("data:image/png;base64,{}", ok_payload),
    }];
    let result = validate_and_load_attachments(&ctx, &[], &ok_images);
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_files_endpoint_and_attachment_rejection() {
    let tmp = TempDir::new().unwrap();

    // Create a test file in the workspace
    let test_file = tmp.path().join("hello.txt");
    std::fs::write(&test_file, "Hello, World!").unwrap();

    let token = "test-secret-token-12345".to_string();
    let ws = WorkspaceContext::discover(tmp.path());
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
        backend,
        ToolRegistry::with_default_coding_tools(),
        ToolContext::new(tmp.path()),
        ws,
    );
    let test_server = TestServer::new(server.router()).unwrap();

    // Test GET /api/files?q=hello returns 200 with workspace file
    let files_resp = test_server
        .get("/api/files?q=hello")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;
    files_resp.assert_status(axum::http::StatusCode::OK);
    let files_body = files_resp.text();
    assert!(files_body.contains("hello.txt"));

    // Test POST /api/sessions/{id}/messages with path traversal attachment returns 400
    let traversal_resp = test_server
        .post("/api/sessions/test-session/messages")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "prompt": "test",
            "attachments": [{"path": "../etc/passwd"}]
        }))
        .await;
    traversal_resp.assert_status(axum::http::StatusCode::BAD_REQUEST);

    // Test POST /api/sessions/{id}/messages with unsupported image MIME returns 400
    let svg_resp = test_server
        .post("/api/sessions/test-session/messages")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "prompt": "test",
            "images": [{"name": "x.svg", "mime_type": "image/svg+xml", "data_url": "data:image/svg+xml;base64,PHN2Zz4="}]
        }))
        .await;
    svg_resp.assert_status(axum::http::StatusCode::BAD_REQUEST);
}
